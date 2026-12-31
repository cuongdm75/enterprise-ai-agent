use std::path::PathBuf;
use std::sync::Arc;

use agent_flows::FlowFormat;
use agent_knowledge::KnowledgeHit;
use agent_llm::ProviderPingResult;
use agent_runtime::{
    AgentRuntime, AppStatusDto, AppUpdateSummaryDto, ArtifactDto, ArtifactPreviewDto,
    BusinessMcpDto, BusinessMcpToolDto, ConversationSummaryDto, JobDetailDto,
    KB_INDEXING_UPDATED_EVENT, KbIndexingUpdatedEvent, RolePack, SaveBusinessMcpInput,
    SwarmEventSink, VisionStatusDto, ping_llm_with_web_transport, resolve_provider_api_key,
    role_packs,
};
use agent_storage::secrets;
use agent_types::{
    AgentRule, AgentTokenUsage, AppConfig, FlowDefinition, FlowGraph, GatewayRouteConfig,
    HitlLevel, Job, LlmConfig, LlmModelProfile, PermissionTier, RerunSwarmInput, Role,
    SaveSkillInput, SkillDocument, SkillImprovementProposal, StartSwarmInput, SwarmBoardFilter,
    SwarmDetailDto, SwarmMessage, SwarmMessageKind, SwarmRun,
};
use llm_gateway::{ProviderKind, WebProviderKind, is_web_model_alias};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::desktop_v2::{SharedAppState, spawn_watched_job_with_guard, spawn_watched_retry_job};
use crate::state::{AppState, InFlightJobGuard, SETTINGS_UPDATED_EVENT};

