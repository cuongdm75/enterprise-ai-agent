//! Phase 3 Fast Tool Resolution: Zero-SQLite-I/O in-memory hot index, 2-stage
//! (0ms pre-filter -> <5ms semantic) tool filtering, and fastest execution path
//! selection (`DirectCli`, `StdinPipe`, `TempFileBatch`, `McpSession`).
//!
//! Architecture:
//! - [`HotToolRegistry`] loads active `installed_apps`, `command_index`,
//!   `mcp_tools`, and `tool_embeddings` from `eaa_system.db` (`agent_storage::Storage`)
//!   into RAM once at startup, and supports atomic `hot_reload` on app discovery
//!   events without blocking readers during SQLite I/O.
//! - **Stage 1 (~0ms)**: O(1) RAM lookup over file extensions, active app names,
//!   2-tier domain scopes, action groups, and inverted keyword index.
//! - **Stage 2 (<5ms)**: Vector cosine similarity against active tool vectors in
//!   RAM (using either an externally supplied query embedding from `llm-gateway`
//!   or the local 384-dim `LocalHashEmbedder`), returning the top 5–8 tools.
//! - **Execution Path Selection**: Prefers [`ExecutionPath::DirectCli`],
//!   [`ExecutionPath::StdinPipe`], or [`ExecutionPath::TempFileBatch`] for
//!   read/extract and deterministic batch operations, falling back to
//!   [`ExecutionPath::McpSession`] only when stateful interactive sessions are
//!   required.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use agent_storage::{
    CommandIndexEntry, InstalledApp, InstalledAppStatus, McpToolEntry, Storage, ToolEmbedding,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::domain::{ActionGroup, AppDomain, ExecutionMode, domain_scope_for_server};
use crate::embedder::{Embedder, LocalHashEmbedder, fold_vietnamese_ascii, tokenize_folded};
use crate::error::{Result, RouterError};

/// Default maximum number of tools returned to `llm-gateway` payload.
pub const DEFAULT_MAX_TOOLS: usize = 8;

/// Minimum allowed value for `max_tools` (clamped range `5..=8`).
pub const MIN_MAX_TOOLS: usize = 5;

/// Maximum allowed value for `max_tools` (clamped range `5..=8`).
pub const MAX_MAX_TOOLS: usize = 8;

/// Payload size threshold (64 KiB) above which batch CLI prefers [`ExecutionPath::TempFileBatch`].
pub const STDIN_PIPE_MAX_BYTES: usize = 64 * 1024;

/// Fastest execution backend selected for a resolved tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionPath {
    /// Direct single-shot CLI process invocation (bypasses MCP server).
    DirectCli,
    /// Streaming JSON/JSONL batch invocation over stdin pipe (bypasses MCP server).
    StdinPipe,
    /// Batch invocation via temporary manifest/input file (bypasses MCP server for large payloads).
    TempFileBatch,
    /// Stateful interactive MCP JSON-RPC session.
    McpSession,
}

impl ExecutionPath {
    /// Canonical snake_case identifier for telemetry and logging.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DirectCli => "direct_cli",
            Self::StdinPipe => "stdin_pipe",
            Self::TempFileBatch => "temp_file_batch",
            Self::McpSession => "mcp_session",
        }
    }

    /// Returns `true` when this path bypasses the MCP server.
    pub const fn bypasses_mcp(self) -> bool {
        !matches!(self, Self::McpSession)
    }
}

/// Parsed `installed_apps.batch_transport` capability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchTransport {
    None,
    StdinJsonl,
    TempFile,
    Other(String),
}

impl BatchTransport {
    /// Parses a raw `batch_transport` string from `installed_apps`.
    pub fn parse(raw: &str) -> Self {
        let norm = raw.trim().to_ascii_lowercase().replace('-', "_");
        match norm.as_str() {
            "" | "none" | "disabled" => Self::None,
            "stdin" | "stdin_pipe" | "stdin_jsonl" | "jsonl" | "pipe" => Self::StdinJsonl,
            "temp_file" | "tempfile" | "temp_file_batch" | "file" | "file_batch" => Self::TempFile,
            _ => Self::Other(norm),
        }
    }
}

/// Origin table of a [`HotToolEntry`] inside `eaa_system.db`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HotToolSourceKind {
    CliCommand,
    McpTool,
}

/// Active installed app metadata kept hot in RAM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotAppEntry {
    pub app_name: String,
    pub domain: String,
    pub domain_scope: String,
    pub cli_path: Option<String>,
    pub mcp_endpoint: Option<String>,
    pub version_hash: String,
    pub batch_transport: BatchTransport,
}

/// Precomputed L2-normalized vector loaded from `tool_embeddings`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedToolVector {
    pub embedder_id: String,
    pub vec: Vec<f32>,
}

/// Single active CLI command or MCP tool entry kept hot in RAM.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HotToolEntry {
    pub tool_key: String,
    pub source_kind: HotToolSourceKind,
    pub app_name: String,
    pub command_or_tool_name: String,
    pub domain_scope: String,
    pub app_domain: Option<AppDomain>,
    pub action_group: ActionGroup,
    pub execution_mode: ExecutionMode,
    pub read_only: bool,
    pub summary: String,
    pub schema_json: Option<String>,
    pub batch_schema_json: Option<String>,
    pub has_cli_path: bool,
    pub has_mcp_endpoint: bool,
    pub batch_transport: BatchTransport,
    pub persisted_embedding: Option<PersistedToolVector>,
    pub local_embedding: Vec<f32>,
}

/// Execution context hints supplied by the caller when selecting the fastest [`ExecutionPath`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionHint {
    /// True when the caller already has concrete/deterministic parameters ready for execution.
    pub has_resolved_params: bool,
    /// True when the user request represents a multi-item or batch operation.
    pub is_batch_request: bool,
    /// True when the operation requires stateful interactive UI/session context.
    pub requires_interactive_session: bool,
    /// Estimated serialized payload size in bytes (used to decide `StdinPipe` vs `TempFileBatch`).
    pub payload_bytes: usize,
}

/// Input parameters for 2-stage fast tool resolution.
#[derive(Debug, Clone)]
pub struct ResolveRequest<'a> {
    pub query: &'a str,
    pub attached_files: &'a [&'a str],
    pub query_embedding: Option<&'a [f32]>,
    pub max_tools: usize,
    pub execution_hint: ExecutionHint,
}

impl<'a> ResolveRequest<'a> {
    /// Creates a new resolution request with default `max_tools = 8` and empty hints.
    pub fn new(query: &'a str) -> Self {
        Self {
            query,
            attached_files: &[],
            query_embedding: None,
            max_tools: DEFAULT_MAX_TOOLS,
            execution_hint: ExecutionHint::default(),
        }
    }

    /// Attaches file paths or extensions (e.g. `&["report.pdf", "budget.xlsx"]`) for Stage 1.
    pub fn with_files(mut self, files: &'a [&'a str]) -> Self {
        self.attached_files = files;
        self
    }

    /// Supplies a precomputed query embedding vector (e.g. from `llm-gateway::EmbeddingService`).
    pub fn with_query_embedding(mut self, embedding: &'a [f32]) -> Self {
        self.query_embedding = Some(embedding);
        self
    }

    /// Sets the target top-K tool count (clamped to `5..=8`).
    pub fn with_max_tools(mut self, max_tools: usize) -> Self {
        self.max_tools = max_tools.clamp(MIN_MAX_TOOLS, MAX_MAX_TOOLS);
        self
    }

    /// Sets execution context hints for fastest path selection.
    pub fn with_execution_hint(mut self, hint: ExecutionHint) -> Self {
        self.execution_hint = hint;
        self
    }
}

/// Ranked tool returned by 2-stage fast resolution, paired with its selected [`ExecutionPath`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedTool {
    pub tool_key: String,
    pub source_kind: HotToolSourceKind,
    pub app_name: String,
    pub command_or_tool_name: String,
    pub domain_scope: String,
    pub action_group: ActionGroup,
    pub execution_mode: ExecutionMode,
    pub execution_path: ExecutionPath,
    pub execution_reason: String,
    pub read_only: bool,
    pub summary: String,
    pub schema_json: Option<String>,
    pub batch_schema_json: Option<String>,
    pub stage1_score: f32,
    pub stage2_score: f32,
    pub final_score: f32,
}

