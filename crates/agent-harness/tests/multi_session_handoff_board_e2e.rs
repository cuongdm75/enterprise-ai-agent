use std::fs;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use agent_harness::context::static_prompt_prefix_hash;
use agent_harness::swarm::{CreateSwarmRequest, SwarmEventSink, SwarmOrchestrator};
use agent_knowledge::KnowledgeStore;
use agent_llm::{ChatRequest, ChatResponse, LlmProvider, ScriptedProvider, TokenUsage};
use agent_mcp::McpSupervisor;
use agent_storage::Storage;
use agent_types::{
    AppConfig, DataPaths, SessionHandoffPacket, SwarmAgentRole, SwarmBoardFilter,
    SwarmMessageKind, SwarmStatus, ToolCall,
};
use async_trait::async_trait;
use serde_json::json;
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

fn setup_swarm_with_config(
    tmp: &TempDir,
    llm: Arc<dyn LlmProvider>,
    cfg: AppConfig,
) -> (SwarmOrchestrator, Storage, DataPaths, Arc<RecordingSink>) {
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(10),
        40,
    ));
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
async fn multi_session_followup_injects_session_handoff_and_emits_layered_messages() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws_sessions");
    fs::create_dir_all(&ws).unwrap();

    let llm = Arc::new(ScriptedProvider::new(Vec::new()));
    let (orch, storage, paths, _sink) = setup_swarm_with_config(&tmp, llm, AppConfig::default());

    // Session 1
    let req1 = CreateSwarmRequest {
        prompt: "Lập báo cáo tổng hợp chi phí quý 3 và đề xuất tối ưu".to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 1,
        skill_hints: Vec::new(),
        auto_apply_skill_improvements: false,
    };
    let run1 = orch.create_run(req1.clone()).unwrap();
    let detail1 = orch
        .execute_run(&run1.id, &req1.skill_hints, false)
        .await
        .unwrap();
    assert_eq!(detail1.run.status, SwarmStatus::Completed);

    // Collect Session 1 verified artifact paths from disk
    let s1_artifacts: Vec<String> = detail1
        .agents
        .iter()
        .filter(|a| a.role == SwarmAgentRole::Subagent)
        .flat_map(|a| a.artifacts.iter().cloned())
        .filter(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() > 0))
        .collect();
    assert!(!s1_artifacts.is_empty(), "Session 1 must produce non-empty artifacts");

    // Verify Session 1 persisted final SessionHandoffPacket checkpoint & externalized state
    let cp1 = storage
        .get_latest_task_checkpoint(&run1.job_id)
        .unwrap()
        .expect("expected final task checkpoint after Session 1");
    let pkt1_val = cp1
        .parse_handoff_state()
        .unwrap()
        .expect("expected handoff_state JSON");
    let pkt1: SessionHandoffPacket = serde_json::from_value(pkt1_val).unwrap();
    assert_eq!(pkt1.swarm_id, run1.id);
    assert_eq!(pkt1.session_turn, 1);
    assert!(!pkt1.verified_artifacts.is_empty());

    let ext_state =
        agent_harness::handoff::ExternalizedStateArtifact::load_from_scratch(
            &paths.scratch_dir,
            &run1.job_id,
        )
        .expect("expected state_artifact.json persisted at Session 1 completion");
    assert!(!ext_state.saved_files.is_empty());

    // Session 1 board messages include wave Checkpoint, wave Handoff, and session Handoff
    let s1_cp_handoffs = storage
        .list_swarm_messages_by_kinds(
            &run1.id,
            &[SwarmMessageKind::Checkpoint, SwarmMessageKind::Handoff],
        )
        .unwrap();
    assert!(
        s1_cp_handoffs
            .iter()
            .any(|m| m.kind == SwarmMessageKind::Checkpoint
                && m.metadata.as_ref().and_then(|v| v["layer"].as_str()) == Some("wave"))
    );
    assert!(
        s1_cp_handoffs
            .iter()
            .any(|m| m.kind == SwarmMessageKind::Handoff
                && m.metadata.as_ref().and_then(|v| v["layer"].as_str()) == Some("session"))
    );

    // Session 2 follow-up on same job_id
    let req2 = CreateSwarmRequest {
        prompt: "Tiếp tục bổ sung bảng so sánh với kế hoạch năm từ kết quả phiên trước".to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 1,
        skill_hints: Vec::new(),
        auto_apply_skill_improvements: false,
    };
    let run2 = orch.create_followup_run(&run1.job_id, req2.clone()).unwrap();
    assert_ne!(run2.id, run1.id);

    // Direct check of cross-session handoff builder
    let job_before_s2 = storage.get_job(&run1.job_id).unwrap();
    let handoff_ctx = agent_harness::swarm::build_cross_session_handoff_context(
        &storage,
        &paths.scratch_dir,
        &job_before_s2,
        &run2.id,
        &req2.prompt,
    )
    .expect("expected cross-session handoff context for Session 2");
    assert!(handoff_ctx.contains("<session_handoff>"));
    assert!(handoff_ctx.contains("</session_handoff>"));
    assert!(handoff_ctx.chars().count() <= 2_400);
    for art in &s1_artifacts {
        assert!(
            handoff_ctx.contains(art),
            "expected Session 1 verified artifact `{art}` inside handoff context:\n{handoff_ctx}"
        );
    }

    let detail2 = orch
        .execute_run(&run2.id, &req2.skill_hints, false)
        .await
        .unwrap();
    assert_eq!(detail2.run.status, SwarmStatus::Completed);

    // Scripted worker in Session 2 writes ctx.kb_block into its output file; verify <session_handoff> reached it
    let s2_worker_art = detail2
        .agents
        .iter()
        .find(|a| a.role == SwarmAgentRole::Subagent)
        .and_then(|a| a.artifacts.first())
        .expect("Session 2 worker must produce an artifact");
    let s2_body = fs::read_to_string(s2_worker_art).unwrap();
    assert!(
        s2_body.contains("<session_handoff>"),
        "Session 2 worker must receive <session_handoff> in kb_block:\n{s2_body}"
    );
    assert!(s2_body.contains(&s1_artifacts[0]));

    // Session 2 emits multi-layer Checkpoint, Handoff, Plan, Dispatch, Result, Done with sessionTurn=2
    let s2_msgs = storage.list_swarm_messages(&run2.id).unwrap();
    assert!(
        s2_msgs.iter().any(|m| m.kind == SwarmMessageKind::Plan
            && m.metadata.as_ref().and_then(|v| v["layer"].as_str()) == Some("orchestrator")
            && m.metadata.as_ref().and_then(|v| v["sessionTurn"].as_i64()) == Some(2))
    );
    assert!(
        s2_msgs.iter().any(|m| m.kind == SwarmMessageKind::Checkpoint
            && m.metadata.as_ref().and_then(|v| v["layer"].as_str()) == Some("wave")
            && m.metadata.as_ref().and_then(|v| v["sessionTurn"].as_i64()) == Some(2))
    );
    assert!(
        s2_msgs.iter().any(|m| m.kind == SwarmMessageKind::Handoff
            && m.metadata.as_ref().and_then(|v| v["layer"].as_str()) == Some("session")
            && m.metadata.as_ref().and_then(|v| v["sessionTurn"].as_i64()) == Some(2))
    );
    assert!(
        s2_msgs.iter().any(|m| m.kind == SwarmMessageKind::Done
            && m.metadata.as_ref().and_then(|v| v["layer"].as_str()) == Some("session")
            && m.metadata.as_ref().and_then(|v| v["sessionTurn"].as_i64()) == Some(2))
    );
}