pub type AppRuntime = Arc<AgentRuntime>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupStateDto {
    pub completed: bool,
    pub roles: Vec<Role>,
    pub knowledge_dirs: Vec<String>,
    pub provider_mode: String,
    pub base_url: String,
    pub model: String,
    pub models: Vec<LlmModelProfile>,
    pub vision_model: Option<String>,
    pub poll_secs: u64,
    pub has_api_key: bool,
    pub allow_external_read: bool,
    pub allowed_read_dirs: Vec<String>,
    pub manifest_url: Option<String>,
    pub workspaces_dir: String,
    pub auto_update_on_startup: bool,
    pub hitl_level: HitlLevel,
    #[serde(default)]
    pub fallback_routes: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompleteSetupInput {
    pub roles: Vec<Role>,
    pub provider: String,
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    pub knowledge_dir: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveSettingsInput {
    pub provider: String,
    pub base_url: String,
    pub model: String,
    pub models: Option<Vec<LlmModelProfile>>,
    pub vision_model: Option<String>,
    pub poll_secs: u64,
    pub api_key: Option<String>,
    pub roles: Option<Vec<Role>>,
    pub allow_external_read: Option<bool>,
    pub allowed_read_dirs: Option<Vec<String>>,
    pub manifest_url: Option<String>,
    pub workspaces_dir: Option<String>,
    pub auto_update_on_startup: Option<bool>,
    #[serde(default)]
    pub hitl_level: Option<HitlLevel>,
    #[serde(default)]
    pub fallback_routes: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppsUpdateEvent {
    pub phase: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<AppUpdateSummaryDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobCardDto {
    pub job: Job,
    pub task_count: usize,
    pub assigned_task_count: usize,
    pub pending_approval_summary: Option<String>,
    pub artifacts: Vec<ArtifactDto>,
    pub total_tokens: i64,
    pub agent_tokens: Vec<AgentTokenUsage>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct JobUpdatedEvent {
    job_id: String,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

pub(crate) fn emit_job_updated(app: &AppHandle, job_id: &str, status: &str, error: Option<String>) {
    let _ = app.emit(
        "job-updated",
        JobUpdatedEvent {
            job_id: job_id.to_string(),
            status: status.to_string(),
            error,
        },
    );
}

#[allow(dead_code)]
pub(crate) fn emit_subagent_status_event(
    app: &AppHandle,
    state: &AppState,
    job_id: &str,
    swarm_id: Option<String>,
    agent_key: &str,
    status: &str,
    model: Option<String>,
    deps: Vec<String>,
) {
    let event = crate::state::AgentStreamEvent::SubagentStatusChanged {
        job_id: job_id.to_string(),
        swarm_id,
        agent_key: agent_key.to_string(),
        status: status.to_string(),
        model,
        deps,
        timestamp: chrono::Utc::now().to_rfc3339(),
    };
    state.publish(event.clone());
    let _ = app.emit(crate::state::AGENT_STREAM_EVENT, &event);
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SwarmUpdatedEvent {
    swarm_id: String,
    job_id: String,
    status: String,
}

struct TauriSwarmEventSink {
    app: AppHandle,
}

impl SwarmEventSink for TauriSwarmEventSink {
    fn on_update(&self, swarm_id: &str, job_id: &str, status: &str) {
        let _ = self.app.emit(
            "swarm-updated",
            SwarmUpdatedEvent {
                swarm_id: swarm_id.to_string(),
                job_id: job_id.to_string(),
                status: status.to_string(),
            },
        );
        emit_job_updated(&self.app, job_id, status, None);
    }
}

pub(crate) fn secret_key_for_provider(provider: &str) -> Result<&'static str, String> {
    match provider.trim().to_ascii_lowercase().as_str() {
        "ollama" | "ollama_cloud" | "ollama_local" => Ok("ollama_api_key"),
        "openai" | "openai_compatible" | "openai-compatible" | "openrouter" | "vllm"
        | "lmstudio" => Ok("openai_api_key"),
        "anthropic" | "claude" => Ok("anthropic_api_key"),
        "gemini" | "google" | "google_gemini" => Ok("gemini_api_key"),
        "local_bridge" | "local-bridge" | "bridge" => Ok("local_bridge_api_key"),
        other => Err(format!(
            "Unsupported provider for API key storage: '{other}'"
        )),
    }
}

pub(crate) fn err_str(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn config_to_state_dto(rt: &AgentRuntime, cfg: &AppConfig) -> SetupStateDto {
    let provider_lower = cfg.llm.provider.trim().to_ascii_lowercase();
    let provider_mode = if provider_lower == "scripted" {
        "scripted".to_string()
    } else if provider_lower.is_empty() || provider_lower == "ollama" {
        if cfg.llm.base_url.contains("localhost") || cfg.llm.base_url.contains("127.0.0.1") {
            "ollama_local".to_string()
        } else {
            "ollama_cloud".to_string()
        }
    } else {
        cfg.llm.provider.trim().to_string()
    };

    SetupStateDto {
        completed: cfg.setup.completed,
        roles: cfg.setup.roles.clone(),
        knowledge_dirs: cfg.setup.knowledge_dirs.clone(),
        provider_mode,
        base_url: cfg.llm.base_url.clone(),
        model: cfg.llm.model.clone(),
        models: cfg
            .llm
            .effective_profiles(cfg.harness.vision_model.as_deref()),
        vision_model: cfg.harness.vision_model.clone(),
        poll_secs: cfg.mail.poll_secs,
        has_api_key: resolve_provider_api_key(&cfg.llm.provider).is_some(),
        allow_external_read: cfg.policy.allow_external_read,
        allowed_read_dirs: cfg.policy.allowed_read_dirs.clone(),
        manifest_url: cfg.craft.manifest_url.clone(),
        workspaces_dir: rt.effective_workspaces_dir().to_string_lossy().to_string(),
        auto_update_on_startup: cfg.craft.auto_update_on_startup,
        hitl_level: cfg.policy.hitl_level,
        fallback_routes: cfg.gateway.fallback_routes.clone(),
    }
}

fn apply_provider_mode(cfg: &mut AppConfig, mode: &str, base_url: String, model: String) {
    let trimmed_mode = mode.trim();
    let lower = trimmed_mode.to_ascii_lowercase();
    cfg.llm.provider = match lower.as_str() {
        "scripted" => "scripted".to_string(),
        "ollama" | "ollama_cloud" | "ollama_local" | "" => "ollama".to_string(),
        "openai" | "openai_compatible" | "openai-compatible" | "openrouter" | "vllm"
        | "lmstudio" => lower,
        "anthropic" | "claude" => "anthropic".to_string(),
        "gemini" | "google" | "google_gemini" => "gemini".to_string(),
        "local_bridge" | "local-bridge" | "bridge" => "local_bridge".to_string(),
        "gateway" => "gateway".to_string(),
        other => other.to_string(),
    };
    if !base_url.trim().is_empty() {
        cfg.llm.base_url = base_url.trim().to_string();
    }
    if !model.trim().is_empty() {
        cfg.llm.model = model.trim().to_string();
    }
}

fn sync_gateway_routes_from_llm(
    cfg: &mut AppConfig,
    preferred_route_id: Option<&str>,
) -> Option<String> {
    if cfg.llm.provider.eq_ignore_ascii_case("scripted") {
        cfg.gateway.enabled = false;
        cfg.gateway.primary_route = None;
        return None;
    }

    if let Some(wk) = WebProviderKind::parse(&cfg.llm.provider)
        .or_else(|| WebProviderKind::parse(&cfg.llm.model))
    {
        let alias = wk.model_alias().to_string();
        let web_provider = wk.as_str().to_string();
        let effective_model = if WebProviderKind::from_model_alias(&cfg.llm.model) == Some(wk) {
            cfg.llm.model.trim().to_string()
        } else {
            alias.clone()
        };
        cfg.llm.provider = web_provider.clone();
        cfg.llm.model = effective_model.clone();
        if cfg.gateway.enabled || !cfg.gateway.routes.is_empty() {
            cfg.gateway.enabled = true;
            if let Some(existing) = cfg.gateway.routes.iter_mut().find(|r| {
                r.id.eq_ignore_ascii_case(&alias)
                    || WebProviderKind::parse(&r.provider) == Some(wk)
                    || WebProviderKind::from_model_alias(&r.model) == Some(wk)
            }) {
                existing.id = alias.clone();
                existing.provider = web_provider;
                existing.model = effective_model;
                existing.enabled = true;
            } else {
                cfg.gateway.routes.push(GatewayRouteConfig {
                    id: alias.clone(),
                    provider: web_provider,
                    base_url: None,
                    model: effective_model,
                    timeout_secs: Some(cfg.llm.timeout_secs.max(120)),
                    enabled: true,
                    ..Default::default()
                });
            }
            cfg.gateway.primary_route = Some(alias.clone());
        }
        return Some(alias);
    }

    if cfg.gateway.enabled {
        let is_non_web_route = |r: &GatewayRouteConfig| {
            ProviderKind::parse(&r.provider) != Some(ProviderKind::WebAccount)
                && !is_web_model_alias(&r.id)
                && !is_web_model_alias(&r.model)
        };
        let target_idx = preferred_route_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|rid| {
                cfg.gateway
                    .routes
                    .iter()
                    .position(|r| r.id.eq_ignore_ascii_case(rid) && is_non_web_route(r))
            })
            .or_else(|| {
                cfg.gateway.primary_route.as_deref().and_then(|pid| {
                    cfg.gateway
                        .routes
                        .iter()
                        .position(|r| r.id.eq_ignore_ascii_case(pid) && is_non_web_route(r))
                })
            })
            .or_else(|| {
                cfg.gateway
                    .routes
                    .iter()
                    .position(|r| r.enabled && is_non_web_route(r))
            })
            .or_else(|| cfg.gateway.routes.iter().position(is_non_web_route));

        if let Some(idx) = target_idx {
            let route = &mut cfg.gateway.routes[idx];
            route.provider = cfg.llm.provider.clone();
            route.model = cfg.llm.model.clone();
            route.base_url = Some(cfg.llm.base_url.clone());
            route.enabled = true;
            let route_id = route.id.clone();
            cfg.gateway.primary_route = Some(route_id.clone());
            return Some(route_id);
        }
    }

    cfg.gateway.primary_route.clone()
}

pub(crate) fn spawn_job_run_with_guard_and_slot(
    app: AppHandle,
    rt: Arc<AgentRuntime>,
    job_id: String,
    guard: agent_runtime::JobRunGuard,
    slot: Option<InFlightJobGuard>,
) {
    tauri::async_runtime::spawn(async move {
        let _slot = slot;
        let (status, error) = match rt.run_with_guard(&job_id, guard).await {
            Ok(j) => (j.status.as_str().to_string(), None),
            Err(e) => {
                tracing::error!(job_id = %job_id, error = %e, "background job run failed");
                ("failed".to_string(), Some(e.to_string()))
            }
        };
        emit_job_updated(&app, &job_id, &status, error);
    });
}

pub fn spawn_job_run_with_guard(
    app: AppHandle,
    rt: Arc<AgentRuntime>,
    job_id: String,
    guard: agent_runtime::JobRunGuard,
) {
    let slot = if let Some(state) = app.try_state::<SharedAppState>() {
        match state.try_reserve_job_slot(&job_id) {
            Ok(s) => Some(s),
            Err(e) => {
                tracing::warn!(job_id = %job_id, error = %e, "skipping duplicate spawn_job_run_with_guard");
                return;
            }
        }
    } else {
        None
    };
    spawn_job_run_with_guard_and_slot(app, rt, job_id, guard, slot);
}

pub fn spawn_job_run(app: AppHandle, rt: Arc<AgentRuntime>, job_id: String) {
    let guard = match rt.try_acquire_job_guard(&job_id) {
        Ok(g) => g,
        Err(e) => {
            tracing::warn!(job_id = %job_id, error = %e, "skipping duplicate spawn_job_run");
            return;
        }
    };
    spawn_job_run_with_guard(app, rt, job_id, guard);
}

#[tauri::command]
pub fn get_setup_state(rt: State<'_, AppRuntime>) -> Result<SetupStateDto, String> {
    let cfg = rt.config_snapshot();
    Ok(config_to_state_dto(rt.inner(), &cfg))
}

#[tauri::command]
pub fn list_roles() -> Vec<RolePack> {
    role_packs()
}

#[tauri::command]
pub async fn complete_setup(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    state: State<'_, SharedAppState>,
    input: CompleteSetupInput,
) -> Result<Vec<AppStatusDto>, String> {
    if let Some(key) = input
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        secrets::set_secret(secret_key_for_provider(&input.provider)?, key).map_err(err_str)?;
    }

    let mut knowledge_dirs = Vec::new();
    if let Some(dir) = input
        .knowledge_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        rt.knowledge_index_with_worker(PathBuf::from(dir).as_path(), None, "SOP")
            .await
            .map_err(err_str)?;
        knowledge_dirs.push(dir.to_string());
    }

    let roles_to_seed = input.roles.clone();
    let preferred_route = state.active_route_id();
    let mut synced_route_id: Option<String> = None;
    let updated = rt
        .update_config(|cfg| {
            cfg.setup.completed = true;
            cfg.setup.roles = input.roles;
            if !knowledge_dirs.is_empty() {
                cfg.setup.knowledge_dirs = knowledge_dirs;
            }
            apply_provider_mode(cfg, &input.provider, input.base_url, input.model);
            synced_route_id = sync_gateway_routes_from_llm(cfg, preferred_route.as_deref());
        })
        .map_err(err_str)?;
    state.set_active_route_id(synced_route_id);
    let _ = app.emit(
        SETTINGS_UPDATED_EVENT,
        &config_to_state_dto(rt.inner(), &updated),
    );

    if !roles_to_seed.is_empty() {
        rt.seed_role_knowledge(&roles_to_seed).map_err(err_str)?;
    }

    rt.list_apps().await.map_err(err_str)
}

#[tauri::command]
pub async fn llm_ping(rt: State<'_, AppRuntime>) -> Result<ProviderPingResult, String> {
    let cfg = rt.config_snapshot();
    ping_llm_with_web_transport(&cfg, rt.web_transport())
        .await
        .map_err(err_str)
}

#[tauri::command]
pub async fn check_vision_status(rt: State<'_, AppRuntime>) -> Result<VisionStatusDto, String> {
    Ok(rt.check_vision_status().await)
}

#[tauri::command]
pub async fn list_apps(rt: State<'_, AppRuntime>) -> Result<Vec<AppStatusDto>, String> {
    rt.list_apps().await.map_err(err_str)
}

#[tauri::command]
pub async fn install_app(
    rt: State<'_, AppRuntime>,
    app: String,
    manifest_path: Option<String>,
) -> Result<AppStatusDto, String> {
    rt.install_app(&app, manifest_path.as_deref())
        .await
        .map_err(err_str)
}

#[tauri::command]
pub async fn uninstall_app(rt: State<'_, AppRuntime>, app: String) -> Result<(), String> {
    let runtime = Arc::clone(rt.inner());
    tokio::task::spawn_blocking(move || runtime.uninstall_app(&app).map_err(err_str))
        .await
        .map_err(|e| format!("uninstall_app join error: {e}"))?
}

#[tauri::command]
pub async fn check_app_updates(
    rt: State<'_, AppRuntime>,
) -> Result<AppUpdateSummaryDto, String> {
    rt.check_app_updates().await.map_err(err_str)
}

#[tauri::command]
pub async fn update_app(
    rt: State<'_, AppRuntime>,
    app: String,
) -> Result<AppStatusDto, String> {
    rt.update_app(&app).await.map_err(err_str)
}

#[tauri::command]
pub async fn update_all_apps(
    rt: State<'_, AppRuntime>,
) -> Result<AppUpdateSummaryDto, String> {
    rt.auto_update_installed_apps().await.map_err(err_str)
}

const LIST_JOBS_ARTIFACT_SCAN_LIMIT: usize = 30;

fn should_scan_job_artifacts(idx: usize, status: agent_types::JobStatus) -> bool {
    idx < LIST_JOBS_ARTIFACT_SCAN_LIMIT
        || !matches!(
            status,
            agent_types::JobStatus::Completed
                | agent_types::JobStatus::Failed
                | agent_types::JobStatus::Cancelled
                | agent_types::JobStatus::RolledBack
        )
}

#[tauri::command]
pub async fn list_jobs(rt: State<'_, AppRuntime>) -> Result<Vec<JobCardDto>, String> {
    let runtime = Arc::clone(rt.inner());
    tokio::task::spawn_blocking(move || {
        let summaries = runtime.storage().list_job_summaries().map_err(err_str)?;
        let mut out = Vec::with_capacity(summaries.len());
        for (idx, mut summary) in summaries.into_iter().enumerate() {
            let task_count = summary.task_count;
            let assigned_task_count = summary.assigned_task_count;
            let pending_approval_summary = summary.pending_approval_summary.take();
            let job = summary.into_job_shell();
            let artifacts = if should_scan_job_artifacts(idx, job.status) {
                runtime.list_job_artifacts(&job.id).unwrap_or_default()
            } else {
                Vec::new()
            };
            let total_tokens = job.token_in + job.token_out;
            let agent_tokens = runtime.job_agent_tokens(&job.id, &job);
            out.push(JobCardDto {
                task_count,
                assigned_task_count,
                pending_approval_summary,
                artifacts,
                total_tokens,
                agent_tokens,
                job,
            });
        }
        Ok(out)
    })
    .await
    .map_err(|e| format!("list_jobs join error: {e}"))?
}

#[tauri::command]
pub async fn get_job_detail(
    rt: State<'_, AppRuntime>,
    job_id: String,
) -> Result<JobDetailDto, String> {
    let runtime = Arc::clone(rt.inner());
    tokio::task::spawn_blocking(move || runtime.job_detail(&job_id).map_err(err_str))
        .await
        .map_err(|e| format!("get_job_detail join error: {e}"))?
}

#[tauri::command]
pub fn start_flow1(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    state: State<'_, SharedAppState>,
    input_path: String,
) -> Result<String, String> {
    let job_id = rt
        .start_flow1(PathBuf::from(&input_path).as_path())
        .map_err(err_str)?;
    let slot = state.try_reserve_job_slot(&job_id)?;
    let guard = rt.try_acquire_job_guard(&job_id).map_err(err_str)?;
    spawn_job_run_with_guard_and_slot(app, Arc::clone(rt.inner()), job_id.clone(), guard, Some(slot));
    Ok(job_id)
}

#[tauri::command]
pub async fn check_mail(app: AppHandle, rt: State<'_, AppRuntime>) -> Result<Vec<String>, String> {
    let created = rt.check_inbox().await.map_err(err_str)?;
    for job_id in &created {
        spawn_job_run(app.clone(), Arc::clone(rt.inner()), job_id.clone());
    }
    Ok(created)
}

#[tauri::command]
pub fn chat_send(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    state: State<'_, SharedAppState>,
    text: String,
    conversation_id: Option<String>,
    input_path: Option<String>,
) -> Result<String, String> {
    let inp = input_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let conv_trimmed = conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let pre_slot = match conv_trimmed {
        Some(conv_id) => Some(state.try_reserve_job_slot(conv_id)?),
        None => None,
    };
    let (job_id, guard) = rt
        .chat_send_for_run(&text, conv_trimmed, inp.as_deref(), None)
        .map_err(err_str)?;
    let slot = match pre_slot {
        Some(s) if Some(job_id.as_str()) == conv_trimmed => s,
        other => {
            drop(other);
            state.try_reserve_job_slot(&job_id)?
        }
    };
    spawn_job_run_with_guard_and_slot(app, Arc::clone(rt.inner()), job_id.clone(), guard, Some(slot));
    Ok(job_id)
}

#[tauri::command]
pub async fn list_conversations(
    rt: State<'_, AppRuntime>,
) -> Result<Vec<ConversationSummaryDto>, String> {
    let runtime = Arc::clone(rt.inner());
    tokio::task::spawn_blocking(move || runtime.list_conversations().map_err(err_str))
        .await
        .map_err(|e| format!("list_conversations join error: {e}"))?
}

#[tauri::command]
pub fn rename_conversation(
    rt: State<'_, AppRuntime>,
    job_id: String,
    title: String,
) -> Result<(), String> {
    rt.rename_conversation(&job_id, &title).map_err(err_str)
}

pub fn delete_conversation_impl(rt: &AgentRuntime, job_id: &str) -> Result<(), String> {
    rt.delete_conversation(job_id).map_err(err_str)?;
    Ok(())
}

#[tauri::command]
pub async fn delete_conversation(
    rt: State<'_, AppRuntime>,
    job_id: String,
) -> Result<(), String> {
    let runtime = Arc::clone(rt.inner());
    tokio::task::spawn_blocking(move || delete_conversation_impl(runtime.as_ref(), &job_id))
        .await
        .map_err(|e| format!("delete_conversation join error: {e}"))?
}

#[tauri::command]
pub async fn approve_job(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    state: State<'_, SharedAppState>,
    job_id: String,
    note: Option<String>,
) -> Result<Job, String> {
    let _slot = state.try_reserve_job_slot(&job_id)?;
    let guard = rt.try_acquire_job_guard(&job_id).map_err(err_str)?;
    emit_job_updated(&app, &job_id, "executing", None);
    match rt.approve_with_guard(&job_id, note, None, guard).await {
        Ok(job) => {
            emit_job_updated(&app, &job.id, job.status.as_str(), None);
            Ok(job)
        }
        Err(e) => {
            let msg = e.to_string();
            emit_job_updated(&app, &job_id, "failed", Some(msg.clone()));
            Err(msg)
        }
    }
}

#[tauri::command]
pub fn reject_job(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    job_id: String,
    note: Option<String>,
) -> Result<Job, String> {
    let job = rt.reject(&job_id, note).map_err(err_str)?;
    emit_job_updated(&app, &job.id, job.status.as_str(), None);
    Ok(job)
}

#[tauri::command]
pub async fn rollback_job(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    job_id: String,
) -> Result<Vec<String>, String> {
    let runtime = Arc::clone(rt.inner());
    let job_id_clone = job_id.clone();
    let restored = tokio::task::spawn_blocking(move || runtime.rollback(&job_id_clone).map_err(err_str))
        .await
        .map_err(|e| format!("rollback_job join error: {e}"))??;
    emit_job_updated(&app, &job_id, "rolled_back", None);
    Ok(restored)
}

#[tauri::command]
pub fn assign_task(
    rt: State<'_, AppRuntime>,
    task_id: String,
    assignee: String,
) -> Result<(), String> {
    rt.assign_task(&task_id, &assignee).map_err(err_str)
}

#[tauri::command]
pub async fn knowledge_index(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    dir: String,
) -> Result<usize, String> {
    let count = rt
        .knowledge_index_with_worker(PathBuf::from(&dir).as_path(), None, "SOP")
        .await
        .map_err(err_str)?;
    rt.update_config(|cfg| {
        if !cfg.setup.knowledge_dirs.contains(&dir) {
            cfg.setup.knowledge_dirs.push(dir);
        }
    })
    .map_err(err_str)?;
    let _ = app.emit(
        KB_INDEXING_UPDATED_EVENT,
        KbIndexingUpdatedEvent {
            workspace_id: None,
            reason: "directory_indexed".to_string(),
        },
    );
    Ok(count)
}

#[tauri::command]
pub async fn knowledge_search(
    rt: State<'_, AppRuntime>,
    query: String,
) -> Result<Vec<KnowledgeHit>, String> {
    let runtime = Arc::clone(rt.inner());
    tokio::task::spawn_blocking(move || runtime.knowledge_search(&query, 5).map_err(err_str))
        .await
        .map_err(|e| format!("knowledge_search join error: {e}"))?
}

#[tauri::command]
pub async fn knowledge_index_tagged(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    dir: String,
    tag: String,
) -> Result<usize, String> {
    let count = rt
        .knowledge_index_with_worker(PathBuf::from(&dir).as_path(), None, &tag)
        .await
        .map_err(err_str)?;
    rt.update_config(|cfg| {
        if !cfg.setup.knowledge_dirs.contains(&dir) {
            cfg.setup.knowledge_dirs.push(dir);
        }
    })
    .map_err(err_str)?;
    let _ = app.emit(
        KB_INDEXING_UPDATED_EVENT,
        KbIndexingUpdatedEvent {
            workspace_id: None,
            reason: "directory_indexed".to_string(),
        },
    );
    Ok(count)
}

#[tauri::command]
pub async fn knowledge_search_tagged(
    rt: State<'_, AppRuntime>,
    query: String,
    tag: Option<String>,
) -> Result<Vec<KnowledgeHit>, String> {
    let runtime = Arc::clone(rt.inner());
    tokio::task::spawn_blocking(move || {
        runtime
            .knowledge_search_tagged(&query, tag.as_deref(), 5)
            .map_err(err_str)
    })
    .await
    .map_err(|e| format!("knowledge_search_tagged join error: {e}"))?
}

// ---- Job Live Controls (M3) ----

#[tauri::command]
pub fn pause_job(app: AppHandle, rt: State<'_, AppRuntime>, job_id: String) -> Result<Job, String> {
    let job = rt.pause(&job_id).map_err(err_str)?;
    emit_job_updated(&app, &job.id, job.status.as_str(), None);
    Ok(job)
}

#[tauri::command]
pub fn resume_job(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    state: State<'_, SharedAppState>,
    job_id: String,
) -> Result<(), String> {
    let slot = state.try_reserve_job_slot(&job_id)?;
    let guard = rt.try_acquire_job_guard(&job_id).map_err(err_str)?;
    let rt_arc = Arc::clone(rt.inner());
    emit_job_updated(&app, &job_id, "executing", None);
    tauri::async_runtime::spawn(async move {
        let _slot = slot;
        let (status, error) = match rt_arc.resume_with_guard(&job_id, guard).await {
            Ok(j) => (j.status.as_str().to_string(), None),
            Err(e) => {
                tracing::error!(job_id = %job_id, error = %e, "resume job failed");
                ("failed".to_string(), Some(e.to_string()))
            }
        };
        emit_job_updated(&app, &job_id, &status, error);
    });
    Ok(())
}

#[tauri::command]
pub fn cancel_job(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    job_id: String,
) -> Result<Job, String> {
    let job = rt.cancel(&job_id).map_err(err_str)?;
    emit_job_updated(&app, &job.id, job.status.as_str(), None);
    Ok(job)
}

#[tauri::command]
pub fn retry_job(
    app: AppHandle,
    state: State<'_, SharedAppState>,
    job_id: String,
) -> Result<(), String> {
    spawn_watched_retry_job(state.inner().as_ref(), Some(&app), job_id)
}

// ---- Visual Flow Designer (M3) ----

#[tauri::command]
pub fn list_flows(rt: State<'_, AppRuntime>) -> Result<Vec<FlowGraph>, String> {
    rt.list_flows().map_err(err_str)
}

#[tauri::command]
pub fn get_flow(rt: State<'_, AppRuntime>, id: String) -> Result<Option<FlowGraph>, String> {
    rt.get_flow_graph(&id).map_err(err_str)
}

#[tauri::command]
pub fn save_flow(rt: State<'_, AppRuntime>, graph: FlowGraph) -> Result<FlowDefinition, String> {
    rt.save_flow_graph(&graph).map_err(err_str)
}

#[tauri::command]
pub fn delete_flow(rt: State<'_, AppRuntime>, id: String) -> Result<(), String> {
    rt.delete_flow(&id).map_err(err_str)
}

#[tauri::command]
pub fn export_flow(
    rt: State<'_, AppRuntime>,
    id: String,
    format: String,
) -> Result<String, String> {
    let fmt = if format.eq_ignore_ascii_case("yaml") {
        FlowFormat::Yaml
    } else {
        FlowFormat::Json
    };
    rt.export_flow(&id, fmt).map_err(err_str)
}

#[tauri::command]
pub fn import_flow(
    rt: State<'_, AppRuntime>,
    raw: String,
    format: Option<String>,
) -> Result<FlowGraph, String> {
    let fmt = format.as_deref().map(|f| {
        if f.eq_ignore_ascii_case("yaml") {
            FlowFormat::Yaml
        } else {
            FlowFormat::Json
        }
    });
    rt.import_flow(&raw, fmt).map_err(err_str)
}

#[tauri::command]
pub async fn write_flow_export_file(file_path: String, content: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        let trimmed = file_path.trim();
        if trimmed.is_empty() {
            return Err("Đường dẫn tệp xuất không hợp lệ.".to_string());
        }
        let path = PathBuf::from(trimmed);
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if !matches!(ext.as_str(), "json" | "yaml" | "yml") {
            return Err("Chỉ hỗ trợ xuất Flow ra định dạng .json, .yaml hoặc .yml.".to_string());
        }
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(err_str)?;
        }
        std::fs::write(&path, content.as_bytes()).map_err(err_str)
    })
    .await
    .map_err(|e| format!("write_flow_export_file join error: {e}"))?
}

#[tauri::command]
pub fn start_flow(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    state: State<'_, SharedAppState>,
    flow_id: String,
    input_path: Option<String>,
    prompt: Option<String>,
) -> Result<String, String> {
    let inp = input_path.map(PathBuf::from);
    let job_id = rt
        .start_custom_flow(&flow_id, inp.as_deref(), prompt.as_deref(), None)
        .map_err(err_str)?;
    let slot = state.try_reserve_job_slot(&job_id)?;
    let guard = rt.try_acquire_job_guard(&job_id).map_err(err_str)?;
    spawn_job_run_with_guard_and_slot(app, Arc::clone(rt.inner()), job_id.clone(), guard, Some(slot));
    Ok(job_id)
}

#[tauri::command]
pub fn convert_job_to_flow(
    rt: State<'_, AppRuntime>,
    job_id: String,
    name: Option<String>,
) -> Result<FlowGraph, String> {
    rt.convert_job_to_flow(&job_id, name.as_deref())
        .map_err(err_str)
}

// ---- External Business MCPs (M3) ----

#[tauri::command]
pub fn list_business_mcps(rt: State<'_, AppRuntime>) -> Vec<BusinessMcpDto> {
    rt.list_business_mcps()
}

#[tauri::command]
pub fn save_business_mcp(
    rt: State<'_, AppRuntime>,
    input: SaveBusinessMcpInput,
) -> Result<BusinessMcpDto, String> {
    rt.save_business_mcp(input).map_err(err_str)
}

#[tauri::command]
pub fn delete_business_mcp(rt: State<'_, AppRuntime>, id: String) -> Result<(), String> {
    rt.delete_business_mcp(&id).map_err(err_str)
}

#[tauri::command]
pub async fn test_business_mcp(
    rt: State<'_, AppRuntime>,
    id: String,
) -> Result<Vec<BusinessMcpToolDto>, String> {
    rt.test_business_mcp(&id).await.map_err(err_str)
}

#[tauri::command]
pub fn set_tool_policy(
    rt: State<'_, AppRuntime>,
    tool_name: String,
    tier: PermissionTier,
) -> Result<(), String> {
    rt.set_tool_policy(&tool_name, tier).map_err(err_str)
}

pub fn get_settings_impl(rt: &AgentRuntime) -> Result<SetupStateDto, String> {
    let cfg = rt.config_snapshot();
    Ok(config_to_state_dto(rt, &cfg))
}

#[tauri::command]
pub fn get_settings(rt: State<'_, AppRuntime>) -> Result<SetupStateDto, String> {
    get_settings_impl(rt.inner())
}

async fn save_settings_inner(
    rt: &AgentRuntime,
    preferred_route_id: Option<&str>,
    input: SaveSettingsInput,
) -> Result<(SetupStateDto, Option<String>), String> {
    if let Some(key) = input
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        secrets::set_secret(secret_key_for_provider(&input.provider)?, key).map_err(err_str)?;
    }

    let roles_to_apply = input.roles.clone();
    let mut synced_route_id: Option<String> = None;
    let updated = rt
        .update_config(|cfg| {
            apply_provider_mode(cfg, &input.provider, input.base_url, input.model);
            cfg.mail.poll_secs = input.poll_secs;
            if let Some(roles) = input.roles {
                cfg.setup.roles = roles;
            }
            if let Some(allow_ext) = input.allow_external_read {
                cfg.policy.allow_external_read = allow_ext;
            }
            if let Some(dirs) = input.allowed_read_dirs {
                cfg.policy.allowed_read_dirs = dirs
                    .into_iter()
                    .map(|d| d.trim().to_string())
                    .filter(|d| !d.is_empty())
                    .collect();
            }
            if let Some(url) = input.manifest_url {
                let trimmed = url.trim().to_string();
                cfg.craft.manifest_url = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed)
                };
            }
            if let Some(ws) = input.workspaces_dir {
                let trimmed = ws.trim().to_string();
                cfg.setup.workspaces_dir = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed)
                };
            }
            if let Some(auto_update) = input.auto_update_on_startup {
                cfg.craft.auto_update_on_startup = auto_update;
            }
            if let Some(level) = input.hitl_level {
                cfg.policy.hitl_level = level;
            }
            if let Some(fallbacks) = input.fallback_routes {
                let mut deduped = Vec::new();
                for f in fallbacks {
                    let trimmed = f.trim().to_string();
                    if !trimmed.is_empty()
                        && !deduped
                            .iter()
                            .any(|existing: &String| existing.eq_ignore_ascii_case(&trimmed))
                    {
                        deduped.push(trimmed);
                    }
                }
                cfg.gateway.fallback_routes = deduped;
            }
            let explicit_vision = input
                .vision_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if let Some(raw_models) = input.models {
                let normalized = LlmConfig::normalize_profiles(raw_models);
                let is_active_web =
                    ProviderKind::parse(&cfg.llm.provider) == Some(ProviderKind::WebAccount)
                        || is_web_model_alias(&cfg.llm.model);
                if !is_active_web
                    && let Some(first) = normalized.first()
                {
                    cfg.llm.model = first.model.clone();
                }
                let synced_vision = normalized
                    .iter()
                    .find(|m| m.supports_vision || m.role.eq_ignore_ascii_case("vision"))
                    .map(|m| m.model.clone());
                cfg.llm.models = normalized;
                cfg.harness.vision_model = explicit_vision.or(synced_vision);
            } else if let Some(vm) = input.vision_model {
                let trimmed = vm.trim().to_string();
                cfg.harness.vision_model = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed)
                };
            }

            synced_route_id = sync_gateway_routes_from_llm(cfg, preferred_route_id);
        })
        .map_err(err_str)?;

    if let Some(ref roles) = roles_to_apply
        && !roles.is_empty()
    {
        rt.install_role_apps(roles).await.map_err(err_str)?;
        rt.seed_role_knowledge(roles).map_err(err_str)?;
    }

    Ok((config_to_state_dto(rt, &updated), synced_route_id))
}

