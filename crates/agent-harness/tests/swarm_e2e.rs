use std::fs;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_harness::skills::{SkillStore, parse_skill_markdown};
use agent_harness::swarm::{CreateSwarmRequest, SwarmEventSink, SwarmOrchestrator};
use agent_knowledge::KnowledgeStore;
use agent_llm::ScriptedProvider;
use agent_mcp::McpSupervisor;
use agent_storage::Storage;
use agent_types::{
    AppConfig, DataPaths, JobStatus, SwarmAgentRole, SwarmAgentStatus, SwarmMessageKind,
    SwarmStatus,
};
use tempfile::TempDir;

struct RecordingSink {
    events: Mutex<Vec<(String, String, String)>>,
}

impl RecordingSink {
    fn new() -> Self {
        Self {
            events: Mutex::new(Vec::new()),
        }
    }

    fn events(&self) -> Vec<(String, String, String)> {
        self.events.lock().unwrap().clone()
    }
}

impl SwarmEventSink for RecordingSink {
    fn on_update(&self, swarm_id: &str, job_id: &str, status: &str) {
        self.events.lock().unwrap().push((
            swarm_id.to_string(),
            job_id.to_string(),
            status.to_string(),
        ));
    }
}

fn setup_swarm(
    tmp: &TempDir,
) -> (
    SwarmOrchestrator,
    Storage,
    DataPaths,
    Arc<RecordingSink>,
) {
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
    let cfg = AppConfig::default();
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(10),
        40,
    ));
    let llm = Arc::new(ScriptedProvider::new(Vec::new()));
    let sink = Arc::new(RecordingSink::new());

    let orch = SwarmOrchestrator::new(
        storage.clone(),
        knowledge,
        mcp,
        llm,
        paths.clone(),
        &cfg,
    )
    .with_event_sink(sink.clone());

    (orch, storage, paths, sink)
}

#[tokio::test]
async fn swarm_e2e_parallel_subagents_and_claude_skill_selection() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws_parallel");
    fs::create_dir_all(&ws).unwrap();

    let input_file = tmp.path().join("boq.csv");
    fs::write(&input_file, "item,qty,price\nServer,2,1500\nSwitch,4,400\n").unwrap();

    let (orch, storage, _paths, sink) = setup_swarm(&tmp);

    let req = CreateSwarmRequest {
        prompt: "Hãy phân tích bảng BOQ và lập báo giá dự toán ngân sách Excel cùng báo cáo Word"
            .to_string(),
        input_path: Some(input_file.to_string_lossy().to_string()),
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 2,
        skill_hints: vec!["quote-budget-report".to_string()],
        auto_apply_skill_improvements: false,
    };

    let run = orch.create_run(req.clone()).unwrap();
    assert_eq!(run.status, SwarmStatus::Analyzing);
    let initial_agents = storage.list_swarm_agents(&run.id).unwrap();
    assert_eq!(initial_agents.len(), 3);
    assert!(initial_agents.iter().all(|a| a.status == SwarmAgentStatus::Queued));

    let detail = orch
        .execute_run(&run.id, &req.skill_hints, req.auto_apply_skill_improvements)
        .await
        .unwrap();

    assert_eq!(detail.run.status, SwarmStatus::Completed);
    assert_eq!(detail.run.rework_round, 0);
    assert!(detail.run.evaluation_score.unwrap_or(0) >= 90);
    assert!(detail.run.final_output.as_deref().is_some_and(|s| !s.is_empty()));
    assert!(
        detail
            .run
            .selected_skills
            .iter()
            .any(|s| s == "quote-budget-report")
    );

    // 3 system agents + at least 2 (here 3: analyst, drafter, synthesizer) subagents
    let workers: Vec<_> = detail
        .agents
        .iter()
        .filter(|a| a.role == SwarmAgentRole::Subagent)
        .collect();
    assert!(workers.len() >= 2, "expected multiple parallel subagents");
    assert!(workers.iter().all(|w| w.status == SwarmAgentStatus::Completed));
    assert!(workers.iter().all(|w| !w.artifacts.is_empty()));

    // Verify workspace files exist on disk and were snapshotted
    for w in &workers {
        for art in &w.artifacts {
            assert!(
                fs::metadata(art).is_ok(),
                "expected worker artifact on disk: {art}"
            );
        }
    }
    let snapshots = storage.list_snapshots(&detail.run.job_id).unwrap();
    assert!(!snapshots.is_empty());

    // Parent Job is marked Completed with aggregated token counters
    let job = storage.get_job(&detail.run.job_id).unwrap();
    assert_eq!(job.status, JobStatus::Completed);
    assert!(job.token_in > 0);
    assert!(job.token_out > 0);

    // Expected SwarmMessage kinds are emitted
    let kinds: Vec<SwarmMessageKind> = detail.messages.iter().map(|m| m.kind).collect();
    assert!(kinds.contains(&SwarmMessageKind::Plan));
    assert!(kinds.contains(&SwarmMessageKind::SkillSelected));
    assert!(kinds.contains(&SwarmMessageKind::Dispatch));
    assert!(kinds.contains(&SwarmMessageKind::Result));
    assert!(kinds.contains(&SwarmMessageKind::Review));
    assert!(kinds.contains(&SwarmMessageKind::Evaluation));
    assert!(kinds.contains(&SwarmMessageKind::SkillProposal));
    assert!(kinds.contains(&SwarmMessageKind::Done));

    // EventSink received status transitions including completed
    let events = sink.events();
    assert!(events.iter().any(|(_, _, st)| st == "analyzing"));
    assert!(events.iter().any(|(_, _, st)| st == "executing"));
    assert!(events.iter().any(|(_, _, st)| st == "evaluating"));
    assert!(events.iter().any(|(_, _, st)| st == "completed"));
}

#[tokio::test]
async fn swarm_e2e_demo_rework_loop_rejects_then_approves() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws_rework");
    fs::create_dir_all(&ws).unwrap();

    let (orch, _storage, _paths, sink) = setup_swarm(&tmp);

    let req = CreateSwarmRequest {
        prompt: "Lập báo cáo tổng hợp chi phí dự án Q4 và kiểm tra đối soát [demo-rework]"
            .to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 2,
        skill_hints: vec!["executive-word-report".to_string()],
        auto_apply_skill_improvements: false,
    };

    let run = orch.create_run(req.clone()).unwrap();
    let detail = orch
        .execute_run(&run.id, &req.skill_hints, req.auto_apply_skill_improvements)
        .await
        .unwrap();

    assert_eq!(detail.run.status, SwarmStatus::Completed);
    assert_eq!(detail.run.rework_round, 1);
    assert_eq!(detail.run.evaluation_score, Some(96));

    // First subagent must have been reworked once (attempt == 2)
    let workers: Vec<_> = detail
        .agents
        .iter()
        .filter(|a| a.role == SwarmAgentRole::Subagent)
        .collect();
    assert!(!workers.is_empty());
    assert_eq!(workers[0].attempt, 2);
    assert_eq!(workers[0].status, SwarmAgentStatus::Completed);

    // Check Evaluator messages show score 62 followed by score 94, and a Rework message exists
    let eval_msgs: Vec<_> = detail
        .messages
        .iter()
        .filter(|m| m.kind == SwarmMessageKind::Evaluation)
        .collect();
    assert_eq!(eval_msgs.len(), 2);
    assert!(eval_msgs[0].content.contains("62/100"));
    assert!(eval_msgs[1].content.contains("96/100"));
    assert!(
        detail
            .messages
            .iter()
            .any(|m| m.kind == SwarmMessageKind::Rework)
    );

    // Reworked artifact file contains the rework revision section
    let first_art = &workers[0].artifacts[0];
    let body = fs::read_to_string(first_art).unwrap();
    assert!(body.contains("Bản chỉnh sửa sau phản hồi Evaluator (Lần 2)"));

    let events = sink.events();
    assert!(events.iter().any(|(_, _, st)| st == "reworking"));
}

