use std::collections::{BTreeMap, HashMap, HashSet};
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

use agent_mcp::ServerHealth;
use agent_runtime::{
    AgentRuntime, DEFAULT_SUGGESTION_CONFIDENCE_THRESHOLD, EmbedderCompatibility,
    ExportPackOptions, FrictionSignalKind, HardwareProfile, JobDetailDto, LocalReadinessPreset,
    LocalReadinessProbeOptions, LocalRuntimeEndpointStatus, MergeMode, NumCtxWarning,
    RoutingProposal, RoutingProposalStatus, SyncToolsReport, ToolDiffKind, ToolOverrideDiffItem,
    app_display_name, build_gateway_with_web_transport, resolve_provider_api_key,
};
use agent_storage::{ChatLogEntry, ExecutionPlan, normalize_absolute_path, secrets};
use agent_types::{
    AppConfig, Approval, ApprovalKind, ClarificationQuestion, ClarificationRecord,
    DesignProjectPhase, DesignProjectRecord, DesignRevisionDiff, DesignRevisionRecord,
    GatewayRouteConfig, HitlLevel, Job, JobStatus, McpServerConfig, McpTransportKind, Message,
    MessageRole, PermissionTier, SnapshotRecord,
};
use chrono::{DateTime, Utc};
use llm_gateway::{CallRecord, ProviderKind, UsageLedger, WebProviderKind, WebProviderStatus};
use mcp_router::{
    AppDomain, AppStatusDiagnostic, DomainRoutingTelemetryRow, HybridRetriever,
    HybridRoutingReport, RoutingDiagnosticReport, ToolRegistry, diagnose_routing,
    domain_scope_for_server, fold_vietnamese_ascii, format_diagnostic_table, split_namespaced,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};
use tokio::sync::broadcast;

use crate::commands::{emit_job_updated, err_str};
use crate::state::{
    AGENT_STREAM_EVENT, APP_INDEX_UPDATED_EVENT, AgentStreamEvent, AppIndexUpdatedDto, AppState,
    InFlightJobGuard, RESEARCH_PROGRESS_EVENT, ResearchProgressDto, ResearchSourceCardDto,
    TOOLS_INDEX_UPDATED_EVENT, TOOLS_SYNCED_EVENT, ToolsIndexUpdatedEvent,
};

pub type SharedAppState = Arc<AppState>;