/// Full output of a 2-stage fast tool resolution pass, including latency telemetry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FastResolutionResult {
    pub tools: Vec<ResolvedTool>,
    pub stage1_matched_extensions: Vec<String>,
    pub stage1_matched_scopes: Vec<String>,
    pub stage1_candidate_count: usize,
    pub stage2_used_external_embedding: bool,
    pub stage1_latency_us: u64,
    pub stage2_latency_us: u64,
    pub total_latency_us: u64,
}

/// Summary returned after an atomic [`HotToolRegistry`] load or hot-reload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotReloadSummary {
    pub generation: u64,
    pub active_apps: usize,
    pub cli_commands: usize,
    pub mcp_tools: usize,
    pub persisted_embeddings: usize,
}

/// In-memory hot index of active apps, CLI commands, MCP tools, and embeddings.
///
/// Designed to be wrapped in `Arc<RwLock<HotToolRegistry>>` (via [`FastToolResolver`]
/// or [`HotToolRegistry::load_shared`]) so tool routing performs **zero SQLite I/O**.
#[derive(Debug, Clone)]
pub struct HotToolRegistry {
    generation: u64,
    loaded_at: DateTime<Utc>,
    active_apps: HashMap<String, HotAppEntry>,
    tools: Vec<HotToolEntry>,
    by_key: HashMap<String, usize>,
    by_app: HashMap<String, Vec<usize>>,
    by_domain_scope: HashMap<String, Vec<usize>>,
    by_extension: HashMap<String, Vec<usize>>,
    by_keyword: HashMap<String, Vec<usize>>,
    by_action_group: HashMap<ActionGroup, Vec<usize>>,
}

impl Default for HotToolRegistry {
    fn default() -> Self {
        Self::empty()
    }
}

impl HotToolRegistry {
    /// Creates an empty in-memory registry.
    pub fn empty() -> Self {
        Self {
            generation: 0,
            loaded_at: Utc::now(),
            active_apps: HashMap::new(),
            tools: Vec::new(),
            by_key: HashMap::new(),
            by_app: HashMap::new(),
            by_domain_scope: HashMap::new(),
            by_extension: HashMap::new(),
            by_keyword: HashMap::new(),
            by_action_group: HashMap::new(),
        }
    }

    /// Loads active apps, CLI commands, MCP tools, and tool embeddings from `eaa_system.db`
    /// into RAM once.
    pub fn load_from_storage(storage: &Storage) -> Result<Self> {
        Self::load_with_generation(storage, 1)
    }

    /// Convenience helper returning `Arc<RwLock<HotToolRegistry>>` loaded from `eaa_system.db`.
    pub fn load_shared(storage: &Storage) -> Result<Arc<RwLock<Self>>> {
        let registry = Self::load_from_storage(storage)?;
        Ok(Arc::new(RwLock::new(registry)))
    }

    /// Atomically reloads a shared `Arc<RwLock<HotToolRegistry>>` from `eaa_system.db`.
    ///
    /// SQLite reads and index construction happen completely outside the write lock so
    /// concurrent routing readers are never stalled during reload.
    pub fn hot_reload_shared(
        shared: &Arc<RwLock<Self>>,
        storage: &Storage,
    ) -> Result<HotReloadSummary> {
        let next_gen = {
            let guard = shared
                .read()
                .map_err(|_| RouterError::LockPoisoned("HotToolRegistry read lock".to_string()))?;
            guard.generation.saturating_add(1)
        };

        let fresh = Self::load_with_generation(storage, next_gen)?;
        let summary = fresh.summary();

        let mut guard = shared
            .write()
            .map_err(|_| RouterError::LockPoisoned("HotToolRegistry write lock".to_string()))?;
        *guard = fresh;
        Ok(summary)
    }

    fn load_with_generation(storage: &Storage, generation: u64) -> Result<Self> {
        let active_apps = storage.list_installed_apps(Some(InstalledAppStatus::Active))?;
        let commands = storage.list_app_commands(None)?;
        let mcp_tools = storage.list_app_mcp_tools(None)?;
        let embeddings = storage.list_tool_embeddings(None, None)?;
        Ok(Self::from_parts(
            active_apps,
            commands,
            mcp_tools,
            embeddings,
            generation,
        ))
    }