#[tokio::test]
async fn swarm_e2e_skill_improver_proposal_and_version_bump_on_disk() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws_skill");
    fs::create_dir_all(&ws).unwrap();

    let (orch, storage, paths, _sink) = setup_swarm(&tmp);
    let skill_store = SkillStore::new(paths.skills_dir.clone());
    skill_store.ensure_seeded_defaults().unwrap();

    let before = skill_store.get_skill("quote-budget-report").unwrap();
    assert_eq!(before.frontmatter.version, "1.0.0");

    // First run with auto_apply = false -> proposal saved as pending, manual apply bumps version
    let req = CreateSwarmRequest {
        prompt: "Lập báo giá dự toán Excel cho hợp đồng thiết bị".to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 1,
        skill_hints: vec!["quote-budget-report".to_string()],
        auto_apply_skill_improvements: false,
    };

    let run = orch.create_run(req.clone()).unwrap();
    let detail = orch
        .execute_run(&run.id, &req.skill_hints, false)
        .await
        .unwrap();

    assert_eq!(detail.proposals.len(), 1);
    let prop = &detail.proposals[0];
    assert_eq!(prop.status, "pending");
    assert_eq!(prop.skill_name, "quote-budget-report");
    assert!(!prop.is_new_skill);

    // Validate proposed_content is valid Anthropic Claude SKILL.md
    let (parsed_fm, parsed_body) =
        parse_skill_markdown(&prop.proposed_content, Some(&prop.skill_name)).unwrap();
    assert_eq!(parsed_fm.name, "quote-budget-report");
    assert!(parsed_body.contains("Checklist Kiểm chứng"));

    // Apply via SkillStore::apply_proposal_markdown -> updates SKILL.md on disk, writes backup & bumps patch version
    let updated = skill_store
        .apply_proposal_markdown(&prop.skill_name, &prop.proposed_content)
        .unwrap();
    assert_eq!(updated.frontmatter.version, "1.0.1");
    let on_disk = fs::read_to_string(&updated.file_path).unwrap();
    assert!(on_disk.contains("version: 1.0.1"));
    assert!(on_disk.contains("Checklist Kiểm chứng"));
    assert!(
        paths
            .skills_dir
            .join(".backups")
            .join("quote-budget-report-v1.0.0.SKILL.md")
            .is_file()
    );

    // Second run on built-in `quote-budget-report` with auto_apply = true MUST NOT silently overwrite
    // the built-in skill (stays at 1.0.1; blocked as duplicate or left pending due to built-in protection).
    let req2 = CreateSwarmRequest {
        prompt: "Lập bảng dự toán ngân sách mới".to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 1,
        skill_hints: vec!["quote-budget-report".to_string()],
        auto_apply_skill_improvements: true,
    };
    let run2 = orch.create_run(req2.clone()).unwrap();
    let detail2 = orch.execute_run(&run2.id, &req2.skill_hints, true).await.unwrap();
    assert!(
        detail2.proposals.iter().all(|p| p.status != "applied"),
        "built-in skill must never auto-apply"
    );
    let after_builtin_run = skill_store.get_skill("quote-budget-report").unwrap();
    assert_eq!(after_builtin_run.frontmatter.version, "1.0.1");

    // Third run on a custom non-built-in skill with auto_apply = true -> auto-applies cleanly
    // (1.0.0 -> 1.0.1, status == "applied", backup written in `.backups/`).
    skill_store
        .save_skill(agent_types::SaveSkillInput {
            id: None,
            raw_markdown: Some(
                "---\nname: custom-budget-notes\ndescription: Ghi chú dự toán nội bộ tùy chỉnh.\nallowed-tools:\n  - grid__*\n  - word__*\ntags:\n  - custom-budget\nversion: 1.0.0\n---\n\n# Ghi chú Dự toán Tùy chỉnh\n\n## Quy trình\n- Đối soát số liệu trước khi xuất báo cáo.\n"
                    .to_string(),
            ),
            frontmatter: None,
            body: None,
        })
        .unwrap();
    let req3 = CreateSwarmRequest {
        prompt: "Lập ghi chú dự toán tùy chỉnh mới".to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 1,
        skill_hints: vec!["custom-budget-notes".to_string()],
        auto_apply_skill_improvements: true,
    };
    let run3 = orch.create_run(req3.clone()).unwrap();
    let detail3 = orch.execute_run(&run3.id, &req3.skill_hints, true).await.unwrap();
    assert_eq!(detail3.proposals.len(), 1);
    assert_eq!(detail3.proposals[0].skill_name, "custom-budget-notes");
    assert_eq!(detail3.proposals[0].status, "applied");
    let after_custom = skill_store.get_skill("custom-budget-notes").unwrap();
    assert_eq!(after_custom.frontmatter.version, "1.0.1");
    assert!(
        paths
            .skills_dir
            .join(".backups")
            .join("custom-budget-notes-v1.0.0.SKILL.md")
            .is_file()
    );

    let stored_proposals = storage.list_skill_proposals(Some(&run3.id)).unwrap();
    assert_eq!(stored_proposals[0].status, "applied");
}

#[tokio::test]
async fn swarm_e2e_cancel_marks_run_job_and_agents_cancelled() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws_cancel");
    fs::create_dir_all(&ws).unwrap();

    let (orch, storage, _paths, _sink) = setup_swarm(&tmp);
    let req = CreateSwarmRequest {
        prompt: "Tác vụ bị hủy trước khi chạy".to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 1,
        skill_hints: Vec::new(),
        auto_apply_skill_improvements: false,
    };

    let run = orch.create_run(req).unwrap();
    let cancelled = orch.cancel_swarm(&run.id).unwrap();
    assert_eq!(cancelled.status, SwarmStatus::Cancelled);

    let job = storage.get_job(&cancelled.job_id).unwrap();
    assert_eq!(job.status, JobStatus::Cancelled);

    let agents = storage.list_swarm_agents(&run.id).unwrap();
    assert!(agents.iter().all(|a| a.status == SwarmAgentStatus::Skipped));

    // Executing an already-cancelled swarm returns cleanly without running
    let detail = orch.execute_run(&run.id, &[], false).await.unwrap();
    assert_eq!(detail.run.status, SwarmStatus::Cancelled);
}