pub async fn save_settings_impl(
    rt: &AgentRuntime,
    input: SaveSettingsInput,
) -> Result<SetupStateDto, String> {
    let (dto, _) = save_settings_inner(rt, None, input).await?;
    Ok(dto)
}

pub async fn save_settings_with_state_impl(
    state: &AppState,
    app: Option<&AppHandle>,
    input: SaveSettingsInput,
) -> Result<SetupStateDto, String> {
    let preferred_route = state.active_route_id();
    let (dto, synced_route_id) =
        save_settings_inner(&state.runtime, preferred_route.as_deref(), input).await?;
    state.set_active_route_id(synced_route_id);
    if let Some(app_handle) = app {
        let _ = app_handle.emit(SETTINGS_UPDATED_EVENT, &dto);
    }
    Ok(dto)
}

#[tauri::command]
pub async fn save_settings(
    app: AppHandle,
    state: State<'_, SharedAppState>,
    input: SaveSettingsInput,
) -> Result<SetupStateDto, String> {
    save_settings_with_state_impl(state.inner().as_ref(), Some(&app), input).await
}

#[tauri::command]
pub fn open_file_in_craft(
    rt: State<'_, AppRuntime>,
    file_path: String,
) -> Result<String, String> {
    rt.open_file_in_craft(PathBuf::from(&file_path).as_path())
        .map_err(err_str)
}

