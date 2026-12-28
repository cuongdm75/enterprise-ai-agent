use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Instant, SystemTime};

use agent_harness::ResearchToolExecutor;
use agent_harness::research_tools::WebSearchOptions;
use agent_knowledge::{
    ActiveCliLookup, DEFAULT_WORKSPACE_ID, EPHEMERAL_RESEARCH_WORKSPACE_ID, KnowledgeStore,
    StorageCliLookup, WebDocumentInput,
};
use agent_mcp::auth::SecretResolver;
use agent_storage::{
    CommandIndexEntry, InstalledApp, InstalledAppStatus, ResearchProviderRecord, Storage, secrets,
};
use agent_types::{AppConfig, DataPaths};
use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::Utc;
use mcp_router::{ActionGroup, ExecutionMode};
use research_agent::{
    DeepResearchOrchestrator, DeepResearchReport, DeepResearchRequest, DomainFilter, FetchPolicy,
    FetchedPayloadKind, HiddenBrowserBackend, PdfExtractor, ReportExporter, ResearchDepth,
    ResearchError, ResearchProgressCallback, ResearchSourceCard, SafeWebFetcher,
    SearchProviderConfig, SearchProviderKind, SearchQuery, SearchResponse, SearchRouter,
    SearchRouterBuilder, unwrap_url_input,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::warn;
use uuid::Uuid;

use crate::cli_executor::{CliExecutionRequest, CliExecutor, CliPayloadStrategy, CliPoolKind};
use crate::hierarchical_router::{HierarchicalRouter, RoutingDecision, RoutingTier, TaskComplexity};
use crate::introspection::BatchTransport;
use crate::llm::build_gateway_with_web_transport;
use llm_gateway::{LlmGateway, WebSessionTransport, is_web_model_alias};

pub const RESEARCH_APP_NAME: &str = "research";
pub const RESEARCH_DOMAIN_SCOPE: &str = "research.web";

const QUICK_ORCHESTRATOR_DEADLINE_SECS: u64 = 90;
const DEEP_ORCHESTRATOR_DEADLINE_SECS: u64 = 180;
const OUTER_TIMEOUT_BUFFER_SECS: u64 = 10;
const DIAGNOSTIC_PROBE_TIMEOUT_SECS: u64 = 5;
const MAX_CACHED_FETCHERS: usize = 4;

/// Secret key names in OS Keychain for search providers (never stored in SQLite).
pub fn secret_key_for_provider(provider_id: &str) -> Option<&'static str> {
    match provider_id.trim().to_ascii_lowercase().as_str() {
        "tavily" => Some("research_tavily_api_key"),
        "exa" => Some("research_exa_api_key"),
        "brave" => Some("research_brave_api_key"),
        "searxng" => Some("research_searxng_api_key"),
        "ollama" | "ollama_web_search" => Some("research_ollama_api_key"),
        "serper" => Some("research_serper_api_key"),
        "gemini_grounded" | "gemini" => Some("research_gemini_grounded_api_key"),
        _ => None,
    }
}

fn env_ollama_api_key() -> Option<String> {
    std::env::var("OLLAMA_API_KEY")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn secret_fingerprint(value: Option<&str>) -> Option<[u8; 32]> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| *blake3::hash(s.as_bytes()).as_bytes())
}

fn proxy_env_var_names() -> Vec<String> {
    const CANDIDATES: &[&str] = &[
        "EAA_RESEARCH_PROXY",
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ];
    CANDIDATES
        .iter()
        .filter(|name| {
            std::env::var(name)
                .ok()
                .is_some_and(|v| !v.trim().is_empty())
        })
        .map(|name| (*name).to_string())
        .collect()
}

fn no_proxy_env_configured() -> bool {
    ["NO_PROXY", "no_proxy"].iter().any(|name| {
        std::env::var(name)
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
    })
}

/// Resolves an explicit proxy URL to pass to `SafeWebFetcher::with_proxy_url`.
///
/// Always honors `EAA_RESEARCH_PROXY` first. For standard `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY`,
/// returns `Some(...)` when `NO_PROXY` is unset so reqwest routes explicitly and SSRF skips
/// local DNS pinning; when `NO_PROXY` is set, returns `None` so reqwest enforces `NO_PROXY`
/// natively while `ssrf.rs::has_env_proxy_for_url` handles per-URL proxy-aware checks.
fn resolve_explicit_proxy_url() -> Option<String> {
    if let Ok(explicit) = std::env::var("EAA_RESEARCH_PROXY") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if no_proxy_env_configured() {
        return None;
    }
    for var in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn provider_tier(kind: SearchProviderKind) -> u8 {
    match kind {
        SearchProviderKind::Tavily
        | SearchProviderKind::Exa
        | SearchProviderKind::Brave
        | SearchProviderKind::Searxng
        | SearchProviderKind::Serper
        | SearchProviderKind::GeminiGrounded => 0,
        SearchProviderKind::OllamaWebSearch => 1,
        SearchProviderKind::RssSearch => 2,
        SearchProviderKind::Wikipedia => 3,
        SearchProviderKind::HiddenBrowser => 4,
        SearchProviderKind::DuckDuckGoLite => 5,
    }
}

fn parse_provider_kind(provider_id: &str) -> Option<SearchProviderKind> {
    match provider_id.trim().to_ascii_lowercase().as_str() {
        "tavily" => Some(SearchProviderKind::Tavily),
        "exa" => Some(SearchProviderKind::Exa),
        "brave" => Some(SearchProviderKind::Brave),
        "searxng" => Some(SearchProviderKind::Searxng),
        "ollama" | "ollama_web_search" => Some(SearchProviderKind::OllamaWebSearch),
        "rss" | "rss_search" => Some(SearchProviderKind::RssSearch),
        "wikipedia" => Some(SearchProviderKind::Wikipedia),
        "serper" => Some(SearchProviderKind::Serper),
        "gemini_grounded" | "gemini" => Some(SearchProviderKind::GeminiGrounded),
        "duckduckgo" | "duckduckgo_lite" => Some(SearchProviderKind::DuckDuckGoLite),
        "browser" | "hidden_browser" => Some(SearchProviderKind::HiddenBrowser),
        _ => None,
    }
}

fn is_supported_provider_id(provider_id: &str) -> bool {
    parse_provider_kind(provider_id).is_some()
}

fn apply_search_options(mut q: SearchQuery, options: &WebSearchOptions) -> SearchQuery {
    if let Some(days) = options.days {
        q = q.with_days(days);
    }
    if let Some(ref topic) = options.topic {
        q = q.with_topic(topic.clone());
    }
    if let Some(ref language) = options.language {
        q = q.with_language(language.clone());
    }
    if !options.include_domains.is_empty() {
        q = q.with_include_domains(options.include_domains.iter().cloned());
    }
    if !options.exclude_domains.is_empty() {
        q = q.with_exclude_domains(options.exclude_domains.iter().cloned());
    }
    q
}

fn format_anyhow_chain(err: &anyhow::Error) -> String {
    format!("{err:#}")
}

/// Diagnostic status of a single search provider (never exposes secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResearchProviderDiagnosticDto {
    pub provider_id: String,
    pub kind: String,
    pub enabled: bool,
    pub active_in_router: bool,
    pub has_api_key: bool,
    pub endpoint_url: Option<String>,
    pub priority: i64,
    pub cooling_down: bool,
    pub source: String,
}

/// Structured diagnostic snapshot for research connectivity (never exposes secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResearchConnectivityDiagnosticDto {
    pub route_order: Vec<String>,
    pub providers: Vec<ResearchProviderDiagnosticDto>,
    pub ollama_api_key_present: bool,
    pub proxy_configured: bool,
    pub proxy_env_vars: Vec<String>,
    pub no_proxy_configured: bool,
    pub hidden_browser_attached: bool,
    pub probe_status: String,
    pub probe_provider: Option<String>,
    pub probe_latency_ms: Option<u64>,
    pub probe_result_count: Option<usize>,
    pub probe_error: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RouterCacheKey {
    providers: Vec<(String, bool, Option<String>, i64, i64, Option<[u8; 32]>)>,
    ollama_env_key_hash: Option<[u8; 32]>,
    browser_backend_ptr: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FetcherCacheKey {
    browser_backend_ptr: usize,
    proxy_hash: Option<[u8; 32]>,
    allow_pdf_handoff: bool,
}

/// Public DTO describing a configured web search provider (never exposes plaintext API keys).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResearchProviderDto {
    pub provider_id: String,
    pub enabled: bool,
    pub endpoint_url: Option<String>,
    pub priority: i64,
    pub default_ttl_hours: i64,
    pub has_api_key: bool,
    pub updated_at: String,
}

/// Input payload to update a web search provider's configuration and/or Keychain API key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveResearchProviderInput {
    pub provider_id: String,
    pub enabled: bool,
    pub endpoint_url: Option<String>,
    pub priority: Option<i64>,
    pub default_ttl_hours: Option<i64>,
    /// `None` preserves existing Keychain secret; `Some("")` deletes it; `Some(non_empty)` updates it.
    pub api_key: Option<String>,
}

/// Summary of a fetched & indexed URL returned by `web_read_urls`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebReadUrlDocumentDto {
    pub doc_id: String,
    pub url: String,
    pub final_url: String,
    pub canonical_url: String,
    pub title: String,
    pub domain: String,
    pub content_type: String,
    pub markdown: String,
    pub chunks_indexed: usize,
    pub saved_to_workspace: bool,
    pub fetched_at: String,
}

/// Per-URL error item returned by `web_read_urls`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebReadUrlErrorDto {
    pub url: String,
    pub error: String,
}

/// Aggregated result returned by `AgentRuntime::web_read_urls`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebReadUrlsResultDto {
    pub documents: Vec<WebReadUrlDocumentDto>,
    pub sources: Vec<ResearchSourceCard>,
    pub errors: Vec<WebReadUrlErrorDto>,
}