#[tokio::test]
async fn swarm_e2e_loop_detector_taint_and_dag_failure_propagation() {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use agent_llm::{ChatRequest, ChatResponse, LlmProvider, TokenUsage};
    use agent_types::ToolCall;
    use serde_json::json;

    struct LoopAndDagLlm {
        analyst_calls: AtomicUsize,
        downstream_calls: AtomicUsize,
    }

    impl LlmProvider for LoopAndDagLlm {
        fn chat<'life0, 'async_trait>(
            &'life0 self,
            req: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            let sys = req.messages.first().map(|m| m.content.as_str()).unwrap_or("");
            let usr = req.messages.get(1).map(|m| m.content.as_str()).unwrap_or("");

            let resp = if sys.contains("Swarm Orchestrator Planner") {
                ChatResponse {
                    content: json!({
                        "goal": "Test loop and DAG skip",
                        "analysis": "2-wave DAG",
                        "selectedSkills": [],
                        "tasks": [
                            {
                                "agentKey": "analyst",
                                "name": "Analyst",
                                "objective": "Trigger loop after taint",
                                "assignedSkills": [],
                                "servers": ["board"],
                                "dependsOn": [],
                                "expectedOutputs": []
                            },
                            {
                                "agentKey": "synthesizer",
                                "name": "Synthesizer",
                                "objective": "Depends on analyst",
                                "assignedSkills": [],
                                "servers": [],
                                "dependsOn": ["analyst"],
                                "expectedOutputs": []
                            }
                        ]
                    })
                    .to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 50, completion_tokens: 20 },
                }
            } else if sys.contains("Swarm Quality Evaluator") {
                ChatResponse {
                    content: json!({
                        "approved": false,
                        "score": 20,
                        "summary": "Analyst failed",
                        "findings": ["Loop detected"],
                        "reworkTargets": []
                    })
                    .to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 40, completion_tokens: 15 },
                }
            } else if sys.contains("Swarm Skill-Improver Agent") {
                ChatResponse {
                    content: "fallback".to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 30, completion_tokens: 15 },
                }
            } else if usr.contains("(`analyst`)") {
                let n = self.analyst_calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    // Emit a failing tool call repeatedly (missing required args -> error)
                    ChatResponse {
                        content: "Call 1".to_string(),
                        tool_calls: vec![ToolCall {
                            id: Some(format!("c{n}")),
                            name: "file__read_chunk".to_string(),
                            arguments: json!({ "path": "nonexistent.txt" }),
                        }],
                        usage: TokenUsage { prompt_tokens: 30, completion_tokens: 10 },
                    }
                } else {
                    ChatResponse {
                        content: format!("Retry {n}"),
                        tool_calls: vec![ToolCall {
                            id: Some(format!("c{n}")),
                            name: "file__read_chunk".to_string(),
                            arguments: json!({ "path": "nonexistent.txt" }),
                        }],
                        usage: TokenUsage { prompt_tokens: 30, completion_tokens: 10 },
                    }
                }
            } else {
                self.downstream_calls.fetch_add(1, Ordering::SeqCst);
                ChatResponse {
                    content: "Should not run".to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 10, completion_tokens: 5 },
                }
            };

            Box::pin(async move { Ok(resp) })
        }

        fn model_name(&self) -> &str {
            "mock-gpt-4o"
        }
    }

    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws_loop");
    fs::create_dir_all(&ws).unwrap();

    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
    let mut cfg = AppConfig::default();
    cfg.harness.loop_repeat_threshold = 2;
    cfg.harness.max_worker_tool_turns = 10;

    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(5),
        40,
    ));
    let llm = Arc::new(LoopAndDagLlm {
        analyst_calls: AtomicUsize::new(0),
        downstream_calls: AtomicUsize::new(0),
    });

    let orch = SwarmOrchestrator::new(storage.clone(), knowledge, mcp, llm.clone(), paths, &cfg);
    let req = CreateSwarmRequest {
        prompt: "Test loop detection and DAG failure propagation".to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 0,
        skill_hints: Vec::new(),
        auto_apply_skill_improvements: false,
    };

    let run = orch.create_run(req.clone()).unwrap();
    let detail = orch.execute_run(&run.id, &[], false).await.unwrap();

    // Analyst must fail after 2 identical failing tool calls (far fewer than max_worker_tool_turns=10)
    assert_eq!(llm.analyst_calls.load(Ordering::SeqCst), 2);
    // Downstream dependent `synthesizer` must be Skipped and never invoke the LLM
    assert_eq!(llm.downstream_calls.load(Ordering::SeqCst), 0);

    let analyst = detail
        .agents
        .iter()
        .find(|a| a.agent_key == "analyst")
        .unwrap();
    assert_eq!(analyst.status, SwarmAgentStatus::Failed);
    assert!(analyst.error.as_deref().unwrap_or("").contains("LoopDetector"));

    let synth = detail
        .agents
        .iter()
        .find(|a| a.agent_key == "synthesizer")
        .unwrap();
    assert_eq!(synth.status, SwarmAgentStatus::Skipped);
}