    /// Builds a [`HotToolRegistry`] in RAM from pre-fetched rows (useful for unit tests
    /// and benchmarks). Non-active apps and tools belonging to non-active apps are excluded.
    pub fn from_parts(
        apps: Vec<InstalledApp>,
        commands: Vec<CommandIndexEntry>,
        mcp_tools: Vec<McpToolEntry>,
        embeddings: Vec<ToolEmbedding>,
        generation: u64,
    ) -> Self {
        let embedder = LocalHashEmbedder::new();
        let mut active_apps: HashMap<String, HotAppEntry> = HashMap::new();

        for app in apps {
            if app.status != InstalledAppStatus::Active {
                continue;
            }
            let domain_scope = resolve_domain_scope(&app.domain, &app.app_name);
            let batch_transport = BatchTransport::parse(&app.batch_transport);
            let key = app.app_name.to_ascii_lowercase();
            active_apps.insert(
                key,
                HotAppEntry {
                    app_name: app.app_name,
                    domain: app.domain,
                    domain_scope,
                    cli_path: app.cli_path.filter(|p| !p.trim().is_empty()),
                    mcp_endpoint: app.mcp_endpoint.filter(|e| !e.trim().is_empty()),
                    version_hash: app.version_hash,
                    batch_transport,
                },
            );
        }

        // Index persisted embeddings by tool_key (only for active apps).
        let mut emb_map: HashMap<String, PersistedToolVector> = HashMap::new();
        for emb in embeddings {
            if !active_apps.contains_key(&emb.app_name.to_ascii_lowercase()) {
                continue;
            }
            if emb.vec.is_empty() {
                continue;
            }
            let mut vec = emb.vec;
            l2_normalize_in_place(&mut vec);
            emb_map.insert(
                emb.tool_key,
                PersistedToolVector {
                    embedder_id: emb.embedder_id,
                    vec,
                },
            );
        }

        let mut tools = Vec::with_capacity(commands.len() + mcp_tools.len());

        // 1. Load active CLI commands.
        for cmd in commands {
            let app_key = cmd.app_name.to_ascii_lowercase();
            let Some(app) = active_apps.get(&app_key) else {
                continue;
            };
            let domain_scope = resolve_domain_scope(&cmd.domain_scope, &app.domain_scope);
            let app_domain = AppDomain::from_domain_scope(&domain_scope)
                .or_else(|| AppDomain::parse_alias(&app.domain))
                .or_else(|| AppDomain::parse_alias(&app.app_name));
            let action_group = ActionGroup::parse(&cmd.action_group)
                .unwrap_or_else(|| ActionGroup::infer(&cmd.command_name, &cmd.summary));
            let execution_mode =
                ExecutionMode::parse(&cmd.execution_mode).unwrap_or(ExecutionMode::CliDirect);
            let read_only = action_group == ActionGroup::Inspect;

            let persisted_embedding = emb_map
                .remove(&cmd.id)
                .or_else(|| emb_map.remove(&format!("{}::{}", cmd.app_name, cmd.command_name)));

            let local_embedding = match persisted_embedding.as_ref() {
                Some(p) if p.embedder_id == embedder.id() && p.vec.len() == embedder.dim() => {
                    p.vec.clone()
                }
                _ => {
                    let text = build_tool_embedding_text(
                        &cmd.app_name,
                        &cmd.command_name,
                        &domain_scope,
                        action_group,
                        &cmd.summary,
                    );
                    embedder
                        .embed_one(&text)
                        .unwrap_or_else(|_| vec![0.0_f32; embedder.dim()])
                }
            };

            tools.push(HotToolEntry {
                tool_key: cmd.id,
                source_kind: HotToolSourceKind::CliCommand,
                app_name: cmd.app_name,
                command_or_tool_name: cmd.command_name,
                domain_scope,
                app_domain,
                action_group,
                execution_mode,
                read_only,
                summary: cmd.summary,
                schema_json: cmd.schema_json,
                batch_schema_json: cmd.batch_schema_json,
                has_cli_path: app.cli_path.is_some(),
                has_mcp_endpoint: app.mcp_endpoint.is_some(),
                batch_transport: app.batch_transport.clone(),
                persisted_embedding,
                local_embedding,
            });
        }

        // 2. Load active MCP tools.
        for tool in mcp_tools {
            let app_key = tool.app_name.to_ascii_lowercase();
            let Some(app) = active_apps.get(&app_key) else {
                continue;
            };
            let domain_scope = resolve_domain_scope(&tool.domain_scope, &app.domain_scope);
            let app_domain = AppDomain::from_domain_scope(&domain_scope)
                .or_else(|| AppDomain::parse_alias(&app.domain))
                .or_else(|| AppDomain::parse_alias(&app.app_name));
            let summary = extract_summary_from_schema(tool.schema_json.as_deref())
                .unwrap_or_else(|| format!("{} {}", tool.app_name, tool.tool_name));
            let action_group = ActionGroup::parse(&tool.action_group)
                .unwrap_or_else(|| ActionGroup::infer(&tool.tool_name, &summary));
            let execution_mode =
                ExecutionMode::parse(&tool.execution_mode).unwrap_or(ExecutionMode::McpStateful);

            let persisted_embedding = emb_map.remove(&tool.full_name);

            let local_embedding = match persisted_embedding.as_ref() {
                Some(p) if p.embedder_id == embedder.id() && p.vec.len() == embedder.dim() => {
                    p.vec.clone()
                }
                _ => {
                    let text = build_tool_embedding_text(
                        &tool.app_name,
                        &tool.tool_name,
                        &domain_scope,
                        action_group,
                        &summary,
                    );
                    embedder
                        .embed_one(&text)
                        .unwrap_or_else(|_| vec![0.0_f32; embedder.dim()])
                }
            };

            tools.push(HotToolEntry {
                tool_key: tool.full_name,
                source_kind: HotToolSourceKind::McpTool,
                app_name: tool.app_name,
                command_or_tool_name: tool.tool_name,
                domain_scope,
                app_domain,
                action_group,
                execution_mode,
                read_only: tool.read_only,
                summary,
                schema_json: tool.schema_json,
                batch_schema_json: None,
                has_cli_path: app.cli_path.is_some(),
                has_mcp_endpoint: app.mcp_endpoint.is_some(),
                batch_transport: app.batch_transport.clone(),
                persisted_embedding,
                local_embedding,
            });
        }

        // Build O(1) secondary lookup indices.
        let mut by_key: HashMap<String, usize> = HashMap::with_capacity(tools.len());
        let mut by_app: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_domain_scope: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_extension: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_keyword: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_action_group: HashMap<ActionGroup, Vec<usize>> = HashMap::new();

        for (idx, entry) in tools.iter().enumerate() {
            by_key.insert(entry.tool_key.clone(), idx);
            by_app
                .entry(entry.app_name.to_ascii_lowercase())
                .or_default()
                .push(idx);
            by_domain_scope
                .entry(entry.domain_scope.clone())
                .or_default()
                .push(idx);
            by_action_group
                .entry(entry.action_group)
                .or_default()
                .push(idx);

            if let Some(domain) = entry.app_domain {
                for &ext in extensions_for_domain(domain) {
                    by_extension.entry(ext.to_string()).or_default().push(idx);
                }
            }

            let mut seen_tokens: HashSet<String> = HashSet::new();
            let raw_text = format!(
                "{} {} {} {} {}",
                entry.app_name,
                entry.command_or_tool_name,
                entry.domain_scope,
                entry.action_group.canonical_name(),
                entry.summary
            );
            for tok in tokenize_folded(&raw_text) {
                if seen_tokens.insert(tok.clone()) {
                    by_keyword.entry(tok).or_default().push(idx);
                }
            }
        }

        Self {
            generation,
            loaded_at: Utc::now(),
            active_apps,
            tools,
            by_key,
            by_app,
            by_domain_scope,
            by_extension,
            by_keyword,
            by_action_group,
        }
    }

    /// Returns the reload generation counter.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns the UTC timestamp of when this snapshot was loaded.
    pub fn loaded_at(&self) -> DateTime<Utc> {
        self.loaded_at
    }

    /// Returns the number of active apps in RAM.
    pub fn active_app_count(&self) -> usize {
        self.active_apps.len()
    }

    /// Returns the total number of active CLI commands + MCP tools in RAM.
    pub fn tool_count(&self) -> usize {
        self.tools.len()
    }

    /// Returns `true` if `app_name` is currently active in the hot registry.
    pub fn has_active_app(&self, app_name: &str) -> bool {
        self.active_apps
            .contains_key(&app_name.to_ascii_lowercase())
    }

    /// Looks up a hot tool entry by `tool_key` in O(1).
    pub fn get_tool(&self, tool_key: &str) -> Option<&HotToolEntry> {
        self.by_key
            .get(tool_key)
            .and_then(|&idx| self.tools.get(idx))
    }

    /// Returns a compact summary of the current in-memory registry.
    pub fn summary(&self) -> HotReloadSummary {
        let mut cli_commands = 0;
        let mut mcp_tools = 0;
        let mut persisted_embeddings = 0;
        for tool in &self.tools {
            match tool.source_kind {
                HotToolSourceKind::CliCommand => cli_commands += 1,
                HotToolSourceKind::McpTool => mcp_tools += 1,
            }
            if tool.persisted_embedding.is_some() {
                persisted_embeddings += 1;
            }
        }
        HotReloadSummary {
            generation: self.generation,
            active_apps: self.active_apps.len(),
            cli_commands,
            mcp_tools,
            persisted_embeddings,
        }
    }

