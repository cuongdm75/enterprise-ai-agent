use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use agent_knowledge::{
    EPHEMERAL_RESEARCH_WORKSPACE_ID, HybridSearchEngine, HybridSearchOptions, KnowledgeStore,
};
use agent_llm::{ChatRequest, ChatResponse, LlmProvider};
use agent_mcp::McpSupervisor;
use agent_storage::{NewChatLogEntry, Storage, normalize_absolute_path};
use agent_types::{
    AgentRule, AppConfig, DataPaths, HarnessConfig, Job, JobStatus, Message, MessageRole,
    PermissionTier, SessionHandoffPacket, SkillDocument, SkillFrontmatter,
    SkillImprovementProposal, SwarmAgentNode, SwarmAgentRole, SwarmAgentStatus, SwarmBoardLayer,
    SwarmBoardMeta, SwarmDetailDto, SwarmMessageKind, SwarmPlan, SwarmPlanTask, SwarmRun,
    SwarmStatus, ToolSpec,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::task::JoinSet;
use uuid::Uuid;

use tracing::warn;

use crate::context::{self, ContextManager};
use crate::evaluator;
use crate::handoff;
pub use crate::evaluator::{
    EvaluationOutcome, EvaluationStatus, RequirementCheck, ReworkDirective, ScoreBand,
};
use crate::loop_detector::{LoopAction, LoopDetector};
use crate::policy::{PolicyDecision, PolicyEngine};
use crate::skills::{
    SkillProposalGuard, SkillProposalValidationContext, SkillStore, fold_vietnamese_ascii,
    format_active_skills_prompt, format_skills_catalog, match_skills_for_prompt,
    match_skills_for_step, parse_skill_markdown, render_skill_markdown,
};
use crate::trace::append_trace;
use crate::verifier::verify_files;
use crate::{
    HarnessError, ModelPool, Result, ToolOutputCtx, app_guides, builtin, dispatch_tool_call,
    process_tool_success_scoped, toolset,
};

pub trait SwarmEventSink: Send + Sync {
    fn on_update(&self, swarm_id: &str, job_id: &str, status: &str);
}

pub struct NoopEventSink;

impl SwarmEventSink for NoopEventSink {
    fn on_update(&self, _swarm_id: &str, _job_id: &str, _status: &str) {}
}

pub const DEFAULT_MAX_REWORK_ROUNDS: u32 = 10;
pub const MAX_ALLOWED_REWORK_ROUNDS: u32 = 10;
const MAX_JOB_MESSAGES_WINDOW: usize = 20;

fn cap_job_messages_window(messages: &mut Vec<Message>, max_len: usize) {
    if messages.len() <= max_len {
        return;
    }
    let has_sys = messages
        .first()
        .is_some_and(|m| m.role == MessageRole::System);
    let sys_keep = usize::from(has_sys);
    let tail_keep = max_len.saturating_sub(sys_keep);
    let drop_end = messages.len().saturating_sub(tail_keep);
    if drop_end > sys_keep {
        messages.drain(sys_keep..drop_end);
    }
}

#[derive(Debug, Clone)]
pub struct CreateSwarmRequest {
    pub prompt: String,
    pub input_path: Option<String>,
    pub workspace: String,
    pub max_rework_rounds: u32,
    pub skill_hints: Vec<String>,
    pub auto_apply_skill_improvements: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LlmSkillProposalPayload {
    pub skill_name: String,
    #[serde(default)]
    pub is_new_skill: bool,
    pub title: String,
    pub rationale: String,
    pub diff_summary: String,
    pub proposed_content: String,
}

#[derive(Clone)]
struct WorkerExecContext {
    storage: Storage,
    mcp: Arc<McpSupervisor>,
    llm: Arc<dyn LlmProvider>,
    vision_llm: Option<Arc<dyn LlmProvider>>,
    model_pool: Option<Arc<ModelPool>>,
    paths: DataPaths,
    app_config: AppConfig,
    user_rules: Vec<AgentRule>,
    event_sink: Arc<dyn SwarmEventSink>,
    swarm_id: String,
    job_id: String,
    workspace: String,
    input_path: Option<String>,
    user_prompt: String,
    kb_block: String,
    all_skills: Vec<SkillDocument>,
    expected_outputs_by_key: HashMap<String, Vec<String>>,
    session_turn: i64,
    round: i64,
    wave_index_by_key: HashMap<String, usize>,
    server_locks: Arc<tokio::sync::Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    tool_registry: Option<Arc<RwLock<mcp_router::ToolRegistry>>>,
    subtool_index: Option<Arc<RwLock<mcp_router::SubtoolIndex>>>,
    tool_registry_arc: Option<Arc<RwLock<Arc<mcp_router::ToolRegistry>>>>,
    subtool_index_arc: Option<Arc<RwLock<Arc<mcp_router::SubtoolIndex>>>>,
    cached_retriever: Option<Arc<RwLock<Option<Arc<mcp_router::HybridRetriever>>>>>,
    embedder: Option<Arc<dyn mcp_router::Embedder>>,
    research_executor: Option<Arc<dyn crate::research_tools::ResearchToolExecutor>>,
    hybrid_executor: Arc<crate::hybrid_dispatch::HybridExecutor>,
}

impl WorkerExecContext {
    fn with_model_pool(mut self, pool: Arc<ModelPool>) -> Self {
        self.model_pool = Some(pool);
        self
    }
}

pub struct SwarmOrchestrator {
    storage: Storage,
    hybrid_search: Arc<HybridSearchEngine>,
    mcp: Arc<McpSupervisor>,
    llm: Arc<dyn LlmProvider>,
    vision_llm: Option<Arc<dyn LlmProvider>>,
    model_pool: Option<Arc<ModelPool>>,
    paths: DataPaths,
    app_config: AppConfig,
    user_rules: Vec<AgentRule>,
    event_sink: Arc<dyn SwarmEventSink>,
    tool_registry: Option<Arc<RwLock<mcp_router::ToolRegistry>>>,
    subtool_index: Option<Arc<RwLock<mcp_router::SubtoolIndex>>>,
    tool_registry_arc: Option<Arc<RwLock<Arc<mcp_router::ToolRegistry>>>>,
    subtool_index_arc: Option<Arc<RwLock<Arc<mcp_router::SubtoolIndex>>>>,
    cached_retriever: Option<Arc<RwLock<Option<Arc<mcp_router::HybridRetriever>>>>>,
    embedder: Option<Arc<dyn mcp_router::Embedder>>,
    research_executor: Option<Arc<dyn crate::research_tools::ResearchToolExecutor>>,
    hybrid_executor: Arc<crate::hybrid_dispatch::HybridExecutor>,
}

impl SwarmOrchestrator {
    pub fn new(
        storage: Storage,
        knowledge: KnowledgeStore,
        mcp: Arc<McpSupervisor>,
        llm: Arc<dyn LlmProvider>,
        paths: DataPaths,
        app_config: &AppConfig,
    ) -> Self {
        let hybrid_search = Arc::new(knowledge.hybrid_search_engine());
        Self {
            storage,
            hybrid_search,
            mcp,
            llm,
            vision_llm: None,
            model_pool: None,
            paths,
            app_config: app_config.clone(),
            user_rules: Vec::new(),
            event_sink: Arc::new(NoopEventSink),
            tool_registry: None,
            subtool_index: None,
            tool_registry_arc: None,
            subtool_index_arc: None,
            cached_retriever: None,
            embedder: None,
            research_executor: None,
            hybrid_executor: Arc::new(crate::hybrid_dispatch::HybridExecutor::default()),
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

    fn default_llm(&self) -> Arc<dyn LlmProvider> {
        self.model_pool
            .as_ref()
            .map(|p| p.default_provider())
            .unwrap_or_else(|| Arc::clone(&self.llm))
    }

    pub fn with_user_rules(mut self, rules: Vec<AgentRule>) -> Self {
        self.user_rules = rules;
        self
    }

    pub fn with_event_sink(mut self, sink: Arc<dyn SwarmEventSink>) -> Self {
        self.event_sink = sink;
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

    pub fn with_research_executor(
        mut self,
        exec: Option<Arc<dyn crate::research_tools::ResearchToolExecutor>>,
    ) -> Self {
        self.research_executor = exec;
        self
    }

    pub fn with_file_lock_handoff(mut self, handoff: Arc<agent_mcp::FileLockHandoff>) -> Self {
        self.hybrid_executor = Arc::new(crate::hybrid_dispatch::HybridExecutor::new(handoff));
        self
    }

    pub fn create_run(&self, req: CreateSwarmRequest) -> Result<SwarmRun> {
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

        let now = Utc::now();
        let job_id = Uuid::new_v4().to_string();
        let swarm_id = Uuid::new_v4().to_string();
        let title_preview: String = req.prompt.lines().next().unwrap_or("Swarm Run").chars().take(72).collect();
        let job_title = if title_preview.trim().is_empty() {
            "Swarm Execution".to_string()
        } else {
            format!("Swarm: {}", title_preview.trim())
        };

        let job = Job {
            id: job_id.clone(),
            title: job_title,
            source: "swarm".to_string(),
            flow_id: None,
            workspace: ws_str,
            input_path: input_canon,
            status: JobStatus::Queued,
            tainted: false,
            messages_json: serde_json::to_string(&vec![Message::user(&req.prompt)])?,
            active_servers_json: "[]".to_string(),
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

        let goal_preview: String = req.prompt.trim().chars().take(160).collect();
        let run = SwarmRun {
            id: swarm_id.clone(),
            job_id: job_id.clone(),
            user_prompt: req.prompt,
            goal: goal_preview,
            status: SwarmStatus::Analyzing,
            plan: None,
            selected_skills: req.skill_hints,
            rework_round: 0,
            max_rework_rounds: req.max_rework_rounds.min(MAX_ALLOWED_REWORK_ROUNDS) as i64,
            evaluation_score: None,
            evaluation_summary: None,
            final_output: None,
            token_in: 0,
            token_out: 0,
            created_at: now,
            updated_at: now,
        };
        self.storage.create_swarm_run(&run)?;
        if !run.user_prompt.trim().is_empty() {
            let _ = self.storage.append_chat_log(&NewChatLogEntry::message(
                &job_id,
                1,
                "user",
                &run.user_prompt,
            ));
        }

        let system_model = self.default_llm().model_name().to_string();
        for (agent_key, name, role) in [
            ("orchestrator", "Orchestrator", SwarmAgentRole::Orchestrator),
            ("evaluator", "Evaluator", SwarmAgentRole::Evaluator),
            ("skill-improver", "Skill Improver", SwarmAgentRole::SkillImprover),
        ] {
            let node = SwarmAgentNode {
                id: Uuid::new_v4().to_string(),
                swarm_id: swarm_id.clone(),
                agent_key: agent_key.to_string(),
                name: name.to_string(),
                role,
                status: SwarmAgentStatus::Queued,
                model: Some(system_model.clone()),
                assigned_skills: Vec::new(),
                servers: Vec::new(),
                depends_on: Vec::new(),
                objective: String::new(),
                attempt: 1,
                output_summary: None,
                artifacts: Vec::new(),
                error: None,
                token_in: 0,
                token_out: 0,
                started_at: None,
                finished_at: None,
            };
            self.storage.upsert_swarm_agent(&node)?;
        }

        append_trace(
            &self.paths.traces_dir,
            &job_id,
            "swarm_created",
            json!({
                "swarm_id": swarm_id,
                "max_rework_rounds": run.max_rework_rounds,
                "auto_apply_skill_improvements": req.auto_apply_skill_improvements,
            }),
        )?;

        self.event_sink
            .on_update(&run.id, &run.job_id, run.status.as_str());

        Ok(run)
    }

    /// Creates a follow-up Swarm run inside an existing conversation (`job_id` / `chat_session`),
    /// reusing the conversation workspace and preserving full chat history.
    pub fn create_followup_run(
        &self,
        conversation_id: &str,
        req: CreateSwarmRequest,
    ) -> Result<SwarmRun> {
        self.paths.ensure_dirs()?;
        let mut job = self.storage.get_job(conversation_id)?;
        if matches!(
            job.status,
            JobStatus::Planning
                | JobStatus::Executing
                | JobStatus::Verifying
                | JobStatus::WaitingApproval
                | JobStatus::Paused
        ) {
            return Err(HarnessError::Io(std::io::Error::other(format!(
                "Phiên làm việc `{}` đang ở trạng thái `{}` nên chưa thể chạy Swarm tiếp theo.",
                job.id,
                job.status.as_str()
            ))));
        }
        if let Some(existing_swarm) = self.storage.get_swarm_run_by_job(conversation_id)?
            && is_swarm_status_active(existing_swarm.status)
        {
            return Err(HarnessError::Io(std::io::Error::other(format!(
                "Phiên Swarm `{}` đang ở trạng thái `{}`; vui lòng đợi hoàn tất hoặc dừng Swarm trước khi gửi chỉ dẫn tiếp theo.",
                existing_swarm.id,
                existing_swarm.status.as_str()
            ))));
        }

        let ws_path = Path::new(&job.workspace);
        fs::create_dir_all(ws_path)?;

        let input_canon = req
            .input_path
            .as_deref()
            .map(|p| normalize_absolute_path(Path::new(p)))
            .transpose()?
            .map(|p| p.to_string_lossy().to_string());

        // Ensure prior turns exist in `chat_logs` before appending the new follow-up turn.
        seed_chat_logs_from_job_messages(&self.storage, &job);

        let mut messages: Vec<Message> =
            serde_json::from_str(&job.messages_json).unwrap_or_default();
        let next_turn = (messages
            .iter()
            .filter(|m| m.role == MessageRole::Assistant)
            .count() as i64)
            + 1;
        messages.push(Message::user(&req.prompt));
        cap_job_messages_window(&mut messages, MAX_JOB_MESSAGES_WINDOW);
        job.messages_json = serde_json::to_string(&messages)?;
        if let Some(inp) = input_canon {
            job.input_path = Some(inp);
        }
        job.status = JobStatus::Queued;
        job.last_error = None;
        self.storage.update_job(&job)?;

        let now = Utc::now();
        let swarm_id = Uuid::new_v4().to_string();
        let goal_preview: String = req.prompt.trim().chars().take(160).collect();
        let run = SwarmRun {
            id: swarm_id.clone(),
            job_id: job.id.clone(),
            user_prompt: req.prompt,
            goal: goal_preview,
            status: SwarmStatus::Analyzing,
            plan: None,
            selected_skills: req.skill_hints,
            rework_round: 0,
            max_rework_rounds: req.max_rework_rounds.min(MAX_ALLOWED_REWORK_ROUNDS) as i64,
            evaluation_score: None,
            evaluation_summary: None,
            final_output: None,
            token_in: 0,
            token_out: 0,
            created_at: now,
            updated_at: now,
        };
        self.storage.create_swarm_run(&run)?;

        if !run.user_prompt.trim().is_empty() {
            let _ = self.storage.append_chat_log(&NewChatLogEntry::message(
                &job.id,
                next_turn,
                "user",
                &run.user_prompt,
            ));
        }
        let _ = self.storage.append_swarm_message(
            &swarm_id,
            "user",
            "orchestrator",
            SwarmMessageKind::Dispatch,
            &run.user_prompt,
            Some(&merge_board_meta(
                json!({
                    "followup": true,
                    "conversationId": job.id,
                    "turnNo": next_turn,
                }),
                &SwarmBoardMeta {
                    layer: Some(SwarmBoardLayer::Session),
                    session_turn: Some(next_turn),
                    round: Some(0),
                    ..Default::default()
                },
            )),
        );

        let system_model = self.default_llm().model_name().to_string();
        for (agent_key, name, role) in [
            ("orchestrator", "Orchestrator", SwarmAgentRole::Orchestrator),
            ("evaluator", "Evaluator", SwarmAgentRole::Evaluator),
            ("skill-improver", "Skill Improver", SwarmAgentRole::SkillImprover),
        ] {
            let node = SwarmAgentNode {
                id: Uuid::new_v4().to_string(),
                swarm_id: swarm_id.clone(),
                agent_key: agent_key.to_string(),
                name: name.to_string(),
                role,
                status: SwarmAgentStatus::Queued,
                model: Some(system_model.clone()),
                assigned_skills: Vec::new(),
                servers: Vec::new(),
                depends_on: Vec::new(),
                objective: String::new(),
                attempt: 1,
                output_summary: None,
                artifacts: Vec::new(),
                error: None,
                token_in: 0,
                token_out: 0,
                started_at: None,
                finished_at: None,
            };
            self.storage.upsert_swarm_agent(&node)?;
        }

        append_trace(
            &self.paths.traces_dir,
            &job.id,
            "swarm_followup_created",
            json!({
                "swarm_id": swarm_id,
                "turn_no": next_turn,
                "max_rework_rounds": run.max_rework_rounds,
                "auto_apply_skill_improvements": req.auto_apply_skill_improvements,
            }),
        )?;

        self.event_sink
            .on_update(&run.id, &run.job_id, run.status.as_str());

        Ok(run)
    }

    pub async fn execute_run(
        &self,
        swarm_id: &str,
        skill_hints: &[String],
        auto_apply_skill_improvements: bool,
    ) -> Result<SwarmDetailDto> {
        let scoped_job_id = self
            .storage
            .get_swarm_run(swarm_id)
            .ok()
            .map(|r| r.job_id);
        let run_result = match scoped_job_id {
            Some(job_id) => {
                llm_gateway::scope_job_id(
                    job_id,
                    self.execute_run_inner(swarm_id, skill_hints, auto_apply_skill_improvements),
                )
                .await
            }
            None => {
                self.execute_run_inner(swarm_id, skill_hints, auto_apply_skill_improvements)
                    .await
            }
        };
        match run_result {
            Ok(detail) => Ok(detail),
            Err(err) => {
                if let Ok(run) = self.storage.get_swarm_run(swarm_id)
                    && is_swarm_or_job_cancelled(&self.storage, swarm_id, &run.job_id)
                {
                    return self.finalize_swarm_cancelled(swarm_id, &run.job_id);
                }
                let err_msg = crate::format_actionable_error(&err.to_string());
                if let Ok(mut run) = self.storage.get_swarm_run(swarm_id)
                    && run.status != SwarmStatus::Cancelled
                {
                    run.status = SwarmStatus::Failed;
                    let _ = self.storage.update_swarm_run(&run);
                    if let Ok(agents) = self.storage.list_swarm_agents(swarm_id) {
                        let now = Utc::now();
                        for mut agent in agents {
                            if matches!(
                                agent.status,
                                SwarmAgentStatus::Queued
                                    | SwarmAgentStatus::Thinking
                                    | SwarmAgentStatus::Running
                                    | SwarmAgentStatus::Reviewing
                                    | SwarmAgentStatus::Reworking
                            ) {
                                agent.status = SwarmAgentStatus::Failed;
                                if agent.error.is_none() {
                                    agent.error = Some(err_msg.clone());
                                }
                                if agent.finished_at.is_none() {
                                    agent.finished_at = Some(now);
                                }
                                let _ = self.storage.upsert_swarm_agent(&agent);
                            }
                        }
                    }
                    let _ = self.storage.append_swarm_message(
                        swarm_id,
                        "orchestrator",
                        "all",
                        SwarmMessageKind::Error,
                        &format!("Swarm execution failed: {err_msg}"),
                        None,
                    );
                    if let Ok(mut job) = self.storage.get_job(&run.job_id) {
                        job.status = JobStatus::Failed;
                        job.last_error = Some(err_msg.clone());
                        let _ = self.storage.update_job(&job);
                    }
                    self.event_sink
                        .on_update(&run.id, &run.job_id, run.status.as_str());
                }
                Err(err)
            }
        }
    }

    async fn execute_run_inner(
        &self,
        swarm_id: &str,
        skill_hints: &[String],
        auto_apply_skill_improvements: bool,
    ) -> Result<SwarmDetailDto> {
        let mut run = self.storage.get_swarm_run(swarm_id)?;
        if is_swarm_or_job_cancelled(&self.storage, swarm_id, &run.job_id) {
            return self.finalize_swarm_cancelled(swarm_id, &run.job_id);
        }
        let mut job = self.storage.get_job(&run.job_id)?;

        // ---------------------------------------------------------------------
        // Step 1: Orchestrator Analyze & Plan
        // ---------------------------------------------------------------------
        run.status = SwarmStatus::Analyzing;
        self.storage.update_swarm_run(&run)?;
        job.status = JobStatus::Planning;
        self.storage.update_job(&job)?;
        self.update_system_node(
            swarm_id,
            "orchestrator",
            SwarmAgentStatus::Thinking,
            Some("Phân tích yêu cầu, tìm kiếm tri thức và chọn Claude Skills phù hợp."),
            None,
            true,
            false,
        )?;
        self.event_sink
            .on_update(&run.id, &run.job_id, run.status.as_str());

        let skill_store = SkillStore::new(self.paths.skills_dir.clone());
        let all_skills = {
            let store_bg = skill_store.clone();
            tokio::task::spawn_blocking(move || store_bg.list_skills())
                .await
                .map_err(|e| HarnessError::Io(std::io::Error::other(e.to_string())))?
                .map_err(|e| HarnessError::Io(std::io::Error::other(e.to_string())))?
        };

        let mut merged_hints = Vec::new();
        for h in skill_hints.iter().chain(run.selected_skills.iter()) {
            let trimmed = h.trim();
            if !trimmed.is_empty() && !merged_hints.iter().any(|x: &String| x == trimmed) {
                merged_hints.push(trimmed.to_string());
            }
        }

        let candidate_skills = match_skills_for_prompt(&run.user_prompt, &all_skills, &merged_hints, 5);
        let search_opts = HybridSearchOptions::new(5)
            .with_exclude_workspaces(vec![EPHEMERAL_RESEARCH_WORKSPACE_ID.to_string()]);
        let rag_ctx = self
            .hybrid_search
            .search_with_budget(&run.user_prompt, &search_opts, 2_500)?;
        let session_turn = compute_session_turn(&self.storage, &job.id, swarm_id);
        let mut kb_block = String::new();
        if let Some(session_handoff) = build_cross_session_handoff_context(
            &self.storage,
            &self.paths.scratch_dir,
            &job,
            swarm_id,
            &run.user_prompt,
        ) {
            kb_block.push_str(&session_handoff);
            kb_block.push_str("\n\n");
        }
        if let Some(history_ctx) = format_prior_conversation_context(&job, &run.user_prompt) {
            kb_block.push_str(&history_ctx);
            kb_block.push_str("\n\n");
        }
        if !rag_ctx.formatted_context.is_empty() {
            kb_block.push_str(&rag_ctx.formatted_context);
        }
        let _ = append_trace(
            &self.paths.traces_dir,
            &run.job_id,
            "knowledge_refreshed",
            json!({
                "source": "swarm",
                "knowledge_citations": rag_ctx.citations,
                "knowledge_citation_hits": rag_ctx.hits,
            }),
        );

        let mut enabled_servers: Vec<String> = self
            .app_config
            .mcp
            .servers
            .iter()
            .filter(|(_, c)| c.enabled)
            .map(|(k, _)| k.clone())
            .collect();
        if !enabled_servers.iter().any(|s| s == "board") {
            enabled_servers.push("board".to_string());
        }
        if self.research_executor.is_some()
            && !enabled_servers.iter().any(|s| s == "research")
        {
            enabled_servers.push("research".to_string());
        }

        run.status = SwarmStatus::Planning;
        self.storage.update_swarm_run(&run)?;
        self.update_system_node(
            swarm_id,
            "orchestrator",
            SwarmAgentStatus::Running,
            None,
            None,
            false,
            false,
        )?;
        self.event_sink
            .on_update(&run.id, &run.job_id, run.status.as_str());

        let (plan, _plan_in, _plan_out) = match await_unless_cancelled(
            &self.storage,
            swarm_id,
            &run.job_id,
            self.build_plan(
                &run,
                &job,
                &all_skills,
                &candidate_skills,
                &kb_block,
                &enabled_servers,
            ),
        )
        .await
        {
            Ok(res) => res?,
            Err(()) => return self.finalize_swarm_cancelled(swarm_id, &run.job_id),
        };

        // Resolve selected skills: honor explicit user skill_hints first, then plan + tasks,
        // falling back to candidate_skills if nothing matched.
        let mut selected_skill_ids: Vec<String> = Vec::new();
        for s_id in &merged_hints {
            let slug = SkillStore::slugify(s_id);
            if let Some(found) = all_skills.iter().find(|sk| {
                sk.frontmatter.enabled && (sk.id == *s_id || (!slug.is_empty() && sk.id == slug))
            }) && !selected_skill_ids.contains(&found.id)
            {
                selected_skill_ids.push(found.id.clone());
            }
        }
        for s_id in &plan.selected_skills {
            let slug = SkillStore::slugify(s_id);
            if let Some(found) = all_skills
                .iter()
                .find(|sk| sk.id == *s_id || (!slug.is_empty() && sk.id == slug))
                && !selected_skill_ids.contains(&found.id)
            {
                selected_skill_ids.push(found.id.clone());
            }
        }
        if selected_skill_ids.is_empty() {
            for sk in &candidate_skills {
                if !selected_skill_ids.contains(&sk.id) {
                    selected_skill_ids.push(sk.id.clone());
                }
            }
        }
        for task in &plan.tasks {
            for s_id in &task.assigned_skills {
                let slug = SkillStore::slugify(s_id);
                if let Some(found) = all_skills
                    .iter()
                    .find(|sk| sk.id == *s_id || (!slug.is_empty() && sk.id == slug))
                    && !selected_skill_ids.contains(&found.id)
                {
                    selected_skill_ids.push(found.id.clone());
                }
            }
        }

        let mut selected_skill_docs: Vec<SkillDocument> = selected_skill_ids
            .iter()
            .filter_map(|id| all_skills.iter().find(|s| s.id == *id).cloned())
            .collect();

        // Persist Plan & SkillSelected messages
        let plan_meta = merge_board_meta(
            serde_json::to_value(&plan)?,
            &SwarmBoardMeta {
                layer: Some(SwarmBoardLayer::Orchestrator),
                session_turn: Some(session_turn),
                round: Some(run.rework_round),
                ..Default::default()
            },
        );
        self.storage.append_swarm_message(
            swarm_id,
            "orchestrator",
            "all",
            SwarmMessageKind::Plan,
            &format!(
                "Mục tiêu: {}\nPhân tích: {}\nSố subagent: {}",
                plan.goal,
                plan.analysis,
                plan.tasks.len()
            ),
            Some(&plan_meta),
        )?;

        if !selected_skill_ids.is_empty() {
            self.storage.append_swarm_message(
                swarm_id,
                "orchestrator",
                "all",
                SwarmMessageKind::SkillSelected,
                &format!(
                    "Đã chọn {} Claude Skill(s): {}",
                    selected_skill_ids.len(),
                    selected_skill_ids.join(", ")
                ),
                Some(&json!({ "selectedSkills": selected_skill_ids })),
            )?;
        }

        // Persist worker SwarmAgentNode rows
        let mut all_servers = BTreeSet::new();
        for task in &plan.tasks {
            for srv in &task.servers {
                all_servers.insert(srv.clone());
            }
            let worker_skills = resolve_worker_skills(&all_skills, &task.assigned_skills);
            let (effective_model, _) = resolve_model_for(
                self.model_pool.as_ref(),
                &self.llm,
                &worker_skills,
                task.model.as_deref(),
            );
            let worker = SwarmAgentNode {
                id: Uuid::new_v4().to_string(),
                swarm_id: swarm_id.to_string(),
                agent_key: task.agent_key.clone(),
                name: task.name.clone(),
                role: SwarmAgentRole::Subagent,
                status: SwarmAgentStatus::Queued,
                model: Some(effective_model),
                assigned_skills: task.assigned_skills.clone(),
                servers: task.servers.clone(),
                depends_on: task.depends_on.clone(),
                objective: task.objective.clone(),
                attempt: 1,
                output_summary: None,
                artifacts: Vec::new(),
                error: None,
                token_in: 0,
                token_out: 0,
                started_at: None,
                finished_at: None,
            };
            self.storage.upsert_swarm_agent(&worker)?;
        }

        self.sync_run_tokens(&mut run)?;
        run.goal = plan.goal.clone();
        run.plan = Some(plan.clone());
        run.selected_skills = selected_skill_ids.clone();
        run.status = SwarmStatus::Executing;
        self.storage.update_swarm_run(&run)?;

        self.sync_job_tokens(&mut job)?;
        job.status = JobStatus::Executing;
        job.active_servers_json =
            serde_json::to_string(&all_servers.into_iter().collect::<Vec<_>>())?;
        self.storage.update_job(&job)?;

        self.event_sink
            .on_update(&run.id, &run.job_id, run.status.as_str());

        // ---------------------------------------------------------------------
        // Step 2: Skill-Improver Observer Starts Watching
        // ---------------------------------------------------------------------
        self.update_system_node(
            swarm_id,
            "skill-improver",
            SwarmAgentStatus::Running,
            Some("Theo dõi tiến trình điều phối và thực thi..."),
            Some("Theo dõi tiến trình điều phối và thực thi..."),
            true,
            false,
        )?;
        self.event_sink
            .on_update(&run.id, &run.job_id, run.status.as_str());

        // ---------------------------------------------------------------------
        // Step 3: Parallel Subagent Execution in DAG Waves via tokio::task::JoinSet
        // ---------------------------------------------------------------------
        let expected_outputs_by_key: HashMap<String, Vec<String>> = plan
            .tasks
            .iter()
            .map(|t| (t.agent_key.clone(), t.expected_outputs.clone()))
            .collect();
        let workers_for_waves: Vec<SwarmAgentNode> = self
            .storage
            .list_swarm_agents(swarm_id)?
            .into_iter()
            .filter(|a| a.role == SwarmAgentRole::Subagent)
            .collect();
        let initial_waves = build_execution_waves(&workers_for_waves);
        let initial_wave_index_by_key = wave_index_map_from_waves(&initial_waves);
        let mut worker_ctx = WorkerExecContext {
            storage: self.storage.clone(),
            mcp: Arc::clone(&self.mcp),
            llm: Arc::clone(&self.llm),
            vision_llm: self.vision_llm.clone(),
            model_pool: None,
            paths: self.paths.clone(),
            app_config: self.app_config.clone(),
            user_rules: self.user_rules.clone(),
            event_sink: Arc::clone(&self.event_sink),
            swarm_id: run.id.clone(),
            job_id: run.job_id.clone(),
            workspace: job.workspace.clone(),
            input_path: job.input_path.clone(),
            user_prompt: run.user_prompt.clone(),
            kb_block: kb_block.clone(),
            all_skills: all_skills.clone(),
            expected_outputs_by_key,
            session_turn,
            round: run.rework_round,
            wave_index_by_key: initial_wave_index_by_key,
            server_locks: Arc::new(tokio::sync::Mutex::new(BTreeMap::new())),
            tool_registry: self.tool_registry.clone(),
            subtool_index: self.subtool_index.clone(),
            tool_registry_arc: self.tool_registry_arc.clone(),
            subtool_index_arc: self.subtool_index_arc.clone(),
            cached_retriever: self.cached_retriever.clone(),
            embedder: self.embedder.clone(),
            research_executor: self.research_executor.clone(),
            hybrid_executor: Arc::clone(&self.hybrid_executor),
        };
        if let Some(ref pool) = self.model_pool {
            worker_ctx = worker_ctx.with_model_pool(Arc::clone(pool));
        }
        let mut worker_ctx = Arc::new(worker_ctx);

        let workers_initial: Vec<SwarmAgentNode> = self
            .storage
            .list_swarm_agents(swarm_id)?
            .into_iter()
            .filter(|a| a.role == SwarmAgentRole::Subagent)
            .collect();
        let plan_tasks_by_key: HashMap<String, &SwarmPlanTask> = plan
            .tasks
            .iter()
            .map(|t| (t.agent_key.clone(), t))
            .collect();

        if is_swarm_or_job_cancelled(&self.storage, swarm_id, &run.job_id) {
            return self.finalize_swarm_cancelled(swarm_id, &run.job_id);
        }

        let dag_pool =
            crate::parallel_dag::ProviderConcurrencyPool::from_harness_config(&self.app_config.harness);
        let dag_specs: Vec<crate::parallel_dag::DagTaskSpec> = workers_initial
            .iter()
            .map(|w| {
                let (provider_kind, provider_key) = worker_concurrency_key(w, &worker_ctx);
                let plan_task = plan_tasks_by_key.get(&w.agent_key).copied();
                let write_scope = plan_task
                    .map(|t| {
                        if !t.write_scope.is_empty() {
                            t.write_scope.clone()
                        } else {
                            t.expected_outputs.clone()
                        }
                    })
                    .unwrap_or_default();
                let concurrency_hint = plan_task.and_then(|t| t.concurrency_hint.clone());
                crate::parallel_dag::DagTaskSpec {
                    agent_key: w.agent_key.clone(),
                    depends_on: w.depends_on.clone(),
                    write_scope,
                    concurrency_hint,
                    provider_kind,
                    provider_key,
                    use_staging: false,
                }
            })
            .collect();

        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let cancel_tx = Arc::new(cancel_tx);
        let first_err_slot: Arc<std::sync::Mutex<Option<HarnessError>>> =
            Arc::new(std::sync::Mutex::new(None));
        let workers_by_key: Arc<HashMap<String, SwarmAgentNode>> = Arc::new(
            workers_initial
                .iter()
                .map(|w| (w.agent_key.clone(), w.clone()))
                .collect(),
        );

        let dag_executor = crate::parallel_dag::ParallelDagExecutor::new(dag_pool);
        let ctx_for_dag = Arc::clone(&worker_ctx);
        let cancel_for_dag = Arc::clone(&cancel_tx);
        let err_for_dag = Arc::clone(&first_err_slot);
        let workers_map_for_dag = Arc::clone(&workers_by_key);

        let dag_report = dag_executor
            .execute(dag_specs, cancel_rx, move |task_ctx| {
                let ctx = Arc::clone(&ctx_for_dag);
                let cancel_tx = Arc::clone(&cancel_for_dag);
                let err_slot = Arc::clone(&err_for_dag);
                let workers_map = Arc::clone(&workers_map_for_dag);
                async move {
                    if is_swarm_or_job_cancelled(&ctx.storage, &ctx.swarm_id, &ctx.job_id) {
                        let _ = cancel_tx.send(true);
                        return Err("Swarm cancelled".to_string());
                    }
                    let Some(worker) = workers_map.get(&task_ctx.agent_key).cloned() else {
                        return Err(format!("missing worker `{}`", task_ctx.agent_key));
                    };
                    let current_agents = ctx
                        .storage
                        .list_swarm_agents(&ctx.swarm_id)
                        .map_err(|e| e.to_string())?;
                    if let Some(dep_key) = first_failed_dependency(&worker, &current_agents) {
                        let mut skipped = worker;
                        skipped.status = SwarmAgentStatus::Skipped;
                        skipped.error = Some(format!(
                            "Skipped because upstream dependency `{dep_key}` did not complete."
                        ));
                        skipped.finished_at = Some(Utc::now());
                        let _ = ctx.storage.upsert_swarm_agent(&skipped);
                        let _ = ctx.storage.append_swarm_message(
                            &ctx.swarm_id,
                            "orchestrator",
                            &skipped.agent_key,
                            SwarmMessageKind::Error,
                            &format!(
                                "Bỏ qua `{}` do subagent tuyến trước `{dep_key}` thất bại.",
                                skipped.agent_key
                            ),
                            None,
                        );
                        return Err(format!("upstream dependency `{dep_key}` failed"));
                    }
                    let upstream_outputs =
                        collect_upstream_outputs(&current_agents, &worker.depends_on);
                    let scoped_jid = ctx.job_id.clone();
                    let res = llm_gateway::scope_job_id(
                        scoped_jid,
                        run_worker_task_checked(Arc::clone(&ctx), worker, upstream_outputs, None),
                    )
                    .await;
                    match res {
                        Ok(None) => {
                            if is_swarm_or_job_cancelled(&ctx.storage, &ctx.swarm_id, &ctx.job_id) {
                                let _ = cancel_tx.send(true);
                                return Err("Swarm cancelled".to_string());
                            }
                            Ok(())
                        }
                        Ok(Some(provider_err)) => {
                            let _ = cancel_tx.send(true);
                            if let Ok(mut g) = err_slot.lock()
                                && g.is_none()
                            {
                                *g = Some(HarnessError::Io(std::io::Error::other(
                                    provider_err.clone(),
                                )));
                            }
                            Err(provider_err)
                        }
                        Err(err) => {
                            if is_swarm_or_job_cancelled(&ctx.storage, &ctx.swarm_id, &ctx.job_id)
                                || crate::is_provider_unavailable_error(&err)
                            {
                                let _ = cancel_tx.send(true);
                            }
                            let msg = err.to_string();
                            if let Ok(mut g) = err_slot.lock()
                                && g.is_none()
                            {
                                *g = Some(err);
                            }
                            Err(msg)
                        }
                    }
                }
            })
            .await;

        // Persist Skipped status in SQLite for any worker skipped or cancelled by the DAG engine.
        let post_agents = self.storage.list_swarm_agents(swarm_id)?;
        for (agent_key, outcome) in &dag_report.outcomes {
            if matches!(outcome.status, crate::parallel_dag::DagTaskStatus::Skipped)
                && let Some(mut w) = post_agents
                    .iter()
                    .find(|a| a.agent_key == *agent_key && a.role == SwarmAgentRole::Subagent)
                    .cloned()
                && !matches!(
                    w.status,
                    SwarmAgentStatus::Completed | SwarmAgentStatus::Failed | SwarmAgentStatus::Skipped
                )
            {
                w.status = SwarmAgentStatus::Skipped;
                w.error = outcome.error.clone().or_else(|| {
                    Some("Skipped by ParallelDagExecutor due to upstream failure or cancellation.".to_string())
                });
                w.finished_at = Some(Utc::now());
                let _ = self.storage.upsert_swarm_agent(&w);
                let _ = self.storage.append_swarm_message(
                    swarm_id,
                    "orchestrator",
                    &w.agent_key,
                    SwarmMessageKind::Error,
                    &format!("Bỏ qua `{}` do tuyến trước hoặc provider gặp sự cố.", w.agent_key),
                    None,
                );
            }
        }

        if is_swarm_or_job_cancelled(&self.storage, swarm_id, &run.job_id) {
            return self.finalize_swarm_cancelled(swarm_id, &run.job_id);
        }

        if let Ok(mut g) = first_err_slot.lock()
            && let Some(err) = g.take()
        {
            return Err(err);
        }

        // Persist per-wave Checkpoint & inter-wave Handoff messages for initial DAG execution.
        let post_initial_agents = self.storage.list_swarm_agents(swarm_id)?;
        for (wave_idx, wave_keys) in initial_waves.iter().enumerate() {
            let _ = emit_wave_checkpoint_and_handoff(
                &self.storage,
                swarm_id,
                session_turn,
                run.rework_round,
                wave_idx,
                wave_keys,
                &post_initial_agents,
                Path::new(&job.workspace),
            );
        }

        // ---------------------------------------------------------------------
        // Step 4: Orchestrator Review + Dedicated Evaluator Subagent + Rework Loop
        // ---------------------------------------------------------------------
        let mut final_approved;
        let mut prior_eval_rounds: Vec<evaluator::PriorEvalRound> = Vec::new();
        let mut prev_eval_signature: Option<(i64, Vec<String>, Vec<String>)> = None;
        let mut stagnant_streak: u32 = 0;
        loop {
            if is_swarm_or_job_cancelled(&self.storage, swarm_id, &run.job_id) {
                return self.finalize_swarm_cancelled(swarm_id, &run.job_id);
            }

            // 4a. Orchestrator Review
            self.sync_run_tokens(&mut run)?;
            run.status = SwarmStatus::Reviewing;
            self.storage.update_swarm_run(&run)?;
            self.update_system_node(
                swarm_id,
                "orchestrator",
                SwarmAgentStatus::Reviewing,
                None,
                None,
                false,
                false,
            )?;
            self.event_sink
                .on_update(&run.id, &run.job_id, run.status.as_str());

            let workers_now: Vec<SwarmAgentNode> = self
                .storage
                .list_swarm_agents(swarm_id)?
                .into_iter()
                .filter(|a| a.role == SwarmAgentRole::Subagent)
                .collect();
            let review_summary = summarize_worker_outputs(&workers_now);
            self.storage.append_swarm_message(
                swarm_id,
                "orchestrator",
                "evaluator",
                SwarmMessageKind::Review,
                &format!(
                    "Tổng hợp kết quả vòng {} ({} subagent) gửi Evaluator kiểm định:\n{}",
                    run.rework_round,
                    workers_now.len(),
                    review_summary
                ),
                None,
            )?;

            // 4b. Dedicated Evaluator Subagent
            self.sync_run_tokens(&mut run)?;
            run.status = SwarmStatus::Evaluating;
            self.storage.update_swarm_run(&run)?;
            self.update_system_node(
                swarm_id,
                "evaluator",
                SwarmAgentStatus::Running,
                Some("Kiểm định chất lượng đầu ra so với yêu cầu và chuẩn skill."),
                None,
                true,
                false,
            )?;
            self.event_sink
                .on_update(&run.id, &run.job_id, run.status.as_str());

            let (outcome, _eval_in, _eval_out) = match await_unless_cancelled(
                &self.storage,
                swarm_id,
                &run.job_id,
                self.evaluate_swarm(
                    &run,
                    &job.workspace,
                    job.input_path.as_deref(),
                    &plan,
                    &selected_skill_docs,
                    &workers_now,
                    &prior_eval_rounds,
                ),
            )
            .await
            {
                Ok(res) => res?,
                Err(()) => return self.finalize_swarm_cancelled(swarm_id, &run.job_id),
            };

            self.sync_run_tokens(&mut run)?;
            final_approved = outcome.approved && outcome.status != EvaluationStatus::ParseFailed;
            run.evaluation_score = if outcome.status == EvaluationStatus::ParseFailed {
                None
            } else {
                Some(outcome.score)
            };
            run.evaluation_summary = Some(outcome.summary.clone());
            self.storage.update_swarm_run(&run)?;

            let eval_msg_text = if outcome.status == EvaluationStatus::ParseFailed {
                format!(
                    "Điểm: Không xác định (Thất bại kiểm định). {}",
                    outcome.summary
                )
            } else {
                let band_label = outcome
                    .score_band
                    .unwrap_or_else(|| ScoreBand::from_score(outcome.score, false))
                    .as_str();
                format!(
                    "Điểm: {}/100 ({}, {}). {}",
                    outcome.score,
                    if outcome.approved {
                        "Đạt yêu cầu"
                    } else {
                        "Cần chỉnh sửa"
                    },
                    band_label,
                    outcome.summary
                )
            };

            let eval_meta = merge_board_meta(
                serde_json::to_value(&outcome)?,
                &SwarmBoardMeta {
                    layer: Some(SwarmBoardLayer::Evaluator),
                    session_turn: Some(session_turn),
                    round: Some(run.rework_round),
                    ..Default::default()
                },
            );
            self.storage.append_swarm_message(
                swarm_id,
                "evaluator",
                "orchestrator",
                SwarmMessageKind::Evaluation,
                &eval_msg_text,
                Some(&eval_meta),
            )?;

            let has_unmet_req = outcome.requirement_checks.iter().any(|rc| !rc.met);
            let perfect_pass = outcome.approved
                && outcome.status != EvaluationStatus::ParseFailed
                && outcome.score >= 95
                && outcome.findings.is_empty()
                && !has_unmet_req;

            // Anti-stagnation guard: stop early if score fails to improve across 3 consecutive
            // rework rounds under the same deterministic hard caps or equivalent findings
            // (ignoring round/revision/attempt counters that naturally increment each round).
            let mut norm_findings: Vec<String> = outcome
                .findings
                .iter()
                .map(|s| normalize_finding_for_stagnation(s))
                .filter(|s| !s.is_empty())
                .collect();
            norm_findings.sort();
            norm_findings.dedup();
            let mut norm_caps: Vec<String> = outcome
                .applied_caps
                .iter()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
            norm_caps.sort();
            norm_caps.dedup();

            if run.rework_round > 0 {
                if let Some((prev_score, ref prev_f, ref prev_c)) = prev_eval_signature {
                    let same_hard_caps = !norm_caps.is_empty() && norm_caps == *prev_c;
                    let same_findings = norm_caps == *prev_c && norm_findings == *prev_f;
                    if outcome.score <= prev_score && (same_hard_caps || same_findings) {
                        stagnant_streak += 1;
                    } else {
                        stagnant_streak = 0;
                    }
                }
            }
            prev_eval_signature = Some((outcome.score, norm_findings, norm_caps));

            if stagnant_streak >= 3 {
                let stop_msg = format!(
                    "Anti-stagnation guard: dừng vòng rework sớm ở vòng {}/{} do điểm ({}/100) không cải thiện qua {} vòng liên tiếp với cùng danh sách lỗi/giới hạn.",
                    run.rework_round, run.max_rework_rounds, outcome.score, stagnant_streak
                );
                self.storage.append_swarm_message(
                    swarm_id,
                    "orchestrator",
                    "all",
                    SwarmMessageKind::Review,
                    &stop_msg,
                    None,
                )?;
                self.update_system_node(
                    swarm_id,
                    "evaluator",
                    SwarmAgentStatus::Completed,
                    None,
                    Some(&outcome.summary),
                    false,
                    true,
                )?;
                break;
            }

            let needs_rework = !perfect_pass
                && run.rework_round < run.max_rework_rounds
                && (!outcome.approved || outcome.score < 95 || has_unmet_req)
                && (outcome.status != EvaluationStatus::ParseFailed
                    || !outcome.rework_targets.is_empty());

            if needs_rework {
                // Ensure concrete rework directives exist even if the LLM omitted them.
                let mut rework_targets = outcome.rework_targets.clone();
                if rework_targets.is_empty()
                    && let Some(fallback_worker) = workers_now
                        .iter()
                        .rev()
                        .find(|w| w.status != SwarmAgentStatus::Skipped)
                        .or_else(|| workers_now.last())
                {
                    let detail = if !outcome.findings.is_empty() {
                        outcome.findings.join("; ")
                    } else {
                        format!(
                            "Điểm hiện tại {}/100 (< 95): rà soát lại độ đầy đủ, dẫn chứng và chất lượng tệp đầu ra",
                            outcome.score
                        )
                    };
                    rework_targets.push(ReworkDirective {
                        agent_key: fallback_worker.agent_key.clone(),
                        feedback: format!(
                            "[CHỈNH SỬA] {detail}. Mục tiêu đạt 100/100: khắc phục triệt để và kiểm chứng tệp trên đĩa."
                        ),
                    });
                }

                prior_eval_rounds.push(evaluator::PriorEvalRound {
                    round: run.rework_round,
                    score: outcome.score,
                    approved: outcome.approved,
                    findings: outcome.findings.clone(),
                    applied_caps: outcome.applied_caps.clone(),
                });

                self.sync_run_tokens(&mut run)?;
                run.rework_round += 1;
                run.status = SwarmStatus::Reworking;
                self.storage.update_swarm_run(&run)?;

                // Build compact round digest and persist rework transition handoff checkpoint.
                let prior_tuples: Vec<(i64, i64, bool, Vec<String>)> = prior_eval_rounds
                    .iter()
                    .map(|r| (r.round, r.score, r.approved, r.findings.clone()))
                    .collect();
                let round_digest = context::compact_round_digest(&prior_tuples, 1_400);
                let rework_verified_artifacts =
                    collect_verified_nonempty_artifacts(Path::new(&job.workspace), &workers_now);
                let completed_subtasks: Vec<String> = workers_now
                    .iter()
                    .filter(|w| w.status == SwarmAgentStatus::Completed)
                    .map(|w| w.agent_key.clone())
                    .collect();
                let pending_subtasks: Vec<String> = rework_targets
                    .iter()
                    .map(|d| d.agent_key.clone())
                    .collect();
                let rework_packet = SessionHandoffPacket {
                    job_id: run.job_id.clone(),
                    swarm_id: run.id.clone(),
                    session_turn,
                    round: run.rework_round,
                    wave_index: None,
                    goal: run.goal.clone(),
                    completed_subtasks,
                    pending_subtasks: pending_subtasks.clone(),
                    verified_artifacts: rework_verified_artifacts.clone(),
                    unresolved_findings: outcome.findings.clone(),
                    evaluation_score: Some(outcome.score),
                    summary: outcome.summary.clone(),
                };
                let rework_checkpoint_ref = serde_json::to_value(&rework_packet)
                    .ok()
                    .and_then(|pkt_val| {
                        self.storage
                            .save_swarm_handoff_checkpoint(
                                &run.job_id,
                                run.rework_round,
                                "reworking",
                                &rework_verified_artifacts,
                                &pkt_val,
                            )
                            .ok()
                            .map(|cp| format!("checkpoint:step={}", cp.step_index))
                    });
                let handoff_meta = merge_board_meta(
                    json!({
                        "unresolvedFindings": outcome.findings,
                        "reworkTargets": pending_subtasks,
                        "verifiedArtifacts": rework_verified_artifacts,
                    }),
                    &SwarmBoardMeta {
                        layer: Some(SwarmBoardLayer::Orchestrator),
                        session_turn: Some(session_turn),
                        round: Some(run.rework_round),
                        artifact_count: Some(rework_verified_artifacts.len()),
                        checkpoint_ref: rework_checkpoint_ref,
                        ..Default::default()
                    },
                );
                let _ = self.storage.append_swarm_message(
                    swarm_id,
                    "orchestrator",
                    "all",
                    SwarmMessageKind::Handoff,
                    &format!(
                        "Chuyển sang vòng rework {}: điểm trước {}/100, {} lỗi cần xử lý, mục tiêu rework: {}",
                        run.rework_round,
                        outcome.score,
                        outcome.findings.len(),
                        pending_subtasks.join(", ")
                    ),
                    Some(&handoff_meta),
                );

                self.update_system_node(
                    swarm_id,
                    "evaluator",
                    SwarmAgentStatus::Reviewing,
                    None,
                    Some(&outcome.summary),
                    false,
                    false,
                )?;
                self.event_sink
                    .on_update(&run.id, &run.job_id, run.status.as_str());

                // Refresh Claude Skills fresh from disk before rework waves so any edited/improved
                // .md skills take effect immediately for workers, evaluator, and skill-improver.
                let refreshed_skills = {
                    let store_bg = skill_store.clone();
                    tokio::task::spawn_blocking(move || store_bg.list_skills())
                        .await
                        .ok()
                        .and_then(|r| r.ok())
                };
                if let Some(fresh_all) = refreshed_skills {
                    selected_skill_docs = selected_skill_ids
                        .iter()
                        .filter_map(|id| fresh_all.iter().find(|s| s.id == *id).cloned())
                        .collect();
                    let mut updated_ctx = (*worker_ctx).clone();
                    updated_ctx.all_skills = fresh_all;
                    worker_ctx = Arc::new(updated_ctx);
                }

                let rework_initial = self.storage.list_swarm_agents(swarm_id)?;
                let mut feedback_by_key: HashMap<String, String> = HashMap::new();
                for directive in &rework_targets {
                    let enriched_feedback = if round_digest.is_empty() {
                        directive.feedback.clone()
                    } else {
                        format!("{}\n\n{round_digest}", directive.feedback)
                    };
                    feedback_by_key
                        .entry(directive.agent_key.clone())
                        .or_insert(enriched_feedback);
                }
                let rework_workers: Vec<SwarmAgentNode> = rework_initial
                    .into_iter()
                    .filter(|a| {
                        a.role == SwarmAgentRole::Subagent
                            && feedback_by_key.contains_key(&a.agent_key)
                    })
                    .collect();
                let rework_waves = build_execution_waves(&rework_workers);
                let rework_wave_index_by_key = wave_index_map_from_waves(&rework_waves);
                {
                    let mut updated_ctx = (*worker_ctx).clone();
                    updated_ctx.round = run.rework_round;
                    updated_ctx.wave_index_by_key = rework_wave_index_by_key;
                    worker_ctx = Arc::new(updated_ctx);
                }
                let mut remaining_rework: HashSet<String> = rework_workers
                    .iter()
                    .map(|w| w.agent_key.clone())
                    .collect();

                for (rework_wave_idx, wave) in rework_waves.into_iter().enumerate() {
                    if is_swarm_or_job_cancelled(&self.storage, swarm_id, &run.job_id) {
                        self.mark_remaining_workers_skipped(swarm_id, &remaining_rework)?;
                        return self.finalize_swarm_cancelled(swarm_id, &run.job_id);
                    }

                    let current_agents = self.storage.list_swarm_agents(swarm_id)?;
                    let mut join_set: JoinSet<Result<()>> = JoinSet::new();
                    let mut web_rework_queue: Vec<(
                        SwarmAgentNode,
                        Vec<(String, String, Vec<String>)>,
                        String,
                    )> = Vec::new();

                    for key in &wave {
                        remaining_rework.remove(key);
                        let Some(feedback) = feedback_by_key.get(key).cloned() else {
                            continue;
                        };
                        let Some(mut worker) = current_agents
                            .iter()
                            .find(|a| a.agent_key == *key && a.role == SwarmAgentRole::Subagent)
                            .cloned()
                        else {
                            continue;
                        };

                        if let Some(dep_key) = first_failed_dependency(&worker, &current_agents) {
                            worker.status = SwarmAgentStatus::Skipped;
                            worker.error = Some(format!(
                                "Skipped rework because upstream dependency `{dep_key}` did not complete."
                            ));
                            worker.finished_at = Some(Utc::now());
                            self.storage.upsert_swarm_agent(&worker)?;
                            let _ = self.storage.append_swarm_message(
                                swarm_id,
                                "orchestrator",
                                &worker.agent_key,
                                SwarmMessageKind::Error,
                                &format!(
                                    "Bỏ qua chỉnh sửa `{}` do subagent tuyến trước `{dep_key}` thất bại.",
                                    worker.agent_key
                                ),
                                None,
                            );
                            continue;
                        }

                        let expected_for_worker = worker_ctx
                            .expected_outputs_by_key
                            .get(&worker.agent_key)
                            .map(|v| v.as_slice())
                            .unwrap_or(&[]);
                        let rework_artifact_report = verify_saved_artifacts(
                            Path::new(&job.workspace),
                            &worker.artifacts,
                            expected_for_worker,
                        );
                        let rework_meta = merge_board_meta(
                            json!({
                                "reworkRound": run.rework_round,
                                "savedFiles": rework_artifact_report.saved_files,
                                "missingOrEmptyExpected": rework_artifact_report.missing_or_empty_expected,
                                "saveEarlyWarning": rework_artifact_report.save_early_warning,
                            }),
                            &SwarmBoardMeta {
                                layer: Some(SwarmBoardLayer::Evaluator),
                                session_turn: Some(session_turn),
                                round: Some(run.rework_round),
                                wave_index: Some(rework_wave_idx),
                                subtask_key: Some(worker.agent_key.clone()),
                                artifact_count: Some(rework_artifact_report.saved_files.len()),
                                ..Default::default()
                            },
                        );
                        self.storage.append_swarm_message(
                            swarm_id,
                            "evaluator",
                            &worker.agent_key,
                            SwarmMessageKind::Rework,
                            &feedback,
                            Some(&rework_meta),
                        )?;

                        worker.status = SwarmAgentStatus::Reworking;
                        worker.attempt += 1;
                        worker.error = None;
                        worker.finished_at = None;
                        self.storage.upsert_swarm_agent(&worker)?;

                        let upstream_outputs =
                            collect_upstream_outputs(&current_agents, &worker.depends_on);
                        if worker_targets_web_account(&worker, &worker_ctx) {
                            web_rework_queue.push((worker, upstream_outputs, feedback));
                        } else {
                            let ctx = Arc::clone(&worker_ctx);
                            let scoped_jid = ctx.job_id.clone();
                            join_set.spawn(async move {
                                llm_gateway::scope_job_id(
                                    scoped_jid,
                                    run_worker_task(ctx, worker, upstream_outputs, Some(feedback)),
                                )
                                .await
                            });
                        }
                    }

                    if !web_rework_queue.is_empty() {
                        if web_rework_queue.len() > 1 {
                            tracing::info!(
                                swarm_id = %swarm_id,
                                web_workers = web_rework_queue.len(),
                                "serializing swarm rework wave workers targeting consumer web LLM"
                            );
                        }
                        let ctx = Arc::clone(&worker_ctx);
                        let scoped_jid = ctx.job_id.clone();
                        join_set.spawn(async move {
                            llm_gateway::scope_job_id(scoped_jid, async move {
                                let mut first_err: Option<HarnessError> = None;
                                let mut outage_reason: Option<String> = None;
                                for (mut worker, upstream_outputs, feedback) in web_rework_queue {
                                    if is_swarm_or_job_cancelled(
                                        &ctx.storage,
                                        &ctx.swarm_id,
                                        &ctx.job_id,
                                    ) {
                                        worker.status = SwarmAgentStatus::Skipped;
                                        if worker.error.is_none() {
                                            worker.error = Some("Cancelled".to_string());
                                        }
                                        worker.finished_at = Some(Utc::now());
                                        let _ = ctx.storage.upsert_swarm_agent(&worker);
                                        continue;
                                    }
                                    if let Some(ref reason) = outage_reason {
                                        worker.status = SwarmAgentStatus::Skipped;
                                        worker.error = Some(format!(
                                            "Skipped rework because Web LLM provider became unavailable: {reason}"
                                        ));
                                        worker.finished_at = Some(Utc::now());
                                        let _ = ctx.storage.upsert_swarm_agent(&worker);
                                        let _ = ctx.storage.append_swarm_message(
                                            &ctx.swarm_id,
                                            "orchestrator",
                                            &worker.agent_key,
                                            SwarmMessageKind::Error,
                                            &format!(
                                                "Bỏ qua chỉnh sửa `{}` do Web LLM gặp sự cố ở subagent trước đó.",
                                                worker.agent_key
                                            ),
                                            None,
                                        );
                                        continue;
                                    }
                                    match run_worker_task_checked(
                                        Arc::clone(&ctx),
                                        worker,
                                        upstream_outputs,
                                        Some(feedback),
                                    )
                                    .await
                                    {
                                        Ok(Some(provider_err)) => {
                                            outage_reason = Some(provider_err.clone());
                                            if first_err.is_none() {
                                                first_err = Some(HarnessError::Io(
                                                    std::io::Error::other(provider_err),
                                                ));
                                            }
                                        }
                                        Ok(None) => {}
                                        Err(err) => {
                                            if crate::is_provider_unavailable_error(&err) {
                                                outage_reason = Some(err.to_string());
                                            }
                                            if first_err.is_none() {
                                                first_err = Some(err);
                                            }
                                        }
                                    }
                                }
                                if let Some(err) = first_err {
                                    Err(err)
                                } else {
                                    Ok(())
                                }
                            })
                            .await
                        });
                    }

                    self.event_sink
                        .on_update(&run.id, &run.job_id, run.status.as_str());

                    let mut rework_first_err: Option<HarnessError> = None;
                    while let Some(joined) = join_set.join_next().await {
                        match joined {
                            Ok(Ok(_res)) => {}
                            Ok(Err(err)) => {
                                if rework_first_err.is_none() {
                                    rework_first_err = Some(err);
                                }
                            }
                            Err(join_err) => {
                                if rework_first_err.is_none() {
                                    rework_first_err =
                                        Some(HarnessError::Io(std::io::Error::other(format!(
                                            "Rework worker join failed: {join_err}"
                                        ))));
                                }
                            }
                        }
                    }
                    if let Some(err) = rework_first_err {
                        return Err(err);
                    }
                    let post_rework_wave_agents = self.storage.list_swarm_agents(swarm_id)?;
                    let _ = emit_wave_checkpoint_and_handoff(
                        &self.storage,
                        swarm_id,
                        session_turn,
                        run.rework_round,
                        rework_wave_idx,
                        &wave,
                        &post_rework_wave_agents,
                        Path::new(&job.workspace),
                    );
                }
                continue;
            }

            self.update_system_node(
                swarm_id,
                "evaluator",
                SwarmAgentStatus::Completed,
                None,
                Some(&outcome.summary),
                false,
                true,
            )?;
            break;
        }

        // ---------------------------------------------------------------------
        // Step 5: Skill-Improver Agent Generates Proposals
        // ---------------------------------------------------------------------
        if is_swarm_or_job_cancelled(&self.storage, swarm_id, &run.job_id) {
            return self.finalize_swarm_cancelled(swarm_id, &run.job_id);
        }

        let skip_skill_improver = !auto_apply_skill_improvements
            && final_approved
            && run.rework_round == 0
            && run.evaluation_score.unwrap_or(0) >= 90
            && !self.default_llm().model_name().starts_with("scripted");

        let (proposals, proposal_summary) = if skip_skill_improver {
            (
                Vec::new(),
                "Bỏ qua phân tích cải tiến skill (đạt >= 90 điểm và không bật auto-apply)."
                    .to_string(),
            )
        } else {
            self.sync_run_tokens(&mut run)?;
            run.status = SwarmStatus::ImprovingSkills;
            self.storage.update_swarm_run(&run)?;
            self.update_system_node(
                swarm_id,
                "skill-improver",
                SwarmAgentStatus::Running,
                None,
                None,
                false,
                false,
            )?;
            self.event_sink
                .on_update(&run.id, &run.job_id, run.status.as_str());

            let messages_so_far = self.storage.list_swarm_messages(swarm_id)?;
            let (proposals, _imp_in, _imp_out) = match await_unless_cancelled(
                &self.storage,
                swarm_id,
                &run.job_id,
                self.generate_skill_proposals(
                    &run,
                    &selected_skill_docs,
                    &messages_so_far,
                    auto_apply_skill_improvements,
                    &skill_store,
                ),
            )
            .await
            {
                Ok(res) => res?,
                Err(()) => return self.finalize_swarm_cancelled(swarm_id, &run.job_id),
            };

            let summary = if proposals.is_empty() {
                "Không có đề xuất cải tiến skill mới.".to_string()
            } else {
                proposals
                    .iter()
                    .map(|p| format!("{} ({}, {})", p.title, p.skill_name, p.status))
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            (proposals, summary)
        };
        self.update_system_node(
            swarm_id,
            "skill-improver",
            SwarmAgentStatus::Completed,
            None,
            Some(&proposal_summary),
            false,
            true,
        )?;

        // ---------------------------------------------------------------------
        // Step 6: Final Synthesis & Complete
        // ---------------------------------------------------------------------
        if is_swarm_or_job_cancelled(&self.storage, swarm_id, &run.job_id) {
            return self.finalize_swarm_cancelled(swarm_id, &run.job_id);
        }
        let final_workers: Vec<SwarmAgentNode> = self
            .storage
            .list_swarm_agents(swarm_id)?
            .into_iter()
            .filter(|a| a.role == SwarmAgentRole::Subagent)
            .collect();
        let final_output = build_final_synthesis(&run, &final_workers, &proposals, final_approved);
        let final_verified_artifacts =
            collect_verified_nonempty_artifacts(Path::new(&job.workspace), &final_workers);

        let done_meta = merge_board_meta(
            json!({
                "evaluationScore": run.evaluation_score,
                "reworkRound": run.rework_round,
                "proposalCount": proposals.len(),
            }),
            &SwarmBoardMeta {
                layer: Some(SwarmBoardLayer::Session),
                session_turn: Some(session_turn),
                round: Some(run.rework_round),
                artifact_count: Some(final_verified_artifacts.len()),
                ..Default::default()
            },
        );
        self.storage.append_swarm_message(
            swarm_id,
            "orchestrator",
            "all",
            SwarmMessageKind::Done,
            &final_output,
            Some(&done_meta),
        )?;

        let swarm_gate_failure_reason: Option<String> = if !final_approved {
            let mut reasons: Vec<String> = final_workers
                .iter()
                .filter(|w| w.status == SwarmAgentStatus::Failed)
                .filter_map(|w| {
                    w.error
                        .as_deref()
                        .filter(|e| e.contains("Deliverable Gate"))
                        .map(|e| format!("{}: {e}", w.agent_key))
                })
                .collect();

            let mut swarm_artifacts: Vec<String> = Vec::new();
            let mut worker_summaries = String::new();
            for w in &final_workers {
                for art in &w.artifacts {
                    if !swarm_artifacts.contains(art) {
                        swarm_artifacts.push(art.clone());
                    }
                }
                if let Some(ref s) = w.output_summary {
                    worker_summaries.push_str(s);
                    worker_summaries.push('\n');
                }
            }
            let enforce_prompt_intent = !self.llm.model_name().starts_with("scripted");
            let run_gate_issues = crate::deliverable_gate::evaluate_job_deliverable_gate(
                Path::new(&job.workspace),
                &BTreeMap::new(),
                &swarm_artifacts,
                &run.user_prompt,
                job.input_path.as_deref(),
                None,
                &worker_summaries,
                enforce_prompt_intent,
            );
            for issue in run_gate_issues {
                let line = format!("{}: {}", issue.file_path, issue.message);
                if !reasons.contains(&line) {
                    reasons.push(line);
                }
            }

            if reasons.is_empty() {
                None
            } else {
                Some(format!(
                    "Swarm Deliverable Gate blocked completion: {}",
                    reasons.join("; ")
                ))
            }
        } else {
            None
        };

        self.update_system_node(
            swarm_id,
            "orchestrator",
            if swarm_gate_failure_reason.is_some() {
                SwarmAgentStatus::Failed
            } else {
                SwarmAgentStatus::Completed
            },
            swarm_gate_failure_reason.as_deref(),
            Some(&final_output),
            false,
            true,
        )?;

        self.sync_run_tokens(&mut run)?;
        run.status = if swarm_gate_failure_reason.is_some() {
            SwarmStatus::Failed
        } else {
            SwarmStatus::Completed
        };
        run.final_output = Some(final_output.clone());
        self.storage.update_swarm_run(&run)?;

        // Persist final session handoff packet, externalized state artifact, and session handoff board event.
        let completed_subtasks: Vec<String> = final_workers
            .iter()
            .filter(|w| w.status == SwarmAgentStatus::Completed)
            .map(|w| w.agent_key.clone())
            .collect();
        let pending_subtasks: Vec<String> = final_workers
            .iter()
            .filter(|w| w.status != SwarmAgentStatus::Completed)
            .map(|w| w.agent_key.clone())
            .collect();
        let unresolved_findings: Vec<String> = swarm_gate_failure_reason
            .iter()
            .cloned()
            .collect();
        let final_packet = SessionHandoffPacket {
            job_id: run.job_id.clone(),
            swarm_id: run.id.clone(),
            session_turn,
            round: run.rework_round,
            wave_index: None,
            goal: run.goal.clone(),
            completed_subtasks: completed_subtasks.clone(),
            pending_subtasks,
            verified_artifacts: final_verified_artifacts.clone(),
            unresolved_findings,
            evaluation_score: run.evaluation_score,
            summary: context::truncate_for_prompt(&final_output, 800),
        };
        let final_checkpoint_ref = serde_json::to_value(&final_packet)
            .ok()
            .and_then(|pkt_val| {
                self.storage
                    .save_swarm_handoff_checkpoint(
                        &run.job_id,
                        run.rework_round + 1,
                        run.status.as_str(),
                        &final_verified_artifacts,
                        &pkt_val,
                    )
                    .ok()
                    .map(|cp| format!("checkpoint:step={}", cp.step_index))
            });
        let existing_state =
            handoff::ExternalizedStateArtifact::load_from_scratch(&self.paths.scratch_dir, &run.job_id);
        let ext_state = handoff::build_externalized_state_artifact(
            Some(Path::new(&job.workspace)),
            &final_verified_artifacts,
            &[],
            &[],
            &completed_subtasks,
            existing_state.as_ref(),
        );
        let _ = ext_state.save_to_scratch(&self.paths.scratch_dir, &run.job_id);
        let final_handoff_meta = merge_board_meta(
            json!({
                "verifiedArtifacts": final_verified_artifacts,
                "completedSubtasks": completed_subtasks,
                "status": run.status.as_str(),
            }),
            &SwarmBoardMeta {
                layer: Some(SwarmBoardLayer::Session),
                session_turn: Some(session_turn),
                round: Some(run.rework_round),
                artifact_count: Some(final_verified_artifacts.len()),
                checkpoint_ref: final_checkpoint_ref,
                ..Default::default()
            },
        );
        let _ = self.storage.append_swarm_message(
            swarm_id,
            "orchestrator",
            "all",
            SwarmMessageKind::Handoff,
            &format!(
                "Session handoff (turn {session_turn}, status {}): {} verified artifact(s), score {:?}",
                run.status.as_str(),
                final_verified_artifacts.len(),
                run.evaluation_score
            ),
            Some(&final_handoff_meta),
        );

        self.sync_job_tokens(&mut job)?;
        let mut job_messages: Vec<Message> =
            serde_json::from_str(&job.messages_json).unwrap_or_default();
        if !job_messages.iter().any(|m| {
            m.role == agent_types::MessageRole::Assistant && m.content == final_output
        }) {
            job_messages.push(Message::assistant(&final_output, Vec::new()));
            cap_job_messages_window(&mut job_messages, MAX_JOB_MESSAGES_WINDOW);
            if let Ok(serialized) = serde_json::to_string(&job_messages) {
                job.messages_json = serialized;
            }
        }
        if let Some(ref gate_err) = swarm_gate_failure_reason {
            job.status = JobStatus::Failed;
            job.last_error = Some(gate_err.clone());
        } else {
            job.status = JobStatus::Completed;
        }
        self.storage.update_job(&job)?;
        let completed_turn_no = (job_messages
            .iter()
            .filter(|m| m.role == agent_types::MessageRole::Assistant)
            .count() as i64)
            .max(1);
        let _ = self.storage.append_chat_log(&NewChatLogEntry::message(
            &run.job_id,
            completed_turn_no,
            "assistant",
            &final_output,
        ));

        append_trace(
            &self.paths.traces_dir,
            &run.job_id,
            if swarm_gate_failure_reason.is_some() {
                "swarm_deliverable_gate_failed"
            } else {
                "swarm_completed"
            },
            json!({
                "swarm_id": run.id,
                "status": run.status.as_str(),
                "evaluation_score": run.evaluation_score,
                "rework_round": run.rework_round,
                "token_in": run.token_in,
                "token_out": run.token_out,
                "proposals": proposals.len(),
                "deliverable_gate_error": swarm_gate_failure_reason,
            }),
        )?;

        self.event_sink
            .on_update(&run.id, &run.job_id, run.status.as_str());

        Ok(self.storage.get_swarm_detail(swarm_id)?)
    }

    fn finalize_swarm_cancelled(&self, swarm_id: &str, job_id: &str) -> Result<SwarmDetailDto> {
        let mut run = self.storage.get_swarm_run(swarm_id)?;
        let already_cancelled = run.status == SwarmStatus::Cancelled;
        if !matches!(
            run.status,
            SwarmStatus::Completed | SwarmStatus::Failed | SwarmStatus::Cancelled
        ) {
            run.status = SwarmStatus::Cancelled;
            self.storage.update_swarm_run(&run)?;
        }

        let now = Utc::now();
        let agents = self.storage.list_swarm_agents(swarm_id)?;
        for mut agent in agents {
            if matches!(
                agent.status,
                SwarmAgentStatus::Queued
                    | SwarmAgentStatus::Thinking
                    | SwarmAgentStatus::Running
                    | SwarmAgentStatus::Reviewing
                    | SwarmAgentStatus::Reworking
            ) {
                agent.status = SwarmAgentStatus::Skipped;
                if agent.error.is_none() {
                    agent.error = Some("Cancelled".to_string());
                }
                if agent.finished_at.is_none() {
                    agent.finished_at = Some(now);
                }
                self.storage.upsert_swarm_agent(&agent)?;
            }
        }

        if let Ok(mut job) = self.storage.get_job(job_id)
            && !matches!(
                job.status,
                JobStatus::Completed | JobStatus::RolledBack | JobStatus::Cancelled
            )
        {
            job.status = JobStatus::Cancelled;
            self.storage.update_job(&job)?;
        }

        if !already_cancelled {
            let _ = append_trace(
                &self.paths.traces_dir,
                job_id,
                "swarm_cancelled",
                json!({ "swarm_id": run.id }),
            );
        }

        self.event_sink
            .on_update(&run.id, &run.job_id, SwarmStatus::Cancelled.as_str());

        Ok(self.storage.get_swarm_detail(swarm_id)?)
    }

    pub fn cancel_swarm(&self, swarm_id: &str) -> Result<SwarmRun> {
        let run = self.storage.get_swarm_run(swarm_id)?;
        if !matches!(
            run.status,
            SwarmStatus::Completed | SwarmStatus::Failed | SwarmStatus::Cancelled
        ) {
            let _ = self.finalize_swarm_cancelled(swarm_id, &run.job_id)?;
        }

        Ok(self.storage.get_swarm_run(swarm_id)?)
    }

    async fn build_plan(
        &self,
        run: &SwarmRun,
        job: &Job,
        all_skills: &[SkillDocument],
        candidate_skills: &[SkillDocument],
        kb_block: &str,
        enabled_servers: &[String],
    ) -> Result<(SwarmPlan, i64, i64)> {
        let planner_llm = self.default_llm();
        if planner_llm.model_name().starts_with("scripted") {
            let plan = deterministic_swarm_plan_with_hints(
                &run.user_prompt,
                job.input_path.as_deref(),
                candidate_skills,
                enabled_servers,
                &run.selected_skills,
            );
            self.persist_system_tokens(&run.id, "orchestrator", 90, 45)?;
            return Ok((plan, 90, 45));
        }

        let is_web_planner = is_web_account_model(planner_llm.model_name());
        let catalog_skills = if is_web_planner
            && all_skills.len() > 8
            && !candidate_skills.is_empty()
        {
            candidate_skills
        } else {
            all_skills
        };
        let catalog = format_skills_catalog(catalog_skills);
        let candidate_names: Vec<String> = candidate_skills.iter().map(|s| s.id.clone()).collect();
        let servers_list = if !has_explicit_mcp_server_list(enabled_servers) {
            "pdf, grid, word, mail, cad, vector, photo, film, effect, deck, board".to_string()
        } else {
            enabled_servers.join(", ")
        };

        let ecosystem = app_guides::build_ecosystem_overview(enabled_servers);
        let breakdown_hints = extract_request_breakdown_hints(
            &run.user_prompt,
            job.input_path.as_deref(),
            enabled_servers,
        );
        let max_worker_turns = self.app_config.harness.max_worker_tool_turns.max(1);
        let models_catalog = self
            .model_pool
            .as_ref()
            .map(|p| p.catalog_prompt())
            .unwrap_or_else(|| {
                let model = planner_llm.model_name();
                let vision = if agent_llm::infer_vision_support(model) {
                    "yes"
                } else {
                    "no"
                };
                format!("- **default** (`{model}`) | role: reasoning | vision: {vision}\n")
            });

        let mut sys = format!(
            "You are the Swarm Orchestrator Planner. Analyze the user's goal, choose relevant Claude skills from the catalog, and decompose the work into a DAG of 1 to 4 specialized subagents (use 1 subagent for focused single-app/simple tasks; 2 to 4 only when distinct stages or apps truly benefit from parallelism).\n\
            Each subagent has a budget of {max_worker_turns} tool turns, so assign focused, achievable objectives and only the MCP servers each subagent actually needs.\n\
            Never ask a subagent to write arbitrary .json/.txt intermediate files when its assigned Craft app supports a direct interchange format (e.g., for PDF-to-DWG tasks, instruct the PDF subagent to inspect vectors with `doc_extract_vectors` and export vector pages directly to `.dxf` via `doc_export_dxf`, and instruct the CAD subagent to open each exported `.dxf` with `cad__open` and save genuine `.dwg` files with `cad__save`).\n\
            Least-Privilege & Step-Isolation Rules:\n\
            - One deliverable or Craft app stage per subagent: NEVER cram multiple unrelated deliverables or Craft apps into a single subagent prompt.\n\
            - Assign ONLY the exact MCP servers each subagent needs: use `[]` for pure text, creative writing, Q&A, or built-in workspace file reading; assign strictly 1-2 servers for Craft app stages (never dump all available servers onto a subagent).\n\
            - Assign ONLY 0-2 matching skills (`assignedSkills`) whose purpose and `allowed-tools` directly align with that subagent's specific objective and `servers`.\n\
            Model routing rules for each task's `model`: omit `model` or use \"default\" / the primary model from Configured LLM Models for reasoning, planning, research, and writing; use \"vision\" ONLY for reading images/PDF drawings/visual inspection; respect any skill's explicit `model:` preference (omit or match it).\n\
            Return ONLY a valid JSON object matching this exact schema:\n\
            {{\n\
              \"goal\": \"concise goal string\",\n\
              \"analysis\": \"brief breakdown of approach\",\n\
              \"selectedSkills\": [\"skill-id\"],\n\
              \"tasks\": [\n\
                {{\n\
                  \"agentKey\": \"analyst\",\n\
                  \"name\": \"Data Analyst\",\n\
                  \"objective\": \"specific task objective\",\n\
                  \"assignedSkills\": [\"skill-id\"],\n\
                  \"servers\": [\"pdf\", \"grid\"],\n\
                  \"dependsOn\": [],\n\
                  \"expectedOutputs\": [\"analysis.md\"],\n\
                  \"model\": \"<optional model id/role/name>\"\n\
                }}\n\
              ]\n\
            }}\n\
            Available MCP Servers: {servers_list}\n\
            Pre-matched candidate skills: {}\n\n\
            ## Request Breakdown Hints\n{breakdown_hints}\n\n\
            ## Configured LLM Models (Max 3)\n{models_catalog}\n\
            ## ArtCraft / Craft Ecosystem\n{ecosystem}\n\n\
            ## Skills Catalog\n{catalog}\n",
            if candidate_names.is_empty() {
                "none".to_string()
            } else {
                candidate_names.join(", ")
            }
        );
        crate::refresh_user_rules_block(&mut sys, &self.user_rules, enabled_servers);

        let mut user_msg = format!(
            "User prompt: {}\nWorkspace: {}\nInput path: {}",
            run.user_prompt,
            job.workspace,
            job.input_path.as_deref().unwrap_or("none")
        );
        if !kb_block.is_empty() {
            let kb_limit = if is_web_planner { 2500 } else { 6000 };
            let capped_kb = context::truncate_for_prompt(kb_block, kb_limit);
            user_msg.push_str(&format!("\n\n<knowledge>\n{capped_kb}</knowledge>"));
        }

        self.check_run_token_budget(&run.id)?;
        let mut messages = vec![Message::system(sys), Message::user(user_msg)];
        self.compact_system_messages_for_swarm(
            &run.job_id,
            Some(&run.id),
            "orchestrator",
            SwarmBoardLayer::Orchestrator,
            run.rework_round,
            &mut messages,
        );
        let (tok_in, tok_out, resp) = chat_toolless_with_overflow_recovery(
            planner_llm.as_ref(),
            &self.app_config.harness,
            &self.paths.scratch_dir,
            &self.paths.traces_dir,
            &run.job_id,
            "orchestrator",
            &mut messages,
        )
        .await?;

        self.persist_system_tokens(&run.id, "orchestrator", tok_in, tok_out)?;

        let parsed = extract_json_object(&resp.content)
            .and_then(|json_str| serde_json::from_str::<SwarmPlan>(json_str).ok())
            .map(|p| sanitize_plan(p, &run.user_prompt, all_skills, enabled_servers));

        let plan = match parsed {
            Some(p) if !p.tasks.is_empty() => p,
            _ => {
                warn!(swarm_id = %run.id, "Planner LLM output was not valid SwarmPlan JSON; using deterministic fallback");
                let _ = append_trace(
                    &self.paths.traces_dir,
                    &run.job_id,
                    "llm_json_fallback",
                    json!({ "agent": "orchestrator", "phase": "build_plan" }),
                );
                deterministic_swarm_plan_with_hints(
                    &run.user_prompt,
                    job.input_path.as_deref(),
                    candidate_skills,
                    enabled_servers,
                    &run.selected_skills,
                )
            }
        };

        Ok((plan, tok_in, tok_out))
    }

    async fn evaluate_swarm(
        &self,
        run: &SwarmRun,
        workspace: &str,
        input_path: Option<&str>,
        plan: &SwarmPlan,
        active_skills: &[SkillDocument],
        workers: &[SwarmAgentNode],
        prior_rounds: &[evaluator::PriorEvalRound],
    ) -> Result<(EvaluationOutcome, i64, i64)> {
        let eval_llm = self.default_llm();
        if eval_llm.model_name().starts_with("scripted") {
            let lower = run.user_prompt.to_ascii_lowercase();
            let wants_rework = lower.contains("[demo-rework]") || lower.contains("[rework]");
            let outcome = if wants_rework && run.rework_round == 0 {
                let first_key = workers
                    .first()
                    .map(|w| w.agent_key.clone())
                    .unwrap_or_else(|| "analyst".to_string());
                EvaluationOutcome {
                    approved: false,
                    score: 62,
                    summary: "Phát hiện thiếu mục đối soát số liệu chi tiết và checklist kiểm chứng theo chuẩn skill; yêu cầu subagent đầu tiên bổ sung."
                        .to_string(),
                    findings: vec![
                        "Thiếu bảng đối soát nguồn dữ liệu và kiểm tra tổng cộng.".to_string(),
                        "Cần bổ sung phần kết luận & giả định rủi ro rõ ràng hơn.".to_string(),
                    ],
                    rework_targets: vec![ReworkDirective {
                        agent_key: first_key,
                        feedback: "[CẬP NHẬT] Hãy bổ sung bảng đối soát số liệu chi tiết, kiểm tra lại tổng hợp và ghi rõ giả định kiểm chứng. Mục tiêu đạt 100/100."
                            .to_string(),
                    }],
                    requirement_checks: Vec::new(),
                    quoted_evidence: Vec::new(),
                    applied_caps: Vec::new(),
                    score_band: Some(ScoreBand::Partial),
                    status: EvaluationStatus::Evaluated,
                }
            } else if wants_rework {
                EvaluationOutcome {
                    approved: true,
                    score: 96,
                    summary: "Các điểm góp ý đã được khắc phục đầy đủ sau vòng rework; đầu ra đạt chuẩn chất lượng và skill."
                        .to_string(),
                    findings: Vec::new(),
                    rework_targets: Vec::new(),
                    requirement_checks: Vec::new(),
                    quoted_evidence: Vec::new(),
                    applied_caps: Vec::new(),
                    score_band: Some(ScoreBand::Exemplary),
                    status: EvaluationStatus::Evaluated,
                }
            } else {
                EvaluationOutcome {
                    approved: true,
                    score: 96,
                    summary: "Kết quả từ các subagent đầy đủ, bám sát mục tiêu và tuân thủ hướng dẫn Claude Skills."
                        .to_string(),
                    findings: Vec::new(),
                    rework_targets: Vec::new(),
                    requirement_checks: Vec::new(),
                    quoted_evidence: Vec::new(),
                    applied_caps: Vec::new(),
                    score_band: Some(ScoreBand::Exemplary),
                    status: EvaluationStatus::Evaluated,
                }
            };
            self.persist_system_tokens(&run.id, "evaluator", 80, 40)?;
            return Ok((outcome, 80, 40));
        }

        let ws_files = list_workspace_files_recursive(Path::new(workspace));
        let mut files_to_verify: Vec<String> = Vec::new();
        for w in workers {
            for art in &w.artifacts {
                if !files_to_verify.contains(art) {
                    files_to_verify.push(art.clone());
                }
            }
        }
        for f in &ws_files {
            if !files_to_verify.contains(f) {
                files_to_verify.push(f.clone());
            }
        }
        let verify_issues = verify_files(&files_to_verify);
        let evidence = evaluator::inspect_workspace_evidence(
            &run.user_prompt,
            workspace,
            input_path,
            plan,
            workers,
            &verify_issues,
        );

        let used_servers = collect_used_servers(Some(plan), workers, &self.app_config);
        let mcp_used: Vec<String> = used_servers
            .iter()
            .filter(|s| s.as_str() != "board" && self.app_config.mcp.servers.contains_key(*s))
            .cloned()
            .collect();
        let server_instrs = self.mcp.server_instructions(&mcp_used).await;
        let compact_pdf = is_compact_pdf(&self.app_config, &[]);
        let ecosystem = app_guides::build_active_ecosystem_overview(&used_servers);
        let playbooks = app_guides::build_app_playbooks_with_unlocked(
            &used_servers,
            &[],
            compact_pdf,
            &BTreeSet::new(),
        );

        let (sys, mut user_msg) = evaluator::build_evaluator_prompts_with_history(
            run,
            plan,
            active_skills,
            workers,
            &evidence,
            &ecosystem,
            &playbooks,
            &server_instrs,
            &self.user_rules,
            &used_servers,
            prior_rounds,
        );
        if !prior_rounds.is_empty() {
            let digest_tuples: Vec<(i64, i64, bool, Vec<String>)> = prior_rounds
                .iter()
                .map(|r| (r.round, r.score, r.approved, r.findings.clone()))
                .collect();
            let round_digest = context::compact_round_digest(&digest_tuples, 1_400);
            if !round_digest.is_empty() {
                user_msg.push_str("\n\n");
                user_msg.push_str(&round_digest);
            }
        }

        self.check_run_token_budget(&run.id)?;
        let mut messages = vec![Message::system(sys), Message::user(user_msg)];
        self.compact_system_messages_for_swarm(
            &run.job_id,
            Some(&run.id),
            "evaluator",
            SwarmBoardLayer::Evaluator,
            run.rework_round,
            &mut messages,
        );
        let (tok_in, tok_out, resp) = chat_toolless_with_overflow_recovery(
            eval_llm.as_ref(),
            &self.app_config.harness,
            &self.paths.scratch_dir,
            &self.paths.traces_dir,
            &run.job_id,
            "evaluator",
            &mut messages,
        )
        .await?;

        self.persist_system_tokens(&run.id, "evaluator", tok_in, tok_out)?;

        let mut outcome = match evaluator::parse_evaluation_response(&resp.content) {
            Some(ev) => evaluator::enforce_rubric_and_caps(ev, &evidence, workers),
            None => {
                warn!(
                    swarm_id = %run.id,
                    "Evaluator LLM output was not valid EvaluationOutcome JSON; treating evaluation as failed/unknown (no fallback high score)"
                );
                let _ = append_trace(
                    &self.paths.traces_dir,
                    &run.job_id,
                    "llm_json_fallback",
                    json!({
                        "agent": "evaluator",
                        "phase": "evaluate_swarm",
                        "reason": "parse_failed"
                    }),
                );
                evaluator::build_parse_failure_outcome(&evidence, workers)
            }
        };

        outcome.rework_targets = normalize_rework_targets(outcome.rework_targets, workers);

        Ok((outcome, tok_in, tok_out))
    }

    fn collect_known_tools_for_proposal(&self) -> Option<BTreeSet<String>> {
        let reg_snapshot = self
            .tool_registry_arc
            .as_ref()
            .and_then(|lock| lock.read().ok().map(|g| Arc::clone(&*g)))
            .or_else(|| {
                self.tool_registry
                    .as_ref()
                    .and_then(|lock| lock.read().ok().map(|g| Arc::new(g.clone())))
            });

        let registry = reg_snapshot?;
        if registry.is_empty() {
            return None;
        }
        let mut known = SkillProposalGuard::default_builtin_tool_names();
        for entry in &registry.entries {
            known.insert(format!(
                "{}__{}",
                entry.server_id.trim().to_ascii_lowercase(),
                entry.raw_name.trim().to_ascii_lowercase()
            ));
        }
        Some(known)
    }

    async fn generate_skill_proposals(
        &self,
        run: &SwarmRun,
        selected_skills: &[SkillDocument],
        messages: &[agent_types::SwarmMessage],
        auto_apply: bool,
        skill_store: &SkillStore,
    ) -> Result<(Vec<SkillImprovementProposal>, i64, i64)> {
        let improver_llm = self.default_llm();
        let mut llm_repair_ctx: Option<(Vec<Message>, String)> = None;
        let (candidate, used_llm, mut tok_in, mut tok_out) = if improver_llm.model_name().starts_with("scripted") {
            let p = deterministic_skill_proposal(run, selected_skills, messages)?;
            self.persist_system_tokens(&run.id, "skill-improver", 70, 50)?;
            (p, false, 70i64, 50i64)
        } else {
            let used_servers = collect_used_servers(run.plan.as_ref(), &[], &self.app_config);
            let mcp_used: Vec<String> = used_servers
                .iter()
                .filter(|s| s.as_str() != "board" && self.app_config.mcp.servers.contains_key(*s))
                .cloned()
                .collect();
            let server_instrs = self.mcp.server_instructions(&mcp_used).await;
            let compact_pdf = is_compact_pdf(&self.app_config, &[]);
            let ecosystem = app_guides::build_active_ecosystem_overview(&used_servers);
            let playbooks = app_guides::build_app_playbooks_with_unlocked(
                &used_servers,
                &[],
                compact_pdf,
                &BTreeSet::new(),
            );

            let max_body_chars = crate::skills::MAX_SKILL_BODY_CHARS;
            let mut sys = format!(
                "You are the Swarm Skill-Improver Agent. Review the swarm execution messages, evaluation outcome, and active Claude Skills (.md). \
                Propose ONE improvement to an existing skill or ONE new reusable skill in valid Anthropic Claude SKILL.md format (YAML frontmatter with name, description, allowed-tools, tags, version + Markdown body).\n\
                HARD CONSTRAINTS (enforced by SkillProposalGuard — violating any rejects the proposal):\n\
                - The Markdown body (excluding YAML frontmatter) MUST be <= {max_body_chars} characters. When updating an existing skill that is already near the budget, CONSOLIDATE, deduplicate, and tighten redundant bullets instead of endlessly appending.\n\
                - NO duplicate section headings or duplicate section blocks.\n\
                - Ensure any tool references in proposed skills use ONLY verified real ArtCraft/MCP tool names.\n\
                - Focus on the concrete root-cause defects observed in this run's evaluation findings.\n\
                Respond ONLY with JSON:\n\
                {{\n\
                  \"skillName\": \"slug\",\n\
                  \"isNewSkill\": false,\n\
                  \"title\": \"short proposal title\",\n\
                  \"rationale\": \"why this improves future runs\",\n\
                  \"diffSummary\": \"what changed\",\n\
                  \"proposedContent\": \"---\\nname: ...\\n---\\n\\n# ...\"\n\
                }}\n\n\
                ## ArtCraft / Craft Ecosystem\n{ecosystem}\n\n\
                ## App Playbooks\n{playbooks}"
            );
            if !server_instrs.is_empty() {
                sys.push_str("\n\n<server_instructions>\n");
                for (srv, instr) in &server_instrs {
                    sys.push_str(&format!("- `{srv}`: {instr}\n"));
                }
                sys.push_str("</server_instructions>");
            }
            crate::refresh_user_rules_block(&mut sys, &self.user_rules, &used_servers);

            // Inject active skills once (in user_msg) without duplicating them inside <active_skills>.
            let skill_budgets = if selected_skills.is_empty() {
                "None".to_string()
            } else {
                selected_skills
                    .iter()
                    .map(|s| {
                        format!(
                            "{}: {} / {} chars",
                            s.id,
                            s.body.trim().chars().count(),
                            max_body_chars
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let active_md = if selected_skills.is_empty() {
                "None".to_string()
            } else {
                format_active_skills_prompt(selected_skills)
            };
            let msg_digest: Vec<String> = messages
                .iter()
                .rev()
                .take(24)
                .rev()
                .map(|m| {
                    format!(
                        "[{}] {} -> {}: {}",
                        m.kind.as_str(),
                        m.from_agent,
                        m.to_agent,
                        m.content.chars().take(400).collect::<String>()
                    )
                })
                .collect();

            let capped_eval = run
                .evaluation_summary
                .as_deref()
                .map(|s| context::truncate_for_prompt(s, 1500))
                .unwrap_or_default();
            let user_msg = format!(
                "Prompt: {}\nEvaluation score: {:?}\nEvaluation summary: {}\nRework rounds: {}\nActive Skill Body Budgets (max {max_body_chars} chars): {}\n\nActive Skill Markdown:\n{}\n\nSwarm Messages:\n{}",
                run.user_prompt,
                run.evaluation_score,
                capped_eval,
                run.rework_round,
                skill_budgets,
                active_md,
                msg_digest.join("\n")
            );

            self.check_run_token_budget(&run.id)?;
            let mut llm_messages = vec![Message::system(sys), Message::user(user_msg)];
            self.compact_system_messages_for_swarm(
                &run.job_id,
                Some(&run.id),
                "skill-improver",
                SwarmBoardLayer::Orchestrator,
                run.rework_round,
                &mut llm_messages,
            );
            let (in_toks, out_toks, resp) = chat_toolless_with_overflow_recovery(
                improver_llm.as_ref(),
                &self.app_config.harness,
                &self.paths.scratch_dir,
                &self.paths.traces_dir,
                &run.job_id,
                "skill-improver",
                &mut llm_messages,
            )
            .await?;
            self.persist_system_tokens(&run.id, "skill-improver", in_toks, out_toks)?;

            let parsed = extract_json_object(&resp.content)
                .and_then(|s| serde_json::from_str::<LlmSkillProposalPayload>(s).ok())
                .and_then(repair_skill_proposal_payload);

            let (p, from_llm) = match parsed {
                Some(p) => {
                    llm_repair_ctx = Some((llm_messages, resp.content.clone()));
                    (p, true)
                }
                None => {
                    warn!(swarm_id = %run.id, "Skill-Improver LLM output was not valid proposal JSON; using deterministic fallback");
                    let _ = append_trace(
                        &self.paths.traces_dir,
                        &run.job_id,
                        "llm_json_fallback",
                        json!({ "agent": "skill-improver", "phase": "generate_skill_proposals" }),
                    );
                    (deterministic_skill_proposal(run, selected_skills, messages)?, false)
                }
            };
            (p, from_llm, in_toks, out_toks)
        };

        let known_tools = self.collect_known_tools_for_proposal();
        let existing_proposals = self.storage.list_skill_proposals(None)?;
        let pending_for_slug = |slug: &str| -> Vec<String> {
            existing_proposals
                .iter()
                .filter(|p| p.status == "pending" && SkillStore::slugify(&p.skill_name) == slug)
                .map(|p| p.proposed_content.clone())
                .collect()
        };

        let validate_candidate = |p: &LlmSkillProposalPayload| {
            let slug = SkillStore::slugify(&p.skill_name);
            let existing_doc = if !slug.is_empty() {
                skill_store.get_skill(&slug).ok()
            } else {
                None
            };
            let pending = pending_for_slug(&slug);
            let ctx = SkillProposalValidationContext {
                existing_skill: existing_doc.as_ref(),
                pending_proposals: &pending,
                known_tools: known_tools.as_ref(),
                known_server_prefixes: None,
            };
            SkillProposalGuard::validate_skill_proposal(&slug, &p.proposed_content, &ctx)
                .map_err(|violations| (slug, violations))
        };

        let payload = match validate_candidate(&candidate) {
            Ok(()) => candidate,
            Err((bad_slug, violations)) => {
                let summary = violations
                    .iter()
                    .map(|v| format!("[{:?}] {}", v.kind, v.message))
                    .collect::<Vec<_>>()
                    .join("; ");
                warn!(
                    swarm_id = %run.id,
                    skill_name = %bad_slug,
                    from_llm = used_llm,
                    reason = %summary,
                    "Skill-Improver proposal rejected by SkillProposalGuard"
                );
                let _ = append_trace(
                    &self.paths.traces_dir,
                    &run.job_id,
                    "skill_proposal_rejected",
                    json!({
                        "agent": "skill-improver",
                        "skill_name": bad_slug,
                        "source": if used_llm { "llm" } else { "deterministic" },
                        "violations": violations,
                    }),
                );

                if used_llm {
                    // Give the Skill-Improver LLM one targeted self-repair turn to fix guard
                    // violations (e.g. condense BodyTooLong or remove duplicate sections) before
                    // falling back to a deterministic proposal.
                    let mut repaired_payload: Option<LlmSkillProposalPayload> = None;
                    if let Some((mut repair_msgs, prev_raw)) = llm_repair_ctx.take()
                        && self.check_run_token_budget(&run.id).is_ok()
                    {
                        let max_body_chars = crate::skills::MAX_SKILL_BODY_CHARS;
                        repair_msgs.push(Message::assistant(prev_raw, Vec::new()));
                        repair_msgs.push(Message::user(format!(
                            "Your previous skill proposal for `{bad_slug}` was rejected by SkillProposalGuard with violations:\n{summary}\n\n\
                            Fix ALL violations and respond ONLY with the corrected JSON object:\n\
                            - Keep the Markdown body strictly <= {max_body_chars} characters by consolidating/tightening redundant text (do not drop core rules).\n\
                            - Remove any duplicate headings/sections or unknown/forbidden tool references."
                        )));
                        self.compact_system_messages_for_swarm(
                            &run.job_id,
                            Some(&run.id),
                            "skill-improver",
                            SwarmBoardLayer::Orchestrator,
                            run.rework_round,
                            &mut repair_msgs,
                        );
                        if let Ok((r_in, r_out, r_resp)) = chat_toolless_with_overflow_recovery(
                            improver_llm.as_ref(),
                            &self.app_config.harness,
                            &self.paths.scratch_dir,
                            &self.paths.traces_dir,
                            &run.job_id,
                            "skill-improver",
                            &mut repair_msgs,
                        )
                        .await
                        {
                            let _ = self.persist_system_tokens(&run.id, "skill-improver", r_in, r_out);
                            tok_in += r_in;
                            tok_out += r_out;
                            if let Some(repaired) = extract_json_object(&r_resp.content)
                                .and_then(|s| serde_json::from_str::<LlmSkillProposalPayload>(s).ok())
                                .and_then(repair_skill_proposal_payload)
                            {
                                match validate_candidate(&repaired) {
                                    Ok(()) => {
                                        repaired_payload = Some(repaired);
                                    }
                                    Err((rep_slug, rep_violations)) => {
                                        let _ = append_trace(
                                            &self.paths.traces_dir,
                                            &run.job_id,
                                            "skill_proposal_rejected",
                                            json!({
                                                "agent": "skill-improver",
                                                "skill_name": rep_slug,
                                                "source": "llm_self_repair",
                                                "violations": rep_violations,
                                            }),
                                        );
                                    }
                                }
                            }
                        }
                    }

                    if let Some(valid_repaired) = repaired_payload {
                        valid_repaired
                    } else {
                        let fallback = deterministic_skill_proposal(run, selected_skills, messages)?;
                        match validate_candidate(&fallback) {
                            Ok(()) => fallback,
                            Err((fb_slug, fb_violations)) => {
                                let fb_summary = fb_violations
                                    .iter()
                                    .map(|v| format!("[{:?}] {}", v.kind, v.message))
                                    .collect::<Vec<_>>()
                                    .join("; ");
                                let _ = append_trace(
                                    &self.paths.traces_dir,
                                    &run.job_id,
                                    "skill_proposal_rejected",
                                    json!({
                                        "agent": "skill-improver",
                                        "skill_name": fb_slug,
                                        "source": "deterministic_fallback",
                                        "violations": fb_violations,
                                    }),
                                );
                                self.storage.append_swarm_message(
                                    &run.id,
                                    "skill-improver",
                                    "orchestrator",
                                    SwarmMessageKind::SkillProposal,
                                    &format!(
                                        "Đề xuất cải tiến skill `{fb_slug}` bị chặn bởi SkillProposalGuard: {fb_summary}"
                                    ),
                                    Some(&json!({
                                        "skillName": fb_slug,
                                        "status": "blocked",
                                        "violations": fb_violations,
                                    })),
                                )?;
                                return Ok((Vec::new(), tok_in, tok_out));
                            }
                        }
                    }
                } else {
                    self.storage.append_swarm_message(
                        &run.id,
                        "skill-improver",
                        "orchestrator",
                        SwarmMessageKind::SkillProposal,
                        &format!(
                            "Đề xuất cải tiến skill `{bad_slug}` bị chặn bởi SkillProposalGuard: {summary}"
                        ),
                        Some(&json!({
                            "skillName": bad_slug,
                            "status": "blocked",
                            "violations": violations,
                        })),
                    )?;
                    return Ok((Vec::new(), tok_in, tok_out));
                }
            }
        };

        let mut status = "pending".to_string();
        let proposal_id = Uuid::new_v4().to_string();
        let now = Utc::now();
        let skill_slug = SkillStore::slugify(&payload.skill_name);
        let is_builtin = SkillStore::is_builtin_skill(&skill_slug);
        let proposal = SkillImprovementProposal {
            id: proposal_id.clone(),
            swarm_id: run.id.clone(),
            skill_name: skill_slug,
            is_new_skill: payload.is_new_skill,
            title: payload.title,
            rationale: payload.rationale,
            diff_summary: payload.diff_summary,
            proposed_content: payload.proposed_content,
            status: status.clone(),
            created_at: now,
            decided_at: None,
        };
        self.storage.create_skill_proposal(&proposal)?;

        let mut builtin_protected_note = "";
        if auto_apply && !is_builtin {
            skill_store
                .apply_proposal_markdown_with_tools(
                    &proposal.skill_name,
                    &proposal.proposed_content,
                    known_tools.as_ref(),
                )
                .map_err(|e| HarnessError::Io(std::io::Error::other(e.to_string())))?;
            self.storage
                .update_skill_proposal_status(&proposal.id, "applied")?;
            status = "applied".to_string();
        } else if auto_apply && is_builtin {
            builtin_protected_note = " [skill mặc định hệ thống — giữ pending chờ người dùng duyệt]";
        }

        let stored = self.storage.get_skill_proposal(&proposal_id)?;

        self.storage.append_swarm_message(
            &run.id,
            "skill-improver",
            "orchestrator",
            SwarmMessageKind::SkillProposal,
            &format!(
                "Đề xuất cải tiến skill `{}` ({}): {}{builtin_protected_note}",
                stored.skill_name, status, stored.title
            ),
            Some(&json!({
                "proposalId": stored.id,
                "skillName": stored.skill_name,
                "isNewSkill": stored.is_new_skill,
                "status": stored.status,
                "builtinProtected": is_builtin,
            })),
        )?;

        Ok((vec![stored], tok_in, tok_out))
    }

    #[allow(clippy::too_many_arguments)]
    fn update_system_node(
        &self,
        swarm_id: &str,
        agent_key: &str,
        status: SwarmAgentStatus,
        objective: Option<&str>,
        output_summary: Option<&str>,
        mark_started: bool,
        mark_finished: bool,
    ) -> Result<()> {
        let agents = self.storage.list_swarm_agents(swarm_id)?;
        let default_model = self.default_llm().model_name().to_string();
        if let Some(mut node) = agents.into_iter().find(|a| a.agent_key == agent_key) {
            node.status = status;
            if node.model.is_none() {
                node.model = Some(default_model);
            }
            if let Some(obj) = objective {
                node.objective = obj.to_string();
            }
            if let Some(out) = output_summary {
                node.output_summary = Some(out.to_string());
            }
            if mark_started && node.started_at.is_none() {
                node.started_at = Some(Utc::now());
            }
            if mark_finished {
                node.finished_at = Some(Utc::now());
            }
            self.storage.upsert_swarm_agent(&node)?;
        }
        Ok(())
    }

    fn persist_system_tokens(
        &self,
        swarm_id: &str,
        agent_key: &str,
        token_in: i64,
        token_out: i64,
    ) -> Result<()> {
        self.storage
            .add_swarm_agent_tokens(swarm_id, agent_key, token_in, token_out)?;
        self.storage
            .add_swarm_run_tokens(swarm_id, token_in, token_out)?;
        Ok(())
    }

    fn check_run_token_budget(&self, swarm_id: &str) -> Result<()> {
        let live_run = self.storage.get_swarm_run(swarm_id)?;
        context::check_token_budget(
            live_run.token_in + live_run.token_out,
            self.app_config.harness.max_tokens_per_job,
            &format!("swarm run `{swarm_id}`"),
        )
        .map_err(|msg| HarnessError::Io(std::io::Error::other(msg)))
    }

    fn compact_system_messages_for_swarm(
        &self,
        job_id: &str,
        swarm_id: Option<&str>,
        scope_label: &str,
        layer: SwarmBoardLayer,
        round: i64,
        messages: &mut Vec<Message>,
    ) {
        let report = ContextManager::new(
            &self.app_config.harness,
            &self.paths.scratch_dir,
            job_id,
            scope_label,
        )
        .prepare_toolless_messages(messages);
        if report.compacted
            && let Ok(mut val) = serde_json::to_value(&report)
        {
            if let Some(obj) = val.as_object_mut() {
                obj.insert("agent_key".to_string(), json!(scope_label));
            }
            let _ = append_trace(&self.paths.traces_dir, job_id, "context_compacted", val.clone());
            if let Some(sw_id) = swarm_id {
                let saved_tokens = report.before_tokens.saturating_sub(report.after_tokens);
                let mut compact_meta = merge_board_meta(
                    val,
                    &SwarmBoardMeta {
                        layer: Some(layer),
                        round: Some(round),
                        before_tokens: Some(report.before_tokens),
                        after_tokens: Some(report.after_tokens),
                        stage_reached: Some(report.stage_reached),
                        ..Default::default()
                    },
                );
                if let Some(obj) = compact_meta.as_object_mut() {
                    obj.insert("savedTokens".to_string(), json!(saved_tokens));
                }
                let _ = self.storage.append_swarm_message(
                    sw_id,
                    scope_label,
                    "orchestrator",
                    SwarmMessageKind::Compact,
                    &format!(
                        "Context compacted ({scope_label}): {} -> {} tokens (saved {saved_tokens}, stage {})",
                        report.before_tokens, report.after_tokens, report.stage_reached
                    ),
                    Some(&compact_meta),
                );
            }
        }
    }

    fn sync_run_tokens(&self, run: &mut SwarmRun) -> Result<()> {
        let fresh = self.storage.get_swarm_run(&run.id)?;
        run.token_in = fresh.token_in;
        run.token_out = fresh.token_out;
        Ok(())
    }

    fn sync_job_tokens(&self, job: &mut Job) -> Result<()> {
        let fresh = self.storage.get_job(&job.id)?;
        job.token_in = fresh.token_in;
        job.token_out = fresh.token_out;
        Ok(())
    }

    fn mark_remaining_workers_skipped(
        &self,
        swarm_id: &str,
        remaining_keys: &HashSet<String>,
    ) -> Result<()> {
        let agents = self.storage.list_swarm_agents(swarm_id)?;
        for mut agent in agents {
            if agent.role == SwarmAgentRole::Subagent && remaining_keys.contains(&agent.agent_key) {
                agent.status = SwarmAgentStatus::Skipped;
                agent.finished_at = Some(Utc::now());
                self.storage.upsert_swarm_agent(&agent)?;
            }
        }
        Ok(())
    }
}

fn resolve_worker_skills(
    all_skills: &[SkillDocument],
    assigned_skills: &[String],
) -> Vec<SkillDocument> {
    all_skills
        .iter()
        .filter(|s| {
            assigned_skills.iter().any(|req| {
                let slug = SkillStore::slugify(req);
                s.id == *req || (!slug.is_empty() && s.id == slug)
            })
        })
        .cloned()
        .collect()
}

fn is_web_account_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    lower.starts_with("web/")
        || matches!(
            lower.as_str(),
            "chatgpt_web"
                | "chat_gpt_web"
                | "chatgpt-web"
                | "claude_web"
                | "claude-web"
                | "gemini_web"
                | "gemini-web"
                | "web_account"
                | "web-account"
        )
}

fn worker_concurrency_key(
    worker: &SwarmAgentNode,
    ctx: &WorkerExecContext,
) -> (llm_gateway::ProviderKind, String) {
    let worker_skills = resolve_worker_skills(&ctx.all_skills, &worker.assigned_skills);
    let (effective_model, _) = resolve_model_for(
        ctx.model_pool.as_ref(),
        &ctx.llm,
        &worker_skills,
        worker.model.as_deref(),
    );
    crate::parallel_dag::ProviderConcurrencyPool::concurrency_key_for_model(&effective_model, None)
}

fn worker_targets_web_account(worker: &SwarmAgentNode, ctx: &WorkerExecContext) -> bool {
    let worker_skills = resolve_worker_skills(&ctx.all_skills, &worker.assigned_skills);
    let (effective_model, _) = resolve_model_for(
        ctx.model_pool.as_ref(),
        &ctx.llm,
        &worker_skills,
        worker.model.as_deref(),
    );
    is_web_account_model(&effective_model)
}

fn resolve_model_for(
    model_pool: Option<&Arc<ModelPool>>,
    fallback_llm: &Arc<dyn LlmProvider>,
    skills: &[SkillDocument],
    task_model_hint: Option<&str>,
) -> (String, Arc<dyn LlmProvider>) {
    if let Some(pool) = model_pool {
        pool.resolve_for_skills_and_hint(skills, task_model_hint)
    } else {
        (
            fallback_llm.model_name().to_string(),
            Arc::clone(fallback_llm),
        )
    }
}

async fn run_worker_task(
    ctx: Arc<WorkerExecContext>,
    worker: SwarmAgentNode,
    upstream_outputs: Vec<(String, String, Vec<String>)>,
    rework_feedback: Option<String>,
) -> Result<()> {
    let _ = run_worker_task_checked(ctx, worker, upstream_outputs, rework_feedback).await?;
    Ok(())
}

/// Executes a single swarm worker and returns `Ok(Some(err_msg))` if it failed specifically
/// because the LLM provider/gateway became unavailable (allowing serialized web queues to
/// fail fast and skip remaining queued workers instead of chaining 90s timeouts).
const SWARM_CANCEL_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(200);

fn is_swarm_or_job_cancelled(storage: &Storage, swarm_id: &str, job_id: &str) -> bool {
    storage
        .get_swarm_run(swarm_id)
        .is_ok_and(|r| r.status == SwarmStatus::Cancelled)
        || storage
            .get_job(job_id)
            .is_ok_and(|j| j.status == JobStatus::Cancelled)
}

fn swarm_cancelled_error(stage: &str) -> HarnessError {
    HarnessError::Io(std::io::Error::other(format!(
        "Swarm cancelled during {stage}"
    )))
}

async fn await_unless_cancelled<F, T>(
    storage: &Storage,
    swarm_id: &str,
    job_id: &str,
    fut: F,
) -> std::result::Result<T, ()>
where
    F: std::future::Future<Output = T>,
{
    if is_swarm_or_job_cancelled(storage, swarm_id, job_id) {
        return Err(());
    }
    tokio::pin!(fut);
    let mut ticker = tokio::time::interval(SWARM_CANCEL_POLL_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Consume the immediate tick so `fut` is polled first before re-checking SQLite.
    ticker.tick().await;
    loop {
        tokio::select! {
            res = &mut fut => return Ok(res),
            _ = ticker.tick() => {
                if is_swarm_or_job_cancelled(storage, swarm_id, job_id) {
                    return Err(());
                }
            }
        }
    }
}

async fn run_worker_task_checked(
    ctx: Arc<WorkerExecContext>,
    mut worker: SwarmAgentNode,
    upstream_outputs: Vec<(String, String, Vec<String>)>,
    rework_feedback: Option<String>,
) -> Result<Option<String>> {
    if is_swarm_or_job_cancelled(&ctx.storage, &ctx.swarm_id, &ctx.job_id) {
        worker.status = SwarmAgentStatus::Skipped;
        if worker.error.is_none() {
            worker.error = Some("Cancelled".to_string());
        }
        worker.finished_at = Some(Utc::now());
        ctx.storage.upsert_swarm_agent(&worker)?;
        return Ok(None);
    }

    let worker_skills = resolve_worker_skills(&ctx.all_skills, &worker.assigned_skills);
    let (effective_model, worker_llm) = resolve_model_for(
        ctx.model_pool.as_ref(),
        &ctx.llm,
        &worker_skills,
        worker.model.as_deref(),
    );

    let is_rework = rework_feedback.is_some();
    if !is_rework {
        worker.status = SwarmAgentStatus::Running;
        if worker.started_at.is_none() {
            worker.started_at = Some(Utc::now());
        }
    }
    if worker.model.as_deref() != Some(effective_model.as_str()) {
        worker.model = Some(effective_model.clone());
    }
    ctx.storage.upsert_swarm_agent(&worker)?;

    let worker_wave_index = ctx.wave_index_by_key.get(&worker.agent_key).copied();
    let dispatch_meta = merge_board_meta(
        json!({
            "agentKey": worker.agent_key,
            "attempt": worker.attempt,
            "model": effective_model,
            "assignedSkills": worker.assigned_skills,
            "servers": worker.servers,
        }),
        &SwarmBoardMeta {
            layer: Some(SwarmBoardLayer::Worker),
            session_turn: Some(ctx.session_turn),
            round: Some(ctx.round),
            wave_index: worker_wave_index,
            subtask_key: Some(worker.agent_key.clone()),
            ..Default::default()
        },
    );
    ctx.storage.append_swarm_message(
        &ctx.swarm_id,
        "orchestrator",
        &worker.agent_key,
        SwarmMessageKind::Dispatch,
        &format!(
            "Giao nhiệm vụ cho {} (lần {}) [model: {}]: {}",
            worker.name, worker.attempt, effective_model, worker.objective
        ),
        Some(&dispatch_meta),
    )?;
    ctx.event_sink
        .on_update(&ctx.swarm_id, &ctx.job_id, SwarmStatus::Executing.as_str());

    let outcome = execute_worker_body(
        &ctx,
        &worker,
        &worker_skills,
        worker_llm,
        &upstream_outputs,
        rework_feedback.as_deref(),
    )
    .await;

    if is_swarm_or_job_cancelled(&ctx.storage, &ctx.swarm_id, &ctx.job_id) {
        refresh_worker_tokens_from_db(&ctx, &mut worker)?;
        worker.status = SwarmAgentStatus::Skipped;
        if worker.error.is_none() {
            worker.error = Some("Cancelled".to_string());
        }
        worker.finished_at = Some(Utc::now());
        ctx.storage.upsert_swarm_agent(&worker)?;
        return Ok(None);
    }

    match outcome {
        Ok((summary, artifacts, _tok_in, _tok_out)) => {
            refresh_worker_tokens_from_db(&ctx, &mut worker)?;
            worker.status = SwarmAgentStatus::Completed;
            worker.output_summary = Some(summary.clone());
            for art in artifacts {
                if !worker.artifacts.contains(&art) {
                    worker.artifacts.push(art);
                }
            }
            worker.error = None;
            worker.finished_at = Some(Utc::now());
            ctx.storage.upsert_swarm_agent(&worker)?;

            let result_meta = merge_board_meta(
                json!({
                    "attempt": worker.attempt,
                    "artifacts": worker.artifacts,
                }),
                &SwarmBoardMeta {
                    layer: Some(SwarmBoardLayer::Worker),
                    session_turn: Some(ctx.session_turn),
                    round: Some(ctx.round),
                    wave_index: worker_wave_index,
                    subtask_key: Some(worker.agent_key.clone()),
                    artifact_count: Some(worker.artifacts.len()),
                    ..Default::default()
                },
            );
            ctx.storage.append_swarm_message(
                &ctx.swarm_id,
                &worker.agent_key,
                "orchestrator",
                SwarmMessageKind::Result,
                &summary,
                Some(&result_meta),
            )?;
            ctx.event_sink
                .on_update(&ctx.swarm_id, &ctx.job_id, SwarmStatus::Executing.as_str());

            Ok(None)
        }
        Err(err) => {
            let provider_outage = crate::is_provider_unavailable_error(&err);
            let raw_msg = err.to_string();
            let err_msg = crate::format_actionable_error(&raw_msg);
            refresh_worker_tokens_from_db(&ctx, &mut worker)?;
            worker.status = SwarmAgentStatus::Failed;
            worker.error = Some(err_msg.clone());
            worker.finished_at = Some(Utc::now());
            ctx.storage.upsert_swarm_agent(&worker)?;

            ctx.storage.append_swarm_message(
                &ctx.swarm_id,
                &worker.agent_key,
                "orchestrator",
                SwarmMessageKind::Error,
                &format!("Subagent `{}` thất bại: {err_msg}", worker.agent_key),
                None,
            )?;
            ctx.event_sink
                .on_update(&ctx.swarm_id, &ctx.job_id, SwarmStatus::Executing.as_str());

            if provider_outage {
                Ok(Some(raw_msg))
            } else {
                Ok(None)
            }
        }
    }
}

fn refresh_worker_tokens_from_db(ctx: &WorkerExecContext, worker: &mut SwarmAgentNode) -> Result<()> {
    let agents = ctx.storage.list_swarm_agents(&ctx.swarm_id)?;
    if let Some(live) = agents.iter().find(|a| a.agent_key == worker.agent_key) {
        worker.token_in = live.token_in;
        worker.token_out = live.token_out;
    }
    Ok(())
}

async fn execute_worker_body(
    ctx: &WorkerExecContext,
    worker: &SwarmAgentNode,
    worker_skills: &[SkillDocument],
    worker_llm: Arc<dyn LlmProvider>,
    upstream_outputs: &[(String, String, Vec<String>)],
    rework_feedback: Option<&str>,
) -> Result<(String, Vec<String>, i64, i64)> {
    if worker_llm.model_name().starts_with("scripted") {
        return execute_scripted_worker(ctx, worker, upstream_outputs, rework_feedback).await;
    }

    let worker_supports_vision = ctx
        .model_pool
        .as_ref()
        .map(|p| p.supports_vision(worker_llm.model_name()))
        .unwrap_or_else(|| agent_llm::infer_vision_support(worker_llm.model_name()));
    let effective_vision_llm: Option<Arc<dyn LlmProvider>> = if worker_supports_vision {
        None
    } else {
        ctx.vision_llm
            .clone()
            .or_else(|| ctx.model_pool.as_ref().and_then(|p| p.vision_provider()))
    };

    let business_servers: BTreeSet<String> = ctx
        .app_config
        .mcp
        .servers
        .iter()
        .filter(|(_, c)| c.is_business)
        .map(|(k, _)| k.clone())
        .collect();
    let allowed_read_dirs: Vec<PathBuf> = ctx
        .app_config
        .policy
        .allowed_read_dirs
        .iter()
        .map(PathBuf::from)
        .collect();

    let has_board = worker.servers.iter().any(|s| s == "board");
    let has_research = worker.servers.iter().any(|s| s == "research");
    let mcp_servers: Vec<String> = worker
        .servers
        .iter()
        .filter(|s| {
            s.as_str() != "board"
                && s.as_str() != "research"
                && ctx.app_config.mcp.servers.contains_key(*s)
        })
        .cloned()
        .collect();
    let activate_research = ctx.research_executor.is_some()
        && (has_research
            || crate::research_tools::should_activate_research_tools(
                &worker.servers,
                &mcp_servers,
                &format!("{} {}", worker.objective, ctx.user_prompt),
            ));
    let mut effective_worker_servers = worker.servers.clone();
    if activate_research && !effective_worker_servers.iter().any(|s| s == "research") {
        effective_worker_servers.push("research".to_string());
    }

    // Serialize parallel workers that target the same stateful Craft MCP server
    // so in-memory active-document sessions cannot interleave across workers.
    let _server_guards = acquire_server_locks(ctx, &mcp_servers, &business_servers).await;
    let _pin_guards: Vec<agent_mcp::ServerPinGuard> = mcp_servers
        .iter()
        .map(|s| ctx.mcp.pin_guard(s))
        .collect();

    let dynamic_snapshot: Option<Arc<mcp_router::ToolRegistry>> =
        if ctx.app_config.harness.dynamic_routing_enabled && !mcp_servers.is_empty() {
            ctx.tool_registry_arc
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
                    ctx.tool_registry.as_ref().and_then(|lock| match lock.read() {
                        Ok(guard) if !guard.is_empty() => Some(Arc::new(guard.clone())),
                        Ok(_) => None,
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "tool_registry lock poisoned; swarm worker falling back to legacy toolset"
                            );
                            None
                        }
                    })
                })
        } else {
            None
        };
    let dynamic_subtool_snapshot: Option<Arc<mcp_router::SubtoolIndex>> = ctx
        .subtool_index_arc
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
            ctx.subtool_index.as_ref().and_then(|lock| match lock.read() {
                Ok(guard) if !guard.is_empty() => Some(Arc::new(guard.clone())),
                Ok(_) => None,
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "subtool_index lock poisoned; skipping Tier-2 subtool retrieval in swarm worker"
                    );
                    None
                }
            })
        });

    let server_instrs = ctx.mcp.server_instructions(&mcp_servers).await;
    let mut has_scratch_offload = ctx.paths.scratch_dir.join(&ctx.job_id).exists();

    struct WorkerToolsetSetup {
        policy: PolicyEngine,
        tools: Vec<ToolSpec>,
        unavailable_servers: Vec<(String, String)>,
        dynamic_router: Option<crate::DynamicRouterState>,
    }

    let WorkerToolsetSetup {
        policy,
        mut tools,
        unavailable_servers,
        mut dynamic_router,
    } = if let Some(reg) = dynamic_snapshot {
        let (reg_annotations, reg_destructive) = crate::collect_policy_metadata_from_registry(&reg);
        let policy = PolicyEngine::with_business_servers(
            ctx.app_config.policy.tool_tiers.clone(),
            BTreeMap::new(),
            business_servers.clone(),
        )
        .with_hitl_level(ctx.app_config.policy.hitl_level)
        .with_read_policy(ctx.app_config.policy.allow_external_read, allowed_read_dirs)
        .with_tool_annotations(reg_annotations)
        .with_destructive_tools(reg_destructive);

        let embedder = ctx
            .embedder
            .clone()
            .unwrap_or_else(mcp_router::default_embedder);
        let retriever: Arc<mcp_router::HybridRetriever> = ctx
            .cached_retriever
            .as_ref()
            .and_then(|lock| lock.read().ok().and_then(|g| g.as_ref().cloned()))
            .filter(|r| r.registry().len() == reg.len())
            .unwrap_or_else(|| {
                let built = Arc::new(mcp_router::HybridRetriever::new(
                    Arc::clone(&reg),
                    embedder,
                ));
                if let Some(ref lock) = ctx.cached_retriever
                    && let Ok(mut guard) = lock.write()
                {
                    let needs_store = guard
                        .as_ref()
                        .is_none_or(|existing| existing.registry().len() != reg.len());
                    if needs_store {
                        *guard = Some(Arc::clone(&built));
                    } else if let Some(existing) = guard.as_ref() {
                        return Arc::clone(existing);
                    }
                }
                built
            });
        let sticky =
            mcp_router::StickyToolTracker::new(ctx.app_config.harness.sticky_turn_window.max(1));

        WorkerToolsetSetup {
            policy,
            tools: Vec::new(),
            unavailable_servers: Vec::new(),
            dynamic_router: Some((reg, retriever, sticky)),
        }
    } else {
        let (mut all_mcp_tools, unavailable_servers) = if mcp_servers.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            ctx.mcp.list_all_tools_lenient(&mcp_servers).await
        };
        let annotations = if mcp_servers.is_empty() {
            BTreeMap::new()
        } else {
            ctx.mcp.server_tool_annotations(&mcp_servers).await
        };
        let policy = PolicyEngine::with_business_servers(
            ctx.app_config.policy.tool_tiers.clone(),
            BTreeMap::new(),
            business_servers.clone(),
        )
        .with_hitl_level(ctx.app_config.policy.hitl_level)
        .with_read_policy(ctx.app_config.policy.allow_external_read, allowed_read_dirs)
        .with_tool_annotations(annotations);
        all_mcp_tools.retain(|t| policy.classify(&t.name) != PermissionTier::Disabled);

        let mut board_specs = if has_board {
            builtin::board_tool_specs()
        } else {
            Vec::new()
        };
        board_specs.retain(|t| policy.classify(&t.name) != PermissionTier::Disabled);

        let mut research_specs = if activate_research {
            builtin::research_tool_specs()
        } else {
            Vec::new()
        };
        research_specs.retain(|t| policy.classify(&t.name) != PermissionTier::Disabled);

        let mut file_specs = builtin::file_tool_specs(ctx.app_config.harness.max_file_chunk_bytes);
        file_specs.retain(|t| policy.classify(&t.name) != PermissionTier::Disabled);

        let mut doc_specs = builtin::doc_tool_specs_for_servers(&mcp_servers);
        let extract_spec = builtin::doc_extract_text_tool_spec();
        if !doc_specs.iter().any(|s| s.name == extract_spec.name) {
            doc_specs.insert(0, extract_spec);
        }
        let md_to_docx_spec = builtin::doc_markdown_to_docx_tool_spec();
        if !doc_specs.iter().any(|s| s.name == md_to_docx_spec.name) {
            doc_specs.push(md_to_docx_spec);
        }
        for spec in crate::deliverable_gate::priority_doc_tools_for_intent(
            &format!("{} {}", worker.objective, ctx.user_prompt),
            &worker.servers,
            &mcp_servers,
        ) {
            if !doc_specs.iter().any(|s| s.name == spec.name) {
                doc_specs.push(spec);
            }
        }
        doc_specs.retain(|t| policy.classify(&t.name) != PermissionTier::Disabled);

        let total_cap = ctx
            .app_config
            .harness
            .max_active_tools
            .min(agent_mcp::DEFAULT_MAX_ACTIVE_TOOLS);
        let mcp_cap = total_cap.saturating_sub(
            board_specs.len() + research_specs.len() + file_specs.len() + doc_specs.len(),
        );
        let preferred_tools = preferred_tools_for_worker(worker_skills, &mcp_servers);
        let selection = toolset::select_toolset(all_mcp_tools, &preferred_tools, mcp_cap);
        let mut tools: Vec<ToolSpec> = toolset::prune_tool_schemas(selection.tools);
        for spec in toolset::prune_tool_schemas(
            board_specs
                .into_iter()
                .chain(research_specs)
                .chain(file_specs)
                .chain(doc_specs)
                .collect(),
        ) {
            if tools.len() >= total_cap {
                break;
            }
            tools.push(spec);
        }
        if has_scratch_offload {
            ensure_scratch_tool_present(&mut tools);
        }

        WorkerToolsetSetup {
            policy,
            tools,
            unavailable_servers,
            dynamic_router: None,
        }
    };

    let mut system_prompt = crate::build_artcraft_system_guide_for_servers(
        &ctx.workspace,
        ctx.app_config.policy.allow_external_read,
        &ctx.app_config
            .policy
            .allowed_read_dirs
            .iter()
            .map(PathBuf::from)
            .collect::<Vec<_>>(),
        &effective_worker_servers,
    );
    // Keep messages[0] immutable across turns for KV/prompt caching: write compact
    // static active_tools / playbooks / server instructions once before the loop.
    // Domain-relevant KB slices live in the isolated user brief (never dumping the
    // 6,000-char global KB into every worker's static system prompt prefix).
    crate::refresh_active_tools_block_compact(
        &mut system_prompt,
        if dynamic_router.is_none() { &tools } else { &[] },
        &[],
        &unavailable_servers,
        &server_instrs,
        &effective_worker_servers,
    );
    if dynamic_router.is_none() && ctx.app_config.harness.enable_schema_minification {
        tools = mcp_router::minify_tool_specs(&tools);
    }
    crate::refresh_user_rules_block(&mut system_prompt, &ctx.user_rules, &worker.servers);
    crate::refresh_active_skills_block(&mut system_prompt, worker_skills);

    let expected_outputs_for_turn: Vec<String> = ctx
        .expected_outputs_by_key
        .get(&worker.agent_key)
        .cloned()
        .unwrap_or_default();
    let isolated_prompt = build_isolated_worker_prompt(
        &system_prompt,
        worker,
        Path::new(&ctx.workspace),
        ctx.input_path.as_deref(),
        &ctx.user_prompt,
        &ctx.kb_block,
        &expected_outputs_for_turn,
        upstream_outputs,
        &ctx.expected_outputs_by_key,
        rework_feedback,
    );

    let mut messages = vec![
        Message::system(isolated_prompt.system_prompt),
        Message::user(isolated_prompt.user_prompt),
    ];
    let mut artifacts = Vec::new();
    let mut tok_in = 0i64;
    let mut tok_out = 0i64;
    let mut final_text = String::new();
    let mut tool_errors: Vec<String> = Vec::new();
    let mut unrecovered_save_error: Option<String> = None;
    let mut worker_tainted = false;
    let mut loop_detector = LoopDetector::new(ctx.app_config.harness.loop_repeat_threshold);
    let mut friction_tracker = crate::friction::FrictionTracker::from_messages(&ctx.job_id, &messages);
    let mut retry_budget = crate::tool_retry::ToolRetryBudget::new();
    let mut discovery_guard = crate::guard::DiscoveryLoopGuard::default_turn();
    let preflight = mcp_router::PreflightValidator::new();
    let max_turns = ctx.app_config.harness.max_worker_tool_turns.max(1);
    let mut empty_reply_retries: u8 = 0;
    let mut deliverable_nudge_sent = false;
    let mut worker_qa_retries: usize = 0;
    let mut save_early_nudge_sent = false;
    let mut file_write_counts: HashMap<String, usize> = HashMap::new();
    let mut craft_tracker = crate::craft_session::CraftSessionTracker::new();
    let worker_promised_files =
        crate::deliverable_gate::extract_swarm_step_promised_office_deliverables(
            &expected_outputs_for_turn,
            "",
        )
        .candidate_filenames();
    let allowed_server_set: BTreeSet<String> = mcp_servers
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();

    for turn in 0..max_turns {
        if is_swarm_or_job_cancelled(&ctx.storage, &ctx.swarm_id, &ctx.job_id) {
            return Err(swarm_cancelled_error("worker turn start"));
        }

        if !save_early_nudge_sent
            && max_turns >= 6
            && turn + 4 >= max_turns
            && !expected_outputs_for_turn.is_empty()
            && expected_outputs_for_turn.iter().any(|p| {
                !fs::metadata(Path::new(&ctx.workspace).join(p))
                    .is_ok_and(|m| m.is_file() && m.len() > 0)
            })
        {
            save_early_nudge_sent = true;
            let remaining_turns = max_turns.saturating_sub(turn);
            let report = verify_saved_artifacts(
                Path::new(&ctx.workspace),
                &worker.artifacts,
                &expected_outputs_for_turn,
            );
            let status_note = if report.missing_or_empty_expected.is_empty() {
                expected_outputs_for_turn.join(", ")
            } else {
                report.missing_or_empty_expected.join(", ")
            };
            messages.push(Message::user(format!(
                "[System Budget Reminder - SAVE-EARLY WARNING] Only {remaining_turns} tool turn(s) remain before worker turn limit. Missing or 0-byte expected deliverable(s): {status_note}. Stop gathering or exploring and IMMEDIATELY save valid non-empty file(s) to `{}` right now.",
                ctx.workspace
            )));
        }

        if let Some((ref reg, ref retriever, ref mut sticky)) = dynamic_router {
            if turn > 0 {
                sticky.advance_turn();
            }
            let dynamic_cap = crate::clamped_dynamic_tool_limit(&ctx.app_config.harness);
            let turn_query = build_worker_turn_query(worker, ctx, &messages);
            let domain_hints = worker_domain_hints(&turn_query, &mcp_servers);
            let primary_domain_hint = if domain_hints.len() == 1 {
                Some(domain_hints[0])
            } else {
                None
            };

            let hybrid_sel = crate::hybrid_dispatch::select_turn_tools_hybrid(
                &ctx.storage,
                reg,
                retriever,
                sticky,
                &turn_query,
                &domain_hints,
                &mcp_servers,
                dynamic_cap,
                ctx.app_config.harness.enable_schema_minification,
                None,
            )?;
            let sel = hybrid_sel.selection;

            let unlocked_escape_hatch: BTreeSet<String> = sticky
                .unlocked_escape_hatch_servers()
                .iter()
                .map(|s| s.to_ascii_lowercase())
                .collect();
            let mut selected = sel.tools;
            selected.retain(|t| {
                if policy.classify(&t.name) == PermissionTier::Disabled {
                    return false;
                }
                if mcp_router::is_meta_tool(&t.name) || crate::is_builtin_tool(&t.name) {
                    return true;
                }
                if let Some((srv, _)) = t.name.split_once("__") {
                    let srv_lower = srv.to_ascii_lowercase();
                    if !allowed_server_set.contains(&srv_lower) {
                        return false;
                    }
                    if crate::is_office_escape_hatch_server(&srv_lower)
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

            let protected_prefix = (sel.meta_tool_count + sel.sticky_count).min(selected.len());
            inject_worker_dynamic_builtins(
                &mut selected,
                &policy,
                &worker.servers,
                &mcp_servers,
                &unlocked_escape_hatch,
                &turn_query,
                has_board,
                activate_research,
                has_scratch_offload,
                ctx.app_config.harness.max_file_chunk_bytes,
                dynamic_cap,
                protected_prefix,
                sel.meta_tool_count,
            );
            selected.truncate(dynamic_cap);

            let subtool_servers: Vec<String> = mcp_servers
                .iter()
                .filter(|s| {
                    !crate::is_office_escape_hatch_server(s)
                        || unlocked_escape_hatch.contains(&s.to_ascii_lowercase())
                })
                .cloned()
                .collect();
            let mut subtool_hits = if !subtool_servers.is_empty()
                && let Some(ref sub_idx) = dynamic_subtool_snapshot
            {
                sub_idx.search(
                    &turn_query,
                    &mcp_router::SubtoolSearchOptions {
                        top_k: 6,
                        domain: primary_domain_hint,
                        domains: domain_hints.clone(),
                        subdomain: None,
                        servers: subtool_servers,
                        strict_domain_filter: !domain_hints.is_empty(),
                        include_destructive: true,
                    },
                )
            } else {
                Vec::new()
            };
            subtool_hits.retain(|h| {
                !crate::is_office_escape_hatch_server(&h.server_id)
                    || unlocked_escape_hatch.contains(&h.server_id.to_ascii_lowercase())
            });
            let subtools_block = mcp_router::format_relevant_subtools_block(&subtool_hits, 1_200);

            let pinned_unminified_names: HashSet<String> = selected
                .iter()
                .filter(|t| sticky.is_pinned_unminified(&t.name))
                .map(|t| t.name.clone())
                .collect();
            tools = if ctx.app_config.harness.enable_schema_minification {
                let minified = mcp_router::minify_tool_specs(&selected);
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

            // Keep messages[0] immutable across turns for KV/prompt caching.
            // Attach per-turn <relevant_subtools> as an ephemeral trailing context note.
            messages.retain(|m| !crate::is_ephemeral_turn_context(m));
            if !subtools_block.is_empty() {
                messages.push(Message::user(format!(
                    "[Turn Context]\n{subtools_block}"
                )));
            }
        }

        if is_swarm_or_job_cancelled(&ctx.storage, &ctx.swarm_id, &ctx.job_id) {
        return Err(swarm_cancelled_error("before worker finalization"));
    }

    if craft_tracker.has_dirty_handles() {
            let est_before = context::estimate_messages_tokens(&messages)
                + context::estimate_tools_tokens(&tools);
            let compact_budget = ((ctx.app_config.harness.context_window_tokens.max(1) as f64)
                * context::effective_compact_trigger_ratio(
                    ctx.app_config.harness.compact_trigger_ratio,
                )) as usize;
            if est_before >= compact_budget {
                let flushed = crate::flush_dirty_craft_handles(
                    &mut craft_tracker,
                    &ctx.storage,
                    &ctx.mcp,
                    &ctx.hybrid_executor,
                    ctx.research_executor.as_deref(),
                    &ctx.paths.scratch_dir,
                    &ctx.paths.traces_dir,
                    Path::new(&ctx.workspace),
                    &ctx.job_id,
                    ctx.app_config.harness.max_file_chunk_bytes,
                    &worker_promised_files,
                    "worker_pre_compaction",
                )
                .await;
                for p in flushed {
                    let s = p.to_string_lossy().to_string();
                    if !artifacts.contains(&s) {
                        artifacts.push(s);
                    }
                }
            }
        }
        prepare_worker_llm_turn(ctx, &worker.agent_key, &mut messages, &mut tools, true)?;
        const MAX_WORKER_OVERFLOW_RETRIES: u8 = 2;
        let mut overflow_attempt: u8 = 0;
        let (resp, vision_warning, finish_reason) = loop {
            let chat_res = match await_unless_cancelled(
                &ctx.storage,
                &ctx.swarm_id,
                &ctx.job_id,
                crate::chat_with_image_fallback_with_meta(
                    worker_llm.as_ref(),
                    effective_vision_llm.as_deref(),
                    &mut messages,
                    &tools,
                    Path::new(&ctx.workspace),
                ),
            )
            .await
            {
                Ok(res) => res,
                Err(()) => return Err(swarm_cancelled_error("worker LLM call")),
            };
            match chat_res {
                Ok(ok) => break ok,
                Err(err)
                    if agent_llm::is_context_length_error(&err)
                        && overflow_attempt < MAX_WORKER_OVERFLOW_RETRIES =>
                {
                    overflow_attempt += 1;
                    if is_swarm_or_job_cancelled(&ctx.storage, &ctx.swarm_id, &ctx.job_id) {
        return Err(swarm_cancelled_error("before worker finalization"));
    }

    if craft_tracker.has_dirty_handles() {
                        let flushed = crate::flush_dirty_craft_handles(
                            &mut craft_tracker,
                            &ctx.storage,
                            &ctx.mcp,
                            &ctx.hybrid_executor,
                            ctx.research_executor.as_deref(),
                            &ctx.paths.scratch_dir,
                            &ctx.paths.traces_dir,
                            Path::new(&ctx.workspace),
                            &ctx.job_id,
                            ctx.app_config.harness.max_file_chunk_bytes,
                            &worker_promised_files,
                            "worker_emergency_overflow_compaction",
                        )
                        .await;
                        for p in flushed {
                            let s = p.to_string_lossy().to_string();
                            if !artifacts.contains(&s) {
                                artifacts.push(s);
                            }
                        }
                    }
                    let report = ContextManager::new(
                        &ctx.app_config.harness,
                        &ctx.paths.scratch_dir,
                        &ctx.job_id,
                        &worker.agent_key,
                    )
                    .emergency_compact(&mut messages, &mut tools, true, overflow_attempt);
                    ensure_scratch_tool_present(&mut tools);
                    let _ = append_trace(
                        &ctx.paths.traces_dir,
                        &ctx.job_id,
                        "context_overflow_recovered",
                        json!({
                            "agent_key": worker.agent_key,
                            "attempt": overflow_attempt,
                            "before_tokens": report.before_tokens,
                            "after_tokens": report.after_tokens,
                            "tools_remaining": tools.len(),
                            "error": err.to_string(),
                        }),
                    );
                }
                Err(err) => return Err(err.into()),
            }
        };
        if let Some(ref warn_msg) = vision_warning {
            let _ = ctx.storage.append_swarm_message(
                &ctx.swarm_id,
                &worker.agent_key,
                "orchestrator",
                SwarmMessageKind::Error,
                warn_msg,
                Some(&json!({ "kind": "vision_unsupported" })),
            );
            let _ = append_trace(
                &ctx.paths.traces_dir,
                &ctx.job_id,
                "vision_unsupported_warning",
                json!({
                    "agent_key": worker.agent_key,
                    "model": worker_llm.model_name(),
                    "warning": warn_msg,
                }),
            );
        }

        let (d_in, d_out) =
            record_worker_tokens_slices(ctx, &worker.agent_key, &messages, &tools, &resp)?;
        messages.retain(|m| !crate::is_ephemeral_turn_context(m));
        tok_in += d_in;
        tok_out += d_out;

        if is_swarm_or_job_cancelled(&ctx.storage, &ctx.swarm_id, &ctx.job_id) {
            return Err(swarm_cancelled_error("after worker LLM call"));
        }

        if resp.tool_calls.is_empty() {
            let thinking_saturated = agent_llm::is_thinking_saturated_with_reason(
                &resp,
                worker_llm.max_output_tokens(),
                finish_reason.as_deref(),
            );
            if resp.content.trim().is_empty()
                && empty_reply_retries < 2
                && turn + 1 < max_turns
            {
                empty_reply_retries += 1;
                if thinking_saturated {
                    messages.push(Message::user(
                        "Thinking budget exhausted before producing output. Stop reasoning immediately, skip step-by-step CoT, and emit the exact tool call or concise final answer (<150 words) now.",
                    ));
                } else {
                    messages.push(Message::user(
                        "Your previous response was empty (no text and no tool calls). Continue executing your task now by calling the required tools or saving your output files, then summarize.",
                    ));
                }
                continue;
            }

            final_text = resp.content.clone();
            messages.push(Message::assistant(
                resp.content.clone(),
                resp.tool_calls.clone(),
            ));

            if is_swarm_or_job_cancelled(&ctx.storage, &ctx.swarm_id, &ctx.job_id) {
        return Err(swarm_cancelled_error("before worker finalization"));
    }

    if craft_tracker.has_dirty_handles() {
                let mut promised_now = worker_promised_files.clone();
                for claimed in
                    crate::deliverable_gate::extract_claimed_office_filenames(&final_text)
                {
                    if !promised_now
                        .iter()
                        .any(|e| e.eq_ignore_ascii_case(&claimed))
                    {
                        promised_now.push(claimed);
                    }
                }
                let flushed = crate::flush_dirty_craft_handles(
                    &mut craft_tracker,
                    &ctx.storage,
                    &ctx.mcp,
                    &ctx.hybrid_executor,
                    ctx.research_executor.as_deref(),
                    &ctx.paths.scratch_dir,
                    &ctx.paths.traces_dir,
                    Path::new(&ctx.workspace),
                    &ctx.job_id,
                    ctx.app_config.harness.max_file_chunk_bytes,
                    &promised_now,
                    "worker_pre_completion_autosave",
                )
                .await;
                for p in flushed {
                    let s = p.to_string_lossy().to_string();
                    if !artifacts.contains(&s) {
                        artifacts.push(s);
                    }
                }
            }

            let expected_outputs = ctx
                .expected_outputs_by_key
                .get(&worker.agent_key)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            if !expected_outputs.is_empty()
                && artifacts.is_empty()
                && !deliverable_nudge_sent
                && turn + 1 < max_turns
            {
                let expected_on_disk = expected_outputs.iter().any(|exp| {
                    let trimmed = exp.trim();
                    !trimmed.is_empty()
                        && std::fs::metadata(Path::new(&ctx.workspace).join(trimmed))
                            .is_ok_and(|m| m.is_file() && m.len() > 0)
                });
                if !expected_on_disk {
                    deliverable_nudge_sent = true;
                    messages.push(Message::user(format!(
                        "You have not created any required deliverable files yet. Before concluding, write and save the expected output file(s) inside `{}`: {}.",
                        ctx.workspace,
                        expected_outputs.join(", ")
                    )));
                    continue;
                }
            }

            let step_gate_issues = crate::deliverable_gate::evaluate_swarm_step_deliverable_gate(
                Path::new(&ctx.workspace),
                &artifacts,
                expected_outputs,
                &final_text,
            );
            if !step_gate_issues.is_empty()
                && !tools.is_empty()
                && worker_qa_retries < ctx.app_config.harness.max_verify_retries
                && turn + 1 < max_turns
            {
                worker_qa_retries += 1;
                let details: Vec<String> = step_gate_issues
                    .iter()
                    .map(|i| format!("- {}: {}", i.file_path, i.message))
                    .collect();
                messages.push(Message::user(format!(
                    "[Deliverable QA Gate] Cannot complete step yet — fix the following deliverable/format QA issues before concluding:\n{}",
                    details.join("\n")
                )));
                continue;
            }

            break;
        }

        final_text = resp.content.clone();
        messages.push(Message::assistant(
            resp.content.clone(),
            resp.tool_calls.clone(),
        ));

        // Batch Preflight Gate *before* parallel ReadOnly prefetch or any side effects.
        if ctx.app_config.harness.enable_preflight_validation && dynamic_router.is_some() {
            let mut rewind_trigger: Option<(
                String,
                Value,
                crate::tool_retry::WrongToolKind,
                String,
                Vec<String>,
                Vec<String>,
            )> = None;
            for tc in &resp.tool_calls {
                let cand_schema = crate::resolve_tool_schema(
                    &tc.name,
                    dynamic_router.as_ref().map(|(r, _, _)| r.as_ref()),
                    &HashMap::new(),
                    &tools,
                )
                .or_else(|| {
                    ctx.tool_registry
                        .as_ref()
                        .and_then(|l| l.read().ok())
                        .and_then(|g| g.parse_input_schema(&tc.name).ok())
                });
                let verdict = crate::tool_retry::classify_preflight_call(
                    &tc.name,
                    &tc.arguments,
                    &tools,
                    &mcp_servers,
                    false,
                    cand_schema.as_ref(),
                    &preflight,
                    dynamic_router.as_ref().map(|(r, _, _)| r.as_ref()),
                    dynamic_router.as_ref().map(|(_, _, st)| st),
                    dynamic_subtool_snapshot.as_deref(),
                );
                if let crate::tool_retry::ToolCallVerdict::RetryRewind {
                    kind,
                    reason,
                    suggested_tools,
                    pin_unminified,
                } = verdict
                    && retry_budget.can_rewind(&tc.name)
                {
                    rewind_trigger = Some((
                        tc.name.clone(),
                        tc.arguments.clone(),
                        kind,
                        reason,
                        suggested_tools,
                        pin_unminified,
                    ));
                    break;
                }
            }
            if let Some((bad_tool, bad_args, kind, reason, mut suggested, pin_unminified)) =
                rewind_trigger
            {
                retry_budget.record_rewind(&bad_tool);
                if messages
                    .last()
                    .is_some_and(|m| m.role == MessageRole::Assistant)
                {
                    messages.pop();
                }
                let extra_unlocks = crate::tool_retry::compute_reroute_unlocks(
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
                messages.retain(|m| !crate::is_ephemeral_tool_retry_nudge(m));
                messages.push(Message::user(crate::tool_retry::build_retry_nudge(
                    &bad_tool,
                    kind,
                    &reason,
                    &suggested,
                )));
                let _ = append_trace(
                    &ctx.paths.traces_dir,
                    &ctx.job_id,
                    "worker_tool_preflight_rewind",
                    json!({
                        "agent_key": worker.agent_key,
                        "tool": bad_tool,
                        "kind": format!("{kind:?}"),
                        "reason": reason,
                        "suggested_tools": suggested,
                    }),
                );
                continue;
            }
        }
        retry_budget.begin_new_turn();

        let mut prefetched_ro_results: HashMap<
            usize,
            agent_mcp::Result<agent_mcp::McpCallResult>,
        > = HashMap::new();
        for (call_idx, tc) in resp.tool_calls.iter().enumerate() {
            if is_swarm_or_job_cancelled(&ctx.storage, &ctx.swarm_id, &ctx.job_id) {
                return Err(swarm_cancelled_error("before worker tool call"));
            }
            // Concurrently execute maximal runs of >=2 consecutive read-only, non-discovery,
            // non-state-mutating tool calls starting at call_idx (preserving causality & order).
            if !prefetched_ro_results.contains_key(&call_idx)
                && resp.tool_calls.len() > call_idx + 1
            {
                let mut batch: Vec<(usize, String, Value)> = Vec::new();
                for (j, cand) in resp.tool_calls.iter().enumerate().skip(call_idx) {
                    if mcp_router::is_meta_tool(&cand.name)
                        || cand.name.starts_with("board__")
                        || cand.name.starts_with("checkpoint__")
                        || context::unwrap_discovery_tool_call(&cand.name, &cand.arguments)
                            .is_some()
                    {
                        break;
                    }
                    if ctx.app_config.harness.enable_preflight_validation {
                        let cand_schema = crate::resolve_tool_schema(
                            &cand.name,
                            dynamic_router.as_ref().map(|(r, _, _)| r.as_ref()),
                            &HashMap::new(),
                            &tools,
                        )
                        .or_else(|| {
                            ctx.tool_registry
                                .as_ref()
                                .and_then(|l| l.read().ok())
                                .and_then(|g| g.parse_input_schema(&cand.name).ok())
                        });
                        if let Some(ref schema) = cand_schema
                            && !matches!(
                                preflight.validate(&cand.name, schema, &cand.arguments),
                                Ok(mcp_router::ValidationOutcome::Valid)
                            )
                        {
                            break;
                        }
                    }
                    let Ok((PolicyDecision::Allow, norm_args)) = policy.evaluate(
                        &cand.name,
                        &cand.arguments,
                        Path::new(&ctx.workspace),
                        ctx.input_path.as_deref().map(Path::new),
                        worker_tainted,
                    ) else {
                        break;
                    };
                    if policy.classify_with_args(&cand.name, &norm_args)
                        != PermissionTier::ReadOnly
                    {
                        break;
                    }
                    batch.push((j, cand.name.clone(), norm_args));
                }
                if batch.len() >= 2 {
                    let storage_ref = &ctx.storage;
                    let mcp_ref = &ctx.mcp;
                    let hybrid_ref = &ctx.hybrid_executor;
                    let research_ref = ctx.research_executor.as_deref();
                    let scratch_ref = &ctx.paths.scratch_dir;
                    let ws_path = Path::new(&ctx.workspace);
                    let job_id_ref = ctx.job_id.as_str();
                    let max_chunk = ctx.app_config.harness.max_file_chunk_bytes;
                    let futs = batch.into_iter().map(|(idx, name, args)| async move {
                        let res = dispatch_tool_call(
                            storage_ref,
                            mcp_ref,
                            hybrid_ref,
                            research_ref,
                            scratch_ref,
                            Some(ws_path),
                            job_id_ref,
                            max_chunk,
                            &name,
                            &args,
                            true,
                        )
                        .await;
                        (idx, res)
                    });
                    let prefetched = match await_unless_cancelled(
                        &ctx.storage,
                        &ctx.swarm_id,
                        &ctx.job_id,
                        futures::future::join_all(futs),
                    )
                    .await
                    {
                        Ok(res) => res,
                        Err(()) => {
                            return Err(swarm_cancelled_error("worker read-only tool batch"));
                        }
                    };
                    for (idx, res) in prefetched {
                        prefetched_ro_results.insert(idx, res);
                    }
                }
            }
            if mcp_router::is_meta_tool(&tc.name) {
                let tool_schema = crate::resolve_tool_schema(
                    &tc.name,
                    dynamic_router.as_ref().map(|(r, _, _)| r.as_ref()),
                    &HashMap::new(),
                    &tools,
                );
                if ctx.app_config.harness.enable_preflight_validation
                    && let Some(ref schema) = tool_schema
                    && let Ok(mcp_router::ValidationOutcome::Invalid(fb)) =
                        preflight.validate(&tc.name, schema, &tc.arguments)
                {
                    let err_msg = crate::schema_assist::format_enriched_preflight_error(
                        &tc.name,
                        &tc.arguments,
                        &fb,
                        schema,
                        dynamic_subtool_snapshot.as_deref(),
                    );
                    tool_errors.push(format!("{}: {err_msg}", tc.name));
                    messages.push(Message::tool_result(&tc.name, tc.id.clone(), err_msg));
                    if let LoopAction::Fail(reason) =
                        loop_detector.record_with_tier(&tc.name, &tc.arguments, true, false)
                    {
                        return Err(HarnessError::Io(std::io::Error::other(reason)));
                    }
                    continue;
                }

                let (meta_res_text, is_err, unlocked_tools) =
                    if let Some((_, ref retriever, ref mut sticky)) = dynamic_router {
                        match mcp_router::meta_tools::execute_meta_tool_with_subtools_for_servers(
                            &tc.name,
                            &tc.arguments,
                            retriever,
                            dynamic_subtool_snapshot.as_deref(),
                            Some(mcp_servers.as_slice()),
                            sticky,
                        ) {
                            Ok(out) => {
                                let unlocked = out.unlocked_tools.clone();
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
                if tc.name != mcp_router::META_TOOL_UNLOCK_RAW {
                    friction_tracker.record_discovery_meta_tool(
                        &tc.name,
                        &tc.arguments,
                        &unlocked_tools,
                        is_err,
                    );
                }
                if tc.name == mcp_router::META_TOOL_UNLOCK_RAW && !is_err {
                    let _ = append_trace(
                        &ctx.paths.traces_dir,
                        &ctx.job_id,
                        "raw_escape_hatch_unlocked",
                        json!({
                            "agent_key": worker.agent_key,
                            "domain": tc.arguments.get("domain").and_then(|v| v.as_str()).unwrap_or(""),
                            "reason": tc.arguments.get("reason").and_then(|v| v.as_str()).unwrap_or(""),
                            "unlocked_tools": unlocked_tools,
                        }),
                    );
                }
                let args_preview = context::truncate_for_prompt(&tc.arguments.to_string(), 512);
                let _ = ctx.storage.append_swarm_message(
                    &ctx.swarm_id,
                    &worker.agent_key,
                    "orchestrator",
                    SwarmMessageKind::ToolCall,
                    &format!("Gọi meta-tool `{}`", tc.name),
                    Some(&json!({ "tool": tc.name, "argsPreview": args_preview })),
                );
                if is_err {
                    tool_errors.push(format!("{}: {meta_res_text}", tc.name));
                }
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
                if let LoopAction::Fail(reason) = loop_action {
                    return Err(HarnessError::Io(std::io::Error::other(reason)));
                }
                continue;
            }

            let normal_tool_schema = crate::resolve_tool_schema(
                &tc.name,
                dynamic_router.as_ref().map(|(r, _, _)| r.as_ref()),
                &HashMap::new(),
                &tools,
            )
            .or_else(|| {
                ctx.tool_registry
                    .as_ref()
                    .and_then(|l| l.read().ok())
                    .and_then(|g| g.parse_input_schema(&tc.name).ok())
            });
            if ctx.app_config.harness.enable_preflight_validation
                && policy.classify_with_args(&tc.name, &tc.arguments) != PermissionTier::Disabled
                && let Some(ref schema) = normal_tool_schema
                && let Ok(mcp_router::ValidationOutcome::Invalid(fb)) =
                    preflight.validate(&tc.name, schema, &tc.arguments)
            {
                let err_msg = crate::schema_assist::format_enriched_preflight_error(
                    &tc.name,
                    &tc.arguments,
                    &fb,
                    schema,
                    dynamic_subtool_snapshot.as_deref(),
                );
                tool_errors.push(format!("{}: {err_msg}", tc.name));
                messages.push(Message::tool_result(&tc.name, tc.id.clone(), err_msg));
                if let LoopAction::Fail(reason) =
                    loop_detector.record_with_tier(&tc.name, &tc.arguments, true, false)
                {
                    return Err(HarnessError::Io(std::io::Error::other(reason)));
                }
                continue;
            }

            let eval = if tc.name == "scratch__read_chunk"
                || tc.name == "read_temp_slice"
                || tc.name == "board__post_update"
            {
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
                    Path::new(&ctx.workspace),
                    ctx.input_path.as_deref().map(Path::new),
                    worker_tainted,
                )
            };

            let (normalized_args, snapshot_paths) = match eval {
                Err(sandbox_err) => {
                    let msg = format!("ERROR: {sandbox_err}");
                    tool_errors.push(format!("{}: {sandbox_err}", tc.name));
                    if is_save_or_export_tool(&tc.name) {
                        unrecovered_save_error = Some(msg.clone());
                    }
                    messages.push(Message::tool_result(&tc.name, tc.id.clone(), msg));
                    if let LoopAction::Fail(reason) =
                        loop_detector.record_with_tier(&tc.name, &tc.arguments, true, false)
                    {
                        return Err(HarnessError::Io(std::io::Error::other(reason)));
                    }
                    continue;
                }
                Ok((PolicyDecision::Denied { reason }, _)) => {
                    let msg = format!("ERROR: {reason}");
                    tool_errors.push(format!("{}: {reason}", tc.name));
                    if is_save_or_export_tool(&tc.name) {
                        unrecovered_save_error = Some(msg.clone());
                    }
                    messages.push(Message::tool_result(&tc.name, tc.id.clone(), msg));
                    if let LoopAction::Fail(reason) =
                        loop_detector.record_with_tier(&tc.name, &tc.arguments, true, false)
                    {
                        return Err(HarnessError::Io(std::io::Error::other(reason)));
                    }
                    continue;
                }
                Ok((PolicyDecision::RequireApproval { reason, .. }, _)) => {
                    messages.push(Message::tool_result(
                        &tc.name,
                        tc.id.clone(),
                        format!(
                            "DEFERRED: {reason}. Write a draft file inside `{}` instead.",
                            ctx.workspace
                        ),
                    ));
                    continue;
                }
                Ok((PolicyDecision::SnapshotThenAllow { paths }, norm_args)) => {
                    for p in &paths {
                        if !p.is_dir() {
                            ctx.storage.snapshot_file(&ctx.job_id, p)?;
                        }
                    }
                    (norm_args, paths)
                }
                Ok((PolicyDecision::Allow, norm_args)) => (norm_args, Vec::new()),
            };

            if let Err(guard_err) = discovery_guard.check_and_record(&tc.name, &normalized_args) {
                let msg = format!("ERROR: {guard_err}");
                tool_errors.push(format!("{}: {guard_err}", tc.name));
                messages.push(Message::tool_result(&tc.name, tc.id.clone(), msg));
                if let LoopAction::Fail(reason) =
                    loop_detector.record_with_tier(&tc.name, &normalized_args, true, false)
                {
                    return Err(HarnessError::Io(std::io::Error::other(reason)));
                }
                continue;
            }

            let swarm_is_read_only =
                policy.classify_with_args(&tc.name, &normalized_args) == PermissionTier::ReadOnly;
            let call_res = if tc.name == "board__post_update" {
                let wave_idx = ctx.wave_index_by_key.get(&worker.agent_key).copied();
                match builtin::execute_board_update_tool(
                    &ctx.storage,
                    &ctx.swarm_id,
                    &worker.agent_key,
                    ctx.round,
                    wave_idx,
                    &normalized_args,
                ) {
                    Ok(text) => Ok(agent_mcp::McpCallResult {
                        text,
                        structured: None,
                        is_error: false,
                        images: Vec::new(),
                    }),
                    Err(msg) => Ok(agent_mcp::McpCallResult {
                        text: msg,
                        structured: None,
                        is_error: true,
                        images: Vec::new(),
                    }),
                }
            } else if let Some(prefetched) = prefetched_ro_results.remove(&call_idx) {
                prefetched
            } else {
                match await_unless_cancelled(
                    &ctx.storage,
                    &ctx.swarm_id,
                    &ctx.job_id,
                    dispatch_tool_call(
                        &ctx.storage,
                        &ctx.mcp,
                        &ctx.hybrid_executor,
                        ctx.research_executor.as_deref(),
                        &ctx.paths.scratch_dir,
                        Some(Path::new(&ctx.workspace)),
                        &ctx.job_id,
                        ctx.app_config.harness.max_file_chunk_bytes,
                        &tc.name,
                        &normalized_args,
                        swarm_is_read_only,
                    ),
                )
                .await
                {
                    Ok(res) => res,
                    Err(()) => return Err(swarm_cancelled_error("worker tool call")),
                }
            };

            if is_swarm_or_job_cancelled(&ctx.storage, &ctx.swarm_id, &ctx.job_id) {
                return Err(swarm_cancelled_error("after worker tool call"));
            }

            let args_preview = context::truncate_for_prompt(&normalized_args.to_string(), 512);
            let _ = ctx.storage.append_swarm_message(
                &ctx.swarm_id,
                &worker.agent_key,
                "orchestrator",
                SwarmMessageKind::ToolCall,
                &format!("Gọi công cụ `{}`", tc.name),
                Some(&json!({ "tool": tc.name, "argsPreview": args_preview })),
            );

            match call_res {
                Ok(mut res) => {
                    crate::promote_batch_failure_if_needed(&tc.name, &mut res);
                    if res.is_error {
                        if !crate::is_builtin_tool(&tc.name) {
                            res.text = crate::schema_assist::format_enriched_mcp_error(
                                &tc.name,
                                &normalized_args,
                                &res.text,
                                normal_tool_schema.as_ref(),
                                &tools,
                                dynamic_router.as_ref().map(|(r, _, _)| r.as_ref()),
                                dynamic_subtool_snapshot.as_deref(),
                            );
                        }
                        let summary = format!("{}: {}", tc.name, res.text);
                        tool_errors.push(summary.clone());
                        if is_save_or_export_tool(&tc.name) {
                            unrecovered_save_error = Some(summary);
                        }
                    } else {
                        if is_save_or_export_tool(&tc.name) {
                            unrecovered_save_error = None;
                        }
                        craft_tracker.record_tool_success(
                            &tc.name,
                            &normalized_args,
                            &res.text,
                            swarm_is_read_only,
                            Path::new(&ctx.workspace),
                        );
                        if let Some((_, _, ref mut sticky)) = dynamic_router {
                            sticky.record_used(&tc.name);
                        }
                        for p in &snapshot_paths {
                            if p.is_file() {
                                let p_str = p.to_string_lossy().to_string();
                                if !artifacts.contains(&p_str) {
                                    artifacts.push(p_str);
                                }
                            }
                        }
                        collect_written_artifacts(
                            &tc.name,
                            &normalized_args,
                            res.structured.as_ref(),
                            Path::new(&ctx.workspace),
                            &mut artifacts,
                        );
                    }
                    let processed = process_tool_success_scoped(
                        &ToolOutputCtx {
                            scratch_dir: &ctx.paths.scratch_dir,
                            job_id: &ctx.job_id,
                            max_tool_result_bytes: ctx.app_config.harness.max_tool_result_bytes,
                            business_servers: &business_servers,
                        },
                        &format!("worker_{}_t{}_c{}", worker.agent_key, turn, call_idx),
                        &tc.name,
                        &normalized_args,
                        &res,
                        ctx.app_config.harness.max_tool_result_tokens,
                        &worker.objective,
                        dynamic_subtool_snapshot.as_deref(),
                    )?;
                    if processed.offloaded {
                        has_scratch_offload = true;
                        if dynamic_router.is_none() {
                            ensure_scratch_tool_present(&mut tools);
                        }
                    }
                    if processed.tainted {
                        worker_tainted = true;
                        let _ = append_trace(
                            &ctx.paths.traces_dir,
                            &ctx.job_id,
                            "taint_marked",
                            json!({ "agent_key": worker.agent_key, "turn": turn, "tool": tc.name }),
                        );
                    }
                    let mut result_for_llm = processed.text;
                    if !res.is_error && tc.name == "file__write_text" {
                        let content_len = normalized_args
                            .get("content")
                            .and_then(|v| v.as_str())
                            .map(str::len)
                            .unwrap_or(0);
                        let write_path = normalized_args
                            .get("path")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string();
                        if !write_path.is_empty() && content_len >= 8_192 {
                            let count = file_write_counts
                                .entry(write_path.clone())
                                .and_modify(|c| *c += 1)
                                .or_insert(1);
                            if *count >= 2 {
                                result_for_llm.push_str(&format!(
                                    "\n\n[System Hint: `{write_path}` has been overwritten {count} times ({content_len} bytes). Avoid reading only offset 0 and rewriting the entire file after compaction; inspect the tail offset or use targeted edits/appends instead.]"
                                ));
                            }
                        }
                    }
                    if !res.is_error
                        && let Some(reminder) = craft_tracker.take_save_early_reminder(
                            Path::new(&ctx.workspace),
                            &worker_promised_files,
                        )
                    {
                        result_for_llm.push_str(&format!("\n\n{reminder}"));
                    }
                    let attached_images = crate::route_tool_images(
                        &mut result_for_llm,
                        &res.images,
                        &tc.name,
                        Path::new(&ctx.workspace),
                        effective_vision_llm.as_deref(),
                        worker_llm.model_name(),
                        &worker.objective,
                    )
                    .await;
                    let is_ro = policy.classify_with_args(&tc.name, &normalized_args)
                        == PermissionTier::ReadOnly;
                    let loop_action = loop_detector.record_with_tier(
                        &tc.name,
                        &normalized_args,
                        res.is_error,
                        is_ro,
                    );
                    if let LoopAction::Warn(ref warn_msg) = loop_action {
                        result_for_llm.push_str(&format!("\n\n[System Warning: {warn_msg}]"));
                    }
                    if res.is_error {
                        friction_tracker.record_execution_failure(&tc.name, &res.text);
                    } else {
                        let in_registry = dynamic_router
                            .as_ref()
                            .is_some_and(|(reg, _, _)| reg.index_of(&tc.name).is_some());
                        let _ = friction_tracker.on_tool_success(&tc.name, in_registry);
                    }
                    let mut post_call_loop_action: Option<LoopAction> = None;
                    if let crate::tool_retry::ToolCallVerdict::ContinueWithHint {
                        kind,
                        hint,
                        suggested_tools,
                    } = crate::tool_retry::classify_post_call_result(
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
                        if kind == crate::tool_retry::WrongToolKind::SemanticEmptyOrWrongTool {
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
                    let mut tool_msg = Message::tool_result(&tc.name, tc.id.clone(), result_for_llm);
                    if !attached_images.is_empty() {
                        tool_msg.images = attached_images;
                    }
                    messages.push(tool_msg);

                    if let LoopAction::Fail(reason) = loop_action {
                        return Err(HarnessError::Io(std::io::Error::other(reason)));
                    }
                }
                Err(err) => {
                    let raw_err = format!("MCP call failed: {err}");
                    let err_str = crate::schema_assist::format_enriched_mcp_error(
                        &tc.name,
                        &normalized_args,
                        &raw_err,
                        normal_tool_schema.as_ref(),
                        &tools,
                        dynamic_router.as_ref().map(|(r, _, _)| r.as_ref()),
                        dynamic_subtool_snapshot.as_deref(),
                    );
                    tool_errors.push(format!("{}: {err_str}", tc.name));
                    if is_save_or_export_tool(&tc.name) {
                        unrecovered_save_error = Some(format!("{}: {err_str}", tc.name));
                    }
                    messages.push(Message::tool_result(&tc.name, tc.id.clone(), err_str));
                    if let LoopAction::Fail(reason) = loop_detector.record_with_tier(
                        &tc.name,
                        &normalized_args,
                        true,
                        false,
                    ) {
                        return Err(HarnessError::Io(std::io::Error::other(reason)));
                    }
                }
            }
        }
    }

    if is_swarm_or_job_cancelled(&ctx.storage, &ctx.swarm_id, &ctx.job_id) {
        return Err(swarm_cancelled_error("before worker finalization"));
    }

    if craft_tracker.has_dirty_handles() {
        let flushed = crate::flush_dirty_craft_handles(
            &mut craft_tracker,
            &ctx.storage,
            &ctx.mcp,
            &ctx.hybrid_executor,
            ctx.research_executor.as_deref(),
            &ctx.paths.scratch_dir,
            &ctx.paths.traces_dir,
            Path::new(&ctx.workspace),
            &ctx.job_id,
            ctx.app_config.harness.max_file_chunk_bytes,
            &worker_promised_files,
            "worker_turn_limit_autosave",
        )
        .await;
        for p in flushed {
            let s = p.to_string_lossy().to_string();
            if !artifacts.contains(&s) {
                artifacts.push(s);
            }
        }
    }

    // Final no-tool synthesis turn if the loop exited immediately after executing tool calls,
    // so tool errors (such as a failed save_document) are inspected and never swallowed.
    if messages.last().is_some_and(|m| m.role == MessageRole::Tool) {
        messages.push(Message::user(
            "Tool turn limit reached. Do NOT call any more tools. Based strictly on the tool results above (including any errors or failed saves), summarize what succeeded, exact file paths written, and any failures.",
        ));
        prepare_worker_llm_turn(ctx, &worker.agent_key, &mut messages, &mut tools, false)?;
        let (d_in, d_out, synth_resp) = match await_unless_cancelled(
            &ctx.storage,
            &ctx.swarm_id,
            &ctx.job_id,
            chat_toolless_with_overflow_recovery(
                worker_llm.as_ref(),
                &ctx.app_config.harness,
                &ctx.paths.scratch_dir,
                &ctx.paths.traces_dir,
                &ctx.job_id,
                &worker.agent_key,
                &mut messages,
            ),
        )
        .await
        {
            Ok(res) => res?,
            Err(()) => return Err(swarm_cancelled_error("worker final synthesis LLM call")),
        };
        record_worker_token_counts(ctx, &worker.agent_key, d_in, d_out)?;
        tok_in += d_in;
        tok_out += d_out;
        final_text = synth_resp.content;
    }

    if let Some(save_err) = unrecovered_save_error {
        if artifacts.is_empty() {
            return Err(HarnessError::Io(std::io::Error::other(format!(
                "Worker `{}` failed to save output ({save_err}). Summary: {}",
                worker.agent_key,
                final_text.trim()
            ))));
        }
        if !final_text.contains(&save_err) {
            final_text.push_str(&format!("\n[Tool save error]: {save_err}"));
        }
    }

    let expected_outputs = ctx
        .expected_outputs_by_key
        .get(&worker.agent_key)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    if final_text.trim().is_empty() {
        if !tool_errors.is_empty() {
            return Err(HarnessError::Io(std::io::Error::other(format!(
                "Worker `{}` produced no summary and hit tool errors: {}",
                worker.agent_key,
                tool_errors.join("; ")
            ))));
        }
        if !expected_outputs.is_empty() && artifacts.is_empty() {
            return Err(HarnessError::Io(std::io::Error::other(format!(
                "Worker `{}` returned an empty response and did not create expected output file(s): {}",
                worker.agent_key,
                expected_outputs.join(", ")
            ))));
        }
        final_text = format!(
            "Subagent `{}` hoàn thành mục tiêu: {}",
            worker.name, worker.objective
        );
    }

    if !expected_outputs.is_empty()
        && !has_non_empty_worker_output(&ctx.workspace, &artifacts, expected_outputs)
    {
        return Err(HarnessError::Io(std::io::Error::other(format!(
            "Worker `{}` completed without producing any non-empty expected output artifact on disk ({})",
            worker.agent_key,
            expected_outputs.join(", ")
        ))));
    }

    let final_gate_issues = crate::deliverable_gate::evaluate_swarm_step_deliverable_gate(
        Path::new(&ctx.workspace),
        &artifacts,
        expected_outputs,
        &final_text,
    );
    if !final_gate_issues.is_empty() {
        let details: Vec<String> = final_gate_issues
            .iter()
            .map(|i| format!("{}: {}", i.file_path, i.message))
            .collect();
        return Err(HarnessError::Io(std::io::Error::other(format!(
            "Deliverable Gate blocked swarm step `{}` from completing: {}",
            worker.agent_key,
            details.join("; ")
        ))));
    }

    Ok((final_text, artifacts, tok_in, tok_out))
}

fn build_worker_turn_query(
    worker: &SwarmAgentNode,
    ctx: &WorkerExecContext,
    messages: &[Message],
) -> String {
    let mut parts = Vec::new();
    let obj = worker.objective.trim();
    if !obj.is_empty() {
        parts.push(context::truncate_for_prompt(obj, 400));
    }
    let req = ctx.user_prompt.trim();
    if !req.is_empty() && req != obj {
        parts.push(context::truncate_for_prompt(req, 240));
    }
    if let Some(last_asst) = messages.iter().rev().find(|m| m.role == MessageRole::Assistant) {
        let mut bit = context::truncate_for_prompt(last_asst.content.trim(), 160);
        if !last_asst.tool_calls.is_empty() {
            let names: Vec<&str> = last_asst.tool_calls.iter().map(|c| c.name.as_str()).collect();
            if !bit.is_empty() {
                bit.push(' ');
            }
            bit.push_str(&names.join(" "));
        }
        if !bit.is_empty() {
            parts.push(bit);
        }
    }
    if let Some(last_tool) = messages.iter().rev().find(|m| m.role == MessageRole::Tool) {
        let tname = last_tool.tool_name.as_deref().unwrap_or("");
        let snippet = context::truncate_for_prompt(last_tool.content.trim(), 160);
        let combined = format!("{tname} {snippet}").trim().to_string();
        if !combined.is_empty() {
            parts.push(combined);
        }
    }
    parts.join(" | ")
}

fn worker_domain_hints(query: &str, mcp_servers: &[String]) -> Vec<mcp_router::AppDomain> {
    let allowed_domains: Vec<mcp_router::AppDomain> = mcp_servers
        .iter()
        .filter_map(|s| mcp_router::AppDomain::from_server_id(s))
        .collect();
    if allowed_domains.is_empty() {
        return Vec::new();
    }
    let inferred: Vec<mcp_router::AppDomain> = mcp_router::AppDomain::infer_from_query(query)
        .into_iter()
        .filter(|d| allowed_domains.contains(d))
        .collect();
    if inferred.is_empty() {
        allowed_domains
    } else {
        inferred
    }
}

#[allow(clippy::too_many_arguments)]
fn inject_worker_dynamic_builtins(
    selected: &mut Vec<ToolSpec>,
    policy: &PolicyEngine,
    worker_servers: &[String],
    mcp_servers: &[String],
    unlocked_escape_hatch: &BTreeSet<String>,
    turn_query: &str,
    has_board: bool,
    activate_research: bool,
    has_scratch_offload: bool,
    max_file_chunk_bytes: usize,
    dynamic_cap: usize,
    protected_prefix: usize,
    meta_tool_count: usize,
) {
    let mcp_count = selected
        .iter()
        .filter(|t| !mcp_router::is_meta_tool(&t.name) && !crate::is_builtin_tool(&t.name))
        .count();
    let has_visible_mcp_server = mcp_servers.iter().any(|s| {
        !crate::is_office_escape_hatch_server(s)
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
        crate::ensure_tool_within_cap(selected, spec, dynamic_cap, prefix);
    };

    if has_scratch_offload {
        try_add(builtin::read_temp_slice_tool_spec(), Some(meta_tool_count));
    }

    if activate_research {
        for spec in builtin::research_tool_specs() {
            try_add(spec, None);
        }
    }

    // Inject deterministic Office builders (`doc__markdown_to_docx`, `doc__spec_to_xlsx`,
    // `doc__outline_to_pptx`) and paired format QA auditors ahead of low-priority workspace
    // navigation tools so swarm workers never lose them at `dynamic_cap = 12`.
    for spec in crate::deliverable_gate::priority_doc_tools_for_intent(
        turn_query,
        worker_servers,
        mcp_servers,
    ) {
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
    if let Some(list_spec) = find_file("file__list_dir") {
        try_add(list_spec, None);
    }
    if let Some(inspect_spec) = find_file("file__inspect") {
        try_add(inspect_spec, None);
    }

    if has_board {
        for spec in builtin::board_tool_specs() {
            try_add(spec, None);
        }
    }
    for spec in builtin::doc_tool_specs_for_servers(mcp_servers) {
        try_add(spec, None);
    }
    if has_scratch_offload {
        for spec in builtin::scratch_tool_specs() {
            try_add(spec, None);
        }
    }
}

fn ensure_scratch_tool_present(tools: &mut Vec<ToolSpec>) {
    if !tools.iter().any(|t| t.name == "scratch__read_chunk") {
        let mut specs = toolset::prune_tool_schemas(builtin::scratch_tool_specs());
        tools.append(&mut specs);
    }
}

async fn chat_toolless_with_overflow_recovery(
    llm: &dyn LlmProvider,
    harness_cfg: &HarnessConfig,
    scratch_dir: &Path,
    traces_dir: &Path,
    job_id: &str,
    scope_label: &str,
    messages: &mut Vec<Message>,
) -> Result<(i64, i64, ChatResponse)> {
    const MAX_OVERFLOW_RETRIES: u8 = 2;
    let mut attempt: u8 = 0;
    loop {
        let req = ChatRequest {
            messages: messages.clone(),
            tools: Vec::new(),
        };
        match llm.chat(req).await {
            Ok(resp) => {
                let (tok_in, tok_out) = context::resolve_token_usage_slices(messages, &[], &resp);
                return Ok((tok_in, tok_out, resp));
            }
            Err(err)
                if agent_llm::is_context_length_error(&err) && attempt < MAX_OVERFLOW_RETRIES =>
            {
                attempt += 1;
                let mut no_tools = Vec::new();
                let report = ContextManager::new(harness_cfg, scratch_dir, job_id, scope_label)
                    .emergency_compact(messages, &mut no_tools, false, attempt);
                let _ = append_trace(
                    traces_dir,
                    job_id,
                    "context_overflow_recovered",
                    json!({
                        "agent_key": scope_label,
                        "attempt": attempt,
                        "before_tokens": report.before_tokens,
                        "after_tokens": report.after_tokens,
                        "tools_remaining": 0,
                        "error": err.to_string(),
                    }),
                );
            }
            Err(err) => return Err(err.into()),
        }
    }
}

fn prepare_worker_llm_turn(
    ctx: &WorkerExecContext,
    agent_key: &str,
    messages: &mut Vec<Message>,
    tools: &mut Vec<ToolSpec>,
    include_tools: bool,
) -> Result<()> {
    let agents = ctx.storage.list_swarm_agents(&ctx.swarm_id)?;
    if let Some(live_agent) = agents.iter().find(|a| a.agent_key == agent_key) {
        context::check_token_budget(
            live_agent.token_in + live_agent.token_out,
            ctx.app_config.harness.max_tokens_per_agent,
            &format!("swarm agent `{agent_key}`"),
        )
        .map_err(|msg| HarnessError::Io(std::io::Error::other(msg)))?;
    }
    let live_run = ctx.storage.get_swarm_run(&ctx.swarm_id)?;
    context::check_token_budget(
        live_run.token_in + live_run.token_out,
        ctx.app_config.harness.max_tokens_per_job,
        &format!("swarm run `{}`", ctx.swarm_id),
    )
    .map_err(|msg| HarnessError::Io(std::io::Error::other(msg)))?;

    let mgr = ContextManager::new(
        &ctx.app_config.harness,
        &ctx.paths.scratch_dir,
        &ctx.job_id,
        agent_key,
    );
    let report = if include_tools {
        mgr.prepare_messages_with_tools(messages, tools)
    } else {
        mgr.prepare_messages(messages, &[])
    };

    if report.compacted {
        ensure_scratch_tool_present(tools);
        let mut trace_val = serde_json::to_value(&report)?;
        if let Some(obj) = trace_val.as_object_mut() {
            obj.insert("agent_key".to_string(), json!(agent_key));
        }
        append_trace(
            &ctx.paths.traces_dir,
            &ctx.job_id,
            "context_compacted",
            trace_val,
        )?;
        let saved_tokens = report.before_tokens.saturating_sub(report.after_tokens);
        let wave_idx = ctx.wave_index_by_key.get(agent_key).copied();
        let mut compact_meta = merge_board_meta(
            serde_json::to_value(&report)?,
            &SwarmBoardMeta {
                layer: Some(SwarmBoardLayer::Worker),
                session_turn: Some(ctx.session_turn),
                round: Some(ctx.round),
                wave_index: wave_idx,
                subtask_key: Some(agent_key.to_string()),
                before_tokens: Some(report.before_tokens),
                after_tokens: Some(report.after_tokens),
                stage_reached: Some(report.stage_reached),
                ..Default::default()
            },
        );
        if let Some(obj) = compact_meta.as_object_mut() {
            obj.insert("savedTokens".to_string(), json!(saved_tokens));
        }
        let _ = ctx.storage.append_swarm_message(
            &ctx.swarm_id,
            agent_key,
            "orchestrator",
            SwarmMessageKind::Compact,
            &format!(
                "Context compacted: {} -> {} tokens (saved {saved_tokens}, stage {})",
                report.before_tokens, report.after_tokens, report.stage_reached
            ),
            Some(&compact_meta),
        );
    }

    Ok(())
}

fn record_worker_token_counts(
    ctx: &WorkerExecContext,
    agent_key: &str,
    d_in: i64,
    d_out: i64,
) -> Result<()> {
    ctx.storage
        .add_swarm_agent_tokens(&ctx.swarm_id, agent_key, d_in, d_out)?;
    ctx.storage
        .add_swarm_run_tokens(&ctx.swarm_id, d_in, d_out)?;
    ctx.event_sink
        .on_update(&ctx.swarm_id, &ctx.job_id, SwarmStatus::Executing.as_str());
    Ok(())
}

fn record_worker_tokens_slices(
    ctx: &WorkerExecContext,
    agent_key: &str,
    messages: &[Message],
    tools: &[ToolSpec],
    resp: &agent_llm::ChatResponse,
) -> Result<(i64, i64)> {
    let (d_in, d_out) = context::resolve_token_usage_slices(messages, tools, resp);
    record_worker_token_counts(ctx, agent_key, d_in, d_out)?;
    Ok((d_in, d_out))
}

fn read_head_snippet(path: &Path, max_bytes: usize) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut buf = Vec::with_capacity(max_bytes.min(4096));
    file.take(max_bytes as u64).read_to_end(&mut buf).ok()?;
    let valid_end = match std::str::from_utf8(&buf) {
        Ok(_) => buf.len(),
        Err(e) if e.error_len().is_none() => e.valid_up_to(),
        Err(_) => return Some(String::from_utf8_lossy(&buf).to_string()),
    };
    Some(String::from_utf8_lossy(&buf[..valid_end]).to_string())
}

async fn execute_scripted_worker(
    ctx: &WorkerExecContext,
    worker: &SwarmAgentNode,
    upstream_outputs: &[(String, String, Vec<String>)],
    rework_feedback: Option<&str>,
) -> Result<(String, Vec<String>, i64, i64)> {
    let ws = Path::new(&ctx.workspace);
    fs::create_dir_all(ws)?;
    let mut artifacts = Vec::new();

    let input_snippet = ctx
        .input_path
        .as_deref()
        .and_then(|p| read_head_snippet(Path::new(p), 4096))
        .map(|s| s.chars().take(600).collect::<String>())
        .unwrap_or_default();

    // If a configured MCP server is available (e.g., mock-craft-mcp in integration tests),
    // exercise a safe Craft MCP tool call when appropriate.
    let mut mcp_note = String::new();
    if worker.servers.iter().any(|s| s == "board") {
        let board_res = builtin::execute_board_tool(
            &ctx.storage,
            &ctx.job_id,
            "board__create_task",
            &json!({
                "title": format!("Swarm task: {}", worker.name),
                "assignee": worker.name,
                "priority": "normal",
                "summary": worker.objective,
            }),
        );
        if let Ok(text) = board_res {
            mcp_note.push_str(&format!("\n- Control Board task created: {text}"));
        }
    }
    if worker.servers.iter().any(|s| s == "pdf")
        && ctx.app_config.mcp.servers.get("pdf").is_some_and(|c| c.enabled)
        && let Some(ref inp) = ctx.input_path
        && let Ok(res) = ctx
            .mcp
            .call_tool("pdf__extract_tables", json!({ "path": inp }))
            .await
    {
        mcp_note.push_str(&format!("\n- PDF extract: {}", res.text));
    }

    let out_file = ws.join(format!("swarm_{}.md", worker.agent_key));
    ctx.storage.snapshot_file(&ctx.job_id, &out_file)?;

    let mut content = format!(
        "# {} (`{}`)\n\n- **Attempt**: {}\n- **Objective**: {}\n- **Assigned Skills**: {}\n- **Servers**: {}\n\n## Kết quả thực thi\n",
        worker.name,
        worker.agent_key,
        worker.attempt,
        worker.objective,
        if worker.assigned_skills.is_empty() {
            "none".to_string()
        } else {
            worker.assigned_skills.join(", ")
        },
        if worker.servers.is_empty() {
            "none".to_string()
        } else {
            worker.servers.join(", ")
        }
    );

    content.push_str(&format!(
        "Đã xử lý yêu cầu: \"{}\".\n",
        ctx.user_prompt.trim()
    ));

    if !input_snippet.is_empty() {
        content.push_str(&format!("\n### Dữ liệu đầu vào\n```\n{input_snippet}\n```\n"));
    }
    if !ctx.kb_block.is_empty() {
        content.push_str(&format!("\n### Tri thức tham chiếu\n{}\n", ctx.kb_block.trim()));
    }
    if !upstream_outputs.is_empty() {
        content.push_str("\n### Tổng hợp từ subagent tuyến trước\n");
        for (key, summary, arts) in upstream_outputs {
            content.push_str(&format!(
                "- **{key}**: {summary} (files: {})\n",
                arts.join(", ")
            ));
        }
    }
    if !mcp_note.is_empty() {
        content.push_str(&format!("\n### Tương tác MCP / Control Board{mcp_note}\n"));
    }
    if let Some(fb) = rework_feedback {
        content.push_str(&format!(
            "\n### Bản chỉnh sửa sau phản hồi Evaluator (Lần {})\n- **Góp ý đã xử lý**: {fb}\n- **Bảng đối soát kiểm chứng**: Đã kiểm tra tổng hợp số liệu, đối chiếu nguồn dữ liệu và chuẩn hóa đầu ra.\n",
            worker.attempt
        ));
    }

    fs::write(&out_file, &content)?;
    let out_str = out_file.to_string_lossy().to_string();
    artifacts.push(out_str.clone());

    let summary = if let Some(fb) = rework_feedback {
        format!(
            "Đã hoàn tất chỉnh sửa lần {} cho `{}` theo góp ý ({}) và cập nhật `{}`.",
            worker.attempt,
            worker.agent_key,
            fb.chars().take(80).collect::<String>(),
            out_file
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("output.md")
        )
    } else {
        format!(
            "Subagent `{}` hoàn tất nhiệm vụ và xuất tệp `{}`.",
            worker.agent_key,
            out_file
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("output.md")
        )
    };

    ctx.storage
        .add_swarm_agent_tokens(&ctx.swarm_id, &worker.agent_key, 120, 60)?;
    ctx.storage
        .add_swarm_run_tokens(&ctx.swarm_id, 120, 60)?;
    ctx.event_sink
        .on_update(&ctx.swarm_id, &ctx.job_id, SwarmStatus::Executing.as_str());

    Ok((summary, artifacts, 120, 60))
}

#[derive(Debug, Clone)]
struct RequestStageClause {
    objective: String,
    servers: Vec<String>,
    depends_on_prev: bool,
}

fn contains_whole_phrase_folded(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    for (start, _) in haystack.match_indices(needle) {
        let end = start + needle.len();
        let left_ok = haystack[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let right_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if left_ok && right_ok {
            return true;
        }
    }
    false
}

fn contains_mail_thu_word(lower: &str) -> bool {
    for (start, _) in lower.match_indices("thư") {
        let end = start + "thư".len();
        let left_ok = lower[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let right_ok = lower[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if !left_ok || !right_ok {
            continue;
        }
        let after = lower[end..].trim_start();
        if after.starts_with("mục") || after.starts_with("viện") {
            continue;
        }
        return true;
    }
    false
}

fn infer_server_from_path(path: &str) -> Option<String> {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())?;
    let srv = match ext.as_str() {
        "pdf" => "pdf",
        "xlsx" | "xls" | "xlsm" | "csv" | "tsv" | "ods" => "grid",
        "docx" | "doc" | "rtf" | "odt" => "word",
        "pptx" | "ppt" => "deck",
        "dwg" | "dxf" => "cad",
        "step" | "stp" | "stl" | "iges" | "igs" => "solid",
        "png" | "jpg" | "jpeg" | "webp" | "bmp" | "tiff" => "photo",
        "svg" => "vector",
        "mp4" | "mov" | "mkv" | "webm" | "m4v" | "fcproj" | "fcgt" | "srt" | "vtt" => "film",
        "ecproj" | "ecprojx" | "ectemplate" | "aep" | "aepx" => "effect",
        "eml" | "msg" => "mail",
        _ => return None,
    };
    Some(srv.to_string())
}

fn has_explicit_mcp_server_list(enabled_servers: &[String]) -> bool {
    enabled_servers
        .iter()
        .any(|s| !s.eq_ignore_ascii_case("board"))
}

fn is_server_enabled(server: &str, enabled_servers: &[String]) -> bool {
    !has_explicit_mcp_server_list(enabled_servers)
        || server.eq_ignore_ascii_case("board")
        || enabled_servers
            .iter()
            .any(|s| s.eq_ignore_ascii_case(server))
}

fn extract_servers_from_text(text: &str, enabled_servers: &[String]) -> Vec<String> {
    const SERVER_RULES: &[(&str, &[&str])] = &[
        (
            "pdf",
            &[
                "pdf",
                "pdfcraft",
                "acrobat",
                "ocr",
                "gop pdf",
                "tach pdf",
                "boi den",
                "redact",
                "redaction",
                "chu ky so",
                "hoa don",
                "invoice",
                "scan",
            ],
        ),
        (
            "grid",
            &[
                "grid",
                "gridcraft",
                "excel",
                "xlsx",
                "xlsm",
                "xls",
                "ods",
                "csv",
                "tsv",
                "sheet",
                "workbook",
                "spreadsheet",
                "bang tinh",
                "bang gia",
                "bang luong",
                "bang ke",
                "bang tong hop",
                "bang so lieu",
                "boq",
                "trang tinh",
                "du toan",
                "ngan sach",
                "budget",
                "bao gia",
                "cong thuc",
                "thong ke",
            ],
        ),
        (
            "word",
            &[
                "word",
                "wordcraft",
                "docx",
                "odt",
                "rtf",
                "bao cao",
                "to trinh",
                "bien ban",
                "hop dong",
                "cong van",
                "thuyet minh",
                "van ban",
                "tai lieu",
                "report",
                "document",
                "contract",
                "proposal",
                "memo",
            ],
        ),
        (
            "deck",
            &[
                "deck",
                "deckcraft",
                "slide",
                "slides",
                "pptx",
                "ppt",
                "powerpoint",
                "trinh chieu",
                "thuyet trinh",
                "presentation",
                "pitch deck",
            ],
        ),
        (
            "cad",
            &[
                "cad",
                "cadcraft",
                "autocad",
                "dwg",
                "dxf",
                "ban ve",
                "mat bang",
                "mat cat",
                "boc tach",
                "qto",
                "blueprint",
                "floor plan",
            ],
        ),
        (
            "solid",
            &[
                "solid",
                "solidcraft",
                "3d",
                "step",
                "stp",
                "stl",
                "iges",
                "mo hinh 3d",
                "lap rap",
                "assembly",
                "co khi",
            ],
        ),
        (
            "photo",
            &[
                "photo",
                "photocraft",
                "photoshop",
                "hinh anh",
                "chinh anh",
                "sua anh",
                "cat anh",
                "tach nen",
                "chinh mau",
                "image",
                "png",
                "jpg",
                "jpeg",
                "webp",
                "resize",
                "crop",
                "watermark",
            ],
        ),
        (
            "vector",
            &[
                "vector",
                "vectorcraft",
                "illustrator",
                "svg",
                "logo",
                "banner",
                "icon",
                "bieu tuong",
                "infographic",
                "poster",
                "bang mau",
                "brand color",
            ],
        ),
        (
            "fig",
            &[
                "fig",
                "figcraft",
                "figma",
                "mockup",
                "wireframe",
                "prototype",
                "ui",
                "ux",
                "giao dien",
                "design system",
                "landing page",
            ],
        ),
        (
            "film",
            &[
                "film",
                "filmcraft",
                "video",
                "phim",
                "clip",
                "mp4",
                "mov",
                "mkv",
                "webm",
                "fcproj",
                "fcgt",
                "srt",
                "vtt",
                "phu de",
                "subtitle",
                "subtitles",
                "storyboard",
                "phan canh",
                "teaser",
                "trailer",
                "ghep video",
                "noi video",
                "cat video",
                "cat ghep",
                "dung phim",
                "chuyen canh",
                "chinh mau",
                "lumetri",
                "timeline",
                "xuat mp4",
            ],
        ),
        (
            "effect",
            &[
                "effectcraft",
                "vfx",
                "aftereffects",
                "after effects",
                "motion graphics",
                "do hoa chuyen dong",
                "ky xao",
                "xoa phong",
                "tach nen",
                "chroma key",
                "green screen",
                "compositing",
                "track matte",
                "roto",
                "precomp",
                "keyframe",
                "ecproj",
                "ecprojx",
                "ectemplate",
                "aep",
                "aepx",
                "lottie",
            ],
        ),
        (
            "mail",
            &[
                "mail",
                "mailcraft",
                "email",
                "e-mail",
                "gmail",
                "outlook",
                "inbox",
                "hop thu",
                "gui thu",
                "soan thu",
                "tra loi thu",
                "thu moi",
                "gui mail",
                "reply email",
            ],
        ),
        (
            "note",
            &[
                "note",
                "notes",
                "notecraft",
                "ghi chu",
                "so tay",
                "checklist",
                "meeting notes",
                "bien ban hop",
                "action items",
                "agenda",
            ],
        ),
        (
            "research",
            &[
                "web search",
                "search online",
                "search the web",
                "deep research",
                "tim kiem tren mang",
                "tim kiem web",
                "tra cuu mang",
                "tim thong tin moi nhat",
                "gia vang hom nay",
                "ty gia hom nay",
                "thoi tiet",
                "tin tuc moi nhat",
                "latest news",
                "current price",
            ],
        ),
        (
            "board",
            &[
                "board",
                "kanban",
                "control board",
                "bang cong viec",
                "tao task",
                "giao viec",
            ],
        ),
    ];

    let folded = fold_vietnamese_ascii(text);
    let lower = text.to_lowercase();
    let has_non_word_explicit = [
        "excel",
        "xlsx",
        "xlsm",
        "xls",
        "csv",
        "tsv",
        "ods",
        "grid",
        "gridcraft",
        "pdf",
        "pdfcraft",
        "pptx",
        "ppt",
        "powerpoint",
        "deck",
        "deckcraft",
        "cad",
        "cadcraft",
        "dwg",
        "dxf",
        "solid",
        "solidcraft",
        "step",
        "stl",
    ]
    .iter()
    .any(|kw| contains_whole_phrase_folded(&folded, kw));
    let has_explicit_word = [
        "word",
        "wordcraft",
        "docx",
        "odt",
        "rtf",
        "file word",
        "tep word",
        "tai lieu word",
        "van ban word",
    ]
    .iter()
    .any(|kw| contains_whole_phrase_folded(&folded, kw))
        || contains_whole_phrase_folded(&lower, "doc");

    let mut matched: Vec<String> = Vec::new();
    for (srv, keywords) in SERVER_RULES {
        if !is_server_enabled(srv, enabled_servers) {
            continue;
        }
        if *srv == "word" && has_non_word_explicit && !has_explicit_word {
            continue;
        }
        let hit = keywords
            .iter()
            .any(|kw| contains_whole_phrase_folded(&folded, kw))
            || (*srv == "word" && contains_whole_phrase_folded(&lower, "doc"))
            || (*srv == "mail" && contains_mail_thu_word(&lower))
            || (*srv == "photo" && contains_whole_phrase_folded(&lower, "ảnh"));
        if hit && !matched.iter().any(|s| s == srv) {
            matched.push((*srv).to_string());
        }
    }

    for srv in enabled_servers {
        let srv_folded = fold_vietnamese_ascii(srv.trim());
        if srv_folded.len() >= 2
            && !SERVER_RULES.iter().any(|(known, _)| *known == srv_folded)
            && contains_whole_phrase_folded(&folded, &srv_folded)
            && !matched.iter().any(|m| m.eq_ignore_ascii_case(srv))
        {
            matched.push(srv.clone());
        }
    }

    matched
}

fn strip_leading_step_marker(raw: &str) -> (&str, bool) {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")) {
        return (rest.trim(), false);
    }
    let digits_len = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_len > 0 {
        let after_digits = &trimmed[digits_len..];
        if let Some(rest) = after_digits
            .strip_prefix('.')
            .or_else(|| after_digits.strip_prefix(')'))
            .or_else(|| after_digits.strip_prefix(':'))
            && rest.starts_with(char::is_whitespace)
        {
            let step_num: usize = trimmed[..digits_len].parse().unwrap_or(1);
            return (rest.trim(), step_num > 1);
        }
    }
    (trimmed, false)
}

fn word_spans(text: &str) -> Vec<(usize, usize, String)> {
    let mut spans = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, ch) in text.char_indices() {
        if ch.is_alphanumeric() || ch == '-' || ch == '_' {
            if start.is_none() {
                start = Some(idx);
            }
        } else if let Some(s) = start.take() {
            spans.push((s, idx, fold_vietnamese_ascii(&text[s..idx])));
        }
    }
    if let Some(s) = start {
        spans.push((s, text.len(), fold_vietnamese_ascii(&text[s..])));
    }
    spans
}

fn split_by_strong_connectors(segment: &str, initial_dep: bool) -> Vec<(String, bool)> {
    const SEQ_3: &[&[&str]] = &[
        &["va", "xuat", "sang"],
        &["va", "trinh", "bay"],
        &["va", "chuyen", "sang"],
        &["and", "export", "to"],
        &["and", "convert", "to"],
    ];
    const SEQ_2: &[&[&str]] = &[&["sau", "do"], &["tiep", "theo"], &["and", "then"]];
    const PAR_2: &[&[&str]] = &[&["dong", "thoi"], &["cung", "voi"], &["kem", "theo"]];
    const SEQ_1: &[&str] = &["roi", "then"];
    const PAR_1: &[&str] = &["cung"];

    let mut out = Vec::new();
    let mut rest = segment.trim();
    let mut next_dep = initial_dep;

    loop {
        if rest.is_empty() {
            break;
        }
        let spans = word_spans(rest);
        let mut found: Option<(usize, usize, bool)> = None;

        for i in 0..spans.len() {
            if i == 0 || i + 1 >= spans.len() {
                continue;
            }
            if i + 3 < spans.len() {
                let w3 = [
                    spans[i].2.as_str(),
                    spans[i + 1].2.as_str(),
                    spans[i + 2].2.as_str(),
                ];
                if SEQ_3.iter().any(|p| *p == w3) {
                    // Keep the action verb (`xuat`/`trinh`/`chuyen`/`export`/`convert`) in the right clause.
                    found = Some((spans[i].0, spans[i].1, true));
                    break;
                }
            }
            if i + 2 < spans.len() {
                let w2 = [spans[i].2.as_str(), spans[i + 1].2.as_str()];
                if SEQ_2.iter().any(|p| *p == w2) {
                    found = Some((spans[i].0, spans[i + 1].1, true));
                    break;
                }
                if PAR_2.iter().any(|p| *p == w2) {
                    found = Some((spans[i].0, spans[i + 1].1, false));
                    break;
                }
            }
            let w1 = spans[i].2.as_str();
            if SEQ_1.contains(&w1) {
                found = Some((spans[i].0, spans[i].1, true));
                break;
            }
            if PAR_1.contains(&w1) {
                found = Some((spans[i].0, spans[i].1, false));
                break;
            }
        }

        if let Some((cut_start, cut_end, dep_after)) = found {
            let left = rest[..cut_start].trim().trim_end_matches([',', ';']);
            let right = rest[cut_end..].trim().trim_start_matches([',', ';']);
            if !left.is_empty() && !right.is_empty() {
                out.push((left.to_string(), next_dep));
                rest = right;
                next_dep = dep_after;
                continue;
            }
        }

        out.push((rest.to_string(), next_dep));
        break;
    }

    out
}

fn is_standalone_creative_clause(text: &str) -> bool {
    let folded = fold_vietnamese_ascii(text);
    [
        "bai tho",
        "poem",
        "bai viet",
        "kich ban",
        "cau chuyen",
        "story",
        "noi dung",
        "loi chuc",
    ]
    .iter()
    .any(|kw| contains_whole_phrase_folded(&folded, kw))
}

fn split_by_weak_or_conversion(
    segment: &str,
    initial_dep: bool,
    enabled_servers: &[String],
) -> Vec<(String, bool)> {
    const VERB_AFTER_CONJ: &[&str] = &[
        "tao", "lap", "soan", "viet", "gui", "xuat", "chuyen", "ve", "lam", "create", "write",
        "generate", "send", "build", "draft", "export", "convert",
    ];

    let mut out = Vec::new();
    let mut rest = segment.trim();
    let mut next_dep = initial_dep;

    loop {
        if rest.is_empty() {
            break;
        }
        let spans = word_spans(rest);
        let mut found: Option<(usize, usize, bool)> = None;

        for i in 0..spans.len() {
            if i == 0 || i + 1 >= spans.len() {
                continue;
            }
            let w = spans[i].2.as_str();
            let is_conj = matches!(w, "va" | "and");
            let is_conv = matches!(w, "sang" | "to");
            if !is_conj && !is_conv {
                continue;
            }
            let left = rest[..spans[i].0].trim();
            let right = rest[spans[i].1..].trim();
            if left.is_empty() || right.is_empty() {
                continue;
            }
            let left_srvs = extract_servers_from_text(left, enabled_servers);
            let right_srvs = extract_servers_from_text(right, enabled_servers);

            if is_conv {
                if !left_srvs.is_empty() && !right_srvs.is_empty() && left_srvs != right_srvs {
                    found = Some((spans[i].0, spans[i].1, true));
                    break;
                }
                continue;
            }

            let right_starts_verb = VERB_AFTER_CONJ.contains(&spans[i + 1].2.as_str());
            let distinct_non_empty =
                !left_srvs.is_empty() && !right_srvs.is_empty() && left_srvs != right_srvs;
            let creative_plus_app = is_standalone_creative_clause(left) && !right_srvs.is_empty();
            if distinct_non_empty || (creative_plus_app && right_starts_verb) || creative_plus_app {
                let dep = initial_dep || right_starts_verb;
                found = Some((spans[i].0, spans[i].1, dep));
                break;
            }
        }

        // Also check comma-delimited deliverables if no conjunction split occurred
        if found.is_none() {
            for (comma_idx, _) in rest.match_indices(',') {
                let left = rest[..comma_idx].trim();
                let right = rest[comma_idx + 1..].trim();
                if left.is_empty() || right.is_empty() {
                    continue;
                }
                let left_srvs = extract_servers_from_text(left, enabled_servers);
                let right_srvs = extract_servers_from_text(right, enabled_servers);
                if !left_srvs.is_empty() && !right_srvs.is_empty() && left_srvs != right_srvs {
                    found = Some((comma_idx, comma_idx + 1, initial_dep));
                    break;
                }
            }
        }

        if let Some((cut_start, cut_end, dep_after)) = found {
            let left = rest[..cut_start].trim().trim_end_matches([',', ';']);
            let right = rest[cut_end..].trim().trim_start_matches([',', ';']);
            if !left.is_empty() && !right.is_empty() {
                out.push((left.to_string(), next_dep));
                rest = right;
                next_dep = dep_after;
                continue;
            }
        }

        out.push((rest.to_string(), next_dep));
        break;
    }

    out
}

fn normalized_lines(prompt: &str) -> Vec<&str> {
    prompt.lines().collect()
}

fn split_preserving_arrows(input: &str) -> Vec<(String, bool)> {
    let mut parts = Vec::new();
    let mut rest = input.trim();
    let mut after_arrow = false;
    loop {
        let next_arrow = ["->", "→", "=>"]
            .iter()
            .filter_map(|sep| rest.find(sep).map(|idx| (idx, sep.len())))
            .min_by_key(|(idx, _)| *idx);
        match next_arrow {
            Some((idx, sep_len)) => {
                let left = rest[..idx].trim();
                if !left.is_empty() {
                    parts.push((left.to_string(), after_arrow));
                }
                rest = rest[idx + sep_len..].trim();
                after_arrow = true;
            }
            None => {
                if !rest.is_empty() {
                    parts.push((rest.to_string(), after_arrow));
                }
                break;
            }
        }
    }
    parts
}

fn decompose_request_clauses(
    prompt: &str,
    input_path: Option<&str>,
    enabled_servers: &[String],
) -> Vec<RequestStageClause> {
    let mut raw_segments: Vec<(String, bool)> = Vec::new();
    for line in normalized_lines(prompt) {
        for sub in line.split(';') {
            let (cleaned, marker_dep) = strip_leading_step_marker(sub);
            if cleaned.is_empty() {
                continue;
            }
            let dep = !raw_segments.is_empty() && marker_dep;
            let arrow_parts = split_preserving_arrows(cleaned);
            for (idx, (part, arrow_dep)) in arrow_parts.into_iter().enumerate() {
                if !part.is_empty() {
                    raw_segments.push((part, if idx == 0 { dep } else { arrow_dep }));
                }
            }
        }
    }

    if raw_segments.is_empty() {
        raw_segments.push((prompt.trim().to_string(), false));
    }

    let mut clauses: Vec<(String, bool)> = Vec::new();
    for (seg, dep) in raw_segments {
        for (strong_seg, s_dep) in split_by_strong_connectors(&seg, dep) {
            for (final_seg, f_dep) in
                split_by_weak_or_conversion(&strong_seg, s_dep, enabled_servers)
            {
                clauses.push((final_seg, f_dep));
            }
        }
    }

    let mut stages: Vec<RequestStageClause> = clauses
        .into_iter()
        .filter(|(txt, _)| !txt.trim().is_empty())
        .map(|(txt, dep)| {
            let servers = extract_servers_from_text(&txt, enabled_servers);
            RequestStageClause {
                objective: txt,
                servers,
                depends_on_prev: dep,
            }
        })
        .collect();

    if stages.is_empty() {
        stages.push(RequestStageClause {
            objective: prompt.trim().to_string(),
            servers: extract_servers_from_text(prompt, enabled_servers),
            depends_on_prev: false,
        });
    }

    if let Some(inp) = input_path
        && let Some(inp_srv) = infer_server_from_path(inp)
        && is_server_enabled(&inp_srv, enabled_servers)
    {
        if stages[0].servers.is_empty() {
            stages[0].servers.push(inp_srv);
        } else if !stages[0].servers.iter().any(|s| s == &inp_srv) {
            if stages.len() == 1 && stages[0].servers.len() == 1 {
                stages.insert(
                    0,
                    RequestStageClause {
                        objective: format!("Đọc và trích xuất dữ liệu đầu vào ({inp})"),
                        servers: vec![inp_srv],
                        depends_on_prev: false,
                    },
                );
                stages[1].depends_on_prev = true;
            } else if stages[0].servers.len() < 2 {
                stages[0].servers.insert(0, inp_srv);
            }
        }
    }

    // Ensure no single stage carries > 2 Craft servers in deterministic decomposition.
    let mut bounded: Vec<RequestStageClause> = Vec::with_capacity(stages.len());
    for stage in stages {
        if stage.servers.len() <= 2 {
            bounded.push(stage);
        } else {
            for (idx, srv) in stage.servers.into_iter().enumerate() {
                bounded.push(RequestStageClause {
                    objective: if idx == 0 {
                        stage.objective.clone()
                    } else {
                        format!("Tiếp nối xử lý trên `{srv}` cho: {}", stage.objective)
                    },
                    servers: vec![srv],
                    depends_on_prev: if idx == 0 {
                        stage.depends_on_prev
                    } else {
                        true
                    },
                });
            }
        }
    }

    bounded
}

fn extract_request_breakdown_hints(
    prompt: &str,
    input_path: Option<&str>,
    enabled_servers: &[String],
) -> String {
    let stages = decompose_request_clauses(prompt, input_path, enabled_servers);
    let any_servers = stages.iter().any(|s| !s.servers.is_empty());

    let mut out = String::new();
    if stages.len() == 1 && !any_servers {
        out.push_str(
            "Mode: pure-text (0 MCP servers needed; use 1 subagent with `servers: []`)\n",
        );
    } else if stages.len() == 1 {
        out.push_str(
            "Mode: single-deliverable (use 1 focused subagent with only its matched server(s))\n",
        );
    } else {
        out.push_str(&format!(
            "Mode: multi-stage ({} candidate stages detected; assign 1 dedicated subagent per stage with ONLY that stage's servers)\n",
            stages.len()
        ));
    }

    for (idx, st) in stages.iter().enumerate() {
        let srv_str = if st.servers.is_empty() {
            "[]".to_string()
        } else {
            format!("[{}]", st.servers.join(", "))
        };
        let dep_note = if idx > 0 && st.depends_on_prev {
            format!(" (depends on stage {})", idx)
        } else {
            String::new()
        };
        out.push_str(&format!(
            "- Stage {}{dep_note}: \"{}\" -> recommended servers: {srv_str}\n",
            idx + 1,
            st.objective.trim()
        ));
    }
    out
}

fn role_label_for_servers(servers: &[String], stage_idx: usize) -> (&'static str, &'static str) {
    match servers.first().map(|s| s.as_str()) {
        None => ("writer", "Content Writer"),
        Some("pdf") => ("pdf-analyst", "PDF Analyst"),
        Some("grid") => ("grid-analyst", "Grid Spreadsheet Specialist"),
        Some("word") => ("word-writer", "Word Document Writer"),
        Some("deck") => ("deck-designer", "Presentation Designer"),
        Some("cad") => ("cad-engineer", "CAD Engineer"),
        Some("solid") => ("solid-engineer", "3D CAD Engineer"),
        Some("photo") => ("photo-editor", "Photo Editor"),
        Some("vector") => ("vector-designer", "Vector Designer"),
        Some("fig") => ("fig-designer", "UI/UX Designer"),
        Some("film") => ("film-producer", "Video & Subtitle Producer"),
        Some("effect") => ("effect-artist", "VFX & Motion Graphics Artist"),
        Some("mail") => ("mail-coordinator", "Email Coordinator"),
        Some("note") => ("note-taker", "Note Taker"),
        Some("research") => ("research-analyst", "Web Research Analyst"),
        Some("board") => ("board-coordinator", "Board Coordinator"),
        Some(_) if stage_idx == 0 => ("specialist", "Task Specialist"),
        Some(_) => ("worker", "Stage Specialist"),
    }
}

fn deterministic_swarm_plan(
    prompt: &str,
    input_path: Option<&str>,
    candidate_skills: &[SkillDocument],
    enabled_servers: &[String],
) -> SwarmPlan {
    deterministic_swarm_plan_with_hints(prompt, input_path, candidate_skills, enabled_servers, &[])
}

fn deterministic_swarm_plan_with_hints(
    prompt: &str,
    input_path: Option<&str>,
    candidate_skills: &[SkillDocument],
    enabled_servers: &[String],
    skill_hints: &[String],
) -> SwarmPlan {
    let stages = decompose_request_clauses(prompt, input_path, enabled_servers);
    let mut used_keys: HashSet<String> = HashSet::new();
    let mut tasks: Vec<SwarmPlanTask> = Vec::with_capacity(stages.len());
    let mut union_skills: Vec<String> = Vec::new();
    let mut prev_key: Option<String> = None;

    for (idx, stage) in stages.iter().enumerate() {
        let (base_key, base_name) = role_label_for_servers(&stage.servers, idx);
        let mut agent_key = base_key.to_string();
        if !used_keys.insert(agent_key.clone()) {
            let mut suffix = 2usize;
            loop {
                let candidate = format!("{base_key}-{suffix}");
                if used_keys.insert(candidate.clone()) {
                    agent_key = candidate;
                    break;
                }
                suffix += 1;
            }
        }

        let matched_step_skills = match_skills_for_step(
            &stage.objective,
            candidate_skills,
            &stage.servers,
            skill_hints,
            2,
        );
        let assigned_skills: Vec<String> =
            matched_step_skills.into_iter().map(|s| s.id).collect();
        for sk in &assigned_skills {
            if !union_skills.contains(sk) {
                union_skills.push(sk.clone());
            }
        }

        let depends_on = if stage.depends_on_prev {
            prev_key.iter().cloned().collect()
        } else {
            Vec::new()
        };

        let objective = if idx == 0
            && let Some(inp) = input_path
            && !stage.objective.contains(inp)
        {
            format!("{} (Đầu vào: {})", stage.objective.trim(), inp)
        } else {
            stage.objective.trim().to_string()
        };

        let expected_output = format!("swarm_{agent_key}.md");
        tasks.push(SwarmPlanTask {
            agent_key: agent_key.clone(),
            name: base_name.to_string(),
            objective,
            assigned_skills,
            servers: stage.servers.clone(),
            depends_on,
            expected_outputs: vec![expected_output],
            model: None,
            write_scope: Vec::new(),
            concurrency_hint: None,
        });
        prev_key = Some(agent_key);
    }

    SwarmPlan {
        goal: prompt.trim().chars().take(160).collect(),
        analysis: format!(
            "Phân rã theo giai đoạn thành {} subagent tách biệt (least-privilege). Skills áp dụng: {}.",
            tasks.len(),
            if union_skills.is_empty() {
                "không có".to_string()
            } else {
                union_skills.join(", ")
            }
        ),
        selected_skills: union_skills,
        tasks,
    }
}

fn skill_target_servers(skill: &SkillDocument) -> Vec<String> {
    let mut servers = Vec::new();
    for tool in &skill.frontmatter.allowed_tools {
        if let Some((srv, _)) = tool.trim().split_once("__") {
            let s = srv.trim().to_ascii_lowercase();
            if !s.is_empty() && !servers.contains(&s) {
                servers.push(s);
            }
        }
    }
    servers
}

fn skill_compatible_with_servers(skill: &SkillDocument, servers: &[String]) -> bool {
    if servers.is_empty() {
        return true;
    }
    let targets = skill_target_servers(skill);
    if targets.is_empty() {
        return true;
    }
    targets
        .iter()
        .any(|t| servers.iter().any(|s| s.eq_ignore_ascii_case(t)))
}

fn sanitize_plan(
    mut plan: SwarmPlan,
    prompt: &str,
    available_skills: &[SkillDocument],
    enabled_servers: &[String],
) -> SwarmPlan {
    if plan.goal.trim().is_empty() {
        plan.goal = prompt.trim().chars().take(160).collect();
    }
    let enabled_skills: Vec<&SkillDocument> = available_skills
        .iter()
        .filter(|s| s.frontmatter.enabled)
        .collect();

    let mut seen_keys = HashSet::new();
    let mut key_map: BTreeMap<String, String> = BTreeMap::new();
    let mut cleaned = Vec::new();

    for (idx, mut task) in plan.tasks.into_iter().enumerate() {
        let raw_key = task.agent_key.clone();
        let slug = SkillStore::slugify(&raw_key);
        let mut key = if slug.is_empty() {
            format!("worker-{}", idx + 1)
        } else {
            slug.clone()
        };
        if !seen_keys.insert(key.clone()) {
            key = format!("{key}-{}", idx + 1);
            seen_keys.insert(key.clone());
        }
        key_map.insert(raw_key, key.clone());
        if !slug.is_empty() {
            key_map.entry(slug).or_insert_with(|| key.clone());
        }
        task.agent_key = key;
        if task.name.trim().is_empty() {
            task.name = task.agent_key.clone();
        }
        if task.objective.trim().is_empty() {
            task.objective = plan.goal.clone();
        }

        // Deduplicate & validate servers against enabled_servers
        let explicit_mcp_filter = has_explicit_mcp_server_list(enabled_servers);
        let mut dedup_servers: Vec<String> = Vec::new();
        for raw_srv in task.servers {
            let trimmed = raw_srv.trim();
            if trimmed.is_empty() {
                continue;
            }
            let canonical = if trimmed.eq_ignore_ascii_case("board") {
                Some("board".to_string())
            } else if !explicit_mcp_filter {
                Some(trimmed.to_ascii_lowercase())
            } else {
                enabled_servers
                    .iter()
                    .find(|e| e.eq_ignore_ascii_case(trimmed))
                    .cloned()
            };
            if let Some(srv) = canonical
                && !dedup_servers.iter().any(|s| s.eq_ignore_ascii_case(&srv))
            {
                dedup_servers.push(srv);
            }
        }

        // Prune redundant servers when > 3 BEFORE filtering skills so bloated servers
        // cannot smuggle mismatched skills into `resolved_docs`.
        if dedup_servers.len() > 3 {
            let context_text = format!(
                "{} {}",
                task.objective,
                task.expected_outputs.join(" ")
            );
            let mentioned = extract_servers_from_text(&context_text, enabled_servers);
            let folded_ctx = fold_vietnamese_ascii(&context_text);

            let mut pruned: Vec<String> = dedup_servers
                .iter()
                .filter(|srv| {
                    let srv_folded = fold_vietnamese_ascii(srv);
                    mentioned.iter().any(|m| m.eq_ignore_ascii_case(srv))
                        || contains_whole_phrase_folded(&folded_ctx, &srv_folded)
                })
                .cloned()
                .collect();

            if pruned.is_empty() {
                let skill_servers: BTreeSet<String> = task
                    .assigned_skills
                    .iter()
                    .filter_map(|raw_skill| {
                        let trimmed = raw_skill.trim();
                        let sl = SkillStore::slugify(trimmed);
                        enabled_skills.iter().copied().find(|sk| {
                            sk.id == trimmed
                                || (!sl.is_empty()
                                    && (sk.id == sl
                                        || SkillStore::slugify(&sk.frontmatter.name) == sl))
                        })
                    })
                    .take(2)
                    .flat_map(skill_target_servers)
                    .collect();
                pruned = dedup_servers
                    .iter()
                    .filter(|srv| skill_servers.contains(&srv.to_ascii_lowercase()))
                    .cloned()
                    .collect();
            }

            if pruned.is_empty() && !dedup_servers.is_empty() {
                pruned.push(dedup_servers[0].clone());
            }
            dedup_servers = pruned;
        }

        // Resolve assigned_skills against enabled available_skills, drop unknowns & server mismatches, cap at 2
        let mut resolved_docs: Vec<&SkillDocument> = Vec::new();
        for raw_skill in task.assigned_skills {
            let trimmed = raw_skill.trim();
            if trimmed.is_empty() {
                continue;
            }
            let sl = SkillStore::slugify(trimmed);
            let found = enabled_skills.iter().copied().find(|sk| {
                sk.id == trimmed
                    || (!sl.is_empty()
                        && (sk.id == sl || SkillStore::slugify(&sk.frontmatter.name) == sl))
            });
            if let Some(doc) = found
                && !resolved_docs.iter().any(|d| d.id == doc.id)
                && skill_compatible_with_servers(doc, &dedup_servers)
            {
                resolved_docs.push(doc);
            }
        }
        resolved_docs.truncate(2);

        task.servers = dedup_servers;
        task.assigned_skills = resolved_docs.into_iter().map(|d| d.id.clone()).collect();
        task.model = task
            .model
            .take()
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("null"));
        cleaned.push(task);
    }

    if cleaned.is_empty() {
        return deterministic_swarm_plan(prompt, None, available_skills, enabled_servers);
    }

    let valid_keys: HashSet<String> = cleaned.iter().map(|t| t.agent_key.clone()).collect();
    let mut union_skills: Vec<String> = Vec::new();
    for task in &mut cleaned {
        let mut mapped_deps = Vec::new();
        for dep in &task.depends_on {
            let resolved = key_map
                .get(dep)
                .cloned()
                .unwrap_or_else(|| SkillStore::slugify(dep));
            if resolved != task.agent_key
                && valid_keys.contains(&resolved)
                && !mapped_deps.contains(&resolved)
            {
                mapped_deps.push(resolved);
            }
        }
        task.depends_on = mapped_deps;
        for sk in &task.assigned_skills {
            if !union_skills.contains(sk) {
                union_skills.push(sk.clone());
            }
        }
    }
    plan.selected_skills = union_skills;
    plan.tasks = cleaned;
    plan
}

fn build_execution_waves(workers: &[SwarmAgentNode]) -> Vec<Vec<String>> {
    let known: HashSet<&str> = workers.iter().map(|w| w.agent_key.as_str()).collect();
    let mut remaining: Vec<&SwarmAgentNode> = workers.iter().collect();
    let mut completed: HashSet<String> = HashSet::new();
    let mut waves = Vec::new();

    while !remaining.is_empty() {
        let mut ready = Vec::new();
        let mut next_remaining = Vec::new();

        for w in remaining {
            let deps_met = w
                .depends_on
                .iter()
                .filter(|d| known.contains(d.as_str()))
                .all(|d| completed.contains(d));
            if deps_met {
                ready.push(w.agent_key.clone());
            } else {
                next_remaining.push(w);
            }
        }

        // Break any dependency cycles safely by picking the node with fewest unmet deps.
        if ready.is_empty() && !next_remaining.is_empty() {
            let best_idx = next_remaining
                .iter()
                .enumerate()
                .min_by_key(|(_, w)| {
                    w.depends_on
                        .iter()
                        .filter(|d| known.contains(d.as_str()) && !completed.contains(*d))
                        .count()
                })
                .map(|(i, _)| i)
                .unwrap_or(0);
            let forced = next_remaining.remove(best_idx);
            ready.push(forced.agent_key.clone());
        }

        for k in &ready {
            completed.insert(k.clone());
        }
        waves.push(ready);
        remaining = next_remaining;
    }

    waves
}

fn first_failed_dependency(
    worker: &SwarmAgentNode,
    current_agents: &[SwarmAgentNode],
) -> Option<String> {
    worker.depends_on.iter().find_map(|dep| {
        current_agents
            .iter()
            .any(|a| {
                a.agent_key == *dep
                    && a.role == SwarmAgentRole::Subagent
                    && matches!(a.status, SwarmAgentStatus::Failed | SwarmAgentStatus::Skipped)
            })
            .then(|| dep.clone())
    })
}

fn collect_upstream_outputs(
    agents: &[SwarmAgentNode],
    depends_on: &[String],
) -> Vec<(String, String, Vec<String>)> {
    let mut out = Vec::new();
    for dep in depends_on {
        if let Some(node) = agents
            .iter()
            .find(|a| a.agent_key == *dep && a.role == SwarmAgentRole::Subagent)
        {
            out.push((
                node.agent_key.clone(),
                node.output_summary.clone().unwrap_or_default(),
                node.artifacts.clone(),
            ));
        }
    }
    out
}

fn summarize_worker_outputs(workers: &[SwarmAgentNode]) -> String {
    workers
        .iter()
        .map(|w| {
            let summary = w
                .output_summary
                .as_deref()
                .unwrap_or("Không có tóm tắt");
            format!(
                "- `{}` ({}, attempt {}): {} [artifacts: {}]",
                w.agent_key,
                w.status.as_str(),
                w.attempt,
                summary,
                w.artifacts.len()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn has_non_empty_worker_output(
    workspace: &str,
    artifacts: &[String],
    expected_outputs: &[String],
) -> bool {
    let ws = Path::new(workspace);
    artifacts.iter().any(|art| {
        let p = Path::new(art);
        let resolved = if p.is_absolute() {
            p.to_path_buf()
        } else {
            ws.join(p)
        };
        std::fs::metadata(&resolved).is_ok_and(|m| m.is_file() && m.len() > 0)
    }) || expected_outputs.iter().any(|exp| {
        let trimmed = exp.trim();
        !trimmed.is_empty()
            && std::fs::metadata(ws.join(trimmed)).is_ok_and(|m| m.is_file() && m.len() > 0)
    })
}

// -----------------------------------------------------------------------------
// Sub-Agent Context Isolation & Verified Saved-Artifact Handoffs
// -----------------------------------------------------------------------------

/// Legacy global KB ceiling previously injected into every worker system prompt.
pub const LEGACY_WORKER_KB_MAX_CHARS: usize = 6_000;
/// Tightly bounded domain-relevant KB slice ceiling per isolated worker.
pub const ISOLATED_WORKER_KB_MAX_CHARS: usize = 1_200;
/// Maximum characters retained for a worker's objective inside its isolated brief.
pub const ISOLATED_WORKER_OBJECTIVE_MAX_CHARS: usize = 600;
/// Maximum characters retained for the distilled original user request intent.
pub const ISOLATED_WORKER_USER_INTENT_MAX_CHARS: usize = 240;
/// Maximum characters retained per distilled upstream worker handoff summary.
pub const ISOLATED_UPSTREAM_SUMMARY_MAX_CHARS: usize = 360;
/// Total character ceiling across all upstream handoffs injected into one worker.
pub const ISOLATED_UPSTREAM_TOTAL_MAX_CHARS: usize = 1_400;
/// Maximum characters retained for Evaluator rework feedback inside a rework prompt.
pub const ISOLATED_REWORK_FEEDBACK_MAX_CHARS: usize = 800;

/// Verified disk status for a single artifact or expected deliverable file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedArtifactStatus {
    pub path: String,
    pub byte_size: u64,
    pub verified_non_empty: bool,
    pub missing_or_empty: bool,
    pub is_expected: bool,
}

/// Verified artifact summary (`saved_files`) and Save-Early status for a worker.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerArtifactReport {
    pub saved_files: Vec<SavedArtifactStatus>,
    pub missing_or_empty_expected: Vec<String>,
    pub save_early_warning: Option<String>,
}

impl WorkerArtifactReport {
    pub fn has_verified_non_empty(&self) -> bool {
        self.saved_files.iter().any(|f| f.verified_non_empty)
    }

    pub fn format_compact(&self) -> String {
        format_saved_files_block(self, "Saved Artifacts (`saved_files`)")
    }
}

/// Compact, stripped inter-wave handoff emitted from one upstream dependency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DistilledUpstreamHandoff {
    pub agent_key: String,
    pub distilled_summary: String,
    pub saved_files: Vec<SavedArtifactStatus>,
    pub checkpoint_paths: Vec<String>,
    pub save_early_warning: Option<String>,
}

/// Result of assembling an isolated worker prompt with an immutable static system prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsolatedWorkerPrompt {
    pub system_prompt: String,
    pub user_prompt: String,
    pub selected_kb_chars: usize,
    pub upstream_handoffs: Vec<DistilledUpstreamHandoff>,
    pub own_artifact_report: WorkerArtifactReport,
}

fn resolve_artifact_path(workspace: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        workspace.join(p)
    }
}

fn normalize_artifact_key(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

fn path_matches_expected(workspace: &Path, candidate: &Path, expected_outputs: &[String]) -> bool {
    let cand_norm = normalize_artifact_key(candidate);
    let cand_name = candidate
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_ascii_lowercase());
    expected_outputs.iter().any(|exp| {
        let trimmed = exp.trim();
        if trimmed.is_empty() {
            return false;
        }
        let exp_resolved = resolve_artifact_path(workspace, trimmed);
        if normalize_artifact_key(&exp_resolved) == cand_norm {
            return true;
        }
        let exp_name = Path::new(trimmed)
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_ascii_lowercase());
        cand_name.is_some() && cand_name == exp_name
    })
}

fn stat_saved_artifact(display_path: String, resolved: &Path, is_expected: bool) -> SavedArtifactStatus {
    let byte_size = fs::metadata(resolved)
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .unwrap_or(0);
    let verified_non_empty = byte_size > 0;
    SavedArtifactStatus {
        path: display_path,
        byte_size,
        verified_non_empty,
        missing_or_empty: !verified_non_empty,
        is_expected,
    }
}

/// Checks every reported artifact and expected deliverable on disk and emits a
/// Save-Early warning whenever expected or reported files are missing or 0 bytes.
pub fn verify_saved_artifacts(
    workspace: &Path,
    reported_artifacts: &[String],
    expected_outputs: &[String],
) -> WorkerArtifactReport {
    let mut saved_files: Vec<SavedArtifactStatus> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();

    for raw in reported_artifacts {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let resolved = resolve_artifact_path(workspace, trimmed);
        let key = normalize_artifact_key(&resolved);
        if !seen.insert(key) {
            continue;
        }
        let is_expected = path_matches_expected(workspace, &resolved, expected_outputs);
        saved_files.push(stat_saved_artifact(
            trimmed.to_string(),
            &resolved,
            is_expected,
        ));
    }

    for raw in expected_outputs {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let resolved = resolve_artifact_path(workspace, trimmed);
        let key = normalize_artifact_key(&resolved);
        if seen.insert(key) {
            saved_files.push(stat_saved_artifact(trimmed.to_string(), &resolved, true));
        }
    }

    let missing_or_empty_expected: Vec<String> = expected_outputs
        .iter()
        .filter_map(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            let resolved = resolve_artifact_path(workspace, trimmed);
            let exists_non_empty = fs::metadata(&resolved)
                .ok()
                .is_some_and(|m| m.is_file() && m.len() > 0);
            if exists_non_empty {
                None
            } else {
                Some(trimmed.to_string())
            }
        })
        .collect();

    let missing_reported: Vec<String> = saved_files
        .iter()
        .filter(|f| f.missing_or_empty && !f.is_expected)
        .map(|f| f.path.clone())
        .collect();

    let save_early_warning = if !missing_or_empty_expected.is_empty() {
        Some(format!(
            "SAVE-EARLY WARNING: Expected deliverable(s) missing or 0 bytes on disk: {}. Save a valid non-empty file immediately before further exploration or edits; NEVER overwrite an existing valid file with a stub.",
            missing_or_empty_expected.join(", ")
        ))
    } else if !missing_reported.is_empty() {
        Some(format!(
            "SAVE-EARLY WARNING: Reported artifact(s) missing or 0 bytes on disk: {}. Re-save valid non-empty content before completing.",
            missing_reported.join(", ")
        ))
    } else {
        None
    };

    WorkerArtifactReport {
        saved_files,
        missing_or_empty_expected,
        save_early_warning,
    }
}

/// Formats verified `saved_files` status and optional Save-Early warning for prompts.
pub fn format_saved_files_block(report: &WorkerArtifactReport, heading: &str) -> String {
    if report.saved_files.is_empty() && report.save_early_warning.is_none() {
        return String::new();
    }
    let mut out = format!("{heading}:");
    for f in &report.saved_files {
        let status = if f.verified_non_empty {
            "verified_non_empty"
        } else {
            "missing_or_empty"
        };
        let exp_tag = if f.is_expected { ", expected" } else { "" };
        out.push_str(&format!(
            "\n- {} ({} bytes, {status}{exp_tag})",
            f.path, f.byte_size
        ));
    }
    if let Some(ref warn) = report.save_early_warning {
        out.push_str(&format!("\n{warn}"));
    }
    out
}

fn line_looks_like_html_blob(trimmed_lower: &str) -> bool {
    const HTML_MARKERS: &[&str] = &[
        "<!doctype",
        "<html",
        "<head>",
        "<head ",
        "<body>",
        "<body ",
        "<script",
        "<style",
        "<div",
        "<span",
        "<table",
        "<thead",
        "<tbody",
        "<tr",
        "<td",
        "<th",
        "<section",
        "<article",
        "<meta ",
        "<link ",
        "<iframe",
        "</div>",
        "</table>",
        "</body>",
        "</html>",
        "</script>",
        "</style>",
    ];
    HTML_MARKERS.iter().any(|m| trimmed_lower.contains(m))
}

fn line_looks_like_json_blob(trimmed: &str) -> bool {
    if (trimmed.starts_with('{') && trimmed.len() >= 80)
        || (trimmed.starts_with('[') && trimmed.len() >= 80)
    {
        return true;
    }
    let kv_pairs = trimmed.matches("\":").count() + trimmed.matches("\" :").count();
    (trimmed.starts_with('{') || trimmed.starts_with('[')) && kv_pairs >= 2
}

fn line_looks_like_search_dump(trimmed_lower: &str) -> bool {
    const SEARCH_PREFIXES: &[&str] = &[
        "search results:",
        "web search results:",
        "raw search:",
        "snippet:",
        "url: http",
        "source url:",
        "http/1.",
        "http/2 ",
        "content-type:",
        "set-cookie:",
        "status_code=",
        "status=",
        "curl ",
        "wget ",
    ];
    if SEARCH_PREFIXES
        .iter()
        .any(|p| trimmed_lower.starts_with(p))
    {
        return true;
    }
    let url_count = trimmed_lower.matches("http://").count()
        + trimmed_lower.matches("https://").count();
    url_count >= 2
}

fn line_looks_like_transcript(trimmed_lower: &str) -> bool {
    const TRANSCRIPT_PREFIXES: &[&str] = &[
        "discussion history:",
        "chat history:",
        "transcript:",
        "swarm_messages",
        "message #",
        "user:",
        "assistant:",
        "[user]:",
        "[assistant]:",
        "[coordinator]:",
        "[orchestrator]:",
    ];
    if TRANSCRIPT_PREFIXES
        .iter()
        .any(|p| trimmed_lower.starts_with(p))
    {
        return true;
    }
    if let Some(rest) = trimmed_lower
        .strip_prefix("turn ")
        .or_else(|| trimmed_lower.strip_prefix("[turn "))
        && rest.chars().next().is_some_and(|c| c.is_ascii_digit())
    {
        return true;
    }
    false
}

fn push_marker_dedup(out: &mut Vec<String>, marker: &str) {
    if out.last().map(|s| s.as_str()) != Some(marker) {
        out.push(marker.to_string());
    }
}

/// Strips raw search dumps, HTML/JSON blobs, oversized fenced blocks, and
/// discussion/transcript history before placing text into an isolated worker prompt.
pub fn strip_raw_dumps_and_blobs(text: &str) -> String {
    if text.trim().is_empty() {
        return String::new();
    }
    let mut out: Vec<String> = Vec::new();
    let mut in_fence = false;
    let mut fence_lines: Vec<&str> = Vec::new();
    let mut in_xml_drop: Option<&'static str> = None;
    let mut json_depth: i32 = 0;
    let mut json_lines: Vec<&str> = Vec::new();
    let mut prev_blank = false;

    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        let lower = trimmed.to_ascii_lowercase();

        if let Some(end_tag) = in_xml_drop {
            if lower.contains(end_tag) {
                in_xml_drop = None;
            }
            continue;
        }
        if lower.contains("<prior_conversation_context>") {
            if !lower.contains("</prior_conversation_context>") {
                in_xml_drop = Some("</prior_conversation_context>");
            }
            continue;
        }
        if lower.contains("<raw_search>") {
            if !lower.contains("</raw_search>") {
                in_xml_drop = Some("</raw_search>");
            }
            push_marker_dedup(&mut out, "[omitted search dump]");
            continue;
        }
        if lower.contains("<search_results>") {
            if !lower.contains("</search_results>") {
                in_xml_drop = Some("</search_results>");
            }
            push_marker_dedup(&mut out, "[omitted search dump]");
            continue;
        }
        if lower.contains("<discussion_history>") {
            if !lower.contains("</discussion_history>") {
                in_xml_drop = Some("</discussion_history>");
            }
            continue;
        }

        if trimmed.starts_with("```") {
            if in_fence {
                in_fence = false;
                let joined_len: usize = fence_lines.iter().map(|l| l.len() + 1).sum();
                let is_noisy = fence_lines.len() > 4
                    || joined_len > 240
                    || fence_lines.iter().any(|l| {
                        let lt = l.trim();
                        let ll = lt.to_ascii_lowercase();
                        line_looks_like_html_blob(&ll)
                            || line_looks_like_json_blob(lt)
                            || line_looks_like_search_dump(&ll)
                    });
                if is_noisy {
                    push_marker_dedup(&mut out, "[omitted raw block]");
                } else {
                    for l in fence_lines.drain(..) {
                        out.push(l.to_string());
                    }
                }
                fence_lines.clear();
            } else {
                in_fence = true;
                fence_lines.clear();
            }
            prev_blank = false;
            continue;
        }
        if in_fence {
            fence_lines.push(raw_line);
            continue;
        }

        if json_depth > 0 {
            let opens = trimmed.matches(['{', '[']).count() as i32;
            let closes = trimmed.matches(['}', ']']).count() as i32;
            json_depth += opens - closes;
            json_lines.push(raw_line);
            if json_depth <= 0 {
                json_depth = 0;
                let total_chars: usize = json_lines.iter().map(|l| l.len() + 1).sum();
                let looks_json = json_lines.iter().any(|l| l.contains("\":"));
                if (json_lines.len() > 3 && looks_json) || (total_chars > 140 && looks_json) {
                    push_marker_dedup(&mut out, "[omitted JSON blob]");
                } else {
                    for l in json_lines.drain(..) {
                        out.push(l.to_string());
                    }
                }
                json_lines.clear();
            }
            prev_blank = false;
            continue;
        }

        if trimmed.is_empty() {
            if !prev_blank && !out.is_empty() {
                out.push(String::new());
                prev_blank = true;
            }
            continue;
        }

        if line_looks_like_transcript(&lower) {
            continue;
        }
        if line_looks_like_html_blob(&lower) {
            push_marker_dedup(&mut out, "[omitted HTML blob]");
            prev_blank = false;
            continue;
        }
        if line_looks_like_json_blob(trimmed) {
            push_marker_dedup(&mut out, "[omitted JSON blob]");
            prev_blank = false;
            continue;
        }
        if (trimmed == "{" || trimmed == "[" || trimmed.starts_with("{\"") || trimmed.starts_with("[{"))
            && trimmed.matches(['{', '[']).count() > trimmed.matches(['}', ']']).count()
        {
            json_depth = (trimmed.matches(['{', '[']).count()
                - trimmed.matches(['}', ']']).count()) as i32;
            json_lines.clear();
            json_lines.push(raw_line);
            prev_blank = false;
            continue;
        }
        if line_looks_like_search_dump(&lower) {
            push_marker_dedup(&mut out, "[omitted search dump]");
            prev_blank = false;
            continue;
        }

        out.push(raw_line.trim_end().to_string());
        prev_blank = false;
    }

    if in_fence && !fence_lines.is_empty() {
        push_marker_dedup(&mut out, "[omitted raw block]");
    }
    if json_depth > 0 && !json_lines.is_empty() {
        push_marker_dedup(&mut out, "[omitted JSON blob]");
    }

    while out.last().is_some_and(|s| s.is_empty()) {
        out.pop();
    }
    out.join("\n")
}

/// Distills one upstream worker's output into a compact inter-wave handoff containing
/// stripped high-signal summary text, explicit checkpoint paths, verified disk
/// `saved_files` status, and any Save-Early warning.
pub fn distill_upstream_handoff(
    agent_key: &str,
    raw_summary: &str,
    reported_artifacts: &[String],
    expected_outputs: &[String],
    workspace: &Path,
    max_summary_chars: usize,
) -> DistilledUpstreamHandoff {
    let report = verify_saved_artifacts(workspace, reported_artifacts, expected_outputs);
    let mut checkpoint_paths: Vec<String> = Vec::new();
    let mut seen_cp: BTreeSet<String> = BTreeSet::new();
    for f in &report.saved_files {
        if f.verified_non_empty && seen_cp.insert(normalize_artifact_key(Path::new(&f.path))) {
            checkpoint_paths.push(f.path.clone());
        }
    }

    let stripped = strip_raw_dumps_and_blobs(raw_summary);
    let compact_lines: Vec<&str> = stripped
        .lines()
        .map(|l| l.trim())
        .filter(|l| {
            !l.is_empty()
                && !matches!(
                    *l,
                    "[omitted raw block]"
                        | "[omitted HTML blob]"
                        | "[omitted JSON blob]"
                        | "[omitted search dump]"
                )
        })
        .collect();

    let distilled_summary = if compact_lines.is_empty() {
        if raw_summary.trim().is_empty() {
            "No text summary produced.".to_string()
        } else {
            "Verbose/raw upstream output omitted; use verified saved_files/checkpoints on disk."
                .to_string()
        }
    } else {
        let joined = compact_lines.join(" | ");
        context::truncate_for_prompt(&joined, max_summary_chars.max(64))
    };

    DistilledUpstreamHandoff {
        agent_key: agent_key.to_string(),
        distilled_summary,
        saved_files: report.saved_files,
        checkpoint_paths,
        save_early_warning: report.save_early_warning,
    }
}

fn insert_domain_aliases(map: &mut BTreeMap<String, usize>, token: &str, weight: usize) {
    let aliases: &[&str] = match token {
        "word" | "docx" | "wordcraft" => &["word", "docx", "wordcraft", "ooxml"],
        "excel" | "grid" | "xlsx" | "gridcraft" | "spreadsheet" => {
            &["excel", "grid", "xlsx", "gridcraft", "spreadsheet"]
        }
        "pptx" | "deck" | "deckcraft" | "slide" | "slides" | "presentation" => {
            &["pptx", "deck", "deckcraft", "slide", "presentation"]
        }
        "pdf" | "pdfcraft" | "ocr" => &["pdf", "pdfcraft", "ocr"],
        "cad" | "dwg" | "dxf" | "cadcraft" => &["cad", "dwg", "dxf", "cadcraft"],
        "photo" | "photocraft" | "svg" => &["photo", "photocraft", "svg"],
        _ => &[],
    };
    for a in aliases {
        let entry = map.entry((*a).to_string()).or_insert(0);
        if *entry < weight {
            *entry = weight;
        }
    }
}

fn expand_domain_keywords(
    worker: &SwarmAgentNode,
    expected_outputs: &[String],
) -> BTreeMap<String, usize> {
    const STOPWORDS: &[&str] = &[
        "the", "and", "for", "with", "from", "that", "this", "into", "using", "based", "file",
        "files", "output", "outputs", "report", "data", "task", "make", "create", "build", "save",
        "all", "your", "must", "should", "will", "not", "only", "cua", "cac", "cho", "voi", "tao",
        "lam", "xuat", "theo", "trong", "nhung", "duoc", "khong", "hay", "lap", "ban",
    ];
    let stop: HashSet<&str> = STOPWORDS.iter().copied().collect();

    let mut weights: BTreeMap<String, usize> = BTreeMap::new();
    let mut push_weighted = |s: &str, weight: usize, expand_aliases: bool| {
        let folded = fold_vietnamese_ascii(s);
        for tok in folded.split(|c: char| !c.is_ascii_alphanumeric()) {
            let t = tok.trim();
            if t.len() >= 3 && !stop.contains(t) {
                let entry = weights.entry(t.to_string()).or_insert(0);
                if *entry < weight {
                    *entry = weight;
                }
                if expand_aliases {
                    insert_domain_aliases(&mut weights, t, weight);
                }
            }
        }
    };

    // Primary ownership signals carry higher weight so incidental input filenames
    // in `objective` (e.g. "from forecast.xlsx") cannot hijack the worker's KB slice.
    let mut has_primary_domain = false;
    for srv in &worker.servers {
        let t = srv.trim().to_ascii_lowercase();
        if !t.is_empty() && t != "board" {
            has_primary_domain = true;
            push_weighted(&t, 3, true);
        }
    }
    for exp in expected_outputs {
        if !exp.trim().is_empty() {
            has_primary_domain = true;
            push_weighted(exp, 3, true);
        }
    }
    for sk in &worker.assigned_skills {
        push_weighted(sk, 3, true);
    }
    push_weighted(&worker.agent_key, 3, true);
    push_weighted(&worker.name, 2, true);
    push_weighted(&worker.objective, 1, !has_primary_domain);
    weights
}

fn split_kb_into_chunks(kb_block: &str) -> Vec<String> {
    let cleaned = strip_raw_dumps_and_blobs(kb_block);
    if cleaned.trim().is_empty() {
        return Vec::new();
    }
    if cleaned.contains("[Citation:") {
        let mut chunks = Vec::new();
        let mut current = String::new();
        for line in cleaned.lines() {
            if line.trim_start().starts_with("[Citation:") && !current.trim().is_empty() {
                chunks.push(current.trim().to_string());
                current.clear();
            }
            current.push_str(line);
            current.push('\n');
        }
        if !current.trim().is_empty() {
            chunks.push(current.trim().to_string());
        }
        chunks
    } else {
        cleaned
            .split("\n\n")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect()
    }
}

/// Selects a tightly bounded, domain-relevant slice of global `kb_block` for one worker.
/// Never injects `<prior_conversation_context>` transcripts or unrelated domain chunks.
pub fn select_domain_relevant_kb_slice(
    kb_block: &str,
    worker: &SwarmAgentNode,
    expected_outputs: &[String],
    max_chars: usize,
) -> String {
    if kb_block.trim().is_empty() || max_chars == 0 {
        return String::new();
    }
    let keywords = expand_domain_keywords(worker, expected_outputs);
    if keywords.is_empty() {
        return String::new();
    }

    let chunks = split_kb_into_chunks(kb_block);
    let mut scored: Vec<(usize, usize, String)> = Vec::new();
    for (idx, chunk) in chunks.into_iter().enumerate() {
        let folded = fold_vietnamese_ascii(&chunk);
        let chunk_tokens: HashSet<&str> = folded
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|t| t.len() >= 3)
            .collect();
        let score: usize = keywords
            .iter()
            .filter(|(k, _)| chunk_tokens.contains(k.as_str()))
            .map(|(_, w)| *w)
            .sum();
        if score > 0 {
            scored.push((score, idx, chunk));
        }
    }
    if scored.is_empty() {
        return String::new();
    }

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let mut out = String::new();
    for (_, _, chunk) in scored {
        if out.len() >= max_chars {
            break;
        }
        let sep_len = if out.is_empty() { 0 } else { 2 };
        let remaining = max_chars.saturating_sub(out.len() + sep_len);
        if remaining < 48 {
            break;
        }
        let clipped = context::truncate_for_prompt(&chunk, remaining);
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&clipped);
    }

    context::truncate_for_prompt(&out, max_chars)
}

/// Condenses the original user prompt so every worker does not repeat multi-paragraph requests.
pub fn distill_user_request_for_worker(user_prompt: &str, max_chars: usize) -> String {
    let stripped = strip_raw_dumps_and_blobs(user_prompt);
    let first_non_empty = stripped
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if first_non_empty.is_empty() {
        return "See assigned objective.".to_string();
    }
    context::truncate_for_prompt(&first_non_empty, max_chars.max(48))
}

/// Builds a deterministic, isolated worker prompt with:
/// - immutable static `system_prompt` prefix (global 6,000-char KB moved out),
/// - distilled role, objective, and request intent,
/// - explicit input, expected output, and checkpoint file paths,
/// - compact distilled upstream handoffs strictly filtered to `worker.depends_on`,
/// - verified disk `saved_files` status and Save-Early warnings (both upstream and rework),
/// - tightly bounded domain-relevant KB slice (`<= ISOLATED_WORKER_KB_MAX_CHARS`).
#[allow(clippy::too_many_arguments)]
pub fn build_isolated_worker_prompt(
    static_system_prompt: &str,
    worker: &SwarmAgentNode,
    workspace: &Path,
    input_path: Option<&str>,
    user_prompt: &str,
    kb_block: &str,
    expected_outputs: &[String],
    upstream_outputs: &[(String, String, Vec<String>)],
    expected_outputs_by_key: &HashMap<String, Vec<String>>,
    rework_feedback: Option<&str>,
) -> IsolatedWorkerPrompt {
    let allowed_deps: BTreeSet<&str> = worker.depends_on.iter().map(|s| s.as_str()).collect();
    let mut upstream_handoffs: Vec<DistilledUpstreamHandoff> = Vec::new();
    let mut checkpoint_paths: Vec<String> = Vec::new();
    let mut seen_cp: BTreeSet<String> = BTreeSet::new();

    for (dep_key, raw_summary, arts) in upstream_outputs {
        // Strict isolation: NEVER inject unrelated workers' outputs.
        if !allowed_deps.contains(dep_key.as_str()) {
            continue;
        }
        let dep_expected = expected_outputs_by_key
            .get(dep_key)
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        let handoff = distill_upstream_handoff(
            dep_key,
            raw_summary,
            arts,
            dep_expected,
            workspace,
            ISOLATED_UPSTREAM_SUMMARY_MAX_CHARS,
        );
        for cp in &handoff.checkpoint_paths {
            if seen_cp.insert(normalize_artifact_key(Path::new(cp))) {
                checkpoint_paths.push(cp.clone());
            }
        }
        upstream_handoffs.push(handoff);
    }

    let own_artifact_report = verify_saved_artifacts(workspace, &worker.artifacts, expected_outputs);
    for f in &own_artifact_report.saved_files {
        if f.verified_non_empty && seen_cp.insert(normalize_artifact_key(Path::new(&f.path))) {
            checkpoint_paths.push(f.path.clone());
        }
    }

    let distilled_objective =
        context::truncate_for_prompt(worker.objective.trim(), ISOLATED_WORKER_OBJECTIVE_MAX_CHARS);
    let distilled_request =
        distill_user_request_for_worker(user_prompt, ISOLATED_WORKER_USER_INTENT_MAX_CHARS);
    let ws_display = workspace.to_string_lossy();

    let mut brief = format!(
        "Role: {} (`{}`)\nObjective: {}\nRequest Context: {}\nWorkspace: {}\nInput Path: {}",
        worker.name,
        worker.agent_key,
        distilled_objective,
        distilled_request,
        ws_display,
        input_path.unwrap_or("none")
    );

    if !expected_outputs.is_empty() {
        brief.push_str(&format!(
            "\nExpected Outputs: {}",
            expected_outputs.join(", ")
        ));
    }
    if !checkpoint_paths.is_empty() {
        brief.push_str(&format!(
            "\nCheckpoint Paths: {}",
            checkpoint_paths.join(", ")
        ));
    }

    if rework_feedback.is_some()
        || !own_artifact_report.saved_files.is_empty()
        || own_artifact_report.save_early_warning.is_some()
    {
        let block = own_artifact_report.format_compact();
        if !block.is_empty() {
            brief.push_str(&format!("\n\n{block}"));
        }
        if rework_feedback.is_some() && own_artifact_report.has_verified_non_empty() {
            brief.push_str(
                "\nRework Safety: Open and update existing verified_non_empty file(s) on disk; NEVER overwrite valid files with stubs or leave rework unsaved.",
            );
        }
    }

    if !upstream_handoffs.is_empty() {
        let mut upstream_section = String::from("\n\nUpstream Handoffs (depends_on only):");
        let mut used = 0usize;
        for h in &upstream_handoffs {
            if used >= ISOLATED_UPSTREAM_TOTAL_MAX_CHARS {
                break;
            }
            let mut entry = format!("\n- `{}`: {}", h.agent_key, h.distilled_summary);
            if !h.saved_files.is_empty() {
                let files_inline = h
                    .saved_files
                    .iter()
                    .map(|f| {
                        let flag = if f.verified_non_empty {
                            "verified_non_empty"
                        } else {
                            "missing_or_empty"
                        };
                        format!("{} ({} bytes, {flag})", f.path, f.byte_size)
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                entry.push_str(&format!("\n  saved_files: {files_inline}"));
            }
            if !h.checkpoint_paths.is_empty() {
                entry.push_str(&format!("\n  checkpoints: {}", h.checkpoint_paths.join(", ")));
            }
            if let Some(ref warn) = h.save_early_warning {
                entry.push_str(&format!("\n  {warn}"));
            }
            let remaining = ISOLATED_UPSTREAM_TOTAL_MAX_CHARS.saturating_sub(used);
            let clipped = context::truncate_for_prompt(&entry, remaining);
            used += clipped.len();
            upstream_section.push_str(&clipped);
        }
        brief.push_str(&upstream_section);
    }

    let (session_handoff_blocks, remaining_kb) = extract_session_handoff_blocks(kb_block);
    let kb_slice = select_domain_relevant_kb_slice(
        &remaining_kb,
        worker,
        expected_outputs,
        ISOLATED_WORKER_KB_MAX_CHARS,
    );
    let selected_kb_chars = kb_slice.len();
    if !kb_slice.is_empty() {
        brief.push_str(&format!("\n\n<knowledge_slice>\n{kb_slice}\n</knowledge_slice>"));
    }
    for block in session_handoff_blocks {
        brief.push_str("\n\n");
        brief.push_str(&block);
    }

    if let Some(fb) = rework_feedback {
        let stripped_fb = strip_raw_dumps_and_blobs(fb);
        let compact_fb = if stripped_fb.trim().is_empty() {
            context::truncate_for_prompt(fb.trim(), ISOLATED_REWORK_FEEDBACK_MAX_CHARS)
        } else {
            context::truncate_for_prompt(stripped_fb.trim(), ISOLATED_REWORK_FEEDBACK_MAX_CHARS)
        };
        brief.push_str(&format!(
            "\n\n[EVALUATOR REWORK FEEDBACK - ATTEMPT {}]\n{}\nAddress every point and save updated deliverables to disk before finishing.",
            worker.attempt, compact_fb
        ));
    }

    IsolatedWorkerPrompt {
        system_prompt: static_system_prompt.to_string(),
        user_prompt: brief,
        selected_kb_chars,
        upstream_handoffs,
        own_artifact_report,
    }
}

/// Repairs or synthesizes missing/malformed YAML frontmatter on an LLM-generated
/// [`LlmSkillProposalPayload`] before validating via [`parse_skill_markdown`].
fn repair_skill_proposal_payload(
    mut payload: LlmSkillProposalPayload,
) -> Option<LlmSkillProposalPayload> {
    let raw = payload.proposed_content.trim();
    if raw.is_empty() {
        return None;
    }
    if payload.skill_name.trim().is_empty() {
        let slug = SkillStore::slugify(&payload.title);
        payload.skill_name = if slug.is_empty() {
            "swarm-skill".to_string()
        } else {
            slug
        };
    }

    let slug = SkillStore::slugify(&payload.skill_name);
    let fallback_slug = if slug.is_empty() {
        "swarm-skill".to_string()
    } else {
        slug
    };

    let normalized = raw.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    if let Ok((mut fm, body)) = parse_skill_markdown(&normalized, Some(&fallback_slug)) {
        if !normalized.trim_start().starts_with("---") {
            if fm.description.trim().is_empty() {
                fm.description = if !payload.rationale.trim().is_empty() {
                    payload.rationale.trim().to_string()
                } else {
                    payload.title.trim().to_string()
                };
            }
            if let Ok(rendered) = render_skill_markdown(&fm, &body) {
                payload.proposed_content = rendered;
            }
        }
        return Some(payload);
    }

    // Attempt repair when frontmatter starts with `---` but is unclosed or malformed.
    let lines: Vec<&str> = normalized.split('\n').collect();
    if lines.first().is_some_and(|l| l.trim() == "---") {
        // Look for first markdown heading (`# `) or blank line separating YAML from body.
        let split_at = lines[1..]
            .iter()
            .position(|l| l.trim_start().starts_with('#') || l.trim().is_empty())
            .map(|idx| idx + 1);
        if let Some(pos) = split_at {
            let mut candidate = String::from("---\n");
            candidate.push_str(&lines[1..pos].join("\n"));
            candidate.push_str("\n---\n");
            candidate.push_str(&lines[pos..].join("\n"));
            if parse_skill_markdown(&candidate, Some(&fallback_slug)).is_ok() {
                payload.proposed_content = candidate;
                return Some(payload);
            }
        }
    }

    // Last-resort synthesis: strip broken `---` header lines if present and wrap body with valid frontmatter.
    let body_text = if lines.first().is_some_and(|l| l.trim() == "---") {
        let body_start = lines[1..]
            .iter()
            .position(|l| l.trim_start().starts_with('#'))
            .map(|idx| idx + 1)
            .unwrap_or(1);
        lines[body_start..].join("\n").trim().to_string()
    } else {
        normalized
    };
    if body_text.is_empty() {
        return None;
    }
    let desc = if !payload.rationale.trim().is_empty() {
        payload.rationale.trim().to_string()
    } else if !payload.title.trim().is_empty() {
        payload.title.trim().to_string()
    } else {
        format!("Skill guidance for {fallback_slug}")
    };
    let fm = SkillFrontmatter {
        name: fallback_slug,
        description: desc,
        allowed_tools: Vec::new(),
        tags: vec!["swarm".to_string()],
        model: None,
        argument_hint: None,
        user_invocable: true,
        disable_model_invocation: false,
        version: "1.0.0".to_string(),
        enabled: true,
        extra: BTreeMap::new(),
    };
    let rendered = render_skill_markdown(&fm, &body_text).ok()?;
    if parse_skill_markdown(&rendered, Some(&payload.skill_name)).is_ok() {
        payload.proposed_content = rendered;
        Some(payload)
    } else {
        None
    }
}

const SWARM_CHECKLIST_HEADING: &str = "## Checklist Kiểm chứng & Bài học Swarm";

/// Merge `lesson_note` into an existing `## Checklist Kiểm chứng & Bài học Swarm`
/// section in-place (deduplicating bullet lines and collapsing any legacy duplicate
/// checklist blocks), or append the section once when absent.
fn merge_checklist_section_in_place(existing_body: &str, lesson_note: &str) -> String {
    let normalized = existing_body.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let target_norm = fold_vietnamese_ascii("Checklist Kiểm chứng & Bài học Swarm");

    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        let is_target = trimmed.strip_prefix("##").is_some_and(|rest| {
            !rest.starts_with('#') && fold_vietnamese_ascii(rest.trim()) == target_norm
        });
        if is_target {
            let start = i;
            let mut end = lines.len();
            let mut j = i + 1;
            while j < lines.len() {
                let t = lines[j].trim();
                let is_h1_or_h2 = t.starts_with("# ")
                    || t.strip_prefix("##").is_some_and(|rest| !rest.starts_with('#'));
                if is_h1_or_h2 {
                    end = j;
                    break;
                }
                j += 1;
            }
            ranges.push((start, end));
            i = end;
        } else {
            i += 1;
        }
    }

    if ranges.is_empty() {
        return format!(
            "{}\n\n{SWARM_CHECKLIST_HEADING}\n{lesson_note}\n",
            normalized.trim()
        );
    }

    let mut bullets: Vec<String> = Vec::new();
    let mut seen_norm: BTreeSet<String> = BTreeSet::new();
    for &(start, end) in &ranges {
        for line in &lines[start + 1..end] {
            let trimmed = line.trim();
            if !trimmed.is_empty() && seen_norm.insert(fold_vietnamese_ascii(trimmed)) {
                bullets.push(trimmed.to_string());
            }
        }
    }
    let note_trimmed = lesson_note.trim();
    if !note_trimmed.is_empty() && seen_norm.insert(fold_vietnamese_ascii(note_trimmed)) {
        bullets.push(note_trimmed.to_string());
    }

    let first_start = ranges[0].0;
    let mut out_lines: Vec<String> = Vec::new();
    let mut range_idx = 0;
    let mut idx = 0;
    while idx < lines.len() {
        if range_idx < ranges.len() && idx == ranges[range_idx].0 {
            if idx == first_start {
                out_lines.push(SWARM_CHECKLIST_HEADING.to_string());
                out_lines.extend(bullets.iter().cloned());
                out_lines.push(String::new());
            }
            idx = ranges[range_idx].1;
            range_idx += 1;
        } else {
            out_lines.push(lines[idx].to_string());
            idx += 1;
        }
    }

    format!("{}\n", out_lines.join("\n").trim())
}

fn normalize_finding_for_stagnation(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = true;
    let mut prev_digit = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_digit() {
            if !prev_digit {
                out.push('#');
                prev_digit = true;
                prev_space = false;
            }
        } else if ch.is_whitespace() {
            prev_digit = false;
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            prev_digit = false;
            prev_space = false;
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out.trim().to_string()
}

fn deterministic_skill_proposal(
    run: &SwarmRun,
    selected_skills: &[SkillDocument],
    messages: &[agent_types::SwarmMessage],
) -> Result<LlmSkillProposalPayload> {
    let had_rework = run.rework_round > 0
        || messages
            .iter()
            .any(|m| m.kind == SwarmMessageKind::Rework);

    let score_display = run
        .evaluation_score
        .map(|s| format!("{s}/100"))
        .unwrap_or_else(|| "Chưa xác định".to_string());

    // Extract concrete evaluation findings from the latest Evaluation message so fallback
    // lessons reflect real observed defects instead of generic boilerplate.
    let concrete_findings: Vec<String> = messages
        .iter()
        .rev()
        .find(|m| m.kind == SwarmMessageKind::Evaluation)
        .and_then(|m| m.metadata.as_ref())
        .and_then(|meta| meta.get("findings"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .take(2)
                .map(|s| {
                    let short: String = s.chars().take(180).collect();
                    if s.chars().count() > 180 {
                        format!("{short}…")
                    } else {
                        short
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    let lesson_note = if !concrete_findings.is_empty() {
        format!(
            "- Khắc phục triệt để các lỗi Evaluator ghi nhận ({score_display}, {} vòng rework): {}",
            run.rework_round,
            concrete_findings.join(" | "),
        )
    } else if had_rework {
        format!(
            "- Luôn thực hiện đối soát số liệu, kiểm tra tổng hợp và ghi rõ giả định kiểm chứng ngay từ vòng đầu (rút kinh nghiệm từ {} vòng rework, điểm đánh giá cuối: {score_display}).",
            run.rework_round,
        )
    } else {
        format!(
            "- Đảm bảo kiểm tra đầy đủ tệp đầu ra trong workspace và đính kèm tóm tắt đối soát (điểm đánh giá: {score_display}).",
        )
    };

    if let Some(primary) = selected_skills.first() {
        let fm = primary.frontmatter.clone();
        // Keep existing version so SkillStore::apply_proposal_markdown bumps patch cleanly.
        let updated_body = merge_checklist_section_in_place(&primary.body, &lesson_note);
        let rendered = render_skill_markdown(&fm, &updated_body)
            .map_err(|e| HarnessError::Io(std::io::Error::other(e.to_string())))?;

        Ok(LlmSkillProposalPayload {
            skill_name: primary.id.clone(),
            is_new_skill: false,
            title: format!("Bổ sung checklist kiểm chứng cho `{}`", primary.id),
            rationale: "Tổng hợp từ kết quả điều phối swarm và đánh giá chất lượng của Evaluator."
                .to_string(),
            diff_summary: "Cập nhật mục `Checklist Kiểm chứng & Bài học Swarm` tại chỗ (không nhân bản)."
                .to_string(),
            proposed_content: rendered,
        })
    } else {
        let slug = "swarm-quality-checklist".to_string();
        let fm = SkillFrontmatter {
            name: slug.clone(),
            description: "Quy trình phân rã công việc đa tác tử và checklist đối soát chất lượng đầu ra."
                .to_string(),
            allowed_tools: vec!["word__*".to_string(), "grid__*".to_string()],
            tags: vec!["swarm".to_string(), "quality".to_string(), "checklist".to_string()],
            model: None,
            argument_hint: Some("<yêu cầu công việc>".to_string()),
            user_invocable: true,
            disable_model_invocation: false,
            version: "1.0.0".to_string(),
            enabled: true,
            extra: BTreeMap::new(),
        };
        let body = format!(
            "# Quy trình Đảm bảo Chất lượng Đa tác tử\n\n\
            1. **Phân tích & đối soát dữ liệu đầu vào**:\n   - Trích xuất đầy đủ số liệu nguồn trước khi lập báo cáo.\n\
            2. **Kiểm chứng chéo trước khi bàn giao**:\n{lesson_note}\n"
        );
        let rendered = render_skill_markdown(&fm, &body)
            .map_err(|e| HarnessError::Io(std::io::Error::other(e.to_string())))?;

        Ok(LlmSkillProposalPayload {
            skill_name: slug,
            is_new_skill: true,
            title: "Đề xuất skill mới `swarm-quality-checklist`".to_string(),
            rationale: "Phiên swarm chưa có skill khớp sẵn; tạo skill chuẩn hóa quy trình đối soát."
                .to_string(),
            diff_summary: "Tạo mới skill `swarm-quality-checklist` (v1.0.0) kèm checklist kiểm chứng."
                .to_string(),
            proposed_content: rendered,
        })
    }
}

fn normalize_rework_targets(
    targets: Vec<ReworkDirective>,
    workers: &[SwarmAgentNode],
) -> Vec<ReworkDirective> {
    let subagents: Vec<&SwarmAgentNode> = workers
        .iter()
        .filter(|w| w.role == SwarmAgentRole::Subagent)
        .collect();
    if subagents.is_empty() {
        return Vec::new();
    }

    let fallback_key = subagents
        .iter()
        .find(|w| w.status == SwarmAgentStatus::Failed)
        .or_else(|| {
            subagents
                .iter()
                .find(|w| w.status != SwarmAgentStatus::Skipped)
        })
        .unwrap_or(&subagents[0])
        .agent_key
        .clone();

    let mut merged: BTreeMap<String, String> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();

    for directive in targets {
        let raw = directive.agent_key.trim();
        let resolved = if let Some(exact) = subagents.iter().find(|w| w.agent_key == raw) {
            exact.agent_key.clone()
        } else if let Some(ci) = subagents.iter().find(|w| {
            w.agent_key.eq_ignore_ascii_case(raw) || w.name.eq_ignore_ascii_case(raw)
        }) {
            ci.agent_key.clone()
        } else if subagents.len() == 1 {
            subagents[0].agent_key.clone()
        } else {
            fallback_key.clone()
        };

        let fb = directive.feedback.trim().to_string();
        if let Some(existing) = merged.get_mut(&resolved) {
            if !fb.is_empty() && !existing.contains(&fb) {
                if !existing.is_empty() {
                    existing.push_str("\n- ");
                }
                existing.push_str(&fb);
            }
        } else {
            order.push(resolved.clone());
            merged.insert(resolved, fb);
        }
    }

    order
        .into_iter()
        .map(|agent_key| {
            let feedback = merged.remove(&agent_key).unwrap_or_default();
            ReworkDirective {
                agent_key,
                feedback,
            }
        })
        .collect()
}

fn build_final_synthesis(
    run: &SwarmRun,
    workers: &[SwarmAgentNode],
    proposals: &[SkillImprovementProposal],
    final_approved: bool,
) -> String {
    let score_label = run
        .evaluation_score
        .map(|s| format!("{s}/100"))
        .unwrap_or_else(|| "Không xác định (lỗi kiểm định)".to_string());
    let mut out = String::new();
    if !final_approved || run.evaluation_score.is_none_or(|s| s < 60) {
        out.push_str(&format!(
            "> ⚠️ **Cảnh báo chất lượng Swarm**: Nhiệm vụ chưa đạt tiêu chuẩn hoàn thiện (Điểm Evaluator: **{score_label}**, Đạt: **{}**). Vui lòng kiểm tra nhận xét Evaluator và lịch sử lỗi bên dưới.\n\n",
            if final_approved { "Có" } else { "Chưa" }
        ));
    }
    out.push_str(&format!(
        "## Tổng hợp kết quả Swarm\n- **Mục tiêu**: {}\n- **Điểm đánh giá**: {score_label} (Vòng rework: {})\n",
        run.goal,
        run.rework_round
    ));
    if let Some(ref eval_sum) = run.evaluation_summary {
        out.push_str(&format!("- **Nhận xét Evaluator**: {eval_sum}\n"));
    }
    out.push_str("\n### Kết quả từng Subagent\n");
    for w in workers {
        out.push_str(&format!(
            "- **{}** (`{}`, lần {}): {}\n",
            w.name,
            w.agent_key,
            w.attempt,
            w.output_summary.as_deref().unwrap_or("")
        ));
        if !w.artifacts.is_empty() {
            out.push_str(&format!("  - Tệp đầu ra: {}\n", w.artifacts.join(", ")));
        }
    }
    if !proposals.is_empty() {
        out.push_str("\n### Đề xuất cải tiến Skill\n");
        for p in proposals {
            out.push_str(&format!(
                "- `{}` [{}]: {}\n",
                p.skill_name, p.status, p.title
            ));
        }
    }
    out
}

fn list_workspace_files_recursive(ws: &Path) -> Vec<String> {
    fn walk(dir: &Path, out: &mut Vec<String>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file() {
                out.push(p.to_string_lossy().to_string());
            } else if p.is_dir() {
                walk(&p, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(ws, &mut out);
    out.sort();
    out
}

async fn acquire_server_locks(
    ctx: &WorkerExecContext,
    mcp_servers: &[String],
    business_servers: &BTreeSet<String>,
) -> Vec<tokio::sync::OwnedMutexGuard<()>> {
    let mut ordered = BTreeSet::new();
    for s in mcp_servers {
        if s != "board" && !business_servers.contains(s) {
            ordered.insert(s.clone());
        }
    }
    let mut locks = Vec::with_capacity(ordered.len());
    {
        let mut map = ctx.server_locks.lock().await;
        for srv in ordered {
            let m = map
                .entry(srv)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone();
            locks.push(m);
        }
    }
    let mut guards = Vec::with_capacity(locks.len());
    for m in locks {
        guards.push(m.lock_owned().await);
    }
    guards
}

fn is_compact_pdf(cfg: &AppConfig, tools: &[ToolSpec]) -> bool {
    cfg.mcp
        .servers
        .get("pdf")
        .is_some_and(|c| c.args.iter().any(|a| a == "--compact"))
        || tools
            .iter()
            .any(|t| t.name == "pdf__tool_search" || t.name == "pdf__tool_call")
}

fn collect_used_servers(
    plan: Option<&SwarmPlan>,
    workers: &[SwarmAgentNode],
    cfg: &AppConfig,
) -> Vec<String> {
    let mut set = BTreeSet::new();
    if let Some(p) = plan {
        for t in &p.tasks {
            for s in &t.servers {
                set.insert(s.clone());
            }
        }
    }
    for w in workers {
        for s in &w.servers {
            set.insert(s.clone());
        }
    }
    if set.is_empty() {
        for (k, c) in &cfg.mcp.servers {
            if c.enabled {
                set.insert(k.clone());
            }
        }
        set.insert("board".to_string());
    }
    set.into_iter().collect()
}

fn preferred_tools_for_worker(
    skills: &[SkillDocument],
    mcp_servers: &[String],
) -> Vec<String> {
    let mut preferred = Vec::new();
    let mut push_unique = |name: String| {
        if !preferred.contains(&name) {
            preferred.push(name);
        }
    };

    for sk in skills {
        for pat in &sk.frontmatter.allowed_tools {
            push_unique(pat.clone());
        }
    }

    for srv in mcp_servers {
        push_unique(srv.clone());
    }

    preferred
}

fn is_save_or_export_tool(tool_name: &str) -> bool {
    let raw = tool_name
        .split_once("__")
        .map(|(_, t)| t)
        .unwrap_or(tool_name)
        .to_ascii_lowercase();
    raw.contains("save")
        || raw.contains("export")
        || raw.starts_with("write_")
        || raw == "markdown_to_docx"
        || raw == "spec_to_xlsx"
        || raw == "outline_to_pptx"
        || raw == "render_svg"
        || raw == "doc_combine"
        || raw == "doc_split"
        || raw == "create_banner"
        || raw == "create_icon_set"
        || raw == "generate_storyboard"
        || raw == "add_subtitles"
}

fn is_pure_read_or_open_tool(tool_name: &str) -> bool {
    let raw = tool_name
        .split_once("__")
        .map(|(_, t)| t)
        .unwrap_or(tool_name)
        .to_ascii_lowercase();
    if tool_name == "cad__render" || raw == "screenshot" || raw.ends_with("export") {
        return false;
    }
    [
        "read_",
        "get_",
        "list_",
        "inspect",
        "search",
        "find",
        "query",
        "open",
        "doc_open",
        "check_",
        "probe_",
        "evaluate_",
        "compare_",
        "describe_",
        "tool_search",
        "command_list",
    ]
    .iter()
    .any(|p| raw.starts_with(p) || raw == *p)
}

fn collect_written_artifacts(
    tool_name: &str,
    args: &Value,
    structured: Option<&Value>,
    workspace: &Path,
    artifacts: &mut Vec<String>,
) {
    if is_pure_read_or_open_tool(tool_name) {
        return;
    }

    let ws_canon = normalize_absolute_path(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let mut candidates: Vec<String> = Vec::new();
    let mut extract_from_obj = |obj: &serde_json::Map<String, Value>| {
        for key in [
            "output",
            "output_path",
            "out",
            "out_path",
            "out_dir",
            "dir",
            "path",
            "file",
            "file_path",
            "dest",
            "destination",
            "target",
            "save_path",
            "save_svg_path",
        ] {
            if let Some(s) = obj.get(key).and_then(|v| v.as_str()) {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    candidates.push(trimmed.to_string());
                }
            }
        }
    };

    if let Some(obj) = args.as_object() {
        extract_from_obj(obj);
        for nested_key in ["params", "arguments"] {
            if let Some(nested) = obj.get(nested_key).and_then(|v| v.as_object()) {
                extract_from_obj(nested);
            }
        }
        if let Some(arr) = obj
            .get("commands")
            .or_else(|| obj.get("steps"))
            .and_then(|v| v.as_array())
        {
            for item in arr {
                if let Some(nested) = item
                    .get("params")
                    .or_else(|| item.get("arguments"))
                    .and_then(|v| v.as_object())
                {
                    extract_from_obj(nested);
                }
            }
        }
    }
    if let Some(s_obj) = structured.and_then(|v| v.as_object()) {
        extract_from_obj(s_obj);
    }

    for raw in candidates {
        let p = Path::new(&raw);
        let abs = if p.is_absolute() {
            normalize_absolute_path(p).unwrap_or_else(|_| p.to_path_buf())
        } else {
            normalize_absolute_path(&ws_canon.join(p)).unwrap_or_else(|_| ws_canon.join(p))
        };
        if !abs.starts_with(&ws_canon) || !abs.exists() {
            continue;
        }
        if abs.is_file() {
            let s = abs.to_string_lossy().to_string();
            if !artifacts.contains(&s) {
                artifacts.push(s);
            }
        } else if abs.is_dir() {
            for f in list_workspace_files_recursive(&abs).into_iter().take(64) {
                if !artifacts.contains(&f) {
                    artifacts.push(f);
                }
            }
        }
    }
}

/// Extract the first balanced JSON object `{ ... }` from LLM text (stripping optional ```json fences).
pub fn extract_json_object(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    let candidate = if let Some(fence_start) = trimmed.find("```") {
        let after_ticks = &trimmed[fence_start + 3..];
        let after_lang = after_ticks
            .find('\n')
            .map(|i| &after_ticks[i + 1..])
            .unwrap_or(after_ticks);
        after_lang
            .find("```")
            .map(|end| &after_lang[..end])
            .unwrap_or(after_lang)
    } else {
        trimmed
    };

    let start = candidate.find('{')?;
    let slice = &candidate[start..];
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;

    for (idx, ch) in slice.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }

        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&slice[..=idx]);
                }
            }
            _ => {}
        }
    }
    None
}

/// Returns `true` when `status` represents an in-flight swarm execution phase.
pub fn is_swarm_status_active(status: SwarmStatus) -> bool {
    matches!(
        status,
        SwarmStatus::Analyzing
            | SwarmStatus::Planning
            | SwarmStatus::Executing
            | SwarmStatus::Reviewing
            | SwarmStatus::Evaluating
            | SwarmStatus::Reworking
            | SwarmStatus::ImprovingSkills
    )
}

/// If `chat_logs` is currently empty for `job.id`, seeds it from persisted `job.messages_json`
/// so appending a follow-up turn never hides earlier turns in the UI.
pub fn seed_chat_logs_from_job_messages(storage: &Storage, job: &Job) {
    let existing = match storage.list_chat_logs(&job.id) {
        Ok(logs) => logs,
        Err(_) => return,
    };
    if !existing.is_empty() {
        return;
    }
    let messages: Vec<Message> = serde_json::from_str(&job.messages_json).unwrap_or_default();
    let mut turn_no: i64 = 0;
    for msg in &messages {
        let trimmed = msg.content.trim();
        if trimmed.is_empty() {
            continue;
        }
        match msg.role {
            MessageRole::User => {
                turn_no += 1;
                let _ = storage.append_chat_log(&NewChatLogEntry::message(
                    &job.id,
                    turn_no.max(1),
                    "user",
                    &msg.content,
                ));
            }
            MessageRole::Assistant => {
                let _ = storage.append_chat_log(&NewChatLogEntry::message(
                    &job.id,
                    turn_no.max(1),
                    "assistant",
                    &msg.content,
                ));
            }
            MessageRole::System | MessageRole::Tool => {}
        }
    }
}

fn format_prior_conversation_context(job: &Job, current_prompt: &str) -> Option<String> {
    let messages: Vec<Message> = serde_json::from_str(&job.messages_json).unwrap_or_default();
    let mut visible: Vec<(&str, &str)> = messages
        .iter()
        .filter_map(|m| {
            let trimmed = m.content.trim();
            if trimmed.is_empty() {
                return None;
            }
            match m.role {
                MessageRole::User => Some(("User", trimmed)),
                MessageRole::Assistant => Some(("Coordinator", trimmed)),
                MessageRole::System | MessageRole::Tool => None,
            }
        })
        .collect();
    if let Some((role, content)) = visible.last()
        && *role == "User"
        && *content == current_prompt.trim()
    {
        visible.pop();
    }
    if visible.is_empty() {
        return None;
    }
    let start = visible.len().saturating_sub(6);
    let mut block = String::from("<prior_conversation_context>\n");
    for (role, content) in &visible[start..] {
        let clipped = context::truncate_for_prompt(content, 700);
        block.push_str(&format!("[{role}]: {clipped}\n\n"));
    }
    block.push_str("</prior_conversation_context>");
    Some(context::truncate_for_prompt(&block, 3_000))
}

fn compute_session_turn(storage: &Storage, job_id: &str, current_swarm_id: &str) -> i64 {
    let runs = match storage.list_swarm_runs_by_job(job_id) {
        Ok(r) => r,
        Err(_) => return 1,
    };
    if let Some(pos) = runs.iter().position(|r| r.id == current_swarm_id) {
        (pos + 1) as i64
    } else {
        (runs.len() + 1) as i64
    }
}

fn wave_index_map_from_waves(waves: &[Vec<String>]) -> HashMap<String, usize> {
    let mut map = HashMap::new();
    for (idx, wave) in waves.iter().enumerate() {
        for key in wave {
            map.insert(key.clone(), idx);
        }
    }
    map
}

fn merge_board_meta(mut base: Value, meta: &SwarmBoardMeta) -> Value {
    let meta_val = serde_json::to_value(meta).unwrap_or_else(|_| json!({}));
    if let (Some(base_obj), Some(meta_obj)) = (base.as_object_mut(), meta_val.as_object()) {
        for (k, v) in meta_obj {
            base_obj.insert(k.clone(), v.clone());
        }
        return base;
    }
    meta_val
}

fn collect_verified_nonempty_artifacts(
    workspace: &Path,
    workers: &[SwarmAgentNode],
) -> Vec<String> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut out = Vec::new();
    for w in workers {
        for art in &w.artifacts {
            let trimmed = art.trim();
            if trimmed.is_empty() {
                continue;
            }
            let p = Path::new(trimmed);
            let resolved = if p.is_absolute() {
                p.to_path_buf()
            } else {
                workspace.join(p)
            };
            if fs::metadata(&resolved).is_ok_and(|m| m.is_file() && m.len() > 0) {
                let norm = normalize_artifact_key(&resolved);
                if seen.insert(norm) {
                    out.push(resolved.to_string_lossy().to_string());
                }
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn emit_wave_checkpoint_and_handoff(
    storage: &Storage,
    swarm_id: &str,
    session_turn: i64,
    round: i64,
    wave_idx: usize,
    wave_keys: &[String],
    all_agents: &[SwarmAgentNode],
    workspace: &Path,
) -> Result<()> {
    let wave_workers: Vec<SwarmAgentNode> = all_agents
        .iter()
        .filter(|a| a.role == SwarmAgentRole::Subagent && wave_keys.contains(&a.agent_key))
        .cloned()
        .collect();
    if wave_workers.is_empty() {
        return Ok(());
    }
    let completed_subtasks: Vec<String> = wave_workers
        .iter()
        .filter(|w| w.status == SwarmAgentStatus::Completed)
        .map(|w| w.agent_key.clone())
        .collect();
    let failed_subtasks: Vec<String> = wave_workers
        .iter()
        .filter(|w| matches!(w.status, SwarmAgentStatus::Failed | SwarmAgentStatus::Skipped))
        .map(|w| w.agent_key.clone())
        .collect();
    let verified_artifacts = collect_verified_nonempty_artifacts(workspace, &wave_workers);

    let cp_meta = merge_board_meta(
        json!({
            "completedSubtasks": completed_subtasks,
            "failedSubtasks": failed_subtasks,
            "verifiedArtifacts": verified_artifacts,
        }),
        &SwarmBoardMeta {
            layer: Some(SwarmBoardLayer::Wave),
            session_turn: Some(session_turn),
            round: Some(round),
            wave_index: Some(wave_idx),
            artifact_count: Some(verified_artifacts.len()),
            ..Default::default()
        },
    );
    storage.append_swarm_message(
        swarm_id,
        "orchestrator",
        "all",
        SwarmMessageKind::Checkpoint,
        &format!(
            "Wave {wave_idx} checkpoint (round {round}): {}/{} completed, {} verified artifact(s).",
            completed_subtasks.len(),
            wave_workers.len(),
            verified_artifacts.len()
        ),
        Some(&cp_meta),
    )?;

    let mut summary_parts = Vec::new();
    for w in &wave_workers {
        let s = w
            .output_summary
            .as_deref()
            .map(|t| context::truncate_for_prompt(t.trim(), 160))
            .unwrap_or_else(|| w.status.as_str().to_string());
        summary_parts.push(format!("`{}` ({}): {s}", w.agent_key, w.status.as_str()));
    }
    let handoff_meta = merge_board_meta(
        json!({
            "completedSubtasks": completed_subtasks,
            "verifiedArtifacts": verified_artifacts,
        }),
        &SwarmBoardMeta {
            layer: Some(SwarmBoardLayer::Wave),
            session_turn: Some(session_turn),
            round: Some(round),
            wave_index: Some(wave_idx),
            artifact_count: Some(verified_artifacts.len()),
            ..Default::default()
        },
    );
    storage.append_swarm_message(
        swarm_id,
        "orchestrator",
        "all",
        SwarmMessageKind::Handoff,
        &format!(
            "Inter-wave handoff after wave {wave_idx} (round {round}): {}",
            summary_parts.join(" | ")
        ),
        Some(&handoff_meta),
    )?;
    Ok(())
}

/// Builds a bounded `<session_handoff>` XML block from prior `SwarmRun`s on `job.id`,
/// verified disk artifacts, latest `TaskCheckpoint`, `ExternalizedStateArtifact`, and
/// recent handoff/checkpoint board messages.
pub fn build_cross_session_handoff_context(
    storage: &Storage,
    scratch_dir: &Path,
    job: &Job,
    current_swarm_id: &str,
    current_prompt: &str,
) -> Option<String> {
    let all_runs = storage.list_swarm_runs_by_job(&job.id).unwrap_or_default();
    let prior_runs: Vec<&SwarmRun> = all_runs
        .iter()
        .filter(|r| r.id != current_swarm_id)
        .collect();
    let latest_cp = storage
        .get_latest_task_checkpoint(&job.id)
        .ok()
        .flatten();
    let ext_state = handoff::ExternalizedStateArtifact::load_from_scratch(scratch_dir, &job.id);
    let recent_handoffs = storage
        .list_latest_handoffs_for_job(&job.id, 3)
        .unwrap_or_default();

    if prior_runs.is_empty() && latest_cp.is_none() && ext_state.is_none() && recent_handoffs.is_empty() {
        return None;
    }

    let ws = Path::new(&job.workspace);
    let mut verified_artifacts: Vec<String> = Vec::new();
    let mut seen_art: BTreeSet<String> = BTreeSet::new();
    let mut add_verified = |raw: &str| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        let p = Path::new(trimmed);
        let resolved = if p.is_absolute() {
            p.to_path_buf()
        } else {
            ws.join(p)
        };
        if fs::metadata(&resolved).is_ok_and(|m| m.is_file() && m.len() > 0) {
            let key = normalize_artifact_key(&resolved);
            if seen_art.insert(key) {
                verified_artifacts.push(resolved.to_string_lossy().to_string());
            }
        }
    };

    let mut completed_subtasks: Vec<String> = Vec::new();
    let mut pending_subtasks: Vec<String> = Vec::new();
    let mut unresolved_findings: Vec<String> = Vec::new();
    let mut session_turn = prior_runs.len() as i64;
    let mut round = 0i64;
    let mut evaluation_score: Option<i64> = None;
    let mut parent_swarm_id = String::new();
    let mut goal = current_prompt.trim().to_string();
    let mut summary_parts: Vec<String> = Vec::new();

    if let Some(last_run) = prior_runs.last() {
        parent_swarm_id = last_run.id.clone();
        round = last_run.rework_round;
        evaluation_score = last_run.evaluation_score;
        if !last_run.goal.trim().is_empty() {
            goal = last_run.goal.clone();
        }
        if let Ok(agents) = storage.list_swarm_agents(&last_run.id) {
            for a in agents {
                if a.role != SwarmAgentRole::Subagent {
                    continue;
                }
                if a.status == SwarmAgentStatus::Completed {
                    if !completed_subtasks.contains(&a.agent_key) {
                        completed_subtasks.push(a.agent_key.clone());
                    }
                } else if !pending_subtasks.contains(&a.agent_key) {
                    pending_subtasks.push(a.agent_key.clone());
                }
                for art in &a.artifacts {
                    add_verified(art);
                }
            }
        }
        if let Some(ref eval_sum) = last_run.evaluation_summary
            && !eval_sum.trim().is_empty()
        {
            summary_parts.push(context::truncate_for_prompt(eval_sum.trim(), 240));
        } else if let Some(ref fout) = last_run.final_output
            && !fout.trim().is_empty()
        {
            summary_parts.push(context::truncate_for_prompt(fout.trim(), 240));
        }
    }

    if let Some(ref cp) = latest_cp {
        if let Ok(temp_files) = cp.parse_temp_files() {
            for f in temp_files {
                add_verified(&f);
            }
        }
        if let Ok(Some(state_val)) = cp.parse_handoff_state()
            && let Ok(pkt) = serde_json::from_value::<SessionHandoffPacket>(state_val)
        {
            session_turn = session_turn.max(pkt.session_turn);
            if parent_swarm_id.is_empty() {
                parent_swarm_id = pkt.swarm_id;
            }
            if evaluation_score.is_none() {
                evaluation_score = pkt.evaluation_score;
            }
            for f in pkt.verified_artifacts {
                add_verified(&f);
            }
            for s in pkt.completed_subtasks {
                if !completed_subtasks.contains(&s) {
                    completed_subtasks.push(s);
                }
            }
            for s in pkt.pending_subtasks {
                if !pending_subtasks.contains(&s) && !completed_subtasks.contains(&s) {
                    pending_subtasks.push(s);
                }
            }
            for f in pkt.unresolved_findings {
                if !unresolved_findings.contains(&f) {
                    unresolved_findings.push(f);
                }
            }
            if summary_parts.is_empty() && !pkt.summary.trim().is_empty() {
                summary_parts.push(context::truncate_for_prompt(pkt.summary.trim(), 240));
            }
        }
    }

    if let Some(ref ext) = ext_state {
        for sf in &ext.saved_files {
            if sf.size_bytes > 0 {
                add_verified(&sf.path);
            }
        }
        for item in &ext.checklist.pending {
            if !pending_subtasks.contains(item) {
                pending_subtasks.push(item.clone());
            }
        }
    }

    for msg in recent_handoffs {
        let content = msg.content.trim();
        if !content.is_empty() {
            summary_parts.push(context::truncate_for_prompt(content, 180));
        }
    }

    let packet = SessionHandoffPacket {
        job_id: job.id.clone(),
        swarm_id: parent_swarm_id,
        session_turn: session_turn.max(1),
        round,
        wave_index: None,
        goal,
        completed_subtasks,
        pending_subtasks,
        verified_artifacts,
        unresolved_findings,
        evaluation_score,
        summary: summary_parts.join(" | "),
    };

    let formatted = handoff::format_session_handoff_prompt(&packet, 2_400);
    if formatted.is_empty() {
        None
    } else {
        Some(formatted)
    }
}

/// Builds a system prompt for the Swarm Coordinator when handling follow-up instructions
/// inside a Swarm conversation (`source == "swarm"`), preserving workspace sandbox rules,
/// active Craft Apps guides, and prior subagent outputs/artifacts.
pub fn build_swarm_coordinator_system_prompt(
    workspace: &str,
    allow_external_read: bool,
    allowed_read_dirs: &[PathBuf],
    active_servers: &[String],
    swarm_run: Option<&SwarmRun>,
    swarm_agents: &[SwarmAgentNode],
) -> String {
    let mut prompt = crate::build_artcraft_system_guide_for_servers(
        workspace,
        allow_external_read,
        allowed_read_dirs,
        active_servers,
    );
    prompt.push_str(
        "\n\nYou are the Swarm Coordinator continuing an existing multi-agent Swarm conversation.\n\
         Respond directly to the user's follow-up instruction using the existing workspace files, prior agent outputs, and available Craft Apps tools.\n\
         When editing or extending artifacts produced by earlier Swarm agents, operate directly on the existing files inside the workspace.\n",
    );
    if let Some(run) = swarm_run {
        prompt.push_str("\n<swarm_coordinator_context>\n");
        prompt.push_str(&format!("Swarm Run ID: {}\n", run.id));
        prompt.push_str(&format!("Original Goal: {}\n", run.goal));
        prompt.push_str(&format!("Status: {}\n", run.status.as_str()));
        if let Some(score) = run.evaluation_score {
            prompt.push_str(&format!("Evaluation Score: {score}/100\n"));
        }
        let mut artifacts: BTreeSet<&str> = BTreeSet::new();
        for agent in swarm_agents {
            if agent.role == SwarmAgentRole::Subagent {
                if let Some(ref summary) = agent.output_summary
                    && !summary.trim().is_empty()
                {
                    let clipped = context::truncate_for_prompt(summary.trim(), 400);
                    prompt.push_str(&format!(
                        "- Agent `{}` ({}): {}\n",
                        agent.agent_key,
                        agent.status.as_str(),
                        clipped
                    ));
                }
                for art in &agent.artifacts {
                    artifacts.insert(art.as_str());
                }
            }
        }
        if !artifacts.is_empty() {
            prompt.push_str("Artifacts produced in workspace:\n");
            for art in artifacts {
                prompt.push_str(&format!("  - {art}\n"));
            }
        }
        prompt.push_str("</swarm_coordinator_context>\n");
    }
    prompt
}

/// Variant of [`build_swarm_coordinator_system_prompt`] that also appends an optional
/// `<session_handoff>` block at the dynamic tail so the static prefix hash stays invariant.
#[allow(clippy::too_many_arguments)]
pub fn build_swarm_coordinator_system_prompt_with_handoff(
    workspace: &str,
    allow_external_read: bool,
    allowed_read_dirs: &[PathBuf],
    active_servers: &[String],
    swarm_run: Option<&SwarmRun>,
    swarm_agents: &[SwarmAgentNode],
    session_handoff: Option<&str>,
) -> String {
    let mut prompt = build_swarm_coordinator_system_prompt(
        workspace,
        allow_external_read,
        allowed_read_dirs,
        active_servers,
        swarm_run,
        swarm_agents,
    );
    if let Some(handoff_block) = session_handoff.map(str::trim).filter(|s| !s.is_empty()) {
        prompt.push('\n');
        prompt.push_str(handoff_block);
        prompt.push('\n');
    }
    prompt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_json_object_handles_fences_prose_and_nested_braces() {
        let raw = "Sure, here is the plan:\n```json\n{\n  \"goal\": \"Test {braces} in string\",\n  \"tasks\": [{\"agentKey\": \"a1\"}]\n}\n```\nHope that helps!";
        let extracted = extract_json_object(raw).unwrap();
        let val: Value = serde_json::from_str(extracted).unwrap();
        assert_eq!(val["goal"], "Test {braces} in string");
        assert_eq!(val["tasks"][0]["agentKey"], "a1");
    }

    #[test]
    fn execution_waves_handle_dag_and_break_cycles() {
        let make_node = |key: &str, deps: Vec<&str>| SwarmAgentNode {
            id: key.to_string(),
            swarm_id: "s1".to_string(),
            agent_key: key.to_string(),
            name: key.to_string(),
            role: SwarmAgentRole::Subagent,
            status: SwarmAgentStatus::Queued,
            model: None,
            assigned_skills: Vec::new(),
            servers: Vec::new(),
            depends_on: deps.into_iter().map(String::from).collect(),
            objective: String::new(),
            attempt: 1,
            output_summary: None,
            artifacts: Vec::new(),
            error: None,
            token_in: 0,
            token_out: 0,
            started_at: None,
            finished_at: None,
        };

        let waves = build_execution_waves(&[
            make_node("a", vec![]),
            make_node("b", vec![]),
            make_node("c", vec!["a", "b"]),
        ]);
        assert_eq!(waves, vec![vec!["a", "b"], vec!["c"]]);

        let cyclic = build_execution_waves(&[
            make_node("x", vec!["y"]),
            make_node("y", vec!["x"]),
        ]);
        assert_eq!(cyclic.len(), 2);
    }

    #[test]
    fn preferred_tools_include_skill_patterns_and_essentials() {
        let mut all_tools = Vec::new();
        for i in 1..=12 {
            all_tools.push(ToolSpec {
                name: format!("word__extra_{i}"),
                description: String::new(),
                input_schema: json!({}),
            });
        }
        all_tools.extend([
            ToolSpec {
                name: "word__new_document".into(),
                description: String::new(),
                input_schema: json!({}),
            },
            ToolSpec {
                name: "word__save_document".into(),
                description: String::new(),
                input_schema: json!({}),
            },
            ToolSpec {
                name: "pdf__doc_open".into(),
                description: String::new(),
                input_schema: json!({}),
            },
            ToolSpec {
                name: "pdf__tool_search".into(),
                description: String::new(),
                input_schema: json!({}),
            },
        ]);
        let preferred = preferred_tools_for_worker(&[], &["word".into(), "pdf".into()]);
        let sel = toolset::select_toolset(all_tools, &preferred, 6);
        let names: Vec<&str> = sel.tools.iter().map(|t| t.name.as_str()).collect();
        assert!(names.contains(&"word__new_document"));
        assert!(names.contains(&"word__save_document"));
        assert!(names.contains(&"pdf__doc_open"));
        assert!(names.contains(&"pdf__tool_search"));
    }

    #[test]
    fn sanitize_plan_slugifies_depends_on_and_assigned_skills() {
        let (fm, body) = parse_skill_markdown(
            "---\nname: quote-budget-report\ndescription: Budget\nallowed-tools: [pdf__*, grid__*]\n---\nBody",
            None,
        )
        .unwrap();
        let avail = vec![SkillDocument {
            id: "quote-budget-report".into(),
            frontmatter: fm,
            body,
            raw_markdown: String::new(),
            file_path: String::new(),
            source: "workspace".into(),
            updated_at: Utc::now(),
        }];
        let raw_plan = SwarmPlan {
            goal: "Test".into(),
            analysis: "Test".into(),
            selected_skills: vec![],
            tasks: vec![
                SwarmPlanTask {
                    agent_key: "Data_Analyst".into(),
                    name: "Analyst".into(),
                    objective: "Analyze".into(),
                    assigned_skills: vec!["Quote Budget Report".into()],
                    servers: vec!["pdf".into()],
                    depends_on: vec![],
                    expected_outputs: vec![],
                    model: Some(" vision ".into()),
                    write_scope: Vec::new(),
                    concurrency_hint: None,
                },
                SwarmPlanTask {
                    agent_key: "Report_Writer".into(),
                    name: "Writer".into(),
                    objective: "Write".into(),
                    assigned_skills: vec![],
                    servers: vec!["word".into()],
                    depends_on: vec!["Data_Analyst".into()],
                    expected_outputs: vec![],
                    model: Some("   ".into()),
                    write_scope: Vec::new(),
                    concurrency_hint: None,
                },
            ],
        };
        let sanitized = sanitize_plan(raw_plan, "Prompt", &avail, &["pdf".into(), "word".into()]);
        assert_eq!(sanitized.tasks[0].agent_key, "data-analyst");
        assert_eq!(sanitized.tasks[0].assigned_skills, vec!["quote-budget-report"]);
        assert_eq!(sanitized.tasks[0].model.as_deref(), Some("vision"));
        assert_eq!(sanitized.tasks[1].agent_key, "report-writer");
        assert_eq!(sanitized.tasks[1].depends_on, vec!["data-analyst"]);
        assert_eq!(sanitized.tasks[1].model, None);
        assert_eq!(sanitized.selected_skills, vec!["quote-budget-report"]);
    }

    #[test]
    fn sanitize_plan_strips_unknown_and_mismatched_skills_caps_to_two_and_prunes_redundant_servers() {
        let make_skill = |id: &str, tools: &[&str]| -> SkillDocument {
            let tools_yaml = if tools.is_empty() {
                "[]".to_string()
            } else {
                format!("[{}]", tools.join(", "))
            };
            let (fm, body) = parse_skill_markdown(
                &format!("---\nname: {id}\ndescription: Skill {id}\nallowed-tools: {tools_yaml}\n---\nBody"),
                None,
            )
            .unwrap();
            SkillDocument {
                id: id.into(),
                frontmatter: fm,
                body,
                raw_markdown: String::new(),
                file_path: String::new(),
                source: "workspace".into(),
                updated_at: Utc::now(),
            }
        };

        let available = vec![
            make_skill("word-a", &["word__*"]),
            make_skill("word-b", &["word__*"]),
            make_skill("word-c", &["word__*"]),
            make_skill("deck-only", &["deck__*", "photo__*"]),
            make_skill("grid-only", &["grid__*"]),
        ];
        let enabled = vec![
            "pdf".into(),
            "grid".into(),
            "word".into(),
            "deck".into(),
            "film".into(),
            "cad".into(),
            "board".into(),
        ];

        let bloated_plan = SwarmPlan {
            goal: "Least privilege check".into(),
            analysis: "Check".into(),
            selected_skills: vec!["unknown-top".into(), "deck-only".into()],
            tasks: vec![
                SwarmPlanTask {
                    agent_key: "writer".into(),
                    name: "Writer".into(),
                    objective: "Soạn báo cáo Word".into(),
                    assigned_skills: vec![
                        "nonexistent-skill".into(),
                        "deck-only".into(),
                        "word-a".into(),
                        "word-b".into(),
                        "word-c".into(),
                    ],
                    servers: vec!["word".into(), "word".into()],
                    depends_on: vec![],
                    expected_outputs: vec!["report.docx".into()],
                    model: None,
                    write_scope: Vec::new(),
                    concurrency_hint: None,
                },
                SwarmPlanTask {
                    agent_key: "budgeter".into(),
                    name: "Budgeter".into(),
                    objective: "Tạo bảng tính Excel doanh thu".into(),
                    assigned_skills: vec!["grid-only".into()],
                    servers: vec![
                        "grid".into(),
                        "grid".into(),
                        "word".into(),
                        "deck".into(),
                        "film".into(),
                        "cad".into(),
                    ],
                    depends_on: vec![],
                    expected_outputs: vec!["revenue.xlsx".into()],
                    model: None,
                    write_scope: Vec::new(),
                    concurrency_hint: None,
                },
                SwarmPlanTask {
                    agent_key: "generic".into(),
                    name: "Generic".into(),
                    objective: "Xử lý bước chung".into(),
                    assigned_skills: vec![],
                    servers: vec!["pdf".into(), "film".into(), "cad".into(), "deck".into()],
                    depends_on: vec![],
                    expected_outputs: vec![],
                    model: None,
                    write_scope: Vec::new(),
                    concurrency_hint: None,
                },
            ],
        };

        let sanitized = sanitize_plan(bloated_plan, "Prompt", &available, &enabled);

        assert_eq!(sanitized.tasks[0].servers, vec!["word"]);
        assert_eq!(sanitized.tasks[0].assigned_skills, vec!["word-a", "word-b"]);

        assert_eq!(sanitized.tasks[1].servers, vec!["grid"]);
        assert_eq!(sanitized.tasks[1].assigned_skills, vec!["grid-only"]);

        // Keeps >= 1 server when > 3 unmentioned servers were originally provided
        assert_eq!(sanitized.tasks[2].servers, vec!["pdf"]);

        // Syncs plan.selected_skills to deduplicated union of surviving task.assigned_skills
        assert_eq!(
            sanitized.selected_skills,
            vec!["word-a", "word-b", "grid-only"]
        );
    }

    #[test]
    fn deterministic_swarm_plan_separates_pure_text_single_app_and_multi_deliverable() {
        let dir = tempfile::tempdir().unwrap();
        let store = SkillStore::new(dir.path().to_path_buf());
        store.ensure_seeded_defaults().unwrap();
        let all_skills = store.list_skills().unwrap();
        let enabled = vec![
            "pdf".into(),
            "grid".into(),
            "word".into(),
            "deck".into(),
            "mail".into(),
            "cad".into(),
            "board".into(),
        ];

        // 1. Pure text -> 1 writer subagent, servers: [], no Excel/Word/PPTX skills
        let pure_plan = deterministic_swarm_plan(
            "Soạn một bài thơ chúc mừng năm mới",
            None,
            &all_skills,
            &enabled,
        );
        assert_eq!(pure_plan.tasks.len(), 1);
        assert_eq!(pure_plan.tasks[0].agent_key, "writer");
        assert!(pure_plan.tasks[0].servers.is_empty());
        assert!(pure_plan.tasks[0].assigned_skills.is_empty());

        // 2. Single-app -> 1 focused subagent with 1 server and aligned skill (<= 2)
        let single_plan = deterministic_swarm_plan(
            "Lập báo giá dự toán Excel cho hợp đồng thiết bị",
            None,
            &all_skills,
            &enabled,
        );
        assert_eq!(single_plan.tasks.len(), 1);
        assert_eq!(single_plan.tasks[0].servers, vec!["grid"]);
        assert!(
            single_plan.tasks[0]
                .assigned_skills
                .contains(&"quote-budget-report".to_string())
        );
        assert!(single_plan.tasks[0].assigned_skills.len() <= 2);

        // 3. Multi-deliverable -> 1 subagent per stage/app with ONLY its own 1-2 servers
        let multi_plan = deterministic_swarm_plan(
            "Phân tích file PDF rồi lập bảng tính Excel và soạn báo cáo Word",
            None,
            &all_skills,
            &enabled,
        );
        assert_eq!(multi_plan.tasks.len(), 3);
        assert_eq!(multi_plan.tasks[0].servers, vec!["pdf"]);
        assert!(multi_plan.tasks[0].depends_on.is_empty());

        assert_eq!(multi_plan.tasks[1].servers, vec!["grid"]);
        assert_eq!(multi_plan.tasks[1].depends_on, vec![multi_plan.tasks[0].agent_key.clone()]);

        assert_eq!(multi_plan.tasks[2].servers, vec!["word"]);
        assert_eq!(multi_plan.tasks[2].depends_on, vec![multi_plan.tasks[1].agent_key.clone()]);
        assert!(multi_plan.tasks.iter().all(|t| t.servers.len() <= 2));
        assert!(multi_plan.tasks.iter().all(|t| t.assigned_skills.len() <= 2));
    }

    #[test]
    fn extract_request_breakdown_hints_identifies_stages_and_pure_text() {
        let enabled = vec!["pdf".into(), "grid".into(), "word".into(), "deck".into()];

        let pure = extract_request_breakdown_hints("Soạn một bài thơ chúc mừng năm mới", None, &enabled);
        assert!(pure.contains("pure-text"));
        assert!(pure.contains("servers: []"));

        let multi = extract_request_breakdown_hints(
            "Đọc PDF -> lập bảng tính Excel -> tạo slide PowerPoint",
            None,
            &enabled,
        );
        assert!(multi.contains("multi-stage (3"));
        assert!(multi.contains("recommended servers: [pdf]"));
        assert!(multi.contains("recommended servers: [grid]"));
        assert!(multi.contains("recommended servers: [deck]"));
    }

    #[test]
    fn collect_written_artifacts_tracks_all_write_keys_and_nested_params() {
        let tmp = tempfile::TempDir::new().unwrap();
        let ws = tmp.path();
        let f_path = ws.join("report.docx");
        let f_out = ws.join("merged.pdf");
        let sub_dir = ws.join("split_pages");
        fs::create_dir_all(&sub_dir).unwrap();
        let f_page1 = sub_dir.join("page_1.pdf");
        let f_nested = ws.join("exported.pdf");
        fs::write(&f_path, "docx").unwrap();
        fs::write(&f_out, "pdf").unwrap();
        fs::write(&f_page1, "p1").unwrap();
        fs::write(&f_nested, "exp").unwrap();

        let mut artifacts = Vec::new();
        collect_written_artifacts(
            "word__save_document",
            &json!({ "path": "report.docx" }),
            None,
            ws,
            &mut artifacts,
        );
        collect_written_artifacts(
            "pdf__doc_combine",
            &json!({ "out": f_out.to_string_lossy() }),
            None,
            ws,
            &mut artifacts,
        );
        collect_written_artifacts(
            "pdf__doc_split",
            &json!({ "out_dir": "split_pages" }),
            None,
            ws,
            &mut artifacts,
        );
        collect_written_artifacts(
            "word__execute",
            &json!({ "command": "file.exportPdf", "params": { "path": "exported.pdf" } }),
            None,
            ws,
            &mut artifacts,
        );
        // Pure open/read tool should not be tracked as output artifact
        collect_written_artifacts(
            "word__open_document",
            &json!({ "path": "report.docx" }),
            None,
            ws,
            &mut artifacts,
        );

        assert_eq!(artifacts.len(), 4);
        assert!(artifacts.iter().any(|a| a.ends_with("report.docx")));
        assert!(artifacts.iter().any(|a| a.ends_with("merged.pdf")));
        assert!(artifacts.iter().any(|a| a.ends_with("page_1.pdf")));
        assert!(artifacts.iter().any(|a| a.ends_with("exported.pdf")));
    }

    #[test]
    fn normalize_rework_targets_remaps_unknown_keys_and_deduplicates() {
        let now = Utc::now();
        let workers = vec![SwarmAgentNode {
            id: "w1".into(),
            swarm_id: "s1".into(),
            agent_key: "converter".into(),
            name: "PDF to CAD Converter".into(),
            role: SwarmAgentRole::Subagent,
            objective: "Convert PDF to DWG".into(),
            status: SwarmAgentStatus::Completed,
            model: None,
            attempt: 1,
            assigned_skills: vec![],
            servers: vec!["pdf".into(), "cad".into()],
            depends_on: vec![],
            output_summary: None,
            artifacts: vec![],
            error: None,
            token_in: 0,
            token_out: 0,
            started_at: Some(now),
            finished_at: Some(now),
        }];

        let directives = vec![
            ReworkDirective {
                agent_key: "analyst".into(),
                feedback: "First fix".into(),
            },
            ReworkDirective {
                agent_key: "Converter".into(),
                feedback: "Second fix".into(),
            },
        ];
        let normalized = normalize_rework_targets(directives, &workers);
        assert_eq!(normalized.len(), 1);
        assert_eq!(normalized[0].agent_key, "converter");
        assert!(normalized[0].feedback.contains("First fix"));
        assert!(normalized[0].feedback.contains("Second fix"));
    }

    #[tokio::test]
    async fn chat_with_image_fallback_routes_via_vision_and_warns_without_vision() {
        use agent_llm::{ChatResponse, LlmError, TokenUsage};
        use std::future::Future;
        use std::pin::Pin;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct ImageRejectThenOkProvider {
            calls: AtomicUsize,
            model: String,
        }

        impl LlmProvider for ImageRejectThenOkProvider {
            fn model_name(&self) -> &str {
                &self.model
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
                    self.calls.fetch_add(1, Ordering::SeqCst);
                    if req.messages.iter().any(|m| !m.images.is_empty()) {
                        return Err(LlmError::Api {
                            status: 400,
                            body: r#"{"error":"this model does not support image input"}"#
                                .to_string(),
                        });
                    }
                    let combined = req
                        .messages
                        .iter()
                        .map(|m| m.content.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    Ok(ChatResponse {
                        content: combined,
                        tool_calls: Vec::new(),
                        usage: TokenUsage::default(),
                    })
                })
            }
        }

        struct MockVisionProvider;

        impl LlmProvider for MockVisionProvider {
            fn model_name(&self) -> &str {
                "gemma4:31b"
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
                    assert!(req.messages.iter().any(|m| !m.images.is_empty()));
                    Ok(ChatResponse {
                        content: "Detected rectangle 100x50".to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage::default(),
                    })
                })
            }
        }

        let tmp = tempfile::TempDir::new().unwrap();
        let tiny_png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

        // Case 1: With vision_llm configured -> analyzes via vision_llm and retries cleanly
        let primary1 = ImageRejectThenOkProvider {
            calls: AtomicUsize::new(0),
            model: "gpt-oss:120b".into(),
        };
        let mut msgs1 = vec![Message::user_with_images(
            "Inspect page",
            vec![tiny_png_b64.into()],
        )];
        let (resp1, warn1) = crate::chat_with_image_fallback(
            &primary1,
            Some(&MockVisionProvider),
            &mut msgs1,
            &[],
            tmp.path(),
        )
        .await
        .unwrap();
        assert!(warn1.is_none());
        assert!(resp1.content.contains("Detected rectangle 100x50"));
        assert!(msgs1[0].images.is_empty());

        // Case 2: Without vision_llm -> strips images, injects Vietnamese warning, retries without crashing
        let primary2 = ImageRejectThenOkProvider {
            calls: AtomicUsize::new(0),
            model: "gpt-oss:120b".into(),
        };
        let mut msgs2 = vec![Message::user_with_images(
            "Inspect page",
            vec![tiny_png_b64.into()],
        )];
        let (resp2, warn2) =
            crate::chat_with_image_fallback(&primary2, None, &mut msgs2, &[], tmp.path())
                .await
                .unwrap();
        let warn_text = warn2.expect("expected Vietnamese vision warning");
        assert!(warn_text.contains("CẢNH BÁO VISION"));
        assert!(warn_text.contains("gemma4:31b"));
        assert!(resp2.content.contains("CẢNH BÁO VISION"));
    }

    #[tokio::test]
    async fn swarm_multi_model_routing_prioritizes_skill_then_task_and_routes_vision_directly() {
        use crate::{ModelPool, ModelPoolEntry};
        use agent_llm::{ChatResponse, TokenUsage};
        use agent_types::{LlmModelProfile, ToolCall};
        use std::future::Future;
        use std::pin::Pin;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct PrimaryPlannerAndWorkerProvider {
            calls: AtomicUsize,
        }

        impl LlmProvider for PrimaryPlannerAndWorkerProvider {
            fn model_name(&self) -> &str {
                "gpt-oss:120b"
            }

            fn chat<'life0, 'async_trait>(
                &'life0 self,
                req: ChatRequest,
            ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                let sys = req.messages.first().map(|m| m.content.as_str()).unwrap_or("");
                let resp = if sys.contains("Swarm Orchestrator Planner") {
                    assert!(sys.contains("## Configured LLM Models (Max 3)"));
                    assert!(sys.contains("gemma4:31b"));
                    ChatResponse {
                        content: json!({
                            "goal": "Multi-model routing test",
                            "analysis": "Route vision skill and fast task",
                            "selectedSkills": ["cad-inspect"],
                            "tasks": [
                                {
                                    "agentKey": "inspector",
                                    "name": "CAD Inspector",
                                    "objective": "Inspect image file",
                                    "assignedSkills": ["cad-inspect"],
                                    "servers": [],
                                    "dependsOn": [],
                                    "expectedOutputs": [],
                                    "model": "fast"
                                },
                                {
                                    "agentKey": "writer",
                                    "name": "Quick Writer",
                                    "objective": "Format output",
                                    "assignedSkills": [],
                                    "servers": [],
                                    "dependsOn": ["inspector"],
                                    "expectedOutputs": [],
                                    "model": "fast"
                                }
                            ]
                        })
                        .to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage {
                            prompt_tokens: 40,
                            completion_tokens: 20,
                        },
                    }
                } else if sys.contains("Swarm Quality Evaluator") {
                    ChatResponse {
                        content: json!({
                            "approved": true,
                            "score": 95,
                            "summary": "All routed workers succeeded",
                            "findings": [],
                            "reworkTargets": []
                        })
                        .to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage {
                            prompt_tokens: 30,
                            completion_tokens: 10,
                        },
                    }
                } else if sys.contains("Swarm Skill-Improver Agent") {
                    ChatResponse {
                        content: "fallback".to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage {
                            prompt_tokens: 20,
                            completion_tokens: 10,
                        },
                    }
                } else {
                    self.calls.fetch_add(1, Ordering::SeqCst);
                    ChatResponse {
                        content: "Default primary fallback".to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage::default(),
                    }
                };
                Box::pin(async move { Ok(resp) })
            }
        }

        struct VisionWorkerProvider {
            calls: AtomicUsize,
        }

        impl LlmProvider for VisionWorkerProvider {
            fn model_name(&self) -> &str {
                "gemma4:31b"
            }

            fn chat<'life0, 'async_trait>(
                &'life0 self,
                req: ChatRequest,
            ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                self.calls.fetch_add(1, Ordering::SeqCst);
                let _ = req;
                Box::pin(async move {
                    Ok(ChatResponse {
                        content: "Inspected directly with gemma4:31b".to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage {
                            prompt_tokens: 25,
                            completion_tokens: 12,
                        },
                    })
                })
            }
        }

        struct FastWorkerProvider {
            calls: AtomicUsize,
        }

        impl LlmProvider for FastWorkerProvider {
            fn model_name(&self) -> &str {
                "qwen2.5:7b"
            }

            fn chat<'life0, 'async_trait>(
                &'life0 self,
                _req: ChatRequest,
            ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    Ok(ChatResponse {
                        content: "Formatted with qwen2.5:7b".to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage {
                            prompt_tokens: 15,
                            completion_tokens: 8,
                        },
                    })
                })
            }
        }

        let tmp = tempfile::TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();

        let skill_store = SkillStore::new(paths.skills_dir.clone());
        let (fm, body) = parse_skill_markdown(
            "---\nname: cad-inspect\ndescription: Vision CAD check\nmodel: gemma4:31b\n---\nCheck drawing.",
            None,
        )
        .unwrap();
        skill_store
            .save_skill(agent_types::SaveSkillInput {
                id: Some("cad-inspect".into()),
                frontmatter: Some(fm),
                body: Some(body),
                raw_markdown: None,
            })
            .unwrap();

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
        let cfg = AppConfig::default();
        let mcp = Arc::new(McpSupervisor::new(
            cfg.mcp.servers.clone(),
            std::time::Duration::from_secs(5),
            40,
        ));

        let primary = Arc::new(PrimaryPlannerAndWorkerProvider {
            calls: AtomicUsize::new(0),
        });
        let vision = Arc::new(VisionWorkerProvider {
            calls: AtomicUsize::new(0),
        });
        let fast = Arc::new(FastWorkerProvider {
            calls: AtomicUsize::new(0),
        });

        let pool = Arc::new(ModelPool::new(
            primary.clone(),
            vec![
                ModelPoolEntry {
                    profile: LlmModelProfile {
                        id: "primary".into(),
                        label: "Primary".into(),
                        model: "gpt-oss:120b".into(),
                        provider: None,
                        base_url: None,
                        role: "reasoning".into(),
                        strengths: "Planning".into(),
                        supports_vision: false,
                    },
                    provider: primary.clone(),
                },
                ModelPoolEntry {
                    profile: LlmModelProfile {
                        id: "vision".into(),
                        label: "Vision".into(),
                        model: "gemma4:31b".into(),
                        provider: None,
                        base_url: None,
                        role: "vision".into(),
                        strengths: "Images".into(),
                        supports_vision: true,
                    },
                    provider: vision.clone(),
                },
                ModelPoolEntry {
                    profile: LlmModelProfile {
                        id: "fast".into(),
                        label: "Fast".into(),
                        model: "qwen2.5:7b".into(),
                        provider: None,
                        base_url: None,
                        role: "fast".into(),
                        strengths: "Formatting".into(),
                        supports_vision: false,
                    },
                    provider: fast.clone(),
                },
            ],
            None,
        ));

        let orch = SwarmOrchestrator::new(storage.clone(), knowledge, mcp, primary.clone(), paths.clone(), &cfg)
            .with_model_pool(pool.clone());

        let req = CreateSwarmRequest {
            prompt: "Inspect drawing and format report".into(),
            input_path: None,
            workspace: ws.to_string_lossy().to_string(),
            max_rework_rounds: 0,
            skill_hints: vec!["cad-inspect".into()],
            auto_apply_skill_improvements: false,
        };
        let run = orch.create_run(req.clone()).unwrap();
        let detail = orch.execute_run(&run.id, &req.skill_hints, false).await.unwrap();
        assert_eq!(detail.run.status, SwarmStatus::Completed);

        // Skill `model: gemma4:31b` overrode task.model `"fast"` on `inspector`
        let inspector = detail.agents.iter().find(|a| a.agent_key == "inspector").unwrap();
        assert_eq!(inspector.model.as_deref(), Some("gemma4:31b"));
        // Task `model: "fast"` overrode primary `"gpt-oss:120b"` on `writer`
        let writer = detail.agents.iter().find(|a| a.agent_key == "writer").unwrap();
        assert_eq!(writer.model.as_deref(), Some("qwen2.5:7b"));
        // System agents have `model: Some("gpt-oss:120b")`
        let orchestrator = detail.agents.iter().find(|a| a.agent_key == "orchestrator").unwrap();
        assert_eq!(orchestrator.model.as_deref(), Some("gpt-oss:120b"));

        // Dispatch messages include [model: ...] and metadata.model
        let dispatches: Vec<_> = detail
            .messages
            .iter()
            .filter(|m| m.kind == SwarmMessageKind::Dispatch)
            .collect();
        assert!(dispatches.iter().any(|m| {
            m.to_agent == "inspector"
                && m.content.contains("[model: gemma4:31b]")
                && m.metadata.as_ref().and_then(|v| v["model"].as_str()) == Some("gemma4:31b")
        }));
        assert!(dispatches.iter().any(|m| {
            m.to_agent == "writer"
                && m.content.contains("[model: qwen2.5:7b]")
                && m.metadata.as_ref().and_then(|v| v["model"].as_str()) == Some("qwen2.5:7b")
        }));

        // Each routed provider was actually called (and primary was not called as a worker)
        assert_eq!(vision.calls.load(Ordering::SeqCst), 1);
        assert_eq!(fast.calls.load(Ordering::SeqCst), 1);
        assert_eq!(primary.calls.load(Ordering::SeqCst), 0);

        // Verify vision-capable worker receives tool images directly without redundant vision_llm call
        let vision_calls_before = vision.calls.load(Ordering::SeqCst);
        let dummy_ctx = WorkerExecContext {
            storage,
            mcp: Arc::new(McpSupervisor::new(Default::default(), std::time::Duration::from_secs(5), 40)),
            llm: primary,
            vision_llm: Some(vision.clone()),
            model_pool: Some(pool),
            paths,
            app_config: cfg,
            user_rules: vec![],
            event_sink: Arc::new(NoopEventSink),
            swarm_id: run.id.clone(),
            job_id: run.job_id.clone(),
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            user_prompt: "test".into(),
            kb_block: String::new(),
            all_skills: vec![],
            expected_outputs_by_key: HashMap::new(),
            session_turn: 1,
            round: 0,
            wave_index_by_key: HashMap::new(),
            server_locks: Arc::new(tokio::sync::Mutex::new(BTreeMap::new())),
            tool_registry: None,
            subtool_index: None,
            tool_registry_arc: None,
            subtool_index_arc: None,
            cached_retriever: None,
            embedder: None,
            research_executor: None,
            hybrid_executor: Arc::new(crate::hybrid_dispatch::HybridExecutor::default()),
        };
        let tiny_png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
        let img = agent_mcp::McpImageContent {
            mime_type: "image/png".into(),
            data: tiny_png_b64.into(),
        };
        // Vision worker -> vision_llm is skipped, image passes straight through
        let worker_supports = dummy_ctx
            .model_pool
            .as_ref()
            .unwrap()
            .supports_vision(vision.model_name());
        assert!(worker_supports);
        let mut msg_txt = String::new();
        let passed_imgs = crate::route_tool_images(
            &mut msg_txt,
            &[img],
            "pdf__render_page",
            &ws,
            if worker_supports { None } else { Some(vision.as_ref()) },
            vision.model_name(),
            "inspect",
        )
        .await;
        assert_eq!(passed_imgs.len(), 1);
        assert_eq!(vision.calls.load(Ordering::SeqCst), vision_calls_before);
        let _ = ToolCall { id: None, name: String::new(), arguments: json!({}) };
    }

    #[test]
    fn repair_skill_proposal_payload_synthesizes_and_repairs_missing_yaml_frontmatter() {
        // 1. Missing frontmatter entirely -> synthesizes valid YAML frontmatter
        let no_fm = LlmSkillProposalPayload {
            skill_name: "photo-poster".into(),
            is_new_skill: true,
            title: "Photo poster layout".into(),
            rationale: "Standardize layer sizing before export.".into(),
            diff_summary: "Added poster workflow".into(),
            proposed_content: "# Photo Poster Workflow\n\n1. Create doc\n2. Export layers".into(),
        };
        let repaired = repair_skill_proposal_payload(no_fm).expect("should synthesize frontmatter");
        assert!(repaired.proposed_content.starts_with("---\n"));
        let (fm, body) =
            parse_skill_markdown(&repaired.proposed_content, Some(&repaired.skill_name)).unwrap();
        assert_eq!(fm.name, "photo-poster");
        assert!(body.contains("Photo Poster Workflow"));

        // 2. Unclosed `---` frontmatter -> repairs closing delimiter before `#` heading
        let unclosed = LlmSkillProposalPayload {
            skill_name: "word-memo".into(),
            is_new_skill: false,
            title: "Word memo fix".into(),
            rationale: "Avoid selection replacement.".into(),
            diff_summary: "Clarified caret.docEnd".into(),
            proposed_content: "---\nname: word-memo\ndescription: Memo formatting\n# Word Memo\nUse caret.docEnd first.".into(),
        };
        let repaired2 =
            repair_skill_proposal_payload(unclosed).expect("should repair unclosed frontmatter");
        let (fm2, body2) =
            parse_skill_markdown(&repaired2.proposed_content, Some(&repaired2.skill_name)).unwrap();
        assert_eq!(fm2.name, "word-memo");
        assert!(body2.contains("Use caret.docEnd first."));
    }

    #[test]
    fn has_non_empty_worker_output_rejects_missing_or_zero_byte_files() {
        let tmp = tempfile::TempDir::new().unwrap();
        let ws = tmp.path().to_string_lossy().to_string();
        let expected = vec!["report.docx".to_string()];

        assert!(!has_non_empty_worker_output(&ws, &[], &expected));

        let empty_file = tmp.path().join("report.docx");
        std::fs::write(&empty_file, b"").unwrap();
        assert!(!has_non_empty_worker_output(&ws, &[], &expected));

        std::fs::write(&empty_file, b"PK\x03\x04valid").unwrap();
        assert!(has_non_empty_worker_output(&ws, &[], &expected));
    }

    #[tokio::test]
    async fn swarm_dynamic_routing_scopes_worker_tools_subtools_meta_and_fallback() {
        use agent_llm::{ChatRequest, ChatResponse, LlmError, TokenUsage};
        use agent_types::ToolCall;
        use std::collections::VecDeque;
        use std::future::Future;
        use std::pin::Pin;
        use std::sync::Mutex;

        struct CapturingWorkerLlm {
            turns: Mutex<VecDeque<ChatResponse>>,
            reqs: Mutex<Vec<ChatRequest>>,
        }

        impl LlmProvider for CapturingWorkerLlm {
            fn model_name(&self) -> &str {
                "swarm-worker-test"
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
                    let sys = req.messages.first().map(|m| m.content.as_str()).unwrap_or("");
                    if sys.contains("Swarm Orchestrator Planner") {
                        return Ok(ChatResponse {
                            content: json!({
                                "goal": "Edit photo blur",
                                "analysis": "Single photo worker",
                                "selectedSkills": [],
                                "tasks": [{
                                    "agentKey": "photo-worker",
                                    "name": "Photo Worker",
                                    "objective": "Làm mờ nền ảnh chân dung bằng gaussian blur",
                                    "assignedSkills": [],
                                    "servers": ["photo", "board"],
                                    "dependsOn": [],
                                    "expectedOutputs": [],
                                    "model": null
                                }]
                            })
                            .to_string(),
                            tool_calls: Vec::new(),
                            usage: TokenUsage::default(),
                        });
                    }
                    if sys.contains("Swarm Quality Evaluator") {
                        return Ok(ChatResponse {
                            content: json!({
                                "approved": true,
                                "score": 95,
                                "summary": "OK",
                                "findings": [],
                                "reworkTargets": []
                            })
                            .to_string(),
                            tool_calls: Vec::new(),
                            usage: TokenUsage::default(),
                        });
                    }
                    if sys.contains("Swarm Skill-Improver Agent") {
                        return Ok(ChatResponse {
                            content: "fallback".to_string(),
                            tool_calls: Vec::new(),
                            usage: TokenUsage::default(),
                        });
                    }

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
        let ws = tmp.path().join("ws_swarm_dyn");
        fs::create_dir_all(&ws).unwrap();

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let knowledge = KnowledgeStore::new(storage.clone()).unwrap();

        let mut cfg = AppConfig::default();
        cfg.harness.dynamic_routing_enabled = true;
        cfg.harness.dynamic_tool_limit = 11;
        cfg.harness.loop_repeat_threshold = 6;
        let mock_bin = crate::tests::test_mock_craft_bin();
        cfg.mcp.servers.insert(
            "photo".to_string(),
            agent_types::McpServerConfig::stdio(
                mock_bin.to_string_lossy().to_string(),
                vec!["--app".into(), "photo".into(), "--real-schema".into()],
            ),
        );
        cfg.mcp.servers.insert(
            "word".to_string(),
            agent_types::McpServerConfig::stdio(
                mock_bin.to_string_lossy().to_string(),
                vec!["--app".into(), "word".into(), "--real-schema".into()],
            ),
        );

        let mcp = Arc::new(McpSupervisor::new(
            cfg.mcp.servers.clone(),
            std::time::Duration::from_secs(5),
            40,
        ));
        let embedder = mcp_router::default_embedder();
        let registry = Arc::new(RwLock::new(
            mcp_router::ToolRegistry::bundled_craft_registry(embedder.as_ref()).unwrap(),
        ));
        let subtools = Arc::new(RwLock::new(
            mcp_router::bundled_craft_subtools().unwrap(),
        ));

        let llm = Arc::new(CapturingWorkerLlm {
            turns: Mutex::new(VecDeque::from(vec![
                // Turn 1: call search_available_tools + 4x photo__command_list (4th blocked by DiscoveryLoopGuard)
                ChatResponse {
                    content: "Discovering photo tools".into(),
                    tool_calls: vec![
                        ToolCall {
                            id: Some("m1".into()),
                            name: "search_available_tools".into(),
                            arguments: json!({
                                "query": "làm mờ gaussian blur",
                                "domain": "photo",
                                "limit": 3
                            }),
                        },
                        ToolCall {
                            id: Some("d1".into()),
                            name: "photo__command_list".into(),
                            arguments: json!({ "filter": "blur" }),
                        },
                        ToolCall {
                            id: Some("d2".into()),
                            name: "photo__command_list".into(),
                            arguments: json!({ "filter": "layer" }),
                        },
                        ToolCall {
                            id: Some("d3".into()),
                            name: "photo__command_list".into(),
                            arguments: json!({ "filter": "color" }),
                        },
                        ToolCall {
                            id: Some("d4".into()),
                            name: "photo__command_list".into(),
                            arguments: json!({ "filter": "export" }),
                        },
                    ],
                    usage: TokenUsage::default(),
                },
                // Turn 2: finish
                ChatResponse {
                    content: "Completed photo blur discovery".into(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                },
            ])),
            reqs: Mutex::new(Vec::new()),
        });

        let orch = SwarmOrchestrator::new(
            storage.clone(),
            knowledge,
            Arc::clone(&mcp),
            Arc::clone(&llm) as Arc<dyn LlmProvider>,
            paths.clone(),
            &cfg,
        )
        .with_tool_registry(Arc::clone(&registry))
        .with_subtool_index(Arc::clone(&subtools));

        let req = CreateSwarmRequest {
            prompt: "Làm mờ nền ảnh chân dung".into(),
            input_path: None,
            workspace: ws.to_string_lossy().to_string(),
            max_rework_rounds: 0,
            skill_hints: vec![],
            auto_apply_skill_improvements: false,
        };
        let run = orch.create_run(req.clone()).unwrap();
        let detail = orch.execute_run(&run.id, &[], false).await.unwrap();
        assert_eq!(detail.run.status, SwarmStatus::Completed);

        {
            let reqs = llm.reqs.lock().unwrap();
            assert_eq!(reqs.len(), 2);
            // Turn 1: dynamic_tool_limit=11, pinned meta-tools, file/board builtins, no word tools
            assert!(reqs[0].tools.len() <= 11);
            assert_eq!(reqs[0].tools[0].name, "search_available_tools");
            assert_eq!(reqs[0].tools[1].name, "activate_app_domain");
            assert!(reqs[0].tools.iter().any(|t| t.name == "file__write_text"));
            assert!(reqs[0].tools.iter().any(|t| t.name == "board__create_task"));
            assert!(!reqs[0].tools.iter().any(|t| t.name.starts_with("word__")));

            // Turn 1 keeps messages[0] immutable across turns and injects <relevant_subtools> via ephemeral turn context
            let sys1 = reqs[0]
                .messages
                .iter()
                .find(|m| m.role == MessageRole::System)
                .unwrap()
                .content
                .as_str();
            let sys2 = reqs[1]
                .messages
                .iter()
                .find(|m| m.role == MessageRole::System)
                .unwrap()
                .content
                .as_str();
            assert_eq!(sys1, sys2, "worker system prompt must stay immutable across turns");
            let turn1_ctx = reqs[0]
                .messages
                .iter()
                .rev()
                .find(|m| m.content.contains("<relevant_subtools>"))
                .expect("expected <relevant_subtools> in Turn 1 ephemeral context")
                .content
                .as_str();
            let st_start = turn1_ctx.find("<relevant_subtools>").unwrap();
            let st_end = turn1_ctx[st_start..]
                .find("</relevant_subtools>")
                .map(|r| st_start + r + "</relevant_subtools>".len())
                .unwrap();
            let st_block = &turn1_ctx[st_start..st_end];
            assert!(st_block.chars().count() <= 1200);
            assert!(st_block.contains("[photo]"));
            assert!(!st_block.contains("[word]"));

            // Turn 2 received MetaToolOutput with subtool_matches + unlocked photo__command_run/batch,
            // and the 4th photo__command_list was blocked by DiscoveryLoopGuard.
            let tool_msgs: Vec<&Message> = reqs[1]
                .messages
                .iter()
                .filter(|m| m.role == MessageRole::Tool)
                .collect();
            let meta_out: mcp_router::meta_tools::MetaToolOutput =
                serde_json::from_str(&tool_msgs[0].content).unwrap();
            assert!(!meta_out.subtool_matches.is_empty());
            assert!(
                meta_out
                    .unlocked_tools
                    .iter()
                    .any(|t| t == "photo__command_run")
            );
            assert!(
                reqs[1]
                    .tools
                    .iter()
                    .any(|t| t.name == "photo__command_run"),
                "expected StickyToolTracker to keep photo__command_run active in Turn 2"
            );
            assert!(
                tool_msgs
                    .iter()
                    .any(|m| m.content.contains("ERROR: Discovery tool `photo__command_list` blocked")),
                "expected 4th photo__command_list blocked by DiscoveryLoopGuard"
            );
            let first_cmd_list_msg = tool_msgs
                .iter()
                .find(|m| m.tool_name.as_deref() == Some("photo__command_list"))
                .unwrap();
            assert!(
                first_cmd_list_msg.content.len() <= crate::context::SCOPED_LIST_COMMANDS_MAX_BYTES,
                "expected scoped compaction <= 2400 bytes, got {}",
                first_cmd_list_msg.content.len()
            );
        }

        // Fallback check: empty ToolRegistry falls back to legacy path (no meta-tools injected)
        let empty_reg = Arc::new(RwLock::new(
            mcp_router::ToolRegistry::build_from_tools(Vec::new(), embedder.as_ref()).unwrap(),
        ));
        let knowledge_fb = KnowledgeStore::new(storage.clone()).unwrap();
        let llm_fallback = Arc::new(CapturingWorkerLlm {
            turns: Mutex::new(VecDeque::from(vec![ChatResponse {
                content: "Done legacy".into(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            }])),
            reqs: Mutex::new(Vec::new()),
        });
        let orch_fb = SwarmOrchestrator::new(
            storage,
            knowledge_fb,
            mcp,
            Arc::clone(&llm_fallback) as Arc<dyn LlmProvider>,
            paths,
            &cfg,
        )
        .with_tool_registry(empty_reg)
        .with_subtool_index(subtools);
        let run_fb = orch_fb.create_run(req).unwrap();
        let detail_fb = orch_fb.execute_run(&run_fb.id, &[], false).await.unwrap();
        assert_eq!(detail_fb.run.status, SwarmStatus::Completed);
        let fb_reqs = llm_fallback.reqs.lock().unwrap();
        assert_eq!(fb_reqs.len(), 1);
        assert!(
            !fb_reqs[0]
                .tools
                .iter()
                .any(|t| mcp_router::is_meta_tool(&t.name)),
            "empty ToolRegistry must fall back strictly to legacy toolset without meta-tools"
        );
    }

    #[tokio::test]
    async fn swarm_orchestrator_wires_research_executor_and_dispatches_web_search() {
        use agent_llm::{ChatRequest, ChatResponse, LlmError, LlmProvider, TokenUsage};
        use agent_types::ToolCall;
        use async_trait::async_trait;
        use std::collections::VecDeque;
        use std::future::Future;
        use std::pin::Pin;
        use std::sync::Mutex;

        struct MockResearchExecutor {
            queries: Mutex<Vec<Vec<String>>>,
        }

        #[async_trait]
        impl crate::research_tools::ResearchToolExecutor for MockResearchExecutor {
            async fn web_search(
                &self,
                queries: Vec<String>,
                _max_results: u8,
            ) -> std::result::Result<String, String> {
                self.queries.lock().unwrap().push(queries);
                Ok(serde_json::json!({
                    "results": [{"title": "Live Result", "url": "https://example.com/news"}]
                })
                .to_string())
            }

            async fn web_read_urls(
                &self,
                _urls: Vec<String>,
                _save_to_workspace: bool,
            ) -> std::result::Result<String, String> {
                Ok("{}".to_string())
            }

            async fn deep_research(
                &self,
                _topic: String,
                _depth: String,
                _export_format: Option<String>,
            ) -> std::result::Result<String, String> {
                Ok("{}".to_string())
            }
        }

        struct ResearchSwarmLlm {
            worker_turns: Mutex<VecDeque<ChatResponse>>,
            worker_reqs: Mutex<Vec<ChatRequest>>,
        }

        impl LlmProvider for ResearchSwarmLlm {
            fn model_name(&self) -> &str {
                "mock-research-llm"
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
                    let sys = req.messages.first().map(|m| m.content.as_str()).unwrap_or("");
                    if sys.contains("Swarm Orchestrator Planner") {
                        return Ok(ChatResponse {
                            content: json!({
                                "goal": "Research Rust 2026 news",
                                "analysis": "Single web research worker",
                                "selectedSkills": [],
                                "tasks": [{
                                    "agentKey": "research-analyst",
                                    "name": "Web Research Analyst",
                                    "role": "specialist",
                                    "objective": "Tìm kiếm web tin tức mới nhất về Rust 2026",
                                    "assignedSkills": [],
                                    "servers": ["research"],
                                    "dependsOn": [],
                                    "expectedOutputs": [],
                                    "model": null
                                }]
                            })
                            .to_string(),
                            tool_calls: Vec::new(),
                            usage: TokenUsage::default(),
                        });
                    }
                    if sys.contains("Swarm Quality Evaluator") {
                        return Ok(ChatResponse {
                            content: json!({
                                "approved": true,
                                "score": 95,
                                "summary": "OK",
                                "findings": [],
                                "reworkTargets": []
                            })
                            .to_string(),
                            tool_calls: Vec::new(),
                            usage: TokenUsage::default(),
                        });
                    }
                    if sys.contains("Swarm Skill-Improver Agent") {
                        return Ok(ChatResponse {
                            content: "fallback".to_string(),
                            tool_calls: Vec::new(),
                            usage: TokenUsage::default(),
                        });
                    }
                    if sys.contains("Synthesizer") || sys.contains("tổng hợp kết quả") {
                        return Ok(ChatResponse {
                            content: "Báo cáo tổng hợp: https://example.com/news".to_string(),
                            tool_calls: Vec::new(),
                            usage: TokenUsage::default(),
                        });
                    }

                    self.worker_reqs.lock().unwrap().push(req);
                    self.worker_turns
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
        let ws = tmp.path().join("ws_research_swarm");
        fs::create_dir_all(&ws).unwrap();

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
        let cfg = AppConfig::default();
        let mcp = Arc::new(McpSupervisor::new(
            Default::default(),
            std::time::Duration::from_secs(5),
            40,
        ));
        let research_exec = Arc::new(MockResearchExecutor {
            queries: Mutex::new(Vec::new()),
        });

        let llm = Arc::new(ResearchSwarmLlm {
            worker_turns: Mutex::new(VecDeque::from(vec![
                ChatResponse {
                    content: String::new(),
                    tool_calls: vec![ToolCall {
                        id: Some("r1".to_string()),
                        name: "research__web_search".to_string(),
                        arguments: serde_json::json!({ "queries": ["Rust 2026 release"], "max_results": 3 }),
                    }],
                    usage: TokenUsage::default(),
                },
                ChatResponse {
                    content: "Đã tra cứu tại https://example.com/news.".to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                },
            ])),
            worker_reqs: Mutex::new(Vec::new()),
        });

        let orch = SwarmOrchestrator::new(
            storage,
            knowledge,
            mcp,
            Arc::clone(&llm) as Arc<dyn LlmProvider>,
            paths,
            &cfg,
        )
        .with_research_executor(Some(
            Arc::clone(&research_exec) as Arc<dyn crate::research_tools::ResearchToolExecutor>
        ));

        let run = orch
            .create_run(CreateSwarmRequest {
                prompt: "Tìm kiếm web tin tức mới nhất về Rust 2026".to_string(),
                input_path: None,
                workspace: ws.to_string_lossy().to_string(),
                max_rework_rounds: 0,
                skill_hints: Vec::new(),
                auto_apply_skill_improvements: false,
            })
            .unwrap();
        let detail = orch.execute_run(&run.id, &[], false).await.unwrap();
        assert_eq!(detail.run.status, SwarmStatus::Completed);
        assert!(
            detail.agents.iter().any(|a| {
                a.agent_key == "research-analyst"
                    && a.servers.iter().any(|s| s == "research")
                    && a.output_summary
                        .as_deref()
                        .is_some_and(|s| s.contains("https://example.com/news"))
            }),
            "expected research-analyst worker with research server and grounded output summary: {:?}",
            detail.agents
        );
        let reqs = llm.worker_reqs.lock().unwrap();
        assert!(!reqs.is_empty(), "expected worker LLM request");
        assert!(
            reqs[0].tools.iter().any(|t| t.name == "research__web_search"),
            "expected worker tools to include research__web_search"
        );
        let calls = research_exec.queries.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0], vec!["Rust 2026 release".to_string()]);
    }

    #[tokio::test]
    async fn web_account_swarm_wave_executes_workers_sequentially_without_interleaving() {
        use agent_llm::TokenUsage;
        use agent_types::ToolCall;
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct WebWaveAuditLlm {
            in_flight: AtomicUsize,
            max_in_flight: AtomicUsize,
            worker_events: Mutex<Vec<String>>,
            worker_turn_count: Mutex<HashMap<String, usize>>,
        }

        #[async_trait::async_trait]
        impl LlmProvider for WebWaveAuditLlm {
            fn model_name(&self) -> &str {
                "web/gemini/4-hydrogen"
            }

            async fn chat(&self, req: ChatRequest) -> agent_llm::Result<ChatResponse> {
                let cur = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                self.max_in_flight.fetch_max(cur, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;

                let sys = req
                    .messages
                    .iter()
                    .find(|m| m.role == MessageRole::System)
                    .map(|m| m.content.as_str())
                    .unwrap_or("");
                let user_text = req
                    .messages
                    .iter()
                    .filter(|m| m.role == MessageRole::User)
                    .map(|m| m.content.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");

                let resp = if sys.contains("Swarm Orchestrator Planner") {
                    ChatResponse {
                        content: serde_json::json!({
                            "goal": "Two parallel web-LLM workers in one wave",
                            "analysis": "Two independent workers in the same DAG wave",
                            "selectedSkills": [],
                            "tasks": [
                                {
                                    "agentKey": "web-worker-a",
                                    "name": "Web Worker A",
                                    "role": "specialist",
                                    "objective": "Task alpha for worker A",
                                    "assignedSkills": [],
                                    "servers": ["board"],
                                    "dependsOn": [],
                                    "expectedOutputs": [],
                                    "model": null
                                },
                                {
                                    "agentKey": "web-worker-b",
                                    "name": "Web Worker B",
                                    "role": "specialist",
                                    "objective": "Task beta for worker B",
                                    "assignedSkills": [],
                                    "servers": ["board"],
                                    "dependsOn": [],
                                    "expectedOutputs": [],
                                    "model": null
                                }
                            ]
                        })
                        .to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage::default(),
                    }
                } else if sys.contains("Swarm Quality Evaluator") {
                    ChatResponse {
                        content: serde_json::json!({
                            "approved": true,
                            "score": 96,
                            "summary": "Both web workers completed sequentially.",
                            "findings": [],
                            "reworkTargets": []
                        })
                        .to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage::default(),
                    }
                } else if sys.contains("Swarm Skill-Improver Agent") {
                    ChatResponse {
                        content: "fallback".to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage::default(),
                    }
                } else if sys.contains("Synthesizer") || sys.contains("tổng hợp kết quả") {
                    ChatResponse {
                        content: "Final synthesized summary.".to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage::default(),
                    }
                } else {
                    let key = if user_text.contains("Task alpha") || sys.contains("web-worker-a") {
                        "web-worker-a"
                    } else if user_text.contains("Task beta") || sys.contains("web-worker-b") {
                        "web-worker-b"
                    } else {
                        "unknown"
                    };
                    let turn = {
                        let mut counts = self.worker_turn_count.lock().unwrap();
                        let entry = counts.entry(key.to_string()).or_insert(0);
                        *entry += 1;
                        *entry
                    };
                    self.worker_events
                        .lock()
                        .unwrap()
                        .push(format!("{key}:turn{turn}"));
                    if turn == 1 {
                        ChatResponse {
                            content: String::new(),
                            tool_calls: vec![ToolCall {
                                id: Some(format!("tc_{key}_1")),
                                name: "board__list_tasks".to_string(),
                                arguments: serde_json::json!({}),
                            }],
                            usage: TokenUsage::default(),
                        }
                    } else {
                        ChatResponse {
                            content: format!("Completed {key} cleanly."),
                            tool_calls: Vec::new(),
                            usage: TokenUsage::default(),
                        }
                    }
                };

                self.in_flight.fetch_sub(1, Ordering::SeqCst);
                Ok(resp)
            }
        }

        let tmp = tempfile::TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws_web_serial");
        fs::create_dir_all(&ws).unwrap();

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
        let cfg = AppConfig::default();
        let mcp = Arc::new(McpSupervisor::new(
            Default::default(),
            std::time::Duration::from_secs(5),
            40,
        ));
        let llm = Arc::new(WebWaveAuditLlm {
            in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
            worker_events: Mutex::new(Vec::new()),
            worker_turn_count: Mutex::new(HashMap::new()),
        });

        let orch = SwarmOrchestrator::new(
            storage,
            knowledge,
            mcp,
            Arc::clone(&llm) as Arc<dyn LlmProvider>,
            paths,
            &cfg,
        );
        let run = orch
            .create_run(CreateSwarmRequest {
                prompt: "Run two independent web-LLM workers in one wave".to_string(),
                input_path: None,
                workspace: ws.to_string_lossy().to_string(),
                max_rework_rounds: 0,
                skill_hints: Vec::new(),
                auto_apply_skill_improvements: false,
            })
            .unwrap();
        let detail = orch.execute_run(&run.id, &[], false).await.unwrap();
        assert_eq!(detail.run.status, SwarmStatus::Completed);
        assert_eq!(
            llm.max_in_flight.load(Ordering::SeqCst),
            1,
            "web-account swarm wave must never overlap concurrent turns on the same web tab"
        );
        let events = llm.worker_events.lock().unwrap().clone();
        assert_eq!(
            events,
            vec![
                "web-worker-a:turn1",
                "web-worker-a:turn2",
                "web-worker-b:turn1",
                "web-worker-b:turn2",
            ],
            "worker A must finish all incremental turns before worker B starts to avoid sync_state thrash"
        );
    }

    #[tokio::test]
    async fn web_serial_wave_aborts_remaining_workers_on_provider_outage() {
        use agent_llm::{ChatRequest, ChatResponse, LlmError, LlmProvider, TokenUsage};
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct FailingWebLlm {
            worker_calls: AtomicUsize,
        }

        #[async_trait::async_trait]
        impl LlmProvider for FailingWebLlm {
            fn model_name(&self) -> &str {
                "web/gemini-default"
            }

            async fn chat(&self, req: ChatRequest) -> agent_llm::Result<ChatResponse> {
                let user_text = req
                    .messages
                    .iter()
                    .rev()
                    .find(|m| m.role == MessageRole::User)
                    .map(|m| m.content.as_str())
                    .unwrap_or_default();
                let sys_text = req
                    .messages
                    .first()
                    .map(|m| m.content.as_str())
                    .unwrap_or_default();
                if sys_text.contains("Swarm Orchestrator Planner") {
                    let plan_json = serde_json::json!({
                        "goal": "Fail-fast test",
                        "analysis": "Two web workers in wave 1",
                        "selectedSkills": [],
                        "tasks": [
                            {
                                "agentKey": "web-worker-1",
                                "name": "Web 1",
                                "objective": "First task",
                                "assignedSkills": [],
                                "servers": [],
                                "dependsOn": [],
                                "expectedOutputs": []
                            },
                            {
                                "agentKey": "web-worker-2",
                                "name": "Web 2",
                                "objective": "Second task",
                                "assignedSkills": [],
                                "servers": [],
                                "dependsOn": [],
                                "expectedOutputs": []
                            }
                        ]
                    });
                    return Ok(ChatResponse {
                        content: plan_json.to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage::default(),
                    });
                }
                if user_text.contains("First task") || user_text.contains("Second task") {
                    self.worker_calls.fetch_add(1, Ordering::SeqCst);
                    return Err(LlmError::Api {
                        status: 503,
                        body: "all gateway providers failed: web/gemini-default: provider `web/gemini-default` timed out after 90s; ollama-fallback: http request error: error sending request for url (https://ollama.com/api/chat)".into(),
                    });
                }
                Ok(ChatResponse {
                    content: "ok".into(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                })
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("ws_outage");
        fs::create_dir_all(&ws).unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
        let cfg = AppConfig::default();
        let mcp = Arc::new(McpSupervisor::new(
            Default::default(),
            std::time::Duration::from_secs(5),
            40,
        ));
        let llm = Arc::new(FailingWebLlm {
            worker_calls: AtomicUsize::new(0),
        });
        let orch = SwarmOrchestrator::new(
            storage.clone(),
            knowledge,
            mcp,
            Arc::clone(&llm) as Arc<dyn LlmProvider>,
            paths,
            &cfg,
        );
        let run = orch
            .create_run(CreateSwarmRequest {
                prompt: "Two web workers hitting outage".into(),
                input_path: None,
                workspace: ws.to_string_lossy().to_string(),
                max_rework_rounds: 0,
                skill_hints: Vec::new(),
                auto_apply_skill_improvements: false,
            })
            .unwrap();
        let err = orch.execute_run(&run.id, &[], false).await.unwrap_err();
        assert!(err.to_string().contains("all gateway providers failed"));
        assert_eq!(
            llm.worker_calls.load(Ordering::SeqCst),
            1,
            "second queued web worker must NOT call the dead Web LLM after provider outage"
        );
        let agents = storage.list_swarm_agents(&run.id).unwrap();
        let w1 = agents.iter().find(|a| a.agent_key == "web-worker-1").unwrap();
        let w2 = agents.iter().find(|a| a.agent_key == "web-worker-2").unwrap();
        assert_eq!(w1.status, SwarmAgentStatus::Failed);
        assert!(
            w1.error
                .as_deref()
                .is_some_and(|e| e.contains("Gợi ý khắc phục:"))
        );
        assert_eq!(w2.status, SwarmAgentStatus::Skipped);
    }

    #[tokio::test]
    async fn cancel_job_stops_swarm_worker_and_finalizes_cancelled_status() {
        use agent_llm::{ChatRequest, ChatResponse, LlmProvider, TokenUsage};
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CancelMidTurnLlm {
            storage: Storage,
            job_id: String,
            worker_calls: AtomicUsize,
            cancelled_once: std::sync::atomic::AtomicBool,
        }

        #[async_trait::async_trait]
        impl LlmProvider for CancelMidTurnLlm {
            fn model_name(&self) -> &str {
                "custom-test-model"
            }

            async fn chat(&self, req: ChatRequest) -> agent_llm::Result<ChatResponse> {
                let sys_text = req
                    .messages
                    .first()
                    .map(|m| m.content.as_str())
                    .unwrap_or_default();
                if sys_text.contains("Swarm Orchestrator Planner") {
                    let plan_json = serde_json::json!({
                        "goal": "Cancel propagation test",
                        "analysis": "Two sequential workers: cancel during worker-1",
                        "selectedSkills": [],
                        "tasks": [
                            {
                                "agentKey": "market-researcher",
                                "name": "Market Researcher",
                                "objective": "Research loop",
                                "assignedSkills": [],
                                "servers": [],
                                "dependsOn": [],
                                "expectedOutputs": []
                            },
                            {
                                "agentKey": "swot-reporter",
                                "name": "SWOT Reporter",
                                "objective": "Should never run after cancel",
                                "assignedSkills": [],
                                "servers": [],
                                "dependsOn": ["market-researcher"],
                                "expectedOutputs": []
                            }
                        ]
                    });
                    return Ok(ChatResponse {
                        content: plan_json.to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage::default(),
                    });
                }

                let call_no = self.worker_calls.fetch_add(1, Ordering::SeqCst) + 1;
                if call_no == 1 && !self.cancelled_once.swap(true, Ordering::SeqCst) {
                    // Simulate `harness.cancel_job(job_id)` setting only `jobs.status = cancelled`
                    // while `swarm_runs.status` is still `executing`.
                    let mut job = self.storage.get_job(&self.job_id).unwrap();
                    job.status = JobStatus::Cancelled;
                    self.storage.update_job(&job).unwrap();
                    return Ok(ChatResponse {
                        content: "Calling tool after cancel".into(),
                        tool_calls: vec![agent_types::ToolCall {
                            id: Some("tc-after-cancel".into()),
                            name: "file__write_text".into(),
                            arguments: serde_json::json!({
                                "path": "should_not_exist.md",
                                "content": "nope"
                            }),
                        }],
                        usage: TokenUsage::default(),
                    });
                }

                Ok(ChatResponse {
                    content: "unexpected extra turn".into(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                })
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("ws_cancel");
        fs::create_dir_all(&ws).unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
        let cfg = AppConfig::default();
        let mcp = Arc::new(McpSupervisor::new(
            Default::default(),
            std::time::Duration::from_secs(5),
            40,
        ));

        // Create run first so we have job_id to hand to the mock LLM.
        let placeholder_llm = Arc::new(agent_llm::ScriptedProvider::new(vec![]));
        let setup_orch = SwarmOrchestrator::new(
            storage.clone(),
            knowledge.clone(),
            Arc::clone(&mcp),
            placeholder_llm,
            paths.clone(),
            &cfg,
        );
        let run = setup_orch
            .create_run(CreateSwarmRequest {
                prompt: "Test cancel_job stops swarm worker".into(),
                input_path: None,
                workspace: ws.to_string_lossy().to_string(),
                max_rework_rounds: 0,
                skill_hints: Vec::new(),
                auto_apply_skill_improvements: false,
            })
            .unwrap();

        let llm = Arc::new(CancelMidTurnLlm {
            storage: storage.clone(),
            job_id: run.job_id.clone(),
            worker_calls: AtomicUsize::new(0),
            cancelled_once: std::sync::atomic::AtomicBool::new(false),
        });
        let orch = SwarmOrchestrator::new(
            storage.clone(),
            knowledge,
            mcp,
            Arc::clone(&llm) as Arc<dyn LlmProvider>,
            paths,
            &cfg,
        );

        let detail = orch.execute_run(&run.id, &[], false).await.unwrap();
        assert_eq!(detail.run.status, SwarmStatus::Cancelled);
        assert_eq!(
            llm.worker_calls.load(Ordering::SeqCst),
            1,
            "worker must exit after cancel and never execute another turn or downstream worker"
        );
        assert!(
            !ws.join("should_not_exist.md").exists(),
            "tool call emitted after job_cancelled must not execute"
        );
        let live_job = storage.get_job(&run.job_id).unwrap();
        assert_eq!(live_job.status, JobStatus::Cancelled);
        for agent in &detail.agents {
            assert!(
                !matches!(
                    agent.status,
                    SwarmAgentStatus::Queued
                        | SwarmAgentStatus::Thinking
                        | SwarmAgentStatus::Running
                        | SwarmAgentStatus::Reviewing
                        | SwarmAgentStatus::Reworking
                ),
                "agent `{}` left stale in active status {:?}",
                agent.agent_key,
                agent.status
            );
            assert!(
                agent.finished_at.is_some(),
                "agent `{}` must have finished_at set on cancel",
                agent.agent_key
            );
        }
    }

    #[tokio::test]
    async fn cancel_job_aborts_inflight_swarm_llm_call() {
        use agent_llm::{ChatRequest, ChatResponse, LlmProvider, TokenUsage};
        use std::sync::atomic::{AtomicBool, Ordering};

        struct BlockingLlm {
            entered_worker: Arc<AtomicBool>,
        }

        #[async_trait::async_trait]
        impl LlmProvider for BlockingLlm {
            fn model_name(&self) -> &str {
                "custom-slow-model"
            }

            async fn chat(&self, req: ChatRequest) -> agent_llm::Result<ChatResponse> {
                let sys_text = req
                    .messages
                    .first()
                    .map(|m| m.content.as_str())
                    .unwrap_or_default();
                if sys_text.contains("Swarm Orchestrator Planner") {
                    let plan_json = serde_json::json!({
                        "goal": "Inflight cancel test",
                        "analysis": "Single slow worker",
                        "selectedSkills": [],
                        "tasks": [
                            {
                                "agentKey": "slow-worker",
                                "name": "Slow Worker",
                                "objective": "Hang forever",
                                "assignedSkills": [],
                                "servers": [],
                                "dependsOn": [],
                                "expectedOutputs": []
                            }
                        ]
                    });
                    return Ok(ChatResponse {
                        content: plan_json.to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage::default(),
                    });
                }
                self.entered_worker.store(true, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                Ok(ChatResponse {
                    content: "should never finish".into(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                })
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("ws_cancel_inflight");
        fs::create_dir_all(&ws).unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
        let cfg = AppConfig::default();
        let mcp = Arc::new(McpSupervisor::new(
            Default::default(),
            std::time::Duration::from_secs(5),
            40,
        ));
        let entered_worker = Arc::new(AtomicBool::new(false));
        let llm = Arc::new(BlockingLlm {
            entered_worker: Arc::clone(&entered_worker),
        });
        let orch = SwarmOrchestrator::new(
            storage.clone(),
            knowledge,
            mcp,
            llm,
            paths,
            &cfg,
        );
        let run = orch
            .create_run(CreateSwarmRequest {
                prompt: "Test inflight cancel".into(),
                input_path: None,
                workspace: ws.to_string_lossy().to_string(),
                max_rework_rounds: 0,
                skill_hints: Vec::new(),
                auto_apply_skill_improvements: false,
            })
            .unwrap();

        let storage_bg = storage.clone();
        let job_id_bg = run.job_id.clone();
        let entered_bg = Arc::clone(&entered_worker);
        let canceller = tokio::spawn(async move {
            while !entered_bg.load(Ordering::SeqCst) {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            let mut job = storage_bg.get_job(&job_id_bg).unwrap();
            job.status = JobStatus::Cancelled;
            storage_bg.update_job(&job).unwrap();
        });

        let detail = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            orch.execute_run(&run.id, &[], false),
        )
        .await
        .expect("in-flight swarm LLM call must abort promptly after cancel")
        .unwrap();
        canceller.await.unwrap();

        assert_eq!(detail.run.status, SwarmStatus::Cancelled);
        let worker = detail
            .agents
            .iter()
            .find(|a| a.agent_key == "slow-worker")
            .unwrap();
        assert_eq!(worker.status, SwarmAgentStatus::Skipped);
        assert!(worker.finished_at.is_some());
    }

    #[test]
    fn cap_job_messages_window_preserves_system_and_bounds_history() {
        let mut msgs = vec![Message::system("sys")];
        for i in 0..30 {
            msgs.push(Message::user(format!("msg {i}")));
        }
        cap_job_messages_window(&mut msgs, MAX_JOB_MESSAGES_WINDOW);
        assert_eq!(msgs.len(), MAX_JOB_MESSAGES_WINDOW);
        assert_eq!(msgs[0].role, MessageRole::System);
        assert_eq!(msgs.last().unwrap().content, "msg 29");
    }

    #[test]
    fn build_isolated_worker_prompt_preserves_session_handoff_intact_without_mutating_system_prefix() {
        let handoff = format!(
            "<session_handoff>\nSession Turn: 1 | Round: 3 | Score: 98/100\nVerified Artifacts:\n- C:/ws/session1_report.md\nSummary: {}\n</session_handoff>",
            "detail ".repeat(220)
        );
        let kb_block = format!(
            "<knowledge>\nUnrelated legacy note about astronomy.\n</knowledge>\n\n{handoff}"
        );
        let worker = SwarmAgentNode {
            id: "w2".to_string(),
            swarm_id: "s2".to_string(),
            agent_key: "followup_writer".to_string(),
            name: "Followup Writer".to_string(),
            role: SwarmAgentRole::Subagent,
            status: SwarmAgentStatus::Running,
            model: None,
            assigned_skills: Vec::new(),
            servers: vec!["board".to_string()],
            depends_on: Vec::new(),
            objective: "Write followup.md".to_string(),
            attempt: 1,
            output_summary: None,
            artifacts: Vec::new(),
            error: None,
            started_at: None,
            finished_at: None,
            token_in: 0,
            token_out: 0,
        };
        let static_sys = "Static worker system prompt";
        let expected_by_key = HashMap::new();
        let isolated = build_isolated_worker_prompt(
            static_sys,
            &worker,
            Path::new("C:/ws"),
            None,
            "Create followup.md from prior session",
            &kb_block,
            &["followup.md".to_string()],
            &[],
            &expected_by_key,
            None,
        );
        assert_eq!(isolated.system_prompt, static_sys);
        assert!(isolated.user_prompt.contains(&handoff));
        assert!(isolated.user_prompt.contains("C:/ws/session1_report.md"));
        assert!(isolated.user_prompt.contains("</session_handoff>"));
        assert!(!isolated.user_prompt.contains("Unrelated legacy note about astronomy."));
    }
}

/// Extracts all well-formed `<session_handoff>...</session_handoff>` blocks from `kb_block`
/// so cross-session handoff state bypasses keyword-filtered KB slicing and stays intact.
fn extract_session_handoff_blocks(kb_block: &str) -> (Vec<String>, String) {
    const OPEN: &str = "<session_handoff>";
    const CLOSE: &str = "</session_handoff>";

    let mut blocks = Vec::new();
    let mut remaining = String::with_capacity(kb_block.len());
    let mut cursor = 0usize;

    while let Some(rel_open) = kb_block[cursor..].find(OPEN) {
        let open_idx = cursor + rel_open;
        let after_open = open_idx + OPEN.len();
        let Some(rel_close) = kb_block[after_open..].find(CLOSE) else {
            break;
        };
        let close_end = after_open + rel_close + CLOSE.len();
        remaining.push_str(&kb_block[cursor..open_idx]);
        blocks.push(kb_block[open_idx..close_end].to_string());
        cursor = close_end;
    }
    remaining.push_str(&kb_block[cursor..]);
    (blocks, remaining)
}