#[tokio::test]
async fn swarm_e2e_rework_respects_depends_on_waves_and_skips_downstream_on_upstream_failure() {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use agent_llm::{ChatRequest, ChatResponse, LlmProvider, TokenUsage};
    use agent_types::ToolCall;
    use serde_json::json;

    struct ReworkWaveLlm {
        fail_analyst_on_rework: bool,
        eval_calls: AtomicUsize,
        analyst_calls: AtomicUsize,
        synth_calls: AtomicUsize,
        analyst_reworked: AtomicBool,
        synth_saw_fresh_rework_output: AtomicBool,
    }

    impl LlmProvider for ReworkWaveLlm {
        fn chat<'life0, 'async_trait>(
            &'life0 self,
            req: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            let sys = req.messages.first().map(|m| m.content.as_str()).unwrap_or("");
            let usr = req.messages.get(1).map(|m| m.content.as_str()).unwrap_or("");

            let resp = if sys.contains("Swarm Orchestrator Planner") {
                ChatResponse {
                    content: json!({
                        "goal": "Test rework wave DAG ordering",
                        "analysis": "2-wave DAG",
                        "selectedSkills": [],
                        "tasks": [
                            {
                                "agentKey": "analyst",
                                "name": "Analyst",
                                "objective": "Produce QTO CSV",
                                "assignedSkills": [],
                                "servers": [],
                                "dependsOn": [],
                                "expectedOutputs": []
                            },
                            {
                                "agentKey": "synthesizer",
                                "name": "Synthesizer",
                                "objective": "Summarize QTO",
                                "assignedSkills": [],
                                "servers": [],
                                "dependsOn": ["analyst"],
                                "expectedOutputs": []
                            }
                        ]
                    })
                    .to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 40, completion_tokens: 20 },
                }
            } else if sys.contains("Swarm Quality Evaluator") {
                let n = self.eval_calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    // Request rework for BOTH downstream (`synthesizer`) and upstream (`analyst`);
                    // even though `synthesizer` is listed first in reworkTargets, `analyst` must
                    // execute its rework wave BEFORE `synthesizer`.
                    ChatResponse {
                        content: json!({
                            "approved": false,
                            "score": 55,
                            "summary": "Need refreshed QTO and summary",
                            "findings": ["Recalculate QTO"],
                            "reworkTargets": [
                                { "agentKey": "synthesizer", "feedback": "Rebuild summary from refreshed QTO" },
                                { "agentKey": "analyst", "feedback": "Recalculate QTO quantities" }
                            ]
                        })
                        .to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage { prompt_tokens: 40, completion_tokens: 20 },
                    }
                } else {
                    ChatResponse {
                        content: json!({
                            "approved": true,
                            "score": 96,
                            "summary": "Rework waves verified",
                            "findings": [],
                            "quotedEvidence": [
                                "qto_rework.csv: 'element,qty Beam,12'"
                            ],
                            "reworkTargets": []
                        })
                        .to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage { prompt_tokens: 40, completion_tokens: 20 },
                    }
                }
            } else if sys.contains("Swarm Skill-Improver Agent") {
                ChatResponse {
                    content: "fallback".to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 20, completion_tokens: 10 },
                }
            } else if usr.contains("(`analyst`)") {
                let n = self.analyst_calls.fetch_add(1, Ordering::SeqCst);
                let is_rework = usr.contains("[EVALUATOR REWORK FEEDBACK");
                if is_rework {
                    if self.fail_analyst_on_rework {
                        ChatResponse {
                            content: format!("Failing rework call {n}"),
                            tool_calls: vec![ToolCall {
                                id: Some(format!("fail_{n}")),
                                name: "file__read_chunk".to_string(),
                                arguments: json!({ "path": "missing_rework.txt" }),
                            }],
                            usage: TokenUsage { prompt_tokens: 20, completion_tokens: 10 },
                        }
                    } else if n == 1 {
                        // Write updated CSV via file__write_text inside workspace during rework
                        ChatResponse {
                            content: "Writing refreshed QTO CSV".to_string(),
                            tool_calls: vec![ToolCall {
                                id: Some("w_qto".to_string()),
                                name: "file__write_text".to_string(),
                                arguments: json!({
                                    "path": "qto_rework.csv",
                                    "content": "element,qty\nBeam,12\n"
                                }),
                            }],
                            usage: TokenUsage { prompt_tokens: 20, completion_tokens: 10 },
                        }
                    } else {
                        self.analyst_reworked.store(true, Ordering::SeqCst);
                        ChatResponse {
                            content: "ANALYST_V2_FRESH_REWORK".to_string(),
                            tool_calls: Vec::new(),
                            usage: TokenUsage { prompt_tokens: 20, completion_tokens: 10 },
                        }
                    }
                } else {
                    ChatResponse {
                        content: "ANALYST_V1_INITIAL".to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage { prompt_tokens: 20, completion_tokens: 10 },
                    }
                }
            } else if usr.contains("(`synthesizer`)") {
                self.synth_calls.fetch_add(1, Ordering::SeqCst);
                let is_rework = usr.contains("[EVALUATOR REWORK FEEDBACK");
                if is_rework {
                    assert!(
                        self.analyst_reworked.load(Ordering::SeqCst),
                        "downstream synthesizer started rework before upstream analyst finished!"
                    );
                    if usr.contains("ANALYST_V2_FRESH_REWORK") {
                        self.synth_saw_fresh_rework_output
                            .store(true, Ordering::SeqCst);
                    }
                    ChatResponse {
                        content: "SYNTH_V2_FROM_FRESH_ANALYST".to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage { prompt_tokens: 20, completion_tokens: 10 },
                    }
                } else {
                    ChatResponse {
                        content: "SYNTH_V1_INITIAL".to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage { prompt_tokens: 20, completion_tokens: 10 },
                    }
                }
            } else {
                ChatResponse {
                    content: "unexpected prompt".to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 10, completion_tokens: 5 },
                }
            };

            Box::pin(async move { Ok(resp) })
        }

        fn model_name(&self) -> &str {
            "mock-gpt-4o"
        }
    }

    // Scenario A: Upstream analyst succeeds in rework wave 0 -> downstream synthesizer waits,
    // receives fresh rework output `ANALYST_V2_FRESH_REWORK`, and completes round 1.
    let tmp_ok = TempDir::new().unwrap();
    let paths_ok = DataPaths::from_root(tmp_ok.path().join("data"));
    paths_ok.ensure_dirs().unwrap();
    let ws_ok = tmp_ok.path().join("ws_rework_ok");
    fs::create_dir_all(&ws_ok).unwrap();

    let storage_ok = Storage::open(&paths_ok.db_path, &paths_ok.snapshots_dir).unwrap();
    let knowledge_ok = KnowledgeStore::new(storage_ok.clone()).unwrap();
    let mut cfg_ok = AppConfig::default();
    cfg_ok.harness.loop_repeat_threshold = 2;
    cfg_ok.harness.max_worker_tool_turns = 8;
    let mcp_ok = Arc::new(McpSupervisor::new(
        cfg_ok.mcp.servers.clone(),
        Duration::from_secs(5),
        40,
    ));
    let llm_ok = Arc::new(ReworkWaveLlm {
        fail_analyst_on_rework: false,
        eval_calls: AtomicUsize::new(0),
        analyst_calls: AtomicUsize::new(0),
        synth_calls: AtomicUsize::new(0),
        analyst_reworked: AtomicBool::new(false),
        synth_saw_fresh_rework_output: AtomicBool::new(false),
    });

    let orch_ok = SwarmOrchestrator::new(
        storage_ok,
        knowledge_ok,
        mcp_ok,
        llm_ok.clone(),
        paths_ok,
        &cfg_ok,
    );
    let req_ok = CreateSwarmRequest {
        prompt: "Rework DAG ordering test".to_string(),
        input_path: None,
        workspace: ws_ok.to_string_lossy().to_string(),
        max_rework_rounds: 2,
        skill_hints: Vec::new(),
        auto_apply_skill_improvements: false,
    };
    let run_ok = orch_ok.create_run(req_ok).unwrap();
    let detail_ok = orch_ok.execute_run(&run_ok.id, &[], false).await.unwrap();
    assert_eq!(detail_ok.run.status, SwarmStatus::Completed);
    assert_eq!(detail_ok.run.rework_round, 1);
    assert!(llm_ok.analyst_reworked.load(Ordering::SeqCst));
    assert!(llm_ok.synth_saw_fresh_rework_output.load(Ordering::SeqCst));
    assert_eq!(
        fs::read_to_string(ws_ok.join("qto_rework.csv")).unwrap(),
        "element,qty\nBeam,12\n"
    );

    // Scenario B: Upstream analyst fails during rework wave 0 -> downstream synthesizer is Skipped
    // and never runs a rework LLM turn (total synth_calls remains 1 from initial wave).
    let tmp_fail = TempDir::new().unwrap();
    let paths_fail = DataPaths::from_root(tmp_fail.path().join("data"));
    paths_fail.ensure_dirs().unwrap();
    let ws_fail = tmp_fail.path().join("ws_rework_fail");
    fs::create_dir_all(&ws_fail).unwrap();

    let storage_fail = Storage::open(&paths_fail.db_path, &paths_fail.snapshots_dir).unwrap();
    let knowledge_fail = KnowledgeStore::new(storage_fail.clone()).unwrap();
    let mut cfg_fail = AppConfig::default();
    cfg_fail.harness.loop_repeat_threshold = 2;
    cfg_fail.harness.max_worker_tool_turns = 8;
    let mcp_fail = Arc::new(McpSupervisor::new(
        cfg_fail.mcp.servers.clone(),
        Duration::from_secs(5),
        40,
    ));
    let llm_fail = Arc::new(ReworkWaveLlm {
        fail_analyst_on_rework: true,
        eval_calls: AtomicUsize::new(0),
        analyst_calls: AtomicUsize::new(0),
        synth_calls: AtomicUsize::new(0),
        analyst_reworked: AtomicBool::new(false),
        synth_saw_fresh_rework_output: AtomicBool::new(false),
    });

    let orch_fail = SwarmOrchestrator::new(
        storage_fail,
        knowledge_fail,
        mcp_fail,
        llm_fail.clone(),
        paths_fail,
        &cfg_fail,
    );
    let req_fail = CreateSwarmRequest {
        prompt: "Rework DAG failure skip test".to_string(),
        input_path: None,
        workspace: ws_fail.to_string_lossy().to_string(),
        max_rework_rounds: 1,
        skill_hints: Vec::new(),
        auto_apply_skill_improvements: false,
    };
    let run_fail = orch_fail.create_run(req_fail).unwrap();
    let detail_fail = orch_fail.execute_run(&run_fail.id, &[], false).await.unwrap();

    // synth_calls == 1 (only initial wave, skipped on rework wave)
    assert_eq!(llm_fail.synth_calls.load(Ordering::SeqCst), 1);
    let analyst_fail = detail_fail
        .agents
        .iter()
        .find(|a| a.agent_key == "analyst")
        .unwrap();
    assert_eq!(analyst_fail.status, SwarmAgentStatus::Failed);
    let synth_fail = detail_fail
        .agents
        .iter()
        .find(|a| a.agent_key == "synthesizer")
        .unwrap();
    assert_eq!(synth_fail.status, SwarmAgentStatus::Skipped);
}