    /// Executes 2-stage tool resolution + execution path selection purely in RAM
    /// with **zero SQLite I/O**.
    pub fn resolve(&self, request: &ResolveRequest<'_>) -> Result<FastResolutionResult> {
        let total_start = Instant::now();
        let max_tools = request.max_tools.clamp(MIN_MAX_TOOLS, MAX_MAX_TOOLS);

        if self.tools.is_empty() {
            let elapsed = total_start.elapsed().as_micros() as u64;
            return Ok(FastResolutionResult {
                tools: Vec::new(),
                stage1_matched_extensions: Vec::new(),
                stage1_matched_scopes: Vec::new(),
                stage1_candidate_count: 0,
                stage2_used_external_embedding: request.query_embedding.is_some(),
                stage1_latency_us: elapsed,
                stage2_latency_us: 0,
                total_latency_us: elapsed,
            });
        }

        // =====================================================================
        // Stage 1 (~0ms): Extension, Active App, Domain Scope & Keyword Pre-filter
        // =====================================================================
        let stage1_start = Instant::now();
        let mut stage1_scores = vec![0.0_f32; self.tools.len()];
        let mut domain_or_ext_mask = vec![false; self.tools.len()];
        let mut has_strong_domain_filter = false;

        // 1a. Extract file extensions from attached files and query text.
        let query_folded_lower = fold_vietnamese_ascii(request.query).to_ascii_lowercase();
        let matched_extensions =
            extract_file_extensions(&query_folded_lower, request.attached_files);
        let mut matched_scopes: Vec<String> = Vec::new();

        for ext in &matched_extensions {
            if let Some(indices) = self.by_extension.get(ext.as_str()) {
                has_strong_domain_filter = true;
                for &idx in indices {
                    stage1_scores[idx] += 3.0;
                    domain_or_ext_mask[idx] = true;
                }
            }
            if let Some(domain) = AppDomain::from_extension(ext) {
                let scope = domain.domain_scope().to_string();
                if !matched_scopes.contains(&scope) {
                    matched_scopes.push(scope);
                }
            }
        }

        // 1b. Domain & app inference from query text.
        for domain in AppDomain::infer_from_query(request.query) {
            let scope = domain.domain_scope().to_string();
            if !matched_scopes.contains(&scope) {
                matched_scopes.push(scope.clone());
            }
            if let Some(indices) = self.by_domain_scope.get(&scope) {
                has_strong_domain_filter = true;
                for &idx in indices {
                    stage1_scores[idx] += 2.0;
                    domain_or_ext_mask[idx] = true;
                }
            }
        }

        // 1c. Direct active app name mentions in query.
        for (app_key, indices) in &self.by_app {
            if query_folded_lower.contains(app_key.as_str()) {
                has_strong_domain_filter = true;
                for &idx in indices {
                    stage1_scores[idx] += 2.5;
                    domain_or_ext_mask[idx] = true;
                }
                if let Some(app) = self.active_apps.get(app_key)
                    && !matched_scopes.contains(&app.domain_scope)
                {
                    matched_scopes.push(app.domain_scope.clone());
                }
            }
        }

        // 1d. Inverted keyword index hits + ActionGroup intent boost.
        let query_tokens = tokenize_folded(request.query);
        let inferred_action = ActionGroup::infer_from_query(request.query);
        for tok in &query_tokens {
            if let Some(indices) = self.by_keyword.get(tok.as_str()) {
                for &idx in indices {
                    stage1_scores[idx] += 0.65;
                }
            }
        }

        if let Some(action) = inferred_action
            && let Some(indices) = self.by_action_group.get(&action)
        {
            for &idx in indices {
                stage1_scores[idx] += 0.45;
            }
        }

        // Assemble Stage 1 candidate indices.
        let mut candidates: Vec<usize> = if has_strong_domain_filter {
            domain_or_ext_mask
                .iter()
                .enumerate()
                .filter_map(|(idx, &matched)| if matched { Some(idx) } else { None })
                .collect()
        } else {
            let kw_hits: Vec<usize> = stage1_scores
                .iter()
                .enumerate()
                .filter_map(|(idx, &s)| if s > 0.0 { Some(idx) } else { None })
                .collect();
            if kw_hits.len() >= max_tools {
                kw_hits
            } else {
                (0..self.tools.len()).collect()
            }
        };

        // Ensure Stage 1 never drops below `max_tools` when more tools exist in RAM
        // (unless a hard extension/domain match already yielded >= 1 relevant tool).
        if candidates.is_empty() {
            candidates = (0..self.tools.len()).collect();
        }

        let stage1_candidate_count = candidates.len();
        let stage1_latency_us = stage1_start.elapsed().as_micros() as u64;

        // =====================================================================
        // Stage 2 (<5ms): Semantic Cosine Similarity in RAM -> Top 5–8 Tools
        // =====================================================================
        let stage2_start = Instant::now();
        let external_query_vec: Option<Vec<f32>> = request
            .query_embedding
            .filter(|v| !v.is_empty())
            .map(l2_normalized_copy);

        let local_embedder = LocalHashEmbedder::new();
        let local_query_vec: Option<Vec<f32>> = if external_query_vec.is_none() {
            Some(local_embedder.embed_one(request.query)?)
        } else {
            None
        };

        let mut used_external_embedding = false;
        let max_stage1 = candidates
            .iter()
            .map(|&idx| stage1_scores[idx])
            .fold(0.0_f32, f32::max);

        let mut scored: Vec<(usize, f32, f32, f32)> = Vec::with_capacity(candidates.len());
        for &idx in &candidates {
            let entry = &self.tools[idx];
            let stage1_raw = stage1_scores[idx];
            let stage1_norm = if max_stage1 > 1e-6 {
                (stage1_raw / max_stage1).clamp(0.0, 1.0)
            } else {
                0.0
            };

            let stage2_sim = if let Some(ext_q) = external_query_vec.as_deref() {
                if let Some(persisted) = entry.persisted_embedding.as_ref()
                    && persisted.vec.len() == ext_q.len()
                {
                    used_external_embedding = true;
                    dot_product(ext_q, &persisted.vec)
                } else if entry.local_embedding.len() == ext_q.len() {
                    used_external_embedding = true;
                    dot_product(ext_q, &entry.local_embedding)
                } else {
                    0.0
                }
            } else if let Some(loc_q) = local_query_vec.as_deref() {
                dot_product(loc_q, &entry.local_embedding)
            } else {
                0.0
            };

            // Blend Stage 2 semantic similarity (primary) with Stage 1 lexical/extension affinity.
            let final_score = if has_strong_domain_filter {
                0.65 * stage2_sim + 0.35 * stage1_norm
            } else {
                0.75 * stage2_sim + 0.25 * stage1_norm
            };

            scored.push((idx, stage1_raw, stage2_sim, final_score));
        }

        // Partial sort top-K descending by final_score, deterministic tie-break on tool_key.
        let cmp_scored = |a: &(usize, f32, f32, f32), b: &(usize, f32, f32, f32)| {
            b.3.total_cmp(&a.3)
                .then_with(|| self.tools[a.0].tool_key.cmp(&self.tools[b.0].tool_key))
        };
        if scored.len() > max_tools {
            scored.select_nth_unstable_by(max_tools, cmp_scored);
            scored.truncate(max_tools);
        }
        scored.sort_by(cmp_scored);

        let tools = scored
            .into_iter()
            .map(|(idx, stage1_score, stage2_score, final_score)| {
                let entry = &self.tools[idx];
                let (execution_path, execution_reason) =
                    select_execution_path(entry, request.execution_hint);
                ResolvedTool {
                    tool_key: entry.tool_key.clone(),
                    source_kind: entry.source_kind,
                    app_name: entry.app_name.clone(),
                    command_or_tool_name: entry.command_or_tool_name.clone(),
                    domain_scope: entry.domain_scope.clone(),
                    action_group: entry.action_group,
                    execution_mode: entry.execution_mode,
                    execution_path,
                    execution_reason: execution_reason.to_string(),
                    read_only: entry.read_only,
                    summary: entry.summary.clone(),
                    schema_json: entry.schema_json.clone(),
                    batch_schema_json: entry.batch_schema_json.clone(),
                    stage1_score,
                    stage2_score,
                    final_score,
                }
            })
            .collect();

        let stage2_latency_us = stage2_start.elapsed().as_micros() as u64;
        let total_latency_us = total_start.elapsed().as_micros() as u64;

        Ok(FastResolutionResult {
            tools,
            stage1_matched_extensions: matched_extensions,
            stage1_matched_scopes: matched_scopes,
            stage1_candidate_count,
            stage2_used_external_embedding: used_external_embedding,
            stage1_latency_us,
            stage2_latency_us,
            total_latency_us,
        })
    }
}

/// Thread-safe handle wrapping `Arc<RwLock<HotToolRegistry>>` for zero-SQLite-I/O routing
/// and atomic hot-reloading.
#[derive(Debug, Clone)]
pub struct FastToolResolver {
    registry: Arc<RwLock<HotToolRegistry>>,
}

impl FastToolResolver {
    /// Loads the hot tool registry from `eaa_system.db` (`Storage`) once at startup.
    pub fn from_storage(storage: &Storage) -> Result<Self> {
        let registry = HotToolRegistry::load_shared(storage)?;
        Ok(Self { registry })
    }

    /// Wraps an existing `Arc<RwLock<HotToolRegistry>>`.
    pub fn from_shared(registry: Arc<RwLock<HotToolRegistry>>) -> Self {
        Self { registry }
    }

    /// Returns a cloned `Arc<RwLock<HotToolRegistry>>` handle.
    pub fn registry(&self) -> Arc<RwLock<HotToolRegistry>> {
        Arc::clone(&self.registry)
    }

    /// Atomically hot-reloads the in-memory registry from `eaa_system.db`.
    pub fn hot_reload(&self, storage: &Storage) -> Result<HotReloadSummary> {
        HotToolRegistry::hot_reload_shared(&self.registry, storage)
    }

