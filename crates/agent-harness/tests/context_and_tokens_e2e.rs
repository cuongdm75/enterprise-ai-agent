use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_harness::policy::PolicyEngine;
use agent_harness::swarm::{CreateSwarmRequest, SwarmOrchestrator};
use agent_harness::{CreateJobRequest, Harness, builtin};
use agent_knowledge::KnowledgeStore;
use agent_llm::{ChatRequest, ChatResponse, LlmProvider, TokenUsage};
use agent_mcp::McpSupervisor;
use agent_storage::Storage;
use agent_types::{
    AppConfig, DataPaths, JobStatus, SwarmAgentRole, SwarmAgentStatus, SwarmMessageKind,
    SwarmStatus, ToolCall,
};
use serde_json::{Value, json};
use tempfile::TempDir;

struct HarnessSequenceLlm {
    model: String,
    responses: Mutex<Vec<ChatResponse>>,
    requests: Mutex<Vec<ChatRequest>>,
}

impl HarnessSequenceLlm {
    fn new(model: &str, responses: Vec<ChatResponse>) -> Self {
        Self {
            model: model.to_string(),
            responses: Mutex::new(responses),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn captured_requests(&self) -> Vec<ChatRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl LlmProvider for HarnessSequenceLlm {
    fn chat<'life0, 'async_trait>(
        &'life0 self,
        req: ChatRequest,
    ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.requests.lock().unwrap().push(req);
        let next = {
            let mut guard = self.responses.lock().unwrap();
            if guard.is_empty() {
                None
            } else {
                Some(guard.remove(0))
            }
        };
        Box::pin(async move { next.ok_or(agent_llm::LlmError::ScriptExhausted) })
    }

    fn model_name(&self) -> &str {
        &self.model
    }
}

struct MockSwarmLlm {
    model: String,
    large_file_path: String,
    fail_analyst_turn1: bool,
    worker_turns: Mutex<HashMap<String, usize>>,
    observed_worker_tools: Mutex<Vec<Vec<String>>>,
}

impl MockSwarmLlm {
    fn new(large_file_path: String, fail_analyst_turn1: bool) -> Self {
        Self {
            model: "mock-gpt-4o".to_string(),
            large_file_path,
            fail_analyst_turn1,
            worker_turns: Mutex::new(HashMap::new()),
            observed_worker_tools: Mutex::new(Vec::new()),
        }
    }

    fn worker_tools_history(&self) -> Vec<Vec<String>> {
        self.observed_worker_tools.lock().unwrap().clone()
    }
}

impl LlmProvider for MockSwarmLlm {
    fn chat<'life0, 'async_trait>(
        &'life0 self,
        req: ChatRequest,
    ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        let sys_text = req
            .messages
            .first()
            .map(|m| m.content.as_str())
            .unwrap_or("");
        let user_text = req
            .messages
            .get(1)
            .map(|m| m.content.as_str())
            .unwrap_or("");

        let resp = if sys_text.contains("Swarm Orchestrator Planner") {
            let plan_json = json!({
                "goal": "Analyze large Vietnamese input and draft report",
                "analysis": "Two-stage DAG with analyst then writer",
                "selectedSkills": [],
                "tasks": [
                    {
                        "agentKey": "analyst",
                        "name": "Analyst",
                        "objective": "Inspect and read large input file",
                        "assignedSkills": [],
                        "servers": [],
                        "dependsOn": [],
                        "expectedOutputs": []
                    },
                    {
                        "agentKey": "writer",
                        "name": "Writer",
                        "objective": "Draft concise executive summary",
                        "assignedSkills": [],
                        "servers": [],
                        "dependsOn": ["analyst"],
                        "expectedOutputs": []
                    }
                ]
            })
            .to_string();
            ChatResponse {
                content: plan_json,
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    prompt_tokens: 110,
                    completion_tokens: 40,
                },
            }
        } else if sys_text.contains("Swarm Quality Evaluator") {
            let eval_json = json!({
                "approved": true,
                "score": 95,
                "summary": "All outputs verified",
                "findings": [],
                "reworkTargets": []
            })
            .to_string();
            ChatResponse {
                content: eval_json,
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    prompt_tokens: 130,
                    completion_tokens: 35,
                },
            }
        } else if sys_text.contains("Swarm Skill-Improver Agent") {
            ChatResponse {
                content: "no valid json -> deterministic fallback".to_string(),
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    prompt_tokens: 140,
                    completion_tokens: 60,
                },
            }
        } else if user_text.contains("(`analyst`)") {
            let turn = {
                let mut map = self.worker_turns.lock().unwrap();
                let entry = map.entry("analyst".to_string()).or_insert(0);
                let cur = *entry;
                *entry += 1;
                cur
            };
            let tool_names: Vec<String> = req.tools.iter().map(|t| t.name.clone()).collect();
            self.observed_worker_tools.lock().unwrap().push(tool_names);

            if self.fail_analyst_turn1 {
                if turn == 0 {
                    ChatResponse {
                        content: "Inspecting file before failure".to_string(),
                        tool_calls: vec![ToolCall {
                            id: Some("call_fail_0".to_string()),
                            name: "file__inspect".to_string(),
                            arguments: json!({ "path": self.large_file_path }),
                        }],
                        usage: TokenUsage {
                            prompt_tokens: 210,
                            completion_tokens: 55,
                        },
                    }
                } else {
                    return Box::pin(async move {
                        Err(agent_llm::LlmError::Api {
                            status: 500,
                            body: "simulated turn 1 failure".to_string(),
                        })
                    });
                }
            } else {
                match turn {
                    0 => ChatResponse {
                        content: format!(
                            "Reading large file chunk 0. {}",
                            "Chi tiết phân tích dữ liệu tài chính và nhân sự. ".repeat(20)
                        ),
                        tool_calls: vec![ToolCall {
                            id: Some("a_c0".to_string()),
                            name: "file__read_chunk".to_string(),
                            arguments: json!({
                                "path": self.large_file_path,
                                "offset": 0,
                                "max_bytes": 2048
                            }),
                        }],
                        usage: TokenUsage {
                            prompt_tokens: 200,
                            completion_tokens: 70,
                        },
                    },
                    1 => ChatResponse {
                        content: format!(
                            "Reading offloaded scratch chunk. {}",
                            "Đối chiếu số liệu từ tệp scratch đã tách. ".repeat(20)
                        ),
                        tool_calls: vec![ToolCall {
                            id: Some("a_c1".to_string()),
                            name: "scratch__read_chunk".to_string(),
                            arguments: json!({
                                "path": "worker_analyst_t0_c0.txt",
                                "offset": 0,
                                "max_bytes": 400
                            }),
                        }],
                        usage: TokenUsage {
                            prompt_tokens: 250,
                            completion_tokens: 50,
                        },
                    },
                    _ => ChatResponse {
                        content: "Analyst completed chunked inspection and scratch verification."
                            .to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage {
                            prompt_tokens: 180,
                            completion_tokens: 30,
                        },
                    },
                }
            }
        } else {
            ChatResponse {
                content: "Writer synthesized upstream analyst findings.".to_string(),
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    prompt_tokens: 150,
                    completion_tokens: 45,
                },
            }
        };