/// Registers the built-in `"research"` (`research.web`) app and its 3 compact
/// command schemas into `eaa_system.db` (`installed_apps` + `command_index`).
pub fn ensure_research_app_registered(storage: &Storage) -> Result<()> {
    let mut app = InstalledApp::new(RESEARCH_APP_NAME, RESEARCH_DOMAIN_SCOPE, "builtin-research-v1");
    app.batch_transport = "none".to_string();
    app.status = InstalledAppStatus::Active;
    storage
        .upsert_installed_app(&app)
        .context("failed to register research app in installed_apps")?;

    let now = Utc::now();
    let commands = vec![
        CommandIndexEntry {
            id: "research::web_search".to_string(),
            app_name: RESEARCH_APP_NAME.to_string(),
            domain_scope: RESEARCH_DOMAIN_SCOPE.to_string(),
            action_group: "inspect".to_string(),
            command_name: "web_search".to_string(),
            execution_mode: "cli_direct".to_string(),
            summary: "Search the web across configured providers with URL deduplication".to_string(),
            schema_json: Some(
                json!({
                    "type": "object",
                    "properties": {
                        "queries": { "type": "array", "items": { "type": "string" } },
                        "max_results": { "type": "integer", "minimum": 1, "maximum": 20 }
                    },
                    "required": ["queries"]
                })
                .to_string(),
            ),
            batch_schema_json: None,
            updated_at: now,
        },
        CommandIndexEntry {
            id: "research::web_read_urls".to_string(),
            app_name: RESEARCH_APP_NAME.to_string(),
            domain_scope: RESEARCH_DOMAIN_SCOPE.to_string(),
            action_group: "inspect".to_string(),
            command_name: "web_read_urls".to_string(),
            execution_mode: "cli_direct".to_string(),
            summary: "Fetch and extract clean Markdown from URLs with SSRF guard".to_string(),
            schema_json: Some(
                json!({
                    "type": "object",
                    "properties": {
                        "urls": { "type": "array", "items": { "type": "string" } },
                        "save_to_workspace": { "type": "boolean" }
                    },
                    "required": ["urls"]
                })
                .to_string(),
            ),
            batch_schema_json: None,
            updated_at: now,
        },
        CommandIndexEntry {
            id: "research::deep_research".to_string(),
            app_name: RESEARCH_APP_NAME.to_string(),
            domain_scope: RESEARCH_DOMAIN_SCOPE.to_string(),
            action_group: "convert_export".to_string(),
            command_name: "deep_research".to_string(),
            execution_mode: "hybrid".to_string(),
            summary: "Decompose topic, search & read sources, cross-verify via Hybrid RAG, synthesize cited report".to_string(),
            schema_json: Some(
                json!({
                    "type": "object",
                    "properties": {
                        "topic": { "type": "string" },
                        "depth": { "type": "string", "enum": ["quick", "deep"] },
                        "export_format": { "type": "string", "enum": ["docx", "xlsx", "pptx"] }
                    },
                    "required": ["topic"]
                })
                .to_string(),
            ),
            batch_schema_json: None,
            updated_at: now,
        },
    ];

    storage
        .replace_app_commands(RESEARCH_APP_NAME, &commands)
        .context("failed to register research commands in command_index")?;

    Ok(())
}

/// Lists configured search providers without ever returning plaintext API keys.
///
/// Automatically surfaces built-in resilient fallback providers (`ollama`, `rss`,
/// `wikipedia`) when not explicitly persisted in `eaa_system.db` so UI views match
/// the active router chain without modifying existing DB rows.
pub fn list_research_providers(
    storage: &Storage,
    secret_resolver: &dyn SecretResolver,
) -> Result<Vec<ResearchProviderDto>> {
    let rows = storage
        .list_research_providers()
        .context("failed to list research_providers")?;
    let mut present_kinds = std::collections::HashSet::new();
    let mut dtos = Vec::with_capacity(rows.len() + 3);
    for row in rows {
        if let Some(kind) = parse_provider_kind(&row.provider_id) {
            present_kinds.insert(kind);
        }
        dtos.push(provider_row_to_dto(row, secret_resolver));
    }

    let now_rfc3339 = Utc::now().to_rfc3339();
    if !present_kinds.contains(&SearchProviderKind::OllamaWebSearch) {
        let has_ollama_key = secret_resolver
            .resolve("research_ollama_api_key")
            .is_some_and(|v| !v.trim().is_empty())
            || env_ollama_api_key().is_some();
        dtos.push(ResearchProviderDto {
            provider_id: "ollama".to_string(),
            enabled: has_ollama_key,
            endpoint_url: None,
            priority: 35,
            default_ttl_hours: 24,
            has_api_key: has_ollama_key,
            updated_at: now_rfc3339.clone(),
        });
    }
    if !present_kinds.contains(&SearchProviderKind::RssSearch) {
        dtos.push(ResearchProviderDto {
            provider_id: "rss".to_string(),
            enabled: true,
            endpoint_url: None,
            priority: 42,
            default_ttl_hours: 24,
            has_api_key: false,
            updated_at: now_rfc3339.clone(),
        });
    }
    if !present_kinds.contains(&SearchProviderKind::Wikipedia) {
        dtos.push(ResearchProviderDto {
            provider_id: "wikipedia".to_string(),
            enabled: true,
            endpoint_url: None,
            priority: 44,
            default_ttl_hours: 24,
            has_api_key: false,
            updated_at: now_rfc3339,
        });
    }

    dtos.sort_by_key(|d| {
        let tier = parse_provider_kind(&d.provider_id)
            .map(provider_tier)
            .unwrap_or(u8::MAX);
        (tier, d.priority, d.provider_id.clone())
    });
    Ok(dtos)
}

/// Updates a search provider record in `eaa_system.db` and optionally updates its
/// Keychain secret.
pub fn save_research_provider(
    storage: &Storage,
    secret_resolver: &dyn SecretResolver,
    fallback_setter: impl Fn(&str, Option<&str>),
    input: SaveResearchProviderInput,
) -> Result<ResearchProviderDto> {
    let provider_id = input.provider_id.trim().to_ascii_lowercase();
    if provider_id.is_empty() {
        anyhow::bail!("provider_id must not be empty");
    }
    if !is_supported_provider_id(&provider_id) {
        anyhow::bail!("unsupported research provider `{provider_id}`");
    }

    let existing = storage.get_research_provider(&provider_id)?;
    let priority = input
        .priority
        .or_else(|| existing.as_ref().map(|r| r.priority))
        .unwrap_or(100);
    let default_ttl_hours = input
        .default_ttl_hours
        .or_else(|| existing.as_ref().map(|r| r.default_ttl_hours))
        .unwrap_or(24)
        .max(1);
    let endpoint_url = input
        .endpoint_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if let Some(raw_key) = input.api_key {
        let trimmed = raw_key.trim();
        if let Some(secret_name) = secret_key_for_provider(&provider_id) {
            if trimmed.is_empty() {
                let _ = secrets::delete_secret(secret_name);
                fallback_setter(secret_name, None);
            } else {
                if let Err(err) = secrets::set_secret(secret_name, trimmed) {
                    warn!(
                        provider = %provider_id,
                        error = %err,
                        "OS keyring store failed; keeping in-memory secret fallback"
                    );
                }
                fallback_setter(secret_name, Some(trimmed));
            }
        } else if !trimmed.is_empty() {
            anyhow::bail!("provider `{provider_id}` does not accept an API key");
        }
    }

    let record = ResearchProviderRecord {
        provider_id: provider_id.clone(),
        enabled: input.enabled,
        endpoint_url,
        priority,
        default_ttl_hours,
        updated_at: Utc::now(),
    };
    storage
        .upsert_research_provider(&record)
        .context("failed to upsert research_provider")?;

    Ok(provider_row_to_dto(record, secret_resolver))
}

fn provider_row_to_dto(
    row: ResearchProviderRecord,
    secret_resolver: &dyn SecretResolver,
) -> ResearchProviderDto {
    let resolver_has_key = secret_key_for_provider(&row.provider_id)
        .and_then(|key_name| secret_resolver.resolve(key_name))
        .is_some_and(|v| !v.trim().is_empty());
    let has_api_key = match parse_provider_kind(&row.provider_id) {
        Some(SearchProviderKind::OllamaWebSearch) => {
            resolver_has_key || env_ollama_api_key().is_some()
        }
        _ => resolver_has_key,
    };

    ResearchProviderDto {
        provider_id: row.provider_id,
        enabled: row.enabled,
        endpoint_url: row.endpoint_url,
        priority: row.priority,
        default_ttl_hours: row.default_ttl_hours,
        has_api_key,
        updated_at: row.updated_at.to_rfc3339(),
    }
}

/// Builds a [`SearchRouter`] ordered by resilient tier priority:
/// paid/API providers -> `OllamaWebSearch` (when keyed) -> `RssSearch` -> `Wikipedia` ->
/// `HiddenBrowser` -> `DuckDuckGoLite`.
pub fn build_search_router(
    storage: &Storage,
    secret_resolver: &dyn SecretResolver,
) -> Result<SearchRouter> {
    build_search_router_with_browser(storage, secret_resolver, None)
}

