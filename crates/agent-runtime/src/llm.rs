use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

use agent_harness::{ModelFactory, ModelPool, ModelPoolEntry};
use agent_llm::{
    ChatRequest, LlmProvider, ModelCapabilities, OllamaProvider, OpenAiCompatibleProvider,
    ProviderPingResult, ScriptedProvider, infer_vision_support, probe_ollama_model_capabilities,
    scripted_business_mcp_responses, scripted_cad_qto_responses, scripted_chat_echo,
    scripted_mail_triage_responses, scripted_media_brief_responses,
    scripted_pdf_grid_word_responses, scripted_resume_finish,
};
use agent_storage::secrets;
use agent_types::{AppConfig, FlowDefinition, GatewayRouteConfig, LlmModelProfile, Message};
use anyhow::Result;
use llm_gateway::{
    FallbackEventCallback, FallbackPolicy, GatewayProviderConfig, LlmGateway, LlmGatewayBuilder,
    ModelPricing, ProviderKind, RetryPolicy, ServedRouteInfo, WebProviderKind, WebSessionTransport,
    is_web_model_alias,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const MAX_CACHED_GATEWAYS: usize = 64;
const MAX_CACHED_DIRECT_PROVIDERS: usize = 128;
const MAX_CACHED_MODEL_POOLS: usize = 64;
const MAX_CACHED_VISION_CAPABILITIES: usize = 128;
const VISION_CAPABILITY_CACHE_TTL: Duration = Duration::from_secs(300);

static GATEWAY_CACHE_SEQ: AtomicU64 = AtomicU64::new(0);
static DIRECT_PROVIDER_CACHE_SEQ: AtomicU64 = AtomicU64::new(0);
static MODEL_POOL_CACHE_SEQ: AtomicU64 = AtomicU64::new(0);

struct LruEntry<V> {
    last_used: AtomicU64,
    value: V,
}

type GatewayCacheMap = HashMap<u64, LruEntry<Arc<LlmGateway>>>;
type DirectProviderCacheMap = HashMap<u64, LruEntry<Arc<dyn LlmProvider>>>;
type ModelPoolCacheMap = HashMap<u64, LruEntry<(Vec<ModelPoolEntry>, ModelFactory)>>;

static GATEWAY_CACHE: OnceLock<RwLock<GatewayCacheMap>> = OnceLock::new();
static DIRECT_PROVIDER_CACHE: OnceLock<RwLock<DirectProviderCacheMap>> = OnceLock::new();
static MODEL_POOL_CACHE: OnceLock<RwLock<ModelPoolCacheMap>> = OnceLock::new();
static VISION_CAPABILITY_CACHE: OnceLock<
    RwLock<HashMap<(String, String), (Instant, ModelCapabilities)>>,
> = OnceLock::new();

fn get_lru_cache<'a, V>(
    map: &'a HashMap<u64, LruEntry<V>>,
    seq_counter: &AtomicU64,
    key: &u64,
) -> Option<&'a V> {
    let entry = map.get(key)?;
    let tick = seq_counter.fetch_add(1, Ordering::Relaxed);
    entry.last_used.store(tick, Ordering::Relaxed);
    Some(&entry.value)
}

fn insert_lru_cache<V>(
    map: &mut HashMap<u64, LruEntry<V>>,
    seq_counter: &AtomicU64,
    max_len: usize,
    key: u64,
    value: V,
) {
    if map.len() >= max_len
        && !map.contains_key(&key)
        && let Some(lru_key) = map
            .iter()
            .min_by_key(|(_, entry)| entry.last_used.load(Ordering::Relaxed))
            .map(|(k, _)| *k)
    {
        map.remove(&lru_key);
    }
    let tick = seq_counter.fetch_add(1, Ordering::Relaxed);
    map.insert(
        key,
        LruEntry {
            last_used: AtomicU64::new(tick),
            value,
        },
    );
}

fn gateway_cache() -> &'static RwLock<GatewayCacheMap> {
    GATEWAY_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

fn direct_provider_cache() -> &'static RwLock<DirectProviderCacheMap> {
    DIRECT_PROVIDER_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

fn cached_direct_provider(
    effective_cfg: &agent_types::LlmConfig,
    api_key: Option<String>,
    is_openai_compat: bool,
) -> Result<Arc<dyn LlmProvider>> {
    let mut hasher = DefaultHasher::new();
    is_openai_compat.hash(&mut hasher);
    effective_cfg.provider.to_ascii_lowercase().hash(&mut hasher);
    effective_cfg.base_url.hash(&mut hasher);
    effective_cfg.model.hash(&mut hasher);
    effective_cfg.timeout_secs.hash(&mut hasher);
    api_key.hash(&mut hasher);
    let key = hasher.finish();

    if let Ok(guard) = direct_provider_cache().read()
        && let Some(cached) = get_lru_cache(&guard, &DIRECT_PROVIDER_CACHE_SEQ, &key)
    {
        return Ok(Arc::clone(cached));
    }

    let built: Arc<dyn LlmProvider> = if is_openai_compat {
        Arc::new(OpenAiCompatibleProvider::from_config(effective_cfg, api_key)?)
    } else {
        Arc::new(OllamaProvider::from_config(effective_cfg, api_key)?)
    };

    if let Ok(mut guard) = direct_provider_cache().write() {
        insert_lru_cache(
            &mut guard,
            &DIRECT_PROVIDER_CACHE_SEQ,
            MAX_CACHED_DIRECT_PROVIDERS,
            key,
            Arc::clone(&built),
        );
    }
    Ok(built)
}

fn model_pool_cache() -> &'static RwLock<ModelPoolCacheMap> {
    MODEL_POOL_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

fn vision_capability_cache()
-> &'static RwLock<HashMap<(String, String), (Instant, ModelCapabilities)>> {
    VISION_CAPABILITY_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

fn config_fingerprint(
    cfg: &AppConfig,
    provider_override: Option<&str>,
    web_transport: Option<&Arc<dyn WebSessionTransport>>,
    on_fallback: Option<&FallbackEventCallback>,
) -> u64 {
    let mut hasher = DefaultHasher::new();

    // Direct zero-allocation field hashing (replaces serde_json::to_vec per gateway lookup).
    cfg.llm.provider.hash(&mut hasher);
    cfg.llm.base_url.hash(&mut hasher);
    cfg.llm.model.hash(&mut hasher);
    cfg.llm.timeout_secs.hash(&mut hasher);
    cfg.llm.fast_model.hash(&mut hasher);
    cfg.llm.models.len().hash(&mut hasher);
    for m in &cfg.llm.models {
        m.id.hash(&mut hasher);
        m.label.hash(&mut hasher);
        m.model.hash(&mut hasher);
        m.provider.hash(&mut hasher);
        m.base_url.hash(&mut hasher);
        m.role.hash(&mut hasher);
        m.strengths.hash(&mut hasher);
        m.supports_vision.hash(&mut hasher);
    }

    cfg.gateway.enabled.hash(&mut hasher);
    cfg.gateway.primary_route.hash(&mut hasher);
    cfg.gateway.fallback_routes.hash(&mut hasher);
    cfg.gateway.fallback_on_context_length.hash(&mut hasher);
    cfg.gateway.retry.max_retries.hash(&mut hasher);
    cfg.gateway.retry.base_delay_ms.hash(&mut hasher);
    cfg.gateway.retry.max_delay_ms.hash(&mut hasher);
    cfg.gateway.routes.len().hash(&mut hasher);
    for r in &cfg.gateway.routes {
        r.id.hash(&mut hasher);
        r.provider.hash(&mut hasher);
        r.base_url.hash(&mut hasher);
        r.model.hash(&mut hasher);
        r.api_key_env.hash(&mut hasher);
        r.timeout_secs.hash(&mut hasher);
        r.max_output_tokens.hash(&mut hasher);
        r.extra_headers.hash(&mut hasher);
        r.enabled.hash(&mut hasher);
    }
    cfg.gateway.pricing.len().hash(&mut hasher);
    for (k, p) in &cfg.gateway.pricing {
        k.hash(&mut hasher);
        p.input_per_million_usd.to_bits().hash(&mut hasher);
        p.output_per_million_usd.to_bits().hash(&mut hasher);
        p.cache_read_per_million_usd
            .map(f64::to_bits)
            .hash(&mut hasher);
    }
    cfg.harness.vision_model.hash(&mut hasher);

    provider_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .hash(&mut hasher);
    let wt_ptr = web_transport
        .map(|t| Arc::as_ptr(t) as *const () as usize)
        .unwrap_or(0);
    wt_ptr.hash(&mut hasher);
    let fb_ptr = on_fallback
        .map(|cb| Arc::as_ptr(cb) as *const () as usize)
        .unwrap_or(0);
    fb_ptr.hash(&mut hasher);
    secrets::secret_generation().hash(&mut hasher);

    const KNOWN_KEY_ENVS: &[&str] = &[
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
        "LOCAL_BRIDGE_API_KEY",
        "BRIDGE_API_KEY",
        "OLLAMA_API_KEY",
    ];
    for var in KNOWN_KEY_ENVS {
        var.hash(&mut hasher);
        std::env::var(var).ok().hash(&mut hasher);
    }
    for route in &cfg.gateway.routes {
        if let Some(env_name) = route
            .api_key_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            env_name.hash(&mut hasher);
            std::env::var(env_name).ok().hash(&mut hasher);
        }
    }
    hasher.finish()
}

pub enum ProviderPurpose {
    Flow1 {
        input_file: String,
        workspace: String,
    },
    CadQto {
        input_file: String,
        workspace: String,
    },
    MediaBrief {
        input_file: String,
        workspace: String,
    },
    MailTriage {
        message_json: Value,
        workspace: String,
    },
    BusinessFlow {
        prompt: String,
    },
    Chat {
        prompt: String,
    },
    ResumeFinish,
}

pub fn purpose_for_flow(
    flow: &FlowDefinition,
    input: Option<&str>,
    workspace: &str,
    prompt: &str,
) -> ProviderPurpose {
    if flow.id == "cad-qto" || (input.is_some() && flow.servers.iter().any(|s| s == "cad")) {
        return ProviderPurpose::CadQto {
            input_file: input.unwrap_or_default().to_string(),
            workspace: workspace.to_string(),
        };
    }
    if flow.id == "media-brief-review"
        || (input.is_some()
            && flow
                .servers
                .iter()
                .any(|s| matches!(s.as_str(), "vector" | "photo" | "film")))
    {
        return ProviderPurpose::MediaBrief {
            input_file: input.unwrap_or_default().to_string(),
            workspace: workspace.to_string(),
        };
    }
    if flow.servers.iter().any(|s| s == "jira" || s == "erp") {
        ProviderPurpose::BusinessFlow {
            prompt: prompt.to_string(),
        }
    } else if let Some(inp) = input {
        ProviderPurpose::Flow1 {
            input_file: inp.to_string(),
            workspace: workspace.to_string(),
        }
    } else {
        ProviderPurpose::Chat {
            prompt: prompt.to_string(),
        }
    }
}