const WATCH_POLL_INTERVAL_MS: u64 = 200;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendMessageResponse {
    pub job_id: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingApprovalDto {
    pub approval: Approval,
    #[serde(default)]
    pub approval_kind: ApprovalKind,
    pub is_destructive: bool,
    pub snapshots: Vec<SnapshotRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionHistoryDto {
    pub session_id: String,
    pub job: Job,
    pub detail: JobDetailDto,
    pub chat_logs: Vec<ChatLogEntry>,
    pub latest_checkpoint: Option<agent_storage::TaskCheckpoint>,
    pub pending_approval: Option<PendingApprovalDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackSnapshotResponse {
    pub job_id: String,
    pub status: String,
    pub restored_files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncedToolItemDto {
    pub full_name: String,
    pub server_id: String,
    pub domain: Option<String>,
    pub description: String,
    pub is_core: bool,
    pub is_destructive: bool,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncedToolsInventoryDto {
    pub index_path: String,
    pub index_size_bytes: u64,
    pub routing_cache_path: String,
    pub routing_cache_exists: bool,
    pub embedder_id: String,
    pub total_tools: usize,
    pub domains: BTreeMap<String, usize>,
    pub tools: Vec<SyncedToolItemDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutingDiagnosticDto {
    pub report: RoutingDiagnosticReport,
    pub formatted_table: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hybrid_report: Option<HybridRoutingReport>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpProcessStatusDto {
    pub server_id: String,
    pub display_name: String,
    pub transport: String,
    pub enabled: bool,
    pub alive: bool,
    pub idle_secs: u64,
    pub restart_count: u32,
    pub tools_cached: usize,
    pub synced_tool_count: usize,
    pub ping_ok: Option<bool>,
    pub pid: Option<u32>,
    pub memory_kb: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayRouteInfoDto {
    pub id: String,
    pub provider: String,
    pub model: String,
    pub base_url: Option<String>,
    pub is_primary: bool,
    pub is_fallback: bool,
    pub has_api_key: bool,
    #[serde(default)]
    pub circuit_open: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmGatewayStatusDto {
    pub active_provider: String,
    pub active_model: String,
    pub active_route_id: Option<String>,
    pub gateway_enabled: bool,
    pub routes: Vec<GatewayRouteInfoDto>,
    pub fallback_routes: Vec<String>,
    pub total_input_tokens: i64,
    pub total_output_tokens: i64,
    pub total_cost_usd: f64,
    pub ledger_calls: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_route: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_used: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalReadinessReportDto {
    pub checked_at: String,
    pub hardware: HardwareProfile,
    pub runtimes: Vec<LocalRuntimeEndpointStatus>,
    pub preset: LocalReadinessPreset,
    pub any_local_runtime_running: bool,
    pub available_local_models_count: usize,
    pub web_llm_ready_note: String,
    pub active_provider: String,
    pub active_model: String,
    pub effective_provider: String,
    pub effective_model: String,
    pub requested_route: Option<String>,
    pub fallback_chain: Vec<String>,
    pub fallback_used: bool,
    pub fallback_reason: Option<String>,
    pub is_local_model: bool,
    pub is_web_llm: bool,
    pub active_num_ctx: Option<u32>,
    pub num_ctx_warnings: Vec<NumCtxWarning>,
    pub prefix_cache_stable: bool,
    pub prefix_status: String,
    pub compact_trigger_ratio: f64,
    pub effective_compact_trigger_ratio: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCheckpointDto {
    pub id: i64,
    pub task_id: String,
    pub task_title: String,
    pub job_status: String,
    pub step_index: i64,
    pub plan: Option<ExecutionPlan>,
    pub active_session_tools: Vec<String>,
    pub temp_files: Vec<String>,
    pub has_handoff: bool,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub resumable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImprovementProposalDto {
    pub proposal_id: String,
    pub job_id: Option<String>,
    pub signal_kind: FrictionSignalKind,
    pub user_intent_sample: String,
    pub target_tool_full_name: String,
    pub human_readable_summary: String,
    pub proposed_tags: Vec<String>,
    pub proposed_append_description: String,
    pub confidence: f64,
    pub status: RoutingProposalStatus,
    pub created_at: String,
}

impl From<RoutingProposal> for ImprovementProposalDto {
    fn from(prop: RoutingProposal) -> Self {
        Self {
            proposal_id: prop.proposal_id,
            job_id: prop.job_id,
            signal_kind: prop.signal_kind,
            user_intent_sample: prop.user_intent_sample,
            target_tool_full_name: prop.target_tool_full_name,
            human_readable_summary: prop.human_readable_summary,
            proposed_tags: prop.proposed_tags,
            proposed_append_description: prop.proposed_append_description,
            confidence: prop.confidence,
            status: prop.status,
            created_at: prop.created_at.to_rfc3339(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImprovementProposalsListDto {
    pub proposals: Vec<ImprovementProposalDto>,
    pub history_count: usize,
    pub can_undo: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyImprovementReportDto {
    pub proposal: ImprovementProposalDto,
    pub snapshot_id: String,
    pub added_tags: Vec<String>,
    pub updated_description: bool,
    pub total_tools_reindexed: usize,
    pub routing_cache_warmed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevertImprovementReportDto {
    pub reverted_snapshot_id: String,
    pub reverted_proposal_id: Option<String>,
    pub restored_overrides: bool,
    pub restored_routing_cache: bool,
    pub total_tools_reloaded: usize,
    pub remaining_history_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportOptimizationPackDto {
    pub output_path: String,
    pub file_size_bytes: u64,
    pub pack_name: String,
    pub pack_description: String,
    pub author: String,
    pub created_at: String,
    pub format_version: u32,
    pub embedder_fingerprint: String,
    pub tool_override_count: usize,
    pub routing_hint_count: usize,
    pub human_summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackToolDiffItemDto {
    pub display_name: String,
    pub change_kind: ToolDiffKind,
    pub added_tags: Vec<String>,
    pub removed_tags: Vec<String>,
    pub description_changed: bool,
    pub flags_changed: bool,
    pub human_summary: String,
}

impl From<ToolOverrideDiffItem> for PackToolDiffItemDto {
    fn from(item: ToolOverrideDiffItem) -> Self {
        Self {
            display_name: item.display_name,
            change_kind: item.change_kind,
            added_tags: item.added_tags,
            removed_tags: item.removed_tags,
            description_changed: item.description_changed,
            flags_changed: item.flags_changed,
            human_summary: item.human_summary,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewOptimizationPackDto {
    pub pack_path: String,
    pub pack_name: String,
    pub pack_description: String,
    pub author: String,
    pub created_at: String,
    pub format_version: u32,
    pub sha256_verified: bool,
    pub pack_embedder_fingerprint: String,
    pub local_embedder_fingerprint: String,
    pub embedder_compatibility: EmbedderCompatibility,
    pub compatibility_warning: Option<String>,
    pub merge_mode: MergeMode,
    pub added_tools: usize,
    pub updated_tools: usize,
    pub removed_tools: usize,
    pub unchanged_tools: usize,
    pub total_added_tags: usize,
    pub total_removed_tags: usize,
    pub items: Vec<PackToolDiffItemDto>,
    pub routing_hints_count: usize,
    pub routing_hints_preview: Vec<String>,
    pub covered_domains: Vec<String>,
    pub human_summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportOptimizationPackDto {
    pub pack_path: String,
    pub pack_name: String,
    pub merge_mode: MergeMode,
    pub snapshot_id: String,
    pub sha256_verified: bool,
    pub embedder_compatibility: EmbedderCompatibility,
    pub compatibility_warning: Option<String>,
    pub added_tools: usize,
    pub updated_tools: usize,
    pub removed_tools: usize,
    pub total_added_tags: usize,
    pub total_overrides_after: usize,
    pub total_tools_reindexed: usize,
    pub routing_hints_applied: usize,
    pub routing_cache_warmed: bool,
    pub history_count: usize,
    pub human_summary: String,
}

#[derive(Clone)]
struct StreamEmitter {
    runtime: Arc<AgentRuntime>,
    stream_tx: broadcast::Sender<AgentStreamEvent>,
    usage_ledger: UsageLedger,
    app: Option<AppHandle>,
}

impl StreamEmitter {
    fn from_state(state: &AppState, app: Option<&AppHandle>) -> Self {
        Self {
            runtime: Arc::clone(&state.runtime),
            stream_tx: state.stream_tx.clone(),
            usage_ledger: state.usage_ledger.clone(),
            app: app.cloned(),
        }
    }

    fn emit_stream(&self, event: AgentStreamEvent) {
        let _ = self.stream_tx.send(event.clone());
        if let Some(ref app) = self.app {
            let _ = app.emit(AGENT_STREAM_EVENT, &event);
        }
    }

    fn emit_job_status(&self, job_id: &str, status: &str, error: Option<String>) {
        if let Some(ref app) = self.app {
            emit_job_updated(app, job_id, status, error);
        }
    }

    fn emit_research_progress(&self, dto: &ResearchProgressDto) {
        if let Some(ref app) = self.app {
            let _ = app.emit(RESEARCH_PROGRESS_EVENT, dto);
        }
    }

    #[allow(dead_code)]
    fn emit_subagent_status(
        &self,
        job_id: &str,
        swarm_id: Option<String>,
        agent_key: &str,
        status: &str,
        model: Option<String>,
        deps: Vec<String>,
    ) {
        self.emit_stream(AgentStreamEvent::SubagentStatusChanged {
            job_id: job_id.to_string(),
            swarm_id,
            agent_key: agent_key.to_string(),
            status: status.to_string(),
            model,
            deps,
            timestamp: now_iso(),
        });
    }
}

struct WatchCursor {
    last_msg_len: usize,
    last_messages_json_len: usize,
    seen_step_ids: HashSet<String>,
    seen_proposal_ids: HashSet<String>,
    last_checkpoint_id: i64,
    last_emitted_plan: Option<ExecutionPlan>,
    last_token_in: i64,
    last_token_out: i64,
    last_cost_usd: f64,
    last_approval_id: Option<String>,
    last_status: Option<String>,
    seen_research_sources: Vec<ResearchSourceCardDto>,
    research_queries_done: usize,
    research_chunks_indexed: usize,
    research_completed_emitted: bool,
}

impl WatchCursor {
    fn snapshot_existing(rt: &AgentRuntime, job_id: &str, initial_status: Option<&str>) -> Self {
        let storage = rt.storage();
        let (last_msg_len, last_messages_json_len, last_token_in, last_token_out, last_cost_usd, job_status) =
            match storage.get_job(job_id) {
                Ok(job) => {
                    let msgs: Vec<Message> =
                        serde_json::from_str(&job.messages_json).unwrap_or_default();
                    (
                        msgs.len(),
                        job.messages_json.len(),
                        job.token_in,
                        job.token_out,
                        job.cost_usd,
                        Some(job.status.as_str().to_string()),
                    )
                }
                Err(_) => (0, 0, 0, 0, 0.0, None),
            };

        let seen_step_ids = storage
            .list_steps(job_id)
            .map(|steps| steps.into_iter().map(|s| s.id).collect())
            .unwrap_or_default();

        let seen_proposal_ids = storage
            .list_routing_proposals_for_job(job_id)
            .map(|props| {
                props
                    .into_iter()
                    .filter(|p| p.status == RoutingProposalStatus::Pending)
                    .map(|p| p.proposal_id)
                    .collect()
            })
            .unwrap_or_default();

        let last_checkpoint_id = storage
            .list_task_checkpoints(job_id)
            .map(|cps| cps.iter().map(|c| c.id).max().unwrap_or(0))
            .unwrap_or(0);

        let last_approval_id = storage
            .get_pending_approval(job_id)
            .ok()
            .flatten()
            .map(|a| a.id);

        Self {
            last_msg_len,
            last_messages_json_len,
            seen_step_ids,
            seen_proposal_ids,
            last_checkpoint_id,
            last_emitted_plan: None,
            last_token_in,
            last_token_out,
            last_cost_usd,
            last_approval_id,
            last_status: initial_status.map(str::to_string).or(job_status),
            seen_research_sources: Vec::new(),
            research_queries_done: 0,
            research_chunks_indexed: 0,
            research_completed_emitted: false,
        }
    }
}

fn now_iso() -> String {
    Utc::now().to_rfc3339()
}

fn message_role_str(role: MessageRole) -> &'static str {
    match role {
        MessageRole::System => "system",
        MessageRole::User => "user",
        MessageRole::Assistant => "assistant",
        MessageRole::Tool => "tool",
    }
}

fn normalize_optional_path(raw: Option<String>) -> Option<PathBuf> {
    let trimmed = raw
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)?;
    if trimmed.exists() {
        Some(normalize_absolute_path(&trimmed).unwrap_or(trimmed))
    } else {
        Some(trimmed)
    }
}

fn is_approval_destructive(
    rt: &AgentRuntime,
    approval_kind: ApprovalKind,
    tool_name: &str,
) -> bool {
    match approval_kind {
        ApprovalKind::IntermediateCheckpoint => return false,
        ApprovalKind::SystemCommand => return true,
        ApprovalKind::ExternalAction | ApprovalKind::DestructiveTool => {}
    }

    let cfg = rt.config_snapshot();
    if matches!(
        cfg.policy.hitl_level,
        HitlLevel::Balanced | HitlLevel::SystemOnly
    ) && approval_kind != ApprovalKind::ExternalAction
        && split_namespaced(tool_name)
            .is_some_and(|(server, _)| agent_harness::policy::is_craft_app_server(server))
    {
        return false;
    }

    is_tool_destructive(rt, tool_name)
}

fn is_tool_destructive(rt: &AgentRuntime, tool_name: &str) -> bool {
    if let Ok(reg) = rt.tool_registry().read()
        && let Some(entry) = reg.get_entry(tool_name)
        && entry.is_destructive
    {
        return true;
    }

    let cfg = rt.config_snapshot();
    if matches!(
        cfg.policy.tool_tiers.get(tool_name),
        Some(PermissionTier::ExternalSideEffect)
    ) {
        return true;
    }

    let raw = split_namespaced(tool_name)
        .map(|(_, r)| r)
        .unwrap_or(tool_name)
        .to_ascii_lowercase();
    raw.starts_with("delete_")
        || raw.starts_with("remove_")
        || raw.starts_with("purge_")
        || raw.starts_with("drop_")
        || raw.contains("delete")
        || raw.contains("redact")
        || raw.contains("overwrite")
        || matches!(
            tool_name,
            "mail__send" | "mail__send_email" | "mail__send_mail" | "pdf__doc_print"
        )
}

fn resolve_telemetry_provider_info(
    cfg: &AppConfig,
    route_id: Option<&str>,
) -> (String, ProviderKind, String) {
    if let Some(rid) = route_id
        && let Some(route) = cfg
            .gateway
            .routes
            .iter()
            .find(|r| r.id.eq_ignore_ascii_case(rid))
    {
        let kind = ProviderKind::parse(&route.provider).unwrap_or(ProviderKind::OpenAiCompatible);
        let model = if route.model.trim().is_empty() {
            cfg.llm.model.clone()
        } else {
            route.model.clone()
        };
        return (route.provider.clone(), kind, model);
    }

    let kind = ProviderKind::parse(&cfg.llm.provider).unwrap_or(ProviderKind::LocalBridge);
    (cfg.llm.provider.clone(), kind, cfg.llm.model.clone())
}

fn emit_new_optimization_proposals(
    emitter: &StreamEmitter,
    job_id: &str,
    seen_proposal_ids: &mut HashSet<String>,
) {
    let Ok(proposals) = emitter
        .runtime
        .storage()
        .list_routing_proposals_for_job(job_id)
    else {
        return;
    };
    for prop in proposals {
        if prop.status != RoutingProposalStatus::Pending
            || prop.confidence < DEFAULT_SUGGESTION_CONFIDENCE_THRESHOLD
        {
            continue;
        }
        if !seen_proposal_ids.insert(prop.proposal_id.clone()) {
            continue;
        }
        emitter.emit_stream(AgentStreamEvent::OptimizationSuggested {
            job_id: job_id.to_string(),
            proposal_id: prop.proposal_id,
            target_tool_full_name: prop.target_tool_full_name,
            human_readable_summary: prop.human_readable_summary,
            proposed_tags: prop.proposed_tags,
            confidence: prop.confidence,
            timestamp: prop.created_at.to_rfc3339(),
        });
    }
}

fn is_synthetic_retry_prompt(content: &str) -> bool {
    let trimmed = content.trim();
    trimmed.starts_with("Your previous response was empty")
        || trimmed.starts_with("[System Recovery]")
}

fn extract_json_object_str(raw: &str) -> Option<serde_json::Value> {
    let trimmed = raw.trim();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed)
        && v.is_object()
    {
        return Some(v);
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str::<serde_json::Value>(&trimmed[start..=end])
        .ok()
        .filter(|v| v.is_object())
}

fn domain_from_url_str(url: &str) -> String {
    let without_scheme = url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(url);
    let host = without_scheme.split('/').next().unwrap_or("");
    host.split(':').next().unwrap_or("").trim().to_string()
}

fn parse_research_step_payload(
    tool_name: &str,
    result_ref: Option<&str>,
) -> Option<(Vec<ResearchSourceCardDto>, usize, usize, &'static str)> {
    let lower_tool = tool_name.to_ascii_lowercase();
    let is_deep = lower_tool.contains("deep_research");
    let is_read = lower_tool.contains("web_read_urls");
    let is_search = lower_tool.contains("web_search");
    if !is_deep && !is_read && !is_search {
        return None;
    }

    let raw = result_ref?;
    let val = extract_json_object_str(raw)?;
    let mut cards = Vec::new();

    if let Some(arr) = val.get("sources").and_then(|v| v.as_array()) {
        for (idx, item) in arr.iter().enumerate() {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let url = obj
                .get("url")
                .or_else(|| obj.get("source_url"))
                .or_else(|| obj.get("sourceUrl"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let doc_id = obj
                .get("docId")
                .or_else(|| obj.get("doc_id"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if url.is_empty() && doc_id.is_empty() {
                continue;
            }
            let domain = obj
                .get("domain")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| domain_from_url_str(&url));
            let title = obj
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if !domain.is_empty() {
                        domain.clone()
                    } else {
                        url.clone()
                    }
                });
            let citation_index = obj
                .get("citationIndex")
                .or_else(|| obj.get("citation_index"))
                .and_then(|v| v.as_u64())
                .map(|n| n as usize)
                .unwrap_or(idx + 1);
            cards.push(ResearchSourceCardDto {
                doc_id: if doc_id.is_empty() { url.clone() } else { doc_id },
                citation_index,
                title,
                domain,
                url,
                favicon_url: obj
                    .get("faviconUrl")
                    .or_else(|| obj.get("favicon_url"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                snippet: obj
                    .get("snippet")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                saved_to_workspace: obj
                    .get("savedToWorkspace")
                    .or_else(|| obj.get("saved_to_workspace"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                expires_at: obj
                    .get("expiresAt")
                    .or_else(|| obj.get("expires_at"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
            });
        }
    } else if let Some(arr) = val.get("results").and_then(|v| v.as_array()) {
        for (idx, item) in arr.iter().enumerate() {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let url = obj
                .get("url")
                .or_else(|| obj.get("canonicalUrl"))
                .or_else(|| obj.get("canonical_url"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if url.is_empty() {
                continue;
            }
            let domain = obj
                .get("domain")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| domain_from_url_str(&url));
            let title = obj
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| url.clone());
            cards.push(ResearchSourceCardDto {
                doc_id: url.clone(),
                citation_index: idx + 1,
                title,
                domain,
                url,
                favicon_url: None,
                snippet: obj
                    .get("snippet")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                saved_to_workspace: false,
                expires_at: None,
            });
        }
    }

    let queries_count = val
        .get("queries")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .or_else(|| {
            val.get("telemetry")
                .and_then(|t| t.get("queryCount").or_else(|| t.get("query_count")))
                .and_then(|v| v.as_u64())
                .map(|n| n as usize)
        })
        .unwrap_or(if is_search { 1 } else { 0 });

    let chunks_indexed = val
        .get("chunksIndexed")
        .or_else(|| val.get("chunks_indexed"))
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .unwrap_or(0);

    let stage = if is_deep {
        "synthesizing"
    } else if is_read {
        "indexing"
    } else {
        "searching"
    };

    Some((cards, queries_count, chunks_indexed, stage))
}

fn merge_research_cards(
    existing: &mut Vec<ResearchSourceCardDto>,
    incoming: Vec<ResearchSourceCardDto>,
) {
    for card in incoming {
        let key = if !card.doc_id.is_empty() {
            card.doc_id.clone()
        } else {
            card.url.clone()
        };
        if key.is_empty() {
            continue;
        }
        if let Some(pos) = existing
            .iter()
            .position(|c| (!c.doc_id.is_empty() && c.doc_id == key) || (!c.url.is_empty() && c.url == card.url))
        {
            let prev_saved = existing[pos].saved_to_workspace;
            existing[pos] = card;
            if prev_saved {
                existing[pos].saved_to_workspace = true;
            }
        } else {
            existing.push(card);
        }
    }
}

fn poll_job_stream_once(
    emitter: &StreamEmitter,
    job_id: &str,
    route_id: Option<&str>,
    cursor: &mut WatchCursor,
    force_messages_check: bool,
) {
    let storage = emitter.runtime.storage();
    let job = match storage.get_job(job_id) {
        Ok(j) => j,
        Err(_) => return,
    };

    if force_messages_check || job.messages_json.len() != cursor.last_messages_json_len {
        cursor.last_messages_json_len = job.messages_json.len();
        let messages: Vec<Message> = serde_json::from_str(&job.messages_json).unwrap_or_default();
        if messages.len() < cursor.last_msg_len {
            cursor.last_msg_len = 0;
        }
        for (idx, msg) in messages.iter().enumerate().skip(cursor.last_msg_len) {
            if msg.role == MessageRole::Assistant
                && !msg.content.trim().is_empty()
                && !is_synthetic_retry_prompt(&msg.content)
            {
                emitter.emit_stream(AgentStreamEvent::Thought {
                    job_id: job_id.to_string(),
                    agent_key: None,
                    message_index: idx,
                    role: message_role_str(msg.role).to_string(),
                    content: msg.content.clone(),
                    timestamp: now_iso(),
                });
            }
        }
        cursor.last_msg_len = messages.len();
    }

    if let Ok(steps) = storage.list_steps(job_id) {
        for step in steps {
            if !cursor.seen_step_ids.insert(step.id.clone()) {
                continue;
            }
            if let Some(tool_name) = step.tool_name {
                if let Some((cards, q_cnt, chunks_cnt, stage)) =
                    parse_research_step_payload(&tool_name, step.result_ref.as_deref())
                {
                    cursor.research_queries_done = cursor.research_queries_done.saturating_add(q_cnt);
                    cursor.research_chunks_indexed =
                        cursor.research_chunks_indexed.saturating_add(chunks_cnt);
                    merge_research_cards(&mut cursor.seen_research_sources, cards);
                    cursor.research_completed_emitted = false;
                    emitter.emit_research_progress(&ResearchProgressDto {
                        job_id: job_id.to_string(),
                        stage: stage.to_string(),
                        message: format!(
                            "{tool_name}: {} nguồn web",
                            cursor.seen_research_sources.len()
                        ),
                        queries_done: cursor.research_queries_done,
                        queries_total: cursor.research_queries_done.max(1),
                        urls_fetched: cursor.seen_research_sources.len(),
                        urls_total: cursor.seen_research_sources.len(),
                        chunks_indexed: cursor.research_chunks_indexed,
                        contradictions: 0,
                        sources: cursor.seen_research_sources.clone(),
                    });
                }
                emitter.emit_stream(AgentStreamEvent::ToolCall {
                    job_id: job_id.to_string(),
                    agent_key: None,
                    step_no: step.step_no,
                    tool_name,
                    phase: step.phase,
                    status: step.status,
                    latency_ms: step.latency_ms,
                    result_summary: step.result_ref,
                    timestamp: step.created_at.to_rfc3339(),
                });
            }
        }
    }

    if let Ok(checkpoints) = storage.list_task_checkpoints(job_id) {
        for cp in checkpoints {
            if cp.id <= cursor.last_checkpoint_id {
                continue;
            }
            cursor.last_checkpoint_id = cp.id;

            if let Ok(Some(plan)) = cp.parse_plan()
                && cursor.last_emitted_plan.as_ref() != Some(&plan)
            {
                emitter.emit_stream(AgentStreamEvent::PlanCommitted {
                    job_id: job_id.to_string(),
                    plan: plan.clone(),
                    step_index: cp.step_index,
                    timestamp: cp.updated_at.to_rfc3339(),
                });
                cursor.last_emitted_plan = Some(plan);
            }

            emitter.emit_stream(AgentStreamEvent::CheckpointProgress {
                job_id: job_id.to_string(),
                checkpoint_id: cp.id,
                step_index: cp.step_index,
                status: cp.status.clone(),
                active_tools: cp.parse_active_session_tools().unwrap_or_default(),
                temp_files: cp.parse_temp_files().unwrap_or_default(),
                has_handoff: cp.handoff_state_json.is_some(),
                timestamp: cp.updated_at.to_rfc3339(),
            });
        }
    }

    if job.token_in != cursor.last_token_in
        || job.token_out != cursor.last_token_out
        || (job.cost_usd - cursor.last_cost_usd).abs() > 1e-12
    {
        let delta_in = (job.token_in - cursor.last_token_in).max(0) as u64;
        let delta_out = (job.token_out - cursor.last_token_out).max(0) as u64;
        let delta_cost = (job.cost_usd - cursor.last_cost_usd).max(0.0);
        cursor.last_token_in = job.token_in;
        cursor.last_token_out = job.token_out;
        cursor.last_cost_usd = job.cost_usd;

        let cfg = emitter.runtime.config_snapshot();
        let served = emitter.runtime.last_served_route_for_job(job_id, route_id);
        let (
            provider,
            provider_kind,
            model,
            actual_route_id,
            effective_provider,
            effective_model,
            requested_route,
            fallback_used,
            fallback_err,
        ) = if let Some(info) = served {
            let eff_provider = if !info.effective_provider.trim().is_empty() {
                info.effective_provider.clone()
            } else {
                info.route_id.clone()
            };
            let req_route = if !info.requested_route.trim().is_empty() {
                Some(info.requested_route.clone())
            } else {
                route_id.map(str::to_string)
            };
            (
                info.route_id.clone(),
                info.provider_kind,
                info.model.clone(),
                Some(info.route_id),
                Some(eff_provider),
                Some(info.model),
                req_route,
                info.fallback_used,
                info.fallback_reason,
            )
        } else {
            let (p, k, m) = resolve_telemetry_provider_info(&cfg, route_id);
            (
                p.clone(),
                k,
                m.clone(),
                route_id.map(str::to_string),
                Some(p),
                Some(m),
                route_id.map(str::to_string),
                false,
                None,
            )
        };

        if delta_in > 0 || delta_out > 0 {
            emitter.usage_ledger.record(CallRecord {
                timestamp: Utc::now(),
                provider_id: provider.clone(),
                provider_kind,
                model: model.clone(),
                prompt_tokens: delta_in,
                completion_tokens: delta_out,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                cost_usd: delta_cost,
                cost_label: if provider_kind == ProviderKind::WebAccount {
                    Some(llm_gateway::WEB_SUBSCRIPTION_COST_LABEL.to_string())
                } else {
                    None
                },
                latency_ms: 0,
                success: true,
                fallback_used,
                error: fallback_err.clone(),
            });
        }

        emitter.emit_stream(AgentStreamEvent::TokenUsage {
            job_id: job_id.to_string(),
            agent_key: None,
            token_in: job.token_in,
            token_out: job.token_out,
            total_tokens: job.token_in + job.token_out,
            cost_usd: job.cost_usd,
            provider,
            model,
            route_id: actual_route_id,
            effective_provider,
            effective_model,
            requested_route,
            fallback_used: Some(fallback_used),
            fallback_reason: fallback_err,
            timestamp: now_iso(),
        });
    }

    if let Ok(Some(approval)) = storage.get_pending_approval(job_id)
        && cursor.last_approval_id.as_deref() != Some(approval.id.as_str())
    {
        cursor.last_approval_id = Some(approval.id.clone());
        let parsed_args = serde_json::from_str::<serde_json::Value>(&approval.args_json)
            .unwrap_or(serde_json::Value::Null);
        let approval_kind = agent_harness::policy::classify_approval_kind(
            &approval.tool_name,
            &parsed_args,
            &approval.summary,
        );
        let is_destructive =
            is_approval_destructive(&emitter.runtime, approval_kind, &approval.tool_name);
        let snapshots = storage.list_snapshots(job_id).unwrap_or_default();
        emitter.emit_stream(AgentStreamEvent::RequireApproval {
            job_id: job_id.to_string(),
            approval_id: approval.id,
            step_id: approval.step_id,
            tool_name: approval.tool_name,
            args_json: approval.args_json,
            summary: approval.summary,
            approval_kind,
            is_destructive,
            snapshots,
            timestamp: approval.created_at.to_rfc3339(),
        });
    }

    emit_new_optimization_proposals(emitter, job_id, &mut cursor.seen_proposal_ids);

    let status_str = job.status.as_str().to_string();
    if matches!(
        status_str.as_str(),
        "completed" | "failed" | "cancelled" | "rolled_back"
    ) && !cursor.seen_research_sources.is_empty()
        && !cursor.research_completed_emitted
    {
        cursor.research_completed_emitted = true;
        emitter.emit_research_progress(&ResearchProgressDto {
            job_id: job_id.to_string(),
            stage: "completed".to_string(),
            message: format!(
                "Nghiên cứu hoàn tất ({} nguồn)",
                cursor.seen_research_sources.len()
            ),
            queries_done: cursor.research_queries_done,
            queries_total: cursor.research_queries_done.max(1),
            urls_fetched: cursor.seen_research_sources.len(),
            urls_total: cursor.seen_research_sources.len(),
            chunks_indexed: cursor.research_chunks_indexed,
            contradictions: 0,
            sources: cursor.seen_research_sources.clone(),
        });
    }
    let is_terminal_or_wait = matches!(
        status_str.as_str(),
        "completed"
            | "failed"
            | "waiting_approval"
            | "awaiting_input"
            | "paused"
            | "cancelled"
            | "rolled_back"
    );
    if cursor.last_status.as_deref() != Some(status_str.as_str())
        && (force_messages_check || !is_terminal_or_wait)
    {
        emitter.emit_stream(AgentStreamEvent::StatusChanged {
            job_id: job_id.to_string(),
            status: status_str.clone(),
            error: job.last_error.clone(),
            timestamp: now_iso(),
        });
        emitter.emit_job_status(job_id, &status_str, job.last_error.clone());
        cursor.last_status = Some(status_str);
    }
}

async fn run_future_with_watcher<F>(
    emitter: &StreamEmitter,
    job_id: &str,
    route_id: Option<&str>,
    cursor: WatchCursor,
    in_flight_slot: InFlightJobGuard,
    fut: F,
) -> (anyhow::Result<Job>, WatchCursor)
where
    F: Future<Output = anyhow::Result<Job>>,
{
    let scoped_fut = llm_gateway::scope_job_id(job_id.to_string(), fut);
    tokio::pin!(scoped_fut);
    let mut delta_rx = emitter.runtime.subscribe_stream_deltas();
    let mut delta_open = true;
    let mut fallback_rx = emitter.runtime.subscribe_route_fallbacks();
    let mut fallback_open = true;
    let mut ticker = tokio::time::interval(Duration::from_millis(WATCH_POLL_INTERVAL_MS));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticker.tick().await;

    let mut cursor_slot: Option<WatchCursor> = Some(cursor);
    let mut pending_poll: Option<tokio::task::JoinHandle<WatchCursor>> = None;

    let result = loop {
        tokio::select! {
            biased;
            res = &mut scoped_fut => break res,
            fb = fallback_rx.recv(), if fallback_open => {
                match fb {
                    Ok(ev) if ev.job_id.as_deref() == Some(job_id) => {
                        let traces_dir = emitter.runtime.paths().traces_dir.clone();
                        let trace_job_id = job_id.to_string();
                        let trace_payload = serde_json::json!({
                            "fromRouteId": ev.from_route_id,
                            "fromModel": ev.from_model,
                            "toRouteId": ev.to_route_id,
                            "toModel": ev.to_model,
                            "reason": ev.reason,
                            "circuitOpened": ev.circuit_opened,
                            "latencyMs": ev.latency_ms,
                        });
                        let _ = tokio::task::spawn_blocking(move || {
                            let _ = agent_harness::trace::append_trace(
                                &traces_dir,
                                &trace_job_id,
                                "llm_route_fallback",
                                trace_payload,
                            );
                        });
                        emitter.emit_stream(AgentStreamEvent::RouteFallback {
                            job_id: job_id.to_string(),
                            from_route_id: ev.from_route_id,
                            from_model: ev.from_model,
                            to_route_id: ev.to_route_id,
                            to_model: ev.to_model,
                            reason: ev.reason,
                            circuit_opened: ev.circuit_opened,
                            latency_ms: ev.latency_ms,
                            timestamp: ev.timestamp,
                        });
                    }
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        fallback_open = false;
                    }
                }
            }
            ev = delta_rx.recv(), if delta_open => {
                match ev {
                    Ok(mut first) if first.job_id == job_id => {
                        // Drain any immediately buffered deltas for the same stream target
                        // to avoid per-token IPC serialization overhead with zero added delay.
                        const MAX_COALESCE_DRAIN: usize = 64;
                        let mut drained = 0usize;
                        while drained < MAX_COALESCE_DRAIN {
                            match delta_rx.try_recv() {
                                Ok(next) if next.job_id == job_id => {
                                    drained += 1;
                                    if next.message_index == first.message_index
                                        && next.role == first.role
                                    {
                                        first.delta.push_str(&next.delta);
                                    } else {
                                        emitter.emit_stream(AgentStreamEvent::ThoughtDelta {
                                            job_id: first.job_id,
                                            agent_key: None,
                                            message_index: first.message_index,
                                            role: first.role,
                                            delta: first.delta,
                                            timestamp: now_iso(),
                                        });
                                        first = next;
                                    }
                                }
                                Ok(_) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {
                                    drained += 1;
                                }
                                Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
                                Err(tokio::sync::broadcast::error::TryRecvError::Closed) => {
                                    delta_open = false;
                                    break;
                                }
                            }
                        }
                        emitter.emit_stream(AgentStreamEvent::ThoughtDelta {
                            job_id: first.job_id,
                            agent_key: None,
                            message_index: first.message_index,
                            role: first.role,
                            delta: first.delta,
                            timestamp: now_iso(),
                        });
                    }
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        delta_open = false;
                    }
                }
            }
            poll_res = async {
                pending_poll
                    .as_mut()
                    .expect("pending_poll guarded by is_some()")
                    .await
            }, if pending_poll.is_some() => {
                pending_poll = None;
                if let Ok(returned_cursor) = poll_res {
                    cursor_slot = Some(returned_cursor);
                }
            }
            _ = ticker.tick() => {
                if let Some(mut c) = cursor_slot.take() {
                    let poll_emitter = emitter.clone();
                    let poll_job_id = job_id.to_string();
                    let poll_route = route_id.map(str::to_string);
                    pending_poll = Some(tokio::task::spawn_blocking(move || {
                        poll_job_stream_once(
                            &poll_emitter,
                            &poll_job_id,
                            poll_route.as_deref(),
                            &mut c,
                            false,
                        );
                        c
                    }));
                }
            }
        }
    };

    if let Some(handle) = pending_poll.take()
        && let Ok(returned_cursor) = handle.await
    {
        cursor_slot = Some(returned_cursor);
    }

    // Release the per-conversation slot before the final flush emits a terminal or
    // waiting_approval StatusChanged event so callers waking on that event never see
    // a stale "in-flight" error.
    drop(in_flight_slot);

    let final_cursor = match cursor_slot.take() {
        Some(mut c) => {
            let poll_emitter = emitter.clone();
            let poll_job_id = job_id.to_string();
            let poll_route = route_id.map(str::to_string);
            tokio::task::spawn_blocking(move || {
                poll_job_stream_once(
                    &poll_emitter,
                    &poll_job_id,
                    poll_route.as_deref(),
                    &mut c,
                    true,
                );
                c
            })
            .await
            .unwrap_or_else(|_| WatchCursor::snapshot_existing(&emitter.runtime, job_id, None))
        }
        None => WatchCursor::snapshot_existing(&emitter.runtime, job_id, None),
    };

    (result, final_cursor)
}

fn with_registry_loaded<T>(
    rt: &AgentRuntime,
    f: impl FnOnce(&ToolRegistry) -> T,
) -> Result<T, String> {
    let registry_lock = rt.tool_registry();
    {
        let guard = registry_lock
            .read()
            .unwrap_or_else(|e| e.into_inner());
        if !guard.is_empty() {
            return Ok(f(&guard));
        }
    }

    let index_path = &rt.paths().tools_index_path;
    if index_path.exists() {
        let loaded = ToolRegistry::load_bincode(index_path).map_err(err_str)?;
        if !loaded.is_empty() {
            let mut write_guard = registry_lock
                .write()
                .unwrap_or_else(|e| e.into_inner());
            *write_guard = loaded;
            return Ok(f(&write_guard));
        }
    }

    let guard = registry_lock
        .read()
        .unwrap_or_else(|e| e.into_inner());
    Ok(f(&guard))
}

fn ensure_registry_loaded(rt: &AgentRuntime) -> Result<ToolRegistry, String> {
    with_registry_loaded(rt, Clone::clone)
}

fn resolve_route_for_chat(cfg: &AppConfig, explicit: Option<&str>, state_route: Option<&str>) -> Option<String> {
    if let Some(r) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(r.to_string());
    }
    if cfg.llm.provider.eq_ignore_ascii_case("scripted")
        && !cfg.gateway.enabled
        && cfg.gateway.routes.is_empty()
    {
        return None;
    }
    state_route
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn spawn_watched_background_job<F>(
    emitter: StreamEmitter,
    job_id: String,
    route_id: Option<String>,
    cursor: WatchCursor,
    in_flight_slot: InFlightJobGuard,
    op_label: &'static str,
    fut: F,
) where
    F: Future<Output = anyhow::Result<Job>> + Send + 'static,
{
    let task = async move {
        let (res, mut cursor) = run_future_with_watcher(
            &emitter,
            &job_id,
            route_id.as_deref(),
            cursor,
            in_flight_slot,
            fut,
        )
        .await;
        match res {
            Ok(job) => {
                if job.status == JobStatus::Completed {
                    let rt = Arc::clone(&emitter.runtime);
                    let bg_emitter = emitter.clone();
                    let bg_job_id = job_id.clone();
                    let bg_route = route_id.clone();
                    let mut seen_proposals = std::mem::take(&mut cursor.seen_proposal_ids);
                    let post_task = async move {
                        match rt
                            .analyze_job_for_improvements(&bg_job_id, bg_route.as_deref())
                            .await
                        {
                            Ok(_) => {
                                emit_new_optimization_proposals(
                                    &bg_emitter,
                                    &bg_job_id,
                                    &mut seen_proposals,
                                );
                            }
                            Err(err) => {
                                tracing::warn!(
                                    job_id = %bg_job_id,
                                    error = %err,
                                    "post-job self-tuning analysis failed"
                                );
                            }
                        }
                    };
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn(post_task);
                    } else {
                        tauri::async_runtime::spawn(post_task);
                    }
                }
            }
            Err(err) => {
                let msg = err.to_string();
                tracing::error!(job_id = %job_id, op = op_label, error = %msg, "background desktop_v2 job failed");
                emitter.emit_stream(AgentStreamEvent::StatusChanged {
                    job_id: job_id.clone(),
                    status: "failed".to_string(),
                    error: Some(msg.clone()),
                    timestamp: now_iso(),
                });
                emitter.emit_job_status(&job_id, "failed", Some(msg));
            }
        }
    };
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(task);
    } else {
        tauri::async_runtime::spawn(task);
    }
}

pub(crate) fn spawn_watched_job_with_guard(
    state: &AppState,
    app: Option<&AppHandle>,
    job_id: String,
    initial_status: &str,
    guard: agent_runtime::JobRunGuard,
) -> Result<(), String> {
    let slot = state.try_reserve_job_slot(&job_id)?;
    let emitter = StreamEmitter::from_state(state, app);
    let cursor = WatchCursor::snapshot_existing(&state.runtime, &job_id, Some(initial_status));
    let bg_route = state.active_route_id();
    emitter.emit_stream(AgentStreamEvent::StatusChanged {
        job_id: job_id.clone(),
        status: initial_status.to_string(),
        error: None,
        timestamp: now_iso(),
    });
    emitter.emit_job_status(&job_id, initial_status, None);

    let rt = Arc::clone(&state.runtime);
    let bg_job_id = job_id.clone();
    spawn_watched_background_job(
        emitter,
        job_id,
        bg_route,
        cursor,
        slot,
        "run_with_guard",
        async move { rt.run_with_guard(&bg_job_id, guard).await },
    );
    Ok(())
}

pub(crate) fn spawn_watched_retry_job(
    state: &AppState,
    app: Option<&AppHandle>,
    job_id: String,
) -> Result<(), String> {
    let _ = state.runtime.storage().get_job(&job_id).map_err(err_str)?;
    let slot = state.try_reserve_job_slot(&job_id)?;
    let guard = state
        .runtime
        .try_acquire_job_guard(&job_id)
        .map_err(err_str)?;
    let emitter = StreamEmitter::from_state(state, app);
    let cursor = WatchCursor::snapshot_existing(&state.runtime, &job_id, Some("queued"));
    let bg_route = state.active_route_id();

    emitter.emit_stream(AgentStreamEvent::StatusChanged {
        job_id: job_id.clone(),
        status: "queued".to_string(),
        error: None,
        timestamp: now_iso(),
    });
    emitter.emit_job_status(&job_id, "queued", None);

    let rt = Arc::clone(&state.runtime);
    let bg_job_id = job_id.clone();
    spawn_watched_background_job(
        emitter,
        job_id,
        bg_route,
        cursor,
        slot,
        "retry_job",
        async move { rt.retry_job_with_guard(&bg_job_id, guard).await },
    );
    Ok(())
}

pub async fn send_message_impl(
    state: &AppState,
    app: Option<&AppHandle>,
    text: String,
    conversation_id: Option<String>,
    input_path: Option<String>,
    route_id: Option<String>,
) -> Result<SendMessageResponse, String> {
    let cfg = state.runtime.config_snapshot();
    let state_route = state.active_route_id();
    let llm_override = resolve_route_for_chat(&cfg, route_id.as_deref(), state_route.as_deref());
    let inp = normalize_optional_path(input_path);

    let pre_slot = match conversation_id.as_deref() {
        Some(conv_id) => Some(state.try_reserve_job_slot(conv_id)?),
        None => None,
    };

    let (job_id, guard) = state
        .runtime
        .chat_send_for_run(
            &text,
            conversation_id.as_deref(),
            inp.as_deref(),
            llm_override.as_deref(),
        )
        .map_err(err_str)?;

    let slot = match pre_slot {
        Some(s) if Some(job_id.as_str()) == conversation_id.as_deref() => s,
        other => {
            drop(other);
            state.try_reserve_job_slot(&job_id)?
        }
    };

    if let Some(ref rid) = llm_override {
        state.set_active_route_id(Some(rid.clone()));
    }

    let job = state.runtime.storage().get_job(&job_id).map_err(err_str)?;
    let initial_status = job.status.as_str().to_string();

    let emitter = StreamEmitter::from_state(state, app);
    let cursor = WatchCursor::snapshot_existing(&state.runtime, &job_id, Some(&initial_status));
    emitter.emit_stream(AgentStreamEvent::StatusChanged {
        job_id: job_id.clone(),
        status: initial_status.clone(),
        error: None,
        timestamp: now_iso(),
    });
    emitter.emit_job_status(&job_id, &initial_status, None);

    let rt = Arc::clone(&state.runtime);
    let bg_job_id = job_id.clone();
    let bg_route = llm_override.or(state_route);
    spawn_watched_background_job(
        emitter,
        job_id.clone(),
        bg_route,
        cursor,
        slot,
        "send_message",
        async move { rt.run_with_guard(&bg_job_id, guard).await },
    );

    Ok(SendMessageResponse {
        job_id,
        status: initial_status,
    })
}

pub fn get_session_history_impl(
    state: &AppState,
    session_id: String,
) -> Result<SessionHistoryDto, String> {
    let rt = &state.runtime;
    let detail = rt.job_detail(&session_id).map_err(err_str)?;
    let job = detail.job.clone();
    let mut chat_logs = rt
        .storage()
        .list_chat_logs(&session_id)
        .map_err(err_str)?;
    if chat_logs.is_empty() && job.source == "swarm" {
        let _ = rt.storage().backfill_swarm_chat_sessions();
        agent_harness::swarm::seed_chat_logs_from_job_messages(rt.storage(), &job);
        chat_logs = rt
            .storage()
            .list_chat_logs(&session_id)
            .map_err(err_str)?;
    }
    let latest_checkpoint = rt
        .storage()
        .get_latest_task_checkpoint(&session_id)
        .map_err(err_str)?;
    let pending_approval = rt
        .storage()
        .get_pending_approval(&session_id)
        .map_err(err_str)?
        .map(|approval| {
            let parsed_args = serde_json::from_str::<serde_json::Value>(&approval.args_json)
                .unwrap_or(serde_json::Value::Null);
            let approval_kind = agent_harness::policy::classify_approval_kind(
                &approval.tool_name,
                &parsed_args,
                &approval.summary,
            );
            let is_destructive = is_approval_destructive(rt, approval_kind, &approval.tool_name);
            PendingApprovalDto {
                approval,
                approval_kind,
                is_destructive,
                snapshots: detail.snapshots.clone(),
            }
        });

    Ok(SessionHistoryDto {
        session_id,
        job,
        detail,
        chat_logs,
        latest_checkpoint,
        pending_approval,
    })
}

pub async fn approve_destructive_action_impl(
    state: &AppState,
    app: Option<&AppHandle>,
    job_id: String,
    note: Option<String>,
) -> Result<Job, String> {
    let mut job = state.runtime.storage().get_job(&job_id).map_err(err_str)?;
    if state
        .runtime
        .storage()
        .get_pending_approval(&job_id)
        .map_err(err_str)?
        .is_none()
    {
        return Err(format!(
            "Không có yêu cầu phê duyệt đang chờ cho phiên `{job_id}`."
        ));
    }

    let slot = state.try_reserve_job_slot(&job_id)?;
    let guard = state
        .runtime
        .try_acquire_job_guard(&job_id)
        .map_err(err_str)?;

    let emitter = StreamEmitter::from_state(state, app);
    let cursor = WatchCursor::snapshot_existing(&state.runtime, &job_id, Some("executing"));
    let route_id = state.active_route_id();

    emitter.emit_stream(AgentStreamEvent::StatusChanged {
        job_id: job_id.clone(),
        status: "executing".to_string(),
        error: None,
        timestamp: now_iso(),
    });
    emitter.emit_job_status(&job_id, "executing", None);

    let rt = Arc::clone(&state.runtime);
    let bg_job_id = job_id.clone();
    let bg_route = route_id.clone();
    spawn_watched_background_job(
        emitter,
        job_id,
        route_id,
        cursor,
        slot,
        "approve_destructive_action",
        async move {
            rt.approve_with_guard(&bg_job_id, note, bg_route.as_deref(), guard)
                .await
        },
    );

    job.status = JobStatus::Executing;
    Ok(job)
}

pub fn rollback_snapshot_impl(
    state: &AppState,
    app: Option<&AppHandle>,
    job_id: String,
    reject_pending: Option<bool>,
    note: Option<String>,
) -> Result<RollbackSnapshotResponse, String> {
    let rt = &state.runtime;
    let job = rt.storage().get_job(&job_id).map_err(err_str)?;
    let (final_status, restored_files) = if reject_pending.unwrap_or(false)
        && job.status == JobStatus::WaitingApproval
    {
        let snapshots_before = rt.storage().list_snapshots(&job_id).map_err(err_str)?;
        let rejected_job = rt.reject(&job_id, note).map_err(err_str)?;
        // `rt.reject` invokes `storage.restore_job` atomically; verify actual post-restore
        // filesystem state for each snapshot rather than blindly echoing pre-computed paths.
        let actual_restored: Vec<String> = snapshots_before
            .into_iter()
            .filter_map(|s| {
                let p = std::path::Path::new(&s.file_path);
                let restored_ok = if s.existed { p.exists() } else { !p.exists() };
                if !restored_ok {
                    tracing::warn!(
                        job_id = %job_id,
                        file_path = %s.file_path,
                        existed = s.existed,
                        "snapshot path did not match expected post-reject restored state"
                    );
                }
                restored_ok.then_some(s.file_path)
            })
            .collect();
        (rejected_job.status.as_str().to_string(), actual_restored)
    } else {
        let restored = rt.rollback(&job_id).map_err(err_str)?;
        ("rolled_back".to_string(), restored)
    };

    let emitter = StreamEmitter::from_state(state, app);
    emitter.emit_stream(AgentStreamEvent::StatusChanged {
        job_id: job_id.clone(),
        status: final_status.clone(),
        error: None,
        timestamp: now_iso(),
    });
    emitter.emit_job_status(&job_id, &final_status, None);

    Ok(RollbackSnapshotResponse {
        job_id,
        status: final_status,
        restored_files,
    })
}

pub fn list_synced_tools_impl(
    state: &AppState,
    domain_filter: Option<String>,
    query: Option<String>,
) -> Result<SyncedToolsInventoryDto, String> {
    let rt = &state.runtime;

    let index_path = rt.paths().tools_index_path.to_string_lossy().to_string();
    let index_size_bytes = fs::metadata(&rt.paths().tools_index_path)
        .map(|m| m.len())
        .unwrap_or(0);
    let routing_cache_pb = rt.paths().routing_cache_path();
    let routing_cache_path = routing_cache_pb.to_string_lossy().to_string();
    let routing_cache_exists = routing_cache_pb.exists();

    let domain_trim = domain_filter
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let parsed_domain = domain_trim.and_then(AppDomain::parse_alias);

    let folded_query = query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|q| fold_vietnamese_ascii(q).to_ascii_lowercase());

    let (embedder_id, total_tools, domains, tools) = with_registry_loaded(rt, |registry| {
        let mut domains = BTreeMap::new();
        for entry in &registry.entries {
            let domain_key = entry
                .domain
                .map(|d| d.canonical_name().to_string())
                .unwrap_or_else(|| entry.server_id.clone());
            *domains.entry(domain_key).or_insert(0) += 1;
        }

        let mut tools = Vec::new();
        for entry in &registry.entries {
            if let Some(df) = domain_trim {
                let domain_matches = parsed_domain.is_some_and(|pd| entry.domain == Some(pd))
                    || entry
                        .domain
                        .is_some_and(|d| d.canonical_name().eq_ignore_ascii_case(df))
                    || entry.server_id.eq_ignore_ascii_case(df);
                if !domain_matches {
                    continue;
                }
            }

            if let Some(ref q) = folded_query {
                let hay_full = fold_vietnamese_ascii(&entry.full_name).to_ascii_lowercase();
                let hay_raw = fold_vietnamese_ascii(&entry.raw_name).to_ascii_lowercase();
                let hay_desc = fold_vietnamese_ascii(&entry.description).to_ascii_lowercase();
                let hay_server = fold_vietnamese_ascii(&entry.server_id).to_ascii_lowercase();
                let tag_match = entry.tags.iter().any(|t| {
                    fold_vietnamese_ascii(t)
                        .to_ascii_lowercase()
                        .contains(q.as_str())
                });
                if !hay_full.contains(q.as_str())
                    && !hay_raw.contains(q.as_str())
                    && !hay_desc.contains(q.as_str())
                    && !hay_server.contains(q.as_str())
                    && !tag_match
                {
                    continue;
                }
            }

            tools.push(SyncedToolItemDto {
                full_name: entry.full_name.clone(),
                server_id: entry.server_id.clone(),
                domain: entry.domain.map(|d| d.canonical_name().to_string()),
                description: entry.description.clone(),
                is_core: entry.is_core,
                is_destructive: entry.is_destructive,
                tags: entry.tags.clone(),
            });
        }

        (registry.embedder_id.clone(), registry.len(), domains, tools)
    })?;

    Ok(SyncedToolsInventoryDto {
        index_path,
        index_size_bytes,
        routing_cache_path,
        routing_cache_exists,
        embedder_id,
        total_tools,
        domains,
        tools,
    })
}

fn build_hybrid_routing_report(
    storage: &agent_storage::Storage,
) -> Result<HybridRoutingReport, String> {
    let installed_apps = storage.list_installed_apps(None).map_err(err_str)?;
    let app_commands = storage.list_app_commands(None).map_err(err_str)?;
    let app_mcp_tools = storage.list_app_mcp_tools(None).map_err(err_str)?;
    let telemetry_aggs = storage
        .aggregate_routing_telemetry(None, None)
        .map_err(err_str)?;

    let mut cli_counts: HashMap<String, usize> = HashMap::new();
    for cmd in app_commands {
        *cli_counts.entry(cmd.app_name).or_insert(0) += 1;
    }

    let mut mcp_counts: HashMap<String, usize> = HashMap::new();
    for tool in app_mcp_tools {
        *mcp_counts.entry(tool.app_name).or_insert(0) += 1;
    }

    let apps: Vec<AppStatusDiagnostic> = installed_apps
        .into_iter()
        .map(|app| {
            let cli_commands = cli_counts.get(&app.app_name).copied().unwrap_or(0);
            let mcp_tools = mcp_counts.get(&app.app_name).copied().unwrap_or(0);
            AppStatusDiagnostic {
                app_name: app.app_name,
                domain_scope: app.domain,
                status: app.status.as_str().to_string(),
                batch_transport: app.batch_transport,
                cli_commands,
                mcp_tools,
            }
        })
        .collect();

    #[derive(Default)]
    struct DomainAccum {
        cli_calls: u64,
        mcp_calls: u64,
        fallback_calls: u64,
        total_calls: u64,
        weighted_latency_ms: f64,
        est_tokens_saved: u64,
    }

    let mut by_domain: BTreeMap<String, DomainAccum> = BTreeMap::new();
    for agg in telemetry_aggs {
        let calls = u64::try_from(agg.total_calls.max(0)).unwrap_or(0);
        let fallback = u64::try_from(agg.fallback_calls.max(0)).unwrap_or(0);
        let tokens_saved = u64::try_from(agg.total_est_tokens_saved.max(0)).unwrap_or(0);
        let entry = by_domain.entry(agg.domain_scope).or_default();
        let mode = agg.execution_mode.trim().to_ascii_lowercase();
        if mode.starts_with("cli") || mode == "hybrid" {
            entry.cli_calls = entry.cli_calls.saturating_add(calls);
        } else {
            entry.mcp_calls = entry.mcp_calls.saturating_add(calls);
        }
        entry.fallback_calls = entry.fallback_calls.saturating_add(fallback);
        entry.total_calls = entry.total_calls.saturating_add(calls);
        entry.weighted_latency_ms += agg.avg_latency_ms * (calls as f64);
        entry.est_tokens_saved = entry.est_tokens_saved.saturating_add(tokens_saved);
    }

    let domains: Vec<DomainRoutingTelemetryRow> = by_domain
        .into_iter()
        .map(|(domain_scope, acc)| {
            let exec_total = acc.cli_calls.saturating_add(acc.mcp_calls);
            let cli_ratio = if exec_total == 0 {
                0.0
            } else {
                acc.cli_calls as f64 / exec_total as f64
            };
            let avg_latency_ms = if acc.total_calls == 0 {
                0.0
            } else {
                acc.weighted_latency_ms / (acc.total_calls as f64)
            };
            DomainRoutingTelemetryRow {
                domain_scope,
                cli_calls: acc.cli_calls,
                mcp_calls: acc.mcp_calls,
                fallback_calls: acc.fallback_calls,
                cli_ratio,
                avg_latency_ms,
                est_tokens_saved: acc.est_tokens_saved,
            }
        })
        .collect();

    Ok(HybridRoutingReport::from_rows(apps, domains))
}

pub fn diagnose_tool_routing_impl(
    state: &AppState,
    prompt: String,
    top_k: Option<usize>,
    domain: Option<String>,
) -> Result<RoutingDiagnosticDto, String> {
    let rt = &state.runtime;
    let registry = ensure_registry_loaded(rt)?;
    let parsed_domain = match domain.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(
            AppDomain::parse_alias(raw)
                .ok_or_else(|| format!("Unknown MCP domain or server alias: {raw}"))?,
        ),
        None => None,
    };
    let k = top_k.unwrap_or(10).clamp(1, 50);
    let retriever = HybridRetriever::new(Arc::new(registry), rt.embedder());
    let hybrid_report = build_hybrid_routing_report(rt.storage())?;
    let report = diagnose_routing(&retriever, &prompt, parsed_domain, k)
        .map_err(err_str)?
        .with_hybrid_report(hybrid_report.clone());
    let formatted_table = format_diagnostic_table(&report);

    Ok(RoutingDiagnosticDto {
        report,
        formatted_table,
        hybrid_report: Some(hybrid_report),
    })
}

fn transport_label(kind: McpTransportKind) -> &'static str {
    match kind {
        McpTransportKind::Stdio => "stdio",
        McpTransportKind::StreamableHttp => "streamable_http",
        McpTransportKind::Sse => "sse",
    }
}

#[cfg(target_os = "windows")]
fn split_csv_row(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '"' {
            if in_quotes && chars.peek() == Some(&'"') {
                current.push('"');
                let _ = chars.next();
            } else {
                in_quotes = !in_quotes;
            }
        } else if ch == ',' && !in_quotes {
            fields.push(std::mem::take(&mut current));
        } else {
            current.push(ch);
        }
    }
    fields.push(current);
    fields
}

#[cfg(target_os = "windows")]
fn parse_windows_tasklist_memory_value_kb(mem_raw: &str) -> Option<u64> {
    let mem_raw = mem_raw.trim();
    let digits: String = mem_raw.chars().filter(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    let val = digits.parse::<u64>().ok()?;
    let upper = mem_raw.to_ascii_uppercase();
    if upper.ends_with(" M") || upper.ends_with(" MB") {
        return Some(val.saturating_mul(1024));
    }
    Some(val)
}

#[cfg(target_os = "windows")]
fn parse_windows_tasklist_memories_kb(stdout: &str, target_pids: &HashSet<u32>) -> HashMap<u32, u64> {
    let mut map = HashMap::with_capacity(target_pids.len());
    if target_pids.is_empty() {
        return map;
    }
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let fields = split_csv_row(trimmed);
        let Some(pid) = fields.get(1).and_then(|s| s.trim().parse::<u32>().ok()) else {
            continue;
        };
        if !target_pids.contains(&pid) {
            continue;
        }
        if let Some(mem_raw) = fields.get(4)
            && let Some(kb) = parse_windows_tasklist_memory_value_kb(mem_raw)
        {
            map.insert(pid, kb);
            if map.len() == target_pids.len() {
                break;
            }
        }
    }
    map
}

#[cfg(target_os = "linux")]
fn parse_linux_proc_status_vmrss_kb(contents: &str) -> Option<u64> {
    for line in contents.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let num = rest.split_whitespace().next()?;
            return num.parse::<u64>().ok();
        }
    }
    None
}

fn query_processes_memory_kb(pids: &[u32]) -> HashMap<u32, u64> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let target_pids: HashSet<u32> = pids.iter().copied().collect();
        if target_pids.is_empty() {
            return HashMap::new();
        }
        // Run a single tasklist invocation instead of spawning one process per PID.
        let Ok(output) = std::process::Command::new("tasklist")
            .args(["/FO", "CSV", "/NH"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        else {
            return HashMap::new();
        };
        if !output.status.success() {
            return HashMap::new();
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        parse_windows_tasklist_memories_kb(&stdout, &target_pids)
    }
    #[cfg(target_os = "linux")]
    {
        let mut map = HashMap::with_capacity(pids.len());
        for &pid in pids {
            if let Ok(status) = fs::read_to_string(format!("/proc/{pid}/status"))
                && let Some(kb) = parse_linux_proc_status_vmrss_kb(&status)
            {
                map.insert(pid, kb);
            }
        }
        map
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = pids;
        HashMap::new()
    }
}

fn resolve_mcp_process_display_name(
    server_id: &str,
    configured_display_name: Option<&str>,
) -> String {
    if let Some(name) = configured_display_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return name.to_string();
    }
    let known = app_display_name(server_id);
    if known != "Craft App" {
        known.to_string()
    } else {
        server_id.to_string()
    }
}

fn should_include_mcp_process(
    srv: &McpServerConfig,
    alive: bool,
    tools_cached: usize,
    synced_tool_count: usize,
) -> bool {
    match srv.transport {
        McpTransportKind::Stdio => {
            let cmd = srv.command.trim();
            if cmd.is_empty() {
                return false;
            }
            let path = Path::new(cmd);
            let basename = cmd.rsplit(['/', '\\']).next().unwrap_or(cmd);
            let stem = Path::new(basename)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(basename);
            let is_mock = stem.eq_ignore_ascii_case("mock-craft-mcp");
            if is_mock {
                return false;
            }
            // Drop GUI-only or stale/uninstalled non-business entries that have no MCP tools.
            if !srv.is_business && !alive && tools_cached == 0 && synced_tool_count == 0 {
                if srv.args.is_empty() {
                    return false;
                }
                let looks_like_windows_abs = cmd.len() >= 3
                    && cmd.as_bytes()[0].is_ascii_alphabetic()
                    && cmd.as_bytes()[1] == b':'
                    && matches!(cmd.as_bytes()[2], b'\\' | b'/');
                if (path.is_absolute() || looks_like_windows_abs) && !path.exists() {
                    return false;
                }
            }
            true
        }
        McpTransportKind::StreamableHttp | McpTransportKind::Sse => srv
            .url
            .as_deref()
            .map(str::trim)
            .is_some_and(|u| !u.is_empty()),
    }
}

pub async fn inspect_mcp_processes_impl(state: &AppState) -> Result<Vec<McpProcessStatusDto>, String> {
    let rt = &state.runtime;
    let cfg = rt.config_snapshot();
    let mcp = rt.mcp_arc();
    let health_list = mcp.health_check_all().await;
    let pids = mcp.server_pids().await;

    let health_map: HashMap<String, ServerHealth> = health_list
        .into_iter()
        .map(|h| (h.server_id.clone(), h))
        .collect();

    let synced_counts = with_registry_loaded(rt, |registry| {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for entry in &registry.entries {
            *counts.entry(entry.server_id.clone()).or_insert(0) += 1;
        }
        counts
    })?;

    let unique_pids: Vec<u32> = pids.values().copied().collect();
    let memory_by_pid: HashMap<u32, u64> = if unique_pids.is_empty() {
        HashMap::new()
    } else {
        tokio::task::spawn_blocking(move || query_processes_memory_kb(&unique_pids))
            .await
            .unwrap_or_default()
    };

    let mut out = Vec::with_capacity(cfg.mcp.servers.len());
    for (server_id, srv) in &cfg.mcp.servers {
        let health = health_map.get(server_id);
        let alive = health.is_some_and(|h| h.alive);
        let tools_cached = health.map_or(0, |h| h.tools_cached);
        let synced_tool_count = synced_counts.get(server_id).copied().unwrap_or(0);
        if !should_include_mcp_process(srv, alive, tools_cached, synced_tool_count) {
            continue;
        }

        let display_name =
            resolve_mcp_process_display_name(server_id, srv.display_name.as_deref());
        let pid = pids.get(server_id).copied();
        let memory_kb = pid.and_then(|p| memory_by_pid.get(&p).copied());

        out.push(McpProcessStatusDto {
            server_id: server_id.clone(),
            display_name,
            transport: transport_label(srv.transport).to_string(),
            enabled: srv.enabled,
            alive,
            idle_secs: health.map_or(0, |h| h.idle_secs),
            restart_count: health.map_or(0, |h| h.restart_count),
            tools_cached,
            synced_tool_count,
            ping_ok: health.and_then(|h| h.ping_ok),
            pid,
            memory_kb,
        });
    }

    Ok(out)
}

pub async fn sync_mcp_tools_impl(
    state: &AppState,
    app: Option<&AppHandle>,
    servers: Option<Vec<String>>,
    apps_config_path: Option<String>,
    overrides_path: Option<String>,
) -> Result<SyncToolsReport, String> {
    let apps_pb = normalize_optional_path(apps_config_path);
    let overrides_pb = normalize_optional_path(overrides_path);
    let report = state
        .runtime
        .sync_tools_with_options(
            servers.as_deref(),
            apps_pb.as_deref(),
            overrides_pb.as_deref(),
            None,
        )
        .await
        .map_err(err_str)?;

    let scan_report = match state
        .runtime
        .app_discovery()
        .fast_scan_with_reason("sync_mcp_tools")
        .await
    {
        Ok(scan) => Some(scan),
        Err(err) => {
            tracing::warn!(error = %err, "app discovery scan during sync_mcp_tools failed");
            None
        }
    };

    if let Some(app_handle) = app {
        let _ = app_handle.emit(TOOLS_SYNCED_EVENT, &report);

        let mut added_apps = Vec::new();
        let mut updated_apps: Vec<String> = Vec::new();
        let mut removed_apps = Vec::new();
        let mut activated_overrides = 0usize;
        let mut invalidated_cache_entries = 0usize;

        if let Some(ref scan) = scan_report {
            added_apps = scan.added_apps.clone();
            updated_apps = scan.updated_apps.clone();
            removed_apps = scan.removed_apps.clone();
            activated_overrides = scan.activated_overrides;
            invalidated_cache_entries = scan.invalidated_cache_entries;
        }
        for srv in &report.servers_synced {
            if !added_apps.contains(srv) && !updated_apps.contains(srv) {
                updated_apps.push(srv.clone());
            }
        }

        if !added_apps.is_empty()
            || !updated_apps.is_empty()
            || !removed_apps.is_empty()
            || activated_overrides > 0
        {
            let mut affected_domains: Vec<String> = added_apps
                .iter()
                .chain(updated_apps.iter())
                .chain(removed_apps.iter())
                .filter_map(|app_name| domain_scope_for_server(app_name).map(str::to_string))
                .collect();
            affected_domains.sort();
            affected_domains.dedup();

            let payload = AppIndexUpdatedDto {
                reason: "sync_mcp_tools".to_string(),
                added_apps,
                updated_apps,
                removed_apps,
                activated_overrides,
                invalidated_cache_entries,
                affected_domains,
                timestamp: now_iso(),
            };
            let _ = app_handle.emit(APP_INDEX_UPDATED_EVENT, &payload);
        }
    }

    Ok(report)
}

fn is_web_route_descriptor(provider: &str, id: &str, model: &str) -> bool {
    ProviderKind::parse(provider) == Some(ProviderKind::WebAccount)
        || WebProviderKind::parse(provider).is_some()
        || WebProviderKind::from_model_alias(id).is_some()
        || WebProviderKind::from_model_alias(model).is_some()
        || id.trim().to_ascii_lowercase().starts_with("web/")
        || model.trim().to_ascii_lowercase().starts_with("web/")
}

fn route_has_api_key(route: &GatewayRouteConfig) -> bool {
    if is_web_route_descriptor(&route.provider, &route.id, &route.model) {
        return false;
    }
    if let Some(env_name) = route
        .api_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if std::env::var(env_name)
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
        {
            return true;
        }
        let secret_key = env_name.to_ascii_lowercase();
        if secrets::get_secret(&secret_key).is_some_and(|v| !v.trim().is_empty()) {
            return true;
        }
    }
    resolve_provider_api_key(&route.provider).is_some()
}

const GATEWAY_CACHE_TTL_SECS: u64 = 15;

struct CachedGatewayHandle {
    runtime_ptr: usize,
    cfg_hash: u64,
    built_at: Instant,
    gateway: Arc<llm_gateway::LlmGateway>,
}

static GATEWAY_HANDLE_CACHE: OnceLock<StdMutex<Option<CachedGatewayHandle>>> = OnceLock::new();

fn gateway_config_quick_hash(cfg: &AppConfig) -> u64 {
    let mut hasher = DefaultHasher::new();
    cfg.llm.provider.hash(&mut hasher);
    cfg.llm.model.hash(&mut hasher);
    cfg.llm.base_url.hash(&mut hasher);
    cfg.llm.timeout_secs.hash(&mut hasher);
    cfg.gateway.enabled.hash(&mut hasher);
    cfg.gateway.primary_route.hash(&mut hasher);
    cfg.gateway.fallback_routes.hash(&mut hasher);
    cfg.gateway.routes.len().hash(&mut hasher);
    for route in &cfg.gateway.routes {
        route.id.hash(&mut hasher);
        route.provider.hash(&mut hasher);
        route.model.hash(&mut hasher);
        route.base_url.hash(&mut hasher);
        route.api_key_env.hash(&mut hasher);
        route.enabled.hash(&mut hasher);
        route.timeout_secs.hash(&mut hasher);
    }
    hasher.finish()
}

fn get_or_build_cached_gateway(
    rt: &AgentRuntime,
    cfg: &AppConfig,
) -> Option<Arc<llm_gateway::LlmGateway>> {
    let runtime_ptr = rt as *const AgentRuntime as usize;
    let cfg_hash = gateway_config_quick_hash(cfg);
    let cache = GATEWAY_HANDLE_CACHE.get_or_init(|| StdMutex::new(None));
    if let Ok(guard) = cache.lock()
        && let Some(ref entry) = *guard
        && entry.runtime_ptr == runtime_ptr
        && entry.cfg_hash == cfg_hash
        && entry.built_at.elapsed() < Duration::from_secs(GATEWAY_CACHE_TTL_SECS)
    {
        return Some(Arc::clone(&entry.gateway));
    }

    let built = build_gateway_with_web_transport(cfg, None, rt.web_transport()).ok()?;
    if let Ok(mut guard) = cache.lock() {
        *guard = Some(CachedGatewayHandle {
            runtime_ptr,
            cfg_hash,
            built_at: Instant::now(),
            gateway: Arc::clone(&built),
        });
    }
    Some(built)
}

pub fn get_llm_gateway_status_impl(state: &AppState) -> Result<LlmGatewayStatusDto, String> {
    let rt = &state.runtime;
    let cfg = rt.config_snapshot();
    let state_active_route = state.active_route_id();
    let fallback_routes = cfg.gateway.fallback_routes.clone();

    let built_gateway = get_or_build_cached_gateway(rt, &cfg);
    let mut routes: Vec<GatewayRouteInfoDto> = match built_gateway.as_ref() {
        Some(gw) => gw
            .describe_routes()
            .into_iter()
            .map(|summary| {
                let cfg_route = cfg
                    .gateway
                    .routes
                    .iter()
                    .find(|r| r.id.eq_ignore_ascii_case(&summary.id));
                let provider = cfg_route
                    .map(|r| r.provider.clone())
                    .unwrap_or_else(|| summary.kind.as_str().to_string());
                let is_web = summary.kind == ProviderKind::WebAccount
                    || is_web_route_descriptor(&provider, &summary.id, &summary.model);
                let base_url = if is_web {
                    None
                } else {
                    cfg_route
                        .and_then(|r| r.base_url.clone())
                        .or_else(|| Some(cfg.llm.base_url.clone()))
                };
                let has_api_key = if is_web {
                    false
                } else {
                    cfg_route
                        .map(route_has_api_key)
                        .unwrap_or_else(|| resolve_provider_api_key(&provider).is_some())
                };
                let is_fallback = fallback_routes
                    .iter()
                    .any(|f| f.eq_ignore_ascii_case(&summary.id));
                let is_primary = state_active_route
                    .as_deref()
                    .map(|active| summary.id.eq_ignore_ascii_case(active))
                    .unwrap_or(summary.is_primary);
                let circuit_open = gw.is_route_circuit_open(&summary.id);
                GatewayRouteInfoDto {
                    id: summary.id,
                    provider,
                    model: summary.model,
                    base_url,
                    is_primary,
                    is_fallback,
                    has_api_key,
                    circuit_open,
                }
            })
            .collect(),
        None => {
            if !cfg.gateway.routes.is_empty() {
                let primary_id = state_active_route
                    .as_deref()
                    .or(cfg.gateway.primary_route.as_deref())
                    .map(str::to_string);
                let mut seen_primary = false;
                cfg.gateway
                    .routes
                    .iter()
                    .enumerate()
                    .map(|(idx, route)| {
                        let id = if route.id.trim().is_empty() {
                            format!("route-{}", idx + 1)
                        } else {
                            route.id.trim().to_string()
                        };
                        let is_primary = if let Some(ref pid) = primary_id {
                            id.eq_ignore_ascii_case(pid)
                        } else if route.enabled && !seen_primary {
                            seen_primary = true;
                            true
                        } else {
                            false
                        };
                        let is_fallback = fallback_routes
                            .iter()
                            .any(|f| f.eq_ignore_ascii_case(&id));
                        let model = if route.model.trim().is_empty() {
                            cfg.llm.model.clone()
                        } else {
                            route.model.clone()
                        };
                        let is_web = is_web_route_descriptor(&route.provider, &id, &model);
                        let base_url = if is_web {
                            None
                        } else {
                            route.base_url.clone()
                        };
                        let has_api_key = if is_web {
                            false
                        } else {
                            route_has_api_key(route)
                        };
                        GatewayRouteInfoDto {
                            id,
                            provider: route.provider.clone(),
                            model,
                            base_url,
                            is_primary,
                            is_fallback,
                            has_api_key,
                            circuit_open: false,
                        }
                    })
                    .collect()
            } else {
                let id = state_active_route
                    .clone()
                    .unwrap_or_else(|| cfg.llm.provider.clone());
                let is_web = is_web_route_descriptor(&cfg.llm.provider, &id, &cfg.llm.model);
                let has_api_key = if is_web {
                    false
                } else {
                    cfg.llm.provider.eq_ignore_ascii_case("scripted")
                        || resolve_provider_api_key(&cfg.llm.provider).is_some()
                };
                let base_url = if is_web {
                    None
                } else {
                    Some(cfg.llm.base_url.clone())
                };
                vec![GatewayRouteInfoDto {
                    id,
                    provider: cfg.llm.provider.clone(),
                    model: cfg.llm.model.clone(),
                    base_url,
                    is_primary: true,
                    is_fallback: false,
                    has_api_key,
                    circuit_open: false,
                }]
            }
        }
    };

    // Ensure all 3 WebAccountProvider aliases are visible in gateway routes when connected
    // or explicitly configured, while preserving existing API / Ollama routes.
    let active_model_lower = cfg.llm.model.trim().to_ascii_lowercase();
    for web_kind in WebProviderKind::ALL {
        let alias = web_kind.model_alias();
        let is_connected = rt
            .storage()
            .get_web_provider_account(web_kind.as_str())
            .ok()
            .flatten()
            .and_then(|rec| WebProviderStatus::parse(&rec.status))
            .is_some_and(|st| st == WebProviderStatus::Connected);
        let is_primary = state_active_route
            .as_deref()
            .is_some_and(|a| {
                a.eq_ignore_ascii_case(alias)
                    || a.eq_ignore_ascii_case(web_kind.as_str())
                    || WebProviderKind::from_model_alias(a) == Some(web_kind)
            })
            || WebProviderKind::from_model_alias(&active_model_lower) == Some(web_kind);
        let is_fallback = fallback_routes.iter().any(|f| {
            f.eq_ignore_ascii_case(alias)
                || f.eq_ignore_ascii_case(web_kind.as_str())
                || WebProviderKind::from_model_alias(f) == Some(web_kind)
        });
        let effective_web_model = if WebProviderKind::from_model_alias(&active_model_lower)
            == Some(web_kind)
        {
            cfg.llm.model.trim().to_string()
        } else {
            alias.to_string()
        };

        if is_primary {
            for r in &mut routes {
                r.is_primary = false;
            }
        }
        let circuit_open = built_gateway
            .as_ref()
            .is_some_and(|gw| gw.is_route_circuit_open(alias));
        if let Some(existing) = routes.iter_mut().find(|r| {
            r.id.eq_ignore_ascii_case(alias)
                || r.model.eq_ignore_ascii_case(alias)
                || WebProviderKind::from_model_alias(&r.model) == Some(web_kind)
        }) {
            existing.provider = web_kind.as_str().to_string();
            existing.model = effective_web_model;
            existing.base_url = None;
            existing.has_api_key = false;
            existing.is_primary = existing.is_primary || is_primary;
            existing.is_fallback = existing.is_fallback || is_fallback;
            existing.circuit_open = existing.circuit_open || circuit_open;
        } else if is_connected || is_primary || is_fallback {
            routes.push(GatewayRouteInfoDto {
                id: alias.to_string(),
                provider: web_kind.as_str().to_string(),
                model: effective_web_model,
                base_url: None,
                is_primary,
                is_fallback,
                has_api_key: false,
                circuit_open,
            });
        }
    }

    if !routes.is_empty() && !routes.iter().any(|r| r.is_primary) {
        routes[0].is_primary = true;
    }

    let primary_route = routes.iter().find(|r| r.is_primary);
    let active_route_id = state_active_route
        .or_else(|| primary_route.map(|r| r.id.clone()))
        .or_else(|| cfg.gateway.primary_route.clone());
    let active_provider = primary_route
        .map(|r| r.provider.clone())
        .unwrap_or_else(|| cfg.llm.provider.clone());
    let active_model = primary_route
        .map(|r| r.model.clone())
        .unwrap_or_else(|| cfg.llm.model.clone());

    let (jobs_in, jobs_out, jobs_cost) = rt
        .storage()
        .with_conn(|conn| {
            conn.query_row(
                "SELECT COALESCE(SUM(token_in), 0), COALESCE(SUM(token_out), 0), COALESCE(SUM(cost_usd), 0.0) FROM jobs",
                [],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, f64>(2)?)),
            )
            .map_err(Into::into)
        })
        .map_err(err_str)?;
    let ledger = state.usage_ledger.totals();
    let last_served = rt.last_served_route(active_route_id.as_deref());
    let (
        effective_provider,
        effective_model,
        requested_route,
        fallback_used,
        fallback_reason,
    ) = if let Some(info) = last_served {
        let eff_provider = if !info.effective_provider.trim().is_empty() {
            info.effective_provider
        } else {
            info.route_id
        };
        let req_route = (!info.requested_route.trim().is_empty()).then_some(info.requested_route);
        (
            Some(eff_provider),
            Some(info.model),
            req_route,
            Some(info.fallback_used),
            info.fallback_reason,
        )
    } else {
        (None, None, None, None, None)
    };

    Ok(LlmGatewayStatusDto {
        active_provider,
        active_model,
        active_route_id,
        gateway_enabled: cfg.gateway.enabled || !cfg.gateway.routes.is_empty(),
        routes,
        fallback_routes,
        total_input_tokens: jobs_in.max(ledger.total_prompt_tokens as i64),
        total_output_tokens: jobs_out.max(ledger.total_completion_tokens as i64),
        total_cost_usd: jobs_cost.max(ledger.total_cost_usd),
        ledger_calls: ledger.total_calls,
        effective_provider,
        effective_model,
        requested_route,
        fallback_used,
        fallback_reason,
    })
}

fn default_base_url_for_provider_kind(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::OpenAiCompatible => "https://api.openai.com",
        ProviderKind::Anthropic => "https://api.anthropic.com",
        ProviderKind::Gemini => "https://generativelanguage.googleapis.com",
        ProviderKind::LocalBridge => "http://127.0.0.1:11434",
        ProviderKind::Ollama => "https://ollama.com",
        ProviderKind::WebAccount => "",
    }
}

fn reconcile_base_url_for_provider(current: &str, kind: ProviderKind) -> String {
    let trimmed = current.trim();
    if trimmed.is_empty() {
        return default_base_url_for_provider_kind(kind).to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    let is_ollama_url = lower.contains("ollama.com")
        || lower.contains("localhost:11434")
        || lower.contains("127.0.0.1:11434");
    let is_openai_url = lower.contains("api.openai.com");
    let is_anthropic_url = lower.contains("api.anthropic.com");
    let is_gemini_url = lower.contains("generativelanguage.googleapis.com");

    let mismatched = match kind {
        ProviderKind::OpenAiCompatible => is_ollama_url || is_anthropic_url || is_gemini_url,
        ProviderKind::Anthropic => is_ollama_url || is_openai_url || is_gemini_url,
        ProviderKind::Gemini => is_ollama_url || is_openai_url || is_anthropic_url,
        ProviderKind::LocalBridge => {
            is_openai_url || is_anthropic_url || is_gemini_url || lower.contains("ollama.com")
        }
        ProviderKind::Ollama => is_openai_url || is_anthropic_url || is_gemini_url,
        ProviderKind::WebAccount => false,
    };

    if mismatched {
        default_base_url_for_provider_kind(kind).to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn switch_llm_route_impl(
    state: &AppState,
    route_id_or_provider: String,
    model: Option<String>,
) -> Result<LlmGatewayStatusDto, String> {
    let target = route_id_or_provider.trim();
    if target.is_empty() {
        return Err("Route ID or provider cannot be empty".to_string());
    }
    let model_override = model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let cfg = state.runtime.config_snapshot();
    let matched_route = cfg
        .gateway
        .routes
        .iter()
        .find(|r| r.id.eq_ignore_ascii_case(target))
        .cloned();

    let next_active_route: Option<String>;

    if let Some(route) = matched_route {
        let route_id = route.id.clone();
        let matched_web_kind = WebProviderKind::parse(&route.provider)
            .or_else(|| WebProviderKind::parse(&route.id))
            .or_else(|| WebProviderKind::parse(&route.model));
        let next_provider = matched_web_kind
            .map(|wk| wk.as_str().to_string())
            .unwrap_or_else(|| route.provider.clone());
        let next_model = if let Some(web_kind) = matched_web_kind {
            model_override
                .map(|m| {
                    if WebProviderKind::from_model_alias(&m) == Some(web_kind) {
                        m
                    } else {
                        web_kind.format_model_alias(&m)
                    }
                })
                .unwrap_or_else(|| {
                    if WebProviderKind::from_model_alias(&route.model) == Some(web_kind) {
                        route.model.clone()
                    } else {
                        web_kind.model_alias().to_string()
                    }
                })
        } else {
            model_override.unwrap_or_else(|| route.model.clone())
        };
        state
            .runtime
            .update_config(|c| {
                c.gateway.enabled = true;
                c.gateway.primary_route = Some(route_id.clone());
                c.llm.provider = next_provider.clone();
                if !next_model.trim().is_empty() {
                    c.llm.model = next_model.clone();
                }
                if let Some(ref url) = route.base_url {
                    c.llm.base_url = url.clone();
                }
                if let Some(gr) = c.gateway.routes.iter_mut().find(|r| r.id == route_id) {
                    gr.provider = next_provider.clone();
                    gr.enabled = true;
                    if !next_model.trim().is_empty() {
                        gr.model = next_model.clone();
                    }
                }
            })
            .map_err(err_str)?;
        next_active_route = Some(route_id);
    } else if let Some(web_kind) = WebProviderKind::parse(target) {
        let alias = web_kind.model_alias().to_string();
        let web_provider_str = web_kind.as_str().to_string();
        let next_model = model_override
            .map(|m| {
                if WebProviderKind::from_model_alias(&m) == Some(web_kind) {
                    m
                } else {
                    web_kind.format_model_alias(&m)
                }
            })
            .unwrap_or_else(|| {
                if WebProviderKind::extract_model_variant(target).is_some() {
                    target.to_string()
                } else {
                    alias.clone()
                }
            });
        state
            .runtime
            .update_config(|c| {
                c.gateway.enabled = true;
                c.gateway.primary_route = Some(alias.clone());
                c.llm.provider = web_provider_str.clone();
                c.llm.model = next_model.clone();
                if let Some(existing) = c.gateway.routes.iter_mut().find(|r| {
                    r.id.eq_ignore_ascii_case(&alias)
                        || r.model.eq_ignore_ascii_case(&alias)
                        || WebProviderKind::from_model_alias(&r.model) == Some(web_kind)
                        || r.provider.eq_ignore_ascii_case(&web_provider_str)
                }) {
                    existing.id = alias.clone();
                    existing.provider = web_provider_str.clone();
                    existing.model = next_model.clone();
                    existing.enabled = true;
                } else {
                    c.gateway.routes.push(GatewayRouteConfig {
                        id: alias.clone(),
                        provider: web_provider_str.clone(),
                        base_url: None,
                        model: next_model.clone(),
                        timeout_secs: Some(120),
                        enabled: true,
                        ..Default::default()
                    });
                }
            })
            .map_err(err_str)?;
        next_active_route = Some(alias);
    } else if target.eq_ignore_ascii_case("scripted") {
        state
            .runtime
            .update_config(|c| {
                c.llm.provider = "scripted".to_string();
                c.gateway.primary_route = None;
                c.gateway.enabled = false;
                if let Some(ref m) = model_override {
                    c.llm.model = m.clone();
                }
            })
            .map_err(err_str)?;
        next_active_route = Some("scripted".to_string());
    } else if let Some(kind) = ProviderKind::parse(target) {
        let matching_by_kind = cfg
            .gateway
            .routes
            .iter()
            .find(|r| ProviderKind::parse(&r.provider) == Some(kind))
            .cloned();

        if let Some(route) = matching_by_kind {
            let route_id = route.id.clone();
            let next_model = model_override.unwrap_or_else(|| route.model.clone());
            state
                .runtime
                .update_config(|c| {
                    c.gateway.enabled = true;
                    c.gateway.primary_route = Some(route_id.clone());
                    c.llm.provider = route.provider.clone();
                    if !next_model.trim().is_empty() {
                        c.llm.model = next_model.clone();
                    }
                    if let Some(ref url) = route.base_url {
                        c.llm.base_url = url.clone();
                    }
                    if let Some(gr) = c.gateway.routes.iter_mut().find(|r| r.id == route_id) {
                        gr.enabled = true;
                        if !next_model.trim().is_empty() {
                            gr.model = next_model.clone();
                        }
                    }
                })
                .map_err(err_str)?;
            next_active_route = Some(route_id);
        } else {
            let canonical_provider = kind.as_str().to_string();
            state
                .runtime
                .update_config(|c| {
                    let next_base_url = reconcile_base_url_for_provider(&c.llm.base_url, kind);
                    c.llm.provider = canonical_provider.clone();
                    c.llm.base_url = next_base_url.clone();
                    if let Some(ref m) = model_override {
                        c.llm.model = m.clone();
                    }
                    c.gateway.primary_route = Some(canonical_provider.clone());
                    if c.gateway.enabled || !c.gateway.routes.is_empty() {
                        if let Some(existing) = c
                            .gateway
                            .routes
                            .iter_mut()
                            .find(|r| r.id.eq_ignore_ascii_case(&canonical_provider))
                        {
                            existing.provider = canonical_provider.clone();
                            existing.base_url = Some(next_base_url);
                            existing.model = c.llm.model.clone();
                            existing.enabled = true;
                        } else {
                            c.gateway.routes.push(GatewayRouteConfig {
                                id: canonical_provider.clone(),
                                provider: canonical_provider.clone(),
                                base_url: Some(next_base_url),
                                model: c.llm.model.clone(),
                                timeout_secs: Some(c.llm.timeout_secs),
                                enabled: true,
                                ..Default::default()
                            });
                        }
                    }
                })
                .map_err(err_str)?;
            next_active_route = Some(canonical_provider);
        }
    } else {
        return Err(format!("Unknown LLM route or provider: {target}"));
    }

    state.set_active_route_id(next_active_route);
    get_llm_gateway_status_impl(state)
}

pub async fn probe_local_readiness_with_options_impl(
    state: &AppState,
    options: Option<LocalReadinessProbeOptions>,
) -> Result<LocalReadinessReportDto, String> {
    let rt = &state.runtime;
    let cfg = rt.config_snapshot();
    let probe_opts = options.unwrap_or_else(|| LocalReadinessProbeOptions::from_config(&cfg));
    let report = rt.probe_local_readiness_with_options(probe_opts).await;

    let active_route_id = state.active_route_id();
    let last_served = rt.last_served_route(active_route_id.as_deref());
    let (effective_provider, effective_model, requested_route, fallback_used, fallback_reason) =
        if let Some(info) = last_served {
            let eff_provider = if !info.effective_provider.trim().is_empty() {
                info.effective_provider
            } else {
                info.route_id
            };
            let req_route =
                (!info.requested_route.trim().is_empty()).then_some(info.requested_route);
            (
                eff_provider,
                info.model,
                req_route,
                info.fallback_used,
                info.fallback_reason,
            )
        } else {
            (
                report.active_provider.clone(),
                report.active_model.clone(),
                active_route_id,
                false,
                None,
            )
        };

    let compact_trigger_ratio = cfg.harness.compact_trigger_ratio;
    let effective_compact_trigger_ratio =
        agent_harness::context::effective_compact_trigger_ratio(compact_trigger_ratio);
    let norm_provider = |p: &str| match p.trim().to_ascii_lowercase().as_str() {
        "ollama_local" | "ollama_cloud" => "ollama".to_string(),
        other => other.to_string(),
    };
    let route_switched = fallback_used
        || norm_provider(&effective_provider) != norm_provider(&report.active_provider)
        || !effective_model.eq_ignore_ascii_case(&report.active_model);
    let prefix_cache_stable = !route_switched;
    let prefix_status = if route_switched {
        format!(
            "Prefix thay đổi ({}/{} → {}/{}) • Compact sớm {:.0}% (cấu hình {:.0}%)",
            report.active_provider,
            report.active_model,
            effective_provider,
            effective_model,
            effective_compact_trigger_ratio * 100.0,
            compact_trigger_ratio * 100.0
        )
    } else if report.is_active_web_llm {
        format!(
            "Prefix cố định • Compact sớm {:.0}% (cấu hình {:.0}%)",
            effective_compact_trigger_ratio * 100.0,
            compact_trigger_ratio * 100.0
        )
    } else if report.is_active_local {
        format!(
            "KV-cache prefix cố định • Compact sớm {:.0}% (cấu hình {:.0}%)",
            effective_compact_trigger_ratio * 100.0,
            compact_trigger_ratio * 100.0
        )
    } else {
        format!(
            "Prefix ổn định • Compact sớm {:.0}% (cấu hình {:.0}%)",
            effective_compact_trigger_ratio * 100.0,
            compact_trigger_ratio * 100.0
        )
    };

    Ok(LocalReadinessReportDto {
        checked_at: report.checked_at,
        hardware: report.hardware,
        runtimes: report.runtimes,
        preset: report.preset,
        any_local_runtime_running: report.any_local_runtime_running,
        available_local_models_count: report.available_local_models_count,
        web_llm_ready_note: report.web_llm_ready_note,
        active_provider: report.active_provider,
        active_model: report.active_model,
        effective_provider,
        effective_model,
        requested_route,
        fallback_chain: cfg.gateway.fallback_routes,
        fallback_used,
        fallback_reason,
        is_local_model: report.is_active_local,
        is_web_llm: report.is_active_web_llm,
        active_num_ctx: report.active_num_ctx,
        num_ctx_warnings: report.num_ctx_warnings,
        prefix_cache_stable,
        prefix_status,
        compact_trigger_ratio,
        effective_compact_trigger_ratio,
    })
}

pub async fn probe_local_readiness_impl(
    state: &AppState,
) -> Result<LocalReadinessReportDto, String> {
    probe_local_readiness_with_options_impl(state, None).await
}

pub fn list_task_checkpoints_impl(
    state: &AppState,
    task_id: Option<String>,
) -> Result<Vec<TaskCheckpointDto>, String> {
    let storage = state.runtime.storage();
    let checkpoints = match task_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(tid) => storage.list_task_checkpoints(tid).map_err(err_str)?,
        None => storage.list_latest_task_checkpoints().map_err(err_str)?,
    };

    let mut out = Vec::with_capacity(checkpoints.len());
    for cp in checkpoints {
        let Ok(job) = storage.get_job(&cp.task_id) else {
            // Skip orphaned checkpoints whose backing job has been deleted.
            continue;
        };
        let task_title = job.title;
        let job_status = job.status.as_str().to_string();
        let resumable = !matches!(
            job_status.as_str(),
            "completed" | "cancelled" | "rolled_back"
        );
        out.push(TaskCheckpointDto {
            id: cp.id,
            task_id: cp.task_id.clone(),
            task_title,
            job_status,
            step_index: cp.step_index,
            plan: cp.parse_plan().unwrap_or(None),
            active_session_tools: cp.parse_active_session_tools().unwrap_or_default(),
            temp_files: cp.parse_temp_files().unwrap_or_default(),
            has_handoff: cp.handoff_state_json.is_some(),
            status: cp.status,
            created_at: cp.created_at,
            updated_at: cp.updated_at,
            resumable,
        });
    }

    Ok(out)
}

pub async fn resume_task_checkpoint_impl(
    state: &AppState,
    app: Option<&AppHandle>,
    job_id: String,
) -> Result<Job, String> {
    // Acquire both the AppState in-flight slot and the runtime JobRunGuard BEFORE
    // reading/validating the job and move both into the background task so there is
    // zero drop-and-reacquire TOCTOU gap across check-and-resume.
    let slot = state.try_reserve_job_slot(&job_id)?;
    let guard = state
        .runtime
        .try_acquire_job_guard(&job_id)
        .map_err(err_str)?;
    let mut job = state.runtime.storage().get_job(&job_id).map_err(err_str)?;
    if matches!(
        job.status,
        JobStatus::Completed | JobStatus::Cancelled | JobStatus::RolledBack
    ) {
        return Err(format!(
            "Phiên `{job_id}` đang ở trạng thái `{}` nên không thể tiếp tục từ checkpoint.",
            job.status.as_str()
        ));
    }

    let emitter = StreamEmitter::from_state(state, app);
    let cursor = WatchCursor::snapshot_existing(&state.runtime, &job_id, Some("executing"));
    let route_id = state.active_route_id();

    emitter.emit_stream(AgentStreamEvent::StatusChanged {
        job_id: job_id.clone(),
        status: "executing".to_string(),
        error: None,
        timestamp: now_iso(),
    });
    emitter.emit_job_status(&job_id, "executing", None);

    let rt = Arc::clone(&state.runtime);
    let bg_job_id = job_id.clone();
    spawn_watched_background_job(
        emitter,
        job_id,
        route_id,
        cursor,
        slot,
        "resume_task_checkpoint",
        async move {
            rt.resume_from_checkpoint_with_guard(&bg_job_id, guard)
                .await
        },
    );

    job.status = JobStatus::Executing;
    Ok(job)
}

pub fn list_improvement_proposals_impl(
    state: &AppState,
    status: Option<String>,
) -> Result<ImprovementProposalsListDto, String> {
    let parsed_status = match status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(
            RoutingProposalStatus::parse(raw)
                .ok_or_else(|| format!("Unknown routing proposal status: {raw}"))?,
        ),
        None => None,
    };

    let proposals = state
        .runtime
        .list_improvement_proposals(parsed_status)
        .map_err(err_str)?
        .into_iter()
        .map(ImprovementProposalDto::from)
        .collect();
    let history_count = state
        .runtime
        .optimization_history_count()
        .map_err(err_str)?;

    Ok(ImprovementProposalsListDto {
        proposals,
        history_count,
        can_undo: history_count > 0,
    })
}

pub fn approve_improvement_proposal_impl(
    state: &AppState,
    app: Option<&AppHandle>,
    proposal_id: String,
) -> Result<ApplyImprovementReportDto, String> {
    let pid = proposal_id.trim();
    if pid.is_empty() {
        return Err("Proposal ID cannot be empty".to_string());
    }

    let report = state
        .runtime
        .apply_improvement_proposal(pid)
        .map_err(err_str)?;
    let updated = state
        .runtime
        .storage()
        .get_routing_proposal(&report.proposal_id)
        .map_err(err_str)?;
    let snapshot_id = report
        .snapshot_dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| report.snapshot_dir.to_string_lossy().to_string());

    let dto = ApplyImprovementReportDto {
        proposal: ImprovementProposalDto::from(updated),
        snapshot_id,
        added_tags: report.added_tags,
        updated_description: report.description_updated,
        total_tools_reindexed: report.registry_tools_count,
        routing_cache_warmed: report.routing_cache_warmed,
    };

    if let Some(app_handle) = app {
        let _ = app_handle.emit(
            TOOLS_INDEX_UPDATED_EVENT,
            &ToolsIndexUpdatedEvent {
                reason: "improvement_approved".to_string(),
                total_tools: dto.total_tools_reindexed,
            },
        );
    }

    Ok(dto)
}

pub fn reject_improvement_proposal_impl(
    state: &AppState,
    proposal_id: String,
) -> Result<ImprovementProposalDto, String> {
    let pid = proposal_id.trim();
    if pid.is_empty() {
        return Err("Proposal ID cannot be empty".to_string());
    }

    let rejected = state
        .runtime
        .reject_improvement_proposal(pid)
        .map_err(err_str)?;
    Ok(ImprovementProposalDto::from(rejected))
}

pub fn revert_last_improvement_impl(
    state: &AppState,
    app: Option<&AppHandle>,
) -> Result<RevertImprovementReportDto, String> {
    let report = state
        .runtime
        .revert_last_improvement()
        .map_err(err_str)?;
    let remaining_history_count = state
        .runtime
        .optimization_history_count()
        .map_err(err_str)?;
    let reverted_snapshot_id = report
        .snapshot_dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| report.snapshot_dir.to_string_lossy().to_string());

    let dto = RevertImprovementReportDto {
        reverted_snapshot_id,
        reverted_proposal_id: report.proposal_id,
        restored_overrides: report.restored_overrides,
        restored_routing_cache: report.restored_routing_cache,
        total_tools_reloaded: report.registry_tools_count,
        remaining_history_count,
    };

    if let Some(app_handle) = app {
        let _ = app_handle.emit(
            TOOLS_INDEX_UPDATED_EVENT,
            &ToolsIndexUpdatedEvent {
                reason: "improvement_reverted".to_string(),
                total_tools: dto.total_tools_reloaded,
            },
        );
    }

    Ok(dto)
}

fn normalize_export_output_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Output path cannot be empty".to_string());
    }
    let pb = PathBuf::from(trimmed);
    if let (Some(parent), Some(file_name)) = (pb.parent(), pb.file_name())
        && !parent.as_os_str().is_empty()
        && parent.exists()
    {
        let norm_parent =
            normalize_absolute_path(parent).unwrap_or_else(|_| parent.to_path_buf());
        return Ok(norm_parent.join(file_name));
    }
    Ok(pb)
}

fn normalize_pack_input_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Optimization pack path cannot be empty".to_string());
    }
    let pb = PathBuf::from(trimmed);
    Ok(normalize_absolute_path(&pb).unwrap_or(pb))
}

fn parse_merge_mode_opt(merge_mode: Option<String>) -> Result<MergeMode, String> {
    match merge_mode
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => Ok(MergeMode::Merge),
        Some(raw) => MergeMode::parse(raw)
            .ok_or_else(|| format!("Unknown optimization pack merge mode: {raw}")),
    }
}

pub fn export_optimization_pack_impl(
    state: &AppState,
    output_path: String,
    name: Option<String>,
    description: Option<String>,
    author: Option<String>,
    include_routing_hints: Option<bool>,
) -> Result<ExportOptimizationPackDto, String> {
    let target_path = normalize_export_output_path(&output_path)?;
    let options = ExportPackOptions {
        name: name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Team Routing Pack")
            .to_string(),
        description: description
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_string(),
        author: author
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Enterprise AI Agent")
            .to_string(),
        include_routing_hints: include_routing_hints.unwrap_or(true),
    };

    let report = state
        .runtime
        .export_optimization_pack(&target_path, options)
        .map_err(err_str)?;

    Ok(ExportOptimizationPackDto {
        output_path: report.output_path.to_string_lossy().to_string(),
        file_size_bytes: report.file_size_bytes,
        pack_name: report.manifest.name,
        pack_description: report.manifest.description,
        author: report.manifest.author,
        created_at: report.manifest.created_at,
        format_version: report.manifest.format_version,
        embedder_fingerprint: report.manifest.embedder_fingerprint,
        tool_override_count: report.manifest.tool_override_count,
        routing_hint_count: report.manifest.routing_hint_count,
        human_summary: report.human_summary,
    })
}

pub fn preview_optimization_pack_impl(
    state: &AppState,
    pack_path: String,
    merge_mode: Option<String>,
) -> Result<PreviewOptimizationPackDto, String> {
    let path = normalize_pack_input_path(&pack_path)?;
    let mode = parse_merge_mode_opt(merge_mode)?;
    let report = state
        .runtime
        .preview_optimization_pack(&path, mode)
        .map_err(err_str)?;

    Ok(PreviewOptimizationPackDto {
        pack_path: report.pack_path.to_string_lossy().to_string(),
        pack_name: report.manifest.name,
        pack_description: report.manifest.description,
        author: report.manifest.author,
        created_at: report.manifest.created_at,
        format_version: report.manifest.format_version,
        sha256_verified: report.sha256_verified,
        pack_embedder_fingerprint: report.manifest.embedder_fingerprint,
        local_embedder_fingerprint: report.local_embedder_fingerprint,
        embedder_compatibility: report.embedder_compatibility,
        compatibility_warning: report.compatibility_warning,
        merge_mode: report.diff.merge_mode,
        added_tools: report.diff.added_tools,
        updated_tools: report.diff.updated_tools,
        removed_tools: report.diff.removed_tools,
        unchanged_tools: report.diff.unchanged_tools,
        total_added_tags: report.diff.total_added_tags,
        total_removed_tags: report.diff.total_removed_tags,
        items: report
            .diff
            .items
            .into_iter()
            .map(PackToolDiffItemDto::from)
            .collect(),
        routing_hints_count: report.routing_hints_count,
        routing_hints_preview: report.routing_hints_preview,
        covered_domains: report.covered_domains,
        human_summary: report.human_summary,
    })
}

pub fn import_optimization_pack_impl(
    state: &AppState,
    app: Option<&AppHandle>,
    pack_path: String,
    merge_mode: Option<String>,
) -> Result<ImportOptimizationPackDto, String> {
    let path = normalize_pack_input_path(&pack_path)?;
    let mode = parse_merge_mode_opt(merge_mode)?;
    let report = state
        .runtime
        .import_optimization_pack(&path, mode)
        .map_err(err_str)?;

    let snapshot_id = report
        .snapshot_dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| report.snapshot_dir.to_string_lossy().to_string());

    let dto = ImportOptimizationPackDto {
        pack_path: report.pack_path.to_string_lossy().to_string(),
        pack_name: report.manifest.name,
        merge_mode: report.merge_mode,
        snapshot_id,
        sha256_verified: report.sha256_verified,
        embedder_compatibility: report.embedder_compatibility,
        compatibility_warning: report.compatibility_warning,
        added_tools: report.diff.added_tools,
        updated_tools: report.diff.updated_tools,
        removed_tools: report.diff.removed_tools,
        total_added_tags: report.diff.total_added_tags,
        total_overrides_after: report.total_overrides_after,
        total_tools_reindexed: report.registry_tools_count,
        routing_hints_applied: report.routing_hints_applied,
        routing_cache_warmed: report.routing_cache_warmed,
        history_count: report.history_count,
        human_summary: report.human_summary,
    };

    if let Some(app_handle) = app {
        let _ = app_handle.emit(
            TOOLS_INDEX_UPDATED_EVENT,
            &ToolsIndexUpdatedEvent {
                reason: "optimization_pack_imported".to_string(),
                total_tools: dto.total_tools_reindexed,
            },
        );
    }

    Ok(dto)
}

// ---- Tauri Command Wrappers ----

#[tauri::command]
pub async fn send_message(
    app: AppHandle,
    state: State<'_, SharedAppState>,
    text: String,
    conversation_id: Option<String>,
    input_path: Option<String>,
    route_id: Option<String>,
) -> Result<SendMessageResponse, String> {
    send_message_impl(
        state.inner().as_ref(),
        Some(&app),
        text,
        conversation_id,
        input_path,
        route_id,
    )
    .await
}

#[tauri::command]
pub async fn get_session_history(
    state: State<'_, SharedAppState>,
    session_id: String,
) -> Result<SessionHistoryDto, String> {
    let state_arc = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || get_session_history_impl(state_arc.as_ref(), session_id))
        .await
        .map_err(|e| format!("get_session_history join error: {e}"))?
}

#[tauri::command]
pub async fn approve_destructive_action(
    app: AppHandle,
    state: State<'_, SharedAppState>,
    job_id: String,
    note: Option<String>,
) -> Result<Job, String> {
    approve_destructive_action_impl(state.inner().as_ref(), Some(&app), job_id, note).await
}

#[tauri::command]
pub async fn rollback_snapshot(
    app: AppHandle,
    state: State<'_, SharedAppState>,
    job_id: String,
    reject_pending: Option<bool>,
    note: Option<String>,
) -> Result<RollbackSnapshotResponse, String> {
    let state_arc = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        rollback_snapshot_impl(
            state_arc.as_ref(),
            Some(&app),
            job_id,
            reject_pending,
            note,
        )
    })
    .await
    .map_err(|e| format!("rollback_snapshot join error: {e}"))?
}

#[tauri::command]
pub async fn list_synced_tools(
    state: State<'_, SharedAppState>,
    domain_filter: Option<String>,
    query: Option<String>,
) -> Result<SyncedToolsInventoryDto, String> {
    let state_arc = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        list_synced_tools_impl(state_arc.as_ref(), domain_filter, query)
    })
    .await
    .map_err(|e| format!("list_synced_tools join error: {e}"))?
}

#[tauri::command]
pub async fn diagnose_tool_routing(
    state: State<'_, SharedAppState>,
    prompt: String,
    top_k: Option<usize>,
    domain: Option<String>,
) -> Result<RoutingDiagnosticDto, String> {
    let state_arc = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        diagnose_tool_routing_impl(state_arc.as_ref(), prompt, top_k, domain)
    })
    .await
    .map_err(|e| format!("diagnose_tool_routing join error: {e}"))?
}

#[tauri::command]
pub async fn inspect_mcp_processes(
    state: State<'_, SharedAppState>,
) -> Result<Vec<McpProcessStatusDto>, String> {
    inspect_mcp_processes_impl(state.inner().as_ref()).await
}

#[tauri::command]
pub async fn sync_mcp_tools(
    app: AppHandle,
    state: State<'_, SharedAppState>,
    servers: Option<Vec<String>>,
    apps_config_path: Option<String>,
    overrides_path: Option<String>,
) -> Result<SyncToolsReport, String> {
    sync_mcp_tools_impl(
        state.inner().as_ref(),
        Some(&app),
        servers,
        apps_config_path,
        overrides_path,
    )
    .await
}

#[tauri::command]
pub async fn get_llm_gateway_status(
    state: State<'_, SharedAppState>,
) -> Result<LlmGatewayStatusDto, String> {
    let state_arc = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || get_llm_gateway_status_impl(state_arc.as_ref()))
        .await
        .map_err(|e| format!("get_llm_gateway_status join error: {e}"))?
}

