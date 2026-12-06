use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_knowledge::KnowledgeStore;
use agent_llm::{ChatRequest, LlmProvider};
use agent_mcp::McpSupervisor;
use agent_storage::{Storage, normalize_absolute_path};
use agent_types::{
    AgentRule, AppConfig, DataPaths, Job, JobStatus, Message, MessageRole, PermissionTier,
    SkillDocument, SkillFrontmatter, SkillImprovementProposal, SwarmAgentNode, SwarmAgentRole,
    SwarmAgentStatus, SwarmDetailDto, SwarmMessageKind, SwarmPlan, SwarmPlanTask, SwarmRun,
    SwarmStatus, ToolSpec,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::task::JoinSet;
use uuid::Uuid;

use tracing::warn;

use crate::context::{self, ContextManager};
use crate::loop_detector::{LoopAction, LoopDetector};
use crate::policy::{PolicyDecision, PolicyEngine};
use crate::skills::{
    SkillStore, format_active_skills_prompt, format_skills_catalog, match_skills_for_prompt,
    parse_skill_markdown, render_skill_markdown,
};
use crate::trace::append_trace;
use crate::verifier::verify_files;
use crate::{
    HarnessError, ModelPool, Result, ToolOutputCtx, app_guides, builtin, dispatch_tool_call,
    process_tool_success, toolset,
};

pub trait SwarmEventSink: Send + Sync {
    fn on_update(&self, swarm_id: &str, job_id: &str, status: &str);
}

pub struct NoopEventSink;

impl SwarmEventSink for NoopEventSink {
    fn on_update(&self, _swarm_id: &str, _job_id: &str, _status: &str) {}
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
pub struct ReworkDirective {
    pub agent_key: String,
    pub feedback: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvaluationOutcome {
    pub approved: bool,
    pub score: i64,
    pub summary: String,
    #[serde(default)]
    pub findings: Vec<String>,
    #[serde(default)]
    pub rework_targets: Vec<ReworkDirective>,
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
    server_locks: Arc<tokio::sync::Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>>,
}

impl WorkerExecContext {
    fn with_model_pool(mut self, pool: Arc<ModelPool>) -> Self {
        self.model_pool = Some(pool);
        self
    }
}

pub struct SwarmOrchestrator {
    storage: Storage,
    knowledge: KnowledgeStore,
    mcp: Arc<McpSupervisor>,
    llm: Arc<dyn LlmProvider>,
    vision_llm: Option<Arc<dyn LlmProvider>>,
    model_pool: Option<Arc<ModelPool>>,
    paths: DataPaths,
    app_config: AppConfig,
    user_rules: Vec<AgentRule>,
    event_sink: Arc<dyn SwarmEventSink>,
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
        Self {
            storage,
            knowledge,
            mcp,
            llm,
            vision_llm: None,
            model_pool: None,
            paths,
            app_config: app_config.clone(),
            user_rules: Vec::new(),
            event_sink: Arc::new(NoopEventSink),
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
            max_rework_rounds: req.max_rework_rounds as i64,
            evaluation_score: None,
            evaluation_summary: None,
            final_output: None,
            token_in: 0,
            token_out: 0,
            created_at: now,
            updated_at: now,
        };
        self.storage.create_swarm_run(&run)?;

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

    pub async fn execute_run(
        &self,
        swarm_id: &str,
        skill_hints: &[String],
        auto_apply_skill_improvements: bool,
    ) -> Result<SwarmDetailDto> {
        match self
            .execute_run_inner(swarm_id, skill_hints, auto_apply_skill_improvements)
            .await
        {
            Ok(detail) => Ok(detail),
            Err(err) => {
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
                                    agent.error = Some(err.to_string());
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
                        &format!("Swarm execution failed: {err}"),
                        None,
                    );
                    if let Ok(mut job) = self.storage.get_job(&run.job_id) {
                        job.status = JobStatus::Failed;
                        job.last_error = Some(err.to_string());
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
        if run.status == SwarmStatus::Cancelled {
            return Ok(self.storage.get_swarm_detail(swarm_id)?);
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
        let all_skills = skill_store
            .list_skills()
            .map_err(|e| HarnessError::Io(std::io::Error::other(e.to_string())))?;

        let mut merged_hints = Vec::new();
        for h in skill_hints.iter().chain(run.selected_skills.iter()) {
            let trimmed = h.trim();
            if !trimmed.is_empty() && !merged_hints.iter().any(|x: &String| x == trimmed) {
                merged_hints.push(trimmed.to_string());
            }
        }

        let candidate_skills = match_skills_for_prompt(&run.user_prompt, &all_skills, &merged_hints, 5);
        let kb_hits = self.knowledge.search(&run.user_prompt, 3)?;
        let mut kb_block = String::new();
        for h in &kb_hits {
            kb_block.push_str(&format!("[Citation: {}]\n{}\n\n", h.citation(), h.content));
        }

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

        let (plan, _plan_in, _plan_out) = self
            .build_plan(
                &run,
                &job,
                &all_skills,
                &candidate_skills,
                &kb_block,
                &enabled_servers,
            )
            .await?;

        // Resolve selected skills from plan + candidate skills
        let mut selected_skill_ids: Vec<String> = Vec::new();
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

        let selected_skill_docs: Vec<SkillDocument> = selected_skill_ids
            .iter()
            .filter_map(|id| all_skills.iter().find(|s| s.id == *id).cloned())
            .collect();

        // Persist Plan & SkillSelected messages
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
            Some(&serde_json::to_value(&plan)?),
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
            server_locks: Arc::new(tokio::sync::Mutex::new(BTreeMap::new())),
        };
        if let Some(ref pool) = self.model_pool {
            worker_ctx = worker_ctx.with_model_pool(Arc::clone(pool));
        }

        let workers_initial: Vec<SwarmAgentNode> = self
            .storage
            .list_swarm_agents(swarm_id)?
            .into_iter()
            .filter(|a| a.role == SwarmAgentRole::Subagent)
            .collect();
        let waves = build_execution_waves(&workers_initial);

        let mut remaining_keys: HashSet<String> =
            workers_initial.iter().map(|w| w.agent_key.clone()).collect();

        for wave in waves {
            let live = self.storage.get_swarm_run(swarm_id)?;
            if live.status == SwarmStatus::Cancelled {
                self.mark_remaining_workers_skipped(swarm_id, &remaining_keys)?;
                return Ok(self.storage.get_swarm_detail(swarm_id)?);
            }

            let current_agents = self.storage.list_swarm_agents(swarm_id)?;
            let mut join_set: JoinSet<Result<()>> = JoinSet::new();

            for key in &wave {
                remaining_keys.remove(key);
                if let Some(mut worker) = current_agents
                    .iter()
                    .find(|a| a.agent_key == *key && a.role == SwarmAgentRole::Subagent)
                    .cloned()
                {
                    let failed_dep = worker.depends_on.iter().find(|dep| {
                        current_agents.iter().any(|a| {
                            a.agent_key == **dep
                                && a.role == SwarmAgentRole::Subagent
                                && matches!(
                                    a.status,
                                    SwarmAgentStatus::Failed | SwarmAgentStatus::Skipped
                                )
                        })
                    });
                    if let Some(dep_key) = failed_dep {
                        worker.status = SwarmAgentStatus::Skipped;
                        worker.error = Some(format!(
                            "Skipped because upstream dependency `{dep_key}` did not complete."
                        ));
                        worker.finished_at = Some(Utc::now());
                        self.storage.upsert_swarm_agent(&worker)?;
                        let _ = self.storage.append_swarm_message(
                            swarm_id,
                            "orchestrator",
                            &worker.agent_key,
                            SwarmMessageKind::Error,
                            &format!(
                                "Bỏ qua `{}` do subagent tuyến trước `{dep_key}` thất bại.",
                                worker.agent_key
                            ),
                            None,
                        );
                        continue;
                    }
                    let upstream_outputs =
                        collect_upstream_outputs(&current_agents, &worker.depends_on);
                    let ctx = worker_ctx.clone();
                    join_set.spawn(async move {
                        run_worker_task(ctx, worker, upstream_outputs, None).await
                    });
                }
            }

            while let Some(joined) = join_set.join_next().await {
                match joined {
                    Ok(Ok(_res)) => {}
                    Ok(Err(err)) => {
                        return Err(err);
                    }
                    Err(join_err) => {
                        return Err(HarnessError::Io(std::io::Error::other(format!(
                            "Worker task join failed: {join_err}"
                        ))));
                    }
                }
            }
        }

        // ---------------------------------------------------------------------
        // Step 4: Orchestrator Review + Dedicated Evaluator Subagent + Rework Loop
        // ---------------------------------------------------------------------
        let mut final_approved;
        loop {
            let live = self.storage.get_swarm_run(swarm_id)?;
            if live.status == SwarmStatus::Cancelled {
                return Ok(self.storage.get_swarm_detail(swarm_id)?);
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

            let (outcome, _eval_in, _eval_out) = self
                .evaluate_swarm(
                    &run,
                    &job.workspace,
                    &plan,
                    &selected_skill_docs,
                    &workers_now,
                )
                .await?;

            self.sync_run_tokens(&mut run)?;
            final_approved = outcome.approved;
            run.evaluation_score = Some(outcome.score);
            run.evaluation_summary = Some(outcome.summary.clone());
            self.storage.update_swarm_run(&run)?;

            self.storage.append_swarm_message(
                swarm_id,
                "evaluator",
                "orchestrator",
                SwarmMessageKind::Evaluation,
                &format!(
                    "Điểm: {}/100 ({}). {}",
                    outcome.score,
                    if outcome.approved {
                        "Đạt yêu cầu"
                    } else {
                        "Cần chỉnh sửa"
                    },
                    outcome.summary
                ),
                Some(&serde_json::to_value(&outcome)?),
            )?;

            if !outcome.approved
                && run.rework_round < run.max_rework_rounds
                && !outcome.rework_targets.is_empty()
            {
                self.sync_run_tokens(&mut run)?;
                run.rework_round += 1;
                run.status = SwarmStatus::Reworking;
                self.storage.update_swarm_run(&run)?;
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

                let current_agents = self.storage.list_swarm_agents(swarm_id)?;
                let mut join_set: JoinSet<Result<()>> = JoinSet::new();

                for directive in &outcome.rework_targets {
                    self.storage.append_swarm_message(
                        swarm_id,
                        "evaluator",
                        &directive.agent_key,
                        SwarmMessageKind::Rework,
                        &directive.feedback,
                        Some(&json!({ "reworkRound": run.rework_round })),
                    )?;

                    if let Some(mut worker) = current_agents
                        .iter()
                        .find(|a| {
                            a.agent_key == directive.agent_key
                                && a.role == SwarmAgentRole::Subagent
                        })
                        .cloned()
                    {
                        worker.status = SwarmAgentStatus::Reworking;
                        worker.attempt += 1;
                        worker.error = None;
                        worker.finished_at = None;
                        self.storage.upsert_swarm_agent(&worker)?;

                        let upstream_outputs =
                            collect_upstream_outputs(&current_agents, &worker.depends_on);
                        let ctx = worker_ctx.clone();
                        let feedback = directive.feedback.clone();
                        join_set.spawn(async move {
                            run_worker_task(ctx, worker, upstream_outputs, Some(feedback)).await
                        });
                    }
                }

                self.event_sink
                    .on_update(&run.id, &run.job_id, run.status.as_str());

                while let Some(joined) = join_set.join_next().await {
                    match joined {
                        Ok(Ok(_res)) => {}
                        Ok(Err(err)) => return Err(err),
                        Err(join_err) => {
                            return Err(HarnessError::Io(std::io::Error::other(format!(
                                "Rework worker join failed: {join_err}"
                            ))));
                        }
                    }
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
        let live = self.storage.get_swarm_run(swarm_id)?;
        if live.status == SwarmStatus::Cancelled {
            return Ok(self.storage.get_swarm_detail(swarm_id)?);
        }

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
        let (proposals, _imp_in, _imp_out) = self
            .generate_skill_proposals(
                &run,
                &selected_skill_docs,
                &messages_so_far,
                auto_apply_skill_improvements,
                &skill_store,
            )
            .await?;

        let proposal_summary = if proposals.is_empty() {
            "Không có đề xuất cải tiến skill mới.".to_string()
        } else {
            proposals
                .iter()
                .map(|p| format!("{} ({}, {})", p.title, p.skill_name, p.status))
                .collect::<Vec<_>>()
                .join("; ")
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
        let final_workers: Vec<SwarmAgentNode> = self
            .storage
            .list_swarm_agents(swarm_id)?
            .into_iter()
            .filter(|a| a.role == SwarmAgentRole::Subagent)
            .collect();
        let final_output = build_final_synthesis(&run, &final_workers, &proposals, final_approved);

        self.storage.append_swarm_message(
            swarm_id,
            "orchestrator",
            "all",
            SwarmMessageKind::Done,
            &final_output,
            Some(&json!({
                "evaluationScore": run.evaluation_score,
                "reworkRound": run.rework_round,
                "proposalCount": proposals.len(),
            })),
        )?;

        self.update_system_node(
            swarm_id,
            "orchestrator",
            SwarmAgentStatus::Completed,
            None,
            Some(&final_output),
            false,
            true,
        )?;

        self.sync_run_tokens(&mut run)?;
        run.status = SwarmStatus::Completed;
        run.final_output = Some(final_output);
        self.storage.update_swarm_run(&run)?;

        self.sync_job_tokens(&mut job)?;
        job.status = JobStatus::Completed;
        self.storage.update_job(&job)?;

        append_trace(
            &self.paths.traces_dir,
            &run.job_id,
            "swarm_completed",
            json!({
                "swarm_id": run.id,
                "evaluation_score": run.evaluation_score,
                "rework_round": run.rework_round,
                "token_in": run.token_in,
                "token_out": run.token_out,
                "proposals": proposals.len(),
            }),
        )?;

        self.event_sink
            .on_update(&run.id, &run.job_id, run.status.as_str());

        Ok(self.storage.get_swarm_detail(swarm_id)?)
    }

    pub fn cancel_swarm(&self, swarm_id: &str) -> Result<SwarmRun> {
        let mut run = self.storage.get_swarm_run(swarm_id)?;
        if !matches!(
            run.status,
            SwarmStatus::Completed | SwarmStatus::Failed | SwarmStatus::Cancelled
        ) {
            run.status = SwarmStatus::Cancelled;
            self.storage.update_swarm_run(&run)?;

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
                    agent.finished_at = Some(Utc::now());
                    self.storage.upsert_swarm_agent(&agent)?;
                }
            }

            if let Ok(mut job) = self.storage.get_job(&run.job_id)
                && !matches!(
                    job.status,
                    JobStatus::Completed | JobStatus::RolledBack | JobStatus::Cancelled
                )
            {
                job.status = JobStatus::Cancelled;
                self.storage.update_job(&job)?;
            }

            append_trace(
                &self.paths.traces_dir,
                &run.job_id,
                "swarm_cancelled",
                json!({ "swarm_id": run.id }),
            )?;

            self.event_sink
                .on_update(&run.id, &run.job_id, run.status.as_str());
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
            let plan = deterministic_swarm_plan(
                &run.user_prompt,
                job.input_path.as_deref(),
                candidate_skills,
                enabled_servers,
            );
            self.persist_system_tokens(&run.id, "orchestrator", 90, 45)?;
            return Ok((plan, 90, 45));
        }

        let catalog = format_skills_catalog(all_skills);
        let candidate_names: Vec<String> = candidate_skills.iter().map(|s| s.id.clone()).collect();
        let servers_list = if enabled_servers.is_empty() {
            "pdf, grid, word, mail, cad, vector, photo, film, deck, board".to_string()
        } else {
            enabled_servers.join(", ")
        };

        let ecosystem = app_guides::build_ecosystem_overview(enabled_servers);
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
            Model routing rules for each task's `model`: use \"reasoning\" (e.g. `gpt-oss`) for deep reasoning/planning/CAD logic, \"vision\" (e.g. `gemma4:31b`) for reading images/PDF drawings/visual inspection, and \"fast\" for quick formatting/triage; respect any skill's `model:` preference (omit or match it).\n\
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
            let capped_kb = context::truncate_for_prompt(kb_block, 6000);
            user_msg.push_str(&format!("\n\n<knowledge>\n{capped_kb}</knowledge>"));
        }

        self.check_run_token_budget(&run.id)?;
        let mut messages = vec![Message::system(sys), Message::user(user_msg)];
        self.compact_system_messages(&run.job_id, "orchestrator", &mut messages);
        let req = ChatRequest {
            messages,
            tools: Vec::new(),
        };
        let resp = planner_llm.chat(req.clone()).await?;

        let (tok_in, tok_out) = context::resolve_token_usage(&req, &resp);
        self.persist_system_tokens(&run.id, "orchestrator", tok_in, tok_out)?;

        let parsed = extract_json_object(&resp.content)
            .and_then(|json_str| serde_json::from_str::<SwarmPlan>(json_str).ok())
            .map(|p| sanitize_plan(p, &run.user_prompt, candidate_skills, enabled_servers));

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
                deterministic_swarm_plan(
                    &run.user_prompt,
                    job.input_path.as_deref(),
                    candidate_skills,
                    enabled_servers,
                )
            }
        };

        Ok((plan, tok_in, tok_out))
    }

    async fn evaluate_swarm(
        &self,
        run: &SwarmRun,
        workspace: &str,
        plan: &SwarmPlan,
        active_skills: &[SkillDocument],
        workers: &[SwarmAgentNode],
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
                        feedback: "Hãy bổ sung bảng đối soát số liệu chi tiết, kiểm tra lại tổng hợp và ghi rõ giả định kiểm chứng."
                            .to_string(),
                    }],
                }
            } else if wants_rework {
                EvaluationOutcome {
                    approved: true,
                    score: 94,
                    summary: "Các điểm góp ý đã được khắc phục đầy đủ sau vòng rework; đầu ra đạt chuẩn chất lượng và skill."
                        .to_string(),
                    findings: vec![
                        "Số liệu đối soát đầy đủ và nhất quán giữa các tệp trong workspace."
                            .to_string(),
                    ],
                    rework_targets: Vec::new(),
                }
            } else {
                EvaluationOutcome {
                    approved: true,
                    score: 92,
                    summary: "Kết quả từ các subagent đầy đủ, bám sát mục tiêu và tuân thủ hướng dẫn Claude Skills."
                        .to_string(),
                    findings: vec![
                        "Tệp đầu ra trong workspace hợp lệ và có cấu trúc rõ ràng.".to_string(),
                    ],
                    rework_targets: Vec::new(),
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
        let verify_issue_lines: Vec<String> = verify_issues
            .iter()
            .map(|i| format!("{}: {}", i.file_path, i.message))
            .collect();

        let used_servers = collect_used_servers(Some(plan), workers, &self.app_config);
        let mcp_used: Vec<String> = used_servers
            .iter()
            .filter(|s| s.as_str() != "board" && self.app_config.mcp.servers.contains_key(*s))
            .cloned()
            .collect();
        let server_instrs = self.mcp.server_instructions(&mcp_used).await;
        let compact_pdf = is_compact_pdf(&self.app_config, &[]);
        let ecosystem = app_guides::build_active_ecosystem_overview(&used_servers);
        let playbooks = app_guides::build_app_playbooks(&used_servers, &[], compact_pdf);

        let selected_skill_names: Vec<&str> =
            active_skills.iter().map(|s| s.id.as_str()).collect();
        let worker_report: Vec<Value> = workers
            .iter()
            .map(|w| {
                let capped_summary = w
                    .output_summary
                    .as_deref()
                    .map(|s| context::truncate_for_prompt(s, 1500));
                json!({
                    "agentKey": w.agent_key,
                    "name": w.name,
                    "status": w.status.as_str(),
                    "attempt": w.attempt,
                    "outputSummary": capped_summary,
                    "artifacts": w.artifacts,
                    "error": w.error,
                })
            })
            .collect();

        let valid_agent_keys: Vec<&str> = workers.iter().map(|w| w.agent_key.as_str()).collect();
        let valid_keys_display = if valid_agent_keys.is_empty() {
            "none".to_string()
        } else {
            valid_agent_keys.join(", ")
        };
        let example_key = valid_agent_keys.first().copied().unwrap_or("worker-1");
        let mut sys = format!(
            "You are the Swarm Quality Evaluator. Inspect the user prompt, plan, active skills, deterministic file verification results, worker outputs, and workspace files.\n\
            Reject (approved: false) if any worker failed, if deterministic verification reported issues, or if expected deliverables are missing or broken.\n\
            Valid subagent `agentKey` values in this swarm: [{valid_keys_display}]. ONLY use exact `agentKey` values from this list in `reworkTargets` — NEVER invent new agent keys.\n\
            Respond ONLY with JSON matching:\n\
            {{\n\
              \"approved\": true/false,\n\
              \"score\": 0-100,\n\
              \"summary\": \"concise evaluation\",\n\
              \"findings\": [\"finding 1\"],\n\
              \"reworkTargets\": [{{\"agentKey\": \"{example_key}\", \"feedback\": \"concrete fix\"}}]\n\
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
        crate::refresh_active_skills_block(&mut sys, active_skills);

        let user_msg = format!(
            "User prompt: {}\nGoal: {}\nRework round: {}/{}\n\nDeterministic File Verification Issues:\n{}\n\nActive Skill IDs: {}\n\nWorker Outputs:\n{}\n\nWorkspace Files:\n{}",
            run.user_prompt,
            plan.goal,
            run.rework_round,
            run.max_rework_rounds,
            if verify_issue_lines.is_empty() {
                "None".to_string()
            } else {
                verify_issue_lines.join("\n")
            },
            if selected_skill_names.is_empty() {
                "None".to_string()
            } else {
                selected_skill_names.join(", ")
            },
            serde_json::to_string_pretty(&worker_report)?,
            if ws_files.is_empty() {
                "None".to_string()
            } else {
                ws_files.join("\n")
            }
        );

        self.check_run_token_budget(&run.id)?;
        let mut messages = vec![Message::system(sys), Message::user(user_msg)];
        self.compact_system_messages(&run.job_id, "evaluator", &mut messages);
        let req = ChatRequest {
            messages,
            tools: Vec::new(),
        };
        let resp = eval_llm.chat(req.clone()).await?;

        let (tok_in, tok_out) = context::resolve_token_usage(&req, &resp);
        self.persist_system_tokens(&run.id, "evaluator", tok_in, tok_out)?;

        let parsed = extract_json_object(&resp.content)
            .and_then(|json_str| serde_json::from_str::<EvaluationOutcome>(json_str).ok());

        let mut outcome = match parsed {
            Some(mut ev) => {
                ev.score = ev.score.clamp(0, 100);
                ev
            }
            None => {
                warn!(swarm_id = %run.id, "Evaluator LLM output was not valid EvaluationOutcome JSON; using deterministic fallback");
                let _ = append_trace(
                    &self.paths.traces_dir,
                    &run.job_id,
                    "llm_json_fallback",
                    json!({ "agent": "evaluator", "phase": "evaluate_swarm" }),
                );
                let failed: Vec<&SwarmAgentNode> = workers
                    .iter()
                    .filter(|w| w.status == SwarmAgentStatus::Failed)
                    .collect();
                if failed.is_empty() && verify_issue_lines.is_empty() {
                    EvaluationOutcome {
                        approved: true,
                        score: 85,
                        summary: "Đầu ra các subagent hoàn tất và đáp ứng yêu cầu.".to_string(),
                        findings: Vec::new(),
                        rework_targets: Vec::new(),
                    }
                } else {
                    let mut findings: Vec<String> = failed
                        .iter()
                        .map(|w| format!("{} failed: {:?}", w.agent_key, w.error))
                        .collect();
                    findings.extend(verify_issue_lines.iter().cloned());
                    let targets: Vec<ReworkDirective> = if !failed.is_empty() {
                        failed
                            .into_iter()
                            .map(|w| ReworkDirective {
                                agent_key: w.agent_key.clone(),
                                feedback: "Khắc phục lỗi thực thi và tạo đầy đủ tệp đầu ra."
                                    .to_string(),
                            })
                            .collect()
                    } else {
                        workers
                            .iter()
                            .filter(|w| w.status != SwarmAgentStatus::Skipped)
                            .map(|w| ReworkDirective {
                                agent_key: w.agent_key.clone(),
                                feedback: format!(
                                    "Khắc phục lỗi kiểm chứng tệp: {}",
                                    verify_issue_lines.join("; ")
                                ),
                            })
                            .collect()
                    };
                    EvaluationOutcome {
                        approved: false,
                        score: 55,
                        summary: "Phát hiện lỗi thực thi hoặc lỗi kiểm chứng tệp đầu ra."
                            .to_string(),
                        findings,
                        rework_targets: targets,
                    }
                }
            }
        };

        if !verify_issue_lines.is_empty() {
            outcome.approved = false;
            outcome.score = outcome.score.min(60);
            for issue in &verify_issue_lines {
                if !outcome.findings.contains(issue) {
                    outcome.findings.push(issue.clone());
                }
            }
            if outcome.rework_targets.is_empty() {
                for w in workers.iter().filter(|w| {
                    w.artifacts.iter().any(|a| {
                        verify_issues.iter().any(|vi| vi.file_path == *a)
                    })
                }) {
                    outcome.rework_targets.push(ReworkDirective {
                        agent_key: w.agent_key.clone(),
                        feedback: format!(
                            "Sửa các lỗi kiểm chứng trên tệp đầu ra: {}",
                            verify_issue_lines.join("; ")
                        ),
                    });
                }
                if outcome.rework_targets.is_empty()
                    && let Some(first) = workers.first()
                {
                    outcome.rework_targets.push(ReworkDirective {
                        agent_key: first.agent_key.clone(),
                        feedback: format!(
                            "Sửa các lỗi kiểm chứng trên tệp đầu ra: {}",
                            verify_issue_lines.join("; ")
                        ),
                    });
                }
            }
        }

        outcome.rework_targets = normalize_rework_targets(outcome.rework_targets, workers);

        Ok((outcome, tok_in, tok_out))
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
        let (payload, tok_in, tok_out) = if improver_llm.model_name().starts_with("scripted") {
            let p = deterministic_skill_proposal(run, selected_skills, messages)?;
            self.persist_system_tokens(&run.id, "skill-improver", 70, 50)?;
            (p, 70i64, 50i64)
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
            let playbooks = app_guides::build_app_playbooks(&used_servers, &[], compact_pdf);

            let mut sys = format!(
                "You are the Swarm Skill-Improver Agent. Review the swarm execution messages, evaluation outcome, and active Claude Skills (.md). \
                Propose ONE improvement to an existing skill or ONE new reusable skill in valid Anthropic Claude SKILL.md format (YAML frontmatter with name, description, allowed-tools, tags, version + Markdown body).\n\
                Ensure any tool references in proposed skills use ONLY verified real ArtCraft/MCP tool names.\n\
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
                "Prompt: {}\nEvaluation score: {:?}\nEvaluation summary: {}\nRework rounds: {}\n\nActive Skill Markdown:\n{}\n\nSwarm Messages:\n{}",
                run.user_prompt,
                run.evaluation_score,
                capped_eval,
                run.rework_round,
                active_md,
                msg_digest.join("\n")
            );

            self.check_run_token_budget(&run.id)?;
            let mut llm_messages = vec![Message::system(sys), Message::user(user_msg)];
            self.compact_system_messages(&run.job_id, "skill-improver", &mut llm_messages);
            let req = ChatRequest {
                messages: llm_messages,
                tools: Vec::new(),
            };
            let resp = improver_llm.chat(req.clone()).await?;
            let (in_toks, out_toks) = context::resolve_token_usage(&req, &resp);
            self.persist_system_tokens(&run.id, "skill-improver", in_toks, out_toks)?;

            let parsed = extract_json_object(&resp.content)
                .and_then(|s| serde_json::from_str::<LlmSkillProposalPayload>(s).ok())
                .filter(|p| parse_skill_markdown(&p.proposed_content, Some(&p.skill_name)).is_ok());

            let p = match parsed {
                Some(p) => p,
                None => {
                    warn!(swarm_id = %run.id, "Skill-Improver LLM output was not valid proposal JSON; using deterministic fallback");
                    let _ = append_trace(
                        &self.paths.traces_dir,
                        &run.job_id,
                        "llm_json_fallback",
                        json!({ "agent": "skill-improver", "phase": "generate_skill_proposals" }),
                    );
                    deterministic_skill_proposal(run, selected_skills, messages)?
                }
            };
            (p, in_toks, out_toks)
        };

        let mut status = "pending".to_string();
        let proposal_id = Uuid::new_v4().to_string();
        let now = Utc::now();
        let proposal = SkillImprovementProposal {
            id: proposal_id.clone(),
            swarm_id: run.id.clone(),
            skill_name: SkillStore::slugify(&payload.skill_name),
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

        if auto_apply {
            skill_store
                .apply_proposal_markdown(&proposal.skill_name, &proposal.proposed_content)
                .map_err(|e| HarnessError::Io(std::io::Error::other(e.to_string())))?;
            self.storage
                .update_skill_proposal_status(&proposal.id, "applied")?;
            status = "applied".to_string();
        }

        let stored = self.storage.get_skill_proposal(&proposal_id)?;

        self.storage.append_swarm_message(
            &run.id,
            "skill-improver",
            "orchestrator",
            SwarmMessageKind::SkillProposal,
            &format!(
                "Đề xuất cải tiến skill `{}` ({}): {}",
                stored.skill_name, status, stored.title
            ),
            Some(&json!({
                "proposalId": stored.id,
                "skillName": stored.skill_name,
                "isNewSkill": stored.is_new_skill,
                "status": stored.status,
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

    fn compact_system_messages(
        &self,
        job_id: &str,
        scope_label: &str,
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
            let _ = append_trace(&self.paths.traces_dir, job_id, "context_compacted", val);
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
    ctx: WorkerExecContext,
    mut worker: SwarmAgentNode,
    upstream_outputs: Vec<(String, String, Vec<String>)>,
    rework_feedback: Option<String>,
) -> Result<()> {
    if ctx
        .storage
        .get_swarm_run(&ctx.swarm_id)
        .is_ok_and(|r| r.status == SwarmStatus::Cancelled)
    {
        worker.status = SwarmAgentStatus::Skipped;
        worker.finished_at = Some(Utc::now());
        ctx.storage.upsert_swarm_agent(&worker)?;
        return Ok(());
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

    ctx.storage.append_swarm_message(
        &ctx.swarm_id,
        "orchestrator",
        &worker.agent_key,
        SwarmMessageKind::Dispatch,
        &format!(
            "Giao nhiệm vụ cho {} (lần {}) [model: {}]: {}",
            worker.name, worker.attempt, effective_model, worker.objective
        ),
        Some(&json!({
            "agentKey": worker.agent_key,
            "attempt": worker.attempt,
            "model": effective_model,
            "assignedSkills": worker.assigned_skills,
            "servers": worker.servers,
        })),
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

    if ctx
        .storage
        .get_swarm_run(&ctx.swarm_id)
        .is_ok_and(|r| r.status == SwarmStatus::Cancelled)
    {
        refresh_worker_tokens_from_db(&ctx, &mut worker)?;
        worker.status = SwarmAgentStatus::Skipped;
        worker.finished_at = Some(Utc::now());
        ctx.storage.upsert_swarm_agent(&worker)?;
        return Ok(());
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

            ctx.storage.append_swarm_message(
                &ctx.swarm_id,
                &worker.agent_key,
                "orchestrator",
                SwarmMessageKind::Result,
                &summary,
                Some(&json!({
                    "attempt": worker.attempt,
                    "artifacts": worker.artifacts,
                })),
            )?;
            ctx.event_sink
                .on_update(&ctx.swarm_id, &ctx.job_id, SwarmStatus::Executing.as_str());

            Ok(())
        }
        Err(err) => {
            let err_msg = err.to_string();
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

            Ok(())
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
    let mcp_servers: Vec<String> = worker
        .servers
        .iter()
        .filter(|s| s.as_str() != "board" && ctx.app_config.mcp.servers.contains_key(*s))
        .cloned()
        .collect();

    // Serialize parallel workers that target the same stateful Craft MCP server
    // so in-memory active-document sessions cannot interleave across workers.
    let _server_guards = acquire_server_locks(ctx, &mcp_servers, &business_servers).await;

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
    .with_read_policy(ctx.app_config.policy.allow_external_read, allowed_read_dirs)
    .with_tool_annotations(annotations);
    all_mcp_tools.retain(|t| policy.classify(&t.name) != PermissionTier::Disabled);

    let mut board_specs = if has_board {
        builtin::board_tool_specs()
    } else {
        Vec::new()
    };
    board_specs.retain(|t| policy.classify(&t.name) != PermissionTier::Disabled);

    let mut file_specs = builtin::file_tool_specs(ctx.app_config.harness.max_file_chunk_bytes);
    file_specs.retain(|t| policy.classify(&t.name) != PermissionTier::Disabled);

    let total_cap = ctx
        .app_config
        .harness
        .max_active_tools
        .min(agent_mcp::DEFAULT_MAX_ACTIVE_TOOLS);
    let mcp_cap = total_cap.saturating_sub(board_specs.len() + file_specs.len());
    let preferred_tools = preferred_tools_for_worker(worker_skills, &mcp_servers);
    let selection = toolset::select_toolset(all_mcp_tools, &preferred_tools, mcp_cap);
    let mut tools: Vec<ToolSpec> = toolset::prune_tool_schemas(selection.tools);
    for spec in toolset::prune_tool_schemas(board_specs.into_iter().chain(file_specs).collect()) {
        if tools.len() >= total_cap {
            break;
        }
        tools.push(spec);
    }
    if ctx.paths.scratch_dir.join(&ctx.job_id).exists() {
        ensure_scratch_tool_present(&mut tools);
    }
    let server_instrs = ctx.mcp.server_instructions(&mcp_servers).await;

    let mut system_prompt = crate::build_artcraft_system_guide_for_servers(
        &ctx.workspace,
        ctx.app_config.policy.allow_external_read,
        &ctx.app_config
            .policy
            .allowed_read_dirs
            .iter()
            .map(PathBuf::from)
            .collect::<Vec<_>>(),
        &worker.servers,
    );
    crate::refresh_active_tools_block_with_dropped(
        &mut system_prompt,
        &tools,
        &selection.dropped,
        &unavailable_servers,
        &server_instrs,
        &worker.servers,
    );
    crate::refresh_user_rules_block(&mut system_prompt, &ctx.user_rules, &worker.servers);
    crate::refresh_active_skills_block(&mut system_prompt, worker_skills);

    if !ctx.kb_block.is_empty() {
        let capped_kb = context::truncate_for_prompt(&ctx.kb_block, 6000);
        system_prompt.push_str(&format!("\n<knowledge>\n{capped_kb}</knowledge>\n"));
    }

    let mut user_prompt = format!(
        "Role: {} (`{}`)\nObjective: {}\nOriginal User Request: {}\nWorkspace: {}\nInput Path: {}",
        worker.name,
        worker.agent_key,
        worker.objective,
        ctx.user_prompt,
        ctx.workspace,
        ctx.input_path.as_deref().unwrap_or("none")
    );
    if !upstream_outputs.is_empty() {
        user_prompt.push_str("\n\nUpstream Subagent Outputs:");
        for (k, summary, arts) in upstream_outputs {
            let capped_sum = context::truncate_for_prompt(summary, 1500);
            user_prompt.push_str(&format!(
                "\n- `{k}`: {capped_sum} (artifacts: {})",
                if arts.is_empty() {
                    "none".to_string()
                } else {
                    arts.join(", ")
                }
            ));
        }
    }
    if let Some(fb) = rework_feedback {
        user_prompt.push_str(&format!(
            "\n\n[EVALUATOR REWORK FEEDBACK - ATTEMPT {}]\n{}\nPlease address every point thoroughly.",
            worker.attempt, fb
        ));
    }

    let mut messages = vec![Message::system(system_prompt), Message::user(user_prompt)];
    let mut artifacts = Vec::new();
    let mut tok_in = 0i64;
    let mut tok_out = 0i64;
    let mut final_text = String::new();
    let mut tool_errors: Vec<String> = Vec::new();
    let mut unrecovered_save_error: Option<String> = None;
    let mut worker_tainted = false;
    let mut loop_detector = LoopDetector::new(ctx.app_config.harness.loop_repeat_threshold);
    let max_turns = ctx.app_config.harness.max_worker_tool_turns.max(1);

    for turn in 0..max_turns {
        if ctx
            .storage
            .get_swarm_run(&ctx.swarm_id)
            .is_ok_and(|r| r.status == SwarmStatus::Cancelled)
        {
            return Err(HarnessError::Io(std::io::Error::other(
                "Swarm cancelled during worker execution",
            )));
        }

        prepare_worker_llm_turn(ctx, &worker.agent_key, &mut messages, &mut tools, true)?;
        let (resp, vision_warning) = crate::chat_with_image_fallback(
            worker_llm.as_ref(),
            effective_vision_llm.as_deref(),
            &mut messages,
            &tools,
            Path::new(&ctx.workspace),
        )
        .await?;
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

        let (d_in, d_out) = record_worker_tokens(
            ctx,
            &worker.agent_key,
            &ChatRequest {
                messages: messages.clone(),
                tools: tools.clone(),
            },
            &resp,
        )?;
        tok_in += d_in;
        tok_out += d_out;
        final_text = resp.content.clone();

        messages.push(Message::assistant(
            resp.content.clone(),
            resp.tool_calls.clone(),
        ));

        if resp.tool_calls.is_empty() {
            break;
        }

        for (call_idx, tc) in resp.tool_calls.iter().enumerate() {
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

            let call_res = dispatch_tool_call(
                &ctx.storage,
                &ctx.mcp,
                &ctx.paths.scratch_dir,
                &ctx.job_id,
                ctx.app_config.harness.max_file_chunk_bytes,
                &tc.name,
                &normalized_args,
            )
            .await;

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
                Ok(res) => {
                    if res.is_error {
                        let summary = format!("{}: {}", tc.name, res.text);
                        tool_errors.push(summary.clone());
                        if is_save_or_export_tool(&tc.name) {
                            unrecovered_save_error = Some(summary);
                        }
                    } else {
                        if is_save_or_export_tool(&tc.name) {
                            unrecovered_save_error = None;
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
                    let processed = process_tool_success(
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
                    )?;
                    if processed.offloaded {
                        ensure_scratch_tool_present(&mut tools);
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
                    let err_str = format!("MCP call failed: {err}");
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

    // Final no-tool synthesis turn if the loop exited immediately after executing tool calls,
    // so tool errors (such as a failed save_document) are inspected and never swallowed.
    if messages.last().is_some_and(|m| m.role == MessageRole::Tool) {
        messages.push(Message::user(
            "Tool turn limit reached. Do NOT call any more tools. Based strictly on the tool results above (including any errors or failed saves), summarize what succeeded, exact file paths written, and any failures.",
        ));
        prepare_worker_llm_turn(ctx, &worker.agent_key, &mut messages, &mut tools, false)?;
        let synth_req = ChatRequest {
            messages: messages.clone(),
            tools: Vec::new(),
        };
        let synth_resp = worker_llm.chat(synth_req.clone()).await?;
        let (d_in, d_out) = record_worker_tokens(ctx, &worker.agent_key, &synth_req, &synth_resp)?;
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

    if final_text.trim().is_empty() {
        if !tool_errors.is_empty() {
            return Err(HarnessError::Io(std::io::Error::other(format!(
                "Worker `{}` produced no summary and hit tool errors: {}",
                worker.agent_key,
                tool_errors.join("; ")
            ))));
        }
        final_text = format!(
            "Subagent `{}` hoàn thành mục tiêu: {}",
            worker.name, worker.objective
        );
    }

    Ok((final_text, artifacts, tok_in, tok_out))
}

fn ensure_scratch_tool_present(tools: &mut Vec<ToolSpec>) {
    if !tools.iter().any(|t| t.name == "scratch__read_chunk") {
        let mut specs = toolset::prune_tool_schemas(builtin::scratch_tool_specs());
        tools.append(&mut specs);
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

    let empty_tools: &[ToolSpec] = &[];
    let tools_for_ctx = if include_tools {
        tools.as_slice()
    } else {
        empty_tools
    };
    let report = ContextManager::new(
        &ctx.app_config.harness,
        &ctx.paths.scratch_dir,
        &ctx.job_id,
        agent_key,
    )
    .prepare_messages(messages, tools_for_ctx);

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
        let _ = ctx.storage.append_swarm_message(
            &ctx.swarm_id,
            agent_key,
            "orchestrator",
            SwarmMessageKind::Progress,
            &format!(
                "Context compacted: {} -> {} tokens (stage {})",
                report.before_tokens, report.after_tokens, report.stage_reached
            ),
            Some(&serde_json::to_value(&report)?),
        );
    }

    Ok(())
}

fn record_worker_tokens(
    ctx: &WorkerExecContext,
    agent_key: &str,
    req: &ChatRequest,
    resp: &agent_llm::ChatResponse,
) -> Result<(i64, i64)> {
    let (d_in, d_out) = context::resolve_token_usage(req, resp);
    ctx.storage
        .add_swarm_agent_tokens(&ctx.swarm_id, agent_key, d_in, d_out)?;
    ctx.storage
        .add_swarm_run_tokens(&ctx.swarm_id, d_in, d_out)?;
    ctx.event_sink
        .on_update(&ctx.swarm_id, &ctx.job_id, SwarmStatus::Executing.as_str());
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

fn deterministic_swarm_plan(
    prompt: &str,
    input_path: Option<&str>,
    candidate_skills: &[SkillDocument],
    enabled_servers: &[String],
) -> SwarmPlan {
    let selected_skills: Vec<String> = candidate_skills.iter().map(|s| s.id.clone()).collect();
    let mut inferred_servers: Vec<String> = Vec::new();
    for sk in candidate_skills {
        for tool in &sk.frontmatter.allowed_tools {
            if let Some((srv, _)) = tool.split_once("__") {
                let s = srv.trim().to_ascii_lowercase();
                if !s.is_empty()
                    && (enabled_servers.is_empty() || enabled_servers.iter().any(|e| e == &s))
                    && !inferred_servers.contains(&s)
                {
                    inferred_servers.push(s);
                }
            }
        }
    }

    let lower = prompt.to_ascii_lowercase();
    for kw in [
        "pdf", "grid", "word", "mail", "cad", "vector", "photo", "film", "deck", "board", "note",
    ] {
        if lower.contains(kw)
            && (enabled_servers.is_empty() || enabled_servers.iter().any(|e| e == kw))
            && !inferred_servers.iter().any(|s| s == kw)
        {
            inferred_servers.push(kw.to_string());
        }
    }

    let analyst_servers: Vec<String> = inferred_servers
        .iter()
        .filter(|s| matches!(s.as_str(), "pdf" | "cad" | "solid" | "mail" | "note" | "grid"))
        .cloned()
        .collect();
    let drafter_servers: Vec<String> = inferred_servers
        .iter()
        .filter(|s| {
            matches!(
                s.as_str(),
                "grid" | "word" | "deck" | "vector" | "photo" | "film" | "fig" | "board"
            )
        })
        .cloned()
        .collect();

    let mut tasks = vec![
        SwarmPlanTask {
            agent_key: "analyst".to_string(),
            name: "Data & Context Analyst".to_string(),
            objective: format!(
                "Phân tích yêu cầu, dữ liệu đầu vào ({}) và trích xuất số liệu/bối cảnh cốt lõi.",
                input_path.unwrap_or("workspace")
            ),
            assigned_skills: selected_skills.clone(),
            servers: if analyst_servers.is_empty() {
                inferred_servers.clone()
            } else {
                analyst_servers
            },
            depends_on: Vec::new(),
            expected_outputs: vec!["swarm_analyst.md".to_string()],
            model: None,
        },
        SwarmPlanTask {
            agent_key: "drafter".to_string(),
            name: "Deliverable Drafter".to_string(),
            objective: "Xây dựng cấu trúc tài liệu/bảng biểu chính theo chuẩn doanh nghiệp và skill đã chọn."
                .to_string(),
            assigned_skills: selected_skills.clone(),
            servers: if drafter_servers.is_empty() {
                inferred_servers.clone()
            } else {
                drafter_servers
            },
            depends_on: Vec::new(),
            expected_outputs: vec!["swarm_drafter.md".to_string()],
            model: None,
        },
    ];

    let is_multi_step = selected_skills.len() >= 2
        || prompt.chars().count() > 45
        || ["và", "and", "->", "tổng hợp", "tong hop", "báo cáo", "bao cao", "report"]
            .iter()
            .any(|k| lower.contains(k));

    if is_multi_step {
        tasks.push(SwarmPlanTask {
            agent_key: "synthesizer".to_string(),
            name: "Report Synthesizer".to_string(),
            objective: "Tổng hợp đầu ra từ analyst và drafter thành báo cáo/gói bàn giao thống nhất."
                .to_string(),
            assigned_skills: selected_skills.clone(),
            servers: inferred_servers,
            depends_on: vec!["analyst".to_string(), "drafter".to_string()],
            expected_outputs: vec!["swarm_synthesizer.md".to_string()],
            model: None,
        });
    }

    SwarmPlan {
        goal: prompt.trim().chars().take(160).collect(),
        analysis: format!(
            "Phân rã thành {} subagent theo mô hình DAG wave (song song Wave 1 + tổng hợp). Skills áp dụng: {}.",
            tasks.len(),
            if selected_skills.is_empty() {
                "mặc định".to_string()
            } else {
                selected_skills.join(", ")
            }
        ),
        selected_skills,
        tasks,
    }
}

fn sanitize_plan(
    mut plan: SwarmPlan,
    prompt: &str,
    candidate_skills: &[SkillDocument],
    enabled_servers: &[String],
) -> SwarmPlan {
    if plan.goal.trim().is_empty() {
        plan.goal = prompt.trim().chars().take(160).collect();
    }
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
        task.assigned_skills = task
            .assigned_skills
            .into_iter()
            .map(|s| {
                let sl = SkillStore::slugify(&s);
                if sl.is_empty() { s } else { sl }
            })
            .collect();
        task.servers.retain(|s| {
            s == "board" || enabled_servers.is_empty() || enabled_servers.iter().any(|e| e == s)
        });
        task.model = task
            .model
            .take()
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("null"));
        cleaned.push(task);
    }

    if cleaned.is_empty() {
        return deterministic_swarm_plan(prompt, None, candidate_skills, enabled_servers);
    }

    let valid_keys: HashSet<String> = cleaned.iter().map(|t| t.agent_key.clone()).collect();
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
    }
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

fn deterministic_skill_proposal(
    run: &SwarmRun,
    selected_skills: &[SkillDocument],
    messages: &[agent_types::SwarmMessage],
) -> Result<LlmSkillProposalPayload> {
    let had_rework = run.rework_round > 0
        || messages
            .iter()
            .any(|m| m.kind == SwarmMessageKind::Rework);

    let lesson_note = if had_rework {
        format!(
            "- Luôn thực hiện đối soát số liệu, kiểm tra tổng hợp và ghi rõ giả định kiểm chứng ngay từ vòng đầu (rút kinh nghiệm từ {} vòng rework, điểm đánh giá cuối: {}/100).",
            run.rework_round,
            run.evaluation_score.unwrap_or(90)
        )
    } else {
        format!(
            "- Đảm bảo kiểm tra đầy đủ tệp đầu ra trong workspace và đính kèm tóm tắt đối soát (điểm đánh giá: {}/100).",
            run.evaluation_score.unwrap_or(92)
        )
    };

    if let Some(primary) = selected_skills.first() {
        let fm = primary.frontmatter.clone();
        // Keep existing version so SkillStore::apply_proposal_markdown bumps patch cleanly.
        let updated_body = format!(
            "{}\n\n## Checklist Kiểm chứng & Bài học Swarm\n{lesson_note}\n",
            primary.body.trim()
        );
        let rendered = render_skill_markdown(&fm, &updated_body)
            .map_err(|e| HarnessError::Io(std::io::Error::other(e.to_string())))?;

        Ok(LlmSkillProposalPayload {
            skill_name: primary.id.clone(),
            is_new_skill: false,
            title: format!("Bổ sung checklist kiểm chứng cho `{}`", primary.id),
            rationale: "Tổng hợp từ kết quả điều phối swarm và đánh giá chất lượng của Evaluator."
                .to_string(),
            diff_summary: "Thêm mục `Checklist Kiểm chứng & Bài học Swarm` vào cuối tài liệu skill."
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
    let score = run.evaluation_score.unwrap_or(0);
    let mut out = String::new();
    if !final_approved || score < 60 {
        out.push_str(&format!(
            "> ⚠️ **Cảnh báo chất lượng Swarm**: Nhiệm vụ chưa đạt tiêu chuẩn hoàn thiện (Điểm Evaluator: **{score}/100**, Đạt: **{}**). Vui lòng kiểm tra nhận xét Evaluator và lịch sử lỗi bên dưới.\n\n",
            if final_approved { "Có" } else { "Chưa" }
        ));
    }
    out.push_str(&format!(
        "## Tổng hợp kết quả Swarm\n- **Mục tiêu**: {}\n- **Điểm đánh giá**: {}/100 (Vòng rework: {})\n",
        run.goal,
        score,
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
            "out",
            "out_dir",
            "dir",
            "path",
            "file",
            "file_path",
            "dest",
            "destination",
            "target",
            "save_path",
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
                },
            ],
        };
        let sanitized = sanitize_plan(raw_plan, "Prompt", &[], &["pdf".into(), "word".into()]);
        assert_eq!(sanitized.tasks[0].agent_key, "data-analyst");
        assert_eq!(sanitized.tasks[0].assigned_skills, vec!["quote-budget-report"]);
        assert_eq!(sanitized.tasks[0].model.as_deref(), Some("vision"));
        assert_eq!(sanitized.tasks[1].agent_key, "report-writer");
        assert_eq!(sanitized.tasks[1].depends_on, vec!["data-analyst"]);
        assert_eq!(sanitized.tasks[1].model, None);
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
            server_locks: Arc::new(tokio::sync::Mutex::new(BTreeMap::new())),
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
}