#[tokio::test]
async fn multi_round_rework_persists_handoff_checkpoints_and_layered_board_metadata() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws_rework_board");
    fs::create_dir_all(&ws).unwrap();

    let llm = Arc::new(ScriptedProvider::new(Vec::new()));
    let (orch, storage, _paths, _sink) = setup_swarm_with_config(&tmp, llm, AppConfig::default());

    let req = CreateSwarmRequest {
        prompt: "Lập báo cáo tổng hợp chi phí dự án Q4 và kiểm tra đối soát [demo-rework]"
            .to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 2,
        skill_hints: Vec::new(),
        auto_apply_skill_improvements: false,
    };
    let run = orch.create_run(req.clone()).unwrap();
    let detail = orch
        .execute_run(&run.id, &req.skill_hints, false)
        .await
        .unwrap();

    assert_eq!(detail.run.status, SwarmStatus::Completed);
    assert_eq!(detail.run.rework_round, 1);

    // Check Rework messages carry layer, round, waveIndex, subtaskKey
    let rework_msgs: Vec<_> = detail
        .messages
        .iter()
        .filter(|m| m.kind == SwarmMessageKind::Rework)
        .collect();
    assert!(!rework_msgs.is_empty(), "expected at least one Rework message");
    for rm in &rework_msgs {
        let meta = rm.metadata.as_ref().expect("Rework metadata required");
        assert_eq!(meta["layer"], "evaluator");
        assert_eq!(meta["round"], 1);
        assert!(meta["waveIndex"].is_u64());
        assert!(meta["subtaskKey"].is_string());
    }

    // Check Handoff messages exist for orchestrator rework transition, wave, and session layers
    let handoff_msgs: Vec<_> = detail
        .messages
        .iter()
        .filter(|m| m.kind == SwarmMessageKind::Handoff)
        .collect();
    assert!(
        handoff_msgs.iter().any(|m| {
            m.metadata.as_ref().and_then(|v| v["layer"].as_str()) == Some("orchestrator")
                && m.metadata.as_ref().and_then(|v| v["round"].as_i64()) == Some(1)
                && m.metadata.as_ref().and_then(|v| v["checkpointRef"].as_str()).is_some()
        }),
        "expected orchestrator rework Handoff with checkpointRef"
    );
    assert!(
        handoff_msgs.iter().any(|m| {
            m.metadata.as_ref().and_then(|v| v["layer"].as_str()) == Some("wave")
                && m.metadata.as_ref().and_then(|v| v["round"].as_i64()) == Some(1)
                && m.metadata.as_ref().and_then(|v| v["waveIndex"].as_u64()).is_some()
        }),
        "expected wave Handoff for rework round 1"
    );

    // Check Checkpoint messages exist for round 0 and round 1 waves
    let cp_msgs: Vec<_> = detail
        .messages
        .iter()
        .filter(|m| m.kind == SwarmMessageKind::Checkpoint)
        .collect();
    assert!(cp_msgs.iter().any(|m| {
        m.metadata.as_ref().and_then(|v| v["layer"].as_str()) == Some("wave")
            && m.metadata.as_ref().and_then(|v| v["round"].as_i64()) == Some(0)
            && m.metadata.as_ref().and_then(|v| v["waveIndex"].as_u64()) == Some(0)
    }));
    assert!(cp_msgs.iter().any(|m| {
        m.metadata.as_ref().and_then(|v| v["layer"].as_str()) == Some("wave")
            && m.metadata.as_ref().and_then(|v| v["round"].as_i64()) == Some(1)
            && m.metadata.as_ref().and_then(|v| v["waveIndex"].as_u64()) == Some(0)
    }));

    // Verify task_checkpoints table contains SessionHandoffPacket entries
    let cps = storage.list_task_checkpoints(&run.job_id).unwrap();
    assert!(
        cps.len() >= 2,
        "expected rework + final SessionHandoffPacket checkpoints, got {}",
        cps.len()
    );
    let rework_cp = cps
        .iter()
        .find(|c| c.status == "reworking")
        .expect("expected reworking checkpoint");
    let pkt: SessionHandoffPacket =
        serde_json::from_value(rework_cp.parse_handoff_state().unwrap().unwrap()).unwrap();
    assert_eq!(pkt.round, 1);
    assert_eq!(pkt.evaluation_score, Some(62));
    assert!(!pkt.unresolved_findings.is_empty());
}

