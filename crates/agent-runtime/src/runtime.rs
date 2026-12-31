use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
#[cfg(test)]
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};

use agent_flows::{
    FlowFormat, FlowStore, TriggerSpec, compile_graph, extract_triggers, flow_graph_from_job,
};
use agent_harness::app_guides;
use agent_harness::policy::PolicyEngine;
use agent_harness::skills::{
    SkillStore, filter_skills_for_servers, fold_vietnamese_ascii, match_skills_for_prompt,
};
use agent_harness::swarm::{
    CreateSwarmRequest, SwarmEventSink, SwarmOrchestrator, build_cross_session_handoff_context,
    build_swarm_coordinator_system_prompt_with_handoff, is_swarm_status_active,
    seed_chat_logs_from_job_messages,
};
use agent_harness::{CreateJobRequest, Harness};
use agent_knowledge::{
    BackupMode, BackupReport, ConflictPolicy, CraftDocumentIngestor, DEFAULT_WORKSPACE_ID,
    DocumentListFilter, EPHEMERAL_RESEARCH_WORKSPACE_ID, ExportReport, ExportScope,
    HybridCitationHit, HybridSearchEngine, HybridSearchOptions, IngestionWorker,
    IngestionWorkerConfig, KnowledgeHit, KnowledgeStorageManager, KnowledgeStore,
    ManualKnowledgeInput, MergeReport, RestoreReport, StorageCliLookup,
};
use agent_llm::LlmProvider;
use agent_mcp::{
    FileLockHandoff, IdleReaperHandle, McpCapabilityCache, McpConnectionPool, McpSupervisor,
    McpToolInfo,
};
use agent_mcp::auth::SecretResolver;
use agent_storage::{
    ModelAttribution, NewDesignProject, NewDesignRevision, RoutingProposal,
    RoutingProposalStatus, Storage, normalize_absolute_path, secrets,
};
use agent_types::{
    AgentRule, AgentTokenUsage, AppConfig, Approval, ClarificationQuestion, ClarificationRecord,
    DataPaths, DesignArtifactRef, DesignProjectPhase, DesignProjectRecord, DesignRevisionDiff,
    DesignRevisionRecord, FlowDefinition, FlowGraph, Job, JobStatus, McpAuthKind, McpServerConfig,
    McpTransportKind, Message, MessageRole, OAuthConfig, PermissionTier, RerunSwarmInput, Role,
    SaveSkillInput, SkillDocument, SkillImprovementProposal, SnapshotRecord, StartSwarmInput,
    Step, SwarmBoardFilter, SwarmDetailDto, SwarmMessage, SwarmMessageKind, SwarmRun, TaskRecord,
};
use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::{DateTime, Utc};
use craft_installer::{AppManifest, AppManifestEntry, ChecksumPolicy, CraftInstaller, ResolvedRelease};
use futures::stream::StreamExt;
use mcp_router::{
    AppDomain, Embedder, FastToolResolver, MergeMode, SubtoolDomainShard, SubtoolEntry,
    SubtoolIndex, SubtoolKind, SubtoolSeed, ToolIndexEntry, ToolIndexer, ToolOverrides,
    ToolRegistry, default_embedder,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::agent_rules::{
    default_agent_rules, delete_agent_rule, load_agent_rules, reset_agent_rules, save_agent_rules,
};
use crate::app_discovery::{
    AppDiscoveryWatcher, AppDiscoveryWatcherHandle, AppIndexUpdatedEvent, DiscoveryScanReport,
    invalidate_routing_cache_for_apps,
};
use crate::apps_config::AppsSyncConfig;
use crate::artifacts::{
    ArtifactDto, ArtifactPreviewDto, classify_artifact, collect_job_artifacts,
    export_markdown_to_docx as convert_md_artifact_to_docx,
    read_artifact_preview as load_artifact_preview, reveal_in_file_manager,
};
use crate::cli_executor::CliExecutor;
use crate::config::{
    effective_workspaces_dir, load_config, repair_mcp_servers_with_policy, save_config,
};
use crate::flows::get_flow;
use crate::hierarchical_router::HierarchicalRouter;
use crate::intent::{
    BUILTIN_WORKSPACE_SERVER, DecomposedStep, RequestMode, RequestPlan, contains_whole_word,
    decompose_user_request, effective_max_steps_for_intent, effective_tool_cap_for_intent,
    route_chat_servers_with_input,
};
use crate::introspection::IntrospectionEngine;
use crate::knowledge_service::{
    KbAddFileResultDto, KbChunkDto, KbDocumentDto, KbDocumentListPageDto, KbHealthDto,
    KbIndexingProgressDto, KbRepairDto, KbWorkspaceProgressDto, build_indexing_progress,
    build_workspace_progress, count_supported_files, default_manual_backup_path,
    default_workspace_name_for_folder, enrich_document_dto, enrich_document_dtos,
    ingest_outcome_to_dto, validate_restore_confirmed, workspace_id_for_folder,
};
use crate::llm::{
    ProviderPurpose, VisionStatusDto, allow_gateway_route_half_open_probe, build_fast_provider,
    build_model_pool_with_options, build_provider, build_provider_with_options,
    build_vision_provider_with_options, check_vision_status, latest_served_route_for,
    latest_served_route_for_job, purpose_for_flow, reset_gateway_route_circuit,
};
use crate::mail::{MailMessage, format_mail_prompt, parse_inbox_messages};
use crate::optimization_pack::{
    ExportOptimizationPackReport, ExportPackOptions, ImportOptimizationPackReport,
    PreviewOptimizationPackReport,
};
use crate::paths::resolve_data_dir;
#[cfg(test)]
use crate::paths::resolve_mock_craft_mcp;
use crate::research_service::{
    ResearchProviderDto, ResearchService, SaveResearchProviderInput, WebReadUrlsResultDto,
    ensure_research_app_registered, list_research_providers as list_research_provider_dtos,
    save_research_provider as save_research_provider_dto,
};
use crate::role_templates::{role_slug, tag_slug, templates_for_role};
use crate::roles::{CRAFT_APPS, app_call_timeout_secs, app_display_name, role_packs};
use crate::self_tuning::{
    ApplyImprovementReport, RevertImprovementReport, SelfTuningEngine,
    strip_existing_append_description,
};
use crate::training_export::{
    TrainingExportOptions, TrainingExportReport, export_training_data_from_storage,
};

/// Resolves MCP server secrets from OS Keychain with an in-memory fallback cache
/// (so demo/headless environments without interactive keyring still function smoothly).
#[derive(Debug, Default)]
pub struct KeychainSecretResolver {
    fallback: RwLock<HashMap<String, String>>,
}

impl KeychainSecretResolver {
    pub fn set_fallback(&self, key: &str, value: &str) {
        self.fallback
            .write()
            .expect("secret fallback lock poisoned")
            .insert(key.to_string(), value.to_string());
    }

    pub fn remove_fallback(&self, key: &str) {
        self.fallback
            .write()
            .expect("secret fallback lock poisoned")
            .remove(key);
    }
}

impl SecretResolver for KeychainSecretResolver {
    fn resolve(&self, secret_key: &str) -> Option<String> {
        if let Some(v) = secrets::get_secret(secret_key) {
            return Some(v);
        }
        self.fallback
            .read()
            .expect("secret fallback lock poisoned")
            .get(secret_key)
            .cloned()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppStatusDto {
    pub name: String,
    pub display_name: String,
    pub in_roles: bool,
    pub status: String,
    pub source: String,
    pub version: Option<String>,
    pub latest_version: Option<String>,
    pub update_available: bool,
    pub repo: Option<String>,
    pub upstream_repo: Option<String>,
    pub release_source: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppUpdateItemDto {
    pub app: String,
    pub display_name: String,
    pub from_version: Option<String>,
    pub to_version: String,
    pub source: String,
    pub repo: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppUpdateErrorDto {
    pub app: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppUpdateSummaryDto {
    pub checked: usize,
    pub updated: Vec<AppUpdateItemDto>,
    pub available: Vec<AppUpdateItemDto>,
    pub up_to_date: usize,
    pub failed: Vec<AppUpdateErrorDto>,
    pub checked_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewImageDto {
    pub file_path: String,
    pub png_path: String,
    pub data_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobDetailDto {
    pub job: Job,
    pub steps: Vec<Step>,
    pub approvals: Vec<Approval>,
    pub tasks: Vec<TaskRecord>,
    pub snapshots: Vec<SnapshotRecord>,
    pub citations: Vec<String>,
    #[serde(default)]
    pub citation_hits: Vec<HybridCitationHit>,
    pub previews: Vec<PreviewImageDto>,
    pub artifacts: Vec<ArtifactDto>,
    pub total_tokens: i64,
    pub agent_tokens: Vec<AgentTokenUsage>,
    pub compaction_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BusinessMcpToolDto {
    pub full_name: String,
    pub name: String,
    pub description: String,
    pub tier: PermissionTier,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BusinessMcpDto {
    pub id: String,
    pub display_name: String,
    pub transport: McpTransportKind,
    pub url: Option<String>,
    pub command: String,
    pub args: Vec<String>,
    pub auth_kind: McpAuthKind,
    pub auth_header: Option<String>,
    pub has_secret: bool,
    pub enabled: bool,
    pub oauth: Option<OAuthConfig>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveBusinessMcpInput {
    pub id: String,
    pub display_name: Option<String>,
    pub transport: McpTransportKind,
    pub url: Option<String>,
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    pub auth_kind: McpAuthKind,
    pub auth_header: Option<String>,
    pub secret: Option<String>,
    pub enabled: bool,
    pub oauth: Option<OAuthConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSummaryDto {
    pub id: String,
    pub title: String,
    pub status: String,
    pub workspace: String,
    pub input_path: Option<String>,
    pub message_count: usize,
    pub last_message: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub swarm_id: Option<String>,
}

#[allow(dead_code)]
struct DemoChild(Child);

impl Drop for DemoChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncToolsReport {
    pub servers_synced: Vec<String>,
    pub server_counts: BTreeMap<String, usize>,
    pub failed_servers: Vec<(String, String)>,
    pub total_tools: usize,
    pub embedder_id: String,
    pub embedding_dim: usize,
    pub index_path: PathBuf,
    pub index_size_bytes: u64,
    #[serde(default)]
    pub overrides_applied: usize,
    #[serde(default)]
    pub subtool_count: usize,
    #[serde(default)]
    pub subtools_index_path: Option<PathBuf>,
}

const MCP_WARMUP_PER_SERVER_TIMEOUT_SECS: u64 = 6;
const MIN_REAL_WARMUP_BINARY_BYTES: u64 = 4096;
const MAX_TRACE_PREVIEW_REFS: usize = 12;
const MAX_SEEN_TRIGGER_FILES: usize = 4_096;
const TRACE_SUMMARY_CACHE_CAP: usize = 64;
const CONV_SUMMARY_CACHE_CAP: usize = 256;
const RAG_CITATION_CACHE_CAP: usize = 64;
const JOB_CITATION_HITS_CAP: usize = 128;

#[derive(Debug)]
struct BoundedLru<K, V> {
    cap: usize,
    map: HashMap<K, V>,
    order: VecDeque<K>,
}

impl<K: Eq + std::hash::Hash + Clone, V> BoundedLru<K, V> {
    fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn touch(&mut self, key: &K) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key.clone());
    }

    fn get(&mut self, key: &K) -> Option<&V> {
        if !self.map.contains_key(key) {
            return None;
        }
        self.touch(key);
        self.map.get(key)
    }

    fn peek(&self, key: &K) -> Option<&V> {
        self.map.get(key)
    }

    fn insert(&mut self, key: K, value: V) {
        if self.map.contains_key(&key) {
            self.map.insert(key.clone(), value);
            self.touch(&key);
            return;
        }
        while self.map.len() >= self.cap {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            } else {
                break;
            }
        }
        self.order.push_back(key.clone());
        self.map.insert(key, value);
    }

    fn remove(&mut self, key: &K) -> Option<V> {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.map.remove(key)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.map.len()
    }

    #[cfg(test)]
    fn contains_key(&self, key: &K) -> bool {
        self.map.contains_key(key)
    }
}

#[derive(Debug)]
struct BoundedSet<K> {
    cap: usize,
    set: HashSet<K>,
    order: VecDeque<K>,
}

impl<K: Eq + std::hash::Hash + Clone> BoundedSet<K> {
    fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            set: HashSet::new(),
            order: VecDeque::new(),
        }
    }

    fn contains(&self, key: &K) -> bool {
        self.set.contains(key)
    }

    fn insert(&mut self, key: K) -> bool {
        if self.set.contains(&key) {
            return false;
        }
        while self.set.len() >= self.cap {
            if let Some(oldest) = self.order.pop_front() {
                self.set.remove(&oldest);
            } else {
                break;
            }
        }
        self.order.push_back(key.clone());
        self.set.insert(key)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.set.len()
    }
}

#[derive(Debug, Clone)]
pub struct RuntimeStreamDelta {
    pub job_id: String,
    pub message_index: usize,
    pub role: String,
    pub delta: String,
}

#[derive(Debug, Clone, Default)]
struct TraceSummary {
    citations: Vec<String>,
    citation_hits: Vec<HybridCitationHit>,
    preview_refs: Vec<(String, String)>,
    has_persisted_kb_event: bool,
    compaction_count: usize,
}

/// In-memory per-job execution guard ensuring at most one active turn or
/// state-mutating run executes for a given `job_id` at a time.
#[derive(Debug)]
pub struct JobRunGuard {
    _permit: tokio::sync::OwnedMutexGuard<()>,
}

pub struct AgentRuntime {
    paths: DataPaths,
    config: RwLock<AppConfig>,
    storage: Storage,
    knowledge_store: Arc<KnowledgeStore>,
    hybrid_search: Arc<HybridSearchEngine>,
    ingestion_worker: Arc<IngestionWorker>,
    fast_tool_resolver: Arc<FastToolResolver>,
    secret_resolver: Arc<KeychainSecretResolver>,
    capability_cache: Arc<McpCapabilityCache>,
    mcp: RwLock<Arc<McpSupervisor>>,
    tool_registry: Arc<RwLock<ToolRegistry>>,
    subtool_index: Arc<RwLock<SubtoolIndex>>,
    tool_registry_arc: Arc<RwLock<Arc<ToolRegistry>>>,
    subtool_index_arc: Arc<RwLock<Arc<SubtoolIndex>>>,
    cached_retriever: Arc<RwLock<Option<Arc<mcp_router::HybridRetriever>>>>,
    embedder: Arc<dyn Embedder>,
    file_lock_handoff: Arc<FileLockHandoff>,
    cli_executor: Arc<CliExecutor>,
    app_discovery: Arc<AppDiscoveryWatcher>,
    app_discovery_handle: Mutex<Option<AppDiscoveryWatcherHandle>>,
    app_discovery_bridge: Mutex<Option<tokio::task::JoinHandle<()>>>,
    hierarchical_router: Arc<HierarchicalRouter>,
    research_service: Arc<ResearchService>,
    idle_reaper: Mutex<Option<IdleReaperHandle>>,
    providers: Mutex<HashMap<String, Arc<dyn LlmProvider>>>,
    web_transport: RwLock<Option<Arc<dyn llm_gateway::WebSessionTransport>>>,
    job_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    #[allow(dead_code)]
    demo_processes: Mutex<Vec<DemoChild>>,
    cron_last_fired: Mutex<HashMap<String, Instant>>,
    seen_trigger_files: Mutex<BoundedSet<String>>,
    latest_releases: RwLock<HashMap<String, ResolvedRelease>>,
    job_citation_hits: RwLock<BoundedLru<String, Vec<HybridCitationHit>>>,
    rag_citation_cache: Mutex<BoundedLru<String, (String, Vec<HybridCitationHit>)>>,
    trace_summary_cache: Mutex<BoundedLru<String, (Option<SystemTime>, u64, TraceSummary)>>,
    conv_summary_cache: Mutex<BoundedLru<String, (String, i64, usize, String)>>,
    rules_cache: RwLock<Option<(Option<SystemTime>, u64, Vec<AgentRule>)>>,
    skills_cache: RwLock<Option<(u64, Vec<SkillDocument>)>>,
    dirs_ensured: AtomicBool,
    swarm_sessions_backfilled: AtomicBool,
    startup_warmup_abort: Mutex<Option<tokio::task::AbortHandle>>,
    startup_warmup_cancel: Mutex<Option<(Arc<AtomicBool>, Arc<tokio::sync::Notify>)>>,
    stream_delta_tx: tokio::sync::broadcast::Sender<RuntimeStreamDelta>,
    route_fallback_tx: tokio::sync::broadcast::Sender<llm_gateway::GatewayFallbackEvent>,
    last_route_fallback: Arc<Mutex<Option<llm_gateway::GatewayFallbackEvent>>>,
    fallback_callback: llm_gateway::FallbackEventCallback,
}

use std::collections::HashSet;

impl Drop for AgentRuntime {
    fn drop(&mut self) {
        self.cancel_background_warmup();
        if let Ok(mut slot) = self.app_discovery_bridge.lock()
            && let Some(handle) = slot.take()
        {
            handle.abort();
        }
        if let Ok(mut slot) = self.idle_reaper.lock() {
            *slot = None;
        }
    }
}

/// Options controlling eager vs lazy subsystem initialization in [`AgentRuntime::open_with_options`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeOpenOptions {
    /// Whether to spawn background MCP capability warmup immediately after opening.
    pub background_warmup: bool,
    /// Whether to eagerly load/seed `tools_index.bin` and `subtools_index.bin` on startup.
    pub load_tool_indices: bool,
    /// Whether to eagerly open `eaa_knowledge.db` on disk (when `false`, uses a lightweight
    /// in-memory `KnowledgeStore` to avoid SQLite I/O & legacy migration for admin CLI commands).
    pub open_knowledge: bool,
    /// Whether to mark orphaned active jobs/swarms as `failed` on startup.
    /// Set to `false` for CLI/short-lived invocations so concurrent reads/runs never clobber
    /// an active job owned by another process.
    pub recover_orphaned_active_jobs: bool,
}

impl Default for RuntimeOpenOptions {
    fn default() -> Self {
        Self {
            background_warmup: true,
            load_tool_indices: true,
            open_knowledge: true,
            recover_orphaned_active_jobs: true,
        }
    }
}

impl RuntimeOpenOptions {
    /// Lightweight preset for short-lived `eaa` CLI admin commands (`apps`, `sync-tools`, etc.).
    pub fn cli_fast() -> Self {
        Self {
            background_warmup: false,
            load_tool_indices: false,
            open_knowledge: false,
            recover_orphaned_active_jobs: false,
        }
    }
}

impl AgentRuntime {
    pub fn open(data_dir_override: Option<PathBuf>) -> Result<Arc<Self>> {
        Self::open_with_options(data_dir_override, RuntimeOpenOptions::default())
    }

    pub fn open_with_options(
        data_dir_override: Option<PathBuf>,
        opts: RuntimeOpenOptions,
    ) -> Result<Arc<Self>> {
        let root = resolve_data_dir(data_dir_override)?;
        let paths = DataPaths::from_root(root);
        paths.ensure_dirs()?;

        let mut cfg = load_config(&paths)?;
        if let Some(zalo_cfg) = cfg.mcp.servers.get_mut("zalo") {
            crate::paths::configure_zalo_mcp_server(&paths.apps_dir, None, zalo_cfg);
        }
        let storage = Storage::open(&paths.system_db_path, &paths.snapshots_dir)?;
        let knowledge_store = if opts.open_knowledge {
            let ks = KnowledgeStore::open(&paths.knowledge_db_path)?;
            let legacy_state_db = paths.legacy_state_db_path();
            if legacy_state_db.is_file() {
                match ks.migrate_from_legacy_state_db(&legacy_state_db) {
                    Ok(report) if report.migrated_docs > 0 || report.migrated_chunks > 0 => {
                        tracing::info!(
                            migrated_docs = report.migrated_docs,
                            migrated_chunks = report.migrated_chunks,
                            skipped_existing_docs = report.skipped_existing_docs,
                            "migrated legacy knowledge chunks from state.db into eaa_knowledge.db"
                        );
                    }
                    Ok(_) => {}
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            legacy_path = %legacy_state_db.display(),
                            "legacy state.db knowledge migration failed; continuing with eaa_knowledge.db"
                        );
                    }
                }
            }
            ks
        } else {
            KnowledgeStore::open_in_memory()?
        };
        let knowledge_store = Arc::new(knowledge_store);
        let hybrid_search = Arc::new(knowledge_store.hybrid_search_engine());
        let cli_lookup = Arc::new(StorageCliLookup::new(storage.clone()));
        let ingestor = Arc::new(CraftDocumentIngestor::with_local_embedder(
            (*knowledge_store).clone(),
            cli_lookup,
        ));
        let ingestion_worker = Arc::new(IngestionWorker::new(
            ingestor,
            IngestionWorkerConfig::default(),
        ));
        if let Err(err) = ensure_research_app_registered(&storage) {
            tracing::warn!(error = %err, "failed to register research.web app in eaa_system.db");
        }
        let fast_tool_resolver = Arc::new(FastToolResolver::from_storage(&storage)?);
        if opts.recover_orphaned_active_jobs {
            if let Ok(recovered) = storage.recover_orphaned_jobs()
                && recovered > 0
            {
                tracing::warn!(recovered, "recovered orphaned active jobs on startup");
            }
            if let Ok(recovered_swarms) = storage.recover_orphaned_swarms()
                && recovered_swarms > 0
            {
                tracing::warn!(
                    recovered = recovered_swarms,
                    "recovered orphaned active swarms on startup"
                );
            }
        }
        let secret_resolver = Arc::new(KeychainSecretResolver::default());
        let cache_path = paths.root.join("cache").join("mcp_capabilities.json");
        let capability_cache = Arc::new(McpCapabilityCache::load_or_new(cache_path));
        let mcp = Arc::new(
            McpSupervisor::with_secret_resolver(
                cfg.mcp.servers.clone(),
                Duration::from_secs(cfg.harness.mcp_call_timeout_secs),
                cfg.harness.max_active_tools,
                secret_resolver.clone(),
            )
            .with_capability_cache(Arc::clone(&capability_cache)),
        );
        let embedder = default_embedder();
        let has_persisted_config =
            paths.config_path.is_file() || paths.apps_dir.join("installed.json").is_file();
        let (initial_registry, initial_subtool_index) = if opts.load_tool_indices {
            let reg = load_or_seed_tool_registry(
                &paths.tools_index_path,
                &paths.tool_overrides_path(),
                &cfg.mcp.servers,
                has_persisted_config,
                embedder.as_ref(),
            )?;
            let sub = load_or_seed_subtool_index(
                &paths.subtools_index_path(),
                &paths.subtools_dir(),
                &cfg.mcp.servers,
                has_persisted_config,
            )?;
            (reg, sub)
        } else {
            (
                ToolRegistry::build_from_tools(Vec::new(), embedder.as_ref())?,
                SubtoolIndex::default(),
            )
        };
        let initial_reg_arc = Arc::new(initial_registry.clone());
        let initial_retriever = if initial_reg_arc.is_empty() {
            None
        } else {
            Some(Arc::new(mcp_router::HybridRetriever::new(
                Arc::clone(&initial_reg_arc),
                Arc::clone(&embedder),
            )))
        };
        let tool_registry = Arc::new(RwLock::new(initial_registry));
        let tool_registry_arc = Arc::new(RwLock::new(initial_reg_arc));
        let cached_retriever = Arc::new(RwLock::new(initial_retriever));
        let subtool_index_arc = Arc::new(RwLock::new(Arc::new(initial_subtool_index.clone())));
        let subtool_index = Arc::new(RwLock::new(initial_subtool_index));
        let idle_secs = cfg.harness.mcp_idle_shutdown_secs;
        let file_lock_handoff = Arc::new(FileLockHandoff::new());
        let cli_scratch_dir = paths.root.join("scratch").join("cli_batch");
        let cli_executor = Arc::new(CliExecutor::new(
            cli_scratch_dir,
            Arc::clone(&file_lock_handoff),
        ));
        let app_discovery = Arc::new(AppDiscoveryWatcher::new(paths.clone(), storage.clone()));
        let hierarchical_router = Arc::new(HierarchicalRouter::new(
            storage.clone(),
            Arc::clone(&app_discovery),
        ));
        let research_service = Arc::new(ResearchService::new(
            paths.clone(),
            storage.clone(),
            Arc::clone(&knowledge_store),
            Arc::clone(&secret_resolver) as Arc<dyn SecretResolver>,
            Arc::clone(&cli_executor),
            Arc::clone(&hierarchical_router),
            cfg.clone(),
        ));

        let (stream_delta_tx, _) = tokio::sync::broadcast::channel(2048);
        let (route_fallback_tx, _) = tokio::sync::broadcast::channel(256);
        let last_route_fallback: Arc<Mutex<Option<llm_gateway::GatewayFallbackEvent>>> =
            Arc::new(Mutex::new(None));
        let fallback_tx_cb = route_fallback_tx.clone();
        let last_fallback_cb = Arc::clone(&last_route_fallback);
        let fallback_callback: llm_gateway::FallbackEventCallback = Arc::new(move |ev| {
            if let Ok(mut guard) = last_fallback_cb.lock() {
                *guard = Some(ev.clone());
            }
            let _ = fallback_tx_cb.send(ev);
        });

        let rt = Arc::new(Self {
            paths,
            config: RwLock::new(cfg),
            storage,
            knowledge_store,
            hybrid_search,
            ingestion_worker,
            fast_tool_resolver,
            secret_resolver,
            capability_cache,
            mcp: RwLock::new(mcp),
            tool_registry,
            subtool_index,
            tool_registry_arc,
            subtool_index_arc,
            cached_retriever,
            embedder,
            file_lock_handoff,
            cli_executor,
            app_discovery,
            app_discovery_handle: Mutex::new(None),
            app_discovery_bridge: Mutex::new(None),
            hierarchical_router,
            research_service,
            idle_reaper: Mutex::new(None),
            providers: Mutex::new(HashMap::new()),
            web_transport: RwLock::new(None),
            job_locks: Mutex::new(HashMap::new()),
            demo_processes: Mutex::new(Vec::new()),
            cron_last_fired: Mutex::new(HashMap::new()),
            seen_trigger_files: Mutex::new(BoundedSet::new(MAX_SEEN_TRIGGER_FILES)),
            latest_releases: RwLock::new(HashMap::new()),
            job_citation_hits: RwLock::new(BoundedLru::new(JOB_CITATION_HITS_CAP)),
            rag_citation_cache: Mutex::new(BoundedLru::new(RAG_CITATION_CACHE_CAP)),
            trace_summary_cache: Mutex::new(BoundedLru::new(TRACE_SUMMARY_CACHE_CAP)),
            conv_summary_cache: Mutex::new(BoundedLru::new(CONV_SUMMARY_CACHE_CAP)),
            rules_cache: RwLock::new(None),
            skills_cache: RwLock::new(None),
            dirs_ensured: AtomicBool::new(true),
            swarm_sessions_backfilled: AtomicBool::new(false),
            startup_warmup_abort: Mutex::new(None),
            startup_warmup_cancel: Mutex::new(None),
            stream_delta_tx,
            route_fallback_tx,
            last_route_fallback,
            fallback_callback,
        });
        rt.start_idle_reaper_for(&rt.mcp_arc(), idle_secs);
        if opts.background_warmup {
            rt.spawn_startup_capability_warmup();
        }
        Ok(rt)
    }

    pub fn subscribe_stream_deltas(&self) -> tokio::sync::broadcast::Receiver<RuntimeStreamDelta> {
        self.stream_delta_tx.subscribe()
    }

    pub fn subscribe_route_fallbacks(
        &self,
    ) -> tokio::sync::broadcast::Receiver<llm_gateway::GatewayFallbackEvent> {
        self.route_fallback_tx.subscribe()
    }

    pub fn last_route_fallback(&self) -> Option<llm_gateway::GatewayFallbackEvent> {
        self.last_route_fallback.lock().ok().and_then(|g| g.clone())
    }

    pub fn last_served_route(
        &self,
        route_override: Option<&str>,
    ) -> Option<llm_gateway::ServedRouteInfo> {
        let cfg = self.config_snapshot();
        let wt = self.web_transport();
        latest_served_route_for(
            &cfg,
            route_override,
            wt.as_ref(),
            Some(&self.fallback_callback),
        )
    }

    pub fn last_served_route_for_job(
        &self,
        job_id: &str,
        route_override: Option<&str>,
    ) -> Option<llm_gateway::ServedRouteInfo> {
        let cfg = self.config_snapshot();
        let wt = self.web_transport();
        latest_served_route_for_job(
            &cfg,
            job_id,
            route_override,
            wt.as_ref(),
            Some(&self.fallback_callback),
        )
    }

    pub fn model_attribution_from_served_route(
        info: &llm_gateway::ServedRouteInfo,
    ) -> ModelAttribution {
        let effective_provider = if !info.effective_provider.trim().is_empty() {
            info.effective_provider.clone()
        } else {
            info.route_id.clone()
        };
        let requested_route = if !info.requested_route.trim().is_empty() {
            Some(info.requested_route.clone())
        } else {
            None
        };
        ModelAttribution {
            effective_provider: Some(effective_provider),
            effective_model: Some(info.model.clone()),
            requested_route,
            fallback_reason: info.fallback_reason.clone(),
        }
    }

    pub fn persist_job_model_attribution(&self, job_id: &str) {
        let Some(served) = self
            .last_served_route_for_job(job_id, None)
            .or_else(|| {
                self.last_served_route(None)
                    .filter(|info| info.job_id.is_none() || info.job_id.as_deref() == Some(job_id))
            })
        else {
            return;
        };
        let attribution = Self::model_attribution_from_served_route(&served);
        self.apply_model_attribution_to_job(job_id, &attribution);
    }

    pub fn apply_model_attribution_to_job(&self, job_id: &str, attribution: &ModelAttribution) {
        if !attribution.has_any() {
            return;
        }
        if let Err(err) = self
            .storage
            .backfill_job_steps_attribution(job_id, attribution)
        {
            tracing::warn!(
                job_id = %job_id,
                error = %err,
                "failed to backfill job_steps model attribution"
            );
        }
        let mut target_session_ids = std::collections::BTreeSet::new();
        target_session_ids.insert(job_id.to_string());
        // `append_chat_log(job_id, ...)` auto-creates a `chat_sessions(id = job_id)` row, which
        // can shadow a distinct `chat_sessions(id != job_id, job_id = job_id)` row under
        // `get_chat_session_by_job`'s `WHERE id = ?1 OR job_id = ?1 LIMIT 1` lookup.
        if let Ok(session_ids) = self.storage.list_chat_session_ids_by_job(job_id) {
            for sid in session_ids {
                target_session_ids.insert(sid);
            }
        }
        for target_id in target_session_ids {
            if let Err(err) = self
                .storage
                .backfill_chat_logs_attribution(&target_id, attribution)
            {
                tracing::warn!(
                    job_id = %job_id,
                    session_id = %target_id,
                    error = %err,
                    "failed to backfill chat_logs model attribution"
                );
            }
        }
    }

    pub fn reset_web_route_circuit(&self, provider_or_route: &str) -> usize {
        reset_gateway_route_circuit(provider_or_route)
    }

    pub fn allow_web_route_half_open_probe(&self, provider_or_route: &str) -> usize {
        allow_gateway_route_half_open_probe(provider_or_route)
    }

    fn ensure_dirs_cached(&self) -> Result<()> {
        if self.dirs_ensured.load(Ordering::Acquire) {
            return Ok(());
        }
        self.paths.ensure_dirs()?;
        self.dirs_ensured.store(true, Ordering::Release);
        Ok(())
    }

    pub fn capability_cache(&self) -> Arc<McpCapabilityCache> {
        Arc::clone(&self.capability_cache)
    }

    pub fn tool_registry(&self) -> Arc<RwLock<ToolRegistry>> {
        Arc::clone(&self.tool_registry)
    }

    pub fn subtool_index(&self) -> Arc<RwLock<SubtoolIndex>> {
        Arc::clone(&self.subtool_index)
    }

    pub fn embedder(&self) -> Arc<dyn Embedder> {
        Arc::clone(&self.embedder)
    }

    pub fn file_lock_handoff(&self) -> Arc<FileLockHandoff> {
        Arc::clone(&self.file_lock_handoff)
    }

    pub fn cli_executor(&self) -> Arc<CliExecutor> {
        Arc::clone(&self.cli_executor)
    }

    pub fn knowledge_store(&self) -> Arc<KnowledgeStore> {
        Arc::clone(&self.knowledge_store)
    }

    pub fn hybrid_search_engine(&self) -> Arc<HybridSearchEngine> {
        Arc::clone(&self.hybrid_search)
    }

    pub fn ingestion_worker(&self) -> Arc<IngestionWorker> {
        Arc::clone(&self.ingestion_worker)
    }

    pub fn fast_tool_resolver(&self) -> Arc<FastToolResolver> {
        Arc::clone(&self.fast_tool_resolver)
    }

    pub fn knowledge_storage_manager(&self) -> KnowledgeStorageManager {
        self.knowledge_store
            .storage_manager(self.paths.kb_backups_dir.clone())
    }

    pub fn app_discovery(&self) -> Arc<AppDiscoveryWatcher> {
        Arc::clone(&self.app_discovery)
    }

    pub fn hierarchical_router(&self) -> Arc<HierarchicalRouter> {
        Arc::clone(&self.hierarchical_router)
    }

    pub fn research_service(&self) -> Arc<ResearchService> {
        Arc::clone(&self.research_service)
    }

    /// Injects a hidden-browser backend (e.g. EAA's Tauri hidden WebView) into
    /// `ResearchService` so web search and page fetching work out of the box
    /// without requiring external search API keys.
    pub fn set_research_browser_backend(
        &self,
        backend: Arc<dyn research_agent::HiddenBrowserBackend>,
    ) {
        self.research_service.set_browser_backend(backend);
    }

    /// Injects the platform-specific `WebSessionTransport` (e.g. `TauriWebSessionTransport`)
    /// so `web/*` model aliases route through the active WebView sessions.
    pub fn set_web_transport(&self, transport: Arc<dyn llm_gateway::WebSessionTransport>) {
        self.research_service
            .set_web_transport(Arc::clone(&transport));
        if let Ok(mut guard) = self.web_transport.write() {
            *guard = Some(transport);
        }
    }

    pub fn web_transport(&self) -> Option<Arc<dyn llm_gateway::WebSessionTransport>> {
        self.web_transport
            .read()
            .ok()
            .and_then(|guard| guard.clone())
    }

    fn build_runtime_provider(
        &self,
        cfg: &AppConfig,
        purpose: ProviderPurpose,
        provider_override: Option<&str>,
    ) -> Result<Arc<dyn LlmProvider>> {
        build_provider_with_options(
            cfg,
            purpose,
            provider_override,
            self.web_transport(),
            Some(Arc::clone(&self.fallback_callback)),
        )
    }

    pub async fn web_search(
        &self,
        queries: Vec<String>,
        max_results: u8,
    ) -> Result<research_agent::SearchResponse> {
        self.research_service
            .sync_config(self.config_snapshot());
        self.research_service.web_search(queries, max_results).await
    }

    pub async fn web_read_urls(
        &self,
        urls: Vec<String>,
        save_to_workspace: bool,
        workspace_id: Option<&str>,
    ) -> Result<WebReadUrlsResultDto> {
        self.research_service
            .sync_config(self.config_snapshot());
        self.research_service
            .web_read_urls(urls, save_to_workspace, workspace_id)
            .await
    }

    pub async fn deep_research(
        &self,
        request: research_agent::DeepResearchRequest,
        on_progress: Option<research_agent::ResearchProgressCallback>,
    ) -> Result<research_agent::DeepResearchReport> {
        self.deep_research_with_override(request, on_progress, None)
            .await
    }

    pub async fn deep_research_with_override(
        &self,
        request: research_agent::DeepResearchRequest,
        on_progress: Option<research_agent::ResearchProgressCallback>,
        provider_override: Option<&str>,
    ) -> Result<research_agent::DeepResearchReport> {
        self.research_service
            .sync_config(self.config_snapshot());
        self.research_service
            .deep_research_with_override(request, on_progress, provider_override)
            .await
    }

    pub fn save_research_source(
        &self,
        doc_id: &str,
        target_workspace_id: Option<&str>,
    ) -> Result<bool> {
        self.research_service
            .save_research_source(doc_id, target_workspace_id)
    }

    pub fn purge_expired_research_sources(&self) -> Result<usize> {
        self.research_service.purge_expired_research_sources()
    }

    pub fn list_research_providers(&self) -> Result<Vec<ResearchProviderDto>> {
        list_research_provider_dtos(&self.storage, self.secret_resolver.as_ref())
    }

    pub fn save_research_provider(
        &self,
        input: SaveResearchProviderInput,
    ) -> Result<ResearchProviderDto> {
        save_research_provider_dto(
            &self.storage,
            self.secret_resolver.as_ref(),
            |secret_name, val| match val {
                Some(v) => self.secret_resolver.set_fallback(secret_name, v),
                None => self.secret_resolver.remove_fallback(secret_name),
            },
            input,
        )
    }

    pub fn subscribe_app_index_updates(&self) -> tokio::sync::broadcast::Receiver<AppIndexUpdatedEvent> {
        self.app_discovery.subscribe()
    }

    /// Reacts to an [`AppIndexUpdatedEvent`] by atomically hot-reloading the in-memory
    /// [`FastToolResolver`] from `eaa_system.db` and draining any `pending_cli` documents
    /// queued for newly active/updated Craft CLI apps.
    pub async fn handle_app_index_updated(&self, event: &AppIndexUpdatedEvent) {
        if let Err(err) = self.fast_tool_resolver.hot_reload(&self.storage) {
            tracing::warn!(
                reason = %event.reason,
                error = %err,
                "failed to hot-reload FastToolResolver on app index update"
            );
        }

        let mut active_candidates: BTreeSet<&str> = BTreeSet::new();
        for app in event.added_apps.iter().chain(event.updated_apps.iter()) {
            let trimmed = app.trim();
            if !trimmed.is_empty() {
                active_candidates.insert(trimmed);
            }
        }
        for app_name in active_candidates {
            match self.ingestion_worker.drain_pending_for_app(app_name).await {
                Ok(report) if report.attempted > 0 => {
                    tracing::info!(
                        app = app_name,
                        attempted = report.attempted,
                        indexed = report.indexed,
                        unchanged = report.unchanged,
                        still_blocked = report.still_blocked,
                        failed = report.failed,
                        "drained pending_cli knowledge queue after Craft CLI activation"
                    );
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(
                        app = app_name,
                        error = %err,
                        "failed to drain pending_cli knowledge queue for app"
                    );
                }
            }
        }
    }

    pub fn start_app_discovery_watcher(&self) -> Result<()> {
        let mut slot = self
            .app_discovery_handle
            .lock()
            .map_err(|_| anyhow::anyhow!("app_discovery_handle lock poisoned"))?;
        if slot.is_some() {
            return Ok(());
        }
        let handle = self.app_discovery.start_watching()?;
        *slot = Some(handle);
        drop(slot);

        // Spawn internal reactive bridge on AppDiscoveryWatcher events so FastToolResolver
        // hot-reloads and pending_cli documents auto-index even outside the Tauri shell.
        if let Ok(rt_handle) = tokio::runtime::Handle::try_current() {
            let mut bridge_slot = self
                .app_discovery_bridge
                .lock()
                .map_err(|_| anyhow::anyhow!("app_discovery_bridge lock poisoned"))?;
            if bridge_slot.is_none() {
                let mut rx = self.app_discovery.subscribe();
                let storage = self.storage.clone();
                let resolver = Arc::clone(&self.fast_tool_resolver);
                let worker = Arc::clone(&self.ingestion_worker);
                let join = rt_handle.spawn(async move {
                    loop {
                        match rx.recv().await {
                            Ok(event) => {
                                if let Err(err) = resolver.hot_reload(&storage) {
                                    tracing::warn!(
                                        reason = %event.reason,
                                        error = %err,
                                        "FastToolResolver hot_reload failed on app watcher event"
                                    );
                                }
                                let mut apps: BTreeSet<String> = BTreeSet::new();
                                for app in event.added_apps.iter().chain(event.updated_apps.iter()) {
                                    let trimmed = app.trim();
                                    if !trimmed.is_empty() {
                                        apps.insert(trimmed.to_string());
                                    }
                                }
                                for app_name in apps {
                                    match worker.drain_pending_for_app(&app_name).await {
                                        Ok(report) if report.attempted > 0 => {
                                            tracing::info!(
                                                app = %app_name,
                                                attempted = report.attempted,
                                                indexed = report.indexed,
                                                "auto-indexed pending_cli documents after watcher event"
                                            );
                                        }
                                        Ok(_) => {}
                                        Err(err) => {
                                            tracing::warn!(
                                                app = %app_name,
                                                error = %err,
                                                "pending_cli drain failed after watcher event"
                                            );
                                        }
                                    }
                                }
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                tracing::warn!(
                                    skipped,
                                    "runtime app_discovery_bridge lagged; triggering full hot_reload"
                                );
                                let _ = resolver.hot_reload(&storage);
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                });
                *bridge_slot = Some(join);
            }
        }
        Ok(())
    }

    pub async fn scan_installed_apps(&self) -> Result<DiscoveryScanReport> {
        let report = self.app_discovery.fast_scan().await?;
        if let Err(err) = self.fast_tool_resolver.hot_reload(&self.storage) {
            tracing::warn!(error = %err, "FastToolResolver hot_reload failed after scan_installed_apps");
        }
        // Drain pending_cli documents for any newly added/updated apps (or any queued app now active).
        let mut apps_to_drain: BTreeSet<String> = report
            .added_apps
            .iter()
            .chain(report.updated_apps.iter())
            .cloned()
            .collect();
        if let Ok(pending) = self.knowledge_store.list_pending_queue(None) {
            for item in pending {
                if !item.required_app.trim().is_empty() {
                    apps_to_drain.insert(item.required_app);
                }
            }
        }
        for app_name in apps_to_drain {
            if let Err(err) = self.ingestion_worker.drain_pending_for_app(&app_name).await {
                tracing::warn!(
                    app = %app_name,
                    error = %err,
                    "failed to drain pending_cli queue after scan_installed_apps"
                );
            }
        }
        Ok(report)
    }

    fn start_idle_reaper_for(&self, mcp: &Arc<McpConnectionPool>, idle_secs: u64) {
        if idle_secs == 0 {
            if let Ok(mut slot) = self.idle_reaper.lock() {
                *slot = None;
            }
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let _guard = handle.enter();
            let check_interval = Duration::from_secs((idle_secs / 4).clamp(5, 60));
            let max_idle = Duration::from_secs(idle_secs);
            let reaper = McpConnectionPool::start_idle_reaper(mcp, check_interval, max_idle);
            if let Ok(mut slot) = self.idle_reaper.lock() {
                *slot = Some(reaper);
            }
        }
    }

    fn ensure_idle_reaper_started(&self) {
        let needs_start = self
            .idle_reaper
            .lock()
            .map(|g| g.is_none())
            .unwrap_or(false);
        if needs_start {
            let idle_secs = self.config_snapshot().harness.mcp_idle_shutdown_secs;
            if idle_secs > 0 {
                self.start_idle_reaper_for(&self.mcp_arc(), idle_secs);
            }
        }
    }

    pub async fn sync_tools(
        &self,
        servers_filter: Option<&[String]>,
    ) -> Result<SyncToolsReport> {
        self.sync_tools_with_options(servers_filter, None, None, None)
            .await
    }

    pub async fn sync_tools_with_options(
        &self,
        servers_filter: Option<&[String]>,
        apps_config_path: Option<&Path>,
        overrides_path: Option<&Path>,
        output_index_path: Option<&Path>,
    ) -> Result<SyncToolsReport> {
        let apps_cfg = match apps_config_path {
            Some(path) => Some(AppsSyncConfig::load_from_path(path)?),
            None => None,
        };

        let effective_overrides_path = resolve_tool_overrides_path(
            overrides_path,
            apps_cfg.as_ref().and_then(|c| c.overrides.as_deref()),
            &self.paths.tool_overrides_path(),
        );
        let loaded_overrides = match effective_overrides_path {
            Some(ref ov_path) => Some(
                ToolOverrides::load_from_path(ov_path).map_err(|e| {
                    anyhow::anyhow!(
                        "failed to load tool overrides from {}: {e}",
                        ov_path.display()
                    )
                })?,
            ),
            None => None,
        };
        let bundled_overrides = mcp_router::bundled_craft_overrides()
            .map_err(|e| anyhow::anyhow!("failed to load bundled Craft tool overrides: {e}"))?;
        let effective_overrides = match loaded_overrides.as_ref() {
            Some(user) => ToolOverrides::merge_layers(&bundled_overrides, user),
            None => bundled_overrides,
        };

        let cfg = self.config_snapshot();
        let per_server_timeout =
            Duration::from_secs(cfg.harness.mcp_call_timeout_secs.clamp(5, 60));
        let needs_partial_merge = servers_filter.is_some() && apps_cfg.is_none();

        let mut indexer = ToolIndexer::new(Arc::clone(&self.embedder), per_server_timeout);
        if !needs_partial_merge {
            indexer = indexer.with_overrides(effective_overrides.clone());
        }

        let probe_timeout =
            per_server_timeout.min(Duration::from_secs(MCP_WARMUP_PER_SERVER_TIMEOUT_SECS));

        let (sync_res, temp_pool_commands, effective_server_configs) = if let Some(ref apps) = apps_cfg {
            let enabled_servers = apps.enabled_servers();
            let target_servers: Vec<String> = match servers_filter {
                Some(list) => normalize_server_filter(list),
                None => enabled_servers.keys().cloned().collect(),
            };
            let temp_pool = McpConnectionPool::with_secret_resolver(
                enabled_servers.clone(),
                Duration::from_secs(cfg.harness.mcp_call_timeout_secs),
                cfg.harness.max_active_tools,
                self.secret_resolver.clone(),
            );
            let sync_res_result = indexer
                .sync_from_supervisor(&temp_pool, &target_servers)
                .await;
            let sync_res = sync_res_result.map_err(|e| anyhow::anyhow!("tool sync failed: {e}"))?;
            let probe_targets =
                servers_needing_live_command_probe(&sync_res.registry, &sync_res.server_counts)?;
            let probe_results: Vec<(String, Option<BTreeMap<String, String>>)> =
                futures::stream::iter(probe_targets)
                    .map(|srv| {
                        let pool_ref = &temp_pool;
                        async move {
                            match pool_ref.warm_server_capabilities(&srv, probe_timeout).await {
                                Ok(caps) if !caps.commands.is_empty() => (srv, Some(caps.commands)),
                                Ok(_) => (srv, None),
                                Err(err) => {
                                    tracing::debug!(
                                        server = %srv,
                                        error = %err,
                                        "sync_tools: live command probe skipped/failed"
                                    );
                                    (srv, None)
                                }
                            }
                        }
                    })
                    .buffer_unordered(6)
                    .collect()
                    .await;
            let mut probed_commands = BTreeMap::new();
            for (srv, cmds_opt) in probe_results {
                if let Some(cmds) = cmds_opt {
                    probed_commands.insert(srv, cmds);
                }
            }
            temp_pool.shutdown_all().await;
            (sync_res, probed_commands, enabled_servers)
        } else {
            self.ensure_idle_reaper_started();
            let mcp = self.mcp_arc();
            let target_servers: Vec<String> = match servers_filter {
                Some(list) => normalize_server_filter(list),
                None => cfg
                    .mcp
                    .servers
                    .iter()
                    .filter(|(_, s)| s.enabled)
                    .map(|(id, _)| id.clone())
                    .collect(),
            };
            let sync_res = indexer
                .sync_from_supervisor(&mcp, &target_servers)
                .await
                .map_err(|e| anyhow::anyhow!("tool sync failed: {e}"))?;
            (sync_res, BTreeMap::new(), cfg.mcp.servers.clone())
        };

        let (final_registry, overrides_applied) = if needs_partial_merge {
            let mut merged_tools: Vec<(String, McpToolInfo)> = Vec::new();
            if let Ok(existing) = self.tool_registry.read() {
                for (entry, payload) in existing.entries.iter().zip(existing.payloads.iter()) {
                    if sync_res.server_counts.contains_key(&entry.server_id) {
                        continue;
                    }
                    if let Ok(input_schema) = serde_json::from_str::<Value>(&payload.input_schema_json)
                    {
                        let ov = effective_overrides.get(&entry.full_name, &entry.raw_name);
                        let description =
                            strip_existing_append_description(&entry.description, ov);
                        merged_tools.push((
                            entry.server_id.clone(),
                            McpToolInfo {
                                name: entry.raw_name.clone(),
                                description,
                                input_schema,
                                annotations: payload
                                    .annotations
                                    .as_ref()
                                    .map(agent_mcp::McpToolAnnotations::from),
                            },
                        ));
                    }
                }
            }
            for (entry, payload) in sync_res
                .registry
                .entries
                .iter()
                .zip(sync_res.registry.payloads.iter())
            {
                if let Ok(input_schema) = serde_json::from_str::<Value>(&payload.input_schema_json) {
                    merged_tools.push((
                        entry.server_id.clone(),
                        McpToolInfo {
                            name: entry.raw_name.clone(),
                            description: entry.description.clone(),
                            input_schema,
                            annotations: payload
                                .annotations
                                .as_ref()
                                .map(agent_mcp::McpToolAnnotations::from),
                        },
                    ));
                }
            }
            let reg = ToolRegistry::build_from_tools_with_overrides(
                merged_tools,
                self.embedder.as_ref(),
                Some(&effective_overrides),
            )
            .map_err(|e| anyhow::anyhow!("failed to rebuild merged tool registry: {e}"))?;
            let count = loaded_overrides
                .as_ref()
                .map_or(0, |ov| ov.count_matching(&reg));
            (reg, count)
        } else {
            let count = loaded_overrides
                .as_ref()
                .map_or(0, |ov| ov.count_matching(&sync_res.registry));
            (sync_res.registry, count)
        };

        let target_index_path = output_index_path
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.paths.tools_index_path.clone());
        if let Some(parent) = target_index_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).with_context(|| {
                format!(
                    "failed to create parent directory for {}",
                    target_index_path.display()
                )
            })?;
        }

        final_registry
            .save_bincode(&target_index_path)
            .map_err(|e| anyhow::anyhow!("failed to save {}: {e}", target_index_path.display()))?;

        let synced_server_ids: Vec<String> = final_registry
            .entries
            .iter()
            .map(|e| e.server_id.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let bundled_subtools = mcp_router::bundled_craft_subtools_for_servers(&synced_server_ids)
            .map_err(|e| anyhow::anyhow!("failed to build Craft subtool index: {e}"))?;
        let bundled_counts = bundled_subtools.server_counts();

        let mut preserved_partial_servers: Vec<String> = Vec::new();
        let mut live_seeds: Vec<SubtoolSeed> = Vec::new();
        let mcp_for_probe = if apps_cfg.is_none() {
            Some(self.mcp_arc())
        } else {
            None
        };

        let mut probe_candidates: Vec<String> = Vec::new();
        for server_id in &synced_server_ids {
            if bundled_counts.contains_key(server_id) {
                continue;
            }
            if needs_partial_merge && !sync_res.server_counts.contains_key(server_id) {
                preserved_partial_servers.push(server_id.clone());
                continue;
            }
            probe_candidates.push(server_id.clone());
        }
        let probed_entries: Vec<(String, BTreeMap<String, String>)> =
            futures::stream::iter(probe_candidates)
            .map(|server_id| {
                let pre_cmds = temp_pool_commands.get(&server_id).cloned();
                let srv_cfg = effective_server_configs.get(&server_id);
                let reg_ref = &final_registry;
                let counts_ref = &sync_res.server_counts;
                let mcp_ref = mcp_for_probe.as_ref();
                async move {
                    let commands = if let Some(cmds) = pre_cmds {
                        cmds
                    } else {
                        self.resolve_or_probe_server_commands(
                            &server_id,
                            srv_cfg,
                            reg_ref,
                            counts_ref,
                            mcp_ref,
                            probe_timeout,
                        )
                        .await
                    };
                    (server_id, commands)
                }
            })
            .buffer_unordered(6)
            .collect()
            .await;
        for (server_id, commands) in probed_entries {
            if !commands.is_empty() {
                live_seeds.extend(subtool_seeds_from_commands(
                    &server_id,
                    &commands,
                    &final_registry,
                ));
            }
        }

        let mut final_subtool_index = bundled_subtools;
        if !preserved_partial_servers.is_empty()
            && let Ok(existing_sub) = self.subtool_index.read()
        {
            let kept = existing_sub.snapshot_for_servers(&preserved_partial_servers);
            final_subtool_index = merge_subtool_indices(final_subtool_index, kept);
        }
        if !live_seeds.is_empty() {
            let live_index = SubtoolIndex::build_from_seeds(live_seeds);
            final_subtool_index = merge_subtool_indices(final_subtool_index, live_index);
        }

        let target_subtools_path = match output_index_path {
            Some(custom) => custom.with_file_name("subtools_index.bin"),
            None => self.paths.subtools_index_path(),
        };
        let target_subtools_dir = match output_index_path {
            Some(custom) => custom.with_file_name("subtools"),
            None => self.paths.subtools_dir(),
        };
        final_subtool_index
            .save_bincode(&target_subtools_path)
            .map_err(|e| {
                anyhow::anyhow!("failed to save {}: {e}", target_subtools_path.display())
            })?;
        final_subtool_index
            .save_sharded(&target_subtools_dir)
            .map_err(|e| {
                anyhow::anyhow!(
                    "failed to save sharded subtools {}: {e}",
                    target_subtools_dir.display()
                )
            })?;
        let subtool_count = final_subtool_index.len();

        // Phase 2: Introspect synced Craft apps (CLI + MCP), persist to SQLite
        // (`installed_apps`, `command_index`, `mcp_tools`), and selectively invalidate
        // changed domains in `routing_cache.bin`.
        let mut tools_by_server: BTreeMap<String, Vec<McpToolInfo>> = BTreeMap::new();
        for (entry, payload) in final_registry
            .entries
            .iter()
            .zip(final_registry.payloads.iter())
        {
            if !sync_res.server_counts.contains_key(&entry.server_id) {
                continue;
            }
            if let Ok(input_schema) = serde_json::from_str::<Value>(&payload.input_schema_json) {
                tools_by_server
                    .entry(entry.server_id.clone())
                    .or_default()
                    .push(McpToolInfo {
                        name: entry.raw_name.clone(),
                        description: entry.description.clone(),
                        input_schema,
                        annotations: payload
                            .annotations
                            .as_ref()
                            .map(agent_mcp::McpToolAnnotations::from),
                    });
            }
        }

        let introspection = IntrospectionEngine::new(self.paths.clone(), self.storage.clone());
        let mut changed_apps_for_cache: Vec<(String, String)> = Vec::new();
        for (server_id, srv_tools) in &tools_by_server {
            let cli_candidate = effective_server_configs
                .get(server_id)
                .filter(|c| c.transport == McpTransportKind::Stdio && !c.command.trim().is_empty())
                .map(|c| PathBuf::from(c.command.trim()))
                .filter(|p| {
                    p.is_file()
                        && fs::metadata(p)
                            .map(|m| m.len() >= MIN_REAL_WARMUP_BINARY_BYTES)
                            .unwrap_or(false)
                });
            let mcp_endpoint = effective_server_configs.get(server_id).map(|c| {
                c.url
                    .clone()
                    .unwrap_or_else(|| format!("stdio://{}", c.command))
            });
            match introspection
                .introspect_app(
                    server_id,
                    cli_candidate.as_deref(),
                    mcp_endpoint.as_deref(),
                    srv_tools,
                )
                .await
            {
                Ok(rep) => {
                    changed_apps_for_cache.push((rep.app_name, rep.domain_scope));
                }
                Err(err) => {
                    tracing::debug!(
                        server = %server_id,
                        error = %err,
                        "sync_tools: SQLite introspection skipped/failed"
                    );
                }
            }
        }

        // Persist L2-normalized tool embeddings into SQLite `tool_embeddings` for synced apps.
        let now_utc = Utc::now();
        let synced_app_domains: HashMap<String, String> = changed_apps_for_cache
            .iter()
            .cloned()
            .collect();
        for entry in &final_registry.entries {
            if entry.embedding.is_empty() {
                continue;
            }
            let Some(domain_scope) = synced_app_domains.get(&entry.server_id) else {
                continue;
            };
            let text_hash = blake3::hash(entry.search_text.as_bytes()).to_hex().to_string();
            let row = agent_storage::ToolEmbedding {
                tool_key: entry.full_name.clone(),
                source_kind: agent_storage::ToolEmbeddingSourceKind::McpTool,
                app_name: entry.server_id.clone(),
                domain_scope: domain_scope.clone(),
                embedder_id: final_registry.embedder_id.clone(),
                dim: i64::try_from(entry.embedding.len()).unwrap_or(0),
                vec: entry.embedding.clone(),
                text_hash,
                updated_at: now_utc,
            };
            if let Err(err) = self.storage.upsert_tool_embedding(&row) {
                tracing::debug!(
                    tool = %entry.full_name,
                    error = %err,
                    "sync_tools: upsert_tool_embedding skipped"
                );
            }
        }

        let total_tools = final_registry.len();
        let embedder_id = final_registry.embedder_id.clone();
        let embedding_dim = final_registry.embedder_dim;

        if target_index_path == self.paths.tools_index_path {
            let new_reg_arc = Arc::new(final_registry.clone());
            let new_retriever = if new_reg_arc.is_empty() {
                None
            } else {
                Some(Arc::new(mcp_router::HybridRetriever::new(
                    Arc::clone(&new_reg_arc),
                    Arc::clone(&self.embedder),
                )))
            };
            if let Ok(mut guard) = self.tool_registry.write() {
                *guard = final_registry;
            }
            if let Ok(mut guard) = self.tool_registry_arc.write() {
                *guard = new_reg_arc;
            }
            if let Ok(mut guard) = self.cached_retriever.write() {
                *guard = new_retriever;
            }
            if !changed_apps_for_cache.is_empty() {
                let _ = invalidate_routing_cache_for_apps(
                    &self.paths.routing_cache_path(),
                    &changed_apps_for_cache,
                );
            } else if !needs_partial_merge {
                let routing_cache_path = self.paths.routing_cache_path();
                if routing_cache_path.is_file() {
                    let _ = fs::remove_file(&routing_cache_path);
                }
            }
        }
        if target_subtools_path == self.paths.subtools_index_path() {
            let new_sub_arc = Arc::new(final_subtool_index.clone());
            if let Ok(mut guard) = self.subtool_index.write() {
                *guard = final_subtool_index;
            }
            if let Ok(mut guard) = self.subtool_index_arc.write() {
                *guard = new_sub_arc;
            }
        }

        let index_size_bytes = fs::metadata(&target_index_path)
            .map(|m| m.len())
            .unwrap_or(0);

        Ok(SyncToolsReport {
            servers_synced: sync_res.server_counts.keys().cloned().collect(),
            server_counts: sync_res.server_counts,
            failed_servers: sync_res.failed_servers,
            total_tools,
            embedder_id,
            embedding_dim,
            index_path: target_index_path,
            index_size_bytes,
            overrides_applied,
            subtool_count,
            subtools_index_path: Some(target_subtools_path),
        })
    }

    fn warmable_stdio_servers(cfg: &AppConfig, filter_server: Option<&str>) -> Vec<String> {
        cfg.mcp
            .servers
            .iter()
            .filter(|(name, srv)| {
                if let Some(target) = filter_server
                    && *name != target
                {
                    return false;
                }
                if !srv.enabled || srv.is_business || srv.transport != McpTransportKind::Stdio {
                    return false;
                }
                let bin = Path::new(srv.command.trim());
                bin.is_file()
                    && fs::metadata(bin)
                        .map(|m| m.len() >= MIN_REAL_WARMUP_BINARY_BYTES)
                        .unwrap_or(false)
            })
            .map(|(name, _)| name.clone())
            .collect()
    }

    fn cancel_background_warmup(&self) {
        if let Ok(mut guard) = self.startup_warmup_abort.lock()
            && let Some(handle) = guard.take()
        {
            handle.abort();
        }
        if let Ok(mut guard) = self.startup_warmup_cancel.lock()
            && let Some((flag, notify)) = guard.take()
        {
            flag.store(true, Ordering::Release);
            notify.notify_waiters();
        }
    }

    fn spawn_background_warmup_for(&self, servers: Vec<String>) {
        if servers.is_empty()
            || cfg!(test)
            || std::env::var_os("EAA_DISABLE_MCP_WARMUP").is_some()
        {
            return;
        }
        self.cancel_background_warmup();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_notify = Arc::new(tokio::sync::Notify::new());
        if let Ok(mut guard) = self.startup_warmup_cancel.lock() {
            *guard = Some((Arc::clone(&cancel), Arc::clone(&cancel_notify)));
        }
        let mcp = self.mcp_arc();
        let timeout = Duration::from_secs(MCP_WARMUP_PER_SERVER_TIMEOUT_SECS);
        let cancel_task = Arc::clone(&cancel);
        let task = async move {
            if cancel_task.load(Ordering::Acquire) {
                return;
            }
            let results = mcp.warm_servers_capabilities(&servers, timeout).await;
            if cancel_task.load(Ordering::Acquire) {
                return;
            }
            for (srv, res) in results {
                match res {
                    Ok(tool_count) => {
                        tracing::debug!(server = %srv, tool_count, "background MCP capability warmup complete");
                    }
                    Err(err) => {
                        tracing::debug!(server = %srv, error = %err, "background MCP capability warmup skipped/failed");
                    }
                }
            }
        };

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let join_handle = handle.spawn(task);
            if let Ok(mut guard) = self.startup_warmup_abort.lock() {
                *guard = Some(join_handle.abort_handle());
            }
        } else {
            let _ = std::thread::Builder::new()
                .name("mcp-cap-warmup".to_string())
                .spawn(move || {
                    if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    {
                        rt.block_on(async move {
                            tokio::select! {
                                _ = async {
                                    while !cancel.load(Ordering::Acquire) {
                                        cancel_notify.notified().await;
                                    }
                                } => {}
                                _ = task => {}
                            }
                        });
                    }
                });
        }
    }

    fn spawn_startup_capability_warmup(&self) {
        let cfg = self.config_snapshot();
        if cfg.llm.provider.eq_ignore_ascii_case("scripted") {
            return;
        }
        let servers = Self::warmable_stdio_servers(&cfg, None);
        self.spawn_background_warmup_for(servers);
    }

    pub async fn warm_mcp_capability_cache(
        &self,
    ) -> Vec<(String, std::result::Result<usize, String>)> {
        let cfg = self.config_snapshot();
        let servers: Vec<String> = cfg
            .mcp
            .servers
            .iter()
            .filter(|(_, srv)| srv.enabled && !srv.is_business)
            .map(|(name, _)| name.clone())
            .collect();
        if servers.is_empty() {
            return Vec::new();
        }
        let results = self
            .mcp_arc()
            .warm_servers_capabilities(
                &servers,
                Duration::from_secs(MCP_WARMUP_PER_SERVER_TIMEOUT_SECS),
            )
            .await;
        for (srv, res) in &results {
            match res {
                Ok(count) => {
                    tracing::debug!(server = %srv, tool_count = *count, "MCP capability warmup succeeded");
                }
                Err(err) => {
                    tracing::warn!(server = %srv, error = %err, "MCP capability warmup failed");
                }
            }
        }
        results
    }

    pub fn paths(&self) -> &DataPaths {
        &self.paths
    }

    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    pub fn flow_store(&self) -> FlowStore {
        FlowStore::new(self.paths.flows_dir.clone())
    }

    pub fn skill_store(&self) -> SkillStore {
        SkillStore::new(self.paths.skills_dir.clone())
    }

    pub fn mcp_arc(&self) -> Arc<McpSupervisor> {
        Arc::clone(&self.mcp.read().expect("mcp lock poisoned"))
    }

    pub fn config_snapshot(&self) -> AppConfig {
        self.config.read().expect("config lock poisoned").clone()
    }

    pub fn effective_workspaces_dir(&self) -> PathBuf {
        let cfg = self.config_snapshot();
        effective_workspaces_dir(&self.paths, &cfg)
    }

    pub fn update_config<F>(&self, f: F) -> Result<AppConfig>
    where
        F: FnOnce(&mut AppConfig),
    {
        let (new_cfg, llm_changed, mcp_servers_changed) = {
            let mut guard = self
                .config
                .write()
                .map_err(|_| anyhow::anyhow!("config lock poisoned"))?;
            let prev_llm = (
                guard.llm.provider.clone(),
                guard.llm.base_url.clone(),
                guard.llm.model.clone(),
                guard.llm.timeout_secs,
                guard.llm.models.clone(),
                guard.harness.vision_model.clone(),
                guard.gateway.clone(),
            );
            let prev_mcp_json = serde_json::to_string(&guard.mcp.servers).ok();
            f(&mut guard);
            let ws_dir = effective_workspaces_dir(&self.paths, &guard);
            let allowed_dirs = guard.policy.allowed_read_dirs.clone();
            repair_mcp_servers_with_policy(
                &self.paths.apps_dir,
                &ws_dir,
                &allowed_dirs,
                &mut guard.mcp.servers,
            );
            if let Some(zalo_cfg) = guard.mcp.servers.get_mut("zalo") {
                crate::paths::configure_zalo_mcp_server(&self.paths.apps_dir, None, zalo_cfg);
            }
            let next_llm = (
                guard.llm.provider.clone(),
                guard.llm.base_url.clone(),
                guard.llm.model.clone(),
                guard.llm.timeout_secs,
                guard.llm.models.clone(),
                guard.harness.vision_model.clone(),
                guard.gateway.clone(),
            );
            let next_mcp_json = serde_json::to_string(&guard.mcp.servers).ok();
            (
                guard.clone(),
                prev_llm != next_llm,
                prev_mcp_json != next_mcp_json,
            )
        };
        if mcp_servers_changed {
            self.cancel_background_warmup();
        }
        if llm_changed {
            self.providers
                .lock()
                .map_err(|_| anyhow::anyhow!("providers lock poisoned"))?
                .clear();
        }
        save_config(&self.paths, &new_cfg)?;
        let new_mcp = Arc::new(
            McpSupervisor::with_secret_resolver(
                new_cfg.mcp.servers.clone(),
                Duration::from_secs(new_cfg.harness.mcp_call_timeout_secs),
                new_cfg.harness.max_active_tools,
                self.secret_resolver.clone(),
            )
            .with_capability_cache(Arc::clone(&self.capability_cache)),
        );
        {
            let mut mcp_guard = self
                .mcp
                .write()
                .map_err(|_| anyhow::anyhow!("mcp lock poisoned"))?;
            *mcp_guard = Arc::clone(&new_mcp);
        }
        if mcp_servers_changed {
            self.refresh_routing_indexes_for_config(&new_cfg);
        }
        self.start_idle_reaper_for(&new_mcp, new_cfg.harness.mcp_idle_shutdown_secs);
        Ok(new_cfg)
    }

    fn invalidate_routing_cache(&self) {
        let cache_path = self.paths.routing_cache_path();
        if cache_path.is_file()
            && let Err(err) = fs::remove_file(&cache_path)
        {
            tracing::warn!(
                path = %cache_path.display(),
                error = %err,
                "failed to remove stale routing_cache.bin"
            );
        }
    }

    fn refresh_routing_indexes_for_config(&self, cfg: &AppConfig) {
        self.invalidate_routing_cache();

        let overrides_path = self.paths.tool_overrides_path();
        if let Ok(mut reg_guard) = self.tool_registry.write() {
            let reconciled = reconcile_tool_registry(
                reg_guard.clone(),
                &self.paths.tools_index_path,
                &overrides_path,
                &cfg.mcp.servers,
                self.embedder.as_ref(),
            );
            match reconciled {
                Ok((updated, _changed)) => {
                    let new_arc = Arc::new(updated.clone());
                    let new_ret = if new_arc.is_empty() {
                        None
                    } else {
                        Some(Arc::new(mcp_router::HybridRetriever::new(
                            Arc::clone(&new_arc),
                            Arc::clone(&self.embedder),
                        )))
                    };
                    *reg_guard = updated;
                    if let Ok(mut g) = self.tool_registry_arc.write() {
                        *g = new_arc;
                    }
                    if let Ok(mut g) = self.cached_retriever.write() {
                        *g = new_ret;
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "failed to reconcile tool_registry after MCP config update"
                    );
                }
            }
        }

        if let Ok(mut sub_guard) = self.subtool_index.write() {
            match reconcile_subtool_index(
                sub_guard.clone(),
                &self.paths.subtools_index_path(),
                &self.paths.subtools_dir(),
                &cfg.mcp.servers,
            ) {
                Ok((updated, _changed)) => {
                    let new_arc = Arc::new(updated.clone());
                    *sub_guard = updated;
                    if let Ok(mut g) = self.subtool_index_arc.write() {
                        *g = new_arc;
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "failed to reconcile subtool_index after MCP config update"
                    );
                }
            }
        }
    }

    fn load_rules_with_fallback(&self) -> Vec<AgentRule> {
        let rules_path = self.paths.root.join("agent_rules.json");
        let meta_key = fs::metadata(&rules_path)
            .ok()
            .map(|m| (m.modified().ok(), m.len()));
        if let Some((mtime, len)) = meta_key
            && let Ok(guard) = self.rules_cache.read()
            && let Some((cached_mtime, cached_len, ref cached_rules)) = *guard
            && cached_mtime == mtime
            && cached_len == len
        {
            return cached_rules.clone();
        }

        let loaded = match load_agent_rules(&self.paths.root) {
            Ok(rules) => rules,
            Err(err) => {
                tracing::warn!(error = %err, "failed to load agent_rules.json; falling back to defaults");
                default_agent_rules()
            }
        };
        let post_meta = fs::metadata(&rules_path)
            .ok()
            .map(|m| (m.modified().ok(), m.len()));
        if let Some((mtime, len)) = post_meta
            && let Ok(mut guard) = self.rules_cache.write()
        {
            *guard = Some((mtime, len, loaded.clone()));
        }
        loaded
    }

    fn invalidate_rules_cache(&self) {
        if let Ok(mut guard) = self.rules_cache.write() {
            *guard = None;
        }
    }

    fn create_job_harness(&self, cfg: &AppConfig, provider: Arc<dyn LlmProvider>) -> Harness {
        Harness::new(
            self.storage.clone(),
            (*self.knowledge_store).clone(),
            self.mcp_arc(),
            provider,
            self.paths.clone(),
            cfg,
        )
        .with_hybrid_search(Arc::clone(&self.hybrid_search))
    }

    fn harness_for(&self, cfg: &AppConfig, provider: Arc<dyn LlmProvider>) -> Result<Harness> {
        let kb = (*self.knowledge_store).clone();
        let rules = self.load_rules_with_fallback();
        let web_transport = self.web_transport();
        let pool = build_model_pool_with_options(
            cfg,
            Arc::clone(&provider),
            web_transport.clone(),
            Some(Arc::clone(&self.fallback_callback)),
        );
        let stream_tx = self.stream_delta_tx.clone();
        let stream_cb: agent_harness::HarnessStreamCallback =
            Arc::new(move |job_id, message_index, delta| {
                if stream_tx.receiver_count() > 0 && !delta.is_empty() {
                    let _ = stream_tx.send(RuntimeStreamDelta {
                        job_id: job_id.to_string(),
                        message_index,
                        role: "assistant".to_string(),
                        delta: delta.to_string(),
                    });
                }
            });
        Ok(Harness::new(
            self.storage.clone(),
            kb,
            self.mcp_arc(),
            provider,
            self.paths.clone(),
            cfg,
        )
        .with_vision_llm(build_vision_provider_with_options(
            cfg,
            web_transport,
            Some(Arc::clone(&self.fallback_callback)),
        ))
        .with_model_pool(pool)
        .with_user_rules(rules)
        .with_tool_registry(Arc::clone(&self.tool_registry))
        .with_subtool_index(Arc::clone(&self.subtool_index))
        .with_shared_tool_registry(Arc::clone(&self.tool_registry_arc))
        .with_shared_subtool_index(Arc::clone(&self.subtool_index_arc))
        .with_shared_retriever(Arc::clone(&self.cached_retriever))
        .with_embedder(Arc::clone(&self.embedder))
        .with_stream_callback(stream_cb)
        .with_hybrid_search(Arc::clone(&self.hybrid_search))
        .with_research_executor(Arc::clone(&self.research_service) as Arc<dyn agent_harness::ResearchToolExecutor>))
    }

    pub async fn check_vision_status(&self) -> VisionStatusDto {
        let cfg = self.config_snapshot();
        check_vision_status(&cfg).await
    }

    pub async fn probe_local_readiness(&self) -> crate::local_readiness::LocalReadinessReport {
        let cfg = self.config_snapshot();
        let options = crate::local_readiness::LocalReadinessProbeOptions::from_config(&cfg);
        crate::local_readiness::probe_local_readiness_with_options(options).await
    }

    pub async fn probe_local_readiness_with_options(
        &self,
        options: crate::local_readiness::LocalReadinessProbeOptions,
    ) -> crate::local_readiness::LocalReadinessReport {
        crate::local_readiness::probe_local_readiness_with_options(options).await
    }

    fn prepare_staged_input(
        &self,
        cfg: &AppConfig,
        explicit_input: Option<&Path>,
        prompt: &str,
        workspace: &Path,
    ) -> Result<(Option<PathBuf>, bool)> {
        let ws_root = self.effective_workspaces_dir();
        if let Some(inp) = explicit_input {
            if let Some(staged) =
                stage_input_file_if_external(inp, workspace, &ws_root, cfg, true)?
            {
                return Ok((Some(staged), true));
            }
            return Ok((Some(normalize_absolute_path(inp)?), false));
        }
        if let Some(found) = extract_external_file_path_from_prompt(prompt) {
            if let Some(staged) =
                stage_input_file_if_external(&found, workspace, &ws_root, cfg, false)?
            {
                return Ok((Some(staged), true));
            }
            return Ok((Some(normalize_absolute_path(&found)?), false));
        }
        Ok((None, false))
    }

    fn harness_for_with_skills(
        &self,
        cfg: &AppConfig,
        provider: Arc<dyn LlmProvider>,
        skills: Vec<SkillDocument>,
    ) -> Result<Harness> {
        Ok(self.harness_for(cfg, provider)?.with_active_skills(skills))
    }

    fn remove_provider(&self, job_id: &str) {
        self.providers
            .lock()
            .expect("providers lock poisoned")
            .remove(job_id);
    }

    fn evict_provider_if_terminal(&self, job: &Job) {
        if matches!(
            job.status,
            JobStatus::Completed | JobStatus::Failed | JobStatus::Cancelled | JobStatus::RolledBack
        ) {
            self.remove_provider(&job.id);
        }
    }

    fn is_synthetic_verification_message(content: &str) -> bool {
        let trimmed = content.trim_start();
        trimmed.starts_with("Verification failed")
            || trimmed.starts_with("Your previous response was empty")
            || trimmed.starts_with("Thinking budget exhausted before producing output")
    }

    fn extract_real_user_prompts(job: &Job) -> Vec<String> {
        let messages: Vec<Message> = serde_json::from_str(&job.messages_json).unwrap_or_default();
        messages
            .into_iter()
            .filter(|m| {
                m.role == MessageRole::User && !Self::is_synthetic_verification_message(&m.content)
            })
            .map(|m| m.content)
            .collect()
    }

    fn extract_explicit_slash_slugs(prompt: &str) -> BTreeSet<String> {
        let mut slugs = BTreeSet::new();
        let bytes = prompt.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'/' {
                let preceded_by_boundary = i == 0
                    || bytes[i - 1].is_ascii_whitespace()
                    || matches!(bytes[i - 1], b'(' | b'[' | b'"' | b'\'' | b',' | b';');
                if preceded_by_boundary && i + 1 < bytes.len() {
                    let rest = &prompt[i + 1..];
                    let token_len = rest
                        .char_indices()
                        .take_while(|(_, c)| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                        .map(|(idx, c)| idx + c.len_utf8())
                        .last()
                        .unwrap_or(0);
                    let followed_by_slash = rest.as_bytes().get(token_len) == Some(&b'/');
                    if token_len > 0 && !followed_by_slash {
                        let slug = SkillStore::slugify(&rest[..token_len]);
                        if !slug.is_empty() {
                            slugs.insert(slug);
                        }
                    }
                }
            }
            i += 1;
        }
        slugs
    }

    fn is_skill_explicitly_invoked(
        skill: &SkillDocument,
        slash_slugs: &BTreeSet<String>,
    ) -> bool {
        if slash_slugs.is_empty() {
            return false;
        }
        slash_slugs.contains(&SkillStore::slugify(&skill.id))
            || slash_slugs.contains(&SkillStore::slugify(&skill.frontmatter.name))
    }

    fn is_continuation_followup(text: &str) -> bool {
        let lower = text.to_lowercase();
        const CONTINUATION_SIGNALS: &[&str] = &[
            "sửa",
            "sua",
            "chỉnh",
            "chinh",
            "chỉnh sửa",
            "cập nhật",
            "cap nhat",
            "thêm",
            "them",
            "tiếp",
            "tiếp tục",
            "tiep tuc",
            "vừa tạo",
            "vua tao",
            "lại",
            "lai",
            "đổi",
            "doi",
            "xóa",
            "xoa",
            "bỏ",
            "bo",
            "thay",
            "viết lại",
            "viet lai",
            "bổ sung",
            "bo sung",
            "định dạng",
            "dinh dang",
            "căn lề",
            "can le",
            "tóm tắt",
            "tom tat",
            "chi tiết",
            "chi tiet",
            "nguồn",
            "nguon",
            // Architectural / spatial incremental edit verbs (Pillar #5)
            "mở rộng",
            "mo rong",
            "thu hẹp",
            "thu hep",
            "di chuyển",
            "di chuyen",
            "dịch",
            "dich",
            "lùi",
            "lui",
            "kéo dài",
            "keo dai",
            "xoay",
            "tăng",
            "tang kich thuoc",
            "tang dien tich",
            "tang chieu",
            "giảm",
            "giam",
            "chia lại",
            "chia lai",
            "tách phòng",
            "tach phong",
            "gộp phòng",
            "gop phong",
            "lật",
            "lat",
            "đảo",
            "dao",
            "đổi vị trí",
            "doi vi tri",
            "bên trái",
            "ben trai",
            "bên phải",
            "ben phai",
            "continue",
            "update",
            "edit",
            "fix",
            "change",
            "replace",
            "remove",
            "delete",
            "rewrite",
            "format",
            "more",
            "move",
            "shift",
            "rotate",
            "resize",
            "expand",
            "shrink",
            "widen",
            "narrow",
            "mirror",
            "flip",
            "split room",
            "merge room",
        ];
        CONTINUATION_SIGNALS
            .iter()
            .any(|sig| contains_whole_word(&lower, sig))
    }

    fn resolve_chat_turn_plan(
        text: &str,
        input_path: Option<&Path>,
        roles: &[Role],
        configured: &BTreeMap<String, McpServerConfig>,
    ) -> (RequestPlan, Vec<String>) {
        let plan = decompose_user_request(text, input_path, configured);
        let servers = match plan.mode {
            RequestMode::DirectText => Vec::new(),
            RequestMode::WorkspaceBuiltin => vec![BUILTIN_WORKSPACE_SERVER.to_string()],
            RequestMode::SingleStep | RequestMode::MultiStep => {
                if plan.required_servers.is_empty() {
                    route_chat_servers_with_input(text, input_path, roles, configured)
                } else {
                    plan.required_servers.clone()
                }
            }
        };
        (plan, servers)
    }

    fn is_skill_domain_relevant(
        skill: &SkillDocument,
        latest_prompt: &str,
        active_servers: Option<&[String]>,
    ) -> bool {
        let slug = SkillStore::slugify(&skill.id);
        let name_slug = SkillStore::slugify(&skill.frontmatter.name);
        let folded = fold_vietnamese_ascii(latest_prompt);

        if slug == "frontend-design" || name_slug == "frontend-design" {
            const WEB_UI_SIGNALS: &[&str] = &[
                "html",
                "css",
                "react",
                "tsx",
                "jsx",
                "tailwind",
                "frontend",
                "landing page",
                "web app",
                "website",
                "giao dien web",
                "trang web",
                "dashboard ui",
            ];
            return WEB_UI_SIGNALS
                .iter()
                .any(|sig| contains_whole_word(&folded, sig));
        }

        if slug == "canvas-design" || name_slug == "canvas-design" {
            // Avoid bloating PhotoCraft turns (which already have their dedicated PhotoCraft playbook)
            // or non-visual turns with the lengthy canvas-design skill.
            let has_photo_mcp = active_servers
                .is_some_and(|srvs| srvs.iter().any(|s| s.eq_ignore_ascii_case("photo")));
            if has_photo_mcp {
                return false;
            }
            const CANVAS_SIGNALS: &[&str] = &[
                "canvas",
                "poster",
                "infographic",
                "flyer",
                "brochure",
                "artwork",
                "visual design",
            ];
            return CANVAS_SIGNALS
                .iter()
                .any(|sig| contains_whole_word(&folded, sig));
        }

        true
    }

    fn condense_auto_matched_skill(mut skill: SkillDocument) -> SkillDocument {
        // Align with `format_active_skills_prompt`'s 4,000-char single-skill ceiling so
        // critical formatting rules and mandatory QA gates (e.g. `docx` OOXML validation)
        // are never silently truncated out of auto-matched skills.
        const MAX_AUTO_SKILL_BODY_CHARS: usize = 4_000;
        if skill.body.chars().count() <= MAX_AUTO_SKILL_BODY_CHARS {
            return skill;
        }
        let cutoff = skill
            .body
            .char_indices()
            .nth(MAX_AUTO_SKILL_BODY_CHARS)
            .map(|(i, _)| i)
            .unwrap_or(skill.body.len());
        let slice = &skill.body[..cutoff];
        let trimmed = slice
            .rfind('\n')
            .filter(|&nl| nl > cutoff / 2)
            .map(|nl| &slice[..nl])
            .unwrap_or(slice)
            .trim_end();
        skill.body = format!("{trimmed}\n\n[skill body condensed for prompt budget]");
        skill
    }

    fn has_explicit_document_intent(prompt: &str) -> bool {
        let folded = fold_vietnamese_ascii(prompt);
        const DOC_SIGNALS: &[&str] = &[
            ".docx",
            "docx",
            "wordcraft",
            "file word",
            "tai lieu word",
            "bao cao word",
            "bao cao docx",
            "word document",
            "executive report",
            "bao cao dieu hanh",
            "to trinh",
            "bien ban",
        ];
        DOC_SIGNALS
            .iter()
            .any(|sig| folded.contains(sig))
    }

    fn match_skills_for_inputs(
        &self,
        user_prompts: &[String],
        fallback_title: &str,
        flow: Option<&FlowDefinition>,
        active_servers: Option<&[String]>,
    ) -> Vec<SkillDocument> {
        let latest = user_prompts
            .last()
            .map(String::as_str)
            .unwrap_or(fallback_title);
        let latest_slashes = Self::extract_explicit_slash_slugs(latest);
        let has_doc_intent = Self::has_explicit_document_intent(latest)
            || Self::has_explicit_document_intent(fallback_title);
        // Allow up to 2 auto-matched skills for flows or explicit document/report tasks
        // (e.g. `docx` technical OOXML/WordCraft skill + `executive-word-report` structure).
        let max_non_explicit_skills: usize = if flow.is_some() || has_doc_intent { 2 } else { 1 };

        // Pure DirectText turns (active_servers == Some(&[]), no flow): never inject
        // unsolicited skills — only honor explicit `/skill-name` invocations or explicit
        // document/report creation prompts (e.g. `.docx` when WordCraft MCP isn't pre-selected).
        if flow.is_none()
            && active_servers.is_some_and(|srvs| srvs.is_empty())
            && latest_slashes.is_empty()
            && !has_doc_intent
        {
            return Vec::new();
        }

        let all_skills = match self.list_skills_cached() {
            Ok(skills) => skills,
            Err(err) => {
                tracing::warn!(error = %err, "failed to list skills; proceeding without active skills");
                return Vec::new();
            }
        };

        // Pure DirectText turns with explicit `/skill-name` invocation (and no doc intent).
        if flow.is_none() && active_servers.is_some_and(|srvs| srvs.is_empty()) && !has_doc_intent {
            return all_skills
                .into_iter()
                .filter(|s| {
                    s.frontmatter.enabled && Self::is_skill_explicitly_invoked(s, &latest_slashes)
                })
                .collect();
        }

        let server_filtered: Vec<SkillDocument> = match active_servers {
            Some(srvs) => {
                let real_servers: Vec<String> = srvs
                    .iter()
                    .filter(|s| s.as_str() != BUILTIN_WORKSPACE_SERVER)
                    .cloned()
                    .collect();
                filter_skills_for_servers(all_skills.clone(), &real_servers)
            }
            None => all_skills.clone(),
        }
        .into_iter()
        .filter(|s| Self::is_skill_domain_relevant(s, latest, active_servers))
        .collect();

        let mut candidates_for_latest = server_filtered.clone();
        for skill in &all_skills {
            if skill.frontmatter.enabled
                && Self::is_skill_explicitly_invoked(skill, &latest_slashes)
                && !candidates_for_latest.iter().any(|s| s.id == skill.id)
            {
                candidates_for_latest.push(skill.clone());
            }
        }

        if let Some(f) = flow {
            let mut combined = String::new();
            combined.push_str(latest);
            combined.push('\n');
            combined.push_str(&f.name);
            combined.push('\n');
            combined.push_str(&f.description);
            for step in &f.steps {
                combined.push('\n');
                combined.push_str(&step.server);
                combined.push(' ');
                combined.push_str(&step.description);
            }
            let limit = candidates_for_latest.len().max(max_non_explicit_skills);
            let raw = match_skills_for_prompt(&combined, &candidates_for_latest, &[], limit);
            let mut out = Vec::new();
            let mut non_explicit_count = 0usize;
            for skill in raw {
                if Self::is_skill_explicitly_invoked(&skill, &latest_slashes) {
                    out.push(skill);
                } else if non_explicit_count < max_non_explicit_skills {
                    out.push(Self::condense_auto_matched_skill(skill));
                    non_explicit_count += 1;
                }
            }
            return out;
        }

        let limit = candidates_for_latest.len().max(max_non_explicit_skills);
        let raw_latest = match_skills_for_prompt(latest, &candidates_for_latest, &[], limit);
        let mut matched = Vec::new();
        let mut non_explicit_count = 0usize;
        for skill in raw_latest {
            if Self::is_skill_explicitly_invoked(&skill, &latest_slashes) {
                matched.push(skill);
            } else if non_explicit_count < max_non_explicit_skills {
                matched.push(Self::condense_auto_matched_skill(skill));
                non_explicit_count += 1;
            }
        }

        if user_prompts.len() > 1 && non_explicit_count < max_non_explicit_skills {
            let earlier = user_prompts[..user_prompts.len() - 1].join("\n");
            for skill in
                match_skills_for_prompt(&earlier, &server_filtered, &[], max_non_explicit_skills)
            {
                if matched.iter().any(|s| s.id == skill.id) {
                    continue;
                }
                if non_explicit_count >= max_non_explicit_skills {
                    break;
                }
                matched.push(Self::condense_auto_matched_skill(skill));
                non_explicit_count += 1;
            }
        }
        matched
    }

    fn match_skills_for_job(&self, job: &Job, flow: Option<&FlowDefinition>) -> Vec<SkillDocument> {
        let prompts = Self::extract_real_user_prompts(job);
        let parsed_servers: Option<Vec<String>> =
            serde_json::from_str(&job.active_servers_json).ok();
        let servers_buf: Vec<String> = match parsed_servers {
            Some(srvs) if !srvs.is_empty() => srvs,
            Some(_) => match flow {
                Some(f) if !f.servers.is_empty() => f.servers.clone(),
                _ => Vec::new(),
            },
            None => match flow {
                Some(f) => f.servers.clone(),
                None => {
                    return self.match_skills_for_inputs(&prompts, &job.title, flow, None);
                }
            },
        };
        self.match_skills_for_inputs(&prompts, &job.title, flow, Some(&servers_buf))
    }

    pub fn list_agent_rules(&self) -> Result<Vec<AgentRule>> {
        load_agent_rules(&self.paths.root)
    }

    pub fn save_agent_rules(&self, rules: &[AgentRule]) -> Result<()> {
        save_agent_rules(&self.paths.root, rules)?;
        self.invalidate_rules_cache();
        Ok(())
    }

    pub fn delete_agent_rule(&self, id: &str) -> Result<Vec<AgentRule>> {
        let res = delete_agent_rule(&self.paths.root, id)?;
        self.invalidate_rules_cache();
        Ok(res)
    }

    pub fn reset_agent_rules(&self) -> Result<Vec<AgentRule>> {
        let res = reset_agent_rules(&self.paths.root)?;
        self.invalidate_rules_cache();
        Ok(res)
    }

    // ---- Claude-Compatible Skills & Improvement Proposals ----

    pub fn invalidate_skills_cache(&self) {
        if let Ok(mut guard) = self.skills_cache.write() {
            *guard = None;
        }
    }

    fn skills_dir_signature(&self) -> Option<u64> {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let entries = fs::read_dir(&self.paths.skills_dir).ok()?;
        let mut items: Vec<(String, Option<SystemTime>, u64)> = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let meta = entry.metadata().ok();
            let mtime = meta.as_ref().and_then(|m| m.modified().ok());
            let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            items.push((name, mtime, len));
        }
        items.sort_by(|a, b| a.0.cmp(&b.0));
        let mut hasher = DefaultHasher::new();
        items.hash(&mut hasher);
        Some(hasher.finish())
    }

    fn list_skills_cached(&self) -> Result<Vec<SkillDocument>> {
        let sig = self.skills_dir_signature();
        if let Some(cur_sig) = sig
            && let Ok(guard) = self.skills_cache.read()
            && let Some((cached_sig, ref cached_skills)) = *guard
            && cached_sig == cur_sig
        {
            return Ok(cached_skills.clone());
        }
        let loaded = self.skill_store().list_skills()?;
        let post_sig = self.skills_dir_signature();
        if let Some(cur_sig) = post_sig
            && let Ok(mut guard) = self.skills_cache.write()
        {
            *guard = Some((cur_sig, loaded.clone()));
        }
        Ok(loaded)
    }

    pub fn list_skills(&self) -> Result<Vec<SkillDocument>> {
        self.list_skills_cached()
    }

    pub fn get_skill(&self, id: &str) -> Result<SkillDocument> {
        self.skill_store().get_skill(id)
    }

    pub fn save_skill(&self, input: SaveSkillInput) -> Result<SkillDocument> {
        let res = self.skill_store().save_skill(input)?;
        self.invalidate_skills_cache();
        Ok(res)
    }

    pub fn delete_skill(&self, id: &str) -> Result<()> {
        self.skill_store().delete_skill(id)?;
        self.invalidate_skills_cache();
        Ok(())
    }

    pub fn import_skill_file(&self, path: &Path) -> Result<SkillDocument> {
        let res = self.skill_store().import_from_path(path)?;
        self.invalidate_skills_cache();
        Ok(res)
    }

    pub fn reset_default_skills(&self) -> Result<Vec<SkillDocument>> {
        let res = self.skill_store().reset_defaults()?;
        self.invalidate_skills_cache();
        Ok(res)
    }

    pub fn list_skill_proposals(
        &self,
        swarm_id: Option<&str>,
    ) -> Result<Vec<SkillImprovementProposal>> {
        Ok(self.storage.list_skill_proposals(swarm_id)?)
    }

    pub fn apply_skill_proposal(&self, proposal_id: &str) -> Result<SkillDocument> {
        let proposal = self.storage.get_skill_proposal(proposal_id)?;
        let updated = self
            .skill_store()
            .apply_proposal_markdown(&proposal.skill_name, &proposal.proposed_content)?;
        self.invalidate_skills_cache();
        self.storage
            .update_skill_proposal_status(proposal_id, "applied")?;
        Ok(updated)
    }

    pub fn dismiss_skill_proposal(&self, proposal_id: &str) -> Result<()> {
        self.storage
            .update_skill_proposal_status(proposal_id, "dismissed")?;
        Ok(())
    }

    pub fn update_skill_proposal(
        &self,
        proposal_id: &str,
        proposed_content: &str,
        title: Option<&str>,
    ) -> Result<SkillImprovementProposal> {
        Ok(self
            .storage
            .update_skill_proposal_content(proposal_id, proposed_content, title)?)
    }

    // ---- Self-Tuning Routing Optimization ----

    pub fn self_tuning_engine(&self) -> SelfTuningEngine {
        SelfTuningEngine::new(
            self.paths.clone(),
            self.storage.clone(),
            Arc::clone(&self.tool_registry),
            Arc::clone(&self.embedder),
        )
    }

    pub async fn analyze_job_for_improvements(
        &self,
        job_id: &str,
        llm_override: Option<&str>,
    ) -> Result<Vec<RoutingProposal>> {
        let cfg = self.config_snapshot();
        let skip_llm = llm_override.is_some_and(|o| {
            o.eq_ignore_ascii_case("scripted")
                || o.eq_ignore_ascii_case("deterministic")
                || o.eq_ignore_ascii_case("none")
                || o.eq_ignore_ascii_case("off")
        }) || (llm_override.is_none() && cfg.llm.provider.eq_ignore_ascii_case("scripted"));
        let llm = if skip_llm {
            None
        } else {
            // Prefer lightweight `fast_model` / non-web route so post-job self-tuning never
            // stalls or hijacks a single-tab WebAccount session.
            build_fast_provider(&cfg)
        };
        self.self_tuning_engine().analyze_job(job_id, llm).await
    }

    pub fn list_improvement_proposals(
        &self,
        status_filter: Option<RoutingProposalStatus>,
    ) -> Result<Vec<RoutingProposal>> {
        Ok(self.storage.list_routing_proposals(status_filter)?)
    }

    pub fn apply_improvement_proposal(&self, proposal_id: &str) -> Result<ApplyImprovementReport> {
        self.self_tuning_engine()
            .apply_improvement_proposal(proposal_id)
    }

    pub fn reject_improvement_proposal(&self, proposal_id: &str) -> Result<RoutingProposal> {
        let prop = self.storage.get_routing_proposal(proposal_id)?;
        if prop.status != RoutingProposalStatus::Pending {
            anyhow::bail!(
                "routing proposal `{}` cannot be rejected because its status is `{}` (expected `pending`)",
                prop.proposal_id,
                prop.status.as_str()
            );
        }
        Ok(self
            .storage
            .update_routing_proposal_status(proposal_id, RoutingProposalStatus::Rejected)?)
    }

    pub fn revert_last_improvement(&self) -> Result<RevertImprovementReport> {
        self.self_tuning_engine().revert_last_improvement()
    }

    pub fn optimization_history_count(&self) -> Result<usize> {
        self.self_tuning_engine().history_count()
    }

    pub fn export_optimization_pack(
        &self,
        output_path: &Path,
        options: ExportPackOptions,
    ) -> Result<ExportOptimizationPackReport> {
        self.self_tuning_engine()
            .export_optimization_pack(output_path, options)
    }

    pub fn preview_optimization_pack(
        &self,
        pack_path: &Path,
        mode: MergeMode,
    ) -> Result<PreviewOptimizationPackReport> {
        self.self_tuning_engine()
            .preview_optimization_pack(pack_path, mode)
    }

    pub fn import_optimization_pack(
        &self,
        pack_path: &Path,
        mode: MergeMode,
    ) -> Result<ImportOptimizationPackReport> {
        self.self_tuning_engine()
            .import_optimization_pack(pack_path, mode)
    }

    /// Export QA-filtered, anonymized JSONL training traces from local `Storage`.
    pub fn export_training_data(
        &self,
        opts: TrainingExportOptions,
    ) -> Result<TrainingExportReport> {
        export_training_data_from_storage(&self.storage, opts)
    }

    // ---- Multi-Agent Swarm Orchestration ----

    pub fn create_swarm_run(
        &self,
        input: StartSwarmInput,
        event_sink: Arc<dyn SwarmEventSink>,
        llm_override: Option<&str>,
    ) -> Result<(SwarmRun, Arc<SwarmOrchestrator>)> {
        let (run, orchestrator, _guard) =
            self.create_swarm_run_for_run(input, event_sink, llm_override)?;
        Ok((run, orchestrator))
    }

    pub fn create_swarm_run_for_run(
        &self,
        input: StartSwarmInput,
        event_sink: Arc<dyn SwarmEventSink>,
        llm_override: Option<&str>,
    ) -> Result<(SwarmRun, Arc<SwarmOrchestrator>, JobRunGuard)> {
        let has_input_path = input
            .input_path
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        if input.prompt.trim().is_empty() && !has_input_path {
            anyhow::bail!("Nội dung yêu cầu không được để trống.");
        }
        self.paths.ensure_dirs()?;
        let cfg = self.config_snapshot();
        let target_conversation_id = input
            .conversation_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let (ws_canon, existing_guard) = if let Some(ref conv_id) = target_conversation_id {
            let guard = self.try_acquire_job_guard(conv_id)?;
            let existing_job = self.storage.get_job(conv_id)?;
            Self::ensure_chat_turn_mutable(&existing_job)?;
            if let Some(existing_swarm) = self.storage.get_swarm_run_by_job(conv_id)?
                && is_swarm_status_active(existing_swarm.status)
            {
                anyhow::bail!(
                    "Phiên Swarm `{}` đang thực thi (`{}`); vui lòng đợi hoàn tất hoặc dừng Swarm trước khi gửi chỉ dẫn tiếp theo.",
                    existing_swarm.id,
                    existing_swarm.status.as_str()
                );
            }
            let ws_path = PathBuf::from(&existing_job.workspace);
            fs::create_dir_all(&ws_path)?;
            (normalize_absolute_path(&ws_path)?, Some(guard))
        } else {
            (self.new_job_workspace("swarm")?, None)
        };
        let ws_str = ws_canon.to_string_lossy().to_string();

        let provider = self.build_runtime_provider(
            &cfg,
            ProviderPurpose::Chat {
                prompt: input.prompt.clone(),
            },
            llm_override,
        )?;
        let kb = (*self.knowledge_store).clone();
        let user_rules = self.load_rules_with_fallback();

        let web_transport = self.web_transport();
        let pool = build_model_pool_with_options(
            &cfg,
            Arc::clone(&provider),
            web_transport.clone(),
            Some(Arc::clone(&self.fallback_callback)),
        );
        let orchestrator = Arc::new(
            SwarmOrchestrator::new(
                self.storage.clone(),
                kb,
                self.mcp_arc(),
                provider,
                self.paths.clone(),
                &cfg,
            )
            .with_vision_llm(build_vision_provider_with_options(
                &cfg,
                web_transport,
                Some(Arc::clone(&self.fallback_callback)),
            ))
            .with_model_pool(pool)
            .with_user_rules(user_rules)
            .with_event_sink(event_sink)
            .with_tool_registry(Arc::clone(&self.tool_registry))
            .with_subtool_index(Arc::clone(&self.subtool_index))
            .with_shared_tool_registry(Arc::clone(&self.tool_registry_arc))
            .with_shared_subtool_index(Arc::clone(&self.subtool_index_arc))
            .with_shared_retriever(Arc::clone(&self.cached_retriever))
            .with_embedder(Arc::clone(&self.embedder))
            .with_file_lock_handoff(Arc::clone(&self.file_lock_handoff))
            .with_hybrid_search(Arc::clone(&self.hybrid_search))
            .with_research_executor(Some(
                Arc::clone(&self.research_service) as Arc<dyn agent_harness::ResearchToolExecutor>
            )),
        );

        let raw_input_path = input
            .input_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let (effective_input, staged) = self.prepare_staged_input(
            &cfg,
            raw_input_path.as_deref(),
            &input.prompt,
            &ws_canon,
        )?;
        let input_path = effective_input
            .as_ref()
            .map(|p| p.to_string_lossy().to_string());
        let mut effective_prompt = input.prompt;
        if staged && let Some(ref staged_str) = input_path {
            effective_prompt.push_str(&format!(
                "\n\n[Hệ thống đã chép tệp nguồn vào workspace để Craft Apps đọc an toàn: {staged_str}]"
            ));
        }

        let create_req = CreateSwarmRequest {
            prompt: effective_prompt,
            input_path,
            workspace: ws_str,
            max_rework_rounds: input.max_rework_rounds.unwrap_or(10).min(10),
            skill_hints: input.skill_hints.unwrap_or_default(),
            auto_apply_skill_improvements: input.auto_apply_skill_improvements.unwrap_or(false),
        };
        let (run, guard) = if let Some(ref conv_id) = target_conversation_id {
            let run = orchestrator.create_followup_run(conv_id, create_req)?;
            let guard = existing_guard.expect("job guard acquired for target conversation");
            (run, guard)
        } else {
            let run = orchestrator.create_run(create_req)?;
            let guard = self.try_acquire_job_guard(&run.job_id)?;
            (run, guard)
        };

        Ok((run, orchestrator, guard))
    }

    pub fn rerun_swarm(
        &self,
        input: RerunSwarmInput,
        event_sink: Arc<dyn SwarmEventSink>,
        llm_override: Option<&str>,
    ) -> Result<(SwarmRun, Arc<SwarmOrchestrator>)> {
        self.create_rerun_swarm_run(input, event_sink, llm_override)
    }

    pub fn create_rerun_swarm_run(
        &self,
        input: RerunSwarmInput,
        event_sink: Arc<dyn SwarmEventSink>,
        llm_override: Option<&str>,
    ) -> Result<(SwarmRun, Arc<SwarmOrchestrator>)> {
        let orig = self.storage.get_swarm_detail(&input.swarm_id)?;
        let orig_job = self.storage.get_job(&orig.run.job_id)?;

        // Always drop cached skills so execute_run re-reads fresh .md skills from disk.
        self.invalidate_skills_cache();

        let prompt = if !orig.run.user_prompt.trim().is_empty() {
            orig.run.user_prompt.clone()
        } else {
            orig_job
                .input_path
                .clone()
                .unwrap_or_else(|| orig.run.goal.clone())
        };
        let original_input_path = orig_job.input_path.clone();

        // Do NOT lock to orig.run.selected_skills: pass only explicit user skill_hints or empty vec
        // so SwarmOrchestrator::execute_run matches the latest .md skills fresh from disk.
        let start_input = StartSwarmInput {
            prompt,
            conversation_id: None,
            input_path: original_input_path,
            max_rework_rounds: Some(input.max_rework_rounds.unwrap_or(10).min(10)),
            skill_hints: Some(input.skill_hints.unwrap_or_default()),
            auto_apply_skill_improvements: input.auto_apply_skill_improvements,
        };

        self.create_swarm_run(start_input, event_sink, llm_override)
    }

    pub fn list_swarm_runs(&self) -> Result<Vec<SwarmRun>> {
        Ok(self.storage.list_swarm_runs()?)
    }

    pub fn get_swarm_detail(&self, swarm_id: &str) -> Result<SwarmDetailDto> {
        Ok(self.storage.get_swarm_detail(swarm_id)?)
    }

    pub fn list_swarm_messages_filtered(
        &self,
        swarm_id: &str,
        filter: &SwarmBoardFilter,
    ) -> Result<Vec<SwarmMessage>> {
        Ok(self.storage.list_swarm_messages_filtered(swarm_id, filter)?)
    }

    pub fn get_swarm_by_job(&self, job_id: &str) -> Result<Option<SwarmDetailDto>> {
        match self.storage.get_swarm_run_by_job(job_id)? {
            Some(run) => Ok(Some(self.storage.get_swarm_detail(&run.id)?)),
            None => Ok(None),
        }
    }

    pub fn cancel_swarm(&self, swarm_id: &str) -> Result<SwarmRun> {
        let cfg = self.config_snapshot();
        let provider = build_provider(&cfg, ProviderPurpose::ResumeFinish, Some("scripted"))?;
        let kb = (*self.knowledge_store).clone();
        let orchestrator = SwarmOrchestrator::new(
            self.storage.clone(),
            kb,
            self.mcp_arc(),
            provider,
            self.paths.clone(),
            &cfg,
        );
        Ok(orchestrator.cancel_swarm(swarm_id)?)
    }

    fn resolve_compiled_flow(&self, id: &str) -> Option<FlowDefinition> {
        if let Ok(Some(compiled)) = self.flow_store().get_compiled(id) {
            return Some(compiled);
        }
        get_flow(id)
    }

    fn new_job_workspace(&self, flow_tag: &str) -> Result<PathBuf> {
        let stamp = Utc::now().format("%Y%m%d-%H%M%S");
        let short_id = &Uuid::new_v4().to_string()[..8];
        let ws = self
            .effective_workspaces_dir()
            .join(format!("{stamp}-{flow_tag}-{short_id}"));
        fs::create_dir_all(&ws)?;
        Ok(normalize_absolute_path(&ws)?)
    }

    pub fn start_flow1(&self, input_path: &Path) -> Result<String> {
        self.start_flow1_with_llm(input_path, None)
    }

    pub fn start_flow1_with_llm(
        &self,
        input_path: &Path,
        llm_override: Option<&str>,
    ) -> Result<String> {
        self.ensure_dirs_cached()?;
        let cfg = self.config_snapshot();
        let flow = self
            .resolve_compiled_flow("pdf-grid-word")
            .context("missing pdf-grid-word flow")?;
        let ws_canon = self.new_job_workspace("pdf-grid-word")?;
        let (staged_opt, _) =
            self.prepare_staged_input(&cfg, Some(input_path), "", &ws_canon)?;
        let input_canon = staged_opt.unwrap_or(normalize_absolute_path(input_path)?);

        let ws_str = ws_canon.to_string_lossy().to_string();
        let input_str = input_canon.to_string_lossy().to_string();

        let provider = self.build_runtime_provider(
            &cfg,
            ProviderPurpose::Flow1 {
                input_file: input_str.clone(),
                workspace: ws_str.clone(),
            },
            llm_override,
        )?;
        let harness = self.create_job_harness(&cfg, Arc::clone(&provider));
        let user_prompt = format!(
            "Execute flow `{}` on input file `{}` and save outputs in workspace `{}`.",
            flow.name, input_str, ws_str
        );
        let job = harness.create_job(CreateJobRequest {
            title: flow.name.clone(),
            source: "desktop".to_string(),
            flow: Some(flow.clone()),
            workspace: ws_str.clone(),
            input_path: Some(input_str.clone()),
            tainted: flow.tainted_input,
            servers: flow.servers.clone(),
            user_prompt,
        })?;

        self.providers
            .lock()
            .expect("providers lock poisoned")
            .insert(job.id.clone(), provider);
        Ok(job.id)
    }

    pub fn start_custom_flow(
        &self,
        flow_id: &str,
        input_path: Option<&Path>,
        prompt: Option<&str>,
        llm_override: Option<&str>,
    ) -> Result<String> {
        if flow_id == "pdf-grid-word"
            && let Some(inp) = input_path
        {
            return self.start_flow1_with_llm(inp, llm_override);
        }

        self.ensure_dirs_cached()?;
        let cfg = self.config_snapshot();
        let flow = self
            .resolve_compiled_flow(flow_id)
            .with_context(|| format!("flow `{flow_id}` not found"))?;
        let ws_canon = self.new_job_workspace(flow_id)?;
        let ws_str = ws_canon.to_string_lossy().to_string();
        let (input_canon, _) = self.prepare_staged_input(
            &cfg,
            input_path,
            prompt.unwrap_or_default(),
            &ws_canon,
        )?;
        let input_str = input_canon
            .as_ref()
            .map(|p| p.to_string_lossy().to_string());

        let user_prompt = prompt
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                if let Some(ref inp) = input_str {
                    format!(
                        "Execute flow `{}` on input `{}` in workspace `{}`.",
                        flow.name, inp, ws_str
                    )
                } else {
                    format!(
                        "Execute flow `{}` ({}) in workspace `{}`.",
                        flow.name, flow.description, ws_str
                    )
                }
            });

        let purpose = purpose_for_flow(&flow, input_str.as_deref(), &ws_str, &user_prompt);

        let provider = self.build_runtime_provider(&cfg, purpose, llm_override)?;
        let harness = self.create_job_harness(&cfg, Arc::clone(&provider));
        let job = harness.create_job(CreateJobRequest {
            title: flow.name.clone(),
            source: "flow".to_string(),
            flow: Some(flow.clone()),
            workspace: ws_str,
            input_path: input_str,
            tainted: flow.tainted_input,
            servers: flow.servers.clone(),
            user_prompt,
        })?;

        self.providers
            .lock()
            .expect("providers lock poisoned")
            .insert(job.id.clone(), provider);
        Ok(job.id)
    }

    pub fn start_mail_job(&self, msg: &MailMessage) -> Result<String> {
        self.start_mail_job_with_llm(msg, None)
    }

    pub fn start_mail_job_with_llm(
        &self,
        msg: &MailMessage,
        llm_override: Option<&str>,
    ) -> Result<String> {
        self.ensure_dirs_cached()?;
        let cfg = self.config_snapshot();
        let flow = self
            .resolve_compiled_flow("mail-triage")
            .context("missing mail-triage flow")?;
        let ws_canon = self.new_job_workspace("mail-triage")?;
        let ws_str = ws_canon.to_string_lossy().to_string();
        let msg_json = serde_json::to_value(msg)?;

        let provider = self.build_runtime_provider(
            &cfg,
            ProviderPurpose::MailTriage {
                message_json: msg_json,
                workspace: ws_str.clone(),
            },
            llm_override,
        )?;
        let user_prompt = format_mail_prompt(msg);
        let title = format!("[Mail] {}", msg.subject);
        let harness = self.create_job_harness(&cfg, Arc::clone(&provider));
        let job = harness.create_job(CreateJobRequest {
            title,
            source: "mail".to_string(),
            flow: Some(flow.clone()),
            workspace: ws_str,
            input_path: None,
            tainted: true,
            servers: flow.servers.clone(),
            user_prompt,
        })?;

        self.providers
            .lock()
            .expect("providers lock poisoned")
            .insert(job.id.clone(), provider);
        Ok(job.id)
    }

    pub fn chat(&self, text: &str) -> Result<String> {
        self.chat_send(text, None, None, None)
    }

    pub fn chat_with_llm(&self, text: &str, llm_override: Option<&str>) -> Result<String> {
        self.chat_send(text, None, None, llm_override)
    }

    fn job_lock(&self, job_id: &str) -> Result<Arc<tokio::sync::Mutex<()>>> {
        let mut map = self
            .job_locks
            .lock()
            .map_err(|_| anyhow::anyhow!("job_locks mutex poisoned"))?;
        if map.len() > 64 {
            map.retain(|k, v| k == job_id || Arc::strong_count(v) > 1);
        }
        Ok(Arc::clone(
            map.entry(job_id.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        ))
    }

    pub fn is_job_locked(&self, job_id: &str) -> bool {
        let Ok(map) = self.job_locks.lock() else {
            return false;
        };
        let Some(lock) = map.get(job_id) else {
            return false;
        };
        lock.try_lock().is_err()
    }

    pub fn try_acquire_job_guard(&self, job_id: &str) -> Result<JobRunGuard> {
        let lock = self.job_lock(job_id)?;
        let permit = lock.try_lock_owned().map_err(|_| {
            anyhow::anyhow!(
                "Phiên làm việc `{job_id}` đang chạy hoặc đang chờ xử lý; vui lòng đợi lượt hiện tại hoàn tất."
            )
        })?;
        Ok(JobRunGuard { _permit: permit })
    }

    fn ensure_chat_turn_mutable(job: &Job) -> Result<()> {
        if matches!(
            job.status,
            JobStatus::Planning
                | JobStatus::Executing
                | JobStatus::Verifying
                | JobStatus::WaitingApproval
                | JobStatus::Paused
        ) {
            anyhow::bail!(
                "Phiên làm việc `{}` đang ở trạng thái `{}` nên chưa thể nhận tin nhắn mới. Vui lòng đợi hoàn tất hoặc duyệt/hủy thao tác đang chờ.",
                job.id,
                job.status.as_str()
            );
        }
        Ok(())
    }

    /// Detects Vietnamese/English phrases delegating clarification choices to safe defaults.
    pub fn is_delegate_to_agent_defaults(text: &str) -> bool {
        let lower = text.trim().to_lowercase();
        if lower.is_empty() {
            return false;
        }
        let folded = fold_vietnamese_ascii(&lower);
        const DEFAULT_PHRASES: &[&str] = &[
            "ban tu chon",
            "tu chon hop ly",
            "tu chon di",
            "tu chon giup",
            "tuy ban",
            "mac dinh",
            "dung mac dinh",
            "ok luon",
            "cung duoc",
            "sao cung duoc",
            "use defaults",
            "use default",
            "smart defaults",
            "auto default",
            "pick for me",
            "you decide",
            "up to you",
        ];
        DEFAULT_PHRASES
            .iter()
            .any(|p| folded.contains(p))
            || matches!(folded.as_str(), "auto" | "default" | "defaults" | "ok")
    }

    /// Returns the most recent pending clarification prompt for `job_id`, if any.
    pub fn get_pending_clarification(&self, job_id: &str) -> Result<Option<ClarificationRecord>> {
        Ok(self.storage.get_pending_clarification(job_id)?)
    }

    /// Resolves a pending clarification for `job_id` (optionally filling safe defaults),
    /// injects `<clarification_resolved>` into job history, and marks the job `Queued` for resume.
    pub fn submit_clarification(
        &self,
        job_id: &str,
        answers: Option<Value>,
        use_defaults: bool,
        free_text: Option<&str>,
    ) -> Result<Job> {
        let mut job = self.storage.get_job(job_id)?;
        let pending = self
            .storage
            .get_pending_clarification(job_id)?
            .ok_or_else(|| anyhow::anyhow!("Không có câu hỏi làm rõ nào đang chờ cho job `{job_id}`"))?;

        let delegate = use_defaults
            || free_text.is_some_and(Self::is_delegate_to_agent_defaults);
        let questions: Vec<ClarificationQuestion> = pending.parse_questions().unwrap_or_default();
        let mut answer_map = serde_json::Map::new();
        if let Some(Value::Object(obj)) = answers {
            for (k, v) in obj {
                answer_map.insert(k, v);
            }
        }
        if delegate {
            for q in &questions {
                if !answer_map.contains_key(&q.id)
                    && let Some(ref def) = q.default
                {
                    answer_map.insert(q.id.clone(), def.clone());
                }
            }
        }
        if let Some(ft) = free_text.map(str::trim).filter(|s| !s.is_empty()) {
            answer_map.insert("_free_text".to_string(), Value::String(ft.to_string()));
        }
        let resolved_json = serde_json::to_string(&Value::Object(answer_map.clone()))?;
        self.storage
            .resolve_clarification(&pending.id, &resolved_json, delegate)?;

        let mode_attr = if delegate { "defaults" } else { "user" };
        let mut summary_lines = vec![format!(
            "<clarification_resolved round=\"{}\" mode=\"{mode_attr}\">",
            pending.round_no
        )];
        for q in &questions {
            if let Some(val) = answer_map.get(&q.id) {
                summary_lines.push(format!("- {} ({}): {}", q.id, q.prompt, val));
            }
        }
        if let Some(ft) = free_text.map(str::trim).filter(|s| !s.is_empty()) {
            summary_lines.push(format!("- User note: {ft}"));
        }
        if delegate {
            summary_lines.push(
                "Proceed immediately using these default values and explicitly disclose assumed parameters in your final response.".to_string(),
            );
        }
        summary_lines.push("</clarification_resolved>".to_string());

        let mut messages: Vec<Message> =
            serde_json::from_str(&job.messages_json).unwrap_or_default();
        messages.push(Message::user(summary_lines.join("\n")));
        job.messages_json = serde_json::to_string(&messages)?;
        job.status = JobStatus::Queued;
        job.last_error = None;
        self.storage.update_job(&job)?;
        Ok(job)
    }

    // -------------------------------------------------------------------------
    // Persistent Multi-Session Design Projects (Pillar #5)
    // -------------------------------------------------------------------------

    fn projects_root_dir(&self) -> PathBuf {
        self.effective_workspaces_dir().join("projects")
    }

    fn project_slugify(input: &str) -> String {
        let folded = fold_vietnamese_ascii(input.trim());
        let mut out = String::new();
        let mut last_dash = false;
        for ch in folded.chars() {
            if ch.is_ascii_alphanumeric() {
                out.push(ch.to_ascii_lowercase());
                last_dash = false;
            } else if !last_dash && !out.is_empty() {
                out.push('-');
                last_dash = true;
            }
        }
        let trimmed = out.trim_matches('-').to_string();
        let limited: String = trimmed.chars().take(36).collect();
        if limited.is_empty() {
            "design-project".to_string()
        } else {
            limited.trim_matches('-').to_string()
        }
    }

    fn ensure_project_dirs(root: &Path) -> Result<()> {
        for sub in ["current", "revisions", "_checkpoints", "inputs"] {
            fs::create_dir_all(root.join(sub))?;
        }
        Ok(())
    }

    fn write_project_metadata_file(project: &DesignProjectRecord, active_rev_no: i64) -> Result<()> {
        let root = Path::new(&project.root_path);
        fs::create_dir_all(root)?;
        let meta = json!({
            "id": project.id,
            "slug": project.slug,
            "name": project.name,
            "domain": project.domain,
            "phase": project.phase.as_str(),
            "active_revision_id": project.active_revision_id,
            "active_rev_no": active_rev_no,
            "updated_at": project.updated_at.to_rfc3339(),
        });
        fs::write(root.join("project.json"), serde_json::to_string_pretty(&meta)?)?;
        Ok(())
    }

    fn domain_default_servers(
        domain: &str,
        configured: &BTreeMap<String, McpServerConfig>,
    ) -> Vec<String> {
        let candidates: &[&str] = match domain.trim().to_ascii_lowercase().as_str() {
            "cad.3d" | "solid" => &["solid", "cad"],
            "cad.qto" => &["cad", "grid", "word"],
            "cad.pid" | "cad.electrical" | "cad.mechanical" | "cad.house" | "cad.draft" | "cad" => {
                &["cad", "vector"]
            }
            "vector" | "design" => &["vector", "fig"],
            "deck" => &["deck"],
            "sheet" | "grid" => &["grid"],
            "doc" | "word" => &["word"],
            _ => &["cad", "vector"],
        };
        let mut out = Vec::new();
        for c in candidates {
            if configured.get(*c).is_some_and(|s| s.enabled) {
                out.push((*c).to_string());
            }
        }
        if !out.contains(&"board".to_string()) {
            out.push("board".to_string());
        }
        out
    }

    fn format_active_project_context(project: &DesignProjectRecord, rev_no: i64) -> String {
        const MANIFEST_CONTEXT_CHAR_CAP: usize = 24_000;
        let root = Path::new(&project.root_path);
        let manifest_text = fs::read_to_string(root.join("manifest.json"))
            .ok()
            .filter(|s| {
                let t = s.trim();
                !t.is_empty() && t != "{}"
            })
            .or_else(|| project.latest_manifest_json.clone())
            .unwrap_or_else(|| "{}".to_string());
        let compacted = match serde_json::from_str::<Value>(&manifest_text) {
            Ok(v) => serde_json::to_string(&v).unwrap_or_else(|_| manifest_text.clone()),
            Err(_) => manifest_text,
        };
        let compact_manifest: String = compacted.chars().take(MANIFEST_CONTEXT_CHAR_CAP).collect();
        let current_files: Vec<String> = fs::read_dir(root.join("current"))
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_file())
            .filter_map(|e| e.file_name().to_str().map(str::to_string))
            .collect();
        format!(
            "<active_design_project>\n\
             project_id: {}\n\
             slug: {}\n\
             name: {}\n\
             domain: {}\n\
             phase: {}\n\
             active_rev: v{rev_no}\n\
             root: {}\n\
             current_files: [{}]\n\
             manifest_preview: {compact_manifest}\n\
             INSTRUCTION: Read and edit the existing manifest.json directly (preserving all existing rooms, dimensions, openings, and Floor 2+ offset_x_mm so floors stay non-overlapping in 2D Model space while keeping all bounds in floor-local [0..plot.width] coordinates). For stair moves (e.g. right -> left), move stairs[] and swap/shift only the stair and adjacent hallway/service rooms cleanly without overlapping or redesigning unrelated rooms. Save outputs directly inside the project root workspace (not nested subdirs) and re-run doc__floorplan_to_dxf (and doc__floorplan_to_solid if 3D outputs exist). NEVER wipe existing geometry with cad__new_drawing unless explicitly instructed.\n\
             </active_design_project>",
            project.id,
            project.slug,
            project.name,
            project.domain,
            project.phase.as_str(),
            project.root_path,
            current_files.join(", ")
        )
    }

    /// Creates a new persistent project under `<workspaces_dir>/projects/<slug>-<short_id>/`
    /// or returns the existing one matching `id_or_slug`.
    pub fn create_or_attach_design_project(
        &self,
        id_or_slug: Option<&str>,
        name: &str,
        domain: &str,
        initial_brief: Option<&str>,
        manifest_json: Option<&str>,
    ) -> Result<DesignProjectRecord> {
        if let Some(key) = id_or_slug
            && let Some(existing) = self.storage.get_design_project(key)?
        {
            Self::ensure_project_dirs(Path::new(&existing.root_path))?;
            return Ok(existing);
        }
        let base_slug = Self::project_slugify(id_or_slug.unwrap_or(name));
        let short_id = &Uuid::new_v4().to_string()[..6];
        let slug = match id_or_slug {
            Some(_) => base_slug.clone(),
            None => format!("{base_slug}-{short_id}"),
        };
        let dir_name = format!("{base_slug}-{short_id}");
        let root = self.projects_root_dir().join(&dir_name);
        Self::ensure_project_dirs(&root)?;
        let root_norm = normalize_absolute_path(&root).unwrap_or(root);
        let root_str = root_norm.to_string_lossy().to_string();

        if let Some(brief) = initial_brief.filter(|b| !b.trim().is_empty()) {
            fs::write(root_norm.join("brief.md"), brief)?;
        }
        if let Some(manifest) = manifest_json.filter(|m| !m.trim().is_empty()) {
            fs::write(root_norm.join("manifest.json"), manifest)?;
        }

        let mut input = NewDesignProject::new(&slug, name.trim(), domain.trim(), &root_str);
        input.latest_manifest_json = manifest_json.map(str::to_string);
        let project = self.storage.create_design_project(&input)?;
        Self::write_project_metadata_file(&project, 0)?;
        Ok(project)
    }

    pub fn list_design_projects(&self) -> Result<Vec<DesignProjectRecord>> {
        Ok(self.storage.list_design_projects()?)
    }

    pub fn get_design_project(&self, id_or_slug: &str) -> Result<Option<DesignProjectRecord>> {
        Ok(self.storage.get_design_project(id_or_slug)?)
    }

    pub fn list_project_revisions(
        &self,
        project_id_or_slug: &str,
    ) -> Result<Vec<DesignRevisionRecord>> {
        let project = self
            .storage
            .get_design_project(project_id_or_slug)?
            .ok_or_else(|| anyhow::anyhow!("Design project not found: `{project_id_or_slug}`"))?;
        Ok(self.storage.list_project_revisions(&project.id)?)
    }

    pub fn diff_project_revisions(
        &self,
        project_id_or_slug: &str,
        rev_a: i64,
        rev_b: i64,
    ) -> Result<DesignRevisionDiff> {
        let project = self
            .storage
            .get_design_project(project_id_or_slug)?
            .ok_or_else(|| anyhow::anyhow!("Design project not found: `{project_id_or_slug}`"))?;
        Ok(self
            .storage
            .diff_project_revisions(&project.id, rev_a, rev_b)?)
    }

    /// Removes injected `<active_design_project>...</active_design_project>` XML context blocks
    /// so persisted revision instructions show only the real user prompt.
    fn strip_active_design_project_xml(instruction: &str) -> String {
        const OPEN_TAG: &str = "<active_design_project>";
        const CLOSE_TAG: &str = "</active_design_project>";
        let mut remaining = instruction;
        let mut out = String::with_capacity(instruction.len());
        while let Some(start) = remaining.find(OPEN_TAG) {
            if let Some(prefix) = remaining.get(..start) {
                out.push_str(prefix);
            }
            let Some(after_open) = remaining.get(start + OPEN_TAG.len()..) else {
                break;
            };
            if let Some(end_rel) = after_open.find(CLOSE_TAG) {
                remaining = after_open.get(end_rel + CLOSE_TAG.len()..).unwrap_or("");
            } else {
                if let Some(tail) = remaining.get(start..) {
                    out.push_str(tail);
                }
                remaining = "";
                break;
            }
        }
        out.push_str(remaining);
        let trimmed = out.trim();
        if trimmed.is_empty() {
            instruction.trim().to_string()
        } else {
            trimmed.to_string()
        }
    }

    /// Writes an immutable revision directory (`revisions/v<N>-<slug>/`), copies artifacts into
    /// both the revision directory and `current/`, updates `manifest.json`/`project.json`, and
    /// persists the revision row in SQLite.
    #[allow(clippy::too_many_arguments)]
    pub fn snapshot_project_revision(
        &self,
        project_id_or_slug: &str,
        label: &str,
        phase: DesignProjectPhase,
        instruction: &str,
        manifest_json: &str,
        artifact_paths: &[PathBuf],
        job_id: Option<&str>,
        session_id: Option<&str>,
    ) -> Result<DesignRevisionRecord> {
        let project = self
            .storage
            .get_design_project(project_id_or_slug)?
            .ok_or_else(|| anyhow::anyhow!("Design project not found: `{project_id_or_slug}`"))?;
        let root = PathBuf::from(&project.root_path);
        Self::ensure_project_dirs(&root)?;

        let prev_rev = self.storage.get_latest_project_revision(&project.id)?;
        let next_rev_no = prev_rev.as_ref().map(|r| r.rev_no + 1).unwrap_or(1);
        let safe_label = Self::project_slugify(label);
        let rev_dir_name = format!("v{next_rev_no:03}-{safe_label}");
        let rev_dir = root.join("revisions").join(&rev_dir_name);
        fs::create_dir_all(&rev_dir)?;
        fs::write(rev_dir.join("manifest.json"), manifest_json)?;

        let mut artifact_refs = Vec::new();
        let current_dir = root.join("current");
        for src in artifact_paths {
            if !src.is_file() {
                continue;
            }
            let Some(file_name) = src.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let rev_dest = rev_dir.join(file_name);
            let cur_dest = current_dir.join(file_name);
            let (hash, bytes_len) = stream_hash_and_copy_file(src, &rev_dest, &cur_dest)?;
            let kind = src
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_else(|| "file".to_string());
            artifact_refs.push(DesignArtifactRef {
                kind,
                rel_path: format!("current/{file_name}"),
                blake3: Some(hash),
                bytes: bytes_len,
            });
        }

        fs::write(root.join("manifest.json"), manifest_json)?;
        let artifacts_json = serde_json::to_string(&artifact_refs)?;
        let clean_instruction = Self::strip_active_design_project_xml(instruction);
        let mut new_rev = NewDesignRevision::new(
            &project.id,
            &safe_label,
            phase,
            &clean_instruction,
            manifest_json,
            &artifacts_json,
        );
        new_rev.job_id = job_id.map(str::to_string);
        new_rev.session_id = session_id.map(str::to_string);
        let stored = self.storage.append_design_revision(&new_rev)?;

        if let Some(prev_rev) = prev_rev.as_ref()
            && let Ok(diff) = self
                .storage
                .diff_project_revisions(&project.id, prev_rev.rev_no, stored.rev_no)
        {
            let _ = fs::write(
                rev_dir.join("diff.json"),
                serde_json::to_string_pretty(&diff).unwrap_or_default(),
            );
        }

        if let Some(updated_proj) = self.storage.get_design_project(&project.id)? {
            Self::write_project_metadata_file(&updated_proj, stored.rev_no)?;
        }
        Ok(stored)
    }

    /// Non-destructive forward-revert: creates `v<N+1>-revert-to-v<target>`, copies the target
    /// revision's `manifest.json` and files into `current/`, and keeps the project active/editable.
    pub fn rollback_project_revision(
        &self,
        project_id_or_slug: &str,
        target_rev_no: i64,
        job_id: Option<&str>,
        session_id: Option<&str>,
    ) -> Result<DesignRevisionRecord> {
        let project = self
            .storage
            .get_design_project(project_id_or_slug)?
            .ok_or_else(|| anyhow::anyhow!("Design project not found: `{project_id_or_slug}`"))?;

        let reverted = self
            .storage
            .record_revert_revision(&project.id, target_rev_no, job_id, session_id)?;
        let root = PathBuf::from(&project.root_path);
        Self::ensure_project_dirs(&root)?;
        let rev_dir_name = format!("v{:03}-{}", reverted.rev_no, reverted.label);
        let new_rev_dir = root.join("revisions").join(&rev_dir_name);
        fs::create_dir_all(&new_rev_dir)?;
        fs::write(new_rev_dir.join("manifest.json"), &reverted.manifest_json)?;
        fs::write(root.join("manifest.json"), &reverted.manifest_json)?;

        let target_prefix = format!("v{target_rev_no:03}-");
        if let Ok(entries) = fs::read_dir(root.join("revisions")) {
            let target_dir = entries
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .find(|p| {
                    p.is_dir()
                        && p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|name| name.starts_with(&target_prefix))
                });
            if let Some(tdir) = target_dir {
                for entry in fs::read_dir(&tdir)?.filter_map(|e| e.ok()) {
                    let src = entry.path();
                    if !src.is_file() {
                        continue;
                    }
                    let Some(fname) = src.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    if fname == "diff.json" {
                        continue;
                    }
                    fs::copy(&src, new_rev_dir.join(fname))?;
                    if fname != "manifest.json" {
                        fs::copy(&src, root.join("current").join(fname))?;
                    }
                }
            }
        }
        if let Some(ref diff_json) = reverted.diff_summary_json {
            let _ = fs::write(new_rev_dir.join("diff.json"), diff_json);
        }
        if let Some(updated_proj) = self.storage.get_design_project(&project.id)? {
            Self::write_project_metadata_file(&updated_proj, reverted.rev_no)?;
        }
        Ok(reverted)
    }

    pub fn chat_send(
        &self,
        text: &str,
        conversation_id: Option<&str>,
        input_path: Option<&Path>,
        llm_override: Option<&str>,
    ) -> Result<String> {
        let (job_id, _guard) =
            self.chat_send_for_run(text, conversation_id, input_path, llm_override)?;
        Ok(job_id)
    }

    pub fn chat_send_for_run(
        &self,
        text: &str,
        conversation_id: Option<&str>,
        input_path: Option<&Path>,
        llm_override: Option<&str>,
    ) -> Result<(String, JobRunGuard)> {
        self.chat_send_with_project(text, conversation_id, None, input_path, llm_override)
    }

    pub fn chat_send_with_project(
        &self,
        text: &str,
        conversation_id: Option<&str>,
        project_id_or_slug: Option<&str>,
        input_path: Option<&Path>,
        llm_override: Option<&str>,
    ) -> Result<(String, JobRunGuard)> {
        if text.trim().is_empty() && input_path.is_none() {
            anyhow::bail!("Nội dung tin nhắn không được để trống.");
        }
        self.ensure_dirs_cached()?;
        let cfg = self.config_snapshot();

        if let Some(conv_id) = conversation_id {
            let guard = self.try_acquire_job_guard(conv_id)?;
            let mut job = self.storage.get_job(conv_id)?;
            Self::ensure_chat_turn_mutable(&job)?;
            // If the job is awaiting clarification input, treat the user's message directly
            // as the clarification answer (supporting natural-language smart defaults).
            if job.status == JobStatus::AwaitingInput
                && self.storage.get_pending_clarification(conv_id)?.is_some()
            {
                let use_defaults = Self::is_delegate_to_agent_defaults(text);
                let _ = self.submit_clarification(conv_id, None, use_defaults, Some(text))?;
                let provider = self.build_runtime_provider(
                    &cfg,
                    ProviderPurpose::Chat {
                        prompt: text.to_string(),
                    },
                    llm_override,
                )?;
                self.providers
                    .lock()
                    .map_err(|_| anyhow::anyhow!("providers lock poisoned"))?
                    .insert(conv_id.to_string(), provider);
                return Ok((conv_id.to_string(), guard));
            }
            let linked_swarm = self.storage.get_swarm_run_by_job(conv_id)?;
            if let Some(ref sw) = linked_swarm
                && is_swarm_status_active(sw.status)
            {
                anyhow::bail!(
                    "Phiên Swarm `{}` đang thực thi (`{}`); vui lòng đợi hoàn tất hoặc dừng Swarm trước khi gửi chỉ dẫn tiếp theo.",
                    sw.id,
                    sw.status.as_str()
                );
            }
            let provider = self.build_runtime_provider(
                &cfg,
                ProviderPurpose::Chat {
                    prompt: text.to_string(),
                },
                llm_override,
            )?;
            seed_chat_logs_from_job_messages(&self.storage, &job);

            let (input_canon, staged) = self.prepare_staged_input(
                &cfg,
                input_path,
                text,
                Path::new(&job.workspace),
            )?;
            let input_str = input_canon
                .as_ref()
                .map(|p| p.to_string_lossy().to_string());
            let mut messages: Vec<Message> =
                serde_json::from_str(&job.messages_json).unwrap_or_default();
            // Strip stale synthetic empty-reply retry nudges and prior-turn ephemeral
            // <request_plan>/<workspace_files> blocks so multi-turn context stays lean.
            messages.retain(|m| {
                !(m.role == MessageRole::User && Self::is_synthetic_verification_message(&m.content))
            });
            for m in &mut messages {
                if m.role == MessageRole::User {
                    strip_ephemeral_user_turn_blocks(&mut m.content);
                }
            }

            let (mut plan, turn_servers) = Self::resolve_chat_turn_plan(
                text,
                input_canon.as_deref(),
                &cfg.setup.roles,
                &cfg.mcp.servers,
            );
            let mut prev_servers: Vec<String> =
                serde_json::from_str(&job.active_servers_json).unwrap_or_default();
            let linked_swarm_agents = match linked_swarm.as_ref() {
                Some(sw) => self.storage.list_swarm_agents(&sw.id).unwrap_or_default(),
                None => Vec::new(),
            };
            if prev_servers.is_empty() && !linked_swarm_agents.is_empty() {
                for agent in &linked_swarm_agents {
                    for srv in &agent.servers {
                        if cfg.mcp.servers.get(srv).is_some_and(|c| c.enabled)
                            && !prev_servers.contains(srv)
                        {
                            prev_servers.push(srv.clone());
                        }
                    }
                }
            }
            let mut servers = turn_servers;
            let workspace_hint = format_workspace_files_hint(Path::new(&job.workspace));
            if Self::is_continuation_followup(text) {
                let carry_cap = if servers.is_empty() { 4 } else { servers.len().max(4) };
                for s in prev_servers {
                    if servers.len() >= carry_cap {
                        break;
                    }
                    if !servers.contains(&s) {
                        servers.push(s);
                    }
                }
                if servers.is_empty() && workspace_hint.is_some() {
                    servers.push(BUILTIN_WORKSPACE_SERVER.to_string());
                }
                // Promote DirectText follow-ups when active domain servers were carried forward
                // so iterative edits (e.g., "đổi cầu thang sang bên trái") always keep tools loaded.
                if plan.mode == RequestMode::DirectText && !servers.is_empty() {
                    let has_external_mcp = servers
                        .iter()
                        .any(|s| s != BUILTIN_WORKSPACE_SERVER && s != "board");
                    plan.mode = if has_external_mcp {
                        RequestMode::SingleStep
                    } else {
                        RequestMode::WorkspaceBuiltin
                    };
                    plan.required_servers = servers.clone();
                    if plan.steps.is_empty() {
                        plan.steps.push(DecomposedStep {
                            index: 1,
                            title: "Tiếp tục chỉnh sửa".to_string(),
                            objective: text.trim().to_string(),
                            servers: servers.clone(),
                            depends_on_prev: false,
                        });
                    }
                }
            }

            if job.source == "swarm" && messages.iter().all(|m| m.role != MessageRole::System) {
                let allowed_dirs: Vec<PathBuf> = cfg
                    .policy
                    .allowed_read_dirs
                    .iter()
                    .map(PathBuf::from)
                    .collect();
                let session_handoff = build_cross_session_handoff_context(
                    &self.storage,
                    &self.paths.scratch_dir,
                    &job,
                    linked_swarm.as_ref().map(|s| s.id.as_str()).unwrap_or(""),
                    text,
                );
                let coord_prompt = build_swarm_coordinator_system_prompt_with_handoff(
                    &job.workspace,
                    cfg.policy.allow_external_read,
                    &allowed_dirs,
                    &servers,
                    linked_swarm.as_ref(),
                    &linked_swarm_agents,
                    session_handoff.as_deref(),
                );
                messages.insert(0, Message::system(coord_prompt));
            }

            let mut user_text = if let Some(ref inp) = input_str {
                if staged {
                    format!("{text}\n\n[Tệp đính kèm (đã chép vào workspace): {inp}]")
                } else {
                    format!("{text}\n\n[Tệp đính kèm: {inp}]")
                }
            } else {
                text.to_string()
            };
            if let Some(plan_block) = format_request_plan_context(&plan) {
                user_text.push_str("\n\n");
                user_text.push_str(&plan_block);
            }
            if let Some(ws_hint) = workspace_hint {
                user_text.push('\n');
                user_text.push_str(&ws_hint);
            }
            if job.source != "swarm"
                && let Some(handoff_block) =
                    build_single_agent_followup_handoff_block(&self.storage, &self.paths, &job, text)
            {
                user_text.push_str("\n\n");
                user_text.push_str(&handoff_block);
            }
            messages.push(Message::user(user_text));

            if let Some(inp) = input_str {
                job.input_path = Some(inp);
            }
            let prompt_history: Vec<String> = messages
                .iter()
                .filter(|m| {
                    m.role == MessageRole::User && !Self::is_synthetic_verification_message(&m.content)
                })
                .map(|m| m.content.clone())
                .collect();
            trim_job_system_prompt(&mut messages, &servers, &prompt_history);
            self.refresh_followup_rag_context(&job.id, text, &mut messages);
            job.status = JobStatus::Queued;
            job.verify_attempts = 0;
            job.last_error = None;
            job.active_servers_json = serde_json::to_string(&servers)?;
            job.messages_json = serde_json::to_string(&messages)?;
            self.storage.update_job(&job)?;

            if let Some(ref sw) = linked_swarm {
                let _ = self.storage.append_swarm_message(
                    &sw.id,
                    "user",
                    "orchestrator",
                    SwarmMessageKind::Dispatch,
                    text,
                    Some(&json!({
                        "followup": true,
                        "conversationId": job.id,
                    })),
                );
            }

            self.providers
                .lock()
                .map_err(|_| anyhow::anyhow!("providers lock poisoned"))?
                .insert(job.id.clone(), provider);
            return Ok((job.id, guard));
        }

        let provider = self.build_runtime_provider(
            &cfg,
            ProviderPurpose::Chat {
                prompt: text.to_string(),
            },
            llm_override,
        )?;
        let attached_project = match project_id_or_slug {
            Some(key) => {
                if let Some(existing) = self.storage.get_design_project(key)? {
                    Self::ensure_project_dirs(Path::new(&existing.root_path))?;
                    Some(existing)
                } else {
                    let (_, inferred_servers) = Self::resolve_chat_turn_plan(
                        text,
                        input_path,
                        &cfg.setup.roles,
                        &cfg.mcp.servers,
                    );
                    let scope = crate::intent::classify_cad_intent_scope(
                        text,
                        input_path,
                        &inferred_servers,
                    );
                    let lower_text = text.to_lowercase();
                    let inferred_domain = if crate::intent::has_pid_signal(&lower_text) {
                        "cad.pid"
                    } else if crate::intent::has_electrical_signal(&lower_text) {
                        "cad.electrical"
                    } else if crate::intent::has_mechanical_2d_signal(&lower_text)
                        && !matches!(
                            scope,
                            crate::intent::CadIntentScope::Model3d
                                | crate::intent::CadIntentScope::CrossDomain2d3d
                        )
                    {
                        "cad.mechanical"
                    } else {
                        match scope {
                            crate::intent::CadIntentScope::Model3d
                            | crate::intent::CadIntentScope::CrossDomain2d3d => "cad.3d",
                            crate::intent::CadIntentScope::Qto => "cad.qto",
                            _ => "cad.draft",
                        }
                    };
                    let proj = self.create_or_attach_design_project(
                        Some(key),
                        key,
                        inferred_domain,
                        Some(text),
                        Some("{}"),
                    )?;
                    let _ = self.snapshot_project_revision(
                        &proj.id,
                        "brief",
                        DesignProjectPhase::Brief,
                        text,
                        "{}",
                        &[],
                        None,
                        None,
                    );
                    Some(proj)
                }
            }
            None => None,
        };
        let ws_canon = match attached_project.as_ref() {
            Some(proj) => {
                let p = PathBuf::from(&proj.root_path);
                normalize_absolute_path(&p).unwrap_or(p)
            }
            None => self.new_job_workspace("chat")?,
        };
        let ws_str = ws_canon.to_string_lossy().to_string();
        let (input_canon, staged) =
            self.prepare_staged_input(&cfg, input_path, text, &ws_canon)?;
        let input_str = input_canon
            .as_ref()
            .map(|p| p.to_string_lossy().to_string());
        let short_title: String = text
            .lines()
            .next()
            .unwrap_or("Copilot Chat")
            .chars()
            .take(48)
            .collect();
        let title = if short_title.trim().is_empty() {
            "Copilot Chat".to_string()
        } else {
            short_title
        };

        let (mut plan, mut servers) = Self::resolve_chat_turn_plan(
            text,
            input_canon.as_deref(),
            &cfg.setup.roles,
            &cfg.mcp.servers,
        );
        if let Some(ref proj) = attached_project {
            if servers.is_empty()
                || (servers.len() == 1 && servers[0] == BUILTIN_WORKSPACE_SERVER)
            {
                servers = Self::domain_default_servers(&proj.domain, &cfg.mcp.servers);
            }
            if plan.mode == RequestMode::DirectText && !servers.is_empty() {
                plan.mode = RequestMode::SingleStep;
                plan.required_servers = servers.clone();
                if plan.steps.is_empty() {
                    plan.steps.push(DecomposedStep {
                        index: 1,
                        title: "Chỉnh sửa dự án thiết kế".to_string(),
                        objective: text.trim().to_string(),
                        servers: servers.clone(),
                        depends_on_prev: false,
                    });
                }
            }
        }
        let mut user_prompt = if let Some(ref inp) = input_str {
            if staged {
                format!("{text}\n\n[Tệp đính kèm (đã chép vào workspace): {inp}]")
            } else {
                format!("{text}\n\n[Tệp đính kèm: {inp}]")
            }
        } else {
            text.to_string()
        };
        if let Some(ref proj) = attached_project {
            let rev_no = self
                .storage
                .get_latest_project_revision(&proj.id)
                .ok()
                .flatten()
                .map(|r| r.rev_no)
                .unwrap_or(0);
            user_prompt.push_str("\n\n");
            user_prompt.push_str(&Self::format_active_project_context(proj, rev_no));
        }
        if let Some(plan_block) = format_request_plan_context(&plan) {
            user_prompt.push_str("\n\n");
            user_prompt.push_str(&plan_block);
        }
        let harness = self.create_job_harness(&cfg, Arc::clone(&provider));

        let mut job = harness.create_job(CreateJobRequest {
            title,
            source: "chat".to_string(),
            flow: None,
            workspace: ws_str,
            input_path: input_str,
            tainted: false,
            servers: servers.clone(),
            user_prompt: user_prompt.clone(),
        })?;
        if let Some(ref proj) = attached_project {
            let _ = self.storage.link_job_to_project(&job.id, &proj.id);
        }
        self.trim_persisted_job_system_prompt(&mut job, &servers, &[user_prompt])?;
        self.sync_job_citation_hits_after_trim(&job);

        self.providers
            .lock()
            .map_err(|_| anyhow::anyhow!("providers lock poisoned"))?
            .insert(job.id.clone(), provider);
        let guard = self.try_acquire_job_guard(&job.id)?;
        Ok((job.id, guard))
    }

    pub fn list_conversations(&self) -> Result<Vec<ConversationSummaryDto>> {
        if self
            .swarm_sessions_backfilled
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            let _ = self.storage.backfill_swarm_chat_sessions();
        }
        struct MetaRow {
            id: String,
            title: String,
            status: String,
            workspace: String,
            input_path: Option<String>,
            msg_bytes: i64,
            created_raw: String,
            updated_raw: String,
            source: String,
            swarm_id: Option<String>,
        }

        let rows: Vec<MetaRow> = self.storage.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT j.id, j.title, j.status, j.workspace, j.input_path, \
                 OCTET_LENGTH(CAST(j.messages_json AS BLOB)), j.created_at, j.updated_at, \
                 j.source, \
                 (SELECT sr.id FROM swarm_runs sr WHERE sr.job_id = j.id \
                  ORDER BY sr.created_at DESC, sr.rowid DESC LIMIT 1) AS swarm_id \
                 FROM jobs j WHERE j.source IN ('chat', 'swarm') ORDER BY j.updated_at DESC",
            )?;
            let mapped = stmt.query_map([], |row| {
                Ok(MetaRow {
                    id: row.get(0)?,
                    title: row.get(1)?,
                    status: row.get(2)?,
                    workspace: row.get(3)?,
                    input_path: row.get(4)?,
                    msg_bytes: row.get(5)?,
                    created_raw: row.get(6)?,
                    updated_raw: row.get(7)?,
                    source: row.get(8)?,
                    swarm_id: row.get(9)?,
                })
            })?;
            let mut collected = Vec::new();
            for item in mapped {
                collected.push(item?);
            }
            Ok(collected)
        })?;

        let mut miss_ids: Vec<String> = Vec::new();
        let mut cached_hits: HashMap<String, (usize, String)> = HashMap::new();
        {
            let mut cache = self
                .conv_summary_cache
                .lock()
                .map_err(|_| anyhow::anyhow!("conv_summary_cache lock poisoned"))?;
            for r in &rows {
                if let Some((u_raw, len_bytes, msg_cnt, last_msg)) = cache.get(&r.id)
                    && *u_raw == r.updated_raw
                    && *len_bytes == r.msg_bytes
                {
                    cached_hits.insert(r.id.clone(), (*msg_cnt, last_msg.clone()));
                } else {
                    miss_ids.push(r.id.clone());
                }
            }
        }

        let mut parsed_misses: HashMap<String, (usize, String)> = HashMap::new();
        if !miss_ids.is_empty() {
            let miss_json_rows: Vec<(String, String)> = self.storage.with_conn(|conn| {
                let mut out = Vec::with_capacity(miss_ids.len());
                let mut stmt =
                    conn.prepare_cached("SELECT messages_json FROM jobs WHERE id = ?1")?;
                for id in &miss_ids {
                    if let Ok(json_str) =
                        stmt.query_row([id.as_str()], |row| row.get::<_, String>(0))
                    {
                        out.push((id.clone(), json_str));
                    }
                }
                Ok(out)
            })?;

            for (id, messages_json) in miss_json_rows {
                let messages: Vec<Message> =
                    serde_json::from_str(&messages_json).unwrap_or_default();
                let visible: Vec<&Message> = messages
                    .iter()
                    .filter(|m| {
                        matches!(m.role, MessageRole::User | MessageRole::Assistant)
                            && !m.content.trim().is_empty()
                    })
                    .collect();
                let last_message: String = visible
                    .last()
                    .map(|m| m.content.chars().take(120).collect())
                    .unwrap_or_default();
                parsed_misses.insert(id, (visible.len(), last_message));
            }

            if let Ok(mut cache) = self.conv_summary_cache.lock() {
                for r in &rows {
                    if let Some((cnt, last_msg)) = parsed_misses.get(&r.id) {
                        cache.insert(
                            r.id.clone(),
                            (r.updated_raw.clone(), r.msg_bytes, *cnt, last_msg.clone()),
                        );
                    }
                }
            }
        }

        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let (message_count, last_message) = cached_hits
                .remove(&r.id)
                .or_else(|| parsed_misses.remove(&r.id))
                .unwrap_or((0, String::new()));
            let created_at = DateTime::parse_from_rfc3339(&r.created_raw)
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            let updated_at = DateTime::parse_from_rfc3339(&r.updated_raw)
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            out.push(ConversationSummaryDto {
                id: r.id,
                title: r.title,
                status: r.status,
                workspace: r.workspace,
                input_path: r.input_path,
                message_count,
                last_message,
                created_at,
                updated_at,
                source: r.source,
                swarm_id: r.swarm_id,
            });
        }
        Ok(out)
    }

    pub fn rename_conversation(&self, job_id: &str, title: &str) -> Result<()> {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            anyhow::bail!("Tên cuộc hội thoại không được để trống");
        }
        self.storage.rename_job(job_id, trimmed)?;
        Ok(())
    }

    pub fn delete_conversation(&self, job_id: &str) -> Result<()> {
        {
            let _guard = self.try_acquire_job_guard(job_id)?;
            self.providers
                .lock()
                .map_err(|_| anyhow::anyhow!("providers lock poisoned"))?
                .remove(job_id);
            self.storage.delete_conversation_records(job_id)?;
        }
        if let Ok(mut locks) = self.job_locks.lock() {
            locks.remove(job_id);
        }
        if let Ok(mut cache) = self.trace_summary_cache.lock() {
            cache.remove(&job_id.to_string());
        }
        if let Ok(mut cache) = self.conv_summary_cache.lock() {
            cache.remove(&job_id.to_string());
        }
        if let Ok(mut cache) = self.rag_citation_cache.lock() {
            cache.remove(&job_id.to_string());
        }
        if let Ok(mut cache) = self.job_citation_hits.write() {
            cache.remove(&job_id.to_string());
        }
        Ok(())
    }

    pub async fn check_inbox(&self) -> Result<Vec<String>> {
        self.check_inbox_with_llm(None).await
    }

    pub async fn check_inbox_with_llm(&self, llm_override: Option<&str>) -> Result<Vec<String>> {
        let cfg = self.config_snapshot();
        if !cfg.mcp.servers.contains_key("mail") {
            anyhow::bail!(
                "MailCraft chưa được cài đặt hoặc cấu hình. Vui lòng cài đặt MailCraft trong mục Craft Apps."
            );
        }
        let mcp = self.mcp_arc();
        let res = mcp.call_tool("mail__read_inbox", json!({})).await?;
        let messages = if let Some(structured) = res.structured {
            let arr = structured
                .get("messages")
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new()));
            serde_json::from_value::<Vec<MailMessage>>(arr)?
        } else {
            parse_inbox_messages(&res.text)?
        };

        let mut new_job_ids = Vec::new();
        for msg in messages {
            if self.storage.is_mail_seen(&msg.id)? {
                continue;
            }
            let job_id = self.start_mail_job_with_llm(&msg, llm_override)?;
            self.storage.mark_mail_seen(&msg.id, &job_id)?;
            new_job_ids.push(job_id);
        }
        Ok(new_job_ids)
    }

    /// Checks FileWatcher and Cron trigger nodes in saved FlowGraphs and returns newly spawned job IDs.
    pub fn tick_flow_triggers(&self) -> Result<Vec<String>> {
        let flows = self.flow_store().list_flows()?;
        let mut created = Vec::new();
        for g in flows {
            for trig in extract_triggers(&g) {
                match trig {
                    TriggerSpec::FileWatcher {
                        folder, extensions, ..
                    } => {
                        let dir = Path::new(&folder);
                        if !dir.exists() || !dir.is_dir() {
                            continue;
                        }
                        if let Ok(entries) = fs::read_dir(dir) {
                            for entry in entries.flatten() {
                                let p = entry.path();
                                if !p.is_file() {
                                    continue;
                                }
                                let ext = p
                                    .extension()
                                    .and_then(|e| e.to_str())
                                    .map(|s| s.to_ascii_lowercase())
                                    .unwrap_or_default();
                                if !extensions.is_empty() && !extensions.contains(&ext) {
                                    continue;
                                }
                                let key = format!("{}::{}", g.id, p.to_string_lossy());
                                let already_seen = self
                                    .seen_trigger_files
                                    .lock()
                                    .expect("seen files lock poisoned")
                                    .contains(&key);
                                if !already_seen {
                                    match self.start_custom_flow(&g.id, Some(&p), None, None) {
                                        Ok(jid) => {
                                            self.seen_trigger_files
                                                .lock()
                                                .expect("seen files lock poisoned")
                                                .insert(key);
                                            created.push(jid);
                                        }
                                        Err(err) => {
                                            tracing::warn!(flow_id = %g.id, file = %p.display(), error = %err, "file trigger failed to start flow");
                                        }
                                    }
                                }
                            }
                        }
                    }
                    TriggerSpec::Cron {
                        node_id,
                        interval_secs,
                    } => {
                        let key = format!("{}::{node_id}", g.id);
                        let now = Instant::now();
                        let should_fire = {
                            let mut map = self.cron_last_fired.lock().expect("cron lock poisoned");
                            match map.get(&key) {
                                Some(last)
                                    if now.duration_since(*last)
                                        < Duration::from_secs(interval_secs) =>
                                {
                                    false
                                }
                                _ => {
                                    map.insert(key, now);
                                    true
                                }
                            }
                        };
                        if should_fire
                            && let Ok(jid) = self.start_custom_flow(&g.id, None, None, None)
                        {
                            created.push(jid);
                        }
                    }
                    TriggerSpec::Manual { .. } | TriggerSpec::Mail { .. } => {}
                }
            }
        }
        Ok(created)
    }

    fn mark_job_failed_if_active(&self, job_id: &str, err_msg: &str) {
        if let Ok(mut job) = self.storage.get_job(job_id)
            && matches!(
                job.status,
                JobStatus::Queued | JobStatus::Planning | JobStatus::Executing | JobStatus::Verifying
            )
        {
            job.status = JobStatus::Failed;
            job.last_error = Some(agent_harness::format_actionable_error(err_msg));
            let _ = self.storage.update_job(&job);
        }
    }

    pub async fn run(&self, job_id: &str) -> Result<Job> {
        let guard = self.try_acquire_job_guard(job_id)?;
        self.run_with_guard(job_id, guard).await
    }

    pub async fn run_with_guard(&self, job_id: &str, _guard: JobRunGuard) -> Result<Job> {
        self.ensure_idle_reaper_started();
        let cfg = self.config_snapshot();
        let job = self.storage.get_job(job_id)?;
        if matches!(
            job.status,
            JobStatus::Planning
                | JobStatus::Executing
                | JobStatus::Verifying
                | JobStatus::WaitingApproval
                | JobStatus::AwaitingInput
        ) {
            anyhow::bail!(
                "Phiên làm việc `{job_id}` đang ở trạng thái `{}` nên không thể khởi chạy song song.",
                job.status.as_str()
            );
        }
        let flow = job
            .flow_id
            .as_deref()
            .and_then(|id| self.resolve_compiled_flow(id));
        let provider = {
            let guard = self
                .providers
                .lock()
                .map_err(|_| anyhow::anyhow!("providers lock poisoned"))?;
            guard.get(job_id).cloned()
        };
        let provider = match provider {
            Some(p) => p,
            None => match self.build_runtime_provider(&cfg, ProviderPurpose::ResumeFinish, None) {
                Ok(p) => p,
                Err(e) => {
                    self.mark_job_failed_if_active(job_id, &e.to_string());
                    return Err(e);
                }
            },
        };
        let mut run_cfg = cfg.clone();
        {
            let real_prompts = Self::extract_real_user_prompts(&job);
            let latest_prompt = real_prompts.last().map(String::as_str).unwrap_or(&job.title);
            let active_servers: Vec<String> =
                serde_json::from_str(&job.active_servers_json).unwrap_or_default();
            let inp_path = job.input_path.as_deref().map(Path::new);
            run_cfg.harness.max_steps = effective_max_steps_for_intent(
                run_cfg.harness.max_steps,
                latest_prompt,
                inp_path,
                &active_servers,
            );
            run_cfg.harness.max_active_tools = effective_tool_cap_for_intent(
                run_cfg.harness.max_active_tools,
                latest_prompt,
                inp_path,
                &active_servers,
            );
        }
        let storage_for_attr = self.storage.clone();
        let cfg_for_attr = cfg.clone();
        let wt_for_attr = self.web_transport();
        let cb_for_attr = self.fallback_callback.clone();
        let jid_for_attr = job_id.to_string();
        let attr_provider = Arc::new(AttributingLlmProvider::new(
            provider,
            self.storage.clone(),
            job_id.to_string(),
            Arc::new(move || {
                latest_served_route_for_job(
                    &cfg_for_attr,
                    &jid_for_attr,
                    None,
                    wt_for_attr.as_ref(),
                    Some(&cb_for_attr),
                )
                .map(|info| Self::model_attribution_from_served_route(&info))
            }),
        ));
        let _ = storage_for_attr;
        let active_skills = self.match_skills_for_job(&job, flow.as_ref());
        let harness = match self.harness_for_with_skills(
            &run_cfg,
            Arc::clone(&attr_provider) as Arc<dyn LlmProvider>,
            active_skills,
        ) {
            Ok(h) => h,
            Err(e) => {
                self.remove_provider(job_id);
                self.mark_job_failed_if_active(job_id, &e.to_string());
                return Err(e);
            }
        };
        match llm_gateway::scope_job_id(job_id.to_string(), harness.run_job(job_id, flow.as_ref()))
            .await
        {
            Ok(j) => {
                if !attr_provider.flush_pending() {
                    self.persist_job_model_attribution(&j.id);
                }
                if j.status == JobStatus::Completed {
                    let linked_project_id: Option<String> = self
                        .storage
                        .with_conn(|conn| {
                            Ok(conn
                                .query_row(
                                    "SELECT project_id FROM jobs WHERE id = ?1",
                                    [j.id.as_str()],
                                    |r| r.get(0),
                                )
                                .unwrap_or(None))
                        })
                        .ok()
                        .flatten();
                    if let Some(proj_id) = linked_project_id
                        && let Ok(Some(proj)) = self.storage.get_design_project(&proj_id)
                    {
                        let ws = Path::new(&proj.root_path);
                        let (artifacts, discovered_manifest) = collect_project_workspace_outputs(ws);
                        if !artifacts.is_empty()
                            || discovered_manifest.is_some()
                            || ws.join("manifest.json").is_file()
                        {
                            let manifest_json = if let Some(m) = discovered_manifest {
                                let _ = fs::write(ws.join("manifest.json"), &m);
                                m
                            } else {
                                fs::read_to_string(ws.join("manifest.json"))
                                    .ok()
                                    .filter(|s| {
                                        let t = s.trim();
                                        !t.is_empty() && t != "{}"
                                    })
                                    .or_else(|| proj.latest_manifest_json.clone())
                                    .unwrap_or_else(|| "{}".to_string())
                            };
                            let real_prompts = Self::extract_real_user_prompts(&j);
                            let last_instr = real_prompts
                                .last()
                                .map(String::as_str)
                                .unwrap_or(&j.title);
                            let next_phase = match proj.domain.as_str() {
                                "cad.3d" => DesignProjectPhase::Detail3d,
                                _ if self
                                    .storage
                                    .count_project_revisions(&proj.id)
                                    .map(|n| n >= 2)
                                    .unwrap_or(false) =>
                                {
                                    DesignProjectPhase::Iterating
                                }
                                _ => DesignProjectPhase::Detail2d,
                            };
                            let _ = self.snapshot_project_revision(
                                &proj.id,
                                &j.title,
                                next_phase,
                                last_instr,
                                &manifest_json,
                                &artifacts,
                                Some(&j.id),
                                Some(&j.id),
                            );
                        }
                    }
                }
                if j.source == "swarm"
                    && let Ok(Some(sw)) = self.storage.get_swarm_run_by_job(&j.id)
                {
                    let msgs: Vec<Message> =
                        serde_json::from_str(&j.messages_json).unwrap_or_default();
                    if let Some(reply) = msgs
                        .iter()
                        .rev()
                        .find(|m| m.role == MessageRole::Assistant && !m.content.trim().is_empty())
                    {
                        let _ = self.storage.append_swarm_message(
                            &sw.id,
                            "orchestrator",
                            "user",
                            SwarmMessageKind::Result,
                            &reply.content,
                            Some(&json!({
                                "followup": true,
                                "conversationId": j.id,
                            })),
                        );
                    }
                }
                self.evict_provider_if_terminal(&j);
                Ok(j)
            }
            Err(e) => {
                self.remove_provider(job_id);
                self.mark_job_failed_if_active(job_id, &e.to_string());
                Err(e.into())
            }
        }
    }

    pub async fn approve(&self, job_id: &str, note: Option<String>) -> Result<Job> {
        self.approve_with_llm(job_id, note, None).await
    }

    pub async fn approve_with_llm(
        &self,
        job_id: &str,
        note: Option<String>,
        llm_override: Option<&str>,
    ) -> Result<Job> {
        let guard = self.try_acquire_job_guard(job_id)?;
        self.approve_with_guard(job_id, note, llm_override, guard)
            .await
    }

    pub async fn approve_with_guard(
        &self,
        job_id: &str,
        note: Option<String>,
        llm_override: Option<&str>,
        _guard: JobRunGuard,
    ) -> Result<Job> {
        self.ensure_idle_reaper_started();
        let cfg = self.config_snapshot();
        let job = self.storage.get_job(job_id)?;
        let flow = job
            .flow_id
            .as_deref()
            .and_then(|id| self.resolve_compiled_flow(id));
        let provider = if llm_override.is_none() {
            self.providers
                .lock()
                .map_err(|_| anyhow::anyhow!("providers lock poisoned"))?
                .get(job_id)
                .cloned()
        } else {
            None
        };
        let provider = match provider {
            Some(p) => p,
            None => match self.build_runtime_provider(
                &cfg,
                ProviderPurpose::ResumeFinish,
                llm_override,
            ) {
                Ok(p) => p,
                Err(e) => {
                    self.mark_job_failed_if_active(job_id, &e.to_string());
                    return Err(e);
                }
            },
        };
        let active_skills = self.match_skills_for_job(&job, flow.as_ref());
        let harness = match self.harness_for_with_skills(&cfg, provider, active_skills) {
            Ok(h) => h,
            Err(e) => {
                self.remove_provider(job_id);
                self.mark_job_failed_if_active(job_id, &e.to_string());
                return Err(e);
            }
        };
        match llm_gateway::scope_job_id(
            job_id.to_string(),
            harness.approve_job(job_id, note, flow.as_ref()),
        )
        .await
        {
            Ok(j) => {
                self.persist_job_model_attribution(&j.id);
                self.evict_provider_if_terminal(&j);
                Ok(j)
            }
            Err(e) => {
                self.remove_provider(job_id);
                self.mark_job_failed_if_active(job_id, &e.to_string());
                Err(e.into())
            }
        }
    }

    pub fn reject(&self, job_id: &str, note: Option<String>) -> Result<Job> {
        let cfg = self.config_snapshot();
        let provider = build_provider(&cfg, ProviderPurpose::ResumeFinish, Some("scripted"))?;
        let harness = self.harness_for(&cfg, provider)?;
        let job = harness.reject_job(job_id, note)?;
        self.remove_provider(job_id);
        Ok(job)
    }

    pub fn rollback(&self, job_id: &str) -> Result<Vec<String>> {
        let cfg = self.config_snapshot();
        let provider = build_provider(&cfg, ProviderPurpose::ResumeFinish, Some("scripted"))?;
        let harness = self.harness_for(&cfg, provider)?;
        let restored = harness.rollback_job(job_id)?;
        self.remove_provider(job_id);
        Ok(restored)
    }

    pub fn pause(&self, job_id: &str) -> Result<Job> {
        let cfg = self.config_snapshot();
        let provider = build_provider(&cfg, ProviderPurpose::ResumeFinish, Some("scripted"))?;
        let harness = self.harness_for(&cfg, provider)?;
        Ok(harness.pause_job(job_id)?)
    }

    pub async fn resume(&self, job_id: &str) -> Result<Job> {
        let guard = self.try_acquire_job_guard(job_id)?;
        self.resume_with_guard(job_id, guard).await
    }

    pub async fn resume_with_guard(&self, job_id: &str, _guard: JobRunGuard) -> Result<Job> {
        self.ensure_idle_reaper_started();
        let cfg = self.config_snapshot();
        let job = self.storage.get_job(job_id)?;
        let flow = job
            .flow_id
            .as_deref()
            .and_then(|id| self.resolve_compiled_flow(id));
        let provider = {
            let guard = self
                .providers
                .lock()
                .map_err(|_| anyhow::anyhow!("providers lock poisoned"))?;
            guard.get(job_id).cloned()
        };
        let provider = match provider {
            Some(p) => p,
            None => match self.build_runtime_provider(&cfg, ProviderPurpose::ResumeFinish, None) {
                Ok(p) => p,
                Err(e) => {
                    self.mark_job_failed_if_active(job_id, &e.to_string());
                    return Err(e);
                }
            },
        };
        let active_skills = self.match_skills_for_job(&job, flow.as_ref());
        let harness = match self.harness_for_with_skills(&cfg, provider, active_skills) {
            Ok(h) => h,
            Err(e) => {
                self.remove_provider(job_id);
                self.mark_job_failed_if_active(job_id, &e.to_string());
                return Err(e);
            }
        };
        match llm_gateway::scope_job_id(
            job_id.to_string(),
            harness.resume_job(job_id, flow.as_ref()),
        )
        .await
        {
            Ok(j) => {
                self.persist_job_model_attribution(&j.id);
                self.evict_provider_if_terminal(&j);
                Ok(j)
            }
            Err(e) => {
                self.remove_provider(job_id);
                self.mark_job_failed_if_active(job_id, &e.to_string());
                Err(e.into())
            }
        }
    }

    pub async fn resume_from_checkpoint(&self, job_id: &str) -> Result<Job> {
        let guard = self.try_acquire_job_guard(job_id)?;
        self.resume_from_checkpoint_with_guard(job_id, guard).await
    }

    pub async fn resume_from_checkpoint_with_guard(
        &self,
        job_id: &str,
        _guard: JobRunGuard,
    ) -> Result<Job> {
        self.ensure_idle_reaper_started();
        let cfg = self.config_snapshot();
        let job = self.storage.get_job(job_id)?;
        let flow = job
            .flow_id
            .as_deref()
            .and_then(|id| self.resolve_compiled_flow(id));
        let provider = {
            let guard = self
                .providers
                .lock()
                .map_err(|_| anyhow::anyhow!("providers lock poisoned"))?;
            guard.get(job_id).cloned()
        };
        let provider = match provider {
            Some(p) => p,
            None => match self.build_runtime_provider(&cfg, ProviderPurpose::ResumeFinish, None) {
                Ok(p) => p,
                Err(e) => {
                    self.mark_job_failed_if_active(job_id, &e.to_string());
                    return Err(e);
                }
            },
        };
        let active_skills = self.match_skills_for_job(&job, flow.as_ref());
        let harness = match self.harness_for_with_skills(&cfg, provider, active_skills) {
            Ok(h) => h,
            Err(e) => {
                if let Ok(mut guard) = self.providers.lock() {
                    guard.remove(job_id);
                }
                self.mark_job_failed_if_active(job_id, &e.to_string());
                return Err(e);
            }
        };
        match llm_gateway::scope_job_id(
            job_id.to_string(),
            harness.resume_from_checkpoint(job_id, flow.as_ref()),
        )
        .await
        {
            Ok(j) => {
                self.persist_job_model_attribution(&j.id);
                if matches!(
                    j.status,
                    JobStatus::Completed
                        | JobStatus::Failed
                        | JobStatus::Cancelled
                        | JobStatus::RolledBack
                ) && let Ok(mut guard) = self.providers.lock()
                {
                    guard.remove(&j.id);
                }
                Ok(j)
            }
            Err(e) => {
                if let Ok(mut guard) = self.providers.lock() {
                    guard.remove(job_id);
                }
                self.mark_job_failed_if_active(job_id, &e.to_string());
                Err(e.into())
            }
        }
    }

    pub fn cancel(&self, job_id: &str) -> Result<Job> {
        let cfg = self.config_snapshot();
        let provider = build_provider(&cfg, ProviderPurpose::ResumeFinish, Some("scripted"))?;
        let harness = self.harness_for(&cfg, provider)?;
        let job = harness.cancel_job(job_id)?;
        self.remove_provider(job_id);
        Ok(job)
    }

    pub async fn retry_job(&self, job_id: &str) -> Result<Job> {
        let guard = self.try_acquire_job_guard(job_id)?;
        self.retry_job_with_guard(job_id, guard).await
    }

    pub async fn retry_job_with_guard(&self, job_id: &str, _guard: JobRunGuard) -> Result<Job> {
        let cfg = self.config_snapshot();
        let job = self.storage.get_job(job_id)?;
        let flow = job
            .flow_id
            .as_deref()
            .and_then(|id| self.resolve_compiled_flow(id));
        // Always evict any stale/exhausted cached provider before rebuilding for retry.
        self.remove_provider(job_id);
        let prompts = Self::extract_real_user_prompts(&job);
        let latest_prompt = prompts
            .last()
            .cloned()
            .unwrap_or_else(|| job.title.clone());
        let purpose = if let Some(ref fl) = flow {
            purpose_for_flow(fl, job.input_path.as_deref(), &job.workspace, &latest_prompt)
        } else if matches!(job.source.as_str(), "chat" | "swarm") {
            ProviderPurpose::Chat {
                prompt: latest_prompt,
            }
        } else {
            ProviderPurpose::ResumeFinish
        };
        let provider = match self.build_runtime_provider(&cfg, purpose, None) {
            Ok(p) => p,
            Err(e) => {
                self.mark_job_failed_if_active(job_id, &e.to_string());
                return Err(e);
            }
        };
        let active_skills = self.match_skills_for_job(&job, flow.as_ref());
        let harness = match self.harness_for_with_skills(&cfg, provider, active_skills) {
            Ok(h) => h,
            Err(e) => {
                self.mark_job_failed_if_active(job_id, &e.to_string());
                return Err(e);
            }
        };
        match llm_gateway::scope_job_id(
            job_id.to_string(),
            harness.retry_job(job_id, flow.as_ref()),
        )
        .await
        {
            Ok(j) => {
                self.persist_job_model_attribution(&j.id);
                self.evict_provider_if_terminal(&j);
                Ok(j)
            }
            Err(e) => {
                self.remove_provider(job_id);
                self.mark_job_failed_if_active(job_id, &e.to_string());
                Err(e.into())
            }
        }
    }

    pub fn assign_task(&self, task_id: &str, assignee: &str) -> Result<()> {
        self.storage.update_task_assignee(task_id, assignee)?;
        Ok(())
    }

    pub fn list_jobs(&self) -> Result<Vec<Job>> {
        Ok(self.storage.list_jobs()?)
    }

    pub fn list_tasks(&self) -> Result<Vec<TaskRecord>> {
        Ok(self.storage.list_all_tasks()?)
    }

    pub fn job_agent_tokens(&self, job_id: &str, job: &Job) -> Vec<AgentTokenUsage> {
        if let Ok(Some(run)) = self.storage.get_swarm_run_by_job(job_id)
            && let Ok(agents) = self.storage.list_swarm_agents(&run.id)
            && !agents.is_empty()
        {
            return agents
                .into_iter()
                .map(|a| AgentTokenUsage {
                    agent_key: a.agent_key,
                    name: a.name,
                    role: a.role.as_str().to_string(),
                    token_in: a.token_in,
                    token_out: a.token_out,
                    total_tokens: a.token_in + a.token_out,
                })
                .collect();
        }
        vec![AgentTokenUsage {
            agent_key: "primary-agent".to_string(),
            name: "Primary Agent".to_string(),
            role: "agent".to_string(),
            token_in: job.token_in,
            token_out: job.token_out,
            total_tokens: job.token_in + job.token_out,
        }]
    }

    fn read_trace_summary_cached(&self, job_id: &str) -> TraceSummary {
        let path = self.paths.traces_dir.join(format!("{job_id}.jsonl"));
        let meta = match fs::metadata(&path) {
            Ok(m) => m,
            Err(_) => return TraceSummary::default(),
        };
        let mtime = meta.modified().ok();
        let len = meta.len();
        if let Ok(mut guard) = self.trace_summary_cache.lock()
            && let Some((c_mtime, c_len, cached)) = guard.get(&job_id.to_string())
            && *c_mtime == mtime
            && *c_len == len
        {
            return cached.clone();
        }
        let summary = read_trace_summary(&path);
        if let Ok(mut guard) = self.trace_summary_cache.lock() {
            guard.insert(job_id.to_string(), (mtime, len, summary.clone()));
        }
        summary
    }

    pub fn job_detail(&self, job_id: &str) -> Result<JobDetailDto> {
        let records = self.storage.get_job_detail_records(job_id)?;
        let job = records.job;
        let steps = records.steps;
        let approvals = records.approvals;
        let tasks = records.tasks;
        let snapshots = records.snapshots;
        let swarm_agents = records.swarm_agents;
        let trace_summary = self.read_trace_summary_cached(job_id);
        let citations = trace_summary.citations;
        let citation_hits = self.retrieve_rag_citations_for_job(
            &job,
            &citations,
            &trace_summary.citation_hits,
            trace_summary.has_persisted_kb_event,
        );
        let previews = hydrate_preview_images(&trace_summary.preview_refs);
        let artifacts = collect_job_artifacts(&job, &snapshots, &[], &swarm_agents);
        let total_tokens = job.token_in + job.token_out;
        let agent_tokens = if !swarm_agents.is_empty() {
            swarm_agents
                .into_iter()
                .map(|a| AgentTokenUsage {
                    agent_key: a.agent_key,
                    name: a.name,
                    role: a.role.as_str().to_string(),
                    token_in: a.token_in,
                    token_out: a.token_out,
                    total_tokens: a.token_in + a.token_out,
                })
                .collect()
        } else {
            vec![AgentTokenUsage {
                agent_key: "primary-agent".to_string(),
                name: "Primary Agent".to_string(),
                role: "agent".to_string(),
                token_in: job.token_in,
                token_out: job.token_out,
                total_tokens: job.token_in + job.token_out,
            }]
        };
        let compaction_count = trace_summary.compaction_count;
        Ok(JobDetailDto {
            job,
            steps,
            approvals,
            tasks,
            snapshots,
            citations,
            citation_hits,
            previews,
            artifacts,
            total_tokens,
            agent_tokens,
            compaction_count,
        })
    }

    pub fn list_job_artifacts(&self, job_id: &str) -> Result<Vec<ArtifactDto>> {
        let job = self.storage.get_job(job_id)?;
        let snapshots = self.storage.list_snapshots(job_id)?;
        let swarm_agents = self
            .storage
            .get_swarm_run_by_job(job_id)
            .ok()
            .flatten()
            .and_then(|run| self.storage.list_swarm_agents(&run.id).ok())
            .unwrap_or_default();
        Ok(collect_job_artifacts(&job, &snapshots, &[], &swarm_agents))
    }

    pub fn read_artifact_preview(&self, file_path: &Path) -> Result<ArtifactPreviewDto> {
        load_artifact_preview(file_path)
    }

    pub fn export_markdown_to_docx(
        &self,
        md_path: &Path,
        output_path: Option<&Path>,
        template_path: Option<&Path>,
    ) -> Result<ArtifactDto> {
        convert_md_artifact_to_docx(md_path, output_path, template_path)
    }

    pub fn reveal_artifact_in_folder(&self, file_path: &Path) -> Result<()> {
        reveal_in_file_manager(file_path)
    }

    pub fn edit_artifact_in_chat(
        &self,
        conversation_id: Option<&str>,
        file_path: &Path,
        instruction: &str,
        llm_override: Option<&str>,
    ) -> Result<String> {
        let (job_id, _guard) = self.edit_artifact_in_chat_for_run(
            conversation_id,
            file_path,
            instruction,
            llm_override,
        )?;
        Ok(job_id)
    }

    pub fn edit_artifact_in_chat_for_run(
        &self,
        conversation_id: Option<&str>,
        file_path: &Path,
        instruction: &str,
        llm_override: Option<&str>,
    ) -> Result<(String, JobRunGuard)> {
        self.ensure_dirs_cached()?;
        let cfg = self.config_snapshot();
        let canon_path = normalize_absolute_path(file_path)?;
        if !canon_path.is_file() {
            anyhow::bail!("Artifact không tồn tại: {}", canon_path.display());
        }
        let canon_str = canon_path.to_string_lossy().to_string();
        let file_name = canon_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("artifact")
            .to_string();
        let (_, _, _, artifact_server) = classify_artifact(&canon_path);

        let trimmed_instr = instruction.trim();
        if trimmed_instr.is_empty() {
            anyhow::bail!("Vui lòng nhập yêu cầu chỉnh sửa artifact.");
        }

        let prompt_text = format!(
            "{trimmed_instr}\n\n[Chỉnh sửa trực tiếp artifact đang mở: {canon_str} ({file_name}). Hãy cập nhật và lưu lại tệp kết quả trong workspace.]"
        );

        let provider = self.build_runtime_provider(
            &cfg,
            ProviderPurpose::Chat {
                prompt: prompt_text.clone(),
            },
            llm_override,
        )?;

        if let Some(conv_id) = conversation_id
            && let Ok(mut job) = self.storage.get_job(conv_id)
            && matches!(job.source.as_str(), "chat" | "swarm")
        {
            let ws_canon = normalize_absolute_path(Path::new(&job.workspace))
                .unwrap_or_else(|_| PathBuf::from(&job.workspace));
            if canon_path.starts_with(&ws_canon) {
                let guard = self.try_acquire_job_guard(conv_id)?;
                Self::ensure_chat_turn_mutable(&job)?;
                let linked_swarm = self.storage.get_swarm_run_by_job(conv_id)?;
                if let Some(ref sw) = linked_swarm
                    && is_swarm_status_active(sw.status)
                {
                    anyhow::bail!(
                        "Phiên Swarm `{}` đang thực thi (`{}`); vui lòng đợi hoàn tất hoặc dừng Swarm trước khi chỉnh sửa artifact.",
                        sw.id,
                        sw.status.as_str()
                    );
                }
                seed_chat_logs_from_job_messages(&self.storage, &job);

                let mut messages: Vec<Message> =
                    serde_json::from_str(&job.messages_json).unwrap_or_default();

                let mut servers: Vec<String> =
                    serde_json::from_str(&job.active_servers_json).unwrap_or_default();
                for s in resolve_edit_artifact_servers(
                    trimmed_instr,
                    &canon_path,
                    artifact_server,
                    &cfg.mcp.servers,
                ) {
                    if !servers.contains(&s) {
                        servers.push(s);
                    }
                }

                if job.source == "swarm" && messages.iter().all(|m| m.role != MessageRole::System) {
                    let swarm_agents = match linked_swarm.as_ref() {
                        Some(sw) => self.storage.list_swarm_agents(&sw.id).unwrap_or_default(),
                        None => Vec::new(),
                    };
                    let allowed_dirs: Vec<PathBuf> = cfg
                        .policy
                        .allowed_read_dirs
                        .iter()
                        .map(PathBuf::from)
                        .collect();
                    let session_handoff = build_cross_session_handoff_context(
                        &self.storage,
                        &self.paths.scratch_dir,
                        &job,
                        linked_swarm.as_ref().map(|s| s.id.as_str()).unwrap_or(""),
                        trimmed_instr,
                    );
                    let coord_prompt = build_swarm_coordinator_system_prompt_with_handoff(
                        &job.workspace,
                        cfg.policy.allow_external_read,
                        &allowed_dirs,
                        &servers,
                        linked_swarm.as_ref(),
                        &swarm_agents,
                        session_handoff.as_deref(),
                    );
                    messages.insert(0, Message::system(coord_prompt));
                }

                messages.push(Message::user(prompt_text.clone()));

                let prompt_history: Vec<String> = messages
                    .iter()
                    .filter(|m| {
                        m.role == MessageRole::User
                            && !Self::is_synthetic_verification_message(&m.content)
                    })
                    .map(|m| m.content.clone())
                    .collect();
                trim_job_system_prompt(&mut messages, &servers, &prompt_history);
                job.input_path = Some(canon_str);
                job.status = JobStatus::Queued;
                job.verify_attempts = 0;
                job.last_error = None;
                job.active_servers_json = serde_json::to_string(&servers)?;
                job.messages_json = serde_json::to_string(&messages)?;
                self.storage.update_job(&job)?;

                if let Some(ref sw) = linked_swarm {
                    let _ = self.storage.append_swarm_message(
                        &sw.id,
                        "user",
                        "orchestrator",
                        SwarmMessageKind::Dispatch,
                        trimmed_instr,
                        Some(&json!({
                            "followup": true,
                            "artifactEdit": true,
                            "conversationId": job.id,
                        })),
                    );
                }

                self.providers
                    .lock()
                    .map_err(|_| anyhow::anyhow!("providers lock poisoned"))?
                    .insert(job.id.clone(), provider);
                return Ok((job.id, guard));
            }
        }

        let ws_root = self.effective_workspaces_dir();
        let ws_canon = if let Some(parent) = canon_path.parent()
            && parent.starts_with(&ws_root)
        {
            parent.to_path_buf()
        } else {
            self.new_job_workspace("chat")?
        };
        let ws_str = ws_canon.to_string_lossy().to_string();

        let servers = resolve_edit_artifact_servers(
            trimmed_instr,
            &canon_path,
            artifact_server,
            &cfg.mcp.servers,
        );

        let title = format!("Sửa {file_name}");
        let harness = self.create_job_harness(&cfg, Arc::clone(&provider));
        let mut job = harness.create_job(CreateJobRequest {
            title,
            source: "chat".to_string(),
            flow: None,
            workspace: ws_str,
            input_path: Some(canon_str),
            tainted: false,
            servers: servers.clone(),
            user_prompt: prompt_text.clone(),
        })?;
        self.trim_persisted_job_system_prompt(&mut job, &servers, &[prompt_text])?;

        self.providers
            .lock()
            .map_err(|_| anyhow::anyhow!("providers lock poisoned"))?
            .insert(job.id.clone(), provider);
        let guard = self.try_acquire_job_guard(&job.id)?;
        Ok((job.id, guard))
    }

    pub fn knowledge_index(&self, dir: &Path) -> Result<usize> {
        Ok(self.knowledge_store.index_dir(dir)?)
    }

    pub fn knowledge_index_tagged(&self, dir: &Path, tag: &str) -> Result<usize> {
        Ok(self.knowledge_store.index_dir_with_tag(dir, tag)?)
    }

    pub fn knowledge_search(&self, query: &str, limit: usize) -> Result<Vec<KnowledgeHit>> {
        Ok(self.knowledge_store.search(query, limit)?)
    }

    pub fn knowledge_search_tagged(
        &self,
        query: &str,
        tag_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<KnowledgeHit>> {
        Ok(self
            .knowledge_store
            .search_with_tag(query, tag_filter, limit)?)
    }

    /// Runs Phase 3 Hybrid RRF search (`chunks_fts` BM25 + `chunks_vec` Cosine KNN)
    /// returning rich [`HybridCitationHit`] records (`file_name`, `file_path`, `app_source`,
    /// `structural_path`, `heading`, `content`, `rrf_score`, `fts_rank`, `vec_rank`).
    pub fn retrieve_rag_citations(
        &self,
        query: &str,
        workspace_id: Option<&str>,
        top_k: usize,
    ) -> Result<Vec<HybridCitationHit>> {
        self.retrieve_rag_citations_filtered(query, workspace_id, top_k, None, None)
    }

    /// Runs Phase 3 Hybrid RRF search with optional `tag_filter` and `source_type_filter`,
    /// excluding `ephemeral_research` unless explicitly requested as `workspace_id`.
    pub fn retrieve_rag_citations_filtered(
        &self,
        query: &str,
        workspace_id: Option<&str>,
        top_k: usize,
        tag_filter: Option<&str>,
        source_type_filter: Option<&str>,
    ) -> Result<Vec<HybridCitationHit>> {
        let mut opts = HybridSearchOptions::new(top_k.clamp(1, 50));
        let ws_clean = workspace_id.map(str::trim).filter(|s| !s.is_empty());
        if let Some(ws) = ws_clean {
            opts = opts.with_workspace(ws);
        } else {
            opts = opts.with_exclude_workspaces(vec![EPHEMERAL_RESEARCH_WORKSPACE_ID.to_string()]);
        }
        if let Some(tag) = tag_filter
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("ALL"))
        {
            opts = opts.with_tag(tag);
        }
        if let Some(st) = source_type_filter
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("ALL"))
        {
            opts = opts.with_source_type(st);
        }
        Ok(self.hybrid_search.search(query, &opts)?)
    }

    fn record_job_citation_hits(&self, job_id: &str, hits: Vec<HybridCitationHit>) {
        if let Ok(mut guard) = self.job_citation_hits.write() {
            guard.insert(job_id.to_string(), hits);
        }
    }

    /// Reconciles persisted `job_created` citation hits with the surviving `<knowledge>` block
    /// right after initial prompt trimming so `job_detail` mirrors what the LLM actually received.
    fn sync_job_citation_hits_after_trim(&self, job: &Job) {
        let summary = self.read_trace_summary_cached(&job.id);
        let messages: Vec<Message> =
            serde_json::from_str(&job.messages_json).unwrap_or_default();
        let sys_content = messages
            .iter()
            .find(|m| m.role == MessageRole::System)
            .map(|m| m.content.as_str())
            .unwrap_or("");
        let kb_section = extract_xml_section(sys_content, "<knowledge>", "</knowledge>");
        let surviving: Vec<HybridCitationHit> = match kb_section {
            Some(kb) if !kb.trim().is_empty() => summary
                .citation_hits
                .into_iter()
                .filter(|hit| kb.contains(&hit.file_name) || kb.contains(&hit.citation()))
                .collect(),
            _ => Vec::new(),
        };
        let citations: Vec<String> = surviving.iter().map(|h| h.citation()).collect();
        self.record_job_citation_hits(&job.id, surviving.clone());
        let _ = agent_harness::trace::append_trace(
            &self.paths.traces_dir,
            &job.id,
            "knowledge_refreshed",
            json!({
                "source": "chat_initial_trim",
                "knowledge_citations": citations,
                "knowledge_citation_hits": surviving,
            }),
        );
    }

    /// On multi-turn `chat_send` follow-ups, re-runs `HybridSearchEngine::search_with_budget`
    /// when the new turn asks a fresh knowledge query (or differs significantly from the
    /// current `<knowledge>` block), refreshes `<knowledge>...</knowledge>`, and persists hits.
    fn refresh_followup_rag_context(
        &self,
        job_id: &str,
        user_text: &str,
        messages: &mut [Message],
    ) {
        let trimmed = user_text.trim();
        if trimmed.is_empty() {
            return;
        }
        let Some(sys) = messages.iter_mut().find(|m| m.role == MessageRole::System) else {
            return;
        };
        let current_kb = extract_xml_section(&sys.content, "<knowledge>", "</knowledge>")
            .map(str::to_string)
            .unwrap_or_default();
        let is_cont = Self::is_continuation_followup(trimmed);
        let should_refresh = !is_cont
            || current_kb.trim().is_empty()
            || !query_overlaps_section(trimmed, &current_kb);
        if !should_refresh {
            return;
        }

        let opts = HybridSearchOptions::new(6)
            .with_exclude_workspaces(vec![EPHEMERAL_RESEARCH_WORKSPACE_ID.to_string()]);
        let Ok(rag_ctx) = self.hybrid_search.search_with_budget(trimmed, &opts, 4_500) else {
            return;
        };
        if rag_ctx.hits.is_empty() || rag_ctx.formatted_context.trim().is_empty() {
            return;
        }

        let mut candidate_sys = sys.content.clone();
        agent_harness::refresh_knowledge_block(&mut candidate_sys, &rag_ctx.formatted_context);
        prune_irrelevant_knowledge_block(&mut candidate_sys, &[trimmed.to_string()]);

        let next_kb = extract_xml_section(&candidate_sys, "<knowledge>", "</knowledge>")
            .map(str::to_string)
            .unwrap_or_default();
        if next_kb.trim().is_empty() {
            return;
        }

        let surviving_hits: Vec<HybridCitationHit> = rag_ctx
            .hits
            .into_iter()
            .filter(|hit| next_kb.contains(&hit.file_name) || next_kb.contains(&hit.citation()))
            .collect();
        let surviving_citations: Vec<String> =
            surviving_hits.iter().map(|h| h.citation()).collect();

        sys.content = candidate_sys;
        self.record_job_citation_hits(job_id, surviving_hits.clone());
        let _ = agent_harness::trace::append_trace(
            &self.paths.traces_dir,
            job_id,
            "knowledge_refreshed",
            json!({
                "source": "chat_followup",
                "knowledge_citations": surviving_citations,
                "knowledge_citation_hits": surviving_hits,
            }),
        );
    }

    /// Surfaces structured RAG citation chips metadata for a job/chat session.
    /// Prefers actual persisted hits (`job_citation_hits` cache -> trace JSONL
    /// `job_created`/`knowledge_refreshed`) and falls back to live search only for
    /// legacy jobs without persisted hits.
    fn retrieve_rag_citations_for_job(
        &self,
        job: &Job,
        trace_citations: &[String],
        trace_hits: &[HybridCitationHit],
        has_persisted_kb_event: bool,
    ) -> Vec<HybridCitationHit> {
        if let Ok(guard) = self.job_citation_hits.read()
            && let Some(hits) = guard.peek(&job.id)
        {
            return hits.clone();
        }
        if !trace_hits.is_empty() {
            let owned = trace_hits.to_vec();
            self.record_job_citation_hits(&job.id, owned.clone());
            return owned;
        }
        // Skip synchronous Hybrid RAG search (and messages_json parsing) during active streaming
        // when there are no trace citations yet; final citations are computed once the turn settles.
        if trace_citations.is_empty()
            && matches!(
                job.status,
                JobStatus::Queued | JobStatus::Planning | JobStatus::Executing | JobStatus::Verifying
            )
        {
            return Vec::new();
        }
        // If trace explicitly recorded empty citations after a knowledge refresh, trust it.
        if trace_citations.is_empty() && has_persisted_kb_event {
            return Vec::new();
        }
        // Check cache before deserializing multi-MB `job.messages_json`.
        let cache_sig = format!(
            "{}:{}:{}\0{}",
            job.updated_at.timestamp_nanos_opt().unwrap_or_default(),
            job.messages_json.len(),
            job.title.len(),
            trace_citations.join("\x1f")
        );
        if let Ok(mut guard) = self.rag_citation_cache.lock()
            && let Some((sig, cached)) = guard.get(&job.id)
            && *sig == cache_sig
        {
            return cached.clone();
        }

        let messages: Vec<Message> =
            serde_json::from_str(&job.messages_json).unwrap_or_default();
        let query = messages
            .iter()
            .rev()
            .find(|m| m.role == MessageRole::User && !m.content.trim().is_empty())
            .map(|m| m.content.trim().to_string())
            .or_else(|| {
                let s = job.title.trim();
                if s.is_empty() {
                    None
                } else {
                    Some(s.to_string())
                }
            });
        let Some(query) = query else {
            return Vec::new();
        };

        let result: Vec<HybridCitationHit> = match self.retrieve_rag_citations(&query, None, 6) {
            Ok(hits) if !hits.is_empty() => {
                let has_trace_citations = !trace_citations.is_empty();
                hits.into_iter()
                    .filter(|hit| {
                        hit.fts_rank.is_some()
                            || (has_trace_citations
                                && trace_citations
                                    .iter()
                                    .any(|c| c.contains(&hit.file_name) || c.contains(&hit.heading)))
                    })
                    .take(5)
                    .collect()
            }
            _ => Vec::new(),
        };

        if let Ok(mut guard) = self.rag_citation_cache.lock() {
            guard.insert(job.id.clone(), (cache_sig, result.clone()));
        }
        result
    }

    /// Registers a watched folder as a workspace in `eaa_knowledge.db` and returns
    /// its initial progress snapshot + discovered supported file count.
    pub fn kb_ensure_watch_workspace(
        &self,
        folder_path: &Path,
        workspace_name: Option<&str>,
    ) -> Result<(KbWorkspaceProgressDto, usize)> {
        if !folder_path.exists() {
            anyhow::bail!("Folder does not exist: {}", folder_path.display());
        }
        let canonical = normalize_absolute_path(folder_path)?;
        let ws_id = workspace_id_for_folder(&canonical);
        let ws_name = workspace_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| default_workspace_name_for_folder(&canonical));
        let ws = self
            .knowledge_store
            .ensure_workspace(&ws_id, &ws_name, Some(&canonical))?;
        let docs = self.knowledge_store.list_documents(Some(&ws.id))?;
        let discovered = count_supported_files(&canonical);
        let dto = build_workspace_progress(&ws, &docs);
        Ok((dto, discovered))
    }

    /// Removes a watched workspace and its indexed documents/chunks/vectors from `eaa_knowledge.db`.
    pub fn kb_remove_watch_folder(&self, workspace_id: &str) -> Result<bool> {
        let trimmed = workspace_id.trim();
        if trimmed.is_empty() {
            anyhow::bail!("workspace_id must not be empty");
        }
        let root_to_remove = self
            .knowledge_store
            .list_workspaces()?
            .into_iter()
            .find(|w| w.id == trimmed)
            .and_then(|w| w.root_path);
        let deleted = self.knowledge_store.delete_workspace(trimmed)?;
        if let Some(root) = root_to_remove {
            let _ = self.update_config(|cfg| {
                cfg.setup.knowledge_dirs.retain(|d| d != &root);
            });
        }
        Ok(deleted)
    }

    /// Lists all workspaces in `eaa_knowledge.db` with per-status document counts and missing CLI apps.
    pub fn kb_list_workspaces(&self) -> Result<Vec<KbWorkspaceProgressDto>> {
        let workspaces = self.knowledge_store.list_workspaces()?;
        let all_docs = self.knowledge_store.list_documents(None)?;
        let mut by_ws: HashMap<&str, Vec<&agent_knowledge::DocumentRecord>> = HashMap::new();
        for doc in &all_docs {
            by_ws.entry(doc.workspace_id.as_str()).or_default().push(doc);
        }
        let mut out = Vec::with_capacity(workspaces.len());
        for ws in &workspaces {
            let docs_owned: Vec<agent_knowledge::DocumentRecord> = by_ws
                .get(ws.id.as_str())
                .map(|list| list.iter().map(|d| (*d).clone()).collect())
                .unwrap_or_default();
            out.push(build_workspace_progress(ws, &docs_owned));
        }
        Ok(out)
    }

    /// Returns detailed indexing progress & pending queue items (all workspaces or a single workspace).
    pub fn kb_get_indexing_progress(
        &self,
        workspace_id: Option<&str>,
    ) -> Result<KbIndexingProgressDto> {
        let ws_opt = workspace_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let docs = self.knowledge_store.list_documents(ws_opt.as_deref())?;
        let queue = self.knowledge_store.list_pending_queue(None)?;
        Ok(build_indexing_progress(ws_opt, &docs, &queue))
    }

    /// Performs an online backup of `eaa_knowledge.db` via [`KnowledgeStorageManager::backup_online`].
    pub fn kb_backup_db(
        &self,
        dest_path: Option<&Path>,
        compacted: bool,
    ) -> Result<BackupReport> {
        let target = match dest_path {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => default_manual_backup_path(&self.paths.kb_backups_dir),
        };
        let mode = if compacted {
            BackupMode::Compacted
        } else {
            BackupMode::Live
        };
        Ok(self.knowledge_storage_manager().backup_online(&target, mode)?)
    }

    /// Exports the full knowledge DB or a single workspace to a portable `.eaa-kb` bundle.
    pub fn kb_export_workspace(
        &self,
        dest_path: &Path,
        workspace_id: Option<&str>,
    ) -> Result<ExportReport> {
        if dest_path.as_os_str().is_empty() {
            anyhow::bail!("dest_path must not be empty");
        }
        let scope = match workspace_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(ws) => ExportScope::Workspace(ws.to_string()),
            None => ExportScope::Full,
        };
        Ok(self
            .knowledge_storage_manager()
            .export_bundle(dest_path, scope)?)
    }

    /// Restores `eaa_knowledge.db` from a `.eaa-kb` bundle.
    /// Enforces `confirmed == true` (Human-in-the-loop server-side guard) and creates a
    /// mandatory pre-restore auto-snapshot before overwriting live data.
    pub fn kb_restore_db(&self, bundle_path: &Path, confirmed: bool) -> Result<RestoreReport> {
        validate_restore_confirmed(confirmed)?;
        if !bundle_path.is_file() {
            anyhow::bail!("Bundle file not found: {}", bundle_path.display());
        }
        Ok(self
            .knowledge_storage_manager()
            .restore_bundle(bundle_path)?)
    }

    /// Merges a `.eaa-kb` bundle into `eaa_knowledge.db` with `blake3_hash` deduplication.
    pub fn kb_merge_bundle(
        &self,
        bundle_path: &Path,
        target_workspace_id: Option<&str>,
    ) -> Result<MergeReport> {
        if !bundle_path.is_file() {
            anyhow::bail!("Bundle file not found: {}", bundle_path.display());
        }
        let target_ws = target_workspace_id
            .map(str::trim)
            .filter(|s| !s.is_empty());
        Ok(self.knowledge_storage_manager().merge_bundle(
            bundle_path,
            target_ws,
            ConflictPolicy::KeepNewer,
        )?)
    }

    pub fn kb_list_documents(&self, filter: &DocumentListFilter) -> Result<KbDocumentListPageDto> {
        let page = self.knowledge_store.list_documents_paginated(filter)?;
        let items = enrich_document_dtos(&self.knowledge_store, page.items)?;
        Ok(KbDocumentListPageDto {
            items,
            total: page.total,
        })
    }

    pub fn kb_get_document_chunks(&self, doc_id: &str) -> Result<Vec<KbChunkDto>> {
        let trimmed = doc_id.trim();
        if trimmed.is_empty() {
            anyhow::bail!("doc_id must not be empty");
        }
        let chunks = self.knowledge_store.list_document_chunks(trimmed)?;
        Ok(chunks.into_iter().map(KbChunkDto::from).collect())
    }

    pub async fn kb_add_file(
        &self,
        file_path: &Path,
        workspace_id: Option<&str>,
        tag: Option<&str>,
    ) -> Result<KbAddFileResultDto> {
        if !file_path.is_file() {
            anyhow::bail!("File not found: {}", file_path.display());
        }
        let canonical = normalize_absolute_path(file_path)?;
        let ws_id = workspace_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_WORKSPACE_ID)
            .to_string();
        if ws_id == DEFAULT_WORKSPACE_ID {
            let _ = self
                .knowledge_store
                .ensure_workspace(DEFAULT_WORKSPACE_ID, "Default", None)?;
        }
        let tag_str = tag
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("SOP")
            .to_string();
        let outcome = self
            .ingestion_worker
            .run_job(agent_knowledge::IngestionJob::new(
                &ws_id, &canonical, &tag_str,
            ))
            .await?;
        Ok(ingest_outcome_to_dto(outcome))
    }

    pub fn kb_add_manual_note(&self, input: ManualKnowledgeInput) -> Result<KbDocumentDto> {
        let ws_id = input.workspace_id.trim();
        if ws_id.is_empty() {
            anyhow::bail!("workspace_id must not be empty");
        }
        if ws_id == DEFAULT_WORKSPACE_ID {
            let _ = self
                .knowledge_store
                .ensure_workspace(DEFAULT_WORKSPACE_ID, "Default", None)?;
        }
        if input.title.trim().is_empty() {
            anyhow::bail!("title must not be empty");
        }
        if input.content.trim().is_empty() {
            anyhow::bail!("content must not be empty");
        }
        let doc = self.knowledge_store.add_manual_knowledge(&input)?;
        enrich_document_dto(&self.knowledge_store, doc)
    }

    pub fn kb_update_document_metadata(
        &self,
        doc_id: &str,
        title: Option<&str>,
        tag: Option<&str>,
        workspace_id: Option<&str>,
    ) -> Result<KbDocumentDto> {
        let trimmed = doc_id.trim();
        if trimmed.is_empty() {
            anyhow::bail!("doc_id must not be empty");
        }
        let doc = self
            .knowledge_store
            .update_document_metadata(trimmed, title, tag, workspace_id)?
            .ok_or_else(|| anyhow::anyhow!("Document not found: {trimmed}"))?;
        enrich_document_dto(&self.knowledge_store, doc)
    }

    pub fn kb_update_document_content(
        &self,
        doc_id: &str,
        content: &str,
        title: Option<&str>,
        tag: Option<&str>,
    ) -> Result<KbDocumentDto> {
        let trimmed = doc_id.trim();
        if trimmed.is_empty() {
            anyhow::bail!("doc_id must not be empty");
        }
        let doc = self
            .knowledge_store
            .update_document_content(trimmed, content, title, tag)?
            .ok_or_else(|| anyhow::anyhow!("Document not found: {trimmed}"))?;
        enrich_document_dto(&self.knowledge_store, doc)
    }

    pub fn kb_update_chunk(
        &self,
        chunk_id: i64,
        heading: Option<&str>,
        content: &str,
    ) -> Result<KbChunkDto> {
        let chunk = self
            .knowledge_store
            .update_chunk_content(chunk_id, heading, content)?
            .ok_or_else(|| anyhow::anyhow!("Chunk not found: {chunk_id}"))?;
        Ok(KbChunkDto::from(chunk))
    }

    pub fn kb_delete_document(&self, doc_id: &str) -> Result<bool> {
        let trimmed = doc_id.trim();
        if trimmed.is_empty() {
            anyhow::bail!("doc_id must not be empty");
        }
        Ok(self.knowledge_store.delete_document(trimmed)?)
    }

    pub fn kb_delete_chunk(&self, chunk_id: i64) -> Result<bool> {
        Ok(self.knowledge_store.delete_chunk(chunk_id)?)
    }

    pub async fn kb_reindex_document(&self, doc_id: &str) -> Result<KbAddFileResultDto> {
        let trimmed = doc_id.trim();
        if trimmed.is_empty() {
            anyhow::bail!("doc_id must not be empty");
        }
        let doc = self
            .knowledge_store
            .get_document(trimmed)?
            .ok_or_else(|| anyhow::anyhow!("Document not found: {trimmed}"))?;
        if doc.file_path.starts_with("manual://") {
            anyhow::bail!(
                "Manual knowledge entry cannot be reindexed from disk; edit its content instead."
            );
        }
        let path = PathBuf::from(&doc.file_path);
        if !path.is_file() {
            anyhow::bail!("Source file not found on disk: {}", path.display());
        }
        let outcome = self
            .ingestion_worker
            .reindex_file(&doc.workspace_id, &path, &doc.tag)
            .await?;
        Ok(ingest_outcome_to_dto(outcome))
    }

    pub async fn kb_retry_failed(&self, workspace_id: Option<&str>) -> Result<usize> {
        let ws_ids: Vec<String> = match workspace_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(ws) => vec![ws.to_string()],
            None => self
                .knowledge_store
                .list_workspaces()?
                .into_iter()
                .map(|w| w.id)
                .collect(),
        };
        let mut retried = 0usize;
        for ws in ws_ids {
            let results = self.ingestion_worker.retry_failed_in_workspace(&ws).await?;
            retried += results.len();
        }
        Ok(retried)
    }

    pub fn kb_rename_workspace(
        &self,
        workspace_id: &str,
        name: &str,
        description: Option<&str>,
    ) -> Result<bool> {
        let ws_id = workspace_id.trim();
        let new_name = name.trim();
        if ws_id.is_empty() {
            anyhow::bail!("workspace_id must not be empty");
        }
        if new_name.is_empty() {
            anyhow::bail!("name must not be empty");
        }
        Ok(self
            .knowledge_store
            .rename_workspace(ws_id, new_name, description)?)
    }

    pub fn kb_get_health(&self) -> Result<KbHealthDto> {
        Ok(KbHealthDto::from(self.knowledge_store.get_kb_health()?))
    }

    pub fn kb_repair_index(&self) -> Result<KbRepairDto> {
        Ok(KbRepairDto::from(self.knowledge_store.repair_kb_index()?))
    }

    /// Indexes a directory into the default workspace via `IngestionWorker` so Office/PDF
    /// documents (`.pdf`, `.docx`, `.xlsx`, `.pptx`) are extracted alongside Markdown/TXT/CSV.
    pub async fn knowledge_index_with_worker(
        &self,
        dir: &Path,
        workspace_id: Option<&str>,
        tag: &str,
    ) -> Result<usize> {
        let ws_id = workspace_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_WORKSPACE_ID);
        if ws_id == DEFAULT_WORKSPACE_ID {
            let _ = self
                .knowledge_store
                .ensure_workspace(DEFAULT_WORKSPACE_ID, "Default", None)?;
        }
        let outcomes = self
            .ingestion_worker
            .ingest_directory(ws_id, dir, tag)
            .await?;
        let mut total_chunks = 0usize;
        for (_, res) in outcomes {
            if let Ok(outcome) = res {
                match outcome {
                    agent_knowledge::IngestOutcome::Indexed { total_chunks: c, .. } => {
                        total_chunks += c;
                    }
                    agent_knowledge::IngestOutcome::Unchanged { chunk_count, .. } => {
                        total_chunks += chunk_count;
                    }
                    _ => {}
                }
            }
        }
        Ok(total_chunks)
    }

    // ---- Visual Flow Designer CRUD & Export/Import ----

    pub fn list_flows(&self) -> Result<Vec<FlowGraph>> {
        Ok(self.flow_store().list_flows()?)
    }

    pub fn get_flow_graph(&self, id: &str) -> Result<Option<FlowGraph>> {
        Ok(self.flow_store().get_graph(id)?)
    }

    pub fn save_flow_graph(&self, graph: &FlowGraph) -> Result<FlowDefinition> {
        Ok(self.flow_store().save_graph(graph)?)
    }

    pub fn delete_flow(&self, id: &str) -> Result<()> {
        self.flow_store().delete_flow(id)?;
        let prefix = format!("{id}::");
        if let Ok(mut map) = self.cron_last_fired.lock() {
            map.retain(|k, _| !k.starts_with(&prefix));
        }
        Ok(())
    }

    pub fn export_flow(&self, id: &str, format: FlowFormat) -> Result<String> {
        let graph = self
            .flow_store()
            .get_graph(id)?
            .with_context(|| format!("flow `{id}` not found"))?;
        Ok(self.flow_store().export_flow(&graph, format)?)
    }

    pub fn import_flow(&self, raw: &str, format: Option<FlowFormat>) -> Result<FlowGraph> {
        let store = self.flow_store();
        let graph = store.import_flow(raw, format)?;
        store.save_graph(&graph)?;
        Ok(graph)
    }

    pub fn convert_job_to_flow(&self, job_id: &str, name: Option<&str>) -> Result<FlowGraph> {
        let job = self.storage.get_job(job_id)?;
        let steps = self.storage.list_steps(job_id)?;
        let graph = flow_graph_from_job(&job, &steps, name);
        let _ = compile_graph(&graph)?;
        self.flow_store().save_graph(&graph)?;
        Ok(graph)
    }

    // ---- External Business MCP Management ----

    pub fn list_business_mcps(&self) -> Vec<BusinessMcpDto> {
        let cfg = self.config_snapshot();
        cfg.mcp
            .servers
            .iter()
            .filter(|(_, s)| s.is_business)
            .map(|(id, s)| self.to_business_dto(id, s))
            .collect()
    }

    fn to_business_dto(&self, id: &str, s: &McpServerConfig) -> BusinessMcpDto {
        let has_secret = s
            .secret_key
            .as_deref()
            .and_then(|k| self.secret_resolver.resolve(k))
            .is_some();
        BusinessMcpDto {
            id: id.to_string(),
            display_name: s.display_name.clone().unwrap_or_else(|| id.to_string()),
            transport: s.transport,
            url: s.url.clone(),
            command: s.command.clone(),
            args: s.args.clone(),
            auth_kind: s.auth_kind,
            auth_header: s.auth_header.clone(),
            has_secret,
            enabled: s.enabled,
            oauth: s.oauth.clone(),
        }
    }

    pub fn save_business_mcp(&self, input: SaveBusinessMcpInput) -> Result<BusinessMcpDto> {
        let id = input.id.trim().to_string();
        if id.is_empty() {
            anyhow::bail!("Business MCP id must not be empty");
        }
        let secret_key = format!("mcp_secret_{id}");
        if let Some(secret) = input
            .secret
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.secret_resolver.set_fallback(&secret_key, secret);
            if let Err(e) = secrets::set_secret(&secret_key, secret) {
                tracing::warn!(key = %secret_key, error = %e, "keychain store failed, kept in memory fallback");
            }
        }

        let new_entry = McpServerConfig {
            transport: input.transport,
            command: input.command.unwrap_or_default(),
            args: input.args.unwrap_or_default(),
            env: BTreeMap::new(),
            url: input.url,
            auth_kind: input.auth_kind,
            auth_header: input.auth_header,
            secret_key: if input.auth_kind == McpAuthKind::None {
                None
            } else {
                Some(secret_key)
            },
            oauth: input.oauth,
            is_business: true,
            display_name: input.display_name,
            enabled: input.enabled,
            call_timeout_secs: None,
        };

        self.update_config(|cfg| {
            cfg.mcp.servers.insert(id.clone(), new_entry.clone());
        })?;

        Ok(self.to_business_dto(&id, &new_entry))
    }

    pub fn delete_business_mcp(&self, id: &str) -> Result<()> {
        let secret_key = format!("mcp_secret_{id}");
        self.secret_resolver.remove_fallback(&secret_key);
        let _ = secrets::delete_secret(&secret_key);
        self.update_config(|cfg| {
            cfg.mcp.servers.remove(id);
        })?;
        Ok(())
    }

    pub async fn test_business_mcp(&self, id: &str) -> Result<Vec<BusinessMcpToolDto>> {
        let cfg = self.config_snapshot();
        let tools = self.mcp_arc().discover_server_tools(id).await?;
        let biz_servers: BTreeSet<String> = cfg
            .mcp
            .servers
            .iter()
            .filter(|(_, c)| c.is_business)
            .map(|(k, _)| k.clone())
            .collect();
        let policy = PolicyEngine::with_business_servers(
            cfg.policy.tool_tiers.clone(),
            BTreeMap::new(),
            biz_servers,
        )
        .with_hitl_level(cfg.policy.hitl_level);

        Ok(tools
            .into_iter()
            .map(|t| {
                let full_name = format!("{id}__{}", t.name);
                let tier = policy.classify(&full_name);
                BusinessMcpToolDto {
                    full_name,
                    name: t.name,
                    description: t.description,
                    tier,
                }
            })
            .collect())
    }

    pub fn set_tool_policy(&self, tool_name: &str, tier: PermissionTier) -> Result<()> {
        self.update_config(|cfg| {
            cfg.policy.tool_tiers.insert(tool_name.to_string(), tier);
        })?;
        Ok(())
    }

    #[cfg(test)]
    pub fn start_demo_business_mcp(&self) -> Result<BusinessMcpDto> {
        let bin = resolve_mock_craft_mcp();
        let token = format!("demo-jira-{}", &Uuid::new_v4().simple().to_string()[..8]);
        let mut child = Command::new(&bin)
            .args([
                "--app",
                "jira",
                "--http-bind",
                "127.0.0.1:0",
                "--api-key",
                &token,
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("failed to spawn demo Business MCP `{bin}`"))?;

        let stdout = child
            .stdout
            .take()
            .context("missing stdout from mock-craft-mcp")?;
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let addr = line
            .trim()
            .strip_prefix("MOCK_MCP_LISTENING=")
            .context("mock-craft-mcp did not report listening port")?
            .to_string();

        self.demo_processes
            .lock()
            .expect("demo processes lock poisoned")
            .push(DemoChild(child));

        self.save_business_mcp(SaveBusinessMcpInput {
            id: "jira".to_string(),
            display_name: Some("Jira Demo (HTTP + Bearer)".to_string()),
            transport: McpTransportKind::StreamableHttp,
            url: Some(format!("http://{addr}/mcp")),
            command: None,
            args: None,
            auth_kind: McpAuthKind::Bearer,
            auth_header: None,
            secret: Some(token),
            enabled: true,
            oauth: None,
        })
    }

    pub async fn load_effective_manifest(&self) -> Result<AppManifest> {
        let cfg = self.config_snapshot();
        if let Some(url) = cfg
            .craft
            .manifest_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let loaded = if url.starts_with("http://")
                || url.starts_with("https://")
                || url.starts_with("file://")
            {
                AppManifest::from_url(url).await
            } else {
                AppManifest::from_file(Path::new(url))
            };
            match loaded {
                Ok(manifest) => return Ok(manifest),
                Err(err) => {
                    tracing::warn!(
                        url = %url,
                        error = %err,
                        "failed to load configured craft.manifest_url; falling back to bundled manifest"
                    );
                }
            }
        }
        Ok(AppManifest::bundled()?)
    }

    pub async fn list_apps(&self) -> Result<Vec<AppStatusDto>> {
        let cfg = self.config_snapshot();
        let allow_host_discovery = cfg.craft.manifest_url.is_none();
        let apps_dir = self.paths.apps_dir.clone();
        let running: BTreeSet<String> =
            self.mcp_arc().running_servers().await.into_iter().collect();
        let cached_releases = self
            .latest_releases
            .read()
            .expect("latest_releases lock poisoned")
            .clone();

        let out = tokio::task::spawn_blocking(move || {
            let installer = CraftInstaller::new(apps_dir);
            let registry = installer.load_registry().unwrap_or_default();
            let manifest = AppManifest::bundled().ok();

            let mut role_apps = BTreeSet::new();
            for pack in role_packs() {
                if cfg.setup.roles.contains(&pack.role) {
                    for a in pack.apps {
                        role_apps.insert(a);
                    }
                }
            }

            let mut all_names = BTreeSet::new();
            for a in CRAFT_APPS {
                all_names.insert((*a).to_string());
            }
            for pack in role_packs() {
                for a in pack.apps {
                    all_names.insert(a);
                }
            }
            if let Some(ref m) = manifest {
                for entry in m.all_entries() {
                    all_names.insert(entry.app.clone());
                }
            }
            for installed_name in registry.apps.keys() {
                all_names.insert(installed_name.clone());
            }

            let mut out = Vec::new();
            for name in all_names {
                let in_roles = role_apps.contains(&name);
                let entry = manifest.as_ref().and_then(|m| m.find_entry(&name));
                let cached = cached_releases.get(&name);
                let inst_opt = registry.apps.get(&name).filter(|i| i.binary_path.exists());

                let display_name = resolve_app_display_name(&name, entry);
                let latest_version = cached
                    .map(|r| r.version.clone())
                    .or_else(|| entry.map(|e| e.version.clone()));
                let repo = cached
                    .and_then(|r| (!r.repo.is_empty()).then(|| r.repo.clone()))
                    .or_else(|| inst_opt.and_then(|i| i.repo.clone()))
                    .or_else(|| entry.and_then(|e| e.repo.clone()));
                let upstream_repo = entry.and_then(|e| e.upstream_repo.clone());
                let release_source = cached
                    .map(|r| r.source_kind.clone())
                    .or_else(|| inst_opt.and_then(|i| i.release_source.clone()));

                if let Some(inst) = inst_opt {
                    let status = if running.contains(&name) {
                        "Running"
                    } else {
                        "Ready"
                    };
                    let update_available = latest_version
                        .as_deref()
                        .is_some_and(|lv| craft_installer::is_newer_version(&inst.version, lv));
                    out.push(AppStatusDto {
                        display_name,
                        name,
                        in_roles,
                        status: status.to_string(),
                        source: "installed".to_string(),
                        version: Some(inst.version.clone()),
                        latest_version,
                        update_available,
                        repo,
                        upstream_repo,
                        release_source,
                    });
                } else if let Some(srv) = cfg.mcp.servers.get(&name)
                    && !srv.is_business
                    && srv.enabled
                    && is_valid_non_mock_server(srv)
                {
                    let status = if running.contains(&name) {
                        "Running"
                    } else {
                        "Ready"
                    };
                    out.push(AppStatusDto {
                        display_name,
                        name,
                        in_roles,
                        status: status.to_string(),
                        source: "configured".to_string(),
                        version: entry.map(|e| e.version.clone()),
                        latest_version,
                        update_available: false,
                        repo,
                        upstream_repo,
                        release_source,
                    });
                } else if (allow_host_discovery || name == "zalo")
                    && installer.discover_local_binary(&name).is_some()
                {
                    let status = if running.contains(&name) {
                        "Running"
                    } else {
                        "Ready"
                    };
                    out.push(AppStatusDto {
                        display_name,
                        name,
                        in_roles,
                        status: status.to_string(),
                        source: "local".to_string(),
                        version: None,
                        latest_version,
                        update_available: false,
                        repo,
                        upstream_repo,
                        release_source: Some("local".to_string()),
                    });
                } else {
                    out.push(AppStatusDto {
                        display_name,
                        name,
                        in_roles,
                        status: "NotInstalled".to_string(),
                        source: "manifest".to_string(),
                        version: entry.map(|e| e.version.clone()),
                        latest_version,
                        update_available: false,
                        repo,
                        upstream_repo,
                        release_source,
                    });
                }
            }
            out
        })
        .await
        .context("list_apps background task failed")?;
        Ok(out)
    }

    async fn finalize_app_install(
        &self,
        installer: &CraftInstaller,
        app: &str,
        installed: &craft_installer::InstalledApp,
        resolved: Option<&ResolvedRelease>,
        entry: Option<&AppManifestEntry>,
    ) -> Result<AppStatusDto> {
        let cfg_snapshot = self.config_snapshot();
        let in_roles = role_packs()
            .into_iter()
            .filter(|p| cfg_snapshot.setup.roles.contains(&p.role))
            .any(|p| p.apps.iter().any(|a| a == app));

        if let Some(rel) = resolved {
            self.latest_releases
                .write()
                .expect("latest_releases lock poisoned")
                .insert(app.to_string(), rel.clone());
            installer.cleanup_old_versions(app, &installed.version);
        }

        if craft_installer::is_artcraft_app_binary(app, &installed.binary_path) {
            let ws_dir = self.effective_workspaces_dir();
            let _ = fs::create_dir_all(&ws_dir);
            let mut read_roots = vec![ws_dir.clone()];
            if crate::config::supports_multi_read_roots(app) {
                for raw_dir in &cfg_snapshot.policy.allowed_read_dirs {
                    let trimmed = raw_dir.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let p = PathBuf::from(trimmed);
                    if p.is_dir() && !read_roots.contains(&p) {
                        read_roots.push(p);
                    }
                }
            }
            let upgraded_args = craft_installer::default_artcraft_mcp_args_with_roots(
                app,
                &installed.binary_path,
                &read_roots,
                &ws_dir,
            );
            if let Ok(mut reg) = installer.load_registry()
                && let Some(reg_entry) = reg.apps.get_mut(app)
                && reg_entry.mcp_args != upgraded_args
            {
                reg_entry.mcp_args = upgraded_args;
                let _ = installer.save_registry(&reg);
            }
        }

        if let Some(mut mcp_cfg) = installer.resolve_mcp_command(app)? {
            if app == "zalo" {
                if let Some(prev) = cfg_snapshot.mcp.servers.get("zalo") {
                    for (k, v) in &prev.env {
                        mcp_cfg.env.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                    if mcp_cfg.url.is_none() {
                        mcp_cfg.url = prev.url.clone();
                    }
                    if mcp_cfg.auth_kind == McpAuthKind::None {
                        mcp_cfg.auth_kind = prev.auth_kind;
                    }
                    if mcp_cfg.auth_header.is_none() {
                        mcp_cfg.auth_header = prev.auth_header.clone();
                    }
                    if mcp_cfg.secret_key.is_none() {
                        mcp_cfg.secret_key = prev.secret_key.clone();
                    }
                }
                crate::paths::configure_zalo_mcp_server(
                    &self.paths.apps_dir,
                    Some(&installed.binary_path),
                    &mut mcp_cfg,
                );
            }
            if let Some(secs) = app_call_timeout_secs(app)
                && mcp_cfg.call_timeout_secs.is_none()
            {
                mcp_cfg.call_timeout_secs = Some(secs);
            }
            self.update_config(|cfg| {
                cfg.mcp.servers.insert(app.to_string(), mcp_cfg);
            })?;
            self.capability_cache.invalidate(app);
            self.invalidate_routing_cache();
            let cfg_after = self.config_snapshot();
            let servers = Self::warmable_stdio_servers(&cfg_after, Some(app));
            self.spawn_background_warmup_for(servers);
        } else {
            self.capability_cache.invalidate(app);
            self.invalidate_routing_cache();
        }

        let latest_version = resolved
            .map(|r| r.version.clone())
            .or_else(|| entry.map(|e| e.version.clone()))
            .or_else(|| Some(installed.version.clone()));
        let update_available = latest_version
            .as_deref()
            .is_some_and(|lv| craft_installer::is_newer_version(&installed.version, lv));
        let repo = resolved
            .and_then(|r| (!r.repo.is_empty()).then(|| r.repo.clone()))
            .or_else(|| installed.repo.clone())
            .or_else(|| entry.and_then(|e| e.repo.clone()));
        let upstream_repo = entry.and_then(|e| e.upstream_repo.clone());
        let release_source = resolved
            .map(|r| r.source_kind.clone())
            .or_else(|| installed.release_source.clone());

        Ok(AppStatusDto {
            name: app.to_string(),
            display_name: resolve_app_display_name(app, entry),
            in_roles,
            status: "Ready".to_string(),
            source: "installed".to_string(),
            version: Some(installed.version.clone()),
            latest_version,
            update_available,
            repo,
            upstream_repo,
            release_source,
        })
    }

    pub async fn install_app(
        &self,
        app: &str,
        manifest_source: Option<&str>,
    ) -> Result<AppStatusDto> {
        self.paths.ensure_dirs()?;
        let installer = CraftInstaller::new(self.paths.apps_dir.clone());

        if let Some(src) = manifest_source.map(str::trim).filter(|s| !s.is_empty()) {
            let mut loaded_manifest: Option<AppManifest> = None;
            let installed = if src.starts_with("http://")
                || src.starts_with("https://")
                || src.starts_with("file://")
            {
                let manifest = AppManifest::from_url(src).await?;
                let inst = installer.install_from_manifest(&manifest, app).await?;
                loaded_manifest = Some(manifest);
                inst
            } else {
                let p = Path::new(src);
                let ext = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_default();
                if ext == "toml" || ext == "json" {
                    let manifest = AppManifest::from_file(p)?;
                    let inst = installer.install_from_manifest(&manifest, app).await?;
                    loaded_manifest = Some(manifest);
                    inst
                } else {
                    let resolved = craft_installer::resolve_cli_sibling(p);
                    let ws_dir = self.effective_workspaces_dir();
                    fs::create_dir_all(&ws_dir)?;
                    let mcp_args = if app == "zalo" {
                        craft_installer::zalo_mcp_args_for_binary(&resolved, &self.paths.apps_dir)
                    } else {
                        craft_installer::default_artcraft_mcp_args(
                            app,
                            &resolved,
                            &ws_dir,
                            &ws_dir,
                        )
                    };
                    installer.register_local_binary(app, &resolved, mcp_args, None)?
                }
            };
            let entry = loaded_manifest.as_ref().and_then(|m| m.find_entry(app));
            return self
                .finalize_app_install(&installer, app, &installed, None, entry)
                .await;
        }

        // Local-first detection: when no explicit custom manifest_url is configured, prefer
        // registering an existing pre-installed binary instead of downloading a duplicate copy.
        let cfg_snapshot = self.config_snapshot();
        let has_custom_manifest_url = cfg_snapshot
            .craft
            .manifest_url
            .as_deref()
            .is_some_and(|u| !u.trim().is_empty());
        if !has_custom_manifest_url
            && let Some(local_bin) = installer.discover_local_binary(app)
        {
            let resolved_bin = craft_installer::resolve_cli_sibling(&local_bin);
            let ws_dir = self.effective_workspaces_dir();
            fs::create_dir_all(&ws_dir)?;
            let mcp_args = if app == "zalo" {
                craft_installer::zalo_mcp_args_for_binary(&resolved_bin, &self.paths.apps_dir)
            } else {
                craft_installer::default_artcraft_mcp_args(
                    app,
                    &resolved_bin,
                    &ws_dir,
                    &ws_dir,
                )
            };
            let installed = installer.register_local_binary(app, &resolved_bin, mcp_args, None)?;
            let manifest = AppManifest::bundled().ok();
            let entry = manifest.as_ref().and_then(|m| m.find_entry(app));
            tracing::info!(
                app = %app,
                binary = %resolved_bin.display(),
                "registered pre-installed local binary instead of downloading duplicate"
            );
            return self
                .finalize_app_install(&installer, app, &installed, None, entry)
                .await;
        }

        let manifest = self.load_effective_manifest().await?;
        let entry = manifest.find_entry(app);
        match installer
            .install_latest_from_manifest(&manifest, app, ChecksumPolicy::AllowUnverified)
            .await
        {
            Ok((installed, resolved)) => {
                self.finalize_app_install(&installer, app, &installed, Some(&resolved), entry)
                    .await
            }
            Err(net_err) => {
                tracing::warn!(
                    app = %app,
                    error = %net_err,
                    "network install failed; checking local binary fallback"
                );
                if let Some(local_bin) = installer.discover_local_binary(app) {
                    let resolved_bin = craft_installer::resolve_cli_sibling(&local_bin);
                    let ws_dir = self.effective_workspaces_dir();
                    fs::create_dir_all(&ws_dir)?;
                    let mcp_args = if app == "zalo" {
                        craft_installer::zalo_mcp_args_for_binary(
                            &resolved_bin,
                            &self.paths.apps_dir,
                        )
                    } else {
                        craft_installer::default_artcraft_mcp_args(
                            app,
                            &resolved_bin,
                            &ws_dir,
                            &ws_dir,
                        )
                    };
                    let installed =
                        installer.register_local_binary(app, &resolved_bin, mcp_args, None)?;
                    self.finalize_app_install(&installer, app, &installed, None, entry)
                        .await
                } else {
                    let display = resolve_app_display_name(app, entry);
                    anyhow::bail!(
                        "Không thể tải {display} từ GitHub/Manifest ({net_err}). Kiểm tra kết nối mạng, cập nhật Manifest URL hoặc chọn file .exe cục bộ."
                    );
                }
            }
        }
    }

    pub async fn check_app_updates(&self) -> Result<AppUpdateSummaryDto> {
        self.paths.ensure_dirs()?;
        let manifest = self.load_effective_manifest().await?;
        let installer = CraftInstaller::new(self.paths.apps_dir.clone());
        let registry = installer.load_registry().unwrap_or_default();

        let mut seen = HashSet::new();
        let mut entries = Vec::new();
        for entry in manifest.all_entries() {
            if seen.insert(entry.app.clone()) {
                entries.push(entry.clone());
            }
        }

        let checked = entries.len();
        let semaphore = Arc::new(tokio::sync::Semaphore::new(6));
        let mut join_set = tokio::task::JoinSet::new();
        for entry in entries {
            let sem = Arc::clone(&semaphore);
            join_set.spawn(async move {
                let _permit = sem.acquire_owned().await.ok();
                let app_name = entry.app.clone();
                let display_name = resolve_app_display_name(&app_name, Some(&entry));
                let res = craft_installer::resolve_latest_release(&entry).await;
                (app_name, display_name, res)
            });
        }

        let mut resolved_map = HashMap::new();
        let mut available = Vec::new();
        let mut up_to_date = 0usize;
        let mut failed = Vec::new();

        while let Some(joined) = join_set.join_next().await {
            match joined {
                Ok((app_name, display_name, Ok(resolved))) => {
                    if let Some(inst) = registry
                        .apps
                        .get(&app_name)
                        .filter(|i| i.binary_path.exists())
                    {
                        let missing_gui = craft_installer::expects_gui_sibling(&app_name)
                            && !installer.is_full_app_installed(&app_name);
                        if craft_installer::is_newer_version(&inst.version, &resolved.version)
                            || missing_gui
                        {
                            available.push(AppUpdateItemDto {
                                app: app_name.clone(),
                                display_name,
                                from_version: Some(inst.version.clone()),
                                to_version: resolved.version.clone(),
                                source: resolved.source_kind.clone(),
                                repo: resolved.repo.clone(),
                            });
                        } else {
                            up_to_date += 1;
                        }
                    }
                    resolved_map.insert(app_name, resolved);
                }
                Ok((app_name, _display_name, Err(err))) => {
                    failed.push(AppUpdateErrorDto {
                        app: app_name,
                        error: err.to_string(),
                    });
                }
                Err(join_err) => {
                    failed.push(AppUpdateErrorDto {
                        app: "unknown".to_string(),
                        error: format!("task join error: {join_err}"),
                    });
                }
            }
        }

        {
            let mut cache = self
                .latest_releases
                .write()
                .expect("latest_releases lock poisoned");
            for (app_name, rel) in resolved_map {
                cache.insert(app_name, rel);
            }
        }

        available.sort_by(|a, b| a.app.cmp(&b.app));
        failed.sort_by(|a, b| a.app.cmp(&b.app));

        Ok(AppUpdateSummaryDto {
            checked,
            updated: Vec::new(),
            available,
            up_to_date,
            failed,
            checked_at: Utc::now().to_rfc3339(),
        })
    }

    pub async fn update_app(&self, app: &str) -> Result<AppStatusDto> {
        self.paths.ensure_dirs()?;
        let installer = CraftInstaller::new(self.paths.apps_dir.clone());
        let manifest = self.load_effective_manifest().await?;
        let entry = manifest
            .find_entry(app)
            .with_context(|| format!("Không tìm thấy ứng dụng `{app}` trong manifest."))?;
        let (installed, resolved) = installer
            .install_latest_from_manifest(&manifest, app, ChecksumPolicy::AllowUnverified)
            .await
            .with_context(|| {
                format!(
                    "Không thể cập nhật {} từ GitHub/Manifest.",
                    resolve_app_display_name(app, Some(entry))
                )
            })?;
        self.finalize_app_install(&installer, app, &installed, Some(&resolved), Some(entry))
            .await
    }

    pub async fn auto_update_installed_apps(&self) -> Result<AppUpdateSummaryDto> {
        let check = self.check_app_updates().await?;
        let mut updated = Vec::new();
        let mut remaining_available = Vec::new();
        let mut failed = check.failed;

        for item in check.available {
            match self.update_app(&item.app).await {
                Ok(dto) => {
                    updated.push(AppUpdateItemDto {
                        app: item.app,
                        display_name: item.display_name,
                        from_version: item.from_version,
                        to_version: dto.version.unwrap_or(item.to_version),
                        source: dto.release_source.unwrap_or(item.source),
                        repo: dto.repo.unwrap_or(item.repo),
                    });
                }
                Err(err) => {
                    failed.push(AppUpdateErrorDto {
                        app: item.app.clone(),
                        error: err.to_string(),
                    });
                    remaining_available.push(item);
                }
            }
        }

        let up_to_date = check.up_to_date + updated.len();
        Ok(AppUpdateSummaryDto {
            checked: check.checked,
            updated,
            available: remaining_available,
            up_to_date,
            failed,
            checked_at: Utc::now().to_rfc3339(),
        })
    }

    pub fn uninstall_app(&self, app: &str) -> Result<()> {
        let installer = CraftInstaller::new(self.paths.apps_dir.clone());
        installer.uninstall(app)?;
        self.capability_cache.invalidate(app);
        self.update_config(|cfg| {
            cfg.mcp.servers.remove(app);
        })?;
        self.invalidate_routing_cache();
        Ok(())
    }
}

fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = path.to_str() {
            if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
                return PathBuf::from(format!(r"\\{rest}"));
            }
            if let Some(rest) = s.strip_prefix(r"\\?\") {
                return PathBuf::from(rest);
            }
        }
    }
    path.to_path_buf()
}

fn repair_plaintext_docx_if_needed(file_path: &Path) -> Result<()> {
    const MAX_REPAIR_BYTES: u64 = 16 * 1024 * 1024;
    let meta = std::fs::metadata(file_path)
        .with_context(|| format!("Không thể đọc metadata của {}", file_path.display()))?;
    if meta.len() > MAX_REPAIR_BYTES {
        return Ok(());
    }
    let bytes = std::fs::read(file_path)
        .with_context(|| format!("Không thể đọc tệp {}", file_path.display()))?;
    if bytes.starts_with(b"PK\x03\x04") {
        return Ok(());
    }
    if let Ok(text) = std::str::from_utf8(&bytes)
        && !text.trim().is_empty()
    {
        let mut opts = agent_harness::md_to_docx::MarkdownToDocxOptions::default();
        if let Some(stem) = file_path.file_stem().and_then(|s| s.to_str()) {
            let cleaned = stem.replace(['_', '-'], " ").trim().to_string();
            if !cleaned.is_empty() {
                opts.title = Some(cleaned);
            }
        }
        tracing::warn!(
            path = %file_path.display(),
            "detected plaintext/Markdown .docx without ZIP/OOXML header; auto-converting in-place before opening"
        );
        agent_harness::md_to_docx::convert_markdown_to_docx(text, file_path, &opts)
            .map_err(|e| anyhow::anyhow!("Không thể chuyển đổi tự động tệp .docx bị lỗi: {e}"))?;
        return Ok(());
    }
    anyhow::bail!(
        "Tệp .docx bị lỗi định dạng (không phải tệp Word OOXML hợp lệ) nên không thể mở bằng WordCraft: {}",
        file_path.display()
    );
}

impl AgentRuntime {
    pub fn open_file_in_craft(&self, file_path: &Path) -> Result<String> {
        if !file_path.exists() {
            anyhow::bail!("Tệp không tồn tại: {}", file_path.display());
        }
        let clean_path = strip_windows_verbatim_prefix(
            &file_path
                .canonicalize()
                .unwrap_or_else(|_| file_path.to_path_buf()),
        );
        let ext = clean_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();

        if ext == "docx" {
            repair_plaintext_docx_if_needed(&clean_path)?;
        }

        let matched_app = match ext.as_str() {
            "docx" | "doc" | "odt" | "rtf" | "md" | "markdown" => Some("word"),
            "xlsx" | "xlsm" | "xlsb" | "xls" | "ods" | "csv" | "tsv" => Some("grid"),
            "deckcraft" | "pptx" | "ppt" | "odp" => Some("deck"),
            "pdf" => Some("pdf"),
            "eml" | "msg" => Some("mail"),
            "note" | "notecraft" => Some("note"),
            "dwg" | "dxf" => Some("cad"),
            "step" | "stp" | "stl" | "igs" | "iges" => Some("solid"),
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "tif" | "tiff" => Some("photo"),
            "svg" | "ai" | "eps" => Some("vector"),
            "figcraft" | "fig" | "sketch" => Some("fig"),
            "mp4" | "mov" | "mkv" | "avi" | "webm" | "srt" | "vtt" => Some("film"),
            _ => None,
        };

        if let Some(app) = matched_app {
            let installer = CraftInstaller::new(self.paths.apps_dir.clone());
            let cfg = self.config_snapshot();
            let reg = installer.load_registry().ok();
            let reg_entry = reg.as_ref().and_then(|r| r.apps.get(app));
            let explicit_gui = reg_entry
                .and_then(|a| a.gui_binary_path.clone())
                .filter(|p| p.is_file());
            let candidate_bin: Option<PathBuf> = reg_entry
                .map(|a| a.binary_path.clone())
                .or_else(|| {
                    cfg.mcp
                        .servers
                        .get(app)
                        .filter(|s| !s.is_business)
                        .map(|s| PathBuf::from(&s.command))
                })
                .or_else(|| installer.discover_local_binary(app));

            if let Some(gui_bin) = explicit_gui
                .or_else(|| candidate_bin.and_then(|bin| craft_installer::resolve_gui_sibling(&bin)))
            {
                let mut cmd = Command::new(&gui_bin);
                if let Some(parent) = gui_bin.parent() {
                    cmd.current_dir(parent);
                }
                cmd.arg(&clean_path).spawn().with_context(|| {
                    format!("Không thể khởi chạy {}", gui_bin.display())
                })?;
                return Ok(app_display_name(app).to_string());
            }
        }

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            Command::new("cmd")
                .args(["/C", "start", ""])
                .arg(&clean_path)
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()?;
        }
        #[cfg(target_os = "macos")]
        {
            Command::new("open").arg(&clean_path).spawn()?;
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            Command::new("xdg-open").arg(&clean_path).spawn()?;
        }
        Ok("Hệ thống mặc định".to_string())
    }

    pub fn launch_craft_app(&self, app: &str) -> Result<String> {
        let normalized = app.trim().to_ascii_lowercase();
        let bundled = AppManifest::bundled().ok();
        let entry = bundled.as_ref().and_then(|m| m.find_entry(&normalized));
        let display_name = resolve_app_display_name(&normalized, entry);
        let installer = CraftInstaller::new(self.paths.apps_dir.clone());
        let cfg = self.config_snapshot();
        let reg = installer.load_registry().ok();
        let reg_entry = reg
            .as_ref()
            .and_then(|r| r.apps.get(&normalized))
            .filter(|a| a.binary_path.exists());
        let explicit_gui = reg_entry
            .and_then(|a| a.gui_binary_path.clone())
            .filter(|p| p.is_file());
        let candidate_bin: Option<PathBuf> = if normalized == "zalo" {
            let preferred = installer.discover_local_binary("zalo");
            let reg_bin = reg_entry.map(|a| a.binary_path.clone());
            match (preferred, reg_bin) {
                (Some(pref), Some(reg_p)) => {
                    let reg_has_session = reg_p
                        .parent()
                        .is_some_and(craft_installer::has_zalo_session_data);
                    let pref_has_session = pref
                        .parent()
                        .is_some_and(craft_installer::has_zalo_session_data);
                    if pref_has_session && !reg_has_session {
                        Some(pref)
                    } else {
                        Some(reg_p)
                    }
                }
                (Some(pref), None) => Some(pref),
                (None, Some(reg_p)) => Some(reg_p),
                (None, None) => cfg
                    .mcp
                    .servers
                    .get(&normalized)
                    .filter(|s| !s.is_business && is_valid_non_mock_server(s))
                    .map(|s| PathBuf::from(&s.command))
                    .filter(|p| p.exists()),
            }
        } else {
            reg_entry
                .map(|a| a.binary_path.clone())
                .or_else(|| {
                    cfg.mcp
                        .servers
                        .get(&normalized)
                        .filter(|s| !s.is_business && is_valid_non_mock_server(s))
                        .map(|s| PathBuf::from(&s.command))
                        .filter(|p| p.exists())
                })
                .or_else(|| installer.discover_local_binary(&normalized))
        };

        let Some(bin) = candidate_bin else {
            anyhow::bail!(
                "Ứng dụng {display_name} chưa được cài đặt. Hãy cài đặt trong Cài đặt → Craft Apps."
            );
        };

        let Some(gui_bin) = (if normalized == "zalo" {
            craft_installer::resolve_gui_sibling(&bin)
        } else {
            explicit_gui.or_else(|| craft_installer::resolve_gui_sibling(&bin))
        }) else {
            anyhow::bail!(
                "Ứng dụng {display_name} hiện chỉ có bản CLI (chưa có giao diện desktop để mở trực tiếp)."
            );
        };

        let mut cmd = Command::new(&gui_bin);
        if let Some(parent) = gui_bin.parent() {
            cmd.current_dir(parent);
        }
        if normalized == "zalo" {
            cmd.arg("--gui");
        } else if normalized == "cad" {
            let control_port = std::env::var("CADCRAFT_CONTROL_PORT")
                .ok()
                .and_then(|raw| raw.trim().parse::<u16>().ok())
                .filter(|&p| p > 0)
                .or_else(|| {
                    let default_port = craft_installer::CADCRAFT_DEFAULT_CONTROL_PORT;
                    std::net::TcpListener::bind(("127.0.0.1", default_port))
                        .ok()
                        .map(|_| default_port)
                });
            cmd.args(craft_installer::cadcraft_gui_launch_args(control_port));
            let has_fontfallback = std::env::var("CADCRAFT_FONTFALLBACK")
                .ok()
                .is_some_and(|v| !v.trim().is_empty());
            if !has_fontfallback {
                cmd.env(
                    "CADCRAFT_FONTFALLBACK",
                    craft_installer::CADCRAFT_DEFAULT_FONT_FALLBACK,
                );
            }
        }
        cmd.spawn().with_context(|| {
            format!("Không thể khởi chạy {display_name} ({})", gui_bin.display())
        })?;

        Ok(display_name)
    }

    pub fn seed_role_knowledge(&self, roles: &[Role]) -> Result<usize> {
        let mut total_chunks = 0usize;
        let mut indexed_dirs: BTreeSet<PathBuf> = BTreeSet::new();
        let base = self.paths.root.join("knowledge_templates");
        let mut packs_seen: Vec<Role> = Vec::new();
        for &r in roles {
            if !packs_seen.contains(&r) {
                packs_seen.push(r);
            }
        }

        for role in packs_seen {
            let rslug = role_slug(role);
            let mut by_tag: BTreeMap<&'static str, PathBuf> = BTreeMap::new();
            for tpl in templates_for_role(role) {
                let tag_dir = base.join(rslug).join(tag_slug(tpl.tag));
                fs::create_dir_all(&tag_dir)?;
                let file_path = tag_dir.join(tpl.file);
                fs::write(&file_path, tpl.content)?;
                by_tag.insert(tpl.tag, tag_dir);
            }
            for (tag, dir) in by_tag {
                if indexed_dirs.insert(dir.clone()) {
                    total_chunks += self.knowledge_index_tagged(&dir, tag)?;
                }
            }
        }

        Ok(total_chunks)
    }

    pub async fn install_role_apps(&self, roles: &[Role]) -> Result<Vec<AppStatusDto>> {
        let packs = role_packs();
        let mut needed: BTreeSet<String> = BTreeSet::new();
        for role in roles {
            if let Some(pack) = packs.iter().find(|p| p.role == *role) {
                for app in &pack.apps {
                    needed.insert(app.clone());
                }
            }
        }

        let current = self.list_apps().await?;
        for app in needed {
            let already_ready = current
                .iter()
                .find(|a| a.name == app)
                .is_some_and(|a| a.status == "Ready" || a.status == "Running");
            if !already_ready
                && let Err(e) = self.install_app(&app, None).await
            {
                tracing::warn!(app = %app, error = %e, "auto-install for role app skipped");
            }
        }

        self.list_apps().await
    }
}

fn resolve_app_display_name(app: &str, entry: Option<&AppManifestEntry>) -> String {
    if let Some(dn) = entry
        .and_then(|e| e.display_name.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return dn.to_string();
    }
    let fallback = app_display_name(app);
    if fallback != "Craft App" {
        fallback.to_string()
    } else {
        app.to_string()
    }
}

fn is_valid_non_mock_server(srv: &McpServerConfig) -> bool {
    let p = Path::new(&srv.command);
    let is_mock_stem = p
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.eq_ignore_ascii_case("mock-craft-mcp"))
        .unwrap_or(false);
    if is_mock_stem {
        return false;
    }
    !p.is_absolute() || p.exists()
}

const MAX_STAGED_DIR_DEPTH: usize = 4;
const MAX_STAGED_DIR_FILES: usize = 64;

fn is_stageable_external_path(p: &Path) -> bool {
    p.is_absolute() && p.parent().is_some() && (p.is_file() || p.is_dir())
}

pub fn extract_external_file_path_from_prompt(prompt: &str) -> Option<PathBuf> {
    for quote in ['"', '\''] {
        let mut rest = prompt;
        while let Some(start) = rest.find(quote) {
            let after = &rest[start + 1..];
            let Some(end) = after.find(quote) else {
                break;
            };
            let cand = after[..end].trim();
            if !cand.is_empty() {
                let p = Path::new(cand);
                if is_stageable_external_path(p) {
                    return Some(p.to_path_buf());
                }
            }
            rest = &after[end + 1..];
        }
    }
    for tok in prompt.split_whitespace() {
        let cleaned = tok.trim_matches(|c: char| matches!(c, ',' | ';' | ')' | '(' | '`' | '"' | '\''));
        if cleaned.len() >= 4 {
            let p = Path::new(cleaned);
            if is_stageable_external_path(p) {
                return Some(p.to_path_buf());
            }
        }
    }
    None
}

fn should_skip_staged_entry_name(name: &str, is_dir: bool) -> bool {
    if name.starts_with('.') || name.starts_with("~$") {
        return true;
    }
    if is_dir {
        matches!(
            name,
            "node_modules" | "target" | "__pycache__" | ".git" | ".venv" | "venv"
        )
    } else {
        matches!(
            name.to_ascii_lowercase().as_str(),
            "thumbs.db" | "desktop.ini" | ".ds_store"
        )
    }
}

fn copy_dir_bounded_recursive(
    src_dir: &Path,
    dest_dir: &Path,
    depth: usize,
    max_total_bytes: u64,
    files_copied: &mut usize,
    bytes_copied: &mut u64,
) -> Result<()> {
    if depth > MAX_STAGED_DIR_DEPTH || *files_copied >= MAX_STAGED_DIR_FILES {
        return Ok(());
    }
    let mut entries: Vec<_> = fs::read_dir(src_dir)?.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        if *files_copied >= MAX_STAGED_DIR_FILES {
            break;
        }
        let file_name = entry.file_name();
        let name_str = file_name.to_string_lossy();
        let src_path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&src_path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if should_skip_staged_entry_name(&name_str, true) || depth >= MAX_STAGED_DIR_DEPTH {
                continue;
            }
            let sub_dest = dest_dir.join(&file_name);
            copy_dir_bounded_recursive(
                &src_path,
                &sub_dest,
                depth + 1,
                max_total_bytes,
                files_copied,
                bytes_copied,
            )?;
        } else if meta.is_file() {
            if should_skip_staged_entry_name(&name_str, false) {
                continue;
            }
            let file_size = meta.len();
            if bytes_copied.saturating_add(file_size) > max_total_bytes {
                tracing::warn!(
                    path = %src_path.display(),
                    file_size,
                    max_total_bytes,
                    "skipping oversized file during bounded directory staging"
                );
                continue;
            }
            fs::create_dir_all(dest_dir)?;
            let dest_file = dest_dir.join(&file_name);
            fs::copy(&src_path, &dest_file)?;
            *files_copied += 1;
            *bytes_copied = bytes_copied.saturating_add(file_size);
        }
    }
    Ok(())
}

pub fn stage_input_file_if_external(
    input_path: &Path,
    workspace: &Path,
    workspaces_root: &Path,
    cfg: &AppConfig,
    explicit_attachment: bool,
) -> Result<Option<PathBuf>> {
    if !input_path.is_file() && !input_path.is_dir() {
        return Ok(None);
    }
    let canon_src = normalize_absolute_path(input_path)?;
    if canon_src.parent().is_none() {
        return Ok(None);
    }
    let canon_ws_root =
        normalize_absolute_path(workspaces_root).unwrap_or_else(|_| workspaces_root.to_path_buf());
    let canon_ws = normalize_absolute_path(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    if canon_src.starts_with(&canon_ws_root)
        || canon_src.starts_with(&canon_ws)
        || canon_ws.starts_with(&canon_src)
        || canon_ws_root.starts_with(&canon_src)
    {
        return Ok(None);
    }

    let allowed = if explicit_attachment {
        true
    } else if !cfg.policy.allow_external_read {
        false
    } else if cfg.policy.allowed_read_dirs.is_empty() {
        true
    } else {
        cfg.policy.allowed_read_dirs.iter().any(|dir| {
            normalize_absolute_path(Path::new(dir))
                .is_ok_and(|allowed_dir| canon_src.starts_with(&allowed_dir))
        })
    };
    if !allowed {
        return Ok(None);
    }

    let max_bytes = (cfg.harness.max_read_file_bytes as u64).max(128 * 1024 * 1024);
    if canon_src.is_dir() {
        let inputs_dir = canon_ws.join("inputs");
        fs::create_dir_all(&inputs_dir)?;
        let dir_name = canon_src
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("input_dir");
        let mut dest_dir = inputs_dir.join(dir_name);
        if dest_dir.exists() {
            let short_id = &Uuid::new_v4().to_string()[..6];
            dest_dir = inputs_dir.join(format!("{dir_name}_{short_id}"));
        }
        let mut files_copied = 0usize;
        let mut bytes_copied = 0u64;
        copy_dir_bounded_recursive(
            &canon_src,
            &dest_dir,
            0,
            max_bytes,
            &mut files_copied,
            &mut bytes_copied,
        )?;
        if files_copied == 0 {
            let _ = fs::remove_dir_all(&dest_dir);
            return Ok(None);
        }
        return Ok(Some(normalize_absolute_path(&dest_dir)?));
    }

    let file_size = fs::metadata(&canon_src)?.len();
    if file_size > max_bytes {
        anyhow::bail!(
            "Tệp nguồn `{}` ({} bytes) vượt quá giới hạn cho phép ({} bytes).",
            canon_src.display(),
            file_size,
            max_bytes
        );
    }

    let inputs_dir = canon_ws.join("inputs");
    fs::create_dir_all(&inputs_dir)?;
    let file_name = canon_src
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("input_file");
    let mut dest = inputs_dir.join(file_name);
    if dest.exists() {
        let stem = Path::new(file_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("input");
        let ext = Path::new(file_name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("");
        let short_id = &Uuid::new_v4().to_string()[..6];
        let unique_name = if ext.is_empty() {
            format!("{stem}_{short_id}")
        } else {
            format!("{stem}_{short_id}.{ext}")
        };
        dest = inputs_dir.join(unique_name);
    }
    fs::copy(&canon_src, &dest)?;
    Ok(Some(normalize_absolute_path(&dest)?))
}

pub fn read_compaction_count_from_trace(traces_dir: &Path, job_id: &str) -> usize {
    let path = traces_dir.join(format!("{job_id}.jsonl"));
    let Ok(file) = fs::File::open(path) else {
        return 0;
    };
    let reader = BufReader::new(file);
    let mut count = 0usize;
    for line in reader.lines() {
        let Ok(line) = line else {
            continue;
        };
        if !line.contains("context_compacted") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if v.get("event").and_then(|e| e.as_str()) == Some("context_compacted") {
            count += 1;
        }
    }
    count
}

fn read_trace_summary(path: &Path) -> TraceSummary {
    let Ok(file) = fs::File::open(path) else {
        return TraceSummary::default();
    };
    let reader = BufReader::new(file);
    let mut summary = TraceSummary::default();
    let mut preview_batches: Vec<Vec<(String, String)>> = Vec::new();
    for line in reader.lines() {
        let Ok(line) = line else {
            continue;
        };
        let has_compacted = line.contains("context_compacted");
        let has_created = line.contains("job_created");
        let has_kb_refreshed = line.contains("knowledge_refreshed");
        let has_preview = line.contains("visual_preview_rendered");
        if line.contains("\"knowledge_citation_hits\"") {
            summary.has_persisted_kb_event = true;
        }
        if !has_compacted && !has_created && !has_kb_refreshed && !has_preview {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match v.get("event").and_then(|e| e.as_str()) {
            Some("context_compacted") => {
                summary.compaction_count += 1;
            }
            Some("job_created") if summary.citations.is_empty() && summary.citation_hits.is_empty() => {
                if let Some(arr) = v
                    .get("data")
                    .and_then(|d| d.get("knowledge_citations"))
                    .and_then(|c| c.as_array())
                {
                    summary.citations = arr
                        .iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect();
                }
                if let Some(hits_val) = v.get("data").and_then(|d| d.get("knowledge_citation_hits"))
                    && let Ok(hits) =
                        serde_json::from_value::<Vec<HybridCitationHit>>(hits_val.clone())
                {
                    summary.citation_hits = hits;
                }
            }
            Some("knowledge_refreshed") => {
                if let Some(arr) = v
                    .get("data")
                    .and_then(|d| d.get("knowledge_citations"))
                    .and_then(|c| c.as_array())
                {
                    summary.citations = arr
                        .iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect();
                }
                if let Some(hits_val) = v.get("data").and_then(|d| d.get("knowledge_citation_hits"))
                    && let Ok(hits) =
                        serde_json::from_value::<Vec<HybridCitationHit>>(hits_val.clone())
                {
                    summary.citation_hits = hits;
                }
            }
            Some("visual_preview_rendered") => {
                if let Some(arr) = v
                    .get("data")
                    .and_then(|d| d.get("previews"))
                    .and_then(|p| p.as_array())
                {
                    let mut batch_refs = Vec::new();
                    for item in arr {
                        let Some(src) = item.get("sourcePath").and_then(|s| s.as_str()) else {
                            continue;
                        };
                        let Some(png_p) = item.get("pngPath").and_then(|s| s.as_str()) else {
                            continue;
                        };
                        batch_refs.push((src.to_string(), png_p.to_string()));
                    }
                    if !batch_refs.is_empty() {
                        preview_batches.push(batch_refs);
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(batch_refs) = preview_batches.into_iter().rev().next() {
        summary.preview_refs = batch_refs
            .into_iter()
            .take(MAX_TRACE_PREVIEW_REFS)
            .collect();
    }
    summary
}

fn hydrate_preview_images(preview_refs: &[(String, String)]) -> Vec<PreviewImageDto> {
    let mut batch = Vec::with_capacity(preview_refs.len());
    for (src, png_p) in preview_refs {
        if let Some(bytes) = read_bounded_preview_png(Path::new(png_p)) {
            let b64 = BASE64.encode(bytes);
            batch.push(PreviewImageDto {
                file_path: src.clone(),
                png_path: png_p.clone(),
                data_url: format!("data:image/png;base64,{b64}"),
            });
        }
    }
    batch
}

fn stream_hash_and_copy_file(src: &Path, rev_dest: &Path, cur_dest: &Path) -> Result<(String, u64)> {
    let file = fs::File::open(src)?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    let hash = hasher.finalize().to_hex().to_string();
    fs::copy(src, rev_dest)?;
    fs::copy(src, cur_dest)?;
    Ok((hash, total))
}

fn extract_xml_section<'a>(content: &'a str, open_tag: &str, close_tag: &str) -> Option<&'a str> {
    let start = content.find(open_tag)? + open_tag.len();
    let rel_end = content[start..].find(close_tag)?;
    Some(&content[start..start + rel_end])
}

fn query_overlaps_section(query: &str, section: &str) -> bool {
    let section_folded = fold_vietnamese_ascii(section);
    let mut query_terms: HashSet<String> = HashSet::new();
    for tok in fold_vietnamese_ascii(query).split(|c: char| !c.is_alphanumeric()) {
        if tok.len() >= 3 {
            query_terms.insert(tok.to_string());
        }
    }
    if query_terms.is_empty() {
        return true;
    }
    let matched = query_terms
        .iter()
        .filter(|t| section_folded.contains(t.as_str()))
        .count();
    matched * 2 >= query_terms.len()
}

fn strip_xml_tag_block(content: &mut String, open_tag: &str, close_tag: &str) {
    while let Some(start) = content.find(open_tag) {
        let Some(rel_end) = content[start..].find(close_tag) else {
            break;
        };
        let end = start + rel_end + close_tag.len();
        content.replace_range(start..end, "");
    }
}

fn strip_ephemeral_user_turn_blocks(content: &mut String) {
    strip_xml_tag_block(content, "<request_plan>", "</request_plan>");
    strip_xml_tag_block(content, "<workspace_files>", "</workspace_files>");
    let trimmed = content.trim();
    if trimmed.len() != content.len() {
        *content = trimmed.to_string();
    }
}

const MAX_SYSTEM_KNOWLEDGE_CHARS: usize = 2_500;

impl AgentRuntime {
    fn trim_persisted_job_system_prompt(
        &self,
        job: &mut Job,
        active_servers: &[String],
        user_prompts: &[String],
    ) -> Result<()> {
        let mut messages: Vec<Message> = match serde_json::from_str(&job.messages_json) {
            Ok(m) => m,
            Err(_) => return Ok(()),
        };
        if trim_job_system_prompt(&mut messages, active_servers, user_prompts) {
            job.messages_json = serde_json::to_string(&messages)?;
            self.storage.update_job(job)?;
        }
        Ok(())
    }
}

fn build_single_agent_followup_handoff_block(
    storage: &Storage,
    paths: &DataPaths,
    job: &Job,
    current_prompt: &str,
) -> Option<String> {
    let latest_pkt: Option<agent_types::SessionHandoffPacket> = storage
        .list_task_checkpoints(&job.id)
        .ok()
        .and_then(|all| {
            all.into_iter().rev().find_map(|cp| {
                let raw = cp.handoff_state_json?;
                serde_json::from_str::<agent_types::SessionHandoffPacket>(&raw).ok()
            })
        });
    let ext_state =
        agent_harness::handoff::ExternalizedStateArtifact::load_from_scratch(&paths.scratch_dir, &job.id);
    let compaction_count = read_compaction_count_from_trace(&paths.traces_dir, &job.id);
    let prior_messages: Vec<Message> = serde_json::from_str(&job.messages_json).unwrap_or_default();
    let prior_assistant_turns = prior_messages
        .iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .count() as i64;
    let has_prior_turn = job.step_count > 0 || prior_assistant_turns > 0;

    if latest_pkt.is_none() && ext_state.is_none() && compaction_count == 0 && !has_prior_turn {
        return None;
    }

    let mut packet = latest_pkt.unwrap_or_else(|| agent_types::SessionHandoffPacket {
        job_id: job.id.clone(),
        swarm_id: String::new(),
        session_turn: prior_assistant_turns.max(1),
        round: job.verify_attempts as i64,
        wave_index: None,
        goal: current_prompt.trim().to_string(),
        completed_subtasks: Vec::new(),
        pending_subtasks: Vec::new(),
        verified_artifacts: Vec::new(),
        unresolved_findings: Vec::new(),
        evaluation_score: None,
        summary: String::new(),
    });
    if packet.goal.trim().is_empty() {
        packet.goal = current_prompt.trim().to_string();
    }
    packet.session_turn = packet.session_turn.max(prior_assistant_turns).max(1);

    let mut candidate_paths = packet.verified_artifacts.clone();
    if let Some(ref ext) = ext_state {
        for sf in &ext.saved_files {
            if sf.size_bytes > 0 {
                candidate_paths.push(sf.path.clone());
            }
        }
        for item in &ext.checklist.completed {
            if !item.trim().is_empty() && !packet.completed_subtasks.contains(item) {
                packet.completed_subtasks.push(item.clone());
            }
        }
        for item in &ext.checklist.pending {
            if !item.trim().is_empty() && !packet.pending_subtasks.contains(item) {
                packet.pending_subtasks.push(item.clone());
            }
        }
    }
    if let Ok(snaps) = storage.list_snapshots(&job.id) {
        for snap in snaps {
            candidate_paths.push(snap.file_path);
        }
    }
    packet.verified_artifacts = agent_harness::collect_verified_session_artifacts(
        Path::new(&job.workspace),
        &candidate_paths,
        24,
    );

    if let Some(ref err) = job.last_error
        && !err.trim().is_empty()
    {
        let err_str = err.trim().to_string();
        if !packet.unresolved_findings.contains(&err_str) {
            packet.unresolved_findings.push(err_str);
        }
    }
    if compaction_count > 0 && !packet.summary.contains("compactions=") {
        if !packet.summary.is_empty() {
            packet.summary.push_str(" | ");
        }
        packet.summary.push_str(&format!("compactions={compaction_count}"));
    }
    if packet.summary.trim().is_empty() {
        packet.summary = format!(
            "status={} | step={} | turn={}",
            job.status.as_str(),
            job.step_count,
            packet.session_turn
        );
    }

    let formatted = agent_harness::handoff::format_session_handoff_prompt(&packet, 2_400);
    if formatted.is_empty() {
        None
    } else {
        Some(formatted)
    }
}

fn trim_job_system_prompt(
    messages: &mut [Message],
    active_servers: &[String],
    user_prompts: &[String],
) -> bool {
    let Some(sys) = messages.iter_mut().find(|m| m.role == MessageRole::System) else {
        return false;
    };
    let before = sys.content.clone();
    refresh_ecosystem_section_in_system_prompt(&mut sys.content, active_servers);
    prune_irrelevant_knowledge_block(&mut sys.content, user_prompts);
    sys.content != before
}

fn format_request_plan_context(plan: &RequestPlan) -> Option<String> {
    if plan.steps.len() <= 1 {
        return None;
    }
    let mut lines = Vec::with_capacity(plan.steps.len() + 2);
    lines.push("<request_plan>".to_string());
    for step in &plan.steps {
        let srv_label = if step.servers.is_empty() {
            "text".to_string()
        } else {
            step.servers.join(",")
        };
        let dep = if step.depends_on_prev {
            " (depends on previous step)"
        } else {
            ""
        };
        lines.push(format!(
            "{}. [{}] {}{}",
            step.index, srv_label, step.objective, dep
        ));
    }
    lines.push("</request_plan>".to_string());
    Some(lines.join("\n"))
}

fn format_workspace_files_hint(workspace: &Path) -> Option<String> {
    if !workspace.is_dir() {
        return None;
    }
    fn collect_files(
        root: &Path,
        dir: &Path,
        depth: usize,
        out: &mut Vec<(std::time::SystemTime, String)>,
    ) {
        if depth > 3 {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            if p.is_file() {
                let rel = p
                    .strip_prefix(root)
                    .ok()
                    .map(|r| r.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_else(|| name.to_string());
                let mtime = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                out.push((mtime, rel));
            } else if p.is_dir() && depth < 3 {
                collect_files(root, &p, depth + 1, out);
            }
        }
    }

    let mut files = Vec::new();
    collect_files(workspace, workspace, 0, &mut files);
    if files.is_empty() {
        return None;
    }
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    const MAX_LISTED: usize = 12;
    let total = files.len();
    let shown: Vec<String> = files
        .into_iter()
        .take(MAX_LISTED)
        .map(|(_, rel)| rel)
        .collect();
    if total > MAX_LISTED {
        Some(format!(
            "<workspace_files>{} (+{} more)</workspace_files>",
            shown.join(", "),
            total - MAX_LISTED
        ))
    } else {
        Some(format!("<workspace_files>{}</workspace_files>", shown.join(", ")))
    }
}

fn refresh_ecosystem_section_in_system_prompt(sys_content: &mut String, active_servers: &[String]) {
    const INTRO: &str = "You interact with desktop applications through MCP tools named `<server>__<tool>`:\n";
    const RULES: &str = "\n\nRules for using ArtCraft tools:";
    let Some(intro_idx) = sys_content.find(INTRO) else {
        return;
    };
    let body_start = intro_idx + INTRO.len();
    let Some(rel_rules) = sys_content[body_start..].find(RULES) else {
        return;
    };
    let body_end = body_start + rel_rules;

    let real_mcp_servers: Vec<String> = active_servers
        .iter()
        .filter(|s| s.as_str() != BUILTIN_WORKSPACE_SERVER)
        .cloned()
        .collect();

    let replacement = if active_servers.is_empty() {
        "- Direct text mode: answer the user directly without invoking desktop MCP apps.".to_string()
    } else if real_mcp_servers.is_empty() {
        "- Builtin Workspace Tools (`file__*`, `image__render_svg`, `doc__extract_text`): create/read/edit text, HTML, JSON, CSV, SVG, PNG images, and Office documents directly in the job workspace.".to_string()
    } else {
        app_guides::build_active_ecosystem_overview(&real_mcp_servers)
    };
    if sys_content[body_start..body_end] != replacement {
        sys_content.replace_range(body_start..body_end, &replacement);
    }

    // If no external MCP servers are active on this turn, strip any stale <app_playbooks>
    // block carried over from an earlier turn so unrelated app guides don't bloat the prompt.
    // Match the line-delimited XML section ("\n<app_playbooks>\n") so inline prose references
    // like ``Follow `<server_instructions>` and `<app_playbooks>`.`` in Rule 3 are never deleted.
    if real_mcp_servers.is_empty() {
        let open_match = sys_content
            .find("\n<app_playbooks>\n")
            .or_else(|| sys_content.starts_with("<app_playbooks>\n").then_some(0));
        if let Some(pb_start) = open_match {
            let search_from = pb_start + if sys_content[pb_start..].starts_with('\n') {
                "\n<app_playbooks>\n".len()
            } else {
                "<app_playbooks>\n".len()
            };
            if let Some(rel_end) = sys_content[search_from..].find("</app_playbooks>") {
                let body = &sys_content[search_from..search_from + rel_end];
                let should_strip = if active_servers.is_empty() {
                    true
                } else {
                    body.lines().any(|line| {
                        let trimmed = line.trim_start();
                        if trimmed.starts_with("##") {
                            let lower = trimmed.to_ascii_lowercase();
                            !lower.starts_with("### builtin")
                                && !lower.starts_with("### built-in")
                        } else {
                            false
                        }
                    })
                };
                if should_strip {
                    let mut pb_end = search_from + rel_end + "</app_playbooks>".len();
                    if sys_content[pb_end..].starts_with('\n') {
                        pb_end += 1;
                    }
                    sys_content.replace_range(pb_start..pb_end, "");
                }
            }
        }
    }
}

fn extract_folded_words(text: &str) -> Vec<String> {
    fold_vietnamese_ascii(text)
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|tok| tok.len() >= 2)
        .map(str::to_string)
        .collect()
}

fn extract_meaningful_folded_tokens(text: &str) -> BTreeSet<String> {
    const STOPWORDS: &[&str] = &[
        "anh", "bai", "ban", "bang", "cac", "can", "chao", "chi", "cho", "chuc", "cua", "cung",
        "dang", "day", "den", "deu", "dieu", "doc", "doi", "duoc", "file", "full", "giup", "gui",
        "hay", "hien", "hinh", "hoac", "khi", "khong", "lam", "len", "loai", "luc", "moi", "mot",
        "mung", "nam", "nay", "neu", "ngay", "nguoi", "nha", "nhan", "nhe", "nhieu", "nhu",
        "nhung", "noi", "sau", "soan", "tao", "tep", "tet", "thang", "thanh", "theo", "tho",
        "thuc", "tinh", "toi", "trong", "truoc", "tuan", "tuoi", "vao", "vay", "viec", "viet",
        "voi", "vua", "xem", "xuan", "and", "are", "can", "create", "doc", "docx", "file", "for",
        "from", "help", "make", "please", "poem", "send", "that", "the", "this", "use", "with",
        "write",
    ];
    extract_folded_words(text)
        .into_iter()
        .filter(|tok| tok.len() >= 4 && !STOPWORDS.contains(&tok.as_str()))
        .collect()
}

fn extract_folded_bigrams(text: &str) -> BTreeSet<String> {
    let meaningful = extract_meaningful_folded_tokens(text);
    let words: Vec<String> = extract_folded_words(text)
        .into_iter()
        .filter(|w| meaningful.contains(w))
        .collect();
    words
        .windows(2)
        .map(|pair| format!("{}_{}", pair[0], pair[1]))
        .collect()
}

fn knowledge_chunk_is_relevant(
    chunk: &str,
    prompt_tokens: &BTreeSet<String>,
    prompt_bigrams: &BTreeSet<String>,
    folded_prompts: &str,
) -> bool {
    if prompt_tokens.is_empty() && prompt_bigrams.is_empty() {
        return false;
    }

    const HIGH_SIGNAL_TERMS: &[&str] = &[
        "email",
        "mail",
        "invoice",
        "quote",
        "sop",
        "policy",
        "tainted",
        "redline",
        "bao gia",
        "hoa don",
        "thanh toan",
        "cong no",
        "phan cong",
        "quy trinh",
        "control board",
    ];
    let folded_chunk = fold_vietnamese_ascii(chunk);
    if HIGH_SIGNAL_TERMS.iter().any(|term| {
        contains_whole_word(folded_prompts, term) && contains_whole_word(&folded_chunk, term)
    }) {
        return true;
    }

    let chunk_tokens = extract_meaningful_folded_tokens(chunk);
    let token_overlap = prompt_tokens.intersection(&chunk_tokens).count();
    let chunk_bigrams = extract_folded_bigrams(chunk);
    let bigram_overlap = prompt_bigrams.intersection(&chunk_bigrams).count();

    (bigram_overlap >= 1 && token_overlap >= 2) || token_overlap >= 3
}

fn truncate_utf8_safe(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let end = text
        .char_indices()
        .nth(max_chars)
        .map(|(i, _)| i)
        .unwrap_or(text.len());
    let mut out = text[..end].trim_end().to_string();
    out.push_str("\n...[knowledge truncated]");
    out
}

fn prune_irrelevant_knowledge_block(sys_content: &mut String, user_prompts: &[String]) {
    const START_TAG: &str = "\n<knowledge>\n";
    const END_TAG: &str = "</knowledge>\n";
    let Some(start_idx) = sys_content.find(START_TAG) else {
        return;
    };
    let inner_start = start_idx + START_TAG.len();
    let Some(rel_end) = sys_content[inner_start..].find(END_TAG) else {
        return;
    };
    let inner_end = inner_start + rel_end;
    let block_end = inner_end + END_TAG.len();

    let combined_prompts = user_prompts.join("\n");
    let prompt_tokens = extract_meaningful_folded_tokens(&combined_prompts);
    let prompt_bigrams = extract_folded_bigrams(&combined_prompts);
    let folded_prompts = fold_vietnamese_ascii(&combined_prompts);

    let inner = sys_content[inner_start..inner_end].trim();
    if inner.is_empty() {
        sys_content.replace_range(start_idx..block_end, "");
        return;
    }

    let mut chunks = Vec::new();
    for (idx, part) in inner.split("\n[Citation: ").enumerate() {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let chunk = if idx == 0 {
            trimmed.to_string()
        } else {
            format!("[Citation: {trimmed}")
        };
        if knowledge_chunk_is_relevant(&chunk, &prompt_tokens, &prompt_bigrams, &folded_prompts) {
            chunks.push(chunk);
        }
    }

    if chunks.is_empty() {
        sys_content.replace_range(start_idx..block_end, "");
    } else {
        let joined = truncate_utf8_safe(&chunks.join("\n\n"), MAX_SYSTEM_KNOWLEDGE_CHARS);
        let replacement = format!("\n<knowledge>\n{joined}\n</knowledge>\n");
        sys_content.replace_range(start_idx..block_end, &replacement);
    }
}

const MAX_TRACE_PREVIEW_BYTES: u64 = 4 * 1024 * 1024;

fn read_bounded_preview_png(path: &Path) -> Option<Vec<u8>> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > MAX_TRACE_PREVIEW_BYTES {
        tracing::warn!(
            path = %path.display(),
            size_bytes = meta.len(),
            max_bytes = MAX_TRACE_PREVIEW_BYTES,
            "skipping oversized trace preview PNG"
        );
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_TRACE_PREVIEW_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_TRACE_PREVIEW_BYTES {
        return None;
    }
    Some(bytes)
}

#[cfg(test)]
fn read_previews_from_trace(traces_dir: &Path, job_id: &str) -> Vec<PreviewImageDto> {
    hydrate_preview_images(&read_trace_summary(&traces_dir.join(format!("{job_id}.jsonl"))).preview_refs)
}

fn is_mcp_server_runnable(srv: &McpServerConfig) -> bool {
    if !srv.enabled {
        return false;
    }
    match srv.transport {
        McpTransportKind::Stdio => {
            let cmd = srv.command.trim();
            if cmd.is_empty() {
                return false;
            }
            if cmd.contains('/') || cmd.contains('\\') || cmd.contains(':') {
                Path::new(cmd).is_file()
            } else {
                true
            }
        }
        _ => srv
            .url
            .as_deref()
            .is_some_and(|u| !u.trim().is_empty()),
    }
}

fn load_user_tool_overrides(user_overrides_path: &Path) -> Option<ToolOverrides> {
    if !user_overrides_path.is_file() {
        return None;
    }
    match ToolOverrides::load_from_path(user_overrides_path) {
        Ok(ov) => Some(ov),
        Err(err) => {
            tracing::warn!(
                path = %user_overrides_path.display(),
                error = %err,
                "failed to load user tool_overrides.toml while reconciling Craft registry"
            );
            None
        }
    }
}

fn reconcile_tool_registry(
    existing: ToolRegistry,
    index_path: &Path,
    user_overrides_path: &Path,
    configured_servers: &BTreeMap<String, McpServerConfig>,
    embedder: &dyn Embedder,
) -> Result<(ToolRegistry, bool)> {
    let runnable_all: HashSet<String> = configured_servers
        .iter()
        .filter(|(_, srv)| is_mcp_server_runnable(srv))
        .map(|(id, _)| id.to_ascii_lowercase())
        .collect();
    let runnable_craft: Vec<String> = configured_servers
        .iter()
        .filter(|(_, srv)| !srv.is_business && is_mcp_server_runnable(srv))
        .map(|(id, _)| id.clone())
        .collect();

    let prev_len = existing.len();
    let mut reconciled = existing.retain_servers(&runnable_all);
    let mut changed = reconciled.len() != prev_len;

    let present_servers: HashSet<String> = reconciled
        .entries
        .iter()
        .map(|e| e.server_id.to_ascii_lowercase())
        .collect();
    let missing_craft: Vec<String> = runnable_craft
        .into_iter()
        .filter(|id| !present_servers.contains(&id.to_ascii_lowercase()))
        .collect();

    if !missing_craft.is_empty() {
        let user_overrides = load_user_tool_overrides(user_overrides_path);
        let seeded_missing = ToolRegistry::bundled_craft_registry_for_servers_with_overrides(
            &missing_craft,
            embedder,
            user_overrides.as_ref(),
        )
        .map_err(|e| anyhow::anyhow!("failed to seed missing Craft tools: {e}"))?;
        if reconciled.merge_missing_from(seeded_missing) > 0 {
            changed = true;
        }
    }

    if changed {
        if let Err(err) = reconciled.save_bincode(index_path) {
            tracing::warn!(
                path = %index_path.display(),
                error = %err,
                "failed to persist reconciled tools_index.bin"
            );
        }
        if let Some(parent) = index_path.parent() {
            let cache_path = parent.join("routing_cache.bin");
            if cache_path.is_file() {
                let _ = fs::remove_file(&cache_path);
            }
        }
    }

    Ok((reconciled, changed))
}

fn load_or_seed_tool_registry(
    index_path: &Path,
    user_overrides_path: &Path,
    configured_servers: &BTreeMap<String, McpServerConfig>,
    has_persisted_config: bool,
    embedder: &dyn Embedder,
) -> Result<ToolRegistry> {
    if index_path.is_file() {
        match ToolRegistry::load_bincode(index_path) {
            Ok(reg) if !reg.is_empty() => {
                let (reconciled, _) = reconcile_tool_registry(
                    reg,
                    index_path,
                    user_overrides_path,
                    configured_servers,
                    embedder,
                )?;
                return Ok(reconciled);
            }
            Ok(_) => {
                tracing::info!(
                    path = %index_path.display(),
                    "tools_index.bin is empty; checking bundled Craft catalog seed"
                );
            }
            Err(err) => {
                tracing::warn!(
                    path = %index_path.display(),
                    error = %err,
                    "failed to load tools_index.bin; attempting bundled Craft catalog seed"
                );
            }
        }
    }

    if !has_persisted_config {
        return ToolRegistry::build_from_tools(Vec::new(), embedder)
            .map_err(|e| anyhow::anyhow!("failed to initialize empty tool registry: {e}"));
    }

    let craft_servers: Vec<String> = configured_servers
        .iter()
        .filter(|(_, srv)| !srv.is_business && is_mcp_server_runnable(srv))
        .map(|(id, _)| id.clone())
        .collect();

    if craft_servers.is_empty() {
        return ToolRegistry::build_from_tools(Vec::new(), embedder)
            .map_err(|e| anyhow::anyhow!("failed to initialize empty tool registry: {e}"));
    }

    let user_overrides = load_user_tool_overrides(user_overrides_path);

    let seeded = ToolRegistry::bundled_craft_registry_for_servers_with_overrides(
        &craft_servers,
        embedder,
        user_overrides.as_ref(),
    )
    .map_err(|e| anyhow::anyhow!("failed to seed bundled Craft tool registry: {e}"))?;

    if !seeded.is_empty()
        && let Err(err) = seeded.save_bincode(index_path)
    {
        tracing::warn!(
            path = %index_path.display(),
            error = %err,
            "failed to persist seeded tools_index.bin"
        );
    }

    Ok(seeded)
}

fn reconcile_subtool_index(
    existing: SubtoolIndex,
    subtools_index_path: &Path,
    subtools_dir: &Path,
    configured_servers: &BTreeMap<String, McpServerConfig>,
) -> Result<(SubtoolIndex, bool)> {
    let runnable_craft: Vec<String> = configured_servers
        .iter()
        .filter(|(_, srv)| !srv.is_business && is_mcp_server_runnable(srv))
        .map(|(id, _)| id.clone())
        .collect();
    let runnable_all_vec: Vec<String> = configured_servers
        .iter()
        .filter(|(_, srv)| is_mcp_server_runnable(srv))
        .map(|(id, _)| id.clone())
        .collect();
    let runnable_all: HashSet<String> = runnable_all_vec
        .iter()
        .map(|id| id.to_ascii_lowercase())
        .collect();

    let existing_counts = existing.server_counts();
    let existing_lower: HashSet<String> = existing_counts
        .keys()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let has_stale = existing_counts
        .keys()
        .any(|srv| !runnable_all.contains(&srv.to_ascii_lowercase()));

    let missing_craft: Vec<String> = runnable_craft
        .iter()
        .filter(|srv| !existing_lower.contains(&srv.to_ascii_lowercase()))
        .cloned()
        .collect();
    let missing_seeded = if missing_craft.is_empty() {
        SubtoolIndex::new()
    } else {
        mcp_router::bundled_craft_subtools_for_servers(&missing_craft)
            .map_err(|e| anyhow::anyhow!("failed to build bundled Craft subtool index: {e}"))?
    };

    if !has_stale && missing_seeded.is_empty() {
        return Ok((existing, false));
    }

    let kept = if has_stale {
        existing.snapshot_for_servers(&runnable_all_vec)
    } else {
        existing
    };
    let reconciled = merge_subtool_indices(kept, missing_seeded);

    if let Err(err) = reconciled.save_bincode(subtools_index_path) {
        tracing::warn!(
            path = %subtools_index_path.display(),
            error = %err,
            "failed to persist reconciled subtools_index.bin"
        );
    }
    if let Err(err) = reconciled.save_sharded(subtools_dir) {
        tracing::warn!(
            path = %subtools_dir.display(),
            error = %err,
            "failed to persist reconciled sharded subtools"
        );
    }
    Ok((reconciled, true))
}

fn load_or_seed_subtool_index(
    subtools_index_path: &Path,
    subtools_dir: &Path,
    configured_servers: &BTreeMap<String, McpServerConfig>,
    has_persisted_config: bool,
) -> Result<SubtoolIndex> {
    let manifest_path = subtools_dir.join("manifest.bin");
    if manifest_path.is_file() {
        match mcp_router::read_sharded_manifest(subtools_dir)
            .and_then(|_| SubtoolIndex::load_sharded(subtools_dir))
        {
            Ok(idx) if !idx.is_empty() => {
                let (reconciled, _) = reconcile_subtool_index(
                    idx,
                    subtools_index_path,
                    subtools_dir,
                    configured_servers,
                )?;
                return Ok(reconciled);
            }
            Ok(_) => {
                tracing::info!(
                    path = %subtools_dir.display(),
                    "sharded subtools manifest is empty; checking monolithic subtools_index.bin / seed"
                );
            }
            Err(err) => {
                tracing::warn!(
                    path = %subtools_dir.display(),
                    error = %err,
                    "failed to load sharded subtools; falling back to subtools_index.bin"
                );
            }
        }
    }

    if subtools_index_path.is_file() {
        match SubtoolIndex::load_bincode(subtools_index_path) {
            Ok(idx) if !idx.is_empty() => {
                let (reconciled, changed) = reconcile_subtool_index(
                    idx,
                    subtools_index_path,
                    subtools_dir,
                    configured_servers,
                )?;
                if !changed
                    && !manifest_path.is_file()
                    && let Err(err) = reconciled.save_sharded(subtools_dir)
                {
                    tracing::warn!(
                        path = %subtools_dir.display(),
                        error = %err,
                        "failed to materialize sharded subtools from subtools_index.bin"
                    );
                }
                return Ok(reconciled);
            }
            Ok(_) => {
                tracing::info!(
                    path = %subtools_index_path.display(),
                    "subtools_index.bin is empty; checking bundled Craft subtool seed"
                );
            }
            Err(err) => {
                tracing::warn!(
                    path = %subtools_index_path.display(),
                    error = %err,
                    "failed to load subtools_index.bin; attempting bundled Craft subtool seed"
                );
            }
        }
    }

    if !has_persisted_config {
        return Ok(SubtoolIndex::new());
    }

    let craft_servers: Vec<String> = configured_servers
        .iter()
        .filter(|(_, srv)| !srv.is_business && is_mcp_server_runnable(srv))
        .map(|(id, _)| id.clone())
        .collect();

    if craft_servers.is_empty() {
        return Ok(SubtoolIndex::new());
    }

    let seeded = mcp_router::bundled_craft_subtools_for_servers(&craft_servers)
        .map_err(|e| anyhow::anyhow!("failed to seed bundled Craft subtool index: {e}"))?;

    if !seeded.is_empty() {
        if let Err(err) = seeded.save_bincode(subtools_index_path) {
            tracing::warn!(
                path = %subtools_index_path.display(),
                error = %err,
                "failed to persist seeded subtools_index.bin"
            );
        }
        if let Err(err) = seeded.save_sharded(subtools_dir) {
            tracing::warn!(
                path = %subtools_dir.display(),
                error = %err,
                "failed to persist seeded sharded subtools"
            );
        }
    }

    Ok(seeded)
}

fn merge_domain_shard_entries(
    domain: Option<AppDomain>,
    shard_key: String,
    a: &SubtoolDomainShard,
    b: &SubtoolDomainShard,
) -> SubtoolDomainShard {
    let mut combined: Vec<SubtoolEntry> = Vec::with_capacity(a.entries.len() + b.entries.len());
    let mut seen: HashSet<(String, String, String)> =
        HashSet::with_capacity(a.entries.len() + b.entries.len());
    for entry in a.entries.iter().chain(b.entries.iter()) {
        let key = (
            entry.server_id.to_ascii_lowercase(),
            entry.parent_tool.to_ascii_lowercase(),
            entry.subtool_id.to_ascii_lowercase(),
        );
        if seen.insert(key) {
            combined.push(entry.clone());
        }
    }
    SubtoolDomainShard::build_from_entries(domain, shard_key, combined)
}

fn merge_subtool_indices(a: SubtoolIndex, b: SubtoolIndex) -> SubtoolIndex {
    if a.is_empty() {
        return b;
    }
    if b.is_empty() {
        return a;
    }
    let mut shards: BTreeMap<AppDomain, Arc<SubtoolDomainShard>> = a.shards().clone();
    for (&dom, b_shard) in b.shards() {
        match shards.get(&dom) {
            Some(a_shard) => {
                let merged = merge_domain_shard_entries(
                    Some(dom),
                    dom.canonical_name().to_string(),
                    a_shard,
                    b_shard,
                );
                shards.insert(dom, Arc::new(merged));
            }
            None => {
                shards.insert(dom, Arc::clone(b_shard));
            }
        }
    }
    let mut custom_shards: BTreeMap<String, Arc<SubtoolDomainShard>> = a.custom_shards().clone();
    for (srv, b_shard) in b.custom_shards() {
        match custom_shards.get(srv) {
            Some(a_shard) => {
                let merged = merge_domain_shard_entries(None, srv.clone(), a_shard, b_shard);
                custom_shards.insert(srv.clone(), Arc::new(merged));
            }
            None => {
                custom_shards.insert(srv.clone(), Arc::clone(b_shard));
            }
        }
    }
    SubtoolIndex::from_shards(shards, custom_shards)
}

fn is_command_discovery_tool_name(raw_tool: &str) -> bool {
    let lower = raw_tool.trim().to_ascii_lowercase();
    lower == "list_commands"
        || lower
            .strip_suffix("_list_commands")
            .is_some_and(|prefix| !prefix.is_empty())
        || lower == "command_list"
        || lower
            .strip_suffix("_command_list")
            .is_some_and(|prefix| !prefix.is_empty())
        || lower == "list_functions"
        || lower
            .strip_suffix("_list_functions")
            .is_some_and(|prefix| !prefix.is_empty())
}

fn server_has_readonly_command_discovery_tool(registry: &ToolRegistry, server_id: &str) -> bool {
    registry.entries.iter().any(|e| {
        e.server_id.eq_ignore_ascii_case(server_id)
            && is_command_discovery_tool_name(&e.raw_name)
            && !e.is_destructive
    })
}

fn servers_needing_live_command_probe(
    registry: &ToolRegistry,
    synced_counts: &BTreeMap<String, usize>,
) -> Result<Vec<String>> {
    let server_ids: Vec<String> = synced_counts.keys().cloned().collect();
    let bundled = mcp_router::bundled_craft_subtools_for_servers(&server_ids)
        .map_err(|e| anyhow::anyhow!("failed to inspect bundled Craft subtools: {e}"))?;
    let bundled_counts = bundled.server_counts();
    Ok(server_ids
        .into_iter()
        .filter(|srv| {
            !bundled_counts.contains_key(srv)
                && server_has_readonly_command_discovery_tool(registry, srv)
        })
        .collect())
}

impl AgentRuntime {
    async fn resolve_or_probe_server_commands(
        &self,
        server_id: &str,
        server_cfg: Option<&McpServerConfig>,
        registry: &ToolRegistry,
        fresh_synced_counts: &BTreeMap<String, usize>,
        mcp: Option<&Arc<McpSupervisor>>,
        probe_timeout: Duration,
    ) -> BTreeMap<String, String> {
        let fp = server_cfg.map(agent_mcp::server_fingerprint);
        if let Some(ref fingerprint) = fp
            && let Some(cached) = self.capability_cache.get_if_fresh(server_id, fingerprint)
            && !cached.commands.is_empty()
        {
            return cached.commands;
        }

        if let Some(mcp_sup) = mcp
            && fresh_synced_counts.contains_key(server_id)
            && server_has_readonly_command_discovery_tool(registry, server_id)
        {
            if fp
                .as_deref()
                .is_some_and(|f| self.capability_cache.get_if_fresh(server_id, f).is_some())
            {
                self.capability_cache.invalidate(server_id);
            }
            match mcp_sup
                .warm_server_capabilities(server_id, probe_timeout)
                .await
            {
                Ok(caps) if !caps.commands.is_empty() => {
                    return caps.commands;
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::debug!(
                        server = %server_id,
                        error = %err,
                        "sync_tools: live command probe skipped/failed"
                    );
                }
            }
        }

        if fp.is_none()
            && let Some(cached) = self.capability_cache.get_any(server_id)
            && !cached.commands.is_empty()
        {
            return cached.commands;
        }

        BTreeMap::new()
    }
}

fn infer_command_category(cmd_id: &str) -> String {
    let trimmed = cmd_id.trim();
    if let Some(idx) = trimmed.find(['.', ':', '/', '\\'])
        && idx > 0
    {
        return trimmed[..idx].to_ascii_lowercase();
    }
    if let Some(idx) = trimmed.find(['_', '-'])
        && idx > 0
    {
        return trimmed[..idx].to_ascii_lowercase();
    }
    "general".to_string()
}

fn extract_param_names_from_compact(compact: &str) -> Vec<String> {
    let trimmed = compact.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) {
        if let Some(props) = map.get("properties").and_then(Value::as_object) {
            return props.keys().cloned().collect();
        }
        return map.keys().cloned().collect();
    }
    let mut names = Vec::new();
    for part in trimmed.trim_matches(|c| matches!(c, '{' | '}' | '(' | ')')).split(',') {
        let key = part
            .split(':')
            .next()
            .unwrap_or("")
            .trim()
            .trim_matches(|c| matches!(c, '[' | ']' | '"' | '\''));
        if !key.is_empty()
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            && !names.iter().any(|n| n == key)
        {
            names.push(key.to_string());
        }
    }
    names
}

fn find_server_tool_by_priority(
    server_tools: &[&ToolIndexEntry],
    candidates: &[&str],
) -> Option<String> {
    for &cand in candidates {
        if let Some(entry) = server_tools
            .iter()
            .find(|e| e.raw_name.eq_ignore_ascii_case(cand))
        {
            return Some(entry.full_name.clone());
        }
    }
    None
}

fn subtool_seeds_from_commands(
    server_id: &str,
    commands: &BTreeMap<String, String>,
    registry: &ToolRegistry,
) -> Vec<SubtoolSeed> {
    let server_tools: Vec<&ToolIndexEntry> = registry
        .entries
        .iter()
        .filter(|e| e.server_id.eq_ignore_ascii_case(server_id))
        .collect();

    let has_list_functions = server_tools.iter().any(|e| {
        let lower = e.raw_name.to_ascii_lowercase();
        lower == "list_functions" || lower.ends_with("_list_functions")
    });
    let has_list_commands = server_tools.iter().any(|e| {
        let lower = e.raw_name.to_ascii_lowercase();
        lower == "list_commands"
            || lower.ends_with("_list_commands")
            || lower == "command_list"
            || lower.ends_with("_command_list")
    });

    let cmd_parent = find_server_tool_by_priority(
        &server_tools,
        &[
            "command_run",
            "run_command",
            "execute_command",
            "execute",
            "command_exec",
            "run",
        ],
    )
    .or_else(|| {
        server_tools
            .iter()
            .find(|e| {
                !is_command_discovery_tool_name(&e.raw_name)
                    && (e.raw_name.to_ascii_lowercase().contains("command")
                        || e.raw_name.to_ascii_lowercase().contains("execute"))
            })
            .map(|e| e.full_name.clone())
    })
    .unwrap_or_else(|| format!("{server_id}__execute"));

    let batch_tool = find_server_tool_by_priority(
        &server_tools,
        &["command_batch", "batch", "run_batch", "execute_batch"],
    );
    let fn_parent = find_server_tool_by_priority(
        &server_tools,
        &["evaluate_formula", "eval_formula", "run_function"],
    );

    commands
        .iter()
        .map(|(cmd_id, compact_params)| {
            let looks_like_fn = cmd_id
                .chars()
                .any(|c| c.is_ascii_uppercase())
                && !cmd_id.chars().any(|c| c.is_ascii_lowercase());
            let (kind, parent_tool) = if let Some(ref fp) = fn_parent
                && ((has_list_functions && !has_list_commands) || looks_like_fn)
            {
                (SubtoolKind::Function, fp.clone())
            } else {
                (SubtoolKind::Command, cmd_parent.clone())
            };
            let param_names = extract_param_names_from_compact(compact_params);
            let category = infer_command_category(cmd_id);
            let description = if compact_params.trim().is_empty() {
                format!("Execute `{cmd_id}` on `{server_id}`")
            } else {
                format!("Execute `{cmd_id}` on `{server_id}` ({compact_params})")
            };
            let invocation_hint = if kind == SubtoolKind::Function {
                format!("{parent_tool} {{formula:\"={cmd_id}(...)\"}}")
            } else if parent_tool.ends_with("command_run") {
                format!("{parent_tool} {{id:\"{cmd_id}\"}}")
            } else {
                format!("{parent_tool} {{command:\"{cmd_id}\"}}")
            };
            SubtoolSeed {
                server_id: server_id.to_string(),
                subtool_id: cmd_id.clone(),
                parent_tool,
                batch_tool: if kind == SubtoolKind::Command {
                    batch_tool.clone()
                } else {
                    None
                },
                kind,
                category,
                title: cmd_id.clone(),
                description,
                params_compact: compact_params.clone(),
                param_names,
                invocation_hint,
                is_destructive: false,
            }
        })
        .collect()
}

fn resolve_edit_artifact_servers(
    instruction: &str,
    artifact_path: &Path,
    artifact_server: Option<&str>,
    configured: &BTreeMap<String, McpServerConfig>,
) -> Vec<String> {
    let plan = decompose_user_request(instruction, Some(artifact_path), configured);
    let mut servers = match plan.mode {
        RequestMode::DirectText => Vec::new(),
        RequestMode::WorkspaceBuiltin => vec![BUILTIN_WORKSPACE_SERVER.to_string()],
        RequestMode::SingleStep | RequestMode::MultiStep => plan.required_servers,
    };

    if let Some(srv) = artifact_server
        && configured.contains_key(srv)
        && !servers.iter().any(|s| s == srv)
    {
        if servers.len() == 1 && servers[0] == BUILTIN_WORKSPACE_SERVER {
            servers[0] = srv.to_string();
        } else {
            servers.push(srv.to_string());
        }
    }

    servers
}

fn normalize_server_filter(list: &[String]) -> Vec<String> {
    let mut dedup = Vec::new();
    for s in list {
        let trimmed = s.trim();
        if !trimmed.is_empty() && !dedup.iter().any(|x| x == trimmed) {
            dedup.push(trimmed.to_string());
        }
    }
    dedup
}

fn resolve_tool_overrides_path(
    explicit_overrides: Option<&Path>,
    apps_cfg_overrides: Option<&Path>,
    default_path: &Path,
) -> Option<PathBuf> {
    if let Some(p) = explicit_overrides {
        return Some(p.to_path_buf());
    }
    if let Some(p) = apps_cfg_overrides {
        return Some(p.to_path_buf());
    }
    if default_path.is_file() {
        Some(default_path.to_path_buf())
    } else {
        None
    }
}

/// Wraps an `LlmProvider` to flush each LLM call's exact `ServedRouteInfo` attribution
/// onto NULL `job_steps` / `chat_logs` rows BEFORE the next LLM call starts, preventing a
/// later primary-route turn from overwriting an earlier fallback-route step (e.g. Run 1).
struct AttributingLlmProvider {
    inner: Arc<dyn LlmProvider>,
    storage: Storage,
    job_id: String,
    fetch_attr: Arc<dyn Fn() -> Option<ModelAttribution> + Send + Sync>,
    pending: Mutex<Option<ModelAttribution>>,
}

impl AttributingLlmProvider {
    fn new(
        inner: Arc<dyn LlmProvider>,
        storage: Storage,
        job_id: String,
        fetch_attr: Arc<dyn Fn() -> Option<ModelAttribution> + Send + Sync>,
    ) -> Self {
        Self {
            inner,
            storage,
            job_id,
            fetch_attr,
            pending: Mutex::new(None),
        }
    }

    fn flush_pending(&self) -> bool {
        let attr_opt = self.pending.lock().ok().and_then(|mut g| g.take());
        let Some(attr) = attr_opt else {
            return false;
        };
        if !attr.has_any() {
            return false;
        }
        let _ = self
            .storage
            .backfill_job_steps_attribution(&self.job_id, &attr);
        let mut target_session_ids = std::collections::BTreeSet::new();
        target_session_ids.insert(self.job_id.clone());
        if let Some(session) = self
            .storage
            .get_chat_session_by_job(&self.job_id)
            .ok()
            .flatten()
        {
            target_session_ids.insert(session.id);
        }
        for tid in target_session_ids {
            let _ = self.storage.backfill_chat_logs_attribution(&tid, &attr);
        }
        true
    }

    fn capture_after_call(&self) {
        if let Some(attr) = (self.fetch_attr)()
            && attr.has_any()
            && let Ok(mut g) = self.pending.lock()
        {
            *g = Some(attr);
        }
    }
}

#[async_trait::async_trait]
impl LlmProvider for AttributingLlmProvider {
    async fn chat(&self, req: agent_llm::ChatRequest) -> agent_llm::Result<agent_llm::ChatResponse> {
        self.flush_pending();
        let res = self.inner.chat(req).await;
        self.capture_after_call();
        res
    }

    async fn chat_with_meta(
        &self,
        req: agent_llm::ChatRequest,
    ) -> agent_llm::Result<(agent_llm::ChatResponse, Option<String>)> {
        self.flush_pending();
        let res = self.inner.chat_with_meta(req).await;
        self.capture_after_call();
        res
    }

    async fn chat_stream(
        &self,
        req: agent_llm::ChatRequest,
        on_chunk: Option<agent_llm::StreamChunkCallback>,
    ) -> agent_llm::Result<agent_llm::ChatResponse> {
        self.flush_pending();
        let res = self.inner.chat_stream(req, on_chunk).await;
        self.capture_after_call();
        res
    }

    async fn chat_stream_with_meta(
        &self,
        req: agent_llm::ChatRequest,
        on_chunk: Option<agent_llm::StreamChunkCallback>,
    ) -> agent_llm::Result<(agent_llm::ChatResponse, Option<String>)> {
        self.flush_pending();
        let res = self.inner.chat_stream_with_meta(req, on_chunk).await;
        self.capture_after_call();
        res
    }

    fn model_name(&self) -> &str {
        self.inner.model_name()
    }

    fn max_output_tokens(&self) -> Option<u64> {
        self.inner.max_output_tokens()
    }
}

/// Recursively collects design artifacts and the best valid non-empty `manifest.json`
/// inside a project workspace while skipping reserved internal/dependency directories.
fn collect_project_workspace_outputs(ws: &Path) -> (Vec<PathBuf>, Option<String>) {
    fn is_reserved_dir(name: &str) -> bool {
        matches!(
            name.to_ascii_lowercase().as_str(),
            "revisions" | "current" | ".git" | "tmp" | "node_modules" | "_checkpoints"
        )
    }

    fn is_design_extension(path: &Path) -> bool {
        path.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "dxf"
                        | "dwg"
                        | "svg"
                        | "pdf"
                        | "png"
                        | "sc"
                        | "step"
                        | "stp"
                        | "stl"
                        | "glb"
                        | "obj"
                        | "3mf"
                )
            })
    }

    fn walk(
        dir: &Path,
        artifacts_by_name: &mut BTreeMap<String, (SystemTime, PathBuf)>,
        best_manifest: &mut Option<(u8, SystemTime, usize, PathBuf, String)>,
    ) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if ft.is_dir() {
                if let Some(name) = entry.file_name().to_str()
                    && !is_reserved_dir(name)
                {
                    walk(&path, artifacts_by_name, best_manifest);
                }
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let mtime = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);

            let is_manifest = file_name.eq_ignore_ascii_case("manifest.json");
            let is_eng_spec = file_name.eq_ignore_ascii_case("pid_spec.json")
                || file_name.eq_ignore_ascii_case("electrical_spec.json")
                || file_name.eq_ignore_ascii_case("mechanical_spec.json");
            if is_manifest || is_eng_spec {
                if let Ok(text) = fs::read_to_string(&path)
                    && let Ok(val) = serde_json::from_str::<Value>(&text)
                    && val.as_object().is_some_and(|o| !o.is_empty())
                {
                    let priority: u8 = if is_manifest {
                        if val.get("floors").is_some() { 3 } else { 2 }
                    } else {
                        1
                    };
                    let candidate = (priority, mtime, text.len(), path.clone(), text);
                    let replace = match best_manifest {
                        None => true,
                        Some((best_priority, best_mtime, best_len, best_path, _)) => {
                            (candidate.0, candidate.1, candidate.2, &candidate.3)
                                > (*best_priority, *best_mtime, *best_len, best_path)
                        }
                    };
                    if replace {
                        *best_manifest = Some(candidate);
                    }
                }
                continue;
            }

            if is_design_extension(&path) {
                let key = file_name.to_ascii_lowercase();
                let replace = match artifacts_by_name.get(&key) {
                    None => true,
                    Some((prev_mtime, prev_path)) => (mtime, &path) >= (*prev_mtime, prev_path),
                };
                if replace {
                    artifacts_by_name.insert(key, (mtime, path));
                }
            }
        }
    }

    let mut artifacts_by_name = BTreeMap::new();
    let mut best_manifest = None;
    walk(ws, &mut artifacts_by_name, &mut best_manifest);
    let mut artifacts: Vec<PathBuf> = artifacts_by_name.into_values().map(|(_, p)| p).collect();
    artifacts.sort();
    (artifacts, best_manifest.map(|(_, _, _, _, text)| text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_model_pool;
    use agent_types::Role;
    use tempfile::TempDir;

    #[test]
    fn role_packs_contain_expected_apps_and_flows() {
        let packs = role_packs();
        let office = packs.iter().find(|p| p.role == Role::Office).unwrap();
        assert!(office.apps.contains(&"word".to_string()));
        assert!(office.apps.contains(&"pdf".to_string()));
        assert!(office.apps.contains(&"mail".to_string()));
        assert!(office.flows.contains(&"pdf-grid-word".to_string()));
        assert!(office.flows.contains(&"mail-triage".to_string()));

        let eng = packs.iter().find(|p| p.role == Role::Engineer).unwrap();
        assert!(eng.apps.contains(&"cad".to_string()));
        assert!(eng.apps.contains(&"solid".to_string()));
    }

    #[test]
    fn config_save_and_load_roundtrip_with_setup_and_mail() {
        let tmp = TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().to_path_buf());
        paths.ensure_dirs().unwrap();

        let mut cfg = load_config(&paths).unwrap();
        cfg.setup.completed = true;
        cfg.setup.roles = vec![Role::Office, Role::Manager];
        cfg.setup.knowledge_dirs = vec!["D:/kb".to_string()];
        cfg.mail.poll_secs = 45;
        save_config(&paths, &cfg).unwrap();

        let reloaded = load_config(&paths).unwrap();
        assert!(reloaded.setup.completed);
        assert_eq!(reloaded.setup.roles, vec![Role::Office, Role::Manager]);
        assert_eq!(reloaded.setup.knowledge_dirs, vec!["D:/kb".to_string()]);
        assert_eq!(reloaded.mail.poll_secs, 45);
    }

    #[tokio::test]
    async fn check_inbox_creates_jobs_once_and_deduplicates() {
        let bin_name = if cfg!(windows) {
            "mock-craft-mcp.exe"
        } else {
            "mock-craft-mcp"
        };
        let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace_root.join("target"));
        let bin = target_dir.join("debug").join(bin_name);
        if !bin.exists() {
            let st = std::process::Command::new("cargo")
                .args(["build", "-p", "mock-craft-mcp"])
                .current_dir(&workspace_root)
                .status()
                .unwrap();
            assert!(st.success());
        }

        let tmp = TempDir::new().unwrap();
        let test_mail_bin = tmp.path().join(if cfg!(windows) {
            "mail-test.exe"
        } else {
            "mail-test"
        });
        fs::copy(&bin, &test_mail_bin).unwrap();
        let rt = AgentRuntime::open(Some(tmp.path().join("data"))).unwrap();
        rt.update_config(|cfg| {
            cfg.llm.provider = "scripted".to_string();
            cfg.mcp.servers.insert(
                "mail".to_string(),
                agent_types::McpServerConfig::stdio(
                    test_mail_bin.to_string_lossy().to_string(),
                    vec!["--app".to_string(), "mail".to_string()],
                ),
            );
        })
        .unwrap();

        let first = rt.check_inbox().await.unwrap();
        assert_eq!(
            first.len(),
            2,
            "should create 2 jobs for msg-001 and msg-002"
        );

        let second = rt.check_inbox().await.unwrap();
        assert_eq!(
            second.len(),
            0,
            "second poll should deduplicate both messages"
        );
    }

    #[tokio::test]
    async fn runtime_demo_business_mcp_discovers_and_runs_tier3_flow() {
        let bin_name = if cfg!(windows) {
            "mock-craft-mcp.exe"
        } else {
            "mock-craft-mcp"
        };
        let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace_root.join("target"));
        let bin = target_dir.join("debug").join(bin_name);
        if !bin.exists() {
            let st = std::process::Command::new("cargo")
                .args(["build", "-p", "mock-craft-mcp"])
                .current_dir(&workspace_root)
                .status()
                .unwrap();
            assert!(st.success());
        }

        let tmp = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(tmp.path().to_path_buf())).unwrap();
        rt.update_config(|cfg| {
            cfg.llm.provider = "scripted".to_string();
        })
        .unwrap();

        let dto = rt.start_demo_business_mcp().unwrap();
        assert_eq!(dto.id, "jira");
        assert!(dto.has_secret);

        let tools = rt.test_business_mcp("jira").await.unwrap();
        assert_eq!(tools.len(), 5);

        let jid = rt
            .start_custom_flow(
                "business-jira-triage",
                None,
                Some("Tạo ticket báo giá"),
                Some("scripted"),
            )
            .unwrap();
        let waiting = rt.run(&jid).await.unwrap();
        assert_eq!(waiting.status, agent_types::JobStatus::WaitingApproval);

        let done = rt
            .approve_with_llm(&jid, Some("OK".into()), Some("scripted"))
            .await
            .unwrap();
        assert_eq!(done.status, agent_types::JobStatus::Completed);
    }

    #[tokio::test]
    async fn skills_crud_import_proposals_and_chat_skill_injection() {
        let tmp = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(tmp.path().join("data"))).unwrap();
        rt.update_config(|cfg| {
            cfg.llm.provider = "scripted".to_string();
        })
        .unwrap();

        let defaults = rt.list_skills().unwrap();
        assert!(
            defaults.len() >= 5,
            "expected at least 5 default skills, got {}",
            defaults.len()
        );

        let saved = rt
            .save_skill(SaveSkillInput {
                id: None,
                raw_markdown: Some(
                    "---\nname: weekly-kpi\ndescription: Tổng hợp KPI tuần\nallowed-tools: word__*\n---\n# Checklist\n1. Check KPI.\n".to_string(),
                ),
                frontmatter: None,
                body: None,
            })
            .unwrap();
        assert_eq!(saved.id, "weekly-kpi");
        assert_eq!(rt.get_skill("weekly-kpi").unwrap().frontmatter.version, "1.0.0");

        let import_file = tmp.path().join("custom-sop.md");
        fs::write(
            &import_file,
            "---\ndescription: Custom SOP skill\n---\nFollow SOP.\n",
        )
        .unwrap();
        let imported = rt.import_skill_file(&import_file).unwrap();
        assert_eq!(imported.id, "custom-sop");

        rt.delete_skill("custom-sop").unwrap();
        assert!(rt.get_skill("custom-sop").is_err());

        // Inject matched /weekly-kpi skill when running chat job
        let job_id = rt
            .chat_send("Hãy chạy /weekly-kpi cho tuần này", None, None, Some("scripted"))
            .unwrap();
        let completed = rt.run(&job_id).await.unwrap();
        assert_eq!(completed.status, JobStatus::Completed);
        let msgs: Vec<Message> = serde_json::from_str(&completed.messages_json).unwrap();
        let sys = msgs.iter().find(|m| m.role == MessageRole::System).unwrap();
        assert!(sys.content.contains("<active_skills>"));
        assert!(sys.content.contains("## Skill: weekly-kpi"));

        let reset = rt.reset_default_skills().unwrap();
        assert!(reset.len() >= 5);
    }

    #[tokio::test]
    async fn swarm_lifecycle_create_execute_lookup_cancel_and_recovery() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingSink(AtomicUsize);
        impl SwarmEventSink for CountingSink {
            fn on_update(&self, _swarm_id: &str, _job_id: &str, _status: &str) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let data_dir = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(data_dir.path().to_path_buf())).unwrap();
        rt.update_config(|cfg| {
            cfg.llm.provider = "scripted".to_string();
            cfg.mcp.servers.clear();
        })
        .unwrap();

        let sink = Arc::new(CountingSink(AtomicUsize::new(0)));
        let (run, orchestrator) = rt
            .create_swarm_run(
                StartSwarmInput {
                    prompt: "Lập báo giá và báo cáo điều hành [demo-rework]".to_string(),
                    conversation_id: None,
                    input_path: None,
                    max_rework_rounds: Some(2),
                    skill_hints: Some(vec!["quote-budget-report".to_string()]),
                    auto_apply_skill_improvements: Some(false),
                },
                sink.clone(),
                Some("scripted"),
            )
            .unwrap();
        assert!(sink.0.load(Ordering::SeqCst) >= 1);

        let detail = orchestrator
            .execute_run(&run.id, &["quote-budget-report".to_string()], false)
            .await
            .unwrap();
        assert_eq!(detail.run.status, agent_types::SwarmStatus::Completed);
        assert_eq!(detail.run.rework_round, 1);
        assert!(!detail.proposals.is_empty());

        let runs = rt.list_swarm_runs().unwrap();
        assert_eq!(runs.len(), 1);

        let by_job = rt.get_swarm_by_job(&run.job_id).unwrap().unwrap();
        assert_eq!(by_job.run.id, run.id);

        let proposal_id = detail.proposals[0].id.clone();
        let applied_skill = rt.apply_skill_proposal(&proposal_id).unwrap();
        assert_eq!(applied_skill.frontmatter.version, "1.0.1");
        let proposals_after = rt.list_skill_proposals(Some(&run.id)).unwrap();
        assert_eq!(proposals_after[0].status, "applied");

        // Second swarm: test cancel_swarm
        let (run2, _) = rt
            .create_swarm_run(
                StartSwarmInput {
                    prompt: "Kiểm tra cancel swarm".to_string(),
                    conversation_id: None,
                    input_path: None,
                    max_rework_rounds: Some(1),
                    skill_hints: None,
                    auto_apply_skill_improvements: None,
                },
                Arc::new(agent_harness::swarm::NoopEventSink),
                Some("scripted"),
            )
            .unwrap();
        let cancelled = rt.cancel_swarm(&run2.id).unwrap();
        assert_eq!(cancelled.status, agent_types::SwarmStatus::Cancelled);

        // Third swarm: leave active, re-open AgentRuntime -> recover_orphaned_swarms marks Failed
        let (run3, _) = rt
            .create_swarm_run(
                StartSwarmInput {
                    prompt: "Kiểm tra recover orphaned swarm".to_string(),
                    conversation_id: None,
                    input_path: None,
                    max_rework_rounds: Some(1),
                    skill_hints: None,
                    auto_apply_skill_improvements: None,
                },
                Arc::new(agent_harness::swarm::NoopEventSink),
                Some("scripted"),
            )
            .unwrap();
        drop(rt);

        let rt_reopened = AgentRuntime::open(Some(data_dir.path().to_path_buf())).unwrap();
        let recovered = rt_reopened.get_swarm_detail(&run3.id).unwrap();
        assert_eq!(recovered.run.status, agent_types::SwarmStatus::Failed);
    }

    #[tokio::test]
    async fn list_job_artifacts_and_edit_artifact_in_chat_routes_server_and_reuses_workspace() {
        let data_dir = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(data_dir.path().to_path_buf())).unwrap();
        rt.update_config(|cfg| {
            cfg.llm.provider = "scripted".to_string();
            cfg.mcp.servers.insert(
                "grid".to_string(),
                McpServerConfig::stdio("mock", vec!["--app".into(), "grid".into()]),
            );
        })
        .unwrap();

        let chat_id = rt
            .chat_send("Tạo bảng tính mẫu", None, None, Some("scripted"))
            .unwrap();
        let chat_job = rt.storage().get_job(&chat_id).unwrap();
        let xlsx_path = Path::new(&chat_job.workspace).join("du_toan.xlsx");
        fs::write(&xlsx_path, "dummy-xlsx").unwrap();

        let arts = rt.list_job_artifacts(&chat_id).unwrap();
        assert_eq!(arts.len(), 1);
        assert_eq!(arts[0].name, "du_toan.xlsx");
        assert_eq!(arts[0].kind, "spreadsheet");
        assert_eq!(arts[0].app_label, "GridCraft");

        // Reuses existing chat job when artifact is inside its workspace and adds `grid` server
        let edited_id = rt
            .edit_artifact_in_chat(
                Some(&chat_id),
                &xlsx_path,
                "Thêm cột VAT 10%",
                Some("scripted"),
            )
            .unwrap();
        assert_eq!(edited_id, chat_id);
        let updated_job = rt.storage().get_job(&edited_id).unwrap();
        let servers: Vec<String> = serde_json::from_str(&updated_job.active_servers_json).unwrap();
        assert!(servers.contains(&"grid".to_string()));
        assert_eq!(
            updated_job.input_path.as_deref(),
            Some(xlsx_path.to_string_lossy().as_ref())
        );
    }

    #[tokio::test]
    async fn match_skills_skips_verification_failed_uses_flow_and_evicts_providers() {
        let data_dir = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(data_dir.path().to_path_buf())).unwrap();
        rt.update_config(|cfg| {
            cfg.llm.provider = "scripted".to_string();
        })
        .unwrap();

        // 1. Synthetic "Verification failed..." user message must be ignored when matching skills.
        let chat_id = rt
            .chat_send("Soạn báo cáo Word điều hành /executive-word-report", None, None, Some("scripted"))
            .unwrap();
        let mut job = rt.storage().get_job(&chat_id).unwrap();
        let mut msgs: Vec<Message> = serde_json::from_str(&job.messages_json).unwrap();
        msgs.push(Message::user(
            "Verification failed with the following issues:\nMissing output\nPlease fix them now.",
        ));
        job.messages_json = serde_json::to_string(&msgs).unwrap();
        rt.storage().update_job(&job).unwrap();

        let matched = rt.match_skills_for_job(&job, None);
        assert!(
            matched.iter().any(|s| s.id == "executive-word-report"),
            "expected executive-word-report even after Verification failed user message: {:?}",
            matched.iter().map(|s| &s.id).collect::<Vec<_>>()
        );

        // 2. Flow job matches skills from flow.description + flow.steps even with generic prompt.
        let flow = rt.resolve_compiled_flow("cad-qto").unwrap();
        let cad_job_id = rt
            .start_custom_flow("cad-qto", None, Some("Run flow now"), Some("scripted"))
            .unwrap();
        let cad_job = rt.storage().get_job(&cad_job_id).unwrap();
        let flow_matched = rt.match_skills_for_job(&cad_job, Some(&flow));
        assert!(
            flow_matched.iter().any(|s| s.id == "cad-quantity-takeoff"),
            "expected cad-quantity-takeoff from flow context: {:?}",
            flow_matched.iter().map(|s| &s.id).collect::<Vec<_>>()
        );

        // 3. Running to completion evicts cached provider, and retry_job rebuilds a fresh provider.
        assert!(rt.providers.lock().unwrap().contains_key(&chat_id));
        let done = rt.run(&chat_id).await.unwrap();
        assert_eq!(done.status, JobStatus::Completed);
        assert!(
            !rt.providers.lock().unwrap().contains_key(&chat_id),
            "completed job should evict cached provider"
        );

        // Simulate failed job with a stale exhausted provider in cache -> retry_job must succeed with fresh provider.
        let retry_id = rt
            .chat_send("Chào anh, tóm tắt giúp tôi", None, None, Some("scripted"))
            .unwrap();
        let mut retry_job = rt.storage().get_job(&retry_id).unwrap();
        retry_job.status = JobStatus::Failed;
        retry_job.last_error = Some("script exhausted".to_string());
        rt.storage().update_job(&retry_job).unwrap();
        // Exhaust the cached ScriptedProvider on purpose before retry_job.
        let stale = rt.providers.lock().unwrap().get(&retry_id).cloned().unwrap();
        let _ = stale
            .chat(agent_llm::ChatRequest {
                messages: Vec::new(),
                tools: Vec::new(),
            })
            .await;

        let retried = rt.retry_job(&retry_id).await.unwrap();
        assert_eq!(retried.status, JobStatus::Completed);
        assert!(!rt.providers.lock().unwrap().contains_key(&retry_id));
    }

    #[test]
    fn job_detail_and_agent_tokens_cover_primary_swarm_and_trace_compactions() {
        use agent_types::{SwarmAgentNode, SwarmAgentRole, SwarmAgentStatus, SwarmStatus};

        let data_dir = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(data_dir.path().to_path_buf())).unwrap();
        rt.update_config(|cfg| {
            cfg.llm.provider = "scripted".to_string();
        })
        .unwrap();

        // 1. Single-agent job without swarm run -> Primary Agent entry + trace readers.
        let chat_id = rt
            .chat_send("Kiểm tra token usage", None, None, Some("scripted"))
            .unwrap();
        rt.storage().add_job_tokens(&chat_id, 120, 45).unwrap();

        let trace_path = rt.paths.traces_dir.join(format!("{chat_id}.jsonl"));
        fs::write(
            &trace_path,
            concat!(
                "{\"event\":\"job_created\",\"data\":{\"knowledge_citations\":[\"doc-a.md\"]}}\n",
                "{\"event\":\"context_compacted\",\"data\":{\"stage\":1}}\n",
                "{\"event\":\"other_event\",\"data\":{\"note\":\"context_compacted_mention\"}}\n",
                "{\"event\":\"context_compacted\",\"data\":{\"stage\":2}}\n"
            ),
        )
        .unwrap();

        let detail = rt.job_detail(&chat_id).unwrap();
        assert_eq!(detail.total_tokens, 165);
        assert_eq!(detail.compaction_count, 2);
        assert_eq!(detail.citations, vec!["doc-a.md".to_string()]);
        assert_eq!(detail.agent_tokens.len(), 1);
        assert_eq!(detail.agent_tokens[0].agent_key, "primary-agent");
        assert_eq!(detail.agent_tokens[0].name, "Primary Agent");
        assert_eq!(detail.agent_tokens[0].role, "agent");
        assert_eq!(detail.agent_tokens[0].token_in, 120);
        assert_eq!(detail.agent_tokens[0].token_out, 45);
        assert_eq!(detail.agent_tokens[0].total_tokens, 165);

        // 2. Swarm job -> maps swarm_agents into agent_tokens.
        let swarm_job_id = rt
            .chat_send("Swarm token tracking", None, None, Some("scripted"))
            .unwrap();
        let now = Utc::now();
        let run = SwarmRun {
            id: "sw-tok-1".to_string(),
            job_id: swarm_job_id.clone(),
            user_prompt: "Swarm token tracking".to_string(),
            goal: "Track tokens".to_string(),
            status: SwarmStatus::Completed,
            plan: None,
            selected_skills: vec![],
            rework_round: 0,
            max_rework_rounds: 2,
            evaluation_score: None,
            evaluation_summary: None,
            final_output: None,
            token_in: 300,
            token_out: 100,
            created_at: now,
            updated_at: now,
        };
        rt.storage().create_swarm_run(&run).unwrap();
        rt.storage()
            .upsert_swarm_agent(&SwarmAgentNode {
                id: "sw-tok-1:worker-a".to_string(),
                swarm_id: "sw-tok-1".to_string(),
                agent_key: "worker-a".to_string(),
                name: "Worker A".to_string(),
                role: SwarmAgentRole::Subagent,
                status: SwarmAgentStatus::Completed,
                model: None,
                assigned_skills: vec![],
                servers: vec![],
                depends_on: vec![],
                objective: "Part A".to_string(),
                attempt: 1,
                output_summary: None,
                artifacts: vec![],
                error: None,
                token_in: 200,
                token_out: 50,
                started_at: Some(now),
                finished_at: Some(now),
            })
            .unwrap();
        rt.storage()
            .upsert_swarm_agent(&SwarmAgentNode {
                id: "sw-tok-1:evaluator".to_string(),
                swarm_id: "sw-tok-1".to_string(),
                agent_key: "evaluator".to_string(),
                name: "Evaluator".to_string(),
                role: SwarmAgentRole::Evaluator,
                status: SwarmAgentStatus::Completed,
                model: None,
                assigned_skills: vec![],
                servers: vec![],
                depends_on: vec![],
                objective: "Review".to_string(),
                attempt: 1,
                output_summary: None,
                artifacts: vec![],
                error: None,
                token_in: 100,
                token_out: 50,
                started_at: Some(now),
                finished_at: Some(now),
            })
            .unwrap();

        let swarm_job = rt.storage().get_job(&swarm_job_id).unwrap();
        let tokens = rt.job_agent_tokens(&swarm_job_id, &swarm_job);
        assert_eq!(tokens.len(), 2);
        assert_eq!(tokens[0].agent_key, "worker-a");
        assert_eq!(tokens[0].role, "subagent");
        assert_eq!(tokens[0].total_tokens, 250);
        assert_eq!(tokens[1].agent_key, "evaluator");
        assert_eq!(tokens[1].role, "evaluator");
        assert_eq!(tokens[1].total_tokens, 150);

        // 3. read_previews_from_trace enforces MAX_TRACE_PREVIEW_BYTES cap.
        let small_png = data_dir.path().join("small.png");
        let huge_png = data_dir.path().join("huge.png");
        fs::write(&small_png, b"PNG_OK").unwrap();
        fs::write(&huge_png, vec![0u8; (MAX_TRACE_PREVIEW_BYTES as usize) + 128]).unwrap();
        let preview_trace = rt.paths.traces_dir.join(format!("{swarm_job_id}.jsonl"));
        let preview_ev = json!({
            "event": "visual_preview_rendered",
            "data": {
                "previews": [
                    { "sourcePath": "a.docx", "pngPath": small_png.to_string_lossy() },
                    { "sourcePath": "b.docx", "pngPath": huge_png.to_string_lossy() }
                ]
            }
        });
        fs::write(&preview_trace, format!("{preview_ev}\n")).unwrap();
        let previews = read_previews_from_trace(&rt.paths.traces_dir, &swarm_job_id);
        assert_eq!(previews.len(), 1);
        assert_eq!(previews[0].file_path, "a.docx");
    }

    #[tokio::test]
    async fn craft_app_install_check_and_auto_update_lifecycle() {
        use craft_installer::{OsArtifact, current_os_key, sha256_hex};

        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("data");
        let rt = AgentRuntime::open(Some(data_dir)).unwrap();

        let bin_name = if cfg!(windows) {
            "wordcraft-cli.exe"
        } else {
            "wordcraft-cli"
        };
        let payload_v1 = tmp.path().join("wordcraft-v1.bin");
        fs::write(&payload_v1, b"fake-wordcraft-v1").unwrap();
        let sha_v1 = sha256_hex(b"fake-wordcraft-v1");
        let payload_v1_url = format!(
            "file:///{}",
            payload_v1.to_string_lossy().replace('\\', "/").trim_start_matches('/')
        );

        let payload_v2 = tmp.path().join("wordcraft-v2.bin");
        fs::write(&payload_v2, b"fake-wordcraft-v2").unwrap();
        let sha_v2 = sha256_hex(b"fake-wordcraft-v2");
        let payload_v2_url = format!(
            "file:///{}",
            payload_v2.to_string_lossy().replace('\\', "/").trim_start_matches('/')
        );

        let os_key = current_os_key().to_string();
        let manifest_path = tmp.path().join("manifest.toml");
        let manifest_url = format!(
            "file:///{}",
            manifest_path.to_string_lossy().replace('\\', "/").trim_start_matches('/')
        );

        let write_manifest = |version: &str, url: &str, sha: &str, include_bad_app: bool| {
            let mut targets = BTreeMap::new();
            targets.insert(
                os_key.clone(),
                OsArtifact {
                    url: url.to_string(),
                    sha256: sha.to_string(),
                    binary_name: Some(bin_name.to_string()),
                },
            );
            let mut apps = vec![AppManifestEntry {
                app: "word".to_string(),
                version: version.to_string(),
                display_name: Some("WordCraft".to_string()),
                mcp_args: vec!["mcp".to_string()],
                targets,
                ..Default::default()
            }];
            if include_bad_app {
                // App with no targets and no repo triggers ResolveFailed without hitting network
                apps.push(AppManifestEntry {
                    app: "broken".to_string(),
                    version: "0.1.0".to_string(),
                    ..Default::default()
                });
            }
            let manifest = AppManifest {
                apps,
                ..Default::default()
            };
            fs::write(&manifest_path, toml::to_string_pretty(&manifest).unwrap()).unwrap();
        };

        // 1. Default manifest fallback when manifest_url is unset
        let bundled = rt.load_effective_manifest().await.unwrap();
        let bundled_word = bundled.find_entry("word").unwrap();
        assert_eq!(bundled_word.repo.as_deref(), Some("cuongdm75/wordcraft"));
        assert_eq!(bundled_word.upstream_repo.as_deref(), Some("storytold/wordcraft"));

        // 2. Install v0.20.0 from configured manifest_url (manifest_source = None)
        write_manifest("0.20.0", &payload_v1_url, &sha_v1, false);
        rt.update_config(|cfg| {
            cfg.mcp.servers.clear();
            cfg.craft.manifest_url = Some(manifest_url.clone());
        })
        .unwrap();

        let installed_dto = rt.install_app("word", None).await.unwrap();
        assert_eq!(installed_dto.version.as_deref(), Some("0.20.0"));
        assert_eq!(installed_dto.latest_version.as_deref(), Some("0.20.0"));
        assert!(!installed_dto.update_available);
        assert_eq!(installed_dto.release_source.as_deref(), Some("manifest"));
        assert!(rt.paths.apps_dir.join("word").join("0.20.0").is_dir());
        let cfg_v1 = rt.config_snapshot();
        let word_srv = cfg_v1.mcp.servers.get("word").expect("word MCP entry");
        assert!(word_srv.args.iter().any(|a| a == "--automation-write-root"));

        // 3. Publish v0.21.0 + a broken manifest entry -> check_app_updates detects word update and records broken error
        write_manifest("0.21.0", &payload_v2_url, &sha_v2, true);
        let check = rt.check_app_updates().await.unwrap();
        assert_eq!(check.checked, 2);
        assert_eq!(check.available.len(), 1);
        assert_eq!(check.available[0].app, "word");
        assert_eq!(check.available[0].from_version.as_deref(), Some("0.20.0"));
        assert_eq!(check.available[0].to_version, "0.21.0");
        assert_eq!(check.failed.len(), 1);
        assert_eq!(check.failed[0].app, "broken");

        // list_apps reflects cached latest_version and update_available
        let listed = rt.list_apps().await.unwrap();
        let word_listed = listed.iter().find(|a| a.name == "word").unwrap();
        assert_eq!(word_listed.version.as_deref(), Some("0.20.0"));
        assert_eq!(word_listed.latest_version.as_deref(), Some("0.21.0"));
        assert!(word_listed.update_available);

        // 4. auto_update_installed_apps updates word to 0.21.0, cleans up 0.20.0, refreshes config & McpSupervisor
        let summary = rt.auto_update_installed_apps().await.unwrap();
        assert_eq!(summary.updated.len(), 1);
        assert_eq!(summary.updated[0].app, "word");
        assert_eq!(summary.updated[0].to_version, "0.21.0");
        assert!(summary.available.is_empty());
        assert_eq!(summary.up_to_date, 1);

        assert!(rt.paths.apps_dir.join("word").join("0.21.0").is_dir());
        assert!(!rt.paths.apps_dir.join("word").join("0.20.0").exists());
        let cfg_v2 = rt.config_snapshot();
        assert!(cfg_v2.mcp.servers.get("word").unwrap().command.contains("0.21.0"));

        let listed_after = rt.list_apps().await.unwrap();
        let word_after = listed_after.iter().find(|a| a.name == "word").unwrap();
        assert_eq!(word_after.version.as_deref(), Some("0.21.0"));
        assert!(!word_after.update_available);
    }

    #[test]
    fn stages_external_input_file_and_respects_policy() {
        let tmp = tempfile::TempDir::new().unwrap();
        let ext_dir = tmp.path().join("external");
        let other_dir = tmp.path().join("other");
        let ws_root = tmp.path().join("workspaces");
        let job_ws = ws_root.join("job1");
        fs::create_dir_all(&ext_dir).unwrap();
        fs::create_dir_all(&other_dir).unwrap();
        fs::create_dir_all(&job_ws).unwrap();

        let ext_pdf = ext_dir.join("1 Plot Plan.pdf");
        let other_pdf = other_dir.join("blocked.pdf");
        fs::write(&ext_pdf, b"%PDF-1.4 sample").unwrap();
        fs::write(&other_pdf, b"%PDF-1.4 other").unwrap();

        let prompt = format!("đọc file \"{}\" và chuyển sang dwg", ext_pdf.display());
        assert_eq!(
            extract_external_file_path_from_prompt(&prompt),
            Some(ext_pdf.clone())
        );

        let mut cfg = AppConfig::default();
        cfg.policy.allow_external_read = false;
        // Prompt-referenced external file blocked when allow_external_read=false
        assert!(
            stage_input_file_if_external(&ext_pdf, &job_ws, &ws_root, &cfg, false)
                .unwrap()
                .is_none()
        );
        // Explicit user attachment allowed and copied into <workspace>/inputs/
        let staged = stage_input_file_if_external(&ext_pdf, &job_ws, &ws_root, &cfg, true)
            .unwrap()
            .expect("explicit attachment should stage");
        assert!(staged.exists());
        assert!(staged.starts_with(normalize_absolute_path(&job_ws).unwrap()));

        // Policy allow_external_read=true + allowed_read_dirs whitelist enforced
        cfg.policy.allow_external_read = true;
        cfg.policy.allowed_read_dirs = vec![ext_dir.to_string_lossy().to_string()];
        assert!(
            stage_input_file_if_external(&other_pdf, &job_ws, &ws_root, &cfg, false)
                .unwrap()
                .is_none()
        );
        let staged2 = stage_input_file_if_external(&ext_pdf, &job_ws, &ws_root, &cfg, false)
            .unwrap()
            .expect("whitelisted dir should stage");
        assert!(staged2.exists());
    }

    #[tokio::test]
    async fn build_model_pool_resolves_three_profiles_and_honors_skill_frontmatter_model() {
        use agent_llm::{OllamaProvider, ScriptedProvider};
        use agent_types::{LlmModelProfile, SkillFrontmatter};

        let mut cfg = AppConfig::default();
        cfg.llm.provider = "ollama".to_string();
        cfg.llm.base_url = "https://ollama.com".to_string();
        cfg.llm.model = "gpt-oss:120b".to_string();
        cfg.harness.vision_model = None;
        cfg.llm.models = vec![
            LlmModelProfile {
                id: "primary".to_string(),
                label: "Model chính (Suy luận sâu)".to_string(),
                model: "gpt-oss:120b".to_string(),
                provider: None,
                base_url: None,
                role: "reasoning".to_string(),
                strengths: "Suy luận sâu, lập kế hoạch và gọi công cụ phức tạp".to_string(),
                supports_vision: false,
            },
            LlmModelProfile {
                id: "vision".to_string(),
                label: "Vision Model (Đọc ảnh & Bản vẽ)".to_string(),
                model: "gemma4:31b".to_string(),
                provider: None,
                base_url: None,
                role: "vision".to_string(),
                strengths: "Đọc hình ảnh, bản vẽ PDF/CAD và kiểm chứng trực quan".to_string(),
                supports_vision: false, // enriched by role/infer_vision_support
            },
            LlmModelProfile {
                id: "fast".to_string(),
                label: "Model Nhanh (Soạn thảo & Tóm tắt)".to_string(),
                model: "deepseek-v4.1-flash".to_string(),
                provider: None,
                base_url: None,
                role: "fast".to_string(),
                strengths: "Tốc độ cao, chi phí thấp cho tác vụ tóm tắt và định dạng".to_string(),
                supports_vision: false,
            },
        ];

        let default_provider: Arc<dyn LlmProvider> =
            Arc::new(OllamaProvider::from_config(&cfg.llm, None).unwrap());
        let pool = build_model_pool(&cfg, default_provider);

        assert_eq!(pool.entries().len(), 3);
        assert_eq!(pool.resolve("primary").unwrap().0, "gpt-oss:120b");
        assert_eq!(pool.resolve("gpt-oss:120b").unwrap().0, "gpt-oss:120b");
        assert_eq!(pool.resolve("vision").unwrap().0, "gemma4:31b");
        assert_eq!(pool.resolve("gemma4:31b").unwrap().0, "gemma4:31b");
        assert_eq!(pool.resolve("fast").unwrap().0, "deepseek-v4.1-flash");
        assert_eq!(
            pool.resolve("deepseek-v4.1-flash").unwrap().0,
            "deepseek-v4.1-flash"
        );
        assert_eq!(pool.vision_provider().unwrap().model_name(), "gemma4:31b");
        assert!(pool.supports_vision("gemma4:31b"));
        assert!(!pool.supports_vision("gpt-oss:120b"));

        let fast_skill = SkillDocument {
            id: "quick-summary".to_string(),
            frontmatter: SkillFrontmatter {
                name: "quick-summary".to_string(),
                description: "Fast summary".to_string(),
                allowed_tools: Vec::new(),
                tags: Vec::new(),
                model: Some("deepseek-v4.1-flash".to_string()),
                argument_hint: None,
                user_invocable: true,
                disable_model_invocation: false,
                version: "1.0.0".to_string(),
                enabled: true,
                extra: BTreeMap::new(),
            },
            body: "Summarize quickly.".to_string(),
            raw_markdown: String::new(),
            file_path: "quick-summary/SKILL.md".to_string(),
            source: "user".to_string(),
            updated_at: Utc::now(),
        };

        // Skill frontmatter.model wins over task_model_hint
        let (chosen_model, chosen_provider) =
            pool.resolve_for_skills_and_hint(&[fast_skill], Some("vision"));
        assert_eq!(chosen_model, "deepseek-v4.1-flash");
        assert_eq!(chosen_provider.model_name(), "deepseek-v4.1-flash");

        // Task hint wins when skill has no model override
        let (hint_model, _) = pool.resolve_for_skills_and_hint(&[], Some("vision"));
        assert_eq!(hint_model, "gemma4:31b");

        // Vision status probes all 3 profiles even when harness.vision_model is None
        let vision_status = check_vision_status(&cfg).await;
        assert!(vision_status.effective_vision_ready);
        assert_eq!(vision_status.vision_model.as_deref(), Some("gemma4:31b"));
        assert!(vision_status.vision_model_supports_vision);

        // Scripted provider yields a single-provider pool
        let scripted_provider: Arc<dyn LlmProvider> = Arc::new(ScriptedProvider::new(Vec::new()));
        let scripted_pool = build_model_pool(&cfg, scripted_provider);
        assert!(scripted_pool.entries().is_empty());
        assert_eq!(scripted_pool.default_provider().model_name(), "scripted-m1");
    }

    #[test]
    fn chat_send_followup_drops_stale_prev_servers_when_unrelated_and_filters_skills() {
        let data_dir = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(data_dir.path().to_path_buf())).unwrap();
        rt.update_config(|cfg| {
            cfg.llm.provider = "scripted".to_string();
            for s in ["grid", "word", "deck"] {
                cfg.mcp.servers.insert(
                    s.to_string(),
                    McpServerConfig::stdio("mock", vec!["--app".into(), s.into()]),
                );
            }
        })
        .unwrap();

        // Save skills scoped to different servers to verify server filtering and max-2 non-explicit cap.
        for (id, srv, tag) in [
            ("word-alpha", "word", "hopdong"),
            ("word-beta", "word", "baocao"),
            ("word-gamma", "word", "bienban"),
            ("grid-only", "grid", "hopdong"),
        ] {
            rt.save_skill(SaveSkillInput {
                id: None,
                raw_markdown: Some(format!(
                    "---\nname: {id}\ndescription: Skill {id}\nallowed-tools: {srv}__*\ntags: [{tag}]\n---\nUse {srv}.\n"
                )),
                frontmatter: None,
                body: None,
            })
            .unwrap();
        }

        // Turn 1: Grid spreadsheet request -> only `grid`.
        let conv_id = rt
            .chat_send("Lập bảng tính mẫu bằng Excel", None, None, Some("scripted"))
            .unwrap();
        let job1 = rt.storage().get_job(&conv_id).unwrap();
        let srvs1: Vec<String> = serde_json::from_str(&job1.active_servers_json).unwrap();
        assert_eq!(srvs1, vec!["grid".to_string()]);

        // Turn 2 (continuation/editing): keeps `grid` from prev_servers.
        rt.chat_send(
            "Sửa lại cột VAT 10%",
            Some(&conv_id),
            None,
            Some("scripted"),
        )
        .unwrap();
        let job2 = rt.storage().get_job(&conv_id).unwrap();
        let srvs2: Vec<String> = serde_json::from_str(&job2.active_servers_json).unwrap();
        assert!(srvs2.contains(&"grid".to_string()));

        // Turn 3 (unrelated pure-text follow-up): drops stale `grid`, yielding 0 servers.
        rt.chat_send(
            "soạn một bài thơ chúc mừng năm mới",
            Some(&conv_id),
            None,
            Some("scripted"),
        )
        .unwrap();
        let job3 = rt.storage().get_job(&conv_id).unwrap();
        let srvs3: Vec<String> = serde_json::from_str(&job3.active_servers_json).unwrap();
        assert!(
            srvs3.is_empty(),
            "unrelated pure-text follow-up must drop stale prev_servers, got {srvs3:?}"
        );

        // Turn 4 (unrelated Craft follow-up): switches cleanly to `word` without accumulating `grid` or `deck`.
        rt.chat_send(
            "Soạn hợp đồng Word mới hopdong baocao bienban",
            Some(&conv_id),
            None,
            Some("scripted"),
        )
        .unwrap();
        let job4 = rt.storage().get_job(&conv_id).unwrap();
        let srvs4: Vec<String> = serde_json::from_str(&job4.active_servers_json).unwrap();
        assert_eq!(srvs4, vec!["word".to_string()]);

        let matched = rt.match_skills_for_job(&job4, None);
        assert!(
            matched.iter().all(|s| s.id != "grid-only"),
            "grid-only skill must be filtered out when active servers are [word]: {:?}",
            matched.iter().map(|s| &s.id).collect::<Vec<_>>()
        );
        assert!(
            matched.len() <= 2,
            "non-explicit skills must be capped at 2, got {}",
            matched.len()
        );
    }

    #[tokio::test]
    async fn skylark_gui_only_and_zalo_mcp_install_lifecycle() {
        use craft_installer::{OsArtifact, current_os_key, sha256_hex};

        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("data");
        let rt = AgentRuntime::open(Some(data_dir)).unwrap();

        let skylark_payload = tmp.path().join("Skylark.exe");
        fs::write(&skylark_payload, b"skylark-gui-payload").unwrap();
        let skylark_sha = sha256_hex(b"skylark-gui-payload");
        let skylark_url = format!(
            "file:///{}",
            skylark_payload
                .to_string_lossy()
                .replace('\\', "/")
                .trim_start_matches('/')
        );

        let zalo_payload = tmp.path().join("ctdozlite.exe");
        fs::write(&zalo_payload, b"ctdozlite-payload").unwrap();
        let zalo_sha = sha256_hex(b"ctdozlite-payload");
        let zalo_url = format!(
            "file:///{}",
            zalo_payload
                .to_string_lossy()
                .replace('\\', "/")
                .trim_start_matches('/')
        );

        let os_key = current_os_key().to_string();
        let mut skylark_targets = BTreeMap::new();
        skylark_targets.insert(
            os_key.clone(),
            OsArtifact {
                url: skylark_url,
                sha256: skylark_sha,
                binary_name: Some("Skylark.exe".to_string()),
            },
        );
        let mut zalo_targets = BTreeMap::new();
        zalo_targets.insert(
            os_key,
            OsArtifact {
                url: zalo_url,
                sha256: zalo_sha,
                binary_name: Some("ctdozlite.exe".to_string()),
            },
        );

        let manifest = AppManifest {
            apps: vec![
                AppManifestEntry {
                    app: "skylark".to_string(),
                    version: "0.0.1".to_string(),
                    display_name: Some("Skylark".to_string()),
                    mcp_args: Vec::new(),
                    targets: skylark_targets,
                    ..Default::default()
                },
                AppManifestEntry {
                    app: "zalo".to_string(),
                    version: "0.1.6".to_string(),
                    display_name: Some("Zalo Lite".to_string()),
                    mcp_args: vec!["--mcp".to_string()],
                    targets: zalo_targets,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let manifest_path = tmp.path().join("manifest.toml");
        fs::write(&manifest_path, toml::to_string_pretty(&manifest).unwrap()).unwrap();
        let manifest_url = format!(
            "file:///{}",
            manifest_path
                .to_string_lossy()
                .replace('\\', "/")
                .trim_start_matches('/')
        );

        rt.update_config(|cfg| {
            cfg.mcp.servers.clear();
            cfg.craft.manifest_url = Some(manifest_url);
        })
        .unwrap();

        let s_dto = rt.install_app("skylark", None).await.unwrap();
        assert_eq!(s_dto.status, "Ready");
        assert_eq!(s_dto.display_name, "Skylark");

        let z_dto = rt.install_app("zalo", None).await.unwrap();
        assert_eq!(z_dto.status, "Ready");
        assert_eq!(z_dto.display_name, "Zalo Lite");

        let cfg = rt.config_snapshot();
        assert!(
            !cfg.mcp.servers.contains_key("skylark"),
            "GUI-only skylark must not be registered as an MCP server"
        );
        let zalo_srv = cfg.mcp.servers.get("zalo").expect("zalo MCP entry");
        assert_eq!(zalo_srv.args, vec!["--mcp".to_string()]);

        let listed = rt.list_apps().await.unwrap();
        assert_eq!(
            listed.iter().find(|a| a.name == "skylark").unwrap().status,
            "Ready"
        );
        assert_eq!(
            listed.iter().find(|a| a.name == "zalo").unwrap().status,
            "Ready"
        );
    }

    #[tokio::test]
    async fn chat_send_prunes_irrelevant_knowledge_and_trims_followup_ecosystem() {
        let data_dir = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(data_dir.path().to_path_buf())).unwrap();
        rt.update_config(|cfg| {
            cfg.llm.provider = "scripted".to_string();
            cfg.mcp.servers.insert(
                "word".to_string(),
                McpServerConfig::stdio("mock", vec!["--app".into(), "word".into()]),
            );
            cfg.mcp.servers.insert(
                "grid".to_string(),
                McpServerConfig::stdio("mock", vec!["--app".into(), "grid".into()]),
            );
        })
        .unwrap();
        rt.seed_role_knowledge(&[Role::Office]).unwrap();

        // Turn 1: poem request -> irrelevant email/invoice knowledge must be pruned
        let conv_id = rt
            .chat_send(
                "Viết một bài thơ lục bát, chúc mừng ngày thành lập quân đội nhân dân việt nam 22/12",
                None,
                None,
                Some("scripted"),
            )
            .unwrap();
        let job1 = rt.storage().get_job(&conv_id).unwrap();
        let msgs1: Vec<Message> = serde_json::from_str(&job1.messages_json).unwrap();
        let sys1 = &msgs1[0].content;
        assert!(
            !sys1.contains("Thanh toán và hóa đơn"),
            "irrelevant payment/invoice citation must be pruned on poem chat: {sys1}"
        );
        assert!(
            !sys1.contains("Nguyên tắc an toàn dữ liệu ngoài"),
            "irrelevant email SOP citation must be pruned on poem chat: {sys1}"
        );

        // Turn 2: follow-up asking to write to .docx -> ecosystem trims down to WordCraft only
        rt.chat_send(
            "viết vào file docx để gửi đi",
            Some(&conv_id),
            None,
            Some("scripted"),
        )
        .unwrap();
        let job2 = rt.storage().get_job(&conv_id).unwrap();
        let msgs2: Vec<Message> = serde_json::from_str(&job2.messages_json).unwrap();
        let sys2 = &msgs2[0].content;
        assert!(sys2.contains("WordCraft (`word__*`)"));
        assert!(
            !sys2.contains("FilmCraft (`film__*`)"),
            "word-focused follow-up turn must drop unrelated FilmCraft from ecosystem overview"
        );
        assert!(
            !sys2.contains("EffectCraft (`effect__*`)"),
            "word-focused follow-up turn must drop unrelated EffectCraft from ecosystem overview"
        );
        assert!(
            !sys2.contains("CADCraft (`cad__*`)"),
            "word-focused follow-up turn must drop unrelated CADCraft from ecosystem overview"
        );

        // Relevant business prompt keeps matching citation
        let biz_id = rt
            .chat_send(
                "Xử lý email báo giá và kiểm tra thanh toán hóa đơn",
                None,
                None,
                Some("scripted"),
            )
            .unwrap();
        let biz_job = rt.storage().get_job(&biz_id).unwrap();
        let biz_msgs: Vec<Message> = serde_json::from_str(&biz_job.messages_json).unwrap();
        assert!(
            biz_msgs[0].content.contains("<knowledge>"),
            "relevant business prompt must keep <knowledge> citations"
        );
    }

    #[tokio::test]
    async fn capability_cache_wires_into_mcp_persists_and_invalidates_on_reinstall() {
        let data_dir = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(data_dir.path().to_path_buf())).unwrap();

        // 1. McpSupervisor has capability cache wired at <data_dir>/cache/mcp_capabilities.json
        assert!(rt.mcp_arc().capability_cache().is_some());
        rt.capability_cache().upsert_tools(
            "word",
            "fp-word-v1".to_string(),
            vec![agent_mcp::McpToolInfo {
                name: "new_document".to_string(),
                description: "Create document".to_string(),
                input_schema: json!({"type": "object"}),
                annotations: None,
            }],
            Some("WordCraft instructions".to_string()),
        );
        let cache_file = data_dir.path().join("cache").join("mcp_capabilities.json");
        assert!(cache_file.is_file(), "capability cache should persist to disk");

        // 2. update_config preserves capability cache attachment and warms gracefully on missing binary
        rt.update_config(|cfg| {
            cfg.mcp.servers.clear();
            cfg.mcp.servers.insert(
                "missing_srv".to_string(),
                McpServerConfig::stdio("nonexistent-mcp-binary-xyz", vec![]),
            );
        })
        .unwrap();
        assert!(rt.mcp_arc().capability_cache().is_some());
        let warm_results = rt.warm_mcp_capability_cache().await;
        assert_eq!(warm_results.len(), 1);
        assert_eq!(warm_results[0].0, "missing_srv");
        assert!(warm_results[0].1.is_err());

        // 3. Re-opening AgentRuntime reloads persisted capability cache from disk
        drop(rt);
        let reopened = AgentRuntime::open(Some(data_dir.path().to_path_buf())).unwrap();
        let cached = reopened
            .capability_cache()
            .get_if_fresh("word", "fp-word-v1")
            .expect("persisted word entry should reload from disk");
        assert_eq!(cached.tools.len(), 1);
        assert_eq!(cached.tools[0].name, "new_document");

        // 4. Local install invalidates any stale cache for that app
        let fake_bin = data_dir.path().join("wordcraft-cli.exe");
        fs::write(&fake_bin, b"stub").unwrap();
        let _ = reopened
            .install_app("word", Some(fake_bin.to_string_lossy().as_ref()))
            .await
            .unwrap();
        assert!(
            reopened.capability_cache().get_any("word").is_none(),
            "installing/updating an app must invalidate stale capability cache"
        );
    }

    #[tokio::test]
    async fn sync_tools_persists_tools_index_bin_reloads_on_open_and_supports_server_filter() {
        let exe_name = if cfg!(windows) {
            "mock-craft-mcp.exe"
        } else {
            "mock-craft-mcp"
        };
        let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace_root.join("target"));
        let bin = target_dir.join("debug").join(exe_name);
        if !bin.exists() {
            let status = Command::new("cargo")
                .args(["build", "-p", "mock-craft-mcp"])
                .current_dir(&workspace_root)
                .status()
                .expect("build mock-craft-mcp");
            assert!(status.success(), "cargo build -p mock-craft-mcp failed");
        }
        let data_dir = TempDir::new().unwrap();
        let test_bin_dir = data_dir.path().join("test-bins");
        fs::create_dir_all(&test_bin_dir).unwrap();
        let test_bin = test_bin_dir.join(if cfg!(windows) {
            "sync-tools-mock.exe"
        } else {
            "sync-tools-mock"
        });
        fs::copy(&bin, &test_bin).unwrap();

        let rt = AgentRuntime::open(Some(data_dir.path().to_path_buf())).unwrap();
        // Missing tools_index.bin -> empty registry & subtool_index in RAM
        assert!(rt.tool_registry().read().unwrap().is_empty());
        assert!(rt.subtool_index().read().unwrap().is_empty());

        rt.update_config(|cfg| {
            cfg.mcp.servers.clear();
            for app in ["cad", "grid"] {
                cfg.mcp.servers.insert(
                    app.to_string(),
                    McpServerConfig::stdio(
                        test_bin.to_string_lossy().to_string(),
                        vec!["--app".to_string(), app.to_string()],
                    ),
                );
            }
        })
        .unwrap();

        let report = rt.sync_tools(None).await.unwrap();
        assert_eq!(report.servers_synced, vec!["cad".to_string(), "grid".to_string()]);
        assert!(report.failed_servers.is_empty());
        assert!(report.total_tools >= 4);
        assert!(report.embedding_dim > 0);
        assert!(report.index_path.is_file());
        assert!(report.index_size_bytes > 12);
        assert!(report.subtool_count > 100);
        let sub_path = report.subtools_index_path.as_ref().unwrap();
        assert!(sub_path.is_file());
        assert_eq!(rt.subtool_index().read().unwrap().len(), report.subtool_count);
        // Ephemeral discovery must not leave MCP servers running
        assert!(rt.mcp_arc().running_servers().await.is_empty());
        assert_eq!(rt.tool_registry().read().unwrap().len(), report.total_tools);

        // Reopen AgentRuntime -> loads tools_index.bin and subtools_index.bin directly into RAM with 0 MCP spawns
        drop(rt);
        let reopened = AgentRuntime::open(Some(data_dir.path().to_path_buf())).unwrap();
        assert_eq!(
            reopened.tool_registry().read().unwrap().len(),
            report.total_tools
        );
        assert_eq!(
            reopened.subtool_index().read().unwrap().len(),
            report.subtool_count
        );
        assert!(reopened.mcp_arc().running_servers().await.is_empty());

        // Partial sync (`--server cad`) preserves existing `grid` tools
        let partial = reopened
            .sync_tools(Some(&["cad".to_string()]))
            .await
            .unwrap();
        assert_eq!(partial.servers_synced, vec!["cad".to_string()]);
        assert_eq!(partial.total_tools, report.total_tools);
        assert!(
            reopened
                .tool_registry()
                .read()
                .unwrap()
                .get_entry("grid__write_range")
                .is_some()
        );
    }

    #[tokio::test]
    async fn sync_tools_with_options_uses_apps_config_overrides_and_custom_output() {
        let exe_name = if cfg!(windows) {
            "mock-craft-mcp.exe"
        } else {
            "mock-craft-mcp"
        };
        let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace_root.join("target"));
        let bin = target_dir.join("debug").join(exe_name);
        if !bin.exists() {
            let status = Command::new("cargo")
                .args(["build", "-p", "mock-craft-mcp"])
                .current_dir(&workspace_root)
                .status()
                .expect("build mock-craft-mcp");
            assert!(status.success(), "cargo build -p mock-craft-mcp failed");
        }

        let dir = TempDir::new().unwrap();
        let data_dir = dir.path().join("data");
        let cfg_dir = dir.path().join("configs");
        fs::create_dir_all(&cfg_dir).unwrap();
        let local_bin = cfg_dir.join(exe_name);
        fs::copy(&bin, &local_bin).unwrap();

        let overrides_path = cfg_dir.join("tool_overrides.toml");
        fs::write(
            &overrides_path,
            r#"
[tools."word__insert_table"]
domain = "word"
append_description = " Chèn bảng tổng hợp báo cáo tài chính."
tags = ["bang bieu", "tai chinh"]
"#,
        )
        .unwrap();

        let apps_path = cfg_dir.join("apps.toml");
        fs::write(
            &apps_path,
            format!(
                r#"
overrides = "tool_overrides.toml"

[apps.word]
command = "./{exe_name}"
args = ["--app", "word"]

[apps.pdf]
command = "./{exe_name}"
args = ["--app", "pdf"]
enabled = false
"#
            ),
        )
        .unwrap();

        let custom_out = dir.path().join("custom").join("out_tools_index.bin");
        let rt = AgentRuntime::open(Some(data_dir)).unwrap();
        assert!(rt.tool_registry().read().unwrap().is_empty());

        let report = rt
            .sync_tools_with_options(None, Some(&apps_path), None, Some(&custom_out))
            .await
            .unwrap();
        assert_eq!(report.servers_synced, vec!["word".to_string()]);
        assert_eq!(report.overrides_applied, 1);
        assert_eq!(report.index_path, custom_out);
        assert!(custom_out.is_file());
        // Writing to custom output path must NOT mutate runtime's in-memory registry or subtool_index
        assert!(rt.tool_registry().read().unwrap().is_empty());
        assert!(rt.subtool_index().read().unwrap().is_empty());
        assert_eq!(report.subtool_count, 686);
        assert!(
            report
                .subtools_index_path
                .as_ref()
                .is_some_and(|p| p.is_file())
        );

        let loaded = ToolRegistry::load_bincode(&custom_out).unwrap();
        let entry = loaded.get_entry("word__insert_table").unwrap();
        assert!(entry.description.contains("báo cáo tài chính"));
        assert!(entry.tags.iter().any(|t| t == "bang bieu"));

        // Default data_dir/tool_overrides.toml auto-detection when overrides_path is None
        let runtime_mock_bin = cfg_dir.join(if cfg!(windows) {
            "sync-tools-mock.exe"
        } else {
            "sync-tools-mock"
        });
        fs::copy(&bin, &runtime_mock_bin).unwrap();
        let default_ov = rt.paths().tool_overrides_path();
        fs::write(
            &default_ov,
            r#"
[tools."grid__write_range"]
append_description = " Ghi bảng tính Excel."
tags = ["bang tinh"]
"#,
        )
        .unwrap();
        rt.update_config(|cfg| {
            cfg.mcp.servers.clear();
            cfg.mcp.servers.insert(
                "grid".to_string(),
                McpServerConfig::stdio(
                    runtime_mock_bin.to_string_lossy().to_string(),
                    vec!["--app".to_string(), "grid".to_string()],
                ),
            );
        })
        .unwrap();

        let default_report = rt.sync_tools_with_options(None, None, None, None).await.unwrap();
        assert_eq!(default_report.overrides_applied, 1);
        assert_eq!(default_report.index_path, rt.paths().tools_index_path);
        assert!(!rt.tool_registry().read().unwrap().is_empty());
        assert!(rt.mcp_arc().running_servers().await.is_empty());
    }

    #[tokio::test]
    async fn resume_from_checkpoint_resumes_paused_job_with_saved_checkpoint() {
        use agent_storage::{ExecutionPlan, NewTaskCheckpoint};

        let tmp = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(tmp.path().join("data"))).unwrap();
        rt.update_config(|cfg| {
            cfg.llm.provider = "scripted".to_string();
        })
        .unwrap();

        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();

        let cfg = rt.config_snapshot();
        let provider = build_provider(&cfg, ProviderPurpose::ResumeFinish, None).unwrap();
        let harness = rt.harness_for(&cfg, provider).unwrap();
        let job = harness
            .create_job(CreateJobRequest {
                title: "Resume from checkpoint test".to_string(),
                source: "chat".to_string(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: Vec::new(),
                user_prompt: "Continue task".to_string(),
            })
            .unwrap();

        let mut paused = job.clone();
        paused.status = JobStatus::Paused;
        paused.step_count = 2;
        rt.storage().update_job(&paused).unwrap();

        let plan = ExecutionPlan {
            task_summary: "Resume plan".to_string(),
            steps: vec!["Step 1".to_string(), "Step 2".to_string()],
            target_domains: vec![],
        };
        let handoff = serde_json::json!({
            "handoff_no": 1,
            "turn_step_at_handoff": 2,
            "original_goal": "Resume plan",
            "completed_actions": ["step_1_done"],
            "active_handles": ["doc_resume_1"],
            "artifacts_written": [],
            "failed_approaches": [],
            "remaining_guidance": "Finish step 2"
        });
        rt.storage()
            .save_task_checkpoint(
                &NewTaskCheckpoint::new(&job.id, 2, "paused")
                    .with_plan(&plan)
                    .unwrap()
                    .with_handoff_state(&handoff)
                    .unwrap(),
            )
            .unwrap();

        let resumed = rt.resume_from_checkpoint(&job.id).await.unwrap();
        assert_eq!(resumed.status, JobStatus::Completed);
        assert_eq!(resumed.last_error, None);

        let latest = rt
            .storage()
            .get_latest_task_checkpoint(&job.id)
            .unwrap()
            .unwrap();
        assert_eq!(latest.status, "completed");
        assert_eq!(latest.parse_plan().unwrap(), Some(plan));
    }

    #[test]
    fn open_seeds_missing_or_empty_tools_index_when_craft_servers_configured() {
        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("data");
        let rt = AgentRuntime::open(Some(data_dir.clone())).unwrap();
        assert!(rt.tool_registry().read().unwrap().is_empty());

        // Configure two Craft servers without running live sync_tools.
        rt.update_config(|cfg| {
            cfg.mcp.servers.clear();
            cfg.mcp.servers.insert(
                "photo".to_string(),
                McpServerConfig::stdio("photocraft-cli.exe".to_string(), vec![]),
            );
            cfg.mcp.servers.insert(
                "word".to_string(),
                McpServerConfig::stdio("wordcraft-cli.exe".to_string(), vec![]),
            );
        })
        .unwrap();

        fs::write(
            rt.paths().tool_overrides_path(),
            r#"
[tools."photo__doc_open"]
append_description = "Custom runtime photo open override."
tags = ["runtime-photo-tag"]
"#,
        )
        .unwrap();

        // Also place an empty tools_index.bin to ensure empty index files are re-seeded.
        let empty_reg = ToolRegistry::build_from_tools(Vec::new(), rt.embedder().as_ref()).unwrap();
        empty_reg.save_bincode(&rt.paths().tools_index_path).unwrap();
        drop(rt);

        let seeded_rt = AgentRuntime::open(Some(data_dir)).unwrap();
        let reg_arc = seeded_rt.tool_registry();
        let reg = reg_arc.read().unwrap();
        assert_eq!(reg.len(), 39);
        let photo_open = reg.get_entry("photo__doc_open").unwrap();
        assert!(photo_open
            .description
            .contains("Custom runtime photo open override."));
        assert!(photo_open.tags.iter().any(|t| t == "runtime-photo-tag"));
        assert!(photo_open.tags.iter().any(|t| t == "photocraft"));
        assert!(photo_open.is_core);
        assert!(seeded_rt.paths().tools_index_path.is_file());
        assert!(seeded_rt.paths().subtools_index_path().is_file());
        assert_eq!(seeded_rt.subtool_index().read().unwrap().len(), 961 + 686);
    }

    #[tokio::test]
    async fn p0_2_concurrent_run_and_chat_send_on_active_or_waiting_job_are_rejected() {
        let tmp = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(tmp.path().join("data"))).unwrap();
        rt.update_config(|cfg| {
            cfg.llm.provider = "scripted".to_string();
        })
        .unwrap();

        let job_id = rt
            .chat_send("Tạo bản nháp ngắn", None, None, Some("scripted"))
            .unwrap();

        // 1. While a JobRunGuard is held (simulating active execution), concurrent run & chat_send fail cleanly
        let guard = rt.try_acquire_job_guard(&job_id).unwrap();
        assert!(rt.is_job_locked(&job_id));
        let dup_run_err = rt.run(&job_id).await.unwrap_err();
        assert!(
            dup_run_err.to_string().contains(&job_id),
            "unexpected concurrent run error: {dup_run_err}"
        );
        let dup_chat_err = rt
            .chat_send("Tin nhắn chen ngang", Some(&job_id), None, Some("scripted"))
            .unwrap_err();
        assert!(
            dup_chat_err.to_string().contains(&job_id),
            "unexpected concurrent chat_send error: {dup_chat_err}"
        );
        // Must not corrupt job status to Failed on lock rejection
        assert_eq!(rt.storage().get_job(&job_id).unwrap().status, JobStatus::Queued);
        drop(guard);
        assert!(!rt.is_job_locked(&job_id));

        // 2. WaitingApproval rejects both chat_send(Some(conv_id)) and direct run()
        let mut waiting = rt.storage().get_job(&job_id).unwrap();
        waiting.status = JobStatus::WaitingApproval;
        rt.storage().update_job(&waiting).unwrap();

        assert!(
            rt.chat_send("Sửa tiếp", Some(&job_id), None, Some("scripted"))
                .is_err()
        );
        assert!(rt.run(&job_id).await.is_err());
        assert_eq!(
            rt.storage().get_job(&job_id).unwrap().status,
            JobStatus::WaitingApproval
        );

        // 3. Completed job accepts follow-up chat_send and transitions back to Queued, then runs cleanly
        let mut completed = rt.storage().get_job(&job_id).unwrap();
        completed.status = JobStatus::Completed;
        rt.storage().update_job(&completed).unwrap();

        rt.chat_send("Làm tiếp phần 2", Some(&job_id), None, Some("scripted"))
            .unwrap();
        assert_eq!(rt.storage().get_job(&job_id).unwrap().status, JobStatus::Queued);
        let finished = rt.run(&job_id).await.unwrap();
        assert_eq!(finished.status, JobStatus::Completed);
    }

    #[test]
    fn p1_5_stages_external_directory_bounded_and_respects_policy() {
        let tmp = TempDir::new().unwrap();
        let ext_root = tmp.path().join("S88 Fire Protection");
        let sub_ok = ext_root.join("level1");
        let deep_dir = ext_root
            .join("d1")
            .join("d2")
            .join("d3")
            .join("d4")
            .join("d5_too_deep");
        let hidden_dir = ext_root.join(".git");
        let ws_root = tmp.path().join("workspaces");
        let job_ws = ws_root.join("job_dir_stage");
        fs::create_dir_all(&sub_ok).unwrap();
        fs::create_dir_all(&deep_dir).unwrap();
        fs::create_dir_all(&hidden_dir).unwrap();
        fs::create_dir_all(&job_ws).unwrap();

        fs::write(ext_root.join("plan.dwg"), b"DWG-ROOT").unwrap();
        fs::write(sub_ok.join("details.pdf"), b"%PDF-1.4").unwrap();
        fs::write(deep_dir.join("ignored_deep.dwg"), b"DEEP").unwrap();
        fs::write(hidden_dir.join("config"), b"GIT").unwrap();

        let prompt = format!("Đọc các bản vẽ trong \"{}\" giúp tôi", ext_root.display());
        assert_eq!(
            extract_external_file_path_from_prompt(&prompt),
            Some(ext_root.clone())
        );

        let mut cfg = AppConfig::default();
        cfg.policy.allow_external_read = false;
        assert!(
            stage_input_file_if_external(&ext_root, &job_ws, &ws_root, &cfg, false)
                .unwrap()
                .is_none()
        );

        let staged_dir = stage_input_file_if_external(&ext_root, &job_ws, &ws_root, &cfg, true)
            .unwrap()
            .expect("explicit directory attachment should stage");
        assert!(staged_dir.is_dir());
        assert!(staged_dir.starts_with(normalize_absolute_path(&job_ws).unwrap().join("inputs")));
        assert!(staged_dir.join("plan.dwg").is_file());
        assert!(staged_dir.join("level1").join("details.pdf").is_file());
        assert!(!staged_dir.join(".git").exists());
        assert!(
            !staged_dir
                .join("d1")
                .join("d2")
                .join("d3")
                .join("d4")
                .join("d5_too_deep")
                .exists()
        );
    }

    #[test]
    fn p1_5_standardizes_120s_timeout_for_deck_grid_mail_note() {
        for app in ["deck", "grid", "mail", "note", "word", "pdf", "cad", "photo", "fig", "film"] {
            assert_eq!(
                app_call_timeout_secs(app),
                Some(120),
                "expected 120s call_timeout_secs for `{app}`"
            );
        }
    }

    #[test]
    fn reconcile_tool_registry_prunes_uninstalled_and_invalidates_cache() {
        let tmp = TempDir::new().unwrap();
        let index_path = tmp.path().join("tools_index.bin");
        let overrides_path = tmp.path().join("tool_overrides.toml");
        let cache_path = tmp.path().join("routing_cache.bin");
        let embedder = default_embedder();

        // Seed an index containing photo + film + pdf, plus a routing_cache.bin.
        let seeded = ToolRegistry::bundled_craft_registry_for_servers(
            &["photo", "film", "pdf"],
            embedder.as_ref(),
        )
        .unwrap();
        seeded.save_bincode(&index_path).unwrap();
        fs::write(&cache_path, b"stale_cache").unwrap();

        // Create a real dummy binary file for `photo`, and a missing path for `film` & `pdf`.
        let photo_bin = tmp.path().join("photocraft-mcp.exe");
        fs::write(&photo_bin, b"bin").unwrap();
        let missing_film_bin = tmp.path().join("missing-film-mcp.exe");

        let mut servers = BTreeMap::new();
        servers.insert(
            "photo".to_string(),
            McpServerConfig::stdio(photo_bin.to_string_lossy().to_string(), vec![]),
        );
        servers.insert(
            "film".to_string(),
            McpServerConfig::stdio(missing_film_bin.to_string_lossy().to_string(), vec![]),
        );

        let reg = load_or_seed_tool_registry(
            &index_path,
            &overrides_path,
            &servers,
            true,
            embedder.as_ref(),
        )
        .unwrap();
        assert!(!reg.is_empty());
        assert!(reg.entries.iter().all(|e| e.server_id == "photo"));
        assert!(
            !cache_path.exists(),
            "reconciling stale tools_index.bin must invalidate routing_cache.bin"
        );
    }

    #[tokio::test]
    async fn chat_send_injects_request_plan_workspace_files_and_stops_prompt_bloat() {
        let data_dir = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(data_dir.path().to_path_buf())).unwrap();
        rt.update_config(|cfg| {
            cfg.llm.provider = "scripted".to_string();
            cfg.mcp.servers.insert(
                "word".to_string(),
                McpServerConfig::stdio("mock", vec!["--app".into(), "word".into()]),
            );
            cfg.mcp.servers.insert(
                "deck".to_string(),
                McpServerConfig::stdio("mock", vec!["--app".into(), "deck".into()]),
            );
            cfg.mcp.servers.insert(
                "photo".to_string(),
                McpServerConfig::stdio("mock", vec!["--app".into(), "photo".into()]),
            );
        })
        .unwrap();

        // 1. Multi-step compound prompt injects <request_plan> into user message.
        let multi_id = rt
            .chat_send(
                "Soạn bài thơ chúc mừng năm mới lưu file docx rồi tạo slide pptx",
                None,
                None,
                Some("scripted"),
            )
            .unwrap();
        let multi_job = rt.storage().get_job(&multi_id).unwrap();
        let multi_msgs: Vec<Message> = serde_json::from_str(&multi_job.messages_json).unwrap();
        let user_msg = multi_msgs.iter().find(|m| m.role == MessageRole::User).unwrap();
        assert!(
            user_msg.content.contains("<request_plan>"),
            "expected <request_plan> in multi-step prompt: {}",
            user_msg.content
        );

        // 2. Follow-up turn injects compact <workspace_files> listing and strips synthetic retry nudges.
        let ws = PathBuf::from(&multi_job.workspace);
        fs::write(ws.join("tet_poem.png"), b"PNG").unwrap();
        let mut polluted = multi_job.clone();
        polluted.status = JobStatus::Completed;
        let mut pmsgs = multi_msgs;
        pmsgs.push(Message::user(
            "Your previous response was empty (no text and no tool calls). Output your final answer.",
        ));
        polluted.messages_json = serde_json::to_string(&pmsgs).unwrap();
        rt.storage().update_job(&polluted).unwrap();

        rt.chat_send("Sửa lại màu nền ảnh vừa tạo", Some(&multi_id), None, Some("scripted"))
            .unwrap();
        let followup_job = rt.storage().get_job(&multi_id).unwrap();
        let followup_msgs: Vec<Message> = serde_json::from_str(&followup_job.messages_json).unwrap();
        assert!(
            !followup_msgs
                .iter()
                .any(|m| m.content.starts_with("Your previous response was empty")),
            "stale synthetic retry nudge must be stripped on follow-up"
        );
        let latest_user = followup_msgs
            .iter()
            .rev()
            .find(|m| m.role == MessageRole::User)
            .unwrap();
        assert!(
            latest_user.content.contains("<workspace_files>tet_poem.png</workspace_files>"),
            "expected compact <workspace_files> in follow-up: {}",
            latest_user.content
        );

        // 3. Pure poem turn has zero active MCP servers, concise ecosystem section (no FilmCraft/PdfCraft),
        //    and does not match unrelated email/invoice KB citations on common bigrams like "chúc mừng năm mới".
        let pure_id = rt
            .chat_send(
                "Soạn một bài thơ thất ngôn bát cú chúc mừng năm mới 2027",
                None,
                None,
                Some("scripted"),
            )
            .unwrap();
        let pure_job = rt.storage().get_job(&pure_id).unwrap();
        assert_eq!(pure_job.active_servers_json, "[]");
        let pure_msgs: Vec<Message> = serde_json::from_str(&pure_job.messages_json).unwrap();
        let pure_sys = &pure_msgs[0].content;
        assert!(!pure_sys.contains("FilmCraft (`film__*`)"));
        assert!(!pure_sys.contains("EffectCraft (`effect__*`)"));
        assert!(!pure_sys.contains("PdfCraft (`pdf__*`)"));

        // 4. Knowledge relevance floor rejects invoice citation that merely shares "chúc mừng năm mới".
        let prompt = "Soạn bài thơ chúc mừng năm mới 2027";
        let p_tokens = extract_meaningful_folded_tokens(prompt);
        let p_bigrams = extract_folded_bigrams(prompt);
        let folded_p = fold_vietnamese_ascii(prompt);
        let invoice_chunk = "[Citation: finance_sop.md] Quy trình thanh toán hóa đơn công nợ quý 4. Chúc mừng năm mới toàn thể công ty.";
        assert!(
            !knowledge_chunk_is_relevant(invoice_chunk, &p_tokens, &p_bigrams, &folded_p),
            "common greeting bigram must not trigger unrelated invoice citation"
        );
    }

    #[test]
    fn sharded_subtool_index_precedence_migration_and_pruning() {
        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("data");
        let rt = AgentRuntime::open(Some(data_dir.clone())).unwrap();

        let photo_bin = tmp.path().join("photocraft-mcp.exe");
        let film_bin = tmp.path().join("filmcraft-mcp.exe");
        fs::write(&photo_bin, b"photo").unwrap();
        fs::write(&film_bin, b"film").unwrap();

        rt.update_config(|cfg| {
            cfg.mcp.servers.clear();
            cfg.mcp.servers.insert(
                "photo".to_string(),
                McpServerConfig::stdio(photo_bin.to_string_lossy().to_string(), vec![]),
            );
            cfg.mcp.servers.insert(
                "film".to_string(),
                McpServerConfig::stdio(film_bin.to_string_lossy().to_string(), vec![]),
            );
        })
        .unwrap();

        assert!(rt.paths().subtools_index_path().is_file());
        assert!(rt.paths().subtools_dir().join("manifest.bin").is_file());
        assert!(rt.paths().subtools_dir().join("photo.bin").is_file());
        assert!(rt.paths().subtools_dir().join("film.bin").is_file());
        assert_eq!(rt.subtool_index().read().unwrap().len(), 961 + 748);

        // 1. Precedence: overwrite subtools_index.bin with photo-only, keep sharded subtools/ with photo+film.
        // Reopening AgentRuntime must prefer <root>/subtools/ (961 + 748).
        let photo_only = mcp_router::bundled_craft_subtools_for_servers(&["photo"]).unwrap();
        photo_only
            .save_bincode(&rt.paths().subtools_index_path())
            .unwrap();
        let subtools_dir = rt.paths().subtools_dir();
        let subtools_bin = rt.paths().subtools_index_path();
        drop(rt);

        let reopened = AgentRuntime::open(Some(data_dir.clone())).unwrap();
        assert_eq!(
            reopened.subtool_index().read().unwrap().len(),
            961 + 748,
            "AgentRuntime::open must prefer valid <root>/subtools/ shards over subtools_index.bin"
        );
        drop(reopened);

        // 2. Fallback & auto-materialization: remove <root>/subtools/, write full photo+film to subtools_index.bin.
        fs::remove_dir_all(&subtools_dir).unwrap();
        let both = mcp_router::bundled_craft_subtools_for_servers(&["photo", "film"]).unwrap();
        both.save_bincode(&subtools_bin).unwrap();
        let migrated = AgentRuntime::open(Some(data_dir.clone())).unwrap();
        assert_eq!(migrated.subtool_index().read().unwrap().len(), 961 + 748);
        assert!(migrated.paths().subtools_dir().join("manifest.bin").is_file());
        assert!(migrated.paths().subtools_dir().join("photo.bin").is_file());
        assert!(migrated.paths().subtools_dir().join("film.bin").is_file());

        // 3. Pruning: remove `film` from config -> update_config reconciles and prunes film.bin shard.
        migrated
            .update_config(|cfg| {
                cfg.mcp.servers.remove("film");
            })
            .unwrap();
        assert_eq!(migrated.subtool_index().read().unwrap().len(), 961);
        assert!(migrated.paths().subtools_dir().join("photo.bin").is_file());
        assert!(
            !migrated.paths().subtools_dir().join("film.bin").exists(),
            "stale film.bin shard must be pruned on reconcile"
        );
    }

    #[tokio::test]
    async fn sync_tools_ingests_cached_and_live_commands_into_sharded_subtool_index() {
        let exe_name = if cfg!(windows) {
            "mock-craft-mcp.exe"
        } else {
            "mock-craft-mcp"
        };
        let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace_root.join("target"));
        let bin = target_dir.join("debug").join(exe_name);
        if !bin.exists() {
            let status = Command::new("cargo")
                .args(["build", "-p", "mock-craft-mcp"])
                .current_dir(&workspace_root)
                .status()
                .expect("build mock-craft-mcp");
            assert!(status.success(), "cargo build -p mock-craft-mcp failed");
        }

        let dir = TempDir::new().unwrap();
        let data_dir = dir.path().join("data");
        let research_bin = dir.path().join(if cfg!(windows) {
            "research-mock.exe"
        } else {
            "research-mock"
        });
        fs::copy(&bin, &research_bin).unwrap();

        let rt = AgentRuntime::open(Some(data_dir)).unwrap();
        let research_cfg = McpServerConfig::stdio(
            research_bin.to_string_lossy().to_string(),
            vec!["--app".to_string(), "solid".to_string()],
        );
        let research_fp = agent_mcp::server_fingerprint(&research_cfg);

        // Configure `research` (AppDomain::WebResearch, which has no bundled Craft subtools
        // since `solid` gained 1,211 bundled subtools in BFU-11) with cached commands,
        // plus a custom non-Craft stdio MCP server exposing `list_commands` for live probing.
        let (custom_cmd, custom_args): (String, Vec<String>) = if cfg!(windows) {
            let script_path = dir.path().join("custom_erp_mcp.ps1");
            fs::write(
                &script_path,
                r#"
while ($true) {
    $line = [Console]::In.ReadLine()
    if ($null -eq $line) { break }
    $trimmed = $line.Trim()
    if ($trimmed.Length -eq 0) { continue }
    $req = $trimmed | ConvertFrom-Json
    if ($null -eq $req.id) { continue }
    $resp = $null
    if ($req.method -eq "initialize") {
        $resp = @{ jsonrpc = "2.0"; id = $req.id; result = @{ protocolVersion = "2024-11-05"; capabilities = @{ tools = @{} }; serverInfo = @{ name = "custom-erp"; version = "0.1.0" } } }
    } elseif ($req.method -eq "tools/list") {
        $resp = @{ jsonrpc = "2.0"; id = $req.id; result = @{ tools = @(
            @{ name = "list_commands"; description = "List ERP commands"; inputSchema = @{ type = "object"; properties = @{} }; annotations = @{ readOnlyHint = $true; destructiveHint = $false } },
            @{ name = "execute"; description = "Execute ERP command"; inputSchema = @{ type = "object"; properties = @{ command = @{ type = "string" } }; required = @("command") }; annotations = @{ readOnlyHint = $false; destructiveHint = $false } }
        ) } }
    } elseif ($req.method -eq "tools/call" -and $req.params.name -eq "list_commands") {
        $payload = '{"commands":[{"id":"erp.invoice.sync","params":"{period:string}"},{"id":"erp.stock.check","params":"{sku:string}"}]}'
        $resp = @{ jsonrpc = "2.0"; id = $req.id; result = @{ content = @(@{ type = "text"; text = $payload }); isError = $false } }
    } else {
        $resp = @{ jsonrpc = "2.0"; id = $req.id; result = @{ content = @(@{ type = "text"; text = '{"ok":true}' }); isError = $false } }
    }
    $json = $resp | ConvertTo-Json -Depth 12 -Compress
    [Console]::Out.WriteLine($json)
    [Console]::Out.Flush()
}
"#,
            )
            .unwrap();
            (
                "powershell".to_string(),
                vec![
                    "-NoProfile".to_string(),
                    "-ExecutionPolicy".to_string(),
                    "Bypass".to_string(),
                    "-File".to_string(),
                    script_path.to_string_lossy().to_string(),
                ],
            )
        } else {
            let script_path = dir.path().join("custom_erp_mcp.sh");
            fs::write(
                &script_path,
                r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"initialize"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([^,}]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"custom-erp","version":"0.1.0"}}}\n' "$id"
      ;;
    *'"tools/list"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([^,}]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"list_commands","description":"List ERP commands","inputSchema":{"type":"object","properties":{}},"annotations":{"readOnlyHint":true,"destructiveHint":false}},{"name":"execute","description":"Execute ERP command","inputSchema":{"type":"object","properties":{"command":{"type":"string"}},"required":["command"]},"annotations":{"readOnlyHint":false,"destructiveHint":false}}]}}\n' "$id"
      ;;
    *'"tools/call"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([^,}]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"{\"commands\":[{\"id\":\"erp.invoice.sync\",\"params\":\"{period:string}\"},{\"id\":\"erp.stock.check\",\"params\":\"{sku:string}\"}]}"}],"isError":false}}\n' "$id"
      ;;
  esac
done
"#,
            )
            .unwrap();
            ("sh".to_string(), vec![script_path.to_string_lossy().to_string()])
        };

        rt.update_config(|cfg| {
            cfg.mcp.servers.clear();
            cfg.mcp.servers.insert("research".to_string(), research_cfg.clone());
            cfg.mcp.servers.insert(
                "custom_erp".to_string(),
                McpServerConfig::stdio(custom_cmd.clone(), custom_args.clone()),
            );
        })
        .unwrap();

        let mut cached_research_cmds = BTreeMap::new();
        cached_research_cmds.insert("research.search".to_string(), "{query:string}".to_string());
        cached_research_cmds.insert("research.read_url".to_string(), "{url:string}".to_string());
        rt.capability_cache()
            .merge_commands("research", research_fp, cached_research_cmds);

        // 1. Custom --output writes both <custom_dir>/subtools_index.bin and sibling <custom_dir>/subtools/
        let custom_out = dir.path().join("custom_out").join("tools_index.bin");
        let custom_report = rt
            .sync_tools_with_options(None, None, None, Some(&custom_out))
            .await
            .unwrap();
        assert_eq!(custom_report.subtool_count, 4);
        let custom_subtools_dir = custom_out.with_file_name("subtools");
        assert!(custom_out.with_file_name("subtools_index.bin").is_file());
        assert!(custom_subtools_dir.join("manifest.bin").is_file());
        assert!(custom_subtools_dir.join("research.bin").is_file());
        assert!(custom_subtools_dir.join("custom_custom_erp.bin").is_file());

        let loaded_custom = mcp_router::SubtoolIndex::load_sharded(&custom_subtools_dir).unwrap();
        assert_eq!(loaded_custom.len(), 4);
        assert!(loaded_custom.shards().contains_key(&AppDomain::WebResearch));
        assert!(loaded_custom.custom_shards().contains_key("custom_erp"));
        assert!(rt.mcp_arc().running_servers().await.is_empty());

        // 2. Default sync updates runtime subtool_index + <root>/subtools/ shards
        let default_report = rt.sync_tools(None).await.unwrap();
        assert_eq!(default_report.subtool_count, 4);
        assert!(rt.paths().subtools_dir().join("research.bin").is_file());
        assert!(
            rt.paths()
                .subtools_dir()
                .join("custom_custom_erp.bin")
                .is_file()
        );
        let research_hits = rt.subtool_index().read().unwrap().search(
            "search",
            &mcp_router::SubtoolSearchOptions {
                top_k: 4,
                domain: Some(AppDomain::WebResearch),
                strict_domain_filter: true,
                ..Default::default()
            },
        );
        assert_eq!(research_hits.len(), 1);
        assert_eq!(research_hits[0].subtool_id, "research.search");
        assert_eq!(research_hits[0].parent_tool, "research__execute");
        assert!(rt.mcp_arc().running_servers().await.is_empty());
    }

    #[test]
    fn edit_artifact_in_chat_narrows_to_artifact_server_and_explicit_targets() {
        let data_dir = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(data_dir.path().to_path_buf())).unwrap();
        rt.update_config(|cfg| {
            cfg.llm.provider = "scripted".to_string();
            cfg.setup.roles = vec![Role::Office];
            for srv in ["word", "grid", "pdf", "mail", "deck", "photo"] {
                cfg.mcp.servers.insert(
                    srv.to_string(),
                    McpServerConfig::stdio("mock", vec!["--app".into(), srv.into()]),
                );
            }
        })
        .unwrap();

        let ws = rt.effective_workspaces_dir().join("edit_narrow");
        fs::create_dir_all(&ws).unwrap();
        let docx = ws.join("bao_cao.docx");
        let txt = ws.join("ghi_chu.txt");
        fs::write(&docx, b"docx").unwrap();
        fs::write(&txt, b"plain text").unwrap();

        // 1. Generic edit instruction on .docx must NOT drag in fallback role-pack servers (pdf/grid/mail/board).
        let j1 = rt
            .edit_artifact_in_chat(None, &docx, "Sửa lại tiêu đề", Some("scripted"))
            .unwrap();
        let job1 = rt.storage().get_job(&j1).unwrap();
        let srvs1: Vec<String> = serde_json::from_str(&job1.active_servers_json).unwrap();
        assert_eq!(
            srvs1,
            vec!["word".to_string()],
            "editing .docx with generic instruction must narrow to [word], got {srvs1:?}"
        );

        // 2. Explicit second server in edit instruction includes both artifact server and target server.
        let j2 = rt
            .edit_artifact_in_chat(
                None,
                &docx,
                "Sửa lại tiêu đề rồi xuất sang pdf",
                Some("scripted"),
            )
            .unwrap();
        let job2 = rt.storage().get_job(&j2).unwrap();
        let srvs2: Vec<String> = serde_json::from_str(&job2.active_servers_json).unwrap();
        assert_eq!(srvs2, vec!["word".to_string(), "pdf".to_string()]);

        // 3. Plain text artifact with no external MCP target narrows to ["builtin"].
        let j3 = rt
            .edit_artifact_in_chat(None, &txt, "Sửa lại tiêu đề", Some("scripted"))
            .unwrap();
        let job3 = rt.storage().get_job(&j3).unwrap();
        let srvs3: Vec<String> = serde_json::from_str(&job3.active_servers_json).unwrap();
        assert_eq!(srvs3, vec!["builtin".to_string()]);
    }

    #[tokio::test]
    async fn swarm_conversation_listed_reopens_with_history_and_routes_followup_to_coordinator() {
        let data_dir = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(data_dir.path().to_path_buf())).unwrap();
        rt.update_config(|cfg| {
            cfg.llm.provider = "scripted".to_string();
            cfg.mcp.servers.clear();
        })
        .unwrap();

        // 1. Run a new Swarm and verify it appears in list_conversations() & chat_sessions.
        let (run, orchestrator) = rt
            .create_swarm_run(
                StartSwarmInput {
                    prompt: "Phân tích thị trường năng lượng quý IV".to_string(),
                    conversation_id: None,
                    input_path: None,
                    max_rework_rounds: Some(1),
                    skill_hints: None,
                    auto_apply_skill_improvements: Some(false),
                },
                Arc::new(agent_harness::swarm::NoopEventSink),
                Some("scripted"),
            )
            .unwrap();

        let convs_during = rt.list_conversations().unwrap();
        assert_eq!(convs_during.len(), 1);
        assert_eq!(convs_during[0].id, run.job_id);
        assert_eq!(convs_during[0].source, "swarm");
        assert_eq!(convs_during[0].swarm_id.as_deref(), Some(run.id.as_str()));

        // Follow-up while Swarm is still active must be rejected cleanly.
        let active_err = rt
            .chat_send_for_run(
                "Tóm tắt sớm khi đang chạy",
                Some(&run.job_id),
                None,
                Some("scripted"),
            )
            .unwrap_err();
        assert!(
            active_err.to_string().contains("Swarm"),
            "expected active swarm error, got: {active_err}"
        );

        let detail = orchestrator.execute_run(&run.id, &[], false).await.unwrap();
        assert_eq!(detail.run.status, agent_types::SwarmStatus::Completed);

        let convs_after = rt.list_conversations().unwrap();
        assert_eq!(convs_after.len(), 1);
        assert_eq!(convs_after[0].id, run.job_id);
        assert!(convs_after[0].message_count >= 2);
        assert!(!convs_after[0].last_message.trim().is_empty());

        let sess = rt
            .storage()
            .get_chat_session_by_job(&run.job_id)
            .unwrap()
            .expect("swarm run must have a linked chat_session");
        assert_eq!(sess.job_id.as_deref(), Some(run.job_id.as_str()));

        // 2. Send a normal chat follow-up routed to the Swarm Coordinator in the same conversation.
        let followup_text = "Tóm tắt 3 điểm quan trọng nhất từ kết quả Swarm ở trên";
        let (followup_job_id, guard) = rt
            .chat_send_for_run(followup_text, Some(&run.job_id), None, Some("scripted"))
            .unwrap();
        assert_eq!(followup_job_id, run.job_id);

        let finished_job = rt.run_with_guard(&followup_job_id, guard).await.unwrap();
        assert_eq!(finished_job.status, JobStatus::Completed);

        // Coordinator system prompt with swarm context was injected.
        let msgs: Vec<Message> = serde_json::from_str(&finished_job.messages_json).unwrap();
        assert!(
            msgs.first().is_some_and(|m| {
                m.role == MessageRole::System
                    && m.content.contains("Swarm Coordinator")
                    && m.content.contains("<swarm_coordinator_context>")
            }),
            "expected Swarm Coordinator system prompt in messages_json"
        );

        // Chat logs preserve turn 1 (initial swarm prompt + synthesis) AND turn 2 (follow-up).
        let chat_logs = rt.storage().list_chat_logs(&run.job_id).unwrap();
        let user_logs: Vec<&str> = chat_logs
            .iter()
            .filter(|l| l.role == "user")
            .map(|l| l.content.as_str())
            .collect();
        let assistant_logs: Vec<&str> = chat_logs
            .iter()
            .filter(|l| l.role == "assistant")
            .map(|l| l.content.as_str())
            .collect();
        assert!(
            user_logs
                .iter()
                .any(|c| c.contains("Phân tích thị trường năng lượng quý IV")),
            "expected initial swarm user prompt in chat_logs: {user_logs:?}"
        );
        assert!(
            user_logs.iter().any(|c| c.contains(followup_text)),
            "expected follow-up user prompt in chat_logs: {user_logs:?}"
        );
        assert!(
            assistant_logs.len() >= 2,
            "expected both swarm synthesis and coordinator follow-up reply in chat_logs: {assistant_logs:?}"
        );

        // Swarm messages also record the follow-up dispatch (user -> orchestrator) and reply (orchestrator -> user).
        let sw_msgs = rt.storage().list_swarm_messages(&run.id).unwrap();
        assert!(sw_msgs.iter().any(|m| {
            m.from_agent == "user"
                && m.to_agent == "orchestrator"
                && m.kind == SwarmMessageKind::Dispatch
                && m.content == followup_text
        }));
        assert!(sw_msgs.iter().any(|m| {
            m.from_agent == "orchestrator"
                && m.to_agent == "user"
                && m.kind == SwarmMessageKind::Result
                && m.metadata
                    .as_ref()
                    .and_then(|v| v.get("followup"))
                    .and_then(|v| v.as_bool())
                    == Some(true)
        }));

        // 3. Send a follow-up Swarm wave inside the SAME conversation (`conversation_id: Some(...)`).
        let (run2, orch2) = rt
            .create_swarm_run(
                StartSwarmInput {
                    prompt: "Mở rộng thêm dự báo quý I năm sau".to_string(),
                    conversation_id: Some(run.job_id.clone()),
                    input_path: None,
                    max_rework_rounds: Some(1),
                    skill_hints: None,
                    auto_apply_skill_improvements: Some(false),
                },
                Arc::new(agent_harness::swarm::NoopEventSink),
                Some("scripted"),
            )
            .unwrap();
        assert_eq!(run2.job_id, run.job_id);
        let detail2 = orch2.execute_run(&run2.id, &[], false).await.unwrap();
        assert_eq!(detail2.run.status, agent_types::SwarmStatus::Completed);

        let convs_multi = rt.list_conversations().unwrap();
        assert_eq!(convs_multi.len(), 1);
        assert_eq!(convs_multi[0].swarm_id.as_deref(), Some(run2.id.as_str()));

        // 4. Deleting the swarm conversation removes it completely from conversations, sessions, and swarm_runs.
        rt.delete_conversation(&run.job_id).unwrap();
        assert!(rt.list_conversations().unwrap().is_empty());
        assert!(rt.list_swarm_runs().unwrap().is_empty());
        assert!(rt.storage().list_chat_sessions(None).unwrap().is_empty());
    }

    #[test]
    fn intake_rejects_empty_chat_and_swarm_prompts_without_input() {
        let tmp = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(tmp.path().to_path_buf())).unwrap();

        let chat_err = rt
            .chat_send_for_run("   \n\t  ", None, None, Some("scripted"))
            .unwrap_err();
        assert!(chat_err.to_string().contains("không được để trống"));

        let swarm_err = rt
            .create_swarm_run(
                StartSwarmInput {
                    prompt: "   ".to_string(),
                    conversation_id: None,
                    input_path: None,
                    max_rework_rounds: None,
                    skill_hints: None,
                    auto_apply_skill_improvements: None,
                },
                Arc::new(agent_harness::swarm::NoopEventSink),
                Some("scripted"),
            )
            .err()
            .expect("empty swarm prompt should fail");
        assert!(swarm_err.to_string().contains("không được để trống"));
    }

    #[test]
    fn repair_plaintext_docx_converts_markdown_preserves_zip_and_rejects_corrupt_binary() {
        let tmp = TempDir::new().unwrap();

        // 1. Plaintext Markdown saved as .docx is auto-repaired in-place into valid OOXML ZIP.
        let md_docx = tmp.path().join("legacy_report.docx");
        std::fs::write(&md_docx, "# Báo cáo cũ\n\nNội dung tiếng Việt.\n").unwrap();
        repair_plaintext_docx_if_needed(&md_docx).unwrap();
        let repaired_bytes = std::fs::read(&md_docx).unwrap();
        assert!(repaired_bytes.starts_with(b"PK\x03\x04"));
        let validate_out = agent_harness::doc_tools::execute_doc_tool(
            "doc__ooxml_validate",
            &serde_json::json!({ "path": md_docx.to_string_lossy() }),
            8192,
        )
        .unwrap();
        let validate_json: serde_json::Value = serde_json::from_str(&validate_out).unwrap();
        assert_eq!(validate_json["valid"], true);

        // 2. Valid ZIP .docx is left untouched byte-for-byte.
        repair_plaintext_docx_if_needed(&md_docx).unwrap();
        assert_eq!(std::fs::read(&md_docx).unwrap(), repaired_bytes);

        // 3. Random corrupt non-UTF8 binary .docx fails cleanly with error.
        let corrupt = tmp.path().join("corrupt.docx");
        std::fs::write(&corrupt, [0xFFu8, 0xFE, 0x00, 0x01, 0xDE, 0xAD]).unwrap();
        let err = repair_plaintext_docx_if_needed(&corrupt).unwrap_err();
        assert!(err.to_string().contains("OOXML"));
    }

    #[cfg(windows)]
    #[test]
    fn strip_windows_verbatim_prefix_handles_drive_and_unc_paths() {
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"\\?\D:\EAA\report.docx")),
            PathBuf::from(r"D:\EAA\report.docx")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"\\?\UNC\server\share\report.docx")),
            PathBuf::from(r"\\server\share\report.docx")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"D:\EAA\report.docx")),
            PathBuf::from(r"D:\EAA\report.docx")
        );
    }

    #[test]
    fn open_with_options_cli_fast_skips_indices_knowledge_db_and_warmup() {
        let tmp = TempDir::new().expect("tempdir");
        let rt = AgentRuntime::open_with_options(
            Some(tmp.path().to_path_buf()),
            RuntimeOpenOptions::cli_fast(),
        )
        .expect("open cli_fast");

        assert!(
            rt.tool_registry().read().expect("lock").is_empty(),
            "load_tool_indices=false should leave ToolRegistry empty"
        );
        assert!(
            rt.subtool_index().read().expect("lock").is_empty(),
            "load_tool_indices=false should leave SubtoolIndex empty"
        );
        assert!(
            !rt.paths().knowledge_db_path.exists(),
            "open_knowledge=false should not create eaa_knowledge.db on disk"
        );
        assert!(
            rt.startup_warmup_abort
                .lock()
                .expect("lock")
                .is_none(),
            "background_warmup=false should not spawn startup warmup task"
        );
    }

    #[test]
    fn open_with_options_cli_fast_preserves_active_job() {
        let tmp = TempDir::new().expect("tempdir");
        let data_dir = tmp.path().to_path_buf();
        let rt = AgentRuntime::open_with_options(
            Some(data_dir.clone()),
            RuntimeOpenOptions::cli_fast(),
        )
        .expect("open cli_fast");

        let now = chrono::Utc::now();
        let job_id = "job-active-cli-fast";
        rt.storage()
            .create_job(&Job {
                id: job_id.to_string(),
                title: "Active chat job".to_string(),
                source: "chat".to_string(),
                flow_id: None,
                workspace: tmp.path().to_string_lossy().to_string(),
                input_path: None,
                status: JobStatus::Executing,
                tainted: false,
                messages_json: "[]".to_string(),
                active_servers_json: "[]".to_string(),
                step_count: 1,
                verify_attempts: 0,
                token_in: 0,
                token_out: 0,
                cost_usd: 0.0,
                last_error: None,
                created_at: now,
                updated_at: now,
            })
            .expect("create active job");
        drop(rt);

        let rt_cli = AgentRuntime::open_with_options(
            Some(data_dir.clone()),
            RuntimeOpenOptions::cli_fast(),
        )
        .expect("reopen cli_fast");
        let preserved = rt_cli.storage().get_job(job_id).expect("get job");
        assert_eq!(
            preserved.status,
            JobStatus::Executing,
            "cli_fast() must not mark active Executing job as Failed"
        );
        assert!(preserved.last_error.is_none());
        drop(rt_cli);

        assert!(
            RuntimeOpenOptions::default().recover_orphaned_active_jobs,
            "default() should enable orphan recovery"
        );
        assert!(
            !RuntimeOpenOptions::cli_fast().recover_orphaned_active_jobs,
            "cli_fast() should disable orphan recovery"
        );
        let rt_recover = AgentRuntime::open_with_options(
            Some(data_dir),
            RuntimeOpenOptions {
                recover_orphaned_active_jobs: true,
                ..RuntimeOpenOptions::cli_fast()
            },
        )
        .expect("reopen with recover_orphaned_active_jobs=true");
        let recovered = rt_recover.storage().get_job(job_id).expect("get job");
        assert_eq!(
            recovered.status,
            JobStatus::Failed,
            "recover_orphaned_active_jobs=true should recover orphaned Executing job as Failed"
        );
    }

    #[tokio::test]
    async fn fallback_turn_persists_model_attribution_in_chat_logs_and_job_steps() {
        use agent_storage::NewChatLogEntry;
        use llm_gateway::{
            GatewayBackend, GatewayError, GatewayRequestOptions, GatewayResult,
            NormalizedChatResponse, ProviderKind, StreamEventCallback,
        };

        struct TestBackend {
            id: &'static str,
            kind: ProviderKind,
            model: &'static str,
            fail: bool,
        }

        #[async_trait::async_trait]
        impl GatewayBackend for TestBackend {
            fn id(&self) -> &str {
                self.id
            }
            fn kind(&self) -> ProviderKind {
                self.kind
            }
            fn model_name(&self) -> &str {
                self.model
            }
            async fn chat_normalized(
                &self,
                _req: agent_llm::ChatRequest,
                _opts: &GatewayRequestOptions,
            ) -> GatewayResult<NormalizedChatResponse> {
                if self.fail {
                    return Err(GatewayError::Timeout {
                        provider: self.id.to_string(),
                        timeout_secs: 5,
                    });
                }
                Ok(NormalizedChatResponse {
                    content: "fallback answer".to_string(),
                    tool_calls: Vec::new(),
                    usage: llm_gateway::UsageStats {
                        prompt_tokens: 10,
                        completion_tokens: 5,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                    },
                    finish_reason: Some("stop".to_string()),
                    model: self.model.to_string(),
                })
            }
            async fn chat_stream_normalized(
                &self,
                req: agent_llm::ChatRequest,
                opts: &GatewayRequestOptions,
                _on_event: Option<StreamEventCallback>,
            ) -> GatewayResult<NormalizedChatResponse> {
                self.chat_normalized(req, opts).await
            }
        }

        let tmp = TempDir::new().expect("tempdir");
        let rt = AgentRuntime::open_with_options(
            Some(tmp.path().to_path_buf()),
            RuntimeOpenOptions::cli_fast(),
        )
        .expect("open runtime");

        let now = chrono::Utc::now();
        let job_id = "job-attr-fallback";
        let job = Job {
            id: job_id.to_string(),
            title: "Attribution fallback test".to_string(),
            source: "chat".to_string(),
            flow_id: None,
            workspace: tmp.path().to_string_lossy().to_string(),
            input_path: None,
            status: JobStatus::Completed,
            tainted: false,
            messages_json: "[]".to_string(),
            active_servers_json: "[]".to_string(),
            step_count: 1,
            verify_attempts: 0,
            token_in: 10,
            token_out: 5,
            cost_usd: 0.0,
            last_error: None,
            created_at: now,
            updated_at: now,
        };
        rt.storage().create_job(&job).expect("create_job");
        rt.storage()
            .insert_step(&Step {
                id: "step-attr-1".to_string(),
                job_id: job_id.to_string(),
                step_no: 1,
                phase: "execute".to_string(),
                tool_name: None,
                args_json: None,
                result_ref: Some("ok".to_string()),
                status: "ok".to_string(),
                latency_ms: 40,
                created_at: now,
            })
            .expect("insert_step");
        rt.storage()
            .append_chat_log(&NewChatLogEntry::message(
                job_id,
                1,
                "assistant",
                "fallback answer",
            ))
            .expect("append_chat_log");

        let gw = llm_gateway::LlmGateway::builder()
            .add_backend(
                Arc::new(TestBackend {
                    id: "primary-web",
                    kind: ProviderKind::OpenAiCompatible,
                    model: "GPT-4 Turbo",
                    fail: true,
                }),
                None,
            )
            .add_backend(
                Arc::new(TestBackend {
                    id: "ollama-backup",
                    kind: ProviderKind::Ollama,
                    model: "gpt-oss:120b",
                    fail: false,
                }),
                None,
            )
            .primary_route("primary-web")
            .fallback_routes(vec!["ollama-backup".to_string()])
            .build()
            .expect("build gateway");

        let _resp = llm_gateway::scope_job_id(
            job_id,
            gw.chat_gateway(
                agent_llm::ChatRequest {
                    messages: vec![Message::user("Who are you?")],
                    tools: Vec::new(),
                },
                GatewayRequestOptions::default(),
            ),
        )
        .await
        .expect("gateway fallback");

        let served = gw
            .last_served_route_for_job(job_id)
            .expect("served route for job");
        let attr = AgentRuntime::model_attribution_from_served_route(&served);
        rt.apply_model_attribution_to_job(job_id, &attr);

        let logs = rt.storage().list_chat_logs(job_id).expect("list_chat_logs");
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].effective_provider.as_deref(), Some("ollama-backup"));
        assert_eq!(logs[0].effective_model.as_deref(), Some("gpt-oss:120b"));
        assert_eq!(logs[0].requested_route.as_deref(), Some("primary-web"));
        assert!(
            logs[0]
                .fallback_reason
                .as_deref()
                .unwrap_or("")
                .contains("timed out")
        );

        let step_attrs = rt
            .storage()
            .list_step_attributions(job_id)
            .expect("list_step_attributions");
        assert_eq!(step_attrs.len(), 1);
        assert_eq!(
            step_attrs[0].1.effective_provider.as_deref(),
            Some("ollama-backup")
        );
        assert_eq!(
            step_attrs[0].1.effective_model.as_deref(),
            Some("gpt-oss:120b")
        );
        assert_eq!(
            step_attrs[0].1.requested_route.as_deref(),
            Some("primary-web")
        );
        assert!(
            step_attrs[0]
                .1
                .fallback_reason
                .as_deref()
                .unwrap_or("")
                .contains("timed out")
        );
    }

    #[tokio::test]
    async fn swarm_execute_run_persists_fallback_model_attribution_and_distinct_session_id() {
        use agent_storage::{NewChatLogEntry, NewChatSession};
        use agent_types::GatewayRouteConfig;
        use llm_gateway::{
            GatewayError, GatewayResult, WebAccountInfo, WebProviderKind, WebProviderStatus,
            WebSessionTransport, WebStreamEvent,
        };
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio::sync::mpsc;

        struct FailingGeminiTransport;

        #[async_trait::async_trait]
        impl WebSessionTransport for FailingGeminiTransport {
            async fn send_prompt(
                &self,
                _provider: WebProviderKind,
                _request_id: &str,
                _prompt: &str,
                _is_new_chat: bool,
            ) -> GatewayResult<mpsc::Receiver<WebStreamEvent>> {
                Err(GatewayError::Timeout {
                    provider: "web/gemini-default".to_string(),
                    timeout_secs: 5,
                })
            }

            async fn check_status(&self, provider: WebProviderKind) -> WebAccountInfo {
                WebAccountInfo {
                    provider,
                    status: WebProviderStatus::Connected,
                    display_name: Some("test@example.com".to_string()),
                    last_verified_at: Some(1_735_000_000),
                }
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock ollama server");
        let addr = listener.local_addr().expect("local_addr");
        let server_handle = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 65536];
                    let mut total = 0usize;
                    let mut body_start = 0usize;
                    let mut content_len = 0usize;
                    loop {
                        let Ok(n) = socket.read(&mut buf[total..]).await else {
                            return;
                        };
                        if n == 0 {
                            break;
                        }
                        total += n;
                        let text = String::from_utf8_lossy(&buf[..total]);
                        if let Some(hdr_end) = text.find("\r\n\r\n") {
                            body_start = hdr_end + 4;
                            content_len = text[..hdr_end]
                                .lines()
                                .find_map(|line| {
                                    let (k, v) = line.split_once(':')?;
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        v.trim().parse::<usize>().ok()
                                    } else {
                                        None
                                    }
                                })
                                .unwrap_or(0);
                            if total >= body_start + content_len {
                                break;
                            }
                        }
                    }
                    let req_body = String::from_utf8_lossy(
                        &buf[body_start..total.min(body_start + content_len)],
                    );
                    let is_stream = serde_json::from_str::<serde_json::Value>(&req_body)
                        .ok()
                        .and_then(|v| v.get("stream").and_then(|s| s.as_bool()))
                        .unwrap_or(false);
                    if is_stream {
                        let chunk = serde_json::json!({
                            "id": "chatcmpl-s18",
                            "object": "chat.completion.chunk",
                            "model": "gpt-oss:120b",
                            "choices": [{
                                "index": 0,
                                "delta": { "role": "assistant", "content": "Swarm fallback completed." },
                                "finish_reason": "stop"
                            }],
                            "usage": { "prompt_tokens": 12, "completion_tokens": 5, "total_tokens": 17 }
                        });
                        let body = format!("data: {chunk}\n\ndata: [DONE]\n\n");
                        let http = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = socket.write_all(http.as_bytes()).await;
                    } else {
                        let payload = serde_json::json!({
                            "id": "chatcmpl-s18",
                            "object": "chat.completion",
                            "model": "gpt-oss:120b",
                            "choices": [{
                                "index": 0,
                                "message": { "role": "assistant", "content": "Swarm fallback completed." },
                                "finish_reason": "stop"
                            }],
                            "usage": { "prompt_tokens": 12, "completion_tokens": 5, "total_tokens": 17 }
                        })
                        .to_string();
                        let http = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            payload.len(),
                            payload
                        );
                        let _ = socket.write_all(http.as_bytes()).await;
                    }
                    let _ = socket.shutdown().await;
                });
            }
        });

        let tmp = TempDir::new().expect("tempdir");
        let rt = AgentRuntime::open_with_options(
            Some(tmp.path().to_path_buf()),
            RuntimeOpenOptions::cli_fast(),
        )
        .expect("open runtime");
        let mock_base_url = format!("http://{addr}");
        rt.update_config(|cfg| {
            cfg.mcp.servers.clear();
            cfg.gateway.enabled = true;
            cfg.llm.provider = "gemini_web".to_string();
            cfg.llm.model = "web/gemini-default".to_string();
            cfg.gateway.primary_route = Some("web/gemini-default".to_string());
            cfg.gateway.fallback_routes = vec!["ollama-fallback".to_string()];
            cfg.gateway.routes = vec![
                GatewayRouteConfig {
                    id: "web/gemini-default".to_string(),
                    provider: "gemini_web".to_string(),
                    model: "web/gemini/4-hydrogen".to_string(),
                    enabled: true,
                    timeout_secs: Some(5),
                    ..Default::default()
                },
                GatewayRouteConfig {
                    id: "ollama-fallback".to_string(),
                    provider: "ollama".to_string(),
                    base_url: Some(mock_base_url.clone()),
                    model: "gpt-oss:120b".to_string(),
                    enabled: true,
                    timeout_secs: Some(5),
                    ..Default::default()
                },
            ];
        })
        .expect("update config");
        rt.set_web_transport(Arc::new(FailingGeminiTransport));

        // Part A: Real Swarm execution under scope_job_id + persist_job_model_attribution.
        let (run, orchestrator) = rt
            .create_swarm_run(
                StartSwarmInput {
                    prompt: "Tóm tắt ngắn gọn tình hình Q4 2026".to_string(),
                    conversation_id: None,
                    input_path: None,
                    max_rework_rounds: Some(0),
                    skill_hints: None,
                    auto_apply_skill_improvements: Some(false),
                },
                Arc::new(agent_harness::swarm::NoopEventSink),
                None,
            )
            .expect("create_swarm_run");
        let swarm_job_id = run.job_id.clone();

        let _detail = llm_gateway::scope_job_id(
            swarm_job_id.clone(),
            orchestrator.execute_run(&run.id, &[], false),
        )
        .await
        .expect("execute_run");
        rt.persist_job_model_attribution(&swarm_job_id);

        let swarm_logs = rt
            .storage()
            .list_chat_logs(&swarm_job_id)
            .expect("list swarm chat_logs");
        let swarm_assistant = swarm_logs
            .iter()
            .rev()
            .find(|e| e.role == "assistant")
            .expect("swarm assistant chat_log row");
        assert_eq!(
            swarm_assistant.effective_provider.as_deref(),
            Some("ollama-fallback")
        );
        assert_eq!(
            swarm_assistant.effective_model.as_deref(),
            Some("gpt-oss:120b")
        );
        assert_eq!(
            swarm_assistant.requested_route.as_deref(),
            Some("web/gemini-default")
        );
        let swarm_reason = swarm_assistant
            .fallback_reason
            .as_deref()
            .expect("swarm fallback_reason must not be NULL");
        assert!(
            swarm_reason.contains("timed out") || swarm_reason.contains("circuit breaker open"),
            "unexpected fallback_reason: {swarm_reason}"
        );

        // Part B: Distinct chat_sessions.id != job_id must backfill BOTH session_id and job_id rows.
        let now = chrono::Utc::now();
        let distinct_job_id = "job-s18-distinct";
        let distinct_session_id = "sess-s18-distinct";
        rt.storage()
            .create_job(&Job {
                id: distinct_job_id.to_string(),
                title: "Distinct session attribution test".to_string(),
                source: "swarm".to_string(),
                flow_id: None,
                workspace: tmp.path().to_string_lossy().to_string(),
                input_path: None,
                status: JobStatus::Completed,
                tainted: false,
                messages_json: "[]".to_string(),
                active_servers_json: "[]".to_string(),
                step_count: 1,
                verify_attempts: 0,
                token_in: 12,
                token_out: 5,
                cost_usd: 0.0,
                last_error: None,
                created_at: now,
                updated_at: now,
            })
            .expect("create distinct job");
        rt.storage()
            .upsert_chat_session(&NewChatSession {
                id: distinct_session_id.to_string(),
                job_id: Some(distinct_job_id.to_string()),
                workspace_id: None,
                title: "Distinct session".to_string(),
                model_route: Some("web/gemini-default".to_string()),
                status: "active".to_string(),
            })
            .expect("upsert distinct chat session");
        rt.storage()
            .append_chat_log(&NewChatLogEntry::message(
                distinct_job_id,
                1,
                "assistant",
                "swarm row keyed by job_id",
            ))
            .expect("append job_id assistant row");
        rt.storage()
            .append_chat_log(&NewChatLogEntry::message(
                distinct_session_id,
                1,
                "assistant",
                "row keyed by distinct session_id",
            ))
            .expect("append session_id assistant row");

        let cfg = rt.config_snapshot();
        let provider = rt
            .build_runtime_provider(
                &cfg,
                ProviderPurpose::Chat {
                    prompt: "test distinct".to_string(),
                },
                None,
            )
            .expect("build runtime provider");
        let _resp = llm_gateway::scope_job_id(
            distinct_job_id.to_string(),
            provider.chat(agent_llm::ChatRequest {
                messages: vec![Message::user("test distinct")],
                tools: Vec::new(),
            }),
        )
        .await
        .expect("scoped chat fallback");

        rt.persist_job_model_attribution(distinct_job_id);

        for target_id in [distinct_job_id, distinct_session_id] {
            let rows = rt.storage().list_chat_logs(target_id).expect("list chat_logs");
            assert_eq!(rows.len(), 1, "expected 1 row for {target_id}");
            assert_eq!(
                rows[0].effective_provider.as_deref(),
                Some("ollama-fallback"),
                "effective_provider for {target_id}"
            );
            assert_eq!(
                rows[0].effective_model.as_deref(),
                Some("gpt-oss:120b"),
                "effective_model for {target_id}"
            );
            assert_eq!(
                rows[0].requested_route.as_deref(),
                Some("web/gemini-default"),
                "requested_route for {target_id}"
            );
            let reason = rows[0]
                .fallback_reason
                .as_deref()
                .expect("fallback_reason must not be NULL");
            assert!(
                reason.contains("timed out") || reason.contains("circuit breaker open"),
                "unexpected fallback_reason for {target_id}: {reason}"
            );
        }

        server_handle.abort();
    }

    #[tokio::test]
    async fn rerun_swarm_invalidates_cache_defaults_to_10_and_picks_up_new_skill() {
        let data_dir = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(data_dir.path().to_path_buf())).unwrap();

        // Warm skills cache before adding a new skill directly on disk.
        let initial_skills = rt.list_skills().unwrap();
        assert!(!initial_skills.iter().any(|s| s.id == "fresh-disk-rerun-skill"));

        // First run with default max_rework_rounds (None -> 10) and no skill hints.
        let (orig_run, orig_orch) = rt
            .create_swarm_run(
                StartSwarmInput {
                    prompt: "Áp dụng quy trình kiểm tra nội bộ FreshDiskRerunToken".to_string(),
                    conversation_id: None,
                    input_path: None,
                    max_rework_rounds: None,
                    skill_hints: None,
                    auto_apply_skill_improvements: Some(false),
                },
                Arc::new(agent_harness::swarm::NoopEventSink),
                Some("scripted"),
            )
            .unwrap();
        assert_eq!(orig_run.max_rework_rounds, 10);
        let orig_detail = orig_orch.execute_run(&orig_run.id, &[], false).await.unwrap();
        assert_eq!(orig_detail.run.status, agent_types::SwarmStatus::Completed);
        assert!(
            !orig_detail
                .run
                .selected_skills
                .iter()
                .any(|s| s == "fresh-disk-rerun-skill")
        );

        // Write a brand-new matching skill directly to disk bypassing save_skill (stale cache!).
        let skill_dir = rt.paths().skills_dir.join("fresh-disk-rerun-skill");
        std::fs::create_dir_all(&skill_dir).unwrap();
        let skill_path = skill_dir.join("SKILL.md");
        std::fs::write(
            &skill_path,
            "---\nname: fresh-disk-rerun-skill\ndescription: Skill kiểm tra nội bộ FreshDiskRerunToken.\ntags:\n  - freshdiskreruntoken\n  - noi bo\nversion: 1.0.0\n---\n\n# Fresh Disk Rerun Skill\n\nAlways apply FreshDiskRerunToken checklist.\n",
        )
        .unwrap();

        // Rerun with max_rework_rounds > 10 should clamp to 10, invalidate cache, and pick up the new skill!
        let (rerun, rerun_orch) = rt
            .rerun_swarm(
                RerunSwarmInput {
                    swarm_id: orig_run.id.clone(),
                    max_rework_rounds: Some(25),
                    skill_hints: None,
                    auto_apply_skill_improvements: Some(false),
                },
                Arc::new(agent_harness::swarm::NoopEventSink),
                Some("scripted"),
            )
            .unwrap();
        assert_ne!(rerun.id, orig_run.id);
        assert_eq!(rerun.max_rework_rounds, 10);
        assert_eq!(rerun.user_prompt, orig_run.user_prompt);
        assert!(
            rt.list_skills()
                .unwrap()
                .iter()
                .any(|s| s.id == "fresh-disk-rerun-skill"),
            "invalidate_skills_cache() must make list_skills() see the newly added skill"
        );

        let rerun_detail = rerun_orch.execute_run(&rerun.id, &[], false).await.unwrap();
        assert_eq!(rerun_detail.run.status, agent_types::SwarmStatus::Completed);
        assert!(
            rerun_detail
                .run
                .selected_skills
                .iter()
                .any(|s| s == "fresh-disk-rerun-skill"),
            "rerun_swarm must pick up newly written .md skill from disk, got {:?}",
            rerun_detail.run.selected_skills
        );
    }

    #[tokio::test]
    async fn create_swarm_run_for_run_followup_on_completed_session_preserves_workspace_and_holds_guard()
    {
        let data_dir = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(data_dir.path().to_path_buf())).unwrap();
        rt.update_config(|cfg| {
            cfg.llm.provider = "scripted".to_string();
            cfg.mcp.servers.clear();
        })
        .unwrap();

        let (initial_run, initial_orch, initial_guard) = rt
            .create_swarm_run_for_run(
                StartSwarmInput {
                    prompt: "Tạo báo cáo quý IV".to_string(),
                    conversation_id: None,
                    input_path: None,
                    max_rework_rounds: Some(1),
                    skill_hints: None,
                    auto_apply_skill_improvements: Some(false),
                },
                Arc::new(agent_harness::swarm::NoopEventSink),
                Some("scripted"),
            )
            .unwrap();
        assert!(
            rt.is_job_locked(&initial_run.job_id),
            "initial run must hold JobRunGuard"
        );
        let orig_job = rt.storage().get_job(&initial_run.job_id).unwrap();
        let orig_ws = orig_job.workspace.clone();

        let detail = initial_orch
            .execute_run(&initial_run.id, &[], false)
            .await
            .unwrap();
        assert_eq!(detail.run.status, agent_types::SwarmStatus::Completed);
        drop(initial_guard);
        assert!(!rt.is_job_locked(&initial_run.job_id));

        let (followup_run, _followup_orch, followup_guard) = rt
            .create_swarm_run_for_run(
                StartSwarmInput {
                    prompt: "Bổ sung phần kiến nghị cho báo cáo".to_string(),
                    conversation_id: Some(initial_run.job_id.clone()),
                    input_path: None,
                    max_rework_rounds: Some(1),
                    skill_hints: None,
                    auto_apply_skill_improvements: Some(false),
                },
                Arc::new(agent_harness::swarm::NoopEventSink),
                Some("scripted"),
            )
            .unwrap();
        assert_eq!(followup_run.job_id, initial_run.job_id);
        assert_ne!(followup_run.id, initial_run.id);

        let followup_job = rt.storage().get_job(&followup_run.job_id).unwrap();
        assert_eq!(
            followup_job.workspace, orig_ws,
            "follow-up swarm run must preserve existing workspace"
        );

        let chat_logs = rt.storage().list_chat_logs(&initial_run.job_id).unwrap();
        assert!(
            chat_logs
                .iter()
                .any(|l| l.content.contains("Tạo báo cáo quý IV")),
            "follow-up swarm run must preserve prior history: {chat_logs:?}"
        );
        assert!(
            chat_logs
                .iter()
                .any(|l| l.content.contains("Bổ sung phần kiến nghị")),
            "follow-up swarm run must record new prompt: {chat_logs:?}"
        );

        // The returned guard must block a concurrent follow-up call.
        assert!(rt.is_job_locked(&initial_run.job_id));
        let busy_err = rt
            .create_swarm_run_for_run(
                StartSwarmInput {
                    prompt: "Gửi chồng lên lượt đang giữ guard".to_string(),
                    conversation_id: Some(initial_run.job_id.clone()),
                    input_path: None,
                    max_rework_rounds: Some(1),
                    skill_hints: None,
                    auto_apply_skill_improvements: Some(false),
                },
                Arc::new(agent_harness::swarm::NoopEventSink),
                Some("scripted"),
            )
            .err()
            .expect("concurrent create_swarm_run_for_run must fail while guard is held");
        let expected = format!(
            "Phiên làm việc `{}` đang chạy hoặc đang chờ xử lý; vui lòng đợi lượt hiện tại hoàn tất.",
            initial_run.job_id
        );
        assert_eq!(busy_err.to_string(), expected);
        drop(followup_guard);
    }

    #[tokio::test]
    async fn create_swarm_run_for_run_rejects_when_job_guard_is_held() {
        let data_dir = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(data_dir.path().to_path_buf())).unwrap();
        rt.update_config(|cfg| {
            cfg.llm.provider = "scripted".to_string();
            cfg.mcp.servers.clear();
        })
        .unwrap();

        let (run, orchestrator) = rt
            .create_swarm_run(
                StartSwarmInput {
                    prompt: "Lượt đầu tiên".to_string(),
                    conversation_id: None,
                    input_path: None,
                    max_rework_rounds: Some(1),
                    skill_hints: None,
                    auto_apply_skill_improvements: Some(false),
                },
                Arc::new(agent_harness::swarm::NoopEventSink),
                Some("scripted"),
            )
            .unwrap();
        let detail = orchestrator.execute_run(&run.id, &[], false).await.unwrap();
        assert_eq!(detail.run.status, agent_types::SwarmStatus::Completed);

        let held_guard = rt.try_acquire_job_guard(&run.job_id).unwrap();
        let err = rt
            .create_swarm_run_for_run(
                StartSwarmInput {
                    prompt: "Thử tiếp tục khi guard đang bị giữ".to_string(),
                    conversation_id: Some(run.job_id.clone()),
                    input_path: None,
                    max_rework_rounds: Some(1),
                    skill_hints: None,
                    auto_apply_skill_improvements: Some(false),
                },
                Arc::new(agent_harness::swarm::NoopEventSink),
                Some("scripted"),
            )
            .err()
            .expect("must fail when JobRunGuard is genuinely held");
        let expected = format!(
            "Phiên làm việc `{}` đang chạy hoặc đang chờ xử lý; vui lòng đợi lượt hiện tại hoàn tất.",
            run.job_id
        );
        assert_eq!(err.to_string(), expected);
        drop(held_guard);
    }

    #[test]
    fn continuation_followup_matches_spatial_arch_verbs_and_carries_four_servers() {
        for msg in [
            "đổi cầu thang sang bên trái",
            "mở rộng phòng khách thêm 1m",
            "thu hẹp hành lang 200mm",
            "di chuyển cửa chính về giữa",
            "tách phòng ngủ lớn thành 2 phòng",
            "xoay khối nhà 90 độ",
        ] {
            assert!(
                AgentRuntime::is_continuation_followup(msg),
                "expected continuation match for `{msg}`"
            );
        }
        assert!(
            !AgentRuntime::is_continuation_followup("báo cáo quý 3 năm nay"),
            "unrelated prompt must not trigger continuation"
        );

        let tmp = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(tmp.path().to_path_buf())).unwrap();
        rt.update_config(|cfg| {
            cfg.llm.provider = "scripted".to_string();
            cfg.mcp.servers.insert(
                "cad".into(),
                McpServerConfig::stdio("mock", vec!["--app".into(), "cad".into()]),
            );
            cfg.mcp.servers.insert(
                "solid".into(),
                McpServerConfig::stdio("mock", vec!["--app".into(), "solid".into()]),
            );
            cfg.mcp.servers.insert(
                "vector".into(),
                McpServerConfig::stdio("mock", vec!["--app".into(), "vector".into()]),
            );
        })
        .unwrap();

        let job_id = rt
            .chat_send(
                "vẽ 1 ngôi nhà 2 tầng 8x24m",
                None,
                None,
                Some("scripted"),
            )
            .unwrap();
        let mut job = rt.storage().get_job(&job_id).unwrap();
        job.active_servers_json = serde_json::json!(["cad", "solid", "vector", "board"]).to_string();
        job.status = JobStatus::Completed;
        rt.storage().update_job(&job).unwrap();

        let followup_id = rt
            .chat_send(
                "đổi cầu thang sang bên trái",
                Some(&job_id),
                None,
                Some("scripted"),
            )
            .unwrap();
        let updated = rt.storage().get_job(&followup_id).unwrap();
        let servers: Vec<String> = serde_json::from_str(&updated.active_servers_json).unwrap();
        assert!(servers.contains(&"cad".to_string()), "got {servers:?}");
        assert!(servers.contains(&"solid".to_string()), "got {servers:?}");
        assert!(servers.contains(&"vector".to_string()), "got {servers:?}");
        assert!(servers.contains(&"board".to_string()), "got {servers:?}");
        let msgs: Vec<Message> = serde_json::from_str(&updated.messages_json).unwrap();
        let sys_msg = msgs.iter().find(|m| m.role == MessageRole::System).unwrap();
        assert!(
            !sys_msg.content.contains("Direct text mode:"),
            "promoted continuation follow-up must NOT stay in direct-text mode: {}",
            sys_msg.content
        );
        assert!(
            sys_msg.content.contains("cad") || servers.contains(&"cad".to_string()),
            "expected active cad context in follow-up system prompt"
        );
    }

    #[tokio::test]
    async fn attributing_llm_provider_preserves_per_turn_fallback_attribution() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::open(
            &tmp.path().join("sys.db"),
            &tmp.path().join("snaps"),
        )
        .unwrap();
        let job_id = "job-fallback-per-turn".to_string();
        let now = Utc::now();
        storage
            .create_job(&Job {
                id: job_id.clone(),
                title: "per turn attr".to_string(),
                source: "chat".to_string(),
                flow_id: None,
                workspace: tmp.path().to_string_lossy().to_string(),
                input_path: None,
                status: JobStatus::Executing,
                tainted: false,
                messages_json: "[]".to_string(),
                active_servers_json: "[]".to_string(),
                step_count: 1,
                verify_attempts: 0,
                token_in: 0,
                token_out: 0,
                cost_usd: 0.0,
                last_error: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        let turn = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let turn_cb = Arc::clone(&turn);
        let inner = Arc::new(agent_llm::ScriptedProvider::new(vec![
            agent_llm::ChatResponse {
                content: "call 1".to_string(),
                tool_calls: Vec::new(),
                usage: agent_llm::TokenUsage {
                    prompt_tokens: 1,
                    completion_tokens: 1,
                },
            },
            agent_llm::ChatResponse {
                content: "call 2".to_string(),
                tool_calls: Vec::new(),
                usage: agent_llm::TokenUsage {
                    prompt_tokens: 1,
                    completion_tokens: 1,
                },
            },
        ]));
        let wrapper = AttributingLlmProvider::new(
            inner,
            storage.clone(),
            job_id.clone(),
            Arc::new(move || {
                let n = turn_cb.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    Some(ModelAttribution {
                        effective_provider: Some("ollama-fallback".to_string()),
                        effective_model: Some("gpt-oss:120b".to_string()),
                        requested_route: Some("ollama-primary".to_string()),
                        fallback_reason: Some("empty assistant reply".to_string()),
                    })
                } else {
                    Some(ModelAttribution {
                        effective_provider: Some("ollama-primary".to_string()),
                        effective_model: Some("deepseek-v4.1-flash".to_string()),
                        requested_route: Some("ollama-primary".to_string()),
                        fallback_reason: None,
                    })
                }
            }),
        );

        let req = agent_llm::ChatRequest {
            messages: vec![Message::user("hi")],
            tools: Vec::new(),
        };
        let _ = wrapper.chat(req.clone()).await.unwrap();
        // Harness records step #1 after call 1 returns.
        storage
            .insert_step(&Step {
                id: "step-1".to_string(),
                job_id: job_id.clone(),
                step_no: 1,
                phase: "executing".to_string(),
                tool_name: Some("search_available_tools".to_string()),
                args_json: None,
                result_ref: None,
                status: "policy_denied".to_string(),
                latency_ms: 0,
                created_at: Utc::now(),
            })
            .unwrap();

        // Call 2 runs on primary; BEFORE call 2 executes, wrapper flushes call 1's fallback attr onto step-1.
        let _ = wrapper.chat(req).await.unwrap();
        storage
            .insert_step(&Step {
                id: "step-2".to_string(),
                job_id: job_id.clone(),
                step_no: 2,
                phase: "executing".to_string(),
                tool_name: Some("cad__save".to_string()),
                args_json: None,
                result_ref: None,
                status: "ok".to_string(),
                latency_ms: 0,
                created_at: Utc::now(),
            })
            .unwrap();
        assert!(wrapper.flush_pending());

        let attrs = storage.list_step_attributions(&job_id).unwrap();
        let by_id: HashMap<String, ModelAttribution> = attrs.into_iter().collect();
        assert_eq!(
            by_id["step-1"].effective_provider.as_deref(),
            Some("ollama-fallback")
        );
        assert_eq!(
            by_id["step-1"].effective_model.as_deref(),
            Some("gpt-oss:120b")
        );
        assert_eq!(
            by_id["step-1"].fallback_reason.as_deref(),
            Some("empty assistant reply")
        );
        assert_eq!(
            by_id["step-2"].effective_provider.as_deref(),
            Some("ollama-primary")
        );
        assert_eq!(
            by_id["step-2"].effective_model.as_deref(),
            Some("deepseek-v4.1-flash")
        );
    }

    #[test]
    fn clarification_submit_auto_defaults_and_chat_reply_unblocks_awaiting_input() {
        let tmp = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(tmp.path().to_path_buf())).unwrap();
        rt.update_config(|cfg| {
            cfg.llm.provider = "scripted".to_string();
        })
        .unwrap();

        assert!(AgentRuntime::is_delegate_to_agent_defaults("bạn tự chọn hợp lý giúp tôi"));
        assert!(AgentRuntime::is_delegate_to_agent_defaults("use defaults"));
        assert!(!AgentRuntime::is_delegate_to_agent_defaults("chiều cao tầng 3600mm"));

        let job_id = rt.chat_send("vẽ nhà 8x24m", None, None, Some("scripted")).unwrap();
        let mut job = rt.storage().get_job(&job_id).unwrap();
        job.status = JobStatus::AwaitingInput;
        rt.storage().update_job(&job).unwrap();

        let q_json = serde_json::to_string(&vec![ClarificationQuestion {
            id: "floor_height_mm".to_string(),
            prompt: "Chiều cao mỗi tầng?".to_string(),
            input_type: agent_types::ClarificationInputType::Select,
            required: true,
            options: vec![agent_types::ClarificationOption {
                value: "3300".to_string(),
                label: "3.3m".to_string(),
            }],
            default: Some(json!("3300")),
            validation: None,
        }])
        .unwrap();
        rt.storage()
            .create_clarification(&agent_storage::NewClarification::new(
                &job_id,
                1,
                "cad.draft",
                "Thiếu chiều cao tầng",
                &q_json,
            ))
            .unwrap();

        // Replying in chat directly while AwaitingInput resolves pending clarification with defaults.
        let _ = rt
            .chat_send("bạn tự chọn hợp lý", Some(&job_id), None, Some("scripted"))
            .unwrap();
        let updated = rt.storage().get_job(&job_id).unwrap();
        assert_eq!(updated.status, JobStatus::Queued);
        assert!(rt.get_pending_clarification(&job_id).unwrap().is_none());
        let msgs: Vec<Message> = serde_json::from_str(&updated.messages_json).unwrap();
        assert!(
            msgs.last().unwrap().content.contains(r#"mode="defaults""#)
                && msgs.last().unwrap().content.contains("3300")
        );
    }

    #[test]
    fn design_project_layout_snapshot_diff_forward_revert_and_fresh_session_reload() {
        let tmp = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(tmp.path().to_path_buf())).unwrap();
        rt.update_config(|cfg| {
            cfg.llm.provider = "scripted".to_string();
            cfg.mcp.servers.insert(
                "cad".into(),
                McpServerConfig::stdio("mock", vec!["--app".into(), "cad".into()]),
            );
            cfg.mcp.servers.insert(
                "vector".into(),
                McpServerConfig::stdio("mock", vec!["--app".into(), "vector".into()]),
            );
        })
        .unwrap();

        let proj = rt
            .create_or_attach_design_project(
                Some("nha-8x24"),
                "Nhà 2 tầng 8x24m",
                "cad.house",
                Some("Brief ban đầu"),
                None,
            )
            .unwrap();
        let root = PathBuf::from(&proj.root_path);
        assert!(root.join("project.json").is_file());
        assert!(root.join("brief.md").is_file());
        assert!(root.join("current").is_dir());
        assert!(root.join("revisions").is_dir());
        assert!(root.join("_checkpoints").is_dir());
        assert!(root.join("inputs").is_dir());

        let scratch_dxf = tmp.path().join("floorplan.dxf");
        fs::write(&scratch_dxf, "DXF-V1").unwrap();
        let v1_manifest = json!({"stairs":[{"id":"main","side":"right"}]}).to_string();
        let v1 = rt
            .snapshot_project_revision(
                &proj.slug,
                "detail-2d",
                DesignProjectPhase::Detail2d,
                "vẽ tầng 1 và tầng 2",
                &v1_manifest,
                &[scratch_dxf.clone()],
                None,
                None,
            )
            .unwrap();
        assert_eq!(v1.rev_no, 1);
        assert_eq!(
            fs::read_to_string(root.join("current/floorplan.dxf")).unwrap(),
            "DXF-V1"
        );

        fs::write(&scratch_dxf, "DXF-V2").unwrap();
        let v2_manifest = json!({"stairs":[{"id":"main","side":"left"}]}).to_string();
        let v2 = rt
            .snapshot_project_revision(
                &proj.slug,
                "move-stair-left",
                DesignProjectPhase::Iterating,
                "đổi cầu thang sang bên trái",
                &v2_manifest,
                &[scratch_dxf],
                None,
                None,
            )
            .unwrap();
        assert_eq!(v2.rev_no, 2);

        let diff = rt.diff_project_revisions(&proj.slug, 1, 2).unwrap();
        assert_eq!(diff.changed_fields[0].path, "stairs[0].side");

        // Fresh session attached to project injects <active_design_project> and domain servers.
        let (job_id, _guard) = rt
            .chat_send_with_project(
                "đổi cầu thang sang bên trái",
                None,
                Some(&proj.slug),
                None,
                Some("scripted"),
            )
            .unwrap();
        let job = rt.storage().get_job(&job_id).unwrap();
        let servers: Vec<String> = serde_json::from_str(&job.active_servers_json).unwrap();
        assert!(servers.contains(&"cad".to_string()));
        let msgs: Vec<Message> = serde_json::from_str(&job.messages_json).unwrap();
        let user_msg = msgs.iter().rev().find(|m| m.role == MessageRole::User).unwrap();
        assert!(user_msg.content.contains("<active_design_project>"));
        assert!(user_msg.content.contains("active_rev: v2"));

        // Non-destructive forward-revert restores current/floorplan.dxf to V1 as v3.
        let v3 = rt
            .rollback_project_revision(&proj.slug, 1, Some(&job_id), None)
            .unwrap();
        assert_eq!(v3.rev_no, 3);
        assert_eq!(v3.label, "revert-to-v1");
        assert_eq!(
            fs::read_to_string(root.join("current/floorplan.dxf")).unwrap(),
            "DXF-V1"
        );
    }

    #[test]
    fn design_project_collect_workspace_outputs_discovers_subdir_manifest_and_ignores_reserved() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path();

        // Root has empty placeholder manifest.
        fs::write(ws.join("manifest.json"), "{}").unwrap();

        // Subdir outputs (e.g., LLM wrote into dxf/ and dxf/nested/).
        fs::create_dir_all(ws.join("dxf/nested")).unwrap();
        let real_manifest = json!({
            "plot": { "width": 8000, "depth": 24000 },
            "floors": [{ "name": "Floor 1", "rooms": [] }],
            "stairs": [{ "id": "main", "side": "right" }]
        })
        .to_string();
        fs::write(ws.join("dxf/manifest.json"), &real_manifest).unwrap();
        fs::write(ws.join("dxf/house.dxf"), "DXF").unwrap();
        fs::write(ws.join("dxf/house.png"), "PNG").unwrap();
        fs::write(ws.join("dxf/nested/detail.svg"), "SVG").unwrap();
        fs::write(ws.join("dxf/notes.txt"), "ignore non-design").unwrap();

        // Reserved directories must be ignored completely (even if they hold a floors manifest).
        for (dir, file) in [
            ("revisions/v001-old", "old.dxf"),
            ("current", "stale.dxf"),
            ("tmp", "scratch.dxf"),
            (".git", "blob.png"),
            ("node_modules/pkg", "icon.svg"),
        ] {
            let p = ws.join(dir);
            fs::create_dir_all(&p).unwrap();
            fs::write(p.join(file), "STALE").unwrap();
        }
        fs::write(
            ws.join("revisions/v001-old/manifest.json"),
            r#"{"floors":[{"name":"OLD_REVISION_DECOY"}],"extra":"zzzzzzzzzzzzzzzzzzzzzzzz"}"#,
        )
        .unwrap();

        let (artifacts, discovered_manifest) = collect_project_workspace_outputs(ws);
        let names: Vec<String> = artifacts
            .iter()
            .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_string))
            .collect();
        assert_eq!(names, vec!["house.dxf", "house.png", "detail.svg"]);
        assert_eq!(discovered_manifest.as_deref(), Some(real_manifest.as_str()));
    }

    #[test]
    fn design_project_format_active_context_compacts_large_manifest_preserving_floor2_and_stairs() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("proj");
        fs::create_dir_all(&ws).unwrap();

        let f1_rooms: Vec<Value> = (0..40)
            .map(|i| {
                json!({
                    "id": format!("f1_room_{i:02}"),
                    "name": format!("Phong Chuc Nang {i:02}"),
                    "kind": "living",
                    "bounds": [0, i * 1000, 4000, (i + 1) * 1000],
                    "notes": "Ghi chu chi tiet kich thuoc cua va vat lieu hoan thien noi that tang 1"
                })
            })
            .collect();

        let manifest_val = json!({
            "plot": { "width": 8000, "depth": 24000 },
            "floors": [
                { "name": "Floor 1", "offset_x_mm": 0, "rooms": f1_rooms },
                {
                    "name": "Floor 2",
                    "offset_x_mm": 12000,
                    "rooms": [
                        { "id": "f2_master", "name": "Phong Ngu Master", "bounds": [0, 0, 8000, 6000] }
                    ]
                }
            ],
            "stairs": [
                { "id": "main_stair", "side": "right", "bounds": [5200, 9000, 7800, 13000] }
            ]
        });
        let pretty = serde_json::to_string_pretty(&manifest_val).unwrap();
        assert!(
            pretty.len() > 10_000,
            "expected pretty manifest > 10 KB, got {} bytes",
            pretty.len()
        );
        fs::write(ws.join("manifest.json"), &pretty).unwrap();

        let proj = DesignProjectRecord {
            id: "proj-test-8x24".to_string(),
            slug: "nha-8x24".to_string(),
            name: "Nha 8x24".to_string(),
            domain: "cad.house".to_string(),
            phase: DesignProjectPhase::Detail2d,
            root_path: ws.to_string_lossy().to_string(),
            latest_manifest_json: None,
            active_revision_id: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };

        let ctx = AgentRuntime::format_active_project_context(&proj, 1);
        assert!(
            ctx.contains("\"offset_x_mm\":12000"),
            "compact manifest must preserve Floor 2 offset_x_mm"
        );
        assert!(
            ctx.contains("\"stairs\":[{\"") && ctx.contains("main_stair"),
            "compact manifest must preserve stairs[]"
        );
        assert!(
            ctx.contains("f2_master"),
            "compact manifest must preserve Floor 2 rooms"
        );
        assert!(ctx.contains("offset_x_mm"));
        assert!(ctx.contains("project root workspace"));
        assert!(ctx.contains("doc__floorplan_to_dxf"));
        assert!(ctx.contains("doc__floorplan_to_solid"));
    }

    #[test]
    fn design_project_snapshot_revision_strips_active_project_xml() {
        let tmp = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(tmp.path().to_path_buf())).unwrap();
        let proj = rt
            .create_or_attach_design_project(
                Some("nha-strip-xml"),
                "Nhà test strip XML",
                "cad.house",
                None,
                None,
            )
            .unwrap();
        let manifest = json!({"stairs":[{"id":"main","side":"left"}]}).to_string();

        let wrapped = "<active_design_project>\nslug: nha-strip-xml\nactive_rev: v1\n</active_design_project>\n\nđổi cầu thang sang bên trái";
        let v1 = rt
            .snapshot_project_revision(
                &proj.slug,
                "move-left",
                DesignProjectPhase::Iterating,
                wrapped,
                &manifest,
                &[],
                None,
                None,
            )
            .unwrap();
        assert_eq!(v1.instruction, "đổi cầu thang sang bên trái");

        let plain = "thêm cửa sổ phòng khách";
        let v2 = rt
            .snapshot_project_revision(
                &proj.slug,
                "add-window",
                DesignProjectPhase::Iterating,
                plain,
                &manifest,
                &[],
                None,
                None,
            )
            .unwrap();
        assert_eq!(v2.instruction, plain);

        let xml_only = "<active_design_project>\nslug: nha-strip-xml\n</active_design_project>";
        let v3 = rt
            .snapshot_project_revision(
                &proj.slug,
                "xml-only",
                DesignProjectPhase::Iterating,
                xml_only,
                &manifest,
                &[],
                None,
                None,
            )
            .unwrap();
        assert_eq!(v3.instruction, xml_only);
    }

    #[test]
    fn trace_summary_cache_stores_refs_without_base64_and_flags_kb_event() {
        let data_dir = TempDir::new().unwrap();
        let rt = AgentRuntime::open_with_options(
            Some(data_dir.path().to_path_buf()),
            RuntimeOpenOptions::cli_fast(),
        )
        .unwrap();
        let job_id = "j-trace-lite";
        let png = data_dir.path().join("preview.png");
        fs::write(&png, b"\x89PNG\r\n\x1a\nhello").unwrap();
        let mut refs = Vec::new();
        for i in 0..(MAX_TRACE_PREVIEW_REFS + 5) {
            refs.push(json!({
                "sourcePath": format!("doc_{i}.docx"),
                "pngPath": png.to_string_lossy()
            }));
        }
        let trace_path = rt.paths.traces_dir.join(format!("{job_id}.jsonl"));
        let ev1 = json!({
            "event": "knowledge_refreshed",
            "data": { "knowledge_citations": [], "knowledge_citation_hits": [] }
        });
        let ev2 = json!({
            "event": "visual_preview_rendered",
            "data": { "previews": refs }
        });
        fs::write(&trace_path, format!("{ev1}\n{ev2}\n")).unwrap();

        let summary = rt.read_trace_summary_cached(job_id);
        assert!(summary.has_persisted_kb_event);
        assert_eq!(summary.preview_refs.len(), MAX_TRACE_PREVIEW_REFS);
        let hydrated = hydrate_preview_images(&summary.preview_refs);
        assert_eq!(hydrated.len(), MAX_TRACE_PREVIEW_REFS);
        assert!(hydrated[0].data_url.starts_with("data:image/png;base64,"));
    }

    #[test]
    fn bounded_lru_set_and_delete_conversation_evict_citation_hits() {
        let mut lru: BoundedLru<String, usize> = BoundedLru::new(2);
        lru.insert("a".into(), 1);
        lru.insert("b".into(), 2);
        assert_eq!(lru.get(&"a".into()), Some(&1)); // promote "a"
        lru.insert("c".into(), 3); // evicts "b"
        assert!(lru.contains_key(&"a".into()));
        assert!(!lru.contains_key(&"b".into()));
        assert!(lru.contains_key(&"c".into()));

        let mut set: BoundedSet<String> = BoundedSet::new(2);
        assert!(set.insert("x".into()));
        assert!(set.insert("y".into()));
        assert!(!set.insert("x".into()));
        assert!(set.insert("z".into()));
        assert_eq!(set.len(), 2);
        assert!(!set.contains(&"x".into()));

        let data_dir = TempDir::new().unwrap();
        let rt = AgentRuntime::open_with_options(
            Some(data_dir.path().to_path_buf()),
            RuntimeOpenOptions::cli_fast(),
        )
        .unwrap();
        let now = Utc::now();
        let job_id = "j-del-cit";
        rt.storage()
            .create_job(&Job {
                id: job_id.to_string(),
                title: "cit".to_string(),
                source: "chat".to_string(),
                flow_id: None,
                workspace: data_dir.path().to_string_lossy().to_string(),
                input_path: None,
                status: JobStatus::Completed,
                tainted: false,
                messages_json: "[]".to_string(),
                active_servers_json: "[]".to_string(),
                step_count: 0,
                verify_attempts: 0,
                token_in: 0,
                token_out: 0,
                cost_usd: 0.0,
                last_error: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        rt.record_job_citation_hits(job_id, Vec::new());
        assert!(
            rt.job_citation_hits
                .read()
                .unwrap()
                .contains_key(&job_id.to_string())
        );
        rt.delete_conversation(job_id).unwrap();
        assert!(
            !rt.job_citation_hits
                .read()
                .unwrap()
                .contains_key(&job_id.to_string())
        );
    }

    #[test]
    fn delete_flow_prunes_cron_last_fired() {
        let data_dir = TempDir::new().unwrap();
        let rt = AgentRuntime::open_with_options(
            Some(data_dir.path().to_path_buf()),
            RuntimeOpenOptions::cli_fast(),
        )
        .unwrap();
        fs::create_dir_all(&rt.paths.flows_dir).unwrap();
        let flow_file = rt.paths.flows_dir.join("flow-prune.json");
        fs::write(&flow_file, "{}").unwrap();
        {
            let mut map = rt.cron_last_fired.lock().unwrap();
            map.insert("flow-prune::n1".to_string(), Instant::now());
            map.insert("flow-other::n1".to_string(), Instant::now());
        }
        rt.delete_flow("flow-prune").unwrap();
        assert!(!flow_file.exists());
        let map = rt.cron_last_fired.lock().unwrap();
        assert!(!map.contains_key("flow-prune::n1"));
        assert!(map.contains_key("flow-other::n1"));
    }

    #[tokio::test]
    async fn install_app_zalo_uses_local_session_binary_before_downloading() {
        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("data");
        let rt = AgentRuntime::open_with_options(
            Some(data_dir.clone()),
            RuntimeOpenOptions::cli_fast(),
        )
        .unwrap();

        let v018 = data_dir.join("apps").join("zalo").join("0.1.8");
        let v021 = data_dir.join("apps").join("zalo").join("0.2.1");
        fs::create_dir_all(v018.join("accounts")).unwrap();
        fs::create_dir_all(&v021).unwrap();

        let bin_018 = v018.join("ctdozlite-0.1.8-portable-windows-x86_64.exe");
        let bin_021 = v021.join("ctdozlite-0.2.1-portable-windows-x86_64.exe");
        fs::write(&bin_018, b"zalo-018-real").unwrap();
        fs::write(&bin_021, b"zalo-021-empty").unwrap();
        fs::write(v018.join("session.json"), br#"{"uid":"42"}"#).unwrap();
        fs::write(v018.join("accounts").join("42_history.db"), b"history-bytes").unwrap();
        fs::write(v021.join("zalo_history.db"), b"").unwrap();

        rt.update_config(|cfg| {
            cfg.mcp.servers.clear();
            cfg.craft.manifest_url = None;
        })
        .unwrap();

        let dto = rt.install_app("zalo", None).await.unwrap();
        assert_eq!(dto.status, "Ready");
        assert_eq!(dto.release_source.as_deref(), Some("local"));

        let cfg = rt.config_snapshot();
        let zalo_srv = cfg.mcp.servers.get("zalo").expect("zalo MCP config");
        assert_eq!(PathBuf::from(&zalo_srv.command), bin_018);
        assert_eq!(
            zalo_srv.args,
            vec![
                "--mcp".to_string(),
                "--data-dir".to_string(),
                v018.to_string_lossy().to_string(),
            ]
        );
    }

    #[test]
    fn configure_zalo_mcp_server_populates_attach_first_url_from_env() {
        let tmp = TempDir::new().unwrap();
        let apps_dir = tmp.path().join("apps");
        let v018 = apps_dir.join("zalo").join("0.1.8");
        fs::create_dir_all(&v018).unwrap();
        let bin_018 = v018.join("ctdozlite-0.1.8-portable-windows-x86_64.exe");
        fs::write(&bin_018, b"bin").unwrap();
        fs::write(v018.join("session.json"), br#"{"uid":"99"}"#).unwrap();

        let mut cfg = McpServerConfig::stdio(
            bin_018.to_string_lossy().to_string(),
            vec!["--mcp".to_string()],
        );
        cfg.env.insert("CTDOZLITE_API_PORT".to_string(), "18999".to_string());
        cfg.env.insert("CTDOZLITE_API_TOKEN".to_string(), "secret-tok".to_string());

        crate::paths::configure_zalo_mcp_server(&apps_dir, Some(&bin_018), &mut cfg);
        assert_eq!(
            cfg.url.as_deref(),
            Some("http://127.0.0.1:18999/api/v1/mcp")
        );
        assert_eq!(cfg.auth_kind, McpAuthKind::Bearer);
        assert_eq!(
            cfg.args,
            vec![
                "--mcp".to_string(),
                "--data-dir".to_string(),
                v018.to_string_lossy().to_string(),
            ]
        );
    }

    #[tokio::test]
    async fn swarm_followup_wires_session_handoff_and_filtered_board_passthrough() {
        let tmp = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(tmp.path().join("data"))).unwrap();

        let (run, orch) = rt
            .create_swarm_run(
                StartSwarmInput {
                    prompt: "Lập báo cáo tổng hợp chi phí quý 3 và đề xuất tối ưu".to_string(),
                    conversation_id: None,
                    input_path: None,
                    max_rework_rounds: Some(1),
                    skill_hints: Some(Vec::new()),
                    auto_apply_skill_improvements: Some(false),
                },
                Arc::new(agent_harness::swarm::NoopEventSink),
                Some("scripted"),
            )
            .unwrap();
        let detail = orch.execute_run(&run.id, &[], false).await.unwrap();
        assert_eq!(detail.run.status, agent_types::SwarmStatus::Completed);

        let verified_art = detail
            .agents
            .iter()
            .filter(|a| a.role == agent_types::SwarmAgentRole::Subagent)
            .flat_map(|a| a.artifacts.iter())
            .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() > 0))
            .cloned()
            .expect("swarm run must produce a verified artifact");

        // Exercise AppRuntime::list_swarm_messages_filtered pass-through
        let session_handoffs = rt
            .list_swarm_messages_filtered(
                &run.id,
                &SwarmBoardFilter {
                    layer: Some("session".to_string()),
                    kind: Some(SwarmMessageKind::Handoff),
                    round: None,
                    limit: Some(5),
                },
            )
            .unwrap();
        assert!(
            !session_handoffs.is_empty(),
            "expected filtered session handoff messages via AppRuntime"
        );

        let (followup_id, _guard) = rt
            .chat_send_for_run(
                "Tóm tắt các điểm chính từ báo cáo trên",
                Some(&run.job_id),
                None,
                Some("scripted"),
            )
            .unwrap();
        assert_eq!(followup_id, run.job_id);

        let job_after = rt.storage().get_job(&followup_id).unwrap();
        let msgs: Vec<Message> = serde_json::from_str(&job_after.messages_json).unwrap();
        let sys_content = msgs
            .iter()
            .find(|m| m.role == MessageRole::System)
            .map(|m| m.content.as_str())
            .expect("expected Swarm Coordinator system message");
        assert!(sys_content.contains("<swarm_coordinator_context>"));
        assert!(
            sys_content.contains("<session_handoff>")
                && sys_content.contains("</session_handoff>"),
            "expected <session_handoff> block in Swarm coordinator prompt:\n{sys_content}"
        );
        assert!(
            sys_content.contains(&verified_art),
            "expected verified artifact `{verified_art}` inside Swarm coordinator handoff:\n{sys_content}"
        );
    }

    #[tokio::test]
    async fn single_agent_followup_injects_session_handoff_without_mutating_static_prefix_hash() {
        let tmp = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(tmp.path().join("data"))).unwrap();

        // Seed a workspace artifact so both Turn 1 and Turn 2 run in the same `builtin` tool mode
        // (matching real multi-turn file workflows where Turn 1 produces or edits a workspace file).
        let seed_dir = tmp.path().join("seed_in");
        fs::create_dir_all(&seed_dir).unwrap();
        let seed_file = seed_dir.join("plan_v1.md");
        fs::write(&seed_file, "# Plan v1\n\nVerified milestone plan.\n").unwrap();

        let (job_id, guard) = rt
            .chat_send_for_run(
                "Giải thích ngắn gọn khái niệm ROI trong quản trị dự án",
                None,
                Some(&seed_file),
                Some("scripted"),
            )
            .unwrap();
        let first_done = rt.run_with_guard(&job_id, guard).await.unwrap();
        assert_eq!(first_done.status, JobStatus::Completed);

        // Confirm Turn 1 automatically persisted a SessionHandoffPacket checkpoint with plan_v1.md.
        let cp1 = rt
            .storage()
            .get_latest_task_checkpoint(&job_id)
            .unwrap()
            .expect("expected Turn 1 task checkpoint");
        let pkt1: agent_types::SessionHandoffPacket =
            serde_json::from_value(cp1.parse_handoff_state().unwrap().unwrap()).unwrap();
        assert_eq!(pkt1.job_id, job_id);
        assert!(pkt1.summary.contains("ready_for_followup"));
        assert!(
            pkt1.verified_artifacts.iter().any(|p| p.ends_with("plan_v1.md")),
            "expected plan_v1.md in Turn 1 checkpoint verified_artifacts: {:?}",
            pkt1.verified_artifacts
        );

        let pre_msgs: Vec<Message> = serde_json::from_str(&first_done.messages_json).unwrap();
        let pre_sys_content = pre_msgs
            .iter()
            .find(|m| m.role == MessageRole::System)
            .map(|m| m.content.as_str())
            .expect("expected system prompt from turn 1");
        let pre_sys_hash = agent_harness::static_prompt_prefix_hash(pre_sys_content);

        // Ensure follow-up on the same job_id loads SessionHandoffPacket + workspace artifact
        // without mutating the static system prompt prefix hash.
        let (followup_id, _guard2) = rt
            .chat_send_for_run(
                "Giải thích thêm về công thức tính ROI và ví dụ thực tế",
                Some(&job_id),
                None,
                Some("scripted"),
            )
            .unwrap();
        assert_eq!(followup_id, job_id);

        let after_job = rt.storage().get_job(&job_id).unwrap();
        let after_msgs: Vec<Message> = serde_json::from_str(&after_job.messages_json).unwrap();
        let after_sys_content = after_msgs
            .iter()
            .find(|m| m.role == MessageRole::System)
            .map(|m| m.content.as_str())
            .expect("expected system prompt on follow-up");
        let after_sys_hash = agent_harness::static_prompt_prefix_hash(after_sys_content);
        assert_eq!(
            pre_sys_hash,
            after_sys_hash,
            "static_prompt_prefix_hash drifted\npre_servers={}\nafter_servers={}\npre_prefix={}\nafter_prefix={}",
            first_done.active_servers_json,
            after_job.active_servers_json,
            agent_harness::extract_static_prompt_prefix(pre_sys_content),
            agent_harness::extract_static_prompt_prefix(after_sys_content),
        );

        let last_user = after_msgs
            .iter()
            .rev()
            .find(|m| m.role == MessageRole::User)
            .map(|m| m.content.as_str())
            .expect("expected follow-up user message");
        assert!(
            last_user.contains("<session_handoff>") && last_user.contains("</session_handoff>"),
            "expected <session_handoff> injected into follow-up turn context:\n{last_user}"
        );
        let hs_start = last_user.find("<session_handoff>").unwrap();
        let hs_end = last_user.find("</session_handoff>").unwrap() + "</session_handoff>".len();
        let hs_block = &last_user[hs_start..hs_end];
        assert!(
            hs_block.chars().count() <= 2_400,
            "handoff block must be <= 2400 chars, got {}",
            hs_block.chars().count()
        );
        assert!(
            hs_block.contains("plan_v1.md"),
            "expected verified workspace artifact plan_v1.md inside handoff:\n{hs_block}"
        );
        assert!(
            !after_msgs[0].content.contains("<session_handoff>"),
            "single-agent follow-up must not mutate static system prompt with <session_handoff>"
        );
    }

    #[test]
    fn refresh_ecosystem_strips_xml_app_playbooks_without_truncating_inline_rule3_mention() {
        let mut sys = "\
You interact with desktop applications through MCP tools named `<server>__<tool>`:
- Old overview

Rules for using ArtCraft tools:
3. Follow `<server_instructions>` and `<app_playbooks>`. Save outputs inside `/ws`.
4. Never invent tool names.
<active_tools>
- `file__write_text`
</active_tools>
<app_playbooks>
## Stale CAD playbook
old instructions
</app_playbooks>
<active_skills>
## Skill: cad-quantity-takeoff
</active_skills>"
            .to_string();
        let before_hash = agent_harness::static_prompt_prefix_hash(&sys);

        refresh_ecosystem_section_in_system_prompt(&mut sys, &[BUILTIN_WORKSPACE_SERVER.to_string()]);

        assert!(sys.contains("3. Follow `<server_instructions>` and `<app_playbooks>`."));
        assert!(sys.contains("4. Never invent tool names."));
        assert!(sys.contains("<active_tools>"));
        assert!(sys.contains("</active_tools>"));
        assert!(sys.contains("<active_skills>"));
        assert!(
            !sys.contains("## Stale CAD playbook") && !sys.contains("</app_playbooks>"),
            "expected XML <app_playbooks> section stripped:\n{sys}"
        );
        // Builtin overview replaced once, keeping Rules 3-4 and <active_tools> intact.
        let mut sys_same_overview = sys.clone();
        let stable_before = agent_harness::static_prompt_prefix_hash(&sys_same_overview);
        refresh_ecosystem_section_in_system_prompt(
            &mut sys_same_overview,
            &[BUILTIN_WORKSPACE_SERVER.to_string()],
        );
        assert_eq!(
            stable_before,
            agent_harness::static_prompt_prefix_hash(&sys_same_overview)
        );
        let _ = before_hash;

        // Builtin-only <app_playbooks> stays intact when active_servers == ["builtin"],
        // keeping static_prompt_prefix_hash stable across multi-turn builtin sessions.
        let builtin_sys_orig = "\
You interact with desktop applications through MCP tools named `<server>__<tool>`:
- Builtin Workspace Tools (`file__*`, `image__render_svg`, `doc__extract_text`): create/read/edit text, HTML, JSON, CSV, SVG, PNG images, and Office documents directly in the job workspace.

Rules for using ArtCraft tools:
3. Follow `<server_instructions>` and `<app_playbooks>`. Save outputs inside `/ws`.
<active_tools>
<app_playbooks>
### builtin (`builtin__*`)
- External/Business MCP server.
### Built-in Visual Renderer (`image__render_svg`)
- Render clean SVG markup directly into a crisp PNG.
</app_playbooks>
</active_tools>"
            .to_string();
        let mut builtin_sys = builtin_sys_orig.clone();
        let builtin_hash_before = agent_harness::static_prompt_prefix_hash(&builtin_sys);
        refresh_ecosystem_section_in_system_prompt(
            &mut builtin_sys,
            &[BUILTIN_WORKSPACE_SERVER.to_string()],
        );
        assert_eq!(builtin_sys, builtin_sys_orig);
        assert_eq!(
            builtin_hash_before,
            agent_harness::static_prompt_prefix_hash(&builtin_sys)
        );

        // DirectText mode (active_servers == []) still strips even builtin-only <app_playbooks>.
        let mut direct_sys = builtin_sys_orig;
        refresh_ecosystem_section_in_system_prompt(&mut direct_sys, &[]);
        assert!(
            !direct_sys.contains("<app_playbooks>\n### builtin")
                && !direct_sys.contains("</app_playbooks>"),
            "expected DirectText mode to strip XML <app_playbooks>:\n{direct_sys}"
        );
        assert!(direct_sys.contains("3. Follow `<server_instructions>` and `<app_playbooks>`."));
    }
}