fn read_secret_or_env(secret_keys: &[&str], env_vars: &[&str]) -> Option<String> {
    for key in secret_keys {
        if let Some(val) = secrets::get_secret(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    for var in env_vars {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

pub fn resolve_ollama_api_key() -> Option<String> {
    read_secret_or_env(&["ollama_api_key"], &["OLLAMA_API_KEY"])
}

pub fn resolve_provider_api_key(provider: &str) -> Option<String> {
    let lower = provider.trim().to_ascii_lowercase();
    if WebProviderKind::parse(&lower).is_some()
        || matches!(lower.as_str(), "web_account" | "web-account" | "web")
    {
        return None;
    }
    match lower.as_str() {
        "openai" | "openai_compatible" | "openai-compatible" | "openrouter" | "vllm"
        | "lmstudio" => {
            read_secret_or_env(&["openai_api_key"], &["OPENAI_API_KEY"]).or_else(resolve_ollama_api_key)
        }
        "anthropic" | "claude" => {
            read_secret_or_env(&["anthropic_api_key"], &["ANTHROPIC_API_KEY"])
        }
        "gemini" | "google" | "google_gemini" => read_secret_or_env(
            &["gemini_api_key", "google_api_key"],
            &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
        ),
        "local_bridge" | "local-bridge" | "bridge" => read_secret_or_env(
            &["local_bridge_api_key", "bridge_api_key"],
            &["LOCAL_BRIDGE_API_KEY", "BRIDGE_API_KEY"],
        ),
        _ => resolve_ollama_api_key(),
    }
}

fn resolve_route_api_key(route: &GatewayRouteConfig) -> Option<String> {
    if ProviderKind::parse(&route.provider) == Some(ProviderKind::WebAccount) {
        return None;
    }
    if let Some(env_name) = route
        .api_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let secret_key = env_name.to_ascii_lowercase();
        if let Some(val) = read_secret_or_env(&[secret_key.as_str()], &[env_name]) {
            return Some(val);
        }
    }
    resolve_provider_api_key(&route.provider)
}

fn default_base_url_for_kind(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::OpenAiCompatible => "https://api.openai.com",
        ProviderKind::Anthropic => "https://api.anthropic.com",
        ProviderKind::Gemini => "https://generativelanguage.googleapis.com",
        ProviderKind::LocalBridge | ProviderKind::Ollama => "http://127.0.0.1:11434",
        ProviderKind::WebAccount => "",
    }
}

fn is_ollama_cloud_url(url: &str) -> bool {
    let lower = url.trim().trim_end_matches('/').to_ascii_lowercase();
    lower == "https://ollama.com"
        || lower == "https://ollama.com/api"
        || lower == "https://ollama.com/v1"
}

fn is_mismatched_well_known_base_url(url: &str, kind: ProviderKind) -> bool {
    let lower = url.trim().trim_end_matches('/').to_ascii_lowercase();
    let is_ollama_cloud = is_ollama_cloud_url(&lower);
    let is_openai_cloud =
        lower == "https://api.openai.com" || lower == "https://api.openai.com/v1";
    let is_anthropic_cloud =
        lower == "https://api.anthropic.com" || lower == "https://api.anthropic.com/v1";
    let is_gemini_cloud = lower == "https://generativelanguage.googleapis.com"
        || lower == "https://generativelanguage.googleapis.com/v1beta"
        || lower == "https://generativelanguage.googleapis.com/v1";

    match kind {
        ProviderKind::OpenAiCompatible => {
            is_ollama_cloud || is_anthropic_cloud || is_gemini_cloud
        }
        ProviderKind::Anthropic => is_ollama_cloud || is_openai_cloud || is_gemini_cloud,
        ProviderKind::Gemini => is_ollama_cloud || is_openai_cloud || is_anthropic_cloud,
        ProviderKind::LocalBridge => {
            is_ollama_cloud || is_openai_cloud || is_anthropic_cloud || is_gemini_cloud
        }
        ProviderKind::Ollama => is_openai_cloud || is_anthropic_cloud || is_gemini_cloud,
        ProviderKind::WebAccount => false,
    }
}

pub fn effective_base_url_for_mode(cfg_base_url: &str, kind: ProviderKind) -> String {
    let trimmed = cfg_base_url.trim();
    if trimmed.is_empty() || is_mismatched_well_known_base_url(trimmed, kind) {
        default_base_url_for_kind(kind).to_string()
    } else {
        trimmed.to_string()
    }
}

fn is_gateway_provider_mode(mode: &str) -> bool {
    if is_web_model_alias(mode) {
        return true;
    }
    matches!(
        mode.trim().to_ascii_lowercase().as_str(),
        "anthropic"
            | "claude"
            | "gemini"
            | "google"
            | "google_gemini"
            | "local_bridge"
            | "local-bridge"
            | "bridge"
            | "gateway"
            | "web_account"
            | "web-account"
            | "web"
            | "chatgpt_web"
            | "chat_gpt_web"
            | "chatgpt-web"
            | "claude_web"
            | "claude-web"
            | "gemini_web"
            | "gemini-web"
            | "web/chatgpt-default"
            | "web/claude-default"
            | "web/gemini-default"
    )
}

fn gateway_flags_active(cfg: &AppConfig) -> bool {
    cfg.gateway.enabled
        || !cfg.gateway.routes.is_empty()
        || !cfg.gateway.fallback_routes.is_empty()
}

fn synthesize_single_gateway_route(
    cfg: &AppConfig,
    mode: &str,
    kind: ProviderKind,
) -> Result<GatewayProviderConfig> {
    if kind == ProviderKind::WebAccount {
        let web_kind = WebProviderKind::parse(mode)
            .or_else(|| WebProviderKind::parse(&cfg.llm.model))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "cannot determine WebProviderKind from provider `{mode}` or model `{}`",
                    cfg.llm.model
                )
            })?;
        let effective_model = if WebProviderKind::from_model_alias(mode) == Some(web_kind) {
            mode.trim().to_string()
        } else if WebProviderKind::from_model_alias(&cfg.llm.model) == Some(web_kind) {
            cfg.llm.model.trim().to_string()
        } else {
            web_kind.model_alias().to_string()
        };
        return Ok(GatewayProviderConfig {
            id: web_kind.route_id().to_string(),
            kind: ProviderKind::WebAccount,
            base_url: String::new(),
            model: effective_model,
            api_key: None,
            timeout_secs: cfg.llm.timeout_secs,
            max_output_tokens: None,
            extra_headers: Default::default(),
            pricing: Some(ModelPricing::free()),
            enabled: true,
        });
    }
    let model = cfg.llm.model.trim();
    if model.is_empty() {
        anyhow::bail!("llm.model cannot be empty when building gateway route");
    }
    Ok(GatewayProviderConfig {
        id: kind.as_str().to_string(),
        kind,
        base_url: effective_base_url_for_mode(&cfg.llm.base_url, kind),
        model: model.to_string(),
        api_key: resolve_provider_api_key(mode),
        timeout_secs: cfg.llm.timeout_secs,
        max_output_tokens: None,
        extra_headers: Default::default(),
        pricing: None,
        enabled: true,
    })
}

pub fn build_gateway(cfg: &AppConfig) -> Result<Arc<LlmGateway>> {
    build_gateway_with_web_transport(cfg, None, None)
}

pub fn build_gateway_with_override(
    cfg: &AppConfig,
    provider_override: Option<&str>,
) -> Result<Arc<LlmGateway>> {
    build_gateway_with_web_transport(cfg, provider_override, None)
}

pub fn build_gateway_with_web_transport(
    cfg: &AppConfig,
    provider_override: Option<&str>,
    web_transport: Option<Arc<dyn WebSessionTransport>>,
) -> Result<Arc<LlmGateway>> {
    build_gateway_with_options(cfg, provider_override, web_transport, None)
}

pub fn build_gateway_with_options(
    cfg: &AppConfig,
    provider_override: Option<&str>,
    web_transport: Option<Arc<dyn WebSessionTransport>>,
    on_fallback: Option<FallbackEventCallback>,
) -> Result<Arc<LlmGateway>> {
    let key = config_fingerprint(
        cfg,
        provider_override,
        web_transport.as_ref(),
        on_fallback.as_ref(),
    );
    if let Ok(guard) = gateway_cache().read()
        && let Some(cached) = get_lru_cache(&guard, &GATEWAY_CACHE_SEQ, &key)
    {
        return Ok(Arc::clone(cached));
    }

    let built = build_gateway_uncached(cfg, provider_override, web_transport, on_fallback)?;
    if let Ok(mut guard) = gateway_cache().write() {
        insert_lru_cache(
            &mut guard,
            &GATEWAY_CACHE_SEQ,
            MAX_CACHED_GATEWAYS,
            key,
            Arc::clone(&built),
        );
    }
    Ok(built)
}

/// Resets the circuit breaker for a matching route/web provider across all cached gateways.
/// Intended strictly for explicit manual user login completion, NOT automatic page load/recovery.
pub fn reset_gateway_route_circuit(route_id_or_alias: &str) -> usize {
    let mut reset_count = 0usize;
    if let Ok(guard) = gateway_cache().read() {
        for entry in guard.values() {
            if entry.value.reset_route_circuit(route_id_or_alias) {
                reset_count += 1;
            }
        }
    }
    reset_count
}

/// Allows a single half-open probe for a matching open route/web provider across all cached
/// gateways without clearing `consecutive_failures` or `opened_at`.
pub fn allow_gateway_route_half_open_probe(route_id_or_alias: &str) -> usize {
    let mut allowed_count = 0usize;
    if let Ok(guard) = gateway_cache().read() {
        for entry in guard.values() {
            if entry.value.allow_route_half_open_probe(route_id_or_alias) {
                allowed_count += 1;
            }
        }
    }
    allowed_count
}

/// Returns the most recent `ServedRouteInfo` recorded for a specific `job_id` by the active
/// cached `LlmGateway` matching the given configuration, avoiding cross-job contamination.
pub fn latest_served_route_for_job(
    cfg: &AppConfig,
    job_id: &str,
    provider_override: Option<&str>,
    web_transport: Option<&Arc<dyn WebSessionTransport>>,
    on_fallback: Option<&FallbackEventCallback>,
) -> Option<ServedRouteInfo> {
    let effective_override = if provider_override.is_none() {
        if is_web_model_alias(&cfg.llm.model) {
            Some(cfg.llm.model.as_str())
        } else if WebProviderKind::parse(&cfg.llm.provider).is_some() {
            Some(cfg.llm.provider.as_str())
        } else {
            None
        }
    } else {
        provider_override
    };
    let key = config_fingerprint(cfg, effective_override, web_transport, on_fallback);
    if let Ok(guard) = gateway_cache().read()
        && let Some(entry) = guard.get(&key)
        && let Some(info) = entry.value.last_served_route_for_job(job_id)
    {
        return Some(info);
    }
    let key_plain = config_fingerprint(cfg, provider_override, web_transport, on_fallback);
    if key_plain != key
        && let Ok(guard) = gateway_cache().read()
        && let Some(entry) = guard.get(&key_plain)
        && let Some(info) = entry.value.last_served_route_for_job(job_id)
    {
        return Some(info);
    }
    // If the job ran on a route-overridden gateway instance not matching the default fingerprint,
    // search cached gateways strictly by `job_id` (no cross-job contamination).
    if let Ok(guard) = gateway_cache().read() {
        let mut best: Option<ServedRouteInfo> = None;
        for entry in guard.values() {
            if let Some(info) = entry.value.last_served_route_for_job(job_id) {
                let replace = best
                    .as_ref()
                    .is_none_or(|cur| info.timestamp >= cur.timestamp);
                if replace {
                    best = Some(info);
                }
            }
        }
        return best;
    }
    None
}

/// Returns the most recent `ServedRouteInfo` recorded by the active cached `LlmGateway`
/// matching the given configuration, if any.
pub fn latest_served_route_for(
    cfg: &AppConfig,
    provider_override: Option<&str>,
    web_transport: Option<&Arc<dyn WebSessionTransport>>,
    on_fallback: Option<&FallbackEventCallback>,
) -> Option<ServedRouteInfo> {
    let effective_override = if provider_override.is_none() {
        if is_web_model_alias(&cfg.llm.model) {
            Some(cfg.llm.model.as_str())
        } else if WebProviderKind::parse(&cfg.llm.provider).is_some() {
            Some(cfg.llm.provider.as_str())
        } else {
            None
        }
    } else {
        provider_override
    };
    let key = config_fingerprint(cfg, effective_override, web_transport, on_fallback);
    if let Ok(guard) = gateway_cache().read()
        && let Some(entry) = guard.get(&key)
        && let Some(info) = entry.value.last_served_route()
    {
        return Some(info);
    }
    // Also check without the synthesized override in case the gateway was cached with `None`.
    let key_plain = config_fingerprint(cfg, provider_override, web_transport, on_fallback);
    if key_plain != key
        && let Ok(guard) = gateway_cache().read()
        && let Some(entry) = guard.get(&key_plain)
    {
        return entry.value.last_served_route();
    }
    None
}