#[tauri::command]
pub fn launch_craft_app(rt: State<'_, AppRuntime>, app: String) -> Result<String, String> {
    rt.launch_craft_app(&app).map_err(err_str)
}

#[tauri::command]
pub fn list_agent_rules(rt: State<'_, AppRuntime>) -> Result<Vec<AgentRule>, String> {
    rt.list_agent_rules().map_err(err_str)
}

#[tauri::command]
pub fn save_agent_rules(
    rt: State<'_, AppRuntime>,
    rules: Vec<AgentRule>,
) -> Result<(), String> {
    rt.save_agent_rules(&rules).map_err(err_str)
}

#[tauri::command]
pub fn reset_agent_rules(rt: State<'_, AppRuntime>) -> Result<Vec<AgentRule>, String> {
    rt.reset_agent_rules().map_err(err_str)
}

// ---- Claude-Compatible Skills & Improvement Proposals ----

#[tauri::command]
pub fn list_skills(rt: State<'_, AppRuntime>) -> Result<Vec<SkillDocument>, String> {
    rt.list_skills().map_err(err_str)
}

#[tauri::command]
pub fn get_skill(rt: State<'_, AppRuntime>, id: String) -> Result<SkillDocument, String> {
    rt.get_skill(&id).map_err(err_str)
}