        Box::pin(async move { Ok(resp) })
    }

    fn model_name(&self) -> &str {
        &self.model
    }
}

#[test]
fn large_file_inspect_and_sequential_chunk_read() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&outside).unwrap();

    // Build > 200 KB UTF-8 Vietnamese + ASCII content
    let mut original = String::new();
    let mut line_no = 1usize;
    while original.len() < 210 * 1024 {
        original.push_str(&format!(
            "Dòng {line_no:05}: Báo cáo tài chính quý IV — Tổng doanh thu đạt 125.450.000 VNĐ (ASCII item #{line_no}).\n"
        ));
        line_no += 1;
    }
    assert!(original.len() > 200 * 1024);

    let big_file = ws.join("large_vietnamese_report.txt");
    fs::write(&big_file, &original).unwrap();
    let outside_file = outside.join("secret.txt");
    fs::write(&outside_file, "outside secret").unwrap();

    // 1. file__inspect
    let inspect_raw = builtin::execute_file_tool(
        "file__inspect",
        &json!({ "path": big_file.to_string_lossy() }),
        16384,
    )
    .unwrap();
    let inspect_val: Value = serde_json::from_str(&inspect_raw).unwrap();
    assert_eq!(inspect_val["is_binary"], false);
    assert_eq!(inspect_val["size_bytes"].as_u64().unwrap(), original.len() as u64);
    assert_eq!(inspect_val["lines_exact"], true);
    assert!(
        inspect_val["preview"]
            .as_str()
            .unwrap()
            .contains("Báo cáo tài chính quý IV")
    );

    // 2. Sequential byte-offset file__read_chunk -> exact reconstruction
    let mut reconstructed_bytes = String::new();
    let mut offset = 0u64;
    let mut chunk_count = 0usize;
    loop {
        let chunk_raw = builtin::execute_file_tool(
            "file__read_chunk",
            &json!({
                "path": big_file.to_string_lossy(),
                "offset": offset,
                "max_bytes": 16384
            }),
            16384,
        )
        .unwrap();
        let chunk: Value = serde_json::from_str(&chunk_raw).unwrap();
        reconstructed_bytes.push_str(chunk["content"].as_str().unwrap());
        chunk_count += 1;
        if chunk["eof"].as_bool().unwrap() {
            assert_eq!(chunk["next_offset"].as_u64().unwrap(), original.len() as u64);
            break;
        }
        let next = chunk["next_offset"].as_u64().unwrap();
        assert!(next > offset, "offset must advance on multi-byte UTF-8");
        offset = next;
    }
    assert!(chunk_count > 10);
    assert_eq!(reconstructed_bytes, original);

    // 3. Sequential line-range file__read_chunk -> exact reconstruction
    let mut reconstructed_lines = String::new();
    let mut start_line = 1u64;
    loop {
        let chunk_raw = builtin::execute_file_tool(
            "file__read_chunk",
            &json!({
                "path": big_file.to_string_lossy(),
                "start_line": start_line,
                "max_lines": 250
            }),
            16384,
        )
        .unwrap();
        let chunk: Value = serde_json::from_str(&chunk_raw).unwrap();
        reconstructed_lines.push_str(chunk["content"].as_str().unwrap());
        if chunk["eof"].as_bool().unwrap() {
            break;
        }
        start_line = chunk["next_line"].as_u64().unwrap();
    }
    assert_eq!(reconstructed_lines, original);

    // 4. Sandbox denial outside workspace
    let policy = PolicyEngine::new(BTreeMap::new(), BTreeMap::new());
    let inspect_denied = policy.evaluate(
        "file__inspect",
        &json!({ "path": outside_file.to_string_lossy() }),
        &ws,
        None,
        false,
    );
    assert!(inspect_denied.is_err());

    let read_denied = policy.evaluate(
        "file__read_chunk",
        &json!({ "path": outside_file.to_string_lossy(), "offset": 0, "max_bytes": 512 }),
        &ws,
        None,
        false,
    );
    assert!(read_denied.is_err());
}

