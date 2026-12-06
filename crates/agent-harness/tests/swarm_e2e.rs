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
    assert_eq!(detail.run.evaluation_score, Some(94));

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
    assert!(eval_msgs[1].content.contains("94/100"));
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

    // Apply via SkillStore::apply_proposal_markdown -> updates SKILL.md on disk & bumps patch version
    let updated = skill_store
        .apply_proposal_markdown(&prop.skill_name, &prop.proposed_content)
        .unwrap();
    assert_eq!(updated.frontmatter.version, "1.0.1");
    let on_disk = fs::read_to_string(&updated.file_path).unwrap();
    assert!(on_disk.contains("version: 1.0.1"));
    assert!(on_disk.contains("Checklist Kiểm chứng"));

    // Second run with auto_apply = true -> automatically applies and bumps 1.0.1 -> 1.0.2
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
    assert_eq!(detail2.proposals[0].status, "applied");
    let after_auto = skill_store.get_skill("quote-budget-report").unwrap();
    assert_eq!(after_auto.frontmatter.version, "1.0.2");

    let stored_proposals = storage.list_skill_proposals(Some(&run2.id)).unwrap();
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