#[tauri::command]
pub async fn switch_llm_route(
    state: State<'_, SharedAppState>,
    web_transport: State<'_, crate::web_transport::SharedWebTransport>,
    route_id_or_provider: String,
    model: Option<String>,
) -> Result<LlmGatewayStatusDto, String> {
    let state_arc = Arc::clone(state.inner());
    let web_kind_hint = WebProviderKind::parse(&route_id_or_provider)
        .or_else(|| model.as_deref().and_then(WebProviderKind::parse));
    let dto = tokio::task::spawn_blocking(move || {
        switch_llm_route_impl(state_arc.as_ref(), route_id_or_provider, model)
    })
    .await
    .map_err(|e| format!("switch_llm_route join error: {e}"))??;

    // Pre-warm the hidden WebView immediately when switching to a connected Web LLM
    // so the next user prompt avoids cold-start latency.
    let target_web_kind = web_kind_hint
        .or_else(|| WebProviderKind::parse(&dto.active_provider))
        .or_else(|| WebProviderKind::parse(&dto.active_model));
    if let Some(kind) = target_web_kind {
        let wt = Arc::clone(web_transport.inner());
        tauri::async_runtime::spawn(async move {
            wt.prewarm_provider(kind).await;
        });
    }
    Ok(dto)
}

