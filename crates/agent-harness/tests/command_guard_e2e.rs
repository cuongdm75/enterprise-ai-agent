use std::collections::BTreeMap;
use std::fs;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use agent_harness::{CreateJobRequest, Harness};
use agent_knowledge::KnowledgeStore;
use agent_llm::{ChatResponse, ScriptedProvider, TokenUsage};
use agent_mcp::McpSupervisor;
use agent_storage::Storage;
use agent_types::{AppConfig, DataPaths, JobStatus, McpServerConfig, ToolCall};
use serde_json::json;
use tempfile::TempDir;

fn setup_unspawnable_harness(
    tmp: &TempDir,
    llm: Arc<ScriptedProvider>,
    enable_dynamic_router: bool,
) -> (Harness, Storage, Arc<McpSupervisor>, DataPaths) {
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let knowledge = KnowledgeStore::new(storage.clone()).unwrap();

    let mut cfg = AppConfig::default();
    cfg.harness.enable_preflight_validation = true;
    cfg.harness.dynamic_routing_enabled = enable_dynamic_router;

    // Deliberately point every server to a nonexistent executable so any accidental
    // MCP spawn/dispatch would immediately surface as a transport/spawn failure.
    let mut servers = BTreeMap::new();
    for app in ["grid", "photo", "word", "pdf", "deck"] {
        servers.insert(
            app.to_string(),
            McpServerConfig::stdio(
                "nonexistent-mcp-binary-must-never-spawn".to_string(),
                vec!["--app".to_string(), app.to_string()],
            ),
        );
    }
    cfg.mcp.servers = servers.clone();

    let mcp = Arc::new(McpSupervisor::new(servers, Duration::from_secs(5), 10));
    let mut harness = Harness::new(
        storage.clone(),
        knowledge,
        Arc::clone(&mcp),
        llm,
        paths.clone(),
        &cfg,
    );
    if enable_dynamic_router {
        let embedder = mcp_router::default_embedder();
        let registry =
            mcp_router::ToolRegistry::bundled_craft_registry(embedder.as_ref()).unwrap();
        harness = harness.with_tool_registry(Arc::new(RwLock::new(registry)));
    }
    (harness, storage, mcp, paths)
}

#[tokio::test]
async fn command_guard_blocks_all_five_domains_pre_mcp_with_zero_dispatches() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let blocked_cases = vec![
        (
            "c1",
            "grid__write_range",
            json!({
                "sheet": "Summary",
                "range": "A1:B2",
                "values": [["Item", "Value"], ["Oil", 80]]
            }),
            "grid.write_range_sheet_key",
        ),
        (
            "c2",
            "photo__list_commands",
            json!({}),
            "photo.nonexistent_tool",
        ),
        (
            "c3",
            "word__batch",
            json!({
                "doc": 1,
                "commands": [{ "command": "file.saveDocument", "params": {} }]
            }),
            "word.fake_command",
        ),
        (
            "c4",
            "pdf__extract_tables",
            json!({ "path": ws.join("report.pdf").to_string_lossy() }),
            "pdf.extract_tables_binary_pdf",
        ),
        (
            "c5",
            "deck__run_command",
            json!({ "command": "app.info", "params": {} }),
            "deck.fake_command",
        ),
    ];

    let tool_calls: Vec<ToolCall> = blocked_cases
        .iter()
        .map(|(id, name, args, _)| ToolCall {
            id: Some((*id).to_string()),
            name: (*name).to_string(),
            arguments: args.clone(),
        })
        .collect();

    let llm = Arc::new(ScriptedProvider::new(vec![
        ChatResponse {
            content: "Trying five guarded calls".to_string(),
            tool_calls,
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: "Understood the validation feedback; recording summary locally.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("ok_recover".to_string()),
                name: "file__write_text".to_string(),
                arguments: json!({
                    "path": ws.join("recovery.txt").to_string_lossy(),
                    "content": "Recovered after pre-MCP command guard feedback."
                }),
            }],
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: "Completed safely with zero MCP calls.".to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        },
    ]));

    let (harness, storage, mcp, paths) = setup_unspawnable_harness(&tmp, llm, false);
    let job = harness
        .create_job(CreateJobRequest {
            title: "Pre-MCP guard all domains".to_string(),
            source: "test".to_string(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec![
                "grid".to_string(),
                "photo".to_string(),
                "word".to_string(),
                "pdf".to_string(),
                "deck".to_string(),
            ],
            user_prompt: "Test pre-MCP command guard across all five domains.".to_string(),
        })
        .unwrap();

    let res = harness.run_job(&job.id, None).await.unwrap();
    assert_eq!(res.status, JobStatus::Completed, "last_error={:?}", res.last_error);

    let steps = storage.list_steps(&job.id).unwrap();
    assert_eq!(steps.len(), 6, "expected 5 recorded guard steps + 1 recovery step");
    assert_eq!(steps[5].status, "ok");
    for (step, (_, expected_tool, _, expected_rule)) in steps.iter().take(5).zip(blocked_cases.iter()) {
        assert_eq!(step.status, "validation_error", "step for {expected_tool}");
        assert_eq!(step.tool_name.as_deref(), Some(*expected_tool));
        let msg = step.result_ref.as_deref().unwrap_or_default();
        assert!(
            msg.contains("Pre-MCP command guard blocked"),
            "missing guard header for {expected_tool}: {msg}"
        );
        assert!(
            msg.contains(expected_rule),
            "missing rule `{expected_rule}` for {expected_tool}: {msg}"
        );
        assert!(
            msg.contains("Do NOT blindly retry"),
            "missing no-blind-retry instruction for {expected_tool}: {msg}"
        );
    }

    let telemetry = storage.list_routing_telemetry(None, 50).unwrap();
    assert!(
        telemetry.is_empty(),
        "expected 0 MCP/CLI routing telemetry rows, got {telemetry:?}"
    );

    let trace_path = paths.traces_dir.join(format!("{}.jsonl", job.id));
    let trace_text = fs::read_to_string(&trace_path).unwrap();
    let blocked_events = trace_text
        .lines()
        .filter(|l| l.contains("\"command_guard_blocked\""))
        .count();
    assert_eq!(blocked_events, 5);
    assert!(
        !trace_text.contains("nonexistent-mcp-binary"),
        "guard should prevent any MCP binary spawn attempt: {trace_text}"
    );

    mcp.shutdown_all().await;
}

