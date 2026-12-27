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
                            "Inspecting large file 0. {}",
                            "Chi tiết phân tích dữ liệu tài chính và nhân sự. ".repeat(20)
                        ),
                        tool_calls: vec![ToolCall {
                            id: Some("a_c0".to_string()),
                            name: "file__inspect".to_string(),
                            arguments: json!({
                                "path": self.large_file_path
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
                    "Step 1: inspect large file. {}",
                    "Phân tích sơ bộ dữ liệu đầu vào. ".repeat(25)
                ),
                tool_calls: vec![ToolCall {
                    id: Some("h1".to_string()),
                    name: "file__inspect".to_string(),
                    arguments: json!({
                        "path": large_doc.to_string_lossy()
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

        // Skill-improver LLM call (140 in / 60 out) is skipped on first-pass score >= 90 when auto_apply == false.
        let expected_in = 110 + (200 + 250 + 180) + 150 + 130;
        let expected_out = 40 + (70 + 50 + 30) + 45 + 35;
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
        auto_apply_skill_improvements: true,
    };
    let run = orch.create_run(req.clone()).unwrap();
    let detail = orch.execute_run(&run.id, &req.skill_hints, true).await.unwrap();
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

#[tokio::test]
async fn harness_recovers_from_context_length_400_via_emergency_compaction_e2e() {
    struct OverflowThenRecoverLlm {
        requests: Mutex<Vec<ChatRequest>>,
    }

    impl LlmProvider for OverflowThenRecoverLlm {
        fn chat<'life0, 'async_trait>(
            &'life0 self,
            req: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            let mut guard = self.requests.lock().unwrap();
            let call_idx = guard.len();
            guard.push(req);
            drop(guard);

            Box::pin(async move {
                if call_idx == 0 {
                    Err(agent_llm::LlmError::Api {
                        status: 400,
                        body: r#"{"error":"prompt too long; exceeded max context length by at least 1 tokens (ref: 79eb3d4b-0447-44be-bc5f-992648c69c5b)"}"#.to_string(),
                    })
                } else {
                    Ok(ChatResponse {
                        content: "Bài thơ chúc mừng năm mới đã được soạn hoàn chỉnh.".to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage {
                            prompt_tokens: 180,
                            completion_tokens: 40,
                        },
                    })
                }
            })
        }

        fn model_name(&self) -> &str {
            "mock-overflow-model"
        }
    }

    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let kb = KnowledgeStore::new(storage.clone()).unwrap();
    let mcp = Arc::new(McpSupervisor::new(
        BTreeMap::new(),
        Duration::from_secs(5),
        40,
    ));

    // Large configured context window so proactive compaction does NOT run before call 0,
    // forcing reactive emergency compaction when provider rejects with 400 prompt too long.
    let mut cfg = AppConfig::default();
    cfg.harness.context_window_tokens = 128_000;

    let llm = Arc::new(OverflowThenRecoverLlm {
        requests: Mutex::new(Vec::new()),
    });

    let harness = Harness::new(storage.clone(), kb, mcp, llm.clone(), paths.clone(), &cfg);
    let huge_prompt = format!(
        "Soạn một bài thơ chúc mừng năm mới.\n{}",
        "Ngữ cảnh bổ sung dài. ".repeat(400)
    );
    let job = harness
        .create_job(CreateJobRequest {
            title: "Recover overflow poem".to_string(),
            source: "test".to_string(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: Vec::new(),
            user_prompt: huge_prompt,
        })
        .unwrap();

    let done = harness.run_job(&job.id, None).await.unwrap();
    assert_eq!(done.status, JobStatus::Completed);

    let reqs = llm.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 2, "expected 1 overflow retry after initial 400");
    let tokens_before = agent_harness::context::estimate_messages_tokens(&reqs[0].messages)
        + agent_harness::context::estimate_tools_tokens(&reqs[0].tools);
    let tokens_after = agent_harness::context::estimate_messages_tokens(&reqs[1].messages)
        + agent_harness::context::estimate_tools_tokens(&reqs[1].tools);
    assert!(
        tokens_after < tokens_before,
        "expected shrunk prompt after emergency compaction: before={tokens_before}, after={tokens_after}"
    );

    let trace_path = paths.traces_dir.join(format!("{}.jsonl", job.id));
    let trace_text = fs::read_to_string(&trace_path).unwrap();
    assert!(
        trace_text.contains("\"event\":\"context_overflow_recovered\""),
        "expected context_overflow_recovered trace event in {trace_text}"
    );
}

#[tokio::test]
async fn swarm_least_privilege_sanitize_and_deterministic_decomposition_e2e() {
    use agent_harness::skills::{SkillStore, parse_skill_markdown};
    use agent_llm::ScriptedProvider;
    use agent_types::SaveSkillInput;

    struct BloatedPlannerLlm {
        planner_sys: Mutex<Option<String>>,
    }

    impl LlmProvider for BloatedPlannerLlm {
        fn chat<'life0, 'async_trait>(
            &'life0 self,
            req: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            let sys = req.messages.first().map(|m| m.content.clone()).unwrap_or_default();
            let resp = if sys.contains("Swarm Orchestrator Planner") {
                *self.planner_sys.lock().unwrap() = Some(sys);
                ChatResponse {
                    content: json!({
                        "goal": "Soạn báo cáo Word",
                        "analysis": "Bloated plan to be sanitized",
                        "selectedSkills": ["unknown-skill", "mail-triage-coordination"],
                        "tasks": [{
                            "agentKey": "writer",
                            "name": "Word Writer",
                            "objective": "Soạn báo cáo Word tổng hợp",
                            "assignedSkills": [
                                "unknown-skill",
                                "mail-triage-coordination",
                                "executive-word-report",
                                "quote-budget-report",
                                "extra-word-helper"
                            ],
                            "servers": ["word", "word", "film", "cad", "solid", "photo"],
                            "dependsOn": [],
                            "expectedOutputs": ["bao_cao.docx"]
                        }]
                    })
                    .to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        prompt_tokens: 120,
                        completion_tokens: 45,
                    },
                }
            } else if sys.contains("Swarm Quality Evaluator") {
                ChatResponse {
                    content: json!({
                        "approved": true,
                        "score": 95,
                        "summary": "Verified least-privilege output",
                        "findings": [],
                        "reworkTargets": []
                    })
                    .to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        prompt_tokens: 80,
                        completion_tokens: 20,
                    },
                }
            } else if sys.contains("Swarm Skill-Improver Agent") {
                ChatResponse {
                    content: "fallback".to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        prompt_tokens: 60,
                        completion_tokens: 20,
                    },
                }
            } else {
                ChatResponse {
                    content: "Đã hoàn tất soạn báo cáo Word.".to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        prompt_tokens: 90,
                        completion_tokens: 25,
                    },
                }
            };
            Box::pin(async move { Ok(resp) })
        }

        fn model_name(&self) -> &str {
            "mock-gpt-4o"
        }
    }

    // Part A: sanitize_plan strips unknown/irrelevant skills, caps to <= 2, prunes redundant servers
    {
        let tmp = TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws_sanitize");
        fs::create_dir_all(&ws).unwrap();

        let skill_store = SkillStore::new(paths.skills_dir.clone());
        skill_store.ensure_seeded_defaults().unwrap();
        let (extra_fm, extra_body) = parse_skill_markdown(
            "---\nname: extra-word-helper\ndescription: Extra Word formatting\nallowed-tools: [word__*]\n---\nFormat Word.",
            None,
        )
        .unwrap();
        skill_store
            .save_skill(SaveSkillInput {
                id: Some("extra-word-helper".into()),
                frontmatter: Some(extra_fm),
                body: Some(extra_body),
                raw_markdown: None,
            })
            .unwrap();

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let kb = KnowledgeStore::new(storage.clone()).unwrap();
        let cfg = AppConfig::default();
        let mcp = Arc::new(McpSupervisor::new(
            BTreeMap::new(),
            Duration::from_secs(5),
            40,
        ));
        let llm = Arc::new(BloatedPlannerLlm {
            planner_sys: Mutex::new(None),
        });
        let orch = SwarmOrchestrator::new(storage, kb, mcp, llm.clone(), paths, &cfg);

        let req = CreateSwarmRequest {
            prompt: "Soạn báo cáo Word tổng hợp dự án".to_string(),
            input_path: None,
            workspace: ws.to_string_lossy().to_string(),
            max_rework_rounds: 0,
            skill_hints: Vec::new(),
            auto_apply_skill_improvements: false,
        };
        let run = orch.create_run(req).unwrap();
        let detail = orch.execute_run(&run.id, &[], false).await.unwrap();
        assert_eq!(detail.run.status, SwarmStatus::Completed);

        let planner_sys = llm.planner_sys.lock().unwrap().clone().unwrap();
        assert!(planner_sys.contains("## Request Breakdown Hints"));
        assert!(planner_sys.contains("Least-Privilege & Step-Isolation Rules"));

        let writer = detail
            .agents
            .iter()
            .find(|a| a.role == SwarmAgentRole::Subagent && a.agent_key == "writer")
            .expect("writer subagent");
        assert_eq!(writer.servers, vec!["word".to_string()]);
        assert!(
            !writer.assigned_skills.iter().any(|s| s == "unknown-skill" || s == "mail-triage-coordination"),
            "unknown or mismatched skills must be stripped: {:?}",
            writer.assigned_skills
        );
        assert!(writer.assigned_skills.len() <= 2);
        assert_eq!(
            writer.assigned_skills,
            vec![
                "executive-word-report".to_string(),
                "quote-budget-report".to_string()
            ]
        );
        assert_eq!(detail.run.selected_skills, writer.assigned_skills);
    }

    // Part B: deterministic_swarm_plan cleanly separates single-app vs multi-deliverable steps
    {
        let tmp = TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data_det"));
        paths.ensure_dirs().unwrap();
        let ws_single = tmp.path().join("ws_single");
        let ws_multi = tmp.path().join("ws_multi");
        fs::create_dir_all(&ws_single).unwrap();
        fs::create_dir_all(&ws_multi).unwrap();

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let kb = KnowledgeStore::new(storage.clone()).unwrap();
        let cfg = AppConfig::default();
        let mcp = Arc::new(McpSupervisor::new(
            cfg.mcp.servers.clone(),
            Duration::from_secs(5),
            40,
        ));
        let llm = Arc::new(ScriptedProvider::new(Vec::new()));
        let orch = SwarmOrchestrator::new(storage, kb, mcp, llm, paths, &cfg);

        // Single-app request -> 1 focused subagent with 1 server
        let req_single = CreateSwarmRequest {
            prompt: "Lập báo giá dự toán Excel".to_string(),
            input_path: None,
            workspace: ws_single.to_string_lossy().to_string(),
            max_rework_rounds: 0,
            skill_hints: Vec::new(),
            auto_apply_skill_improvements: false,
        };
        let run_single = orch.create_run(req_single).unwrap();
        let detail_single = orch.execute_run(&run_single.id, &[], false).await.unwrap();
        assert_eq!(detail_single.run.status, SwarmStatus::Completed);
        let single_workers: Vec<_> = detail_single
            .agents
            .iter()
            .filter(|a| a.role == SwarmAgentRole::Subagent)
            .collect();
        assert_eq!(single_workers.len(), 1);
        assert_eq!(single_workers[0].servers, vec!["grid".to_string()]);
        assert!(
            single_workers[0]
                .assigned_skills
                .contains(&"quote-budget-report".to_string())
        );
        assert!(single_workers[0].assigned_skills.len() <= 2);

        // Multi-deliverable request -> 3 isolated subagents (pdf -> grid -> deck)
        let req_multi = CreateSwarmRequest {
            prompt: "Đọc tài liệu PDF rồi lập bảng tính Excel và tạo slide PowerPoint".to_string(),
            input_path: None,
            workspace: ws_multi.to_string_lossy().to_string(),
            max_rework_rounds: 0,
            skill_hints: Vec::new(),
            auto_apply_skill_improvements: false,
        };
        let run_multi = orch.create_run(req_multi).unwrap();
        let detail_multi = orch.execute_run(&run_multi.id, &[], false).await.unwrap();
        assert_eq!(detail_multi.run.status, SwarmStatus::Completed);
        let multi_workers: Vec<_> = detail_multi
            .agents
            .iter()
            .filter(|a| a.role == SwarmAgentRole::Subagent)
            .collect();
        assert_eq!(multi_workers.len(), 3);
        assert_eq!(multi_workers[0].servers, vec!["pdf".to_string()]);
        assert_eq!(multi_workers[1].servers, vec!["grid".to_string()]);
        assert_eq!(multi_workers[2].servers, vec!["deck".to_string()]);
        assert_eq!(
            multi_workers[1].depends_on,
            vec![multi_workers[0].agent_key.clone()]
        );
        assert_eq!(
            multi_workers[2].depends_on,
            vec![multi_workers[1].agent_key.clone()]
        );
        assert!(multi_workers.iter().all(|w| w.assigned_skills.len() <= 2));
    }
}

fn mock_craft_bin_for_context_tests() -> PathBuf {
    static BIN: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    BIN.get_or_init(|| {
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
    })
    .clone()
}

fn word_real_schema_cfg(bin: &std::path::Path) -> AppConfig {
    let mut cfg = AppConfig::default();
    cfg.mcp.servers.insert(
        "word".to_string(),
        agent_types::McpServerConfig::stdio(
            bin.to_string_lossy().to_string(),
            vec![
                "--app".to_string(),
                "word".to_string(),
                "--real-schema".to_string(),
            ],
        ),
    );
    cfg
}

#[tokio::test]
async fn list_commands_compaction_and_discovery_loop_guard_e2e() {
    // Part A: ~12KB verbose *_list_commands JSON compacts inline (<2KB) before scratch offload
    let verbose_entries: Vec<Value> = (0..65)
        .map(|i| {
            json!({
                "id": format!("format.cmd{i}"),
                "label": format!("Formatting Command {i}"),
                "location": "Home › Font › Advanced Typography Ribbon",
                "mutates": true,
                "params": "{\"value\"?: bool, \"scope\"?: \"selection|document\"}",
                "shortcut": format!("Ctrl+Shift+{i}")
            })
        })
        .collect();
    let verbose_json = serde_json::to_string_pretty(&verbose_entries).unwrap();
    assert!(verbose_json.len() > 10_000);

    let compacted = agent_harness::context::compact_list_commands_output(
        "word__list_commands",
        &verbose_json,
    )
    .expect("word__list_commands JSON must compact");
    assert!(
        compacted.len() < 4_500 && compacted.len() < verbose_json.len() / 2,
        "expected compacted list_commands well below 8KB offload threshold, got {} bytes (raw {})",
        compacted.len(),
        verbose_json.len()
    );
    assert!(compacted.contains("65 commands:"));
    assert!(compacted.contains("format.cmd0: {\"value\"?: bool, \"scope\"?: \"selection|document\"}"));
    assert!(!compacted.contains("Advanced Typography Ribbon"));
    assert!(!compacted.contains("Ctrl+Shift+0"));
    assert!(!compacted.contains("\"mutates\""));

    // Part B: Harness::run_job compacts word__list_commands results & enforces 3-call per-server cap
    let bin = mock_craft_bin_for_context_tests();
    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let cfg = word_real_schema_cfg(&bin);
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let kb = KnowledgeStore::new(storage.clone()).unwrap();
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(15),
        40,
    ));

    let poem_out = ws.join("poem.docx");
    let llm = Arc::new(HarnessSequenceLlm::new(
        "mock-gpt-4o",
        vec![
            ChatResponse {
                content: "Checking word commands 1".to_string(),
                tool_calls: vec![ToolCall {
                    id: Some("lc1".to_string()),
                    name: "word__list_commands".to_string(),
                    arguments: json!({"query": "font"}),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Checking word commands 2 and 3".to_string(),
                tool_calls: vec![
                    ToolCall {
                        id: Some("lc2".to_string()),
                        name: "word__list_commands".to_string(),
                        arguments: json!({"query": "para"}),
                    },
                    ToolCall {
                        id: Some("lc3".to_string()),
                        name: "word__list_commands".to_string(),
                        arguments: json!({"query": "layout"}),
                    },
                ],
                usage: TokenUsage::default(),
            },
            // 4th and 5th calls on "word" must be blocked before MCP dispatch
            ChatResponse {
                content: "Excessive discovery calls".to_string(),
                tool_calls: vec![
                    ToolCall {
                        id: Some("lc4".to_string()),
                        name: "word__list_commands".to_string(),
                        arguments: json!({"query": "export"}),
                    },
                    ToolCall {
                        id: Some("lc5".to_string()),
                        name: "word__list_commands".to_string(),
                        arguments: json!({"query": "margin"}),
                    },
                ],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Proceeding to create and save poem.docx".to_string(),
                tool_calls: vec![
                    ToolCall {
                        id: Some("w1".to_string()),
                        name: "word__new_document".to_string(),
                        arguments: json!({}),
                    },
                    ToolCall {
                        id: Some("w2".to_string()),
                        name: "word__type_text".to_string(),
                        arguments: json!({
                            "doc": "word-1",
                            "text": "Chúc mừng 22/12 Ngày Quân đội nhân dân Việt Nam"
                        }),
                    },
                    ToolCall {
                        id: Some("w3".to_string()),
                        name: "word__save_document".to_string(),
                        arguments: json!({
                            "doc": "word-1",
                            "path": poem_out.to_string_lossy()
                        }),
                    },
                ],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Đã tạo và lưu poem.docx.".to_string(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ],
    ));

    let harness = Harness::new(storage.clone(), kb, Arc::clone(&mcp), llm.clone(), paths.clone(), &cfg);
    let job = harness
        .create_job(CreateJobRequest {
            title: "List commands compaction & guard".to_string(),
            source: "chat".to_string(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["word".to_string()],
            user_prompt: "Tạo bài thơ vào poem.docx".to_string(),
        })
        .unwrap();

    let done = harness.run_job(&job.id, None).await.unwrap();
    mcp.shutdown_all().await;

    assert_eq!(done.status, JobStatus::Completed);
    assert!(poem_out.exists(), "poem.docx should be saved after pivoting from blocked discovery");

    let msgs: Vec<agent_types::Message> = serde_json::from_str(&done.messages_json).unwrap();
    let lc1_msg = msgs
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("lc1"))
        .expect("lc1 tool result");
    assert!(
        lc1_msg.content.starts_with("4 commands:\npara.style"),
        "expected compacted word__list_commands output, got: {}",
        lc1_msg.content
    );

    let blocked_msgs: Vec<_> = msgs
        .iter()
        .filter(|m| m.content.contains("ERROR: Discovery tool `word__list_commands` blocked"))
        .collect();
    assert_eq!(blocked_msgs.len(), 2, "4th and 5th calls must be blocked");

    let steps = storage.list_steps(&job.id).unwrap();
    assert_eq!(
        steps
            .iter()
            .filter(|s| s.tool_name.as_deref() == Some("word__list_commands") && s.status == "ok")
            .count(),
        3
    );
    assert_eq!(
        steps
            .iter()
            .filter(|s| {
                s.tool_name.as_deref() == Some("word__list_commands")
                    && s.status == "policy_denied"
            })
            .count(),
        2
    );

    let trace_text = fs::read_to_string(paths.traces_dir.join(format!("{}.jsonl", job.id))).unwrap();
    assert!(trace_text.contains("\"event\":\"discovery_tool_blocked\""));
}

#[tokio::test]
async fn followup_turn_resets_per_turn_max_steps_and_saves_docx_e2e() {
    let bin = mock_craft_bin_for_context_tests();
    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let mut cfg = word_real_schema_cfg(&bin);
    cfg.harness.max_steps = 4;

    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let kb = KnowledgeStore::new(storage.clone()).unwrap();
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(15),
        40,
    ));

    let poem_out = ws.join("poem_followup.docx");
    let llm = Arc::new(HarnessSequenceLlm::new(
        "mock-gpt-4o",
        vec![
            // Turn 1, step 1
            ChatResponse {
                content: "Step 1".to_string(),
                tool_calls: vec![ToolCall {
                    id: Some("t1_1".to_string()),
                    name: "word__new_document".to_string(),
                    arguments: json!({}),
                }],
                usage: TokenUsage::default(),
            },
            // Turn 1, step 2
            ChatResponse {
                content: "Step 2".to_string(),
                tool_calls: vec![ToolCall {
                    id: Some("t1_2".to_string()),
                    name: "word__list_commands".to_string(),
                    arguments: json!({"query": "text"}),
                }],
                usage: TokenUsage::default(),
            },
            // Turn 1, step 3 (>60% of 4 -> 300 > 240 triggers progress nudge once)
            ChatResponse {
                content: "Step 3".to_string(),
                tool_calls: vec![ToolCall {
                    id: Some("t1_3".to_string()),
                    name: "word__get_text".to_string(),
                    arguments: json!({"doc": "word-1"}),
                }],
                usage: TokenUsage::default(),
            },
            // Turn 1, step 4 + attempted step 5 -> fails on turn_steps == max_steps (4)
            ChatResponse {
                content: "Step 4 and 5".to_string(),
                tool_calls: vec![
                    ToolCall {
                        id: Some("t1_4".to_string()),
                        name: "word__get_text".to_string(),
                        arguments: json!({"doc": "word-1"}),
                    },
                    ToolCall {
                        id: Some("t1_5".to_string()),
                        name: "word__type_text".to_string(),
                        arguments: json!({"doc": "word-1", "text": "Should not run"}),
                    },
                ],
                usage: TokenUsage::default(),
            },
            // Follow-up turn gets fresh 4-step budget even though cumulative step_count starts at 4
            ChatResponse {
                content: "Followup writing and saving".to_string(),
                tool_calls: vec![
                    ToolCall {
                        id: Some("t2_1".to_string()),
                        name: "word__new_document".to_string(),
                        arguments: json!({}),
                    },
                    ToolCall {
                        id: Some("t2_2".to_string()),
                        name: "word__type_text".to_string(),
                        arguments: json!({
                            "doc": "word-1",
                            "text": "Bài thơ lục bát hoàn chỉnh."
                        }),
                    },
                    ToolCall {
                        id: Some("t2_3".to_string()),
                        name: "word__save_document".to_string(),
                        arguments: json!({
                            "doc": "word-1",
                            "path": poem_out.to_string_lossy()
                        }),
                    },
                ],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Hoàn tất lưu bài thơ.".to_string(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ],
    ));

    let harness = Harness::new(storage.clone(), kb, Arc::clone(&mcp), llm.clone(), paths.clone(), &cfg);
    let mut job = harness
        .create_job(CreateJobRequest {
            title: "Per-turn max_steps reset".to_string(),
            source: "chat".to_string(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["word".to_string()],
            user_prompt: "Tạo bài thơ".to_string(),
        })
        .unwrap();

    let failed = harness.run_job(&job.id, None).await.unwrap();
    assert_eq!(failed.status, JobStatus::Failed);
    assert_eq!(failed.step_count, 4);
    assert!(
        failed
            .last_error
            .as_deref()
            .unwrap_or("")
            .contains("Exceeded max_steps (4)")
    );

    // Follow-up user message appended without resetting cumulative step_count
    let mut msgs: Vec<agent_types::Message> = serde_json::from_str(&failed.messages_json).unwrap();
    assert_eq!(
        msgs.iter()
            .filter(|m| m.content.contains("[System Progress Notice:"))
            .count(),
        1
    );
    msgs.push(agent_types::Message::user("continue"));
    job = storage.get_job(&job.id).unwrap();
    job.status = JobStatus::Queued;
    job.last_error = None;
    job.messages_json = serde_json::to_string(&msgs).unwrap();
    storage.update_job(&job).unwrap();

    let completed = harness.run_job(&job.id, None).await.unwrap();
    mcp.shutdown_all().await;

    assert_eq!(completed.status, JobStatus::Completed);
    assert_eq!(completed.step_count, 7, "cumulative step_count advances across turns");
    assert!(poem_out.exists(), "follow-up turn should save poem_followup.docx");
}

#[tokio::test]
async fn bounded_context_growth_across_steps_e2e() {
    let bin = mock_craft_bin_for_context_tests();
    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let mut cfg = word_real_schema_cfg(&bin);
    // Large context window so trigger_budget is NOT exceeded; stale ephemeral pruning alone
    // keeps per-step prompt growth bounded.
    cfg.harness.context_window_tokens = 32_768;
    cfg.harness.max_tool_result_bytes = 8_192;

    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let kb = KnowledgeStore::new(storage.clone()).unwrap();
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(15),
        40,
    ));

    let large_poem = "Một câu thơ lục bát truyền cảm và hào hùng.\n".repeat(35); // ~1.9KB
    let mut scripted = vec![
        ChatResponse {
            content: "Create doc".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("b_new".to_string()),
                name: "word__new_document".to_string(),
                arguments: json!({}),
            }],
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: "Insert poem".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("b_type".to_string()),
                name: "word__type_text".to_string(),
                arguments: json!({ "doc": "word-1", "text": large_poem }),
            }],
            usage: TokenUsage::default(),
        },
    ];
    for idx in 0..7 {
        scripted.push(ChatResponse {
            content: format!("Inspecting text round {idx}"),
            tool_calls: vec![ToolCall {
                id: Some(format!("b_get_{idx}")),
                name: "word__get_text".to_string(),
                arguments: json!({ "doc": "word-1" }),
            }],
            usage: TokenUsage::default(),
        });
    }
    let out_docx = ws.join("bounded.docx");
    scripted.push(ChatResponse {
        content: "Save final doc".to_string(),
        tool_calls: vec![ToolCall {
            id: Some("b_save".to_string()),
            name: "word__save_document".to_string(),
            arguments: json!({
                "doc": "word-1",
                "path": out_docx.to_string_lossy()
            }),
        }],
        usage: TokenUsage::default(),
    });
    scripted.push(ChatResponse {
        content: "Done.".to_string(),
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
    });

    let llm = Arc::new(HarnessSequenceLlm::new("mock-gpt-4o", scripted));
    let harness = Harness::new(storage, kb, Arc::clone(&mcp), llm.clone(), paths, &cfg);
    let job = harness
        .create_job(CreateJobRequest {
            title: "Bounded context growth".to_string(),
            source: "chat".to_string(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["word".to_string()],
            user_prompt: "Create bounded.docx".to_string(),
        })
        .unwrap();

    let done = harness.run_job(&job.id, None).await.unwrap();
    mcp.shutdown_all().await;
    assert_eq!(done.status, JobStatus::Completed);
    assert!(out_docx.exists());

    let reqs = llm.captured_requests();
    assert_eq!(reqs.len(), 11);

    let step_tokens: Vec<usize> = reqs
        .iter()
        .map(|r| agent_harness::context::estimate_messages_tokens(&r.messages))
        .collect();
    // Unpruned 7x ~1.9KB get_text calls would add ~3,500+ extra tokens; stale pruning keeps growth
    // between req[4] (after 2nd get_text) and req[9] (after 7th get_text) tightly bounded.
    let delta_after_window = step_tokens[9].saturating_sub(step_tokens[4]);
    assert!(
        delta_after_window < 900,
        "expected bounded token growth across 5 extra get_text steps, got delta={delta_after_window}, series={step_tokens:?}"
    );
    let last_req = reqs.last().unwrap();
    let pruned_count = last_req
        .messages
        .iter()
        .filter(|m| m.role == agent_types::MessageRole::Tool && m.content.starts_with("[Pruned"))
        .count();
    assert!(
        pruned_count >= 5,
        "expected >=5 pruned stale word__get_text messages in final request, got {pruned_count}"
    );
}