#[tauri::command]
pub async fn probe_local_readiness(
    state: State<'_, SharedAppState>,
) -> Result<LocalReadinessReportDto, String> {
    probe_local_readiness_impl(state.inner().as_ref()).await
}

#[tauri::command]
pub async fn list_task_checkpoints(
    state: State<'_, SharedAppState>,
    task_id: Option<String>,
) -> Result<Vec<TaskCheckpointDto>, String> {
    let state_arc = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || list_task_checkpoints_impl(state_arc.as_ref(), task_id))
        .await
        .map_err(|e| format!("list_task_checkpoints join error: {e}"))?
}

#[tauri::command]
pub async fn resume_task_checkpoint(
    app: AppHandle,
    state: State<'_, SharedAppState>,
    job_id: String,
) -> Result<Job, String> {
    resume_task_checkpoint_impl(state.inner().as_ref(), Some(&app), job_id).await
}

#[tauri::command]
pub async fn list_improvement_proposals(
    state: State<'_, SharedAppState>,
    status: Option<String>,
) -> Result<ImprovementProposalsListDto, String> {
    let state_arc = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || list_improvement_proposals_impl(state_arc.as_ref(), status))
        .await
        .map_err(|e| format!("list_improvement_proposals join error: {e}"))?
}

#[tauri::command]
pub async fn approve_improvement_proposal(
    app: AppHandle,
    state: State<'_, SharedAppState>,
    proposal_id: String,
) -> Result<ApplyImprovementReportDto, String> {
    let state_arc = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        approve_improvement_proposal_impl(state_arc.as_ref(), Some(&app), proposal_id)
    })
    .await
    .map_err(|e| format!("approve_improvement_proposal join error: {e}"))?
}

