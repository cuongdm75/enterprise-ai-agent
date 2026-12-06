use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
#[cfg(test)]
use std::process::Stdio;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use agent_flows::{
    FlowFormat, FlowStore, TriggerSpec, compile_graph, extract_triggers, flow_graph_from_job,
};
use agent_harness::policy::PolicyEngine;
use agent_harness::skills::{SkillStore, match_skills_for_prompt};
use agent_harness::swarm::{CreateSwarmRequest, SwarmEventSink, SwarmOrchestrator};
use agent_harness::{CreateJobRequest, Harness};
use agent_knowledge::{KnowledgeHit, KnowledgeStore};
use agent_llm::LlmProvider;
use agent_mcp::McpSupervisor;
use agent_mcp::auth::SecretResolver;
use agent_storage::{Storage, normalize_absolute_path, secrets};
use agent_types::{
    AgentRule, AgentTokenUsage, AppConfig, Approval, DataPaths, FlowDefinition, FlowGraph, Job,
    JobStatus, McpAuthKind, McpServerConfig, McpTransportKind, Message, MessageRole, OAuthConfig,
    PermissionTier, Role, SaveSkillInput, SkillDocument, SkillImprovementProposal, SnapshotRecord,
    StartSwarmInput, Step, SwarmDetailDto, SwarmRun, TaskRecord,
};
use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::{DateTime, Utc};
use craft_installer::{AppManifest, AppManifestEntry, ChecksumPolicy, CraftInstaller, ResolvedRelease};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::agent_rules::{
    default_agent_rules, delete_agent_rule, load_agent_rules, reset_agent_rules, save_agent_rules,
};
use crate::artifacts::{
    ArtifactDto, ArtifactPreviewDto, classify_artifact, collect_job_artifacts,
    read_artifact_preview as load_artifact_preview, reveal_in_file_manager,
};
use crate::config::{
    effective_workspaces_dir, load_config, repair_mcp_servers_with_policy, save_config,
};
use crate::flows::get_flow;
use crate::intent::{route_chat_servers, route_chat_servers_with_input};
use crate::llm::{
    ProviderPurpose, VisionStatusDto, build_model_pool, build_provider, build_vision_provider,
    check_vision_status, purpose_for_flow,
};
use crate::mail::{MailMessage, format_mail_prompt, parse_inbox_messages};
use crate::paths::resolve_data_dir;
#[cfg(test)]
use crate::paths::resolve_mock_craft_mcp;
use crate::role_templates::{role_slug, tag_slug, templates_for_role};
use crate::roles::{CRAFT_APPS, app_call_timeout_secs, app_display_name, role_packs};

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
}

#[allow(dead_code)]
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
    #[allow(dead_code)]
    demo_processes: Mutex<Vec<DemoChild>>,
    cron_last_fired: Mutex<HashMap<String, Instant>>,
    seen_trigger_files: Mutex<HashSet<String>>,
    latest_releases: RwLock<HashMap<String, ResolvedRelease>>,
}

use std::collections::HashSet;

impl AgentRuntime {
    pub fn open(data_dir_override: Option<PathBuf>) -> Result<Arc<Self>> {
        let root = resolve_data_dir(data_dir_override)?;
        let paths = DataPaths::from_root(root);
        paths.ensure_dirs()?;

        let cfg = load_config(&paths)?;
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir)?;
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
            latest_releases: RwLock::new(HashMap::new()),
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
        let (new_cfg, llm_changed) = {
            let mut guard = self.config.write().expect("config lock poisoned");
            let prev_llm = (
                guard.llm.provider.clone(),
                guard.llm.base_url.clone(),
                guard.llm.model.clone(),
                guard.llm.timeout_secs,
                guard.llm.models.clone(),
                guard.harness.vision_model.clone(),
            );
            f(&mut guard);
            let ws_dir = effective_workspaces_dir(&self.paths, &guard);
            let allowed_dirs = guard.policy.allowed_read_dirs.clone();
            repair_mcp_servers_with_policy(
                &self.paths.apps_dir,
                &ws_dir,
                &allowed_dirs,
                &mut guard.mcp.servers,
            );
            let next_llm = (
                guard.llm.provider.clone(),
                guard.llm.base_url.clone(),
                guard.llm.model.clone(),
                guard.llm.timeout_secs,
                guard.llm.models.clone(),
                guard.harness.vision_model.clone(),
            );
            (guard.clone(), prev_llm != next_llm)
        };
        if llm_changed {
            self.providers
                .lock()
                .expect("providers lock poisoned")
                .clear();
        }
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