#[tauri::command]
pub fn save_skill(
    rt: State<'_, AppRuntime>,
    input: SaveSkillInput,
) -> Result<SkillDocument, String> {
    rt.save_skill(input).map_err(err_str)
}

#[tauri::command]
pub fn delete_skill(rt: State<'_, AppRuntime>, id: String) -> Result<(), String> {
    rt.delete_skill(&id).map_err(err_str)
}

#[tauri::command]
pub fn import_skill_file(
    rt: State<'_, AppRuntime>,
    file_path: String,
) -> Result<SkillDocument, String> {
    rt.import_skill_file(PathBuf::from(&file_path).as_path())
        .map_err(err_str)
}

#[tauri::command]
pub fn reset_default_skills(rt: State<'_, AppRuntime>) -> Result<Vec<SkillDocument>, String> {
    rt.reset_default_skills().map_err(err_str)
}

#[tauri::command]
pub fn list_skill_proposals(
    rt: State<'_, AppRuntime>,
    swarm_id: Option<String>,
) -> Result<Vec<SkillImprovementProposal>, String> {
    rt.list_skill_proposals(swarm_id.as_deref())
        .map_err(err_str)
}

#[tauri::command]
pub fn apply_skill_proposal(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    proposal_id: String,
) -> Result<SkillDocument, String> {
    let doc = rt.apply_skill_proposal(&proposal_id).map_err(err_str)?;
    let _ = app.emit("skill-proposals-updated", &proposal_id);
    Ok(doc)
}