#[tauri::command]
pub async fn reject_improvement_proposal(
    state: State<'_, SharedAppState>,
    proposal_id: String,
) -> Result<ImprovementProposalDto, String> {
    let state_arc = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        reject_improvement_proposal_impl(state_arc.as_ref(), proposal_id)
    })
    .await
    .map_err(|e| format!("reject_improvement_proposal join error: {e}"))?
}

#[tauri::command]
pub async fn revert_last_improvement(
    app: AppHandle,
    state: State<'_, SharedAppState>,
) -> Result<RevertImprovementReportDto, String> {
    let state_arc = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        revert_last_improvement_impl(state_arc.as_ref(), Some(&app))
    })
    .await
    .map_err(|e| format!("revert_last_improvement join error: {e}"))?
}

#[tauri::command]
pub async fn export_optimization_pack(
    state: State<'_, SharedAppState>,
    output_path: String,
    name: Option<String>,
    description: Option<String>,
    author: Option<String>,
    include_routing_hints: Option<bool>,
) -> Result<ExportOptimizationPackDto, String> {
    let state_arc = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        export_optimization_pack_impl(
            state_arc.as_ref(),
            output_path,
            name,
            description,
            author,
            include_routing_hints,
        )
    })
    .await
    .map_err(|e| format!("export_optimization_pack join error: {e}"))?
}