#[test]
fn concise_wordcraft_guide_and_system_prompt_size_e2e() {
    let mut sys = agent_harness::build_artcraft_system_guide_for_servers(
        "D:\\workspace",
        false,
        &[],
        &["word".to_string(), "file".to_string(), "doc".to_string()],
    );
    let mut tools = builtin::file_tool_specs(16_384);
    tools.extend(builtin::doc_tool_specs_for_servers(&["word".to_string()]));
    tools.push(agent_types::ToolSpec {
        name: "word__new_document".to_string(),
        description: "Create doc".to_string(),
        input_schema: json!({"type": "object"}),
    });
    tools.push(agent_types::ToolSpec {
        name: "word__type_text".to_string(),
        description: "Type text".to_string(),
        input_schema: json!({"type": "object"}),
    });
    tools.push(agent_types::ToolSpec {
        name: "word__batch".to_string(),
        description: "Batch commands".to_string(),
        input_schema: json!({"type": "object"}),
    });
    tools.push(agent_types::ToolSpec {
        name: "word__save_document".to_string(),
        description: "Save doc".to_string(),
        input_schema: json!({"type": "object"}),
    });
    agent_harness::refresh_active_tools_block(&mut sys, &tools, &[], &[]);

    assert!(
        sys.len() < 7_000,
        "expected concise single-app WordCraft system prompt (<7000 chars), got {} chars",
        sys.len()
    );
    for required in [
        "WordCraft (`word__*`)",
        "word__new_document",
        "word__type_text",
        "word__batch",
        "word__save_document",
        "layout.size",
        "layout.margins",
        "format.font",
        "format.size",
        "para.style",
        "text.insert",
        "text.newParagraph",
        "caret.docEnd",
        "word__list_commands <= 1",
        "doc__ooxml_validate",
    ] {
        assert!(sys.contains(required), "missing `{required}` in system prompt");
    }
    assert!(sys.contains("read-only"), "expected doc_tools read-only clarification");
    assert!(!sys.contains("### file (`file__*`)"));
    assert!(!sys.contains("### doc (`doc__*`)"));
    assert!(!sys.contains("FilmCraft (`film__*`)"));
    assert!(!sys.contains("EffectCraft (`effect__*`)"));
    assert!(!sys.contains("CADCraft (`cad__*`)"));
}