#[tauri::command]
pub fn dismiss_skill_proposal(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    proposal_id: String,
) -> Result<(), String> {
    rt.dismiss_skill_proposal(&proposal_id).map_err(err_str)?;
    let _ = app.emit("skill-proposals-updated", &proposal_id);
    Ok(())
}

#[tauri::command]
pub fn update_skill_proposal(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    proposal_id: String,
    proposed_content: String,
    title: Option<String>,
) -> Result<SkillImprovementProposal, String> {
    let updated = rt
        .update_skill_proposal(&proposal_id, &proposed_content, title.as_deref())
        .map_err(err_str)?;
    let _ = app.emit("skill-proposals-updated", &proposal_id);
    Ok(updated)
}

// ---- Multi-Agent Swarm Orchestration ----

#[tauri::command]
pub fn start_swarm(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    state: State<'_, SharedAppState>,
    input: StartSwarmInput,
) -> Result<SwarmRun, String> {
    let target_conv_id = input
        .conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let pre_slot = match target_conv_id.as_deref() {
        Some(conv_id) => Some(state.try_reserve_job_slot(conv_id)?),
        None => None,
    };

    let skill_hints = input.skill_hints.clone().unwrap_or_default();
    let auto_apply = input.auto_apply_skill_improvements.unwrap_or(false);
    let sink: Arc<dyn SwarmEventSink> = Arc::new(TauriSwarmEventSink { app: app.clone() });
    let (run, orchestrator, job_guard) = rt
        .create_swarm_run_for_run(input, sink, None)
        .map_err(err_str)?;

    let slot = match pre_slot {
        Some(s) if target_conv_id.as_deref() == Some(run.job_id.as_str()) => s,
        other => {
            drop(other);
            state.try_reserve_job_slot(&run.job_id)?
        }
    };

    let swarm_id = run.id.clone();
    let job_id = run.job_id.clone();
    emit_job_updated(&app, &job_id, "queued", None);

    let rt_bg = Arc::clone(rt.inner());
    let app_bg = app.clone();
    tauri::async_runtime::spawn(async move {
        let _slot = slot;
        let _guard = job_guard;
        let final_status = match llm_gateway::scope_job_id(
            job_id.clone(),
            orchestrator.execute_run(&swarm_id, &skill_hints, auto_apply),
        )
        .await
        {
            Ok(detail) => detail.run.status.as_str().to_string(),
            Err(e) => {
                tracing::error!(swarm_id = %swarm_id, error = %e, "background swarm run failed");
                "failed".to_string()
            }
        };
        rt_bg.persist_job_model_attribution(&job_id);
        drop(_guard);
        let _ = app_bg.emit(
            "swarm-updated",
            SwarmUpdatedEvent {
                swarm_id,
                job_id: job_id.clone(),
                status: final_status.clone(),
            },
        );
        emit_job_updated(&app_bg, &job_id, &final_status, None);
    });

    Ok(run)
}