#[tokio::test]
async fn harness_auto_compaction_and_offload_e2e() {
    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let large_doc = ws.join("large_input.txt");
    let body = "Dữ liệu hợp đồng và bảng kê chi tiết thiết bị văn phòng. ".repeat(120);
    fs::write(&large_doc, &body).unwrap();

    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let kb = KnowledgeStore::new(storage.clone()).unwrap();
    let mcp = Arc::new(McpSupervisor::new(
        BTreeMap::new(),
        Duration::from_secs(5),
        40,
    ));

    let mut cfg = AppConfig::default();
    cfg.harness.context_window_tokens = 1400;
    cfg.harness.compact_trigger_ratio = 0.50;
    cfg.harness.compact_keep_recent_messages = 2;
    cfg.harness.max_tool_result_bytes = 512;
    cfg.harness.max_file_chunk_bytes = 4096;

    let llm = Arc::new(HarnessSequenceLlm::new(
        "mock-gpt-4o",
        vec![
            ChatResponse {
                content: format!(
                    "Step 1: read large chunk. {}",
                    "Phân tích sơ bộ dữ liệu đầu vào. ".repeat(25)
                ),
                tool_calls: vec![ToolCall {
                    id: Some("h1".to_string()),
                    name: "file__read_chunk".to_string(),
                    arguments: json!({
                        "path": large_doc.to_string_lossy(),
                        "offset": 0,
                        "max_bytes": 2048
                    }),
                }],
                usage: TokenUsage {
                    prompt_tokens: 310,
                    completion_tokens: 45,
                },
            },
            ChatResponse {
                content: format!(
                    "Step 2: read offloaded scratch chunk. {}",
                    "Đọc tiếp phần dữ liệu từ scratch. ".repeat(25)
                ),
                tool_calls: vec![ToolCall {
                    id: Some("h2".to_string()),
                    name: "scratch__read_chunk".to_string(),
                    arguments: json!({
                        "path": "step_1.txt",
                        "offset": 0,
                        "max_bytes": 400
                    }),
                }],
                usage: TokenUsage {
                    prompt_tokens: 420,
                    completion_tokens: 55,
                },
            },
            ChatResponse {
                content: "Hoàn thành đọc và tổng hợp dữ liệu lớn.".to_string(),
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    prompt_tokens: 280,
                    completion_tokens: 30,
                },
            },
        ],
    ));

    let harness = Harness::new(storage.clone(), kb, mcp, llm.clone(), paths.clone(), &cfg);
    let job = harness
        .create_job(CreateJobRequest {
            title: "Auto compaction & offload".to_string(),
            source: "test".to_string(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: Vec::new(),
            user_prompt: "Đọc tệp large_input.txt và tóm tắt.".to_string(),
        })
        .unwrap();

    let done = harness.run_job(&job.id, None).await.unwrap();
    assert_eq!(done.status, JobStatus::Completed);

    // Scratch file from step 1 offload exists and was read via scratch__read_chunk
    let scratch_file = paths.scratch_dir.join(&job.id).join("step_1.txt");
    assert!(scratch_file.exists(), "expected offloaded step_1.txt");

    let steps = storage.list_steps(&job.id).unwrap();
    assert!(
        steps
            .iter()
            .any(|s| s.tool_name.as_deref() == Some("scratch__read_chunk") && s.status == "ok")
    );

    // Trace file contains context_compacted event
    let trace_path = paths.traces_dir.join(format!("{}.jsonl", job.id));
    let trace_text = fs::read_to_string(&trace_path).unwrap();
    assert!(
        trace_text.contains("\"event\":\"context_compacted\""),
        "expected context_compacted trace event in {trace_text}"
    );

    // Exact token accounting persisted on Job
    assert_eq!(done.token_in, 310 + 420 + 280);
    assert_eq!(done.token_out, 45 + 55 + 30);

    let reqs = llm.captured_requests();
    assert_eq!(reqs.len(), 3);
    assert!(
        reqs[1]
            .tools
            .iter()
            .any(|t| t.name == "scratch__read_chunk"),
        "scratch__read_chunk must be exposed after offload/compaction"
    );
}