/// Builds a [`SearchRouter`] ordered by resilient tier priority and SQLite
/// `research_providers` priority, hydrated with Keychain API keys and an optional
/// EAA hidden-browser backend.
pub fn build_search_router_with_browser(
    storage: &Storage,
    secret_resolver: &dyn SecretResolver,
    browser_backend: Option<Arc<dyn HiddenBrowserBackend>>,
) -> Result<SearchRouter> {
    let mut rows = storage
        .list_research_providers()
        .context("failed to load research_providers")?;
    rows.sort_by_key(|r| (r.priority, r.provider_id.clone()));

    let is_explicitly_disabled = |target_kind: SearchProviderKind| -> bool {
        rows.iter()
            .any(|r| parse_provider_kind(&r.provider_id) == Some(target_kind) && !r.enabled)
    };
    let ollama_explicitly_disabled = is_explicitly_disabled(SearchProviderKind::OllamaWebSearch);
    let rss_explicitly_disabled = is_explicitly_disabled(SearchProviderKind::RssSearch);
    let wiki_explicitly_disabled = is_explicitly_disabled(SearchProviderKind::Wikipedia);
    let ddg_explicitly_disabled = is_explicitly_disabled(SearchProviderKind::DuckDuckGoLite);
    let browser_explicitly_disabled = is_explicitly_disabled(SearchProviderKind::HiddenBrowser);

    let mut builder = SearchRouterBuilder::new()
        .domain_filter(DomainFilter::with_default_junk_domains());
    if let Some(backend) = browser_backend {
        builder = builder.with_browser_backend(backend);
    }

    let mut candidates: Vec<(u8, i64, String, SearchProviderConfig)> = Vec::new();
    let mut has_ollama = false;
    let mut has_rss = false;
    let mut has_wiki = false;
    let env_ollama_present = env_ollama_api_key().is_some();

    for row in &rows {
        if !row.enabled {
            continue;
        }
        let Some(kind) = parse_provider_kind(&row.provider_id) else {
            warn!(provider = %row.provider_id, "ignoring unknown research provider id");
            continue;
        };

        let api_key = secret_key_for_provider(&row.provider_id)
            .and_then(|k| secret_resolver.resolve(k))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let endpoint_clean = row
            .endpoint_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        if matches!(
            kind,
            SearchProviderKind::Tavily
                | SearchProviderKind::Exa
                | SearchProviderKind::Brave
                | SearchProviderKind::Serper
                | SearchProviderKind::GeminiGrounded
        ) && api_key.is_none()
        {
            continue;
        }
        if kind == SearchProviderKind::OllamaWebSearch && api_key.is_none() && !env_ollama_present {
            continue;
        }
        if kind == SearchProviderKind::Searxng && endpoint_clean.is_none() {
            continue;
        }

        let mut cfg = SearchProviderConfig::new(&row.provider_id, kind);
        if let Some(key) = api_key {
            cfg = cfg.with_api_key(key);
        }
        if let Some(endpoint) = endpoint_clean {
            cfg = cfg.with_endpoint(endpoint);
        }

        match kind {
            SearchProviderKind::OllamaWebSearch => has_ollama = true,
            SearchProviderKind::RssSearch => has_rss = true,
            SearchProviderKind::Wikipedia => has_wiki = true,
            _ => {}
        }

        candidates.push((
            provider_tier(kind),
            row.priority,
            row.provider_id.clone(),
            cfg,
        ));
    }

    // Ensure resilient defaults are injected in the right tier BEFORE unauthenticated scrapers
    // so existing DBs that only enabled `browser` / `duckduckgo` try reliable backends first.
    if !has_ollama && !ollama_explicitly_disabled && env_ollama_present {
        let cfg = SearchProviderConfig::new("ollama", SearchProviderKind::OllamaWebSearch);
        candidates.push((
            provider_tier(SearchProviderKind::OllamaWebSearch),
            35,
            "ollama".to_string(),
            cfg,
        ));
    }
    if !has_rss && !rss_explicitly_disabled {
        let cfg = SearchProviderConfig::new("rss", SearchProviderKind::RssSearch);
        candidates.push((
            provider_tier(SearchProviderKind::RssSearch),
            42,
            "rss".to_string(),
            cfg,
        ));
    }
    if !has_wiki && !wiki_explicitly_disabled {
        let cfg = SearchProviderConfig::new("wikipedia", SearchProviderKind::Wikipedia);
        candidates.push((
            provider_tier(SearchProviderKind::Wikipedia),
            44,
            "wikipedia".to_string(),
            cfg,
        ));
    }

    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));

    let mut ordered_ids: Vec<String> = Vec::with_capacity(candidates.len());
    for (_, _, id, cfg) in candidates {
        ordered_ids.push(id);
        builder = builder.add_provider(cfg);
    }

    if let Some(primary) = ordered_ids.first() {
        builder = builder.primary_route(primary.clone());
        if ordered_ids.len() > 1 {
            builder = builder.fallback_routes(ordered_ids[1..].to_vec());
        }
    }

    let has_any = !ordered_ids.is_empty();
    builder = builder
        .with_auto_ollama_fallback(!ollama_explicitly_disabled || !has_any)
        .with_rss_fallback(!rss_explicitly_disabled || !has_any)
        .with_wikipedia_fallback(!wiki_explicitly_disabled || !has_any)
        .with_browser_fallback(!browser_explicitly_disabled || !has_any)
        .with_ddg_fallback(!ddg_explicitly_disabled || !has_any);

    builder
        .build()
        .map_err(|e| anyhow::anyhow!("failed to build SearchRouter: {}", e.detailed_message()))
}

/// RAII cleanup guard for temporary scratch files created during PDF/export handoffs.
struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Extracts Markdown/text from downloaded PDF attachments using `pdfcraft-cli` via `CliExecutor`.
pub struct RuntimePdfExtractor {
    storage: Storage,
    cli_executor: Arc<CliExecutor>,
    scratch_dir: PathBuf,
}

impl RuntimePdfExtractor {
    pub fn new(storage: Storage, cli_executor: Arc<CliExecutor>, scratch_dir: PathBuf) -> Self {
        Self {
            storage,
            cli_executor,
            scratch_dir,
        }
    }
}

#[async_trait]
impl PdfExtractor for RuntimePdfExtractor {
    async fn extract_pdf_markdown(
        &self,
        pdf_bytes: &[u8],
        _filename: &str,
    ) -> research_agent::Result<String> {
        let lookup = StorageCliLookup::new(self.storage.clone());
        let pdf_bin = lookup
            .lookup_active_cli("pdf")
            .map_err(|e| ResearchError::ProviderFailed {
                provider: "pdfcraft-cli".to_string(),
                message: e.to_string(),
            })?
            .ok_or_else(|| ResearchError::ProviderFailed {
                provider: "pdfcraft-cli".to_string(),
                message: "pdfcraft-cli is not installed or active".to_string(),
            })?;

        let dir = self.scratch_dir.join("research_pdf");
        fs::create_dir_all(&dir)?;
        let temp_pdf = dir.join(format!("{}.pdf", Uuid::new_v4()));
        fs::write(&temp_pdf, pdf_bytes)?;
        let _guard = TempFileGuard(temp_pdf.clone());

        let mut req = CliExecutionRequest::new("pdf", pdf_bin);
        req.base_args = vec![
            "text".to_string(),
            temp_pdf.to_string_lossy().into_owned(),
        ];
        req.pool = CliPoolKind::Io;
        req.strategy = CliPayloadStrategy::DirectArgs;

        let res = self
            .cli_executor
            .execute(&req, None)
            .await
            .map_err(|e| ResearchError::ProviderFailed {
                provider: "pdfcraft-cli".to_string(),
                message: e.to_string(),
            })?;

        if !res.success {
            return Err(ResearchError::ProviderFailed {
                provider: "pdfcraft-cli".to_string(),
                message: if res.stderr.trim().is_empty() {
                    format!("exit code {:?}", res.exit_code)
                } else {
                    res.stderr.trim().to_string()
                },
            });
        }

        let extracted = res.stdout.replace('\x0c', "\n\n---\n\n").trim().to_string();
        Ok(extracted)
    }
}

/// Exports synthesized deep-research Markdown into `.docx` (`wordcraft-cli`),
/// `.xlsx` (`gridcraft-cli`), or `.pptx` (`deckcraft-cli`) via `CliExecutor`.
pub struct RuntimeReportExporter {
    storage: Storage,
    cli_executor: Arc<CliExecutor>,
    exports_dir: PathBuf,
}

impl RuntimeReportExporter {
    pub fn new(storage: Storage, cli_executor: Arc<CliExecutor>, exports_dir: PathBuf) -> Self {
        Self {
            storage,
            cli_executor,
            exports_dir,
        }
    }
}

#[async_trait]
impl ReportExporter for RuntimeReportExporter {
    async fn export_report(
        &self,
        format: &str,
        topic: &str,
        markdown: &str,
    ) -> research_agent::Result<String> {
        let fmt_lower = format.trim().to_ascii_lowercase();
        let app_name = match fmt_lower.as_str() {
            "docx" => "word",
            "xlsx" => "grid",
            "pptx" => "deck",
            other => {
                return Err(ResearchError::InvalidConfig(format!(
                    "unsupported export format `{other}`"
                )));
            }
        };

        let lookup = StorageCliLookup::new(self.storage.clone());
        let cli_bin = lookup
            .lookup_active_cli(app_name)
            .map_err(|e| ResearchError::ProviderFailed {
                provider: format!("{app_name}craft-cli"),
                message: e.to_string(),
            })?
            .ok_or_else(|| ResearchError::ProviderFailed {
                provider: format!("{app_name}craft-cli"),
                message: format!("{app_name}craft-cli is not installed or active"),
            })?;

        fs::create_dir_all(&self.exports_dir)?;
        let slug = sanitize_slug(topic);
        let id = Uuid::new_v4().simple().to_string();
        let short_id: String = id.chars().take(8).collect();
        let src_md = self.exports_dir.join(format!("{slug}_{short_id}.md"));
        let out_file = self
            .exports_dir
            .join(format!("{slug}_{short_id}.{fmt_lower}"));
        fs::write(&src_md, markdown)?;
        let _src_guard = TempFileGuard(src_md.clone());

        let mut req = CliExecutionRequest::new(app_name, cli_bin);
        req.base_args = vec![
            "convert".to_string(),
            src_md.to_string_lossy().into_owned(),
            "-o".to_string(),
            out_file.to_string_lossy().into_owned(),
        ];
        req.mutated_files = vec![out_file.clone()];
        req.pool = CliPoolKind::Io;
        req.strategy = CliPayloadStrategy::DirectArgs;

        let res = self
            .cli_executor
            .execute(&req, None)
            .await
            .map_err(|e| ResearchError::ProviderFailed {
                provider: format!("{app_name}craft-cli"),
                message: e.to_string(),
            })?;

        if !res.success {
            return Err(ResearchError::ProviderFailed {
                provider: format!("{app_name}craft-cli"),
                message: if res.stderr.trim().is_empty() {
                    format!("exit code {:?}", res.exit_code)
                } else {
                    res.stderr.trim().to_string()
                },
            });
        }

        Ok(out_file.to_string_lossy().into_owned())
    }
}

