use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use agent_flows::{
    FlowFormat, FlowStore, TriggerSpec, compile_graph, extract_triggers, flow_graph_from_job,
};
use agent_harness::policy::PolicyEngine;
use agent_harness::{CreateJobRequest, Harness};
use agent_knowledge::{KnowledgeHit, KnowledgeStore};
use agent_llm::LlmProvider;
use agent_mcp::McpSupervisor;
use agent_mcp::auth::SecretResolver;
use agent_storage::{Storage, normalize_absolute_path, secrets};
use agent_types::{
    AppConfig, Approval, DataPaths, FlowDefinition, FlowGraph, Job, McpAuthKind, McpServerConfig,
    McpTransportKind, OAuthConfig, PermissionTier, Role, SnapshotRecord, Step, TaskRecord,
};
use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::Utc;
use craft_installer::{AppManifest, CraftInstaller};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::config::{load_config, repair_mcp_servers, save_config};
use crate::flows::get_flow;
use crate::intent::route_chat_servers;
use crate::llm::{ProviderPurpose, build_provider, purpose_for_flow};
use crate::mail::{MailMessage, format_mail_prompt, parse_inbox_messages};
use crate::paths::{resolve_data_dir, resolve_mock_craft_mcp};
use crate::role_templates::{role_slug, tag_slug, templates_for_role};
use crate::roles::{
    MOCK_SUPPORTED_APPS, app_display_name, is_heavy_app, is_mock_supported, role_packs,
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
    pub previews: Vec<PreviewImageDto>,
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

struct DemoChild(Child);

impl Drop for DemoChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub struct AgentRuntime {
    paths: DataPaths,
    config: RwLock<AppConfig>,
    storage: Storage,
    secret_resolver: Arc<KeychainSecretResolver>,
    mcp: RwLock<Arc<McpSupervisor>>,
    providers: Mutex<HashMap<String, Arc<dyn LlmProvider>>>,
    demo_processes: Mutex<Vec<DemoChild>>,
    cron_last_fired: Mutex<HashMap<String, Instant>>,
    seen_trigger_files: Mutex<HashSet<String>>,
}

use std::collections::HashSet;

impl AgentRuntime {
    pub fn open(data_dir_override: Option<PathBuf>) -> Result<Arc<Self>> {
        let root = resolve_data_dir(data_dir_override)?;
        let paths = DataPaths::from_root(root);
        paths.ensure_dirs()?;

        let cfg = load_config(&paths)?;
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir)?;
        let secret_resolver = Arc::new(KeychainSecretResolver::default());
        let mcp = Arc::new(McpSupervisor::with_secret_resolver(
            cfg.mcp.servers.clone(),
            Duration::from_secs(cfg.harness.mcp_call_timeout_secs),
            cfg.harness.max_active_tools,
            secret_resolver.clone(),
        ));

        Ok(Arc::new(Self {
            paths,
            config: RwLock::new(cfg),
            storage,
            secret_resolver,
            mcp: RwLock::new(mcp),
            providers: Mutex::new(HashMap::new()),
            demo_processes: Mutex::new(Vec::new()),
            cron_last_fired: Mutex::new(HashMap::new()),
            seen_trigger_files: Mutex::new(HashSet::new()),
        }))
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

    pub fn mcp_arc(&self) -> Arc<McpSupervisor> {
        Arc::clone(&self.mcp.read().expect("mcp lock poisoned"))
    }

    pub fn config_snapshot(&self) -> AppConfig {
        self.config.read().expect("config lock poisoned").clone()
    }

    pub fn update_config<F>(&self, f: F) -> Result<AppConfig>
    where
        F: FnOnce(&mut AppConfig),
    {
        let new_cfg = {
            let mut guard = self.config.write().expect("config lock poisoned");
            f(&mut guard);
            repair_mcp_servers(&self.paths.apps_dir, &mut guard.mcp.servers);
            guard.clone()
        };
        save_config(&self.paths, &new_cfg)?;
        let new_mcp = Arc::new(McpSupervisor::with_secret_resolver(
            new_cfg.mcp.servers.clone(),
            Duration::from_secs(new_cfg.harness.mcp_call_timeout_secs),
            new_cfg.harness.max_active_tools,
            self.secret_resolver.clone(),
        ));
        *self.mcp.write().expect("mcp lock poisoned") = new_mcp;
        Ok(new_cfg)
    }

    fn harness_for(&self, cfg: &AppConfig, provider: Arc<dyn LlmProvider>) -> Result<Harness> {
        let kb = KnowledgeStore::new(self.storage.clone())?;
        Ok(Harness::new(
            self.storage.clone(),
            kb,
            self.mcp_arc(),
            provider,
            self.paths.clone(),
            cfg,
        ))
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
            .paths
            .workspaces_dir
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
        self.paths.ensure_dirs()?;
        let cfg = self.config_snapshot();
        let flow = self
            .resolve_compiled_flow("pdf-grid-word")
            .context("missing pdf-grid-word flow")?;
        let ws_canon = self.new_job_workspace("pdf-grid-word")?;
        let input_canon = normalize_absolute_path(input_path)?;

        let ws_str = ws_canon.to_string_lossy().to_string();
        let input_str = input_canon.to_string_lossy().to_string();

        let provider = build_provider(
            &cfg,
            ProviderPurpose::Flow1 {
                input_file: input_str.clone(),
                workspace: ws_str.clone(),
            },
            llm_override,
        )?;
        let harness = self.harness_for(&cfg, Arc::clone(&provider))?;
        let job = harness.create_job(CreateJobRequest {
            title: flow.name.clone(),
            source: "desktop".to_string(),
            flow: Some(flow.clone()),
            workspace: ws_str.clone(),
            input_path: Some(input_str.clone()),
            tainted: flow.tainted_input,
            servers: flow.servers.clone(),
            user_prompt: format!(
                "Execute flow `{}` on input file `{}` and save outputs in workspace `{}`.",
                flow.name, input_str, ws_str
            ),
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

        self.paths.ensure_dirs()?;
        let cfg = self.config_snapshot();
        let flow = self
            .resolve_compiled_flow(flow_id)
            .with_context(|| format!("flow `{flow_id}` not found"))?;
        let ws_canon = self.new_job_workspace(flow_id)?;
        let ws_str = ws_canon.to_string_lossy().to_string();
        let input_canon = input_path.map(normalize_absolute_path).transpose()?;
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

        let provider = build_provider(&cfg, purpose, llm_override)?;
        let harness = self.harness_for(&cfg, Arc::clone(&provider))?;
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
        self.paths.ensure_dirs()?;
        let cfg = self.config_snapshot();
        let flow = self
            .resolve_compiled_flow("mail-triage")
            .context("missing mail-triage flow")?;
        let ws_canon = self.new_job_workspace("mail-triage")?;
        let ws_str = ws_canon.to_string_lossy().to_string();
        let msg_json = serde_json::to_value(msg)?;

        let provider = build_provider(
            &cfg,
            ProviderPurpose::MailTriage {
                message_json: msg_json,
                workspace: ws_str.clone(),
            },
            llm_override,
        )?;
        let harness = self.harness_for(&cfg, Arc::clone(&provider))?;
        let job = harness.create_job(CreateJobRequest {
            title: format!("[Mail] {}", msg.subject),
            source: "mail".to_string(),
            flow: Some(flow.clone()),
            workspace: ws_str,
            input_path: None,
            tainted: true,
            servers: flow.servers.clone(),
            user_prompt: format_mail_prompt(msg),
        })?;

        self.providers
            .lock()
            .expect("providers lock poisoned")
            .insert(job.id.clone(), provider);
        Ok(job.id)
    }

    pub fn chat(&self, text: &str) -> Result<String> {
        self.chat_with_llm(text, None)
    }

    pub fn chat_with_llm(&self, text: &str, llm_override: Option<&str>) -> Result<String> {
        self.paths.ensure_dirs()?;
        let cfg = self.config_snapshot();
        let ws_canon = self.new_job_workspace("chat")?;
        let ws_str = ws_canon.to_string_lossy().to_string();

        let provider = build_provider(
            &cfg,
            ProviderPurpose::Chat {
                prompt: text.to_string(),
            },
            llm_override,
        )?;
        let harness = self.harness_for(&cfg, Arc::clone(&provider))?;
        let short_title: String = text
            .lines()
            .next()
            .unwrap_or("Copilot Chat")
            .chars()
            .take(48)
            .collect();

        let servers = route_chat_servers(text, &cfg.setup.roles, &cfg.mcp.servers);

        let job = harness.create_job(CreateJobRequest {
            title: if short_title.trim().is_empty() {
                "Copilot Chat".to_string()
            } else {
                short_title
            },
            source: "chat".to_string(),
            flow: None,
            workspace: ws_str,
            input_path: None,
            tainted: false,
            servers,
            user_prompt: text.to_string(),
        })?;

        self.providers
            .lock()
            .expect("providers lock poisoned")
            .insert(job.id.clone(), provider);
        Ok(job.id)
    }

    pub async fn check_inbox(&self) -> Result<Vec<String>> {
        self.check_inbox_with_llm(None).await
    }

    pub async fn check_inbox_with_llm(&self, llm_override: Option<&str>) -> Result<Vec<String>> {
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
                                let mut seen = self
                                    .seen_trigger_files
                                    .lock()
                                    .expect("seen files lock poisoned");
                                if seen.insert(key)
                                    && let Ok(jid) =
                                        self.start_custom_flow(&g.id, Some(&p), None, None)
                                {
                                    created.push(jid);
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

    pub async fn run(&self, job_id: &str) -> Result<Job> {
        let cfg = self.config_snapshot();
        let job = self.storage.get_job(job_id)?;
        let flow = job
            .flow_id
            .as_deref()
            .and_then(|id| self.resolve_compiled_flow(id));
        let provider = {
            let guard = self.providers.lock().expect("providers lock poisoned");
            guard.get(job_id).cloned()
        };
        let provider = match provider {
            Some(p) => p,
            None => build_provider(&cfg, ProviderPurpose::ResumeFinish, None)?,
        };
        let harness = self.harness_for(&cfg, provider)?;
        Ok(harness.run_job(job_id, flow.as_ref()).await?)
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
        let cfg = self.config_snapshot();
        let job = self.storage.get_job(job_id)?;
        let flow = job
            .flow_id
            .as_deref()
            .and_then(|id| self.resolve_compiled_flow(id));
        let provider = if llm_override.is_none() {
            self.providers
                .lock()
                .expect("providers lock poisoned")
                .get(job_id)
                .cloned()
        } else {
            None
        };
        let provider = match provider {
            Some(p) => p,
            None => build_provider(&cfg, ProviderPurpose::ResumeFinish, llm_override)?,
        };
        let harness = self.harness_for(&cfg, provider)?;
        Ok(harness.approve_job(job_id, note, flow.as_ref()).await?)
    }

    pub fn reject(&self, job_id: &str, note: Option<String>) -> Result<Job> {
        let cfg = self.config_snapshot();
        let provider = build_provider(&cfg, ProviderPurpose::ResumeFinish, Some("scripted"))?;
        let harness = self.harness_for(&cfg, provider)?;
        Ok(harness.reject_job(job_id, note)?)
    }

    pub fn rollback(&self, job_id: &str) -> Result<Vec<String>> {
        let cfg = self.config_snapshot();
        let provider = build_provider(&cfg, ProviderPurpose::ResumeFinish, Some("scripted"))?;
        let harness = self.harness_for(&cfg, provider)?;
        Ok(harness.rollback_job(job_id)?)
    }

    pub fn pause(&self, job_id: &str) -> Result<Job> {
        let cfg = self.config_snapshot();
        let provider = build_provider(&cfg, ProviderPurpose::ResumeFinish, Some("scripted"))?;
        let harness = self.harness_for(&cfg, provider)?;
        Ok(harness.pause_job(job_id)?)
    }

    pub async fn resume(&self, job_id: &str) -> Result<Job> {
        let cfg = self.config_snapshot();
        let job = self.storage.get_job(job_id)?;
        let flow = job
            .flow_id
            .as_deref()
            .and_then(|id| self.resolve_compiled_flow(id));
        let provider = {
            let guard = self.providers.lock().expect("providers lock poisoned");
            guard.get(job_id).cloned()
        };
        let provider = match provider {
            Some(p) => p,
            None => build_provider(&cfg, ProviderPurpose::ResumeFinish, None)?,
        };
        let harness = self.harness_for(&cfg, provider)?;
        Ok(harness.resume_job(job_id, flow.as_ref()).await?)
    }

    pub fn cancel(&self, job_id: &str) -> Result<Job> {
        let cfg = self.config_snapshot();
        let provider = build_provider(&cfg, ProviderPurpose::ResumeFinish, Some("scripted"))?;
        let harness = self.harness_for(&cfg, provider)?;
        Ok(harness.cancel_job(job_id)?)
    }

    pub async fn retry_job(&self, job_id: &str) -> Result<Job> {
        let cfg = self.config_snapshot();
        let job = self.storage.get_job(job_id)?;
        let flow = job
            .flow_id
            .as_deref()
            .and_then(|id| self.resolve_compiled_flow(id));
        let provider = {
            let guard = self.providers.lock().expect("providers lock poisoned");
            guard.get(job_id).cloned()
        };
        let provider = match provider {
            Some(p) => p,
            None => build_provider(&cfg, ProviderPurpose::ResumeFinish, None)?,
        };
        let harness = self.harness_for(&cfg, provider)?;
        Ok(harness.retry_job(job_id, flow.as_ref()).await?)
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

    pub fn job_detail(&self, job_id: &str) -> Result<JobDetailDto> {
        let job = self.storage.get_job(job_id)?;
        let steps = self.storage.list_steps(job_id)?;
        let approvals = self.storage.list_approvals(job_id)?;
        let tasks = self.storage.list_tasks(job_id)?;
        let snapshots = self.storage.list_snapshots(job_id)?;
        let citations = read_citations_from_trace(&self.paths.traces_dir, job_id);
        let previews = read_previews_from_trace(&self.paths.traces_dir, job_id);
        Ok(JobDetailDto {
            job,
            steps,
            approvals,
            tasks,
            snapshots,
            citations,
            previews,
        })
    }

    pub fn knowledge_index(&self, dir: &Path) -> Result<usize> {
        let kb = KnowledgeStore::new(self.storage.clone())?;
        Ok(kb.index_dir(dir)?)
    }

    pub fn knowledge_index_tagged(&self, dir: &Path, tag: &str) -> Result<usize> {
        let kb = KnowledgeStore::new(self.storage.clone())?;
        Ok(kb.index_dir_with_tag(dir, tag)?)
    }

    pub fn knowledge_search(&self, query: &str, limit: usize) -> Result<Vec<KnowledgeHit>> {
        let kb = KnowledgeStore::new(self.storage.clone())?;
        Ok(kb.search(query, limit)?)
    }

    pub fn knowledge_search_tagged(
        &self,
        query: &str,
        tag_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<KnowledgeHit>> {
        let kb = KnowledgeStore::new(self.storage.clone())?;
        Ok(kb.search_with_tag(query, tag_filter, limit)?)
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
        Ok(self.flow_store().delete_flow(id)?)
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
        );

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

    /// Spawns a local mock Jira Business MCP HTTP server with Bearer authentication
    /// so users can test Business MCP discovery and Tier 3 Human Gate without external setup.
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

    pub async fn list_apps(&self) -> Result<Vec<AppStatusDto>> {
        let cfg = self.config_snapshot();
        let installer = CraftInstaller::new(self.paths.apps_dir.clone());
        let registry = installer.load_registry().unwrap_or_default();
        let running: BTreeSet<String> =
            self.mcp_arc().running_servers().await.into_iter().collect();

        let mut role_apps = BTreeSet::new();
        for pack in role_packs() {
            if cfg.setup.roles.contains(&pack.role) {
                for a in pack.apps {
                    role_apps.insert(a);
                }
            }
        }

        let mut all_names = BTreeSet::new();
        for a in MOCK_SUPPORTED_APPS {
            all_names.insert((*a).to_string());
        }
        for pack in role_packs() {
            for a in pack.apps {
                all_names.insert(a);
            }
        }

        let mut out = Vec::new();
        for name in all_names {
            let in_roles = role_apps.contains(&name);
            if let Some(inst) = registry.apps.get(&name) {
                let status = if running.contains(&name) {
                    "Running"
                } else {
                    "Ready"
                };
                out.push(AppStatusDto {
                    display_name: app_display_name(&name).to_string(),
                    name,
                    in_roles,
                    status: status.to_string(),
                    source: "installed".to_string(),
                    version: Some(inst.version.clone()),
                });
            } else if is_mock_supported(&name) {
                let mock_resolvable = cfg
                    .mcp
                    .servers
                    .get(&name)
                    .map(|s| {
                        let p = Path::new(&s.command);
                        !p.is_absolute() || p.exists()
                    })
                    .unwrap_or(false);
                let status = if running.contains(&name) {
                    "Running"
                } else if mock_resolvable {
                    "Ready"
                } else {
                    "NotInstalled"
                };
                out.push(AppStatusDto {
                    display_name: app_display_name(&name).to_string(),
                    name,
                    in_roles,
                    status: status.to_string(),
                    source: "bundled-mock".to_string(),
                    version: Some("0.1.0-mock".to_string()),
                });
            } else {
                out.push(AppStatusDto {
                    display_name: app_display_name(&name).to_string(),
                    name,
                    in_roles,
                    status: "NotAvailable".to_string(),
                    source: "none".to_string(),
                    version: None,
                });
            }
        }
        Ok(out)
    }

    pub async fn install_app(
        &self,
        app: &str,
        manifest_path: Option<&Path>,
    ) -> Result<AppStatusDto> {
        if let Some(mpath) = manifest_path {
            let manifest = AppManifest::from_file(mpath)?;
            let installer = CraftInstaller::new(self.paths.apps_dir.clone());
            let installed = installer.install_from_manifest(&manifest, app).await?;
            if let Some(mut mcp_cfg) = installer.resolve_mcp_command(app)? {
                if is_heavy_app(app) && mcp_cfg.call_timeout_secs.is_none() {
                    mcp_cfg.call_timeout_secs = Some(120);
                }
                self.update_config(|cfg| {
                    cfg.mcp.servers.insert(app.to_string(), mcp_cfg);
                })?;
            }
            return Ok(AppStatusDto {
                name: app.to_string(),
                display_name: app_display_name(app).to_string(),
                in_roles: true,
                status: "Ready".to_string(),
                source: "installed".to_string(),
                version: Some(installed.version),
            });
        }

        if is_mock_supported(app) {
            let mock_cmd = resolve_mock_craft_mcp();
            let mut mcp_cfg = agent_types::McpServerConfig::stdio(
                mock_cmd,
                vec!["--app".to_string(), app.to_string()],
            );
            if is_heavy_app(app) {
                mcp_cfg.call_timeout_secs = Some(120);
            }
            self.update_config(|cfg| {
                cfg.mcp.servers.insert(app.to_string(), mcp_cfg);
            })?;
            return Ok(AppStatusDto {
                name: app.to_string(),
                display_name: app_display_name(app).to_string(),
                in_roles: true,
                status: "Ready".to_string(),
                source: "bundled-mock".to_string(),
                version: Some("0.1.0-mock".to_string()),
            });
        }

        Ok(AppStatusDto {
            name: app.to_string(),
            display_name: app_display_name(app).to_string(),
            in_roles: true,
            status: "NotAvailable".to_string(),
            source: "none".to_string(),
            version: None,
        })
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
            if !already_ready {
                let _ = self.install_app(&app, None).await?;
            }
        }

        self.list_apps().await
    }
}

fn read_citations_from_trace(traces_dir: &Path, job_id: &str) -> Vec<String> {
    let path = traces_dir.join(format!("{job_id}.jsonl"));
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    for line in raw.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if v.get("event").and_then(|e| e.as_str()) == Some("job_created")
            && let Some(arr) = v
                .get("data")
                .and_then(|d| d.get("knowledge_citations"))
                .and_then(|c| c.as_array())
        {
            return arr
                .iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect();
        }
    }
    Vec::new()
}

fn read_previews_from_trace(traces_dir: &Path, job_id: &str) -> Vec<PreviewImageDto> {
    let path = traces_dir.join(format!("{job_id}.jsonl"));
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut latest: Vec<PreviewImageDto> = Vec::new();
    for line in raw.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if v.get("event").and_then(|e| e.as_str()) == Some("visual_preview_rendered")
            && let Some(arr) = v
                .get("data")
                .and_then(|d| d.get("previews"))
                .and_then(|p| p.as_array())
        {
            let mut batch = Vec::new();
            for item in arr {
                let Some(src) = item.get("sourcePath").and_then(|s| s.as_str()) else {
                    continue;
                };
                let Some(png_p) = item.get("pngPath").and_then(|s| s.as_str()) else {
                    continue;
                };
                if let Ok(bytes) = fs::read(png_p) {
                    let b64 = BASE64.encode(bytes);
                    batch.push(PreviewImageDto {
                        file_path: src.to_string(),
                        png_path: png_p.to_string(),
                        data_url: format!("data:image/png;base64,{b64}"),
                    });
                }
            }
            if !batch.is_empty() {
                latest = batch;
            }
        }
    }
    latest
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let bin = workspace_root.join("target").join("debug").join(bin_name);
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
            cfg.mcp.servers.insert(
                "mail".to_string(),
                agent_types::McpServerConfig::stdio(
                    bin.to_string_lossy().to_string(),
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
        let bin = workspace_root.join("target").join("debug").join(bin_name);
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
}
