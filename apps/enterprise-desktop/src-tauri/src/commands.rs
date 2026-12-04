use std::path::PathBuf;
use std::sync::Arc;

use agent_flows::FlowFormat;
use agent_knowledge::KnowledgeHit;
use agent_llm::ProviderPingResult;
use agent_runtime::{
    AgentRuntime, AppStatusDto, BusinessMcpDto, BusinessMcpToolDto, JobDetailDto, RolePack,
    SaveBusinessMcpInput, ping_llm, resolve_ollama_api_key, role_packs,
};
use agent_storage::secrets;
use agent_types::{AppConfig, FlowDefinition, FlowGraph, Job, PermissionTier, Role};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};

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
    pub poll_secs: u64,
    pub has_api_key: bool,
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
    pub poll_secs: u64,
    pub api_key: Option<String>,
    pub roles: Option<Vec<Role>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobCardDto {
    pub job: Job,
    pub task_count: usize,
    pub assigned_task_count: usize,
    pub pending_approval_summary: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct JobUpdatedEvent {
    job_id: String,
    status: String,
}

fn err_str(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn config_to_state_dto(cfg: &AppConfig) -> SetupStateDto {
    let provider_mode = if cfg.llm.provider.eq_ignore_ascii_case("scripted") {
        "scripted".to_string()
    } else if cfg.llm.base_url.contains("localhost") || cfg.llm.base_url.contains("127.0.0.1") {
        "ollama_local".to_string()
    } else {
        "ollama_cloud".to_string()
    };

    SetupStateDto {
        completed: cfg.setup.completed,
        roles: cfg.setup.roles.clone(),
        knowledge_dirs: cfg.setup.knowledge_dirs.clone(),
        provider_mode,
        base_url: cfg.llm.base_url.clone(),
        model: cfg.llm.model.clone(),
        poll_secs: cfg.mail.poll_secs,
        has_api_key: resolve_ollama_api_key().is_some(),
    }
}

fn apply_provider_mode(cfg: &mut AppConfig, mode: &str, base_url: String, model: String) {
    if mode == "scripted" {
        cfg.llm.provider = "scripted".to_string();
    } else {
        cfg.llm.provider = "ollama".to_string();
    }
    if !base_url.trim().is_empty() {
        cfg.llm.base_url = base_url.trim().to_string();
    }
    if !model.trim().is_empty() {
        cfg.llm.model = model.trim().to_string();
    }
}

pub fn spawn_job_run(app: AppHandle, rt: Arc<AgentRuntime>, job_id: String) {
    tauri::async_runtime::spawn(async move {
        let status = match rt.run(&job_id).await {
            Ok(j) => j.status.as_str().to_string(),
            Err(e) => {
                tracing::error!(job_id = %job_id, error = %e, "background job run failed");
                "failed".to_string()
            }
        };
        let _ = app.emit("job-updated", JobUpdatedEvent { job_id, status });
    });
}

#[tauri::command]
pub fn get_setup_state(rt: State<'_, AppRuntime>) -> Result<SetupStateDto, String> {
    let cfg = rt.config_snapshot();
    Ok(config_to_state_dto(&cfg))
}

#[tauri::command]
pub fn list_roles() -> Vec<RolePack> {
    role_packs()
}

#[tauri::command]
pub async fn complete_setup(
    rt: State<'_, AppRuntime>,
    input: CompleteSetupInput,
) -> Result<Vec<AppStatusDto>, String> {
    if let Some(key) = input
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        secrets::set_secret("ollama_api_key", key).map_err(err_str)?;
    }

    let mut knowledge_dirs = Vec::new();
    if let Some(dir) = input
        .knowledge_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        rt.knowledge_index(PathBuf::from(dir).as_path())
            .map_err(err_str)?;
        knowledge_dirs.push(dir.to_string());
    }

    let roles_to_seed = input.roles.clone();
    rt.update_config(|cfg| {
        cfg.setup.completed = true;
        cfg.setup.roles = input.roles;
        if !knowledge_dirs.is_empty() {
            cfg.setup.knowledge_dirs = knowledge_dirs;
        }
        apply_provider_mode(cfg, &input.provider, input.base_url, input.model);
    })
    .map_err(err_str)?;

    if !roles_to_seed.is_empty() {
        rt.seed_role_knowledge(&roles_to_seed).map_err(err_str)?;
    }

    rt.list_apps().await.map_err(err_str)
}

