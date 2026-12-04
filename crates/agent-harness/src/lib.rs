pub mod builtin;
pub mod domain_verifier;
pub mod guard;
pub mod loop_detector;
pub mod policy;
pub mod toolset;
pub mod trace;
pub mod verifier;
pub mod visual_verifier;

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_knowledge::KnowledgeStore;
use agent_llm::{ChatRequest, LlmError, LlmProvider};
use agent_mcp::{McpCallResult, McpError, McpSupervisor};
use agent_storage::{Storage, StorageError, normalize_absolute_path};
use agent_types::{
    AppConfig, Approval, ApprovalDecision, DataPaths, FlowDefinition, HarnessConfig, Job,
    JobStatus, Message, MessageRole, PermissionTier, Step,
};
use chrono::Utc;
use serde_json::{Value, json};
use thiserror::Error;
use uuid::Uuid;

use crate::loop_detector::LoopDetector;
use crate::policy::{PolicyDecision, PolicyEngine, extract_and_validate_paths};
use crate::trace::append_trace;
use crate::verifier::verify_files;
use crate::visual_verifier::verify_visual;

const PAYLOAD_OFFLOAD_BYTES: usize = 8192;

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
    paths: DataPaths,
    config: HarnessConfig,
    global_tool_tiers: std::collections::BTreeMap<String, PermissionTier>,
    business_servers: BTreeSet<String>,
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
        Self {
            storage,
            knowledge,
            mcp,
            llm,
            paths,
            config: app_config.harness.clone(),
            global_tool_tiers: app_config.policy.tool_tiers.clone(),
            business_servers,
        }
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
            "{} {}",
            req.title,
            req.flow
                .as_ref()
                .map(|f| f.description.as_str())
                .unwrap_or("")
        );
        let hits = self.knowledge.search(&search_query, 3)?;

        let mut citations = Vec::new();
        let mut kb_block = String::new();
        for h in &hits {
            let cit = h.citation();
            citations.push(cit.clone());
            kb_block.push_str(&format!("[Citation: {cit}]\n{}\n\n", h.content));
        }

        let mut system_prompt = format!(
            "You are Enterprise AI Agent running inside a sandboxed workspace at `{ws_str}`.\n\
            Follow instructions carefully and only write files inside the workspace.\n\
            Always use the exact output file names listed above; relative paths are resolved inside the workspace.\n"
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
            system_prompt.push_str("\n<knowledge>\n");
            system_prompt.push_str(&kb_block);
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
            job.status = JobStatus::Planning;
            self.storage.update_job(&job)?;
            job.status = JobStatus::Executing;
            self.storage.update_job(&job)?;
        }

        let flow_tiers = flow.map(|f| f.tool_tiers.clone()).unwrap_or_default();
        let policy = PolicyEngine::with_business_servers(
            self.global_tool_tiers.clone(),
            flow_tiers,
            self.business_servers.clone(),
        );

        let servers: Vec<String> = serde_json::from_str(&job.active_servers_json)?;
        let has_board = servers.iter().any(|s| s == "board");
        let mcp_servers: Vec<String> = servers
            .iter()
            .filter(|s| s.as_str() != "board")
            .cloned()
            .collect();
        let mut all_mcp_tools = if mcp_servers.is_empty() {
            Vec::new()
        } else {
            self.mcp.list_all_tools(&mcp_servers).await?
        };
        all_mcp_tools.retain(|t| policy.classify(&t.name) != PermissionTier::Disabled);

        let mut board_specs = if has_board {
            builtin::board_tool_specs()
        } else {
            Vec::new()
        };
        board_specs.retain(|t| policy.classify(&t.name) != PermissionTier::Disabled);

        let total_cap = self
            .config
            .max_active_tools
            .min(agent_mcp::DEFAULT_MAX_ACTIVE_TOOLS);
        let mcp_cap = total_cap.saturating_sub(board_specs.len());
        let preferred: Vec<String> = flow
            .map(|f| f.tool_tiers.keys().cloned().collect())
            .unwrap_or_default();
        let selection = toolset::select_toolset(all_mcp_tools, &preferred, mcp_cap);

        let mut tools = selection.tools;
        for spec in board_specs.iter().cloned() {
            if tools.len() >= total_cap {
                break;
            }
            tools.push(spec);
        }

        append_trace(
            &self.paths.traces_dir,
            &job.id,
            "toolset_loaded",
            json!({
                "servers": servers,
                "active": tools.len(),
                "available": selection.available + board_specs.len(),
                "dropped": selection.dropped,
                "cap": total_cap,
            }),
        )?;

        let mut messages: Vec<Message> = serde_json::from_str(&job.messages_json)?;
        let mut loop_detector = LoopDetector::new(self.config.loop_repeat_threshold);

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

            if job.step_count as usize >= self.config.max_steps {
                job.status = JobStatus::Failed;
                job.last_error = Some(format!("Exceeded max_steps ({})", self.config.max_steps));
                job.messages_json = serde_json::to_string(&messages)?;
                self.storage.update_job(&job)?;
                append_trace(
                    &self.paths.traces_dir,
                    &job.id,
                    "job_failed",
                    json!({ "reason": job.last_error }),
                )?;
                return Ok(job);
            }

            let resp = self
                .llm
                .chat(ChatRequest {
                    messages: messages.clone(),
                    tools: tools.clone(),
                })
                .await?;

            job.token_in += resp.usage.prompt_tokens as i64;
            job.token_out += resp.usage.completion_tokens as i64;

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

                if self.config.enable_visual_verifier && !touched_files.is_empty() {
                    let vision_opt = if self.config.vision_model.is_some()
                        && !self.llm.model_name().starts_with("scripted")
                    {
                        Some(self.llm.as_ref())
                    } else {
                        None
                    };
                    let vis = verify_visual(
                        Path::new(&job.workspace),
                        &touched_files,
                        vision_opt,
                        self.config.vision_model.is_some(),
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

            for tc in &resp.tool_calls {
                let live = self.storage.get_job(&job.id)?;
                if matches!(live.status, JobStatus::Paused | JobStatus::Cancelled) {
                    job.status = live.status;
                    job.messages_json = serde_json::to_string(&messages)?;
                    self.storage.update_job(&job)?;
                    return Ok(job);
                }

                job.step_count += 1;
                let step_no = job.step_count;
                let step_id = Uuid::new_v4().to_string();
                let started = Instant::now();

                let eval = policy.evaluate(
                    &tc.name,
                    &tc.arguments,
                    Path::new(&job.workspace),
                    job.input_path.as_deref().map(Path::new),
                    job.tainted,
                );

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
                        if let Some(reason) = loop_detector.record(&tc.name, &tc.arguments, true) {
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
                        if let Some(loop_reason) =
                            loop_detector.record(&tc.name, &tc.arguments, true)
                        {
                            return self.fail_job(job, messages, loop_reason);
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
                            self.storage.snapshot_file(&job.id, &p)?;
                        }
                        norm_args
                    }
                    Ok((PolicyDecision::Allow, norm_args)) => norm_args,
                };

                let call_res = if tc.name.starts_with("board__") {
                    match builtin::execute_board_tool(
                        &self.storage,
                        &job.id,
                        &tc.name,
                        &normalized_args,
                    ) {
                        Ok(text) => Ok(McpCallResult {
                            text,
                            structured: None,
                            is_error: false,
                        }),
                        Err(msg) => Ok(McpCallResult {
                            text: msg,
                            structured: None,
                            is_error: true,
                        }),
                    }
                } else {
                    self.mcp.call_tool(&tc.name, normalized_args.clone()).await
                };
                let latency = started.elapsed().as_millis() as i64;

                match call_res {
                    Ok(res) => {
                        let mut result_for_llm =
                            self.maybe_offload_payload(&job.id, step_no, &res.text)?;
                        if !res.is_error && guard::is_taint_source(&tc.name) {
                            job.tainted = true;
                            result_for_llm = guard::wrap_untrusted(&result_for_llm);
                            append_trace(
                                &self.paths.traces_dir,
                                &job.id,
                                "taint_marked",
                                json!({ "step_no": step_no, "tool": tc.name }),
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
                                "latency_ms": latency,
                            }),
                        )?;

                        messages.push(Message::tool_result(
                            &tc.name,
                            tc.id.clone(),
                            result_for_llm,
                        ));

                        if let Some(reason) =
                            loop_detector.record(&tc.name, &normalized_args, res.is_error)
                        {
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

                        if let Some(reason) = loop_detector.record(&tc.name, &normalized_args, true)
                        {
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

        let args: Value = serde_json::from_str(&pending.args_json)?;
        let exec_args = match extract_and_validate_paths(
            &args,
            Path::new(&job.workspace),
            job.input_path.as_deref().map(Path::new),
            agent_types::PermissionTier::ExternalSideEffect,
        ) {
            Ok((paths, norm)) => {
                for p in paths {
                    self.storage.snapshot_file(&job.id, &p)?;
                }
                norm
            }
            Err(_) => args,
        };

        let res = if pending.tool_name.starts_with("board__") {
            match builtin::execute_board_tool(
                &self.storage,
                &job.id,
                &pending.tool_name,
                &exec_args,
            ) {
                Ok(text) => McpCallResult {
                    text,
                    structured: None,
                    is_error: false,
                },
                Err(msg) => McpCallResult {
                    text: msg,
                    structured: None,
                    is_error: true,
                },
            }
        } else {
            self.mcp.call_tool(&pending.tool_name, exec_args).await?
        };
        let _ = self
            .storage
            .set_task_status_for_job(&job.id, "proposed", "assigned")?;

        let mut messages: Vec<Message> = serde_json::from_str(&job.messages_json)?;
        messages.push(Message::tool_result(&pending.tool_name, None, res.text));

        job.status = JobStatus::Executing;
        job.messages_json = serde_json::to_string(&messages)?;
        self.storage.update_job(&job)?;
        append_trace(
            &self.paths.traces_dir,
            &job.id,
            "approval_executed",
            json!({ "approval_id": pending.id, "tool": pending.tool_name }),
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

    fn maybe_offload_payload(&self, job_id: &str, step_no: i64, text: &str) -> Result<String> {
        if text.len() <= PAYLOAD_OFFLOAD_BYTES {
            return Ok(text.to_string());
        }
        let dir = self.paths.scratch_dir.join(job_id);
        fs::create_dir_all(&dir)?;
        let out_path = dir.join(format!("step_{step_no}.json"));
        fs::write(&out_path, text)?;
        let preview: String = text.chars().take(500).collect();
        Ok(format!(
            "[Payload offloaded ({} bytes) to `{}`]\nPreview:\n{}",
            text.len(),
            out_path.display(),
            preview
        ))
    }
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