#[tokio::test]
async fn multi_step_context_handoff_preserves_handles_artifacts_and_tool_pairing_e2e() {
    let bin = mock_craft_bin_for_context_tests();
    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let mut cfg = word_real_schema_cfg(&bin);
    // High trigger ratio so Stage 1-3 compaction does not pre-strip everything, allowing
    // >65% context_window_tokens to trigger automatic Context Handoff before overflow
    // after draft_v1.docx is created and saved.
    cfg.harness.context_window_tokens = 3_600;
    cfg.harness.compact_trigger_ratio = 0.88;
    cfg.harness.compact_keep_recent_messages = 3;
    cfg.harness.max_tool_result_bytes = 8_192;

    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let kb = KnowledgeStore::new(storage.clone()).unwrap();
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(15),
        40,
    ));

    let draft_out = ws.join("draft_v1.docx");
    let final_out = ws.join("final_v2.docx");
    let padded_chunk = "Noi dung van ban chi tiet cho ho so du an doanh nghiep.\n".repeat(22); // ~1.2KB

    let llm = Arc::new(HarnessSequenceLlm::new(
        "mock-gpt-4o",
        vec![
            ChatResponse {
                content: "Step 1: create word document and save draft_v1".to_string(),
                tool_calls: vec![
                    ToolCall {
                        id: Some("h_new".to_string()),
                        name: "word__new_document".to_string(),
                        arguments: json!({}),
                    },
                    ToolCall {
                        id: Some("h_type1".to_string()),
                        name: "word__type_text".to_string(),
                        arguments: json!({ "doc": "word-1", "text": "Draft v1" }),
                    },
                    ToolCall {
                        id: Some("h_save1".to_string()),
                        name: "word__save_document".to_string(),
                        arguments: json!({
                            "doc": "word-1",
                            "path": draft_out.to_string_lossy()
                        }),
                    },
                ],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: format!("Step 2: add section 2. {padded_chunk}"),
                tool_calls: vec![ToolCall {
                    id: Some("h_type2".to_string()),
                    name: "word__type_text".to_string(),
                    arguments: json!({ "doc": "word-1", "text": padded_chunk }),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: format!("Step 3: add section 3. {padded_chunk}"),
                tool_calls: vec![ToolCall {
                    id: Some("h_type3".to_string()),
                    name: "word__type_text".to_string(),
                    arguments: json!({ "doc": "word-1", "text": padded_chunk }),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: format!("Step 4: add section 4. {padded_chunk}"),
                tool_calls: vec![ToolCall {
                    id: Some("h_type4".to_string()),
                    name: "word__type_text".to_string(),
                    arguments: json!({ "doc": "word-1", "text": padded_chunk }),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Step 5: save final_v2 after handoff".to_string(),
                tool_calls: vec![ToolCall {
                    id: Some("h_save2".to_string()),
                    name: "word__save_document".to_string(),
                    arguments: json!({
                        "doc": "word-1",
                        "path": final_out.to_string_lossy()
                    }),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Hoàn thành tài liệu.".to_string(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ],
    ));

    let harness = Harness::new(storage, kb, Arc::clone(&mcp), llm.clone(), paths.clone(), &cfg);
    let job = harness
        .create_job(CreateJobRequest {
            title: "Context handoff E2E".to_string(),
            source: "chat".to_string(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["word".to_string()],
            user_prompt: "Soạn báo cáo Word và lưu draft_v1.docx rồi final_v2.docx".to_string(),
        })
        .unwrap();

    let done = harness.run_job(&job.id, None).await.unwrap();
    mcp.shutdown_all().await;

    assert_eq!(done.status, JobStatus::Completed);
    assert!(draft_out.exists());
    assert!(final_out.exists());

    let handoff_file = paths.scratch_dir.join(&job.id).join("handoff_1.json");
    assert!(handoff_file.exists(), "expected handoff_1.json checkpoint on disk");
    let cp: agent_harness::handoff::HandoffCheckpoint =
        serde_json::from_str(&fs::read_to_string(&handoff_file).unwrap()).unwrap();
    assert_eq!(cp.handoff_no, 1);
    assert!(
        cp.original_goal.contains("draft_v1.docx"),
        "expected original goal preserved, got {}",
        cp.original_goal
    );
    assert!(
        cp.active_handles.iter().any(|h| h.contains("word-1")),
        "expected open doc handle word-1 in active_handles: {:?}",
        cp.active_handles
    );
    assert!(
        cp.artifacts_written
            .iter()
            .any(|a| a.contains("draft_v1.docx")),
        "expected draft_v1.docx in artifacts_written: {:?}",
        cp.artifacts_written
    );

    let trace_text = fs::read_to_string(paths.traces_dir.join(format!("{}.jsonl", job.id))).unwrap();
    assert!(trace_text.contains("\"event\":\"context_handoff\""));

    // Verify captured ChatRequest with <context_handoff> preserves valid Assistant->Tool pairing
    let reqs = llm.captured_requests();
    let handoff_req = reqs
        .iter()
        .find(|r| r.messages.iter().any(|m| m.content.contains("<context_handoff>")))
        .expect("at least one LLM request must carry <context_handoff>");
    assert_eq!(handoff_req.messages[0].role, agent_types::MessageRole::System);
    assert!(handoff_req.messages[1].content.contains("<context_handoff>"));

    // Every Tool message after <context_handoff> must be paired with an earlier Assistant tool_call
    let mut seen_call_ids = std::collections::HashSet::new();
    for msg in handoff_req.messages.iter().skip(2) {
        if msg.role == agent_types::MessageRole::Assistant {
            for tc in &msg.tool_calls {
                if let Some(id) = &tc.id {
                    seen_call_ids.insert(id.clone());
                }
            }
        } else if msg.role == agent_types::MessageRole::Tool {
            let tc_id = msg.tool_call_id.as_deref().unwrap_or("");
            assert!(
                seen_call_ids.contains(tc_id),
                "orphan Tool message `{tc_id}` after handoff rebuild"
            );
        }
    }
}

#[tokio::test]
async fn in_turn_readonly_memoization_hit_and_mutation_invalidation_e2e() {
    let bin = mock_craft_bin_for_context_tests();
    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let cfg = word_real_schema_cfg(&bin);
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let kb = KnowledgeStore::new(storage.clone()).unwrap();
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(15),
        40,
    ));

    let out_docx = ws.join("memo_test.docx");
    let llm = Arc::new(HarnessSequenceLlm::new(
        "mock-gpt-4o",
        vec![
            ChatResponse {
                content: "Create and type v1".to_string(),
                tool_calls: vec![
                    ToolCall {
                        id: Some("m_new".to_string()),
                        name: "word__new_document".to_string(),
                        arguments: json!({}),
                    },
                    ToolCall {
                        id: Some("m_t1".to_string()),
                        name: "word__type_text".to_string(),
                        arguments: json!({ "doc": "word-1", "text": "Hello v1" }),
                    },
                ],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "First read-only get_text".to_string(),
                tool_calls: vec![ToolCall {
                    id: Some("m_g1".to_string()),
                    name: "word__get_text".to_string(),
                    arguments: json!({ "doc": "word-1" }),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Duplicate identical read-only get_text".to_string(),
                tool_calls: vec![ToolCall {
                    id: Some("m_g2".to_string()),
                    name: "word__get_text".to_string(),
                    arguments: json!({ "doc": "word-1" }),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Mutate doc then read again".to_string(),
                tool_calls: vec![
                    ToolCall {
                        id: Some("m_t2".to_string()),
                        name: "word__type_text".to_string(),
                        arguments: json!({ "doc": "word-1", "text": " + v2" }),
                    },
                    ToolCall {
                        id: Some("m_g3".to_string()),
                        name: "word__get_text".to_string(),
                        arguments: json!({ "doc": "word-1" }),
                    },
                    ToolCall {
                        id: Some("m_save".to_string()),
                        name: "word__save_document".to_string(),
                        arguments: json!({
                            "doc": "word-1",
                            "path": out_docx.to_string_lossy()
                        }),
                    },
                ],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Done.".to_string(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ],
    ));

    let harness = Harness::new(
        storage.clone(),
        kb,
        Arc::clone(&mcp),
        llm.clone(),
        paths.clone(),
        &cfg,
    );
    let job = harness
        .create_job(CreateJobRequest {
            title: "Memoization E2E".to_string(),
            source: "chat".to_string(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["word".to_string()],
            user_prompt: "Test memoization".to_string(),
        })
        .unwrap();

    let done = harness.run_job(&job.id, None).await.unwrap();
    mcp.shutdown_all().await;

    assert_eq!(done.status, JobStatus::Completed);
    assert!(out_docx.exists());

    let msgs: Vec<agent_types::Message> = serde_json::from_str(&done.messages_json).unwrap();
    let hit_msg = msgs
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("m_g2"))
        .expect("m_g2 tool message");
    assert!(
        hit_msg.content.starts_with("[Cached from step 3:"),
        "identical read-only call must hit cache, got: {}",
        hit_msg.content
    );

    let post_mut_msg = msgs
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("m_g3"))
        .expect("m_g3 tool message");
    assert!(
        !post_mut_msg.content.starts_with("[Cached from"),
        "mutating word__type_text must invalidate word memo cache"
    );
    assert!(
        post_mut_msg.content.contains("Hello v1 + v2"),
        "post-mutation get_text must observe fresh updated text: {}",
        post_mut_msg.content
    );

    let trace_text = fs::read_to_string(paths.traces_dir.join(format!("{}.jsonl", job.id))).unwrap();
    assert!(trace_text.contains("\"event\":\"tool_cache_hit\""));
}

#[tokio::test]
async fn tightened_tool_schema_single_server_cap_and_cached_digest_stability_e2e() {
    // Part A: single-server active cap scaling & tightened prune_tool_schemas token reduction
    assert_eq!(agent_harness::toolset::effective_active_tool_cap(128, 0), 16);
    assert_eq!(agent_harness::toolset::effective_active_tool_cap(128, 1), 28);
    assert_eq!(agent_harness::toolset::effective_active_tool_cap(128, 2), 52);
    assert_eq!(agent_harness::toolset::effective_active_tool_cap(128, 3), 128);

    let verbose_tools: Vec<agent_types::ToolSpec> = (0..12)
        .map(|i| agent_types::ToolSpec {
            name: format!("word__tool_{i}"),
            description: format!("Very verbose description #{i} ").repeat(10),
            input_schema: json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "$id": format!("https://example.com/tool_{i}.json"),
                "$comment": "internal noisy metadata",
                "title": format!("Tool {i}"),
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "doc": {
                        "type": "integer",
                        "description": "An excessively long property description explaining document handle semantics in great detail.".repeat(2),
                        "examples": [1, 2],
                        "default": 1
                    },
                    "empty_desc": {
                        "type": "string",
                        "description": "   "
                    }
                },
                "required": ["doc"]
            }),
        })
        .collect();
    let before_tokens = agent_harness::context::estimate_tools_tokens(&verbose_tools);
    let pruned = agent_harness::toolset::prune_tool_schemas(verbose_tools);
    let after_tokens = agent_harness::context::estimate_tools_tokens(&pruned);

    assert!(
        after_tokens * 2 < before_tokens,
        "expected >50% tool schema token reduction: before={before_tokens}, after={after_tokens}"
    );
    for tool in &pruned {
        assert!(tool.description.chars().count() <= 110);
        let schema_obj = tool.input_schema.as_object().unwrap();
        for removed in ["$schema", "$id", "$comment", "title", "examples", "default", "additionalProperties"] {
            assert!(!schema_obj.contains_key(removed));
        }
        let props = schema_obj["properties"].as_object().unwrap();
        assert!(props["doc"]["description"].as_str().unwrap().chars().count() <= 70);
        assert!(props["empty_desc"].get("description").is_none());
    }

    // Part B: <cached_mcp_capabilities> injected cleanly & messages[0] prefix stays identical across steps
    let bin = mock_craft_bin_for_context_tests();
    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let cfg = word_real_schema_cfg(&bin);
    let cache = Arc::new(agent_mcp::McpCapabilityCache::load_or_new(
        tmp.path().join("cache").join("caps.json"),
    ));
    let mcp = Arc::new(
        McpSupervisor::new(cfg.mcp.servers.clone(), Duration::from_secs(15), 40)
            .with_capability_cache(cache),
    );
    mcp.warm_servers_capabilities(&["word".to_string()], Duration::from_secs(10))
        .await;

    let out_docx = ws.join("cached_digest.docx");
    let llm = Arc::new(HarnessSequenceLlm::new(
        "mock-gpt-4o",
        vec![
            ChatResponse {
                content: "Step 1".to_string(),
                tool_calls: vec![ToolCall {
                    id: Some("c1".to_string()),
                    name: "word__new_document".to_string(),
                    arguments: json!({}),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Step 2".to_string(),
                tool_calls: vec![
                    ToolCall {
                        id: Some("c2a".to_string()),
                        name: "word__type_text".to_string(),
                        arguments: json!({
                            "doc": "word-1",
                            "text": "Cached digest verification body content."
                        }),
                    },
                    ToolCall {
                        id: Some("c2b".to_string()),
                        name: "word__save_document".to_string(),
                        arguments: json!({
                            "doc": "word-1",
                            "path": out_docx.to_string_lossy()
                        }),
                    },
                ],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Done.".to_string(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ],
    ));

    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let kb = KnowledgeStore::new(storage.clone()).unwrap();
    let harness = Harness::new(storage, kb, Arc::clone(&mcp), llm.clone(), paths, &cfg);
    let job = harness
        .create_job(CreateJobRequest {
            title: "Cached digest + stable prefix".to_string(),
            source: "chat".to_string(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["word".to_string()],
            user_prompt: "Create cached_digest.docx".to_string(),
        })
        .unwrap();

    let done = harness.run_job(&job.id, None).await.unwrap();
    mcp.shutdown_all().await;
    assert_eq!(done.status, JobStatus::Completed);

    let reqs = llm.captured_requests();
    assert_eq!(reqs.len(), 3);
    assert!(reqs[0].messages[0].content.contains("<cached_mcp_capabilities>"));
    assert!(reqs[0].messages[0].content.contains("para.style"));
    assert_eq!(
        reqs[0].messages[0].content, reqs[1].messages[0].content,
        "messages[0] system prompt must remain byte-identical across steps for prompt caching"
    );
    assert_eq!(reqs[1].messages[0].content, reqs[2].messages[0].content);
}
