use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use agent_harness::{CreateJobRequest, Harness};
use agent_knowledge::KnowledgeStore;
use agent_llm::{ChatRequest, ChatResponse, LlmError, LlmProvider, TokenUsage};
use agent_mcp::McpSupervisor;
use agent_storage::Storage;
use agent_types::{AppConfig, DataPaths, HitlLevel, JobStatus, McpServerConfig, ToolCall, ToolSpec};
use mcp_router::{ToolRegistry, build_mock_catalog, default_embedder};
use serde_json::json;
use tempfile::TempDir;

fn mock_craft_bin() -> PathBuf {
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
            let status = Command::new("cargo")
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

struct InspectingLlm {
    mcp: Arc<McpSupervisor>,
    turns: Mutex<VecDeque<ChatResponse>>,
    observed_tools_per_turn: Mutex<Vec<Vec<String>>>,
    observed_running_servers_per_turn: Mutex<Vec<Vec<String>>>,
    observed_tool_results: Mutex<Vec<String>>,
}

impl InspectingLlm {
    fn new(mcp: Arc<McpSupervisor>, responses: Vec<ChatResponse>) -> Self {
        Self {
            mcp,
            turns: Mutex::new(VecDeque::from(responses)),
            observed_tools_per_turn: Mutex::new(Vec::new()),
            observed_running_servers_per_turn: Mutex::new(Vec::new()),
            observed_tool_results: Mutex::new(Vec::new()),
        }
    }
}

impl LlmProvider for InspectingLlm {
    fn chat<'life0, 'async_trait>(
        &'life0 self,
        req: ChatRequest,
    ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let running = self.mcp.running_servers().await;
            self.observed_running_servers_per_turn
                .lock()
                .unwrap()
                .push(running);
            self.observed_tools_per_turn
                .lock()
                .unwrap()
                .push(req.tools.iter().map(|t| t.name.clone()).collect());
            let tool_msgs: Vec<String> = req
                .messages
                .iter()
                .filter(|m| m.role == agent_types::MessageRole::Tool)
                .map(|m| m.content.clone())
                .collect();
            *self.observed_tool_results.lock().unwrap() = tool_msgs;

            self.turns
                .lock()
                .unwrap()
                .pop_front()
                .ok_or(LlmError::ScriptExhausted)
        })
    }

    fn model_name(&self) -> &str {
        "inspecting-scripted-v1"
    }
}

fn mock_servers_with_nonexistent_unused(bin: &Path) -> BTreeMap<String, McpServerConfig> {
    let mut map = BTreeMap::new();
    map.insert(
        "cad".to_string(),
        McpServerConfig::stdio(
            bin.to_string_lossy().to_string(),
            vec!["--app".to_string(), "cad".to_string()],
        ),
    );
    // Point unused servers to nonexistent binaries: if anything tried to spawn them
    // upfront, list_all_tools would fail or log errors, proving lazy spawning.
    for unused in ["word", "grid", "pdf"] {
        map.insert(
            unused.to_string(),
            McpServerConfig::stdio("nonexistent-mcp-server-should-not-spawn", vec![]),
        );
    }
    map
}