#[tauri::command]
pub async fn preview_optimization_pack(
    state: State<'_, SharedAppState>,
    pack_path: String,
    merge_mode: Option<String>,
) -> Result<PreviewOptimizationPackDto, String> {
    let state_arc = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        preview_optimization_pack_impl(state_arc.as_ref(), pack_path, merge_mode)
    })
    .await
    .map_err(|e| format!("preview_optimization_pack join error: {e}"))?
}

#[tauri::command]
pub async fn import_optimization_pack(
    app: AppHandle,
    state: State<'_, SharedAppState>,
    pack_path: String,
    merge_mode: Option<String>,
) -> Result<ImportOptimizationPackDto, String> {
    let state_arc = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        import_optimization_pack_impl(state_arc.as_ref(), Some(&app), pack_path, merge_mode)
    })
    .await
    .map_err(|e| format!("import_optimization_pack join error: {e}"))?
}

// ---- Phase 3: Global Clarification Protocol & Multi-Session Design Projects ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClarificationRecordDto {
    pub id: String,
    pub job_id: String,
    pub session_id: Option<String>,
    pub round_no: i64,
    pub status: String,
    pub domain: String,
    pub reason: String,
    pub questions: Vec<ClarificationQuestion>,
    pub answers: Option<serde_json::Value>,
    pub used_defaults: bool,
    pub created_at: String,
    pub answered_at: Option<String>,
}