    /// Resolves the top 5–8 most relevant tools purely in RAM (zero SQLite I/O).
    pub fn resolve(&self, request: &ResolveRequest<'_>) -> Result<FastResolutionResult> {
        let guard = self
            .registry
            .read()
            .map_err(|_| RouterError::LockPoisoned("HotToolRegistry read lock".to_string()))?;
        guard.resolve(request)
    }

    /// Selects the fastest [`ExecutionPath`] for a known `tool_key` purely in RAM.
    pub fn select_execution_path_for_tool(
        &self,
        tool_key: &str,
        hint: ExecutionHint,
    ) -> Result<Option<ExecutionPath>> {
        let guard = self
            .registry
            .read()
            .map_err(|_| RouterError::LockPoisoned("HotToolRegistry read lock".to_string()))?;
        Ok(guard
            .get_tool(tool_key)
            .map(|entry| select_execution_path(entry, hint).0))
    }

    /// Returns the current [`HotReloadSummary`] snapshot from RAM.
    pub fn summary(&self) -> Result<HotReloadSummary> {
        let guard = self
            .registry
            .read()
            .map_err(|_| RouterError::LockPoisoned("HotToolRegistry read lock".to_string()))?;
        Ok(guard.summary())
    }
}

/// Deterministically selects the fastest [`ExecutionPath`] for a tool entry.
///
/// Policy:
/// 1. Interactive/stateful session requests -> [`ExecutionPath::McpSession`].
/// 2. Batch operations (`ExecutionMode::CliBatch` or `hint.is_batch_request` with CLI support):
///    - [`ExecutionPath::TempFileBatch`] when `batch_transport == TempFile` or payload exceeds
///      [`STDIN_PIPE_MAX_BYTES`].
///    - [`ExecutionPath::StdinPipe`] when `batch_transport == StdinJsonl` or `batch_schema_json`
///      is present.
///    - [`ExecutionPath::DirectCli`] when CLI is available without streaming batch transport.
/// 3. Read/extract (`read_only` / `ActionGroup::Inspect`) or deterministic tasks with resolved
///    parameters -> [`ExecutionPath::DirectCli`] whenever a CLI path or CLI command exists
///    (bypassing MCP server).
/// 4. Stateful MCP-only tools -> [`ExecutionPath::McpSession`].
pub fn select_execution_path(
    entry: &HotToolEntry,
    hint: ExecutionHint,
) -> (ExecutionPath, &'static str) {
    let can_run_cli = entry.source_kind == HotToolSourceKind::CliCommand
        || entry.has_cli_path
        || matches!(
            entry.execution_mode,
            ExecutionMode::CliDirect | ExecutionMode::CliBatch
        );

    // 1. Explicit stateful interactive session requirement always uses MCP session.
    if hint.requires_interactive_session {
        return (
            ExecutionPath::McpSession,
            "stateful interactive session explicitly required",
        );
    }

    // 2. Batch execution path selection (bypassing MCP when CLI batch is supported).
    let wants_batch = entry.execution_mode == ExecutionMode::CliBatch || hint.is_batch_request;
    if wants_batch && can_run_cli {
        if entry.batch_transport == BatchTransport::TempFile
            || (hint.payload_bytes > STDIN_PIPE_MAX_BYTES
                && entry.batch_transport != BatchTransport::None)
        {
            return (
                ExecutionPath::TempFileBatch,
                "deterministic batch routed via temp file transport (bypasses MCP)",
            );
        }
        if entry.batch_transport == BatchTransport::StdinJsonl || entry.batch_schema_json.is_some()
        {
            return (
                ExecutionPath::StdinPipe,
                "deterministic batch routed via stdin JSONL pipe (bypasses MCP)",
            );
        }
        if entry.execution_mode == ExecutionMode::CliBatch {
            return (
                ExecutionPath::StdinPipe,
                "cli_batch command routed via stdin pipe (bypasses MCP)",
            );
        }
        return (
            ExecutionPath::DirectCli,
            "batch-capable CLI routed directly (bypasses MCP)",
        );
    }

    // 3. Direct CLI fast path for read/extract or deterministic resolved-parameter tasks.
    let is_read_or_extract = entry.read_only || entry.action_group == ActionGroup::Inspect;
    match entry.execution_mode {
        ExecutionMode::CliDirect => (
            ExecutionPath::DirectCli,
            "cli_direct command routed directly to CLI binary (bypasses MCP)",
        ),
        ExecutionMode::Hybrid if can_run_cli && (is_read_or_extract || hint.has_resolved_params) => {
            (
                ExecutionPath::DirectCli,
                "hybrid read/resolved-param task routed to Direct CLI (bypasses MCP)",
            )
        }
        ExecutionMode::McpStateful => (
            ExecutionPath::McpSession,
            "stateful MCP tool requires active MCP session",
        ),
        ExecutionMode::Hybrid => (
            ExecutionPath::McpSession,
            "hybrid stateful mutation routed to MCP session",
        ),
        ExecutionMode::CliBatch => (
            ExecutionPath::StdinPipe,
            "cli_batch command routed via stdin pipe (bypasses MCP)",
        ),
    }
}

fn resolve_domain_scope(primary: &str, fallback: &str) -> String {
    if let Some(scope) = domain_scope_for_server(primary) {
        return scope.to_string();
    }
    if primary.contains('.') && !primary.trim().is_empty() {
        return primary.trim().to_ascii_lowercase();
    }
    if let Some(scope) = domain_scope_for_server(fallback) {
        return scope.to_string();
    }
    let trimmed = primary.trim();
    if !trimmed.is_empty() {
        trimmed.to_ascii_lowercase()
    } else {
        fallback.trim().to_ascii_lowercase()
    }
}