#[tauri::command]
pub fn rerun_swarm(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    state: State<'_, SharedAppState>,
    input: RerunSwarmInput,
) -> Result<SwarmRun, String> {
    let skill_hints = input.skill_hints.clone().unwrap_or_default();
    let auto_apply = input.auto_apply_skill_improvements.unwrap_or(false);
    let sink: Arc<dyn SwarmEventSink> = Arc::new(TauriSwarmEventSink { app: app.clone() });
    let (run, orchestrator) = rt
        .create_rerun_swarm_run(input, sink, None)
        .map_err(err_str)?;

    let slot = state.try_reserve_job_slot(&run.job_id)?;
    let job_guard = rt.try_acquire_job_guard(&run.job_id).map_err(err_str)?;
    let swarm_id = run.id.clone();
    let job_id = run.job_id.clone();
    emit_job_updated(&app, &job_id, "queued", None);

    let rt_bg = Arc::clone(rt.inner());
    let app_bg = app.clone();
    tauri::async_runtime::spawn(async move {
        let _slot = slot;
        let _guard = job_guard;
        let final_status = match llm_gateway::scope_job_id(
            job_id.clone(),
            orchestrator.execute_run(&swarm_id, &skill_hints, auto_apply),
        )
        .await
        {
            Ok(detail) => detail.run.status.as_str().to_string(),
            Err(e) => {
                tracing::error!(swarm_id = %swarm_id, error = %e, "background swarm rerun failed");
                "failed".to_string()
            }
        };
        rt_bg.persist_job_model_attribution(&job_id);
        drop(_guard);
        let _ = app_bg.emit(
            "swarm-updated",
            SwarmUpdatedEvent {
                swarm_id,
                job_id: job_id.clone(),
                status: final_status.clone(),
            },
        );
        emit_job_updated(&app_bg, &job_id, &final_status, None);
    });

    Ok(run)
}

#[tauri::command]
pub async fn list_swarm_runs(rt: State<'_, AppRuntime>) -> Result<Vec<SwarmRun>, String> {
    let runtime = Arc::clone(rt.inner());
    tokio::task::spawn_blocking(move || runtime.list_swarm_runs().map_err(err_str))
        .await
        .map_err(|e| format!("list_swarm_runs join error: {e}"))?
}

#[tauri::command]
pub async fn get_swarm_detail(
    rt: State<'_, AppRuntime>,
    swarm_id: String,
) -> Result<SwarmDetailDto, String> {
    let runtime = Arc::clone(rt.inner());
    tokio::task::spawn_blocking(move || runtime.get_swarm_detail(&swarm_id).map_err(err_str))
        .await
        .map_err(|e| format!("get_swarm_detail join error: {e}"))?
}

fn parse_swarm_message_kind_arg(kind: Option<&str>) -> Result<Option<SwarmMessageKind>, String> {
    let Some(raw) = kind.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    SwarmMessageKind::parse(&raw.to_ascii_lowercase())
        .map(Some)
        .ok_or_else(|| {
            format!(
                "Unknown swarm message kind '{raw}'. Expected one of: plan, skill_selected, \
                 dispatch, progress, tool_call, result, review, evaluation, rework, \
                 skill_proposal, handoff, compact, checkpoint, done, error."
            )
        })
}

#[tauri::command]
pub async fn list_swarm_board_messages(
    rt: State<'_, AppRuntime>,
    swarm_id: String,
    layer: Option<String>,
    kind: Option<String>,
    round: Option<i64>,
    limit: Option<usize>,
) -> Result<Vec<SwarmMessage>, String> {
    let parsed_kind = parse_swarm_message_kind_arg(kind.as_deref())?;
    let filter = SwarmBoardFilter {
        layer,
        kind: parsed_kind,
        round,
        limit,
    };
    let runtime = Arc::clone(rt.inner());
    tokio::task::spawn_blocking(move || {
        runtime
            .list_swarm_messages_filtered(&swarm_id, &filter)
            .map_err(err_str)
    })
    .await
    .map_err(|e| format!("list_swarm_board_messages join error: {e}"))?
}

#[tauri::command]
pub async fn get_swarm_by_job(
    rt: State<'_, AppRuntime>,
    job_id: String,
) -> Result<Option<SwarmRun>, String> {
    let runtime = Arc::clone(rt.inner());
    tokio::task::spawn_blocking(move || {
        runtime
            .get_swarm_by_job(&job_id)
            .map(|opt| opt.map(|d| d.run))
            .map_err(err_str)
    })
    .await
    .map_err(|e| format!("get_swarm_by_job join error: {e}"))?
}

#[tauri::command]
pub fn cancel_swarm(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    swarm_id: String,
) -> Result<SwarmRun, String> {
    let run = rt.cancel_swarm(&swarm_id).map_err(err_str)?;
    let status = run.status.as_str().to_string();
    let _ = app.emit(
        "swarm-updated",
        SwarmUpdatedEvent {
            swarm_id: run.id.clone(),
            job_id: run.job_id.clone(),
            status: status.clone(),
        },
    );
    emit_job_updated(&app, &run.job_id, &status, None);
    Ok(run)
}

// ---- Unified Artifacts & Interactive Preview ----

#[tauri::command]
pub async fn list_job_artifacts(
    rt: State<'_, AppRuntime>,
    job_id: String,
) -> Result<Vec<ArtifactDto>, String> {
    let runtime = Arc::clone(rt.inner());
    tokio::task::spawn_blocking(move || runtime.list_job_artifacts(&job_id).map_err(err_str))
        .await
        .map_err(|e| format!("list_job_artifacts join error: {e}"))?
}