#[tokio::test]
async fn swarm_worker_offload_compaction_and_exact_agent_tokens_e2e() {
    // -------------------------------------------------------------------------
    // Part A: Compaction + Offload + Zero Double-Counting across SwarmOrchestrator
    // -------------------------------------------------------------------------
    {
        let tmp = TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();

        let large_file = ws.join("swarm_input.txt");
        fs::write(
            &large_file,
            "Nội dung hợp đồng dự án AI doanh nghiệp. ".repeat(150),
        )
        .unwrap();

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
        let mcp = Arc::new(McpSupervisor::new(
            BTreeMap::new(),
            Duration::from_secs(5),
            40,
        ));

        let mut cfg = AppConfig::default();
        cfg.harness.context_window_tokens = 1400;
        cfg.harness.compact_trigger_ratio = 0.50;
        cfg.harness.compact_keep_recent_messages = 2;
        cfg.harness.max_tool_result_bytes = 512;
        cfg.harness.max_file_chunk_bytes = 4096;

        let llm = Arc::new(MockSwarmLlm::new(
            large_file.to_string_lossy().to_string(),
            false,
        ));

        let orch = SwarmOrchestrator::new(
            storage.clone(),
            knowledge,
            mcp,
            llm.clone(),
            paths.clone(),
            &cfg,
        );

        let req = CreateSwarmRequest {
            prompt: "Phân tích tệp lớn và lập báo cáo tổng hợp".to_string(),
            input_path: Some(large_file.to_string_lossy().to_string()),
            workspace: ws.to_string_lossy().to_string(),
            max_rework_rounds: 1,
            skill_hints: Vec::new(),
            auto_apply_skill_improvements: false,
        };

        let run = orch.create_run(req.clone()).unwrap();
        let detail = orch
            .execute_run(&run.id, &req.skill_hints, req.auto_apply_skill_improvements)
            .await
            .unwrap();

        assert_eq!(detail.run.status, SwarmStatus::Completed);

        // Scratch file created by worker offload and scratch__read_chunk exposed on turn 1
        let worker_scratch = paths
            .scratch_dir
            .join(&detail.run.job_id)
            .join("worker_analyst_t0_c0.txt");
        assert!(
            worker_scratch.exists(),
            "expected offloaded worker_analyst_t0_c0.txt"
        );
        let tools_hist = llm.worker_tools_history();
        assert!(tools_hist.len() >= 2);
        assert!(
            tools_hist[1]
                .iter()
                .any(|name| name == "scratch__read_chunk"),
            "expected scratch__read_chunk in worker tools on turn 1"
        );

        // Context compaction recorded in both trace and SwarmMessageKind::Progress
        let trace_path = paths.traces_dir.join(format!("{}.jsonl", detail.run.job_id));
        let trace_text = fs::read_to_string(&trace_path).unwrap();
        assert!(
            trace_text.contains("\"event\":\"context_compacted\""),
            "expected context_compacted trace event"
        );
        assert!(
            detail
                .messages
                .iter()
                .any(|m| m.kind == SwarmMessageKind::Progress && m.content.contains("->")),
            "expected SwarmMessageKind::Progress compaction message"
        );

        // Exact token conservation: sum(agent) == run == job (ZERO double counting)
        let job = storage.get_job(&detail.run.job_id).unwrap();
        let sum_in: i64 = detail.agents.iter().map(|a| a.token_in).sum();
        let sum_out: i64 = detail.agents.iter().map(|a| a.token_out).sum();

        let expected_in = 110 + (200 + 250 + 180) + 150 + 130 + 140;
        let expected_out = 40 + (70 + 50 + 30) + 45 + 35 + 60;
        assert_eq!(sum_in, expected_in);
        assert_eq!(sum_out, expected_out);
        assert_eq!(detail.run.token_in, expected_in);
        assert_eq!(detail.run.token_out, expected_out);
        assert_eq!(job.token_in, expected_in);
        assert_eq!(job.token_out, expected_out);

        let analyst = detail
            .agents
            .iter()
            .find(|a| a.agent_key == "analyst")
            .unwrap();
        assert_eq!(analyst.token_in, 200 + 250 + 180);
        assert_eq!(analyst.token_out, 70 + 50 + 30);
    }

    // -------------------------------------------------------------------------
    // Part B: Failing Turn Preserves Partial Tokens on Worker, SwarmRun, and Job
    // -------------------------------------------------------------------------
    {
        let tmp = TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws_fail");
        fs::create_dir_all(&ws).unwrap();

        let sample = ws.join("sample.txt");
        fs::write(&sample, "Sample file content").unwrap();

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
        let mcp = Arc::new(McpSupervisor::new(
            BTreeMap::new(),
            Duration::from_secs(5),
            40,
        ));

        let mut cfg = AppConfig::default();
        // Also test max_tokens_per_agent enforcement after turn 0 exceeds 200 tokens (210 + 55 = 265)
        cfg.harness.max_tokens_per_agent = Some(200);

        let llm = Arc::new(MockSwarmLlm::new(
            sample.to_string_lossy().to_string(),
            true,
        ));

        let orch = SwarmOrchestrator::new(
            storage.clone(),
            knowledge,
            mcp,
            llm,
            paths,
            &cfg,
        );

        let req = CreateSwarmRequest {
            prompt: "Run failing worker test".to_string(),
            input_path: Some(sample.to_string_lossy().to_string()),
            workspace: ws.to_string_lossy().to_string(),
            max_rework_rounds: 0,
            skill_hints: Vec::new(),
            auto_apply_skill_improvements: false,
        };

        let run = orch.create_run(req.clone()).unwrap();
        let detail = orch
            .execute_run(&run.id, &req.skill_hints, req.auto_apply_skill_improvements)
            .await
            .unwrap();

        let analyst = detail
            .agents
            .iter()
            .find(|a| a.agent_key == "analyst" && a.role == SwarmAgentRole::Subagent)
            .unwrap();
        assert_eq!(analyst.status, SwarmAgentStatus::Failed);
        assert!(
            analyst
                .error
                .as_deref()
                .unwrap_or("")
                .contains("Token budget exceeded"),
            "expected budget exceeded error, got {:?}",
            analyst.error
        );
        // Partial tokens from turn 0 MUST be preserved on failed worker
        assert_eq!(analyst.token_in, 210);
        assert_eq!(analyst.token_out, 55);

        let job = storage.get_job(&detail.run.job_id).unwrap();
        let sum_in: i64 = detail.agents.iter().map(|a| a.token_in).sum();
        let sum_out: i64 = detail.agents.iter().map(|a| a.token_out).sum();
        assert_eq!(sum_in, detail.run.token_in);
        assert_eq!(sum_out, detail.run.token_out);
        assert_eq!(detail.run.token_in, job.token_in);
        assert_eq!(detail.run.token_out, job.token_out);
        assert!(detail.run.token_in >= 210);
        assert!(detail.run.token_out >= 55);

        // Also ensure PathBuf import is used cleanly
        let _ws_check: PathBuf = ws;
    }
}