fn build_gateway_uncached(
    cfg: &AppConfig,
    provider_override: Option<&str>,
    web_transport: Option<Arc<dyn WebSessionTransport>>,
    on_fallback: Option<FallbackEventCallback>,
) -> Result<Arc<LlmGateway>> {
    let override_str = provider_override.map(str::trim).filter(|s| !s.is_empty());

    let mut route_configs = Vec::with_capacity(cfg.gateway.routes.len());
    for (idx, route) in cfg.gateway.routes.iter().enumerate() {
        let id = {
            let trimmed = route.id.trim();
            if trimmed.is_empty() {
                format!("route-{}", idx + 1)
            } else {
                trimmed.to_string()
            }
        };
        let kind = ProviderKind::parse(&route.provider).ok_or_else(|| {
            anyhow::anyhow!(
                "unknown gateway provider `{}` on route `{id}`",
                route.provider
            )
        })?;
        let base_url = effective_base_url_for_mode(route.base_url.as_deref().unwrap_or(""), kind);
        let model = {
            let trimmed = route.model.trim();
            if kind == ProviderKind::WebAccount {
                let route_web_kind = WebProviderKind::parse(&route.provider)
                    .or_else(|| WebProviderKind::parse(trimmed))
                    .or_else(|| WebProviderKind::parse(&id));
                match route_web_kind {
                    Some(wk) => {
                        if WebProviderKind::from_model_alias(trimmed) == Some(wk) {
                            trimmed.to_string()
                        } else if trimmed.is_empty()
                            || WebProviderKind::from_model_alias(trimmed).is_some()
                        {
                            wk.model_alias().to_string()
                        } else {
                            wk.format_model_alias(trimmed)
                        }
                    }
                    None if !trimmed.is_empty() => trimmed.to_string(),
                    None => cfg.llm.model.trim().to_string(),
                }
            } else if trimmed.is_empty() {
                cfg.llm.model.trim().to_string()
            } else {
                trimmed.to_string()
            }
        };
        route_configs.push(GatewayProviderConfig {
            id,
            kind,
            base_url,
            model,
            api_key: if kind == ProviderKind::WebAccount {
                None
            } else {
                resolve_route_api_key(route)
            },
            timeout_secs: route.timeout_secs.unwrap_or(cfg.llm.timeout_secs),
            max_output_tokens: route.max_output_tokens,
            extra_headers: route.extra_headers.clone(),
            pricing: None,
            enabled: route.enabled,
        });
    }

    let mut primary_route = cfg
        .gateway
        .primary_route
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut fallback_routes = cfg.gateway.fallback_routes.clone();

    if route_configs.is_empty() {
        let raw_mode = override_str.unwrap_or(cfg.llm.provider.as_str()).trim();
        let effective_mode = if raw_mode.eq_ignore_ascii_case("gateway") {
            let fallback_mode = cfg.llm.provider.trim();
            if fallback_mode.eq_ignore_ascii_case("gateway")
                || fallback_mode.eq_ignore_ascii_case("scripted")
                || fallback_mode.is_empty()
            {
                anyhow::bail!(
                    "gateway mode requires at least one route in [gateway.routes] or a concrete llm.provider"
                );
            }
            fallback_mode
        } else {
            raw_mode
        };
        let kind = ProviderKind::parse(effective_mode)
            .ok_or_else(|| anyhow::anyhow!("unknown gateway provider `{effective_mode}`"))?;
        let single = synthesize_single_gateway_route(cfg, effective_mode, kind)?;
        primary_route = Some(single.id.clone());
        fallback_routes.clear();
        route_configs.push(single);
    } else if let Some(ov) = override_str
        && !ov.eq_ignore_ascii_case("gateway")
    {
        let route_web_kind = |c: &GatewayProviderConfig| {
            WebProviderKind::parse(&c.model).or_else(|| WebProviderKind::parse(&c.id))
        };

        if let Some(matched) = route_configs
            .iter()
            .find(|c| c.enabled && c.id.eq_ignore_ascii_case(ov))
        {
            primary_route = Some(matched.id.clone());
        } else if let Some(ov_web_kind) = WebProviderKind::parse(ov) {
            if let Some(matched) = route_configs.iter_mut().find(|c| {
                c.enabled
                    && c.kind == ProviderKind::WebAccount
                    && route_web_kind(c) == Some(ov_web_kind)
            }) {
                if WebProviderKind::from_model_alias(ov) == Some(ov_web_kind) {
                    matched.model = ov.to_string();
                }
                primary_route = Some(matched.id.clone());
            } else {
                let single = synthesize_single_gateway_route(cfg, ov, ProviderKind::WebAccount)?;
                primary_route = Some(single.id.clone());
                fallback_routes.clear();
                route_configs = vec![single];
            }
        } else if let Some(ov_kind) = ProviderKind::parse(ov) {
            if ov_kind == ProviderKind::WebAccount {
                let keep_existing_primary = primary_route.as_deref().and_then(|pid| {
                    route_configs.iter().find(|c| {
                        c.enabled
                            && c.kind == ProviderKind::WebAccount
                            && c.id.eq_ignore_ascii_case(pid)
                    })
                });
                if let Some(existing) = keep_existing_primary {
                    primary_route = Some(existing.id.clone());
                } else if let Some(cfg_web_kind) = WebProviderKind::parse(&cfg.llm.model)
                    .or_else(|| WebProviderKind::parse(&cfg.llm.provider))
                {
                    if let Some(matched) = route_configs.iter_mut().find(|c| {
                        c.enabled
                            && c.kind == ProviderKind::WebAccount
                            && route_web_kind(c) == Some(cfg_web_kind)
                    }) {
                        if WebProviderKind::from_model_alias(&cfg.llm.model) == Some(cfg_web_kind) {
                            matched.model = cfg.llm.model.trim().to_string();
                        }
                        primary_route = Some(matched.id.clone());
                    } else {
                        let single = synthesize_single_gateway_route(
                            cfg,
                            cfg_web_kind.as_str(),
                            ProviderKind::WebAccount,
                        )?;
                        primary_route = Some(single.id.clone());
                        fallback_routes.clear();
                        route_configs = vec![single];
                    }
                } else if let Some(matched) = route_configs
                    .iter()
                    .find(|c| c.enabled && c.kind == ProviderKind::WebAccount)
                {
                    primary_route = Some(matched.id.clone());
                } else {
                    let single = synthesize_single_gateway_route(cfg, ov, ov_kind)?;
                    primary_route = Some(single.id.clone());
                    fallback_routes.clear();
                    route_configs = vec![single];
                }
            } else if let Some(matched) = route_configs
                .iter()
                .find(|c| c.enabled && c.kind == ov_kind)
            {
                primary_route = Some(matched.id.clone());
            } else {
                let single = synthesize_single_gateway_route(cfg, ov, ov_kind)?;
                primary_route = Some(single.id.clone());
                fallback_routes.clear();
                route_configs = vec![single];
            }
        } else {
            anyhow::bail!("unknown gateway provider override `{ov}`");
        }
    }

    if web_transport.is_none() {
        let explicit_web_override = provider_override.is_some_and(|raw| {
            let ov = raw.trim();
            ov.eq_ignore_ascii_case("web")
                || ov.eq_ignore_ascii_case("web_account")
                || WebProviderKind::parse(ov).is_some()
                || is_web_model_alias(ov)
                || route_configs.iter().any(|c| {
                    c.kind == ProviderKind::WebAccount && c.id.eq_ignore_ascii_case(ov)
                })
        });
        let has_enabled_non_web = route_configs
            .iter()
            .any(|c| c.enabled && c.kind != ProviderKind::WebAccount);
        let primary_is_web = primary_route.as_deref().is_some_and(|pid| {
            route_configs.iter().any(|c| {
                c.enabled
                    && c.kind == ProviderKind::WebAccount
                    && c.id.eq_ignore_ascii_case(pid)
            })
        });
        if has_enabled_non_web && !explicit_web_override {
            let mut skipped_web_ids = Vec::new();
            route_configs.retain(|c| {
                if c.kind == ProviderKind::WebAccount {
                    skipped_web_ids.push(c.id.clone());
                    false
                } else {
                    true
                }
            });
            if !skipped_web_ids.is_empty() {
                fallback_routes.retain(|fid| {
                    !skipped_web_ids
                        .iter()
                        .any(|sid| sid.eq_ignore_ascii_case(fid))
                });
                if primary_is_web || primary_route.is_none() {
                    let old_primary = primary_route.clone();
                    let promoted = fallback_routes
                        .iter()
                        .find(|fid| {
                            route_configs
                                .iter()
                                .any(|c| c.enabled && c.id.eq_ignore_ascii_case(fid))
                        })
                        .cloned()
                        .or_else(|| {
                            route_configs
                                .iter()
                                .find(|c| c.enabled)
                                .map(|c| c.id.clone())
                        });
                    if let Some(new_primary) = promoted {
                        fallback_routes.retain(|fid| !fid.eq_ignore_ascii_case(&new_primary));
                        tracing::warn!(
                            old_primary = ?old_primary,
                            promoted_primary = %new_primary,
                            skipped_routes = ?skipped_web_ids,
                            "no WebView transport attached; auto-skipping desktop-only web LLM route(s) and promoting non-web route"
                        );
                        primary_route = Some(new_primary);
                    }
                } else {
                    tracing::debug!(
                        skipped_routes = ?skipped_web_ids,
                        "skipping desktop-only web LLM route(s) because no WebView session transport is attached"
                    );
                }
            }
        }
    }

    let retry = RetryPolicy {
        max_retries: cfg.gateway.retry.max_retries as usize,
        base_delay_ms: cfg.gateway.retry.base_delay_ms,
        max_delay_ms: cfg.gateway.retry.max_delay_ms,
    };
    let fallback = FallbackPolicy {
        fallback_on_context_length: cfg.gateway.fallback_on_context_length,
        ..FallbackPolicy::default()
    };

    let mut builder = LlmGatewayBuilder::new()
        .add_providers(route_configs)
        .fallback_routes(fallback_routes)
        .retry_policy(retry)
        .fallback_policy(fallback);
    if let Some(transport) = web_transport {
        builder = builder.web_transport(transport);
    }
    if let Some(cb) = on_fallback {
        builder = builder.on_fallback(cb);
    }
    if let Some(pid) = primary_route {
        builder = builder.primary_route(pid);
    }
    for (model_pattern, ov) in &cfg.gateway.pricing {
        builder = builder.override_pricing(
            model_pattern,
            ModelPricing {
                input_per_million_usd: ov.input_per_million_usd,
                output_per_million_usd: ov.output_per_million_usd,
                cache_read_per_million_usd: ov.cache_read_per_million_usd,
            },
        );
    }

    let gateway = builder.build()?;
    Ok(Arc::new(gateway))
}

pub fn build_provider(
    cfg: &AppConfig,
    purpose: ProviderPurpose,
    provider_override: Option<&str>,
) -> Result<Arc<dyn LlmProvider>> {
    build_provider_with_web_transport(cfg, purpose, provider_override, None)
}

pub fn build_provider_with_web_transport(
    cfg: &AppConfig,
    purpose: ProviderPurpose,
    provider_override: Option<&str>,
    web_transport: Option<Arc<dyn WebSessionTransport>>,
) -> Result<Arc<dyn LlmProvider>> {
    build_provider_with_options(cfg, purpose, provider_override, web_transport, None)
}

pub fn build_provider_with_options(
    cfg: &AppConfig,
    purpose: ProviderPurpose,
    provider_override: Option<&str>,
    web_transport: Option<Arc<dyn WebSessionTransport>>,
    on_fallback: Option<FallbackEventCallback>,
) -> Result<Arc<dyn LlmProvider>> {
    let mode = provider_override.unwrap_or(cfg.llm.provider.as_str());
    if mode.eq_ignore_ascii_case("scripted") {
        let responses = match purpose {
            ProviderPurpose::Flow1 {
                input_file,
                workspace,
            } => scripted_pdf_grid_word_responses(&input_file, &workspace),
            ProviderPurpose::CadQto {
                input_file,
                workspace,
            } => scripted_cad_qto_responses(&input_file, &workspace),
            ProviderPurpose::MediaBrief {
                input_file,
                workspace,
            } => scripted_media_brief_responses(&input_file, &workspace),
            ProviderPurpose::MailTriage {
                message_json,
                workspace,
            } => scripted_mail_triage_responses(&message_json, &workspace),
            ProviderPurpose::BusinessFlow { prompt } => scripted_business_mcp_responses(&prompt),
            ProviderPurpose::Chat { prompt } => scripted_chat_echo(&prompt),
            ProviderPurpose::ResumeFinish => scripted_resume_finish(),
        };
        return Ok(Arc::new(ScriptedProvider::new(responses)));
    }

    if is_gateway_provider_mode(mode)
        || is_web_model_alias(&cfg.llm.model)
        || gateway_flags_active(cfg)
    {
        let headless_can_auto_promote =
            web_transport.is_none() && has_enabled_non_web_gateway_route(cfg);
        let effective_override = if provider_override.is_none() {
            if headless_can_auto_promote {
                None
            } else if is_web_model_alias(&cfg.llm.model) {
                Some(cfg.llm.model.as_str())
            } else if WebProviderKind::parse(&cfg.llm.provider).is_some() {
                Some(cfg.llm.provider.as_str())
            } else {
                None
            }
        } else {
            provider_override
        };
        let gateway =
            build_gateway_with_options(cfg, effective_override, web_transport, on_fallback)?;
        return Ok(gateway as Arc<dyn LlmProvider>);
    }

    let api_key = resolve_provider_api_key(mode);
    if is_openai_compatible_mode(mode) {
        let mut effective_cfg = cfg.llm.clone();
        effective_cfg.provider = mode.to_string();
        effective_cfg.base_url =
            effective_base_url_for_mode(&cfg.llm.base_url, ProviderKind::OpenAiCompatible);
        return cached_direct_provider(&effective_cfg, api_key, true);
    }
    let mut effective_cfg = cfg.llm.clone();
    effective_cfg.base_url = effective_base_url_for_mode(&cfg.llm.base_url, ProviderKind::Ollama);
    cached_direct_provider(&effective_cfg, api_key, false)
}

fn has_enabled_non_web_gateway_route(cfg: &AppConfig) -> bool {
    cfg.gateway.routes.iter().any(|r| {
        r.enabled
            && ProviderKind::parse(&r.provider).is_some_and(|k| k != ProviderKind::WebAccount)
    })
}

pub async fn ping_llm(cfg: &AppConfig) -> Result<ProviderPingResult> {
    ping_llm_with_web_transport(cfg, None).await
}

