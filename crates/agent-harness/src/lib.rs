pub mod app_guides;
pub mod builtin;
pub mod context;
pub mod domain_verifier;
pub mod guard;
pub mod loop_detector;
pub mod policy;
pub mod skills;
pub mod swarm;
pub mod toolset;
pub mod trace;
pub mod verifier;
pub mod visual_verifier;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_knowledge::KnowledgeStore;
use agent_llm::{ChatRequest, ChatResponse, LlmError, LlmProvider};
use agent_mcp::{McpCallResult, McpError, McpImageContent, McpSupervisor};
use agent_storage::{Storage, StorageError, normalize_absolute_path};
use agent_types::{
    AgentRule, AppConfig, Approval, ApprovalDecision, DataPaths, FlowDefinition, HarnessConfig,
    Job, JobStatus, LlmModelProfile, Message, MessageRole, PermissionTier, SkillDocument, Step,
    ToolCall, ToolSpec,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::Utc;
use serde_json::{Value, json};
use thiserror::Error;
use uuid::Uuid;

use crate::loop_detector::{LoopAction, LoopDetector};
use crate::policy::{
    PolicyDecision, PolicyEngine, extract_and_validate_paths_for_tool,
};
use crate::trace::append_trace;
use crate::verifier::verify_files;
use crate::visual_verifier::verify_visual;

#[derive(Debug, Error)]
pub enum HarnessError {
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    #[error("knowledge error: {0}")]
    Knowledge(#[from] agent_knowledge::KnowledgeError),
    #[error("llm error: {0}")]
    Llm(#[from] LlmError),
    #[error("mcp error: {0}")]
    Mcp(#[from] McpError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("job `{0}` is not awaiting approval")]
    NotWaitingApproval(String),
    #[error("no pending approval found for job `{0}`")]
    MissingPendingApproval(String),
}

pub type Result<T> = std::result::Result<T, HarnessError>;

pub type ModelFactory = Arc<dyn Fn(&str) -> Option<Arc<dyn LlmProvider>> + Send + Sync>;

#[derive(Clone)]
pub struct ModelPoolEntry {
    pub profile: LlmModelProfile,
    pub provider: Arc<dyn LlmProvider>,
}

#[derive(Clone)]
pub struct ModelPool {
    default_provider: Arc<dyn LlmProvider>,
    entries: Vec<ModelPoolEntry>,
    factory: Option<ModelFactory>,
}

impl ModelPool {
    pub fn single(default_provider: Arc<dyn LlmProvider>) -> Self {
        Self {
            default_provider,
            entries: Vec::new(),
            factory: None,
        }
    }

    pub fn new(
        default_provider: Arc<dyn LlmProvider>,
        entries: Vec<ModelPoolEntry>,
        factory: Option<ModelFactory>,
    ) -> Self {
        Self {
            default_provider,
            entries,
            factory,
        }
    }

    pub fn default_provider(&self) -> Arc<dyn LlmProvider> {
        Arc::clone(&self.default_provider)
    }

    pub fn entries(&self) -> &[ModelPoolEntry] {
        &self.entries
    }

    pub fn vision_provider(&self) -> Option<Arc<dyn LlmProvider>> {
        self.entries
            .iter()
            .find(|e| e.profile.supports_vision || e.profile.role.eq_ignore_ascii_case("vision"))
            .map(|e| Arc::clone(&e.provider))
    }

    pub fn supports_vision(&self, model_name: &str) -> bool {
        let trimmed = model_name.trim();
        if let Some(entry) = self.entries.iter().find(|e| {
            e.profile.model.eq_ignore_ascii_case(trimmed)
                || e.profile.id.eq_ignore_ascii_case(trimmed)
                || e.provider.model_name().eq_ignore_ascii_case(trimmed)
        }) {
            return entry.profile.supports_vision
                || entry.profile.role.eq_ignore_ascii_case("vision");
        }
        agent_llm::infer_vision_support(trimmed)
    }

    pub fn resolve(&self, spec: &str) -> Option<(String, Arc<dyn LlmProvider>)> {
        let trimmed = spec.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("default")
            || trimmed.eq_ignore_ascii_case("auto")
        {
            return None;
        }

        // (1) Exact profile.id
        if let Some(entry) = self
            .entries
            .iter()
            .find(|e| e.profile.id.eq_ignore_ascii_case(trimmed))
        {
            return Some((
                entry.provider.model_name().to_string(),
                Arc::clone(&entry.provider),
            ));
        }

        // (2) Exact profile.model
        if let Some(entry) = self
            .entries
            .iter()
            .find(|e| e.profile.model.eq_ignore_ascii_case(trimmed))
        {
            return Some((
                entry.provider.model_name().to_string(),
                Arc::clone(&entry.provider),
            ));
        }

        // (3) Exact profile.role (vision, reasoning, fast, coding, etc.)
        if let Some(entry) = self
            .entries
            .iter()
            .find(|e| !e.profile.role.trim().is_empty() && e.profile.role.eq_ignore_ascii_case(trimmed))
        {
            return Some((
                entry.provider.model_name().to_string(),
                Arc::clone(&entry.provider),
            ));
        }

        // (4) Prefix then substring match on profile.model or profile.id
        let needle = trimmed.to_ascii_lowercase();
        if let Some(entry) = self.entries.iter().find(|e| {
            e.profile.model.to_ascii_lowercase().starts_with(&needle)
                || e.profile.id.to_ascii_lowercase().starts_with(&needle)
        }) {
            return Some((
                entry.provider.model_name().to_string(),
                Arc::clone(&entry.provider),
            ));
        }
        if let Some(entry) = self.entries.iter().find(|e| {
            e.profile.model.to_ascii_lowercase().contains(&needle)
                || e.profile.id.to_ascii_lowercase().contains(&needle)
        }) {
            return Some((
                entry.provider.model_name().to_string(),
                Arc::clone(&entry.provider),
            ));
        }

        // (5) Dynamic factory fallback
        if let Some(ref factory) = self.factory
            && let Some(provider) = factory(trimmed)
        {
            return Some((provider.model_name().to_string(), provider));
        }

        None
    }

    pub fn resolve_for_skills_and_hint(
        &self,
        skills: &[SkillDocument],
        task_model_hint: Option<&str>,
    ) -> (String, Arc<dyn LlmProvider>) {
        for skill in skills.iter().filter(|s| s.frontmatter.enabled) {
            if let Some(model_spec) = skill
                .frontmatter
                .model
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
                && let Some(resolved) = self.resolve(model_spec)
            {
                return resolved;
            }
        }

        if let Some(hint) = task_model_hint
            && let Some(resolved) = self.resolve(hint)
        {
            return resolved;
        }

        (
            self.default_provider.model_name().to_string(),
            Arc::clone(&self.default_provider),
        )
    }

    pub fn catalog_prompt(&self) -> String {
        if self.entries.is_empty() {
            let model = self.default_provider.model_name();
            let vision = if agent_llm::infer_vision_support(model) {
                "yes"
            } else {
                "no"
            };
            return format!("- **default** (`{model}`) | role: reasoning | vision: {vision}\n");
        }

        let mut out = String::new();
        for entry in self.entries.iter().take(agent_types::MAX_LLM_MODEL_PROFILES) {
            let p = &entry.profile;
            let vision = if p.supports_vision || p.role.eq_ignore_ascii_case("vision") {
                "yes"
            } else {
                "no"
            };
            let role = if p.role.trim().is_empty() {
                "general"
            } else {
                p.role.trim()
            };
            let strengths = p.strengths.trim();
            if strengths.is_empty() {
                out.push_str(&format!(
                    "- **{}** (`{}`) | role: {} | vision: {}\n",
                    p.id, p.model, role, vision
                ));
            } else {
                out.push_str(&format!(
                    "- **{}** (`{}`) | role: {} | vision: {} | strengths: {}\n",
                    p.id, p.model, role, vision, strengths
                ));
            }
        }
        out
    }
}

pub struct CreateJobRequest {
    pub title: String,
    pub source: String,
    pub flow: Option<FlowDefinition>,
    pub workspace: String,
    pub input_path: Option<String>,
    pub tainted: bool,
    pub servers: Vec<String>,
    pub user_prompt: String,
}

pub struct Harness {
    storage: Storage,
    knowledge: KnowledgeStore,
    mcp: Arc<McpSupervisor>,
    llm: Arc<dyn LlmProvider>,
    vision_llm: Option<Arc<dyn LlmProvider>>,
    model_pool: Option<Arc<ModelPool>>,
    paths: DataPaths,
    config: HarnessConfig,
    global_tool_tiers: std::collections::BTreeMap<String, PermissionTier>,
    business_servers: BTreeSet<String>,
    allow_external_read: bool,
    allowed_read_dirs: Vec<PathBuf>,
    user_rules: Vec<AgentRule>,
    active_skills: Vec<SkillDocument>,
}

impl Harness {
    pub fn new(
        storage: Storage,
        knowledge: KnowledgeStore,
        mcp: Arc<McpSupervisor>,
        llm: Arc<dyn LlmProvider>,
        paths: DataPaths,
        app_config: &AppConfig,
    ) -> Self {
        let business_servers = app_config
            .mcp
            .servers
            .iter()
            .filter(|(_, c)| c.is_business)
            .map(|(k, _)| k.clone())
            .collect();
        let allowed_read_dirs = app_config
            .policy
            .allowed_read_dirs
            .iter()
            .map(PathBuf::from)
            .collect();
        Self {
            storage,
            knowledge,
            mcp,
            llm,
            vision_llm: None,
            model_pool: None,
            paths,
            config: app_config.harness.clone(),
            global_tool_tiers: app_config.policy.tool_tiers.clone(),
            business_servers,
            allow_external_read: app_config.policy.allow_external_read,
            allowed_read_dirs,
            user_rules: Vec::new(),
            active_skills: Vec::new(),
        }
    }

    pub fn with_vision_llm(mut self, vision_llm: Option<Arc<dyn LlmProvider>>) -> Self {
        self.vision_llm = vision_llm;
        self
    }

    pub fn with_model_pool(mut self, pool: Arc<ModelPool>) -> Self {
        self.model_pool = Some(pool);
        self
    }

    pub fn with_user_rules(mut self, rules: Vec<AgentRule>) -> Self {
        self.user_rules = rules;
        self
    }

    pub fn with_active_skills(mut self, skills: Vec<SkillDocument>) -> Self {
        self.active_skills = skills;
        self
    }

    pub fn create_job(&self, req: CreateJobRequest) -> Result<Job> {
        self.paths.ensure_dirs()?;
        let ws_path = Path::new(&req.workspace);
        fs::create_dir_all(ws_path)?;
        let ws_canon = normalize_absolute_path(ws_path)?;
        let ws_str = ws_canon.to_string_lossy().to_string();

        let input_canon = req
            .input_path
            .as_deref()
            .map(|p| normalize_absolute_path(Path::new(p)))
            .transpose()?
            .map(|p| p.to_string_lossy().to_string());

        let job_id = Uuid::new_v4().to_string();
        let search_query = format!(
            "{} {} {}",
            req.title,
            req.flow
                .as_ref()
                .map(|f| f.description.as_str())
                .unwrap_or(""),
            req.user_prompt
        );
        let hits = self.knowledge.search(&search_query, 3)?;

        let mut citations = Vec::new();
        let mut kb_block = String::new();
        for h in &hits {
            let cit = h.citation();
            citations.push(cit.clone());
            kb_block.push_str(&format!("[Citation: {cit}]\n{}\n\n", h.content));
        }

        let mut system_prompt = build_artcraft_system_guide_for_servers(
            &ws_str,
            self.allow_external_read,
            &self.allowed_read_dirs,
            &req.servers,
        );
        if let Some(ref flow) = req.flow {
            system_prompt.push_str(&format!(
                "\nActive Flow: {} ({})\n",
                flow.name, flow.description
            ));
            for step in &flow.steps {
                system_prompt.push_str(&format!(
                    "- Step `{}` [server: {}]: {}",
                    step.id, step.server, step.description
                ));
                if let Some(ref exp) = step.expected_output {
                    let target = ws_canon.join(exp);
                    system_prompt.push_str(&format!(" -> save output as `{}`", target.display()));
                }
                system_prompt.push('\n');
            }
        }
        if !kb_block.is_empty() {
            let capped_kb = context::truncate_for_prompt(&kb_block, 6000);
            system_prompt.push_str("\n<knowledge>\n");
            system_prompt.push_str(&capped_kb);
            system_prompt.push_str("</knowledge>\n");
        }

        let user_content = if req.tainted {
            guard::wrap_untrusted(&req.user_prompt)
        } else {
            req.user_prompt
        };

        let messages = vec![Message::system(system_prompt), Message::user(user_content)];
        let now = Utc::now();
        let job = Job {
            id: job_id.clone(),
            title: req.title,
            source: req.source,
            flow_id: req.flow.as_ref().map(|f| f.id.clone()),
            workspace: ws_str,
            input_path: input_canon,
            status: JobStatus::Queued,
            tainted: req.tainted,
            messages_json: serde_json::to_string(&messages)?,
            active_servers_json: serde_json::to_string(&req.servers)?,
            step_count: 0,
            verify_attempts: 0,
            token_in: 0,
            token_out: 0,
            cost_usd: 0.0,
            last_error: None,
            created_at: now,
            updated_at: now,
        };

        self.storage.create_job(&job)?;
        append_trace(
            &self.paths.traces_dir,
            &job.id,
            "job_created",
            json!({
                "title": job.title,
                "flow_id": job.flow_id,
                "tainted": job.tainted,
                "knowledge_citations": citations,
            }),
        )?;

        Ok(job)
    }

    pub async fn run_job(&self, job_id: &str, flow: Option<&FlowDefinition>) -> Result<Job> {
        let mut job = self.storage.get_job(job_id)?;
        if matches!(
            job.status,
            JobStatus::Completed
                | JobStatus::Failed
                | JobStatus::Cancelled
                | JobStatus::Paused
                | JobStatus::RolledBack
                | JobStatus::WaitingApproval
        ) {
            return Ok(job);
        }

        if job.status == JobStatus::Queued {
            job.status = JobStatus::Executing;
            self.storage.update_job(&job)?;
        }

        let (effective_llm, pool_vision): (Arc<dyn LlmProvider>, Option<Arc<dyn LlmProvider>>) =
            if let Some(ref pool) = self.model_pool {
                (
                    pool.resolve_for_skills_and_hint(&self.active_skills, None).1,
                    pool.vision_provider(),
                )
            } else {
                (Arc::clone(&self.llm), None)
            };
        let effective_vision_llm: Option<&dyn LlmProvider> =
            self.vision_llm.as_deref().or(pool_vision.as_deref());

        let flow_tiers = flow.map(|f| f.tool_tiers.clone()).unwrap_or_default();

        let servers: Vec<String> = serde_json::from_str(&job.active_servers_json)?;
        let has_board = servers.iter().any(|s| s == "board");
        let mcp_servers: Vec<String> = servers
            .iter()
            .filter(|s| s.as_str() != "board")
            .cloned()
            .collect();
        let (mut all_mcp_tools, unavailable_servers) = if mcp_servers.is_empty() {
            (Vec::new(), Vec::new())
        } else if flow.is_none() {
            self.mcp.list_all_tools_lenient(&mcp_servers).await
        } else {
            (self.mcp.list_all_tools(&mcp_servers).await?, Vec::new())
        };
        let annotations = self.mcp.server_tool_annotations(&mcp_servers).await;
        let policy = PolicyEngine::with_business_servers(
            self.global_tool_tiers.clone(),
            flow_tiers,
            self.business_servers.clone(),
        )
        .with_read_policy(self.allow_external_read, self.allowed_read_dirs.clone())
        .with_tool_annotations(annotations);
        all_mcp_tools.retain(|t| policy.classify(&t.name) != PermissionTier::Disabled);

        let mut board_specs = if has_board {
            builtin::board_tool_specs()
        } else {
            Vec::new()
        };
        board_specs.retain(|t| policy.classify(&t.name) != PermissionTier::Disabled);

        let mut file_specs = builtin::file_tool_specs(self.config.max_file_chunk_bytes);
        file_specs.retain(|t| policy.classify(&t.name) != PermissionTier::Disabled);

        let total_cap = self
            .config
            .max_active_tools
            .min(agent_mcp::DEFAULT_MAX_ACTIVE_TOOLS);
        let mcp_cap = total_cap.saturating_sub(board_specs.len() + file_specs.len());
        let mut preferred: Vec<String> = flow
            .map(|f| f.tool_tiers.keys().cloned().collect())
            .unwrap_or_default();
        for sk in &self.active_skills {
            for pat in &sk.frontmatter.allowed_tools {
                if !preferred.contains(pat) {
                    preferred.push(pat.clone());
                }
            }
        }
        let selection = toolset::select_toolset(all_mcp_tools, &preferred, mcp_cap);

        let mut tools = toolset::prune_tool_schemas(selection.tools);
        for spec in toolset::prune_tool_schemas(
            board_specs
                .iter()
                .chain(file_specs.iter())
                .cloned()
                .collect(),
        ) {
            if tools.len() >= total_cap {
                break;
            }
            tools.push(spec);
        }
        let has_existing_scratch = self.paths.scratch_dir.join(&job.id).exists();
        if has_existing_scratch {
            ensure_scratch_tool_present(&mut tools);
        }

        append_trace(
            &self.paths.traces_dir,
            &job.id,
            "toolset_loaded",
            json!({
                "servers": servers,
                "active": tools.len(),
                "available": selection.available + board_specs.len() + file_specs.len(),
                "dropped": selection.dropped,
                "unavailable": unavailable_servers.iter().map(|(s, _)| s).collect::<Vec<_>>(),
                "cap": total_cap,
            }),
        )?;

        let server_instrs = self.mcp.server_instructions(&mcp_servers).await;

        let mut messages: Vec<Message> = serde_json::from_str(&job.messages_json)?;
        if let Some(sys) = messages
            .iter_mut()
            .find(|m| m.role == MessageRole::System)
        {
            refresh_active_tools_block_with_dropped(
                &mut sys.content,
                &tools,
                &selection.dropped,
                &unavailable_servers,
                &server_instrs,
                &servers,
            );
            refresh_user_rules_block(&mut sys.content, &self.user_rules, &servers);
            refresh_active_skills_block(&mut sys.content, &self.active_skills);
        }
        let mut loop_detector = LoopDetector::new(self.config.loop_repeat_threshold);
        if let Ok(prev_steps) = self.storage.list_steps(&job.id) {
            let start = prev_steps.len().saturating_sub(16);
            for st in &prev_steps[start..] {
                if let Some(ref tname) = st.tool_name {
                    let args_val = st
                        .args_json
                        .as_deref()
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                        .unwrap_or_else(|| json!({}));
                    let is_err = matches!(
                        st.status.as_str(),
                        "tool_error" | "mcp_error" | "sandbox_denied" | "policy_denied"
                    );
                    let is_ro = policy.classify_with_args(tname, &args_val)
                        == PermissionTier::ReadOnly;
                    let _ = loop_detector.record_with_tier(tname, &args_val, is_err, is_ro);
                }
            }
        }

        loop {
            let live = self.storage.get_job(&job.id)?;
            if matches!(live.status, JobStatus::Paused | JobStatus::Cancelled) {
                job.status = live.status;
                job.messages_json = serde_json::to_string(&messages)?;
                self.storage.update_job(&job)?;
                return Ok(job);
            }

            let _ = self
                .mcp
                .shutdown_idle(Duration::from_secs(self.config.mcp_idle_shutdown_secs))
                .await;

            // If resuming after approve_job or pause mid-multi-call turn, finish remaining
            // unresponded tool_calls before sending another LLM chat request.
            let pending_batch = trailing_unresponded_tool_calls(&messages);
            let tool_calls_to_run = if !pending_batch.is_empty() {
                pending_batch
            } else {
                if job.step_count as usize >= self.config.max_steps {
                    return self.fail_job(
                        job,
                        messages,
                        format!("Exceeded max_steps ({})", self.config.max_steps),
                    );
                }

                if let Err(budget_err) = context::check_token_budget(
                    job.token_in + job.token_out,
                    self.config.max_tokens_per_job,
                    &format!("job `{}`", job.id),
                ) {
                    return self.fail_job(job, messages, budget_err);
                }

                let ctx_mgr = context::ContextManager::new(
                    &self.config,
                    &self.paths.scratch_dir,
                    &job.id,
                    "job",
                );
                let compaction = ctx_mgr.prepare_messages(&mut messages, &tools);
                if compaction.compacted {
                    ensure_scratch_tool_present(&mut tools);
                    append_trace(
                        &self.paths.traces_dir,
                        &job.id,
                        "context_compacted",
                        serde_json::to_value(&compaction)?,
                    )?;
                }

                let (resp, vision_warning) = chat_with_image_fallback(
                    effective_llm.as_ref(),
                    effective_vision_llm,
                    &mut messages,
                    &tools,
                    Path::new(&job.workspace),
                )
                .await?;
                if let Some(ref warn_msg) = vision_warning {
                    append_trace(
                        &self.paths.traces_dir,
                        &job.id,
                        "vision_unsupported_warning",
                        json!({ "model": effective_llm.model_name(), "warning": warn_msg }),
                    )?;
                }

                let (d_in, d_out) = context::resolve_token_usage(
                    &ChatRequest {
                        messages: messages.clone(),
                        tools: tools.clone(),
                    },
                    &resp,
                );
                job.token_in += d_in;
                job.token_out += d_out;
                self.storage.add_job_tokens(&job.id, d_in, d_out)?;

                messages.push(Message::assistant(
                    resp.content.clone(),
                    resp.tool_calls.clone(),
                ));

                if resp.tool_calls.is_empty() {
                    job.status = JobStatus::Verifying;
                    self.storage.update_job(&job)?;

                    let touched_files: Vec<String> = self
                        .storage
                        .list_snapshots(&job.id)?
                        .into_iter()
                        .map(|s| s.file_path)
                        .collect();
                    let mut issues = verify_files(&touched_files);

                    // Fail closed if every executed tool call ended in an execution error and no output file exists.
                    let steps = self.storage.list_steps(&job.id)?;
                    let tool_steps: Vec<&Step> = steps
                        .iter()
                        .filter(|s| s.tool_name.is_some())
                        .collect();
                    let all_tools_failed = !tool_steps.is_empty()
                        && tool_steps.iter().all(|s| {
                            matches!(
                                s.status.as_str(),
                                "tool_error" | "mcp_error" | "error" | "failed"
                            )
                        });
                    let any_touched_exists = touched_files.iter().any(|p| Path::new(p).exists());
                    if all_tools_failed && !any_touched_exists {
                        let msg =
                            "All executed tool calls failed and no output files were produced"
                                .to_string();
                        job.status = JobStatus::Failed;
                        job.last_error = Some(msg.clone());
                        job.messages_json = serde_json::to_string(&messages)?;
                        self.storage.update_job(&job)?;
                        append_trace(
                            &self.paths.traces_dir,
                            &job.id,
                            "verification_failed",
                            json!({ "issues": [msg] }),
                        )?;
                        return Ok(job);
                    }

                    if self.config.enable_visual_verifier && !touched_files.is_empty() {
                        let effective_supports_vision = self
                            .model_pool
                            .as_ref()
                            .is_some_and(|p| p.supports_vision(effective_llm.model_name()));
                        let vision_opt = effective_vision_llm.or_else(|| {
                            if (self.config.vision_model.is_some() || effective_supports_vision)
                                && !effective_llm.model_name().starts_with("scripted")
                            {
                                Some(effective_llm.as_ref())
                            } else {
                                None
                            }
                        });
                        let vision_enabled = effective_vision_llm.is_some()
                            || self.config.vision_model.is_some()
                            || effective_supports_vision;
                        let vis = verify_visual(
                            Path::new(&job.workspace),
                            &touched_files,
                            vision_opt,
                            vision_enabled,
                        )
                        .await;
                        if !vis.previews.is_empty() {
                            append_trace(
                                &self.paths.traces_dir,
                                &job.id,
                                "visual_preview_rendered",
                                json!({ "previews": vis.previews }),
                            )?;
                        }
                        issues.extend(vis.issues);
                    }

                    if issues.is_empty() {
                        job.status = JobStatus::Completed;
                        job.messages_json = serde_json::to_string(&messages)?;
                        self.storage.update_job(&job)?;
                        append_trace(
                            &self.paths.traces_dir,
                            &job.id,
                            "job_completed",
                            json!({
                                "steps": job.step_count,
                                "token_in": job.token_in,
                                "token_out": job.token_out,
                            }),
                        )?;
                        return Ok(job);
                    }

                    let details: Vec<String> = issues
                        .iter()
                        .map(|i| format!("{}: {}", i.file_path, i.message))
                        .collect();

                    if job.verify_attempts as usize >= self.config.max_verify_retries {
                        let msg = format!(
                            "Verification failed after {} retries: {}",
                            self.config.max_verify_retries,
                            details.join("; ")
                        );
                        job.status = JobStatus::Failed;
                        job.last_error = Some(msg.clone());
                        job.messages_json = serde_json::to_string(&messages)?;
                        self.storage.update_job(&job)?;
                        append_trace(
                            &self.paths.traces_dir,
                            &job.id,
                            "verification_failed",
                            json!({ "issues": details }),
                        )?;
                        return Ok(job);
                    }

                    job.verify_attempts += 1;
                    job.status = JobStatus::Executing;
                    messages.push(Message::user(format!(
                        "Verification failed with the following issues:\n{}\nPlease fix them now.",
                        details.join("\n")
                    )));
                    job.messages_json = serde_json::to_string(&messages)?;
                    self.storage.update_job(&job)?;
                    append_trace(
                        &self.paths.traces_dir,
                        &job.id,
                        "verification_retry",
                        json!({ "attempt": job.verify_attempts, "issues": details }),
                    )?;
                    continue;
                }

                resp.tool_calls
            };

            for tc in &tool_calls_to_run {
                let live = self.storage.get_job(&job.id)?;
                if matches!(live.status, JobStatus::Paused | JobStatus::Cancelled) {
                    job.status = live.status;
                    job.messages_json = serde_json::to_string(&messages)?;
                    self.storage.update_job(&job)?;
                    return Ok(job);
                }

                if job.step_count as usize >= self.config.max_steps {
                    return self.fail_job(
                        job,
                        messages,
                        format!("Exceeded max_steps ({})", self.config.max_steps),
                    );
                }

                job.step_count += 1;
                let step_no = job.step_count;
                let step_id = Uuid::new_v4().to_string();
                let started = Instant::now();

                let eval = if tc.name == "scratch__read_chunk" {
                    let tier = policy.classify(&tc.name);
                    if tier == PermissionTier::Disabled {
                        Ok((
                            PolicyDecision::Denied {
                                reason: format!("Tool `{}` is Disabled by Policy Engine", tc.name),
                            },
                            tc.arguments.clone(),
                        ))
                    } else {
                        Ok((PolicyDecision::Allow, tc.arguments.clone()))
                    }
                } else {
                    policy.evaluate(
                        &tc.name,
                        &tc.arguments,
                        Path::new(&job.workspace),
                        job.input_path.as_deref().map(Path::new),
                        job.tainted,
                    )
                };

                let normalized_args = match eval {
                    Err(sandbox_err) => {
                        let latency = started.elapsed().as_millis() as i64;
                        self.storage.insert_step(&Step {
                            id: step_id,
                            job_id: job.id.clone(),
                            step_no,
                            phase: "executing".to_string(),
                            tool_name: Some(tc.name.clone()),
                            args_json: Some(tc.arguments.to_string()),
                            result_ref: Some(sandbox_err.clone()),
                            status: "sandbox_denied".to_string(),
                            latency_ms: latency,
                            created_at: Utc::now(),
                        })?;
                        append_trace(
                            &self.paths.traces_dir,
                            &job.id,
                            "sandbox_denied",
                            json!({ "step_no": step_no, "tool": tc.name, "error": sandbox_err }),
                        )?;
                        messages.push(Message::tool_result(
                            &tc.name,
                            tc.id.clone(),
                            format!("ERROR: {sandbox_err}"),
                        ));
                        if let LoopAction::Fail(reason) =
                            loop_detector.record_with_tier(&tc.name, &tc.arguments, true, false)
                        {
                            return self.fail_job(job, messages, reason);
                        }
                        continue;
                    }
                    Ok((PolicyDecision::Denied { reason }, _)) => {
                        let latency = started.elapsed().as_millis() as i64;
                        self.storage.insert_step(&Step {
                            id: step_id,
                            job_id: job.id.clone(),
                            step_no,
                            phase: "executing".to_string(),
                            tool_name: Some(tc.name.clone()),
                            args_json: Some(tc.arguments.to_string()),
                            result_ref: Some(reason.clone()),
                            status: "policy_denied".to_string(),
                            latency_ms: latency,
                            created_at: Utc::now(),
                        })?;
                        append_trace(
                            &self.paths.traces_dir,
                            &job.id,
                            "policy_denied",
                            json!({ "step_no": step_no, "tool": tc.name, "reason": reason }),
                        )?;
                        messages.push(Message::tool_result(
                            &tc.name,
                            tc.id.clone(),
                            format!("ERROR: {reason}"),
                        ));
                        if let LoopAction::Fail(reason) =
                            loop_detector.record_with_tier(&tc.name, &tc.arguments, true, false)
                        {
                            return self.fail_job(job, messages, reason);
                        }
                        continue;
                    }
                    Ok((
                        PolicyDecision::RequireApproval {
                            mut reason,
                            tainted_guard,
                        },
                        norm_args,
                    )) => {
                        let scan_text = collect_scannable_text(&messages, &norm_args);
                        let injection_hits = guard::detect_injection(&scan_text);
                        if !injection_hits.is_empty() {
                            reason.push_str(&format!(
                                " | ⚠ Nghi vấn prompt injection: {}",
                                injection_hits.join(", ")
                            ));
                            append_trace(
                                &self.paths.traces_dir,
                                &job.id,
                                "injection_suspected",
                                json!({
                                    "step_no": step_no,
                                    "tool": tc.name,
                                    "patterns": injection_hits,
                                }),
                            )?;
                        }
                        let latency = started.elapsed().as_millis() as i64;
                        let norm_json = norm_args.to_string();
                        self.storage.insert_step(&Step {
                            id: step_id.clone(),
                            job_id: job.id.clone(),
                            step_no,
                            phase: "waiting_approval".to_string(),
                            tool_name: Some(tc.name.clone()),
                            args_json: Some(norm_json.clone()),
                            result_ref: Some(reason.clone()),
                            status: "waiting_approval".to_string(),
                            latency_ms: latency,
                            created_at: Utc::now(),
                        })?;
                        self.storage.create_approval(&Approval {
                            id: Uuid::new_v4().to_string(),
                            job_id: job.id.clone(),
                            step_id,
                            tool_name: tc.name.clone(),
                            args_json: norm_json,
                            summary: reason.clone(),
                            decision: ApprovalDecision::Pending,
                            reviewer_note: None,
                            created_at: Utc::now(),
                            decided_at: None,
                        })?;

                        job.status = JobStatus::WaitingApproval;
                        job.messages_json = serde_json::to_string(&messages)?;
                        self.storage.update_job(&job)?;
                        append_trace(
                            &self.paths.traces_dir,
                            &job.id,
                            "approval_requested",
                            json!({
                                "step_no": step_no,
                                "tool": tc.name,
                                "tainted_guard": tainted_guard,
                                "reason": reason,
                            }),
                        )?;
                        return Ok(job);
                    }
                    Ok((PolicyDecision::SnapshotThenAllow { paths }, norm_args)) => {
                        for p in paths {
                            if !p.is_dir() {
                                self.storage.snapshot_file(&job.id, &p)?;
                            }
                        }
                        norm_args
                    }
                    Ok((PolicyDecision::Allow, norm_args)) => norm_args,
                };

                let call_res = dispatch_tool_call(
                    &self.storage,
                    &self.mcp,
                    &self.paths.scratch_dir,
                    &job.id,
                    self.config.max_file_chunk_bytes,
                    &tc.name,
                    &normalized_args,
                )
                .await;
                let latency = started.elapsed().as_millis() as i64;

                match call_res {
                    Ok(res) => {
                        let processed = process_tool_success(
                            &ToolOutputCtx {
                                scratch_dir: &self.paths.scratch_dir,
                                job_id: &job.id,
                                max_tool_result_bytes: self.config.max_tool_result_bytes,
                                business_servers: &self.business_servers,
                            },
                            &format!("step_{step_no}"),
                            &tc.name,
                            &normalized_args,
                            &res,
                        )?;
                        let mut result_for_llm = processed.text;
                        if processed.offloaded {
                            ensure_scratch_tool_present(&mut tools);
                        }
                        if processed.tainted {
                            job.tainted = true;
                            append_trace(
                                &self.paths.traces_dir,
                                &job.id,
                                "taint_marked",
                                json!({ "step_no": step_no, "tool": tc.name }),
                            )?;
                        }
                        let attached_images = route_tool_images(
                            &mut result_for_llm,
                            &res.images,
                            &tc.name,
                            Path::new(&job.workspace),
                            effective_vision_llm,
                            effective_llm.model_name(),
                            &job.title,
                        )
                        .await;

                        let is_read_only = policy.classify_with_args(&tc.name, &normalized_args)
                            == PermissionTier::ReadOnly;
                        let loop_action = loop_detector.record_with_tier(
                            &tc.name,
                            &normalized_args,
                            res.is_error,
                            is_read_only,
                        );
                        if let LoopAction::Warn(ref warn_msg) = loop_action {
                            result_for_llm.push_str(&format!("\n\n[System Warning: {warn_msg}]"));
                            append_trace(
                                &self.paths.traces_dir,
                                &job.id,
                                "loop_warning",
                                json!({ "step_no": step_no, "tool": tc.name, "warning": warn_msg }),
                            )?;
                        }

                        let status = if res.is_error { "tool_error" } else { "ok" };
                        self.storage.insert_step(&Step {
                            id: step_id,
                            job_id: job.id.clone(),
                            step_no,
                            phase: "executing".to_string(),
                            tool_name: Some(tc.name.clone()),
                            args_json: Some(normalized_args.to_string()),
                            result_ref: Some(result_for_llm.clone()),
                            status: status.to_string(),
                            latency_ms: latency,
                            created_at: Utc::now(),
                        })?;
                        append_trace(
                            &self.paths.traces_dir,
                            &job.id,
                            "tool_call",
                            json!({
                                "step_no": step_no,
                                "tool": tc.name,
                                "is_error": res.is_error,
                                "image_count": res.images.len(),
                                "latency_ms": latency,
                            }),
                        )?;

                        let mut tool_msg =
                            Message::tool_result(&tc.name, tc.id.clone(), result_for_llm);
                        if !attached_images.is_empty() {
                            tool_msg.images = attached_images;
                        }
                        messages.push(tool_msg);

                        if let LoopAction::Fail(reason) = loop_action {
                            return self.fail_job(job, messages, reason);
                        }
                    }
                    Err(err) => {
                        let err_msg = format!("MCP call failed: {err}");
                        self.storage.insert_step(&Step {
                            id: step_id,
                            job_id: job.id.clone(),
                            step_no,
                            phase: "executing".to_string(),
                            tool_name: Some(tc.name.clone()),
                            args_json: Some(normalized_args.to_string()),
                            result_ref: Some(err_msg.clone()),
                            status: "mcp_error".to_string(),
                            latency_ms: latency,
                            created_at: Utc::now(),
                        })?;
                        append_trace(
                            &self.paths.traces_dir,
                            &job.id,
                            "tool_error",
                            json!({
                                "step_no": step_no,
                                "tool": tc.name,
                                "error": err_msg,
                            }),
                        )?;
                        messages.push(Message::tool_result(&tc.name, tc.id.clone(), err_msg));

                        if let LoopAction::Fail(reason) = loop_detector.record_with_tier(
                            &tc.name,
                            &normalized_args,
                            true,
                            false,
                        ) {
                            return self.fail_job(job, messages, reason);
                        }
                    }
                }
            }

            job.messages_json = serde_json::to_string(&messages)?;
            self.storage.update_job(&job)?;
        }
    }

    pub async fn approve_job(
        &self,
        job_id: &str,
        note: Option<String>,
        flow: Option<&FlowDefinition>,
    ) -> Result<Job> {
        let mut job = self.storage.get_job(job_id)?;
        if job.status != JobStatus::WaitingApproval {
            return Err(HarnessError::NotWaitingApproval(job_id.to_string()));
        }
        let pending = self
            .storage
            .get_pending_approval(job_id)?
            .ok_or_else(|| HarnessError::MissingPendingApproval(job_id.to_string()))?;

        self.storage
            .decide_approval(&pending.id, ApprovalDecision::Approved, note)?;

        let mut messages: Vec<Message> = serde_json::from_str(&job.messages_json)?;
        if job.step_count as usize >= self.config.max_steps {
            return self.fail_job(
                job,
                messages,
                format!("Exceeded max_steps ({})", self.config.max_steps),
            );
        }
        if let Err(budget_err) = context::check_token_budget(
            job.token_in + job.token_out,
            self.config.max_tokens_per_job,
            &format!("job `{}`", job.id),
        ) {
            return self.fail_job(job, messages, budget_err);
        }
        let tc_id = find_pending_tool_call_id(&messages, &pending.tool_name);

        job.step_count += 1;
        let step_no = job.step_count;
        let step_id = Uuid::new_v4().to_string();
        let started = Instant::now();

        let args: Value = serde_json::from_str(&pending.args_json)?;
        let exec_args = match extract_and_validate_paths_for_tool(
            &pending.tool_name,
            &args,
            Path::new(&job.workspace),
            job.input_path.as_deref().map(Path::new),
            PermissionTier::ExternalSideEffect,
            self.allow_external_read,
            &self.allowed_read_dirs,
        ) {
            Ok((paths, norm)) => {
                for p in paths {
                    if !p.is_dir() {
                        self.storage.snapshot_file(&job.id, &p)?;
                    }
                }
                norm
            }
            Err(sandbox_err) => {
                // Fail closed: never execute unvalidated raw arguments on sandbox error.
                let latency = started.elapsed().as_millis() as i64;
                self.storage.insert_step(&Step {
                    id: step_id,
                    job_id: job.id.clone(),
                    step_no,
                    phase: "executing".to_string(),
                    tool_name: Some(pending.tool_name.clone()),
                    args_json: Some(pending.args_json.clone()),
                    result_ref: Some(sandbox_err.clone()),
                    status: "sandbox_denied".to_string(),
                    latency_ms: latency,
                    created_at: Utc::now(),
                })?;
                append_trace(
                    &self.paths.traces_dir,
                    &job.id,
                    "sandbox_denied",
                    json!({
                        "step_no": step_no,
                        "approval_id": pending.id,
                        "tool": pending.tool_name,
                        "error": sandbox_err,
                    }),
                )?;
                messages.push(Message::tool_result(
                    &pending.tool_name,
                    tc_id,
                    format!("ERROR: {sandbox_err}"),
                ));
                job.status = JobStatus::Executing;
                job.messages_json = serde_json::to_string(&messages)?;
                self.storage.update_job(&job)?;
                return self.run_job(job_id, flow).await;
            }
        };

        let res = dispatch_tool_call(
            &self.storage,
            &self.mcp,
            &self.paths.scratch_dir,
            &job.id,
            self.config.max_file_chunk_bytes,
            &pending.tool_name,
            &exec_args,
        )
        .await?;
        let latency = started.elapsed().as_millis() as i64;
        let _ = self
            .storage
            .set_task_status_for_job(&job.id, "proposed", "assigned")?;

        let processed = process_tool_success(
            &ToolOutputCtx {
                scratch_dir: &self.paths.scratch_dir,
                job_id: &job.id,
                max_tool_result_bytes: self.config.max_tool_result_bytes,
                business_servers: &self.business_servers,
            },
            &format!("step_{step_no}"),
            &pending.tool_name,
            &exec_args,
            &res,
        )?;
        let mut result_for_llm = processed.text;
        let (effective_llm, pool_vision): (Arc<dyn LlmProvider>, Option<Arc<dyn LlmProvider>>) =
            if let Some(ref pool) = self.model_pool {
                (
                    pool.resolve_for_skills_and_hint(&self.active_skills, None).1,
                    pool.vision_provider(),
                )
            } else {
                (Arc::clone(&self.llm), None)
            };
        let effective_vision_llm: Option<&dyn LlmProvider> =
            self.vision_llm.as_deref().or(pool_vision.as_deref());
        let attached_images = route_tool_images(
            &mut result_for_llm,
            &res.images,
            &pending.tool_name,
            Path::new(&job.workspace),
            effective_vision_llm,
            effective_llm.model_name(),
            &job.title,
        )
        .await;
        if processed.tainted {
            job.tainted = true;
            append_trace(
                &self.paths.traces_dir,
                &job.id,
                "taint_marked",
                json!({ "step_no": step_no, "tool": pending.tool_name }),
            )?;
        }

        let status = if res.is_error { "tool_error" } else { "ok" };
        self.storage.insert_step(&Step {
            id: step_id,
            job_id: job.id.clone(),
            step_no,
            phase: "executing".to_string(),
            tool_name: Some(pending.tool_name.clone()),
            args_json: Some(exec_args.to_string()),
            result_ref: Some(result_for_llm.clone()),
            status: status.to_string(),
            latency_ms: latency,
            created_at: Utc::now(),
        })?;

        let mut tool_msg = Message::tool_result(&pending.tool_name, tc_id, result_for_llm);
        if !attached_images.is_empty() {
            tool_msg.images = attached_images;
        }
        messages.push(tool_msg);

        job.status = JobStatus::Executing;
        job.messages_json = serde_json::to_string(&messages)?;
        self.storage.update_job(&job)?;
        append_trace(
            &self.paths.traces_dir,
            &job.id,
            "approval_executed",
            json!({
                "approval_id": pending.id,
                "step_no": step_no,
                "tool": pending.tool_name,
                "is_error": res.is_error,
            }),
        )?;

        self.run_job(job_id, flow).await
    }

    pub fn reject_job(&self, job_id: &str, note: Option<String>) -> Result<Job> {
        let job = self.storage.get_job(job_id)?;
        if job.status != JobStatus::WaitingApproval {
            return Err(HarnessError::NotWaitingApproval(job_id.to_string()));
        }
        if let Some(pending) = self.storage.get_pending_approval(job_id)? {
            self.storage
                .decide_approval(&pending.id, ApprovalDecision::Rejected, note)?;
        }
        self.storage.restore_job(job_id)?;
        let _ = self
            .storage
            .set_task_status_for_job(job_id, "proposed", "rejected")?;
        append_trace(
            &self.paths.traces_dir,
            job_id,
            "approval_rejected",
            json!({}),
        )?;
        Ok(self.storage.get_job(job_id)?)
    }

    pub fn rollback_job(&self, job_id: &str) -> Result<Vec<String>> {
        let restored = self.storage.restore_job(job_id)?;
        append_trace(
            &self.paths.traces_dir,
            job_id,
            "job_rolled_back",
            json!({ "restored_files": restored }),
        )?;
        Ok(restored)
    }

    pub fn pause_job(&self, job_id: &str) -> Result<Job> {
        let mut job = self.storage.get_job(job_id)?;
        if matches!(
            job.status,
            JobStatus::Queued | JobStatus::Planning | JobStatus::Executing | JobStatus::Verifying
        ) {
            job.status = JobStatus::Paused;
            self.storage.update_job(&job)?;
            append_trace(&self.paths.traces_dir, &job.id, "job_paused", json!({}))?;
        }
        Ok(job)
    }

    pub async fn resume_job(&self, job_id: &str, flow: Option<&FlowDefinition>) -> Result<Job> {
        let mut job = self.storage.get_job(job_id)?;
        if job.status == JobStatus::Paused {
            job.status = JobStatus::Executing;
            self.storage.update_job(&job)?;
            append_trace(&self.paths.traces_dir, &job.id, "job_resumed", json!({}))?;
        }
        self.run_job(job_id, flow).await
    }

    pub fn cancel_job(&self, job_id: &str) -> Result<Job> {
        let mut job = self.storage.get_job(job_id)?;
        if !matches!(
            job.status,
            JobStatus::Completed | JobStatus::RolledBack | JobStatus::Cancelled
        ) {
            if let Some(pending) = self.storage.get_pending_approval(job_id)? {
                self.storage.decide_approval(
                    &pending.id,
                    ApprovalDecision::Rejected,
                    Some("Cancelled by user".to_string()),
                )?;
            }
            job.status = JobStatus::Cancelled;
            self.storage.update_job(&job)?;
            let _ = self
                .storage
                .set_task_status_for_job(job_id, "proposed", "cancelled");
            append_trace(&self.paths.traces_dir, &job.id, "job_cancelled", json!({}))?;
        }
        Ok(job)
    }

    pub async fn retry_job(&self, job_id: &str, flow: Option<&FlowDefinition>) -> Result<Job> {
        let mut job = self.storage.get_job(job_id)?;
        if matches!(job.status, JobStatus::Failed | JobStatus::Cancelled) {
            job.status = JobStatus::Executing;
            job.last_error = None;
            job.step_count = 0;
            job.verify_attempts = 0;
            self.storage.update_job(&job)?;
            append_trace(&self.paths.traces_dir, &job.id, "job_retried", json!({}))?;
        }
        self.run_job(job_id, flow).await
    }

    fn fail_job(&self, mut job: Job, messages: Vec<Message>, reason: String) -> Result<Job> {
        job.status = JobStatus::Failed;
        job.last_error = Some(reason.clone());
        job.messages_json = serde_json::to_string(&messages)?;
        self.storage.update_job(&job)?;
        append_trace(
            &self.paths.traces_dir,
            &job.id,
            "job_failed",
            json!({ "reason": reason }),
        )?;
        Ok(job)
    }
}

pub(crate) struct ProcessedToolResult {
    pub text: String,
    pub offloaded: bool,
    pub tainted: bool,
}

pub(crate) async fn dispatch_tool_call(
    storage: &Storage,
    mcp: &McpSupervisor,
    scratch_dir: &Path,
    job_id: &str,
    max_file_chunk_bytes: usize,
    tool_name: &str,
    normalized_args: &Value,
) -> std::result::Result<McpCallResult, McpError> {
    if tool_name == "scratch__read_chunk" {
        Ok(
            match builtin::execute_scratch_tool(scratch_dir, job_id, tool_name, normalized_args) {
                Ok(text) => McpCallResult {
                    text,
                    structured: None,
                    is_error: false,
                    images: Vec::new(),
                },
                Err(msg) => McpCallResult {
                    text: msg,
                    structured: None,
                    is_error: true,
                    images: Vec::new(),
                },
            },
        )
    } else if tool_name.starts_with("file__") {
        Ok(
            match builtin::execute_file_tool(tool_name, normalized_args, max_file_chunk_bytes) {
                Ok(text) => McpCallResult {
                    text,
                    structured: None,
                    is_error: false,
                    images: Vec::new(),
                },
                Err(msg) => McpCallResult {
                    text: msg,
                    structured: None,
                    is_error: true,
                    images: Vec::new(),
                },
            },
        )
    } else if tool_name.starts_with("board__") {
        Ok(
            match builtin::execute_board_tool(storage, job_id, tool_name, normalized_args) {
                Ok(text) => McpCallResult {
                    text,
                    structured: None,
                    is_error: false,
                    images: Vec::new(),
                },
                Err(msg) => McpCallResult {
                    text: msg,
                    structured: None,
                    is_error: true,
                    images: Vec::new(),
                },
            },
        )
    } else {
        mcp.call_tool(tool_name, normalized_args.clone()).await
    }
}

pub(crate) struct ToolOutputCtx<'a> {
    pub scratch_dir: &'a Path,
    pub job_id: &'a str,
    pub max_tool_result_bytes: usize,
    pub business_servers: &'a BTreeSet<String>,
}

pub(crate) fn process_tool_success(
    ctx: &ToolOutputCtx<'_>,
    file_stem: &str,
    tool_name: &str,
    args: &Value,
    res: &McpCallResult,
) -> std::io::Result<ProcessedToolResult> {
    let (mut result_for_llm, offloaded) = context::offload_large_payload(
        ctx.scratch_dir,
        ctx.job_id,
        file_stem,
        &res.text,
        ctx.max_tool_result_bytes,
    )?;
    let mut tainted = false;
    if !res.is_error && guard::is_taint_source_with_args(tool_name, args, ctx.business_servers) {
        tainted = true;
        result_for_llm = guard::wrap_untrusted(&result_for_llm);
    }
    if !res.images.is_empty() && !result_for_llm.to_ascii_lowercase().contains("image") {
        let mimes: Vec<&str> = res.images.iter().map(|i| i.mime_type.as_str()).collect();
        result_for_llm.push_str(&format!(
            "\n[Returned {} image(s): {}]",
            res.images.len(),
            mimes.join(", ")
        ));
    }
    Ok(ProcessedToolResult {
        text: result_for_llm,
        offloaded,
        tainted,
    })
}

fn ensure_scratch_tool_present(tools: &mut Vec<ToolSpec>) {
    if !tools.iter().any(|t| t.name == "scratch__read_chunk") {
        let mut specs = toolset::prune_tool_schemas(builtin::scratch_tool_specs());
        tools.append(&mut specs);
    }
}

fn trailing_unresponded_tool_calls(messages: &[Message]) -> Vec<ToolCall> {
    let mut tool_results_after_last_assistant = 0usize;
    for m in messages.iter().rev() {
        match m.role {
            MessageRole::Tool => tool_results_after_last_assistant += 1,
            MessageRole::Assistant => {
                if tool_results_after_last_assistant < m.tool_calls.len() {
                    return m.tool_calls[tool_results_after_last_assistant..].to_vec();
                }
                return Vec::new();
            }
            MessageRole::User | MessageRole::System => return Vec::new(),
        }
    }
    Vec::new()
}

fn find_pending_tool_call_id(messages: &[Message], tool_name: &str) -> Option<String> {
    let mut tool_results_after = 0usize;
    for m in messages.iter().rev() {
        match m.role {
            MessageRole::Tool => tool_results_after += 1,
            MessageRole::Assistant => {
                if let Some(tc) = m.tool_calls.get(tool_results_after)
                    && tc.name == tool_name
                {
                    return tc.id.clone();
                }
                return m
                    .tool_calls
                    .iter()
                    .skip(tool_results_after)
                    .find(|tc| tc.name == tool_name)
                    .and_then(|tc| tc.id.clone());
            }
            MessageRole::User | MessageRole::System => return None,
        }
    }
    None
}

fn collect_scannable_text(messages: &[Message], tool_args: &Value) -> String {
    let mut out = String::new();
    for m in messages {
        if matches!(m.role, MessageRole::User | MessageRole::Tool) {
            out.push_str(&m.content);
            out.push('\n');
        }
    }
    out.push_str(&tool_args.to_string());
    out
}

pub fn build_artcraft_system_guide(
    workspace: &str,
    allow_external_read: bool,
    allowed_read_dirs: &[PathBuf],
) -> String {
    build_artcraft_system_guide_for_servers(workspace, allow_external_read, allowed_read_dirs, &[])
}

pub fn build_artcraft_system_guide_for_servers(
    workspace: &str,
    allow_external_read: bool,
    allowed_read_dirs: &[PathBuf],
    active_servers: &[String],
) -> String {
    let read_policy_note = if allow_external_read {
        if allowed_read_dirs.is_empty() {
            "External read policy: ENABLED (read-only access to user-chosen files outside workspace is permitted; writes remain strictly inside workspace).".to_string()
        } else {
            let dirs: Vec<String> = allowed_read_dirs
                .iter()
                .map(|d| d.display().to_string())
                .collect();
            format!(
                "External read policy: ENABLED for whitelisted directories [{}] (read-only; writes remain strictly inside workspace).",
                dirs.join(", ")
            )
        }
    } else if !allowed_read_dirs.is_empty() {
        let dirs: Vec<String> = allowed_read_dirs
            .iter()
            .map(|d| d.display().to_string())
            .collect();
        format!(
            "External read policy: WHITELISTED directories [{}] (read-only; writes remain strictly inside workspace).",
            dirs.join(", ")
        )
    } else {
        "External read policy: STRICT SANDBOX (only files inside workspace or explicitly attached input_path can be read; ask the user to attach a file or enable external read in Settings if needed).".to_string()
    };

    let ecosystem = app_guides::build_active_ecosystem_overview(active_servers);

    format!(
        "You are Enterprise AI Agent running inside a sandboxed workspace at `{workspace}`.\n\
        Follow instructions carefully and ONLY write or modify files inside `{workspace}`. ALWAYS pass explicit full paths inside `{workspace}` for output arguments (especially inside meta-commands like `execute`/`run_command`/`tool_call`/`batch`, where relative paths are not automatically rewritten).\n\
        {read_policy_note}\n\n\
        ## ArtCraft / Craft Suite Tool Ecosystem\n\
        You interact with desktop applications through MCP tools named `<server>__<tool>`:\n\
        {ecosystem}\n\n\
        Rules for using ArtCraft tools:\n\
        1. Always respond in the same language as the user (e.g. Vietnamese if the user writes in Vietnamese).\n\
        2. When the user asks to compose, generate, edit, or export a file (e.g. a Word document/report, spreadsheet, slide deck, PDF, CAD drawing, Figma design, SVG, or SRT), ALWAYS invoke the appropriate `<server>__<tool>` from `<active_tools>` below — never claim you cannot create files when a matching tool is active.\n\
        3. Follow `<server_instructions>` and `<app_playbooks>` closely. For example, with WordCraft (`word__*`), create/open a document (`word__new_document`), add content (`word__type_text` / `word__execute` / `word__insert_table`), and explicitly call `word__save_document` with a `.docx` path inside `{workspace}` before finishing; then report the exact saved file path.\n\
        4. Always save generated output files inside `{workspace}` and use exact output file names requested by the user or active flow steps.\n\
        5. If a requested Craft App tool is NOT listed in `<active_tools>` below (or is listed under unavailable servers), check whether a meta-tool (`word__list_commands`+`word__execute`, `grid__list_commands`+`grid__execute_command`, `deck__list_commands`+`deck__run_command`, `pdf__tool_search`+`pdf__tool_call`, `cad__command_line`, `fig__run_command`, `craft__craft_find_tools`+`craft__craft_call_tool`) exposes it; otherwise do NOT invent tool names — provide the requested content directly and explain which Craft App needs to be installed in **Craft Apps**.\n\
        6. When inspecting or reading large files inside `{workspace}` or allowed input paths, call `file__inspect` first to check size, binary status, line count, and preview, then paginate cleanly using `file__read_chunk` (`offset`/`max_bytes` or `start_line`/`max_lines`) instead of loading whole large files at once.\n"
    )
}

pub fn refresh_active_tools_block(
    system_content: &mut String,
    tools: &[ToolSpec],
    unavailable_servers: &[(String, String)],
    server_instructions: &[(String, String)],
) {
    let mut derived_servers = Vec::new();
    for t in tools {
        if let Some((srv, _)) = t.name.split_once("__") {
            let s = srv.to_string();
            if !derived_servers.contains(&s) {
                derived_servers.push(s);
            }
        }
    }
    refresh_active_tools_block_with_dropped(
        system_content,
        tools,
        &[],
        unavailable_servers,
        server_instructions,
        &derived_servers,
    );
}

pub fn refresh_active_tools_block_with_dropped(
    system_content: &mut String,
    tools: &[ToolSpec],
    dropped: &[String],
    unavailable_servers: &[(String, String)],
    server_instructions: &[(String, String)],
    active_servers: &[String],
) {
    const START_TAG: &str = "\n<active_tools>\n";
    const END_TAG: &str = "\n</active_tools>";
    if let Some(start_idx) = system_content.find(START_TAG) {
        if let Some(rel_end) = system_content[start_idx..].find(END_TAG) {
            let end_idx = start_idx + rel_end + END_TAG.len();
            system_content.replace_range(start_idx..end_idx, "");
        } else {
            system_content.truncate(start_idx);
        }
    }

    let mut block = String::from(START_TAG);
    if tools.is_empty() {
        block.push_str("No active MCP tools are currently loaded.\n");
    } else {
        let mut server_order: Vec<String> = Vec::new();
        for s in active_servers {
            let trimmed = s.trim();
            if !trimmed.is_empty() && !server_order.contains(&trimmed.to_string()) {
                server_order.push(trimmed.to_string());
            }
        }
        for t in tools {
            let srv = t
                .name
                .split_once("__")
                .map(|(s, _)| s)
                .unwrap_or("other")
                .to_string();
            if !server_order.contains(&srv) {
                server_order.push(srv);
            }
        }

        for srv in server_order {
            let matching: Vec<&ToolSpec> = tools
                .iter()
                .filter(|t| {
                    t.name
                        .split_once("__")
                        .map(|(s, _)| s == srv)
                        .unwrap_or(srv == "other")
                })
                .collect();
            if matching.is_empty() {
                continue;
            }
            block.push_str(&format!("\n### [{srv}]\n"));
            for t in matching {
                let req_vec: Vec<String> = t
                    .input_schema
                    .get("required")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();

                let opt_vec: Vec<String> = t
                    .input_schema
                    .get("properties")
                    .and_then(|v| v.as_object())
                    .map(|props| {
                        let mut keys: Vec<String> = props
                            .keys()
                            .filter(|k| !req_vec.contains(k))
                            .cloned()
                            .collect();
                        keys.sort();
                        keys.truncate(6);
                        keys
                    })
                    .unwrap_or_default();

                let req_str = req_vec.join(", ");
                let opt_suffix = if opt_vec.is_empty() {
                    String::new()
                } else {
                    format!(" [optional: {}]", opt_vec.join(", "))
                };

                // Tool descriptions are already passed via ChatRequest.tools schemas; keep system listing compact.
                if req_str.is_empty() {
                    block.push_str(&format!("- `{}`{}\n", t.name, opt_suffix));
                } else {
                    block.push_str(&format!(
                        "- `{}` (required: {}){}\n",
                        t.name, req_str, opt_suffix
                    ));
                }
            }
        }
    }

    if !dropped.is_empty() {
        let shown: Vec<&str> = dropped.iter().take(20).map(String::as_str).collect();
        let more = dropped.len().saturating_sub(shown.len());
        block.push_str(&format!(
            "\nDropped tools due to active tool cap ({}): {}{}\n",
            dropped.len(),
            shown.join(", "),
            if more > 0 {
                format!(" (+{more} more)")
            } else {
                String::new()
            }
        ));
    }

    if !server_instructions.is_empty() {
        block.push_str("\n<server_instructions>\n");
        for (srv, instr) in server_instructions {
            block.push_str(&format!("- `{srv}`: {instr}\n"));
        }
        block.push_str("</server_instructions>\n");
    }

    let compact_pdf = tools
        .iter()
        .any(|t| t.name == "pdf__tool_search" || t.name == "pdf__tool_call");
    let playbooks = app_guides::build_app_playbooks(active_servers, tools, compact_pdf);
    if !playbooks.trim().is_empty() {
        block.push_str("\n<app_playbooks>\n");
        block.push_str(&playbooks);
        block.push_str("\n</app_playbooks>\n");
    }

    if !unavailable_servers.is_empty() {
        block.push_str("\nUnavailable / Not installed Craft servers:\n");
        for (srv, reason) in unavailable_servers {
            block.push_str(&format!("- `{srv}`: {reason}\n"));
        }
    }
    block.push_str("</active_tools>");
    system_content.push_str(&block);
}

pub fn refresh_user_rules_block(
    system_content: &mut String,
    rules: &[AgentRule],
    active_servers: &[String],
) {
    const START_TAG: &str = "\n<user_rules>\n";
    const END_TAG: &str = "\n</user_rules>";
    if let Some(start_idx) = system_content.find(START_TAG) {
        if let Some(rel_end) = system_content[start_idx..].find(END_TAG) {
            let end_idx = start_idx + rel_end + END_TAG.len();
            system_content.replace_range(start_idx..end_idx, "");
        } else {
            system_content.truncate(start_idx);
        }
    }

    let mut sections = Vec::new();
    for r in rules {
        if !r.enabled || r.content.trim().is_empty() {
            continue;
        }
        let scope = r.scope.trim().to_ascii_lowercase();
        let matches = scope == "general"
            || active_servers
                .iter()
                .any(|s| s.eq_ignore_ascii_case(&scope));
        if matches {
            sections.push(format!("### {} [scope: {}]\n{}", r.name, r.scope, r.content.trim()));
        }
    }
    if sections.is_empty() {
        return;
    }

    let mut block = String::from(START_TAG);
    block.push_str("Follow these user-configured Enterprise Agent Rules strictly:\n");
    block.push_str(&sections.join("\n\n"));
    block.push_str(END_TAG);
    system_content.push_str(&block);
}

pub fn refresh_active_skills_block(system_content: &mut String, skills: &[SkillDocument]) {
    const START_TAG: &str = "\n<active_skills>\n";
    const END_TAG: &str = "\n</active_skills>";
    if let Some(start_idx) = system_content.find(START_TAG) {
        if let Some(rel_end) = system_content[start_idx..].find(END_TAG) {
            let end_idx = start_idx + rel_end + END_TAG.len();
            system_content.replace_range(start_idx..end_idx, "");
        } else {
            system_content.truncate(start_idx);
        }
    }

    let formatted = crate::skills::format_active_skills_prompt(skills);
    if formatted.trim().is_empty() {
        return;
    }

    let mut block = String::from(START_TAG);
    block.push_str("Follow these activated Anthropic Claude-compatible Enterprise Skills:\n\n");
    block.push_str(formatted.trim());
    block.push_str(END_TAG);
    system_content.push_str(&block);
}

pub(crate) fn save_tool_images_to_workspace(
    workspace: &Path,
    tool_name: &str,
    images: &[McpImageContent],
) -> Vec<PathBuf> {
    if images.is_empty() {
        return Vec::new();
    }
    let dir = workspace.join(".tool_images");
    if fs::create_dir_all(&dir).is_err() {
        return Vec::new();
    }
    let sanitized: String = tool_name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    let stamp = Utc::now().format("%Y%m%d_%H%M%S_%3f");
    let mut saved = Vec::new();
    for (idx, img) in images.iter().enumerate() {
        let Ok(bytes) = BASE64.decode(img.data.trim()) else {
            continue;
        };
        let ext = if img.mime_type.to_ascii_lowercase().contains("jpeg")
            || img.mime_type.to_ascii_lowercase().contains("jpg")
        {
            "jpg"
        } else if img.mime_type.to_ascii_lowercase().contains("webp") {
            "webp"
        } else {
            "png"
        };
        let out_path = dir.join(format!("{sanitized}_{stamp}_{idx}.{ext}"));
        if fs::write(&out_path, bytes).is_ok() {
            saved.push(out_path);
        }
    }
    saved
}

pub(crate) async fn analyze_images_with_vision(
    vision_llm: &dyn LlmProvider,
    tool_name: &str,
    images: &[McpImageContent],
    context_hint: &str,
) -> std::result::Result<String, String> {
    if images.is_empty() {
        return Ok(String::new());
    }
    let prompt = format!(
        "Analyze the attached image(s) produced by tool `{tool_name}`{}. \
        Extract all visible technical details faithfully: geometry, lines, shapes, dimensions, \
        coordinates/scale, text labels, tables, title block, and layout structure so a downstream agent can work from this description accurately.",
        if context_hint.trim().is_empty() {
            String::new()
        } else {
            format!(" for task `{}`", context_hint.trim())
        }
    );
    let image_data: Vec<String> = images.iter().map(|i| i.data.clone()).collect();
    let req = ChatRequest {
        messages: vec![Message::user_with_images(prompt, image_data)],
        tools: Vec::new(),
    };
    vision_llm
        .chat(req)
        .await
        .map(|r| r.content)
        .map_err(|e| e.to_string())
}

pub(crate) async fn route_tool_images(
    result_for_llm: &mut String,
    images: &[McpImageContent],
    tool_name: &str,
    workspace: &Path,
    vision_llm: Option<&dyn LlmProvider>,
    primary_model_name: &str,
    context_hint: &str,
) -> Vec<String> {
    if images.is_empty() {
        return Vec::new();
    }
    let saved = save_tool_images_to_workspace(workspace, tool_name, images);
    if !saved.is_empty() {
        let paths: Vec<String> = saved.iter().map(|p| p.to_string_lossy().to_string()).collect();
        result_for_llm.push_str(&format!(
            "\n[Saved image(s) to workspace: {}]",
            paths.join(", ")
        ));
    }
    if let Some(vllm) = vision_llm
        && !vllm.model_name().eq_ignore_ascii_case(primary_model_name)
        && !vllm.model_name().starts_with("scripted")
    {
        match analyze_images_with_vision(vllm, tool_name, images, context_hint).await {
            Ok(desc) => {
                result_for_llm.push_str(&format!(
                    "\n\n[Vision Analysis ({})]:\n{}",
                    vllm.model_name(),
                    desc
                ));
                return Vec::new();
            }
            Err(err) => {
                result_for_llm.push_str(&format!(
                    "\n\n[Vision Analysis Error ({})]: {}",
                    vllm.model_name(),
                    err
                ));
                if !agent_llm::infer_vision_support(primary_model_name) {
                    return Vec::new();
                }
            }
        }
    }
    images.iter().map(|i| i.data.clone()).collect()
}

pub(crate) async fn chat_with_image_fallback(
    llm: &dyn LlmProvider,
    vision_llm: Option<&dyn LlmProvider>,
    messages: &mut Vec<Message>,
    tools: &[ToolSpec],
    workspace: &Path,
) -> std::result::Result<(ChatResponse, Option<String>), LlmError> {
    let req = ChatRequest {
        messages: messages.clone(),
        tools: tools.to_vec(),
    };
    match llm.chat(req).await {
        Ok(resp) => Ok((resp, None)),
        Err(err) if agent_llm::is_image_unsupported_error(&err) => {
            let mut had_images = false;
            let mut routed_with_vision = false;
            for (idx, msg) in messages.iter_mut().enumerate() {
                if msg.images.is_empty() {
                    continue;
                }
                had_images = true;
                let imgs: Vec<McpImageContent> = msg
                    .images
                    .iter()
                    .map(|d| McpImageContent {
                        mime_type: "image/png".to_string(),
                        data: d.clone(),
                    })
                    .collect();
                let saved =
                    save_tool_images_to_workspace(workspace, &format!("msg_{idx}"), &imgs);
                if !saved.is_empty() {
                    let paths: Vec<String> =
                        saved.iter().map(|p| p.to_string_lossy().to_string()).collect();
                    msg.content.push_str(&format!(
                        "\n[Saved image(s) to workspace: {}]",
                        paths.join(", ")
                    ));
                }
                if let Some(vllm) = vision_llm
                    && !vllm.model_name().eq_ignore_ascii_case(llm.model_name())
                    && !vllm.model_name().starts_with("scripted")
                {
                    match analyze_images_with_vision(vllm, "tool_image", &imgs, "").await {
                        Ok(desc) => {
                            routed_with_vision = true;
                            msg.content.push_str(&format!(
                                "\n\n[Vision Analysis ({})]:\n{}",
                                vllm.model_name(),
                                desc
                            ));
                        }
                        Err(verr) => {
                            msg.content.push_str(&format!(
                                "\n\n[Vision Analysis Error ({})]: {}",
                                vllm.model_name(),
                                verr
                            ));
                        }
                    }
                }
                msg.images.clear();
            }

            if !had_images {
                return Err(err);
            }

            let warning = if routed_with_vision {
                None
            } else {
                let warn_msg = format!(
                    "⚠️ CẢNH BÁO VISION: Model chính `{}` không hỗ trợ đọc ảnh (Vision). Vui lòng vào Cài đặt -> Vision Model để cấu hình model hỗ trợ Vision (ví dụ: gemma4:31b trên Ollama Cloud) hoặc đổi model chính sang model hỗ trợ Vision.",
                    llm.model_name()
                );
                if let Some(last_msg) = messages.last_mut() {
                    last_msg.content.push_str(&format!("\n\n{warn_msg}"));
                }
                Some(warn_msg)
            };

            let retry_req = ChatRequest {
                messages: messages.clone(),
                tools: tools.to_vec(),
            };
            let resp = llm.chat(retry_req).await?;
            Ok((resp, warning))
        }
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artcraft_guide_and_active_tools_block_refresh_cleanly() {
        let mut guide = build_artcraft_system_guide("D:/ws/job1", true, &[]);
        assert!(guide.contains("WordCraft (`word__*`)"));
        assert!(guide.contains("External read policy: ENABLED"));

        let tools = vec![ToolSpec {
            name: "word__write_report".to_string(),
            description: "Write a Word report".to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["output", "title"]
            }),
        }];
        refresh_active_tools_block(
            &mut guide,
            &tools,
            &[("cad".into(), "not installed".into())],
            &[("word".into(), "Use word__new_document then word__type_text".into())],
        );
        assert!(guide.contains("\n<active_tools>\n"));
        assert!(guide.contains("word__write_report` (required: output, title)"));
        assert!(guide.contains("Use word__new_document then word__type_text"));
        assert!(guide.contains("`cad`: not installed"));

        // Refreshing again replaces rather than duplicating the block
        refresh_active_tools_block(&mut guide, &tools, &[], &[]);
        assert_eq!(guide.matches("\n<active_tools>\n").count(), 1);
        assert!(!guide.contains("`cad`: not installed"));
        assert!(!guide.contains("\n<server_instructions>\n"));

        let (fm, body) = crate::skills::parse_skill_markdown(
            "---\nname: test-skill\ndescription: Test skill\n---\nFollow step 1.",
            None,
        )
        .unwrap();
        let skill_doc = SkillDocument {
            id: "test-skill".to_string(),
            frontmatter: fm,
            body,
            raw_markdown: String::new(),
            file_path: "test-skill/SKILL.md".to_string(),
            source: "directory".to_string(),
            updated_at: Utc::now(),
        };
        refresh_active_skills_block(&mut guide, std::slice::from_ref(&skill_doc));
        assert_eq!(guide.matches("\n<active_skills>\n").count(), 1);
        assert!(guide.contains("## Skill: test-skill"));
        refresh_active_skills_block(&mut guide, &[skill_doc]);
        assert_eq!(guide.matches("\n<active_skills>\n").count(), 1);
        refresh_active_skills_block(&mut guide, &[]);
        assert!(!guide.contains("\n<active_skills>\n"));
    }

    #[test]
    fn refresh_active_tools_block_with_dropped_groups_and_includes_playbooks() {
        let mut guide = build_artcraft_system_guide("D:/ws/job1", false, &[]);
        let tools = vec![
            ToolSpec {
                name: "pdf__doc_open".to_string(),
                description: "Open PDF".to_string(),
                input_schema: json!({
                    "type": "object",
                    "required": ["path"],
                    "properties": {
                        "path": { "type": "string" },
                        "password": { "type": "string" }
                    }
                }),
            },
            ToolSpec {
                name: "pdf__tool_search".to_string(),
                description: "Search PDF tools".to_string(),
                input_schema: json!({ "type": "object" }),
            },
            ToolSpec {
                name: "word__save_document".to_string(),
                description: "Save Word doc".to_string(),
                input_schema: json!({
                    "type": "object",
                    "properties": { "path": { "type": "string" }, "doc": { "type": "string" } }
                }),
            },
        ];
        refresh_active_tools_block_with_dropped(
            &mut guide,
            &tools,
            &["word__parity".to_string()],
            &[],
            &[],
            &["pdf".to_string(), "word".to_string()],
        );
        assert!(guide.contains("### [pdf]"));
        assert!(guide.contains("### [word]"));
        assert!(guide.contains("[optional: password]"));
        assert!(guide.contains("[optional: doc, path]"));
        assert!(guide.contains("Dropped tools due to active tool cap (1): word__parity"));
        assert!(guide.contains("<app_playbooks>"));
        assert!(guide.contains("pdf__tool_search"));
        assert!(guide.contains("word__save_document"));
    }

    #[test]
    fn trailing_unresponded_and_pending_tool_call_id_work_for_multi_call_turns() {
        let messages = vec![
            Message::user("do two things"),
            Message::assistant(
                "",
                vec![
                    ToolCall {
                        id: Some("call_1".into()),
                        name: "word__get_text".into(),
                        arguments: json!({}),
                    },
                    ToolCall {
                        id: Some("call_2".into()),
                        name: "mail__send".into(),
                        arguments: json!({"to":"a@b.com","subject":"s","body":"b"}),
                    },
                    ToolCall {
                        id: Some("call_3".into()),
                        name: "board__create_task".into(),
                        arguments: json!({"title":"t","assignee":"a","summary":"s"}),
                    },
                ],
            ),
            Message::tool_result("word__get_text", Some("call_1".into()), "ok"),
        ];

        assert_eq!(
            find_pending_tool_call_id(&messages, "mail__send"),
            Some("call_2".to_string())
        );
        let rem = trailing_unresponded_tool_calls(&messages);
        assert_eq!(rem.len(), 2);
        assert_eq!(rem[0].id.as_deref(), Some("call_2"));
        assert_eq!(rem[1].id.as_deref(), Some("call_3"));
    }

    #[tokio::test]
    async fn max_steps_enforced_mid_turn_and_retry_resets_step_count() {
        use agent_llm::{ChatResponse, ScriptedProvider, TokenUsage};

        let tmp = tempfile::TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let kb = KnowledgeStore::new(storage.clone()).unwrap();
        let mcp = Arc::new(McpSupervisor::new(
            std::collections::BTreeMap::new(),
            Duration::from_secs(5),
            40,
        ));
        let mut cfg = AppConfig::default();
        cfg.harness.max_steps = 2;

        let llm = Arc::new(ScriptedProvider::new(vec![
            ChatResponse {
                content: "Three board calls".into(),
                tool_calls: vec![
                    ToolCall {
                        id: Some("t1".into()),
                        name: "board__create_task".into(),
                        arguments: json!({"title":"A","assignee":"X","summary":"S1"}),
                    },
                    ToolCall {
                        id: Some("t2".into()),
                        name: "board__create_task".into(),
                        arguments: json!({"title":"B","assignee":"X","summary":"S2"}),
                    },
                    ToolCall {
                        id: Some("t3".into()),
                        name: "board__create_task".into(),
                        arguments: json!({"title":"C","assignee":"X","summary":"S3"}),
                    },
                ],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Finishing on retry".into(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ]));

        let harness = Harness::new(storage.clone(), kb, mcp, llm, paths, &cfg);
        let job = harness
            .create_job(CreateJobRequest {
                title: "Max steps & retry".into(),
                source: "test".into(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: vec!["board".into()],
                user_prompt: "Run".into(),
            })
            .unwrap();

        let failed = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(failed.status, JobStatus::Failed);
        assert_eq!(failed.step_count, 2);
        assert!(failed.last_error.unwrap_or_default().contains("Exceeded max_steps"));

        let retried = harness.retry_job(&job.id, None).await.unwrap();
        assert_eq!(retried.status, JobStatus::Completed);
        assert_eq!(retried.step_count, 1);
    }

    #[tokio::test]
    async fn approve_job_fails_closed_on_sandbox_violation_and_completes_remaining_calls() {
        use agent_llm::{ChatResponse, ScriptedProvider, TokenUsage};

        let tmp = tempfile::TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let kb = KnowledgeStore::new(storage.clone()).unwrap();
        let mcp = Arc::new(McpSupervisor::new(
            std::collections::BTreeMap::new(),
            Duration::from_secs(5),
            40,
        ));
        let mut cfg = AppConfig::default();
        cfg.policy
            .tool_tiers
            .insert("board__create_task".into(), PermissionTier::ExternalSideEffect);

        let llm = Arc::new(ScriptedProvider::new(vec![
            ChatResponse {
                content: "Two calls".into(),
                tool_calls: vec![
                    ToolCall {
                        id: Some("c1".into()),
                        name: "board__create_task".into(),
                        arguments: json!({"title":"T1","assignee":"A","summary":"S1"}),
                    },
                    ToolCall {
                        id: Some("c2".into()),
                        name: "scratch__read_chunk".into(),
                        arguments: json!({"path":"missing.json"}),
                    },
                ],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Done".into(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ]));

        let harness = Harness::new(storage.clone(), kb, mcp, llm, paths, &cfg);
        let job = harness
            .create_job(CreateJobRequest {
                title: "Approve multi-call".into(),
                source: "test".into(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: vec!["board".into()],
                user_prompt: "Run".into(),
            })
            .unwrap();

        let waiting = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(waiting.status, JobStatus::WaitingApproval);

        let pending = storage.get_pending_approval(&job.id).unwrap().unwrap();
        let bad_args = json!({
            "title": "T1",
            "assignee": "A",
            "summary": "S1",
            "output": outside.join("escape.txt").to_string_lossy()
        })
        .to_string();
        assert!(extract_and_validate_paths_for_tool(
            &pending.tool_name,
            &serde_json::from_str::<Value>(&bad_args).unwrap(),
            &ws,
            None,
            PermissionTier::ExternalSideEffect,
            false,
            &[]
        ).is_err());

        let completed = harness.approve_job(&job.id, None, None).await.unwrap();
        assert_eq!(completed.status, JobStatus::Completed);

        let msgs: Vec<Message> = serde_json::from_str(&completed.messages_json).unwrap();
        let tool_ids: Vec<Option<String>> = msgs
            .iter()
            .filter(|m| m.role == MessageRole::Tool)
            .map(|m| m.tool_call_id.clone())
            .collect();
        assert_eq!(tool_ids, vec![Some("c1".to_string()), Some("c2".to_string())]);

        let steps = storage.list_steps(&job.id).unwrap();
        assert!(steps.iter().any(|s| s.tool_name.as_deref() == Some("board__create_task") && s.status == "ok"));
        assert!(steps.iter().any(|s| s.tool_name.as_deref() == Some("scratch__read_chunk")));
    }

    #[tokio::test]
    async fn run_job_dispatches_file_tools_tracks_tokens_and_enforces_budget() {
        use agent_llm::{ChatResponse, ScriptedProvider, TokenUsage};

        let tmp = tempfile::TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("sample.txt"), "Hello Vietnamese: Xin chào Việt Nam\nLine 2\n").unwrap();

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let kb = KnowledgeStore::new(storage.clone()).unwrap();
        let mcp = Arc::new(McpSupervisor::new(
            std::collections::BTreeMap::new(),
            Duration::from_secs(5),
            40,
        ));
        let mut cfg = AppConfig::default();
        cfg.harness.max_tokens_per_job = Some(3000);

        let llm = Arc::new(ScriptedProvider::new(vec![
            ChatResponse {
                content: "Inspecting file".into(),
                tool_calls: vec![ToolCall {
                    id: Some("f1".into()),
                    name: "file__inspect".into(),
                    arguments: json!({ "path": "sample.txt" }),
                }],
                usage: TokenUsage {
                    prompt_tokens: 0,
                    completion_tokens: 0,
                },
            },
            ChatResponse {
                content: "Reading chunk".into(),
                tool_calls: vec![ToolCall {
                    id: Some("f2".into()),
                    name: "file__read_chunk".into(),
                    arguments: json!({ "path": "sample.txt", "start_line": 1, "max_lines": 5 }),
                }],
                usage: TokenUsage {
                    prompt_tokens: 2000,
                    completion_tokens: 100,
                },
            },
        ]));

        let harness = Harness::new(storage.clone(), kb, mcp, llm, paths, &cfg);
        let job = harness
            .create_job(CreateJobRequest {
                title: "File tools + budget".into(),
                source: "test".into(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: vec![],
                user_prompt: "Inspect sample.txt".into(),
            })
            .unwrap();

        let sys_guide = build_artcraft_system_guide(&ws.to_string_lossy(), false, &[]);
        assert!(sys_guide.contains("file__inspect"));
        assert!(sys_guide.contains("file__read_chunk"));

        let res = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(res.status, JobStatus::Failed);
        assert!(res.last_error.unwrap_or_default().contains("Token budget exceeded"));
        assert!(res.token_in > 900);
        assert!(res.token_out >= 100);

        let steps = storage.list_steps(&job.id).unwrap();
        assert!(steps.iter().any(|s| s.tool_name.as_deref() == Some("file__inspect") && s.status == "ok"));
        assert!(steps.iter().any(|s| s.tool_name.as_deref() == Some("file__read_chunk") && s.status == "ok"));
    }

    #[test]
    fn create_job_searches_knowledge_with_user_prompt_and_compacts_active_tools() {
        use agent_llm::ScriptedProvider;
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let kb = KnowledgeStore::new(storage.clone()).unwrap();
        let kb_dir = tmp.path().join("kb");
        std::fs::create_dir_all(&kb_dir).unwrap();
        std::fs::write(
            kb_dir.join("qto.md"),
            "# Bóc tách khối lượng\nQuy trình bóc tách thép dầm sàn tầng 3 theo tiêu chuẩn ABC-991\n",
        )
        .unwrap();
        kb.index_dir(&kb_dir).unwrap();

        let mcp = Arc::new(McpSupervisor::new(
            std::collections::BTreeMap::new(),
            Duration::from_secs(5),
            40,
        ));
        let llm = Arc::new(ScriptedProvider::new(Vec::new()));
        let cfg = AppConfig::default();
        let harness = Harness::new(storage, kb, mcp, llm, paths, &cfg);

        // Title is generic, only user_prompt contains "ABC-991"
        let job = harness
            .create_job(CreateJobRequest {
                title: "Copilot Task".into(),
                source: "chat".into(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: vec!["word".into()],
                user_prompt: "Hãy kiểm tra tiêu chuẩn ABC-991 giúp tôi".into(),
            })
            .unwrap();

        let msgs: Vec<Message> = serde_json::from_str(&job.messages_json).unwrap();
        assert!(
            msgs[0].content.contains("ABC-991"),
            "expected knowledge hit from user_prompt in system prompt"
        );
        assert!(msgs[0].content.contains("WordCraft (`word__*`)** [configured]"));
        assert!(!msgs[0].content.contains("CADCraft (`cad__*`)"));
    }

    #[test]
    fn process_tool_success_wraps_taint_sources_and_annotates_images() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut biz = BTreeSet::new();
        biz.insert("jira".to_string());

        let res = McpCallResult {
            text: "Email body".to_string(),
            structured: None,
            is_error: false,
            images: vec![agent_mcp::McpImageContent {
                mime_type: "image/png".to_string(),
                data: "base64".to_string(),
            }],
        };

        let out_ctx = ToolOutputCtx {
            scratch_dir: tmp.path(),
            job_id: "j_taint",
            max_tool_result_bytes: 8192,
            business_servers: &biz,
        };
        let processed = process_tool_success(
            &out_ctx,
            "step_1",
            "mail__read_inbox",
            &json!({}),
            &res,
        )
        .unwrap();
        assert!(processed.tainted);
        assert!(processed.text.contains("<untrusted_data>"));
        assert!(processed.text.contains("Email body"));
        assert!(processed.text.contains("[Returned 1 image(s): image/png]"));

        let bridge_processed = process_tool_success(
            &out_ctx,
            "step_2",
            "craft__craft_call_tool",
            &json!({ "app": "mail", "tool": "read_inbox", "args": {} }),
            &res,
        )
        .unwrap();
        assert!(bridge_processed.tainted);
        assert!(bridge_processed.text.contains("<untrusted_data>"));
    }

    #[tokio::test]
    async fn fails_closed_when_all_tool_calls_error_and_no_outputs_exist() {
        use agent_llm::{ChatResponse, ScriptedProvider, TokenUsage};
        use agent_types::ToolCall;

        let tmp = tempfile::TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let kb = KnowledgeStore::new(storage.clone()).unwrap();
        let mcp = Arc::new(McpSupervisor::new(
            std::collections::BTreeMap::new(),
            Duration::from_secs(5),
            40,
        ));
        let cfg = AppConfig::default();

        let llm = Arc::new(ScriptedProvider::new(vec![
            ChatResponse {
                content: "Calling unknown tool".into(),
                tool_calls: vec![ToolCall {
                    id: Some("bad1".into()),
                    name: "word__nonexistent_tool".into(),
                    arguments: json!({}),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Done anyway".into(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ]));

        let harness = Harness::new(storage, kb, mcp, llm, paths, &cfg);
        let job = harness
            .create_job(CreateJobRequest {
                title: "All tools failed".into(),
                source: "test".into(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: vec!["word".into()],
                user_prompt: "Run".into(),
            })
            .unwrap();

        let res = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(res.status, JobStatus::Failed);
        assert!(
            res.last_error
                .unwrap_or_default()
                .contains("All executed tool calls failed")
        );
    }

    #[test]
    fn model_pool_resolve_and_priority_rules() {
        use agent_llm::{ChatRequest, ChatResponse, TokenUsage};
        use agent_types::SkillFrontmatter;
        use std::future::Future;
        use std::pin::Pin;

        struct NamedMockProvider(&'static str);

        impl LlmProvider for NamedMockProvider {
            fn model_name(&self) -> &str {
                self.0
            }

            fn chat<'life0, 'async_trait>(
                &'life0 self,
                _req: ChatRequest,
            ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move {
                    Ok(ChatResponse {
                        content: String::new(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage::default(),
                    })
                })
            }
        }

        let primary: Arc<dyn LlmProvider> = Arc::new(NamedMockProvider("gpt-oss:120b"));
        let vision: Arc<dyn LlmProvider> = Arc::new(NamedMockProvider("gemma4:31b"));
        let fast: Arc<dyn LlmProvider> = Arc::new(NamedMockProvider("qwen2.5:7b"));

        let entries = vec![
            ModelPoolEntry {
                profile: LlmModelProfile {
                    id: "primary".into(),
                    label: "Primary".into(),
                    model: "gpt-oss:120b".into(),
                    provider: None,
                    base_url: None,
                    role: "reasoning".into(),
                    strengths: "Deep reasoning and planning".into(),
                    supports_vision: false,
                },
                provider: Arc::clone(&primary),
            },
            ModelPoolEntry {
                profile: LlmModelProfile {
                    id: "vis-slot".into(),
                    label: "Vision".into(),
                    model: "gemma4:31b".into(),
                    provider: None,
                    base_url: None,
                    role: "vision".into(),
                    strengths: "Image and PDF inspection".into(),
                    supports_vision: true,
                },
                provider: Arc::clone(&vision),
            },
            ModelPoolEntry {
                profile: LlmModelProfile {
                    id: "fast-slot".into(),
                    label: "Fast".into(),
                    model: "qwen2.5:7b".into(),
                    provider: None,
                    base_url: None,
                    role: "fast".into(),
                    strengths: "Quick formatting".into(),
                    supports_vision: false,
                },
                provider: Arc::clone(&fast),
            },
        ];

        let factory: ModelFactory = Arc::new(|spec: &str| {
            if spec == "deepseek-r1:14b" {
                Some(Arc::new(NamedMockProvider("deepseek-r1:14b")))
            } else {
                None
            }
        });

        let pool = ModelPool::new(Arc::clone(&primary), entries, Some(factory));

        // Empty / default / auto return None
        assert!(pool.resolve("").is_none());
        assert!(pool.resolve("   ").is_none());
        assert!(pool.resolve("default").is_none());
        assert!(pool.resolve("AUTO").is_none());

        // (1) Exact id (case-insensitive)
        assert_eq!(pool.resolve("VIS-SLOT").unwrap().0, "gemma4:31b");
        // (2) Exact model
        assert_eq!(pool.resolve("qwen2.5:7b").unwrap().0, "qwen2.5:7b");
        // (3) Exact role
        assert_eq!(pool.resolve("vision").unwrap().0, "gemma4:31b");
        assert_eq!(pool.resolve("reasoning").unwrap().0, "gpt-oss:120b");
        assert_eq!(pool.resolve("fast").unwrap().0, "qwen2.5:7b");
        // (4) Prefix / substring match
        assert_eq!(pool.resolve("gemma").unwrap().0, "gemma4:31b");
        assert_eq!(pool.resolve("gpt-oss").unwrap().0, "gpt-oss:120b");
        assert_eq!(pool.resolve("2.5:7b").unwrap().0, "qwen2.5:7b");
        // (5) Dynamic factory fallback
        assert_eq!(pool.resolve("deepseek-r1:14b").unwrap().0, "deepseek-r1:14b");
        assert!(pool.resolve("unknown-model").is_none());

        // vision_provider & supports_vision
        assert_eq!(pool.vision_provider().unwrap().model_name(), "gemma4:31b");
        assert!(pool.supports_vision("gemma4:31b"));
        assert!(!pool.supports_vision("gpt-oss:120b"));

        // catalog_prompt includes id, model, role, vision, strengths
        let catalog = pool.catalog_prompt();
        assert!(catalog.contains("vis-slot"));
        assert!(catalog.contains("gemma4:31b"));
        assert!(catalog.contains("vision: yes"));
        assert!(catalog.contains("vision: no"));

        // resolve_for_skills_and_hint priority:
        // Skill frontmatter.model overrides task_model_hint
        let skill_with_model = SkillDocument {
            id: "cad-vision".into(),
            frontmatter: SkillFrontmatter {
                name: "cad-vision".into(),
                description: "Read CAD drawings".into(),
                allowed_tools: vec![],
                tags: vec![],
                model: Some("gemma4:31b".into()),
                argument_hint: None,
                user_invocable: true,
                disable_model_invocation: false,
                version: "1.0.0".into(),
                enabled: true,
                extra: Default::default(),
            },
            body: String::new(),
            raw_markdown: String::new(),
            file_path: String::new(),
            source: "workspace".into(),
            updated_at: Utc::now(),
        };
        let (chosen, _) = pool.resolve_for_skills_and_hint(&[skill_with_model], Some("fast"));
        assert_eq!(chosen, "gemma4:31b");

        // task_model_hint overrides default primary model when no skill sets model
        let skill_no_model = SkillDocument {
            id: "plain".into(),
            frontmatter: SkillFrontmatter {
                name: "plain".into(),
                description: "Plain".into(),
                allowed_tools: vec![],
                tags: vec![],
                model: None,
                argument_hint: None,
                user_invocable: true,
                disable_model_invocation: false,
                version: "1.0.0".into(),
                enabled: true,
                extra: Default::default(),
            },
            body: String::new(),
            raw_markdown: String::new(),
            file_path: String::new(),
            source: "workspace".into(),
            updated_at: Utc::now(),
        };
        let (chosen_hint, _) = pool.resolve_for_skills_and_hint(&[skill_no_model], Some("fast"));
        assert_eq!(chosen_hint, "qwen2.5:7b");

        // Fallback to default primary model
        let (chosen_default, _) = pool.resolve_for_skills_and_hint(&[], None);
        assert_eq!(chosen_default, "gpt-oss:120b");
    }
}