#[tauri::command]
pub async fn read_artifact_preview(
    rt: State<'_, AppRuntime>,
    file_path: String,
) -> Result<ArtifactPreviewDto, String> {
    let runtime = Arc::clone(rt.inner());
    tokio::task::spawn_blocking(move || {
        runtime
            .read_artifact_preview(PathBuf::from(&file_path).as_path())
            .map_err(err_str)
    })
    .await
    .map_err(|e| format!("read_artifact_preview join error: {e}"))?
}

#[tauri::command]
pub async fn export_markdown_to_docx(
    rt: State<'_, AppRuntime>,
    file_path: String,
    output_path: Option<String>,
    template_path: Option<String>,
) -> Result<ArtifactDto, String> {
    let runtime = Arc::clone(rt.inner());
    tokio::task::spawn_blocking(move || {
        let out_buf = output_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let tpl_buf = template_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        runtime
            .export_markdown_to_docx(
                PathBuf::from(&file_path).as_path(),
                out_buf.as_deref(),
                tpl_buf.as_deref(),
            )
            .map_err(err_str)
    })
    .await
    .map_err(|e| format!("export_markdown_to_docx join error: {e}"))?
}

#[tauri::command]
pub fn reveal_artifact_in_folder(
    rt: State<'_, AppRuntime>,
    file_path: String,
) -> Result<(), String> {
    rt.reveal_artifact_in_folder(PathBuf::from(&file_path).as_path())
        .map_err(err_str)
}

#[tauri::command]
pub fn edit_artifact_with_eaa(
    app: AppHandle,
    state: State<'_, SharedAppState>,
    conversation_id: Option<String>,
    file_path: String,
    instruction: String,
) -> Result<String, String> {
    let conv_trimmed = conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let pre_slot = match conv_trimmed {
        Some(conv_id) => Some(state.try_reserve_job_slot(conv_id)?),
        None => None,
    };
    let (job_id, guard) = state
        .runtime
        .edit_artifact_in_chat_for_run(
            conv_trimmed,
            PathBuf::from(&file_path).as_path(),
            &instruction,
            None,
        )
        .map_err(err_str)?;
    drop(pre_slot);
    let initial_status = state
        .runtime
        .storage()
        .get_job(&job_id)
        .map(|j| j.status.as_str().to_string())
        .unwrap_or_else(|_| "queued".to_string());
    spawn_watched_job_with_guard(
        state.inner().as_ref(),
        Some(&app),
        job_id.clone(),
        &initial_status,
        guard,
    )?;
    Ok(job_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn secret_key_for_provider_rejects_unknown_providers() {
        assert_eq!(secret_key_for_provider("ollama").unwrap(), "ollama_api_key");
        assert_eq!(
            secret_key_for_provider("ollama_local").unwrap(),
            "ollama_api_key"
        );
        assert_eq!(
            secret_key_for_provider("ollama_cloud").unwrap(),
            "ollama_api_key"
        );
        assert_eq!(secret_key_for_provider("openai").unwrap(), "openai_api_key");
        assert_eq!(
            secret_key_for_provider("anthropic").unwrap(),
            "anthropic_api_key"
        );
        assert_eq!(secret_key_for_provider("gemini").unwrap(), "gemini_api_key");
        assert_eq!(
            secret_key_for_provider("local_bridge").unwrap(),
            "local_bridge_api_key"
        );
        assert!(secret_key_for_provider("unknown-vendor").is_err());
        assert!(secret_key_for_provider("").is_err());
    }

    #[tokio::test]
    async fn settings_hitl_level_roundtrip_and_serde() {
        let tmp = TempDir::new().expect("tempdir");
        let rt = AgentRuntime::open(Some(tmp.path().join("data"))).expect("open AgentRuntime");

        let initial = get_settings_impl(&rt).expect("get_settings_impl initial");
        assert_eq!(initial.hitl_level, HitlLevel::Balanced);

        let input: SaveSettingsInput = serde_json::from_value(serde_json::json!({
            "provider": "scripted",
            "baseUrl": "https://ollama.com",
            "model": "gpt-oss:120b",
            "pollSecs": 60,
            "hitlLevel": "system_only"
        }))
        .expect("deserialize SaveSettingsInput with hitlLevel");
        assert_eq!(input.hitl_level, Some(HitlLevel::SystemOnly));

        let saved = save_settings_impl(&rt, input)
            .await
            .expect("save_settings_impl system_only");
        assert_eq!(saved.hitl_level, HitlLevel::SystemOnly);

        let reloaded = get_settings_impl(&rt).expect("get_settings_impl reloaded");
        assert_eq!(reloaded.hitl_level, HitlLevel::SystemOnly);

        let strict_input = SaveSettingsInput {
            provider: "scripted".to_string(),
            base_url: "https://ollama.com".to_string(),
            model: "gpt-oss:120b".to_string(),
            models: None,
            vision_model: None,
            poll_secs: 60,
            api_key: None,
            roles: None,
            allow_external_read: None,
            allowed_read_dirs: None,
            manifest_url: None,
            workspaces_dir: None,
            auto_update_on_startup: None,
            hitl_level: Some(HitlLevel::Strict),
            fallback_routes: None,
        };
        let saved_strict = save_settings_impl(&rt, strict_input)
            .await
            .expect("save_settings_impl strict");
        assert_eq!(saved_strict.hitl_level, HitlLevel::Strict);
    }

    #[test]
    fn should_scan_job_artifacts_limits_old_terminal_jobs_but_keeps_active() {
        assert!(should_scan_job_artifacts(0, agent_types::JobStatus::Completed));
        assert!(should_scan_job_artifacts(
            LIST_JOBS_ARTIFACT_SCAN_LIMIT - 1,
            agent_types::JobStatus::Completed
        ));
        assert!(!should_scan_job_artifacts(
            LIST_JOBS_ARTIFACT_SCAN_LIMIT,
            agent_types::JobStatus::Completed
        ));
        assert!(!should_scan_job_artifacts(
            LIST_JOBS_ARTIFACT_SCAN_LIMIT + 10,
            agent_types::JobStatus::Failed
        ));
        assert!(should_scan_job_artifacts(
            LIST_JOBS_ARTIFACT_SCAN_LIMIT + 10,
            agent_types::JobStatus::Executing
        ));
        assert!(should_scan_job_artifacts(
            LIST_JOBS_ARTIFACT_SCAN_LIMIT + 10,
            agent_types::JobStatus::WaitingApproval
        ));
    }

    #[test]
    fn parse_swarm_message_kind_arg_handles_empty_valid_and_invalid() {
        assert_eq!(parse_swarm_message_kind_arg(None).unwrap(), None);
        assert_eq!(parse_swarm_message_kind_arg(Some("")).unwrap(), None);
        assert_eq!(parse_swarm_message_kind_arg(Some("   ")).unwrap(), None);
        assert_eq!(
            parse_swarm_message_kind_arg(Some("HANDOFF")).unwrap(),
            Some(SwarmMessageKind::Handoff)
        );
        assert_eq!(
            parse_swarm_message_kind_arg(Some("compact")).unwrap(),
            Some(SwarmMessageKind::Compact)
        );
        let err = parse_swarm_message_kind_arg(Some("bogus_kind")).unwrap_err();
        assert!(err.contains("Unknown swarm message kind 'bogus_kind'"));
    }
}