#[tauri::command]
pub async fn llm_ping(rt: State<'_, AppRuntime>) -> Result<ProviderPingResult, String> {
    let cfg = rt.config_snapshot();
    ping_llm(&cfg).await.map_err(err_str)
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
    let mpath = manifest_path.map(PathBuf::from);
    rt.install_app(&app, mpath.as_deref())
        .await
        .map_err(err_str)
}

#[tauri::command]
pub fn list_jobs(rt: State<'_, AppRuntime>) -> Result<Vec<JobCardDto>, String> {
    let jobs = rt.list_jobs().map_err(err_str)?;
    let mut out = Vec::with_capacity(jobs.len());
    for job in jobs {
        let tasks = rt.storage().list_tasks(&job.id).map_err(err_str)?;
        let assigned_task_count = tasks.iter().filter(|t| t.status == "assigned").count();
        let pending_approval_summary = rt
            .storage()
            .get_pending_approval(&job.id)
            .map_err(err_str)?
            .map(|a| a.summary);
        out.push(JobCardDto {
            task_count: tasks.len(),
            assigned_task_count,
            pending_approval_summary,
            job,
        });
    }
    Ok(out)
}

#[tauri::command]
pub fn get_job_detail(rt: State<'_, AppRuntime>, job_id: String) -> Result<JobDetailDto, String> {
    rt.job_detail(&job_id).map_err(err_str)
}

#[tauri::command]
pub fn start_flow1(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    input_path: String,
) -> Result<String, String> {
    let job_id = rt
        .start_flow1(PathBuf::from(&input_path).as_path())
        .map_err(err_str)?;
    spawn_job_run(app, Arc::clone(rt.inner()), job_id.clone());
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
    text: String,
) -> Result<String, String> {
    let job_id = rt.chat(&text).map_err(err_str)?;
    spawn_job_run(app, Arc::clone(rt.inner()), job_id.clone());
    Ok(job_id)
}

#[tauri::command]
pub async fn approve_job(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    job_id: String,
    note: Option<String>,
) -> Result<Job, String> {
    let job = rt.approve(&job_id, note).await.map_err(err_str)?;
    let _ = app.emit(
        "job-updated",
        JobUpdatedEvent {
            job_id: job.id.clone(),
            status: job.status.as_str().to_string(),
        },
    );
    Ok(job)
}

#[tauri::command]
pub fn reject_job(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    job_id: String,
    note: Option<String>,
) -> Result<Job, String> {
    let job = rt.reject(&job_id, note).map_err(err_str)?;
    let _ = app.emit(
        "job-updated",
        JobUpdatedEvent {
            job_id: job.id.clone(),
            status: job.status.as_str().to_string(),
        },
    );
    Ok(job)
}

