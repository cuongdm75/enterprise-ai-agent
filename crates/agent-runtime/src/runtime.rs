use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use agent_harness::{CreateJobRequest, Harness};
use agent_knowledge::{KnowledgeHit, KnowledgeStore};
use agent_llm::LlmProvider;
use agent_mcp::McpSupervisor;
use agent_storage::{Storage, normalize_absolute_path};
use agent_types::{
    AppConfig, Approval, DataPaths, Job, SnapshotRecord, Step, TaskRecord,
};
use anyhow::{Context, Result};
use chrono::Utc;
use craft_installer::{AppManifest, CraftInstaller};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::config::{load_config, repair_mcp_servers, save_config};
use crate::flows::get_flow;
use crate::llm::{ProviderPurpose, build_provider};
use crate::mail::{MailMessage, format_mail_prompt, parse_inbox_messages};
use crate::paths::{resolve_data_dir, resolve_mock_craft_mcp};
use crate::roles::{MOCK_SUPPORTED_APPS, app_display_name, is_mock_supported, role_packs};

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
pub struct JobDetailDto {
    pub job: Job,
    pub steps: Vec<Step>,
    pub approvals: Vec<Approval>,
    pub tasks: Vec<TaskRecord>,
    pub snapshots: Vec<SnapshotRecord>,
    pub citations: Vec<String>,
}

pub struct AgentRuntime {
    paths: DataPaths,
    config: RwLock<AppConfig>,
    storage: Storage,
    mcp: RwLock<Arc<McpSupervisor>>,
    providers: Mutex<HashMap<String, Arc<dyn LlmProvider>>>,
}

impl AgentRuntime {
    pub fn open(data_dir_override: Option<PathBuf>) -> Result<Arc<Self>> {
        let root = resolve_data_dir(data_dir_override)?;
        let paths = DataPaths::from_root(root);
        paths.ensure_dirs()?;

        let cfg = load_config(&paths)?;
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir)?;
        let mcp = Arc::new(McpSupervisor::new(
            cfg.mcp.servers.clone(),
            Duration::from_secs(cfg.harness.mcp_call_timeout_secs),
            cfg.harness.max_active_tools,
        ));

        Ok(Arc::new(Self {
            paths,
            config: RwLock::new(cfg),
            storage,
            mcp: RwLock::new(mcp),
            providers: Mutex::new(HashMap::new()),
        }))
    }

    pub fn paths(&self) -> &DataPaths {
        &self.paths
    }

    pub fn storage(&self) -> &Storage {
        &self.storage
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
        let new_mcp = Arc::new(McpSupervisor::new(
            new_cfg.mcp.servers.clone(),
            Duration::from_secs(new_cfg.harness.mcp_call_timeout_secs),
            new_cfg.harness.max_active_tools,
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
        let flow = get_flow("pdf-grid-word").context("missing built-in pdf-grid-word flow")?;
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
        let flow = get_flow("mail-triage").context("missing built-in mail-triage flow")?;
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
        let short_title: String = text.lines().next().unwrap_or("Copilot Chat").chars().take(48).collect();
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
            servers: vec![
                "pdf".to_string(),
                "grid".to_string(),
                "word".to_string(),
                "mail".to_string(),
                "board".to_string(),
            ],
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

    pub async fn run(&self, job_id: &str) -> Result<Job> {
        let cfg = self.config_snapshot();
        let job = self.storage.get_job(job_id)?;
        let flow = job.flow_id.as_deref().and_then(get_flow);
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
        let flow = job.flow_id.as_deref().and_then(get_flow);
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
        Ok(JobDetailDto {
            job,
            steps,
            approvals,
            tasks,
            snapshots,
            citations,
        })
    }

    pub fn knowledge_index(&self, dir: &Path) -> Result<usize> {
        let kb = KnowledgeStore::new(self.storage.clone())?;
        Ok(kb.index_dir(dir)?)
    }

    pub fn knowledge_search(&self, query: &str, limit: usize) -> Result<Vec<KnowledgeHit>> {
        let kb = KnowledgeStore::new(self.storage.clone())?;
        Ok(kb.search(query, limit)?)
    }

    pub async fn list_apps(&self) -> Result<Vec<AppStatusDto>> {
        let cfg = self.config_snapshot();
        let installer = CraftInstaller::new(self.paths.apps_dir.clone());
        let registry = installer.load_registry().unwrap_or_default();
        let running: BTreeSet<String> = self.mcp_arc().running_servers().await.into_iter().collect();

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
            if let Some(mcp_cfg) = installer.resolve_mcp_command(app)? {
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
            self.update_config(|cfg| {
                cfg.mcp.servers.insert(
                    app.to_string(),
                    agent_types::McpServerConfig {
                        command: mock_cmd,
                        args: vec!["--app".to_string(), app.to_string()],
                        env: Default::default(),
                    },
                );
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
                agent_types::McpServerConfig {
                    command: bin.to_string_lossy().to_string(),
                    args: vec!["--app".to_string(), "mail".to_string()],
                    env: Default::default(),
                },
            );
        })
        .unwrap();

        let first = rt.check_inbox().await.unwrap();
        assert_eq!(first.len(), 2, "should create 2 jobs for msg-001 and msg-002");

        let second = rt.check_inbox().await.unwrap();
        assert_eq!(second.len(), 0, "second poll should deduplicate both messages");
    }
}