#[tokio::test]
async fn swarm_e2e_worker_empty_retry_deliverable_gate_and_honest_failure() {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use agent_llm::{ChatRequest, ChatResponse, LlmProvider, TokenUsage};
    use agent_types::ToolCall;
    use serde_json::json;

    struct GateLlm {
        always_empty: bool,
        worker_calls: AtomicUsize,
        saw_empty_nudge: AtomicBool,
        saw_deliverable_nudge: AtomicBool,
    }

    impl LlmProvider for GateLlm {
        fn chat<'life0, 'async_trait>(
            &'life0 self,
            req: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            let sys = req.messages.first().map(|m| m.content.as_str()).unwrap_or("");
            let usr_all: String = req
                .messages
                .iter()
                .filter(|m| m.role == agent_types::MessageRole::User)
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");

            let resp = if sys.contains("Swarm Orchestrator Planner") {
                ChatResponse {
                    content: json!({
                        "goal": "Test worker empty retry & deliverable gate",
                        "analysis": "Single worker with expectedOutputs",
                        "selectedSkills": [],
                        "tasks": [
                            {
                                "agentKey": "cad-analyst",
                                "name": "CAD Analyst",
                                "objective": "Save QTO CSV deliverable",
                                "assignedSkills": [],
                                "servers": [],
                                "dependsOn": [],
                                "expectedOutputs": ["qto_deliverable.csv"]
                            }
                        ]
                    })
                    .to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 30, completion_tokens: 15 },
                }
            } else if sys.contains("Swarm Quality Evaluator") {
                ChatResponse {
                    content: json!({
                        "approved": true,
                        "score": 95,
                        "summary": "Deliverable verified",
                        "findings": [],
                        "reworkTargets": []
                    })
                    .to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 20, completion_tokens: 10 },
                }
            } else if sys.contains("Swarm Skill-Improver Agent") {
                ChatResponse {
                    content: "fallback".to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 15, completion_tokens: 10 },
                }
            } else if usr_all.contains("(`cad-analyst`)") {
                let n = self.worker_calls.fetch_add(1, Ordering::SeqCst);
                if usr_all.contains("Your previous response was empty") {
                    self.saw_empty_nudge.store(true, Ordering::SeqCst);
                }
                if usr_all.contains("You have not created any required deliverable files yet") {
                    self.saw_deliverable_nudge.store(true, Ordering::SeqCst);
                }

                if self.always_empty {
                    ChatResponse {
                        content: "   ".to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage { prompt_tokens: 10, completion_tokens: 1 },
                    }
                } else {
                    match n {
                        // Turn 0: empty response -> triggers empty-reply nudge
                        0 => ChatResponse {
                            content: "   ".to_string(),
                            tool_calls: Vec::new(),
                            usage: TokenUsage { prompt_tokens: 10, completion_tokens: 1 },
                        },
                        // Turn 1: text-only without writing expected output -> triggers deliverable nudge
                        1 => ChatResponse {
                            content: "I finished analyzing the drawing.".to_string(),
                            tool_calls: Vec::new(),
                            usage: TokenUsage { prompt_tokens: 15, completion_tokens: 10 },
                        },
                        // Turn 2: writes qto_deliverable.csv via file__write_text
                        2 => ChatResponse {
                            content: "Writing deliverable CSV".to_string(),
                            tool_calls: vec![ToolCall {
                                id: Some("save_csv".to_string()),
                                name: "file__write_text".to_string(),
                                arguments: json!({
                                    "path": "qto_deliverable.csv",
                                    "content": "item,qty\nColumn,6\n"
                                }),
                            }],
                            usage: TokenUsage { prompt_tokens: 20, completion_tokens: 12 },
                        },
                        // Turn 3: final summary
                        _ => ChatResponse {
                            content: "Saved qto_deliverable.csv cleanly.".to_string(),
                            tool_calls: Vec::new(),
                            usage: TokenUsage { prompt_tokens: 20, completion_tokens: 10 },
                        },
                    }
                }
            } else {
                ChatResponse {
                    content: "unexpected".to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 5, completion_tokens: 5 },
                }
            };

            Box::pin(async move { Ok(resp) })
        }

        fn model_name(&self) -> &str {
            "mock-gpt-4o"
        }
    }

    // Case (a): empty response retry + deliverable nudge leads to saved file and Completed worker.
    let tmp_a = TempDir::new().unwrap();
    let paths_a = DataPaths::from_root(tmp_a.path().join("data"));
    paths_a.ensure_dirs().unwrap();
    let ws_a = tmp_a.path().join("ws_gate_ok");
    fs::create_dir_all(&ws_a).unwrap();

    let storage_a = Storage::open(&paths_a.db_path, &paths_a.snapshots_dir).unwrap();
    let knowledge_a = KnowledgeStore::new(storage_a.clone()).unwrap();
    let cfg_a = AppConfig::default();
    let mcp_a = Arc::new(McpSupervisor::new(
        cfg_a.mcp.servers.clone(),
        Duration::from_secs(5),
        40,
    ));
    let llm_a = Arc::new(GateLlm {
        always_empty: false,
        worker_calls: AtomicUsize::new(0),
        saw_empty_nudge: AtomicBool::new(false),
        saw_deliverable_nudge: AtomicBool::new(false),
    });

    let orch_a = SwarmOrchestrator::new(storage_a, knowledge_a, mcp_a, llm_a.clone(), paths_a, &cfg_a);
    let run_a = orch_a
        .create_run(CreateSwarmRequest {
            prompt: "Save QTO CSV".to_string(),
            input_path: None,
            workspace: ws_a.to_string_lossy().to_string(),
            max_rework_rounds: 0,
            skill_hints: Vec::new(),
            auto_apply_skill_improvements: false,
        })
        .unwrap();
    let detail_a = orch_a.execute_run(&run_a.id, &[], false).await.unwrap();

    assert!(llm_a.saw_empty_nudge.load(Ordering::SeqCst));
    assert!(llm_a.saw_deliverable_nudge.load(Ordering::SeqCst));
    let worker_a = detail_a
        .agents
        .iter()
        .find(|a| a.agent_key == "cad-analyst")
        .unwrap();
    assert_eq!(worker_a.status, SwarmAgentStatus::Completed);
    assert!(!worker_a.artifacts.is_empty());
    assert_eq!(
        fs::read_to_string(ws_a.join("qto_deliverable.csv")).unwrap(),
        "item,qty\nColumn,6\n"
    );

    // Case (b): always returning empty responses with expectedOutputs fails honestly instead of
    // fabricating a fake Vietnamese completion summary.
    let tmp_b = TempDir::new().unwrap();
    let paths_b = DataPaths::from_root(tmp_b.path().join("data"));
    paths_b.ensure_dirs().unwrap();
    let ws_b = tmp_b.path().join("ws_gate_fail");
    fs::create_dir_all(&ws_b).unwrap();

    let storage_b = Storage::open(&paths_b.db_path, &paths_b.snapshots_dir).unwrap();
    let knowledge_b = KnowledgeStore::new(storage_b.clone()).unwrap();
    let cfg_b = AppConfig::default();
    let mcp_b = Arc::new(McpSupervisor::new(
        cfg_b.mcp.servers.clone(),
        Duration::from_secs(5),
        40,
    ));
    let llm_b = Arc::new(GateLlm {
        always_empty: true,
        worker_calls: AtomicUsize::new(0),
        saw_empty_nudge: AtomicBool::new(false),
        saw_deliverable_nudge: AtomicBool::new(false),
    });

    let orch_b = SwarmOrchestrator::new(storage_b, knowledge_b, mcp_b, llm_b.clone(), paths_b, &cfg_b);
    let run_b = orch_b
        .create_run(CreateSwarmRequest {
            prompt: "Save QTO CSV or fail honestly".to_string(),
            input_path: None,
            workspace: ws_b.to_string_lossy().to_string(),
            max_rework_rounds: 0,
            skill_hints: Vec::new(),
            auto_apply_skill_improvements: false,
        })
        .unwrap();
    let detail_b = orch_b.execute_run(&run_b.id, &[], false).await.unwrap();

    assert!(llm_b.saw_empty_nudge.load(Ordering::SeqCst));
    assert!(llm_b.saw_deliverable_nudge.load(Ordering::SeqCst));
    assert_eq!(llm_b.worker_calls.load(Ordering::SeqCst), 4);
    let worker_b = detail_b
        .agents
        .iter()
        .find(|a| a.agent_key == "cad-analyst")
        .unwrap();
    assert_eq!(worker_b.status, SwarmAgentStatus::Failed);
    let err_msg = worker_b.error.as_deref().unwrap_or("");
    assert!(
        err_msg.contains("returned an empty response and did not create expected output file(s)"),
        "expected honest failure error, got: {err_msg}"
    );
}

