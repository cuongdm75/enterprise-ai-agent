pub mod app_guides;
pub mod builtin;
mod cad_qto;
pub mod cli_discovery;
pub use cli_discovery::discover_highest_semver_cli;
pub mod context;
pub use context::{
    EARLY_COMPACT_TRIGGER_RATIO_CAP, STATIC_DYNAMIC_BOUNDARY_MARKERS,
    effective_compact_trigger_ratio, extract_static_prompt_prefix, messages_static_prefix_hash,
    pre_compaction_warning_tokens, static_prompt_prefix_hash,
};
pub mod craft_session;
pub mod deliverable_gate;
pub mod doc_tools;
pub mod docx_template;
pub mod domain_verifier;
pub mod dxf_common;
pub mod electrical_dxf;
pub mod evaluator;
pub mod floorplan_dxf;
pub mod floorplan_solid;
pub mod floorplan_spec;
pub mod friction;
pub mod guard;
pub mod handoff;
pub mod hybrid_dispatch;
pub mod image_tools;
pub mod loop_detector;
pub mod md_to_docx;
pub mod mechanical_dxf;
pub mod mechanical_solid;
pub mod mechanical_spec;
pub mod parallel_dag;
pub mod pid_dxf;
pub mod policy;
pub mod pptx_builder;
pub mod research_tools;
pub use research_tools::ResearchToolExecutor;
pub mod schema_assist;
pub mod skills;
pub use skills::{
    MAX_SKILL_BODY_CHARS, SkillProposalGuard, SkillProposalValidationContext,
    SkillProposalViolation, SkillProposalViolationKind,
};
pub mod swarm;
pub mod tool_retry;
pub mod toolset;
pub mod trace;
pub mod verifier;
pub mod visual_verifier;
pub mod xlsx_builder;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use agent_knowledge::{
    EPHEMERAL_RESEARCH_WORKSPACE_ID, HybridSearchEngine, HybridSearchOptions, KnowledgeStore,
};
use agent_llm::{ChatRequest, ChatResponse, LlmError, LlmProvider};
use agent_mcp::{McpCallResult, McpError, McpImageContent, McpSupervisor, McpToolAnnotations};
use agent_storage::{
    ExecutionPlan, NewChatLogEntry, NewClarification, NewTaskCheckpoint, Storage, StorageError,
    normalize_absolute_path,
};
use agent_types::{
    AgentRule, AppConfig, Approval, ApprovalDecision, ClarificationRecord, DataPaths,
    FlowDefinition, HarnessConfig, HitlLevel, Job, JobStatus, LlmModelProfile, Message,
    MessageRole, PermissionTier, SkillDocument, Step, ToolCall, ToolSpec,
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
use crate::visual_verifier::verify_visual_with_apps_dir;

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
    #[error("router error: {0}")]
    Router(#[from] mcp_router::RouterError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("job `{0}` is not awaiting approval")]
    NotWaitingApproval(String),
    #[error("no pending approval found for job `{0}`")]
    MissingPendingApproval(String),
    #[error("job `{0}` is not awaiting input")]
    NotAwaitingInput(String),
    #[error("no pending clarification found for job `{0}`")]
    MissingPendingClarification(String),
}

pub type Result<T> = std::result::Result<T, HarnessError>;

/// Appends concise, actionable Vietnamese troubleshooting hints to known LLM/gateway errors
/// while preserving the original technical error message verbatim.
pub fn format_actionable_error(err_msg: &str) -> String {
    let trimmed = err_msg.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    let mut hints: Vec<&'static str> = Vec::new();

    if lower.contains("web/")
        && (lower.contains("timed out")
            || lower.contains("timeout")
            || lower.contains("not ready")
            || lower.contains("circuit breaker"))
    {
        hints.push(
            "Kiểm tra tab Web LLM đã đăng nhập, không bị CAPTCHA/chặn, hoặc chuyển sang API/Ollama nội bộ trong Cài đặt.",
        );
    }

    if lower.contains("ollama.com")
        && (lower.contains("error sending request")
            || lower.contains("timed out")
            || lower.contains("connect")
            || lower.contains("dns")
            || lower.contains("401")
            || lower.contains("unauthorized")
            || lower.contains("missing api key"))
    {
        hints.push(
            "Route Ollama Cloud (`https://ollama.com`) không truy cập được hoặc thiếu `OLLAMA_API_KEY`; kiểm tra mạng/khóa API hoặc chuyển fallback sang Ollama cục bộ (`http://127.0.0.1:11434`).",
        );
    } else if lower.contains("api error (429)") || lower.contains("rate limit") {
        hints.push("Provider đang giới hạn tần suất (429); đợi vài giây rồi thử lại hoặc đổi route.");
    } else if lower.contains("api error (401)") || lower.contains("api error (403)") {
        hints.push("Khóa API không hợp lệ hoặc hết quyền; kiểm tra cấu hình provider/secret.");
    }

    if hints.is_empty() {
        trimmed.to_string()
    } else {
        format!("{trimmed}\nGợi ý khắc phục: {}", hints.join(" "))
    }
}

/// Returns `true` when an error represents a provider-level outage or gateway exhaustion
/// (so sibling workers targeting the same consumer web tab should fail fast instead of
/// retrying behind dead 90s timeouts).
pub fn is_provider_unavailable_error(err: &HarnessError) -> bool {
    let lower = err.to_string().to_ascii_lowercase();
    lower.contains("all gateway providers failed")
        || lower.contains("timed out after")
        || lower.contains("circuit breaker")
        || lower.contains("api error (503)")
        || lower.contains("api error (502)")
        || lower.contains("api error (504)")
        || lower.contains("api error (429)")
        || lower.contains("api error (401)")
        || lower.contains("api error (403)")
        || lower.contains("error sending request")
        || lower.contains("not signed in")
        || lower.contains("login required")
        || lower.contains("captcha")
}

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
            .find(|e| e.profile.role.eq_ignore_ascii_case("vision"))
            .or_else(|| self.entries.iter().find(|e| e.profile.supports_vision))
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

        // (1) Exact match against default_provider model name (keeps stateful web sessions intact)
        if self
            .default_provider
            .model_name()
            .eq_ignore_ascii_case(trimmed)
        {
            return Some((
                self.default_provider.model_name().to_string(),
                Arc::clone(&self.default_provider),
            ));
        }

        // (2) Exact profile.id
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

pub type HarnessStreamCallback = Arc<dyn Fn(&str, usize, &str) + Send + Sync>;

pub struct Harness {
    storage: Storage,
    hybrid_search: Arc<HybridSearchEngine>,
    mcp: Arc<McpSupervisor>,
    llm: Arc<dyn LlmProvider>,
    vision_llm: Option<Arc<dyn LlmProvider>>,
    model_pool: Option<Arc<ModelPool>>,
    paths: DataPaths,
    config: HarnessConfig,
    hitl_level: HitlLevel,
    global_tool_tiers: std::collections::BTreeMap<String, PermissionTier>,
    business_servers: BTreeSet<String>,
    allow_external_read: bool,
    allowed_read_dirs: Vec<PathBuf>,
    user_rules: Vec<AgentRule>,
    active_skills: Vec<SkillDocument>,
    tool_registry: Option<Arc<RwLock<mcp_router::ToolRegistry>>>,
    subtool_index: Option<Arc<RwLock<mcp_router::SubtoolIndex>>>,
    tool_registry_arc: Option<Arc<RwLock<Arc<mcp_router::ToolRegistry>>>>,
    subtool_index_arc: Option<Arc<RwLock<Arc<mcp_router::SubtoolIndex>>>>,
    cached_retriever: Option<Arc<RwLock<Option<Arc<mcp_router::HybridRetriever>>>>>,
    embedder: Option<Arc<dyn mcp_router::Embedder>>,
    hybrid_executor: hybrid_dispatch::HybridExecutor,
    research_executor: Option<Arc<dyn research_tools::ResearchToolExecutor>>,
    stream_callback: Option<HarnessStreamCallback>,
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
        let hybrid_search = Arc::new(knowledge.hybrid_search_engine());
        Self {
            storage,
            hybrid_search,
            mcp,
            llm,
            vision_llm: None,
            model_pool: None,
            paths,
            config: app_config.harness.clone(),
            hitl_level: app_config.policy.hitl_level,
            global_tool_tiers: app_config.policy.tool_tiers.clone(),
            business_servers,
            allow_external_read: app_config.policy.allow_external_read,
            allowed_read_dirs,
            user_rules: Vec::new(),
            active_skills: Vec::new(),
            tool_registry: None,
            subtool_index: None,
            tool_registry_arc: None,
            subtool_index_arc: None,
            cached_retriever: None,
            embedder: None,
            hybrid_executor: hybrid_dispatch::HybridExecutor::default(),
            research_executor: None,
            stream_callback: None,
        }
    }

    pub fn with_stream_callback(mut self, cb: HarnessStreamCallback) -> Self {
        self.stream_callback = Some(cb);
        self
    }

    pub fn with_research_executor(
        mut self,
        executor: Arc<dyn research_tools::ResearchToolExecutor>,
    ) -> Self {
        self.research_executor = Some(executor);
        self
    }

    pub fn with_file_lock_handoff(mut self, handoff: Arc<agent_mcp::FileLockHandoff>) -> Self {
        self.hybrid_executor = hybrid_dispatch::HybridExecutor::new(handoff);
        self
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

    pub fn with_tool_registry(
        mut self,
        registry: Arc<RwLock<mcp_router::ToolRegistry>>,
    ) -> Self {
        self.tool_registry = Some(registry);
        self
    }

    pub fn with_subtool_index(
        mut self,
        index: Arc<RwLock<mcp_router::SubtoolIndex>>,
    ) -> Self {
        self.subtool_index = Some(index);
        self
    }

    pub fn with_shared_tool_registry(
        mut self,
        registry: Arc<RwLock<Arc<mcp_router::ToolRegistry>>>,
    ) -> Self {
        self.tool_registry_arc = Some(registry);
        self
    }

    pub fn with_shared_subtool_index(
        mut self,
        index: Arc<RwLock<Arc<mcp_router::SubtoolIndex>>>,
    ) -> Self {
        self.subtool_index_arc = Some(index);
        self
    }

    pub fn with_shared_retriever(
        mut self,
        retriever: Arc<RwLock<Option<Arc<mcp_router::HybridRetriever>>>>,
    ) -> Self {
        self.cached_retriever = Some(retriever);
        self
    }

    pub fn with_hybrid_search(mut self, engine: Arc<HybridSearchEngine>) -> Self {
        self.hybrid_search = engine;
        self
    }

    pub fn with_embedder(mut self, embedder: Arc<dyn mcp_router::Embedder>) -> Self {
        self.embedder = Some(embedder);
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
        let search_opts = HybridSearchOptions::new(6)
            .with_exclude_workspaces(vec![EPHEMERAL_RESEARCH_WORKSPACE_ID.to_string()]);
        let rag_ctx = self
            .hybrid_search
            .search_with_budget(&search_query, &search_opts, 4_500)?;

        let citations = rag_ctx.citations;
        let citation_hits = rag_ctx.hits;
        let kb_block = rag_ctx.formatted_context;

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
            let capped_kb = context::truncate_for_prompt(&kb_block, 4_500);
            refresh_knowledge_block(&mut system_prompt, &capped_kb);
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
                "knowledge_citation_hits": citation_hits,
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
                | JobStatus::AwaitingInput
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
        let has_board = servers.iter().any(|s| s.eq_ignore_ascii_case("board"));
        let has_builtin_marker = servers.iter().any(|s| s.eq_ignore_ascii_case("builtin"));
        let has_research_marker = servers.iter().any(|s| {
            let lower = s.trim().to_ascii_lowercase();
            lower == "research" || lower == "research.web"
        });
        let mcp_servers: Vec<String> = servers
            .iter()
            .filter(|s| {
                !matches!(
                    s.to_ascii_lowercase().as_str(),
                    "board" | "builtin" | "research" | "research.web"
                )
            })
            .cloned()
            .collect();
        let _pin_guards: Vec<agent_mcp::ServerPinGuard> =
            mcp_servers.iter().map(|s| self.mcp.pin_guard(s)).collect();

        let mut messages: Vec<Message> = serde_json::from_str(&job.messages_json)?;
        messages.retain(|m| !is_ephemeral_harness_nudge(m));

        let initial_workspace_files = {
            let ws_path = PathBuf::from(&job.workspace);
            tokio::task::spawn_blocking(move || snapshot_workspace_files(&ws_path))
                .await
                .unwrap_or_default()
        };
        let latest_user_intent = latest_real_user_prompt(&messages, &job);
        let activate_research_tools = self.research_executor.is_some()
            && research_tools::should_activate_research_tools(
                &servers,
                &mcp_servers,
                &latest_user_intent,
            );
        let is_direct_text = mcp_servers.is_empty()
            && !has_builtin_marker
            && !has_board
            && !has_research_marker
            && !activate_research_tools
            && job.input_path.is_none()
            && flow.is_none()
            && initial_workspace_files.is_empty()
            && !prompt_indicates_workspace_or_file_work(&latest_user_intent)
            && deliverable_gate::detect_prompt_created_office_extensions(
                &latest_user_intent,
                job.input_path.as_deref(),
            )
            .is_empty();

        let dynamic_snapshot: Option<Arc<mcp_router::ToolRegistry>> =
            if self.config.dynamic_routing_enabled && !mcp_servers.is_empty() {
                self.tool_registry_arc
                    .as_ref()
                    .and_then(|lock| match lock.read() {
                        Ok(guard) if !guard.is_empty() => Some(Arc::clone(&guard)),
                        Ok(_) => None,
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "shared tool_registry lock poisoned; falling back"
                            );
                            None
                        }
                    })
                    .or_else(|| {
                        self.tool_registry.as_ref().and_then(|lock| match lock.read() {
                            Ok(guard) if !guard.is_empty() => Some(Arc::new(guard.clone())),
                            Ok(_) => None,
                            Err(err) => {
                                tracing::warn!(
                                    error = %err,
                                    "tool_registry lock poisoned; falling back to legacy tool loading"
                                );
                                None
                            }
                        })
                    })
            } else {
                None
            };
        let dynamic_subtool_snapshot: Option<Arc<mcp_router::SubtoolIndex>> =
            if dynamic_snapshot.is_some() {
                self.subtool_index_arc
                    .as_ref()
                    .and_then(|lock| match lock.read() {
                        Ok(guard) if !guard.is_empty() => Some(Arc::clone(&guard)),
                        Ok(_) => None,
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "shared subtool_index lock poisoned; falling back"
                            );
                            None
                        }
                    })
                    .or_else(|| {
                        self.subtool_index.as_ref().and_then(|lock| match lock.read() {
                            Ok(guard) if !guard.is_empty() => Some(Arc::new(guard.clone())),
                            Ok(_) => None,
                            Err(err) => {
                                tracing::warn!(
                                    error = %err,
                                    "subtool_index lock poisoned; skipping Tier-2 subtool retrieval"
                                );
                                None
                            }
                        })
                    })
            } else {
                None
            };

        let server_instrs = self.mcp.server_instructions(&mcp_servers).await;
        let cached_cap_digest = self.mcp.cached_capability_digest(&mcp_servers, 900);

        let JobToolsetSetup {
            policy,
            mut tools,
            schema_map,
            unavailable_servers: _,
            mut dynamic_router,
            dynamic_embedder,
        } = if let Some(reg) = dynamic_snapshot {
            let (reg_annotations, reg_destructive) = collect_policy_metadata_from_registry(&reg);
            let policy = PolicyEngine::with_business_servers(
                self.global_tool_tiers.clone(),
                flow_tiers,
                self.business_servers.clone(),
            )
            .with_hitl_level(self.hitl_level)
            .with_read_policy(self.allow_external_read, self.allowed_read_dirs.clone())
            .with_tool_annotations(reg_annotations)
            .with_destructive_tools(reg_destructive);

            let embedder = self
                .embedder
                .clone()
                .unwrap_or_else(mcp_router::default_embedder);
            let retriever: Arc<mcp_router::HybridRetriever> = self
                .cached_retriever
                .as_ref()
                .and_then(|lock| lock.read().ok().and_then(|g| g.as_ref().cloned()))
                .filter(|r| r.registry().len() == reg.len())
                .unwrap_or_else(|| {
                    Arc::new(mcp_router::HybridRetriever::new(
                        Arc::clone(&reg),
                        Arc::clone(&embedder),
                    ))
                });
            let mut sticky =
                mcp_router::StickyToolTracker::new(self.config.sticky_turn_window.max(1));
            seed_sticky_from_messages(&messages, &reg, &mut sticky);
            sticky.pin_lifecycle_many(lifecycle_pinned_tools_for_servers(&servers));

            if let Some(sys) = messages.iter_mut().find(|m| m.role == MessageRole::System) {
                // Keep messages[0] immutable across turns for LLM KV/prompt caching:
                // (1) core prompt & safety rules -> (2) meta-tools & static tool capabilities
                // -> (3) active skills & agent rules -> (4) dynamic tail (<knowledge>, state, identity).
                let dynamic_tail = extract_system_dynamic_tail(&mut sys.content);
                refresh_active_tools_block_compact(
                    &mut sys.content,
                    &[],
                    &[],
                    &[],
                    &server_instrs,
                    &servers,
                );
                refresh_cached_mcp_capabilities_block(&mut sys.content, &cached_cap_digest);
                refresh_active_skills_block(&mut sys.content, &self.active_skills);
                refresh_user_rules_block(&mut sys.content, &self.user_rules, &servers);
                reattach_system_dynamic_tail(&mut sys.content, &dynamic_tail);
            }

            let dynamic_cap = clamped_dynamic_tool_limit_for_servers(&self.config, &servers);
            append_trace(
                &self.paths.traces_dir,
                &job.id,
                "toolset_loaded",
                json!({
                    "mode": "dynamic_hybrid",
                    "servers": servers,
                    "indexed_tools": reg.len(),
                    "cap": dynamic_cap,
                    "lazy_spawning": true,
                }),
            )?;

            JobToolsetSetup {
                policy,
                tools: Vec::new(),
                schema_map: HashMap::new(),
                unavailable_servers: Vec::new(),
                dynamic_router: Some((reg, retriever, sticky)),
                dynamic_embedder: Some(embedder),
            }
        } else if is_direct_text {
            let policy = PolicyEngine::with_business_servers(
                self.global_tool_tiers.clone(),
                flow_tiers,
                self.business_servers.clone(),
            )
            .with_hitl_level(self.hitl_level)
            .with_read_policy(self.allow_external_read, self.allowed_read_dirs.clone());

            if let Some(sys) = messages.iter_mut().find(|m| m.role == MessageRole::System) {
                let dynamic_tail = extract_system_dynamic_tail(&mut sys.content);
                refresh_active_tools_block_with_dropped(
                    &mut sys.content,
                    &[],
                    &[],
                    &[],
                    &[],
                    &[],
                );
                refresh_cached_mcp_capabilities_block(&mut sys.content, "");
                refresh_active_skills_block(&mut sys.content, &self.active_skills);
                refresh_user_rules_block(&mut sys.content, &self.user_rules, &[]);
                reattach_system_dynamic_tail(&mut sys.content, &dynamic_tail);
            }

            append_trace(
                &self.paths.traces_dir,
                &job.id,
                "toolset_loaded",
                json!({
                    "mode": "direct_text",
                    "servers": [],
                    "active": 0,
                    "available": 0,
                    "dropped": [],
                    "unavailable": [],
                    "cap": 0,
                }),
            )?;

            JobToolsetSetup {
                policy,
                tools: Vec::new(),
                schema_map: HashMap::new(),
                unavailable_servers: Vec::new(),
                dynamic_router: None,
                dynamic_embedder: None,
            }
        } else {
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
            .with_hitl_level(self.hitl_level)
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

            let mut image_specs = builtin::image_tool_specs();
            image_specs.retain(|t| policy.classify(&t.name) != PermissionTier::Disabled);

            let mut doc_specs = builtin::doc_tool_specs_for_servers(&servers);
            let extract_spec = builtin::doc_extract_text_tool_spec();
            if !doc_specs.iter().any(|s| s.name == extract_spec.name) {
                doc_specs.insert(0, extract_spec);
            }
            let wants_docx_builtin = !servers.is_empty()
                || self
                    .active_skills
                    .iter()
                    .any(|sk| sk.id == "docx" || sk.id == "executive-word-report")
                || messages
                    .iter()
                    .filter(|m| m.role == MessageRole::User)
                    .any(|m| {
                        let lower = m.content.to_lowercase();
                        [
                            ".docx",
                            ".dotx",
                            "word",
                            "docx",
                            "markdown_to_docx",
                            "document",
                            "report",
                            "contract",
                            "memo",
                            "template",
                            "báo cáo",
                            "bao cao",
                            "văn bản",
                            "van ban",
                            "tài liệu",
                            "tai lieu",
                            "hợp đồng",
                            "hop dong",
                            "tờ trình",
                            "to trinh",
                            "biên bản",
                            "bien ban",
                        ]
                        .iter()
                        .any(|kw| lower.contains(kw))
                    });
            if wants_docx_builtin {
                let md_to_docx_spec = builtin::doc_markdown_to_docx_tool_spec();
                if !doc_specs.iter().any(|s| s.name == md_to_docx_spec.name) {
                    doc_specs.push(md_to_docx_spec);
                }
            }
            let wants_pptx_builtin = self.active_skills.iter().any(|sk| sk.id == "pptx")
                || messages.iter().filter(|m| m.role == MessageRole::User).any(|m| {
                    let lower = m.content.to_lowercase();
                    [
                        ".pptx",
                        ".potx",
                        "powerpoint",
                        "deckcraft",
                        "presentation",
                        "slide",
                        "thuyết trình",
                        "thuyet trinh",
                        "trình chiếu",
                        "trinh chieu",
                    ]
                    .iter()
                    .any(|kw| lower.contains(kw))
                });
            if wants_pptx_builtin {
                let outline_to_pptx_spec = builtin::doc_outline_to_pptx_tool_spec();
                if !doc_specs.iter().any(|s| s.name == outline_to_pptx_spec.name) {
                    doc_specs.push(outline_to_pptx_spec);
                }
            }
            let has_cad_or_solid_server = servers.iter().any(|s| {
                matches!(s.trim().to_ascii_lowercase().as_str(), "cad" | "solid" | "vector")
            });
            if has_cad_or_solid_server {
                for spec in [
                    builtin::doc_floorplan_to_dxf_tool_spec(),
                    builtin::doc_floorplan_to_solid_tool_spec(),
                    builtin::doc_pid_to_dxf_tool_spec(),
                    builtin::doc_electrical_to_dxf_tool_spec(),
                    builtin::doc_mechanical_to_dxf_tool_spec(),
                    builtin::doc_mechanical_to_solid_tool_spec(),
                ] {
                    if !doc_specs.iter().any(|s| s.name == spec.name) {
                        doc_specs.push(spec);
                    }
                }
            }
            for spec in deliverable_gate::priority_doc_tools_for_intent(
                &latest_user_intent,
                &servers,
                &mcp_servers,
            ) {
                if !doc_specs.iter().any(|s| s.name == spec.name) {
                    doc_specs.push(spec);
                }
            }
            doc_specs.retain(|t| policy.classify(&t.name) != PermissionTier::Disabled);

            let mut research_specs = if activate_research_tools || has_research_marker {
                builtin::research_tool_specs()
            } else {
                Vec::new()
            };
            research_specs.retain(|t| policy.classify(&t.name) != PermissionTier::Disabled);

            let mut schema_map = HashMap::new();
            for spec in all_mcp_tools
                .iter()
                .chain(board_specs.iter())
                .chain(file_specs.iter())
                .chain(image_specs.iter())
                .chain(doc_specs.iter())
                .chain(research_specs.iter())
            {
                schema_map.insert(spec.name.clone(), spec.input_schema.clone());
            }
            for spec in builtin::scratch_tool_specs() {
                schema_map.insert(spec.name.clone(), spec.input_schema.clone());
            }
            let rts_spec = builtin::read_temp_slice_tool_spec();
            schema_map.insert(rts_spec.name.clone(), rts_spec.input_schema);
            let plan_spec = builtin::plan_tool_spec();
            schema_map.insert(plan_spec.name.clone(), plan_spec.input_schema.clone());
            let checkpoint_spec = builtin::request_user_checkpoint_tool_spec();
            let clarify_spec = builtin::ask_user_clarification_tool_spec();
            schema_map.insert(
                checkpoint_spec.name.clone(),
                checkpoint_spec.input_schema.clone(),
            );

            let total_cap = toolset::effective_active_tool_cap(
                self.config
                    .max_active_tools
                    .min(agent_mcp::DEFAULT_MAX_ACTIVE_TOOLS),
                mcp_servers.len(),
            );
            let builtin_count =
                board_specs.len()
                    + file_specs.len()
                    + image_specs.len()
                    + doc_specs.len()
                    + research_specs.len()
                    + 1;
            let mcp_cap = total_cap.saturating_sub(builtin_count);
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
            let mut builtin_bundle: Vec<ToolSpec> = research_specs
                .iter()
                .chain(board_specs.iter())
                .chain(file_specs.iter())
                .chain(image_specs.iter())
                .chain(doc_specs.iter())
                .cloned()
                .collect();
            if policy.classify(&plan_spec.name) != PermissionTier::Disabled {
                builtin_bundle.push(plan_spec);
            }
            for spec in toolset::prune_tool_schemas(builtin_bundle) {
                if tools.len() >= total_cap {
                    break;
                }
                tools.push(spec);
            }
            let has_existing_scratch = self.paths.scratch_dir.join(&job.id).exists();
            if has_existing_scratch {
                ensure_scratch_tool_present(&mut tools);
            }
            if policy.classify("request_user_checkpoint") != PermissionTier::Disabled
                && let Some(pruned_cp) = toolset::prune_tool_schemas(vec![checkpoint_spec])
                    .into_iter()
                    .next()
            {
                ensure_tool_within_cap(&mut tools, pruned_cp, total_cap, 0);
            }
            if policy.classify(builtin::ASK_USER_CLARIFICATION_TOOL) != PermissionTier::Disabled
                && let Some(pruned_cl) = toolset::prune_tool_schemas(vec![clarify_spec])
                    .into_iter()
                    .next()
            {
                ensure_tool_within_cap(&mut tools, pruned_cl, total_cap, 0);
            }

            append_trace(
                &self.paths.traces_dir,
                &job.id,
                "toolset_loaded",
                json!({
                    "mode": if mcp_servers.is_empty() { "workspace_builtin" } else { "legacy_mcp" },
                    "servers": servers,
                    "active": tools.len(),
                    "available": selection.available + board_specs.len() + file_specs.len() + image_specs.len() + doc_specs.len(),
                    "dropped": selection.dropped,
                    "unavailable": unavailable_servers.iter().map(|(s, _)| s).collect::<Vec<_>>(),
                    "cap": total_cap,
                }),
            )?;

            if let Some(sys) = messages.iter_mut().find(|m| m.role == MessageRole::System) {
                let dynamic_tail = extract_system_dynamic_tail(&mut sys.content);
                refresh_active_tools_block_compact(
                    &mut sys.content,
                    &tools,
                    &selection.dropped,
                    &unavailable_servers,
                    &server_instrs,
                    &servers,
                );
                refresh_cached_mcp_capabilities_block(&mut sys.content, &cached_cap_digest);
                refresh_active_skills_block(&mut sys.content, &self.active_skills);
                refresh_user_rules_block(&mut sys.content, &self.user_rules, &servers);
                reattach_system_dynamic_tail(&mut sys.content, &dynamic_tail);
            }

            if self.config.enable_schema_minification {
                tools = mcp_router::minify_tool_specs(&tools);
            }

            JobToolsetSetup {
                policy,
                tools,
                schema_map,
                unavailable_servers,
                dynamic_router: None,
                dynamic_embedder: None,
            }
        };

        let routing_cache_path = self.paths.routing_cache_path();
        let mut routing_cache: Option<mcp_router::SemanticRoutingCache> =
            if self.config.enable_semantic_routing_cache && dynamic_router.is_some() {
                let path_bg = routing_cache_path.clone();
                let loaded = tokio::task::spawn_blocking(move || {
                    if path_bg.exists() {
                        match mcp_router::SemanticRoutingCache::load_bincode(&path_bg) {
                            Ok(c) => c,
                            Err(err) => {
                                tracing::warn!(
                                    path = %path_bg.display(),
                                    error = %err,
                                    "failed to load semantic routing cache; starting fresh"
                                );
                                mcp_router::SemanticRoutingCache::new()
                            }
                        }
                    } else {
                        mcp_router::SemanticRoutingCache::new()
                    }
                })
                .await
                .unwrap_or_else(|_| mcp_router::SemanticRoutingCache::new());
                Some(loaded)
            } else {
                None
            };
        let mut routing_cache_dirty = false;
        let mut last_turn_retrieval: Option<(String, Option<mcp_router::AppDomain>, Vec<String>)> =
            None;

        let mut checkpoint_state = CheckpointState::default();
        let mut restored_handoff_step: Option<usize> = None;
        if let Some(cp) = self.storage.get_latest_task_checkpoint(&job.id)? {
            checkpoint_state.committed_plan = cp.parse_plan()?;
            for f in cp.parse_temp_files()? {
                if !checkpoint_state.temp_files.contains(&f) {
                    checkpoint_state.temp_files.push(f);
                }
            }
            let saved_tools = cp.parse_active_session_tools()?;
            if let Some((ref reg, _, ref mut sticky)) = dynamic_router {
                let valid_tools: Vec<String> = saved_tools
                    .into_iter()
                    .filter(|t| reg.index_of(t).is_some())
                    .collect();
                sticky.unlock_many(valid_tools);
            } else if !checkpoint_state.temp_files.is_empty() {
                ensure_scratch_tool_present(&mut tools);
            }
            let mut handoff_cp_json = cp.handoff_state_json.clone();
            if let Some(ref hs_json) = handoff_cp_json {
                checkpoint_state.handoff_state_json = Some(hs_json.clone());
                if serde_json::from_str::<handoff::HandoffCheckpoint>(hs_json).is_err() {
                    handoff_cp_json = self
                        .storage
                        .list_task_checkpoints(&job.id)
                        .ok()
                        .and_then(|all| {
                            all.into_iter().rev().find_map(|row| {
                                let raw = row.handoff_state_json?;
                                serde_json::from_str::<handoff::HandoffCheckpoint>(&raw)
                                    .ok()
                                    .map(|_| raw)
                            })
                        });
                }
            }
            if let Some(ref hs_json) = handoff_cp_json {
                checkpoint_state.handoff_state_json = Some(hs_json.clone());
                if let Ok(mut h_cp) = serde_json::from_str::<handoff::HandoffCheckpoint>(hs_json) {
                    if h_cp.externalized_state.is_none() {
                        h_cp.externalized_state =
                            handoff::ExternalizedStateArtifact::load_from_scratch(
                                &self.paths.scratch_dir,
                                &job.id,
                            );
                    }
                    let mut epoch_servers: Vec<String> = mcp_servers.clone();
                    for rec in &h_cp.handle_records {
                        if !epoch_servers.iter().any(|s| s == &rec.server) {
                            epoch_servers.push(rec.server.clone());
                        }
                    }
                    let live_epochs = collect_live_server_epochs(&self.mcp, &epoch_servers).await;
                    let invalidated = h_cp.invalidate_stale_handles(&live_epochs);
                    if !invalidated.is_empty()
                        && let Ok(updated_json) = serde_json::to_string(&h_cp)
                    {
                        checkpoint_state.handoff_state_json = Some(updated_json);
                        let _ = append_trace(
                            &self.paths.traces_dir,
                            &job.id,
                            "stale_handles_invalidated",
                            json!({
                                "handoff_no": h_cp.handoff_no,
                                "invalidated": invalidated,
                                "live_epochs": live_epochs,
                            }),
                        );
                    }
                    restored_handoff_step = Some(h_cp.turn_step_at_handoff);
                    let handoff_marker = format!("Handoff #{}", h_cp.handoff_no);
                    let already_in_messages = messages.iter().any(|m| {
                        m.content.trim_start().starts_with("<context_handoff>")
                            && m.content.contains(&handoff_marker)
                    });
                    if !already_in_messages || !invalidated.is_empty() {
                        let rel_name = format!("handoff_{}.json", h_cp.handoff_no);
                        let handoff_msg = Message::user(h_cp.to_prompt_message(&rel_name));
                        let insert_idx = usize::from(
                            messages
                                .first()
                                .is_some_and(|m| m.role == MessageRole::System),
                        );
                        messages
                            .retain(|m| !m.content.trim_start().starts_with("<context_handoff>"));
                        let safe_idx = insert_idx.min(messages.len());
                        messages.insert(safe_idx, handoff_msg);
                    }
                }
            }
        }
        let preflight = mcp_router::PreflightValidator::new();
        let mut friction_tracker = friction::FrictionTracker::from_messages(&job.id, &messages);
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
                        "tool_error"
                            | "mcp_error"
                            | "validation_error"
                            | "sandbox_denied"
                            | "policy_denied"
                    );
                    let is_ro = policy.classify_with_args(tname, &args_val)
                        == PermissionTier::ReadOnly;
                    let _ = loop_detector.record_with_tier(tname, &args_val, is_err, is_ro);
                }
            }
        }

        const MAX_DISCOVERY_META_STEPS_PER_TURN: usize = 3;
        let mut turn_steps: usize = if job.step_count == 0 {
            0
        } else {
            count_current_turn_execution_steps(&messages).min(job.step_count.max(0) as usize)
        };
        let mut discovery_meta_steps: usize = if job.step_count == 0 {
            0
        } else {
            count_current_turn_discovery_meta_steps(&messages).min(job.step_count.max(0) as usize)
        };
        let mut discovery_guard = guard::DiscoveryLoopGuard::default_turn();
        seed_discovery_guard_from_current_turn(&messages, &mut discovery_guard);
        let mut turn_saved_output = current_turn_has_saved_output(&messages);
        let mut progress_nudge_sent = current_turn_has_progress_nudge(&messages);
        let mut design_save_nudge_sent = false;
        let mut save_early_pressure_reminded = false;
        let mut ro_memo_cache = ReadOnlyMemoCache::default();
        let mut handoff_count: usize = count_existing_handoffs(&messages);
        let mut last_handoff_step: Option<usize> = restored_handoff_step
            .filter(|&s| s <= turn_steps);
        let mut turn_no: i64 = messages
            .iter()
            .filter(|m| m.role == MessageRole::Assistant)
            .count() as i64;
        let mut effective_mcp_servers: Vec<String> = mcp_servers.clone();
        let mut llm_turn_index: usize = 0;
        let mut empty_reply_retries: u8 = 0;
        let mut deliverable_nudge_retries: u8 = 0;
        let mut craft_tracker = craft_session::CraftSessionTracker::new();
        let mut retry_budget = tool_retry::ToolRetryBudget::new();
        let job_promised_files = deliverable_gate::extract_job_promised_office_deliverables(
            &latest_user_intent,
            job.input_path.as_deref(),
            flow,
            "",
            true,
        )
        .candidate_filenames();

        if let Some(last_user) = messages.last()
            && last_user.role == MessageRole::User
            && !is_synthetic_user_message(&last_user.content)
        {
            let initial_turn = (turn_no + 1).max(1);
            best_effort_append_chat_log(
                &self.storage,
                &NewChatLogEntry::message(&job.id, initial_turn, "user", &last_user.content),
            );
        }

        loop {
            let live = self.storage.get_job(&job.id)?;
            if matches!(live.status, JobStatus::Paused | JobStatus::Cancelled) {
                job.status = live.status;
                job.messages_json = serde_json::to_string(&strip_ephemeral_nudges(&messages))?;
                self.storage.update_job(&job)?;
                let cp_status = if job.status == JobStatus::Paused {
                    "paused"
                } else {
                    "cancelled"
                };
                let active_tools = active_tools_from_router(&dynamic_router);
                persist_externalized_state_artifact(
                    &self.paths.scratch_dir,
                    &job.id,
                    Path::new(&job.workspace),
                    &job_promised_files,
                    &craft_tracker,
                    &self.storage,
                );
                let next_action = if job.status == JobStatus::Paused {
                    "resume_from_pause"
                } else {
                    "cancelled"
                };
                persist_single_agent_session_handoff_checkpoint(
                    &self.storage,
                    &self.paths.scratch_dir,
                    &job,
                    &messages,
                    &job_promised_files,
                    &checkpoint_state,
                    &active_tools,
                    cp_status,
                    next_action,
                    &[],
                    Some(job.step_count),
                )?;
                if routing_cache_dirty
                    && let Some(ref cache) = routing_cache
                {
                    persist_routing_cache_best_effort(cache, &routing_cache_path);
                }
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
                if turn_steps >= self.config.max_steps {
                    if craft_tracker.has_dirty_handles() {
                        let _ = flush_dirty_craft_handles(
                            &mut craft_tracker,
                            &self.storage,
                            &self.mcp,
                            &self.hybrid_executor,
                            self.research_executor.as_deref(),
                            &self.paths.scratch_dir,
                            &self.paths.traces_dir,
                            Path::new(&job.workspace),
                            &job.id,
                            self.config.max_file_chunk_bytes,
                            &job_promised_files,
                            "max_steps_exhausted",
                        )
                        .await;
                        persist_externalized_state_artifact(
                            &self.paths.scratch_dir,
                            &job.id,
                            Path::new(&job.workspace),
                            &job_promised_files,
                            &craft_tracker,
                            &self.storage,
                        );
                    }
                    if routing_cache_dirty
                        && let Some(ref cache) = routing_cache
                    {
                        persist_routing_cache_best_effort(cache, &routing_cache_path);
                    }
                    let active_tools = active_tools_from_router(&dynamic_router);
                    let err_msg = format!(
                        "Exceeded max_steps ({}) [turn_steps: {turn_steps}, job.step_count: {}, discovery_meta_steps: {discovery_meta_steps}]",
                        self.config.max_steps, job.step_count
                    );
                    return self.fail_job_with_checkpoint(
                        job,
                        messages,
                        err_msg,
                        Some((&checkpoint_state, &active_tools)),
                    );
                }

                if let Err(budget_err) = context::check_token_budget(
                    job.token_in + job.token_out,
                    self.config.max_tokens_per_job,
                    &format!("job `{}`", job.id),
                ) {
                    if routing_cache_dirty
                        && let Some(ref cache) = routing_cache
                    {
                        persist_routing_cache_best_effort(cache, &routing_cache_path);
                    }
                    let active_tools = active_tools_from_router(&dynamic_router);
                    return self.fail_job_with_checkpoint(
                        job,
                        messages,
                        budget_err,
                        Some((&checkpoint_state, &active_tools)),
                    );
                }

                let ctx_mgr = context::ContextManager::new(
                    &self.config,
                    &self.paths.scratch_dir,
                    &job.id,
                    "job",
                );
                if let Some((ref reg, ref retriever, ref mut sticky)) = dynamic_router {
                    if llm_turn_index > 0 {
                        sticky.advance_turn();
                    }
                    let dynamic_cap =
                        clamped_dynamic_tool_limit_for_servers(&self.config, &effective_mcp_servers);
                    let (query, domain_hints) = build_turn_retrieval_context_multi(
                        &messages,
                        &job,
                        flow,
                        &effective_mcp_servers,
                    );
                    let primary_domain_hint = if domain_hints.len() == 1 {
                        Some(domain_hints[0])
                    } else {
                        None
                    };
                    let hybrid_sel = hybrid_dispatch::select_turn_tools_hybrid(
                        &self.storage,
                        reg,
                        retriever,
                        sticky,
                        &query,
                        &domain_hints,
                        &effective_mcp_servers,
                        dynamic_cap,
                        self.config.enable_schema_minification,
                        routing_cache.as_mut(),
                    )?;
                    let sel = hybrid_sel.selection;
                    let routing_plan = hybrid_sel.plan;
                    if routing_cache.is_some() && !query.trim().is_empty() {
                        routing_cache_dirty = true;
                    }
                    let unlocked_escape_hatch: BTreeSet<String> = sticky
                        .unlocked_escape_hatch_servers()
                        .iter()
                        .map(|s| s.to_ascii_lowercase())
                        .collect();
                    let subtool_servers: Vec<String> = effective_mcp_servers
                        .iter()
                        .filter(|s| {
                            !is_office_escape_hatch_server(s)
                                || unlocked_escape_hatch.contains(&s.to_ascii_lowercase())
                        })
                        .cloned()
                        .collect();
                    let (mut subtool_hits, subtool_latency_us) = if !subtool_servers.is_empty()
                        && let Some(ref sub_idx) = dynamic_subtool_snapshot
                    {
                        let sub_started = Instant::now();
                        let hits = sub_idx.search(
                            &query,
                            &mcp_router::SubtoolSearchOptions {
                                top_k: 6,
                                domain: primary_domain_hint,
                                domains: domain_hints.clone(),
                                subdomain: None,
                                servers: subtool_servers,
                                strict_domain_filter: !domain_hints.is_empty(),
                                include_destructive: true,
                            },
                        );
                        let elapsed_us = sub_started.elapsed().as_micros() as u64;
                        (hits, elapsed_us)
                    } else {
                        (Vec::new(), 0)
                    };
                    subtool_hits.retain(|h| {
                        !is_office_escape_hatch_server(&h.server_id)
                            || unlocked_escape_hatch.contains(&h.server_id.to_ascii_lowercase())
                    });
                    let subtools_block =
                        mcp_router::format_relevant_subtools_block(&subtool_hits, 1_200);
                    let subtool_hit_ids: Vec<String> = subtool_hits
                        .iter()
                        .map(|h| format!("{}:{}", h.server_id, h.subtool_id))
                        .collect();
                    let allowed_server_set: BTreeSet<String> = effective_mcp_servers
                        .iter()
                        .map(|s| s.to_ascii_lowercase())
                        .collect();
                    let mut selected = sel.tools;
                    selected.retain(|t| {
                        if policy.classify(&t.name) == PermissionTier::Disabled {
                            return false;
                        }
                        if mcp_router::is_meta_tool(&t.name) || is_builtin_tool(&t.name) {
                            return true;
                        }
                        if let Some((srv, _)) = t.name.split_once("__") {
                            let srv_lower = srv.to_ascii_lowercase();
                            if !allowed_server_set.contains(&srv_lower) {
                                return false;
                            }
                            if is_office_escape_hatch_server(&srv_lower)
                                && !unlocked_escape_hatch.contains(&srv_lower)
                                && !sticky.is_active(&t.name)
                            {
                                return false;
                            }
                            true
                        } else {
                            false
                        }
                    });
                    let candidate_reg_tools: Vec<String> = selected
                        .iter()
                        .filter(|t| reg.index_of(&t.name).is_some())
                        .map(|t| t.name.clone())
                        .collect();
                    friction_tracker.record_turn_candidates(&query, &candidate_reg_tools);
                    last_turn_retrieval = Some((query.clone(), primary_domain_hint, candidate_reg_tools));

                    let protected_prefix = (sel.meta_tool_count + sel.sticky_count)
                        .min(selected.len());
                    inject_dynamic_builtins(
                        &mut selected,
                        &policy,
                        &servers,
                        &mcp_servers,
                        &unlocked_escape_hatch,
                        has_board,
                        self.research_executor.is_some(),
                        self.config.max_parallel_subagents > 1,
                        &query,
                        &job,
                        &checkpoint_state,
                        self.config.max_file_chunk_bytes,
                        dynamic_cap,
                        protected_prefix,
                        sel.meta_tool_count,
                    );
                    selected.truncate(dynamic_cap);
                    let selected_names: Vec<String> =
                        selected.iter().map(|t| t.name.clone()).collect();
                    let pinned_unminified_names: BTreeSet<String> = selected
                        .iter()
                        .filter(|t| sticky.is_pinned_unminified(&t.name))
                        .map(|t| t.name.clone())
                        .collect();
                    tools = if self.config.enable_schema_minification || routing_plan.cli_preferred {
                        let compressed = hybrid_dispatch::compress_turn_tools(selected.clone(), true);
                        let minified = if self.config.enable_schema_minification {
                            mcp_router::minify_tool_specs(&compressed)
                        } else {
                            compressed
                        };
                        if pinned_unminified_names.is_empty() {
                            minified
                        } else {
                            minified
                                .into_iter()
                                .map(|t| {
                                    if pinned_unminified_names.contains(&t.name)
                                        && let Some(raw) =
                                            selected.iter().find(|orig| orig.name == t.name)
                                    {
                                        raw.clone()
                                    } else {
                                        t
                                    }
                                })
                                .collect()
                        }
                    } else {
                        toolset::prune_tool_schemas(selected)
                    };
                    // Keep messages[0] immutable across turns to preserve LLM KV/prompt cache.
                    // Attach per-turn dynamic <relevant_subtools> as an ephemeral trailing note.
                    messages.retain(|m| !is_ephemeral_turn_context(m));
                    if !subtools_block.is_empty() {
                        messages.push(Message::user(format!(
                            "[Turn Context]\n{subtools_block}"
                        )));
                    }
                    append_trace(
                        &self.paths.traces_dir,
                        &job.id,
                        "turn_tools_selected",
                        json!({
                            "turn_no": turn_no + 1,
                            "domain_hint": primary_domain_hint.map(|d| d.canonical_name()),
                            "domain_hints": domain_hints.iter().map(|d| d.canonical_name()).collect::<Vec<_>>(),
                            "meta_tool_count": sel.meta_tool_count,
                            "sticky_count": sel.sticky_count,
                            "retrieved_count": sel.retrieved_count,
                            "tools": selected_names,
                            "subtool_hits": subtool_hit_ids,
                            "subtool_latency_us": subtool_latency_us,
                            "routing_tier": routing_plan.routing_tier,
                            "domain_scope": routing_plan.domain_scope,
                            "execution_mode": routing_plan.execution_mode.canonical_name(),
                            "cli_preferred": routing_plan.cli_preferred,
                            "est_tokens_saved": routing_plan.est_tokens_saved,
                        }),
                    )?;
                }
                let est_before_compaction = context::estimate_messages_tokens(&messages)
                    + context::estimate_tools_tokens(&tools);
                let dirty_pairs = collect_dirty_office_handle_pairs(&craft_tracker);
                let save_early_decision = evaluate_save_early_checkpoint(
                    Path::new(&job.workspace),
                    &dirty_pairs,
                    &job_promised_files,
                    est_before_compaction,
                    self.config.context_window_tokens,
                    self.config.compact_trigger_ratio,
                    turn_steps,
                    self.config.max_steps,
                );
                if save_early_decision.should_trigger {
                    let flushed = if save_early_decision.should_flush_dirty_handles {
                        let flush_reason = {
                            let compact_budget = ((self.config.context_window_tokens.max(1) as f64)
                                * context::effective_compact_trigger_ratio(
                                    self.config.compact_trigger_ratio,
                                ))
                                as usize;
                            if est_before_compaction >= compact_budget {
                                "pre_context_compaction"
                            } else {
                                "save_early_checkpoint"
                            }
                        };
                        let saved = flush_dirty_craft_handles(
                            &mut craft_tracker,
                            &self.storage,
                            &self.mcp,
                            &self.hybrid_executor,
                            self.research_executor.as_deref(),
                            &self.paths.scratch_dir,
                            &self.paths.traces_dir,
                            Path::new(&job.workspace),
                            &job.id,
                            self.config.max_file_chunk_bytes,
                            &job_promised_files,
                            flush_reason,
                        )
                        .await;
                        if !saved.is_empty() {
                            turn_saved_output = true;
                        }
                        saved
                    } else {
                        Vec::new()
                    };
                    persist_externalized_state_artifact(
                        &self.paths.scratch_dir,
                        &job.id,
                        Path::new(&job.workspace),
                        &job_promised_files,
                        &craft_tracker,
                        &self.storage,
                    );
                    let _ = append_trace(
                        &self.paths.traces_dir,
                        &job.id,
                        "save_early_checkpoint",
                        json!({
                            "reason": save_early_decision.reason,
                            "dirty_office_servers": save_early_decision.dirty_office_servers,
                            "missing_or_empty_deliverables": save_early_decision.missing_or_empty_deliverables,
                            "flushed_paths": flushed.iter().map(|p| p.to_string_lossy().to_string()).collect::<Vec<_>>(),
                            "est_tokens": est_before_compaction,
                            "warn_tokens": context::pre_compaction_warning_tokens(
                                self.config.context_window_tokens,
                                self.config.compact_trigger_ratio,
                            ),
                            "turn_steps": turn_steps,
                            "max_steps": self.config.max_steps,
                        }),
                    );
                    if !save_early_pressure_reminded {
                        let still_missing = find_missing_or_empty_office_deliverables(
                            Path::new(&job.workspace),
                            &job_promised_files,
                        );
                        if !still_missing.is_empty() || craft_tracker.has_dirty_handles() {
                            messages.push(Message::user(save_early_decision.reminder));
                            save_early_pressure_reminded = true;
                        }
                    }
                }
                let compaction = ctx_mgr.prepare_messages(&mut messages, &tools);
                let mut added_scratch_tool = false;
                if compaction.compacted {
                    persist_externalized_state_artifact(
                        &self.paths.scratch_dir,
                        &job.id,
                        Path::new(&job.workspace),
                        &job_promised_files,
                        &craft_tracker,
                        &self.storage,
                    );
                    let active_tools = active_tools_from_router(&dynamic_router);
                    let _ = persist_single_agent_session_handoff_checkpoint(
                        &self.storage,
                        &self.paths.scratch_dir,
                        &job,
                        &messages,
                        &job_promised_files,
                        &checkpoint_state,
                        &active_tools,
                        "executing",
                        "continue_after_compaction",
                        &[],
                        Some(job.step_count),
                    );
                    if dynamic_router.is_none() {
                        let before_len = tools.len();
                        ensure_scratch_tool_present(&mut tools);
                        added_scratch_tool = tools.len() != before_len;
                    }
                    append_trace(
                        &self.paths.traces_dir,
                        &job.id,
                        "context_compacted",
                        serde_json::to_value(&compaction)?,
                    )?;
                }

                let post_prune_tokens = if added_scratch_tool {
                    context::estimate_messages_tokens(&messages)
                        + context::estimate_tools_tokens(&tools)
                } else {
                    compaction.after_tokens
                };
                let window_tokens = self.config.context_window_tokens.max(1);
                let compact_pct = (context::effective_compact_trigger_ratio(
                    self.config.compact_trigger_ratio,
                ) * 100.0) as usize;
                let handoff_pct = compact_pct.saturating_add(8).min(92);
                let handoff_cooldown_ok =
                    last_handoff_step.is_none_or(|prev| turn_steps.saturating_sub(prev) >= 4);
                let should_handoff = handoff_cooldown_ok
                    && messages.len() > 4
                    && post_prune_tokens.saturating_mul(100)
                        > window_tokens.saturating_mul(handoff_pct);
                if should_handoff {
                    if craft_tracker.has_dirty_handles() {
                        let flushed = flush_dirty_craft_handles(
                            &mut craft_tracker,
                            &self.storage,
                            &self.mcp,
                            &self.hybrid_executor,
                            self.research_executor.as_deref(),
                            &self.paths.scratch_dir,
                            &self.paths.traces_dir,
                            Path::new(&job.workspace),
                            &job.id,
                            self.config.max_file_chunk_bytes,
                            &job_promised_files,
                            "pre_context_handoff",
                        )
                        .await;
                        if !flushed.is_empty() {
                            turn_saved_output = true;
                        }
                    }
                    let snapshot_paths: Vec<String> = self
                        .storage
                        .list_snapshots(&job.id)?
                        .into_iter()
                        .map(|s| s.file_path)
                        .collect();
                    let live_epochs = collect_live_server_epochs(&self.mcp, &mcp_servers).await;
                    let unsaved_dirty_labels = collect_dirty_handle_labels(&craft_tracker);
                    if let Some((cp, cp_path)) = handoff::perform_context_handoff_with_state(
                        &self.paths.scratch_dir,
                        &job.id,
                        handoff_count + 1,
                        turn_steps,
                        self.config.compact_keep_recent_messages,
                        &snapshot_paths,
                        &live_epochs,
                        Some(Path::new(&job.workspace)),
                        &job_promised_files,
                        &unsaved_dirty_labels,
                        &mut messages,
                    )? {
                        handoff_count += 1;
                        last_handoff_step = Some(turn_steps);
                        let handoff_json = serde_json::to_string(&cp)?;
                        checkpoint_state.handoff_state_json = Some(handoff_json);
                        let active_tools = active_tools_from_router(&dynamic_router);
                        persist_task_checkpoint(
                            &self.storage,
                            &job.id,
                            job.step_count,
                            &checkpoint_state,
                            &active_tools,
                            "executing",
                        )?;
                        let _ = persist_single_agent_session_handoff_checkpoint(
                            &self.storage,
                            &self.paths.scratch_dir,
                            &job,
                            &messages,
                            &job_promised_files,
                            &checkpoint_state,
                            &active_tools,
                            "executing",
                            "continue_after_handoff",
                            &cp.failed_approaches,
                            Some(job.step_count),
                        );
                        let after_tokens = context::estimate_messages_tokens(&messages)
                            + context::estimate_tools_tokens(&tools);
                        append_trace(
                            &self.paths.traces_dir,
                            &job.id,
                            "context_handoff",
                            json!({
                                "handoff_no": cp.handoff_no,
                                "turn_step": turn_steps,
                                "checkpoint_path": cp_path,
                                "before_tokens": post_prune_tokens,
                                "after_tokens": after_tokens,
                                "active_handles": cp.active_handles,
                                "artifacts_written": cp.artifacts_written,
                            }),
                        )?;
                    }
                }

                const MAX_CONTEXT_OVERFLOW_RETRIES: u8 = 2;
                let mut overflow_attempt: u8 = 0;
                let (resp, vision_warning, finish_reason) = loop {
                    let stream_ctx = self
                        .stream_callback
                        .as_ref()
                        .map(|cb| (cb, job.id.as_str(), messages.len()));
                    match chat_with_image_fallback_with_meta_stream(
                        effective_llm.as_ref(),
                        effective_vision_llm,
                        &mut messages,
                        &tools,
                        Path::new(&job.workspace),
                        stream_ctx,
                    )
                    .await
                    {
                        Ok((resp, warn, fr)) => break (resp, warn, fr),
                        Err(err)
                            if agent_llm::is_context_length_error(&err)
                                && overflow_attempt < MAX_CONTEXT_OVERFLOW_RETRIES =>
                        {
                            overflow_attempt += 1;
                            if craft_tracker.has_dirty_handles() {
                                let _ = flush_dirty_craft_handles(
                                    &mut craft_tracker,
                                    &self.storage,
                                    &self.mcp,
                                    &self.hybrid_executor,
                                    self.research_executor.as_deref(),
                                    &self.paths.scratch_dir,
                                    &self.paths.traces_dir,
                                    Path::new(&job.workspace),
                                    &job.id,
                                    self.config.max_file_chunk_bytes,
                                    &job_promised_files,
                                    "emergency_overflow_compaction",
                                )
                                .await;
                            }
                            let report = ctx_mgr.emergency_compact(
                                &mut messages,
                                &mut tools,
                                true,
                                overflow_attempt,
                            );
                            if dynamic_router.is_none() {
                                ensure_scratch_tool_present(&mut tools);
                            }
                            if self.config.enable_schema_minification {
                                tools = mcp_router::minify_tool_specs(&tools);
                            }
                            append_trace(
                                &self.paths.traces_dir,
                                &job.id,
                                "context_overflow_recovered",
                                json!({
                                    "attempt": overflow_attempt,
                                    "before_tokens": report.before_tokens,
                                    "after_tokens": report.after_tokens,
                                    "tools_remaining": tools.len(),
                                    "error": err.to_string(),
                                }),
                            )?;
                        }
                        Err(err) => {
                            if routing_cache_dirty
                                && let Some(ref cache) = routing_cache
                            {
                                persist_routing_cache_best_effort(cache, &routing_cache_path);
                            }
                            return Err(err.into());
                        }
                    }
                };
                if let Some(ref warn_msg) = vision_warning {
                    append_trace(
                        &self.paths.traces_dir,
                        &job.id,
                        "vision_unsupported_warning",
                        json!({ "model": effective_llm.model_name(), "warning": warn_msg }),
                    )?;
                }

                let (d_in, d_out) =
                    context::resolve_token_usage_slices(&messages, &tools, &resp);
                // Strip ephemeral per-turn context note once the turn response is received.
                messages.retain(|m| !is_ephemeral_turn_context(m));
                job.token_in += d_in;
                job.token_out += d_out;
                self.storage.add_job_tokens(&job.id, d_in, d_out)?;
                let turn_cost = llm_gateway::estimate_cost_usd(
                    effective_llm.model_name(),
                    d_in.max(0) as u64,
                    d_out.max(0) as u64,
                );
                job.cost_usd += turn_cost;
                if turn_cost > 0.0 {
                    self.storage.add_job_cost(&job.id, turn_cost)?;
                }
                turn_no += 1;
                llm_turn_index += 1;

                if resp.tool_calls.is_empty() && resp.content.trim().is_empty() {
                    let thinking_saturated = agent_llm::is_thinking_saturated_with_reason(
                        &resp,
                        effective_llm.max_output_tokens(),
                        finish_reason.as_deref(),
                    );
                    if empty_reply_retries < 2 && turn_steps < self.config.max_steps {
                        empty_reply_retries += 1;
                        append_trace(
                            &self.paths.traces_dir,
                            &job.id,
                            "empty_llm_reply",
                            json!({
                                "turn_no": turn_no,
                                "retry": empty_reply_retries,
                                "thinking_saturated": thinking_saturated,
                                "finish_reason": finish_reason,
                                "completion_tokens": resp.usage.completion_tokens,
                            }),
                        )?;
                        let nudge = if thinking_saturated {
                            "Thinking budget exhausted before producing output. Stop reasoning immediately, skip step-by-step CoT, and emit the exact tool call or concise final answer (<150 words) now."
                        } else {
                            "Your previous response was empty (no text and no tool calls). Output your final answer or call the required tool directly now."
                        };
                        messages.push(Message::user(nudge));
                        continue;
                    }

                    if routing_cache_dirty
                        && let Some(ref cache) = routing_cache
                    {
                        persist_routing_cache_best_effort(cache, &routing_cache_path);
                    }
                    let active_tools = active_tools_from_router(&dynamic_router);
                    let fail_reason = if thinking_saturated {
                        format!(
                            "Thinking/output token budget exhausted ({} completion tokens) with empty assistant reply and no tool calls after {} retries",
                            resp.usage.completion_tokens, empty_reply_retries
                        )
                    } else {
                        format!(
                            "Model returned empty assistant reply with no tool calls after {} retries",
                            empty_reply_retries
                        )
                    };
                    return self.fail_job_with_checkpoint(
                        job,
                        messages,
                        fail_reason,
                        Some((&checkpoint_state, &active_tools)),
                    );
                }

                // Remove any prior ephemeral retry nudges once the model produces output or tool calls
                messages.retain(|m| !is_ephemeral_harness_nudge(m));

                let assistant_log_content = if !resp.content.trim().is_empty() {
                    resp.content.clone()
                } else if !resp.tool_calls.is_empty() {
                    let names: Vec<&str> = resp.tool_calls.iter().map(|c| c.name.as_str()).collect();
                    format!("[tool_calls: {}]", names.join(", "))
                } else {
                    String::new()
                };
                best_effort_append_chat_log(
                    &self.storage,
                    &NewChatLogEntry::message(
                        &job.id,
                        turn_no,
                        "assistant",
                        context::truncate_for_prompt(&assistant_log_content, 2000),
                    ),
                );

                messages.push(Message::assistant(
                    resp.content.clone(),
                    resp.tool_calls.clone(),
                ));

                if resp.tool_calls.is_empty() {
                    job.status = JobStatus::Verifying;
                    self.storage.update_job(&job)?;

                    if craft_tracker.has_dirty_handles() {
                        let mut promised_now = job_promised_files.clone();
                        for claimed in
                            deliverable_gate::extract_claimed_office_filenames(&resp.content)
                        {
                            if !promised_now
                                .iter()
                                .any(|e| e.eq_ignore_ascii_case(&claimed))
                            {
                                promised_now.push(claimed);
                            }
                        }
                        let flushed = flush_dirty_craft_handles(
                            &mut craft_tracker,
                            &self.storage,
                            &self.mcp,
                            &self.hybrid_executor,
                            self.research_executor.as_deref(),
                            &self.paths.scratch_dir,
                            &self.paths.traces_dir,
                            Path::new(&job.workspace),
                            &job.id,
                            self.config.max_file_chunk_bytes,
                            &promised_now,
                            "pre_verification_autosave",
                        )
                        .await;
                        if !flushed.is_empty() {
                            turn_saved_output = true;
                        }
                    }

                    let input_canon = job
                        .input_path
                        .as_deref()
                        .and_then(|p| normalize_absolute_path(Path::new(p)).ok());
                    let inputs_dir = Path::new(&job.workspace).join("inputs");
                    let touched_files: Vec<String> = self
                        .storage
                        .list_snapshots(&job.id)?
                        .into_iter()
                        .filter(|s| {
                            if !s.existed {
                                return true;
                            }
                            let p = Path::new(&s.file_path);
                            let is_input = p.starts_with(&inputs_dir)
                                || input_canon.as_ref().is_some_and(|ic| {
                                    normalize_absolute_path(p).ok().as_ref() == Some(ic)
                                        || p == ic.as_path()
                                });
                            if !is_input {
                                return true;
                            }
                            let unchanged = initial_workspace_files
                                .get(p)
                                .is_some_and(|&(len0, mtime0)| {
                                    fs::metadata(p).ok().is_some_and(|m| {
                                        m.len() == len0 && m.modified().ok() == mtime0
                                    })
                                });
                            !unchanged
                        })
                        .map(|s| s.file_path)
                        .collect();
                    let mut issues = if touched_files.is_empty() {
                        Vec::new()
                    } else {
                        let files_bg = touched_files.clone();
                        tokio::task::spawn_blocking(move || verify_files(&files_bg))
                            .await
                            .unwrap_or_default()
                    };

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
                                "tool_error"
                                    | "mcp_error"
                                    | "validation_error"
                                    | "policy_denied"
                                    | "sandbox_denied"
                                    | "error"
                                    | "failed"
                            )
                        });
                    let any_touched_exists = touched_files.iter().any(|p| Path::new(p).exists());
                    if all_tools_failed && !any_touched_exists {
                        let msg =
                            "All executed tool calls failed and no output files were produced"
                                .to_string();
                        job.status = JobStatus::Failed;
                        job.last_error = Some(msg.clone());
                        job.messages_json = serde_json::to_string(&strip_ephemeral_nudges(&messages))?;
                        self.storage.update_job(&job)?;
                        let active_tools = active_tools_from_router(&dynamic_router);
                        persist_task_checkpoint(
                            &self.storage,
                            &job.id,
                            job.step_count,
                            &checkpoint_state,
                            &active_tools,
                            "failed",
                        )?;
                        if routing_cache_dirty
                            && let Some(ref cache) = routing_cache
                        {
                            persist_routing_cache_best_effort(cache, &routing_cache_path);
                        }
                        append_trace(
                            &self.paths.traces_dir,
                            &job.id,
                            "verification_failed",
                            json!({ "issues": [msg] }),
                        )?;
                        return Ok(job);
                    }

                    // Zero-file fake completion guard: if user requested creating/saving a file or image
                    // and the model responded with text-only without calling any tool or creating any file,
                    // nudge once (ephemerally) to actually invoke an output tool.
                    let needs_deliverable_check = !is_direct_text
                        && !tools.is_empty()
                        && touched_files.is_empty()
                        && !turn_saved_output
                        && deliverable_nudge_retries < 1
                        && turn_steps < self.config.max_steps
                        && prompt_requires_file_or_image_output(&latest_real_user_prompt(
                            &messages, &job,
                        ));
                    let workspace_changed = if needs_deliverable_check {
                        let ws_bg = PathBuf::from(&job.workspace);
                        let before_bg = initial_workspace_files.clone();
                        tokio::task::spawn_blocking(move || {
                            workspace_has_new_or_modified_files(&ws_bg, &before_bg)
                        })
                        .await
                        .unwrap_or(false)
                    } else {
                        false
                    };
                    if needs_deliverable_check && !workspace_changed {
                        deliverable_nudge_retries += 1;
                        let latest_prompt = latest_real_user_prompt(&messages, &job);
                        let builder_hint =
                            deliverable_gate::preferred_deliverable_tool_hint(&latest_prompt, &tools);
                        let preferred_tool = if let Some(ref hint) = builder_hint {
                            hint.as_str()
                        } else if tools.iter().any(|t| t.name == "image__render_svg")
                            && prompt_mentions_image_output(&latest_prompt)
                        {
                            "`image__render_svg` (or `photo__*`)"
                        } else if tools.iter().any(|t| t.name == "file__write_text") {
                            "`file__write_text`, `image__render_svg`, or the matching Craft MCP save tool"
                        } else {
                            "the required file/image creation tool in `<active_tools>`"
                        };
                        append_trace(
                            &self.paths.traces_dir,
                            &job.id,
                            "deliverable_missing_nudge",
                            json!({
                                "turn_no": turn_no,
                                "retry": deliverable_nudge_retries,
                                "preferred_tool": preferred_tool,
                            }),
                        )?;
                        job.status = JobStatus::Executing;
                        messages.push(Message::user(format!(
                            "[System Deliverable Check] No output file has been created in `{}` yet. Do not stop with a plan or text-only summary — call {} right now to actually save the requested file/image inside the workspace, then report the exact saved file path.",
                            job.workspace, preferred_tool
                        )));
                        continue;
                    }

                    // Deliverable QA Gate: any job that promised a `.docx`, `.xlsx`, or `.pptx`
                    // CANNOT finish `Completed` unless a non-empty matching file exists inside
                    // `<workspace>` and passes full format QA (`verify_files` + `doc__xlsx_audit`
                    // + `doc__pptx_inventory`). Skip disk-existence check only when an executed
                    // `--dry-run` schema-validation MCP server explicitly returned
                    // `{"dry_run": true, "validated": true}` without touching disk.
                    let is_validated_dry_run = !touched_files.is_empty()
                        && messages.iter().any(|m| {
                            m.role == MessageRole::Tool
                                && serde_json::from_str::<Value>(&m.content).ok().is_some_and(
                                    |v| {
                                        v.get("dry_run").and_then(|b| b.as_bool()) == Some(true)
                                            && v.get("validated").and_then(|b| b.as_bool())
                                                == Some(true)
                                    },
                                )
                        });
                    let gate_prompt = latest_real_user_prompt(&messages, &job);
                    let enforce_prompt_intent = !effective_llm.model_name().starts_with("scripted")
                        || !deliverable_gate::detect_prompt_created_office_extensions(
                            &gate_prompt,
                            job.input_path.as_deref(),
                        )
                        .is_empty();
                    if !is_validated_dry_run {
                        let gate_ws = PathBuf::from(&job.workspace);
                        let gate_initial = initial_workspace_files.clone();
                        let gate_touched = touched_files.clone();
                        let gate_input = job.input_path.clone();
                        let gate_flow = flow.cloned();
                        let gate_reply = resp.content.clone();
                        let gate_issues = tokio::task::spawn_blocking(move || {
                            deliverable_gate::evaluate_job_deliverable_gate(
                                &gate_ws,
                                &gate_initial,
                                &gate_touched,
                                &gate_prompt,
                                gate_input.as_deref(),
                                gate_flow.as_ref(),
                                &gate_reply,
                                enforce_prompt_intent,
                            )
                        })
                        .await
                        .unwrap_or_default();
                        for gi in gate_issues {
                            if !issues
                                .iter()
                                .any(|e| e.file_path == gi.file_path && e.message == gi.message)
                            {
                                issues.push(gi);
                            }
                        }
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
                        let vis = verify_visual_with_apps_dir(
                            Path::new(&job.workspace),
                            Some(&self.paths.apps_dir),
                            &touched_files,
                            vision_opt,
                            vision_enabled,
                        )
                        .await;
                        if !vis.previews.is_empty() || !vis.warnings.is_empty() {
                            append_trace(
                                &self.paths.traces_dir,
                                &job.id,
                                "visual_preview_rendered",
                                json!({ "previews": vis.previews, "warnings": vis.warnings }),
                            )?;
                        }
                        issues.extend(vis.issues);
                    }

                    if issues.is_empty() {
                        job.status = JobStatus::Completed;
                        job.messages_json = serde_json::to_string(&strip_ephemeral_nudges(&messages))?;
                        self.storage.update_job(&job)?;
                        let active_tools = active_tools_from_router(&dynamic_router);
                        persist_externalized_state_artifact(
                            &self.paths.scratch_dir,
                            &job.id,
                            Path::new(&job.workspace),
                            &job_promised_files,
                            &craft_tracker,
                            &self.storage,
                        );
                        persist_single_agent_session_handoff_checkpoint(
                            &self.storage,
                            &self.paths.scratch_dir,
                            &job,
                            &messages,
                            &job_promised_files,
                            &checkpoint_state,
                            &active_tools,
                            "completed",
                            "ready_for_followup",
                            &[],
                            Some(job.step_count),
                        )?;
                        if routing_cache_dirty
                            && let Some(ref cache) = routing_cache
                        {
                            persist_routing_cache_best_effort(cache, &routing_cache_path);
                        }
                        append_trace(
                            &self.paths.traces_dir,
                            &job.id,
                            "job_completed",
                            json!({
                                "steps": job.step_count,
                                "turn_steps": turn_steps,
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
                        job.messages_json = serde_json::to_string(&strip_ephemeral_nudges(&messages))?;
                        self.storage.update_job(&job)?;
                        let active_tools = active_tools_from_router(&dynamic_router);
                        persist_task_checkpoint(
                            &self.storage,
                            &job.id,
                            job.step_count,
                            &checkpoint_state,
                            &active_tools,
                            "failed",
                        )?;
                        if routing_cache_dirty
                            && let Some(ref cache) = routing_cache
                        {
                            persist_routing_cache_best_effort(cache, &routing_cache_path);
                        }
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

            // Batch Preflight Gate *before* parallel ReadOnly prefetch or any side effects:
            // If any call in this assistant turn fails preflight (hidden Tier-3 Craft tool,
            // unknown tool, wrong file type, schema/arg trap, invalid subcommand) and budget
            // allows, rewind the assistant turn cleanly without burning `turn_steps`.
            if self.config.enable_preflight_validation && dynamic_router.is_some() {
                let mut rewind_trigger: Option<(
                    String,
                    Value,
                    tool_retry::WrongToolKind,
                    String,
                    Vec<String>,
                    Vec<String>,
                    Option<mcp_router::ValidationFeedback>,
                )> = None;
                for tc in &tool_calls_to_run {
                    let guard_blocked =
                        check_command_guard_with_live_tools(&tc.name, &tc.arguments, &tools)
                            .is_blocked();
                    let cand_schema = resolve_tool_schema(
                        &tc.name,
                        dynamic_router.as_ref().map(|(r, _, _)| r.as_ref()),
                        &schema_map,
                        &tools,
                    )
                    .or_else(|| {
                        self.tool_registry
                            .as_ref()
                            .and_then(|l| l.read().ok())
                            .and_then(|g| g.parse_input_schema(&tc.name).ok())
                    });
                    let verdict = tool_retry::classify_preflight_call(
                        &tc.name,
                        &tc.arguments,
                        &tools,
                        &effective_mcp_servers,
                        is_direct_text,
                        cand_schema.as_ref(),
                        &preflight,
                        dynamic_router.as_ref().map(|(r, _, _)| r.as_ref()),
                        dynamic_router.as_ref().map(|(_, _, st)| st),
                        dynamic_subtool_snapshot.as_deref(),
                    );
                    if guard_blocked
                        && !matches!(
                            verdict,
                            tool_retry::ToolCallVerdict::RetryRewind {
                                kind: tool_retry::WrongToolKind::Tier3HiddenRedirect,
                                ..
                            }
                        )
                    {
                        // Let the main tool loop record a deterministic `validation_error` step
                        // with structured feedback instead of rewinding or touching MCP.
                        continue;
                    }
                    if let tool_retry::ToolCallVerdict::RetryRewind {
                        kind,
                        reason,
                        suggested_tools,
                        pin_unminified,
                    } = verdict
                        && retry_budget.can_rewind(&tc.name)
                    {
                        let fb = if kind == tool_retry::WrongToolKind::SchemaOrArgTrap {
                            cand_schema.as_ref().and_then(|s| {
                                match preflight.validate(&tc.name, s, &tc.arguments) {
                                    Ok(mcp_router::ValidationOutcome::Invalid(f)) => Some(f),
                                    _ => None,
                                }
                            })
                        } else {
                            None
                        };
                        rewind_trigger = Some((
                            tc.name.clone(),
                            tc.arguments.clone(),
                            kind,
                            reason,
                            suggested_tools,
                            pin_unminified,
                            fb,
                        ));
                        break;
                    }
                }
                if let Some((bad_tool, bad_args, kind, reason, mut suggested, pin_unminified, fb_opt)) =
                    rewind_trigger
                {
                    if let Some(ref fb) = fb_opt {
                        friction_tracker.record_validation_failure(&bad_tool, fb);
                    }
                    retry_budget.record_rewind(&bad_tool);
                    if messages
                        .last()
                        .is_some_and(|m| m.role == MessageRole::Assistant)
                    {
                        messages.pop();
                    }
                    let extra_unlocks = tool_retry::compute_reroute_unlocks(
                        kind,
                        &bad_tool,
                        &bad_args,
                        &tools,
                        dynamic_router.as_ref().map(|(_, ret, _)| ret.as_ref()),
                    );
                    for u in extra_unlocks {
                        if !suggested.contains(&u) {
                            suggested.push(u);
                        }
                    }
                    if let Some((ref reg, _, ref mut sticky)) = dynamic_router {
                        for u in &suggested {
                            if reg.index_of(u).is_some() {
                                sticky.unlock(u);
                            }
                        }
                        for p in &pin_unminified {
                            sticky.unlock_pinned_unminified(p);
                        }
                    }
                    messages.retain(|m| !is_ephemeral_tool_retry_nudge(m));
                    messages.push(Message::user(tool_retry::build_retry_nudge(
                        &bad_tool,
                        kind,
                        &reason,
                        &suggested,
                    )));
                    append_trace(
                        &self.paths.traces_dir,
                        &job.id,
                        "tool_preflight_rewind",
                        json!({
                            "tool": bad_tool,
                            "kind": format!("{kind:?}"),
                            "reason": reason,
                            "suggested_tools": suggested,
                            "pin_unminified": pin_unminified,
                            "turn_rewinds_used": retry_budget.turn_rewinds_used(),
                        }),
                    )?;
                    continue;
                }
            }
            retry_budget.begin_new_turn();

            let mut turn_used_reg_tools: Vec<String> = Vec::new();
            let mut prefetched_ro_results: HashMap<usize, (agent_mcp::Result<agent_mcp::McpCallResult>, i64)> =
                HashMap::new();
            for (tc_idx, tc) in tool_calls_to_run.iter().enumerate() {
                // Concurrently execute maximal runs of >=2 consecutive read-only, non-approval,
                // non-state-mutating tool calls starting at tc_idx (preserving causality & order).
                if !is_direct_text
                    && !prefetched_ro_results.contains_key(&tc_idx)
                    && tool_calls_to_run.len() > tc_idx + 1
                {
                    let mut batch: Vec<(usize, String, Value)> = Vec::new();
                    for (j, cand) in tool_calls_to_run.iter().enumerate().skip(tc_idx) {
                        if mcp_router::is_meta_tool(&cand.name)
                            || check_command_guard_with_live_tools(
                                &cand.name,
                                &cand.arguments,
                                &tools,
                            )
                            .is_blocked()
                            || cand.name.starts_with("board__")
                            || cand.name.starts_with("checkpoint__")
                        {
                            break;
                        }
                        let Ok((PolicyDecision::Allow, norm_args)) = policy.evaluate(
                            &cand.name,
                            &cand.arguments,
                            Path::new(&job.workspace),
                            job.input_path.as_deref().map(Path::new),
                            job.tainted,
                        ) else {
                            break;
                        };
                        if policy.classify_with_args(&cand.name, &norm_args)
                            != PermissionTier::ReadOnly
                        {
                            break;
                        }
                        if guard::is_taint_source_with_args(
                            &cand.name,
                            &cand.arguments,
                            &self.business_servers,
                        ) {
                            // Never prefetch subsequent tool calls concurrently past a taint source.
                            break;
                        }
                        if is_memoizable_readonly_tool(&cand.name) {
                            let canon = canonicalize_json_value(&norm_args);
                            if ro_memo_cache.get(&cand.name, &canon).is_some() {
                                break;
                            }
                        }
                        batch.push((j, cand.name.clone(), norm_args));
                    }
                    if batch.len() >= 2 {
                        let storage_ref = &self.storage;
                        let mcp_ref = &self.mcp;
                        let hybrid_ref = &self.hybrid_executor;
                        let research_ref = self.research_executor.as_deref();
                        let scratch_ref = &self.paths.scratch_dir;
                        let ws_path = Path::new(&job.workspace);
                        let job_id_ref = job.id.as_str();
                        let allowed_reads_for_job = build_allowed_read_dirs_for_job(
                            &self.allowed_read_dirs,
                            job.input_path.as_deref(),
                        );
                        let allowed_reads_ref = allowed_reads_for_job.as_slice();
                        let max_chunk = self.config.max_file_chunk_bytes;
                        let futs = batch.into_iter().map(|(idx, name, args)| async move {
                            let t0 = Instant::now();
                            let res = dispatch_tool_call_with_read_dirs(
                                storage_ref,
                                mcp_ref,
                                hybrid_ref,
                                research_ref,
                                scratch_ref,
                                Some(ws_path),
                                allowed_reads_ref,
                                job_id_ref,
                                max_chunk,
                                &name,
                                &args,
                                true,
                            )
                            .await;
                            (idx, res, t0.elapsed().as_millis() as i64)
                        });
                        for (idx, res, ms) in futures::future::join_all(futs).await {
                            prefetched_ro_results.insert(idx, (res, ms));
                        }
                    }
                }
                let live = self.storage.get_job(&job.id)?;
                if matches!(live.status, JobStatus::Paused | JobStatus::Cancelled) {
                    job.status = live.status;
                    job.messages_json = serde_json::to_string(&strip_ephemeral_nudges(&messages))?;
                    self.storage.update_job(&job)?;
                    let cp_status = if job.status == JobStatus::Paused {
                        "paused"
                    } else {
                        "cancelled"
                    };
                    let active_tools = active_tools_from_router(&dynamic_router);
                    persist_externalized_state_artifact(
                        &self.paths.scratch_dir,
                        &job.id,
                        Path::new(&job.workspace),
                        &job_promised_files,
                        &craft_tracker,
                        &self.storage,
                    );
                    let next_action = if job.status == JobStatus::Paused {
                        "resume_from_pause"
                    } else {
                        "cancelled"
                    };
                    persist_single_agent_session_handoff_checkpoint(
                        &self.storage,
                        &self.paths.scratch_dir,
                        &job,
                        &messages,
                        &job_promised_files,
                        &checkpoint_state,
                        &active_tools,
                        cp_status,
                        next_action,
                        &[],
                        Some(job.step_count),
                    )?;
                    if routing_cache_dirty
                        && let Some(ref cache) = routing_cache
                    {
                        persist_routing_cache_best_effort(cache, &routing_cache_path);
                    }
                    return Ok(job);
                }

                let is_discovery_meta = mcp_router::is_meta_tool(&tc.name);
                if !is_discovery_meta && turn_steps >= self.config.max_steps {
                    if routing_cache_dirty
                        && let Some(ref cache) = routing_cache
                    {
                        persist_routing_cache_best_effort(cache, &routing_cache_path);
                    }
                    let active_tools = active_tools_from_router(&dynamic_router);
                    let err_msg = format!(
                        "Exceeded max_steps ({}) [turn_steps: {turn_steps}, job.step_count: {}, discovery_meta_steps: {discovery_meta_steps}]",
                        self.config.max_steps, job.step_count
                    );
                    return self.fail_job_with_checkpoint(
                        job,
                        messages,
                        err_msg,
                        Some((&checkpoint_state, &active_tools)),
                    );
                }

                job.step_count += 1;
                let step_no = job.step_count;
                let step_id = Uuid::new_v4().to_string();
                let started = Instant::now();
                let audit_turn = turn_no.max(1);

                if is_discovery_meta {
                    if discovery_meta_steps >= MAX_DISCOVERY_META_STEPS_PER_TURN {
                        let latency = started.elapsed().as_millis() as i64;
                        let budget_err = format!(
                            "ERROR: Discovery meta-tool budget exceeded ({discovery_meta_steps}/{MAX_DISCOVERY_META_STEPS_PER_TURN} in this turn). Stop searching/activating domains and execute the task using your currently active tools."
                        );
                        self.storage.insert_step(&Step {
                            id: step_id,
                            job_id: job.id.clone(),
                            step_no,
                            phase: "executing".to_string(),
                            tool_name: Some(tc.name.clone()),
                            args_json: Some(tc.arguments.to_string()),
                            result_ref: Some(budget_err.clone()),
                            status: "policy_denied".to_string(),
                            latency_ms: latency,
                            created_at: Utc::now(),
                        })?;
                        append_trace(
                            &self.paths.traces_dir,
                            &job.id,
                            "discovery_budget_exceeded",
                            json!({
                                "step_no": step_no,
                                "tool": tc.name,
                                "discovery_meta_steps": discovery_meta_steps,
                                "cap": MAX_DISCOVERY_META_STEPS_PER_TURN,
                            }),
                        )?;
                        best_effort_append_chat_log(
                            &self.storage,
                            &NewChatLogEntry::tool_call(
                                &job.id,
                                audit_turn,
                                "tool",
                                format!("Discovery budget exceeded for {}", tc.name),
                                &tc.name,
                            )
                            .with_tool_args_json(tc.arguments.to_string())
                            .with_tool_result_summary(context::truncate_for_prompt(
                                &budget_err,
                                500,
                            ))
                            .with_is_error(true)
                            .with_latency_ms(latency),
                        );
                        messages.push(Message::tool_result(&tc.name, tc.id.clone(), budget_err));
                        let active_tools = active_tools_from_router(&dynamic_router);
                        if let LoopAction::Fail(reason) = loop_detector.record_with_tier(
                            &tc.name,
                            &tc.arguments,
                            true,
                            false,
                        ) {
                            if routing_cache_dirty
                                && let Some(ref cache) = routing_cache
                            {
                                persist_routing_cache_best_effort(cache, &routing_cache_path);
                            }
                            return self.fail_job_with_checkpoint(
                                job,
                                messages,
                                reason,
                                Some((&checkpoint_state, &active_tools)),
                            );
                        }
                        persist_task_checkpoint(
                            &self.storage,
                            &job.id,
                            step_no,
                            &checkpoint_state,
                            &active_tools,
                            "executing",
                        )?;
                        continue;
                    }
                    discovery_meta_steps += 1;
                } else {
                    turn_steps += 1;
                }

                if is_direct_text && tools.is_empty() {
                    let deny_msg = format!(
                        "ERROR: Tool `{}` is not available in direct-text mode (no active tools loaded for this turn). Answer directly in plain text without calling tools.",
                        tc.name
                    );
                    let latency = started.elapsed().as_millis() as i64;
                    self.storage.insert_step(&Step {
                        id: step_id,
                        job_id: job.id.clone(),
                        step_no,
                        phase: "executing".to_string(),
                        tool_name: Some(tc.name.clone()),
                        args_json: Some(tc.arguments.to_string()),
                        result_ref: Some(deny_msg.clone()),
                        status: "policy_denied".to_string(),
                        latency_ms: latency,
                        created_at: Utc::now(),
                    })?;
                    best_effort_append_chat_log(
                        &self.storage,
                        &NewChatLogEntry::tool_call(
                            &job.id,
                            audit_turn,
                            "tool",
                            format!("Tool `{}` rejected in direct-text mode", tc.name),
                            &tc.name,
                        )
                        .with_tool_args_json(tc.arguments.to_string())
                        .with_tool_result_summary(context::truncate_for_prompt(&deny_msg, 500))
                        .with_is_error(true)
                        .with_latency_ms(latency),
                    );
                    messages.push(Message::tool_result(&tc.name, tc.id.clone(), deny_msg));
                    let active_tools = active_tools_from_router(&dynamic_router);
                    if let LoopAction::Fail(reason) = loop_detector.record_with_tier(
                        &tc.name,
                        &tc.arguments,
                        true,
                        false,
                    ) {
                        if routing_cache_dirty
                            && let Some(ref cache) = routing_cache
                        {
                            persist_routing_cache_best_effort(cache, &routing_cache_path);
                        }
                        return self.fail_job_with_checkpoint(
                            job,
                            messages,
                            reason,
                            Some((&checkpoint_state, &active_tools)),
                        );
                    }
                    continue;
                }

                // System 1 Pre-MCP Command & Schema Guard (0-token, deterministic):
                // Runs BEFORE schema lookup and MCP/CLI dispatch so nonexistent tools
                // (e.g. `photo__list_commands`, `photo__execute`) and known bad args/commands
                // are rejected immediately with structured self-correction feedback.
                if let mcp_router::CommandGuardOutcome::Blocked(violation) =
                    check_command_guard_with_live_tools(&tc.name, &tc.arguments, &tools)
                {
                    let latency = started.elapsed().as_millis() as i64;
                    let err_msg = violation.to_error_message();
                    self.storage.insert_step(&Step {
                        id: step_id,
                        job_id: job.id.clone(),
                        step_no,
                        phase: "executing".to_string(),
                        tool_name: Some(tc.name.clone()),
                        args_json: Some(tc.arguments.to_string()),
                        result_ref: Some(err_msg.clone()),
                        status: "validation_error".to_string(),
                        latency_ms: latency,
                        created_at: Utc::now(),
                    })?;
                    append_trace(
                        &self.paths.traces_dir,
                        &job.id,
                        "command_guard_blocked",
                        json!({
                            "step_no": step_no,
                            "tool": violation.tool_name,
                            "rule_id": violation.rule_id,
                            "reason": violation.reason,
                            "suggestions": violation.suggestions,
                            "no_blind_retry": violation.no_blind_retry,
                        }),
                    )?;
                    best_effort_append_chat_log(
                        &self.storage,
                        &NewChatLogEntry::tool_call(
                            &job.id,
                            audit_turn,
                            "tool",
                            format!("Command guard blocked {}", tc.name),
                            &tc.name,
                        )
                        .with_tool_args_json(tc.arguments.to_string())
                        .with_tool_result_summary(context::truncate_for_prompt(&err_msg, 500))
                        .with_is_error(true)
                        .with_latency_ms(latency),
                    );
                    messages.push(Message::tool_result(&tc.name, tc.id.clone(), err_msg));
                    let active_tools = active_tools_from_router(&dynamic_router);
                    if let LoopAction::Fail(reason) = loop_detector.record_with_tier(
                        &tc.name,
                        &tc.arguments,
                        true,
                        false,
                    ) {
                        if routing_cache_dirty
                            && let Some(ref cache) = routing_cache
                        {
                            persist_routing_cache_best_effort(cache, &routing_cache_path);
                        }
                        return self.fail_job_with_checkpoint(
                            job,
                            messages,
                            reason,
                            Some((&checkpoint_state, &active_tools)),
                        );
                    }
                    persist_task_checkpoint(
                        &self.storage,
                        &job.id,
                        step_no,
                        &checkpoint_state,
                        &active_tools,
                        "executing",
                    )?;
                    continue;
                }

                let tool_schema = resolve_tool_schema(
                    &tc.name,
                    dynamic_router.as_ref().map(|(r, _, _)| r.as_ref()),
                    &schema_map,
                    &tools,
                )
                .or_else(|| {
                    self.tool_registry
                        .as_ref()
                        .and_then(|l| l.read().ok())
                        .and_then(|g| g.parse_input_schema(&tc.name).ok())
                });

                if mcp_router::is_meta_tool(&tc.name) {
                    if self.config.enable_preflight_validation
                        && let Some(ref schema) = tool_schema
                        && let Ok(mcp_router::ValidationOutcome::Invalid(fb)) =
                            preflight.validate(&tc.name, schema, &tc.arguments)
                    {
                        let latency = started.elapsed().as_millis() as i64;
                        let err_msg = schema_assist::format_enriched_preflight_error(
                            &tc.name,
                            &tc.arguments,
                            &fb,
                            schema,
                            dynamic_subtool_snapshot.as_deref(),
                        );
                        self.storage.insert_step(&Step {
                            id: step_id,
                            job_id: job.id.clone(),
                            step_no,
                            phase: "executing".to_string(),
                            tool_name: Some(tc.name.clone()),
                            args_json: Some(tc.arguments.to_string()),
                            result_ref: Some(err_msg.clone()),
                            status: "validation_error".to_string(),
                            latency_ms: latency,
                            created_at: Utc::now(),
                        })?;
                        append_trace(
                            &self.paths.traces_dir,
                            &job.id,
                            "preflight_validation_failed",
                            json!({
                                "step_no": step_no,
                                "tool": tc.name,
                                "missing_required": fb.missing_required,
                                "type_mismatches": fb.type_mismatches,
                                "enum_violations": fb.enum_violations,
                                "other_errors": fb.other_errors,
                                "retry_hint": fb.retry_hint,
                            }),
                        )?;
                        best_effort_append_chat_log(
                            &self.storage,
                            &NewChatLogEntry::tool_call(
                                &job.id,
                                audit_turn,
                                "tool",
                                format!("Preflight validation failed for {}", tc.name),
                                &tc.name,
                            )
                            .with_tool_args_json(tc.arguments.to_string())
                            .with_tool_result_summary(context::truncate_for_prompt(&err_msg, 500))
                            .with_is_error(true)
                            .with_latency_ms(latency),
                        );
                    messages.push(Message::tool_result(&tc.name, tc.id.clone(), err_msg));
                    let active_tools = active_tools_from_router(&dynamic_router);
                    if let LoopAction::Fail(reason) =
                        loop_detector.record_with_tier(&tc.name, &tc.arguments, true, false)
                    {
                        if routing_cache_dirty
                            && let Some(ref cache) = routing_cache
                        {
                            persist_routing_cache_best_effort(cache, &routing_cache_path);
                        }
                        return self.fail_job_with_checkpoint(
                            job,
                            messages,
                            reason,
                            Some((&checkpoint_state, &active_tools)),
                        );
                    }
                    persist_task_checkpoint(
                        &self.storage,
                        &job.id,
                        step_no,
                        &checkpoint_state,
                        &active_tools,
                        "executing",
                    )?;
                    continue;
                }

                    let (meta_res_text, is_err, unlocked_tools) =
                        if let Some((_, ref retriever, ref mut sticky)) = dynamic_router {
                            let explicit_domain_requested = tc
                                .arguments
                                .get("domain")
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .is_some_and(|s| !s.is_empty());
                            let meta_server_filter = if explicit_domain_requested {
                                None
                            } else {
                                Some(effective_mcp_servers.as_slice())
                            };
                            match mcp_router::meta_tools::execute_meta_tool_with_subtools_for_servers(
                                &tc.name,
                                &tc.arguments,
                                retriever,
                                dynamic_subtool_snapshot.as_deref(),
                                meta_server_filter,
                                sticky,
                            ) {
                                Ok(out) => {
                                    let unlocked = out.unlocked_tools.clone();
                                    for tname in &unlocked {
                                        if let Some((srv, _)) = tname.split_once("__") {
                                            let srv_s = srv.to_string();
                                            if !effective_mcp_servers.iter().any(|s| s.eq_ignore_ascii_case(&srv_s)) {
                                                effective_mcp_servers.push(srv_s);
                                            }
                                        }
                                    }
                                    let text = serde_json::to_string(&out)
                                        .unwrap_or_else(|_| out.message.clone());
                                    (text, false, unlocked)
                                }
                                Err(err) => (format!("ERROR: {err}"), true, Vec::new()),
                            }
                        } else {
                            (
                                format!(
                                    "ERROR: Meta-tool `{}` requires dynamic tool registry.",
                                    tc.name
                                ),
                                true,
                                Vec::new(),
                            )
                        };

                    let latency = started.elapsed().as_millis() as i64;
                    if tc.name != mcp_router::META_TOOL_UNLOCK_RAW {
                        friction_tracker.record_discovery_meta_tool(
                            &tc.name,
                            &tc.arguments,
                            &unlocked_tools,
                            is_err,
                        );
                    }
                    let status = if is_err { "validation_error" } else { "ok" };
                    self.storage.insert_step(&Step {
                        id: step_id,
                        job_id: job.id.clone(),
                        step_no,
                        phase: "executing".to_string(),
                        tool_name: Some(tc.name.clone()),
                        args_json: Some(tc.arguments.to_string()),
                        result_ref: Some(meta_res_text.clone()),
                        status: status.to_string(),
                        latency_ms: latency,
                        created_at: Utc::now(),
                    })?;
                    append_trace(
                        &self.paths.traces_dir,
                        &job.id,
                        "meta_tool_call",
                        json!({
                            "step_no": step_no,
                            "tool": tc.name,
                            "is_error": is_err,
                            "unlocked_tools": unlocked_tools,
                            "latency_ms": latency,
                        }),
                    )?;
                    if tc.name == mcp_router::META_TOOL_UNLOCK_RAW && !is_err {
                        append_trace(
                            &self.paths.traces_dir,
                            &job.id,
                            "raw_escape_hatch_unlocked",
                            json!({
                                "step_no": step_no,
                                "domain": tc.arguments.get("domain").and_then(|v| v.as_str()).unwrap_or(""),
                                "reason": tc.arguments.get("reason").and_then(|v| v.as_str()).unwrap_or(""),
                                "unlocked_tools": unlocked_tools,
                            }),
                        )?;
                    }
                    best_effort_append_chat_log(
                        &self.storage,
                        &NewChatLogEntry::tool_call(
                            &job.id,
                            audit_turn,
                            "tool",
                            format!("Executed meta-tool {}", tc.name),
                            &tc.name,
                        )
                        .with_tool_args_json(tc.arguments.to_string())
                        .with_tool_result_summary(context::truncate_for_prompt(&meta_res_text, 500))
                        .with_is_error(is_err)
                        .with_latency_ms(latency),
                    );
                    let mut final_meta_text = meta_res_text;
                    let loop_action =
                        loop_detector.record_with_tier(&tc.name, &tc.arguments, is_err, true);
                    if let LoopAction::Warn(ref warn_msg) = loop_action {
                        final_meta_text.push_str(&format!("\n\n[System Warning: {warn_msg}]"));
                    }
                    messages.push(Message::tool_result(
                        &tc.name,
                        tc.id.clone(),
                        final_meta_text,
                    ));
                    let active_tools = active_tools_from_router(&dynamic_router);
                    if let LoopAction::Fail(reason) = loop_action {
                        if routing_cache_dirty
                            && let Some(ref cache) = routing_cache
                        {
                            persist_routing_cache_best_effort(cache, &routing_cache_path);
                        }
                        return self.fail_job_with_checkpoint(
                            job,
                            messages,
                            reason,
                            Some((&checkpoint_state, &active_tools)),
                        );
                    }
                    persist_task_checkpoint(
                        &self.storage,
                        &job.id,
                        step_no,
                        &checkpoint_state,
                        &active_tools,
                        "executing",
                    )?;
                    continue;
                }

                if self.config.enable_preflight_validation
                    && policy.classify_with_args(&tc.name, &tc.arguments) != PermissionTier::Disabled
                    && let Some(ref schema) = tool_schema
                {
                    match preflight.validate(&tc.name, schema, &tc.arguments) {
                        Ok(mcp_router::ValidationOutcome::Valid) => {}
                        Ok(mcp_router::ValidationOutcome::Invalid(fb)) => {
                            friction_tracker.record_validation_failure(&tc.name, &fb);
                            let latency = started.elapsed().as_millis() as i64;
                            let err_msg = schema_assist::format_enriched_preflight_error(
                                &tc.name,
                                &tc.arguments,
                                &fb,
                                schema,
                                dynamic_subtool_snapshot.as_deref(),
                            );
                            self.storage.insert_step(&Step {
                                id: step_id,
                                job_id: job.id.clone(),
                                step_no,
                                phase: "executing".to_string(),
                                tool_name: Some(tc.name.clone()),
                                args_json: Some(tc.arguments.to_string()),
                                result_ref: Some(err_msg.clone()),
                                status: "validation_error".to_string(),
                                latency_ms: latency,
                                created_at: Utc::now(),
                            })?;
                            append_trace(
                                &self.paths.traces_dir,
                                &job.id,
                                "preflight_validation_failed",
                                json!({
                                    "step_no": step_no,
                                    "tool": tc.name,
                                    "missing_required": fb.missing_required,
                                    "type_mismatches": fb.type_mismatches,
                                    "enum_violations": fb.enum_violations,
                                    "other_errors": fb.other_errors,
                                    "retry_hint": fb.retry_hint,
                                }),
                            )?;
                            best_effort_append_chat_log(
                                &self.storage,
                                &NewChatLogEntry::tool_call(
                                    &job.id,
                                    audit_turn,
                                    "tool",
                                    format!("Preflight validation failed for {}", tc.name),
                                    &tc.name,
                                )
                                .with_tool_args_json(tc.arguments.to_string())
                                .with_tool_result_summary(context::truncate_for_prompt(
                                    &err_msg, 500,
                                ))
                                .with_is_error(true)
                                .with_latency_ms(latency),
                            );
                            messages.push(Message::tool_result(&tc.name, tc.id.clone(), err_msg));
                            let active_tools = active_tools_from_router(&dynamic_router);
                            if let LoopAction::Fail(reason) = loop_detector.record_with_tier(
                                &tc.name,
                                &tc.arguments,
                                true,
                                false,
                            ) {
                                if routing_cache_dirty
                                    && let Some(ref cache) = routing_cache
                                {
                                    persist_routing_cache_best_effort(cache, &routing_cache_path);
                                }
                                return self.fail_job_with_checkpoint(
                                    job,
                                    messages,
                                    reason,
                                    Some((&checkpoint_state, &active_tools)),
                                );
                            }
                            persist_task_checkpoint(
                                &self.storage,
                                &job.id,
                                step_no,
                                &checkpoint_state,
                                &active_tools,
                                "executing",
                            )?;
                            continue;
                        }
                        Err(err) => {
                            tracing::debug!(
                                tool = %tc.name,
                                error = %err,
                                "preflight schema compilation skipped"
                            );
                        }
                    }
                }

                let eval = if matches!(
                    tc.name.as_str(),
                    "scratch__read_chunk"
                        | "read_temp_slice"
                        | "commit_execution_plan"
                        | builtin::ASK_USER_CLARIFICATION_TOOL
                ) {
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
                        best_effort_append_chat_log(
                            &self.storage,
                            &NewChatLogEntry::tool_call(
                                &job.id,
                                audit_turn,
                                "tool",
                                format!("Sandbox denied {}", tc.name),
                                &tc.name,
                            )
                            .with_tool_args_json(tc.arguments.to_string())
                            .with_tool_result_summary(context::truncate_for_prompt(&sandbox_err, 500))
                            .with_is_error(true)
                            .with_latency_ms(latency),
                        );
                        messages.push(Message::tool_result(
                            &tc.name,
                            tc.id.clone(),
                            format!("ERROR: {sandbox_err}"),
                        ));
                        let active_tools = active_tools_from_router(&dynamic_router);
                        if let LoopAction::Fail(reason) =
                            loop_detector.record_with_tier(&tc.name, &tc.arguments, true, false)
                        {
                            if routing_cache_dirty
                                && let Some(ref cache) = routing_cache
                            {
                                persist_routing_cache_best_effort(cache, &routing_cache_path);
                            }
                            return self.fail_job_with_checkpoint(
                                job,
                                messages,
                                reason,
                                Some((&checkpoint_state, &active_tools)),
                            );
                        }
                        persist_task_checkpoint(
                            &self.storage,
                            &job.id,
                            step_no,
                            &checkpoint_state,
                            &active_tools,
                            "executing",
                        )?;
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
                        best_effort_append_chat_log(
                            &self.storage,
                            &NewChatLogEntry::tool_call(
                                &job.id,
                                audit_turn,
                                "tool",
                                format!("Policy denied {}", tc.name),
                                &tc.name,
                            )
                            .with_tool_args_json(tc.arguments.to_string())
                            .with_tool_result_summary(context::truncate_for_prompt(&reason, 500))
                            .with_is_error(true)
                            .with_latency_ms(latency),
                        );
                        messages.push(Message::tool_result(
                            &tc.name,
                            tc.id.clone(),
                            format!("ERROR: {reason}"),
                        ));
                        let active_tools = active_tools_from_router(&dynamic_router);
                        if let LoopAction::Fail(reason) =
                            loop_detector.record_with_tier(&tc.name, &tc.arguments, true, false)
                        {
                            if routing_cache_dirty
                                && let Some(ref cache) = routing_cache
                            {
                                persist_routing_cache_best_effort(cache, &routing_cache_path);
                            }
                            return self.fail_job_with_checkpoint(
                                job,
                                messages,
                                reason,
                                Some((&checkpoint_state, &active_tools)),
                            );
                        }
                        persist_task_checkpoint(
                            &self.storage,
                            &job.id,
                            step_no,
                            &checkpoint_state,
                            &active_tools,
                            "executing",
                        )?;
                        continue;
                    }
                    Ok((
                        PolicyDecision::RequireApproval {
                            mut reason,
                            tainted_guard,
                            kind,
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
                        job.messages_json = serde_json::to_string(&strip_ephemeral_nudges(&messages))?;
                        self.storage.update_job(&job)?;
                        let active_tools = active_tools_from_router(&dynamic_router);
                        persist_externalized_state_artifact(
                            &self.paths.scratch_dir,
                            &job.id,
                            Path::new(&job.workspace),
                            &job_promised_files,
                            &craft_tracker,
                            &self.storage,
                        );
                        persist_single_agent_session_handoff_checkpoint(
                            &self.storage,
                            &self.paths.scratch_dir,
                            &job,
                            &messages,
                            &job_promised_files,
                            &checkpoint_state,
                            &active_tools,
                            "waiting_approval",
                            "awaiting_user_approval",
                            &[],
                            Some(step_no),
                        )?;
                        if routing_cache_dirty
                            && let Some(ref cache) = routing_cache
                        {
                            persist_routing_cache_best_effort(cache, &routing_cache_path);
                        }
                        append_trace(
                            &self.paths.traces_dir,
                            &job.id,
                            "approval_requested",
                            json!({
                                "step_no": step_no,
                                "tool": tc.name,
                                "tainted_guard": tainted_guard,
                                "approval_kind": kind,
                                "reason": reason,
                            }),
                        )?;
                        best_effort_append_chat_log(
                            &self.storage,
                            &NewChatLogEntry::tool_call(
                                &job.id,
                                audit_turn,
                                "tool",
                                format!("Approval requested for {}", tc.name),
                                &tc.name,
                            )
                            .with_tool_args_json(norm_args.to_string())
                            .with_tool_result_summary(context::truncate_for_prompt(&reason, 500))
                            .with_is_error(false)
                            .with_latency_ms(latency),
                        );
                        // Keep active MCP servers pinned across WaitingApproval so the idle reaper
                        // never drops unsaved in-memory documents while waiting for human approval.
                        for srv in &mcp_servers {
                            self.mcp.pin_server(srv);
                            self.mcp.touch_server(srv);
                        }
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

                let is_read_only_call =
                    policy.classify_with_args(&tc.name, &normalized_args) == PermissionTier::ReadOnly;
                let memo_key_args = if is_read_only_call {
                    Some(canonicalize_json_value(&normalized_args))
                } else {
                    None
                };

                if let Err(guard_err) =
                    discovery_guard.check_and_record(&tc.name, &normalized_args)
                {
                    let latency = started.elapsed().as_millis() as i64;
                    self.storage.insert_step(&Step {
                        id: step_id,
                        job_id: job.id.clone(),
                        step_no,
                        phase: "executing".to_string(),
                        tool_name: Some(tc.name.clone()),
                        args_json: Some(normalized_args.to_string()),
                        result_ref: Some(guard_err.clone()),
                        status: "policy_denied".to_string(),
                        latency_ms: latency,
                        created_at: Utc::now(),
                    })?;
                    append_trace(
                        &self.paths.traces_dir,
                        &job.id,
                        "discovery_tool_blocked",
                        json!({
                            "step_no": step_no,
                            "tool": tc.name,
                            "reason": guard_err,
                        }),
                    )?;
                    messages.push(Message::tool_result(
                        &tc.name,
                        tc.id.clone(),
                        format!("ERROR: {guard_err}"),
                    ));
                    let active_tools = active_tools_from_router(&dynamic_router);
                    if let LoopAction::Fail(reason) =
                        loop_detector.record_with_tier(&tc.name, &normalized_args, true, false)
                    {
                        if routing_cache_dirty
                            && let Some(ref cache) = routing_cache
                        {
                            persist_routing_cache_best_effort(cache, &routing_cache_path);
                        }
                        return self.fail_job_with_checkpoint(
                            job,
                            messages,
                            reason,
                            Some((&checkpoint_state, &active_tools)),
                        );
                    }
                    persist_task_checkpoint(
                        &self.storage,
                        &job.id,
                        step_no,
                        &checkpoint_state,
                        &active_tools,
                        "executing",
                    )?;
                    continue;
                }

                if is_read_only_call
                    && is_memoizable_readonly_tool(&tc.name)
                    && let Some(ref canon_args) = memo_key_args
                    && let Some((orig_step, preview)) = ro_memo_cache.get(&tc.name, canon_args)
                {
                    let srv = memo_server_of(&tc.name, &normalized_args);
                    let cached_reply = format!(
                        "[Cached from step {orig_step}: identical read-only call `{}` already executed in this turn with no intervening mutations on `{srv}`. Summary: {preview}]",
                        tc.name
                    );
                    self.storage.insert_step(&Step {
                        id: step_id,
                        job_id: job.id.clone(),
                        step_no,
                        phase: "executing".to_string(),
                        tool_name: Some(tc.name.clone()),
                        args_json: Some(normalized_args.to_string()),
                        result_ref: Some(cached_reply.clone()),
                        status: "ok".to_string(),
                        latency_ms: 0,
                        created_at: Utc::now(),
                    })?;
                    append_trace(
                        &self.paths.traces_dir,
                        &job.id,
                        "tool_cache_hit",
                        json!({
                            "step_no": step_no,
                            "tool": tc.name,
                            "cached_from_step": orig_step,
                        }),
                    )?;
                    let mut final_cached = cached_reply;
                    let loop_action = loop_detector.record_with_tier(
                        &tc.name,
                        &normalized_args,
                        false,
                        true,
                    );
                    if let LoopAction::Warn(ref warn_msg) = loop_action {
                        final_cached.push_str(&format!("\n\n[System Warning: {warn_msg}]"));
                    }
                    messages.push(Message::tool_result(
                        &tc.name,
                        tc.id.clone(),
                        final_cached,
                    ));
                    let active_tools = active_tools_from_router(&dynamic_router);
                    if let LoopAction::Fail(reason) = loop_action {
                        if routing_cache_dirty
                            && let Some(ref cache) = routing_cache
                        {
                            persist_routing_cache_best_effort(cache, &routing_cache_path);
                        }
                        return self.fail_job_with_checkpoint(
                            job,
                            messages,
                            reason,
                            Some((&checkpoint_state, &active_tools)),
                        );
                    }
                    persist_task_checkpoint(
                        &self.storage,
                        &job.id,
                        step_no,
                        &checkpoint_state,
                        &active_tools,
                        "executing",
                    )?;
                    continue;
                }

                if tc.name == builtin::ASK_USER_CLARIFICATION_TOOL {
                    let latency = started.elapsed().as_millis() as i64;
                    let req = match builtin::parse_ask_user_clarification(&normalized_args) {
                        Ok(r) => r,
                        Err(err) => {
                            let err_msg = format!("ERROR: Invalid ask_user_clarification: {err}");
                            self.storage.insert_step(&Step {
                                id: step_id,
                                job_id: job.id.clone(),
                                step_no,
                                phase: "executing".to_string(),
                                tool_name: Some(tc.name.clone()),
                                args_json: Some(normalized_args.to_string()),
                                result_ref: Some(err_msg.clone()),
                                status: "error".to_string(),
                                latency_ms: latency,
                                created_at: Utc::now(),
                            })?;
                            messages.push(Message::tool_result(&tc.name, tc.id.clone(), err_msg));
                            continue;
                        }
                    };
                    let prior_rounds = self
                        .storage
                        .count_clarification_rounds(&job.id)
                        .unwrap_or(0);
                    let sig = builtin::clarification_question_signature(&req.questions);
                    let dup_round = self
                        .storage
                        .list_clarifications_for_job(&job.id)
                        .unwrap_or_default()
                        .iter()
                        .any(|c| {
                            c.parse_questions()
                                .ok()
                                .is_some_and(|qs| builtin::clarification_question_signature(&qs) == sig)
                        });
                    if prior_rounds >= builtin::MAX_CLARIFICATION_ROUNDS_PER_JOB || dup_round {
                        let cap_payload = json!({
                            "status": "cap_reached",
                            "round_count": prior_rounds,
                            "duplicate_questions": dup_round,
                            "instruction": "Proceed immediately using stated defaults and clearly disclose assumptions."
                        })
                        .to_string();
                        self.storage.insert_step(&Step {
                            id: step_id,
                            job_id: job.id.clone(),
                            step_no,
                            phase: "executing".to_string(),
                            tool_name: Some(tc.name.clone()),
                            args_json: Some(normalized_args.to_string()),
                            result_ref: Some(cap_payload.clone()),
                            status: "cap_reached".to_string(),
                            latency_ms: latency,
                            created_at: Utc::now(),
                        })?;
                        append_trace(
                            &self.paths.traces_dir,
                            &job.id,
                            "clarification_cap_reached",
                            json!({
                                "step_no": step_no,
                                "prior_rounds": prior_rounds,
                                "duplicate_questions": dup_round,
                            }),
                        )?;
                        messages.push(Message::tool_result(
                            &tc.name,
                            tc.id.clone(),
                            cap_payload,
                        ));
                        continue;
                    }

                    let round_no = prior_rounds + 1;
                    let questions_json = serde_json::to_string(&req.questions)?;
                    let clar = self.storage.create_clarification(&NewClarification {
                        id: None,
                        job_id: job.id.clone(),
                        session_id: None,
                        round_no,
                        domain: req.domain.clone(),
                        reason: req.reason.clone(),
                        questions_json,
                    })?;
                    self.storage.insert_step(&Step {
                        id: step_id,
                        job_id: job.id.clone(),
                        step_no,
                        phase: "executing".to_string(),
                        tool_name: Some(tc.name.clone()),
                        args_json: Some(normalized_args.to_string()),
                        result_ref: Some(format!("Awaiting user clarification (round {round_no})")),
                        status: "awaiting_input".to_string(),
                        latency_ms: latency,
                        created_at: Utc::now(),
                    })?;
                    job.status = JobStatus::AwaitingInput;
                    job.messages_json = serde_json::to_string(&strip_ephemeral_nudges(&messages))?;
                    self.storage.update_job(&job)?;
                    let active_tools = active_tools_from_router(&dynamic_router);
                    persist_externalized_state_artifact(
                        &self.paths.scratch_dir,
                        &job.id,
                        Path::new(&job.workspace),
                        &job_promised_files,
                        &craft_tracker,
                        &self.storage,
                    );
                    persist_single_agent_session_handoff_checkpoint(
                        &self.storage,
                        &self.paths.scratch_dir,
                        &job,
                        &messages,
                        &job_promised_files,
                        &checkpoint_state,
                        &active_tools,
                        "awaiting_input",
                        "awaiting_user_clarification",
                        &[],
                        Some(step_no),
                    )?;
                    if routing_cache_dirty
                        && let Some(ref cache) = routing_cache
                    {
                        persist_routing_cache_best_effort(cache, &routing_cache_path);
                    }
                    append_trace(
                        &self.paths.traces_dir,
                        &job.id,
                        "clarification_requested",
                        json!({
                            "step_no": step_no,
                            "clarification_id": clar.id,
                            "round_no": round_no,
                            "domain": req.domain,
                            "question_count": req.questions.len(),
                        }),
                    )?;
                    return Ok(job);
                }

                let mut cad_pre_reset_note: Option<String> = None;
                let mut dispatch_args = normalized_args.clone();
                if tc.name.eq_ignore_ascii_case("cad__new_drawing") {
                    if let Some(obj) = dispatch_args.as_object_mut() {
                        obj.remove("confirm_discard");
                    }
                    if craft_tracker.needs_cad_pre_reset_checkpoint(&tc.name, &normalized_args) {
                        let cp_path =
                            craft_tracker.next_cad_pre_reset_path(Path::new(&job.workspace));
                        if let Some(parent) = cp_path.parent()
                            && !parent.as_os_str().is_empty()
                        {
                            let _ = fs::create_dir_all(parent);
                        }
                        let cp_path_str = cp_path.to_string_lossy().to_string();
                        let allowed_reads = build_allowed_read_dirs_for_job(
                            &self.allowed_read_dirs,
                            job.input_path.as_deref(),
                        );
                        let cp_res = dispatch_tool_call_with_read_dirs(
                            &self.storage,
                            &self.mcp,
                            &self.hybrid_executor,
                            self.research_executor.as_deref(),
                            &self.paths.scratch_dir,
                            Some(Path::new(&job.workspace)),
                            &allowed_reads,
                            &job.id,
                            self.config.max_file_chunk_bytes,
                            "cad__save",
                            &json!({ "path": cp_path_str }),
                            false,
                        )
                        .await;
                        let cp_ok = matches!(cp_res, Ok(ref r) if !r.is_error)
                            && fs::metadata(&cp_path)
                                .is_ok_and(|m| m.is_file() && m.len() > 0);
                        if cp_ok {
                            craft_tracker.record_cad_pre_reset_checkpoint();
                            cad_pre_reset_note = Some(format!(
                                "[Pre-Reset Guard] Auto-checkpointed unsaved CAD drawing to `{cp_path_str}` before resetting with `cad__new_drawing`."
                            ));
                            append_trace(
                                &self.paths.traces_dir,
                                &job.id,
                                "cad_pre_reset_checkpoint",
                                json!({
                                    "step_no": step_no,
                                    "path": cp_path_str,
                                    "reset_count": craft_tracker.cad_reset_count(),
                                }),
                            )?;
                        } else {
                            let cp_err = match cp_res {
                                Ok(r) if r.is_error => r.text,
                                Ok(_) => "checkpoint file was empty or missing after save".to_string(),
                                Err(e) => e.to_string(),
                            };
                            let guard_msg = format!(
                                "GUARDRAIL: Refused `cad__new_drawing` because unsaved CAD entities exist and automatic pre-reset checkpoint to `{cp_path_str}` failed ({cp_err}). Call `cad__save` first to preserve your work, or retry `cad__new_drawing` with `{{\"confirm_discard\": true}}`."
                            );
                            append_trace(
                                &self.paths.traces_dir,
                                &job.id,
                                "cad_pre_reset_blocked",
                                json!({
                                    "step_no": step_no,
                                    "path": cp_path_str,
                                    "error": cp_err,
                                }),
                            )?;
                            self.storage.insert_step(&Step {
                                id: Uuid::new_v4().to_string(),
                                job_id: job.id.clone(),
                                step_no,
                                phase: "executing".to_string(),
                                tool_name: Some(tc.name.clone()),
                                args_json: Some(normalized_args.to_string()),
                                result_ref: Some(guard_msg.clone()),
                                status: "guardrail_blocked".to_string(),
                                latency_ms: started.elapsed().as_millis() as i64,
                                created_at: Utc::now(),
                            })?;
                            messages.push(Message::tool_result(
                                &tc.name,
                                tc.id.clone(),
                                guard_msg,
                            ));
                            continue;
                        }
                    }
                }

                let (call_res, latency) = if let Some(prefetched) = prefetched_ro_results.remove(&tc_idx) {
                    prefetched
                } else if tc.name == parallel_dag::ORCHESTRATOR_SPAWN_SUBAGENTS_TOOL {
                    let res = self
                        .execute_spawn_subagents_tool(
                            &job,
                            &dispatch_args,
                        )
                        .await;
                    (Ok(res), started.elapsed().as_millis() as i64)
                } else {
                    let allowed_reads = build_allowed_read_dirs_for_job(
                        &self.allowed_read_dirs,
                        job.input_path.as_deref(),
                    );
                    let res = dispatch_tool_call_with_read_dirs(
                        &self.storage,
                        &self.mcp,
                        &self.hybrid_executor,
                        self.research_executor.as_deref(),
                        &self.paths.scratch_dir,
                        Some(Path::new(&job.workspace)),
                        &allowed_reads,
                        &job.id,
                        self.config.max_file_chunk_bytes,
                        &tc.name,
                        &dispatch_args,
                        is_read_only_call,
                    )
                    .await;
                    (res, started.elapsed().as_millis() as i64)
                };

                match call_res {
                    Ok(mut res) => {
                        if let Some(note) = cad_pre_reset_note.take() {
                            if !res.text.is_empty() {
                                res.text.push_str("\n\n");
                            }
                            res.text.push_str(&note);
                        }
                        let batch_failure = promote_batch_failure_if_needed(&tc.name, &mut res);
                        if res.is_error {
                            friction_tracker.record_execution_failure(&tc.name, &res.text);
                        }
                        if res.is_error && !is_builtin_tool(&tc.name) {
                            res.text = schema_assist::format_enriched_mcp_error(
                                &tc.name,
                                &normalized_args,
                                &res.text,
                                tool_schema.as_ref(),
                                &tools,
                                dynamic_router.as_ref().map(|(r, _, _)| r.as_ref()),
                                dynamic_subtool_snapshot.as_deref(),
                            );
                        }
                        if let Some((completed_cnt, failed_cnt)) = batch_failure {
                            append_trace(
                                &self.paths.traces_dir,
                                &job.id,
                                "batch_partial_failure",
                                json!({
                                    "step_no": step_no,
                                    "tool": tc.name,
                                    "completed": completed_cnt,
                                    "failed": failed_cnt,
                                }),
                            )?;
                        }
                        let fallback_subtool_snap: Option<Arc<mcp_router::SubtoolIndex>> =
                            if dynamic_subtool_snapshot.is_none()
                                && !res.is_error
                                && context::unwrap_discovery_tool_call(&tc.name, &normalized_args)
                                    .is_some()
                            {
                                self.subtool_index.as_ref().and_then(|lock| {
                                    lock.read()
                                        .ok()
                                        .filter(|g| !g.is_empty())
                                        .map(|g| Arc::new(g.clone()))
                                })
                            } else {
                                None
                            };
                        let scoped_subtool_ref = dynamic_subtool_snapshot
                            .as_deref()
                            .or(fallback_subtool_snap.as_deref());
                        let job_query_for_compaction = latest_real_user_prompt(&messages, &job);
                        let processed = process_tool_success_scoped(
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
                            self.config.max_tool_result_tokens,
                            &job_query_for_compaction,
                            scoped_subtool_ref,
                        )?;
                        let mut result_for_llm = processed.text;
                        if let Some(ref offloaded_path) = processed.offloaded_path
                            && !checkpoint_state.temp_files.contains(offloaded_path)
                        {
                            checkpoint_state.temp_files.push(offloaded_path.clone());
                        }
                        if processed.offloaded && dynamic_router.is_none() {
                            ensure_scratch_tool_present(&mut tools);
                        }
                        if processed.tainted {
                            job.tainted = true;
                            job.updated_at = Utc::now();
                            self.storage.update_job(&job)?;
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
                        let srv = memo_server_of(&tc.name, &normalized_args);
                        if !is_read_only {
                            ro_memo_cache.invalidate_server(&srv);
                            if is_save_or_output_tool(&tc.name, &normalized_args) {
                                ro_memo_cache.invalidate_server("file");
                                ro_memo_cache.invalidate_server("doc");
                            }
                        } else if !res.is_error
                            && res.images.is_empty()
                            && is_memoizable_readonly_tool(&tc.name)
                            && let Some(canon_args) = memo_key_args
                        {
                            ro_memo_cache.insert(
                                tc.name.clone(),
                                canon_args,
                                step_no,
                                srv,
                                compact_memo_preview(&result_for_llm, 240),
                            );
                        }
                        if !res.is_error {
                            if tc.name == "commit_execution_plan"
                                && let Ok(plan) = builtin::parse_commit_execution_plan(&normalized_args)
                            {
                                checkpoint_state.committed_plan = Some(plan);
                            }
                            if is_save_or_output_tool(&tc.name, &normalized_args) {
                                turn_saved_output = true;
                            }
                            craft_tracker.record_tool_success(
                                &tc.name,
                                &normalized_args,
                                &res.text,
                                is_read_only,
                                Path::new(&job.workspace),
                            );
                            if let Some(reminder) = craft_tracker.take_save_early_reminder(
                                Path::new(&job.workspace),
                                &job_promised_files,
                            ) {
                                result_for_llm.push_str(&format!("\n\n{reminder}"));
                                append_trace(
                                    &self.paths.traces_dir,
                                    &job.id,
                                    "craft_save_early_reminder",
                                    json!({
                                        "step_no": step_no,
                                        "tool": tc.name,
                                        "reminder": reminder,
                                    }),
                                )?;
                            }
                            if let Some((ref reg, _, ref mut sticky)) = dynamic_router {
                                sticky.record_used(&tc.name);
                                if reg.index_of(&tc.name).is_some()
                                    && !turn_used_reg_tools.contains(&tc.name)
                                {
                                    turn_used_reg_tools.push(tc.name.clone());
                                }
                            }
                            let in_registry = dynamic_router
                                .as_ref()
                                .is_some_and(|(reg, _, _)| reg.index_of(&tc.name).is_some())
                                || self.tool_registry.as_ref().is_some_and(|lock| {
                                    lock.read()
                                        .map(|g| g.index_of(&tc.name).is_some())
                                        .unwrap_or(false)
                                });
                            let friction_events =
                                friction_tracker.on_tool_success(&tc.name, in_registry);
                            for ev in &friction_events {
                                let Some(proposal) = friction::try_synthesize_deterministic_proposal(ev)
                                else {
                                    continue;
                                };
                                append_trace(
                                    &self.paths.traces_dir,
                                    &job.id,
                                    "friction_detected",
                                    serde_json::to_value(ev)?,
                                )?;
                                if let Err(err) =
                                    self.storage.upsert_pending_routing_proposal(&proposal)
                                {
                                    tracing::warn!(
                                        job_id = %job.id,
                                        tool = %tc.name,
                                        error = %err,
                                        "best-effort routing proposal upsert failed"
                                    );
                                }
                            }
                        }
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
                        best_effort_append_chat_log(
                            &self.storage,
                            &NewChatLogEntry::tool_call(
                                &job.id,
                                audit_turn,
                                "tool",
                                format!("Executed {}", tc.name),
                                &tc.name,
                            )
                            .with_tool_args_json(normalized_args.to_string())
                            .with_tool_result_summary(context::truncate_for_prompt(
                                &result_for_llm,
                                500,
                            ))
                            .with_is_error(res.is_error)
                            .with_latency_ms(latency),
                        );

                        let mut post_call_loop_action: Option<LoopAction> = None;
                        if let tool_retry::ToolCallVerdict::ContinueWithHint {
                            kind,
                            hint,
                            suggested_tools,
                        } = tool_retry::classify_post_call_result(
                            &tc.name,
                            &normalized_args,
                            &res.text,
                            res.is_error,
                        ) {
                            if !result_for_llm.contains(&hint) {
                                result_for_llm.push_str(&format!("\n\n[Hint: {hint}]"));
                            }
                            if let Some((ref reg, _, ref mut sticky)) = dynamic_router {
                                for s in &suggested_tools {
                                    if reg.index_of(s).is_some() {
                                        sticky.unlock(s);
                                    }
                                }
                            }
                            if kind == tool_retry::WrongToolKind::SemanticEmptyOrWrongTool {
                                post_call_loop_action =
                                    Some(loop_detector.record_semantic_noop(&tc.name, &hint));
                            }
                        }
                        if tc.name == "pdf__render_preview" && !res.is_error {
                            let noop_act = loop_detector.record_semantic_noop(
                                &tc.name,
                                "Repeated `pdf__render_preview` calls waste turns; use `doc__pdf_extract` or 1x `ocr_recognize` instead.",
                            );
                            if !matches!(noop_act, LoopAction::Continue) {
                                post_call_loop_action = Some(noop_act);
                            }
                        }
                        let loop_action = match post_call_loop_action {
                            Some(LoopAction::Fail(reason)) => LoopAction::Fail(reason),
                            Some(LoopAction::Warn(w)) => {
                                result_for_llm.push_str(&format!("\n\n[System Warning: {w}]"));
                                loop_action
                            }
                            _ => loop_action,
                        };
                        let mut tool_msg =
                            Message::tool_result(&tc.name, tc.id.clone(), result_for_llm);
                        if !attached_images.is_empty() {
                            tool_msg.images = attached_images;
                        }
                        messages.push(tool_msg);

                        let active_tools = active_tools_from_router(&dynamic_router);
                        if let LoopAction::Fail(reason) = loop_action {
                            if routing_cache_dirty
                                && let Some(ref cache) = routing_cache
                            {
                                persist_routing_cache_best_effort(cache, &routing_cache_path);
                            }
                            return self.fail_job_with_checkpoint(
                                job,
                                messages,
                                reason,
                                Some((&checkpoint_state, &active_tools)),
                            );
                        }
                        persist_task_checkpoint(
                            &self.storage,
                            &job.id,
                            step_no,
                            &checkpoint_state,
                            &active_tools,
                            "executing",
                        )?;
                    }
                    Err(err) => {
                        let raw_err = format!("MCP call failed: {err}");
                        friction_tracker.record_execution_failure(&tc.name, &raw_err);
                        let err_msg = schema_assist::format_enriched_mcp_error(
                            &tc.name,
                            &normalized_args,
                            &raw_err,
                            tool_schema.as_ref(),
                            &tools,
                            dynamic_router.as_ref().map(|(r, _, _)| r.as_ref()),
                            dynamic_subtool_snapshot.as_deref(),
                        );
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
                        best_effort_append_chat_log(
                            &self.storage,
                            &NewChatLogEntry::tool_call(
                                &job.id,
                                audit_turn,
                                "tool",
                                format!("MCP error for {}", tc.name),
                                &tc.name,
                            )
                            .with_tool_args_json(normalized_args.to_string())
                            .with_tool_result_summary(context::truncate_for_prompt(&err_msg, 500))
                            .with_is_error(true)
                            .with_latency_ms(latency),
                        );
                        messages.push(Message::tool_result(&tc.name, tc.id.clone(), err_msg));

                        let active_tools = active_tools_from_router(&dynamic_router);
                        if let LoopAction::Fail(reason) = loop_detector.record_with_tier(
                            &tc.name,
                            &normalized_args,
                            true,
                            false,
                        ) {
                            if routing_cache_dirty
                                && let Some(ref cache) = routing_cache
                            {
                                persist_routing_cache_best_effort(cache, &routing_cache_path);
                            }
                            return self.fail_job_with_checkpoint(
                                job,
                                messages,
                                reason,
                                Some((&checkpoint_state, &active_tools)),
                            );
                        }
                        persist_task_checkpoint(
                            &self.storage,
                            &job.id,
                            step_no,
                            &checkpoint_state,
                            &active_tools,
                            "executing",
                        )?;
                    }
                }
            }

            if !turn_used_reg_tools.is_empty()
                && let Some(ref mut cache) = routing_cache
                && let Some(ref embedder) = dynamic_embedder
                && let Some((ref query, domain_hint, ref candidate_tools)) = last_turn_retrieval
            {
                let trimmed = query.trim();
                if !trimmed.is_empty() {
                    match embedder.embed_one(trimmed) {
                        Ok(query_vec) => {
                            let mut merged = Vec::with_capacity(
                                turn_used_reg_tools.len() + candidate_tools.len(),
                            );
                            for t in &turn_used_reg_tools {
                                if !merged.contains(t) {
                                    merged.push(t.clone());
                                }
                            }
                            for t in candidate_tools {
                                if !merged.contains(t) {
                                    merged.push(t.clone());
                                }
                            }
                            let mut filtered_merged = if let Some(dom) = domain_hint {
                                let has_dom_tools = dynamic_router.as_ref().is_some_and(|(reg, _, _)| {
                                    reg.entries.iter().any(|e| {
                                        e.domain == Some(dom) || dom.matches_server(&e.server_id)
                                    })
                                });
                                if has_dom_tools {
                                    merged
                                        .into_iter()
                                        .filter(|full_name| {
                                            dynamic_router.as_ref().is_some_and(|(reg, _, _)| {
                                                reg.index_of(full_name)
                                                    .and_then(|idx| reg.entries.get(idx))
                                                    .is_some_and(|e| {
                                                        e.domain == Some(dom)
                                                            || dom.matches_server(&e.server_id)
                                                            || (e.domain.is_none()
                                                                && is_builtin_tool(full_name))
                                                    })
                                            })
                                        })
                                        .collect()
                                } else {
                                    Vec::new()
                                }
                            } else {
                                merged
                            };
                            if !filtered_merged.is_empty() {
                                cache.record(query_vec, domain_hint, std::mem::take(&mut filtered_merged));
                                routing_cache_dirty = true;
                            }
                        }
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "failed to compute query embedding for routing cache record"
                            );
                        }
                    }
                }
            }
            // Defer routing_cache.bin flush until job completion/pause/error (not every turn).

            if !progress_nudge_sent
                && !turn_saved_output
                && self.config.max_steps >= 3
                && turn_steps < self.config.max_steps
                && turn_steps * 100 > self.config.max_steps * 60
            {
                let remaining = self.config.max_steps.saturating_sub(turn_steps);
                let needs_file_output = prompt_requires_file_or_image_output(
                    &latest_real_user_prompt(&messages, &job),
                );
                let nudge = if needs_file_output {
                    format!(
                        "[System Progress Notice: You have used {turn_steps}/{} steps in this turn ({remaining} step(s) remaining) without saving or exporting a final output file yet. Stop exploratory calls and immediately create, populate, and save/export the final deliverable inside the workspace.]",
                        self.config.max_steps
                    )
                } else {
                    format!(
                        "[System Progress Notice: You have used {turn_steps}/{} steps in this turn ({remaining} step(s) remaining). Stop additional exploratory or page-rendering calls and immediately synthesize your findings into a clear final response for the user.]",
                        self.config.max_steps
                    )
                };
                if let Some(last_msg) = messages.last_mut()
                    && matches!(last_msg.role, MessageRole::Tool | MessageRole::User)
                {
                    if !last_msg.content.is_empty() {
                        last_msg.content.push_str("\n\n");
                    }
                    last_msg.content.push_str(&nudge);
                    progress_nudge_sent = true;
                    append_trace(
                        &self.paths.traces_dir,
                        &job.id,
                        "progress_nudge",
                        json!({
                            "turn_steps": turn_steps,
                            "max_steps": self.config.max_steps,
                            "remaining_steps": remaining,
                        }),
                    )?;
                }
            }

            if should_send_design_save_nudge_80pct(
                design_save_nudge_sent,
                !craft_tracker.has_dirty_handles() && turn_saved_output,
                turn_steps,
                self.config.max_steps,
                craft_tracker.has_design_activity()
                    || effective_mcp_servers
                        .iter()
                        .any(|s| matches!(s.to_ascii_lowercase().as_str(), "cad" | "solid" | "vector")),
            ) {
                let remaining = self.config.max_steps.saturating_sub(turn_steps);
                let save_hint = if effective_mcp_servers.iter().any(|s| s.eq_ignore_ascii_case("solid"))
                    && effective_mcp_servers.iter().any(|s| s.eq_ignore_ascii_case("cad"))
                {
                    "`cad__save` + `cad__render` (2D) and `solid__call_command` (`file.save`/`file.export`) + `solid__screenshot` (3D)"
                } else if effective_mcp_servers.iter().any(|s| s.eq_ignore_ascii_case("solid")) {
                    "`solid__call_command` (`file.save`/`file.export`) + `solid__screenshot`"
                } else if effective_mcp_servers.iter().any(|s| s.eq_ignore_ascii_case("vector"))
                    && !effective_mcp_servers.iter().any(|s| s.eq_ignore_ascii_case("cad"))
                {
                    "`vector__save_file` + `vector__export`"
                } else {
                    "`cad__save` + `cad__render`"
                };
                let nudge80 = format!(
                    "[MANDATORY 80% SAVE/EXPORT NUDGE] You have used {turn_steps}/{} steps ({remaining} step(s) left) in a CAD/3D workflow with no saved output yet. Stop editing or resetting and IMMEDIATELY persist & preview your current deliverable using {save_hint}.",
                    self.config.max_steps
                );
                if let Some(last_msg) = messages.last_mut()
                    && matches!(last_msg.role, MessageRole::Tool | MessageRole::User)
                {
                    if !last_msg.content.is_empty() {
                        last_msg.content.push_str("\n\n");
                    }
                    last_msg.content.push_str(&nudge80);
                    design_save_nudge_sent = true;
                    append_trace(
                        &self.paths.traces_dir,
                        &job.id,
                        "design_save_80pct_nudge",
                        json!({
                            "turn_steps": turn_steps,
                            "max_steps": self.config.max_steps,
                            "remaining_steps": remaining,
                        }),
                    )?;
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
        let _waiting_pin_release = WaitingApprovalPinRelease::from_job(&self.mcp, &job);
        let pending = self
            .storage
            .get_pending_approval(job_id)?
            .ok_or_else(|| HarnessError::MissingPendingApproval(job_id.to_string()))?;

        let reviewer_note = note.clone();
        self.storage
            .decide_approval(&pending.id, ApprovalDecision::Approved, note)?;

        let mut messages: Vec<Message> = serde_json::from_str(&job.messages_json)?;
        let turn_steps = if job.step_count == 0 {
            0
        } else {
            count_current_turn_execution_steps(&messages).min(job.step_count.max(0) as usize)
        };
        if turn_steps >= self.config.max_steps {
            let err_msg = format!(
                "Exceeded max_steps ({}) [turn_steps: {turn_steps}, job.step_count: {}]",
                self.config.max_steps, job.step_count
            );
            return self.fail_job(job, messages, err_msg);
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
        let (exec_args, mut res) = if pending.tool_name == "request_user_checkpoint" {
            let checkpoint_res = match builtin::parse_request_user_checkpoint(&args) {
                Ok(req) => McpCallResult {
                    text: builtin::format_checkpoint_approved_result(
                        &req,
                        reviewer_note.as_deref(),
                    ),
                    is_error: false,
                    images: Vec::new(),
                    structured: None,
                },
                Err(err) => McpCallResult {
                    text: format!("ERROR: Invalid request_user_checkpoint: {err}"),
                    is_error: true,
                    images: Vec::new(),
                    structured: None,
                },
            };
            (args, checkpoint_res)
        } else {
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

            let allowed_reads = build_allowed_read_dirs_for_job(
                &self.allowed_read_dirs,
                job.input_path.as_deref(),
            );
            let res = dispatch_tool_call_with_read_dirs(
                &self.storage,
                &self.mcp,
                &self.hybrid_executor,
                self.research_executor.as_deref(),
                &self.paths.scratch_dir,
                Some(Path::new(&job.workspace)),
                &allowed_reads,
                &job.id,
                self.config.max_file_chunk_bytes,
                &pending.tool_name,
                &exec_args,
                false,
            )
            .await?;
            (exec_args, res)
        };
        let _ = promote_batch_failure_if_needed(&pending.tool_name, &mut res);
        if res.is_error && !is_builtin_tool(&pending.tool_name) {
            let schema = self.tool_registry.as_ref().and_then(|lock| {
                lock.read()
                    .ok()
                    .and_then(|g| g.parse_input_schema(&pending.tool_name).ok())
            });
            let sub_guard = self
                .subtool_index
                .as_ref()
                .and_then(|l| l.read().ok().filter(|g| !g.is_empty()).map(|g| g.clone()));
            let reg_guard = self
                .tool_registry
                .as_ref()
                .and_then(|l| l.read().ok().filter(|g| !g.is_empty()).map(|g| g.clone()));
            res.text = schema_assist::format_enriched_mcp_error(
                &pending.tool_name,
                &exec_args,
                &res.text,
                schema.as_ref(),
                &[],
                reg_guard.as_ref(),
                sub_guard.as_ref(),
            );
        }
        let latency = started.elapsed().as_millis() as i64;
        let _ = self
            .storage
            .set_task_status_for_job(&job.id, "proposed", "assigned")?;

        let approve_subtool_snap: Option<Arc<mcp_router::SubtoolIndex>> =
            if !res.is_error
                && context::unwrap_discovery_tool_call(&pending.tool_name, &exec_args).is_some()
            {
                self.subtool_index.as_ref().and_then(|lock| {
                    lock.read()
                        .ok()
                        .filter(|g| !g.is_empty())
                        .map(|g| Arc::new(g.clone()))
                })
            } else {
                None
            };
        let approve_query = latest_real_user_prompt(&messages, &job);
        let processed = process_tool_success_scoped(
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
            self.config.max_tool_result_tokens,
            &approve_query,
            approve_subtool_snap.as_deref(),
        )?;
        let offloaded_path = processed.offloaded_path.clone();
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
            job.updated_at = Utc::now();
            self.storage.update_job(&job)?;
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
        let approve_turn = (messages
            .iter()
            .filter(|m| m.role == MessageRole::Assistant)
            .count() as i64)
            .max(1);
        best_effort_append_chat_log(
            &self.storage,
            &NewChatLogEntry::tool_call(
                &job.id,
                approve_turn,
                "tool",
                format!("Approved & executed {}", pending.tool_name),
                &pending.tool_name,
            )
            .with_tool_args_json(exec_args.to_string())
            .with_tool_result_summary(context::truncate_for_prompt(&result_for_llm, 500))
            .with_is_error(res.is_error)
            .with_latency_ms(latency),
        );

        let mut tool_msg = Message::tool_result(&pending.tool_name, tc_id, result_for_llm);
        if !attached_images.is_empty() {
            tool_msg.images = attached_images;
        }
        messages.push(tool_msg);

        job.status = JobStatus::Executing;
        job.messages_json = serde_json::to_string(&messages)?;
        self.storage.update_job(&job)?;
        if let Some(ref path) = offloaded_path {
            let mut cp_state = CheckpointState::default();
            let mut active_tools = Vec::new();
            if let Some(prev) = self.storage.get_latest_task_checkpoint(&job.id)? {
                cp_state.committed_plan = prev.parse_plan()?;
                cp_state.temp_files = prev.parse_temp_files()?;
                cp_state.handoff_state_json = prev.handoff_state_json;
                active_tools = serde_json::from_str(&prev.active_session_tools_json)
                    .unwrap_or_default();
            }
            if !cp_state.temp_files.contains(path) {
                cp_state.temp_files.push(path.clone());
            }
            persist_task_checkpoint(
                &self.storage,
                &job.id,
                step_no,
                &cp_state,
                &active_tools,
                "executing",
            )?;
        }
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

    async fn execute_spawn_subagents_tool(
        &self,
        job: &Job,
        args: &Value,
    ) -> agent_mcp::McpCallResult {
        let parsed = match parallel_dag::parse_spawn_subagents_args(args) {
            Ok(p) => p,
            Err(err) => {
                return agent_mcp::McpCallResult {
                    text: format!("ERROR: {err}"),
                    structured: None,
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };

        let pool = parallel_dag::ProviderConcurrencyPool::from_harness_config(&self.config);
        let specs: Vec<parallel_dag::DagTaskSpec> = parsed
            .tasks
            .iter()
            .map(|t| {
                let model = t.model.as_deref().unwrap_or("default");
                let (kind, key) = parallel_dag::ProviderConcurrencyPool::concurrency_key_for_model(
                    model, None,
                );
                let use_staging = !t.write_scope.is_empty();
                parallel_dag::DagTaskSpec {
                    agent_key: t.agent_key.clone(),
                    depends_on: t.depends_on.clone(),
                    write_scope: t.write_scope.clone(),
                    concurrency_hint: t.concurrency_hint.clone(),
                    provider_kind: kind,
                    provider_key: key,
                    use_staging,
                }
            })
            .collect();

        let task_map: HashMap<String, agent_types::SwarmPlanTask> = parsed
            .tasks
            .into_iter()
            .map(|t| (t.agent_key.clone(), t))
            .collect();

        let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let executor = parallel_dag::ParallelDagExecutor::new(pool)
            .with_workspace(PathBuf::from(&job.workspace));
        let llm = Arc::clone(&self.llm);
        let job_id = job.id.clone();

        let report = executor
            .execute(specs, cancel_rx, move |ctx| {
                let llm = Arc::clone(&llm);
                let task = task_map.get(&ctx.agent_key).cloned();
                let job_id = job_id.clone();
                async move {
                    let Some(task) = task else {
                        return Err(format!("missing sub-agent task `{}`", ctx.agent_key));
                    };
                    let sys = format!(
                        "You are parallel sub-agent `{}` ({}). Workspace: {}. Deliver a concise, factual result for your assigned slice.",
                        task.agent_key,
                        task.name,
                        ctx.stage_dir
                            .as_ref()
                            .or(ctx.workspace.as_ref())
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| ".".to_string())
                    );
                    let req = ChatRequest {
                        messages: vec![Message::system(sys), Message::user(task.objective)],
                        tools: Vec::new(),
                    };
                    let resp = llm_gateway::scope_job_id(job_id, llm.chat(req))
                        .await
                        .map_err(|e| format!("sub-agent LLM call failed: {e}"))?;
                    Ok(resp.content)
                }
            })
            .await;

        let summary_outcomes: BTreeMap<String, Value> = report
            .outcomes
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    json!({
                        "status": v.status,
                        "output": v.output,
                        "merged_files": v.merged_files,
                        "error": v.error,
                    }),
                )
            })
            .collect();
        let any_failed = report
            .outcomes
            .values()
            .any(|o| matches!(o.status, parallel_dag::DagTaskStatus::Failed));
        let payload = json!({
            "outcomes": summary_outcomes,
            "merged_artifacts": report.merged_artifacts,
            "implicit_conflict_edges": report.implicit_conflict_edges,
            "cancelled": report.cancelled,
        });
        agent_mcp::McpCallResult {
            text: serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()),
            structured: Some(payload),
            is_error: any_failed && report.outcomes.values().all(|o| !matches!(o.status, parallel_dag::DagTaskStatus::Completed)),
            images: Vec::new(),
        }
    }

    pub fn reject_job(&self, job_id: &str, note: Option<String>) -> Result<Job> {
        let job = self.storage.get_job(job_id)?;
        if job.status != JobStatus::WaitingApproval {
            return Err(HarnessError::NotWaitingApproval(job_id.to_string()));
        }
        let _waiting_pin_release = WaitingApprovalPinRelease::from_job(&self.mcp, &job);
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

    pub async fn resume_from_checkpoint(
        &self,
        job_id: &str,
        flow: Option<&FlowDefinition>,
    ) -> Result<Job> {
        let mut job = self.storage.get_job(job_id)?;
        if matches!(job.status, JobStatus::Failed | JobStatus::Paused) {
            let was_failed = job.status == JobStatus::Failed;
            job.status = JobStatus::Executing;
            job.last_error = None;
            if was_failed
                && let Ok(mut messages) = serde_json::from_str::<Vec<Message>>(&job.messages_json)
                && count_current_turn_tool_steps(&messages) > 0
            {
                for orphaned in trailing_unresponded_tool_calls(&messages) {
                    messages.push(Message::tool_result(
                        &orphaned.name,
                        orphaned.id,
                        "Interrupted when job failed before executing this tool call; re-evaluate if still needed.",
                    ));
                }
                messages.push(Message::user(
                    "[System Resume Notice: Resuming failed job with a fresh per-turn execution step budget. Continue from the current state and produce the remaining deliverable.]",
                ));
                job.messages_json = serde_json::to_string(&messages)?;
            }
            self.storage.update_job(&job)?;
            append_trace(
                &self.paths.traces_dir,
                &job.id,
                "job_resumed_from_checkpoint",
                json!({ "was_failed": was_failed }),
            )?;
        }
        self.run_job(job_id, flow).await
    }

    pub fn cancel_job(&self, job_id: &str) -> Result<Job> {
        let mut job = self.storage.get_job(job_id)?;
        if !matches!(
            job.status,
            JobStatus::Completed | JobStatus::RolledBack | JobStatus::Cancelled
        ) {
            let _waiting_pin_release = (job.status == JobStatus::WaitingApproval)
                .then(|| WaitingApprovalPinRelease::from_job(&self.mcp, &job));
            if let Some(pending) = self.storage.get_pending_approval(job_id)? {
                self.storage.decide_approval(
                    &pending.id,
                    ApprovalDecision::Rejected,
                    Some("Cancelled by user".to_string()),
                )?;
            }
            let _ = self
                .storage
                .supersede_pending_clarifications(job_id);
            job.status = JobStatus::Cancelled;
            self.storage.update_job(&job)?;
            let _ = self
                .storage
                .set_task_status_for_job(job_id, "proposed", "cancelled");
            append_trace(&self.paths.traces_dir, &job.id, "job_cancelled", json!({}))?;
        }
        Ok(job)
    }

    /// Synchronously resolves a pending clarification on an `AwaitingInput` job, appends
    /// `<clarification_resolved>` tool output to `messages_json`, and transitions the job back
    /// to `Executing` so callers can resume execution.
    pub fn resolve_pending_clarification(
        &self,
        job_id: &str,
        answers_json: Option<&str>,
        use_defaults: bool,
        free_text: Option<&str>,
    ) -> Result<(Job, ClarificationRecord)> {
        let mut job = self.storage.get_job(job_id)?;
        if job.status != JobStatus::AwaitingInput {
            return Err(HarnessError::NotAwaitingInput(job_id.to_string()));
        }
        let pending = self
            .storage
            .get_pending_clarification(job_id)?
            .ok_or_else(|| HarnessError::MissingPendingClarification(job_id.to_string()))?;
        let questions = pending
            .parse_questions()
            .map_err(|e| HarnessError::Json(serde::ser::Error::custom(e)))?;
        let provided: Option<Value> = match answers_json {
            Some(raw) if !raw.trim().is_empty() => Some(serde_json::from_str(raw)?),
            _ => None,
        };
        let (answers, used_defaults) =
            builtin::resolve_clarification_answers(&questions, provided.as_ref(), use_defaults, free_text);
        let answers_str = serde_json::to_string(&answers)?;
        let resolved = self
            .storage
            .resolve_clarification(&pending.id, &answers_str, used_defaults)?;

        let mut messages: Vec<Message> = serde_json::from_str(&job.messages_json)?;
        let tc_id = find_pending_tool_call_id(&messages, builtin::ASK_USER_CLARIFICATION_TOOL);
        let xml = builtin::format_clarification_resolved_xml(
            resolved.round_no,
            used_defaults,
            &answers,
        );
        messages.push(Message::tool_result(
            builtin::ASK_USER_CLARIFICATION_TOOL,
            tc_id,
            xml,
        ));
        job.messages_json = serde_json::to_string(&messages)?;
        job.status = JobStatus::Executing;
        job.last_error = None;
        self.storage.update_job(&job)?;
        append_trace(
            &self.paths.traces_dir,
            &job.id,
            "clarification_resolved",
            json!({
                "clarification_id": resolved.id,
                "round_no": resolved.round_no,
                "used_defaults": used_defaults,
            }),
        )?;
        Ok((job, resolved))
    }

    /// Resolves a pending clarification and immediately resumes the job execution loop.
    pub async fn submit_clarification(
        &self,
        job_id: &str,
        answers_json: Option<&str>,
        use_defaults: bool,
        free_text: Option<&str>,
        flow: Option<&FlowDefinition>,
    ) -> Result<Job> {
        let (_job, _resolved) =
            self.resolve_pending_clarification(job_id, answers_json, use_defaults, free_text)?;
        self.run_job(job_id, flow).await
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

    #[allow(dead_code)]
    fn fail_job(&self, job: Job, messages: Vec<Message>, reason: String) -> Result<Job> {
        self.fail_job_with_checkpoint(job, messages, reason, None)
    }

    fn fail_job_with_checkpoint(
        &self,
        mut job: Job,
        messages: Vec<Message>,
        reason: String,
        checkpoint: Option<(&CheckpointState, &[String])>,
    ) -> Result<Job> {
        job.status = JobStatus::Failed;
        job.last_error = Some(reason.clone());
        job.messages_json = serde_json::to_string(&strip_ephemeral_nudges(&messages))?;
        self.storage.update_job(&job)?;
        if let Some((cp_state, active_tools)) = checkpoint {
            persist_task_checkpoint(
                &self.storage,
                &job.id,
                job.step_count,
                cp_state,
                active_tools,
                "failed",
            )?;
        }
        append_trace(
            &self.paths.traces_dir,
            &job.id,
            "job_failed",
            json!({ "reason": reason }),
        )?;
        Ok(job)
    }
}

#[derive(Default)]
struct CheckpointState {
    committed_plan: Option<ExecutionPlan>,
    temp_files: Vec<String>,
    handoff_state_json: Option<String>,
}

fn active_tools_from_router(
    dynamic_router: &Option<(
        Arc<mcp_router::ToolRegistry>,
        Arc<mcp_router::HybridRetriever>,
        mcp_router::StickyToolTracker,
    )>,
) -> Vec<String> {
    dynamic_router
        .as_ref()
        .map(|(_, _, sticky)| sticky.active_tools())
        .unwrap_or_default()
}

fn persist_task_checkpoint(
    storage: &Storage,
    job_id: &str,
    step_index: i64,
    state: &CheckpointState,
    active_session_tools: &[String],
    status: &str,
) -> Result<()> {
    let mut entry = NewTaskCheckpoint::new(job_id, step_index, status)
        .with_active_session_tools(active_session_tools)?
        .with_temp_files(&state.temp_files)?;
    if let Some(ref plan) = state.committed_plan {
        entry = entry.with_plan(plan)?;
    }
    if let Some(ref hs) = state.handoff_state_json {
        entry = entry.with_handoff_state_json(hs);
    }
    storage.save_task_checkpoint(&entry)?;
    Ok(())
}

/// Collects verified non-empty file paths across explicit candidate paths and the job workspace.
pub fn collect_verified_session_artifacts(
    workspace: &Path,
    extra_candidates: &[String],
    max_items: usize,
) -> Vec<String> {
    fn push_if_valid(
        workspace: &Path,
        raw: &str,
        max_items: usize,
        seen: &mut BTreeSet<String>,
        verified: &mut Vec<String>,
    ) {
        if verified.len() >= max_items {
            return;
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        let p = Path::new(trimmed);
        let resolved = if p.is_absolute() {
            p.to_path_buf()
        } else {
            workspace.join(p)
        };
        if fs::metadata(&resolved).is_ok_and(|m| m.is_file() && m.len() > 0) {
            let norm = resolved
                .to_string_lossy()
                .replace('\\', "/")
                .to_ascii_lowercase();
            if seen.insert(norm) {
                verified.push(resolved.to_string_lossy().to_string());
            }
        }
    }

    let mut verified: Vec<String> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();

    for cand in extra_candidates {
        push_if_valid(workspace, cand, max_items, &mut seen, &mut verified);
    }

    if verified.len() < max_items && workspace.is_dir() {
        let mut stack = vec![(workspace.to_path_buf(), 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            if verified.len() >= max_items {
                break;
            }
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            children.sort();
            for p in children {
                let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if name.starts_with('.') {
                    continue;
                }
                if p.is_file() {
                    push_if_valid(
                        workspace,
                        &p.to_string_lossy(),
                        max_items,
                        &mut seen,
                        &mut verified,
                    );
                } else if p.is_dir() && depth < 2 {
                    stack.push((p, depth + 1));
                }
                if verified.len() >= max_items {
                    break;
                }
            }
        }
    }

    verified
}

#[allow(clippy::too_many_arguments)]
fn build_single_agent_session_handoff_packet(
    storage: &Storage,
    scratch_dir: &Path,
    job: &Job,
    messages: &[Message],
    promised_files: &[String],
    state: &CheckpointState,
    status: &str,
    next_action: &str,
    extra_findings: &[String],
) -> agent_types::SessionHandoffPacket {
    let ext_state = handoff::ExternalizedStateArtifact::load_from_scratch(scratch_dir, &job.id);
    let mut candidate_paths: Vec<String> = Vec::new();
    if let Some(ref ext) = ext_state {
        for sf in &ext.saved_files {
            if sf.size_bytes > 0 {
                candidate_paths.push(sf.path.clone());
            }
        }
    }
    if let Ok(snaps) = storage.list_snapshots(&job.id) {
        for s in snaps {
            candidate_paths.push(s.file_path);
        }
    }
    for f in promised_files {
        candidate_paths.push(f.clone());
    }
    for f in &state.temp_files {
        candidate_paths.push(f.clone());
    }
    let verified_artifacts =
        collect_verified_session_artifacts(Path::new(&job.workspace), &candidate_paths, 24);

    let session_turn = messages
        .iter()
        .filter(|m| m.role == MessageRole::User && !is_synthetic_user_message(&m.content))
        .count()
        .max(1) as i64;

    let goal = messages
        .iter()
        .rev()
        .find(|m| m.role == MessageRole::User && !is_synthetic_user_message(&m.content))
        .map(|m| context::truncate_for_prompt(m.content.trim(), 240))
        .unwrap_or_default();

    let mut completed_subtasks: Vec<String> = Vec::new();
    let mut pending_subtasks: Vec<String> = Vec::new();
    if let Some(ref ext) = ext_state {
        for item in &ext.checklist.completed {
            if !item.trim().is_empty() && !completed_subtasks.contains(item) {
                completed_subtasks.push(item.clone());
            }
        }
        for item in &ext.checklist.pending {
            if !item.trim().is_empty() && !pending_subtasks.contains(item) {
                pending_subtasks.push(item.clone());
            }
        }
    }
    if let Ok(steps) = storage.list_steps(&job.id) {
        for st in steps.iter().rev().take(20).rev() {
            if matches!(st.status.as_str(), "ok" | "completed")
                && let Some(ref tname) = st.tool_name
                && !completed_subtasks.contains(tname)
                && completed_subtasks.len() < 12
            {
                completed_subtasks.push(tname.clone());
            }
        }
    }
    let trimmed_next = next_action.trim();
    if !trimmed_next.is_empty() && !pending_subtasks.iter().any(|p| p == trimmed_next) {
        pending_subtasks.push(format!("next_action:{trimmed_next}"));
    }

    let mut unresolved_findings: Vec<String> = Vec::new();
    if let Some(ref err) = job.last_error
        && !err.trim().is_empty()
    {
        unresolved_findings.push(context::truncate_for_prompt(err.trim(), 200));
    }
    for f in extra_findings {
        let trimmed = f.trim();
        if !trimmed.is_empty() && unresolved_findings.len() < 8 {
            let clipped = context::truncate_for_prompt(trimmed, 200);
            if !unresolved_findings.contains(&clipped) {
                unresolved_findings.push(clipped);
            }
        }
    }
    if let Ok(steps) = storage.list_steps(&job.id) {
        for st in steps.iter().rev().take(12) {
            if unresolved_findings.len() >= 8 {
                break;
            }
            if matches!(
                st.status.as_str(),
                "tool_error" | "mcp_error" | "validation_error" | "policy_denied" | "sandbox_denied" | "error" | "failed"
            ) && let Some(ref r) = st.result_ref
                && !r.trim().is_empty()
            {
                let label = st.tool_name.as_deref().unwrap_or("tool");
                let clipped = context::truncate_for_prompt(&format!("{label}: {}", r.trim()), 180);
                if !unresolved_findings.contains(&clipped) {
                    unresolved_findings.push(clipped);
                }
            }
        }
    }

    let last_assistant = messages
        .iter()
        .rev()
        .find(|m| m.role == MessageRole::Assistant && !m.content.trim().is_empty())
        .map(|m| context::truncate_for_prompt(m.content.trim(), 220))
        .unwrap_or_default();
    let mut summary = format!(
        "status={status} | step={} | turn={session_turn} | next_action={trimmed_next}",
        job.step_count
    );
    if !last_assistant.is_empty() {
        summary.push_str(" | ");
        summary.push_str(&last_assistant);
    }

    agent_types::SessionHandoffPacket {
        job_id: job.id.clone(),
        swarm_id: String::new(),
        session_turn,
        round: job.verify_attempts as i64,
        wave_index: None,
        goal,
        completed_subtasks,
        pending_subtasks,
        verified_artifacts,
        unresolved_findings,
        evaluation_score: None,
        summary,
    }
}

#[allow(clippy::too_many_arguments)]
fn persist_single_agent_session_handoff_checkpoint(
    storage: &Storage,
    scratch_dir: &Path,
    job: &Job,
    messages: &[Message],
    promised_files: &[String],
    state: &CheckpointState,
    active_session_tools: &[String],
    status: &str,
    next_action: &str,
    extra_findings: &[String],
    step_index_override: Option<i64>,
) -> Result<agent_types::SessionHandoffPacket> {
    let packet = build_single_agent_session_handoff_packet(
        storage,
        scratch_dir,
        job,
        messages,
        promised_files,
        state,
        status,
        next_action,
        extra_findings,
    );
    let packet_json = serde_json::to_string(&packet)?;
    let step_index = step_index_override.unwrap_or(job.step_count);
    let mut entry = NewTaskCheckpoint::new(&job.id, step_index, status)
        .with_active_session_tools(active_session_tools)?
        .with_temp_files(&state.temp_files)?
        .with_handoff_state_json(packet_json);
    if let Some(ref plan) = state.committed_plan {
        entry = entry.with_plan(plan)?;
    }
    storage.save_task_checkpoint(&entry)?;
    Ok(packet)
}

pub(crate) fn ensure_tool_within_cap(
    tools: &mut Vec<ToolSpec>,
    spec: ToolSpec,
    cap: usize,
    protected_prefix: usize,
) {
    if tools.iter().any(|t| t.name == spec.name) || cap == 0 {
        return;
    }
    if tools.len() < cap {
        tools.push(spec);
    } else if let Some(drop_idx) = (protected_prefix..tools.len()).rev().find(|&i| {
        !is_protected_dynamic_builtin(&tools[i].name)
    }) {
        tools.remove(drop_idx);
        tools.push(spec);
    }
}

fn is_protected_dynamic_builtin(name: &str) -> bool {
    matches!(
        name,
        "read_temp_slice"
            | "scratch__read_chunk"
            | "request_user_checkpoint"
            | builtin::ASK_USER_CLARIFICATION_TOOL
            | "commit_execution_plan"
            | "image__render_svg"
            | "file__write_text"
            | "file__read_chunk"
            | "file__inspect"
            | "file__list_dir"
            | "doc__extract_text"
            | "board__create_task"
    ) || name.starts_with("doc__")
        || research_tools::is_research_tool(name)
}

#[allow(clippy::too_many_arguments)]
fn inject_dynamic_builtins(
    selected: &mut Vec<ToolSpec>,
    policy: &PolicyEngine,
    servers: &[String],
    mcp_servers: &[String],
    unlocked_escape_hatch: &BTreeSet<String>,
    has_board: bool,
    has_research_executor: bool,
    enable_spawn_subagents: bool,
    query: &str,
    job: &Job,
    checkpoint_state: &CheckpointState,
    max_file_chunk_bytes: usize,
    dynamic_cap: usize,
    protected_prefix: usize,
    meta_tool_count: usize,
) {
    // Always preserve meta-tools + sticky/unlocked MCP tools, plus up to 3 top retrieved MCP tools
    // ONLY when non-hidden MCP servers (or unlocked escape-hatch servers) are active so hidden
    // Tier-3 raw Craft tools (`word`/`grid`/`deck`/`pdf`) are never forced into Turn 1.
    let mcp_count = selected
        .iter()
        .filter(|t| !mcp_router::is_meta_tool(&t.name) && !is_builtin_tool(&t.name))
        .count();
    let has_visible_mcp_server = mcp_servers.iter().any(|s| {
        !is_office_escape_hatch_server(s)
            || unlocked_escape_hatch.contains(&s.to_ascii_lowercase())
    });
    let min_mcp_keep = if mcp_servers.is_empty() || !has_visible_mcp_server {
        protected_prefix.saturating_sub(meta_tool_count).min(mcp_count)
    } else {
        let sticky_mcp = protected_prefix.saturating_sub(meta_tool_count);
        sticky_mcp.max(3).min(mcp_count)
    };
    let effective_protected = (meta_tool_count + min_mcp_keep)
        .max(protected_prefix)
        .min(selected.len());

    let mut try_add = |spec: ToolSpec, force_prefix: Option<usize>| {
        if policy.classify(&spec.name) == PermissionTier::Disabled {
            return;
        }
        let prefix = force_prefix.unwrap_or(effective_protected);
        ensure_tool_within_cap(selected, spec, dynamic_cap, prefix);
    };

    // Priority 1: Critical control / offload tools + deterministic CAD/3D/QTO tools
    // (inserted at `meta_tool_count` so tight `cap=14` / cross-domain `cap=20` runs never
    // crowd out `doc__dxf_qto`, `doc__floorplan_to_dxf`, or `doc__floorplan_to_solid`).
    try_add(builtin::request_user_checkpoint_tool_spec(), Some(meta_tool_count));
    try_add(builtin::ask_user_clarification_tool_spec(), Some(meta_tool_count));
    let is_qto_context = is_cad_qto_task(query, job.input_path.as_deref());
    let is_design_context = mcp_servers
        .iter()
        .chain(servers.iter())
        .any(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "cad" | "solid" | "vector"));
    if is_qto_context && (is_design_context || job.input_path.as_deref().is_some_and(|p| {
        let lc = p.to_ascii_lowercase();
        lc.ends_with(".dxf") || lc.ends_with(".dwg")
    })) {
        try_add(cad_qto::dxf_qto_tool_spec(), Some(meta_tool_count));
    }
    if is_design_context && !is_qto_context {
        if is_pid_task(query) {
            try_add(builtin::doc_pid_to_dxf_tool_spec(), Some(meta_tool_count));
        } else if is_electrical_task(query) {
            try_add(
                builtin::doc_electrical_to_dxf_tool_spec(),
                Some(meta_tool_count),
            );
        } else if is_mechanical_task(query) {
            let wants_3d = mcp_servers
                .iter()
                .chain(servers.iter())
                .any(|s| s.trim().eq_ignore_ascii_case("solid"))
                || is_mechanical_3d_requested(query);
            if wants_3d {
                try_add(
                    builtin::doc_mechanical_to_solid_tool_spec(),
                    Some(meta_tool_count),
                );
            }
            try_add(
                builtin::doc_mechanical_to_dxf_tool_spec(),
                Some(meta_tool_count),
            );
        } else {
            if mcp_servers
                .iter()
                .chain(servers.iter())
                .any(|s| s.trim().eq_ignore_ascii_case("solid"))
            {
                try_add(
                    builtin::doc_floorplan_to_solid_tool_spec(),
                    Some(meta_tool_count),
                );
            }
            try_add(builtin::doc_floorplan_to_dxf_tool_spec(), Some(meta_tool_count));
        }
    } else if is_design_context && is_qto_context {
        // Still make drafting builders available only if spare slots remain after QTO tool.
        try_add(builtin::doc_floorplan_to_dxf_tool_spec(), None);
    }
    if !checkpoint_state.temp_files.is_empty() {
        try_add(builtin::read_temp_slice_tool_spec(), Some(meta_tool_count));
    }
    let explicit_research_server = servers.iter().any(|s| {
        let lower = s.trim().to_ascii_lowercase();
        lower == "research" || lower == "research.web"
    });
    if (has_research_executor || explicit_research_server)
        && research_tools::should_activate_research_tools(servers, mcp_servers, query)
    {
        for spec in builtin::research_tool_specs() {
            try_add(spec, None);
        }
    }

    // Priority 2: Visual, file authoring, and deterministic Office builders + paired format QA auditors
    let is_visual_context = mcp_servers.iter().any(|s| {
        matches!(
            s.to_ascii_lowercase().as_str(),
            "photo" | "vector" | "fig"
        )
    }) || prompt_mentions_image_output(query);
    if is_visual_context {
        for spec in builtin::image_tool_specs() {
            try_add(spec, None);
        }
    }

    // Deterministic OOXML builders (`doc__markdown_to_docx`, `doc__spec_to_xlsx`,
    // `doc__outline_to_pptx`) and paired QA tools (`doc__ooxml_validate`, `doc__xlsx_audit`,
    // `doc__pptx_inventory`, `doc__extract_text`) get high priority ahead of navigation/plan
    // builtins so they are never evicted at `dynamic_cap = 12`.
    let has_pdf_signal = job
        .input_path
        .as_deref()
        .is_some_and(|p| p.to_ascii_lowercase().ends_with(".pdf"))
        || query.to_ascii_lowercase().contains("pdf");
    for spec in deliverable_gate::priority_doc_tools_for_intent(query, servers, mcp_servers) {
        if !has_pdf_signal && spec.name.starts_with("doc__pdf_") {
            continue;
        }
        try_add(spec, None);
    }

    let file_specs = builtin::file_tool_specs(max_file_chunk_bytes);
    let find_file = |name: &str| file_specs.iter().find(|s| s.name == name).cloned();
    if let Some(write_spec) = find_file("file__write_text") {
        try_add(write_spec, None);
    }
    if let Some(read_spec) = find_file("file__read_chunk") {
        try_add(read_spec, None);
    }

    // Priority 3: Attached file reader & execution plan
    if job.input_path.is_some()
        || mcp_servers
            .iter()
            .any(|s| s.trim().eq_ignore_ascii_case("pdf"))
    {
        try_add(builtin::doc_extract_text_tool_spec(), None);
    }
    if checkpoint_state.committed_plan.is_none() {
        try_add(builtin::plan_tool_spec(), None);
    }
    if enable_spawn_subagents {
        try_add(builtin::orchestrator_spawn_subagents_tool_spec(), None);
    }

    // Priority 4: Workspace navigation & inspection + QA / board tools if cap permits
    if let Some(list_spec) = find_file("file__list_dir") {
        try_add(list_spec, None);
    }
    if let Some(inspect_spec) = find_file("file__inspect") {
        try_add(inspect_spec, None);
    }
    if !is_visual_context {
        for spec in builtin::image_tool_specs() {
            try_add(spec, None);
        }
    }
    if has_board {
        for spec in builtin::board_tool_specs() {
            try_add(spec, None);
        }
    }
    for spec in builtin::doc_tool_specs_for_servers(servers) {
        try_add(spec, None);
    }
    if !checkpoint_state.temp_files.is_empty() {
        for spec in builtin::scratch_tool_specs() {
            try_add(spec, None);
        }
    }
}

fn is_office_escape_hatch_server(server: &str) -> bool {
    matches!(
        server.trim().to_ascii_lowercase().as_str(),
        "word" | "grid" | "deck" | "pdf"
    )
}

fn is_ephemeral_turn_context(msg: &Message) -> bool {
    msg.role == MessageRole::User && msg.content.trim_start().starts_with("[Turn Context]")
}

fn is_ephemeral_tool_retry_nudge(msg: &Message) -> bool {
    msg.role == MessageRole::User && msg.content.trim_start().starts_with("<tool_correction_retry")
}

fn is_ephemeral_harness_nudge(msg: &Message) -> bool {
    if msg.role != MessageRole::User {
        return false;
    }
    let trimmed = msg.content.trim_start();
    trimmed.starts_with("Your previous response was empty")
        || trimmed.starts_with("Thinking budget exhausted before producing output")
        || trimmed.starts_with("[System Deliverable Check]")
        || trimmed.starts_with("[Save-Early Checkpoint]")
        || trimmed.starts_with("[Turn Context]")
        || trimmed.starts_with("<tool_correction_retry")
}

fn strip_ephemeral_nudges(messages: &[Message]) -> Vec<Message> {
    messages
        .iter()
        .filter(|m| !is_ephemeral_harness_nudge(m))
        .cloned()
        .collect()
}

fn snapshot_workspace_files(workspace: &Path) -> BTreeMap<PathBuf, (u64, Option<std::time::SystemTime>)> {
    let mut out = BTreeMap::new();
    fn walk(
        dir: &Path,
        depth: usize,
        out: &mut BTreeMap<PathBuf, (u64, Option<std::time::SystemTime>)>,
    ) {
        if depth > 4 || !dir.is_dir() {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with('.'))
            {
                continue;
            }
            if p.is_file() {
                if let Ok(meta) = fs::metadata(&p) {
                    out.insert(p, (meta.len(), meta.modified().ok()));
                }
            } else if p.is_dir() && depth < 4 {
                walk(&p, depth + 1, out);
            }
        }
    }
    walk(workspace, 0, &mut out);
    out
}

fn workspace_has_new_or_modified_files(
    workspace: &Path,
    before: &BTreeMap<PathBuf, (u64, Option<std::time::SystemTime>)>,
) -> bool {
    let after = snapshot_workspace_files(workspace);
    after.iter().any(|(path, meta)| before.get(path) != Some(meta))
}

fn latest_real_user_prompt(messages: &[Message], job: &Job) -> String {
    messages
        .iter()
        .rev()
        .find(|m| m.role == MessageRole::User && !is_synthetic_user_message(&m.content))
        .map(|m| strip_progress_notice_suffix(&m.content).to_string())
        .unwrap_or_else(|| job.title.clone())
}

fn prompt_mentions_image_output(prompt: &str) -> bool {
    let folded = skills::fold_vietnamese_ascii(prompt);
    const IMAGE_SIGNALS: &[&str] = &[
        "file anh",
        "tep anh",
        "tao anh",
        "xuat anh",
        "luu anh",
        "hinh anh",
        "anh minh hoa",
        "anh full hd",
        "photocraft",
        "vectorcraft",
        "cau doi",
        "thiep",
        "poster",
        "ap phich",
        "infographic",
        "bieu do",
        "so do",
        "png",
        "jpg",
        "jpeg",
        "webp",
        "svg",
        "image",
        "illustration",
        "chart",
        "diagram",
        "banner",
    ];
    IMAGE_SIGNALS
        .iter()
        .any(|kw| contains_ascii_phrase(&folded, kw))
}

fn prompt_indicates_workspace_or_file_work(prompt: &str) -> bool {
    let folded = skills::fold_vietnamese_ascii(prompt);
    if prompt_mentions_image_output(prompt) {
        return true;
    }
    const FILE_WORK_SIGNALS: &[&str] = &[
        "file",
        "tep",
        "tap tin",
        "workspace",
        "thu muc",
        "folder",
        "directory",
        "luu thanh",
        "luu file",
        "luu ra",
        "tao file",
        "xuat file",
        "xuat ra",
        "ghi file",
        "doc file",
        "mo file",
        "kiem tra file",
        "save to",
        "save as",
        "write file",
        "create file",
        "export",
        "docx",
        "xlsx",
        "pptx",
        "pdf",
        "csv",
        "tsv",
        "json",
        "yaml",
        "yml",
        "xml",
        "html",
        "markdown",
        "srt",
        "vtt",
        ".txt",
        ".md",
        ".csv",
        ".json",
        ".html",
        ".svg",
        ".png",
        ".jpg",
        ".docx",
        ".xlsx",
        ".pptx",
        ".pdf",
        "dinh kem",
        "attached",
    ];
    FILE_WORK_SIGNALS
        .iter()
        .any(|kw| contains_ascii_phrase(&folded, kw))
}

pub(crate) fn prompt_requires_file_or_image_output(prompt: &str) -> bool {
    let folded = skills::fold_vietnamese_ascii(prompt);
    const NO_FILE_HINTS: &[&str] = &[
        "khong can file",
        "khong tao file",
        "khong xuat file",
        "chi tra loi",
        "tra loi truc tiep",
        "no file",
        "direct text",
    ];
    if NO_FILE_HINTS
        .iter()
        .any(|h| contains_ascii_phrase(&folded, h))
    {
        return false;
    }
    const CREATE_VERBS: &[&str] = &[
        "tao", "ve", "xuat", "luu", "ghi", "thiet ke", "the hien", "trinh bay", "lam", "soan",
        "viet", "create", "make", "generate", "render", "draw", "design", "export", "save",
        "write", "build",
    ];
    let has_create_verb = CREATE_VERBS
        .iter()
        .any(|v| contains_ascii_phrase(&folded, v));

    if prompt_mentions_image_output(prompt) && has_create_verb {
        return true;
    }
    const EXPLICIT_OUTPUT_PHRASES: &[&str] = &[
        "tao file",
        "luu file",
        "xuat file",
        "ghi file",
        "luu thanh",
        "xuat thanh",
        "xuat ra",
        "luu ra",
        "tao tep",
        "luu tep",
        "xuat tep",
        "create file",
        "write file",
        "save file",
        "save as",
        "save to",
        "export to",
        "export as",
        "generate file",
        "tao anh",
        "file anh",
        "xuat anh",
        "luu anh",
        "create image",
        "generate image",
        "render image",
    ];
    if EXPLICIT_OUTPUT_PHRASES
        .iter()
        .any(|kw| contains_ascii_phrase(&folded, kw))
    {
        return true;
    }
    const OUTPUT_EXTENSIONS: &[&str] = &[
        ".png", ".jpg", ".jpeg", ".webp", ".svg", ".docx", ".xlsx", ".pptx", ".pdf", ".csv",
        ".md", ".txt", ".html", ".json",
    ];
    has_create_verb
        && OUTPUT_EXTENSIONS
            .iter()
            .any(|ext| contains_ascii_phrase(&folded, ext))
}

fn contains_ascii_phrase(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    if needle.starts_with('.') {
        return haystack.contains(needle);
    }
    let bytes = haystack.as_bytes();
    let mut from = 0;
    while let Some(rel) = haystack[from..].find(needle) {
        let start = from + rel;
        let end = start + needle.len();
        let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        from = start + 1;
    }
    false
}

fn persist_routing_cache_best_effort(cache: &mcp_router::SemanticRoutingCache, path: &Path) {
    if let Err(err) = cache.save_bincode(path) {
        tracing::warn!(
            path = %path.display(),
            error = %err,
            "failed to persist semantic routing cache"
        );
    }
}

pub(crate) struct ProcessedToolResult {
    pub text: String,
    pub offloaded: bool,
    pub offloaded_path: Option<String>,
    pub tainted: bool,
}

fn check_command_guard_with_live_tools(
    tool_name: &str,
    args: &Value,
    live_tools: &[ToolSpec],
) -> mcp_router::CommandGuardOutcome {
    let outcome = mcp_router::PreMcpCommandGuard::check(tool_name, args);
    if let mcp_router::CommandGuardOutcome::Blocked(ref v) = outcome
        && v.rule_id.ends_with(".nonexistent_tool")
        && live_tools.iter().any(|t| t.name == tool_name)
    {
        return mcp_router::CommandGuardOutcome::Allowed;
    }
    outcome
}

fn build_allowed_read_dirs_for_job(
    allowed_read_dirs: &[PathBuf],
    input_path: Option<&str>,
) -> Vec<PathBuf> {
    let mut out = allowed_read_dirs.to_vec();
    if let Some(inp) = input_path.map(str::trim).filter(|s| !s.is_empty()) {
        out.push(PathBuf::from(inp));
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn dispatch_tool_call(
    storage: &Storage,
    mcp: &McpSupervisor,
    hybrid_executor: &hybrid_dispatch::HybridExecutor,
    research_executor: Option<&dyn research_tools::ResearchToolExecutor>,
    scratch_dir: &Path,
    workspace: Option<&Path>,
    job_id: &str,
    max_file_chunk_bytes: usize,
    tool_name: &str,
    normalized_args: &Value,
    is_read_only: bool,
) -> std::result::Result<McpCallResult, McpError> {
    dispatch_tool_call_with_read_dirs(
        storage,
        mcp,
        hybrid_executor,
        research_executor,
        scratch_dir,
        workspace,
        &[],
        job_id,
        max_file_chunk_bytes,
        tool_name,
        normalized_args,
        is_read_only,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn dispatch_tool_call_with_read_dirs(
    storage: &Storage,
    mcp: &McpSupervisor,
    hybrid_executor: &hybrid_dispatch::HybridExecutor,
    research_executor: Option<&dyn research_tools::ResearchToolExecutor>,
    scratch_dir: &Path,
    workspace: Option<&Path>,
    allowed_read_dirs: &[PathBuf],
    job_id: &str,
    max_file_chunk_bytes: usize,
    tool_name: &str,
    normalized_args: &Value,
    is_read_only: bool,
) -> std::result::Result<McpCallResult, McpError> {
    if matches!(tool_name, "scratch__read_chunk" | "read_temp_slice") {
        let scratch_bg = scratch_dir.to_path_buf();
        let job_id_bg = job_id.to_string();
        let tool_bg = tool_name.to_string();
        let args_bg = normalized_args.clone();
        let res = tokio::task::spawn_blocking(move || {
            builtin::execute_scratch_tool(&scratch_bg, &job_id_bg, &tool_bg, &args_bg)
        })
        .await
        .unwrap_or_else(|e| Err(format!("scratch tool task failed: {e}")));
        Ok(match res {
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
        })
    } else if tool_name == "commit_execution_plan" {
        Ok(match builtin::parse_commit_execution_plan(normalized_args) {
            Ok(plan) => McpCallResult {
                text: json!({
                    "ok": true,
                    "committed": true,
                    "task_summary": plan.task_summary,
                    "step_count": plan.steps.len(),
                    "steps": plan.steps,
                    "target_domains": plan.target_domains,
                })
                .to_string(),
                structured: None,
                is_error: false,
                images: Vec::new(),
            },
            Err(msg) => McpCallResult {
                text: format!("ERROR: {msg}"),
                structured: None,
                is_error: true,
                images: Vec::new(),
            },
        })
    } else if tool_name.starts_with("file__") {
        let ws_bg = workspace.map(Path::to_path_buf);
        let tool_bg = tool_name.to_string();
        let args_bg = normalized_args.clone();
        let res = tokio::task::spawn_blocking(move || {
            builtin::execute_file_tool_with_workspace(
                ws_bg.as_deref(),
                &tool_bg,
                &args_bg,
                max_file_chunk_bytes,
            )
        })
        .await
        .unwrap_or_else(|e| Err(format!("file tool task failed: {e}")));
        Ok(match res {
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
        })
    } else if tool_name.starts_with("image__") {
        let ws_bg = workspace.map(Path::to_path_buf);
        let tool_bg = tool_name.to_string();
        let args_bg = normalized_args.clone();
        let res = tokio::task::spawn_blocking(move || {
            builtin::execute_image_tool(ws_bg.as_deref(), &tool_bg, &args_bg)
        })
        .await
        .unwrap_or_else(|e| Err(format!("image tool task failed: {e}")));
        Ok(match res {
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
        })
    } else if matches!(
        tool_name,
        "doc__floorplan_to_dxf"
            | "doc__floorplan_to_solid"
            | "doc__pid_to_dxf"
            | "doc__electrical_to_dxf"
            | "doc__mechanical_to_dxf"
            | "doc__mechanical_to_solid"
    ) {
        let ws_bg = workspace.map(Path::to_path_buf);
        let tool_bg = tool_name.to_string();
        let args_bg = normalized_args.clone();
        let res = tokio::task::spawn_blocking(move || match tool_bg.as_str() {
            "doc__floorplan_to_dxf" => {
                floorplan_dxf::execute_floorplan_to_dxf_tool(ws_bg.as_deref(), &args_bg)
            }
            "doc__floorplan_to_solid" => {
                floorplan_solid::execute_floorplan_to_solid_tool(ws_bg.as_deref(), &args_bg)
            }
            "doc__pid_to_dxf" => pid_dxf::execute_pid_to_dxf_tool(ws_bg.as_deref(), &args_bg),
            "doc__electrical_to_dxf" => {
                electrical_dxf::execute_electrical_to_dxf_tool(ws_bg.as_deref(), &args_bg)
            }
            "doc__mechanical_to_dxf" => {
                mechanical_dxf::execute_mechanical_to_dxf_tool(ws_bg.as_deref(), &args_bg)
            }
            "doc__mechanical_to_solid" => {
                mechanical_solid::execute_mechanical_to_solid_tool(ws_bg.as_deref(), &args_bg)
            }
            other => Err(format!("unknown CAD/3D builder tool: {other}")),
        })
        .await
        .unwrap_or_else(|e| Err(format!("CAD/3D builder task failed: {e}")));
        Ok(match res {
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
        })
    } else if tool_name.starts_with("doc__") {
        let ws_bg = workspace.map(Path::to_path_buf);
        let read_dirs_bg = allowed_read_dirs.to_vec();
        let tool_bg = tool_name.to_string();
        let args_bg = normalized_args.clone();
        let res = tokio::task::spawn_blocking(move || {
            doc_tools::execute_doc_tool_with_read_dirs(
                ws_bg.as_deref(),
                &read_dirs_bg,
                &tool_bg,
                &args_bg,
                max_file_chunk_bytes,
            )
        })
        .await
        .unwrap_or_else(|e| Err(format!("doc tool task failed: {e}")));
        Ok(match res {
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
        })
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
    } else if research_tools::is_research_tool(tool_name) {
        Ok(match research_executor {
            Some(exec) => match research_tools::execute_research_tool(exec, tool_name, normalized_args).await {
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
            None => McpCallResult {
                text: format!(
                    "ERROR: research tool `{tool_name}` is not configured on this runtime"
                ),
                structured: None,
                is_error: true,
                images: Vec::new(),
            },
        })
    } else {
        let mut guard_outcome = mcp_router::PreMcpCommandGuard::check(tool_name, normalized_args);
        if let mcp_router::CommandGuardOutcome::Blocked(ref violation) = guard_outcome
            && violation.rule_id.ends_with(".nonexistent_tool")
            && let Some((srv, _)) = tool_name.split_once("__")
            && let Ok(live) = mcp.list_all_tools(&[srv.to_string()]).await
            && live.iter().any(|t| t.name == tool_name)
        {
            guard_outcome = mcp_router::CommandGuardOutcome::Allowed;
        }
        if let mcp_router::CommandGuardOutcome::Blocked(violation) = guard_outcome {
            return Ok(McpCallResult {
                text: violation.to_error_message(),
                structured: None,
                is_error: true,
                images: Vec::new(),
            });
        }
        hybrid_executor
            .dispatch_tool(
                storage,
                mcp,
                scratch_dir,
                workspace,
                job_id,
                tool_name,
                normalized_args,
                is_read_only,
            )
            .await
    }
}

pub(crate) fn clamped_dynamic_tool_limit(config: &HarnessConfig) -> usize {
    config.dynamic_tool_limit.clamp(10, 15)
}

/// Domain-aware dynamic tool window cap:
/// - Office / General: `10..=12`
/// - CAD / 3D / Vector (single design domain): `14..=16`
/// - Cross-domain (`cad` + `solid`, or design + 3+ servers): `16..=20`
pub(crate) fn clamped_dynamic_tool_limit_for_servers(
    config: &HarnessConfig,
    servers: &[String],
) -> usize {
    let has_cad = servers.iter().any(|s| s.eq_ignore_ascii_case("cad"));
    let has_solid = servers.iter().any(|s| s.eq_ignore_ascii_case("solid"));
    let has_vector = servers.iter().any(|s| s.eq_ignore_ascii_case("vector"));
    if (has_cad && has_solid) || ((has_cad || has_solid) && servers.len() >= 3) {
        // Cross-domain `cad+solid` needs room for both deterministic floorplan builders
        // plus core CAD & SolidCraft lifecycle tools without crowding out `doc__floorplan_to_solid`.
        config.dynamic_tool_limit.max(20).clamp(20, 22)
    } else if has_cad || has_solid || has_vector {
        config.dynamic_tool_limit.max(14).clamp(14, 16)
    } else {
        config.dynamic_tool_limit.clamp(10, 12)
    }
}

/// Returns `true` when `needle` appears in `haystack` bounded by non-ASCII-alphanumeric chars.
fn contains_ascii_word(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let nlen = needle.len();
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(needle) {
        let pos = start + rel;
        let left_ok = pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric();
        let end = pos + nlen;
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = pos + 1;
    }
    false
}

/// Returns `true` when the task asks for a piping & instrumentation diagram (P&ID).
pub(crate) fn is_pid_task(query: &str) -> bool {
    let f = skills::fold_vietnamese_ascii(query);
    let strong_standalone = f.contains("p&id")
        || f.contains("p & id")
        || f.contains("piping")
        || f.contains("luu do cong nghe")
        || f.contains("so do cong nghe")
        || f.contains("duong ong cong nghe")
        || contains_ascii_word(&f, "pid");
    if strong_standalone {
        return true;
    }
    let has_pid_equipment = f.contains("bom van")
        || f.contains("trao doi nhiet")
        || contains_ascii_word(&f, "fcv")
        || contains_ascii_word(&f, "fic")
        || contains_ascii_word(&f, "psv");
    let has_drawing_word = f.contains("ban ve")
        || f.contains("so do")
        || f.contains("luu do")
        || f.contains("drawing")
        || f.contains("diagram")
        || f.contains("schematic")
        || f.contains("isa-5.1")
        || f.contains("isa 5.1")
        || contains_ascii_word(&f, "ve")
        || contains_ascii_word(&f, "dxf")
        || contains_ascii_word(&f, "dwg")
        || contains_ascii_word(&f, "cad");
    has_pid_equipment && has_drawing_word
}

/// Returns `true` when the task asks for an electrical single-line diagram or control schematic.
pub(crate) fn is_electrical_task(query: &str) -> bool {
    let lc = query.to_lowercase();
    let f = skills::fold_vietnamese_ascii(query);
    let has_tu_dien = lc.contains("tủ điện") || (f.contains("tu dien") && !lc.contains("từ điển"));
    has_tu_dien
        || [
            "so do dien",
            "don tuyen",
            "mot soi",
            "single line",
            "tu phan phoi",
            "mach dieu khien",
            "mach dong luc",
            "khoi dong tu",
            "electrical schematic",
            "wiring diagram",
            "iec 60617",
        ]
        .iter()
        .any(|kw| f.contains(kw))
        || ["sld", "msb", "mdb", "mccb", "mcb", "rcbo", "spd"]
            .iter()
            .any(|kw| contains_ascii_word(&f, kw))
}

/// Returns `true` when the task asks for a 2D/3D mechanical part or assembly drawing.
pub(crate) fn is_mechanical_task(query: &str) -> bool {
    let f = skills::fold_vietnamese_ascii(query);
    [
        "ban ve co khi",
        "chi tiet co khi",
        "chi tiet may",
        "mat bich",
        "flange",
        "truc bac",
        "stepped shaft",
        "gia do",
        "bracket",
        "banh rang",
        "spur gear",
        "tam ga",
        "hinh chieu",
        "mat cat a-a",
        "mechanical drawing",
        "iso 128",
        "sus304",
        "s45c",
    ]
    .iter()
    .any(|kw| f.contains(kw))
        || contains_ascii_word(&f, "pcd")
}

/// Returns `true` when a mechanical prompt explicitly requests a 3D model/export.
fn is_mechanical_3d_requested(query: &str) -> bool {
    let f = skills::fold_vietnamese_ascii(query);
    f.contains("isometric")
        || f.contains("solidcraft")
        || ["3d", "step", "stl", "glb", "solid"]
            .iter()
            .any(|kw| contains_ascii_word(&f, kw))
}

/// Returns `true` when the task reads/analyzes/takes off quantities from CAD drawings.
pub(crate) fn is_cad_qto_task(query: &str, input_path: Option<&str>) -> bool {
    if input_path.is_some_and(|p| {
        let lc = p.trim().to_ascii_lowercase();
        lc.ends_with(".dxf") || lc.ends_with(".dwg")
    }) {
        return true;
    }
    let lc = query.to_lowercase();
    let has_qto_kw = [
        "đếm",
        "dem cua",
        "diện tích",
        "dien tich",
        "bóc tách",
        "boc tach",
        "khối lượng",
        "khoi luong",
        "tường",
        "tuong",
        "trần",
        "tran",
        "cửa đi",
        "cửa sổ",
        "qto",
        "takeoff",
        "boq",
        "count doors",
        "wall area",
        "ceiling area",
    ]
    .iter()
    .any(|kw| lc.contains(kw));
    if has_qto_kw {
        return true;
    }
    if lc.contains(".dxf") || lc.contains(".dwg") {
        if is_pid_task(query) || is_electrical_task(query) || is_mechanical_task(query) {
            return false;
        }
        let folded = skills::fold_vietnamese_ascii(query);
        let has_creation_verb = [
            "vẽ", "xuất", "xuat", "dựng", "draw", "create", "export",
        ]
        .iter()
        .any(|kw| lc.contains(kw))
            || contains_ascii_word(&folded, "ve")
            || contains_ascii_word(&folded, "dung");
        let has_read_verb = [
            "đọc",
            "phân tích",
            "phan tich",
            "kiểm tra",
            "kiem tra",
            "analyze",
            "inspect",
            "extract",
        ]
        .iter()
        .any(|kw| lc.contains(kw))
            || contains_ascii_word(&folded, "doc");
        return !has_creation_verb || has_read_verb;
    }
    false
}

/// Essential CAD/3D/Vector lifecycle tools exempt from TTL eviction during active design runs.
pub(crate) fn lifecycle_pinned_tools_for_servers(servers: &[String]) -> Vec<String> {
    let mut pinned = Vec::new();
    let has = |name: &str| servers.iter().any(|s| s.eq_ignore_ascii_case(name));
    if has("cad") {
        for t in [
            "doc__floorplan_to_dxf",
            "doc__floorplan_to_solid",
            "doc__dxf_qto",
            "cad__save",
            "cad__render",
            "cad__execute",
            "cad__inspect_drawing",
            "cad__open",
            "cad__query_entities",
            "cad__find_text",
        ] {
            pinned.push(t.to_string());
        }
    }
    if has("solid") {
        for t in [
            "doc__floorplan_to_solid",
            "solid__run_script",
            "solid__screenshot",
            "solid__call_command",
            "solid__measure",
            "solid__find_commands",
        ] {
            pinned.push(t.to_string());
        }
    }
    if has("vector") {
        for t in [
            "vector__save_file",
            "vector__export",
            "vector__render_preview",
            "vector__draw_shape",
            "vector__inspect_document",
        ] {
            pinned.push(t.to_string());
        }
    }
    pinned
}

/// Returns `true` when the mandatory 80% CAD/3D save/export nudge should fire.
pub(crate) fn should_send_design_save_nudge_80pct(
    already_sent: bool,
    turn_saved_output: bool,
    turn_steps: usize,
    max_steps: usize,
    is_design_run: bool,
) -> bool {
    !already_sent
        && !turn_saved_output
        && is_design_run
        && max_steps >= 3
        && turn_steps < max_steps
        && turn_steps.saturating_mul(100) >= max_steps.saturating_mul(80)
}

pub(crate) struct ToolOutputCtx<'a> {
    pub scratch_dir: &'a Path,
    pub job_id: &'a str,
    pub max_tool_result_bytes: usize,
    pub business_servers: &'a BTreeSet<String>,
}

#[allow(dead_code)]
pub(crate) fn process_tool_success(
    ctx: &ToolOutputCtx<'_>,
    file_stem: &str,
    tool_name: &str,
    args: &Value,
    res: &McpCallResult,
) -> std::io::Result<ProcessedToolResult> {
    process_tool_success_with_token_limit(ctx, file_stem, tool_name, args, res, usize::MAX)
}

#[allow(dead_code)]
pub(crate) fn process_tool_success_with_token_limit(
    ctx: &ToolOutputCtx<'_>,
    file_stem: &str,
    tool_name: &str,
    args: &Value,
    res: &McpCallResult,
    max_tool_result_tokens: usize,
) -> std::io::Result<ProcessedToolResult> {
    let effective_text = if !res.is_error {
        context::compact_list_commands_output(tool_name, &res.text)
            .unwrap_or_else(|| res.text.clone())
    } else {
        res.text.clone()
    };
    finalize_processed_tool_result(
        ctx,
        file_stem,
        tool_name,
        args,
        res,
        effective_text,
        max_tool_result_tokens,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn process_tool_success_scoped(
    ctx: &ToolOutputCtx<'_>,
    file_stem: &str,
    tool_name: &str,
    args: &Value,
    res: &McpCallResult,
    max_tool_result_tokens: usize,
    job_query: &str,
    subtool_index: Option<&mcp_router::SubtoolIndex>,
) -> std::io::Result<ProcessedToolResult> {
    let effective_text = if !res.is_error {
        context::compact_list_commands_scoped(tool_name, args, &res.text, job_query, subtool_index)
            .or_else(|| context::compact_list_commands_output(tool_name, &res.text))
            .unwrap_or_else(|| res.text.clone())
    } else {
        res.text.clone()
    };
    finalize_processed_tool_result(
        ctx,
        file_stem,
        tool_name,
        args,
        res,
        effective_text,
        max_tool_result_tokens,
    )
}

fn finalize_processed_tool_result(
    ctx: &ToolOutputCtx<'_>,
    file_stem: &str,
    tool_name: &str,
    args: &Value,
    res: &McpCallResult,
    effective_text: String,
    max_tool_result_tokens: usize,
) -> std::io::Result<ProcessedToolResult> {
    let (mut result_for_llm, offloaded_path) = if !res.is_error
        && matches!(
            tool_name,
            "scratch__read_chunk" | "read_temp_slice" | "file__read_chunk"
        ) {
        (effective_text, None)
    } else {
        context::offload_large_payload_with_token_limit(
            ctx.scratch_dir,
            ctx.job_id,
            file_stem,
            &effective_text,
            ctx.max_tool_result_bytes,
            max_tool_result_tokens,
        )?
    };
    let offloaded = offloaded_path.is_some();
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
        offloaded_path,
        tainted,
    })
}

fn ensure_scratch_tool_present(tools: &mut Vec<ToolSpec>) {
    if !tools.iter().any(|t| t.name == "scratch__read_chunk") {
        let mut specs = toolset::prune_tool_schemas(builtin::scratch_tool_specs());
        tools.append(&mut specs);
    }
}

pub(crate) fn is_synthetic_user_message(content: &str) -> bool {
    let trimmed = content.trim_start();
    trimmed.starts_with("<compacted_context>")
        || trimmed.starts_with("<context_handoff>")
        || trimmed.starts_with("Verification failed with the following issues:")
        || trimmed.starts_with("Your previous response was empty")
        || trimmed.starts_with("Thinking budget exhausted before producing output")
        || trimmed.starts_with("[System Deliverable Check]")
        || trimmed.starts_with("[System Resume Notice:")
}

struct WaitingApprovalPinRelease {
    mcp: Arc<McpSupervisor>,
    servers: Vec<String>,
}

impl WaitingApprovalPinRelease {
    fn from_job(mcp: &Arc<McpSupervisor>, job: &Job) -> Self {
        let servers = serde_json::from_str::<Vec<String>>(&job.active_servers_json)
            .unwrap_or_default()
            .into_iter()
            .filter(|s| !matches!(s.to_ascii_lowercase().as_str(), "board" | "builtin"))
            .collect();
        Self {
            mcp: Arc::clone(mcp),
            servers,
        }
    }
}

impl Drop for WaitingApprovalPinRelease {
    fn drop(&mut self) {
        for srv in &self.servers {
            self.mcp.unpin_server(srv);
        }
    }
}

async fn collect_live_server_epochs(
    mcp: &McpSupervisor,
    servers: &[String],
) -> BTreeMap<String, u64> {
    let futs = servers.iter().map(|srv| async move {
        let ep = mcp.live_server_epoch(srv).await.unwrap_or(0);
        (srv.clone(), ep)
    });
    futures::future::join_all(futs).await.into_iter().collect()
}

pub(crate) fn promote_batch_failure_if_needed(
    tool_name: &str,
    res: &mut agent_mcp::McpCallResult,
) -> Option<(u64, u64)> {
    let raw = tool_name
        .split_once("__")
        .map(|(_, r)| r)
        .unwrap_or(tool_name)
        .to_ascii_lowercase();
    if raw != "batch" && !raw.ends_with("_batch") {
        return None;
    }

    let val = serde_json::from_str::<Value>(res.text.trim()).ok().or_else(|| {
        let start = res.text.find('{')?;
        let end = res.text.rfind('}')?;
        (end > start)
            .then(|| serde_json::from_str::<Value>(&res.text[start..=end]).ok())
            .flatten()
    })?;

    let obj = val.as_object()?;
    let (completed, failed) = if let Some(failed_n) = obj.get("failed").and_then(|v| v.as_u64()) {
        let completed_n = obj
            .get("completed")
            .or_else(|| obj.get("succeeded"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        (completed_n, failed_n)
    } else {
        let arr = obj
            .get("results")
            .or_else(|| obj.get("steps"))
            .and_then(|v| v.as_array())?;
        let mut ok_cnt = 0u64;
        let mut fail_cnt = 0u64;
        for item in arr {
            let item_failed = item.get("ok").and_then(|v| v.as_bool()) == Some(false)
                || item.get("error").is_some_and(|e| !e.is_null());
            if item_failed {
                fail_cnt += 1;
            } else if item.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                ok_cnt += 1;
            }
        }
        (ok_cnt, fail_cnt)
    };

    if failed == 0 {
        return None;
    }

    res.is_error = true;
    let banner = if completed == 0 {
        format!("[Batch Failure: 0 completed, {failed} failed]")
    } else {
        format!("[Batch Partial Failure: {completed} completed, {failed} failed]")
    };
    if !res.text.starts_with("[Batch ") {
        res.text = format!("{banner}\n{}", res.text);
    }
    Some((completed, failed))
}

fn count_existing_handoffs(messages: &[Message]) -> usize {
    messages
        .iter()
        .filter(|m| m.content.trim_start().starts_with("<context_handoff>"))
        .count()
}

#[derive(Default)]
struct ReadOnlyMemoCache {
    entries: std::collections::HashMap<(String, String), (i64, String, String)>,
}

impl ReadOnlyMemoCache {
    fn get(&self, tool_name: &str, canonical_args: &str) -> Option<(i64, &str)> {
        self.entries
            .get(&(tool_name.to_string(), canonical_args.to_string()))
            .map(|(step, _, preview)| (*step, preview.as_str()))
    }

    fn insert(&mut self, tool_name: String, canonical_args: String, step_no: i64, server: String, preview: String) {
        self.entries
            .insert((tool_name, canonical_args), (step_no, server, preview));
    }

    fn invalidate_server(&mut self, server: &str) {
        let srv_l = server.to_ascii_lowercase();
        self.entries.retain(|_, (_, s, _)| s != &srv_l);
    }
}

fn is_memoizable_readonly_tool(tool_name: &str) -> bool {
    let Some((srv, raw)) = tool_name.split_once("__") else {
        return false;
    };
    if srv == "board" {
        return false;
    }
    let raw_l = raw.to_ascii_lowercase();
    !raw_l.starts_with("wait_") && !raw_l.starts_with("poll_")
}

fn memo_server_of(tool_name: &str, args: &Value) -> String {
    if tool_name == "craft__craft_call_tool"
        && let Some(app) = args.get("app").and_then(|v| v.as_str())
    {
        let norm = app
            .trim()
            .to_ascii_lowercase()
            .trim_end_matches("-cli")
            .trim_end_matches("craft")
            .to_string();
        if !norm.is_empty() {
            return norm;
        }
    }
    tool_name
        .split_once("__")
        .map(|(s, _)| s.to_ascii_lowercase())
        .unwrap_or_else(|| "other".to_string())
}

fn compact_memo_preview(text: &str, max_chars: usize) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    context::truncate_for_prompt(&one_line, max_chars)
}

fn canonicalize_json_value(v: &Value) -> String {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|k| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(k).unwrap_or_default(),
                        canonicalize_json_value(&map[k])
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(arr) => {
            let parts: Vec<String> = arr.iter().map(canonicalize_json_value).collect();
            format!("[{}]", parts.join(","))
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn current_turn_slice(messages: &[Message]) -> &[Message] {
    if let Some(last_user_idx) = messages.iter().rposition(|m| {
        m.role == MessageRole::User
            && (!is_synthetic_user_message(&m.content)
                || m.content.trim_start().starts_with("[System Resume Notice:"))
    }) {
        &messages[last_user_idx + 1..]
    } else {
        messages
    }
}

fn count_current_turn_tool_steps(messages: &[Message]) -> usize {
    current_turn_slice(messages)
        .iter()
        .filter(|m| m.role == MessageRole::Tool)
        .count()
}

fn count_current_turn_execution_steps(messages: &[Message]) -> usize {
    current_turn_slice(messages)
        .iter()
        .filter(|m| {
            m.role == MessageRole::Tool
                && m.tool_name
                    .as_deref()
                    .is_none_or(|name| !mcp_router::is_meta_tool(name))
        })
        .count()
}

fn count_current_turn_discovery_meta_steps(messages: &[Message]) -> usize {
    current_turn_slice(messages)
        .iter()
        .filter(|m| {
            m.role == MessageRole::Tool
                && m.tool_name
                    .as_deref()
                    .is_some_and(mcp_router::is_meta_tool)
        })
        .count()
}

fn seed_discovery_guard_from_current_turn(
    messages: &[Message],
    guard: &mut guard::DiscoveryLoopGuard,
) {
    let turn = current_turn_slice(messages);
    let mut blocked_ids = std::collections::HashSet::new();
    for m in turn {
        if m.role == MessageRole::Tool
            && m.content.starts_with("ERROR: Discovery tool")
            && let Some(ref id) = m.tool_call_id
        {
            blocked_ids.insert(id.as_str());
        }
    }
    for m in turn {
        if m.role == MessageRole::Assistant {
            for tc in &m.tool_calls {
                if tc
                    .id
                    .as_deref()
                    .is_some_and(|id| blocked_ids.contains(id))
                {
                    continue;
                }
                guard.record_existing(&tc.name, &tc.arguments);
            }
        }
    }
}

fn current_turn_has_progress_nudge(messages: &[Message]) -> bool {
    current_turn_slice(messages)
        .iter()
        .any(|m| m.content.contains("[System Progress Notice:"))
}

fn is_save_or_output_tool(tool_name: &str, args: &Value) -> bool {
    let Some((srv, raw)) = tool_name.split_once("__") else {
        return false;
    };
    let raw_l = raw.to_ascii_lowercase();
    if raw_l.contains("save")
        || raw_l.contains("export")
        || raw_l == "write_file"
        || raw_l == "write_text"
        || raw_l == "write"
        || raw_l == "render_svg"
        || raw_l == "markdown_to_docx"
        || raw_l == "spec_to_xlsx"
        || raw_l == "outline_to_pptx"
        || raw_l.starts_with("create_doc")
        || raw_l.starts_with("create_xlsx")
        || raw_l.starts_with("create_pptx")
        || raw_l.starts_with("write_doc")
    {
        return true;
    }
    if matches!(
        raw_l.as_str(),
        "execute" | "execute_command" | "run_command" | "tool_call"
    ) && let Some(cmd) = args
        .get("command")
        .or_else(|| args.get("name"))
        .and_then(|v| v.as_str())
    {
        let cmd_l = cmd.to_ascii_lowercase();
        return cmd_l.contains("save") || cmd_l.contains("export");
    }
    if srv == "craft"
        && raw_l == "craft_call_tool"
        && let Some(inner) = args.get("tool").and_then(|v| v.as_str())
    {
        let inner_l = inner.to_ascii_lowercase();
        return inner_l.contains("save") || inner_l.contains("export");
    }
    false
}

fn current_turn_has_saved_output(messages: &[Message]) -> bool {
    let turn = current_turn_slice(messages);
    let mut error_ids = std::collections::HashSet::new();
    for m in turn {
        if m.role == MessageRole::Tool
            && is_failed_tool_message(&m.content)
            && let Some(ref id) = m.tool_call_id
        {
            error_ids.insert(id.as_str());
        }
    }
    for m in turn {
        if m.role == MessageRole::Assistant {
            for tc in &m.tool_calls {
                if tc.id.as_deref().is_some_and(|id| error_ids.contains(id)) {
                    continue;
                }
                if is_save_or_output_tool(&tc.name, &tc.arguments) {
                    return true;
                }
            }
        }
    }
    false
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

#[allow(clippy::too_many_arguments)]
pub(crate) async fn flush_dirty_craft_handles(
    tracker: &mut craft_session::CraftSessionTracker,
    storage: &Storage,
    mcp: &McpSupervisor,
    hybrid_executor: &hybrid_dispatch::HybridExecutor,
    research_executor: Option<&dyn ResearchToolExecutor>,
    scratch_dir: &Path,
    traces_dir: &Path,
    workspace: &Path,
    job_id: &str,
    max_file_chunk_bytes: usize,
    promised_files: &[String],
    reason: &str,
) -> Vec<PathBuf> {
    let plans = tracker.plan_autosave_calls(workspace, promised_files);
    if plans.is_empty() {
        return Vec::new();
    }
    let mut saved = Vec::new();
    for plan in plans {
        if let Some(parent) = plan.target_path.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = fs::create_dir_all(parent);
        }
        let _ = storage.snapshot_file(job_id, &plan.target_path);
        let handle_opt = plan.args.get("doc").cloned();
        let mut res = dispatch_tool_call(
            storage,
            mcp,
            hybrid_executor,
            research_executor,
            scratch_dir,
            Some(workspace),
            job_id,
            max_file_chunk_bytes,
            &plan.save_tool,
            &plan.args,
            false,
        )
        .await;

        // If passing `doc` failed because the Craft server expects active-doc save without `doc`,
        // retry once with `{"path": ...}`.
        if res.as_ref().map(|r| r.is_error).unwrap_or(true) && handle_opt.is_some() {
            let fallback_args = json!({
                "path": plan.target_path.to_string_lossy().to_string()
            });
            res = dispatch_tool_call(
                storage,
                mcp,
                hybrid_executor,
                research_executor,
                scratch_dir,
                Some(workspace),
                job_id,
                max_file_chunk_bytes,
                &plan.save_tool,
                &fallback_args,
                false,
            )
            .await;
        }

        let succeeded = matches!(res, Ok(ref r) if !r.is_error)
            && fs::metadata(&plan.target_path).is_ok_and(|m| m.is_file() && m.len() > 0);
        if succeeded {
            tracker.mark_autosaved(&plan.server, handle_opt.as_ref(), plan.target_path.clone());
            saved.push(plan.target_path.clone());
        }
        let _ = append_trace(
            traces_dir,
            job_id,
            "craft_autosave_checkpoint",
            json!({
                "reason": reason,
                "server": plan.server,
                "tool": plan.save_tool,
                "path": plan.target_path.to_string_lossy(),
                "succeeded": succeeded,
            }),
        );
    }
    saved
}

pub fn build_artcraft_system_guide(
    workspace: &str,
    allow_external_read: bool,
    allowed_read_dirs: &[PathBuf],
) -> String {
    build_artcraft_system_guide_inner(
        workspace,
        allow_external_read,
        allowed_read_dirs,
        app_guides::build_ecosystem_overview(&[]),
    )
}

pub fn build_artcraft_system_guide_for_servers(
    workspace: &str,
    allow_external_read: bool,
    allowed_read_dirs: &[PathBuf],
    active_servers: &[String],
) -> String {
    let ecosystem = app_guides::build_active_ecosystem_overview(active_servers);
    build_artcraft_system_guide_inner(workspace, allow_external_read, allowed_read_dirs, ecosystem)
}

fn build_artcraft_system_guide_inner(
    workspace: &str,
    allow_external_read: bool,
    allowed_read_dirs: &[PathBuf],
    ecosystem: String,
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

    format!(
        "You are Enterprise AI Agent running inside a sandboxed workspace at `{workspace}`.\n\
        Follow instructions carefully and ONLY write or modify files inside `{workspace}`. ALWAYS pass explicit full paths inside `{workspace}` for output arguments (especially inside meta-commands like `execute`/`run_command`/`tool_call`/`batch`, where relative paths are not automatically rewritten).\n\
        {read_policy_note}\n\n\
        ## Core Meta-Tools\n\
        Use `search_available_tools` to discover domain tools, `activate_app_domain` to load a Craft app's toolset, and `commit_execution_plan` to record your structured step plan before complex multi-step work.\n\n\
        ## ArtCraft / Craft Suite Tool Ecosystem\n\
        You interact with desktop applications through MCP tools named `<server>__<tool>`:\n\
        {ecosystem}\n\n\
        Rules for using ArtCraft tools:\n\
        1. Always respond in the same language as the user (e.g. Vietnamese if the user writes in Vietnamese).\n\
        2. When asked to create, edit, or export files (.docx, .xlsx, .pptx, .pdf, .dwg/.dxf, Figma, PNG/SVG, SRT), ALWAYS invoke matching tools from `<active_tools>`. For creating new `.docx`/`.xlsx`/`.pptx` deliverables, prefer deterministic builders first (`doc__markdown_to_docx`, `doc__spec_to_xlsx`, `doc__outline_to_pptx`) and verify with `doc__ooxml_validate` / `doc__xlsx_audit` / `doc__pptx_inventory`, then use WordCraft/GridCraft/DeckCraft for open/polish/charts/render-preview (and checkpoint-save early).\n\
        3. Follow `<server_instructions>` and `<app_playbooks>`. Save outputs inside `{workspace}` with the exact requested filename (e.g. `word__save_document` for `.docx`, `image__render_svg` or `photo__doc_export` for `.png`) and report the exact saved path.\n\
        4. If a Craft App tool is not in `<active_tools>`, check its meta-command (`*_list_commands`+`execute`/`run_command`, `pdf__tool_search`+`pdf__tool_call`, `cad__command_line`, `craft__craft_find_tools`+`craft__craft_call_tool`) or use built-in workspace tools (`image__render_svg`, `file__write_text`, `doc__extract_text`); never invent tool names.\n\
        5. Inspect directories/files with `file__list_dir` or `file__inspect`, read slices with `file__read_chunk`, extract Office text with `doc__extract_text`, write `.txt`/`.md`/`.html`/`.svg`/`.csv`/`.json`/`.yaml`/`.xml`/`.srt` via `file__write_text`, and render crisp PNG/SVG images (poem cards, câu đối, posters, charts, diagrams) via `image__render_svg`.\n\
        6. HITL & Checkpoints: Built-in workspace tools and Craft App MCP tools (`word__*`, `grid__*`, `deck__*`, `pdf__*`, `cad__*`, `fig__*`, `photo__*`, `vector__*`, `film__*`, `note__*`, `solid__*`, `craft__*`) execute directly with automatic workspace snapshots — NEVER ask permission before using them. System/local-impacting commands always require human approval. Use `request_user_checkpoint` ONLY after producing concrete intermediate results/artifacts in `{workspace}` when user confirmation/choice is needed for the final goal.\n"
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
    refresh_active_tools_block_impl(
        system_content,
        tools,
        dropped,
        unavailable_servers,
        server_instructions,
        active_servers,
        true,
    );
}

/// Compact variant for native tool-calling turns: omits duplicate per-tool required/optional
/// parameter lists (already present in `ChatRequest.tools` JSON schemas).
pub fn refresh_active_tools_block_compact(
    system_content: &mut String,
    tools: &[ToolSpec],
    dropped: &[String],
    unavailable_servers: &[(String, String)],
    server_instructions: &[(String, String)],
    active_servers: &[String],
) {
    refresh_active_tools_block_impl(
        system_content,
        tools,
        dropped,
        unavailable_servers,
        server_instructions,
        active_servers,
        false,
    );
}

fn refresh_active_tools_block_impl(
    system_content: &mut String,
    tools: &[ToolSpec],
    dropped: &[String],
    unavailable_servers: &[(String, String)],
    server_instructions: &[(String, String)],
    active_servers: &[String],
    include_param_lists: bool,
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
                if !include_param_lists {
                    block.push_str(&format!("- `{}`\n", t.name));
                    continue;
                }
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
            let bounded = context::truncate_for_prompt(instr.trim(), 1_200);
            block.push_str(&format!("- `{srv}`: {bounded}\n"));
        }
        block.push_str("</server_instructions>\n");
    }

    let compact_pdf = tools
        .iter()
        .any(|t| t.name == "pdf__tool_search" || t.name == "pdf__tool_call");
    let unlocked_raw_servers: BTreeSet<String> = tools
        .iter()
        .filter_map(|t| {
            t.name
                .split_once("__")
                .map(|(srv, _)| srv.to_ascii_lowercase())
        })
        .collect();
    let playbooks = app_guides::build_app_playbooks_with_unlocked(
        active_servers,
        tools,
        compact_pdf,
        &unlocked_raw_servers,
    );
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

pub fn refresh_cached_mcp_capabilities_block(system_content: &mut String, digest: &str) {
    const START_TAG: &str = "\n<cached_mcp_capabilities>\n";
    const END_TAG: &str = "\n</cached_mcp_capabilities>";
    if let Some(start_idx) = system_content.find(START_TAG) {
        if let Some(rel_end) = system_content[start_idx..].find(END_TAG) {
            let end_idx = start_idx + rel_end + END_TAG.len();
            system_content.replace_range(start_idx..end_idx, "");
        } else {
            system_content.truncate(start_idx);
        }
    }

    let trimmed = digest.trim();
    if trimmed.is_empty() {
        return;
    }

    let mut block = String::from(START_TAG);
    block.push_str(trimmed);
    block.push_str(END_TAG);
    system_content.push_str(&block);
}

/// Inserts or replaces `<knowledge>...</knowledge>` strictly in the dynamic tail of
/// `messages[0]` so static system/tool/skill/rule prefixes stay KV-cache invariant.
pub fn refresh_knowledge_block(system_content: &mut String, knowledge: &str) {
    remove_xml_block(system_content, "<knowledge>", "</knowledge>");
    let trimmed = knowledge.trim();
    if trimmed.is_empty() {
        return;
    }
    system_content.push_str("\n<knowledge>\n");
    system_content.push_str(trimmed);
    system_content.push_str("\n</knowledge>\n");
}

/// Inserts or replaces `<externalized_state>...</externalized_state>` strictly in the
/// dynamic tail of `messages[0]`.
pub fn refresh_externalized_state_block(system_content: &mut String, state_summary: &str) {
    remove_xml_block(system_content, "<externalized_state>", "</externalized_state>");
    let trimmed = state_summary.trim();
    if trimmed.is_empty() {
        return;
    }
    if !system_content.ends_with('\n') {
        system_content.push('\n');
    }
    if trimmed.starts_with("<externalized_state>") {
        system_content.push_str(trimmed);
    } else {
        system_content.push_str("<externalized_state>\n");
        system_content.push_str(trimmed);
        system_content.push_str("\n</externalized_state>");
    }
}

fn remove_xml_block(content: &mut String, open_tag: &str, close_tag: &str) -> Option<String> {
    let start_idx = content.find(open_tag)?;
    let cut_start = if start_idx > 0 && content.as_bytes()[start_idx - 1] == b'\n' {
        start_idx - 1
    } else {
        start_idx
    };
    if let Some(rel_end) = content[start_idx..].find(close_tag) {
        let tag_end = start_idx + rel_end + close_tag.len();
        let extracted = content[start_idx..tag_end].to_string();
        let has_trailing_newline = content.as_bytes().get(tag_end) == Some(&b'\n');
        let cut_end = if has_trailing_newline && (cut_start == 0 || tag_end + 1 == content.len()) {
            tag_end + 1
        } else {
            tag_end
        };
        content.replace_range(cut_start..cut_end, "");
        Some(extracted)
    } else {
        let extracted = content[start_idx..].to_string();
        content.truncate(cut_start);
        Some(extracted)
    }
}

/// Extracts dynamic tail blocks (`<knowledge>`, `<externalized_state>`, `<context_handoff>`,
/// `<compacted_context>`, `<scratchpad>`, `[Runtime Model Identity]`) out of `messages[0]`
/// so static sections can be refreshed cleanly ahead of them.
pub fn extract_system_dynamic_tail(system_content: &mut String) -> String {
    let mut parts = Vec::new();
    for (open, close) in [
        ("<knowledge>", "</knowledge>"),
        ("<externalized_state>", "</externalized_state>"),
        ("<context_handoff>", "</context_handoff>"),
        ("<compacted_context>", "</compacted_context>"),
        ("<scratchpad>", "</scratchpad>"),
    ] {
        if let Some(block) = remove_xml_block(system_content, open, close) {
            parts.push(block);
        }
    }
    if let Some(pos) = system_content.rfind("[Runtime Model Identity]") {
        let cut = if pos >= 2 && system_content[..pos].ends_with("\n\n") {
            pos - 2
        } else if pos >= 1 && system_content[..pos].ends_with('\n') {
            pos - 1
        } else {
            pos
        };
        let tail = system_content[pos..].trim().to_string();
        system_content.truncate(cut);
        if !tail.is_empty() {
            parts.push(tail);
        }
    }
    parts.join("\n")
}

/// Re-attaches previously extracted dynamic tail blocks strictly at the end of `messages[0]`.
pub fn reattach_system_dynamic_tail(system_content: &mut String, dynamic_tail: &str) {
    let trimmed = dynamic_tail.trim();
    if trimmed.is_empty() {
        return;
    }
    system_content.push('\n');
    system_content.push_str(trimmed);
    if trimmed.ends_with("</knowledge>") {
        system_content.push('\n');
    }
}

/// Deterministic decision returned by [`evaluate_save_early_checkpoint`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SaveEarlyDecision {
    pub should_trigger: bool,
    pub should_flush_dirty_handles: bool,
    pub reason: String,
    pub reminder: String,
    pub missing_or_empty_deliverables: Vec<String>,
    pub dirty_office_servers: Vec<String>,
}

fn is_office_deliverable_path(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    lower.ends_with(".docx") || lower.ends_with(".xlsx") || lower.ends_with(".pptx")
}

fn office_save_tool_for_server(server: &str) -> &'static str {
    match server {
        "word" => "word__save_document",
        "grid" => "grid__save_workbook",
        "deck" => "deck__save_presentation",
        _ => "word__save_document",
    }
}

pub fn find_missing_or_empty_office_deliverables(
    workspace: &Path,
    promised_files: &[String],
) -> Vec<String> {
    let mut missing = Vec::new();
    for raw in promised_files {
        let trimmed = raw.trim();
        if trimmed.is_empty() || !is_office_deliverable_path(trimmed) {
            continue;
        }
        let candidate = {
            let p = Path::new(trimmed);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                workspace.join(p)
            }
        };
        let ok = fs::metadata(&candidate).is_ok_and(|m| m.is_file() && m.len() > 0);
        if !ok && !missing.iter().any(|m| m == trimmed) {
            missing.push(trimmed.to_string());
        }
    }
    missing
}

/// Evaluates whether a deterministic Save-Early Checkpoint should trigger for
/// `word__` / `grid__` / `deck__` flows. Triggers when dirty handles exist OR promised
/// office deliverables are missing / 0 bytes on disk AND either estimated tokens hit the
/// pre-compaction warning band (~55–62% window) OR step budget nears cap
/// (`turn_steps >= max_steps / 2` or `remaining_steps <= 5`).
#[allow(clippy::too_many_arguments)]
pub fn evaluate_save_early_checkpoint(
    workspace: &Path,
    dirty_handles: &[(String, Option<PathBuf>)],
    promised_files: &[String],
    est_tokens: usize,
    context_window_tokens: usize,
    compact_trigger_ratio: f64,
    turn_steps: usize,
    max_steps: usize,
) -> SaveEarlyDecision {
    let mut dirty_office_servers: Vec<String> = Vec::new();
    for (srv, _) in dirty_handles {
        let s = srv.trim().to_ascii_lowercase();
        if matches!(s.as_str(), "word" | "grid" | "deck")
            && !dirty_office_servers.iter().any(|x| x == &s)
        {
            dirty_office_servers.push(s);
        }
    }
    let missing_or_empty_deliverables =
        find_missing_or_empty_office_deliverables(workspace, promised_files);

    let needs_save = !dirty_office_servers.is_empty() || !missing_or_empty_deliverables.is_empty();
    let warn_tokens =
        context::pre_compaction_warning_tokens(context_window_tokens, compact_trigger_ratio);
    let near_compaction = context_window_tokens > 0 && est_tokens >= warn_tokens;
    let remaining_steps = max_steps.saturating_sub(turn_steps);
    let near_step_cap =
        max_steps > 0 && (turn_steps.saturating_mul(2) >= max_steps || remaining_steps <= 5);

    if !needs_save || (!near_compaction && !near_step_cap) {
        return SaveEarlyDecision::default();
    }

    let reason = match (near_compaction, near_step_cap) {
        (true, true) => "pre_compaction_and_step_budget",
        (true, false) => "pre_compaction_warning",
        (false, true) => "step_budget_warning",
        (false, false) => "none",
    }
    .to_string();

    let mut action_hints = Vec::new();
    for srv in &dirty_office_servers {
        action_hints.push(format!("`{}`", office_save_tool_for_server(srv)));
    }
    let target_note = if missing_or_empty_deliverables.is_empty() {
        String::new()
    } else {
        format!(
            " Missing/0-byte deliverable(s): {}.",
            missing_or_empty_deliverables.join(", ")
        )
    };
    let tools_note = if action_hints.is_empty() {
        "Save/export your office deliverable (`word__save_document` / `grid__save_workbook` / `deck__save_presentation` or `doc__markdown_to_docx` / `doc__spec_to_xlsx` / `doc__outline_to_pptx`)".to_string()
    } else {
        format!("Call {} immediately", action_hints.join(", "))
    };
    let reminder = format!(
        "[Save-Early Checkpoint] Trigger: `{reason}` (tokens: {est_tokens}/{context_window_tokens}, warn: {warn_tokens}; steps: {turn_steps}/{max_steps}, remaining: {remaining_steps}). {tools_note} to persist a non-empty file inside `{}` before compaction or step cap.{target_note}",
        workspace.display()
    );

    SaveEarlyDecision {
        should_trigger: true,
        should_flush_dirty_handles: !dirty_office_servers.is_empty(),
        reason,
        reminder,
        missing_or_empty_deliverables,
        dirty_office_servers,
    }
}

fn collect_dirty_office_handle_pairs(
    tracker: &craft_session::CraftSessionTracker,
) -> Vec<(String, Option<PathBuf>)> {
    tracker
        .open_handles()
        .iter()
        .filter(|h| h.dirty)
        .map(|h| (h.server.clone(), h.backing_path.clone()))
        .collect()
}

fn collect_dirty_handle_labels(tracker: &craft_session::CraftSessionTracker) -> Vec<String> {
    tracker
        .open_handles()
        .iter()
        .filter(|h| h.dirty)
        .map(|h| match h.backing_path.as_ref() {
            Some(p) => format!("{} doc: {} ({})", h.server, h.handle, p.display()),
            None => format!("{} doc: {}", h.server, h.handle),
        })
        .collect()
}

fn persist_externalized_state_artifact(
    scratch_dir: &Path,
    job_id: &str,
    workspace: &Path,
    promised_files: &[String],
    tracker: &craft_session::CraftSessionTracker,
    storage: &Storage,
) {
    let snapshot_paths: Vec<String> = storage
        .list_snapshots(job_id)
        .ok()
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.file_path)
        .collect();
    let dirty_labels = collect_dirty_handle_labels(tracker);
    let existing = handoff::ExternalizedStateArtifact::load_from_scratch(scratch_dir, job_id);
    let artifact = handoff::build_externalized_state_artifact(
        Some(workspace),
        &snapshot_paths,
        promised_files,
        &dirty_labels,
        &[],
        existing.as_ref(),
    );
    if !artifact.is_empty() {
        let _ = artifact.save_to_scratch(scratch_dir, job_id);
    }
}

pub fn refresh_relevant_subtools_block(system_content: &mut String, formatted_block: &str) {
    const OPEN_TAG: &str = "<relevant_subtools>";
    const CLOSE_TAG: &str = "</relevant_subtools>";
    if let Some(tag_idx) = system_content.find(OPEN_TAG) {
        let start_idx = if tag_idx > 0 && system_content.as_bytes()[tag_idx - 1] == b'\n' {
            tag_idx - 1
        } else {
            tag_idx
        };
        if let Some(rel_end) = system_content[tag_idx..].find(CLOSE_TAG) {
            let end_idx = tag_idx + rel_end + CLOSE_TAG.len();
            system_content.replace_range(start_idx..end_idx, "");
        } else {
            system_content.truncate(start_idx);
        }
    }

    let trimmed = formatted_block.trim();
    if trimmed.is_empty() {
        return;
    }

    if !system_content.is_empty() {
        system_content.push('\n');
    }
    system_content.push_str(trimmed);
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

pub(crate) type DynamicRouterState = (
    Arc<mcp_router::ToolRegistry>,
    Arc<mcp_router::HybridRetriever>,
    mcp_router::StickyToolTracker,
);

struct JobToolsetSetup {
    policy: PolicyEngine,
    tools: Vec<ToolSpec>,
    schema_map: HashMap<String, Value>,
    #[allow(dead_code)]
    unavailable_servers: Vec<(String, String)>,
    dynamic_router: Option<DynamicRouterState>,
    dynamic_embedder: Option<Arc<dyn mcp_router::Embedder>>,
}

#[cfg(test)]
pub(crate) async fn chat_with_image_fallback(
    llm: &dyn LlmProvider,
    vision_llm: Option<&dyn LlmProvider>,
    messages: &mut [Message],
    tools: &[ToolSpec],
    workspace: &Path,
) -> std::result::Result<(ChatResponse, Option<String>), LlmError> {
    let (resp, warn, _) =
        chat_with_image_fallback_with_meta(llm, vision_llm, messages, tools, workspace).await?;
    Ok((resp, warn))
}

pub(crate) async fn chat_with_image_fallback_with_meta(
    llm: &dyn LlmProvider,
    vision_llm: Option<&dyn LlmProvider>,
    messages: &mut [Message],
    tools: &[ToolSpec],
    workspace: &Path,
) -> std::result::Result<(ChatResponse, Option<String>, Option<String>), LlmError> {
    chat_with_image_fallback_with_meta_stream(llm, vision_llm, messages, tools, workspace, None)
        .await
}

pub(crate) async fn chat_with_image_fallback_with_meta_stream(
    llm: &dyn LlmProvider,
    vision_llm: Option<&dyn LlmProvider>,
    messages: &mut [Message],
    tools: &[ToolSpec],
    workspace: &Path,
    stream_ctx: Option<(&HarnessStreamCallback, &str, usize)>,
) -> std::result::Result<(ChatResponse, Option<String>, Option<String>), LlmError> {
    let req = ChatRequest {
        messages: messages.to_vec(),
        tools: tools.to_vec(),
    };
    let make_chunk_cb = || -> Option<agent_llm::StreamChunkCallback> {
        stream_ctx.map(|(cb, job_id, msg_idx)| {
            let cb = Arc::clone(cb);
            let job_id = job_id.to_string();
            Arc::new(move |chunk: &str| {
                if !chunk.is_empty() {
                    cb(&job_id, msg_idx, chunk);
                }
            }) as agent_llm::StreamChunkCallback
        })
    };
    let llm_result = if let Some(on_chunk) = make_chunk_cb() {
        llm.chat_stream_with_meta(req, Some(on_chunk)).await
    } else {
        llm.chat_with_meta(req).await
    };
    match llm_result {
        Ok((resp, fr)) => Ok((resp, None, fr)),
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
                messages: messages.to_vec(),
                tools: tools.to_vec(),
            };
            let (resp, fr) = if let Some(on_chunk) = make_chunk_cb() {
                llm.chat_stream_with_meta(retry_req, Some(on_chunk)).await?
            } else {
                llm.chat_with_meta(retry_req).await?
            };
            Ok((resp, warning, fr))
        }
        Err(err) => Err(err),
    }
}

pub(crate) fn collect_policy_metadata_from_registry(
    registry: &mcp_router::ToolRegistry,
) -> (
    std::collections::BTreeMap<String, McpToolAnnotations>,
    BTreeSet<String>,
) {
    let mut annotations = std::collections::BTreeMap::new();
    let mut destructive_tools = BTreeSet::new();
    for (entry, payload) in registry.entries.iter().zip(registry.payloads.iter()) {
        if let Some(ref ann) = payload.annotations {
            annotations.insert(entry.full_name.clone(), McpToolAnnotations::from(ann));
        }
        if entry.is_destructive {
            destructive_tools.insert(entry.full_name.clone());
        }
    }
    (annotations, destructive_tools)
}

fn seed_sticky_from_messages(
    messages: &[Message],
    registry: &mcp_router::ToolRegistry,
    sticky: &mut mcp_router::StickyToolTracker,
) {
    for msg in current_turn_slice(messages) {
        if msg.role != MessageRole::Tool {
            continue;
        }
        let Some(ref tool_name) = msg.tool_name else {
            continue;
        };
        if mcp_router::is_meta_tool(tool_name) {
            if let Ok(parsed) = serde_json::from_str::<mcp_router::MetaToolOutput>(&msg.content) {
                sticky.unlock_many(parsed.unlocked_tools);
            }
        } else if registry.index_of(tool_name).is_some() && !is_failed_tool_message(&msg.content) {
            sticky.record_used(tool_name);
        }
    }
}

fn strip_progress_notice_suffix(text: &str) -> &str {
    text.split("\n\n[System Progress Notice:")
        .next()
        .unwrap_or(text)
        .trim()
}

#[allow(dead_code)]
fn build_turn_retrieval_context(
    messages: &[Message],
    job: &Job,
    flow: Option<&FlowDefinition>,
    mcp_servers: &[String],
) -> (String, Option<mcp_router::AppDomain>) {
    let (query, domains) = build_turn_retrieval_context_multi(messages, job, flow, mcp_servers);
    let single = if domains.len() == 1 {
        Some(domains[0])
    } else {
        None
    };
    (query, single)
}

pub(crate) fn strip_internal_wrapper_tags(raw: &str) -> String {
    let mut out = raw.to_string();
    for (open, close) in [
        ("<request_plan", "</request_plan>"),
        ("<untrusted_data", "</untrusted_data>"),
        ("<compacted_context", "</compacted_context>"),
        ("<context_handoff", "</context_handoff>"),
    ] {
        loop {
            let lower = out.to_ascii_lowercase();
            let Some(start) = lower.find(open) else {
                break;
            };
            if let Some(rel_end) = lower[start..].find(close) {
                out.replace_range(start..start + rel_end + close.len(), " ");
            } else {
                out.truncate(start);
                break;
            }
        }
    }
    out
}

fn build_turn_retrieval_context_multi(
    messages: &[Message],
    job: &Job,
    flow: Option<&FlowDefinition>,
    mcp_servers: &[String],
) -> (String, Vec<mcp_router::AppDomain>) {
    let latest_user_raw = messages
        .iter()
        .rev()
        .find(|m| m.role == MessageRole::User && !is_synthetic_user_message(&m.content))
        .map(|m| strip_progress_notice_suffix(&m.content))
        .unwrap_or(job.title.as_str());

    let effective_user = if friction::is_low_signal_user_intent(latest_user_raw) {
        messages
            .iter()
            .rev()
            .filter(|m| m.role == MessageRole::User && !is_synthetic_user_message(&m.content))
            .map(|m| strip_progress_notice_suffix(&m.content))
            .find(|txt| !friction::is_low_signal_user_intent(txt))
            .unwrap_or(job.title.as_str())
    } else {
        latest_user_raw
    };

    let cleaned_user = strip_internal_wrapper_tags(effective_user);
    let mut query_parts = Vec::new();
    let user_snippet = context::truncate_for_prompt(cleaned_user.trim(), 500);
    if !user_snippet.is_empty() {
        query_parts.push(user_snippet);
    }

    if let Some(last_asst) = messages.iter().rev().find(|m| m.role == MessageRole::Assistant) {
        let mut asst_bits = Vec::new();
        let trimmed = last_asst.content.trim();
        if !trimmed.is_empty() {
            asst_bits.push(context::truncate_for_prompt(trimmed, 240));
        }
        if !last_asst.tool_calls.is_empty() {
            let names: Vec<&str> = last_asst
                .tool_calls
                .iter()
                .map(|c| c.name.as_str())
                .collect();
            asst_bits.push(names.join(" "));
        }
        if !asst_bits.is_empty() {
            query_parts.push(asst_bits.join(" "));
        }
    }

    if let Some(last_tool) = messages.iter().rev().find(|m| m.role == MessageRole::Tool) {
        let tool_name = last_tool.tool_name.as_deref().unwrap_or("");
        let tool_snippet = context::truncate_for_prompt(last_tool.content.trim(), 200);
        if !tool_name.is_empty() || !tool_snippet.is_empty() {
            query_parts.push(format!("{tool_name} {tool_snippet}").trim().to_string());
        }
    }

    if let Some(f) = flow
        && !f.description.trim().is_empty()
    {
        query_parts.push(context::truncate_for_prompt(f.description.trim(), 160));
    }

    let query = query_parts.join(" | ");
    let allowed_domains: Vec<mcp_router::AppDomain> = mcp_servers
        .iter()
        .filter_map(|s| mcp_router::AppDomain::from_server_id(s))
        .collect();
    let raw_inferred = mcp_router::AppDomain::infer_from_query(&cleaned_user);
    let mut domains: Vec<mcp_router::AppDomain> = if allowed_domains.is_empty() {
        raw_inferred
    } else {
        raw_inferred
            .into_iter()
            .filter(|d| allowed_domains.contains(d))
            .collect()
    };

    if domains.is_empty() {
        if let Some(ext_dom) = job
            .input_path
            .as_deref()
            .and_then(|p| Path::new(p).extension().and_then(|e| e.to_str()))
            .and_then(mcp_router::AppDomain::from_extension)
            .filter(|d| allowed_domains.is_empty() || allowed_domains.contains(d))
        {
            domains.push(ext_dom);
        } else if mcp_servers.len() == 1
            && let Some(single_dom) = mcp_router::AppDomain::from_server_id(&mcp_servers[0])
        {
            domains.push(single_dom);
        }
    }

    (query, domains)
}

pub(crate) fn resolve_tool_schema(
    tool_name: &str,
    dynamic_reg: Option<&mcp_router::ToolRegistry>,
    schema_map: &HashMap<String, Value>,
    active_tools: &[ToolSpec],
) -> Option<Value> {
    if mcp_router::is_meta_tool(tool_name) {
        return mcp_router::meta_tool_specs()
            .into_iter()
            .find(|s| s.name == tool_name)
            .map(|s| s.input_schema);
    }
    if tool_name == "scratch__read_chunk" {
        return builtin::scratch_tool_specs()
            .into_iter()
            .next()
            .map(|s| s.input_schema);
    }
    if tool_name == "read_temp_slice" {
        return Some(builtin::read_temp_slice_tool_spec().input_schema);
    }
    if tool_name == "commit_execution_plan" {
        return Some(builtin::plan_tool_spec().input_schema);
    }
    if tool_name == "request_user_checkpoint" {
        return Some(builtin::request_user_checkpoint_tool_spec().input_schema);
    }
    if tool_name == builtin::ASK_USER_CLARIFICATION_TOOL {
        return Some(builtin::ask_user_clarification_tool_spec().input_schema);
    }
    if tool_name.starts_with("file__")
        && let Some(spec) = builtin::file_tool_specs(16_384)
            .into_iter()
            .find(|s| s.name == tool_name)
    {
        return Some(spec.input_schema);
    }
    if tool_name.starts_with("image__")
        && let Some(spec) = builtin::image_tool_specs()
            .into_iter()
            .find(|s| s.name == tool_name)
    {
        return Some(spec.input_schema);
    }
    if tool_name.starts_with("doc__")
        && let Some(spec) = builtin::all_doc_tool_specs()
            .into_iter()
            .find(|s| s.name == tool_name)
    {
        return Some(spec.input_schema);
    }
    if tool_name.starts_with("board__")
        && let Some(spec) = builtin::board_tool_specs()
            .into_iter()
            .find(|s| s.name == tool_name)
    {
        return Some(spec.input_schema);
    }
    if research_tools::is_research_tool(tool_name)
        && let Some(spec) = builtin::research_tool_specs().into_iter().find(|s| {
            s.name == tool_name
                || s.name.strip_prefix("research__") == Some(tool_name)
        })
    {
        return Some(spec.input_schema);
    }
    if let Some(reg) = dynamic_reg
        && let Ok(schema) = reg.parse_input_schema(tool_name)
    {
        return Some(schema);
    }
    if let Some(schema) = schema_map.get(tool_name) {
        return Some(schema.clone());
    }
    active_tools
        .iter()
        .find(|t| t.name == tool_name)
        .map(|t| t.input_schema.clone())
}

fn best_effort_append_chat_log(storage: &Storage, entry: &NewChatLogEntry) {
    if let Err(err) = storage.append_chat_log(entry) {
        tracing::debug!(
            session_id = %entry.session_id,
            error = %err,
            "best-effort chat_logs append failed"
        );
    }
}

pub(crate) fn is_builtin_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "scratch__read_chunk"
            | "read_temp_slice"
            | "commit_execution_plan"
            | "request_user_checkpoint"
            | builtin::ASK_USER_CLARIFICATION_TOOL
            | parallel_dag::ORCHESTRATOR_SPAWN_SUBAGENTS_TOOL
    ) || tool_name.starts_with("file__")
        || tool_name.starts_with("image__")
        || tool_name.starts_with("doc__")
        || tool_name.starts_with("board__")
        || research_tools::is_research_tool(tool_name)
}

fn is_failed_tool_message(content: &str) -> bool {
    content.starts_with("ERROR:")
        || content.starts_with("MCP call failed:")
        || content.starts_with("MCP tool `")
        || content.starts_with("Preflight argument validation failed")
        || content.starts_with("Pre-MCP command guard blocked")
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

    #[tokio::test]
    async fn followup_turn_gets_fresh_max_steps_and_progress_nudge_fires_past_60_percent() {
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
        cfg.harness.max_steps = 3;

        // Turn 1 burns all 3 steps (3 > 60% won't fire on step 3 because 3 == max_steps,
        // wait: at step 2 of 3, 200 > 180 -> progress nudge fires once after step 2!).
        // Then follow-up user turn runs 2 more steps and completes cleanly even though
        // cumulative job.step_count reaches 5 (> max_steps 3).
        let llm = Arc::new(ScriptedProvider::new(vec![
            // Turn 1, step 1
            ChatResponse {
                content: "Step 1".into(),
                tool_calls: vec![ToolCall {
                    id: Some("s1".into()),
                    name: "board__create_task".into(),
                    arguments: json!({"title":"T1","assignee":"A","summary":"S1"}),
                }],
                usage: TokenUsage::default(),
            },
            // Turn 1, step 2 -> >60% (2/3) triggers progress nudge
            ChatResponse {
                content: "Step 2".into(),
                tool_calls: vec![ToolCall {
                    id: Some("s2".into()),
                    name: "board__create_task".into(),
                    arguments: json!({"title":"T2","assignee":"A","summary":"S2"}),
                }],
                usage: TokenUsage::default(),
            },
            // Turn 1, steps 3 & 4 -> step 4 hits max_steps(3)
            ChatResponse {
                content: "Step 3 and 4".into(),
                tool_calls: vec![
                    ToolCall {
                        id: Some("s3".into()),
                        name: "board__create_task".into(),
                        arguments: json!({"title":"T3","assignee":"A","summary":"S3"}),
                    },
                    ToolCall {
                        id: Some("s4".into()),
                        name: "board__create_task".into(),
                        arguments: json!({"title":"T4","assignee":"A","summary":"S4"}),
                    },
                ],
                usage: TokenUsage::default(),
            },
            // Follow-up turn (steps 4 & 5 cumulatively, steps 1 & 2 in turn 2)
            ChatResponse {
                content: "Followup step 1".into(),
                tool_calls: vec![ToolCall {
                    id: Some("f1".into()),
                    name: "board__create_task".into(),
                    arguments: json!({"title":"F1","assignee":"A","summary":"FS1"}),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Followup complete".into(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ]));

        let harness = Harness::new(storage.clone(), kb, mcp, llm, paths.clone(), &cfg);
        let mut job = harness
            .create_job(CreateJobRequest {
                title: "Per-turn max_steps".into(),
                source: "chat".into(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: vec!["board".into()],
                user_prompt: "Turn 1".into(),
            })
            .unwrap();

        let failed = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(failed.status, JobStatus::Failed);
        assert_eq!(failed.step_count, 3);
        assert!(failed.last_error.unwrap_or_default().contains("Exceeded max_steps"));

        let msgs_t1: Vec<Message> = serde_json::from_str(&failed.messages_json).unwrap();
        assert_eq!(
            msgs_t1
                .iter()
                .filter(|m| m.content.contains("[System Progress Notice:"))
                .count(),
            1,
            "expected exactly one progress nudge in turn 1"
        );

        // Simulate runtime.rs follow-up turn: append User message & re-queue without resetting job.step_count
        let mut msgs_followup = msgs_t1;
        msgs_followup.push(Message::user("continue"));
        job = storage.get_job(&job.id).unwrap();
        job.status = JobStatus::Queued;
        job.last_error = None;
        job.messages_json = serde_json::to_string(&msgs_followup).unwrap();
        storage.update_job(&job).unwrap();

        let completed = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(completed.status, JobStatus::Completed);
        assert_eq!(completed.step_count, 4);
    }

    #[test]
    fn process_tool_success_compacts_list_commands_before_offload() {
        let tmp = tempfile::TempDir::new().unwrap();
        let biz = BTreeSet::new();

        // Build ~11KB verbose JSON array like real word__list_commands output
        let entries: Vec<Value> = (0..60)
            .map(|i| {
                json!({
                    "id": format!("format.cmd{i}"),
                    "label": format!("Command {i} Label"),
                    "location": "Home › Font › Formatting Ribbon",
                    "mutates": true,
                    "params": "{\"value\"?: bool}",
                    "shortcut": format!("Mod+Shift+{i}")
                })
            })
            .collect();
        let pretty = serde_json::to_string_pretty(&entries).unwrap();
        assert!(pretty.len() > 8192);

        let res = McpCallResult {
            text: pretty,
            structured: None,
            is_error: false,
            images: Vec::new(),
        };
        let out_ctx = ToolOutputCtx {
            scratch_dir: tmp.path(),
            job_id: "j_compact",
            max_tool_result_bytes: 8192,
            business_servers: &biz,
        };
        let processed = process_tool_success(
            &out_ctx,
            "step_2",
            "word__list_commands",
            &json!({"query": "font"}),
            &res,
        )
        .unwrap();

        assert!(
            !processed.offloaded,
            "compacted list_commands should fit inline without offloading, got {} bytes",
            processed.text.len()
        );
        assert!(processed.text.len() < 2500);
        assert!(processed.text.contains("format.cmd0: {\"value\"?: bool}"));
        assert!(!processed.text.contains("Home › Font"));
    }

    #[tokio::test]
    async fn run_job_blocks_excessive_list_commands_calls_per_server_per_turn() {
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
        let cfg = AppConfig::default();

        // 4 calls to word__list_commands with different queries in one batch:
        // first 3 pass the discovery guard (and fail on missing MCP server), 4th is blocked by guard
        let llm = Arc::new(ScriptedProvider::new(vec![
            ChatResponse {
                content: "Listing commands repeatedly".into(),
                tool_calls: (0..4)
                    .map(|i| ToolCall {
                        id: Some(format!("lc_{i}")),
                        name: "word__list_commands".into(),
                        arguments: json!({"query": format!("q_{i}")}),
                    })
                    .collect(),
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Fallback ok".into(),
                tool_calls: vec![ToolCall {
                    id: Some("b_ok".into()),
                    name: "board__create_task".into(),
                    arguments: json!({"title":"Done","assignee":"A","summary":"S"}),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Finished".into(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ]));

        let harness = Harness::new(storage, kb, mcp, llm, paths.clone(), &cfg);
        let job = harness
            .create_job(CreateJobRequest {
                title: "Discovery guard".into(),
                source: "test".into(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: vec!["word".into(), "board".into()],
                user_prompt: "Run".into(),
            })
            .unwrap();

        let res = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(res.status, JobStatus::Completed);

        let msgs: Vec<Message> = serde_json::from_str(&res.messages_json).unwrap();
        assert!(msgs.iter().any(|m| {
            m.role == MessageRole::Tool
                && m.content.contains("ERROR: Discovery tool `word__list_commands` blocked")
        }));

        let trace_text =
            std::fs::read_to_string(paths.traces_dir.join(format!("{}.jsonl", job.id))).unwrap();
        assert!(trace_text.contains("\"event\":\"discovery_tool_blocked\""));
    }

    #[tokio::test]
    async fn run_job_compacts_and_guards_command_list_tools() {
        use agent_llm::{ChatResponse, ScriptedProvider, TokenUsage};

        let tmp = tempfile::TempDir::new().unwrap();
        let biz = BTreeSet::new();
        let entries: Vec<Value> = (0..60)
            .map(|i| {
                json!({
                    "id": format!("image.cmd{i}"),
                    "label": format!("Photo Command {i}"),
                    "menu": ["Image", "Adjustments"],
                    "enabled": true,
                    "params": "{\"width\":number}",
                    "shortcut": format!("Ctrl+{i}")
                })
            })
            .collect();
        let pretty = serde_json::to_string_pretty(&entries).unwrap();
        assert!(pretty.len() > 8192);

        for tool_name in ["photo__command_list", "film__command_list", "pdf__command_list"] {
            let res = McpCallResult {
                text: pretty.clone(),
                structured: None,
                is_error: false,
                images: Vec::new(),
            };
            let out_ctx = ToolOutputCtx {
                scratch_dir: tmp.path(),
                job_id: "j_cmd_list_compact",
                max_tool_result_bytes: 8192,
                business_servers: &biz,
            };
            let processed = process_tool_success(
                &out_ctx,
                "step_1",
                tool_name,
                &json!({"filter": "image"}),
                &res,
            )
            .unwrap();
            assert!(!processed.offloaded, "{tool_name} should compact inline");
            assert!(processed.text.contains("60 commands:"));
            assert!(processed.text.contains("image.cmd0: {\"width\":number}"));
            assert!(!processed.text.contains("Photo Command 0"));
        }

        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws_cmd_list");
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
                content: "Listing photo commands repeatedly".into(),
                tool_calls: (0..4)
                    .map(|i| ToolCall {
                        id: Some(format!("pcl_{i}")),
                        name: "photo__command_list".into(),
                        arguments: json!({"filter": format!("f_{i}")}),
                    })
                    .collect(),
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Done".into(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ]));

        let harness = Harness::new(storage, kb, mcp, llm, paths.clone(), &cfg);
        let job = harness
            .create_job(CreateJobRequest {
                title: "Command list guard".into(),
                source: "test".into(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: vec!["photo".into()],
                user_prompt: "Edit photo".into(),
            })
            .unwrap();

        let res = harness.run_job(&job.id, None).await.unwrap();
        // All 4 tool calls failed (3 unknown-server mcp_error + 1 discovery guard policy_denied)
        // with no output files -> fail closed while recording the discovery guard block.
        assert_eq!(res.status, JobStatus::Failed);

        let msgs: Vec<Message> = serde_json::from_str(&res.messages_json).unwrap();
        assert!(msgs.iter().any(|m| {
            m.role == MessageRole::Tool
                && m.content
                    .contains("ERROR: Discovery tool `photo__command_list` blocked")
        }));
    }

    #[test]
    fn build_turn_retrieval_context_ignores_empty_reply_retry_and_respects_active_servers() {
        let mut job = Job {
            id: "j_ret".into(),
            title: "Thiết kế poster Tết".into(),
            source: "chat".into(),
            flow_id: None,
            workspace: "D:/ws".into(),
            input_path: None,
            status: JobStatus::Executing,
            step_count: 0,
            token_in: 0,
            token_out: 0,
            cost_usd: 0.0,
            tainted: false,
            verify_attempts: 0,
            active_servers_json: "[\"photo\"]".into(),
            messages_json: "[]".into(),
            last_error: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };

        let msgs = vec![
            Message::system("sys"),
            Message::user("Làm báo cáo chúc mừng năm mới bằng ảnh"),
            Message::user("làm tiếp task dang dở"),
            Message::user(
                "Your previous response was empty (no text and no tool calls). Output your final answer or call the required tool directly now.",
            ),
        ];
        let (query, domain_hint) =
            build_turn_retrieval_context(&msgs, &job, None, &["photo".to_string()]);
        assert!(query.contains("chúc mừng năm mới"));
        assert!(!query.contains("Your previous response was empty"));
        assert_eq!(domain_hint, Some(mcp_router::AppDomain::Photo));

        // Even if user mentions "báo cáo" (Word synonym), single active server "photo" wins over inactive domains.
        job.title = "Tạo báo cáo".into();
        let msgs2 = vec![Message::system("sys"), Message::user("Làm báo cáo")];
        let (_, domain_hint2) =
            build_turn_retrieval_context(&msgs2, &job, None, &["photo".to_string()]);
        assert_eq!(domain_hint2, Some(mcp_router::AppDomain::Photo));
    }

    #[test]
    fn refresh_cached_mcp_capabilities_block_replaces_cleanly() {
        let mut sys = String::from("Base prompt");
        refresh_cached_mcp_capabilities_block(&mut sys, "### word\n- `word__save_document`");
        assert!(sys.contains("<cached_mcp_capabilities>"));
        assert!(sys.contains("word__save_document"));

        refresh_cached_mcp_capabilities_block(&mut sys, "### grid\n- `grid__save_workbook`");
        assert_eq!(sys.matches("<cached_mcp_capabilities>").count(), 1);
        assert!(!sys.contains("word__save_document"));
        assert!(sys.contains("grid__save_workbook"));

        refresh_cached_mcp_capabilities_block(&mut sys, "");
        assert!(!sys.contains("<cached_mcp_capabilities>"));
    }

    #[tokio::test]
    async fn read_only_memo_cache_hits_and_invalidates_on_mutation() {
        use agent_llm::{ChatResponse, ScriptedProvider, TokenUsage};

        let tmp = tempfile::TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("notes.txt"), "initial line\n").unwrap();

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let kb = KnowledgeStore::new(storage.clone()).unwrap();
        let mcp = Arc::new(McpSupervisor::new(
            std::collections::BTreeMap::new(),
            Duration::from_secs(5),
            40,
        ));
        let cfg = AppConfig::default();

        // Call file__inspect twice (2nd hits cache), then file__write_file (invalidates),
        // then file__inspect again (runs live and sees updated size).
        let llm = Arc::new(ScriptedProvider::new(vec![
            ChatResponse {
                content: "Inspect 1".into(),
                tool_calls: vec![ToolCall {
                    id: Some("i1".into()),
                    name: "file__inspect".into(),
                    arguments: json!({"path": "notes.txt"}),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Inspect 2 (cache hit)".into(),
                tool_calls: vec![ToolCall {
                    id: Some("i2".into()),
                    name: "file__inspect".into(),
                    arguments: json!({"path": "notes.txt"}),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Mutate file".into(),
                tool_calls: vec![ToolCall {
                    id: Some("w1".into()),
                    name: "file__write_file".into(),
                    arguments: json!({"path": "notes.txt", "content": "updated much longer line\n"}),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Inspect 3 (after mutation)".into(),
                tool_calls: vec![ToolCall {
                    id: Some("i3".into()),
                    name: "file__inspect".into(),
                    arguments: json!({"path": "notes.txt"}),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Done".into(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ]));

        let harness = Harness::new(storage, kb, mcp, llm, paths.clone(), &cfg);
        let job = harness
            .create_job(CreateJobRequest {
                title: "RO memo cache".into(),
                source: "test".into(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: vec![],
                user_prompt: "Check notes".into(),
            })
            .unwrap();

        let done = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(done.status, JobStatus::Completed);

        let msgs: Vec<Message> = serde_json::from_str(&done.messages_json).unwrap();
        let tool_msgs: Vec<&Message> = msgs.iter().filter(|m| m.role == MessageRole::Tool).collect();
        assert_eq!(tool_msgs.len(), 4);
        assert!(tool_msgs[1].content.starts_with("[Cached from step 1:"));
        assert!(!tool_msgs[3].content.starts_with("[Cached from step"));

        let trace_text =
            std::fs::read_to_string(paths.traces_dir.join(format!("{}.jsonl", job.id))).unwrap();
        assert_eq!(trace_text.matches("\"event\":\"tool_cache_hit\"").count(), 1);
    }

    #[tokio::test]
    async fn run_job_triggers_context_handoff_and_persists_checkpoint() {
        use agent_llm::{ChatResponse, ScriptedProvider, TokenUsage};

        let tmp = tempfile::TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("a.txt"), "A".repeat(400)).unwrap();

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let kb = KnowledgeStore::new(storage.clone()).unwrap();
        let mcp = Arc::new(McpSupervisor::new(
            std::collections::BTreeMap::new(),
            Duration::from_secs(5),
            40,
        ));
        let mut cfg = AppConfig::default();
        // Tight window so post-prune tokens exceed handoff threshold once >4 messages exist
        cfg.harness.context_window_tokens = 1350;
        cfg.harness.compact_trigger_ratio = 0.65;
        cfg.harness.compact_keep_recent_messages = 2;

        let llm = Arc::new(ScriptedProvider::new(vec![
            ChatResponse {
                content: "Step 1 ".repeat(60),
                tool_calls: vec![ToolCall {
                    id: Some("h1".into()),
                    name: "file__read_chunk".into(),
                    arguments: json!({"path": "a.txt", "offset": 0, "max_bytes": 400}),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Step 2 ".repeat(60),
                tool_calls: vec![ToolCall {
                    id: Some("h2".into()),
                    name: "file__write_file".into(),
                    arguments: json!({"path": "out.txt", "content": "saved poem"}),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Step 3 ".repeat(60),
                tool_calls: vec![ToolCall {
                    id: Some("h3".into()),
                    name: "file__inspect".into(),
                    arguments: json!({"path": "out.txt"}),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Completed after handoff".into(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ]));

        let harness = Harness::new(storage, kb, mcp, llm, paths.clone(), &cfg);
        let job = harness
            .create_job(CreateJobRequest {
                title: "Context handoff".into(),
                source: "test".into(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: vec![],
                user_prompt: "Read a.txt and save out.txt".into(),
            })
            .unwrap();

        let done = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(done.status, JobStatus::Completed);

        let cp_path = paths.scratch_dir.join(&job.id).join("handoff_1.json");
        assert!(cp_path.exists(), "expected handoff_1.json checkpoint");
        let cp: handoff::HandoffCheckpoint =
            serde_json::from_str(&std::fs::read_to_string(&cp_path).unwrap()).unwrap();
        assert_eq!(cp.handoff_no, 1);
        assert!(cp.artifacts_written.iter().any(|p| p.ends_with("out.txt")));

        let trace_text =
            std::fs::read_to_string(paths.traces_dir.join(format!("{}.jsonl", job.id))).unwrap();
        assert!(trace_text.contains("\"event\":\"context_handoff\""));

        let msgs: Vec<Message> = serde_json::from_str(&done.messages_json).unwrap();
        assert!(msgs.iter().any(|m| m.content.contains("<context_handoff>")));
    }

    #[tokio::test]
    async fn session3_4_dynamic_routing_cache_minification_token_offload_and_plan_checkpoint() {
        use agent_llm::{ChatRequest, ChatResponse, LlmError, TokenUsage};
        use std::collections::VecDeque;
        use std::future::Future;
        use std::pin::Pin;
        use std::sync::Mutex;

        struct CapturingProvider {
            turns: Mutex<VecDeque<ChatResponse>>,
            reqs: Mutex<Vec<ChatRequest>>,
        }

        impl LlmProvider for CapturingProvider {
            fn model_name(&self) -> &str {
                "capturing-scripted"
            }

            fn chat<'life0, 'async_trait>(
                &'life0 self,
                req: ChatRequest,
            ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move {
                    self.reqs.lock().unwrap().push(req);
                    self.turns
                        .lock()
                        .unwrap()
                        .pop_front()
                        .ok_or(LlmError::ScriptExhausted)
                })
            }
        }

        let tmp = tempfile::TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let dense_text = "Xin chào Việt Nam báo cáo kỹ thuật. ".repeat(30);
        std::fs::write(ws.join("dense.txt"), &dense_text).unwrap();

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let kb = KnowledgeStore::new(storage.clone()).unwrap();
        let mcp = Arc::new(McpSupervisor::new(
            std::collections::BTreeMap::new(),
            Duration::from_secs(5),
            40,
        ));

        let embedder = mcp_router::default_embedder();
        let mut catalog = mcp_router::build_mock_catalog();
        // Add a tool with verbose metadata so minification removes $schema / title / $comment,
        // plus file__inspect so a locally-dispatched tool in the registry succeeds and updates
        // SemanticRoutingCache with used_tools.
        catalog.push((
            "word".to_string(),
            agent_mcp::McpToolInfo {
                name: "draft_summary".to_string(),
                description: "Draft   a   summary   document   with   whitespace".to_string(),
                input_schema: json!({
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "title": "DraftSummaryArgs",
                    "$comment": "redundant comment",
                    "type": "object",
                    "properties": {
                        "text": { "type": "string", "examples": ["sample"] }
                    },
                    "required": ["text"]
                }),
                annotations: None,
            },
        ));
        catalog.push((
            "file".to_string(),
            agent_mcp::McpToolInfo {
                name: "inspect".to_string(),
                description: "Inspect a file inside workspace".to_string(),
                input_schema: json!({
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "title": "InspectArgs",
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }),
                annotations: None,
            },
        ));
        let registry = Arc::new(RwLock::new(
            mcp_router::ToolRegistry::build_from_tools(catalog, embedder.as_ref()).unwrap(),
        ));

        let mut cfg = AppConfig::default();
        cfg.harness.dynamic_routing_enabled = true;
        cfg.harness.dynamic_tool_limit = 12;
        cfg.harness.enable_schema_minification = true;
        cfg.harness.enable_semantic_routing_cache = true;
        cfg.harness.max_tool_result_bytes = 65536;
        cfg.harness.max_tool_result_tokens = 40;

        let llm = Arc::new(CapturingProvider {
            turns: Mutex::new(VecDeque::from(vec![
                ChatResponse {
                    content: "Committing execution plan".into(),
                    tool_calls: vec![ToolCall {
                        id: Some("p1".into()),
                        name: "commit_execution_plan".into(),
                        arguments: json!({
                            "task_summary": "Read dense.txt via slice and summarize",
                            "steps": ["Read dense.txt", "Slice scratch payload", "Finish"],
                            "target_domains": ["word"]
                        }),
                    }],
                    usage: TokenUsage::default(),
                },
                ChatResponse {
                    content: "Inspecting and reading dense.txt".into(),
                    tool_calls: vec![
                        ToolCall {
                            id: Some("i1".into()),
                            name: "file__inspect".into(),
                            arguments: json!({ "path": "dense.txt" }),
                        },
                        ToolCall {
                            id: Some("f1".into()),
                            name: "file__read_chunk".into(),
                            arguments: json!({ "path": "dense.txt", "offset": 0, "max_bytes": 4096 }),
                        },
                    ],
                    usage: TokenUsage::default(),
                },
                ChatResponse {
                    content: "Reading offloaded slice with read_temp_slice".into(),
                    tool_calls: vec![ToolCall {
                        id: Some("s1".into()),
                        name: "read_temp_slice".into(),
                        arguments: json!({ "path": "step_2.txt", "start": 0, "length": 64 }),
                    }],
                    usage: TokenUsage::default(),
                },
                ChatResponse {
                    content: "Done".into(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                },
            ])),
            reqs: Mutex::new(Vec::new()),
        });

        let harness = Harness::new(
            storage.clone(),
            kb,
            mcp,
            Arc::clone(&llm) as Arc<dyn LlmProvider>,
            paths.clone(),
            &cfg,
        )
        .with_tool_registry(registry)
        .with_embedder(embedder);

        let job = harness
            .create_job(CreateJobRequest {
                title: "Dense offload & plan".into(),
                source: "test".into(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: vec!["word".into()],
                user_prompt: "Analyze dense.txt and draft summary".into(),
            })
            .unwrap();

        let done = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(done.status, JobStatus::Completed);

        // Verify tool budget guard, meta-tools pinned at 0..2, minification, and read_temp_slice exposure after offload
        let reqs = llm.reqs.lock().unwrap();
        assert_eq!(reqs.len(), 4);
        for (i, req) in reqs.iter().enumerate() {
            assert!(
                req.tools.len() >= 10 && req.tools.len() <= 12,
                "turn {} tools len {} out of bounds",
                i + 1,
                req.tools.len()
            );
            assert_eq!(req.tools[0].name, "search_available_tools");
            assert_eq!(req.tools[1].name, "activate_app_domain");
            for tool in &req.tools {
                let s = serde_json::to_string(&tool.input_schema).unwrap();
                assert!(!s.contains("\"$schema\""), "unminified $schema in {}", tool.name);
                assert!(!s.contains("\"$comment\""), "unminified $comment in {}", tool.name);
            }
        }
        assert!(
            reqs[2].tools.iter().any(|t| t.name == "read_temp_slice"),
            "expected read_temp_slice in req[2] after token-limit offload"
        );

        // Verify checkpoints saved for plan, offloaded temp file, and final completion
        let cps = storage.list_task_checkpoints(&job.id).unwrap();
        assert!(cps.len() >= 3);
        let latest = storage.get_latest_task_checkpoint(&job.id).unwrap().unwrap();
        assert_eq!(latest.status, "completed");
        let plan = latest.parse_plan().unwrap().expect("expected committed plan");
        assert_eq!(plan.task_summary, "Read dense.txt via slice and summarize");
        assert_eq!(plan.steps.len(), 3);
        let temp_files = latest.parse_temp_files().unwrap();
        assert!(
            temp_files.iter().any(|p| p.ends_with("step_2.txt")),
            "expected step_2.txt in temp_files: {temp_files:?}"
        );
        assert!(
            !temp_files.iter().any(|p| p.ends_with("step_3.txt")),
            "file__read_chunk (step 3) must not be re-offloaded: {temp_files:?}"
        );

        // Verify read_temp_slice execution succeeded
        let steps = storage.list_steps(&job.id).unwrap();
        assert!(
            steps
                .iter()
                .any(|s| s.tool_name.as_deref() == Some("commit_execution_plan") && s.status == "ok")
        );
        assert!(
            steps
                .iter()
                .any(|s| s.tool_name.as_deref() == Some("read_temp_slice") && s.status == "ok")
        );

        // Verify semantic routing cache persisted on disk with recorded used tool
        let cache_path = paths.routing_cache_path();
        assert!(cache_path.exists(), "expected routing_cache.bin on disk");
        let loaded_cache = mcp_router::SemanticRoutingCache::load_bincode(&cache_path).unwrap();
        assert!(!loaded_cache.is_empty());
        assert!(
            loaded_cache
                .entries()
                .iter()
                .any(|e| e.selected_tools.first().map(String::as_str) == Some("file__inspect")),
            "expected file__inspect recorded at front of routing cache entry"
        );
    }

    #[tokio::test]
    async fn resume_from_checkpoint_restores_plan_sticky_tools_temp_files_and_handoff() {
        use agent_llm::{ChatRequest, ChatResponse, LlmError, TokenUsage};
        use agent_storage::NewTaskCheckpoint;
        use std::collections::VecDeque;
        use std::future::Future;
        use std::pin::Pin;
        use std::sync::Mutex;

        struct CapturingProvider {
            turns: Mutex<VecDeque<ChatResponse>>,
            reqs: Mutex<Vec<ChatRequest>>,
        }

        impl LlmProvider for CapturingProvider {
            fn model_name(&self) -> &str {
                "resume-scripted"
            }

            fn chat<'life0, 'async_trait>(
                &'life0 self,
                req: ChatRequest,
            ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move {
                    self.reqs.lock().unwrap().push(req);
                    self.turns
                        .lock()
                        .unwrap()
                        .pop_front()
                        .ok_or(LlmError::ScriptExhausted)
                })
            }
        }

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
        let embedder = mcp_router::default_embedder();
        let registry = Arc::new(RwLock::new(
            mcp_router::ToolRegistry::build_from_tools(
                mcp_router::build_mock_catalog(),
                embedder.as_ref(),
            )
            .unwrap(),
        ));

        let mut cfg = AppConfig::default();
        cfg.harness.dynamic_routing_enabled = true;
        cfg.harness.dynamic_tool_limit = 12;

        let llm = Arc::new(CapturingProvider {
            turns: Mutex::new(VecDeque::from(vec![ChatResponse {
                content: "Resumed and finished".into(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            }])),
            reqs: Mutex::new(Vec::new()),
        });

        let harness = Harness::new(
            storage.clone(),
            kb,
            mcp,
            Arc::clone(&llm) as Arc<dyn LlmProvider>,
            paths.clone(),
            &cfg,
        )
        .with_tool_registry(registry)
        .with_embedder(embedder);

        let mut job = harness
            .create_job(CreateJobRequest {
                title: "Resume checkpoint".into(),
                source: "test".into(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: vec!["word".into(), "cad".into()],
                user_prompt: "Write a Word report".into(),
            })
            .unwrap();

        // Simulate a job that paused/failed after saving a checkpoint with plan, sticky tool,
        // temp file, and a handoff state not yet reflected in messages_json.
        job.status = JobStatus::Failed;
        job.step_count = 3;
        job.last_error = Some("Simulated crash".into());
        storage.update_job(&job).unwrap();

        let scratch_file = paths.scratch_dir.join(&job.id).join("step_2.txt");
        std::fs::create_dir_all(scratch_file.parent().unwrap()).unwrap();
        std::fs::write(&scratch_file, "offloaded content").unwrap();

        let plan = ExecutionPlan {
            task_summary: "Complete CAD + Word workflow".into(),
            steps: vec!["Draw CAD".into(), "Save Word".into()],
            target_domains: vec!["autocad".into(), "word".into()],
        };
        let handoff_cp = handoff::HandoffCheckpoint {
            handoff_no: 1,
            turn_step_at_handoff: 3,
            original_goal: "Complete CAD + Word workflow".into(),
            completed_actions: vec!["cad__draw_polyline(WALLS)".into()],
            active_handles: vec!["doc_1".into()],
            artifacts_written: vec![],
            failed_approaches: vec![],
            remaining_guidance: "Continue from doc_1".into(),
            ..Default::default()
        };

        storage
            .save_task_checkpoint(
                &NewTaskCheckpoint::new(&job.id, 3, "failed")
                    .with_plan(&plan)
                    .unwrap()
                    .with_active_session_tools(&["cad__draw_polyline".to_string()])
                    .unwrap()
                    .with_temp_files(&[scratch_file.to_string_lossy().to_string()])
                    .unwrap()
                    .with_handoff_state(&serde_json::to_value(&handoff_cp).unwrap())
                    .unwrap(),
            )
            .unwrap();

        let resumed = harness.resume_from_checkpoint(&job.id, None).await.unwrap();
        assert_eq!(resumed.status, JobStatus::Completed);
        assert_eq!(resumed.last_error, None);

        let reqs = llm.reqs.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert!(reqs[0].tools.len() <= 16);
        assert_eq!(reqs[0].tools[0].name, "search_available_tools");
        assert_eq!(reqs[0].tools[1].name, "activate_app_domain");
        assert!(
            reqs[0].tools.iter().any(|t| t.name == "cad__draw_polyline"),
            "expected restored sticky tool cad__draw_polyline"
        );
        assert!(
            reqs[0].tools.iter().any(|t| t.name == "read_temp_slice"),
            "expected read_temp_slice exposed for restored temp_files"
        );
        assert!(
            reqs[0]
                .messages
                .iter()
                .any(|m| m.content.contains("<context_handoff>")
                    && m.content.contains("Handoff #1")
                    && m.content.contains("doc_1")),
            "expected restored <context_handoff> message injected on resume"
        );

        let final_cp = storage.get_latest_task_checkpoint(&job.id).unwrap().unwrap();
        assert_eq!(final_cp.status, "completed");
        assert_eq!(final_cp.parse_plan().unwrap(), Some(plan));
        assert!(
            final_cp
                .parse_temp_files()
                .unwrap()
                .iter()
                .any(|p| p.ends_with("step_2.txt"))
        );
        assert!(final_cp.handoff_state_json.is_some());
    }

    pub(crate) fn test_mock_craft_bin() -> PathBuf {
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
        let candidate = target_dir.join("debug").join(exe_name);
        if !candidate.exists() {
            let status = std::process::Command::new("cargo")
                .args(["build", "-p", "mock-craft-mcp"])
                .current_dir(&workspace_root)
                .status()
                .expect("build mock-craft-mcp");
            assert!(status.success(), "cargo build -p mock-craft-mcp failed");
        }
        assert!(
            candidate.exists(),
            "mock-craft-mcp binary missing at {}",
            candidate.display()
        );
        candidate
    }

    #[tokio::test]
    async fn run_job_detects_retrieval_miss_validation_retry_and_user_correction_and_persists_proposals()
    {
        use agent_llm::{ChatRequest, ChatResponse, LlmError, TokenUsage};
        use agent_storage::{FrictionSignalKind, RoutingProposalStatus};
        use std::collections::{BTreeMap, VecDeque};
        use std::future::Future;
        use std::pin::Pin;
        use std::sync::Mutex;

        struct ScriptedCapturingLlm {
            turns: Mutex<VecDeque<ChatResponse>>,
            reqs: Mutex<Vec<ChatRequest>>,
        }

        impl LlmProvider for ScriptedCapturingLlm {
            fn model_name(&self) -> &str {
                "friction-scripted"
            }

            fn chat<'life0, 'async_trait>(
                &'life0 self,
                req: ChatRequest,
            ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move {
                    self.reqs.lock().unwrap().push(req);
                    self.turns
                        .lock()
                        .unwrap()
                        .pop_front()
                        .ok_or(LlmError::ScriptExhausted)
                })
            }
        }

        let bin = test_mock_craft_bin();
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let kb = KnowledgeStore::new(storage.clone()).unwrap();
        let mut servers_map = BTreeMap::new();
        for app in ["word", "grid"] {
            servers_map.insert(
                app.to_string(),
                agent_types::McpServerConfig::stdio(
                    bin.to_string_lossy().to_string(),
                    vec!["--app".to_string(), app.to_string()],
                ),
            );
        }
        let mcp = Arc::new(McpSupervisor::new(servers_map, Duration::from_secs(10), 40));
        let embedder = mcp_router::default_embedder();
        let catalog = mcp_router::build_mock_catalog();
        let registry = Arc::new(RwLock::new(
            mcp_router::ToolRegistry::build_from_tools(catalog, embedder.as_ref()).unwrap(),
        ));

        let mut cfg = AppConfig::default();
        cfg.harness.dynamic_routing_enabled = true;
        cfg.harness.dynamic_tool_limit = 10;
        cfg.harness.enable_preflight_validation = true;

        // Scenario 1: RetrievalMiss + ValidationRetry in a single job
        let llm1 = Arc::new(ScriptedCapturingLlm {
            turns: Mutex::new(VecDeque::from(vec![
                // Turn 1: initial Top-K scoped to word misses grid__write_range; discover via meta-tool
                ChatResponse {
                    content: "Searching for grid tools".into(),
                    tool_calls: vec![ToolCall {
                        id: Some("d1".into()),
                        name: "search_available_tools".into(),
                        arguments: json!({ "query": "write range values spreadsheet", "domain": "excel" }),
                    }],
                    usage: TokenUsage::default(),
                },
                // Turn 2: call grid__write_range with missing required args -> preflight invalid
                ChatResponse {
                    content: "Calling write_range".into(),
                    tool_calls: vec![ToolCall {
                        id: Some("v1".into()),
                        name: "grid__write_range".into(),
                        arguments: json!({}),
                    }],
                    usage: TokenUsage::default(),
                },
                // Turn 3: retry grid__write_range with valid args -> succeeds
                ChatResponse {
                    content: "Retrying write_range".into(),
                    tool_calls: vec![ToolCall {
                        id: Some("v2".into()),
                        name: "grid__write_range".into(),
                        arguments: json!({
                            "path": ws.join("out.xlsx").to_string_lossy().to_string(),
                            "range": "'Sheet1'!A1:B2",
                            "values": [["Name", "Qty"], ["Bolt", 10]]
                        }),
                    }],
                    usage: TokenUsage::default(),
                },
                ChatResponse {
                    content: "Done".into(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                },
            ])),
            reqs: Mutex::new(Vec::new()),
        });

        let harness1 = Harness::new(
            storage.clone(),
            kb,
            Arc::clone(&mcp),
            Arc::clone(&llm1) as Arc<dyn LlmProvider>,
            paths.clone(),
            &cfg,
        )
        .with_tool_registry(Arc::clone(&registry))
        .with_embedder(Arc::clone(&embedder));

        let job1 = harness1
            .create_job(CreateJobRequest {
                title: "Word report".into(),
                source: "test".into(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: vec!["word".into()],
                user_prompt: "Soạn báo cáo tổng hợp chi phí tháng 10".into(),
            })
            .unwrap();

        let done1 = harness1.run_job(&job1.id, None).await.unwrap();
        assert_eq!(done1.status, JobStatus::Completed);

        let trace1 =
            std::fs::read_to_string(paths.traces_dir.join(format!("{}.jsonl", job1.id))).unwrap();
        assert!(trace1.contains("\"event\":\"friction_detected\""));
        assert!(trace1.contains("\"retrieval_miss\""));
        assert!(trace1.contains("\"validation_retry\""));

        let props1 = storage.list_routing_proposals_for_job(&job1.id).unwrap();
        assert_eq!(
            props1.len(),
            1,
            "expected RetrievalMiss + ValidationRetry for same tool+intent to deduplicate into 1 pending proposal, got {props1:?}"
        );
        assert_eq!(props1[0].target_tool_full_name, "grid__write_range");
        assert_eq!(props1[0].status, RoutingProposalStatus::Pending);
        assert!(props1[0].confidence >= 0.88);
        assert!(
            props1[0].proposed_append_description.contains("range"),
            "expected merged proposal to retain validation parameter hint, got {:?}",
            props1[0].proposed_append_description
        );
        assert!(!friction::contains_raw_json_or_toml(&props1[0].human_readable_summary));

        // Scenario 2: UserCorrection follow-up turn
        let llm2 = Arc::new(ScriptedCapturingLlm {
            turns: Mutex::new(VecDeque::from(vec![
                ChatResponse {
                    content: "Unlocking raw grid tools".into(),
                    tool_calls: vec![ToolCall {
                        id: Some("uc0".into()),
                        name: mcp_router::META_TOOL_UNLOCK_RAW.into(),
                        arguments: json!({
                            "domain": "grid",
                            "reason": "Direct range write requested by user correction"
                        }),
                    }],
                    usage: TokenUsage::default(),
                },
                ChatResponse {
                    content: "Switching to grid__write_range".into(),
                    tool_calls: vec![ToolCall {
                        id: Some("uc1".into()),
                        name: "grid__write_range".into(),
                        arguments: json!({
                            "path": ws.join("plan.xlsx").to_string_lossy().to_string(),
                            "range": "'Sheet1'!A1:B2",
                            "values": [["Col1", "Col2"], ["A", "B"]]
                        }),
                    }],
                    usage: TokenUsage::default(),
                },
                ChatResponse {
                    content: "Updated in Excel".into(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                },
            ])),
            reqs: Mutex::new(Vec::new()),
        });
        let harness2 = Harness::new(
            storage.clone(),
            KnowledgeStore::new(storage.clone()).unwrap(),
            Arc::clone(&mcp),
            Arc::clone(&llm2) as Arc<dyn LlmProvider>,
            paths.clone(),
            &cfg,
        )
        .with_tool_registry(registry)
        .with_embedder(embedder);

        let mut job2 = harness2
            .create_job(CreateJobRequest {
                title: "Correction job".into(),
                source: "chat".into(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: vec!["word".into(), "grid".into()],
                user_prompt: "Tạo bảng kế hoạch".into(),
            })
            .unwrap();

        let mut msgs2: Vec<Message> = serde_json::from_str(&job2.messages_json).unwrap();
        msgs2.push(Message::assistant(
            "Using Word",
            vec![ToolCall {
                id: Some("prev1".into()),
                name: "word__new_document".into(),
                arguments: json!({}),
            }],
        ));
        msgs2.push(Message::tool_result(
            "word__new_document",
            Some("prev1".into()),
            "{\"ok\":true}",
        ));
        msgs2.push(Message::user(
            "Không phải Word, đổi sang bảng tính Excel giúp tôi",
        ));
        job2.messages_json = serde_json::to_string(&msgs2).unwrap();
        storage.update_job(&job2).unwrap();

        let done2 = harness2.run_job(&job2.id, None).await.unwrap();
        assert_eq!(done2.status, JobStatus::Completed);

        let trace2 =
            std::fs::read_to_string(paths.traces_dir.join(format!("{}.jsonl", job2.id))).unwrap();
        assert!(trace2.contains("\"user_correction\""));

        let props2 = storage.list_routing_proposals_for_job(&job2.id).unwrap();
        assert!(
            props2.iter().any(|p| {
                p.signal_kind == FrictionSignalKind::UserCorrection
                    && p.target_tool_full_name == "grid__write_range"
                    && p.confidence >= 0.90
                    && !friction::contains_raw_json_or_toml(&p.human_readable_summary)
            }),
            "expected persisted UserCorrection proposal, got {props2:?}"
        );

        mcp.shutdown_all().await;
    }

    #[test]
    fn chunk_reading_tools_are_never_reoffloaded_while_mcp_tools_still_offload() {
        let tmp = tempfile::TempDir::new().unwrap();
        let scratch_dir = tmp.path().join("scratch");
        std::fs::create_dir_all(&scratch_dir).unwrap();
        let payload = "X".repeat(12 * 1024);
        let ctx = ToolOutputCtx {
            scratch_dir: &scratch_dir,
            job_id: "job-no-reoffload",
            max_tool_result_bytes: 2048,
            business_servers: &std::collections::BTreeSet::new(),
        };
        let res = McpCallResult {
            text: payload.clone(),
            structured: None,
            is_error: false,
            images: Vec::new(),
        };

        for chunk_tool in ["scratch__read_chunk", "read_temp_slice", "file__read_chunk"] {
            let processed = process_tool_success_with_token_limit(
                &ctx,
                &format!("stem_{chunk_tool}"),
                chunk_tool,
                &json!({ "path": "big.txt", "offset": 0 }),
                &res,
                1000,
            )
            .unwrap();
            assert!(!processed.offloaded, "{chunk_tool} must not be re-offloaded");
            assert!(processed.offloaded_path.is_none());
            assert_eq!(processed.text.len(), payload.len());
        }

        let mcp_processed = process_tool_success_with_token_limit(
            &ctx,
            "stem_cad_find",
            "cad__find_text",
            &json!({ "pattern": "BEAM" }),
            &res,
            1000,
        )
        .unwrap();
        assert!(mcp_processed.offloaded, "normal MCP tool payload should offload");
        assert!(mcp_processed.offloaded_path.is_some());
    }

    #[tokio::test]
    async fn run_job_retries_empty_llm_response_with_nudge_and_succeeds() {
        use agent_llm::{ChatResponse, ScriptedProvider, TokenUsage};

        let tmp = tempfile::TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws_empty_retry");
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
                content: "   \n ".into(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Final recovered answer".into(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ]));

        let harness = Harness::new(storage, kb, mcp, llm.clone(), paths, &cfg);
        let job = harness
            .create_job(CreateJobRequest {
                title: "Empty reply retry".into(),
                source: "chat".into(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: Vec::new(),
                user_prompt: "Summarize".into(),
            })
            .unwrap();

        let done = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(done.status, JobStatus::Completed);
        // LLM received the ephemeral retry nudge on attempt 2, but persisted messages_json stays clean.
        let recorded = llm.recorded_requests();
        assert_eq!(recorded.len(), 2);
        assert!(
            recorded[1]
                .messages
                .iter()
                .any(|m| m.role == MessageRole::User && m.content.contains("Your previous response was empty"))
        );
        let msgs: Vec<Message> = serde_json::from_str(&done.messages_json).unwrap();
        assert!(
            !msgs
                .iter()
                .any(|m| m.role == MessageRole::User && m.content.contains("Your previous response was empty"))
        );
        assert!(
            !msgs
                .iter()
                .any(|m| m.role == MessageRole::Assistant && m.content.trim().is_empty())
        );
        assert_eq!(
            msgs.last().map(|m| m.content.as_str()),
            Some("Final recovered answer")
        );
    }

    #[test]
    fn refresh_relevant_subtools_block_replaces_and_clears_cleanly() {
        let mut sys = String::from("System prompt.\n<active_tools>\n- `photo__command_run`\n</active_tools>");
        let block1 = "<relevant_subtools>\n- [photo] filter.blur (command) -> photo__command_run\n</relevant_subtools>";
        refresh_relevant_subtools_block(&mut sys, block1);
        assert!(sys.contains(block1));

        let block2 = "<relevant_subtools>\n- [word] text.insert (command) -> word__execute\n</relevant_subtools>";
        refresh_relevant_subtools_block(&mut sys, block2);
        assert!(!sys.contains("filter.blur"));
        assert!(sys.contains(block2));

        refresh_relevant_subtools_block(&mut sys, "");
        assert_eq!(
            sys,
            "System prompt.\n<active_tools>\n- `photo__command_run`\n</active_tools>"
        );
    }

    #[tokio::test]
    async fn turn1_injects_relevant_subtools_and_search_available_tools_unlocks_parent_and_batch() {
        use agent_llm::{ChatRequest, ChatResponse, LlmError, TokenUsage};
        use std::collections::VecDeque;
        use std::future::Future;
        use std::pin::Pin;
        use std::sync::Mutex;

        struct CapturingProvider {
            turns: Mutex<VecDeque<ChatResponse>>,
            reqs: Mutex<Vec<ChatRequest>>,
        }

        impl LlmProvider for CapturingProvider {
            fn model_name(&self) -> &str {
                "subtool-scripted"
            }

            fn chat<'life0, 'async_trait>(
                &'life0 self,
                req: ChatRequest,
            ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move {
                    self.reqs.lock().unwrap().push(req);
                    self.turns
                        .lock()
                        .unwrap()
                        .pop_front()
                        .ok_or(LlmError::ScriptExhausted)
                })
            }
        }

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
        let embedder = mcp_router::default_embedder();
        let registry = Arc::new(RwLock::new(
            mcp_router::ToolRegistry::bundled_craft_registry(embedder.as_ref()).unwrap(),
        ));
        let subtools = Arc::new(RwLock::new(
            mcp_router::bundled_craft_subtools().unwrap(),
        ));

        let mut cfg = AppConfig::default();
        cfg.harness.dynamic_routing_enabled = true;
        cfg.harness.dynamic_tool_limit = 10;

        let llm = Arc::new(CapturingProvider {
            turns: Mutex::new(VecDeque::from(vec![
                ChatResponse {
                    content: "Searching for Fig node.create subtool".into(),
                    tool_calls: vec![ToolCall {
                        id: Some("meta_sub_1".into()),
                        name: "search_available_tools".into(),
                        arguments: json!({
                            "query": "node.create",
                            "domain": "fig",
                            "limit": 4
                        }),
                    }],
                    usage: TokenUsage::default(),
                },
                ChatResponse {
                    content: "Done".into(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                },
            ])),
            reqs: Mutex::new(Vec::new()),
        });

        let harness = Harness::new(
            storage.clone(),
            kb,
            mcp,
            Arc::clone(&llm) as Arc<dyn LlmProvider>,
            paths.clone(),
            &cfg,
        )
        .with_tool_registry(registry)
        .with_subtool_index(subtools)
        .with_embedder(embedder);

        let job = harness
            .create_job(CreateJobRequest {
                title: "Photo blur and fig node".into(),
                source: "test".into(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: vec!["photo".into()],
                user_prompt: "Làm mờ vùng nền ảnh chân dung".into(),
            })
            .unwrap();

        let done = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(done.status, JobStatus::Completed);

        let reqs = llm.reqs.lock().unwrap();
        assert_eq!(reqs.len(), 2);

        // Turn 1: <relevant_subtools> injected via ephemeral trailing note (keeping messages[0] immutable for KV cache)
        let sys1 = reqs[0]
            .messages
            .iter()
            .find(|m| m.role == MessageRole::System)
            .map(|m| m.content.as_str())
            .unwrap();
        let sys2 = reqs[1]
            .messages
            .iter()
            .find(|m| m.role == MessageRole::System)
            .map(|m| m.content.as_str())
            .unwrap();
        assert_eq!(sys1, sys2, "system prompt must remain immutable across turns for KV cache");
        let turn1_ctx = reqs[0]
            .messages
            .iter()
            .rev()
            .find(|m| m.content.contains("<relevant_subtools>"))
            .map(|m| m.content.as_str())
            .expect("expected <relevant_subtools> in Turn 1 ephemeral turn context");
        let start = turn1_ctx
            .find("<relevant_subtools>")
            .expect("expected <relevant_subtools> in Turn 1 context");
        let end = turn1_ctx[start..]
            .find("</relevant_subtools>")
            .map(|rel| start + rel + "</relevant_subtools>".len())
            .expect("expected closing </relevant_subtools> tag");
        let block = &turn1_ctx[start..end];
        assert!(block.chars().count() <= 1200, "block too long: {}", block.len());
        assert!(
            block.contains("[photo]") && block.contains("photo__command_run"),
            "expected photo subtools in Turn 1 block: {block}"
        );
        assert!(
            !reqs[0].tools.iter().any(|t| t.name == "fig__run_command"),
            "fig__run_command should not be in Turn 1 active tools scoped to photo"
        );

        // Turn 2: tool result includes subtool_matches and both parent_tool + batch_tool are auto-unlocked
        let tool_msg = reqs[1]
            .messages
            .iter()
            .rev()
            .find(|m| m.role == MessageRole::Tool)
            .expect("expected tool result for search_available_tools");
        let out: mcp_router::meta_tools::MetaToolOutput =
            serde_json::from_str(&tool_msg.content).expect("valid MetaToolOutput JSON");
        assert!(
            out.subtool_matches
                .iter()
                .any(|m| m.subtool_id == "node.create" && m.parent_tool == "fig__run_command"),
            "expected node.create in subtool_matches: {:?}",
            out.subtool_matches
        );
        assert!(
            out.unlocked_tools.iter().any(|t| t == "fig__run_command"),
            "expected fig__run_command unlocked: {:?}",
            out.unlocked_tools
        );
        assert!(
            out.unlocked_tools.iter().any(|t| t == "fig__batch"),
            "expected fig__batch unlocked: {:?}",
            out.unlocked_tools
        );
        assert!(
            reqs[1].tools.iter().any(|t| t.name == "fig__run_command"),
            "expected fig__run_command active in Turn 2"
        );
        assert!(
            reqs[1].tools.iter().any(|t| t.name == "fig__batch"),
            "expected fig__batch active in Turn 2"
        );

        // Trace contains turn_tools_selected with subtool_hits and subtool_latency_us
        let trace =
            std::fs::read_to_string(paths.traces_dir.join(format!("{}.jsonl", job.id))).unwrap();
        let selected_line = trace
            .lines()
            .find(|l| l.contains("\"event\":\"turn_tools_selected\""))
            .expect("expected turn_tools_selected trace event");
        let ev: Value = serde_json::from_str(selected_line).unwrap();
        let hits = ev["data"]["subtool_hits"].as_array().unwrap();
        assert!(!hits.is_empty(), "expected non-empty subtool_hits in trace");
        assert!(ev["data"]["subtool_latency_us"].as_u64().is_some());
    }

    #[tokio::test]
    async fn thinking_saturated_empty_replies_inject_nudge_and_fail_never_complete() {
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
        let cfg = AppConfig::default();

        // 3 consecutive thinking-saturated empty responses (initial + 2 retries)
        let saturated_resp = || ChatResponse {
            content: String::new(),
            tool_calls: Vec::new(),
            usage: TokenUsage {
                prompt_tokens: 1000,
                completion_tokens: 16_384,
            },
        };
        let llm = Arc::new(
            ScriptedProvider::new(vec![saturated_resp(), saturated_resp(), saturated_resp()])
                .with_max_output_tokens(Some(16_384)),
        );
        let harness = Harness::new(storage.clone(), kb, mcp, llm.clone(), paths, &cfg);
        let job = harness
            .create_job(CreateJobRequest {
                title: "Thinking saturation test".into(),
                source: "test".into(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: vec![],
                user_prompt: "Analyze something".into(),
            })
            .unwrap();

        let finished = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(finished.status, JobStatus::Failed);
        assert!(
            finished
                .last_error
                .as_deref()
                .is_some_and(|e| e.contains("exhausted") && e.contains("16384")),
            "unexpected last_error: {:?}",
            finished.last_error
        );

        let recorded = llm.recorded_requests();
        assert_eq!(recorded.len(), 3);
        assert!(
            recorded[1]
                .messages
                .last()
                .is_some_and(|m| m.content.contains("Stop reasoning")),
            "expected stop-reasoning nudge on retry"
        );
    }

    #[tokio::test]
    async fn batch_partial_failure_promotes_is_error_and_feeds_db_and_loop_detector() {
        use agent_llm::{ChatResponse, ScriptedProvider, TokenUsage};
        use agent_types::ToolCall;

        let tmp = tempfile::TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();

        let mock_bin = test_mock_craft_bin();
        let mut servers = std::collections::BTreeMap::new();
        servers.insert(
            "photo".to_string(),
            agent_types::McpServerConfig::stdio(
                mock_bin.to_string_lossy().to_string(),
                vec!["--app".into(), "photo".into()],
            ),
        );
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let kb = KnowledgeStore::new(storage.clone()).unwrap();
        let mcp = Arc::new(McpSupervisor::new(servers, Duration::from_secs(5), 40));

        let mut cfg = AppConfig::default();
        cfg.harness.loop_repeat_threshold = 2;

        // Batch call with completed: 0, failed: 3 must trigger tool_error and eventually LoopDetector
        let call_batch = || ChatResponse {
            content: String::new(),
            tool_calls: vec![ToolCall {
                id: Some("b1".into()),
                name: "photo__command_batch".into(),
                arguments: json!({"steps": [{"id": "bad.cmd", "params": {}}]}),
            }],
            usage: TokenUsage::default(),
        };
        let llm = Arc::new(ScriptedProvider::new(vec![
            call_batch(),
            call_batch(),
            call_batch(),
        ]));

        let harness = Harness::new(storage.clone(), kb, mcp, llm, paths, &cfg);
        let job = harness
            .create_job(CreateJobRequest {
                title: "Batch failure test".into(),
                source: "test".into(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: vec!["photo".into()],
                user_prompt: "Run photo batch".into(),
            })
            .unwrap();

        let res = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(res.status, JobStatus::Failed);

        let steps = storage.list_steps(&job.id).unwrap();
        assert!(
            steps
                .iter()
                .any(|s| s.tool_name.as_deref() == Some("photo__command_batch")
                    && s.status == "tool_error"),
            "expected batch failure recorded as tool_error in job_steps: {:?}",
            steps
        );
        let logs = storage.list_chat_logs(&job.id).unwrap();
        assert!(
            logs.iter()
                .any(|l| l.tool_name.as_deref() == Some("photo__command_batch") && l.is_error),
            "expected batch failure recorded with is_error=true in chat_logs"
        );
    }

    #[tokio::test]
    async fn discovery_meta_steps_do_not_exhaust_execution_budget_and_resume_resets_turn_steps() {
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
        let embedder = mcp_router::default_embedder();
        let registry = Arc::new(RwLock::new(
            mcp_router::ToolRegistry::build_from_tools(
                mcp_router::build_mock_catalog(),
                embedder.as_ref(),
            )
            .unwrap(),
        ));

        let mut cfg = AppConfig::default();
        cfg.harness.dynamic_routing_enabled = true;
        cfg.harness.max_steps = 2;
        cfg.harness.loop_repeat_threshold = 10;

        // 3 discovery meta calls + 2 real execution steps -> must hit max_steps only after the 2nd execution step
        let llm = Arc::new(ScriptedProvider::new(vec![
            ChatResponse {
                content: String::new(),
                tool_calls: vec![
                    ToolCall {
                        id: Some("d1".into()),
                        name: "search_available_tools".into(),
                        arguments: json!({"query": "board task"}),
                    },
                    ToolCall {
                        id: Some("d2".into()),
                        name: "activate_app_domain".into(),
                        arguments: json!({"domain": "word"}),
                    },
                    ToolCall {
                        id: Some("d3".into()),
                        name: "activate_app_domain".into(),
                        arguments: json!({"domain": "excel"}),
                    },
                ],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: String::new(),
                tool_calls: vec![
                    ToolCall {
                        id: Some("e1".into()),
                        name: "board__create_task".into(),
                        arguments: json!({"title": "T1", "assignee": "a", "summary": "s"}),
                    },
                    ToolCall {
                        id: Some("e2".into()),
                        name: "board__create_task".into(),
                        arguments: json!({"title": "T2", "assignee": "a", "summary": "s"}),
                    },
                    ToolCall {
                        id: Some("e3".into()),
                        name: "board__create_task".into(),
                        arguments: json!({"title": "T3", "assignee": "a", "summary": "s"}),
                    },
                ],
                usage: TokenUsage::default(),
            },
            // Used on resume_from_checkpoint after failure: must NOT fail immediately with 0 work!
            ChatResponse {
                content: "Resumed and finished".into(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ]));

        let harness = Harness::new(storage.clone(), kb, mcp, llm, paths, &cfg)
            .with_tool_registry(registry)
            .with_embedder(embedder);
        let job = harness
            .create_job(CreateJobRequest {
                title: "Discovery budget separation".into(),
                source: "test".into(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: vec!["board".into(), "word".into(), "grid".into()],
                user_prompt: "Create board tasks".into(),
            })
            .unwrap();

        let failed = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(failed.status, JobStatus::Failed);
        assert_eq!(failed.step_count, 5); // 3 discovery + 2 execution steps before hitting max_steps(2)
        let err = failed.last_error.unwrap_or_default();
        assert!(err.contains("Exceeded max_steps (2)"));
        assert!(err.contains("turn_steps: 2"));
        assert!(err.contains("job.step_count: 5"));
        assert!(err.contains("discovery_meta_steps: 3"));

        // Resuming failed job grants fresh per-turn step budget instead of failing immediately
        let resumed = harness.resume_from_checkpoint(&job.id, None).await.unwrap();
        assert_eq!(resumed.status, JobStatus::Completed);
    }

    #[tokio::test]
    async fn waiting_approval_pins_mcp_server_against_shutdown_idle() {
        use agent_llm::{ChatResponse, ScriptedProvider, TokenUsage};
        use agent_types::ToolCall;

        let tmp = tempfile::TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();

        let mock_bin = test_mock_craft_bin();
        let mut servers = std::collections::BTreeMap::new();
        servers.insert(
            "mail".to_string(),
            agent_types::McpServerConfig::stdio(
                mock_bin.to_string_lossy().to_string(),
                vec!["--app".into(), "mail".into()],
            ),
        );
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let kb = KnowledgeStore::new(storage.clone()).unwrap();
        let mcp = Arc::new(McpSupervisor::new(servers, Duration::from_secs(5), 40));
        let cfg = AppConfig::default();

        // First call: read mailbox (spawns mail server); second call: mail__send_message (Tier 3 approval)
        let llm = Arc::new(ScriptedProvider::new(vec![
            ChatResponse {
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: Some("m1".into()),
                    name: "mail__list_messages".into(),
                    arguments: json!({}),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: Some("m2".into()),
                    name: "mail__send_message".into(),
                    arguments: json!({"to": "a@example.com", "subject": "Hi", "body": "Body"}),
                }],
                usage: TokenUsage::default(),
            },
        ]));

        let harness = Harness::new(storage.clone(), kb, Arc::clone(&mcp), llm, paths, &cfg);
        let job = harness
            .create_job(CreateJobRequest {
                title: "Pin server during WaitingApproval".into(),
                source: "test".into(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: vec!["mail".into()],
                user_prompt: "List and send mail".into(),
            })
            .unwrap();

        let waiting = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(waiting.status, JobStatus::WaitingApproval);
        assert!(mcp.is_server_pinned("mail"));
        let epoch_before = mcp.server_epoch("mail");
        assert!(epoch_before >= 1);

        // Even with 0ms idle timeout, pinned server is NOT reaped
        let reaped = mcp.shutdown_idle(Duration::from_millis(0)).await;
        assert_eq!(reaped, 0);
        assert_eq!(mcp.live_server_epoch("mail").await, Some(epoch_before));

        // Rejecting approval unpins the server cleanly
        let rejected = harness.reject_job(&job.id, Some("no".into())).unwrap();
        assert_eq!(rejected.status, JobStatus::RolledBack);
        assert!(!mcp.is_server_pinned("mail"));
    }

    #[tokio::test]
    async fn multi_domain_turn1_scopes_relevant_subtools_while_keeping_all_shards_for_meta_search()
    {
        use agent_llm::{ChatRequest, ChatResponse, LlmError, TokenUsage};
        use std::collections::VecDeque;
        use std::future::Future;
        use std::pin::Pin;
        use std::sync::Mutex;

        struct CapturingProvider {
            turns: Mutex<VecDeque<ChatResponse>>,
            reqs: Mutex<Vec<ChatRequest>>,
        }

        impl LlmProvider for CapturingProvider {
            fn model_name(&self) -> &str {
                "multi-domain-scripted"
            }

            fn chat<'life0, 'async_trait>(
                &'life0 self,
                req: ChatRequest,
            ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move {
                    self.reqs.lock().unwrap().push(req);
                    self.turns
                        .lock()
                        .unwrap()
                        .pop_front()
                        .ok_or(LlmError::ScriptExhausted)
                })
            }
        }

        let tmp = tempfile::TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws_multi");
        std::fs::create_dir_all(&ws).unwrap();

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let kb = KnowledgeStore::new(storage.clone()).unwrap();
        let mcp = Arc::new(McpSupervisor::new(
            std::collections::BTreeMap::new(),
            Duration::from_secs(5),
            40,
        ));
        let embedder = mcp_router::default_embedder();
        let registry = Arc::new(RwLock::new(
            mcp_router::ToolRegistry::bundled_craft_registry(embedder.as_ref()).unwrap(),
        ));
        let subtools = Arc::new(RwLock::new(
            mcp_router::bundled_craft_subtools().unwrap(),
        ));

        let mut cfg = AppConfig::default();
        cfg.harness.dynamic_routing_enabled = true;
        cfg.harness.dynamic_tool_limit = 99; // verifies 10..=15 clamp
        assert_eq!(clamped_dynamic_tool_limit(&cfg.harness), 15);
        cfg.harness.dynamic_tool_limit = 4;
        assert_eq!(clamped_dynamic_tool_limit(&cfg.harness), 10);
        cfg.harness.dynamic_tool_limit = 12;

        let llm = Arc::new(CapturingProvider {
            turns: Mutex::new(VecDeque::from(vec![
                ChatResponse {
                    content: "Also check Fig node.create".into(),
                    tool_calls: vec![ToolCall {
                        id: Some("meta_fig".into()),
                        name: "search_available_tools".into(),
                        arguments: json!({
                            "query": "node.create",
                            "domain": "fig",
                            "limit": 4
                        }),
                    }],
                    usage: TokenUsage::default(),
                },
                ChatResponse {
                    content: "Done".into(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                },
            ])),
            reqs: Mutex::new(Vec::new()),
        });

        let harness = Harness::new(
            storage,
            kb,
            mcp,
            Arc::clone(&llm) as Arc<dyn LlmProvider>,
            paths.clone(),
            &cfg,
        )
        .with_tool_registry(registry)
        .with_subtool_index(subtools)
        .with_embedder(embedder);

        let job = harness
            .create_job(CreateJobRequest {
                title: "Photo blur and CAD drawing".into(),
                source: "test".into(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: vec!["photo".into(), "cad".into()],
                user_prompt: "Làm mờ ảnh chân dung và vẽ mặt bằng CAD layer".into(),
            })
            .unwrap();

        let done = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(done.status, JobStatus::Completed);

        let reqs = llm.reqs.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        assert!(reqs[0].tools.len() <= 16);

        let turn1_ctx = reqs[0]
            .messages
            .iter()
            .rev()
            .find(|m| m.content.contains("<relevant_subtools>"))
            .map(|m| m.content.as_str())
            .expect("expected <relevant_subtools> in Turn 1 ephemeral turn context");
        let start = turn1_ctx.find("<relevant_subtools>").unwrap();
        let end = turn1_ctx[start..]
            .find("</relevant_subtools>")
            .map(|rel| start + rel + "</relevant_subtools>".len())
            .unwrap();
        let block = &turn1_ctx[start..end];
        assert!(block.chars().count() <= 1200);
        assert!(
            block.contains("[photo]") || block.contains("[cad]"),
            "expected photo/cad subtools in Turn 1: {block}"
        );
        assert!(
            !block.contains("[word]") && !block.contains("[fig]") && !block.contains("[grid]"),
            "unexpected off-domain subtool leak in Turn 1: {block}"
        );

        // All shards remained cheaply shared so explicit cross-domain search_available_tools { domain: "fig" } succeeds
        let tool_msg = reqs[1]
            .messages
            .iter()
            .rev()
            .find(|m| m.role == MessageRole::Tool)
            .unwrap();
        let out: mcp_router::meta_tools::MetaToolOutput =
            serde_json::from_str(&tool_msg.content).unwrap();
        assert!(
            out.subtool_matches
                .iter()
                .any(|m| m.subtool_id == "node.create" && m.parent_tool == "fig__run_command")
        );
    }

    #[test]
    fn process_tool_success_scoped_bounds_discovery_inline_without_offload() {
        let tmp = tempfile::TempDir::new().unwrap();
        let biz = BTreeSet::new();
        let entries: Vec<Value> = (0..120)
            .map(|i| {
                json!({
                    "id": if i == 90 { "filter.gaussianBlur" } else { "layer.op" },
                    "category": if i == 90 { "Filter > Blur" } else { "Layer" },
                    "label": format!("Command {i}"),
                    "params": "{\"radius\": number}"
                })
            })
            .collect();
        let raw_json = serde_json::to_string_pretty(&entries).unwrap();
        assert!(raw_json.len() > 8192);

        let subtools = mcp_router::bundled_craft_subtools_for_servers(&["photo"]).unwrap();
        let res = McpCallResult {
            text: raw_json,
            structured: None,
            is_error: false,
            images: Vec::new(),
        };
        let out_ctx = ToolOutputCtx {
            scratch_dir: tmp.path(),
            job_id: "j_scoped",
            max_tool_result_bytes: 8192,
            business_servers: &biz,
        };
        let processed = process_tool_success_scoped(
            &out_ctx,
            "step_1",
            "photo__command_list",
            &json!({}),
            &res,
            1500,
            "làm mờ ảnh blur",
            Some(&subtools),
        )
        .unwrap();
        assert!(!processed.offloaded);
        assert!(processed.text.len() <= 2_400);
        assert!(processed.text.contains("filter.gaussianBlur"));
        assert!(processed.text.contains("Sub-domains:"));
    }

    #[test]
    fn actionable_error_and_provider_outage_classification() {
        let raw = "llm error: api error (503): all gateway providers failed: web/gemini-default: provider `web/gemini-default` timed out after 90s; ollama-fallback: http request error: error sending request for url (https://ollama.com/api/chat)";
        let formatted = format_actionable_error(raw);
        assert!(formatted.contains(raw), "must preserve original error verbatim");
        assert!(formatted.contains("Gợi ý khắc phục:"));
        assert!(formatted.contains("Web LLM"));
        assert!(formatted.contains("OLLAMA_API_KEY"));

        let outage_err = HarnessError::Llm(LlmError::Api {
            status: 503,
            body: "all gateway providers failed: web/gemini-default timed out after 90s".into(),
        });
        assert!(is_provider_unavailable_error(&outage_err));

        let local_err = HarnessError::Io(std::io::Error::other(
            "Worker `writer` completed without producing expected output artifact",
        ));
        assert!(!is_provider_unavailable_error(&local_err));
    }

    #[test]
    fn frozen_static_to_dynamic_prompt_layout_keeps_prefix_invariant() {
        let mut sys = "Core system prompt.\n".to_string();
        refresh_knowledge_block(&mut sys, "[Citation: kb1]\nEarly knowledge fact.");
        let dynamic_tail = extract_system_dynamic_tail(&mut sys);
        refresh_active_tools_block_compact(&mut sys, &[], &[], &[], &[], &["word".into()]);
        refresh_cached_mcp_capabilities_block(&mut sys, "### word\n- `word__save_document`");
        refresh_active_skills_block(&mut sys, &[]);
        refresh_user_rules_block(
            &mut sys,
            &[AgentRule {
                id: "r1".into(),
                name: "Grounding".into(),
                scope: "general".into(),
                content: "Always save early.".into(),
                enabled: true,
            }],
            &["word".into()],
        );
        reattach_system_dynamic_tail(&mut sys, &dynamic_tail);
        assert!(sys.contains("\n<knowledge>\n"));
        assert!(sys.contains("</knowledge>\n"));

        let idx_core = sys.find("Core system prompt.").unwrap();
        let idx_tools = sys.find("<active_tools>").unwrap();
        let idx_caps = sys.find("<cached_mcp_capabilities>").unwrap();
        let idx_rules = sys.find("<user_rules>").unwrap();
        let idx_kb = sys.find("<knowledge>").unwrap();
        assert!(idx_core < idx_tools && idx_tools < idx_caps && idx_caps < idx_rules && idx_rules < idx_kb);

        let h1 = static_prompt_prefix_hash(&sys);
        refresh_knowledge_block(&mut sys, "[Citation: kb2]\nCompletely different dynamic knowledge.");
        refresh_externalized_state_block(&mut sys, "Saved Files:\n- draft.docx (512 bytes)");
        let h2 = static_prompt_prefix_hash(&sys);
        assert_eq!(h1, h2);
        assert!(sys.contains("\n<knowledge>\n"));
        assert!(sys.contains("</knowledge>\n"));
        assert!(!sys.contains("</knowledge>\n\n"));
        assert!(!extract_static_prompt_prefix(&sys).contains("<knowledge>"));
        assert!(!extract_static_prompt_prefix(&sys).contains("<externalized_state>"));
    }

    #[test]
    fn save_early_checkpoint_triggers_on_warning_band_and_step_budget_for_office_flows() {
        let tmp = tempfile::TempDir::new().unwrap();
        let ws = tmp.path();

        // Clean / early in turn -> no trigger
        let none_dec = evaluate_save_early_checkpoint(
            ws,
            &[("word".into(), None)],
            &["report.docx".into()],
            2_000,
            10_000,
            0.72,
            2,
            20,
        );
        assert!(!none_dec.should_trigger);

        // Pre-compaction warning band (~58% of 10k) with dirty grid handle -> trigger + flush
        let warn_dec = evaluate_save_early_checkpoint(
            ws,
            &[("grid".into(), None)],
            &["model.xlsx".into()],
            5_900,
            10_000,
            0.72,
            2,
            20,
        );
        assert!(warn_dec.should_trigger);
        assert!(warn_dec.should_flush_dirty_handles);
        assert_eq!(warn_dec.reason, "pre_compaction_warning");
        assert!(warn_dec.reminder.contains("grid__save_workbook"));
        assert!(warn_dec.reminder.contains("model.xlsx"));

        // Step budget near cap (turn_steps >= max_steps/2) with 0-byte promised deck.pptx
        let deck_path = ws.join("slides.pptx");
        std::fs::write(&deck_path, b"").unwrap();
        let step_dec = evaluate_save_early_checkpoint(
            ws,
            &[],
            &["slides.pptx".into()],
            1_000,
            10_000,
            0.72,
            10,
            20,
        );
        assert!(step_dec.should_trigger);
        assert!(!step_dec.should_flush_dirty_handles);
        assert_eq!(step_dec.reason, "step_budget_warning");
        assert!(step_dec.reminder.contains("slides.pptx"));

        // Remaining steps <= 5 with dirty word handle
        let rem_dec = evaluate_save_early_checkpoint(
            ws,
            &[("word".into(), Some(ws.join("draft.docx")))],
            &[],
            1_000,
            10_000,
            0.72,
            6,
            10,
        );
        assert!(rem_dec.should_trigger);
        assert!(rem_dec.should_flush_dirty_handles);
        assert!(rem_dec.reminder.contains("word__save_document"));

        // Non-empty saved deliverable and no dirty handles -> no trigger even near cap
        std::fs::write(&deck_path, b"pptx-bytes").unwrap();
        let ok_dec = evaluate_save_early_checkpoint(
            ws,
            &[],
            &["slides.pptx".into()],
            6_000,
            10_000,
            0.72,
            19,
            20,
        );
        assert!(!ok_dec.should_trigger);
    }

    #[test]
    fn domain_aware_tool_limit_lifecycle_pins_and_80pct_nudge() {
        let mut cfg = AppConfig::default();
        cfg.harness.dynamic_tool_limit = 12;

        // Office/General stays 10..=12.
        assert_eq!(
            clamped_dynamic_tool_limit_for_servers(&cfg.harness, &["word".into(), "grid".into()]),
            12
        );
        cfg.harness.dynamic_tool_limit = 40;
        assert_eq!(
            clamped_dynamic_tool_limit_for_servers(&cfg.harness, &["word".into()]),
            12
        );

        // Single CAD / Solid / Vector expands to 14..=16 even when default config is 12.
        cfg.harness.dynamic_tool_limit = 12;
        assert_eq!(
            clamped_dynamic_tool_limit_for_servers(&cfg.harness, &["cad".into()]),
            14
        );
        assert_eq!(
            clamped_dynamic_tool_limit_for_servers(&cfg.harness, &["solid".into()]),
            14
        );
        cfg.harness.dynamic_tool_limit = 25;
        assert_eq!(
            clamped_dynamic_tool_limit_for_servers(&cfg.harness, &["cad".into()]),
            16
        );

        // Cross-domain cad + solid (or cad + 2 more servers) expands to 20..=22.
        cfg.harness.dynamic_tool_limit = 12;
        assert_eq!(
            clamped_dynamic_tool_limit_for_servers(&cfg.harness, &["cad".into(), "solid".into()]),
            20
        );
        cfg.harness.dynamic_tool_limit = 25;
        assert_eq!(
            clamped_dynamic_tool_limit_for_servers(
                &cfg.harness,
                &["cad".into(), "vector".into(), "photo".into()]
            ),
            22
        );

        // Lifecycle pins place deterministic floorplan builders FIRST ahead of secondary CAD tools.
        let cad_pins = lifecycle_pinned_tools_for_servers(&["cad".into()]);
        assert_eq!(cad_pins[0], "doc__floorplan_to_dxf");
        assert_eq!(cad_pins[1], "doc__floorplan_to_solid");
        for expected in [
            "doc__floorplan_to_dxf",
            "doc__floorplan_to_solid",
            "cad__save",
            "cad__render",
            "cad__execute",
            "cad__inspect_drawing",
            "cad__open",
            "cad__query_entities",
            "cad__find_text",
            "doc__dxf_qto",
        ] {
            assert!(cad_pins.contains(&expected.to_string()), "missing pin {expected}");
        }
        let solid_pins = lifecycle_pinned_tools_for_servers(&["solid".into()]);
        assert_eq!(solid_pins[0], "doc__floorplan_to_solid");
        for expected in [
            "doc__floorplan_to_solid",
            "solid__run_script",
            "solid__screenshot",
            "solid__call_command",
            "solid__measure",
            "solid__find_commands",
        ] {
            assert!(solid_pins.contains(&expected.to_string()), "missing pin {expected}");
        }
        assert!(lifecycle_pinned_tools_for_servers(&["word".into()]).is_empty());

        // Mandatory 80% design save/export nudge.
        assert!(!should_send_design_save_nudge_80pct(false, false, 19, 25, true));
        assert!(should_send_design_save_nudge_80pct(false, false, 20, 25, true));
        assert!(!should_send_design_save_nudge_80pct(true, false, 21, 25, true));
        assert!(!should_send_design_save_nudge_80pct(false, true, 21, 25, true));
        assert!(!should_send_design_save_nudge_80pct(false, false, 21, 25, false));
        assert!(!should_send_design_save_nudge_80pct(false, false, 25, 25, true));
    }

    #[tokio::test]
    async fn clarification_validation_delegation_cap_and_awaiting_input_pause() {
        use agent_llm::{ChatResponse, ScriptedProvider, TokenUsage};
        use agent_types::ToolCall;

        // 1. Validation rejects required question missing default when can_proceed_with_defaults=true.
        let bad_args = json!({
            "domain": "cad.draft",
            "reason": "Missing floor height",
            "can_proceed_with_defaults": true,
            "questions": [{
                "id": "floor_height",
                "prompt": "Chiều cao tầng (mm)?",
                "input_type": "number",
                "required": true
            }]
        });
        assert!(builtin::parse_ask_user_clarification(&bad_args).is_err());

        // 2. Delegation phrase detection (VI + EN).
        assert!(builtin::is_delegate_to_agent_defaults("bạn tự chọn hợp lý giúp mình"));
        assert!(builtin::is_delegate_to_agent_defaults("tùy bạn"));
        assert!(builtin::is_delegate_to_agent_defaults("use defaults"));
        assert!(!builtin::is_delegate_to_agent_defaults("cao 3.6m, mái thái"));

        // 3. Pause into AwaitingInput without rollback, resolve with defaults, and enforce round-2 cap.
        let tmp = tempfile::TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let sentinel = ws.join("keep_me.txt");
        std::fs::write(&sentinel, b"do not rollback").unwrap();

        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let kb = KnowledgeStore::new(storage.clone()).unwrap();
        let mcp = Arc::new(McpSupervisor::new(
            BTreeMap::new(),
            Duration::from_secs(5),
            10,
        ));
        let clarify_call = |id: &str, qid: &str, prompt: &str| ChatResponse {
            content: String::new(),
            tool_calls: vec![ToolCall {
                id: Some(id.to_string()),
                name: builtin::ASK_USER_CLARIFICATION_TOOL.to_string(),
                arguments: json!({
                    "domain": "cad.draft",
                    "reason": "Need clarification",
                    "can_proceed_with_defaults": true,
                    "questions": [{
                        "id": qid,
                        "prompt": prompt,
                        "input_type": "number",
                        "required": true,
                        "default": 3300
                    }]
                }),
            }],
            usage: TokenUsage::default(),
        };
        let llm = Arc::new(ScriptedProvider::new(vec![
            clarify_call("cl_1", "floor_h", "Chiều cao tầng?"),
            clarify_call("cl_2", "setback_front", "Lùi trước?"),
            clarify_call("cl_3", "roof_type", "Kiểu mái?"),
            ChatResponse {
                content: "Proceeded with stated defaults.".into(),
                tool_calls: vec![],
                usage: TokenUsage::default(),
            },
        ]));
        let cfg = AppConfig::default();
        let harness = Harness::new(storage.clone(), kb, mcp, llm, paths, &cfg);
        let job = harness
            .create_job(CreateJobRequest {
                title: "Clarify test".into(),
                source: "test".into(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: vec![],
                user_prompt: "Vẽ nhà giúp tôi".into(),
            })
            .unwrap();

        let paused = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(paused.status, JobStatus::AwaitingInput);
        assert!(sentinel.is_file(), "AwaitingInput must NOT roll back workspace files");
        assert!(storage.get_pending_clarification(&job.id).unwrap().is_some());

        // Resolve round 1 via free-text delegation phrase -> resumes into round 2
        let paused2 = harness
            .submit_clarification(&job.id, None, false, Some("bạn tự chọn hợp lý"), None)
            .await
            .unwrap();
        assert_eq!(paused2.status, JobStatus::AwaitingInput);
        assert_eq!(storage.count_clarification_rounds(&job.id).unwrap(), 2);

        // Resolve round 2 -> round 3 hits anti-nag cap (`cap_reached`) and finishes cleanly!
        let done = harness
            .submit_clarification(&job.id, None, true, None, None)
            .await
            .unwrap();
        assert_eq!(done.status, JobStatus::Completed);
        assert_eq!(storage.count_clarification_rounds(&job.id).unwrap(), 2);
        let msgs: Vec<Message> = serde_json::from_str(&done.messages_json).unwrap();
        assert!(
            msgs.iter()
                .any(|m| m.role == MessageRole::Tool && m.content.contains("cap_reached")),
            "expected cap_reached tool result on round 3"
        );
    }

    #[test]
    fn pillar2_qto_prioritizes_dxf_qto_and_skips_pdf_extract_in_cad_cap14() {
        let qto_prompt = "đọc bản vẽ này, đếm số lượng cửa đi và cửa sổ, tính diện tích bề mặt tường trừ lỗ mở (cao 3.3m) và diện tích trần từng phòng theo tầng 1 và tầng 2";
        assert!(is_cad_qto_task(qto_prompt, Some("house.dxf")));
        assert!(is_cad_qto_task("analyze this", Some("plan.dwg")));
        assert!(!is_cad_qto_task("vẽ 1 ngôi nhà 2 tầng 8x24m", None));

        // Simulate Turn 1 of Pillar #2 with `servers=["cad"]`, `cap=14` and 10 preloaded MCP+meta tools.
        let mut selected: Vec<ToolSpec> = vec![
            ToolSpec { name: "search_available_tools".into(), description: "".into(), input_schema: json!({}) },
            ToolSpec { name: "activate_app_domain".into(), description: "".into(), input_schema: json!({}) },
            ToolSpec { name: "list_active_tools".into(), description: "".into(), input_schema: json!({}) },
        ];
        for cad_t in [
            "cad__execute",
            "cad__save",
            "cad__render",
            "cad__inspect_drawing",
            "cad__open",
            "cad__query_entities",
            "cad__find_text",
        ] {
            selected.push(ToolSpec {
                name: cad_t.into(),
                description: "".into(),
                input_schema: json!({}),
            });
        }
        let job = Job {
            id: "j-qto".into(),
            title: "QTO".into(),
            source: "test".into(),
            flow_id: None,
            workspace: ".".into(),
            input_path: Some("house.dxf".into()),
            tainted: false,
            status: JobStatus::Executing,
            messages_json: "[]".into(),
            step_count: 0,
            verify_attempts: 0,
            token_in: 0,
            token_out: 0,
            cost_usd: 0.0,
            active_servers_json: "[]".into(),
            last_error: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let policy = PolicyEngine::new(BTreeMap::new(), BTreeMap::new());
        let servers = vec!["cad".to_string()];
        inject_dynamic_builtins(
            &mut selected,
            &policy,
            &servers,
            &servers,
            &BTreeSet::new(),
            false,
            false,
            false,
            qto_prompt,
            &job,
            &CheckpointState::default(),
            16_384,
            14,
            10,
            3,
        );
        let names: Vec<&str> = selected.iter().map(|t| t.name.as_str()).collect();
        assert!(
            names.contains(&"doc__dxf_qto"),
            "doc__dxf_qto must be guaranteed inside cap=14: {names:?}"
        );
        assert!(
            !names.contains(&"doc__pdf_extract"),
            "doc__pdf_extract must not consume a CAD QTO slot: {names:?}"
        );
        assert!(names.len() <= 14, "must respect cap=14: {}", names.len());
    }

    #[test]
    fn discipline_intent_helpers_and_dynamic_builtin_routing() {
        // P&ID detection (Vietnamese + English + standalone + contextual with drawing word)
        assert!(is_pid_task("Vẽ P&ID cụm bơm nước cấp"));
        assert!(is_pid_task("Lập lưu đồ công nghệ đường ống tuần hoàn"));
        assert!(is_pid_task("Sơ đồ công nghệ trạm xử lý nước"));
        assert!(is_pid_task("Draw piping diagram with heat exchanger"));
        assert!(is_pid_task("Vẽ sơ đồ bơm van có FCV và PSV"));
        assert!(!is_pid_task("Rapid prototype floorplan 2 phòng ngủ"));
        assert!(!is_pid_task("Tính công suất trao đổi nhiệt"));

        // Electrical detection
        assert!(is_electrical_task("Vẽ sơ đồ điện đơn tuyến tủ phân phối MSB"));
        assert!(is_electrical_task("Single line diagram MDB with MCCB and SPD"));
        assert!(is_electrical_task("Mạch điều khiển khởi động từ bơm 3 pha"));
        assert!(is_electrical_task("Thiết kế mạch động lực có MCB và RCBO"));
        assert!(is_electrical_task("Draw electrical schematic per IEC 60617"));
        assert!(!is_electrical_task("Tra cứu từ điển kỹ thuật CAD"));
        assert!(!is_electrical_task("Vẽ mặt bằng nhà phố 5x20m"));

        // Mechanical detection + 3D detection (no false positive on "stepped shaft" for "step")
        assert!(is_mechanical_task("Vẽ bản vẽ cơ khí mặt bích DN100 SUS304"));
        assert!(is_mechanical_task("Chi tiết máy trục bậc S45C có mặt cắt A-A"));
        assert!(is_mechanical_task("Create flange drawing with PCD 180"));
        assert!(is_mechanical_task("Draw stepped shaft per ISO 128"));
        assert!(is_mechanical_task("Thiết kế giá đỡ và bánh răng spur gear"));
        assert!(!is_mechanical_task("Vẽ mặt bằng căn hộ 70m2"));
        assert!(!is_mechanical_3d_requested("Draw stepped shaft 2D DXF"));
        assert!(is_mechanical_3d_requested("Xuất STEP và mô hình 3D mặt bích"));

        // QTO vs creation-output `.dxf`/`.dwg` disambiguation
        assert!(!is_cad_qto_task(
            "vẽ sơ đồ P&ID ... xuất file .dxf và ảnh .png",
            None
        ));
        assert!(!is_cad_qto_task(
            "vẽ sơ đồ điện đơn tuyến MSB ... xuất file .dxf và ảnh .png",
            None
        ));
        assert!(!is_cad_qto_task(
            "vẽ bản vẽ cơ khí 2D ... mặt bích ... xuất .dxf, .png, .sc",
            None
        ));
        assert!(is_cad_qto_task(
            "bóc tách khối lượng kiến trúc file D:\\EAA\\house.dxf",
            None
        ));
        assert!(is_cad_qto_task("analyze house.dxf", None));
        assert!(is_cad_qto_task("analyze this", Some("plan.dwg")));
        assert!(!is_cad_qto_task(
            "vẽ mặt bằng nhà phố 5x20m xuất file .dxf",
            None
        ));
        assert!(is_cad_qto_task(
            "inspect house.dxf and export summary",
            None
        ));

        let make_job = |id: &str| Job {
            id: id.into(),
            title: "CAD".into(),
            source: "test".into(),
            flow_id: None,
            workspace: ".".into(),
            input_path: None,
            tainted: false,
            status: JobStatus::Executing,
            messages_json: "[]".into(),
            step_count: 0,
            verify_attempts: 0,
            token_in: 0,
            token_out: 0,
            cost_usd: 0.0,
            active_servers_json: "[]".into(),
            last_error: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let make_cad_tools = || -> Vec<ToolSpec> {
            [
                "mcp__list_servers",
                "mcp__search_tools",
                "mcp__activate_server",
                "cad__new_drawing",
                "cad__execute",
                "cad__save",
                "cad__render",
                "cad__inspect_drawing",
                "cad__open",
                "cad__query_entities",
                "cad__find_text",
            ]
            .into_iter()
            .map(|n| ToolSpec {
                name: n.into(),
                description: String::new(),
                input_schema: json!({}),
            })
            .collect()
        };
        let policy = PolicyEngine::new(BTreeMap::new(), BTreeMap::new());
        let cad_servers = vec!["cad".to_string()];

        // 1. P&ID task injects doc__pid_to_dxf instead of doc__floorplan_to_dxf
        let mut pid_tools = make_cad_tools();
        inject_dynamic_builtins(
            &mut pid_tools,
            &policy,
            &cad_servers,
            &cad_servers,
            &BTreeSet::new(),
            false,
            false,
            false,
            "Vẽ lưu đồ công nghệ P&ID cụm bơm và van FCV",
            &make_job("j-pid"),
            &CheckpointState::default(),
            16_384,
            14,
            10,
            3,
        );
        let pid_names: Vec<&str> = pid_tools.iter().map(|t| t.name.as_str()).collect();
        assert!(pid_names.contains(&"doc__pid_to_dxf"), "missing doc__pid_to_dxf: {pid_names:?}");
        assert!(!pid_names.contains(&"doc__floorplan_to_dxf"), "should not crowd with floorplan: {pid_names:?}");
        assert!(pid_names.len() <= 14);

        // 2. Electrical task injects doc__electrical_to_dxf
        let mut elec_tools = make_cad_tools();
        inject_dynamic_builtins(
            &mut elec_tools,
            &policy,
            &cad_servers,
            &cad_servers,
            &BTreeSet::new(),
            false,
            false,
            false,
            "Vẽ sơ đồ đơn tuyến tủ điện MSB 3 pha",
            &make_job("j-elec"),
            &CheckpointState::default(),
            16_384,
            14,
            10,
            3,
        );
        let elec_names: Vec<&str> = elec_tools.iter().map(|t| t.name.as_str()).collect();
        assert!(elec_names.contains(&"doc__electrical_to_dxf"), "missing doc__electrical_to_dxf: {elec_names:?}");
        assert!(!elec_names.contains(&"doc__floorplan_to_dxf"), "should not crowd with floorplan: {elec_names:?}");
        assert!(elec_names.len() <= 14);

        // 3. Mechanical 2D-only task injects doc__mechanical_to_dxf (not solid)
        let mut mech_2d_tools = make_cad_tools();
        inject_dynamic_builtins(
            &mut mech_2d_tools,
            &policy,
            &cad_servers,
            &cad_servers,
            &BTreeSet::new(),
            false,
            false,
            false,
            "Vẽ bản vẽ cơ khí mặt bích DN100 SUS304",
            &make_job("j-mech2d"),
            &CheckpointState::default(),
            16_384,
            14,
            10,
            3,
        );
        let mech_2d_names: Vec<&str> = mech_2d_tools.iter().map(|t| t.name.as_str()).collect();
        assert!(mech_2d_names.contains(&"doc__mechanical_to_dxf"), "missing doc__mechanical_to_dxf: {mech_2d_names:?}");
        assert!(!mech_2d_names.contains(&"doc__mechanical_to_solid"), "unexpected solid tool on 2D-only prompt: {mech_2d_names:?}");
        assert!(!mech_2d_names.contains(&"doc__floorplan_to_dxf"));
        assert!(mech_2d_names.len() <= 14);

        // 4. Mechanical 3D task injects both doc__mechanical_to_dxf and doc__mechanical_to_solid
        let mut mech_3d_tools = make_cad_tools();
        let cad_solid_servers = vec!["cad".to_string(), "solid".to_string()];
        inject_dynamic_builtins(
            &mut mech_3d_tools,
            &policy,
            &cad_solid_servers,
            &cad_solid_servers,
            &BTreeSet::new(),
            false,
            false,
            false,
            "Thiết kế trục bậc S45C 2D DXF và mô hình 3D STEP",
            &make_job("j-mech3d"),
            &CheckpointState::default(),
            16_384,
            20,
            10,
            3,
        );
        let mech_3d_names: Vec<&str> = mech_3d_tools.iter().map(|t| t.name.as_str()).collect();
        assert!(mech_3d_names.contains(&"doc__mechanical_to_dxf"), "missing doc__mechanical_to_dxf: {mech_3d_names:?}");
        assert!(mech_3d_names.contains(&"doc__mechanical_to_solid"), "missing doc__mechanical_to_solid: {mech_3d_names:?}");
        assert!(!mech_3d_names.contains(&"doc__floorplan_to_dxf"));
        assert!(!mech_3d_names.contains(&"doc__floorplan_to_solid"));
        assert!(mech_3d_names.len() <= 20);

        // 5. Generic architectural floorplan task keeps existing doc__floorplan_to_dxf injection
        let mut fp_tools = make_cad_tools();
        inject_dynamic_builtins(
            &mut fp_tools,
            &policy,
            &cad_servers,
            &cad_servers,
            &BTreeSet::new(),
            false,
            false,
            false,
            "Vẽ mặt bằng căn hộ 2 phòng ngủ 65m2",
            &make_job("j-fp"),
            &CheckpointState::default(),
            16_384,
            14,
            10,
            3,
        );
        let fp_names: Vec<&str> = fp_tools.iter().map(|t| t.name.as_str()).collect();
        assert!(fp_names.contains(&"doc__floorplan_to_dxf"), "missing doc__floorplan_to_dxf: {fp_names:?}");
        assert!(fp_names.len() <= 14);
    }

    #[tokio::test]
    async fn single_agent_persists_session_handoff_packet_on_completion_and_preserves_handoff_cp_restore() {
        use agent_llm::{ChatResponse, ScriptedProvider, TokenUsage};
        let tmp = tempfile::TempDir::new().unwrap();
        let ws = tmp.path().join("ws_sa_handoff");
        fs::create_dir_all(&ws).unwrap();
        let report_path = ws.join("summary.md");
        fs::write(&report_path, "# Summary\n\nVerified single-agent artifact.\n").unwrap();

        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
        let mcp = Arc::new(McpSupervisor::new(BTreeMap::new(), Duration::from_secs(5), 10));
        let llm = Arc::new(ScriptedProvider::new(vec![ChatResponse {
            content: "Đã hoàn tất tóm tắt summary.md.".to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage {
                prompt_tokens: 40,
                completion_tokens: 20,
            },
        }]));
        let cfg = AppConfig::default();
        let harness = Harness::new(
            storage.clone(),
            knowledge,
            mcp,
            llm,
            paths.clone(),
            &cfg,
        );
        let mut job = harness
            .create_job(CreateJobRequest {
                title: "SA handoff completion".to_string(),
                source: "chat".to_string(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: Vec::new(),
                user_prompt: "Tóm tắt nội dung tệp summary.md".to_string(),
            })
            .unwrap();
        job.step_count = 1;
        storage.update_job(&job).unwrap();

        // Seed an earlier HandoffCheckpoint to ensure coexistence with SessionHandoffPacket.
        let h_cp = handoff::HandoffCheckpoint {
            handoff_no: 1,
            turn_step_at_handoff: 1,
            original_goal: "Seed goal".to_string(),
            completed_actions: vec!["file__write_text".to_string()],
            active_handles: vec![],
            artifacts_written: vec![report_path.to_string_lossy().to_string()],
            failed_approaches: vec![],
            remaining_guidance: "Finish summary".to_string(),
            ..Default::default()
        };
        storage
            .save_task_checkpoint(
                &NewTaskCheckpoint::new(&job.id, 1, "executing")
                    .with_handoff_state(&serde_json::to_value(&h_cp).unwrap())
                    .unwrap(),
            )
            .unwrap();

        let completed = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(completed.status, JobStatus::Completed);

        let latest_cp = storage.get_latest_task_checkpoint(&job.id).unwrap().unwrap();
        assert_eq!(latest_cp.status, "completed");
        let pkt_val = latest_cp.parse_handoff_state().unwrap().unwrap();
        let pkt: agent_types::SessionHandoffPacket = serde_json::from_value(pkt_val).unwrap();
        assert_eq!(pkt.job_id, job.id);
        assert_eq!(pkt.session_turn, 1);
        assert!(
            pkt.verified_artifacts
                .iter()
                .any(|p| p.ends_with("summary.md")),
            "expected summary.md in verified_artifacts: {:?}",
            pkt.verified_artifacts
        );
        assert!(
            pkt.pending_subtasks
                .iter()
                .any(|s| s.contains("ready_for_followup")),
            "expected ready_for_followup next action in pending_subtasks: {:?}",
            pkt.pending_subtasks
        );
        assert!(pkt.summary.contains("next_action=ready_for_followup"));
        let formatted = handoff::format_session_handoff_prompt(&pkt, 2_400);
        assert!(formatted.contains("<session_handoff>"));
        assert!(formatted.chars().count() <= 2_400);

        // Verify earlier HandoffCheckpoint is still preserved in history.
        let all_cps = storage.list_task_checkpoints(&job.id).unwrap();
        assert!(
            all_cps.iter().any(|c| {
                c.handoff_state_json
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<handoff::HandoffCheckpoint>(s).ok())
                    .is_some()
            }),
            "expected prior HandoffCheckpoint to remain in task_checkpoints history"
        );
    }

    #[tokio::test]
    async fn single_agent_persists_session_handoff_packet_on_compaction() {
        use agent_llm::{ChatResponse, ScriptedProvider, TokenUsage};
        let tmp = tempfile::TempDir::new().unwrap();
        let ws = tmp.path().join("ws_sa_compact");
        fs::create_dir_all(&ws).unwrap();
        let note_path = ws.join("notes.md");
        fs::write(&note_path, "# Notes\n\nLong working note.\n").unwrap();

        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
        let mcp = Arc::new(McpSupervisor::new(BTreeMap::new(), Duration::from_secs(5), 10));
        let mut cfg = AppConfig::default();
        cfg.harness.context_window_tokens = 1_200;
        cfg.harness.compact_trigger_ratio = 0.55;
        cfg.harness.compact_keep_recent_messages = 2;

        let llm = Arc::new(ScriptedProvider::new(vec![ChatResponse {
            content: "Hoàn tất sau khi nén ngữ cảnh.".to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage {
                prompt_tokens: 40,
                completion_tokens: 15,
            },
        }]));
        let harness = Harness::new(
            storage.clone(),
            knowledge,
            mcp,
            llm,
            paths.clone(),
            &cfg,
        );
        let mut job = harness
            .create_job(CreateJobRequest {
                title: "SA handoff compaction".to_string(),
                source: "chat".to_string(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: Vec::new(),
                user_prompt: "Tổng hợp tài liệu notes.md".to_string(),
            })
            .unwrap();
        // Pre-seed bulky earlier turn messages so compaction triggers immediately.
        let mut msgs: Vec<Message> = serde_json::from_str(&job.messages_json).unwrap();
        let big_payload = "alpha beta gamma delta epsilon zeta ".repeat(140);
        msgs.insert(
            1,
            Message::assistant("Phân tích sơ bộ.", vec![ToolCall {
                id: Some("t1".into()),
                name: "file__read_text".into(),
                arguments: json!({"path": note_path.to_string_lossy()}),
            }]),
        );
        msgs.insert(2, Message::tool_result("file__read_text", Some("t1".into()), big_payload));
        job.messages_json = serde_json::to_string(&msgs).unwrap();
        storage.update_job(&job).unwrap();

        let completed = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(completed.status, JobStatus::Completed);

        let all_cps = storage.list_task_checkpoints(&job.id).unwrap();
        let pkts: Vec<agent_types::SessionHandoffPacket> = all_cps
            .iter()
            .filter_map(|c| {
                c.handoff_state_json
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<agent_types::SessionHandoffPacket>(s).ok())
            })
            .collect();
        assert!(
            pkts.iter()
                .any(|p| p.summary.contains("continue_after_compaction")
                    || p.summary.contains("continue_after_handoff")),
            "expected compaction/handoff SessionHandoffPacket, got {:?}",
            pkts
        );
        assert!(
            pkts.iter().any(|p| p.summary.contains("ready_for_followup")),
            "expected final completion SessionHandoffPacket, got {:?}",
            pkts
        );
    }
}