#[tokio::test]
async fn context_compaction_emits_compact_board_event_and_preserves_static_prefix_hash() {
    struct CompactingMockLlm {
        worker_turn: AtomicUsize,
        system_hashes: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl LlmProvider for CompactingMockLlm {
        fn model_name(&self) -> &str {
            "mock-compact-llm"
        }

        async fn chat(&self, req: ChatRequest) -> agent_llm::Result<ChatResponse> {
            let sys = req
                .messages
                .first()
                .map(|m| m.content.as_str())
                .unwrap_or("");
            let usr = req
                .messages
                .iter()
                .rev()
                .find(|m| matches!(m.role, agent_types::MessageRole::User))
                .map(|m| m.content.as_str())
                .unwrap_or("");

            if sys.contains("Swarm Orchestrator Planner") {
                return Ok(ChatResponse {
                    content: json!({
                        "goal": "Verify compaction board event",
                        "analysis": "Single worker writes a large file then summarizes",
                        "selectedSkills": [],
                        "tasks": [{
                            "agentKey": "writer",
                            "name": "Writer",
                            "objective": "Write note.md and summarize",
                            "assignedSkills": [],
                            "servers": ["board"],
                            "dependsOn": [],
                            "expectedOutputs": ["note.md"]
                        }]
                    })
                    .to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        prompt_tokens: 50,
                        completion_tokens: 40,
                    },
                });
            }

            if sys.contains("Swarm Quality Evaluator") {
                return Ok(ChatResponse {
                    content: json!({
                        "approved": true,
                        "score": 97,
                        "summary": "Verified note.md exists and is complete.",
                        "findings": [],
                        "requirementChecks": [{
                            "requirement": "REQ-1 note.md",
                            "met": true,
                            "evidence": "note.md exists and non-empty"
                        }],
                        "quotedEvidence": ["note.md"],
                        "reworkTargets": []
                    })
                    .to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        prompt_tokens: 50,
                        completion_tokens: 30,
                    },
                });
            }

            if sys.contains("Swarm Skill-Improver Agent") {
                return Ok(ChatResponse {
                    content: json!({
                        "skillName": "compact-test",
                        "isNewSkill": false,
                        "title": "No change",
                        "rationale": "Test complete",
                        "diffSummary": "None",
                        "proposedContent": "---\nname: compact-test\ndescription: Test skill\n---\n\n# Compact Test\nKeep outputs concise."
                    })
                    .to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        prompt_tokens: 20,
                        completion_tokens: 20,
                    },
                });
            }

            // Worker turn: capture static prefix hash every turn
            let hash = static_prompt_prefix_hash(sys);
            self.system_hashes.lock().unwrap().push(hash);

            let turn = self.worker_turn.fetch_add(1, Ordering::SeqCst);
            if turn == 0 {
                // Force context growth with a large assistant content + file__write_text call
                return Ok(ChatResponse {
                    content: format!("Writing detailed report: {}", "alpha beta gamma ".repeat(180)),
                    tool_calls: vec![ToolCall {
                        id: Some("w1".to_string()),
                        name: "file__write_text".to_string(),
                        arguments: json!({
                            "path": "note.md",
                            "content": "# Compaction Test\n\nVerified substantive content for E2E test.\n"
                        }),
                    }],
                    usage: TokenUsage {
                        prompt_tokens: 120,
                        completion_tokens: 180,
                    },
                });
            }
            if turn == 1 {
                // Post a board update via board__post_update AND add more tokens to trigger compaction
                return Ok(ChatResponse {
                    content: format!("Posting board update: {}", "delta epsilon zeta ".repeat(180)),
                    tool_calls: vec![ToolCall {
                        id: Some("b1".to_string()),
                        name: "board__post_update".to_string(),
                        arguments: json!({
                            "kind": "progress",
                            "layer": "worker",
                            "summary": "Saved note.md",
                            "subtask_key": "writer",
                            "artifacts": ["note.md"],
                            "next_action": "finish"
                        }),
                    }],
                    usage: TokenUsage {
                        prompt_tokens: 120,
                        completion_tokens: 180,
                    },
                });
            }

            let _ = usr;
            Ok(ChatResponse {
                content: "Hoàn tất ghi note.md và cập nhật tiến độ trên board.".to_string(),
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    prompt_tokens: 60,
                    completion_tokens: 25,
                },
            })
        }
    }

    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws_compact");
    fs::create_dir_all(&ws).unwrap();

    let mut cfg = AppConfig::default();
    // Small window so compaction triggers inside the worker loop (and preserves static prefix hash)
    cfg.harness.context_window_tokens = 1_400;
    cfg.harness.compact_trigger_ratio = 0.65;
    cfg.harness.compact_keep_recent_messages = 2;
    cfg.harness.max_tokens_per_agent = Some(50_000);
    cfg.harness.max_tokens_per_job = Some(100_000);

    let llm = Arc::new(CompactingMockLlm {
        worker_turn: AtomicUsize::new(0),
        system_hashes: Mutex::new(Vec::new()),
    });
    let llm_dyn: Arc<dyn LlmProvider> = llm.clone();
    let (orch, storage, _paths, _sink) = setup_swarm_with_config(&tmp, llm_dyn, cfg);

    let req = CreateSwarmRequest {
        prompt: "Ghi file note.md để kiểm thử compaction".to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 0,
        skill_hints: Vec::new(),
        auto_apply_skill_improvements: false,
    };
    let run = orch.create_run(req.clone()).unwrap();
    let detail = orch
        .execute_run(&run.id, &req.skill_hints, false)
        .await
        .unwrap();
    assert_eq!(detail.run.status, SwarmStatus::Completed);

    // Verify board__post_update persisted a worker Progress message
    let progress_msgs = storage
        .list_swarm_messages_by_kinds(&run.id, &[SwarmMessageKind::Progress])
        .unwrap();
    assert!(
        progress_msgs.iter().any(|m| {
            m.from_agent == "writer"
                && m.content.contains("Saved note.md")
                && m.metadata.as_ref().and_then(|v| v["layer"].as_str()) == Some("worker")
                && m.metadata.as_ref().and_then(|v| v["next_action"].as_str()) == Some("finish")
        }),
        "expected worker Progress message from board__post_update, got {:?}",
        progress_msgs
    );

    // Verify at least one SwarmMessageKind::Compact message was emitted with token metadata
    let compact_msgs = storage
        .list_swarm_messages_by_kinds(&run.id, &[SwarmMessageKind::Compact])
        .unwrap();
    assert!(
        !compact_msgs.is_empty(),
        "expected SwarmMessageKind::Compact event on context compaction"
    );
    let cm_meta = compact_msgs[0].metadata.as_ref().expect("compact metadata");
    assert!(cm_meta["beforeTokens"].is_u64());
    assert!(cm_meta["afterTokens"].is_u64());
    assert!(cm_meta["stageReached"].is_u64());
    assert!(cm_meta["savedTokens"].is_u64());
    assert!(cm_meta["layer"].is_string());

    // Verify static prompt prefix hash stayed identical across all worker turns
    let hashes = llm.system_hashes.lock().unwrap().clone();
    assert!(hashes.len() >= 2, "expected multiple worker turns, got {}", hashes.len());
    let first = &hashes[0];
    assert!(
        hashes.iter().all(|h| h == first),
        "static prompt prefix hash drifted across compaction: {hashes:?}"
    );
}