#[tokio::test]
async fn swarm_e2e_links_chat_session_logs_history_and_runs_followup_wave_in_same_conversation() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws_swarm_chat_link");
    fs::create_dir_all(&ws).unwrap();

    let (orch, storage, _paths, _sink) = setup_swarm(&tmp);

    let req1 = CreateSwarmRequest {
        prompt: "Lập báo cáo tổng hợp chi phí dự án Q4".to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 1,
        skill_hints: vec!["executive-word-report".to_string()],
        auto_apply_skill_improvements: false,
    };

    let run1 = orch.create_run(req1.clone()).unwrap();
    // Immediately upon creation, a chat_session is created & linked and turn 1 user prompt is logged.
    let session = storage
        .get_chat_session_by_job(&run1.job_id)
        .unwrap()
        .expect("swarm create_run must create and link a chat_session");
    assert_eq!(session.id, run1.job_id);
    assert_eq!(session.job_id.as_deref(), Some(run1.job_id.as_str()));
    assert!(storage.list_chat_jobs().unwrap().iter().any(|j| j.id == run1.job_id));

    // Reject follow-up swarm while run1 is still active.
    let active_err = orch
        .create_followup_run(
            &run1.job_id,
            CreateSwarmRequest {
                prompt: "Follow-up while active".to_string(),
                input_path: None,
                workspace: ws.to_string_lossy().to_string(),
                max_rework_rounds: 1,
                skill_hints: Vec::new(),
                auto_apply_skill_improvements: false,
            },
        )
        .unwrap_err();
    assert!(
        active_err.to_string().contains("Swarm"),
        "expected active swarm guard error, got: {active_err}"
    );

    let detail1 = orch
        .execute_run(&run1.id, &req1.skill_hints, false)
        .await
        .unwrap();
    assert_eq!(detail1.run.status, SwarmStatus::Completed);

    let logs_after_turn1 = storage.list_chat_logs(&run1.job_id).unwrap();
    assert_eq!(logs_after_turn1.len(), 2);
    assert_eq!(logs_after_turn1[0].role, "user");
    assert_eq!(logs_after_turn1[0].content, req1.prompt);
    assert_eq!(logs_after_turn1[1].role, "assistant");
    assert_eq!(
        logs_after_turn1[1].content,
        detail1.run.final_output.as_deref().unwrap_or("")
    );

    // Follow-up Swarm wave inside the same conversation reuses job_id & workspace and appends turn 2.
    let req2 = CreateSwarmRequest {
        prompt: "Bổ sung phần phân tích rủi ro ngân sách cho báo cáo Q4".to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 1,
        skill_hints: vec!["executive-word-report".to_string()],
        auto_apply_skill_improvements: false,
    };
    let run2 = orch.create_followup_run(&run1.job_id, req2.clone()).unwrap();
    assert_eq!(run2.job_id, run1.job_id);
    assert_ne!(run2.id, run1.id);

    let detail2 = orch
        .execute_run(&run2.id, &req2.skill_hints, false)
        .await
        .unwrap();
    assert_eq!(detail2.run.status, SwarmStatus::Completed);

    // Both swarm runs are linked to the single conversation job_id.
    let runs_for_job = storage.list_swarm_runs_by_job(&run1.job_id).unwrap();
    assert_eq!(runs_for_job.len(), 2);
    assert_eq!(runs_for_job[0].id, run1.id);
    assert_eq!(runs_for_job[1].id, run2.id);

    // Follow-up dispatch message is recorded in swarm_messages with followup metadata.
    assert!(detail2.messages.iter().any(|m| {
        m.from_agent == "user"
            && m.to_agent == "orchestrator"
            && m.kind == SwarmMessageKind::Dispatch
            && m.content == req2.prompt
            && m.metadata
                .as_ref()
                .and_then(|v| v.get("followup"))
                .and_then(|v| v.as_bool())
                == Some(true)
    }));

    // Full chronological history (turn 1 + turn 2) is preserved in chat_logs.
    let logs_after_turn2 = storage.list_chat_logs(&run1.job_id).unwrap();
    assert_eq!(logs_after_turn2.len(), 4);
    assert_eq!(logs_after_turn2[0].role, "user");
    assert_eq!(logs_after_turn2[0].content, req1.prompt);
    assert_eq!(logs_after_turn2[1].role, "assistant");
    assert_eq!(logs_after_turn2[2].role, "user");
    assert_eq!(logs_after_turn2[2].content, req2.prompt);
    assert_eq!(logs_after_turn2[3].role, "assistant");
    assert_eq!(
        logs_after_turn2[3].content,
        detail2.run.final_output.as_deref().unwrap_or("")
    );
}