impl ClarificationRecordDto {
    fn from_record(r: ClarificationRecord) -> Self {
        let questions = r.parse_questions().unwrap_or_default();
        let answers = r.parse_answers().ok().flatten();
        Self {
            id: r.id,
            job_id: r.job_id,
            session_id: r.session_id,
            round_no: r.round_no,
            status: r.status.as_str().to_string(),
            domain: r.domain,
            reason: r.reason,
            questions,
            answers,
            used_defaults: r.used_defaults,
            created_at: r.created_at.to_rfc3339(),
            answered_at: r.answered_at.map(|d| d.to_rfc3339()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesignProjectDto {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub domain: String,
    pub root_dir: String,
    pub phase: DesignProjectPhase,
    pub active_revision_id: Option<String>,
    pub latest_manifest_json: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl DesignProjectDto {
    fn from_record(p: DesignProjectRecord) -> Self {
        Self {
            id: p.id,
            slug: p.slug,
            title: p.name,
            domain: p.domain,
            root_dir: p.root_path,
            phase: p.phase,
            active_revision_id: p.active_revision_id,
            latest_manifest_json: p.latest_manifest_json,
            created_at: p.created_at.to_rfc3339(),
            updated_at: p.updated_at.to_rfc3339(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesignRevisionDto {
    pub id: String,
    pub project_id: String,
    pub rev_no: i64,
    pub parent_rev_id: Option<String>,
    pub slug: String,
    pub summary: String,
    pub dir_path: String,
    pub manifest_json: String,
    pub files_json: String,
    pub created_by_job_id: Option<String>,
    pub created_at: String,
}

impl DesignRevisionDto {
    fn from_record(r: DesignRevisionRecord, project_root: Option<&str>) -> Self {
        let dir_path = project_root
            .map(|root| {
                std::path::Path::new(root)
                    .join("revisions")
                    .join(&r.label)
                    .to_string_lossy()
                    .to_string()
            })
            .unwrap_or_default();
        Self {
            id: r.id,
            project_id: r.project_id,
            rev_no: r.rev_no,
            parent_rev_id: r.parent_rev_id,
            slug: r.label,
            summary: r.instruction,
            dir_path,
            manifest_json: r.manifest_json,
            files_json: r.artifacts_json,
            created_by_job_id: r.job_id,
            created_at: r.created_at.to_rfc3339(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesignRevisionDiffDto {
    pub project_id: String,
    pub rev_a: i64,
    pub rev_b: i64,
    pub manifest_changes: Vec<serde_json::Value>,
    pub added_files: Vec<String>,
    pub removed_files: Vec<String>,
    pub changed_files: Vec<String>,
    pub summary: String,
}

impl DesignRevisionDiffDto {
    fn from_diff(d: DesignRevisionDiff) -> Self {
        let manifest_changes = d
            .changed_fields
            .into_iter()
            .filter_map(|c| serde_json::to_value(c).ok())
            .collect();
        let mut added_files = Vec::new();
        let mut removed_files = Vec::new();
        let mut changed_files = Vec::new();
        for delta in d.artifact_deltas {
            match delta.status.as_str() {
                "added" => added_files.push(delta.rel_path),
                "removed" => removed_files.push(delta.rel_path),
                "modified" | "changed" => changed_files.push(delta.rel_path),
                _ if delta.blake3_changed => changed_files.push(delta.rel_path),
                _ => {}
            }
        }
        Self {
            project_id: d.project_id,
            rev_a: d.from_rev_no,
            rev_b: d.to_rev_no,
            manifest_changes,
            added_files,
            removed_files,
            changed_files,
            summary: d.summary,
        }
    }
}

#[tauri::command]
pub async fn get_pending_clarification(
    state: State<'_, SharedAppState>,
    job_id: String,
) -> Result<Option<ClarificationRecordDto>, String> {
    let state_arc = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let rec = state_arc
            .runtime
            .get_pending_clarification(&job_id)
            .map_err(err_str)?;
        Ok(rec.map(ClarificationRecordDto::from_record))
    })
    .await
    .map_err(|e| format!("get_pending_clarification join error: {e}"))?
}

#[tauri::command]
pub async fn submit_clarification(
    app: AppHandle,
    state: State<'_, SharedAppState>,
    job_id: String,
    answers: serde_json::Value,
    use_defaults: bool,
    free_text: Option<String>,
) -> Result<Job, String> {
    let rt = Arc::clone(&state.runtime);
    let mut job = rt
        .submit_clarification(
            &job_id,
            Some(answers),
            use_defaults,
            free_text.as_deref(),
        )
        .map_err(err_str)?;

    let slot = state.try_reserve_job_slot(&job_id)?;
    let guard = rt.try_acquire_job_guard(&job_id).map_err(err_str)?;
    let emitter = StreamEmitter::from_state(state.inner().as_ref(), Some(&app));
    let cursor = WatchCursor::snapshot_existing(&rt, &job_id, Some("executing"));
    let route_id = state.active_route_id();

    emitter.emit_stream(AgentStreamEvent::StatusChanged {
        job_id: job_id.clone(),
        status: "executing".to_string(),
        error: None,
        timestamp: now_iso(),
    });
    emitter.emit_job_status(&job_id, "executing", None);

    let bg_rt = Arc::clone(&rt);
    let bg_job_id = job_id.clone();
    spawn_watched_background_job(
        emitter,
        job_id,
        route_id,
        cursor,
        slot,
        "submit_clarification",
        async move { bg_rt.run_with_guard(&bg_job_id, guard).await },
    );

    job.status = JobStatus::Executing;
    Ok(job)
}

#[tauri::command]
pub async fn list_design_projects(
    state: State<'_, SharedAppState>,
) -> Result<Vec<DesignProjectDto>, String> {
    let state_arc = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let list = state_arc
            .runtime
            .list_design_projects()
            .map_err(err_str)?;
        Ok(list.into_iter().map(DesignProjectDto::from_record).collect())
    })
    .await
    .map_err(|e| format!("list_design_projects join error: {e}"))?
}

#[tauri::command]
pub async fn get_design_project(
    state: State<'_, SharedAppState>,
    id_or_slug: String,
) -> Result<Option<DesignProjectDto>, String> {
    let state_arc = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let proj = state_arc
            .runtime
            .get_design_project(&id_or_slug)
            .map_err(err_str)?;
        Ok(proj.map(DesignProjectDto::from_record))
    })
    .await
    .map_err(|e| format!("get_design_project join error: {e}"))?
}

#[tauri::command]
pub async fn list_project_revisions(
    state: State<'_, SharedAppState>,
    project_id: String,
) -> Result<Vec<DesignRevisionDto>, String> {
    let state_arc = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let proj = state_arc
            .runtime
            .get_design_project(&project_id)
            .map_err(err_str)?;
        let root_ref = proj.as_ref().map(|p| p.root_path.as_str());
        let revs = state_arc
            .runtime
            .list_project_revisions(&project_id)
            .map_err(err_str)?;
        Ok(revs
            .into_iter()
            .map(|r| DesignRevisionDto::from_record(r, root_ref))
            .collect())
    })
    .await
    .map_err(|e| format!("list_project_revisions join error: {e}"))?
}

#[tauri::command]
pub async fn diff_project_revisions(
    state: State<'_, SharedAppState>,
    project_id: String,
    rev_a: i64,
    rev_b: i64,
) -> Result<DesignRevisionDiffDto, String> {
    let state_arc = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let diff = state_arc
            .runtime
            .diff_project_revisions(&project_id, rev_a, rev_b)
            .map_err(err_str)?;
        Ok(DesignRevisionDiffDto::from_diff(diff))
    })
    .await
    .map_err(|e| format!("diff_project_revisions join error: {e}"))?
}

#[tauri::command]
pub async fn rollback_project_revision(
    state: State<'_, SharedAppState>,
    project_id: String,
    target_rev_no: i64,
) -> Result<DesignRevisionDto, String> {
    let state_arc = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let project = state_arc
            .runtime
            .get_design_project(&project_id)
            .map_err(err_str)?
            .ok_or_else(|| format!("Không tìm thấy dự án thiết kế `{project_id}`."))?;
        let new_rev = state_arc
            .runtime
            .rollback_project_revision(&project.id, target_rev_no, None, None)
            .map_err(err_str)?;
        Ok(DesignRevisionDto::from_record(
            new_rev,
            Some(&project.root_path),
        ))
    })
    .await
    .map_err(|e| format!("rollback_project_revision join error: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_types::JobStatus;
    use tempfile::TempDir;

    #[test]
    fn spawn_watched_retry_job_from_non_tokio_thread_does_not_panic() {
        let tmp = TempDir::new().expect("tempdir");
        let rt = AgentRuntime::open(Some(tmp.path().join("data"))).expect("open AgentRuntime");
        let state = Arc::new(AppState::new(Arc::clone(&rt)));
        let job_id = rt
            .chat_send("Hello retry test", None, None, None)
            .expect("create job");
        let mut job = rt.storage().get_job(&job_id).expect("get job");
        job.status = JobStatus::Failed;
        job.last_error = Some("simulated failure".to_string());
        rt.storage().update_job(&job).expect("mark failed");

        // Synchronous Tauri commands execute outside any Tokio runtime context.
        // Calling spawn_watched_retry_job on a plain OS thread must NOT panic.
        let state_clone = Arc::clone(&state);
        let job_id_clone = job_id.clone();
        let res = std::thread::spawn(move || {
            spawn_watched_retry_job(state_clone.as_ref(), None, job_id_clone)
        })
        .join()
        .expect("retry thread must not panic with 'no reactor running'");

        assert!(res.is_ok(), "expected Ok(()), got {res:?}");

        // Wait briefly for the spawned retry task on Tauri's async runtime to finish.
        for _ in 0..40 {
            if let Ok(updated) = rt.storage().get_job(&job_id)
                && matches!(updated.status, JobStatus::Completed | JobStatus::Failed)
                && updated.last_error.as_deref() != Some("simulated failure")
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn diagnose_tool_routing_includes_hybrid_report_and_is_backward_compatible() {
        use agent_storage::{InstalledApp, InstalledAppStatus, NewRoutingTelemetry};

        let tmp = TempDir::new().expect("tempdir");
        let rt = AgentRuntime::open(Some(tmp.path().join("data"))).expect("open AgentRuntime");
        let state = AppState::new(Arc::clone(&rt));

        let mut app = InstalledApp::new("word", "office.document", "v1-hash");
        app.batch_transport = "stdin".to_string();
        app.status = InstalledAppStatus::Active;
        rt.storage().upsert_installed_app(&app).expect("upsert app");
        rt.storage()
            .insert_routing_telemetry(&NewRoutingTelemetry {
                ts: None,
                domain_scope: "office.document".to_string(),
                app_name: Some("word".to_string()),
                routing_tier: "tier1_deterministic".to_string(),
                execution_mode: "cli_direct".to_string(),
                used_fallback: false,
                latency_ms: 25,
                est_tokens_saved: 800,
                success: true,
                error_summary: None,
            })
            .expect("insert telemetry");

        let dto = diagnose_tool_routing_impl(&state, "convert docx to pdf".to_string(), Some(5), None)
            .expect("diagnose_tool_routing_impl");
        assert!(dto.formatted_table.contains("Hybrid Routing Diagnostics"));
        let hybrid = dto.hybrid_report.as_ref().expect("hybrid_report populated");
        assert_eq!(hybrid.total_cli_calls, 1);
        assert_eq!(hybrid.total_est_tokens_saved, 800);
        assert_eq!(dto.report.hybrid_report.as_ref(), Some(hybrid));

        // Verify JSON serialization carries camelCase `hybridReport`.
        let val = serde_json::to_value(&dto).expect("serialize dto");
        assert!(val["hybridReport"].is_object());
        assert_eq!(val["hybridReport"]["total_cli_calls"], 1);
    }

    #[tokio::test]
    async fn switching_to_gemini_web_and_saving_settings_preserves_gemini_route() {
        use crate::commands::{SaveSettingsInput, save_settings_with_state_impl};
        use agent_types::LlmModelProfile;

        let tmp = TempDir::new().expect("tempdir");
        let rt = AgentRuntime::open(Some(tmp.path().join("data"))).expect("open AgentRuntime");
        let state = AppState::new(Arc::clone(&rt));

        // First switch to ChatGPT Web so web/chatgpt-default is listed first in gateway.routes.
        let _ = switch_llm_route_impl(&state, "web/chatgpt-default".to_string(), None)
            .expect("switch to chatgpt web");

        // Now switch to Gemini Web with a specific variant.
        let status = switch_llm_route_impl(
            &state,
            "web/gemini-default".to_string(),
            Some("web/gemini/4-neon".to_string()),
        )
        .expect("switch to gemini web");

        assert_eq!(status.active_provider, "gemini_web");
        assert_eq!(status.active_model, "web/gemini/4-neon");
        assert_eq!(status.active_route_id.as_deref(), Some("web/gemini-default"));
        let primary_routes: Vec<_> = status.routes.iter().filter(|r| r.is_primary).collect();
        assert_eq!(primary_routes.len(), 1, "expected exactly one primary route");
        assert_eq!(primary_routes[0].id, "web/gemini-default");

        let cfg_after_switch = rt.config_snapshot();
        assert_eq!(cfg_after_switch.llm.provider, "gemini_web");
        assert_eq!(cfg_after_switch.llm.model, "web/gemini/4-neon");
        assert_eq!(
            cfg_after_switch.gateway.primary_route.as_deref(),
            Some("web/gemini-default")
        );

        // Saving unrelated settings (e.g. fallbackRoutes / models catalog containing gpt-oss:120b)
        // must NOT overwrite cfg.llm.model to gpt-oss:120b or switch away from Gemini Web.
        let _ = save_settings_with_state_impl(
            &state,
            None,
            SaveSettingsInput {
                provider: cfg_after_switch.llm.provider.clone(),
                base_url: cfg_after_switch.llm.base_url.clone(),
                model: cfg_after_switch.llm.model.clone(),
                vision_model: None,
                models: Some(vec![LlmModelProfile {
                    id: "primary".to_string(),
                    label: "Primary".to_string(),
                    model: "gpt-oss:120b".to_string(),
                    provider: None,
                    base_url: None,
                    role: "reasoning".to_string(),
                    strengths: String::new(),
                    supports_vision: false,
                }]),
                poll_secs: 60,
                api_key: None,
                roles: None,
                allow_external_read: None,
                allowed_read_dirs: None,
                manifest_url: None,
                workspaces_dir: None,
                auto_update_on_startup: None,
                hitl_level: None,
                fallback_routes: Some(vec![]),
            },
        )
        .await
        .expect("save settings while gemini web active");

        let cfg_after_save = rt.config_snapshot();
        assert_eq!(cfg_after_save.llm.provider, "gemini_web");
        assert_eq!(cfg_after_save.llm.model, "web/gemini/4-neon");
        assert_eq!(
            cfg_after_save.gateway.primary_route.as_deref(),
            Some("web/gemini-default")
        );
    }

    #[test]
    fn get_llm_gateway_status_aggregates_job_tokens_and_cost_via_sql() {
        let tmp = TempDir::new().expect("tempdir");
        let rt = AgentRuntime::open(Some(tmp.path().join("data"))).expect("open AgentRuntime");
        let state = AppState::new(Arc::clone(&rt));

        let j1 = rt.chat_send("Job 1", None, None, None).expect("job 1");
        let mut job1 = rt.storage().get_job(&j1).expect("get job 1");
        job1.token_in = 120;
        job1.token_out = 45;
        job1.cost_usd = 0.0125;
        rt.storage().update_job(&job1).expect("update job 1");

        let j2 = rt.chat_send("Job 2", None, None, None).expect("job 2");
        let mut job2 = rt.storage().get_job(&j2).expect("get job 2");
        job2.token_in = 380;
        job2.token_out = 155;
        job2.cost_usd = 0.0375;
        rt.storage().update_job(&job2).expect("update job 2");

        let status = get_llm_gateway_status_impl(&state).expect("gateway status");
        assert_eq!(status.total_input_tokens, 500);
        assert_eq!(status.total_output_tokens, 200);
        assert!((status.total_cost_usd - 0.05).abs() < 1e-9);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn parse_windows_tasklist_memories_kb_batches_multiple_pids() {
        let csv = concat!(
            "\"word-mcp.exe\",\"1001\",\"Console\",\"1\",\"42,500 K\"\n",
            "\"unrelated.exe\",\"9999\",\"Console\",\"1\",\"10,000 K\"\n",
            "\"grid-mcp.exe\",\"2002\",\"Console\",\"1\",\"12 MB\"\n"
        );
        let targets: HashSet<u32> = [1001, 2002, 3003].into_iter().collect();
        let parsed = parse_windows_tasklist_memories_kb(csv, &targets);
        assert_eq!(parsed.get(&1001), Some(&42_500));
        assert_eq!(parsed.get(&2002), Some(&12_288));
        assert_eq!(parsed.get(&3003), None);
        assert_eq!(parsed.get(&9999), None);
    }

    #[test]
    fn mcp_process_display_name_maps_all_craft_apps_and_never_falls_back_to_generic_label() {
        let expected = [
            ("ani", "AniCraft"),
            ("cad", "CADCraft"),
            ("craft-anything", "Craft Anything"),
            ("deck", "DeckCraft"),
            ("design", "DesignCraft"),
            ("effect", "EffectCraft"),
            ("fig", "FigCraft"),
            ("film", "FilmCraft"),
            ("grid", "GridCraft"),
            ("light", "LightCraft"),
            ("loop", "LoopCraft"),
            ("mail", "MailCraft"),
            ("material", "MaterialCraft"),
            ("note", "NoteCraft"),
            ("pdf", "PdfCraft"),
            ("photo", "PhotoCraft"),
            ("skylark", "Skylark"),
            ("solid", "SolidCraft"),
            ("sound", "SoundCraft"),
            ("stencil", "StencilCraft"),
            ("texture", "TextureCraft"),
            ("vector", "VectorCraft"),
            ("word", "WordCraft"),
            ("zalo", "Zalo Lite"),
        ];
        for (id, label) in expected {
            assert_eq!(resolve_mcp_process_display_name(id, None), label);
        }
        // Unknown server IDs must use their own ID instead of generic "Craft App".
        assert_eq!(
            resolve_mcp_process_display_name("jira-cloud", None),
            "jira-cloud"
        );
        // Explicit configured display_name always takes precedence.
        assert_eq!(
            resolve_mcp_process_display_name("ani", Some("  Custom Ani  ")),
            "Custom Ani"
        );
    }

    #[test]
    fn mcp_process_filter_drops_non_mcp_and_stale_zero_tool_entries() {
        let empty_stdio = McpServerConfig::default();
        assert!(!should_include_mcp_process(&empty_stdio, false, 0, 0));

        let mock_stdio = McpServerConfig {
            command: "C:\\Program Files\\EAA\\mock-craft-mcp.exe".to_string(),
            args: vec!["mcp".to_string()],
            ..Default::default()
        };
        assert!(!should_include_mcp_process(&mock_stdio, false, 0, 5));

        let gui_only = McpServerConfig {
            command: "Skylark.exe".to_string(),
            args: vec![],
            ..Default::default()
        };
        assert!(!should_include_mcp_process(&gui_only, false, 0, 0));

        let missing_binary = McpServerConfig {
            command: "C:\\nonexistent\\path\\anicraft-cli.exe".to_string(),
            args: vec!["mcp".to_string()],
            ..Default::default()
        };
        assert!(!should_include_mcp_process(&missing_binary, false, 0, 0));

        let valid_craft = McpServerConfig {
            command: "anicraft-cli.exe".to_string(),
            args: vec!["mcp".to_string()],
            ..Default::default()
        };
        assert!(should_include_mcp_process(&valid_craft, false, 0, 0));

        let empty_http = McpServerConfig {
            transport: McpTransportKind::StreamableHttp,
            url: Some("   ".to_string()),
            is_business: true,
            ..Default::default()
        };
        assert!(!should_include_mcp_process(&empty_http, false, 0, 0));

        let valid_http = McpServerConfig {
            transport: McpTransportKind::StreamableHttp,
            url: Some("https://mcp.example.com/sse".to_string()),
            is_business: true,
            ..Default::default()
        };
        assert!(should_include_mcp_process(&valid_http, false, 0, 0));
    }

    #[test]
    fn gateway_config_quick_hash_tracks_route_changes() {
        let mut cfg = AppConfig::default();
        let h1 = gateway_config_quick_hash(&cfg);
        assert_eq!(h1, gateway_config_quick_hash(&cfg));
        cfg.llm.model = "different-model".to_string();
        let h2 = gateway_config_quick_hash(&cfg);
        assert_ne!(h1, h2);
    }
}