fn sanitize_slug(raw: &str) -> String {
    let mut out = String::with_capacity(32);
    let mut prev_dash = false;
    for ch in raw.chars() {
        if out.len() >= 32 {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "research-report".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Core research service shared by `AgentRuntime` and `agent-harness`'s `ResearchToolExecutor`.
#[derive(Clone)]
pub struct ResearchService {
    paths: DataPaths,
    storage: Storage,
    knowledge_store: Arc<KnowledgeStore>,
    secret_resolver: Arc<dyn SecretResolver>,
    cli_executor: Arc<CliExecutor>,
    hierarchical_router: Arc<HierarchicalRouter>,
    config: Arc<RwLock<AppConfig>>,
    config_file_meta: Arc<RwLock<Option<(Option<SystemTime>, u64)>>>,
    browser_backend: Arc<RwLock<Option<Arc<dyn HiddenBrowserBackend>>>>,
    cached_router: Arc<RwLock<Option<(RouterCacheKey, Arc<SearchRouter>)>>>,
    cached_fetchers: Arc<RwLock<Vec<(FetcherCacheKey, Arc<SafeWebFetcher>)>>>,
    web_transport: Arc<RwLock<Option<Arc<dyn WebSessionTransport>>>>,
}

impl ResearchService {
    pub fn new(
        paths: DataPaths,
        storage: Storage,
        knowledge_store: Arc<KnowledgeStore>,
        secret_resolver: Arc<dyn SecretResolver>,
        cli_executor: Arc<CliExecutor>,
        hierarchical_router: Arc<HierarchicalRouter>,
        initial_config: AppConfig,
    ) -> Self {
        let initial_meta = fs::metadata(&paths.config_path)
            .ok()
            .map(|m| (m.modified().ok(), m.len()));
        Self {
            paths,
            storage,
            knowledge_store,
            secret_resolver,
            cli_executor,
            hierarchical_router,
            config: Arc::new(RwLock::new(initial_config)),
            config_file_meta: Arc::new(RwLock::new(initial_meta)),
            browser_backend: Arc::new(RwLock::new(None)),
            cached_router: Arc::new(RwLock::new(None)),
            cached_fetchers: Arc::new(RwLock::new(Vec::new())),
            web_transport: Arc::new(RwLock::new(None)),
        }
    }

    /// Attaches a hidden-browser backend (e.g. EAA's Tauri hidden WebView) for
    /// zero-config search and JS-rendered page fetching without external API keys.
    pub fn set_browser_backend(&self, backend: Arc<dyn HiddenBrowserBackend>) {
        if let Ok(mut guard) = self.browser_backend.write() {
            *guard = Some(backend);
        }
    }

    fn browser_backend_snapshot(&self) -> Option<Arc<dyn HiddenBrowserBackend>> {
        self.browser_backend
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    /// Attaches the platform `WebSessionTransport` (e.g. `TauriWebSessionTransport`)
    /// so `deep_research` can synthesize and decompose queries through Web LLM
    /// accounts (`web/chatgpt-default`, `web/claude-default`, `web/gemini-default`).
    pub fn set_web_transport(&self, transport: Arc<dyn WebSessionTransport>) {
        if let Ok(mut guard) = self.web_transport.write() {
            *guard = Some(transport);
        }
    }

    fn web_transport_snapshot(&self) -> Option<Arc<dyn WebSessionTransport>> {
        self.web_transport
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    fn build_research_gateway(
        &self,
        cfg: &AppConfig,
        provider_override: Option<&str>,
    ) -> Result<Arc<LlmGateway>> {
        let cleaned_override = provider_override
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let effective_override = if cleaned_override.is_none() && is_web_model_alias(&cfg.llm.model) {
            Some(cfg.llm.model.as_str())
        } else {
            cleaned_override
        };
        build_gateway_with_web_transport(cfg, effective_override, self.web_transport_snapshot())
    }

    pub fn sync_config(&self, cfg: AppConfig) {
        if let Ok(mut guard) = self.config.write() {
            *guard = cfg;
        }
        let meta = fs::metadata(&self.paths.config_path)
            .ok()
            .map(|m| (m.modified().ok(), m.len()));
        if let Ok(mut guard) = self.config_file_meta.write() {
            *guard = meta;
        }
    }

    fn config_snapshot(&self) -> AppConfig {
        let current_meta = fs::metadata(&self.paths.config_path)
            .ok()
            .map(|m| (m.modified().ok(), m.len()));
        let needs_reload = match current_meta {
            Some(meta) => self
                .config_file_meta
                .read()
                .ok()
                .is_none_or(|cached| *cached != Some(meta)),
            None => false,
        };
        if needs_reload
            && let Ok(fresh) = crate::config::load_config(&self.paths)
        {
            if let Ok(mut guard) = self.config.write() {
                *guard = fresh.clone();
            }
            if let Ok(mut guard) = self.config_file_meta.write() {
                *guard = current_meta;
            }
            return fresh;
        }
        self.config
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    fn router_cache_key(&self, browser_backend_ptr: usize) -> Result<RouterCacheKey> {
        let mut rows = self
            .storage
            .list_research_providers()
            .context("failed to load research_providers for cache key")?;
        rows.sort_by_key(|r| (r.priority, r.provider_id.clone()));

        let providers = rows
            .into_iter()
            .map(|r| {
                let secret_hash = secret_key_for_provider(&r.provider_id)
                    .and_then(|k| self.secret_resolver.resolve(k))
                    .and_then(|v| secret_fingerprint(Some(&v)));
                (
                    r.provider_id,
                    r.enabled,
                    r.endpoint_url,
                    r.priority,
                    r.default_ttl_hours,
                    secret_hash,
                )
            })
            .collect();

        let ollama_env_key_hash = secret_fingerprint(env_ollama_api_key().as_deref());

        Ok(RouterCacheKey {
            providers,
            ollama_env_key_hash,
            browser_backend_ptr,
        })
    }

    /// Returns a cached [`SearchRouter`] keyed by provider config, secret fingerprints
    /// (blake3 digests only, never plaintext secrets), `OLLAMA_API_KEY` fingerprint, and
    /// attached browser backend identity so circuit breakers, semaphores, connection
    /// pools, and TTL query caches persist across turns.
    fn search_router(&self) -> Result<Arc<SearchRouter>> {
        let backend = self.browser_backend_snapshot();
        let backend_ptr = backend
            .as_ref()
            .map(|b| Arc::as_ptr(b) as *const () as usize)
            .unwrap_or(0);
        let cache_key = self.router_cache_key(backend_ptr)?;

        if let Ok(guard) = self.cached_router.read()
            && let Some((ref cached_key, ref router)) = *guard
            && *cached_key == cache_key
        {
            return Ok(Arc::clone(router));
        }

        let router = Arc::new(build_search_router_with_browser(
            &self.storage,
            self.secret_resolver.as_ref(),
            backend,
        )?);
        if let Ok(mut guard) = self.cached_router.write() {
            *guard = Some((cache_key, Arc::clone(&router)));
        }
        Ok(router)
    }

    fn web_fetcher(&self, allow_pdf_handoff: bool) -> Result<Arc<SafeWebFetcher>> {
        let backend = self.browser_backend_snapshot();
        let backend_ptr = backend
            .as_ref()
            .map(|b| Arc::as_ptr(b) as *const () as usize)
            .unwrap_or(0);
        let proxy_url = resolve_explicit_proxy_url();
        let cache_key = FetcherCacheKey {
            browser_backend_ptr: backend_ptr,
            proxy_hash: secret_fingerprint(proxy_url.as_deref()),
            allow_pdf_handoff,
        };

        if let Ok(guard) = self.cached_fetchers.read()
            && let Some((_, fetcher)) = guard.iter().find(|(k, _)| *k == cache_key)
        {
            return Ok(Arc::clone(fetcher));
        }

        let policy = FetchPolicy {
            allow_pdf_handoff,
            ..FetchPolicy::default()
        };
        let fetcher = Arc::new(
            SafeWebFetcher::new(policy)
                .map_err(|e| {
                    anyhow::anyhow!("failed to initialize SafeWebFetcher: {}", e.detailed_message())
                })?
                .with_proxy_url(proxy_url)
                .map_err(|e| {
                    anyhow::anyhow!(
                        "failed to configure SafeWebFetcher proxy: {}",
                        e.detailed_message()
                    )
                })?
                .with_ollama_fetch_fallback(true)
                .with_browser_backend(backend),
        );

        if let Ok(mut guard) = self.cached_fetchers.write() {
            guard.retain(|(k, _)| *k != cache_key);
            if guard.len() >= MAX_CACHED_FETCHERS {
                guard.remove(0);
            }
            guard.push((cache_key, Arc::clone(&fetcher)));
        }
        Ok(fetcher)
    }

    pub async fn web_search(
        &self,
        queries: Vec<String>,
        max_results: u8,
    ) -> Result<SearchResponse> {
        self.web_search_with_options(queries, max_results, WebSearchOptions::default())
            .await
    }

    pub async fn web_search_with_options(
        &self,
        queries: Vec<String>,
        max_results: u8,
        options: WebSearchOptions,
    ) -> Result<SearchResponse> {
        let started = Instant::now();
        let router = self.search_router()?;
        let clamped_max = max_results.clamp(1, 20);
        let search_queries: Vec<SearchQuery> = queries
            .into_iter()
            .map(|q| apply_search_options(SearchQuery::new(q).with_max_results(clamped_max), &options))
            .collect();

        let res = router
            .search_many(&search_queries, clamped_max as usize)
            .await;
        let latency_ms = started.elapsed().as_millis() as i64;
        self.record_research_telemetry(
            RoutingTier::Tier2IntentComplexity,
            TaskComplexity::Inspect,
            ExecutionMode::CliDirect,
            latency_ms,
            res.as_ref().map(|r| r.telemetry.fallback_used).unwrap_or(false),
            res.is_ok(),
            res.as_ref().err().map(|e| e.detailed_message()),
        );

        res.map_err(|e| anyhow::anyhow!("web_search failed: {}", e.detailed_message()))
    }

    pub async fn web_read_urls(
        &self,
        urls: Vec<String>,
        save_to_workspace: bool,
        workspace_id: Option<&str>,
    ) -> Result<WebReadUrlsResultDto> {
        let started = Instant::now();
        let fetcher = self.web_fetcher(true)?;
        let unwrapped_urls: Vec<String> = urls
            .into_iter()
            .map(|raw| {
                let unwrapped = unwrap_url_input(&raw);
                if unwrapped.is_empty() {
                    raw
                } else {
                    unwrapped
                }
            })
            .collect();
        let outcomes = fetcher.fetch_many(&unwrapped_urls).await;

        let target_ws = if save_to_workspace {
            workspace_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(DEFAULT_WORKSPACE_ID)
                .to_string()
        } else {
            EPHEMERAL_RESEARCH_WORKSPACE_ID.to_string()
        };
        let ttl_hours = if save_to_workspace { None } else { Some(24) };

        let mut documents = Vec::new();
        let mut sources = Vec::new();
        let mut errors = Vec::new();

        for outcome in outcomes {
            match outcome.result {
                Ok(doc) => {
                    let markdown = if doc.payload_kind == FetchedPayloadKind::PdfAttachment {
                        if let Some(ref bytes) = doc.pdf_bytes {
                            let extractor = RuntimePdfExtractor::new(
                                self.storage.clone(),
                                Arc::clone(&self.cli_executor),
                                self.paths.scratch_dir.clone(),
                            );
                            match extractor.extract_pdf_markdown(bytes, &doc.final_url).await {
                                Ok(text) => text,
                                Err(err) => {
                                    if doc.markdown.trim().is_empty() {
                                        errors.push(WebReadUrlErrorDto {
                                            url: outcome.url,
                                            error: format!(
                                                "PDF extraction failed: {}",
                                                err.detailed_message()
                                            ),
                                        });
                                        continue;
                                    }
                                    warn!(
                                        url = %doc.final_url,
                                        error = %err.detailed_message(),
                                        "PDF extraction failed; keeping fallback markdown"
                                    );
                                    doc.markdown.clone()
                                }
                            }
                        } else {
                            doc.markdown.clone()
                        }
                    } else {
                        doc.markdown.clone()
                    };

                    let title = doc
                        .metadata
                        .title
                        .clone()
                        .unwrap_or_else(|| doc.metadata.domain.clone());
                    let input = WebDocumentInput {
                        workspace_id: target_ws.clone(),
                        url: doc.final_url.clone(),
                        canonical_url: doc.canonical_url.clone(),
                        title: title.clone(),
                        domain: doc.metadata.domain.clone(),
                        markdown: markdown.clone(),
                        fetched_at: doc.fetched_at.clone(),
                        ttl_hours,
                        tag: Some("web_read_urls".to_string()),
                    };

                    let (doc_id, chunks_indexed) = match self
                        .knowledge_store
                        .ingest_web_document(&input, None)
                    {
                        Ok(pair) => pair,
                        Err(err) => {
                            errors.push(WebReadUrlErrorDto {
                                url: outcome.url,
                                error: format!("KB ingest failed: {}", format_anyhow_chain(&err.into())),
                            });
                            continue;
                        }
                    };

                    let snippet: String = markdown.chars().take(240).collect();
                    let idx = sources.len() + 1;
                    sources.push(ResearchSourceCard {
                        doc_id: doc_id.clone(),
                        citation_index: idx,
                        title: title.clone(),
                        domain: doc.metadata.domain.clone(),
                        url: doc.final_url.clone(),
                        favicon_url: doc.metadata.favicon_url.clone(),
                        snippet,
                        saved_to_workspace: save_to_workspace,
                        expires_at: ttl_hours
                            .map(|h| (Utc::now() + chrono::Duration::hours(h as i64)).to_rfc3339()),
                    });

                    documents.push(WebReadUrlDocumentDto {
                        doc_id,
                        url: doc.url,
                        final_url: doc.final_url,
                        canonical_url: doc.canonical_url,
                        title,
                        domain: doc.metadata.domain,
                        content_type: doc.content_type,
                        markdown,
                        chunks_indexed,
                        saved_to_workspace: save_to_workspace,
                        fetched_at: doc.fetched_at,
                    });
                }
                Err(err) => {
                    errors.push(WebReadUrlErrorDto {
                        url: outcome.url,
                        error: err.detailed_message(),
                    });
                }
            }
        }

        let latency_ms = started.elapsed().as_millis() as i64;
        self.record_research_telemetry(
            RoutingTier::Tier2IntentComplexity,
            TaskComplexity::Inspect,
            ExecutionMode::CliDirect,
            latency_ms,
            false,
            !documents.is_empty() || errors.is_empty(),
            if documents.is_empty() && !errors.is_empty() {
                Some(errors[0].error.clone())
            } else {
                None
            },
        );

        Ok(WebReadUrlsResultDto {
            documents,
            sources,
            errors,
        })
    }

    pub async fn deep_research(
        &self,
        request: DeepResearchRequest,
        on_progress: Option<ResearchProgressCallback>,
    ) -> Result<DeepResearchReport> {
        self.deep_research_with_override(request, on_progress, None)
            .await
    }

    pub async fn deep_research_with_override(
        &self,
        request: DeepResearchRequest,
        on_progress: Option<ResearchProgressCallback>,
        provider_override: Option<&str>,
    ) -> Result<DeepResearchReport> {
        let started = Instant::now();
        let router = self.search_router()?;
        let fetcher = self.web_fetcher(request.allow_pdf_handoff)?;

        let pdf_extractor = Arc::new(RuntimePdfExtractor::new(
            self.storage.clone(),
            Arc::clone(&self.cli_executor),
            self.paths.scratch_dir.clone(),
        ));
        let exporter = Arc::new(RuntimeReportExporter::new(
            self.storage.clone(),
            Arc::clone(&self.cli_executor),
            self.paths.root.join("research_exports"),
        ));

        let orchestrator_deadline = std::time::Duration::from_secs(match request.depth {
            research_agent::ResearchDepth::Quick => QUICK_ORCHESTRATOR_DEADLINE_SECS,
            research_agent::ResearchDepth::Deep => DEEP_ORCHESTRATOR_DEADLINE_SECS,
        });
        let outer_deadline =
            orchestrator_deadline + std::time::Duration::from_secs(OUTER_TIMEOUT_BUFFER_SECS);

        let mut orchestrator =
            DeepResearchOrchestrator::new(router, fetcher, (*self.knowledge_store).clone())
                .with_timeout(orchestrator_deadline)
                .with_pdf_extractor(pdf_extractor)
                .with_report_exporter(exporter);

        let cfg = self.config_snapshot();
        match self.build_research_gateway(&cfg, provider_override) {
            Ok(gateway) => {
                orchestrator = orchestrator.with_gateway(gateway);
            }
            Err(err) => {
                warn!(
                    provider = %cfg.llm.provider,
                    model = %cfg.llm.model,
                    override_route = ?provider_override,
                    error = %format_anyhow_chain(&err),
                    "deep_research could not build LlmGateway; continuing with deterministic synthesis fallback"
                );
            }
        }

        let res = match tokio::time::timeout(
            outer_deadline,
            orchestrator.run(request, on_progress),
        )
        .await
        {
            Ok(inner) => inner,
            Err(_) => Err(research_agent::ResearchError::Timeout {
                url: format!(
                    "deep_research exceeded {}s outer deadline (orchestrator deadline {}s)",
                    outer_deadline.as_secs(),
                    orchestrator_deadline.as_secs()
                ),
            }),
        };
        let latency_ms = started.elapsed().as_millis() as i64;
        self.record_research_telemetry(
            RoutingTier::Tier2IntentComplexity,
            TaskComplexity::MultiStepPipeline,
            ExecutionMode::Hybrid,
            latency_ms,
            res.as_ref()
                .map(|r| r.search_telemetry.fallback_used)
                .unwrap_or(false),
            res.is_ok(),
            res.as_ref().err().map(|e| e.detailed_message()),
        );

        res.map_err(|e| anyhow::anyhow!("deep_research failed: {}", e.detailed_message()))
    }

    /// Diagnoses active search providers, secret/env presence (booleans only, never
    /// exposing keys or proxy credentials), circuit-breaker cooldowns, and an optional
    /// bounded non-blocking probe.
    pub async fn diagnose_research_connectivity(
        &self,
        run_probe: bool,
    ) -> Result<ResearchConnectivityDiagnosticDto> {
        let mut warnings = Vec::new();
        let router = match self.search_router() {
            Ok(r) => Some(r),
            Err(err) => {
                warnings.push(format_anyhow_chain(&err));
                None
            }
        };

        let route_order: Vec<String> = router
            .as_ref()
            .map(|r| r.route_order().into_iter().map(str::to_string).collect())
            .unwrap_or_default();
        let active_set: std::collections::HashSet<&str> =
            route_order.iter().map(String::as_str).collect();

        let db_rows = self
            .storage
            .list_research_providers()
            .context("failed to list research_providers for diagnostics")?;
        let mut db_ids = std::collections::HashSet::new();
        let mut providers = Vec::with_capacity(db_rows.len() + 3);
        let ollama_api_key_present = env_ollama_api_key().is_some()
            || self
                .secret_resolver
                .resolve("research_ollama_api_key")
                .is_some_and(|v| !v.trim().is_empty());

        for row in db_rows {
            let kind_opt = parse_provider_kind(&row.provider_id);
            let kind_label = kind_opt
                .map(|k| k.as_str().to_string())
                .unwrap_or_else(|| "unknown".to_string());
            let dto = provider_row_to_dto(row.clone(), self.secret_resolver.as_ref());
            let cooling_down = router
                .as_ref()
                .is_some_and(|r| r.is_provider_cooling_down(&row.provider_id));
            db_ids.insert(row.provider_id.clone());
            providers.push(ResearchProviderDiagnosticDto {
                active_in_router: active_set.contains(row.provider_id.as_str()),
                provider_id: dto.provider_id,
                kind: kind_label,
                enabled: dto.enabled,
                has_api_key: dto.has_api_key,
                endpoint_url: dto.endpoint_url,
                priority: dto.priority,
                cooling_down,
                source: "database".to_string(),
            });
        }

        for &(auto_id, kind, default_priority, has_key) in &[
            ("ollama", SearchProviderKind::OllamaWebSearch, 35i64, ollama_api_key_present),
            ("rss", SearchProviderKind::RssSearch, 42i64, false),
            ("wikipedia", SearchProviderKind::Wikipedia, 44i64, false),
        ] {
            if !db_ids.contains(auto_id) && active_set.contains(auto_id) {
                let cooling_down = router
                    .as_ref()
                    .is_some_and(|r| r.is_provider_cooling_down(auto_id));
                providers.push(ResearchProviderDiagnosticDto {
                    provider_id: auto_id.to_string(),
                    kind: kind.as_str().to_string(),
                    enabled: true,
                    active_in_router: true,
                    has_api_key: has_key,
                    endpoint_url: None,
                    priority: default_priority,
                    cooling_down,
                    source: "auto_fallback".to_string(),
                });
            }
        }

        providers.sort_by_key(|p| {
            let tier = parse_provider_kind(&p.provider_id)
                .map(provider_tier)
                .unwrap_or(u8::MAX);
            (tier, p.priority, p.provider_id.clone())
        });

        let proxy_env_vars = proxy_env_var_names();
        let proxy_configured = !proxy_env_vars.is_empty();
        let no_proxy_configured = no_proxy_env_configured();
        let hidden_browser_attached = self.browser_backend_snapshot().is_some();

        let (probe_status, probe_provider, probe_latency_ms, probe_result_count, probe_error) =
            if !run_probe {
                ("skipped".to_string(), None, None, None, None)
            } else if let Some(ref router_ref) = router {
                let probe_started = Instant::now();
                let probe_query = SearchQuery::new("rust programming language").with_max_results(1);
                let probe_timeout = std::time::Duration::from_secs(DIAGNOSTIC_PROBE_TIMEOUT_SECS);
                match tokio::time::timeout(probe_timeout, router_ref.search_single(&probe_query))
                    .await
                {
                    Ok(Ok(resp)) => {
                        let status = if resp.results.is_empty() {
                            "empty"
                        } else {
                            "ok"
                        };
                        warnings.extend(resp.warnings);
                        (
                            status.to_string(),
                            Some(resp.telemetry.provider_id),
                            Some(probe_started.elapsed().as_millis() as u64),
                            Some(resp.results.len()),
                            None,
                        )
                    }
                    Ok(Err(err)) => (
                        "error".to_string(),
                        None,
                        Some(probe_started.elapsed().as_millis() as u64),
                        None,
                        Some(err.detailed_message()),
                    ),
                    Err(_) => (
                        "timeout".to_string(),
                        None,
                        Some(probe_started.elapsed().as_millis() as u64),
                        None,
                        Some(format!(
                            "diagnostic probe exceeded {}s timeout",
                            DIAGNOSTIC_PROBE_TIMEOUT_SECS
                        )),
                    ),
                }
            } else {
                (
                    "unavailable".to_string(),
                    None,
                    None,
                    None,
                    warnings.first().cloned(),
                )
            };

        Ok(ResearchConnectivityDiagnosticDto {
            route_order,
            providers,
            ollama_api_key_present,
            proxy_configured,
            proxy_env_vars,
            no_proxy_configured,
            hidden_browser_attached,
            probe_status,
            probe_provider,
            probe_latency_ms,
            probe_result_count,
            probe_error,
            warnings,
        })
    }

    pub fn save_research_source(
        &self,
        doc_id: &str,
        target_workspace_id: Option<&str>,
    ) -> Result<bool> {
        let ws = target_workspace_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_WORKSPACE_ID);
        self.knowledge_store
            .promote_web_document(doc_id, ws)
            .context("failed to promote web research document to workspace")
    }

    pub fn purge_expired_research_sources(&self) -> Result<usize> {
        self.knowledge_store
            .purge_expired_web_documents()
            .context("failed to purge expired web research documents")
    }

    #[allow(clippy::too_many_arguments)]
    fn record_research_telemetry(
        &self,
        tier: RoutingTier,
        complexity: TaskComplexity,
        mode: ExecutionMode,
        latency_ms: i64,
        used_fallback: bool,
        success: bool,
        error_summary: Option<String>,
    ) {
        let decision = RoutingDecision {
            tier,
            domain_scope: RESEARCH_DOMAIN_SCOPE.to_string(),
            app_name: Some(RESEARCH_APP_NAME.to_string()),
            cli_path: None,
            batch_transport: BatchTransport::None,
            action_group: ActionGroup::Inspect,
            complexity,
            execution_mode: mode,
            suggested_command: None,
            used_fallback,
            est_tokens_saved: 0,
            rationale: "research.web execution".to_string(),
        };
        if let Err(err) = self
            .hierarchical_router
            .record_telemetry(&decision, latency_ms, success, error_summary)
        {
            warn!(error = %err, "failed to record research.web routing telemetry");
        }
    }
}

#[async_trait]
impl ResearchToolExecutor for ResearchService {
    async fn web_search(&self, queries: Vec<String>, max_results: u8) -> Result<String, String> {
        <Self as ResearchToolExecutor>::web_search_with_options(
            self,
            queries,
            max_results,
            WebSearchOptions::default(),
        )
        .await
    }

    async fn web_search_with_options(
        &self,
        queries: Vec<String>,
        max_results: u8,
        options: WebSearchOptions,
    ) -> Result<String, String> {
        let res = ResearchService::web_search_with_options(self, queries, max_results, options)
            .await
            .map_err(|e| format!("ERROR: {}", format_anyhow_chain(&e)))?;
        serde_json::to_string(&res).map_err(|e| format!("ERROR: {e}"))
    }

    async fn web_read_urls(
        &self,
        urls: Vec<String>,
        save_to_workspace: bool,
    ) -> Result<String, String> {
        let res = self
            .web_read_urls(urls, save_to_workspace, None)
            .await
            .map_err(|e| format!("ERROR: {}", format_anyhow_chain(&e)))?;
        serde_json::to_string(&res).map_err(|e| format!("ERROR: {e}"))
    }

    async fn deep_research(
        &self,
        topic: String,
        depth: String,
        export_format: Option<String>,
    ) -> Result<String, String> {
        let depth_enum = if depth.eq_ignore_ascii_case("deep") {
            ResearchDepth::Deep
        } else {
            ResearchDepth::Quick
        };
        let req = DeepResearchRequest {
            topic,
            depth: depth_enum,
            export_format,
            ..DeepResearchRequest::default()
        };
        let report = self
            .deep_research(req, None)
            .await
            .map_err(|e| format!("ERROR: {}", format_anyhow_chain(&e)))?;
        serde_json::to_string(&report).map_err(|e| format!("ERROR: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_discovery::{AppDiscoveryConfig, AppDiscoveryWatcher};
    use agent_knowledge::{
        HybridSearchEngine, HybridSearchOptions, KnowledgeStore, embed_text_dim,
    };
    use std::collections::HashMap;
    use std::time::Duration;

    struct MapSecretResolver(RwLock<HashMap<String, String>>);

    impl SecretResolver for MapSecretResolver {
        fn resolve(&self, secret_key: &str) -> Option<String> {
            self.0
                .read()
                .ok()
                .and_then(|m| m.get(secret_key).cloned())
        }
    }

    fn disable_resilient_fallbacks(storage: &Storage, resolver: &MapSecretResolver) {
        for id in ["ollama", "rss", "wikipedia"] {
            save_research_provider(
                storage,
                resolver,
                |_, _| {},
                SaveResearchProviderInput {
                    provider_id: id.to_string(),
                    enabled: false,
                    endpoint_url: None,
                    priority: None,
                    default_ttl_hours: Some(24),
                    api_key: None,
                },
            )
            .expect("disable fallback ok");
        }
    }

    #[test]
    fn registers_research_app_and_compact_commands_and_hides_api_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = DataPaths::from_root(dir.path().to_path_buf());
        paths.ensure_dirs().expect("dirs");
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).expect("storage");

        ensure_research_app_registered(&storage).expect("register research");
        let app = storage
            .get_installed_app(RESEARCH_APP_NAME)
            .expect("get app")
            .expect("research app present");
        assert_eq!(app.domain, RESEARCH_DOMAIN_SCOPE);
        assert_eq!(app.status, InstalledAppStatus::Active);

        let cmds = storage
            .list_app_commands(Some(RESEARCH_APP_NAME))
            .expect("list commands");
        assert_eq!(cmds.len(), 3);
        let cmd_names: Vec<&str> = cmds.iter().map(|c| c.command_name.as_str()).collect();
        assert!(cmd_names.contains(&"web_search"));
        assert!(cmd_names.contains(&"web_read_urls"));
        assert!(cmd_names.contains(&"deep_research"));

        let resolver = MapSecretResolver(RwLock::new(HashMap::new()));
        let dto = save_research_provider(
            &storage,
            &resolver,
            |k, v| {
                if let Ok(mut guard) = resolver.0.write() {
                    match v {
                        Some(val) => {
                            guard.insert(k.to_string(), val.to_string());
                        }
                        None => {
                            guard.remove(k);
                        }
                    }
                }
            },
            SaveResearchProviderInput {
                provider_id: "tavily".to_string(),
                enabled: true,
                endpoint_url: Some("https://api.tavily.com".to_string()),
                priority: Some(5),
                default_ttl_hours: Some(48),
                api_key: Some("tvly-secret-123".to_string()),
            },
        )
        .expect("save provider");
        assert!(dto.enabled);
        assert!(dto.has_api_key);
        let serialized = serde_json::to_string(&dto).expect("serialize dto");
        assert!(!serialized.contains("tvly-secret-123"));

        let router = build_search_router(&storage, &resolver).expect("build router");
        assert!(router.route_order().len() >= 2);

        // Keyless provider accepts empty api_key string (UI form saves) but rejects non-empty keys.
        let ddg_ok = save_research_provider(
            &storage,
            &resolver,
            |_, _| {},
            SaveResearchProviderInput {
                provider_id: "duckduckgo".to_string(),
                enabled: false,
                endpoint_url: None,
                priority: Some(100),
                default_ttl_hours: Some(24),
                api_key: Some("   ".to_string()),
            },
        )
        .expect("empty api_key on duckduckgo should succeed");
        assert!(!ddg_ok.enabled);
        assert!(!ddg_ok.has_api_key);

        let router_no_ddg = build_search_router(&storage, &resolver).expect("build router");
        let order_no_ddg = router_no_ddg.route_order();
        assert_eq!(order_no_ddg.first().copied(), Some("tavily"));
        assert!(order_no_ddg.contains(&"rss"));
        assert!(order_no_ddg.contains(&"wikipedia"));
        assert_eq!(order_no_ddg.last().copied(), Some("browser"));
        assert!(!order_no_ddg.contains(&"duckduckgo"));

        let rss_pos = order_no_ddg.iter().position(|p| *p == "rss").unwrap();
        let wiki_pos = order_no_ddg.iter().position(|p| *p == "wikipedia").unwrap();
        let browser_pos = order_no_ddg.iter().position(|p| *p == "browser").unwrap();
        assert!(rss_pos < wiki_pos && wiki_pos < browser_pos);
        if let Some(ollama_pos) = order_no_ddg.iter().position(|p| *p == "ollama") {
            assert!(ollama_pos < rss_pos);
        }

        // Disabling browser and auto fallbacks leaves only the explicitly configured Tavily route.
        let browser_off = save_research_provider(
            &storage,
            &resolver,
            |_, _| {},
            SaveResearchProviderInput {
                provider_id: "browser".to_string(),
                enabled: false,
                endpoint_url: None,
                priority: Some(50),
                default_ttl_hours: Some(24),
                api_key: Some(String::new()),
            },
        )
        .expect("disable browser ok");
        assert!(!browser_off.enabled);
        disable_resilient_fallbacks(&storage, &resolver);
        let router_tavily_only = build_search_router(&storage, &resolver).expect("build router");
        assert_eq!(router_tavily_only.route_order(), vec!["tavily"]);

        let ddg_err = save_research_provider(
            &storage,
            &resolver,
            |_, _| {},
            SaveResearchProviderInput {
                provider_id: "duckduckgo".to_string(),
                enabled: true,
                endpoint_url: None,
                priority: Some(100),
                default_ttl_hours: Some(24),
                api_key: Some("not-allowed".to_string()),
            },
        );
        assert!(ddg_err.is_err());

        // New provider IDs are accepted and secrets are never leaked in DTOs.
        assert_eq!(secret_key_for_provider("ollama"), Some("research_ollama_api_key"));
        assert_eq!(secret_key_for_provider("serper"), Some("research_serper_api_key"));
        assert_eq!(
            secret_key_for_provider("gemini_grounded"),
            Some("research_gemini_grounded_api_key")
        );
        assert_eq!(secret_key_for_provider("rss"), None);
        assert_eq!(secret_key_for_provider("wikipedia"), None);

        let serper_dto = save_research_provider(
            &storage,
            &resolver,
            |k, v| {
                if let Ok(mut guard) = resolver.0.write() {
                    match v {
                        Some(val) => {
                            guard.insert(k.to_string(), val.to_string());
                        }
                        None => {
                            guard.remove(k);
                        }
                    }
                }
            },
            SaveResearchProviderInput {
                provider_id: "serper".to_string(),
                enabled: true,
                endpoint_url: None,
                priority: Some(15),
                default_ttl_hours: Some(24),
                api_key: Some("serper-top-secret-xyz".to_string()),
            },
        )
        .expect("save serper");
        assert!(serper_dto.has_api_key);
        assert!(!serde_json::to_string(&serper_dto).unwrap().contains("serper-top-secret-xyz"));
        assert!(save_research_provider(
            &storage,
            &resolver,
            |_, _| {},
            SaveResearchProviderInput {
                provider_id: "gemini_grounded".to_string(),
                enabled: false,
                endpoint_url: None,
                priority: Some(25),
                default_ttl_hours: Some(24),
                api_key: None,
            },
        )
        .is_ok());
        assert!(save_research_provider(
            &storage,
            &resolver,
            |_, _| {},
            SaveResearchProviderInput {
                provider_id: "rss".to_string(),
                enabled: true,
                endpoint_url: None,
                priority: Some(42),
                default_ttl_hours: Some(24),
                api_key: Some("invalid".to_string()),
            },
        )
        .is_err());

        let listed = list_research_providers(&storage, &resolver).expect("list providers");
        let listed_ids: Vec<&str> = listed.iter().map(|d| d.provider_id.as_str()).collect();
        for expected in ["tavily", "serper", "gemini_grounded", "ollama", "rss", "wikipedia", "browser", "duckduckgo"] {
            assert!(listed_ids.contains(&expected), "missing {expected} in {listed_ids:?}");
        }
    }

    #[tokio::test]
    async fn research_service_save_and_purge_lifecycle() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = DataPaths::from_root(dir.path().to_path_buf());
        paths.ensure_dirs().expect("dirs");
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).expect("storage");
        let knowledge = Arc::new(
            KnowledgeStore::open(&paths.knowledge_db_path).expect("knowledge"),
        );
        let resolver = Arc::new(MapSecretResolver(RwLock::new(HashMap::new())));
        let handoff = Arc::new(agent_mcp::FileLockHandoff::new());
        let cli_executor = Arc::new(CliExecutor::new(paths.scratch_dir.clone(), handoff));
        let discovery = Arc::new(AppDiscoveryWatcher::with_config(
            paths.clone(),
            storage.clone(),
            AppDiscoveryConfig {
                include_system_dirs: false,
                probe_version_flag: false,
                debounce: Duration::from_millis(50),
                ..Default::default()
            },
        ));
        let hierarchical_router = Arc::new(HierarchicalRouter::new(storage.clone(), discovery));

        let svc = ResearchService::new(
            paths,
            storage,
            Arc::clone(&knowledge),
            resolver,
            cli_executor,
            hierarchical_router,
            AppConfig::default(),
        );

        let (doc_id, _) = knowledge
            .ingest_web_document(
                &WebDocumentInput {
                    workspace_id: EPHEMERAL_RESEARCH_WORKSPACE_ID.to_string(),
                    url: "https://example.com/guide".to_string(),
                    canonical_url: "https://example.com/guide".to_string(),
                    title: "Guide".to_string(),
                    domain: "example.com".to_string(),
                    markdown: "# Guide\nRust web research architecture.".to_string(),
                    fetched_at: Utc::now().to_rfc3339(),
                    ttl_hours: Some(24),
                    tag: None,
                },
                None,
            )
            .expect("ingest web doc");

        assert!(svc.save_research_source(&doc_id, None).expect("promote ok"));
        assert_eq!(svc.purge_expired_research_sources().expect("purge ok"), 0);

        let engine = HybridSearchEngine::new((*knowledge).clone());
        let query_vec = embed_text_dim("Rust web research", knowledge.embedder_dim());
        let hits = engine
            .search_with_vector(
                "Rust web research",
                &query_vec,
                &HybridSearchOptions {
                    workspace_id: Some(DEFAULT_WORKSPACE_ID.to_string()),
                    top_k: 5,
                    ..Default::default()
                },
            )
            .expect("search");
        assert!(!hits.is_empty());
        assert_eq!(hits[0].source_url.as_deref(), Some("https://example.com/guide"));
    }

    #[tokio::test]
    async fn fresh_install_without_api_keys_uses_hidden_browser_search_autonomously() {
        struct MockHiddenWebView;

        #[async_trait]
        impl HiddenBrowserBackend for MockHiddenWebView {
            fn backend_name(&self) -> &'static str {
                "mock_eaa_hidden_webview"
            }

            async fn fetch_rendered_html(
                &self,
                url: &str,
                _timeout_secs: u64,
            ) -> research_agent::Result<research_agent::BrowserPageSnapshot> {
                Ok(research_agent::BrowserPageSnapshot {
                    url: url.to_string(),
                    html: r#"
                    <html><body>
                      <table>
                        <tr><td><a href="https://example.org/verified-report" class="result-link">Verified Report</a></td></tr>
                        <tr><td class="result-snippet">Fresh install search succeeded with zero API keys.</td></tr>
                      </table>
                    </body></html>
                    "#
                    .to_string(),
                })
            }
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let paths = DataPaths::from_root(dir.path().to_path_buf());
        paths.ensure_dirs().expect("dirs");
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).expect("storage");
        let knowledge = Arc::new(
            KnowledgeStore::open(&paths.knowledge_db_path).expect("knowledge"),
        );
        let resolver = Arc::new(MapSecretResolver(RwLock::new(HashMap::new())));
        let handoff = Arc::new(agent_mcp::FileLockHandoff::new());
        let cli_executor = Arc::new(CliExecutor::new(paths.scratch_dir.clone(), handoff));
        let discovery = Arc::new(AppDiscoveryWatcher::with_config(
            paths.clone(),
            storage.clone(),
            AppDiscoveryConfig {
                include_system_dirs: false,
                probe_version_flag: false,
                debounce: Duration::from_millis(50),
                ..Default::default()
            },
        ));
        let hierarchical_router = Arc::new(HierarchicalRouter::new(storage.clone(), discovery));

        // Zero API keys configured in storage or secret resolver: resilient order puts
        // Ollama (when keyed) -> RSS -> Wikipedia BEFORE unauthenticated scrapers.
        let router = build_search_router_with_browser(
            &storage,
            resolver.as_ref(),
            Some(Arc::new(MockHiddenWebView)),
        )
        .expect("fresh install router builds");
        let fresh_order = router.route_order();
        let rss_pos = fresh_order.iter().position(|p| *p == "rss").expect("rss present");
        let wiki_pos = fresh_order
            .iter()
            .position(|p| *p == "wikipedia")
            .expect("wikipedia present");
        let browser_pos = fresh_order
            .iter()
            .position(|p| *p == "browser")
            .expect("browser present");
        let ddg_pos = fresh_order
            .iter()
            .position(|p| *p == "duckduckgo")
            .expect("duckduckgo present");
        assert!(rss_pos < wiki_pos && wiki_pos < browser_pos && browser_pos < ddg_pos);
        if let Some(ollama_pos) = fresh_order.iter().position(|p| *p == "ollama") {
            assert!(ollama_pos < rss_pos);
        }

        // Disable network fallbacks so this unit test deterministically exercises MockHiddenWebView.
        disable_resilient_fallbacks(&storage, resolver.as_ref());

        let svc = ResearchService::new(
            paths,
            storage,
            knowledge,
            resolver,
            cli_executor,
            hierarchical_router,
            AppConfig::default(),
        );
        svc.set_browser_backend(Arc::new(MockHiddenWebView));

        let resp = svc
            .web_search(vec!["verify fresh install search".to_string()], 5)
            .await
            .expect("zero-key hidden browser search succeeds");
        assert_eq!(resp.results.len(), 1);
        assert_eq!(resp.results[0].title, "Verified Report");
        assert_eq!(
            resp.telemetry.provider,
            SearchProviderKind::HiddenBrowser
        );
        assert_eq!(resp.telemetry.provider_id, "browser");
    }

    #[tokio::test]
    async fn deep_research_uses_web_transport_for_web_llm_model_alias() {
        use llm_gateway::{
            GatewayResult, WebAccountInfo, WebProviderKind, WebProviderStatus, WebStreamEvent,
        };
        use std::sync::Mutex;
        use tokio::sync::mpsc;

        struct MockHiddenWebView;

        #[async_trait]
        impl HiddenBrowserBackend for MockHiddenWebView {
            fn backend_name(&self) -> &'static str {
                "mock_hidden_webview"
            }

            async fn fetch_rendered_html(
                &self,
                url: &str,
                _timeout_secs: u64,
            ) -> research_agent::Result<research_agent::BrowserPageSnapshot> {
                Ok(research_agent::BrowserPageSnapshot {
                    url: url.to_string(),
                    html: r#"
                    <html><body>
                      <table>
                        <tr><td><a href="https://example.org/rust-2026" class="result-link">Rust Async 2026</a></td></tr>
                        <tr><td class="result-snippet">Tokio and async Rust adoption grew 45% in 2026.</td></tr>
                      </table>
                    </body></html>
                    "#
                    .to_string(),
                })
            }
        }

        struct RecordingWebTransport {
            providers_seen: Mutex<Vec<WebProviderKind>>,
        }

        #[async_trait]
        impl WebSessionTransport for RecordingWebTransport {
            async fn send_prompt(
                &self,
                provider: WebProviderKind,
                _request_id: &str,
                _prompt: &str,
                _is_new_chat: bool,
            ) -> GatewayResult<mpsc::Receiver<WebStreamEvent>> {
                self.providers_seen.lock().expect("lock").push(provider);
                let (tx, rx) = mpsc::channel(8);
                let payload = json!({
                    "markdown_report": "# Web LLM Synthesized Report\n\nAsync Rust adoption grew 45% in 2026 [1].",
                    "contradictions": []
                })
                .to_string();
                let _ = tx.send(WebStreamEvent::Delta(payload)).await;
                let _ = tx.send(WebStreamEvent::Done).await;
                Ok(rx)
            }

            async fn check_status(&self, provider: WebProviderKind) -> WebAccountInfo {
                WebAccountInfo {
                    provider,
                    display_name: Some(provider.display_label().to_string()),
                    status: WebProviderStatus::Connected,
                    last_verified_at: Some(Utc::now().timestamp()),
                }
            }
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let paths = DataPaths::from_root(dir.path().to_path_buf());
        paths.ensure_dirs().expect("dirs");
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).expect("storage");
        let knowledge = Arc::new(
            KnowledgeStore::open(&paths.knowledge_db_path).expect("knowledge"),
        );
        let resolver = Arc::new(MapSecretResolver(RwLock::new(HashMap::new())));
        let handoff = Arc::new(agent_mcp::FileLockHandoff::new());
        let cli_executor = Arc::new(CliExecutor::new(paths.scratch_dir.clone(), handoff));
        let discovery = Arc::new(AppDiscoveryWatcher::with_config(
            paths.clone(),
            storage.clone(),
            AppDiscoveryConfig {
                include_system_dirs: false,
                probe_version_flag: false,
                debounce: Duration::from_millis(50),
                ..Default::default()
            },
        ));
        let hierarchical_router = Arc::new(HierarchicalRouter::new(storage.clone(), discovery));

        // Simulate desktop state where llm.provider is default ("ollama") while user picked a Web LLM model alias.
        let mut cfg = AppConfig::default();
        cfg.llm.provider = "ollama".to_string();
        cfg.llm.model = "web/gemini-default".to_string();

        disable_resilient_fallbacks(&storage, resolver.as_ref());

        let svc = ResearchService::new(
            paths,
            storage,
            knowledge,
            resolver,
            cli_executor,
            hierarchical_router,
            cfg,
        );
        svc.set_browser_backend(Arc::new(MockHiddenWebView));
        let transport = Arc::new(RecordingWebTransport {
            providers_seen: Mutex::new(Vec::new()),
        });
        svc.set_web_transport(Arc::clone(&transport) as Arc<dyn WebSessionTransport>);

        let report = svc
            .deep_research(DeepResearchRequest::new("Rust async 2026"), None)
            .await
            .expect("deep research via Web LLM succeeds");

        assert!(
            report
                .markdown_report
                .contains("Web LLM Synthesized Report"),
            "expected synthesis from WebSessionTransport, got: {}",
            report.markdown_report
        );
        assert!(report.markdown_report.contains("## Sources"));
        let seen = transport.providers_seen.lock().expect("lock");
        assert!(
            seen.contains(&WebProviderKind::GeminiWeb),
            "expected WebProviderKind::GeminiWeb call, got: {:?}",
            *seen
        );
    }

    #[tokio::test]
    async fn deep_research_uses_api_llm_gateway_when_api_provider_is_configured() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        struct MockHiddenWebView;

        #[async_trait]
        impl HiddenBrowserBackend for MockHiddenWebView {
            fn backend_name(&self) -> &'static str {
                "mock_hidden_webview"
            }

            async fn fetch_rendered_html(
                &self,
                url: &str,
                _timeout_secs: u64,
            ) -> research_agent::Result<research_agent::BrowserPageSnapshot> {
                Ok(research_agent::BrowserPageSnapshot {
                    url: url.to_string(),
                    html: r#"
                    <html><body>
                      <table>
                        <tr><td><a href="https://example.org/ev-2026" class="result-link">Global EV Market 2026</a></td></tr>
                        <tr><td class="result-snippet">Global EV battery costs dropped 18% in 2026.</td></tr>
                      </table>
                    </body></html>
                    "#
                    .to_string(),
                })
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock api");
        let addr = listener.local_addr().expect("addr");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);

        let server = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = vec![0u8; 8192];
                let _ = socket.read(&mut buf).await;
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let body = json!({
                    "id": "chatcmpl-test",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": json!({
                                "follow_up_queries": [],
                                "gaps": [],
                                "markdown_report": "# API LLM Synthesized Report\n\nEV battery costs dropped 18% in 2026 [1].",
                                "contradictions": []
                            }).to_string()
                        },
                        "finish_reason": "stop"
                    }],
                    "usage": {
                        "prompt_tokens": 120,
                        "completion_tokens": 40,
                        "total_tokens": 160
                    }
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            }
        });

        let dir = tempfile::tempdir().expect("tempdir");
        let paths = DataPaths::from_root(dir.path().to_path_buf());
        paths.ensure_dirs().expect("dirs");
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).expect("storage");
        let knowledge = Arc::new(
            KnowledgeStore::open(&paths.knowledge_db_path).expect("knowledge"),
        );
        let resolver = Arc::new(MapSecretResolver(RwLock::new(HashMap::new())));
        let handoff = Arc::new(agent_mcp::FileLockHandoff::new());
        let cli_executor = Arc::new(CliExecutor::new(paths.scratch_dir.clone(), handoff));
        let discovery = Arc::new(AppDiscoveryWatcher::with_config(
            paths.clone(),
            storage.clone(),
            AppDiscoveryConfig {
                include_system_dirs: false,
                probe_version_flag: false,
                debounce: Duration::from_millis(50),
                ..Default::default()
            },
        ));
        let hierarchical_router = Arc::new(HierarchicalRouter::new(storage.clone(), discovery));

        let mut cfg = AppConfig::default();
        cfg.llm.provider = "openai".to_string();
        cfg.llm.base_url = format!("http://{addr}");
        cfg.llm.model = "gpt-4o-mini".to_string();

        disable_resilient_fallbacks(&storage, resolver.as_ref());

        let svc = ResearchService::new(
            paths,
            storage,
            knowledge,
            resolver,
            cli_executor,
            hierarchical_router,
            cfg,
        );
        svc.set_browser_backend(Arc::new(MockHiddenWebView));

        let report = svc
            .deep_research(DeepResearchRequest::new("Global EV Market 2026"), None)
            .await
            .expect("deep research via API LLM succeeds");

        server.abort();
        let _ = server.await;
        assert!(
            hits.load(Ordering::SeqCst) >= 1,
            "expected mock API LLM to be called at least once"
        );
        assert!(
            report
                .markdown_report
                .contains("API LLM Synthesized Report"),
            "expected synthesis from API LLM gateway, got: {}",
            report.markdown_report
        );
        assert!(report.markdown_report.contains("## Sources"));
    }

    #[tokio::test]
    async fn search_router_is_cached_and_invalidates_on_config_or_secret_change() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = DataPaths::from_root(dir.path().to_path_buf());
        paths.ensure_dirs().expect("dirs");
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).expect("storage");
        let knowledge = Arc::new(
            KnowledgeStore::open(&paths.knowledge_db_path).expect("knowledge"),
        );
        let resolver = Arc::new(MapSecretResolver(RwLock::new(HashMap::new())));
        let handoff = Arc::new(agent_mcp::FileLockHandoff::new());
        let cli_executor = Arc::new(CliExecutor::new(paths.scratch_dir.clone(), handoff));
        let discovery = Arc::new(AppDiscoveryWatcher::with_config(
            paths.clone(),
            storage.clone(),
            AppDiscoveryConfig {
                include_system_dirs: false,
                probe_version_flag: false,
                debounce: Duration::from_millis(50),
                ..Default::default()
            },
        ));
        let hierarchical_router = Arc::new(HierarchicalRouter::new(storage.clone(), discovery));

        let svc = ResearchService::new(
            paths,
            storage.clone(),
            knowledge,
            Arc::clone(&resolver) as Arc<dyn SecretResolver>,
            cli_executor,
            hierarchical_router,
            AppConfig::default(),
        );

        let r1 = svc.search_router().expect("router 1");
        let r2 = svc.search_router().expect("router 2");
        assert!(Arc::ptr_eq(&r1, &r2), "expected cached SearchRouter reuse");

        // Rotating a secret invalidates the cached router.
        resolver
            .0
            .write()
            .expect("write")
            .insert("research_tavily_api_key".to_string(), "tvly-key-1".to_string());
        let r3 = svc.search_router().expect("router 3");
        assert!(!Arc::ptr_eq(&r1, &r3), "secret change must rebuild router");

        // Enabling Tavily in storage invalidates the cached router again.
        save_research_provider(
            &storage,
            resolver.as_ref(),
            |_, _| {},
            SaveResearchProviderInput {
                provider_id: "tavily".to_string(),
                enabled: true,
                endpoint_url: None,
                priority: Some(5),
                default_ttl_hours: Some(24),
                api_key: None,
            },
        )
        .expect("enable tavily");
        let r4 = svc.search_router().expect("router 4");
        assert!(!Arc::ptr_eq(&r3, &r4), "config change must rebuild router");
        assert_eq!(r4.route_order().first().copied(), Some("tavily"));

        let diag = svc
            .diagnose_research_connectivity(false)
            .await
            .expect("diagnose ok");
        assert_eq!(diag.probe_status, "skipped");
        assert_eq!(diag.route_order.first().map(String::as_str), Some("tavily"));
        let diag_json = serde_json::to_string(&diag).expect("serialize diag");
        assert!(!diag_json.contains("tvly-key-1"), "diagnostic must never leak secrets");
    }

    #[test]
    fn apply_search_options_forwards_all_filter_fields() {
        let opts = WebSearchOptions {
            days: Some(7),
            topic: Some("news".to_string()),
            language: Some("vi".to_string()),
            include_domains: vec!["reuters.com".to_string()],
            exclude_domains: vec!["spam.example".to_string()],
        };
        let q = apply_search_options(SearchQuery::new("giá dầu brent"), &opts);
        assert_eq!(q.days, Some(7));
        assert_eq!(q.topic.as_deref(), Some("news"));
        assert_eq!(q.language.as_deref(), Some("vi"));
        assert_eq!(q.include_domains, vec!["reuters.com"]);
        assert_eq!(q.exclude_domains, vec!["spam.example"]);
    }
}