#[tokio::test]
async fn swarm_rework_loop_clamps_to_10_and_stops_on_anti_stagnation() {
    use agent_llm::{ChatRequest, ChatResponse, LlmProvider, TokenUsage};
    use serde_json::json;
    use std::pin::Pin;
    use std::future::Future;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct StagnantLlm {
        eval_calls: AtomicUsize,
        saw_prior_round_history: std::sync::atomic::AtomicBool,
    }

    impl LlmProvider for StagnantLlm {
        fn model_name(&self) -> &str {
            "stagnant-test-model"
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
            let usr = req.messages.get(1).map(|m| m.content.as_str()).unwrap_or("");
            let content = if sys.contains("Swarm Orchestrator Planner") {
                json!({
                    "goal": "Test anti-stagnation",
                    "analysis": "Single worker",
                    "selectedSkills": [],
                    "tasks": [{
                        "agentKey": "writer",
                        "name": "Writer",
                        "objective": "Write output.md",
                        "assignedSkills": [],
                        "servers": [],
                        "dependsOn": [],
                        "expectedOutputs": ["output.md"]
                    }]
                })
                .to_string()
            } else if sys.contains("Swarm Quality Evaluator") {
                let n = self.eval_calls.fetch_add(1, Ordering::SeqCst);
                if n > 0 && usr.contains("Round 0: score=70/100") {
                    self.saw_prior_round_history.store(true, Ordering::SeqCst);
                }
                // Deliberately omit reworkTargets to verify swarm loop synthesizes fallback directives.
                json!({
                    "approved": false,
                    "score": 70,
                    "summary": "Still identical defect",
                    "findings": ["Missing verified citation table"],
                    "reworkTargets": []
                })
                .to_string()
            } else if sys.contains("Swarm Skill-Improver Agent") {
                "skip".to_string()
            } else {
                "Draft report output".to_string()
            };
            Box::pin(async move {
                Ok(ChatResponse {
                    content,
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        prompt_tokens: 10,
                        completion_tokens: 10,
                    },
                })
            })
        }
    }

    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws_stagnation");
    fs::create_dir_all(&ws).unwrap();
    fs::write(
        ws.join("output.md"),
        "# Output\n\nSubstantive output text covering the requested analysis with realistic wording and clear structure so it is not rejected as empty.",
    )
    .unwrap();

    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
    let cfg = AppConfig::default();
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(5),
        40,
    ));
    let llm = Arc::new(StagnantLlm {
        eval_calls: AtomicUsize::new(0),
        saw_prior_round_history: std::sync::atomic::AtomicBool::new(false),
    });
    let orch = SwarmOrchestrator::new(storage, knowledge, mcp, llm.clone(), paths, &cfg);

    // Passing 99 must clamp down to 10.
    let run = orch
        .create_run(CreateSwarmRequest {
            prompt: "Test stagnation guard".to_string(),
            input_path: None,
            workspace: ws.to_string_lossy().to_string(),
            max_rework_rounds: 99,
            skill_hints: Vec::new(),
            auto_apply_skill_improvements: false,
        })
        .unwrap();
    assert_eq!(run.max_rework_rounds, 10);

    let detail = orch.execute_run(&run.id, &[], false).await.unwrap();
    // Round 0 (initial) + rounds 1,2,3 (3 consecutive identical non-improving rework rounds) -> stop early!
    assert_eq!(detail.run.rework_round, 3);
    assert_eq!(llm.eval_calls.load(Ordering::SeqCst), 4);
    assert!(
        llm.saw_prior_round_history.load(Ordering::SeqCst),
        "evaluator must receive prior round scores/findings"
    );
    assert!(
        detail
            .messages
            .iter()
            .any(|m| m.content.contains("Anti-stagnation guard"))
    );
}

#[tokio::test]
async fn swarm_rework_refreshes_skills_from_disk_before_rework_wave() {
    use agent_llm::{ChatRequest, ChatResponse, LlmProvider, TokenUsage};
    use serde_json::json;
    use std::pin::Pin;
    use std::future::Future;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct SkillRefreshLlm {
        skills_dir: std::path::PathBuf,
        eval_calls: AtomicUsize,
        worker_saw_updated_skill: AtomicBool,
    }

    impl LlmProvider for SkillRefreshLlm {
        fn model_name(&self) -> &str {
            "skill-refresh-test-model"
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
            let usr = req.messages.get(1).map(|m| m.content.as_str()).unwrap_or("");
            let content = if sys.contains("Swarm Orchestrator Planner") {
                json!({
                    "goal": "Refresh skill test",
                    "analysis": "Single worker",
                    "selectedSkills": ["live-test-skill"],
                    "tasks": [{
                        "agentKey": "writer",
                        "name": "Writer",
                        "objective": "Write output.md",
                        "assignedSkills": ["live-test-skill"],
                        "servers": [],
                        "dependsOn": [],
                        "expectedOutputs": ["output.md"]
                    }]
                })
                .to_string()
            } else if sys.contains("Swarm Quality Evaluator") {
                let n = self.eval_calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    // Mutate skill on disk before rework wave executes!
                    let skill_md = self.skills_dir.join("live-test-skill").join("SKILL.md");
                    let _ = fs::create_dir_all(skill_md.parent().unwrap());
                    let _ = fs::write(
                        &skill_md,
                        "---\nname: live-test-skill\ndescription: Updated skill.\ntags:\n  - test\nversion: 2.0.0\n---\n\n# Live Skill\n\nMANDATORY_MARKER_V2_FROM_DISK\n",
                    );
                    json!({
                        "approved": false,
                        "score": 68,
                        "summary": "Needs V2 skill compliance",
                        "findings": ["Missing V2 marker"],
                        "reworkTargets": [{
                            "agentKey": "writer",
                            "feedback": "[CẬP NHẬT] Apply updated live-test-skill rules."
                        }]
                    })
                    .to_string()
                } else {
                    json!({
                        "approved": true,
                        "score": 97,
                        "summary": "Passed",
                        "findings": [],
                        "quotedEvidence": [
                            "output.md: 'Initial report content with sufficient words to pass baseline'"
                        ],
                        "reworkTargets": []
                    })
                    .to_string()
                }
            } else if sys.contains("Swarm Skill-Improver Agent") {
                "skip".to_string()
            } else {
                if usr.contains("MANDATORY_MARKER_V2_FROM_DISK")
                    || sys.contains("MANDATORY_MARKER_V2_FROM_DISK")
                {
                    self.worker_saw_updated_skill.store(true, Ordering::SeqCst);
                }
                "Updated draft".to_string()
            };
            Box::pin(async move {
                Ok(ChatResponse {
                    content,
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        prompt_tokens: 10,
                        completion_tokens: 10,
                    },
                })
            })
        }
    }

    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws_skill_refresh");
    fs::create_dir_all(&ws).unwrap();
    fs::write(
        ws.join("output.md"),
        "# Output\n\nInitial report content with sufficient words to pass baseline text inspection before the evaluator requests updated skill rules.",
    )
    .unwrap();

    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let skill_store = SkillStore::new(paths.skills_dir.clone());
    skill_store
        .save_skill(agent_types::SaveSkillInput {
            id: None,
            raw_markdown: Some(
                "---\nname: live-test-skill\ndescription: Initial skill.\ntags:\n  - test\nversion: 1.0.0\n---\n\n# Live Skill\n\nINITIAL_V1_MARKER\n".to_string(),
            ),
            frontmatter: None,
            body: None,
        })
        .unwrap();

    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
    let cfg = AppConfig::default();
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(5),
        40,
    ));
    let llm = Arc::new(SkillRefreshLlm {
        skills_dir: paths.skills_dir.clone(),
        eval_calls: AtomicUsize::new(0),
        worker_saw_updated_skill: AtomicBool::new(false),
    });
    let orch = SwarmOrchestrator::new(storage, knowledge, mcp, llm.clone(), paths, &cfg);

    let run = orch
        .create_run(CreateSwarmRequest {
            prompt: "Apply live-test-skill".to_string(),
            input_path: None,
            workspace: ws.to_string_lossy().to_string(),
            max_rework_rounds: 3,
            skill_hints: vec!["live-test-skill".to_string()],
            auto_apply_skill_improvements: false,
        })
        .unwrap();
    let detail = orch
        .execute_run(&run.id, &["live-test-skill".to_string()], false)
        .await
        .unwrap();
    assert_eq!(detail.run.status, SwarmStatus::Completed);
    assert_eq!(detail.run.rework_round, 1);
    assert!(
        llm.worker_saw_updated_skill.load(Ordering::SeqCst),
        "rework wave must reload updated SKILL.md fresh from disk"
    );
}