#[tauri::command]
pub fn rollback_job(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    job_id: String,
) -> Result<Vec<String>, String> {
    let restored = rt.rollback(&job_id).map_err(err_str)?;
    let _ = app.emit(
        "job-updated",
        JobUpdatedEvent {
            job_id,
            status: "rolled_back".to_string(),
        },
    );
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
pub fn knowledge_index(rt: State<'_, AppRuntime>, dir: String) -> Result<usize, String> {
    let count = rt
        .knowledge_index(PathBuf::from(&dir).as_path())
        .map_err(err_str)?;
    rt.update_config(|cfg| {
        if !cfg.setup.knowledge_dirs.contains(&dir) {
            cfg.setup.knowledge_dirs.push(dir);
        }
    })
    .map_err(err_str)?;
    Ok(count)
}

#[tauri::command]
pub fn knowledge_search(
    rt: State<'_, AppRuntime>,
    query: String,
) -> Result<Vec<KnowledgeHit>, String> {
    rt.knowledge_search(&query, 5).map_err(err_str)
}

#[tauri::command]
pub fn knowledge_index_tagged(
    rt: State<'_, AppRuntime>,
    dir: String,
    tag: String,
) -> Result<usize, String> {
    let count = rt
        .knowledge_index_tagged(PathBuf::from(&dir).as_path(), &tag)
        .map_err(err_str)?;
    rt.update_config(|cfg| {
        if !cfg.setup.knowledge_dirs.contains(&dir) {
            cfg.setup.knowledge_dirs.push(dir);
        }
    })
    .map_err(err_str)?;
    Ok(count)
}

#[tauri::command]
pub fn knowledge_search_tagged(
    rt: State<'_, AppRuntime>,
    query: String,
    tag: Option<String>,
) -> Result<Vec<KnowledgeHit>, String> {
    rt.knowledge_search_tagged(&query, tag.as_deref(), 5)
        .map_err(err_str)
}

// ---- Job Live Controls (M3) ----

#[tauri::command]
pub fn pause_job(app: AppHandle, rt: State<'_, AppRuntime>, job_id: String) -> Result<Job, String> {
    let job = rt.pause(&job_id).map_err(err_str)?;
    let _ = app.emit(
        "job-updated",
        JobUpdatedEvent {
            job_id: job.id.clone(),
            status: job.status.as_str().to_string(),
        },
    );
    Ok(job)
}

#[tauri::command]
pub fn resume_job(app: AppHandle, rt: State<'_, AppRuntime>, job_id: String) -> Result<(), String> {
    let rt_arc = Arc::clone(rt.inner());
    tauri::async_runtime::spawn(async move {
        let status = match rt_arc.resume(&job_id).await {
            Ok(j) => j.status.as_str().to_string(),
            Err(e) => {
                tracing::error!(job_id = %job_id, error = %e, "resume job failed");
                "failed".to_string()
            }
        };
        let _ = app.emit("job-updated", JobUpdatedEvent { job_id, status });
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
    let _ = app.emit(
        "job-updated",
        JobUpdatedEvent {
            job_id: job.id.clone(),
            status: job.status.as_str().to_string(),
        },
    );
    Ok(job)
}

#[tauri::command]
pub fn retry_job(app: AppHandle, rt: State<'_, AppRuntime>, job_id: String) -> Result<(), String> {
    let rt_arc = Arc::clone(rt.inner());
    tauri::async_runtime::spawn(async move {
        let status = match rt_arc.retry_job(&job_id).await {
            Ok(j) => j.status.as_str().to_string(),
            Err(e) => {
                tracing::error!(job_id = %job_id, error = %e, "retry job failed");
                "failed".to_string()
            }
        };
        let _ = app.emit("job-updated", JobUpdatedEvent { job_id, status });
    });
    Ok(())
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
pub fn start_flow(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    flow_id: String,
    input_path: Option<String>,
    prompt: Option<String>,
) -> Result<String, String> {
    let inp = input_path.map(PathBuf::from);
    let job_id = rt
        .start_custom_flow(&flow_id, inp.as_deref(), prompt.as_deref(), None)
        .map_err(err_str)?;
    spawn_job_run(app, Arc::clone(rt.inner()), job_id.clone());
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

#[tauri::command]
pub fn start_demo_business_mcp(rt: State<'_, AppRuntime>) -> Result<BusinessMcpDto, String> {
    rt.start_demo_business_mcp().map_err(err_str)
}

#[tauri::command]
pub fn get_settings(rt: State<'_, AppRuntime>) -> Result<SetupStateDto, String> {
    let cfg = rt.config_snapshot();
    Ok(config_to_state_dto(&cfg))
}

#[tauri::command]
pub async fn save_settings(
    rt: State<'_, AppRuntime>,
    input: SaveSettingsInput,
) -> Result<SetupStateDto, String> {
    if let Some(key) = input
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        secrets::set_secret("ollama_api_key", key).map_err(err_str)?;
    }

    let roles_to_apply = input.roles.clone();
    let updated = rt
        .update_config(|cfg| {
            apply_provider_mode(cfg, &input.provider, input.base_url, input.model);
            cfg.mail.poll_secs = input.poll_secs;
            if let Some(roles) = input.roles {
                cfg.setup.roles = roles;
            }
        })
        .map_err(err_str)?;

    if let Some(ref roles) = roles_to_apply
        && !roles.is_empty()
    {
        rt.install_role_apps(roles).await.map_err(err_str)?;
        rt.seed_role_knowledge(roles).map_err(err_str)?;
    }

    Ok(config_to_state_dto(&updated))
}