#[tokio::test]
async fn planner_progressive_disclosure_and_no_duplicate_skill_bodies_e2e() {
    struct CapturingSwarmLlm {
        captured: Mutex<Vec<(String, String)>>,
    }

    impl LlmProvider for CapturingSwarmLlm {
        fn chat<'life0, 'async_trait>(
            &'life0 self,
            req: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            let sys = req.messages.first().map(|m| m.content.clone()).unwrap_or_default();
            let usr = req.messages.get(1).map(|m| m.content.clone()).unwrap_or_default();
            self.captured.lock().unwrap().push((sys.clone(), usr));

            let resp = if sys.contains("Swarm Orchestrator Planner") {
                ChatResponse {
                    content: json!({
                        "goal": "Draft budget quote",
                        "analysis": "Single focused worker",
                        "selectedSkills": ["quote-budget-report"],
                        "tasks": [{
                            "agentKey": "quoter",
                            "name": "Quoter",
                            "objective": "Prepare quote",
                            "assignedSkills": ["quote-budget-report"],
                            "servers": ["grid"],
                            "dependsOn": [],
                            "expectedOutputs": []
                        }]
                    })
                    .to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        prompt_tokens: 100,
                        completion_tokens: 30,
                    },
                }
            } else if sys.contains("Swarm Quality Evaluator") {
                ChatResponse {
                    content: json!({
                        "approved": true,
                        "score": 96,
                        "summary": "Clean output",
                        "findings": [],
                        "reworkTargets": []
                    })
                    .to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        prompt_tokens: 120,
                        completion_tokens: 25,
                    },
                }
            } else if sys.contains("Swarm Skill-Improver Agent") {
                ChatResponse {
                    content: "fallback".to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        prompt_tokens: 110,
                        completion_tokens: 20,
                    },
                }
            } else {
                ChatResponse {
                    content: "Worker completed budget quote.".to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        prompt_tokens: 90,
                        completion_tokens: 20,
                    },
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
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
    let mcp = Arc::new(McpSupervisor::new(
        BTreeMap::new(),
        Duration::from_secs(5),
        40,
    ));
    let llm = Arc::new(CapturingSwarmLlm {
        captured: Mutex::new(Vec::new()),
    });
    let cfg = AppConfig::default();
    let orch = SwarmOrchestrator::new(storage, knowledge, mcp, llm.clone(), paths, &cfg);

    let req = CreateSwarmRequest {
        prompt: "Lập bảng báo giá dự toán Excel".to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 0,
        skill_hints: vec!["quote-budget-report".to_string()],
        auto_apply_skill_improvements: false,
    };
    let run = orch.create_run(req.clone()).unwrap();
    let detail = orch.execute_run(&run.id, &req.skill_hints, false).await.unwrap();
    assert_eq!(detail.run.status, SwarmStatus::Completed);

    let calls = llm.captured.lock().unwrap().clone();
    let planner = calls
        .iter()
        .find(|(s, _)| s.contains("Swarm Orchestrator Planner"))
        .expect("planner call");
    assert!(planner.0.contains("## Skills Catalog"));
    assert!(planner.0.contains("quote-budget-report"));
    assert!(!planner.0.contains("<active_tools>"));
    assert!(!planner.0.contains("<active_skills>"));
    assert!(!planner.0.contains("# Quy trình Lập Báo giá"));

    let evaluator = calls
        .iter()
        .find(|(s, _)| s.contains("Swarm Quality Evaluator"))
        .expect("evaluator call");
    let eval_skill_occurrences =
        evaluator.0.matches("# Quy trình Lập Báo giá").count()
            + evaluator.1.matches("# Quy trình Lập Báo giá").count();
    assert_eq!(
        eval_skill_occurrences, 1,
        "evaluator must inject skill body once, got {eval_skill_occurrences}"
    );

    let improver = calls
        .iter()
        .find(|(s, _)| s.contains("Swarm Skill-Improver Agent"))
        .expect("improver call");
    let imp_skill_occurrences =
        improver.0.matches("# Quy trình Lập Báo giá").count()
            + improver.1.matches("# Quy trình Lập Báo giá").count();
    assert_eq!(
        imp_skill_occurrences, 1,
        "skill-improver must inject skill body once, got {imp_skill_occurrences}"
    );
}