fn extract_summary_from_schema(schema_json: Option<&str>) -> Option<String> {
    let raw = schema_json?.trim();
    if raw.is_empty() {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    value
        .get("description")
        .or_else(|| value.get("summary"))
        .or_else(|| value.get("title"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn build_tool_embedding_text(
    app_name: &str,
    name: &str,
    domain_scope: &str,
    action_group: ActionGroup,
    summary: &str,
) -> String {
    format!(
        "{app_name} {name} {domain_scope} {} {summary}",
        action_group.canonical_name()
    )
}

fn extensions_for_domain(domain: AppDomain) -> &'static [&'static str] {
    match domain {
        AppDomain::Word => &["doc", "docx", "docm", "dotx", "rtf", "odt", "wordcraft"],
        AppDomain::Excel => &[
            "xls",
            "xlsx",
            "xlsm",
            "xlsb",
            "csv",
            "tsv",
            "ods",
            "gridcraft",
        ],
        AppDomain::PowerPoint => &["ppt", "pptx", "pptm", "ppsx", "odp", "key", "deckcraft"],
        AppDomain::AutoCad => &["dwg", "dxf", "dwf", "dwt", "cadcraft"],
        AppDomain::Pdf => &["pdf", "pdfcraft"],
        AppDomain::Fig => &["fig", "figcraft"],
        AppDomain::Photo => &[
            "psd",
            "psb",
            "png",
            "jpg",
            "jpeg",
            "webp",
            "tif",
            "tiff",
            "bmp",
            "photocraft",
        ],
        AppDomain::Vector => &["svg", "ai", "eps", "vectorcraft"],
        AppDomain::Film => &[
            "mp4",
            "mov",
            "mkv",
            "avi",
            "webm",
            "m4v",
            "fcproj",
            "fcgt",
            "filmcraft",
        ],
        AppDomain::Effect => &[
            "ecproj",
            "ecprojx",
            "ectemplate",
            "aep",
            "aepx",
            "lottie",
            "effectcraft",
        ],
        AppDomain::Solid => &[
            "step",
            "stp",
            "iges",
            "igs",
            "stl",
            "obj",
            "sldprt",
            "sldasm",
            "solidcraft",
        ],
        AppDomain::Mail => &["eml", "msg", "mbox", "mailcraft"],
        AppDomain::Note => &["md", "markdown", "txt", "note", "notecraft"],
        AppDomain::WebResearch => &[],
        AppDomain::Zalo => &["zalo", "ctdozlite"],
    }
}

fn extract_file_extensions(query_folded_lower: &str, attached_files: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut push_ext = |candidate: &str| {
        let ext = candidate.trim().trim_start_matches('.').to_ascii_lowercase();
        if !ext.is_empty()
            && ext.len() <= 12
            && ext.chars().all(|c| c.is_ascii_alphanumeric())
            && AppDomain::from_extension(&ext).is_some()
            && !out.contains(&ext)
        {
            out.push(ext);
        }
    };

    for file in attached_files {
        let clean = file.trim().trim_matches(['"', '\'', '`']);
        if let Some((_, ext)) = clean.rsplit_once('.') {
            push_ext(ext);
        } else {
            push_ext(clean);
        }
    }

    for raw_tok in query_folded_lower.split(|c: char| {
        c.is_whitespace() || matches!(c, ',' | ';' | '"' | '\'' | '(' | ')' | '[' | ']' | '`')
    }) {
        let clean = raw_tok.trim_end_matches(['.', ':', '?', '!']);
        if let Some((_, ext)) = clean.rsplit_once('.') {
            push_ext(ext);
        }
    }

    out
}

fn l2_normalize_in_place(vec: &mut [f32]) {
    let norm = vec.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 1e-8 {
        for x in vec.iter_mut() {
            *x /= norm;
        }
    }
}

fn l2_normalized_copy(vec: &[f32]) -> Vec<f32> {
    let mut out = vec.to_vec();
    l2_normalize_in_place(&mut out);
    out
}

#[inline]
fn dot_product(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    a.iter().zip(b.iter()).map(|(&x, &y)| x * y).sum::<f32>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_storage::ToolEmbeddingSourceKind;
    use tempfile::TempDir;

    fn open_temp_storage() -> (TempDir, Storage) {
        let tmp = TempDir::new().expect("tempdir");
        let storage = Storage::open(
            &tmp.path().join("eaa_system.db"),
            &tmp.path().join("snaps"),
        )
        .expect("open eaa_system.db");
        (tmp, storage)
    }

    fn seed_app(
        storage: &Storage,
        app_name: &str,
        domain: &str,
        status: InstalledAppStatus,
        cli_path: Option<&str>,
        mcp_endpoint: Option<&str>,
        batch_transport: &str,
    ) {
        let mut app = InstalledApp::new(app_name, domain, "v1");
        app.status = status;
        app.cli_path = cli_path.map(str::to_string);
        app.mcp_endpoint = mcp_endpoint.map(str::to_string);
        app.batch_transport = batch_transport.to_string();
        storage.upsert_installed_app(&app).expect("upsert app");
    }

    fn mk_cmd(
        id: &str,
        app_name: &str,
        domain_scope: &str,
        action_group: &str,
        command_name: &str,
        execution_mode: &str,
        summary: &str,
        batch_schema_json: Option<&str>,
    ) -> CommandIndexEntry {
        CommandIndexEntry {
            id: id.to_string(),
            app_name: app_name.to_string(),
            domain_scope: domain_scope.to_string(),
            action_group: action_group.to_string(),
            command_name: command_name.to_string(),
            execution_mode: execution_mode.to_string(),
            summary: summary.to_string(),
            schema_json: Some(format!(r#"{{"type":"object","description":"{summary}"}}"#)),
            batch_schema_json: batch_schema_json.map(str::to_string),
            updated_at: Utc::now(),
        }
    }

    fn mk_mcp(
        full_name: &str,
        app_name: &str,
        tool_name: &str,
        domain_scope: &str,
        action_group: &str,
        execution_mode: &str,
        read_only: bool,
        desc: &str,
    ) -> McpToolEntry {
        McpToolEntry {
            full_name: full_name.to_string(),
            app_name: app_name.to_string(),
            tool_name: tool_name.to_string(),
            domain_scope: domain_scope.to_string(),
            action_group: action_group.to_string(),
            execution_mode: execution_mode.to_string(),
            read_only,
            schema_json: Some(format!(r#"{{"type":"object","description":"{desc}"}}"#)),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn hot_load_from_eaa_system_db_excludes_inactive_apps() {
        let (_tmp, storage) = open_temp_storage();

        seed_app(
            &storage,
            "pdfcraft",
            "pdf",
            InstalledAppStatus::Active,
            Some("C:\\Craft\\pdfcraft.exe"),
            Some("stdio://pdfcraft"),
            "stdin_jsonl",
        );
        seed_app(
            &storage,
            "cadcraft",
            "autocad",
            InstalledAppStatus::Missing,
            Some("C:\\Craft\\cadcraft.exe"),
            None,
            "none",
        );

        storage
            .replace_app_commands(
                "pdfcraft",
                &[mk_cmd(
                    "pdfcraft::extract_text",
                    "pdfcraft",
                    "office.pdf",
                    "inspect",
                    "extract_text",
                    "cli_direct",
                    "Extract plain text and tables from a PDF document",
                    None,
                )],
            )
            .expect("replace pdfcraft cmds");
        storage
            .replace_app_commands(
                "cadcraft",
                &[mk_cmd(
                    "cadcraft::list_layers",
                    "cadcraft",
                    "cad.drawing",
                    "inspect",
                    "list_layers",
                    "cli_direct",
                    "List DWG layers",
                    None,
                )],
            )
            .expect("replace cadcraft cmds");

        let resolver = FastToolResolver::from_storage(&storage).expect("load hot registry");
        let summary = resolver.summary().expect("summary");
        assert_eq!(summary.generation, 1);
        assert_eq!(summary.active_apps, 1);
        assert_eq!(summary.cli_commands, 1);
        assert_eq!(summary.mcp_tools, 0);

        let reg = resolver.registry();
        let guard = reg.read().expect("read lock");
        assert!(guard.has_active_app("pdfcraft"));
        assert!(!guard.has_active_app("cadcraft"));
        assert!(guard.get_tool("pdfcraft::extract_text").is_some());
        assert!(guard.get_tool("cadcraft::list_layers").is_none());
    }

    #[test]
    fn hot_reload_updates_atomically_when_app_becomes_active() {
        let (_tmp, storage) = open_temp_storage();

        seed_app(
            &storage,
            "deckcraft",
            "powerpoint",
            InstalledAppStatus::Missing,
            Some("C:\\Craft\\deckcraft.exe"),
            Some("stdio://deckcraft"),
            "stdin_jsonl",
        );
        storage
            .replace_app_commands(
                "deckcraft",
                &[mk_cmd(
                    "deckcraft::export_slides",
                    "deckcraft",
                    "office.presentation",
                    "convert_export",
                    "export_slides",
                    "cli_direct",
                    "Export deckcraft slides to PDF or PNG",
                    None,
                )],
            )
            .expect("replace deckcraft cmds");

        let resolver = FastToolResolver::from_storage(&storage).expect("initial load");
        assert_eq!(resolver.summary().expect("summary").active_apps, 0);
        assert_eq!(resolver.summary().expect("summary").cli_commands, 0);

        // App discovery marks deckcraft as active -> trigger hot_reload.
        storage
            .set_installed_app_status("deckcraft", InstalledAppStatus::Active)
            .expect("activate deckcraft");
        let reloaded = resolver.hot_reload(&storage).expect("hot reload");
        assert_eq!(reloaded.generation, 2);
        assert_eq!(reloaded.active_apps, 1);
        assert_eq!(reloaded.cli_commands, 1);

        let res = resolver
            .resolve(&ResolveRequest::new("export presentation.deckcraft to pdf"))
            .expect("resolve");
        assert_eq!(res.tools.len(), 1);
        assert_eq!(res.tools[0].tool_key, "deckcraft::export_slides");
    }

    #[test]
    fn stage1_file_extension_prefilter_narrows_candidates() {
        let (_tmp, storage) = open_temp_storage();

        seed_app(
            &storage,
            "pdfcraft",
            "pdf",
            InstalledAppStatus::Active,
            Some("/usr/bin/pdfcraft"),
            None,
            "none",
        );
        seed_app(
            &storage,
            "gridcraft",
            "excel",
            InstalledAppStatus::Active,
            Some("/usr/bin/gridcraft"),
            None,
            "stdin_jsonl",
        );
        seed_app(
            &storage,
            "mailcraft",
            "mail",
            InstalledAppStatus::Active,
            Some("/usr/bin/mailcraft"),
            None,
            "none",
        );

        storage
            .replace_app_commands(
                "pdfcraft",
                &[
                    mk_cmd(
                        "pdfcraft::extract_tables",
                        "pdfcraft",
                        "office.pdf",
                        "inspect",
                        "extract_tables",
                        "cli_direct",
                        "Extract structured tables from PDF pages",
                        None,
                    ),
                    mk_cmd(
                        "pdfcraft::redact_pii",
                        "pdfcraft",
                        "office.pdf",
                        "write_data",
                        "redact_pii",
                        "cli_direct",
                        "Redact sensitive text in PDF",
                        None,
                    ),
                ],
            )
            .expect("pdf cmds");
        storage
            .replace_app_commands(
                "gridcraft",
                &[mk_cmd(
                    "gridcraft::sum_column",
                    "gridcraft",
                    "office.spreadsheet",
                    "inspect",
                    "sum_column",
                    "cli_direct",
                    "Calculate totals in Excel or CSV spreadsheets",
                    None,
                )],
            )
            .expect("grid cmds");
        storage
            .replace_app_commands(
                "mailcraft",
                &[mk_cmd(
                    "mailcraft::read_eml",
                    "mailcraft",
                    "comm.mail",
                    "inspect",
                    "read_eml",
                    "cli_direct",
                    "Inspect headers and attachments of an .eml message",
                    None,
                )],
            )
            .expect("mail cmds");

        let resolver = FastToolResolver::from_storage(&storage).expect("load");
        let res = resolver
            .resolve(
                &ResolveRequest::new("extract tables from invoice.pdf")
                    .with_files(&["C:\\docs\\invoice.pdf"]),
            )
            .expect("resolve pdf");

        assert!(res.stage1_matched_extensions.contains(&"pdf".to_string()));
        assert_eq!(res.stage1_candidate_count, 2);
        assert_eq!(res.tools.len(), 2);
        assert_eq!(res.tools[0].tool_key, "pdfcraft::extract_tables");

        let eml_res = resolver
            .resolve(&ResolveRequest::new("inspect attachment in alert.eml"))
            .expect("resolve eml");
        assert!(eml_res.stage1_matched_extensions.contains(&"eml".to_string()));
        assert_eq!(eml_res.stage1_candidate_count, 1);
        assert_eq!(eml_res.tools[0].tool_key, "mailcraft::read_eml");
    }

    #[test]
    fn stage2_semantic_filtering_returns_top_5_to_8_with_external_embeddings() {
        let (_tmp, storage) = open_temp_storage();
        seed_app(
            &storage,
            "wordcraft",
            "word",
            InstalledAppStatus::Active,
            Some("/usr/bin/wordcraft"),
            Some("stdio://wordcraft"),
            "stdin_jsonl",
        );

        let mut cmds = Vec::new();
        for i in 0..15 {
            cmds.push(mk_cmd(
                &format!("wordcraft::cmd_{i:02}"),
                "wordcraft",
                "office.document",
                "inspect",
                &format!("cmd_{i:02}"),
                "cli_direct",
                &format!("Document operation number {i}"),
                None,
            ));
        }
        storage
            .replace_app_commands("wordcraft", &cmds)
            .expect("seed 15 cmds");

        // Store 4-dim persisted embeddings where cmd_07 and cmd_03 align with query [1, 0, 0, 0].
        for i in 0..15 {
            let vec = match i {
                7 => vec![1.0, 0.0, 0.0, 0.0],
                3 => vec![0.95, 0.31, 0.0, 0.0],
                11 => vec![0.8, 0.6, 0.0, 0.0],
                _ => vec![0.1, 0.9, 0.2, 0.1],
            };
            storage
                .upsert_tool_embedding(&ToolEmbedding {
                    tool_key: format!("wordcraft::cmd_{i:02}"),
                    source_kind: ToolEmbeddingSourceKind::CliCommand,
                    app_name: "wordcraft".to_string(),
                    domain_scope: "office.document".to_string(),
                    embedder_id: "text-embedding-3-small".to_string(),
                    dim: 4,
                    vec,
                    text_hash: format!("hash_{i}"),
                    updated_at: Utc::now(),
                })
                .expect("upsert embedding");
        }

        let resolver = FastToolResolver::from_storage(&storage).expect("load");
        let query_vec = [1.0_f32, 0.0, 0.0, 0.0];

        // Request 6 tools (within 5..=8).
        let res = resolver
            .resolve(
                &ResolveRequest::new("ambiguous complex semantic query")
                    .with_query_embedding(&query_vec)
                    .with_max_tools(6),
            )
            .expect("resolve");

        assert!(res.stage2_used_external_embedding);
        assert_eq!(res.tools.len(), 6);
        assert_eq!(res.tools[0].tool_key, "wordcraft::cmd_07");
        assert_eq!(res.tools[1].tool_key, "wordcraft::cmd_03");
        assert_eq!(res.tools[2].tool_key, "wordcraft::cmd_11");

        // Clamping check: requesting 2 clamps to 5, requesting 20 clamps to 8.
        let clamped_min = resolver
            .resolve(
                &ResolveRequest::new("ambiguous")
                    .with_query_embedding(&query_vec)
                    .with_max_tools(2),
            )
            .expect("resolve min");
        assert_eq!(clamped_min.tools.len(), 5);

        let clamped_max = resolver
            .resolve(
                &ResolveRequest::new("ambiguous")
                    .with_query_embedding(&query_vec)
                    .with_max_tools(20),
            )
            .expect("resolve max");
        assert_eq!(clamped_max.tools.len(), 8);
    }

    #[test]
    fn execution_path_routes_direct_cli_stdin_pipe_tempfile_and_mcp_session() {
        let (_tmp, storage) = open_temp_storage();

        seed_app(
            &storage,
            "gridcraft",
            "excel",
            InstalledAppStatus::Active,
            Some("C:\\Craft\\gridcraft.exe"),
            Some("stdio://gridcraft"),
            "stdin_jsonl",
        );
        seed_app(
            &storage,
            "cadcraft",
            "autocad",
            InstalledAppStatus::Active,
            Some("C:\\Craft\\cadcraft.exe"),
            Some("stdio://cadcraft"),
            "temp_file",
        );

        storage
            .replace_app_commands(
                "gridcraft",
                &[
                    mk_cmd(
                        "gridcraft::read_range",
                        "gridcraft",
                        "office.spreadsheet",
                        "inspect",
                        "read_range",
                        "cli_direct",
                        "Read cell range from workbook",
                        None,
                    ),
                    mk_cmd(
                        "gridcraft::batch_update",
                        "gridcraft",
                        "office.spreadsheet",
                        "write_data",
                        "batch_update",
                        "cli_batch",
                        "Apply batch cell mutations via JSONL stdin",
                        Some(r#"{"type":"array"}"#),
                    ),
                ],
            )
            .expect("grid cmds");

        storage
            .replace_app_mcp_tools(
                "gridcraft",
                &[
                    mk_mcp(
                        "grid__inspect_sheet",
                        "gridcraft",
                        "inspect_sheet",
                        "office.spreadsheet",
                        "inspect",
                        "hybrid",
                        true,
                        "Read sheet metadata",
                    ),
                    mk_mcp(
                        "grid__interactive_pivot",
                        "gridcraft",
                        "interactive_pivot",
                        "office.spreadsheet",
                        "style_layout",
                        "mcp_stateful",
                        false,
                        "Open interactive pivot designer",
                    ),
                ],
            )
            .expect("grid mcp");

        storage
            .replace_app_commands(
                "cadcraft",
                &[mk_cmd(
                    "cadcraft::batch_plot",
                    "cadcraft",
                    "cad.drawing",
                    "convert_export",
                    "batch_plot",
                    "cli_batch",
                    "Batch plot DWG sheets via temp file manifest",
                    Some(r#"{"type":"array"}"#),
                )],
            )
            .expect("cad cmds");

        let resolver = FastToolResolver::from_storage(&storage).expect("load");

        // 1. Direct CLI for read/extract command.
        let p1 = resolver
            .select_execution_path_for_tool("gridcraft::read_range", ExecutionHint::default())
            .expect("path");
        assert_eq!(p1, Some(ExecutionPath::DirectCli));

        // 2. Hybrid read-only MCP tool with active CLI path bypasses MCP -> DirectCli.
        let p2 = resolver
            .select_execution_path_for_tool(
                "grid__inspect_sheet",
                ExecutionHint {
                    has_resolved_params: true,
                    ..Default::default()
                },
            )
            .expect("path");
        assert_eq!(p2, Some(ExecutionPath::DirectCli));

        // 3. Batch CLI with stdin_jsonl transport -> StdinPipe.
        let p3 = resolver
            .select_execution_path_for_tool(
                "gridcraft::batch_update",
                ExecutionHint {
                    is_batch_request: true,
                    payload_bytes: 2048,
                    ..Default::default()
                },
            )
            .expect("path");
        assert_eq!(p3, Some(ExecutionPath::StdinPipe));

        // 4. Large batch payload (> 64 KiB) escalates to TempFileBatch.
        let p4 = resolver
            .select_execution_path_for_tool(
                "gridcraft::batch_update",
                ExecutionHint {
                    is_batch_request: true,
                    payload_bytes: STDIN_PIPE_MAX_BYTES + 1024,
                    ..Default::default()
                },
            )
            .expect("path");
        assert_eq!(p4, Some(ExecutionPath::TempFileBatch));

        // 5. App configured with temp_file batch transport -> TempFileBatch.
        let p5 = resolver
            .select_execution_path_for_tool(
                "cadcraft::batch_plot",
                ExecutionHint {
                    is_batch_request: true,
                    ..Default::default()
                },
            )
            .expect("path");
        assert_eq!(p5, Some(ExecutionPath::TempFileBatch));

        // 6. Stateful interactive MCP tool -> McpSession.
        let p6 = resolver
            .select_execution_path_for_tool("grid__interactive_pivot", ExecutionHint::default())
            .expect("path");
        assert_eq!(p6, Some(ExecutionPath::McpSession));

        // 7. Explicit interactive session hint forces McpSession even on CLI tool.
        let p7 = resolver
            .select_execution_path_for_tool(
                "gridcraft::read_range",
                ExecutionHint {
                    requires_interactive_session: true,
                    ..Default::default()
                },
            )
            .expect("path");
        assert_eq!(p7, Some(ExecutionPath::McpSession));
    }

    #[test]
    fn benchmark_550_tools_across_10_apps_under_5ms() {
        let (_tmp, storage) = open_temp_storage();
        let app_specs = [
            ("wordcraft", "word", "office.document", "stdin_jsonl"),
            ("gridcraft", "excel", "office.spreadsheet", "stdin_jsonl"),
            (
                "deckcraft",
                "powerpoint",
                "office.presentation",
                "stdin_jsonl",
            ),
            ("pdfcraft", "pdf", "office.pdf", "stdin_jsonl"),
            ("cadcraft", "autocad", "cad.drawing", "temp_file"),
            ("figcraft", "fig", "design.ui", "stdin_jsonl"),
            ("photocraft", "photo", "media.photo", "temp_file"),
            ("vectorcraft", "vector", "design.vector", "stdin_jsonl"),
            ("mailcraft", "mail", "comm.mail", "none"),
            ("notecraft", "note", "knowledge.note", "none"),
        ];

        let verbs = [
            ("extract", "inspect", "cli_direct"),
            ("read", "inspect", "cli_direct"),
            ("search", "inspect", "cli_direct"),
            ("update", "write_data", "cli_batch"),
            ("export", "convert_export", "cli_direct"),
            ("format", "style_layout", "hybrid"),
        ];

        for (app_name, domain, scope, transport) in app_specs {
            seed_app(
                &storage,
                app_name,
                domain,
                InstalledAppStatus::Active,
                Some(&format!("C:\\Craft\\{app_name}.exe")),
                Some(&format!("stdio://{app_name}")),
                transport,
            );

            // 40 CLI commands + 15 MCP tools = 55 tools/app -> 550 total tools across 10 apps.
            let mut cmds = Vec::with_capacity(40);
            for i in 0..40 {
                let (verb, group, mode) = verbs[i % verbs.len()];
                cmds.push(mk_cmd(
                    &format!("{app_name}::{verb}_item_{i:02}"),
                    app_name,
                    scope,
                    group,
                    &format!("{verb}_item_{i:02}"),
                    mode,
                    &format!("{verb} {domain} content item {i} for enterprise workflow"),
                    if mode == "cli_batch" {
                        Some(r#"{"type":"array"}"#)
                    } else {
                        None
                    },
                ));
            }
            storage
                .replace_app_commands(app_name, &cmds)
                .expect("seed cmds");

            let mut mcps = Vec::with_capacity(15);
            for i in 0..15 {
                let (verb, group, _) = verbs[i % verbs.len()];
                mcps.push(mk_mcp(
                    &format!("{domain}__{verb}_interactive_{i:02}"),
                    app_name,
                    &format!("{verb}_interactive_{i:02}"),
                    scope,
                    group,
                    if i % 2 == 0 { "hybrid" } else { "mcp_stateful" },
                    group == "inspect",
                    &format!("Interactive {verb} {domain} workspace tool {i}"),
                ));
            }
            storage
                .replace_app_mcp_tools(app_name, &mcps)
                .expect("seed mcps");
        }

        let resolver = FastToolResolver::from_storage(&storage).expect("load 550 tools");
        let summary = resolver.summary().expect("summary");
        assert_eq!(summary.active_apps, 10);
        assert_eq!(summary.cli_commands + summary.mcp_tools, 550);

        // Warmup 1 call.
        let _ = resolver
            .resolve(&ResolveRequest::new("extract tables from report.pdf"))
            .expect("warmup");

        let queries = [
            (
                "extract tables and text from Q4_report.pdf",
                &["Q4_report.pdf"][..],
            ),
            (
                "update quarterly revenue cells in budget.xlsx",
                &["budget.xlsx"][..],
            ),
            (
                "export slides from roadmap.deckcraft to pdf",
                &["roadmap.deckcraft"][..],
            ),
            (
                "inspect layers and polylines in floorplan.dwg",
                &["floorplan.dwg"][..],
            ),
            (
                "ambiguous cross-app enterprise workflow query without file extension",
                &[][..],
            ),
        ];

        let iterations = 50;
        let mut total_us: u128 = 0;
        let mut max_us: u128 = 0;

        for iter in 0..iterations {
            let (q, files) = queries[iter % queries.len()];
            let start = Instant::now();
            let res = resolver
                .resolve(&ResolveRequest::new(q).with_files(files).with_max_tools(8))
                .expect("resolve");
            let elapsed_us = start.elapsed().as_micros();
            total_us += elapsed_us;
            if elapsed_us > max_us {
                max_us = elapsed_us;
            }
            assert!((MIN_MAX_TOOLS..=MAX_MAX_TOOLS).contains(&res.tools.len()));
        }

        let avg_us = total_us as f64 / iterations as f64;
        eprintln!(
            "[BENCHMARK] 550 tools / 10 apps ({iterations} iters): avg={avg_us:.1}us ({:.3}ms), max={max_us}us ({:.3}ms)",
            avg_us / 1000.0,
            max_us as f64 / 1000.0
        );

        let max_avg_us = if cfg!(debug_assertions) {
            25_000.0
        } else {
            5_000.0
        };
        assert!(
            avg_us < max_avg_us,
            "average 2-stage resolution latency {avg_us:.1}us exceeded {max_avg_us:.0}us budget"
        );
    }
}