pub async fn ping_llm_with_web_transport(
    cfg: &AppConfig,
    web_transport: Option<Arc<dyn WebSessionTransport>>,
) -> Result<ProviderPingResult> {
    if cfg.llm.provider.eq_ignore_ascii_case("scripted") {
        return Ok(ProviderPingResult {
            model: "scripted-m1".to_string(),
            reply: "pong (offline scripted)".to_string(),
        });
    }
    let provider: Arc<dyn LlmProvider> = if web_transport.is_none()
        && (gateway_flags_active(cfg) || is_web_model_alias(&cfg.llm.model))
        && has_enabled_non_web_gateway_route(cfg)
    {
        build_gateway_with_options(cfg, None, None, None)? as Arc<dyn LlmProvider>
    } else {
        build_provider_with_web_transport(
            cfg,
            ProviderPurpose::Chat {
                prompt: "ping".to_string(),
            },
            None,
            web_transport,
        )?
    };
    let resp = provider
        .chat(ChatRequest {
            messages: vec![Message::user("Reply with: pong")],
            tools: Vec::new(),
        })
        .await?;
    Ok(ProviderPingResult {
        model: provider.model_name().to_string(),
        reply: resp.content.trim().to_string(),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisionStatusDto {
    pub provider: String,
    pub primary_model: String,
    pub primary_supports_vision: bool,
    pub vision_model: Option<String>,
    pub vision_model_supports_vision: bool,
    pub effective_vision_ready: bool,
    pub warning_vi: Option<String>,
    pub guidance_vi: Option<String>,
    pub recommended_cloud_models: Vec<String>,
}

pub fn recommended_cloud_vision_models() -> Vec<String> {
    vec![
        "gemma4:31b".to_string(),
        "kimi-k3".to_string(),
        "glm-5.4".to_string(),
        "mistral-large-4".to_string(),
        "deepseek-v4.1-flash".to_string(),
    ]
}

fn is_openai_compatible_mode(mode: &str) -> bool {
    matches!(
        mode.trim().to_ascii_lowercase().as_str(),
        "openai" | "openai_compatible" | "openai-compatible" | "openrouter"
    )
}

pub fn build_provider_for_profile(
    cfg: &AppConfig,
    profile: &LlmModelProfile,
) -> Result<Arc<dyn LlmProvider>> {
    build_provider_for_profile_with_options(cfg, profile, None, None)
}

pub fn build_provider_for_profile_with_web_transport(
    cfg: &AppConfig,
    profile: &LlmModelProfile,
    web_transport: Option<Arc<dyn WebSessionTransport>>,
) -> Result<Arc<dyn LlmProvider>> {
    build_provider_for_profile_with_options(cfg, profile, web_transport, None)
}

pub fn build_provider_for_profile_with_options(
    cfg: &AppConfig,
    profile: &LlmModelProfile,
    web_transport: Option<Arc<dyn WebSessionTransport>>,
    on_fallback: Option<FallbackEventCallback>,
) -> Result<Arc<dyn LlmProvider>> {
    let model = profile.model.trim();
    if model.is_empty() {
        anyhow::bail!("model profile `{}` has an empty model name", profile.id);
    }

    let explicit_provider = profile
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mode = explicit_provider.unwrap_or(cfg.llm.provider.as_str());
    if mode.eq_ignore_ascii_case("scripted") {
        return Ok(Arc::new(ScriptedProvider::new(scripted_chat_echo(model))));
    }

    let base_url = profile
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(cfg.llm.base_url.as_str());

    let mut profile_cfg = cfg.llm.clone();
    profile_cfg.provider = mode.to_string();
    profile_cfg.base_url = base_url.to_string();
    profile_cfg.model = model.to_string();

    if is_gateway_provider_mode(mode) || is_web_model_alias(model) || gateway_flags_active(cfg) {
        let mut app_cfg = cfg.clone();
        app_cfg.llm = profile_cfg;
        let mut gw_override = if is_web_model_alias(model) {
            Some(model)
        } else {
            Some(mode)
        };
        if profile.provider.is_some() || profile.base_url.is_some() {
            app_cfg.gateway.routes.clear();
            app_cfg.gateway.primary_route = None;
            app_cfg.gateway.fallback_routes.clear();
        } else if !app_cfg.gateway.routes.is_empty() {
            if let Some(matched) = app_cfg.gateway.routes.iter().find(|r| {
                r.enabled
                    && (r.model.eq_ignore_ascii_case(model) || r.id.eq_ignore_ascii_case(model))
            }) {
                app_cfg.gateway.primary_route = Some(matched.id.clone());
                gw_override = None;
            } else if !model.eq_ignore_ascii_case(cfg.llm.model.trim()) {
                app_cfg.gateway.routes.clear();
                app_cfg.gateway.primary_route = None;
                app_cfg.gateway.fallback_routes.clear();
            }
        }
        // Never inherit a consumer WebAccount provider for a non-web model profile (e.g.
        // `vision = gemma4:31b` or `fast = qwen3:8b`) when no matching route exists.
        if gw_override.is_some()
            && explicit_provider.is_none()
            && !is_web_model_alias(model)
            && ProviderKind::parse(mode) == Some(ProviderKind::WebAccount)
        {
            let url_lower = app_cfg.llm.base_url.to_ascii_lowercase();
            let fallback_kind = if url_lower.contains("api.openai.com")
                || url_lower.contains("openrouter.ai")
            {
                "openai"
            } else {
                "ollama"
            };
            app_cfg.llm.provider = fallback_kind.to_string();
            gw_override = Some(fallback_kind);
        }
        let gateway =
            build_gateway_with_options(&app_cfg, gw_override, web_transport, on_fallback)?;
        return Ok(gateway as Arc<dyn LlmProvider>);
    }

    let api_key = resolve_provider_api_key(mode);
    if is_openai_compatible_mode(mode) {
        profile_cfg.base_url =
            effective_base_url_for_mode(&profile_cfg.base_url, ProviderKind::OpenAiCompatible);
        cached_direct_provider(&profile_cfg, api_key, true)
    } else {
        profile_cfg.base_url =
            effective_base_url_for_mode(&profile_cfg.base_url, ProviderKind::Ollama);
        cached_direct_provider(&profile_cfg, api_key, false)
    }
}

pub fn build_provider_for_model_name(
    cfg: &AppConfig,
    model_name: &str,
) -> Option<Arc<dyn LlmProvider>> {
    build_provider_for_model_name_with_options(cfg, model_name, None, None)
}

pub fn build_provider_for_model_name_with_web_transport(
    cfg: &AppConfig,
    model_name: &str,
    web_transport: Option<Arc<dyn WebSessionTransport>>,
) -> Option<Arc<dyn LlmProvider>> {
    build_provider_for_model_name_with_options(cfg, model_name, web_transport, None)
}

pub fn build_provider_for_model_name_with_options(
    cfg: &AppConfig,
    model_name: &str,
    web_transport: Option<Arc<dyn WebSessionTransport>>,
    on_fallback: Option<FallbackEventCallback>,
) -> Option<Arc<dyn LlmProvider>> {
    if cfg.llm.provider.trim().eq_ignore_ascii_case("scripted") {
        return None;
    }
    let trimmed = model_name.trim();
    if trimmed.is_empty() {
        return None;
    }

    if is_gateway_provider_mode(&cfg.llm.provider)
        || is_web_model_alias(trimmed)
        || gateway_flags_active(cfg)
    {
        let mut model_cfg = cfg.clone();
        model_cfg.llm.model = trimmed.to_string();
        let mut gw_override = if is_web_model_alias(trimmed) {
            Some(trimmed)
        } else {
            None
        };
        if !model_cfg.gateway.routes.is_empty() {
            if let Some(wk) = WebProviderKind::from_model_alias(trimmed) {
                if let Some(matched) = model_cfg.gateway.routes.iter_mut().find(|r| {
                    r.enabled
                        && (WebProviderKind::parse(&r.provider) == Some(wk)
                            || WebProviderKind::parse(&r.model) == Some(wk)
                            || WebProviderKind::parse(&r.id) == Some(wk))
                }) {
                    matched.model = trimmed.to_string();
                    model_cfg.gateway.primary_route = Some(matched.id.clone());
                } else {
                    model_cfg.gateway.routes.clear();
                    model_cfg.gateway.primary_route = None;
                    model_cfg.gateway.fallback_routes.clear();
                }
            } else if let Some(matched) = model_cfg
                .gateway
                .routes
                .iter()
                .find(|r| r.enabled && (r.model.eq_ignore_ascii_case(trimmed) || r.id.eq_ignore_ascii_case(trimmed)))
            {
                model_cfg.gateway.primary_route = Some(matched.id.clone());
            } else {
                let mut selected_non_web: Option<String> = None;
                for r in &mut model_cfg.gateway.routes {
                    if r.enabled && ProviderKind::parse(&r.provider) != Some(ProviderKind::WebAccount) {
                        r.model = trimmed.to_string();
                        selected_non_web = Some(r.id.clone());
                        break;
                    }
                }
                if let Some(route_id) = selected_non_web {
                    // Explicitly point primary_route at the non-web route and drop WebAccount
                    // routes from this lookup so a consumer web tab never hijacks or breaks
                    // non-web model lookups (e.g. vision or fast models).
                    model_cfg.gateway.routes.retain(|r| {
                        ProviderKind::parse(&r.provider) != Some(ProviderKind::WebAccount)
                            && !is_web_model_alias(&r.model)
                    });
                    model_cfg.gateway.fallback_routes.retain(|fid| {
                        model_cfg.gateway.routes.iter().any(|r| r.id == *fid)
                    });
                    model_cfg.gateway.primary_route = Some(route_id);
                } else if ProviderKind::parse(&model_cfg.llm.provider) == Some(ProviderKind::WebAccount) {
                    model_cfg.gateway.routes.clear();
                    model_cfg.gateway.primary_route = None;
                    model_cfg.gateway.fallback_routes.clear();
                    model_cfg.llm.provider = "ollama".to_string();
                    gw_override = Some("ollama");
                }
            }
        } else if !is_web_model_alias(trimmed)
            && ProviderKind::parse(&model_cfg.llm.provider) == Some(ProviderKind::WebAccount)
        {
            model_cfg.llm.provider = "ollama".to_string();
            gw_override = Some("ollama");
        }
        return build_gateway_with_options(&model_cfg, gw_override, web_transport, on_fallback)
            .ok()
            .map(|g| g as Arc<dyn LlmProvider>);
    }

    let mut model_cfg = cfg.llm.clone();
    model_cfg.model = trimmed.to_string();
    let api_key = resolve_provider_api_key(&model_cfg.provider);
    if is_openai_compatible_mode(&model_cfg.provider) {
        model_cfg.base_url =
            effective_base_url_for_mode(&model_cfg.base_url, ProviderKind::OpenAiCompatible);
        cached_direct_provider(&model_cfg, api_key, true).ok()
    } else {
        model_cfg.base_url =
            effective_base_url_for_mode(&model_cfg.base_url, ProviderKind::Ollama);
        cached_direct_provider(&model_cfg, api_key, false).ok()
    }
}

pub fn build_model_pool(
    cfg: &AppConfig,
    default_provider: Arc<dyn LlmProvider>,
) -> Arc<ModelPool> {
    build_model_pool_with_web_transport(cfg, default_provider, None)
}

pub fn build_model_pool_with_web_transport(
    cfg: &AppConfig,
    default_provider: Arc<dyn LlmProvider>,
    web_transport: Option<Arc<dyn WebSessionTransport>>,
) -> Arc<ModelPool> {
    build_model_pool_with_options(cfg, default_provider, web_transport, None)
}

pub fn build_model_pool_with_options(
    cfg: &AppConfig,
    default_provider: Arc<dyn LlmProvider>,
    web_transport: Option<Arc<dyn WebSessionTransport>>,
    on_fallback: Option<FallbackEventCallback>,
) -> Arc<ModelPool> {
    if default_provider.model_name().starts_with("scripted") {
        return Arc::new(ModelPool::single(default_provider));
    }

    let default_model = default_provider.model_name().trim().to_string();
    let is_web_primary = is_web_model_alias(&default_model)
        || WebProviderKind::parse(&cfg.llm.provider).is_some()
        || cfg
            .gateway
            .primary_route
            .as_deref()
            .is_some_and(|r| WebProviderKind::parse(r).is_some());

    let mut key_hasher = DefaultHasher::new();
    config_fingerprint(cfg, None, web_transport.as_ref(), on_fallback.as_ref())
        .hash(&mut key_hasher);
    default_model.hash(&mut key_hasher);
    let key = key_hasher.finish();

    if let Ok(guard) = model_pool_cache().read()
        && let Some((cached_entries, cached_factory)) =
            get_lru_cache(&guard, &MODEL_POOL_CACHE_SEQ, &key)
    {
        return Arc::new(ModelPool::new(
            default_provider,
            cached_entries.clone(),
            Some(Arc::clone(cached_factory)),
        ));
    }

    let profiles = cfg
        .llm
        .effective_profiles(cfg.harness.vision_model.as_deref());
    let mut entries = Vec::with_capacity(profiles.len() + 1);
    let mut has_primary_slot = false;
    for mut profile in profiles {
        let is_primary_or_reasoning = profile.id.eq_ignore_ascii_case("primary")
            || profile.role.eq_ignore_ascii_case("reasoning");
        let is_dedicated_vision_slot = profile.role.eq_ignore_ascii_case("vision");

        // When the user's active primary route is a Web LLM (e.g. `web/gemini/4-hydrogen`),
        // rebind the `primary` / `reasoning` slot to `default_provider` instead of letting
        // a stale API entry in `[[llm.models]]` (e.g. `deepseek-v4.1-flash` or even a legacy
        // vision-capable primary like `gpt-4o`) hijack swarm workers and reasoning turns back
        // to paid API routes. Dedicated `role = "vision"` slots remain preserved.
        if is_web_primary && is_primary_or_reasoning && !is_dedicated_vision_slot {
            has_primary_slot = true;
            profile.model = default_model.clone();
            profile.provider = Some(cfg.llm.provider.clone());
            profile.base_url = None;
            // Consumer WebAccount DOM bridge sends text prompts rather than API `Message.images`
            // payloads, so keep `supports_vision = false` here so dedicated `vision` slots
            // (e.g. `gemma4:31b`) continue serving VisualVerifier / PDF image inspection.
            profile.supports_vision = false;
            entries.push(ModelPoolEntry {
                profile,
                provider: Arc::clone(&default_provider),
            });
            continue;
        }

        profile.supports_vision = profile.supports_vision
            || profile.role.eq_ignore_ascii_case("vision")
            || infer_vision_support(&profile.model);
        match build_provider_for_profile_with_options(
            cfg,
            &profile,
            web_transport.clone(),
            on_fallback.clone(),
        ) {
            Ok(provider) => entries.push(ModelPoolEntry { profile, provider }),
            Err(err) => {
                tracing::warn!(
                    profile_id = %profile.id,
                    model = %profile.model,
                    error = %err,
                    "failed to build provider for model profile; skipping entry"
                );
            }
        }
    }

    if is_web_primary && !has_primary_slot {
        entries.insert(
            0,
            ModelPoolEntry {
                profile: LlmModelProfile {
                    id: "primary".to_string(),
                    label: "Model chính (Web Account)".to_string(),
                    model: default_model.clone(),
                    provider: Some(cfg.llm.provider.clone()),
                    base_url: None,
                    role: "reasoning".to_string(),
                    strengths: "Tài khoản Web đang chọn làm model chính cho lập kế hoạch và thực thi"
                        .to_string(),
                    supports_vision: false,
                },
                provider: Arc::clone(&default_provider),
            },
        );
    }

    let cfg_clone = cfg.clone();
    let wt_clone = web_transport.clone();
    let fb_clone = on_fallback.clone();
    let factory: ModelFactory = Arc::new(move |name: &str| {
        build_provider_for_model_name_with_options(
            &cfg_clone,
            name,
            wt_clone.clone(),
            fb_clone.clone(),
        )
    });

    if let Ok(mut guard) = model_pool_cache().write() {
        insert_lru_cache(
            &mut guard,
            &MODEL_POOL_CACHE_SEQ,
            MAX_CACHED_MODEL_POOLS,
            key,
            (entries.clone(), Arc::clone(&factory)),
        );
    }

    Arc::new(ModelPool::new(default_provider, entries, Some(factory)))
}

pub fn build_vision_provider(cfg: &AppConfig) -> Option<Arc<dyn LlmProvider>> {
    build_vision_provider_with_options(cfg, None, None)
}

pub fn build_vision_provider_with_web_transport(
    cfg: &AppConfig,
    web_transport: Option<Arc<dyn WebSessionTransport>>,
) -> Option<Arc<dyn LlmProvider>> {
    build_vision_provider_with_options(cfg, web_transport, None)
}

pub fn build_vision_provider_with_options(
    cfg: &AppConfig,
    web_transport: Option<Arc<dyn WebSessionTransport>>,
    on_fallback: Option<FallbackEventCallback>,
) -> Option<Arc<dyn LlmProvider>> {
    let vm = cfg
        .harness
        .vision_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    build_provider_for_model_name_with_options(cfg, vm, web_transport, on_fallback)
}

/// Builds a lightweight provider for background tasks (e.g. title summary, keyword extraction)
/// using `llm.fast_model` or a non-web API/Ollama route so slow consumer WebAccount tabs are
/// never consumed by background housekeeping.
pub fn build_fast_provider(cfg: &AppConfig) -> Option<Arc<dyn LlmProvider>> {
    if cfg.llm.provider.trim().eq_ignore_ascii_case("scripted") {
        return None;
    }

    if let Some(fast) = cfg
        .llm
        .fast_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !is_web_model_alias(s))
    {
        let mut non_web_cfg = cfg.clone();
        non_web_cfg.gateway.routes.retain(|r| {
            r.enabled
                && ProviderKind::parse(&r.provider) != Some(ProviderKind::WebAccount)
                && !is_web_model_alias(&r.model)
        });
        if is_web_model_alias(&non_web_cfg.llm.model)
            || ProviderKind::parse(&non_web_cfg.llm.provider) == Some(ProviderKind::WebAccount)
        {
            non_web_cfg.llm.provider = "ollama".to_string();
        }
        if let Some(p) = build_provider_for_model_name(&non_web_cfg, fast) {
            return Some(p);
        }
    }

    // If no explicit fast_model, pick the first enabled non-web gateway route if available.
    if let Some(route) = cfg.gateway.routes.iter().find(|r| {
        r.enabled
            && ProviderKind::parse(&r.provider) != Some(ProviderKind::WebAccount)
            && !is_web_model_alias(&r.model)
    }) {
        let mut non_web_cfg = cfg.clone();
        non_web_cfg.gateway.routes = vec![route.clone()];
        non_web_cfg.gateway.primary_route = Some(route.id.clone());
        non_web_cfg.gateway.fallback_routes.clear();
        if let Ok(gw) = build_gateway(&non_web_cfg) {
            return Some(gw as Arc<dyn LlmProvider>);
        }
    }

    // If the primary provider is already a non-web API/Ollama model, use it.
    if !is_web_model_alias(&cfg.llm.model)
        && ProviderKind::parse(&cfg.llm.provider) != Some(ProviderKind::WebAccount)
    {
        return build_provider_for_model_name(cfg, &cfg.llm.model);
    }

    None
}

pub async fn check_vision_status(cfg: &AppConfig) -> VisionStatusDto {
    let recommended = recommended_cloud_vision_models();
    let profiles = cfg
        .llm
        .effective_profiles(cfg.harness.vision_model.as_deref());
    let legacy_vision_model = cfg
        .harness
        .vision_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if cfg.llm.provider.eq_ignore_ascii_case("scripted") {
        let vision_model = legacy_vision_model.or_else(|| {
            profiles
                .iter()
                .find(|p| p.supports_vision || p.role.eq_ignore_ascii_case("vision"))
                .map(|p| p.model.clone())
        });
        return VisionStatusDto {
            provider: cfg.llm.provider.clone(),
            primary_model: cfg.llm.model.clone(),
            primary_supports_vision: true,
            vision_model,
            vision_model_supports_vision: true,
            effective_vision_ready: true,
            warning_vi: None,
            guidance_vi: None,
            recommended_cloud_models: recommended,
        };
    }

    let is_global_cloud_or_gateway = is_openai_compatible_mode(&cfg.llm.provider)
        || is_gateway_provider_mode(&cfg.llm.provider)
        || gateway_flags_active(cfg);

    #[derive(Clone)]
    enum ProfileResolution {
        Static(bool),
        OllamaProbe {
            base_url: String,
            model: String,
        },
    }

    let mut pending_probes: HashMap<(String, String), String> = HashMap::new();
    let mut profile_resolutions: Vec<(LlmModelProfile, ProfileResolution)> =
        Vec::with_capacity(profiles.len());

    for profile in &profiles {
        let p_provider = profile
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(cfg.llm.provider.as_str());
        let p_base_url = profile
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(cfg.llm.base_url.as_str());

        let res = if p_provider.eq_ignore_ascii_case("scripted") {
            ProfileResolution::Static(true)
        } else if is_openai_compatible_mode(p_provider)
            || is_gateway_provider_mode(p_provider)
            || gateway_flags_active(cfg)
        {
            ProfileResolution::Static(infer_vision_support(&profile.model))
        } else {
            let key = (p_base_url.to_string(), profile.model.clone());
            pending_probes
                .entry(key)
                .or_insert_with(|| p_provider.to_string());
            ProfileResolution::OllamaProbe {
                base_url: p_base_url.to_string(),
                model: profile.model.clone(),
            }
        };
        profile_resolutions.push((profile.clone(), res));
    }

    let primary_needs_probe = !is_global_cloud_or_gateway
        && !profiles
            .iter()
            .any(|p| p.model.eq_ignore_ascii_case(cfg.llm.model.trim()));
    if primary_needs_probe {
        pending_probes
            .entry((cfg.llm.base_url.clone(), cfg.llm.model.clone()))
            .or_insert_with(|| cfg.llm.provider.clone());
    }

    let legacy_needs_probe = legacy_vision_model.as_deref().is_some_and(|vm| {
        !is_global_cloud_or_gateway
            && !profiles.iter().any(|p| p.model.eq_ignore_ascii_case(vm))
    });
    if legacy_needs_probe && let Some(vm) = legacy_vision_model.as_deref() {
        pending_probes
            .entry((cfg.llm.base_url.clone(), vm.to_string()))
            .or_insert_with(|| cfg.llm.provider.clone());
    }

    let mut resolved_caps: HashMap<(String, String), bool> =
        HashMap::with_capacity(pending_probes.len());
    let mut cache_misses: Vec<(String, String, String)> = Vec::new();
    let now = Instant::now();
    if !pending_probes.is_empty()
        && let Ok(guard) = vision_capability_cache().read()
    {
        for ((base_url, model), provider) in pending_probes {
            let cache_key = (base_url.clone(), model.clone());
            if let Some((ts, caps)) = guard.get(&cache_key)
                && now.duration_since(*ts) < VISION_CAPABILITY_CACHE_TTL
            {
                resolved_caps.insert(cache_key, caps.supports_vision);
            } else {
                cache_misses.push((base_url, model, provider));
            }
        }
    } else {
        for ((base_url, model), provider) in pending_probes {
            cache_misses.push((base_url, model, provider));
        }
    }

    if !cache_misses.is_empty() {
        // Resolve unique provider API keys off the async worker thread once for cold misses.
        let unique_providers: Vec<String> = cache_misses
            .iter()
            .map(|(_, _, p)| p.clone())
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();
        let key_map: HashMap<String, Option<String>> = tokio::task::spawn_blocking(move || {
            unique_providers
                .into_iter()
                .map(|p| {
                    let k = resolve_provider_api_key(&p);
                    (p, k)
                })
                .collect()
        })
        .await
        .unwrap_or_default();

        let mut join_set = tokio::task::JoinSet::new();
        for (base_url, model, provider) in cache_misses {
            let api_key = key_map.get(&provider).cloned().flatten();
            join_set.spawn(async move {
                let caps =
                    probe_ollama_model_capabilities(&base_url, &model, api_key.as_deref()).await;
                ((base_url, model), caps)
            });
        }

        let mut newly_probed = Vec::new();
        while let Some(joined) = join_set.join_next().await {
            if let Ok((cache_key, caps)) = joined {
                resolved_caps.insert(cache_key.clone(), caps.supports_vision);
                newly_probed.push((cache_key, caps));
            }
        }

        if !newly_probed.is_empty()
            && let Ok(mut guard) = vision_capability_cache().write()
        {
            if guard.len() + newly_probed.len() > MAX_CACHED_VISION_CAPABILITIES {
                guard.clear();
            }
            let ts = Instant::now();
            for (k, v) in newly_probed {
                guard.insert(k, (ts, v));
            }
        }
    }

    let probed_profiles: Vec<(LlmModelProfile, bool)> = profile_resolutions
        .into_iter()
        .map(|(profile, res)| {
            let supports = match res {
                ProfileResolution::Static(v) => v,
                ProfileResolution::OllamaProbe { base_url, model } => resolved_caps
                    .get(&(base_url, model.clone()))
                    .copied()
                    .unwrap_or_else(|| infer_vision_support(&model)),
            };
            (profile, supports)
        })
        .collect();

    let primary_supports_vision = if let Some((_, supports)) = probed_profiles
        .iter()
        .find(|(p, _)| p.model.eq_ignore_ascii_case(cfg.llm.model.trim()))
    {
        *supports
    } else if is_global_cloud_or_gateway {
        infer_vision_support(&cfg.llm.model)
    } else {
        resolved_caps
            .get(&(cfg.llm.base_url.clone(), cfg.llm.model.clone()))
            .copied()
            .unwrap_or_else(|| infer_vision_support(&cfg.llm.model))
    };

    let legacy_vision_supports = match legacy_vision_model.as_deref() {
        Some(vm) => {
            if let Some((_, supports)) = probed_profiles
                .iter()
                .find(|(p, _)| p.model.eq_ignore_ascii_case(vm))
            {
                *supports
            } else if is_global_cloud_or_gateway {
                infer_vision_support(vm)
            } else {
                resolved_caps
                    .get(&(cfg.llm.base_url.clone(), vm.to_string()))
                    .copied()
                    .unwrap_or_else(|| infer_vision_support(vm))
            }
        }
        None => false,
    };

    let vision_profile_match = probed_profiles
        .iter()
        .find(|(p, ok)| *ok && p.role.eq_ignore_ascii_case("vision"))
        .or_else(|| {
            probed_profiles
                .iter()
                .find(|(p, ok)| *ok && !p.model.eq_ignore_ascii_case(cfg.llm.model.trim()))
        })
        .or_else(|| probed_profiles.iter().find(|(_, ok)| *ok));

    let (vision_model, vision_model_supports_vision) = if let Some(vm) =
        legacy_vision_model.as_ref().filter(|_| legacy_vision_supports)
    {
        (Some(vm.clone()), true)
    } else if let Some((profile, _)) = vision_profile_match {
        (Some(profile.model.clone()), true)
    } else {
        let fallback_vm = legacy_vision_model.or_else(|| {
            probed_profiles
                .iter()
                .find(|(p, _)| p.role.eq_ignore_ascii_case("vision"))
                .map(|(p, _)| p.model.clone())
        });
        (fallback_vm, false)
    };

    let any_profile_vision = probed_profiles.iter().any(|(_, ok)| *ok);
    let effective_vision_ready =
        primary_supports_vision || vision_model_supports_vision || any_profile_vision;
    let (warning_vi, guidance_vi) = if effective_vision_ready {
        (None, None)
    } else {
        let warn = match vision_model.as_deref() {
            Some(vm) => format!(
                "Model chính `{}` và Vision Model `{vm}` đều chưa hỗ trợ đọc ảnh (Vision).",
                cfg.llm.model
            ),
            None => format!(
                "Model chính `{}` không hỗ trợ đọc ảnh/bản vẽ (Vision) và chưa cấu hình Vision Model bổ trợ.",
                cfg.llm.model
            ),
        };
        let guide = "Vào Cài đặt → Vision Model và chọn một model hỗ trợ Vision trên Ollama Cloud (khuyên dùng: `gemma4:31b`, hoặc `kimi-k3`, `glm-5.4`, `mistral-large-4`, `deepseek-v4.1-flash`) để agent đọc được trang PDF bản vẽ/ảnh và chạy Visual Verifier.".to_string();
        (Some(warn), Some(guide))
    };

    VisionStatusDto {
        provider: cfg.llm.provider.clone(),
        primary_model: cfg.llm.model.clone(),
        primary_supports_vision,
        vision_model,
        vision_model_supports_vision,
        effective_vision_ready,
        warning_vi,
        guidance_vi,
        recommended_cloud_models: recommended,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_types::{GatewayPricingOverride, GatewayRetryConfig, GatewayRouteConfig};

    #[test]
    fn build_provider_preserves_scripted_and_routes_gateway_modes() {
        let mut cfg = AppConfig::default();
        cfg.gateway.enabled = true;
        cfg.gateway.routes.push(GatewayRouteConfig {
            id: "claude-main".to_string(),
            provider: "anthropic".to_string(),
            base_url: Some("http://127.0.0.1:9999".to_string()),
            model: "claude-sonnet-4-20250514".to_string(),
            ..Default::default()
        });

        // Scripted override still yields ScriptedProvider even when gateway.enabled = true.
        let scripted = build_provider(
            &cfg,
            ProviderPurpose::Chat {
                prompt: "hello".to_string(),
            },
            Some("scripted"),
        )
        .expect("scripted provider");
        assert_eq!(scripted.model_name(), "scripted-m1");

        // Gateway enabled returns gateway's primary route model.
        let gw_provider = build_provider(
            &cfg,
            ProviderPurpose::Chat {
                prompt: "hello".to_string(),
            },
            None,
        )
        .expect("gateway provider");
        assert_eq!(gw_provider.model_name(), "claude-sonnet-4-20250514");

        // Explicit Stage 1 ollama without gateway flags preserves OllamaProvider.
        let mut ollama_cfg = AppConfig::default();
        ollama_cfg.llm.provider = "ollama".to_string();
        ollama_cfg.llm.base_url = "http://127.0.0.1:11434".to_string();
        ollama_cfg.llm.model = "qwen3:8b".to_string();
        let ollama = build_provider(
            &ollama_cfg,
            ProviderPurpose::Chat {
                prompt: "hi".to_string(),
            },
            None,
        )
        .expect("ollama provider");
        assert_eq!(ollama.model_name(), "qwen3:8b");
    }

    #[test]
    fn build_gateway_applies_primary_fallback_retry_and_pricing_overrides() {
        let mut cfg = AppConfig::default();
        cfg.gateway.enabled = true;
        cfg.gateway.primary_route = Some("anthropic-primary".to_string());
        cfg.gateway.fallback_routes = vec!["openai-backup".to_string(), "local-bridge".to_string()];
        cfg.gateway.fallback_on_context_length = true;
        cfg.gateway.retry = GatewayRetryConfig {
            max_retries: 3,
            base_delay_ms: 150,
            max_delay_ms: 2500,
        };
        cfg.gateway.routes = vec![
            GatewayRouteConfig {
                id: "openai-backup".to_string(),
                provider: "openai".to_string(),
                base_url: None,
                model: "gpt-4o".to_string(),
                ..Default::default()
            },
            GatewayRouteConfig {
                id: "anthropic-primary".to_string(),
                provider: "anthropic".to_string(),
                base_url: None,
                model: "claude-sonnet-4-20250514".to_string(),
                ..Default::default()
            },
            GatewayRouteConfig {
                id: "local-bridge".to_string(),
                provider: "local_bridge".to_string(),
                base_url: None,
                model: "qwen3:8b".to_string(),
                ..Default::default()
            },
        ];
        cfg.gateway.pricing.insert(
            "qwen3:8b".to_string(),
            GatewayPricingOverride {
                input_per_million_usd: 0.2,
                output_per_million_usd: 0.8,
                cache_read_per_million_usd: Some(0.05),
            },
        );

        let gw = build_gateway(&cfg).expect("build gateway");
        assert_eq!(
            gw.route_order(),
            vec![
                "anthropic-primary".to_string(),
                "openai-backup".to_string(),
                "local-bridge".to_string(),
            ]
        );
        assert_eq!(gw.retry_policy().max_retries, 3);
        assert_eq!(gw.retry_policy().base_delay_ms, 150);
        assert!(gw.fallback_policy().fallback_on_context_length);

        let summaries = gw.describe_routes();
        assert_eq!(summaries.len(), 3);
        assert!(summaries[0].is_primary);
        assert_eq!(summaries[0].id, "anthropic-primary");
        assert_eq!(summaries[2].id, "local-bridge");
        assert!((summaries[2].input_per_million_usd - 0.2).abs() < 1e-9);
        assert_eq!(summaries[2].cache_read_per_million_usd, Some(0.05));
    }

    #[test]
    fn build_gateway_with_override_handles_provider_aliases_without_routes() {
        let mut cfg = AppConfig::default();
        cfg.llm.model = "gemini-2.5-flash".to_string();
        let gw = build_gateway_with_override(&cfg, Some("google_gemini")).expect("gemini gateway");
        let routes = gw.describe_routes();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].kind, ProviderKind::Gemini);
        assert_eq!(routes[0].model, "gemini-2.5-flash");

        let bridge = build_gateway_with_override(&cfg, Some("local-bridge")).expect("bridge gw");
        assert_eq!(bridge.describe_routes()[0].kind, ProviderKind::LocalBridge);
    }

    #[test]
    fn build_provider_for_profile_routes_vision_profile_when_gateway_enabled() {
        let mut cfg = AppConfig::default();
        cfg.llm.provider = "ollama".to_string();
        cfg.llm.base_url = "https://ollama.com".to_string();
        cfg.llm.model = "deepseek-v4.1-flash".to_string();
        cfg.harness.vision_model = Some("gemma4:31b".to_string());
        cfg.gateway.enabled = true;
        cfg.gateway.primary_route = Some("ollama-primary".to_string());
        cfg.gateway.fallback_routes = vec!["ollama-fallback".to_string()];
        cfg.gateway.routes = vec![
            GatewayRouteConfig {
                id: "ollama-primary".to_string(),
                provider: "ollama".to_string(),
                base_url: Some("https://ollama.com".to_string()),
                model: "deepseek-v4.1-flash".to_string(),
                ..Default::default()
            },
            GatewayRouteConfig {
                id: "ollama-fallback".to_string(),
                provider: "ollama".to_string(),
                base_url: Some("https://ollama.com".to_string()),
                model: "gpt-oss:120b".to_string(),
                ..Default::default()
            },
            GatewayRouteConfig {
                id: "ollama-vision".to_string(),
                provider: "ollama".to_string(),
                base_url: Some("https://ollama.com".to_string()),
                model: "gemma4:31b".to_string(),
                ..Default::default()
            },
        ];

        let vision_profile = LlmModelProfile {
            id: "vision".to_string(),
            label: "Vision".to_string(),
            model: "gemma4:31b".to_string(),
            provider: None,
            base_url: None,
            role: "vision".to_string(),
            strengths: "Vision".to_string(),
            supports_vision: true,
        };
        let provider = build_provider_for_profile(&cfg, &vision_profile).expect("vision gateway");
        assert_eq!(provider.model_name(), "gemma4:31b");
    }

    #[test]
    fn effective_base_url_prevents_cross_provider_clobbering() {
        assert_eq!(
            effective_base_url_for_mode("https://ollama.com", ProviderKind::OpenAiCompatible),
            "https://api.openai.com"
        );
        assert_eq!(
            effective_base_url_for_mode("https://ollama.com/v1/", ProviderKind::OpenAiCompatible),
            "https://api.openai.com"
        );
        assert_eq!(
            effective_base_url_for_mode("https://ollama.com", ProviderKind::Anthropic),
            "https://api.anthropic.com"
        );
        assert_eq!(
            effective_base_url_for_mode("https://ollama.com", ProviderKind::Gemini),
            "https://generativelanguage.googleapis.com"
        );
        assert_eq!(
            effective_base_url_for_mode("https://api.openai.com/v1", ProviderKind::Anthropic),
            "https://api.anthropic.com"
        );
        assert_eq!(
            effective_base_url_for_mode("https://api.anthropic.com", ProviderKind::Ollama),
            "http://127.0.0.1:11434"
        );
        // Valid provider-specific and custom URLs are preserved.
        assert_eq!(
            effective_base_url_for_mode("https://ollama.com", ProviderKind::Ollama),
            "https://ollama.com"
        );
        assert_eq!(
            effective_base_url_for_mode("http://127.0.0.1:8080/v1", ProviderKind::OpenAiCompatible),
            "http://127.0.0.1:8080/v1"
        );
        assert_eq!(
            effective_base_url_for_mode("https://openrouter.ai/api/v1", ProviderKind::OpenAiCompatible),
            "https://openrouter.ai/api/v1"
        );
    }

    #[test]
    fn gateway_and_model_pool_caches_reuse_identical_configs_and_invalidate_on_change() {
        let mut cfg = AppConfig::default();
        cfg.gateway.enabled = true;
        cfg.gateway.routes.push(GatewayRouteConfig {
            id: "local-main".to_string(),
            provider: "ollama".to_string(),
            base_url: Some("http://127.0.0.1:11434".to_string()),
            model: "qwen3:8b".to_string(),
            ..Default::default()
        });

        let gw1 = build_gateway(&cfg).unwrap();
        let gw2 = build_gateway(&cfg).unwrap();
        assert!(Arc::ptr_eq(&gw1, &gw2));

        let mut changed = cfg.clone();
        changed.gateway.routes[0].model = "qwen3:14b".to_string();
        let gw3 = build_gateway(&changed).unwrap();
        assert!(!Arc::ptr_eq(&gw1, &gw3));

        let p1 = build_provider(
            &cfg,
            ProviderPurpose::Chat {
                prompt: "a".to_string(),
            },
            None,
        )
        .unwrap();
        let p2 = build_provider(
            &cfg,
            ProviderPurpose::Chat {
                prompt: "b".to_string(),
            },
            None,
        )
        .unwrap();
        let pool1 = build_model_pool(&cfg, p1);
        let pool2 = build_model_pool(&cfg, p2);
        assert_eq!(pool1.entries().len(), pool2.entries().len());
        if let (Some(e1), Some(e2)) = (pool1.entries().first(), pool2.entries().first()) {
            assert!(Arc::ptr_eq(&e1.provider, &e2.provider));
        }
    }

    #[test]
    fn gateway_cache_evicts_oldest_entry_instead_of_clearing_all() {
        let mut map: HashMap<u64, LruEntry<&'static str>> = HashMap::new();
        let seq = AtomicU64::new(0);
        let cap = 4;

        insert_lru_cache(&mut map, &seq, cap, 10, "oldest");
        insert_lru_cache(&mut map, &seq, cap, 20, "second");
        insert_lru_cache(&mut map, &seq, cap, 30, "third");
        insert_lru_cache(&mut map, &seq, cap, 40, "fourth");
        assert_eq!(map.len(), 4);

        // Updating an existing key refreshes its access tick without evicting any entry.
        insert_lru_cache(&mut map, &seq, cap, 10, "oldest-refreshed");
        assert_eq!(map.len(), 4);
        assert_eq!(map.get(&10).map(|e| e.value), Some("oldest-refreshed"));

        // Inserting a brand-new key evicts only key 20 (now LRU), keeping all others intact.
        insert_lru_cache(&mut map, &seq, cap, 50, "fifth");
        assert_eq!(map.len(), 4);
        assert!(!map.contains_key(&20));
        assert!(map.contains_key(&10));
        assert!(map.contains_key(&30));
        assert!(map.contains_key(&40));
        assert!(map.contains_key(&50));
    }

    #[test]
    fn lru_cache_read_hit_protects_entry_from_eviction() {
        let mut map: HashMap<u64, LruEntry<&'static str>> = HashMap::new();
        let seq = AtomicU64::new(0);
        let cap = 3;

        insert_lru_cache(&mut map, &seq, cap, 1, "first");
        insert_lru_cache(&mut map, &seq, cap, 2, "second");
        insert_lru_cache(&mut map, &seq, cap, 3, "third");

        // Read hit on key 1 bumps its AtomicU64 tick, making key 2 the least recently used.
        assert_eq!(get_lru_cache(&map, &seq, &1), Some(&"first"));

        // Inserting key 4 must evict key 2 (unread), NOT key 1 (recently read).
        insert_lru_cache(&mut map, &seq, cap, 4, "fourth");
        assert_eq!(map.len(), 3);
        assert!(map.contains_key(&1));
        assert!(!map.contains_key(&2));
        assert!(map.contains_key(&3));
        assert!(map.contains_key(&4));

        // Read hit on key 3 then insert key 5 must evict key 1 (older than 3 and 4).
        assert_eq!(get_lru_cache(&map, &seq, &3), Some(&"third"));
        insert_lru_cache(&mut map, &seq, cap, 5, "fifth");
        assert!(!map.contains_key(&1));
        assert!(map.contains_key(&3));
        assert!(map.contains_key(&4));
        assert!(map.contains_key(&5));
    }

    #[tokio::test]
    async fn check_vision_status_probes_in_parallel_and_hits_ttl_cache() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let in_flight_srv = Arc::clone(&in_flight);
        let max_srv = Arc::clone(&max_in_flight);

        let srv = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let hits_req = Arc::clone(&hits_srv);
                let in_flight_req = Arc::clone(&in_flight_srv);
                let max_req = Arc::clone(&max_srv);
                tokio::spawn(async move {
                    hits_req.fetch_add(1, Ordering::SeqCst);
                    let cur = in_flight_req.fetch_add(1, Ordering::SeqCst) + 1;
                    max_req.fetch_max(cur, Ordering::SeqCst);
                    let mut buf = [0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap();
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let has_vision = req.contains("gemma4");
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    let body = if has_vision {
                        r#"{"capabilities":["completion","vision","tools"]}"#
                    } else {
                        r#"{"capabilities":["completion","tools"]}"#
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                    in_flight_req.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });

        let mut cfg = AppConfig::default();
        cfg.llm.provider = "ollama".to_string();
        cfg.llm.base_url = format!("http://{addr}");
        cfg.llm.model = "qwen3-custom".to_string();
        cfg.harness.vision_model = Some("gemma4-custom".to_string());
        cfg.llm.models = vec![
            LlmModelProfile {
                id: "m1".to_string(),
                label: "M1".to_string(),
                model: "qwen3-custom".to_string(),
                provider: Some("ollama".to_string()),
                base_url: None,
                role: "general".to_string(),
                strengths: String::new(),
                supports_vision: false,
            },
            LlmModelProfile {
                id: "m2".to_string(),
                label: "M2".to_string(),
                model: "llama-custom".to_string(),
                provider: Some("ollama".to_string()),
                base_url: None,
                role: "fast".to_string(),
                strengths: String::new(),
                supports_vision: false,
            },
            LlmModelProfile {
                id: "m3".to_string(),
                label: "M3".to_string(),
                model: "gemma4-custom".to_string(),
                provider: Some("ollama".to_string()),
                base_url: None,
                role: "vision".to_string(),
                strengths: String::new(),
                supports_vision: false,
            },
        ];

        let dto1 = check_vision_status(&cfg).await;
        srv.await.unwrap();

        assert!(dto1.effective_vision_ready);
        assert!(dto1.vision_model_supports_vision);
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        assert!(
            max_in_flight.load(Ordering::SeqCst) >= 2,
            "expected concurrent Ollama probes, max_in_flight={}",
            max_in_flight.load(Ordering::SeqCst)
        );

        // Second call should be served completely from TTL cache with zero HTTP hits.
        let dto2 = check_vision_status(&cfg).await;
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        assert_eq!(dto2.effective_vision_ready, dto1.effective_vision_ready);
    }

    #[tokio::test]
    async fn web_account_gemini_routing_never_falls_back_to_chatgpt() {
        use llm_gateway::web_transport::{
            WebAccountInfo, WebProviderStatus, WebStreamEvent,
        };
        use std::sync::Mutex as StdMutex;
        use tokio::sync::mpsc;

        struct RecordingWebTransport {
            calls: StdMutex<Vec<(WebProviderKind, Option<String>)>>,
        }

        impl RecordingWebTransport {
            fn new() -> Self {
                Self {
                    calls: StdMutex::new(Vec::new()),
                }
            }

            fn take_calls(&self) -> Vec<(WebProviderKind, Option<String>)> {
                std::mem::take(&mut *self.calls.lock().unwrap())
            }
        }

        #[async_trait::async_trait]
        impl WebSessionTransport for RecordingWebTransport {
            async fn send_prompt(
                &self,
                provider: WebProviderKind,
                request_id: &str,
                prompt: &str,
                is_new_chat: bool,
            ) -> llm_gateway::GatewayResult<mpsc::Receiver<WebStreamEvent>> {
                self.send_prompt_with_model(provider, request_id, prompt, is_new_chat, None)
                    .await
            }

            async fn send_prompt_with_model(
                &self,
                provider: WebProviderKind,
                _request_id: &str,
                _prompt: &str,
                _is_new_chat: bool,
                model_variant: Option<&str>,
            ) -> llm_gateway::GatewayResult<mpsc::Receiver<WebStreamEvent>> {
                self.calls
                    .lock()
                    .unwrap()
                    .push((provider, model_variant.map(str::to_string)));
                let (tx, rx) = mpsc::channel(4);
                let reply = format!("hello from {}", provider.display_label());
                tokio::spawn(async move {
                    let _ = tx.send(WebStreamEvent::Delta(reply)).await;
                    let _ = tx.send(WebStreamEvent::Done).await;
                });
                Ok(rx)
            }

            async fn check_status(&self, provider: WebProviderKind) -> WebAccountInfo {
                WebAccountInfo {
                    provider,
                    status: WebProviderStatus::Connected,
                    display_name: Some(provider.display_label().to_string()),
                    last_verified_at: Some(1_700_000_000),
                }
            }
        }

        let transport = Arc::new(RecordingWebTransport::new());
        let transport_dyn: Arc<dyn WebSessionTransport> = transport.clone();

        // Multi-route config where ChatGPT Web is listed BEFORE Gemini Web.
        let mut cfg = AppConfig::default();
        cfg.llm.provider = "gemini_web".to_string();
        cfg.llm.model = "web/gemini-default".to_string();
        cfg.gateway.enabled = true;
        cfg.gateway.primary_route = Some("web/gemini-default".to_string());
        cfg.gateway.routes = vec![
            GatewayRouteConfig {
                id: "web/chatgpt-default".to_string(),
                provider: "chatgpt_web".to_string(),
                model: "web/chatgpt-default".to_string(),
                enabled: true,
                ..Default::default()
            },
            GatewayRouteConfig {
                id: "web/gemini-default".to_string(),
                provider: "gemini_web".to_string(),
                model: "web/gemini-default".to_string(),
                enabled: true,
                ..Default::default()
            },
        ];

        let req = || ChatRequest {
            messages: vec![Message::user("Who are you?")],
            tools: Vec::new(),
        };

        // 1. Override "gemini_web" must route to GeminiWeb, NOT the first WebAccount (ChatGptWeb).
        let p1 = build_provider_with_web_transport(
            &cfg,
            ProviderPurpose::Chat { prompt: "hi".into() },
            Some("gemini_web"),
            Some(Arc::clone(&transport_dyn)),
        )
        .expect("build gemini_web override");
        let r1 = p1.chat(req()).await.expect("chat gemini_web");
        assert!(r1.content.contains("Gemini"), "unexpected reply: {}", r1.content);
        assert_eq!(transport.take_calls(), vec![(WebProviderKind::GeminiWeb, None)]);

        // 2. Override "web/gemini/4-neon" must route to GeminiWeb with variant "4-neon".
        let p2 = build_provider_with_web_transport(
            &cfg,
            ProviderPurpose::Chat { prompt: "hi".into() },
            Some("web/gemini/4-neon"),
            Some(Arc::clone(&transport_dyn)),
        )
        .expect("build gemini variant override");
        let r2 = p2.chat(req()).await.expect("chat gemini variant");
        assert!(r2.content.contains("Gemini"), "unexpected reply: {}", r2.content);
        assert_eq!(
            transport.take_calls(),
            vec![(WebProviderKind::GeminiWeb, Some("4-neon".to_string()))]
        );

        // 3. Generic "web_account" override must preserve primary_route = web/gemini-default.
        let p3 = build_provider_with_web_transport(
            &cfg,
            ProviderPurpose::Chat { prompt: "hi".into() },
            Some("web_account"),
            Some(Arc::clone(&transport_dyn)),
        )
        .expect("build web_account override");
        let r3 = p3.chat(req()).await.expect("chat web_account");
        assert!(r3.content.contains("Gemini"), "unexpected reply: {}", r3.content);
        assert_eq!(transport.take_calls(), vec![(WebProviderKind::GeminiWeb, None)]);

        // 4. Model-name lookup for "web/gemini/pro" must route to GeminiWeb, not mutate ChatGPT route.
        let p4 = build_provider_for_model_name_with_web_transport(
            &cfg,
            "web/gemini/pro",
            Some(Arc::clone(&transport_dyn)),
        )
        .expect("build provider for web/gemini/pro");
        let r4 = p4.chat(req()).await.expect("chat web/gemini/pro");
        assert!(r4.content.contains("Gemini"), "unexpected reply: {}", r4.content);
        assert_eq!(
            transport.take_calls(),
            vec![(WebProviderKind::GeminiWeb, Some("pro".to_string()))]
        );

        // 5. Empty gateway.routes + stale cfg.llm.model = "web/chatgpt-default" + override "gemini_web"
        // must synthesize GeminiWeb (NOT inherit ChatGPT model alias!).
        let mut stale_cfg = AppConfig::default();
        stale_cfg.llm.provider = "chatgpt_web".to_string();
        stale_cfg.llm.model = "web/chatgpt-default".to_string();
        stale_cfg.gateway.routes.clear();
        let p5 = build_provider_with_web_transport(
            &stale_cfg,
            ProviderPurpose::Chat { prompt: "hi".into() },
            Some("gemini_web"),
            Some(Arc::clone(&transport_dyn)),
        )
        .expect("synthesize gemini_web despite stale chatgpt model");
        let r5 = p5.chat(req()).await.expect("chat synthesized gemini_web");
        assert!(r5.content.contains("Gemini"), "unexpected reply: {}", r5.content);
        assert_eq!(transport.take_calls(), vec![(WebProviderKind::GeminiWeb, None)]);
    }

    #[test]
    fn direct_provider_cache_reuses_identical_configs_and_invalidates_on_change() {
        let mut cfg = AppConfig::default();
        cfg.llm.provider = "ollama".to_string();
        cfg.llm.base_url = "http://127.0.0.1:11434".to_string();
        cfg.llm.model = "qwen3:8b".to_string();
        cfg.gateway.enabled = false;
        cfg.gateway.routes.clear();
        cfg.gateway.fallback_routes.clear();

        let p1 = build_provider(
            &cfg,
            ProviderPurpose::Chat {
                prompt: "a".to_string(),
            },
            None,
        )
        .expect("ollama p1");
        let p2 = build_provider(
            &cfg,
            ProviderPurpose::Chat {
                prompt: "b".to_string(),
            },
            None,
        )
        .expect("ollama p2");
        assert!(Arc::ptr_eq(&p1, &p2));

        let mut changed = cfg.clone();
        changed.llm.model = "qwen3:14b".to_string();
        let p3 = build_provider(
            &changed,
            ProviderPurpose::Chat {
                prompt: "c".to_string(),
            },
            None,
        )
        .expect("ollama p3");
        assert!(!Arc::ptr_eq(&p1, &p3));
    }

    #[tokio::test]
    async fn web_primary_model_pool_keeps_reasoning_on_web_instead_of_stale_api_slot() {
        use llm_gateway::web_transport::{WebAccountInfo, WebProviderStatus, WebStreamEvent};
        use tokio::sync::mpsc;

        struct EchoWebTransport;
        #[async_trait::async_trait]
        impl WebSessionTransport for EchoWebTransport {
            async fn send_prompt(
                &self,
                provider: WebProviderKind,
                _request_id: &str,
                _prompt: &str,
                _is_new_chat: bool,
            ) -> llm_gateway::GatewayResult<mpsc::Receiver<WebStreamEvent>> {
                let (tx, rx) = mpsc::channel(4);
                let label = provider.display_label().to_string();
                tokio::spawn(async move {
                    let _ = tx.send(WebStreamEvent::Delta(label)).await;
                    let _ = tx.send(WebStreamEvent::Done).await;
                });
                Ok(rx)
            }

            async fn check_status(&self, provider: WebProviderKind) -> WebAccountInfo {
                WebAccountInfo {
                    provider,
                    status: WebProviderStatus::Connected,
                    display_name: Some("Gemini".into()),
                    last_verified_at: Some(1_700_000_000),
                }
            }
        }

        // Exact reproduction of real user config.toml where primary is `gemini_web`
        // (`web/gemini/4-hydrogen`) while `[[llm.models]]` still contains legacy
        // `primary = deepseek-v4.1-flash` and `vision = gemma4:31b`.
        let mut cfg = AppConfig::default();
        cfg.llm.provider = "gemini_web".to_string();
        cfg.llm.base_url = "https://ollama.com".to_string();
        cfg.llm.model = "web/gemini/4-hydrogen".to_string();
        cfg.llm.models = vec![
            LlmModelProfile {
                id: "primary".to_string(),
                label: "Model chính (Suy luận sâu)".to_string(),
                model: "deepseek-v4.1-flash".to_string(),
                provider: None,
                base_url: None,
                role: "reasoning".to_string(),
                strengths: "Suy luận sâu".to_string(),
                supports_vision: false,
            },
            LlmModelProfile {
                id: "vision".to_string(),
                label: "Vision Model".to_string(),
                model: "gemma4:31b".to_string(),
                provider: None,
                base_url: None,
                role: "vision".to_string(),
                strengths: "Đọc ảnh".to_string(),
                supports_vision: true,
            },
        ];
        cfg.gateway.enabled = true;
        cfg.gateway.primary_route = Some("web/gemini-default".to_string());
        cfg.gateway.fallback_routes = vec!["ollama-fallback".to_string()];
        cfg.gateway.routes = vec![
            GatewayRouteConfig {
                id: "ollama-primary".to_string(),
                provider: "ollama".to_string(),
                base_url: Some("https://ollama.com".to_string()),
                model: "deepseek-v4.1-flash".to_string(),
                enabled: true,
                ..Default::default()
            },
            GatewayRouteConfig {
                id: "ollama-fallback".to_string(),
                provider: "ollama".to_string(),
                base_url: Some("https://ollama.com".to_string()),
                model: "gpt-oss:120b".to_string(),
                enabled: true,
                ..Default::default()
            },
            GatewayRouteConfig {
                id: "ollama-vision".to_string(),
                provider: "ollama".to_string(),
                base_url: Some("https://ollama.com".to_string()),
                model: "gemma4:31b".to_string(),
                enabled: true,
                ..Default::default()
            },
            GatewayRouteConfig {
                id: "web/gemini-default".to_string(),
                provider: "gemini_web".to_string(),
                model: "web/gemini/4-hydrogen".to_string(),
                enabled: true,
                ..Default::default()
            },
        ];

        let transport: Arc<dyn WebSessionTransport> = Arc::new(EchoWebTransport);
        let default_provider = build_provider_with_web_transport(
            &cfg,
            ProviderPurpose::Chat {
                prompt: "test".into(),
            },
            None,
            Some(Arc::clone(&transport)),
        )
        .expect("build web primary");
        assert_eq!(default_provider.model_name(), "web/gemini/4-hydrogen");

        let pool =
            build_model_pool_with_web_transport(&cfg, Arc::clone(&default_provider), Some(transport));

        // Primary and reasoning MUST resolve to the active Web LLM, NOT stale `deepseek-v4.1-flash`!
        let (p_model, p_prov) = pool.resolve("primary").expect("resolve primary");
        assert_eq!(p_model, "web/gemini/4-hydrogen");
        assert!(Arc::ptr_eq(&p_prov, &default_provider));

        let (r_model, r_prov) = pool.resolve("reasoning").expect("resolve reasoning");
        assert_eq!(r_model, "web/gemini/4-hydrogen");
        assert!(Arc::ptr_eq(&r_prov, &default_provider));

        // Catalog prompt shown to Swarm Orchestrator must advertise web/gemini/4-hydrogen, NOT deepseek-v4.1-flash.
        let catalog = pool.catalog_prompt();
        assert!(
            catalog.contains("web/gemini/4-hydrogen"),
            "catalog should advertise active web model: {catalog}"
        );
        assert!(
            !catalog.contains("deepseek-v4.1-flash"),
            "catalog must not advertise stale API model when web primary is active: {catalog}"
        );

        // Vision slot must remain available for dedicated image/PDF inspection.
        let vision = pool.vision_provider().expect("vision provider preserved");
        assert_eq!(vision.model_name(), "gemma4:31b");
    }

    #[test]
    fn non_web_profile_and_model_lookup_never_inherit_web_account_provider() {
        let mut cfg = AppConfig::default();
        cfg.llm.provider = "gemini_web".to_string();
        cfg.llm.base_url = "http://127.0.0.1:11434".to_string();
        cfg.llm.model = "web/gemini-default".to_string();
        cfg.gateway.enabled = true;
        cfg.gateway.primary_route = Some("web/gemini-default".to_string());
        cfg.gateway.routes = vec![
            GatewayRouteConfig {
                id: "web/gemini-default".to_string(),
                provider: "gemini_web".to_string(),
                model: "web/gemini-default".to_string(),
                enabled: true,
                ..Default::default()
            },
            GatewayRouteConfig {
                id: "ollama-backup".to_string(),
                provider: "ollama".to_string(),
                base_url: Some("http://127.0.0.1:11434".to_string()),
                model: "qwen3:8b".to_string(),
                enabled: true,
                ..Default::default()
            },
        ];

        // 1. Profile with provider=None and unmatched non-web model must NOT route to gemini_web.
        let unmatched_profile = LlmModelProfile {
            id: "vision".to_string(),
            label: "Vision".to_string(),
            model: "gemma4:31b".to_string(),
            provider: None,
            base_url: None,
            role: "vision".to_string(),
            strengths: "Image inspection".to_string(),
            supports_vision: true,
        };
        let p = build_provider_for_profile_with_options(&cfg, &unmatched_profile, None, None)
            .expect("build unmatched non-web profile");
        assert_eq!(p.model_name(), "gemma4:31b");

        // 2. Model-name lookup must rebind primary_route to the non-web route instead of keeping web/gemini-default.
        let m = build_provider_for_model_name_with_options(&cfg, "gemma4:12b", None, None)
            .expect("build non-web model lookup");
        assert_eq!(m.model_name(), "gemma4:12b");
    }

    #[tokio::test]
    async fn web_primary_rebinds_vision_capable_primary_profile_while_preserving_vision_role() {
        use llm_gateway::web_transport::{WebAccountInfo, WebProviderStatus, WebStreamEvent};
        use tokio::sync::mpsc;

        struct StubWebTransport;
        #[async_trait::async_trait]
        impl WebSessionTransport for StubWebTransport {
            async fn send_prompt(
                &self,
                _provider: WebProviderKind,
                _request_id: &str,
                _prompt: &str,
                _is_new_chat: bool,
            ) -> llm_gateway::GatewayResult<mpsc::Receiver<WebStreamEvent>> {
                let (tx, rx) = mpsc::channel(2);
                tokio::spawn(async move {
                    let _ = tx.send(WebStreamEvent::Delta("ok".into())).await;
                    let _ = tx.send(WebStreamEvent::Done).await;
                });
                Ok(rx)
            }
            async fn check_status(&self, provider: WebProviderKind) -> WebAccountInfo {
                WebAccountInfo {
                    provider,
                    status: WebProviderStatus::Connected,
                    display_name: None,
                    last_verified_at: None,
                }
            }
        }

        let mut cfg = AppConfig::default();
        cfg.llm.provider = "gemini_web".to_string();
        cfg.llm.base_url = "http://127.0.0.1:11434".to_string();
        cfg.llm.model = "web/gemini-default".to_string();
        cfg.llm.models = vec![
            LlmModelProfile {
                id: "primary".to_string(),
                label: "Legacy Vision Primary".to_string(),
                model: "gpt-4o".to_string(),
                provider: Some("openai".to_string()),
                base_url: None,
                role: "reasoning".to_string(),
                strengths: "Reasoning".to_string(),
                supports_vision: true,
            },
            LlmModelProfile {
                id: "vision".to_string(),
                label: "Dedicated Vision".to_string(),
                model: "gemma4:31b".to_string(),
                provider: Some("ollama".to_string()),
                base_url: Some("http://127.0.0.1:11434".to_string()),
                role: "vision".to_string(),
                strengths: "Vision".to_string(),
                supports_vision: true,
            },
        ];

        let transport: Arc<dyn WebSessionTransport> = Arc::new(StubWebTransport);
        let default_provider = build_provider_with_options(
            &cfg,
            ProviderPurpose::Chat { prompt: "hi".into() },
            None,
            Some(Arc::clone(&transport)),
            None,
        )
        .expect("default web provider");
        let fb_cb: FallbackEventCallback = Arc::new(|_| {});
        let pool = build_model_pool_with_options(
            &cfg,
            Arc::clone(&default_provider),
            Some(transport),
            Some(fb_cb),
        );

        let (p_model, p_prov) = pool.resolve("primary").expect("resolve primary");
        assert_eq!(p_model, "web/gemini-default");
        assert!(Arc::ptr_eq(&p_prov, &default_provider));
        assert_eq!(
            pool.vision_provider().expect("dedicated vision").model_name(),
            "gemma4:31b"
        );
    }

    #[test]
    fn build_gateway_without_web_transport_skips_non_primary_web_routes() {
        let mut cfg = AppConfig::default();
        cfg.gateway.enabled = true;
        cfg.gateway.primary_route = Some("ollama-primary".to_string());
        cfg.gateway.fallback_routes = vec![
            "web/gemini-default".to_string(),
            "ollama-fallback".to_string(),
        ];
        cfg.gateway.routes = vec![
            GatewayRouteConfig {
                id: "ollama-primary".to_string(),
                provider: "ollama".to_string(),
                base_url: Some("https://ollama.com".to_string()),
                model: "deepseek-v4.1-flash".to_string(),
                api_key_env: None,
                timeout_secs: Some(60),
                max_output_tokens: None,
                extra_headers: Default::default(),
                enabled: true,
            },
            GatewayRouteConfig {
                id: "ollama-fallback".to_string(),
                provider: "ollama".to_string(),
                base_url: Some("https://ollama.com".to_string()),
                model: "gpt-oss:120b".to_string(),
                api_key_env: None,
                timeout_secs: Some(60),
                max_output_tokens: None,
                extra_headers: Default::default(),
                enabled: true,
            },
            GatewayRouteConfig {
                id: "web/gemini-default".to_string(),
                provider: "gemini_web".to_string(),
                base_url: None,
                model: "web/gemini/4-hydrogen".to_string(),
                api_key_env: None,
                timeout_secs: Some(120),
                max_output_tokens: None,
                extra_headers: Default::default(),
                enabled: true,
            },
        ];

        // Headless CLI mode (no web transport) succeeds when primary is a non-web route.
        let gw = build_gateway_uncached(&cfg, None, None, None).expect("gateway should build");
        let order = gw.route_order();
        assert!(order.iter().any(|id| id == "ollama-primary"));
        assert!(order.iter().any(|id| id == "ollama-fallback"));
        assert!(!order.iter().any(|id| id == "web/gemini-default"));
        assert_eq!(order, vec!["ollama-primary", "ollama-fallback"]);

        // Explicitly requesting the web route without transport still fails clearly.
        let err = build_gateway_uncached(&cfg, Some("web/gemini-default"), None, None)
            .err()
            .expect("explicit web route without transport must error");
        assert!(
            err.to_string().contains("web session transport not configured"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn headless_cli_auto_promotes_non_web_route_when_primary_is_web() {
        let mut cfg = AppConfig::default();
        cfg.gateway.enabled = true;
        cfg.gateway.primary_route = Some("web/gemini-default".to_string());
        cfg.gateway.fallback_routes = vec!["ollama-primary".to_string(), "ollama-fallback".to_string()];
        cfg.gateway.routes = vec![
            GatewayRouteConfig {
                id: "web/gemini-default".to_string(),
                provider: "gemini_web".to_string(),
                base_url: None,
                model: "web/gemini/4-hydrogen".to_string(),
                api_key_env: None,
                timeout_secs: Some(120),
                max_output_tokens: None,
                extra_headers: Default::default(),
                enabled: true,
            },
            GatewayRouteConfig {
                id: "ollama-primary".to_string(),
                provider: "ollama".to_string(),
                base_url: Some("https://ollama.com".to_string()),
                model: "deepseek-v4.1-flash".to_string(),
                api_key_env: None,
                timeout_secs: Some(60),
                max_output_tokens: None,
                extra_headers: Default::default(),
                enabled: true,
            },
            GatewayRouteConfig {
                id: "ollama-fallback".to_string(),
                provider: "ollama".to_string(),
                base_url: Some("https://ollama.com".to_string()),
                model: "gpt-oss:120b".to_string(),
                api_key_env: None,
                timeout_secs: Some(60),
                max_output_tokens: None,
                extra_headers: Default::default(),
                enabled: true,
            },
        ];

        let gw = build_gateway_uncached(&cfg, None, None, None)
            .expect("headless mode should auto-promote non-web primary route");
        assert_eq!(gw.route_order(), vec!["ollama-primary", "ollama-fallback"]);
    }

    #[tokio::test]
    async fn ping_llm_and_build_provider_auto_skip_web_primary_headlessly() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await;
            let body = r#"{"message":{"role":"assistant","content":"pong"},"prompt_eval_count":4,"eval_count":1,"done":true}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let mut cfg = AppConfig::default();
        cfg.llm.provider = "gemini_web".to_string();
        cfg.llm.model = "web/gemini-default".to_string();
        cfg.gateway.enabled = true;
        cfg.gateway.primary_route = Some("web/gemini-default".to_string());
        cfg.gateway.fallback_routes = vec!["ollama-local-test".to_string()];
        cfg.gateway.routes = vec![
            GatewayRouteConfig {
                id: "web/gemini-default".to_string(),
                provider: "gemini_web".to_string(),
                base_url: None,
                model: "web/gemini-default".to_string(),
                api_key_env: None,
                timeout_secs: Some(30),
                max_output_tokens: None,
                extra_headers: Default::default(),
                enabled: true,
            },
            GatewayRouteConfig {
                id: "ollama-local-test".to_string(),
                provider: "ollama".to_string(),
                base_url: Some(format!("http://{addr}")),
                model: "test-non-web-model".to_string(),
                api_key_env: None,
                timeout_secs: Some(10),
                max_output_tokens: None,
                extra_headers: Default::default(),
                enabled: true,
            },
        ];

        // Both build_provider_with_options(None) and ping_llm() must auto-skip web/gemini-default
        // even when cfg.llm.provider/model still hold the desktop web route.
        let prov = build_provider_with_options(
            &cfg,
            ProviderPurpose::Chat {
                prompt: "ping".to_string(),
            },
            None,
            None,
            None,
        )
        .expect("build_provider_with_options should auto-promote non-web route headlessly");
        assert_eq!(prov.model_name(), "test-non-web-model");

        let ping = ping_llm(&cfg)
            .await
            .expect("ping_llm should auto-promote non-web route and return pong");
        assert_eq!(ping.model, "test-non-web-model");
        assert_eq!(ping.reply, "pong");
        let _ = server.await;
    }

    #[test]
    fn resolve_provider_api_key_returns_none_for_all_web_aliases_even_with_ollama_key() {
        struct OllamaKeyGuard(Option<String>);
        impl Drop for OllamaKeyGuard {
            fn drop(&mut self) {
                unsafe {
                    if let Some(ref prev) = self.0 {
                        std::env::set_var("OLLAMA_API_KEY", prev);
                    } else {
                        std::env::remove_var("OLLAMA_API_KEY");
                    }
                }
            }
        }
        let prev = std::env::var("OLLAMA_API_KEY").ok();
        let _guard = OllamaKeyGuard(prev);
        unsafe {
            std::env::set_var("OLLAMA_API_KEY", "dummy-ollama-sentinel");
        }

        for alias in [
            "web",
            "web_account",
            "web-account",
            "gemini_web",
            "chatgpt_web",
            "claude_web",
            "web/gemini-default",
            "web/chatgpt-default",
            "web/claude-default",
            "web/gemini/4-hydrogen",
        ] {
            assert_eq!(
                resolve_provider_api_key(alias),
                None,
                "expected None for web provider alias `{alias}`"
            );
        }
        assert!(
            resolve_provider_api_key("ollama").is_some(),
            "expected Some for ollama when OS Keychain or OLLAMA_API_KEY is configured"
        );

        let web_route = GatewayRouteConfig {
            id: "web/gemini-default".to_string(),
            provider: "gemini_web".to_string(),
            base_url: Some("https://ollama.com".to_string()),
            model: "web/gemini-default".to_string(),
            api_key_env: Some("OLLAMA_API_KEY".to_string()),
            timeout_secs: Some(120),
            max_output_tokens: None,
            extra_headers: Default::default(),
            enabled: true,
        };
        assert_eq!(resolve_route_api_key(&web_route), None);
    }
}