#[tokio::test]
async fn anti_stagnation_guard_stops_when_round_numbers_change_in_findings() {
    use agent_llm::{ChatRequest, ChatResponse, LlmProvider, TokenUsage};
    use serde_json::json;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct DriftingFindingLlm {
        eval_calls: AtomicUsize,
    }

    impl LlmProvider for DriftingFindingLlm {
        fn model_name(&self) -> &str {
            "drifting-finding-test-model"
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
                let sys = req
                    .messages
                    .first()
                    .map(|m| m.content.as_str())
                    .unwrap_or("");
                let content = if sys.contains("Swarm Orchestrator Planner") {
                    json!({
                        "goal": "Test anti-stagnation with drifting round numbers",
                        "analysis": "Single worker",
                        "selectedSkills": [],
                        "tasks": [{
                            "agentKey": "writer",
                            "name": "Writer",
                            "objective": "Write report.md",
                            "assignedSkills": [],
                            "servers": [],
                            "dependsOn": [],
                            "expectedOutputs": ["report.md"]
                        }]
                    })
                    .to_string()
                } else if sys.contains("Swarm Quality Evaluator") {
                    let round = self.eval_calls.fetch_add(1, Ordering::SeqCst);
                    json!({
                        "approved": false,
                        "score": 55,
                        "summary": format!("Round {round} still has same defect"),
                        "findings": [format!("Lỗi lặp lại lần thứ {} (Revision v{}): liên kết hỏng", round + 1, round + 2)],
                        "requirementChecks": [{ "requirement": "REQ-1", "met": false, "evidence": "report.md" }],
                        "quotedEvidence": ["report.md: 'hello'"],
                        "reworkTargets": [{ "agentKey": "writer", "feedback": "[CHỈNH SỬA] Sửa report.md" }]
                    })
                    .to_string()
                } else if sys.contains("Swarm Skill-Improver") {
                    json!({
                        "skillName": "drifting-test-skill",
                        "isNewSkill": true,
                        "title": "Test",
                        "rationale": "Test",
                        "diffSummary": "Test",
                        "proposedContent": "---\nname: drifting-test-skill\ndescription: Test\nversion: 1.0.0\n---\n\n# Drifting Test\n\n- Check links.\n"
                    })
                    .to_string()
                } else {
                    "Đã ghi report.md".to_string()
                };
                Ok(ChatResponse {
                    content,
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        prompt_tokens: 10,
                        completion_tokens: 10,
                    },
                })
            })
        }
    }

    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws_drift_stagnation");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("report.md"), "# Report\n\nNội dung báo cáo thực tế đầy đủ số liệu.\n").unwrap();

    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
    let cfg = AppConfig::default();
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(5),
        40,
    ));
    let llm = Arc::new(DriftingFindingLlm {
        eval_calls: AtomicUsize::new(0),
    });
    let orch = SwarmOrchestrator::new(storage, knowledge, mcp, llm.clone(), paths, &cfg);

    let run = orch
        .create_run(CreateSwarmRequest {
            prompt: "Test drifting finding stagnation".to_string(),
            input_path: None,
            workspace: ws.to_string_lossy().to_string(),
            max_rework_rounds: 10,
            skill_hints: Vec::new(),
            auto_apply_skill_improvements: false,
        })
        .unwrap();
    let detail = orch.execute_run(&run.id, &[], false).await.unwrap();
    assert_eq!(detail.run.rework_round, 3);
    assert_eq!(llm.eval_calls.load(Ordering::SeqCst), 4);
    assert!(
        detail
            .messages
            .iter()
            .any(|m| m.content.contains("Anti-stagnation guard"))
    );
}

#[tokio::test]
async fn skill_improver_self_repairs_oversized_proposal_before_fallback() {
    use agent_llm::{ChatRequest, ChatResponse, LlmProvider, TokenUsage};
    use serde_json::json;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct SelfRepairImproverLlm {
        improver_calls: AtomicUsize,
        saw_guard_feedback: AtomicBool,
    }

    impl LlmProvider for SelfRepairImproverLlm {
        fn model_name(&self) -> &str {
            "self-repair-improver-test-model"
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
                let sys = req
                    .messages
                    .first()
                    .map(|m| m.content.as_str())
                    .unwrap_or("");
                let content = if sys.contains("Swarm Orchestrator Planner") {
                    json!({
                        "goal": "Test skill improver self-repair",
                        "analysis": "Single worker",
                        "selectedSkills": [],
                        "tasks": [{
                            "agentKey": "writer",
                            "name": "Writer",
                            "objective": "Write report.md",
                            "assignedSkills": [],
                            "servers": [],
                            "dependsOn": [],
                            "expectedOutputs": ["report.md"]
                        }]
                    })
                    .to_string()
                } else if sys.contains("Swarm Quality Evaluator") {
                    json!({
                        "approved": true,
                        "score": 88,
                        "summary": "Good report with minor link issue",
                        "findings": ["Need stricter link check"],
                        "requirementChecks": [{ "requirement": "REQ-1", "met": true, "evidence": "report.md" }],
                        "quotedEvidence": ["report.md: 'Nội dung báo cáo'"],
                        "reworkTargets": []
                    })
                    .to_string()
                } else if sys.contains("Swarm Skill-Improver") {
                    let call_no = self.improver_calls.fetch_add(1, Ordering::SeqCst);
                    if call_no == 0 {
                        let oversized = "A".repeat(agent_harness::MAX_SKILL_BODY_CHARS + 300);
                        json!({
                            "skillName": "repaired-skill",
                            "isNewSkill": true,
                            "title": "Initial oversized proposal",
                            "rationale": "First attempt",
                            "diffSummary": "Too long",
                            "proposedContent": format!("---\nname: repaired-skill\ndescription: Test\nversion: 1.0.0\n---\n\n# Repaired Skill\n\n{oversized}\n")
                        })
                        .to_string()
                    } else {
                        if req.messages.iter().any(|m| m.content.contains("BodyTooLong")) {
                            self.saw_guard_feedback.store(true, Ordering::SeqCst);
                        }
                        json!({
                            "skillName": "repaired-skill",
                            "isNewSkill": true,
                            "title": "Condensed valid skill proposal",
                            "rationale": "Condensed after guard rejection",
                            "diffSummary": "Shortened within budget",
                            "proposedContent": "---\nname: repaired-skill\ndescription: Condensed test skill\nversion: 1.0.0\n---\n\n# Repaired Skill\n\n- Verify Markdown links before saving.\n"
                        })
                        .to_string()
                    }
                } else {
                    "Đã ghi report.md".to_string()
                };
                Ok(ChatResponse {
                    content,
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        prompt_tokens: 10,
                        completion_tokens: 10,
                    },
                })
            })
        }
    }

    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws_skill_self_repair");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("report.md"), "# Report\n\nNội dung báo cáo đầy đủ số liệu.\n").unwrap();

    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
    let cfg = AppConfig::default();
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(5),
        40,
    ));
    let llm = Arc::new(SelfRepairImproverLlm {
        improver_calls: AtomicUsize::new(0),
        saw_guard_feedback: AtomicBool::new(false),
    });
    let orch = SwarmOrchestrator::new(storage, knowledge, mcp, llm.clone(), paths, &cfg);

    let run = orch
        .create_run(CreateSwarmRequest {
            prompt: "Test skill improver self-repair".to_string(),
            input_path: None,
            workspace: ws.to_string_lossy().to_string(),
            max_rework_rounds: 0,
            skill_hints: Vec::new(),
            auto_apply_skill_improvements: false,
        })
        .unwrap();
    let detail = orch.execute_run(&run.id, &[], false).await.unwrap();
    assert_eq!(llm.improver_calls.load(Ordering::SeqCst), 2);
    assert!(
        llm.saw_guard_feedback.load(Ordering::SeqCst),
        "second skill-improver turn must receive BodyTooLong violation feedback"
    );
    assert_eq!(detail.proposals.len(), 1);
    assert_eq!(detail.proposals[0].title, "Condensed valid skill proposal");
    assert_eq!(detail.proposals[0].skill_name, "repaired-skill");
}