    fn load_rules_with_fallback(&self) -> Vec<AgentRule> {
        match load_agent_rules(&self.paths.root) {
            Ok(rules) => rules,
            Err(err) => {
                tracing::warn!(error = %err, "failed to load agent_rules.json; falling back to defaults");
                default_agent_rules()
            }
        }
    }

    fn harness_for(&self, cfg: &AppConfig, provider: Arc<dyn LlmProvider>) -> Result<Harness> {
        let kb = KnowledgeStore::new(self.storage.clone())?;
        let rules = self.load_rules_with_fallback();
        let pool = build_model_pool(cfg, Arc::clone(&provider));
        Ok(Harness::new(
            self.storage.clone(),
            kb,
            self.mcp_arc(),
            provider,
            self.paths.clone(),
            cfg,
        )
        .with_vision_llm(build_vision_provider(cfg))
        .with_model_pool(pool)
        .with_user_rules(rules))
    }

    pub async fn check_vision_status(&self) -> VisionStatusDto {
        let cfg = self.config_snapshot();
        check_vision_status(&cfg).await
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
        content.trim_start().starts_with("Verification failed")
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

    fn match_skills_for_inputs(
        &self,
        user_prompts: &[String],
        fallback_title: &str,
        flow: Option<&FlowDefinition>,
    ) -> Vec<SkillDocument> {
        let all_skills = match self.skill_store().list_skills() {
            Ok(skills) => skills,
            Err(err) => {
                tracing::warn!(error = %err, "failed to list skills; proceeding without active skills");
                return Vec::new();
            }
        };
        let latest = user_prompts
            .last()
            .map(String::as_str)
            .unwrap_or(fallback_title);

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
            return match_skills_for_prompt(&combined, &all_skills, &[], 3);
        }

        let mut matched = match_skills_for_prompt(latest, &all_skills, &[], 3);
        if user_prompts.len() > 1 && matched.len() < 3 {
            let earlier = user_prompts[..user_prompts.len() - 1].join("\n");
            for skill in match_skills_for_prompt(&earlier, &all_skills, &[], 3) {
                if !matched.iter().any(|s| s.id == skill.id) {
                    matched.push(skill);
                    if matched.len() >= 3 {
                        break;
                    }
                }
            }
        }
        matched
    }

    fn match_skills_for_job(&self, job: &Job, flow: Option<&FlowDefinition>) -> Vec<SkillDocument> {
        let prompts = Self::extract_real_user_prompts(job);
        self.match_skills_for_inputs(&prompts, &job.title, flow)
    }

    pub fn list_agent_rules(&self) -> Result<Vec<AgentRule>> {
        load_agent_rules(&self.paths.root)
    }

    pub fn save_agent_rules(&self, rules: &[AgentRule]) -> Result<()> {
        save_agent_rules(&self.paths.root, rules)
    }

    pub fn delete_agent_rule(&self, id: &str) -> Result<Vec<AgentRule>> {
        delete_agent_rule(&self.paths.root, id)
    }

    pub fn reset_agent_rules(&self) -> Result<Vec<AgentRule>> {
        reset_agent_rules(&self.paths.root)
    }

    // ---- Claude-Compatible Skills & Improvement Proposals ----

    pub fn list_skills(&self) -> Result<Vec<SkillDocument>> {
        self.skill_store().list_skills()
    }