#[tokio::test]
async fn command_guard_runs_before_dynamic_router_schema_lookup_and_rewind() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let llm = Arc::new(ScriptedProvider::new(vec![
        ChatResponse {
            content: "Calling nonexistent photo tool and pdf__extract_tables on .pdf".to_string(),
            tool_calls: vec![
                ToolCall {
                    id: Some("p1".to_string()),
                    name: "photo__list_commands".to_string(),
                    arguments: json!({}),
                },
                ToolCall {
                    id: Some("p2".to_string()),
                    name: "pdf__extract_tables".to_string(),
                    arguments: json!({ "path": ws.join("scan.PDF").to_string_lossy() }),
                },
            ],
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: "Corrected after guard feedback.".to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        },
    ]));

    let (harness, storage, mcp, paths) = setup_unspawnable_harness(&tmp, llm, true);
    let job = harness
        .create_job(CreateJobRequest {
            title: "Guard before dynamic schema lookup".to_string(),
            source: "test".to_string(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["photo".to_string(), "pdf".to_string()],
            user_prompt: "Test guard before schema lookup.".to_string(),
        })
        .unwrap();

    let res = harness.run_job(&job.id, None).await.unwrap();
    assert_eq!(
        res.status,
        JobStatus::Failed,
        "when all calls are blocked and no output is produced, job must fail honestly"
    );
    assert!(
        res.last_error
            .as_deref()
            .unwrap_or_default()
            .contains("All executed tool calls failed"),
        "unexpected last_error: {:?}",
        res.last_error
    );

    let steps = storage.list_steps(&job.id).unwrap();
    assert_eq!(steps.len(), 2);
    assert!(steps.iter().all(|s| s.status == "validation_error"));
    assert!(
        steps[0]
            .result_ref
            .as_deref()
            .unwrap_or_default()
            .contains("photo.nonexistent_tool")
    );
    assert!(
        steps[1]
            .result_ref
            .as_deref()
            .unwrap_or_default()
            .contains("pdf.extract_tables_binary_pdf")
    );

    let trace_text = fs::read_to_string(paths.traces_dir.join(format!("{}.jsonl", job.id))).unwrap();
    assert!(
        !trace_text.contains("\"tool_preflight_rewind\""),
        "guarded calls must record validation_error directly instead of rewinding: {trace_text}"
    );
    assert_eq!(
        trace_text
            .lines()
            .filter(|l| l.contains("\"command_guard_blocked\""))
            .count(),
        2
    );

    mcp.shutdown_all().await;
}