#[tokio::test]
async fn dynamic_routing_lazy_spawns_executes_meta_tools_validates_preflight_and_guards_destructive()
{
    let bin = mock_craft_bin();
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let knowledge = KnowledgeStore::new(storage.clone()).unwrap();

    let mut cfg = AppConfig::default();
    cfg.harness.dynamic_routing_enabled = true;
    cfg.harness.dynamic_tool_limit = 12;
    cfg.harness.sticky_turn_window = 4;
    cfg.harness.enable_preflight_validation = true;
    cfg.mcp.servers = mock_servers_with_nonexistent_unused(&bin);

    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(15),
        96,
    ));

    let embedder = default_embedder();
    let mut catalog = build_mock_catalog();
    catalog.push((
        "cad".to_string(),
        agent_mcp::McpToolInfo {
            name: "command_line".to_string(),
            description: "Execute a raw AutoCAD command-line string.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string" }
                },
                "required": ["text"]
            }),
            annotations: None,
        },
    ));
    let registry = Arc::new(RwLock::new(
        ToolRegistry::build_from_tools(catalog, embedder.as_ref()).unwrap(),
    ));

    let out_dwg = ws.join("floorplan.dwg");
    fs::write(&out_dwg, "AC1032\nLAYER TEMP\n").unwrap();
    let out_dwg_str = out_dwg.to_string_lossy().to_string();

    let llm = Arc::new(InspectingLlm::new(
        Arc::clone(&mcp),
        vec![
            // Turn 1: Discover CAD tools via meta-tool (0 MCP processes spawned!)
            ChatResponse {
                content: "Searching for CAD drawing tools.".to_string(),
                tool_calls: vec![ToolCall {
                    id: Some("tc_meta".to_string()),
                    name: "search_available_tools".to_string(),
                    arguments: json!({
                        "query": "draw polyline layer",
                        "domain": "autocad",
                        "limit": 4
                    }),
                }],
                usage: TokenUsage::default(),
            },
            // Turn 2: Call cad__draw_polyline with INVALID args (missing required `points`, `output`)
            ChatResponse {
                content: "Drawing polyline (invalid args first).".to_string(),
                tool_calls: vec![ToolCall {
                    id: Some("tc_invalid".to_string()),
                    name: "cad__draw_polyline".to_string(),
                    arguments: json!({
                        "path": out_dwg_str
                    }),
                }],
                usage: TokenUsage::default(),
            },
            // Turn 3: Call cad__draw_polyline with VALID args (spawns `cad` lazily)
            ChatResponse {
                content: "Drawing polyline with valid args.".to_string(),
                tool_calls: vec![ToolCall {
                    id: Some("tc_valid".to_string()),
                    name: "cad__draw_polyline".to_string(),
                    arguments: json!({
                        "path": out_dwg_str,
                        "output": out_dwg_str,
                        "layer": "WALLS",
                        "points": [[0.0, 0.0], [10.0, 0.0], [10.0, 5.0]]
                    }),
                }],
                usage: TokenUsage::default(),
            },
            // Turn 4: Call cad__delete_layer (destructiveHint: true in ToolRegistry -> SnapshotThenAllow under Balanced)
            ChatResponse {
                content: "Deleting old layer.".to_string(),
                tool_calls: vec![ToolCall {
                    id: Some("tc_delete".to_string()),
                    name: "cad__delete_layer".to_string(),
                    arguments: json!({
                        "path": out_dwg_str,
                        "output": out_dwg_str,
                        "layer": "TEMP"
                    }),
                }],
                usage: TokenUsage::default(),
            },
            // Turn 5: Complete job after SnapshotThenAllow execution
            ChatResponse {
                content: "Layer TEMP deleted cleanly.".to_string(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ],
    ));

    let harness = Harness::new(
        storage.clone(),
        knowledge,
        Arc::clone(&mcp),
        Arc::clone(&llm) as Arc<dyn LlmProvider>,
        paths.clone(),
        &cfg,
    )
    .with_tool_registry(registry)
    .with_embedder(embedder);

    let job = harness
        .create_job(CreateJobRequest {
            title: "CAD polyline and layer cleanup".to_string(),
            source: "chat".to_string(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["cad".to_string(), "word".to_string(), "grid".to_string()],
            user_prompt: "Draw a polyline on layer WALLS and delete TEMP layer in AutoCAD"
                .to_string(),
        })
        .unwrap();

    // Still 0 MCP processes after create_job
    assert!(mcp.running_servers().await.is_empty());

    let finished = harness.run_job(&job.id, None).await.unwrap();
    assert_eq!(finished.status, JobStatus::Completed);

    let running_per_turn = llm.observed_running_servers_per_turn.lock().unwrap().clone();
    assert_eq!(running_per_turn.len(), 5);
    // Turn 1 (before meta-tool): 0 MCP processes spawned
    assert!(running_per_turn[0].is_empty(), "Turn 1 must have 0 MCP servers spawned");
    // Turn 2 (after meta-tool): still 0 MCP processes spawned!
    assert!(
        running_per_turn[1].is_empty(),
        "Meta-tool execution must NOT spawn MCP servers"
    );
    // Turn 3 (after preflight validation error): still 0 MCP processes spawned!
    assert!(
        running_per_turn[2].is_empty(),
        "Preflight validation error must NOT spawn MCP servers"
    );
    // Turn 4 (after valid cad__draw_polyline): ONLY `cad` spawned lazily!
    assert_eq!(running_per_turn[3], vec!["cad".to_string()]);
    assert_eq!(running_per_turn[4], vec!["cad".to_string()]);

    let tools_per_turn = llm.observed_tools_per_turn.lock().unwrap().clone();
    for (idx, turn_tools) in tools_per_turn.iter().enumerate() {
        assert!(
            turn_tools.len() <= 12,
            "Turn {} exceeded dynamic_tool_limit=12: {}",
            idx + 1,
            turn_tools.len()
        );
        assert!(turn_tools.iter().any(|t| t == "search_available_tools"));
        assert!(turn_tools.iter().any(|t| t == "activate_app_domain"));
        assert!(turn_tools.iter().any(|t| t == "request_user_checkpoint"));
    }
    assert!(
        tools_per_turn[1]
            .iter()
            .any(|t| t == "cad__draw_polyline"),
        "Unlocked tool must appear in Turn 2 active toolset"
    );
    assert!(
        tools_per_turn[3]
            .iter()
            .any(|t| t == "cad__draw_polyline"),
        "Sticky tool must remain active across turns"
    );

    let steps = storage.list_steps(&job.id).unwrap();
    assert!(
        steps
            .iter()
            .any(|s| s.tool_name.as_deref() == Some("cad__delete_layer") && s.status == "ok"),
        "cad__delete_layer should execute via SnapshotThenAllow in Balanced mode: {steps:?}"
    );
    assert!(
        !steps.iter().any(|s| s.status == "waiting_approval"),
        "Balanced mode must not pause at waiting_approval for cad__delete_layer"
    );
    assert!(
        !storage.list_snapshots(&job.id).unwrap().is_empty(),
        "expected automatic snapshot before Craft destructive tool"
    );

    let trace = fs::read_to_string(paths.traces_dir.join(format!("{}.jsonl", job.id))).unwrap();
    assert!(trace.contains("\"mode\":\"dynamic_hybrid\""));
    assert!(trace.contains("meta_tool_call"));
    assert!(
        trace.contains("tool_preflight_rewind") && trace.contains("points"),
        "Preflight validation rewind trace should report missing `points`: {trace}"
    );
    assert!(!trace.contains("approval_requested"));

    let chat_logs = storage.list_chat_logs(&job.id).unwrap();
    assert!(chat_logs.iter().any(|e| e.role == "user"));
    assert!(chat_logs.iter().any(|e| e.role == "assistant"));
    let audit_logs = storage.list_tool_audit_logs(&job.id).unwrap();
    assert!(
        audit_logs
            .iter()
            .any(|e| e.tool_name.as_deref() == Some("search_available_tools") && !e.is_error)
    );
    assert!(
        audit_logs
            .iter()
            .any(|e| e.tool_name.as_deref() == Some("cad__draw_polyline") && e.is_error)
    );

    mcp.shutdown_all().await;
}

#[tokio::test]
async fn mcp_execution_error_is_enriched_with_schema_hints() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let knowledge = KnowledgeStore::new(storage.clone()).unwrap();

    let mut cfg = AppConfig::default();
    cfg.harness.dynamic_routing_enabled = true;
    cfg.harness.enable_preflight_validation = true;
    cfg.mcp.servers.insert(
        "cad".to_string(),
        McpServerConfig::stdio("nonexistent-cad-binary-for-error-test", vec![]),
    );
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(5),
        40,
    ));

    let embedder = default_embedder();
    let mut catalog = build_mock_catalog();
    catalog.push((
        "cad".to_string(),
        agent_mcp::McpToolInfo {
            name: "command_line".to_string(),
            description: "Execute a raw AutoCAD command-line string.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string" }
                },
                "required": ["text"]
            }),
            annotations: None,
        },
    ));
    let registry = Arc::new(RwLock::new(
        ToolRegistry::build_from_tools(catalog, embedder.as_ref()).unwrap(),
    ));

    let out_dwg = ws.join("missing_srv.dwg").to_string_lossy().to_string();
    let llm = Arc::new(InspectingLlm::new(
        Arc::clone(&mcp),
        vec![
            ChatResponse {
                content: "Calling cad__draw_polyline".to_string(),
                tool_calls: vec![ToolCall {
                    id: Some("c1".to_string()),
                    name: "cad__draw_polyline".to_string(),
                    arguments: json!({
                        "path": out_dwg,
                        "layer": "0",
                        "points": [[0.0, 0.0], [5.0, 5.0]]
                    }),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Done after error.".to_string(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ],
    ));

    let harness = Harness::new(
        storage.clone(),
        knowledge,
        Arc::clone(&mcp),
        Arc::clone(&llm) as Arc<dyn LlmProvider>,
        paths,
        &cfg,
    )
    .with_tool_registry(registry)
    .with_embedder(embedder);

    let job = harness
        .create_job(CreateJobRequest {
            title: "Error enrichment test".to_string(),
            source: "chat".to_string(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["cad".to_string()],
            user_prompt: "Draw polyline".to_string(),
        })
        .unwrap();

    let finished = harness.run_job(&job.id, None).await.unwrap();
    assert_eq!(finished.status, JobStatus::Failed);

    let results = llm.observed_tool_results.lock().unwrap().clone();
    assert!(
        results
            .iter()
            .any(|r| r.contains("MCP tool `cad__draw_polyline` execution failed:")
                && r.contains("Expected required arguments:")),
        "Expected enriched MCP error with required args hint, got: {results:?}"
    );
}

#[test]
fn tool_spec_type_remains_constructible() {
    let spec = ToolSpec {
        name: "a__b".to_string(),
        description: "desc".to_string(),
        input_schema: json!({"type": "object"}),
    };
    assert_eq!(spec.name, "a__b");
}

#[tokio::test]
async fn dynamic_routing_pauses_system_command_under_balanced_and_destructive_under_strict() {
    let bin = mock_craft_bin();
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let knowledge = KnowledgeStore::new(storage.clone()).unwrap();

    let embedder = default_embedder();
    let mut catalog = build_mock_catalog();
    catalog.push((
        "cad".to_string(),
        agent_mcp::McpToolInfo {
            name: "command_line".to_string(),
            description: "Execute a raw AutoCAD command-line string.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string" }
                },
                "required": ["text"]
            }),
            annotations: None,
        },
    ));
    let registry = Arc::new(RwLock::new(
        ToolRegistry::build_from_tools(catalog, embedder.as_ref()).unwrap(),
    ));

    // Part 1: Balanced mode pauses system-impacting cad__command_line (appload)
    let mut cfg_balanced = AppConfig::default();
    cfg_balanced.harness.dynamic_routing_enabled = true;
    cfg_balanced.harness.dynamic_tool_limit = 12;
    cfg_balanced.policy.hitl_level = HitlLevel::Balanced;
    cfg_balanced.mcp.servers = mock_servers_with_nonexistent_unused(&bin);

    let mcp_balanced = Arc::new(McpSupervisor::new(
        cfg_balanced.mcp.servers.clone(),
        Duration::from_secs(15),
        96,
    ));
    let llm_balanced = Arc::new(InspectingLlm::new(
        Arc::clone(&mcp_balanced),
        vec![ChatResponse {
            content: "Running appload in CAD command line.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("tc_sys".to_string()),
                name: "cad__command_line".to_string(),
                arguments: json!({ "text": "appload evil.lsp" }),
            }],
            usage: TokenUsage::default(),
        }],
    ));

    let harness_balanced = Harness::new(
        storage.clone(),
        KnowledgeStore::new(storage.clone()).unwrap(),
        Arc::clone(&mcp_balanced),
        Arc::clone(&llm_balanced) as Arc<dyn LlmProvider>,
        paths.clone(),
        &cfg_balanced,
    )
    .with_tool_registry(Arc::clone(&registry))
    .with_embedder(Arc::clone(&embedder));

    let sys_job = harness_balanced
        .create_job(CreateJobRequest {
            title: "System command guard".to_string(),
            source: "chat".to_string(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["cad".to_string()],
            user_prompt: "Load lisp plugin".to_string(),
        })
        .unwrap();

    let paused_sys = harness_balanced.run_job(&sys_job.id, None).await.unwrap();
    assert_eq!(paused_sys.status, JobStatus::WaitingApproval);
    let pending_sys = storage
        .get_pending_approval(&sys_job.id)
        .unwrap()
        .expect("expected pending approval for appload");
    assert!(pending_sys.summary.contains("[SYSTEM IMPACT]"));
    let sys_trace =
        fs::read_to_string(paths.traces_dir.join(format!("{}.jsonl", sys_job.id))).unwrap();
    assert!(sys_trace.contains("\"approval_kind\":\"system_command\""));
    mcp_balanced.shutdown_all().await;

    // Part 2: Strict mode still pauses cad__delete_layer at WaitingApproval
    let out_dwg = ws.join("strict_plan.dwg");
    fs::write(&out_dwg, "LAYER TEMP\n").unwrap();
    let out_dwg_str = out_dwg.to_string_lossy().to_string();

    let mut cfg_strict = AppConfig::default();
    cfg_strict.harness.dynamic_routing_enabled = true;
    cfg_strict.harness.dynamic_tool_limit = 12;
    cfg_strict.policy.hitl_level = HitlLevel::Strict;
    cfg_strict.mcp.servers = mock_servers_with_nonexistent_unused(&bin);

    let mcp_strict = Arc::new(McpSupervisor::new(
        cfg_strict.mcp.servers.clone(),
        Duration::from_secs(15),
        96,
    ));
    let llm_strict = Arc::new(InspectingLlm::new(
        Arc::clone(&mcp_strict),
        vec![ChatResponse {
            content: "Deleting layer in Strict mode.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("tc_strict_del".to_string()),
                name: "cad__delete_layer".to_string(),
                arguments: json!({
                    "path": out_dwg_str,
                    "layer": "TEMP"
                }),
            }],
            usage: TokenUsage::default(),
        }],
    ));

    let harness_strict = Harness::new(
        storage.clone(),
        knowledge,
        Arc::clone(&mcp_strict),
        Arc::clone(&llm_strict) as Arc<dyn LlmProvider>,
        paths.clone(),
        &cfg_strict,
    )
    .with_tool_registry(registry)
    .with_embedder(embedder);

    let strict_job = harness_strict
        .create_job(CreateJobRequest {
            title: "Strict delete layer".to_string(),
            source: "chat".to_string(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["cad".to_string()],
            user_prompt: "Delete TEMP layer".to_string(),
        })
        .unwrap();

    let paused_strict = harness_strict.run_job(&strict_job.id, None).await.unwrap();
    assert_eq!(paused_strict.status, JobStatus::WaitingApproval);
    let strict_trace =
        fs::read_to_string(paths.traces_dir.join(format!("{}.jsonl", strict_job.id))).unwrap();
    assert!(strict_trace.contains("\"approval_kind\":\"destructive_tool\""));
    mcp_strict.shutdown_all().await;
}