#[tokio::test]
async fn full_multi_session_three_rework_rounds_compaction_and_board_updates() {
    struct SessionRoundState {
        session: usize,
        round: usize,
        worker_turn: usize,
        s1_hashes: Vec<String>,
        s2_hashes: Vec<String>,
        s2_saw_handoff: bool,
        s2_saw_s1_artifact: bool,
        s1_artifact_path: Option<String>,
        eval_scores_seen: Vec<(usize, usize, i64, bool)>,
    }

    struct FullE2eMockLlm {
        state: Mutex<SessionRoundState>,
    }

    impl FullE2eMockLlm {
        fn new() -> Self {
            Self {
                state: Mutex::new(SessionRoundState {
                    session: 1,
                    round: 0,
                    worker_turn: 0,
                    s1_hashes: Vec::new(),
                    s2_hashes: Vec::new(),
                    s2_saw_handoff: false,
                    s2_saw_s1_artifact: false,
                    s1_artifact_path: None,
                    eval_scores_seen: Vec::new(),
                }),
            }
        }

        fn begin_session(&self, session: usize, s1_artifact_path: Option<String>) {
            let mut st = self.state.lock().unwrap();
            st.session = session;
            st.round = 0;
            st.worker_turn = 0;
            if s1_artifact_path.is_some() {
                st.s1_artifact_path = s1_artifact_path;
            }
        }
    }

    #[async_trait]
    impl LlmProvider for FullE2eMockLlm {
        fn model_name(&self) -> &str {
            "mock-full-e2e-llm"
        }

        async fn chat(&self, req: ChatRequest) -> agent_llm::Result<ChatResponse> {
            let sys = req
                .messages
                .first()
                .map(|m| m.content.as_str())
                .unwrap_or("");
            let all_content = req
                .messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");

            if sys.contains("Swarm Orchestrator Planner") {
                let st = self.state.lock().unwrap();
                let (file_name, goal) = if st.session == 1 {
                    ("report.md", "Produce quarterly report with rework rounds")
                } else {
                    ("followup.md", "Produce Session 2 follow-up comparison")
                };
                return Ok(ChatResponse {
                    content: json!({
                        "goal": goal,
                        "analysis": "Single builder worker emits board updates and triggers compaction",
                        "selectedSkills": [],
                        "tasks": [{
                            "agentKey": "builder",
                            "name": "Builder",
                            "objective": format!("Write {file_name} and post board progress update"),
                            "assignedSkills": [],
                            "servers": ["board"],
                            "dependsOn": [],
                            "expectedOutputs": [file_name]
                        }]
                    })
                    .to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        prompt_tokens: 60,
                        completion_tokens: 45,
                    },
                });
            }

            if sys.contains("Swarm Quality Evaluator") {
                let mut st = self.state.lock().unwrap();
                let session = st.session;
                let round = st.round;
                let (approved, score, findings, rework_feedback, req_file) = if session == 1 {
                    match round {
                        0 => (
                            false,
                            52,
                            vec!["Missing Q1 metrics"],
                            "Add Q1 metrics section to report.md",
                            "report.md",
                        ),
                        1 => (
                            false,
                            68,
                            vec!["Missing Q2 variance table"],
                            "Add Q2 variance analysis to report.md",
                            "report.md",
                        ),
                        2 => (
                            false,
                            84,
                            vec!["Missing executive summary"],
                            "Add executive summary to report.md",
                            "report.md",
                        ),
                        _ => (true, 98, Vec::new(), "", "report.md"),
                    }
                } else {
                    (true, 96, Vec::new(), "", "followup.md")
                };

                st.eval_scores_seen.push((session, round, score, approved));
                if !approved {
                    st.round += 1;
                    st.worker_turn = 0;
                }
                drop(st);

                let rework_targets = if approved {
                    json!([])
                } else {
                    json!([{
                        "agentKey": "builder",
                        "feedback": rework_feedback
                    }])
                };
                let req_checks = if approved {
                    json!([{
                        "requirement": format!("REQ-1 {req_file}"),
                        "met": true,
                        "evidence": format!("{req_file} exists and is complete")
                    }])
                } else {
                    json!([{
                        "requirement": format!("REQ-1 {req_file}"),
                        "met": false,
                        "evidence": findings.join("; ")
                    }])
                };

                return Ok(ChatResponse {
                    content: json!({
                        "approved": approved,
                        "score": score,
                        "summary": if approved {
                            format!("Session {session} round {round} approved with {req_file} verified.")
                        } else {
                            format!("Session {session} round {round} rejected: {}", findings.join("; "))
                        },
                        "findings": findings,
                        "requirementChecks": req_checks,
                        "quotedEvidence": [req_file],
                        "reworkTargets": rework_targets
                    })
                    .to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        prompt_tokens: 55,
                        completion_tokens: 35,
                    },
                });
            }

            if sys.contains("Swarm Skill-Improver Agent") {
                return Ok(ChatResponse {
                    content: json!({
                        "skillName": "multi-session-e2e",
                        "isNewSkill": false,
                        "title": "No change",
                        "rationale": "Verification complete",
                        "diffSummary": "None",
                        "proposedContent": "---\nname: multi-session-e2e\ndescription: Test skill\n---\n\n# Multi-Session E2E\nKeep handoffs concise."
                    })
                    .to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        prompt_tokens: 20,
                        completion_tokens: 20,
                    },
                });
            }

            // Worker turn
            let hash = static_prompt_prefix_hash(sys);
            let (session, round, turn) = {
                let mut st = self.state.lock().unwrap();
                if st.session == 1 {
                    st.s1_hashes.push(hash);
                } else {
                    st.s2_hashes.push(hash);
                    if all_content.contains("<session_handoff>")
                        && all_content.contains("</session_handoff>")
                    {
                        st.s2_saw_handoff = true;
                    }
                    if let Some(ref art) = st.s1_artifact_path {
                        if all_content.contains(art) {
                            st.s2_saw_s1_artifact = true;
                        }
                    }
                }
                let turn = st.worker_turn;
                st.worker_turn += 1;
                (st.session, st.round, turn)
            };

            let target_file = if session == 1 {
                "report.md"
            } else {
                "followup.md"
            };

            if turn == 0 {
                // Force context growth to trigger compaction inside the worker loop
                return Ok(ChatResponse {
                    content: format!(
                        "S{session}R{round} writing {target_file}: {}",
                        "alpha beta gamma ".repeat(180)
                    ),
                    tool_calls: vec![ToolCall {
                        id: Some(format!("w-s{session}-r{round}")),
                        name: "file__write_text".to_string(),
                        arguments: json!({
                            "path": target_file,
                            "content": format!(
                                "# Session {session} Round {round}\n\nVerified artifact body with Q1/Q2/summary details for round {round}.\n"
                            )
                        }),
                    }],
                    usage: TokenUsage {
                        prompt_tokens: 120,
                        completion_tokens: 180,
                    },
                });
            }
            if turn == 1 {
                return Ok(ChatResponse {
                    content: format!(
                        "S{session}R{round} posting board update: {}",
                        "delta epsilon zeta ".repeat(180)
                    ),
                    tool_calls: vec![ToolCall {
                        id: Some(format!("b-s{session}-r{round}")),
                        name: "board__post_update".to_string(),
                        arguments: json!({
                            "kind": "progress",
                            "layer": "worker",
                            "summary": format!("S{session}R{round} updated {target_file}"),
                            "subtask_key": "builder",
                            "artifacts": [target_file],
                            "next_action": format!("evaluate_s{session}_r{round}")
                        }),
                    }],
                    usage: TokenUsage {
                        prompt_tokens: 120,
                        completion_tokens: 180,
                    },
                });
            }

            Ok(ChatResponse {
                content: format!(
                    "Hoàn tất S{session}R{round}: đã ghi {target_file} và gửi cập nhật board."
                ),
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    prompt_tokens: 60,
                    completion_tokens: 25,
                },
            })
        }
    }

    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws_full_e2e");
    fs::create_dir_all(&ws).unwrap();

    let mut cfg = AppConfig::default();
    cfg.harness.context_window_tokens = 1_400;
    cfg.harness.compact_trigger_ratio = 0.65;
    cfg.harness.compact_keep_recent_messages = 2;
    cfg.harness.max_tokens_per_agent = Some(120_000);
    cfg.harness.max_tokens_per_job = Some(240_000);

    let llm = Arc::new(FullE2eMockLlm::new());
    let llm_dyn: Arc<dyn LlmProvider> = llm.clone();
    let (orch, storage, paths, _sink) = setup_swarm_with_config(&tmp, llm_dyn, cfg);

    // ---- Session 1 with 3 consecutive rework rounds ----
    llm.begin_session(1, None);
    let req1 = CreateSwarmRequest {
        prompt: "Lập báo cáo tổng hợp quý kèm vòng rework kiểm soát chất lượng".to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 3,
        skill_hints: Vec::new(),
        auto_apply_skill_improvements: false,
    };
    let run1 = orch.create_run(req1.clone()).unwrap();
    let detail1 = orch
        .execute_run(&run1.id, &req1.skill_hints, false)
        .await
        .unwrap();

    assert_eq!(detail1.run.status, SwarmStatus::Completed);
    assert_eq!(detail1.run.rework_round, 3);
    assert_eq!(detail1.run.evaluation_score, Some(98));

    // Verify all 4 evaluator rounds ran in Session 1 (0,1,2 rejected; 3 approved)
    {
        let st = llm.state.lock().unwrap();
        let s1_evals: Vec<_> = st
            .eval_scores_seen
            .iter()
            .filter(|(s, ..)| *s == 1)
            .cloned()
            .collect();
        assert_eq!(
            s1_evals,
            vec![
                (1, 0, 52, false),
                (1, 1, 68, false),
                (1, 2, 84, false),
                (1, 3, 98, true),
            ]
        );
        // Static prefix hash stayed invariant across all Session 1 worker turns
        assert!(
            st.s1_hashes.len() >= 8,
            "expected >= 8 worker turns across 4 rounds, got {}",
            st.s1_hashes.len()
        );
        let first_s1_hash = &st.s1_hashes[0];
        assert!(
            st.s1_hashes.iter().all(|h| h == first_s1_hash),
            "Session 1 static prompt prefix hash drifted: {:?}",
            st.s1_hashes
        );
    }

    // Collect Session 1 verified artifact paths from disk
    let s1_artifacts: Vec<String> = detail1
        .agents
        .iter()
        .filter(|a| a.role == SwarmAgentRole::Subagent)
        .flat_map(|a| a.artifacts.iter().cloned())
        .filter(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() > 0))
        .collect();
    assert!(!s1_artifacts.is_empty(), "Session 1 must produce non-empty report.md");

    // Verify Session 1 rework messages for rounds 1, 2, 3
    let s1_rework_msgs = storage
        .list_swarm_messages_by_kinds(&run1.id, &[SwarmMessageKind::Rework])
        .unwrap();
    for expected_round in [1_i64, 2, 3] {
        assert!(
            s1_rework_msgs.iter().any(|m| {
                m.metadata.as_ref().and_then(|v| v["layer"].as_str()) == Some("evaluator")
                    && m.metadata.as_ref().and_then(|v| v["round"].as_i64()) == Some(expected_round)
            }),
            "expected evaluator Rework message for round {expected_round}"
        );
    }

    // Verify Session 1 worker progress messages posted via board__post_update across all 4 rounds
    let s1_progress = storage
        .list_swarm_messages_by_kinds(&run1.id, &[SwarmMessageKind::Progress])
        .unwrap();
    for expected_round in 0..=3 {
        let marker = format!("S1R{expected_round} updated report.md");
        assert!(
            s1_progress.iter().any(|m| {
                m.from_agent == "builder"
                    && m.content.contains(&marker)
                    && m.metadata.as_ref().and_then(|v| v["layer"].as_str()) == Some("worker")
                    && m.metadata.as_ref().and_then(|v| v["round"].as_i64())
                        == Some(expected_round as i64)
            }),
            "expected worker Progress message `{marker}` for round {expected_round}, got {:?}",
            s1_progress
        );
    }

    // Verify compaction triggered and emitted token stats
    let s1_compacts = storage
        .list_swarm_messages_by_kinds(&run1.id, &[SwarmMessageKind::Compact])
        .unwrap();
    assert!(
        !s1_compacts.is_empty(),
        "expected SwarmMessageKind::Compact events in Session 1"
    );
    for cm in &s1_compacts {
        let meta = cm.metadata.as_ref().expect("compact metadata required");
        assert!(meta["beforeTokens"].is_u64());
        assert!(meta["afterTokens"].is_u64());
        assert!(meta["stageReached"].is_u64());
        assert!(meta["savedTokens"].is_u64());
        assert!(meta["layer"].is_string());
    }

    // Verify task_checkpoints contains 3 reworking checkpoints + final completed checkpoint
    let s1_cps = storage.list_task_checkpoints(&run1.job_id).unwrap();
    let reworking_rounds: Vec<i64> = s1_cps
        .iter()
        .filter(|c| c.status == "reworking")
        .map(|c| {
            let pkt: SessionHandoffPacket =
                serde_json::from_value(c.parse_handoff_state().unwrap().unwrap()).unwrap();
            pkt.round
        })
        .collect();
    for expected_round in [1_i64, 2, 3] {
        assert!(
            reworking_rounds.contains(&expected_round),
            "expected reworking checkpoint for round {expected_round}, got {reworking_rounds:?}"
        );
    }
    let final_s1_cp = storage
        .get_latest_task_checkpoint(&run1.job_id)
        .unwrap()
        .expect("expected final checkpoint after Session 1");
    let final_s1_pkt: SessionHandoffPacket =
        serde_json::from_value(final_s1_cp.parse_handoff_state().unwrap().unwrap()).unwrap();
    assert_eq!(final_s1_pkt.swarm_id, run1.id);
    assert_eq!(final_s1_pkt.session_turn, 1);
    assert_eq!(final_s1_pkt.round, 3);
    assert!(!final_s1_pkt.verified_artifacts.is_empty());

    // ---- Session 2 follow-up on the same job_id ----
    let req2 = CreateSwarmRequest {
        prompt: "Tiếp tục bổ sung bảng so sánh followup dựa trên báo cáo phiên 1".to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 1,
        skill_hints: Vec::new(),
        auto_apply_skill_improvements: false,
    };
    let run2 = orch.create_followup_run(&run1.job_id, req2.clone()).unwrap();
    assert_ne!(run2.id, run1.id);
    assert_eq!(run2.job_id, run1.job_id);

    let job_before_s2 = storage.get_job(&run1.job_id).unwrap();
    let handoff_ctx = agent_harness::swarm::build_cross_session_handoff_context(
        &storage,
        &paths.scratch_dir,
        &job_before_s2,
        &run2.id,
        &req2.prompt,
    )
    .expect("expected cross-session handoff context for Session 2");
    assert!(handoff_ctx.contains("<session_handoff>"));
    assert!(handoff_ctx.contains("</session_handoff>"));
    assert!(handoff_ctx.contains(&s1_artifacts[0]));

    llm.begin_session(2, Some(s1_artifacts[0].clone()));
    let detail2 = orch
        .execute_run(&run2.id, &req2.skill_hints, false)
        .await
        .unwrap();
    assert_eq!(detail2.run.status, SwarmStatus::Completed);
    assert_eq!(detail2.run.evaluation_score, Some(96));

    // Verify Session 2 worker received <session_handoff> and Session 1's verified artifact path
    {
        let st = llm.state.lock().unwrap();
        assert!(
            st.s2_saw_handoff,
            "Session 2 worker must receive <session_handoff>...</session_handoff>"
        );
        assert!(
            st.s2_saw_s1_artifact,
            "Session 2 worker must see Session 1 verified artifact path `{}`",
            s1_artifacts[0]
        );
        assert!(
            st.s2_hashes.len() >= 2,
            "expected >= 2 worker turns in Session 2, got {}",
            st.s2_hashes.len()
        );
        let first_s2_hash = &st.s2_hashes[0];
        assert!(
            st.s2_hashes.iter().all(|h| h == first_s2_hash),
            "Session 2 static prompt prefix hash drifted: {:?}",
            st.s2_hashes
        );
    }

    // Verify Session 2 emitted sessionTurn=2 layered messages & worker board__post_update
    let s2_msgs = storage.list_swarm_messages(&run2.id).unwrap();
    assert!(
        s2_msgs.iter().any(|m| m.kind == SwarmMessageKind::Plan
            && m.metadata.as_ref().and_then(|v| v["layer"].as_str()) == Some("orchestrator")
            && m.metadata.as_ref().and_then(|v| v["sessionTurn"].as_i64()) == Some(2))
    );
    assert!(
        s2_msgs.iter().any(|m| m.kind == SwarmMessageKind::Checkpoint
            && m.metadata.as_ref().and_then(|v| v["layer"].as_str()) == Some("wave")
            && m.metadata.as_ref().and_then(|v| v["sessionTurn"].as_i64()) == Some(2))
    );
    assert!(
        s2_msgs.iter().any(|m| m.kind == SwarmMessageKind::Handoff
            && m.metadata.as_ref().and_then(|v| v["layer"].as_str()) == Some("session")
            && m.metadata.as_ref().and_then(|v| v["sessionTurn"].as_i64()) == Some(2))
    );
    assert!(
        s2_msgs.iter().any(|m| m.kind == SwarmMessageKind::Done
            && m.metadata.as_ref().and_then(|v| v["layer"].as_str()) == Some("session")
            && m.metadata.as_ref().and_then(|v| v["sessionTurn"].as_i64()) == Some(2))
    );
    assert!(
        s2_msgs.iter().any(|m| m.kind == SwarmMessageKind::Progress
            && m.from_agent == "builder"
            && m.content.contains("S2R0 updated followup.md")
            && m.metadata.as_ref().and_then(|v| v["layer"].as_str()) == Some("worker")),
        "expected Session 2 worker board__post_update Progress message"
    );

    // Assert storage.list_swarm_messages_filtered by layer, kind, round, and limit on Session 1 & 2
    let rework_r2 = storage
        .list_swarm_messages_filtered(
            &run1.id,
            &SwarmBoardFilter {
                layer: Some("evaluator".to_string()),
                kind: Some(SwarmMessageKind::Rework),
                round: Some(2),
                limit: None,
            },
        )
        .unwrap();
    assert!(!rework_r2.is_empty(), "expected filtered evaluator Rework round 2 messages");
    assert!(rework_r2.iter().all(|m| {
        m.kind == SwarmMessageKind::Rework
            && m.metadata.as_ref().and_then(|v| v["layer"].as_str()) == Some("evaluator")
            && m.metadata.as_ref().and_then(|v| v["round"].as_i64()) == Some(2)
    }));

    let worker_progress_all = storage
        .list_swarm_messages_filtered(
            &run1.id,
            &SwarmBoardFilter {
                layer: Some("WORKER".to_string()), // verify case-insensitive layer match
                kind: Some(SwarmMessageKind::Progress),
                round: None,
                limit: None,
            },
        )
        .unwrap();
    assert!(
        worker_progress_all.len() >= 4,
        "expected >= 4 worker Progress messages across 4 rounds, got {}",
        worker_progress_all.len()
    );
    assert!(worker_progress_all.iter().all(|m| {
        m.kind == SwarmMessageKind::Progress
            && m.metadata.as_ref().and_then(|v| v["layer"].as_str()) == Some("worker")
    }));

    let worker_progress_r1 = storage
        .list_swarm_messages_filtered(
            &run1.id,
            &SwarmBoardFilter {
                layer: Some("worker".to_string()),
                kind: Some(SwarmMessageKind::Progress),
                round: Some(1),
                limit: None,
            },
        )
        .unwrap();
    assert!(
        worker_progress_r1
            .iter()
            .any(|m| m.content.contains("S1R1 updated report.md")),
        "expected S1R1 worker Progress message when filtering round=1"
    );
    assert!(worker_progress_r1.iter().all(|m| {
        m.metadata.as_ref().and_then(|v| v["round"].as_i64()) == Some(1)
    }));

    let limited_progress = storage
        .list_swarm_messages_filtered(
            &run1.id,
            &SwarmBoardFilter {
                layer: Some("worker".to_string()),
                kind: Some(SwarmMessageKind::Progress),
                round: None,
                limit: Some(2),
            },
        )
        .unwrap();
    assert_eq!(limited_progress.len(), 2, "expected limit=2 to return 2 messages");
    assert!(
        limited_progress[0].id < limited_progress[1].id,
        "limited messages must be returned in ascending id order"
    );
    let expected_tail_ids: Vec<i64> = worker_progress_all
        .iter()
        .rev()
        .take(2)
        .rev()
        .map(|m| m.id)
        .collect();
    let actual_tail_ids: Vec<i64> = limited_progress.iter().map(|m| m.id).collect();
    assert_eq!(
        actual_tail_ids, expected_tail_ids,
        "limit=2 must return the 2 most recent matching messages"
    );

    let s1_compacts_filtered = storage
        .list_swarm_messages_filtered(
            &run1.id,
            &SwarmBoardFilter {
                layer: None,
                kind: Some(SwarmMessageKind::Compact),
                round: None,
                limit: None,
            },
        )
        .unwrap();
    assert_eq!(
        s1_compacts_filtered.len(),
        s1_compacts.len(),
        "filtered Compact count should match by_kinds query"
    );

    let s2_session_layer = storage
        .list_swarm_messages_filtered(
            &run2.id,
            &SwarmBoardFilter {
                layer: Some("session".to_string()),
                kind: None,
                round: None,
                limit: None,
            },
        )
        .unwrap();
    assert!(
        s2_session_layer
            .iter()
            .any(|m| m.kind == SwarmMessageKind::Handoff
                && m.metadata.as_ref().and_then(|v| v["sessionTurn"].as_i64()) == Some(2))
    );
    assert!(
        s2_session_layer
            .iter()
            .any(|m| m.kind == SwarmMessageKind::Done
                && m.metadata.as_ref().and_then(|v| v["sessionTurn"].as_i64()) == Some(2))
    );
}