    pub fn get_skill(&self, id: &str) -> Result<SkillDocument> {
        self.skill_store().get_skill(id)
    }

    pub fn save_skill(&self, input: SaveSkillInput) -> Result<SkillDocument> {
        self.skill_store().save_skill(input)
    }

    pub fn delete_skill(&self, id: &str) -> Result<()> {
        self.skill_store().delete_skill(id)
    }

    pub fn import_skill_file(&self, path: &Path) -> Result<SkillDocument> {
        self.skill_store().import_from_path(path)
    }

    pub fn reset_default_skills(&self) -> Result<Vec<SkillDocument>> {
        self.skill_store().reset_defaults()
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
        self.storage
            .update_skill_proposal_status(proposal_id, "applied")?;
        Ok(updated)
    }

    pub fn dismiss_skill_proposal(&self, proposal_id: &str) -> Result<()> {
        self.storage
            .update_skill_proposal_status(proposal_id, "dismissed")?;
        Ok(())
    }

    // ---- Multi-Agent Swarm Orchestration ----

    pub fn create_swarm_run(
        &self,
        input: StartSwarmInput,
        event_sink: Arc<dyn SwarmEventSink>,
        llm_override: Option<&str>,
    ) -> Result<(SwarmRun, Arc<SwarmOrchestrator>)> {
        self.paths.ensure_dirs()?;
        let cfg = self.config_snapshot();
        let ws_canon = self.new_job_workspace("swarm")?;
        let ws_str = ws_canon.to_string_lossy().to_string();

        let provider = build_provider(
            &cfg,
            ProviderPurpose::Chat {
                prompt: input.prompt.clone(),
            },
            llm_override,
        )?;
        let kb = KnowledgeStore::new(self.storage.clone())?;
        let user_rules = self.load_rules_with_fallback();

        let pool = build_model_pool(&cfg, Arc::clone(&provider));
        let orchestrator = Arc::new(
            SwarmOrchestrator::new(
                self.storage.clone(),
                kb,
                self.mcp_arc(),
                provider,
                self.paths.clone(),
                &cfg,
            )
            .with_vision_llm(build_vision_provider(&cfg))
            .with_model_pool(pool)
            .with_user_rules(user_rules)
            .with_event_sink(event_sink),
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

        let run = orchestrator.create_run(CreateSwarmRequest {
            prompt: effective_prompt,
            input_path,
            workspace: ws_str,
            max_rework_rounds: input.max_rework_rounds.unwrap_or(2),
            skill_hints: input.skill_hints.unwrap_or_default(),
            auto_apply_skill_improvements: input.auto_apply_skill_improvements.unwrap_or(false),
        })?;

        Ok((run, orchestrator))
    }

    pub fn list_swarm_runs(&self) -> Result<Vec<SwarmRun>> {
        Ok(self.storage.list_swarm_runs()?)
    }

    pub fn get_swarm_detail(&self, swarm_id: &str) -> Result<SwarmDetailDto> {
        Ok(self.storage.get_swarm_detail(swarm_id)?)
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
        let kb = KnowledgeStore::new(self.storage.clone())?;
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
        self.paths.ensure_dirs()?;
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

        let provider = build_provider(
            &cfg,
            ProviderPurpose::Flow1 {
                input_file: input_str.clone(),
                workspace: ws_str.clone(),
            },
            llm_override,
        )?;
        let user_prompt = format!(
            "Execute flow `{}` on input file `{}` and save outputs in workspace `{}`.",
            flow.name, input_str, ws_str
        );
        let skills = self.match_skills_for_inputs(
            std::slice::from_ref(&user_prompt),
            &flow.name,
            Some(&flow),
        );
        let harness = self.harness_for_with_skills(&cfg, Arc::clone(&provider), skills)?;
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

        self.paths.ensure_dirs()?;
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

        let provider = build_provider(&cfg, purpose, llm_override)?;
        let skills = self.match_skills_for_inputs(
            std::slice::from_ref(&user_prompt),
            &flow.name,
            Some(&flow),
        );
        let harness = self.harness_for_with_skills(&cfg, Arc::clone(&provider), skills)?;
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
        let user_prompt = format_mail_prompt(msg);
        let title = format!("[Mail] {}", msg.subject);
        let skills = self.match_skills_for_inputs(
            std::slice::from_ref(&user_prompt),
            &title,
            Some(&flow),
        );
        let harness = self.harness_for_with_skills(&cfg, Arc::clone(&provider), skills)?;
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

    pub fn chat_send(
        &self,
        text: &str,
        conversation_id: Option<&str>,
        input_path: Option<&Path>,
        llm_override: Option<&str>,
    ) -> Result<String> {
        self.paths.ensure_dirs()?;
        let cfg = self.config_snapshot();

        let provider = build_provider(
            &cfg,
            ProviderPurpose::Chat {
                prompt: text.to_string(),
            },
            llm_override,
        )?;

        if let Some(conv_id) = conversation_id {
            let mut job = self.storage.get_job(conv_id)?;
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
            let user_text = if let Some(ref inp) = input_str {
                if staged {
                    format!("{text}\n\n[Tệp đính kèm (đã chép vào workspace): {inp}]")
                } else {
                    format!("{text}\n\n[Tệp đính kèm: {inp}]")
                }
            } else {
                text.to_string()
            };
            messages.push(Message::user(user_text));

            let turn_servers = route_chat_servers_with_input(
                text,
                input_canon.as_deref(),
                &cfg.setup.roles,
                &cfg.mcp.servers,
            );
            let prev_servers: Vec<String> =
                serde_json::from_str(&job.active_servers_json).unwrap_or_default();
            let mut servers = turn_servers;
            for s in prev_servers {
                if servers.len() >= 8 {
                    break;
                }
                if !servers.contains(&s) {
                    servers.push(s);
                }
            }

            if let Some(inp) = input_str {
                job.input_path = Some(inp);
            }
            job.status = JobStatus::Queued;
            job.verify_attempts = 0;
            job.last_error = None;
            job.active_servers_json = serde_json::to_string(&servers)?;
            job.messages_json = serde_json::to_string(&messages)?;
            self.storage.update_job(&job)?;

            self.providers
                .lock()
                .expect("providers lock poisoned")
                .insert(job.id.clone(), provider);
            return Ok(job.id);
        }

        let ws_canon = self.new_job_workspace("chat")?;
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

        let servers = route_chat_servers_with_input(
            text,
            input_canon.as_deref(),
            &cfg.setup.roles,
            &cfg.mcp.servers,
        );
        let user_prompt = if let Some(ref inp) = input_str {
            if staged {
                format!("{text}\n\n[Tệp đính kèm (đã chép vào workspace): {inp}]")
            } else {
                format!("{text}\n\n[Tệp đính kèm: {inp}]")
            }
        } else {
            text.to_string()
        };
        let skills = self.match_skills_for_inputs(std::slice::from_ref(&user_prompt), &title, None);
        let harness = self.harness_for_with_skills(&cfg, Arc::clone(&provider), skills)?;

        let job = harness.create_job(CreateJobRequest {
            title,
            source: "chat".to_string(),
            flow: None,
            workspace: ws_str,
            input_path: input_str,
            tainted: false,
            servers,
            user_prompt,
        })?;

        self.providers
            .lock()
            .expect("providers lock poisoned")
            .insert(job.id.clone(), provider);
        Ok(job.id)
    }

    pub fn list_conversations(&self) -> Result<Vec<ConversationSummaryDto>> {
        let jobs = self.storage.list_chat_jobs()?;
        let mut out = Vec::with_capacity(jobs.len());
        for job in jobs {
            let messages: Vec<Message> =
                serde_json::from_str(&job.messages_json).unwrap_or_default();
            let visible: Vec<&Message> = messages
                .iter()
                .filter(|m| {
                    matches!(m.role, MessageRole::User | MessageRole::Assistant)
                        && !m.content.trim().is_empty()
                })
                .collect();
            let last_message = visible
                .last()
                .map(|m| m.content.chars().take(120).collect())
                .unwrap_or_default();
            out.push(ConversationSummaryDto {
                id: job.id,
                title: job.title,
                status: job.status.as_str().to_string(),
                workspace: job.workspace,
                input_path: job.input_path,
                message_count: visible.len(),
                last_message,
                created_at: job.created_at,
                updated_at: job.updated_at,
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
        self.providers
            .lock()
            .expect("providers lock poisoned")
            .remove(job_id);
        self.storage.delete_job(job_id)?;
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
            job.last_error = Some(err_msg.to_string());
            let _ = self.storage.update_job(&job);
        }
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
            None => match build_provider(&cfg, ProviderPurpose::ResumeFinish, None) {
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
        match harness.run_job(job_id, flow.as_ref()).await {
            Ok(j) => {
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
            None => match build_provider(&cfg, ProviderPurpose::ResumeFinish, llm_override) {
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
        match harness.approve_job(job_id, note, flow.as_ref()).await {
            Ok(j) => {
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
            None => match build_provider(&cfg, ProviderPurpose::ResumeFinish, None) {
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
        match harness.resume_job(job_id, flow.as_ref()).await {
            Ok(j) => {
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

    pub fn cancel(&self, job_id: &str) -> Result<Job> {
        let cfg = self.config_snapshot();
        let provider = build_provider(&cfg, ProviderPurpose::ResumeFinish, Some("scripted"))?;
        let harness = self.harness_for(&cfg, provider)?;
        let job = harness.cancel_job(job_id)?;
        self.remove_provider(job_id);
        Ok(job)
    }

    pub async fn retry_job(&self, job_id: &str) -> Result<Job> {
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
        } else if job.source == "chat" {
            ProviderPurpose::Chat {
                prompt: latest_prompt,
            }
        } else {
            ProviderPurpose::ResumeFinish
        };
        let provider = match build_provider(&cfg, purpose, None) {
            Ok(p) => p,
            Err(e) => {
                self.mark_job_failed_if_active(job_id, &e.to_string());
                return Err(e);
            }
        };
        let active_skills = self.match_skills_for_inputs(&prompts, &job.title, flow.as_ref());
        let harness = match self.harness_for_with_skills(&cfg, provider, active_skills) {
            Ok(h) => h,
            Err(e) => {
                self.mark_job_failed_if_active(job_id, &e.to_string());
                return Err(e);
            }
        };
        match harness.retry_job(job_id, flow.as_ref()).await {
            Ok(j) => {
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

    pub fn job_detail(&self, job_id: &str) -> Result<JobDetailDto> {
        let job = self.storage.get_job(job_id)?;
        let steps = self.storage.list_steps(job_id)?;
        let approvals = self.storage.list_approvals(job_id)?;
        let tasks = self.storage.list_tasks(job_id)?;
        let snapshots = self.storage.list_snapshots(job_id)?;
        let citations = read_citations_from_trace(&self.paths.traces_dir, job_id);
        let previews = read_previews_from_trace(&self.paths.traces_dir, job_id);
        let swarm_agents = self
            .storage
            .get_swarm_run_by_job(job_id)
            .ok()
            .flatten()
            .and_then(|run| self.storage.list_swarm_agents(&run.id).ok())
            .unwrap_or_default();
        let artifacts = collect_job_artifacts(&job, &snapshots, &previews, &swarm_agents);
        let total_tokens = job.token_in + job.token_out;
        let agent_tokens = self.job_agent_tokens(job_id, &job);
        let compaction_count = read_compaction_count_from_trace(&self.paths.traces_dir, job_id);
        Ok(JobDetailDto {
            job,
            steps,
            approvals,
            tasks,
            snapshots,
            citations,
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
        let previews = read_previews_from_trace(&self.paths.traces_dir, job_id);
        let swarm_agents = self
            .storage
            .get_swarm_run_by_job(job_id)
            .ok()
            .flatten()
            .and_then(|run| self.storage.list_swarm_agents(&run.id).ok())
            .unwrap_or_default();
        Ok(collect_job_artifacts(&job, &snapshots, &previews, &swarm_agents))
    }

    pub fn read_artifact_preview(&self, file_path: &Path) -> Result<ArtifactPreviewDto> {
        load_artifact_preview(file_path)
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
        self.paths.ensure_dirs()?;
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

        let provider = build_provider(
            &cfg,
            ProviderPurpose::Chat {
                prompt: prompt_text.clone(),
            },
            llm_override,
        )?;

        if let Some(conv_id) = conversation_id
            && let Ok(mut job) = self.storage.get_job(conv_id)
            && job.source == "chat"
        {
            let ws_canon = normalize_absolute_path(Path::new(&job.workspace))
                .unwrap_or_else(|_| PathBuf::from(&job.workspace));
            if canon_path.starts_with(&ws_canon) {
                let mut messages: Vec<Message> =
                    serde_json::from_str(&job.messages_json).unwrap_or_default();
                messages.push(Message::user(prompt_text.clone()));

                let mut servers: Vec<String> =
                    serde_json::from_str(&job.active_servers_json).unwrap_or_default();
                for s in route_chat_servers(&prompt_text, &cfg.setup.roles, &cfg.mcp.servers) {
                    if !servers.contains(&s) {
                        servers.push(s);
                    }
                }
                if let Some(srv) = artifact_server
                    && cfg.mcp.servers.contains_key(srv)
                    && !servers.contains(&srv.to_string())
                {
                    servers.push(srv.to_string());
                }

                job.input_path = Some(canon_str);
                job.status = JobStatus::Queued;
                job.verify_attempts = 0;
                job.last_error = None;
                job.active_servers_json = serde_json::to_string(&servers)?;
                job.messages_json = serde_json::to_string(&messages)?;
                self.storage.update_job(&job)?;

                self.providers
                    .lock()
                    .expect("providers lock poisoned")
                    .insert(job.id.clone(), provider);
                return Ok(job.id);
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

        let mut servers = route_chat_servers(&prompt_text, &cfg.setup.roles, &cfg.mcp.servers);
        if let Some(srv) = artifact_server
            && cfg.mcp.servers.contains_key(srv)
            && !servers.contains(&srv.to_string())
        {
            servers.push(srv.to_string());
        }

        let title = format!("Sửa {file_name}");
        let skills = self.match_skills_for_inputs(std::slice::from_ref(&prompt_text), &title, None);
        let harness = self.harness_for_with_skills(&cfg, Arc::clone(&provider), skills)?;
        let job = harness.create_job(CreateJobRequest {
            title,
            source: "chat".to_string(),
            flow: None,
            workspace: ws_str,
            input_path: Some(canon_str),
            tainted: false,
            servers,
            user_prompt: prompt_text,
        })?;

        self.providers
            .lock()
            .expect("providers lock poisoned")
            .insert(job.id.clone(), provider);
        Ok(job.id)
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
            if matches!(app, "deck" | "fig") {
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
            if let Some(secs) = app_call_timeout_secs(app)
                && mcp_cfg.call_timeout_secs.is_none()
            {
                mcp_cfg.call_timeout_secs = Some(secs);
            }
            self.update_config(|cfg| {
                cfg.mcp.servers.insert(app.to_string(), mcp_cfg);
            })?;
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
                    let mcp_args = craft_installer::default_artcraft_mcp_args(
                        app,
                        &resolved,
                        &ws_dir,
                        &ws_dir,
                    );
                    installer.register_local_binary(app, &resolved, mcp_args, None)?
                }
            };
            let entry = loaded_manifest.as_ref().and_then(|m| m.find_entry(app));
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
                    let mcp_args = craft_installer::default_artcraft_mcp_args(
                        app,
                        &resolved_bin,
                        &ws_dir,
                        &ws_dir,
                    );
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
                        if craft_installer::is_newer_version(&inst.version, &resolved.version) {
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
        self.update_config(|cfg| {
            cfg.mcp.servers.remove(app);
        })?;
        Ok(())
    }

    pub fn open_file_in_craft(&self, file_path: &Path) -> Result<String> {
        if !file_path.exists() {
            anyhow::bail!("Tệp không tồn tại: {}", file_path.display());
        }
        let ext = file_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();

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
            let candidate_bin: Option<PathBuf> = installer
                .load_registry()
                .ok()
                .and_then(|reg| reg.apps.get(app).map(|a| a.binary_path.clone()))
                .or_else(|| {
                    cfg.mcp
                        .servers
                        .get(app)
                        .filter(|s| !s.is_business)
                        .map(|s| PathBuf::from(&s.command))
                })
                .or_else(|| installer.discover_local_binary(app));

            if let Some(bin) = candidate_bin
                && let Some(gui_bin) = craft_installer::resolve_gui_sibling(&bin)
            {
                Command::new(&gui_bin).arg(file_path).spawn().with_context(|| {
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
                .arg(file_path)
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()?;
        }
        #[cfg(target_os = "macos")]
        {
            Command::new("open").arg(file_path).spawn()?;
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            Command::new("xdg-open").arg(file_path).spawn()?;
        }
        Ok("Hệ thống mặc định".to_string())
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
                if p.is_absolute() && p.is_file() {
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
            if p.is_absolute() && p.is_file() {
                return Some(p.to_path_buf());
            }
        }
    }
    None
}

pub fn stage_input_file_if_external(
    input_path: &Path,
    workspace: &Path,
    workspaces_root: &Path,
    cfg: &AppConfig,
    explicit_attachment: bool,
) -> Result<Option<PathBuf>> {
    if !input_path.is_file() {
        return Ok(None);
    }
    let canon_src = normalize_absolute_path(input_path)?;
    let canon_ws_root =
        normalize_absolute_path(workspaces_root).unwrap_or_else(|_| workspaces_root.to_path_buf());
    let canon_ws = normalize_absolute_path(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    if canon_src.starts_with(&canon_ws_root) || canon_src.starts_with(&canon_ws) {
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

fn read_citations_from_trace(traces_dir: &Path, job_id: &str) -> Vec<String> {
    let path = traces_dir.join(format!("{job_id}.jsonl"));
    let Ok(file) = fs::File::open(path) else {
        return Vec::new();
    };
    let reader = BufReader::new(file);
    for line in reader.lines() {
        let Ok(line) = line else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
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

fn read_previews_from_trace(traces_dir: &Path, job_id: &str) -> Vec<PreviewImageDto> {
    let path = traces_dir.join(format!("{job_id}.jsonl"));
    let Ok(file) = fs::File::open(path) else {
        return Vec::new();
    };
    let reader = BufReader::new(file);
    let mut latest: Vec<PreviewImageDto> = Vec::new();
    for line in reader.lines() {
        let Ok(line) = line else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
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
                if let Some(bytes) = read_bounded_preview_png(Path::new(png_p)) {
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

    #[tokio::test]
    async fn skills_crud_import_proposals_and_chat_skill_injection() {
        let tmp = TempDir::new().unwrap();
        let rt = AgentRuntime::open(Some(tmp.path().join("data"))).unwrap();
        rt.update_config(|cfg| {
            cfg.llm.provider = "scripted".to_string();
        })
        .unwrap();

        let defaults = rt.list_skills().unwrap();
        assert_eq!(defaults.len(), 5);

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
        })
        .unwrap();

        let sink = Arc::new(CountingSink(AtomicUsize::new(0)));
        let (run, orchestrator) = rt
            .create_swarm_run(
                StartSwarmInput {
                    prompt: "Lập báo giá và báo cáo điều hành [demo-rework]".to_string(),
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
}
