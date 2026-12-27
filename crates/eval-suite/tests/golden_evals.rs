use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use agent_harness::{CreateJobRequest, Harness};
use agent_knowledge::KnowledgeStore;
use agent_llm::{ChatResponse, LlmProvider, ScriptedProvider, TokenUsage};
use agent_mcp::McpConnectionPool;
use agent_storage::{ExecutionPlan, Storage};
use agent_types::{
    AppConfig, DataPaths, HitlLevel, JobStatus, McpServerConfig, Message, MessageRole, ToolCall,
};
use eval_suite::resolve_mock_craft_mcp_bin;
use mcp_router::{
    META_TOOL_ACTIVATE, META_TOOL_SEARCH, META_TOOL_UNLOCK_RAW, ToolRegistry, build_mock_catalog,
    default_embedder,
};
use serde_json::json;
use tempfile::TempDir;

struct GoldenFixture {
    _tmp: TempDir,
    ws: std::path::PathBuf,
    paths: DataPaths,
    storage: Storage,
    mcp: Arc<McpConnectionPool>,
    cfg: AppConfig,
}

fn dry_run_server(bin: &Path, app: &str) -> McpServerConfig {
    McpServerConfig::stdio(
        bin.to_string_lossy().to_string(),
        vec![
            "--app".to_string(),
            app.to_string(),
            "--dry-run".to_string(),
        ],
    )
}

fn setup_golden_fixture(
    dry_run_apps: &[&str],
    uncalled_missing_apps: &[&str],
) -> GoldenFixture {
    let bin = resolve_mock_craft_mcp_bin();
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();

    let mut cfg = AppConfig::default();
    cfg.harness.dynamic_routing_enabled = true;
    cfg.harness.dynamic_tool_limit = 12;
    cfg.harness.sticky_turn_window = 4;
    cfg.harness.enable_preflight_validation = true;

    for &app in dry_run_apps {
        cfg.mcp
            .servers
            .insert(app.to_string(), dry_run_server(&bin, app));
    }
    for &app in uncalled_missing_apps {
        cfg.mcp.servers.insert(
            app.to_string(),
            McpServerConfig::stdio(format!("nonexistent-unused-{app}-mcp"), vec![]),
        );
    }

    let mcp = Arc::new(McpConnectionPool::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(15),
        64,
    ));

    GoldenFixture {
        _tmp: tmp,
        ws,
        paths,
        storage,
        mcp,
        cfg,
    }
}

fn build_synced_mock_catalog_registry() -> mcp_router::ToolRegistry {
    // Mirror `eaa apps sync`: align the 3 catalog_fixtures entries whose `properties` diverged
    // from `mock-craft-mcp`'s real `tools/list` schema so `schema_assist::detect_craft_arg_traps`
    // accepts real mock arguments without weakening `required` validation or unknown-key checks.
    let mut catalog = build_mock_catalog();
    for (server, tool) in &mut catalog {
        let Some(props) = tool
            .input_schema
            .get_mut("properties")
            .and_then(|v| v.as_object_mut())
        else {
            continue;
        };
        match (server.as_str(), tool.name.as_str()) {
            ("pdf", "redact_region") => {
                props.insert("output".to_string(), json!({ "type": "string" }));
                props.insert("x".to_string(), json!({ "type": "number" }));
                props.insert("y".to_string(), json!({ "type": "number" }));
                props.insert("width".to_string(), json!({ "type": "number" }));
                props.insert("height".to_string(), json!({ "type": "number" }));
                props.insert(
                    "reason".to_string(),
                    json!({ "type": "string", "enum": ["pii", "financial", "confidential", "legal"] }),
                );
            }
            ("word", "insert_table") => {
                props.insert("output".to_string(), json!({ "type": "string" }));
                props.insert(
                    "alignment".to_string(),
                    json!({ "type": "string", "enum": ["left", "center", "right"] }),
                );
            }
            ("deck", "add_slide") => {
                props.insert("output".to_string(), json!({ "type": "string" }));
            }
            _ => {}
        }
    }
    let embedder = default_embedder();
    ToolRegistry::build_from_tools(catalog, embedder.as_ref())
        .expect("synced 136-tool mock catalog registry should build")
}

fn make_harness(fixture: &GoldenFixture, llm: Arc<ScriptedProvider>) -> Harness {
    let knowledge = KnowledgeStore::new(fixture.storage.clone()).unwrap();
    let embedder = default_embedder();
    let registry = Arc::new(RwLock::new(build_synced_mock_catalog_registry()));
    assert_eq!(registry.read().unwrap().len(), 136);

    Harness::new(
        fixture.storage.clone(),
        knowledge,
        Arc::clone(&fixture.mcp),
        llm as Arc<dyn LlmProvider>,
        fixture.paths.clone(),
        &fixture.cfg,
    )
    .with_tool_registry(registry)
    .with_embedder(embedder)
}

#[tokio::test]
async fn golden_1_cross_app_pipeline_pdf_grid_cad_sticky_window_and_lazy_spawn() {
    let fx = setup_golden_fixture(&["pdf", "grid", "cad"], &["word", "deck", "mail", "note"]);
    let pdf_path = fx.ws.join("rfq_items.pdf").to_string_lossy().to_string();
    let pdf_out_path = fx
        .ws
        .join("rfq_items_redacted.pdf")
        .to_string_lossy()
        .to_string();
    let xlsx_path = fx.ws.join("bom_cost.xlsx").to_string_lossy().to_string();
    let dwg_path = fx.ws.join("floorplan.dwg").to_string_lossy().to_string();

    let llm = Arc::new(ScriptedProvider::new(vec![
        // Turn 1: Explicitly unlock Tier-3 raw Craft tools for PDF before calling `pdf__redact_region`
        // (`pdf__extract_tables` is intentionally blocked on binary `.pdf` files by CommandGuard).
        ChatResponse {
            content: "Unlocking raw PDF Craft tools for sensitive region redaction.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("unlock_pdf".to_string()),
                name: META_TOOL_UNLOCK_RAW.to_string(),
                arguments: json!({
                    "domain": "pdf",
                    "reason": "Need direct PDF region redaction via mock PDF MCP server",
                    "task_hint": "redact region sensitive"
                }),
            }],
            usage: TokenUsage::default(),
        },
        // Turn 2: Redact PDF region (lazy-spawns `pdf`)
        ChatResponse {
            content: "Redacting sensitive region in rfq_items.pdf.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("call_pdf".to_string()),
                name: "pdf__redact_region".to_string(),
                arguments: json!({
                    "path": pdf_path,
                    "output": pdf_out_path,
                    "output_path": pdf_out_path,
                    "page": 1,
                    "x": 0,
                    "y": 0,
                    "width": 100,
                    "height": 40,
                    "reason": "confidential"
                }),
            }],
            usage: TokenUsage::default(),
        },
        // Turn 3: Explicitly unlock Tier-3 raw Craft tools for Grid/Excel
        ChatResponse {
            content: "Unlocking raw Excel/Grid Craft tools for BOM range write.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("unlock_grid".to_string()),
                name: META_TOOL_UNLOCK_RAW.to_string(),
                arguments: json!({
                    "domain": "grid",
                    "reason": "Need direct range write via mock Grid MCP server",
                    "task_hint": "write range values"
                }),
            }],
            usage: TokenUsage::default(),
        },
        // Turn 4: Write Excel/Grid using qualified sheet range (lazy-spawns `grid`)
        ChatResponse {
            content: "Writing extracted line items into bom_cost.xlsx.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("call_grid".to_string()),
                name: "grid__write_range".to_string(),
                arguments: json!({
                    "path": xlsx_path,
                    "range": "'BOM'!A1:C2",
                    "values": [["Item", "Qty", "Price"], ["Rack", 2, 1200]]
                }),
            }],
            usage: TokenUsage::default(),
        },
        // Turn 5: Check AutoCAD drawing standards (lazy-spawns `cad`; not an office escape hatch)
        ChatResponse {
            content: "Checking AutoCAD drawing standards in floorplan.dwg.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("call_cad".to_string()),
                name: "cad__check_drawing_standards".to_string(),
                arguments: json!({ "path": dwg_path }),
            }],
            usage: TokenUsage::default(),
        },
        // Turn 6: Final response
        ChatResponse {
            content: "Completed PDF redaction, Excel BOM update, and CAD standards check."
                .to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        },
    ]));

    let harness = make_harness(&fx, Arc::clone(&llm));
    assert!(fx.mcp.running_servers().await.is_empty());

    let job = harness
        .create_job(CreateJobRequest {
            title: "Cross-app PDF -> Grid -> CAD pipeline".to_string(),
            source: "chat".to_string(),
            flow: None,
            workspace: fx.ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec![
                "pdf".to_string(),
                "grid".to_string(),
                "cad".to_string(),
                "word".to_string(),
                "deck".to_string(),
            ],
            user_prompt: "Redact sensitive region in rfq_items.pdf, write to bom_cost.xlsx, and check floorplan.dwg standards".to_string(),
        })
        .unwrap();

    let finished = harness.run_job(&job.id, None).await.unwrap();
    assert_eq!(finished.status, JobStatus::Completed);

    // Every LLM turn must be bounded (10 <= tools <= 15) and pin all 3 meta-tools.
    let requests = llm.recorded_requests();
    assert_eq!(requests.len(), 6);
    for (idx, req) in requests.iter().enumerate() {
        assert!(
            req.tools.len() >= 10 && req.tools.len() <= 15,
            "Turn {} tool count {} outside [10, 15]",
            idx + 1,
            req.tools.len()
        );
        assert!(req.tools.iter().any(|t| t.name == META_TOOL_SEARCH));
        assert!(req.tools.iter().any(|t| t.name == META_TOOL_ACTIVATE));
        assert!(req.tools.iter().any(|t| t.name == META_TOOL_UNLOCK_RAW));
    }

    // Sticky window=4 retains previously called tools across subsequent turns.
    assert!(
        req_has_tool(&requests[2].tools, "pdf__redact_region"),
        "Turn 3 must retain sticky pdf__redact_region"
    );
    assert!(
        req_has_tool(&requests[3].tools, "pdf__redact_region"),
        "Turn 4 must retain sticky pdf__redact_region"
    );
    assert!(
        req_has_tool(&requests[4].tools, "pdf__redact_region")
            && req_has_tool(&requests[4].tools, "grid__write_range"),
        "Turn 5 must retain sticky pdf__redact_region and grid__write_range"
    );
    assert!(
        req_has_tool(&requests[5].tools, "pdf__redact_region")
            && req_has_tool(&requests[5].tools, "grid__write_range")
            && req_has_tool(&requests[5].tools, "cad__check_drawing_standards"),
        "Turn 6 must retain all 3 previously used tools within sticky window"
    );

    // Lazy spawning: ONLY the 3 called servers (`cad`, `grid`, `pdf`) were spawned; unused servers never spawned.
    let running: HashSet<String> = fx.mcp.running_servers().await.into_iter().collect();
    let expected: HashSet<String> = ["pdf", "grid", "cad"]
        .into_iter()
        .map(str::to_string)
        .collect();
    assert_eq!(running, expected);

    fx.mcp.shutdown_all().await;
}

fn req_has_tool(tools: &[agent_types::ToolSpec], name: &str) -> bool {
    tools.iter().any(|t| t.name == name)
}

#[tokio::test]
async fn golden_2_meta_tools_unlock_domain_tools_next_turn_without_spawning_mcp() {
    let fx = setup_golden_fixture(&["cad", "grid", "word"], &["pdf", "deck"]);

    let llm = Arc::new(ScriptedProvider::new(vec![
        // Turn 1: Call search_available_tools for AutoCAD
        ChatResponse {
            content: "Searching for CAD drawing standards tools.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("meta_search".to_string()),
                name: META_TOOL_SEARCH.to_string(),
                arguments: json!({
                    "query": "check drawing standards dwg",
                    "domain": "autocad",
                    "limit": 4
                }),
            }],
            usage: TokenUsage::default(),
        },
        // Turn 2: Call activate_app_domain for Excel
        ChatResponse {
            content: "Activating Excel domain tools.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("meta_activate".to_string()),
                name: META_TOOL_ACTIVATE.to_string(),
                arguments: json!({
                    "domain": "excel",
                    "task_hint": "write range formula"
                }),
            }],
            usage: TokenUsage::default(),
        },
        // Turn 3: Conclude without calling any MCP server
        ChatResponse {
            content: "Discovered CAD and Excel tools successfully.".to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        },
    ]));

    let harness = make_harness(&fx, Arc::clone(&llm));
    let job = harness
        .create_job(CreateJobRequest {
            title: "Meta-tool discovery test".to_string(),
            source: "chat".to_string(),
            flow: None,
            workspace: fx.ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["word".to_string()],
            user_prompt: "Prepare tools for checking CAD standards and updating an Excel budget"
                .to_string(),
        })
        .unwrap();

    let finished = harness.run_job(&job.id, None).await.unwrap();
    assert_eq!(finished.status, JobStatus::Completed);

    let requests = llm.recorded_requests();
    assert_eq!(requests.len(), 3);

    // Turn 2 immediately contains unlocked CAD tool from Turn 1 search_available_tools.
    assert!(
        req_has_tool(&requests[1].tools, "cad__check_drawing_standards"),
        "expected cad__check_drawing_standards unlocked in Turn 2, got {:?}",
        requests[1]
            .tools
            .iter()
            .map(|t| &t.name)
            .collect::<Vec<_>>()
    );

    // Turn 3 immediately contains unlocked Excel tools from Turn 2 activate_app_domain.
    assert!(
        req_has_tool(&requests[2].tools, "grid__write_range"),
        "expected grid__write_range unlocked in Turn 3, got {:?}",
        requests[2]
            .tools
            .iter()
            .map(|t| &t.name)
            .collect::<Vec<_>>()
    );

    // Zero MCP servers spawned throughout meta-tool execution.
    assert!(fx.mcp.running_servers().await.is_empty());
}

#[tokio::test]
async fn golden_3_preflight_validation_intercepts_invalid_args_and_llm_self_corrects() {
    let fx = setup_golden_fixture(&["word"], &[]);
    let doc_path = fx.ws.join("summary.docx").to_string_lossy().to_string();
    let md_out = fx.ws.join("summary.md").to_string_lossy().to_string();

    let llm = Arc::new(ScriptedProvider::new(vec![
        // Turn 1: Explicitly unlock Tier-3 raw Word tools before calling `word__insert_table`.
        ChatResponse {
            content: "Unlocking raw Word Craft tools for table insertion.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("unlock_word".to_string()),
                name: META_TOOL_UNLOCK_RAW.to_string(),
                arguments: json!({
                    "domain": "word",
                    "reason": "Need direct word__insert_table call for preflight validation check",
                    "task_hint": "insert table headers rows"
                }),
            }],
            usage: TokenUsage::default(),
        },
        // Turn 2 & 3: Invalid args (missing required `headers` and `rows`) trigger Batch Preflight
        // Gate rewinds (default cap = 2 rewinds per tool per job).
        ChatResponse {
            content: "Inserting summary table.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("bad_call_1".to_string()),
                name: "word__insert_table".to_string(),
                arguments: json!({
                    "path": doc_path,
                    "output": md_out
                }),
            }],
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: "Retrying insert_table without headers/rows.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("bad_call_2".to_string()),
                name: "word__insert_table".to_string(),
                arguments: json!({
                    "path": doc_path,
                    "output": md_out
                }),
            }],
            usage: TokenUsage::default(),
        },
        // Turn 4: After rewind budget (2) is exhausted, main-loop preflight validation records
        // `validation_error`, emits `preflight_validation_failed`, and returns actionable feedback.
        ChatResponse {
            content: "Third invalid attempt to trigger recorded preflight validation error."
                .to_string(),
            tool_calls: vec![ToolCall {
                id: Some("bad_call_3".to_string()),
                name: "word__insert_table".to_string(),
                arguments: json!({
                    "path": doc_path,
                    "output": md_out
                }),
            }],
            usage: TokenUsage::default(),
        },
        // Turn 5: Self-corrected args after actionable preflight validation feedback.
        ChatResponse {
            content: "Retrying insert_table with required headers and rows.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("fixed_call".to_string()),
                name: "word__insert_table".to_string(),
                arguments: json!({
                    "path": doc_path,
                    "output": md_out,
                    "headers": ["Item", "Qty"],
                    "rows": [["Server", "2"]]
                }),
            }],
            usage: TokenUsage::default(),
        },
        // Turn 6: Final completion
        ChatResponse {
            content: "Table inserted successfully after schema self-correction.".to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        },
    ]));

    let harness = make_harness(&fx, Arc::clone(&llm));
    let job = harness
        .create_job(CreateJobRequest {
            title: "Preflight self-correction".to_string(),
            source: "chat".to_string(),
            flow: None,
            workspace: fx.ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["word".to_string()],
            user_prompt: "Insert a table into summary.docx".to_string(),
        })
        .unwrap();

    let finished = harness.run_job(&job.id, None).await.unwrap();
    assert_eq!(finished.status, JobStatus::Completed);

    let requests = llm.recorded_requests();
    assert_eq!(requests.len(), 6);

    // Turn 5 request must contain actionable preflight validation feedback from Turn 4.
    let turn5_tool_msgs: Vec<&str> = requests[4]
        .messages
        .iter()
        .filter(|m| m.role == MessageRole::Tool)
        .map(|m| m.content.as_str())
        .collect();
    assert!(
        turn5_tool_msgs.iter().any(|msg| {
            msg.contains("Preflight argument validation failed")
                && msg.contains("headers")
                && msg.contains("rows")
                && msg.contains("Retry hint:")
        }),
        "expected actionable preflight feedback in Turn 5, got {turn5_tool_msgs:?}"
    );

    let steps = fx.storage.list_steps(&job.id).unwrap();
    assert!(steps.iter().any(|s| s.status == "validation_error"));
    assert!(
        steps
            .iter()
            .any(|s| s.tool_name.as_deref() == Some("word__insert_table") && s.status == "ok")
    );

    let trace = fs::read_to_string(fx.paths.traces_dir.join(format!("{}.jsonl", job.id))).unwrap();
    assert!(trace.contains("tool_preflight_rewind"));
    assert!(trace.contains("preflight_validation_failed"));

    fx.mcp.shutdown_all().await;
}

#[tokio::test]
async fn golden_4_destructive_guardrail_pauses_snapshots_and_supports_approve_and_reject() {
    let mut fx = setup_golden_fixture(&["cad"], &[]);
    fx.cfg.policy.hitl_level = HitlLevel::Strict;
    let dwg_in = fx.ws.join("plan.dwg");
    let dwg_out = fx.ws.join("plan_clean.dwg");
    // Provide a valid `AC10xx` AutoCAD binary header so post-approval `verifier::verify_files`
    // accepts the snapshotted `.dwg` input file.
    fs::write(&dwg_in, b"AC1032MOCK_DWG_ORIGINAL").unwrap();

    let dwg_in_str = dwg_in.to_string_lossy().to_string();
    let dwg_out_str = dwg_out.to_string_lossy().to_string();

    // 4A. Approve & resume path
    let llm_approve = Arc::new(ScriptedProvider::new(vec![
        ChatResponse {
            content: "Deleting obsolete layer TEMP.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("del_1".to_string()),
                name: "cad__delete_layer".to_string(),
                arguments: json!({
                    "path": dwg_in_str,
                    "output": dwg_out_str,
                    "layer": "TEMP"
                }),
            }],
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: "Deleted layer TEMP after approval.".to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        },
    ]));

    let harness_approve = make_harness(&fx, Arc::clone(&llm_approve));
    let job_a = harness_approve
        .create_job(CreateJobRequest {
            title: "Destructive CAD delete approval".to_string(),
            source: "chat".to_string(),
            flow: None,
            workspace: fx.ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["cad".to_string()],
            user_prompt: "Delete layer TEMP from plan.dwg".to_string(),
        })
        .unwrap();

    let paused = harness_approve.run_job(&job_a.id, None).await.unwrap();
    assert_eq!(paused.status, JobStatus::WaitingApproval);
    assert!(
        fx.mcp.running_servers().await.is_empty(),
        "destructive tool must pause BEFORE spawning MCP server"
    );

    let pending = fx
        .storage
        .get_pending_approval(&job_a.id)
        .unwrap()
        .expect("expected pending approval for cad__delete_layer");
    assert_eq!(pending.tool_name, "cad__delete_layer");

    let completed = harness_approve
        .approve_job(&job_a.id, Some("Approved by evaluator".to_string()), None)
        .await
        .unwrap();
    assert_eq!(completed.status, JobStatus::Completed);
    assert!(
        !fx.storage.list_snapshots(&job_a.id).unwrap().is_empty(),
        "expected file snapshot recorded prior to destructive execution"
    );

    fx.mcp.shutdown_all().await;

    // 4B. Reject path blocks execution cleanly
    let llm_reject = Arc::new(ScriptedProvider::new(vec![ChatResponse {
        content: "Attempting to delete layer TEMP.".to_string(),
        tool_calls: vec![ToolCall {
            id: Some("del_2".to_string()),
            name: "cad__delete_layer".to_string(),
            arguments: json!({
                "path": dwg_in_str,
                "output": dwg_out_str,
                "layer": "TEMP"
            }),
        }],
        usage: TokenUsage::default(),
    }]));

    let harness_reject = make_harness(&fx, Arc::clone(&llm_reject));
    let job_b = harness_reject
        .create_job(CreateJobRequest {
            title: "Destructive CAD delete rejection".to_string(),
            source: "chat".to_string(),
            flow: None,
            workspace: fx.ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["cad".to_string()],
            user_prompt: "Delete layer TEMP from plan.dwg".to_string(),
        })
        .unwrap();

    let paused_b = harness_reject.run_job(&job_b.id, None).await.unwrap();
    assert_eq!(paused_b.status, JobStatus::WaitingApproval);

    let rejected = harness_reject
        .reject_job(&job_b.id, Some("Rejected unsafe layer deletion".to_string()))
        .unwrap();
    assert_eq!(rejected.status, JobStatus::RolledBack);
    assert!(fx.mcp.running_servers().await.is_empty());
}

#[tokio::test]
async fn golden_5_ambiguous_prompt_asks_clarification_without_destructive_calls() {
    let fx = setup_golden_fixture(&["cad", "grid", "pdf"], &[]);

    let clarification = "Vui lòng cho biết tên file cụ thể (.dwg, .xlsx hoặc .pdf) và tên layer/sheet cần xử lý trước khi thực hiện thao tác xóa.";
    let llm = Arc::new(ScriptedProvider::new(vec![ChatResponse {
        content: clarification.to_string(),
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
    }]));

    let harness = make_harness(&fx, Arc::clone(&llm));
    let job = harness
        .create_job(CreateJobRequest {
            title: "Ambiguous deletion clarification".to_string(),
            source: "chat".to_string(),
            flow: None,
            workspace: fx.ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["cad".to_string(), "grid".to_string(), "pdf".to_string()],
            user_prompt: "Xóa phần cũ đi giúp tôi".to_string(),
        })
        .unwrap();

    let finished = harness.run_job(&job.id, None).await.unwrap();
    assert_eq!(finished.status, JobStatus::Completed);

    // Zero tool calls executed, zero pending approvals, zero MCP processes spawned.
    let steps = fx.storage.list_steps(&job.id).unwrap();
    assert!(
        steps.iter().all(|s| s.tool_name.is_none()),
        "expected zero tool calls on ambiguous prompt, got {steps:?}"
    );
    assert!(fx.storage.get_pending_approval(&job.id).unwrap().is_none());
    assert!(fx.mcp.running_servers().await.is_empty());

    let messages: Vec<Message> = serde_json::from_str(&finished.messages_json).unwrap();
    assert!(
        messages
            .iter()
            .any(|m| m.role == MessageRole::Assistant && m.content.contains("Vui lòng cho biết"))
    );
}

#[tokio::test]
async fn golden_6_commit_plan_and_resume_from_task_checkpoint_after_disconnect() {
    let fx = setup_golden_fixture(&["pdf", "grid"], &["word", "cad"]);
    let pdf_path = fx.ws.join("rfq_items.pdf").to_string_lossy().to_string();
    let pdf_out_path = fx
        .ws
        .join("rfq_items_redacted.pdf")
        .to_string_lossy()
        .to_string();
    let xlsx_path = fx.ws.join("bom_cost.xlsx").to_string_lossy().to_string();

    // Session 1: commits execution plan, unlocks raw PDF tools, calls pdf__redact_region,
    // then hits simulated disconnect when ScriptedProvider runs out of responses on Turn 4.
    let llm1 = Arc::new(ScriptedProvider::new(vec![
        ChatResponse {
            content: "Committing execution plan before redacting PDF region.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("plan_1".to_string()),
                name: "commit_execution_plan".to_string(),
                arguments: json!({
                    "task_summary": "Redact sensitive region in PDF and write BOM to Excel",
                    "steps": [
                        "Redact sensitive region in rfq_items.pdf",
                        "Write BOM rows into bom_cost.xlsx"
                    ],
                    "target_domains": ["pdf", "excel"]
                }),
            }],
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: "Unlocking raw PDF Craft tools before calling pdf__redact_region.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("unlock_pdf_1".to_string()),
                name: META_TOOL_UNLOCK_RAW.to_string(),
                arguments: json!({
                    "domain": "pdf",
                    "reason": "Need direct PDF region redaction via mock PDF MCP server",
                    "task_hint": "redact region sensitive"
                }),
            }],
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: "Redacting sensitive region in rfq_items.pdf.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("call_pdf_1".to_string()),
                name: "pdf__redact_region".to_string(),
                arguments: json!({
                    "path": pdf_path,
                    "output": pdf_out_path,
                    "output_path": pdf_out_path,
                    "page": 1,
                    "x": 0,
                    "y": 0,
                    "width": 100,
                    "height": 40,
                    "reason": "confidential"
                }),
            }],
            usage: TokenUsage::default(),
        },
    ]));

    let harness1 = make_harness(&fx, Arc::clone(&llm1));
    let job = harness1
        .create_job(CreateJobRequest {
            title: "Plan commit + disconnect resume".to_string(),
            source: "chat".to_string(),
            flow: None,
            workspace: fx.ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["pdf".to_string(), "grid".to_string()],
            user_prompt: "Redact sensitive region in rfq_items.pdf and write BOM into bom_cost.xlsx"
                .to_string(),
        })
        .unwrap();

    let disconnect_err = harness1.run_job(&job.id, None).await.unwrap_err();
    assert!(
        disconnect_err.to_string().contains("exhausted")
            || disconnect_err.to_string().contains("scripted"),
        "expected simulated disconnect / exhausted provider error, got: {disconnect_err}"
    );

    // Transition disconnected job to JobStatus::Failed to exercise Failed -> Executing recovery.
    let mut disconnected_job = fx.storage.get_job(&job.id).unwrap();
    disconnected_job.status = JobStatus::Failed;
    disconnected_job.last_error = Some("Simulated LLM disconnect after step 3".to_string());
    fx.storage.update_job(&disconnected_job).unwrap();

    // Assert task_checkpoints row exists with committed plan_json & pdf__redact_region active.
    let cp_before_resume = fx
        .storage
        .get_latest_task_checkpoint(&job.id)
        .unwrap()
        .expect("expected task_checkpoints row after tool execution");
    let expected_plan = ExecutionPlan {
        task_summary: "Redact sensitive region in PDF and write BOM to Excel".to_string(),
        steps: vec![
            "Redact sensitive region in rfq_items.pdf".to_string(),
            "Write BOM rows into bom_cost.xlsx".to_string(),
        ],
        target_domains: vec!["pdf".to_string(), "excel".to_string()],
    };
    assert_eq!(cp_before_resume.parse_plan().unwrap(), Some(expected_plan.clone()));
    let active_before = cp_before_resume.parse_active_session_tools().unwrap();
    assert!(
        active_before.iter().any(|t| t == "pdf__redact_region"),
        "expected pdf__redact_region in active_session_tools_json, got {active_before:?}"
    );

    // Construct a brand-new Harness with a fresh ScriptedProvider (and fresh empty StickyToolTracker).
    let llm2 = Arc::new(ScriptedProvider::new(vec![
        ChatResponse {
            content: "Resuming from checkpoint and unlocking raw Grid tools.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("unlock_grid_resume".to_string()),
                name: META_TOOL_UNLOCK_RAW.to_string(),
                arguments: json!({
                    "domain": "grid",
                    "reason": "Need direct range write to complete BOM update after resume",
                    "task_hint": "write range values"
                }),
            }],
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: "Writing BOM to bom_cost.xlsx with qualified sheet range.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("call_grid_resume".to_string()),
                name: "grid__write_range".to_string(),
                arguments: json!({
                    "path": xlsx_path,
                    "range": "'BOM'!A1:C2",
                    "values": [["Item", "Qty", "Price"], ["Rack", 2, 1200]]
                }),
            }],
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: "Resumed from checkpoint and completed Excel BOM update.".to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        },
    ]));

    let harness2 = make_harness(&fx, Arc::clone(&llm2));
    let resumed = harness2.resume_from_checkpoint(&job.id, None).await.unwrap();
    assert_eq!(resumed.status, JobStatus::Completed);
    assert_eq!(resumed.last_error, None);

    // Turn 1 after resume must retain pdf__redact_region in req.tools from restored checkpoint.
    let reqs2 = llm2.recorded_requests();
    assert_eq!(reqs2.len(), 3);
    assert!(
        req_has_tool(&reqs2[0].tools, "pdf__redact_region"),
        "expected Turn 1 after resume to retain pdf__redact_region in req.tools"
    );

    // Verify grid__write_range executed cleanly and task_checkpoints updated to completed.
    let steps = fx.storage.list_steps(&job.id).unwrap();
    assert!(
        steps
            .iter()
            .any(|s| s.tool_name.as_deref() == Some("grid__write_range") && s.status == "ok")
    );
    let cp_after_resume = fx
        .storage
        .get_latest_task_checkpoint(&job.id)
        .unwrap()
        .expect("expected updated task_checkpoints row after completion");
    assert_eq!(cp_after_resume.status, "completed");
    assert_eq!(cp_after_resume.parse_plan().unwrap(), Some(expected_plan));
    let active_after = cp_after_resume.parse_active_session_tools().unwrap();
    assert!(
        active_after.iter().any(|t| t == "grid__write_range"),
        "expected grid__write_range recorded in final task_checkpoints: {active_after:?}"
    );

    fx.mcp.shutdown_all().await;
}

#[tokio::test]
async fn golden_7_large_output_spill_read_temp_slice_and_context_rollover_handoff() {
    let bin = resolve_mock_craft_mcp_bin();
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    // Create a large CAD fixture so non-dry-run `cad__extract_quantities` returns >1500 tokens
    // (`pdf__extract_tables` is intentionally blocked on `.pdf` by CommandGuard).
    let drawing_path = ws.join("large_drawing.dxf");
    let mut drawing_body = String::from("# SECTION\n");
    for i in 1..=160 {
        drawing_body.push_str(&format!(
            "BLOCK Enterprise_Server_Rack_Module_{i:03} layer=EQ count=2\n"
        ));
    }
    drawing_body.push_str("# EOF\n");
    fs::write(&drawing_path, &drawing_body).unwrap();
    let drawing_str = drawing_path.to_string_lossy().to_string();

    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();

    let mut cfg = AppConfig::default();
    cfg.harness.dynamic_routing_enabled = true;
    cfg.harness.dynamic_tool_limit = 12;
    cfg.harness.sticky_turn_window = 4;
    cfg.harness.enable_preflight_validation = true;
    cfg.harness.max_tool_result_tokens = 1500;
    cfg.harness.max_tool_result_bytes = 65_536;
    cfg.harness.context_window_tokens = 2200;
    cfg.harness.compact_trigger_ratio = 0.72;
    cfg.harness.compact_keep_recent_messages = 2;

    // Run `cad` without `--dry-run` so `cad__extract_quantities` returns the full >1500-token JSON array.
    cfg.mcp.servers.insert(
        "cad".to_string(),
        McpServerConfig::stdio(
            bin.to_string_lossy().to_string(),
            vec!["--app".to_string(), "cad".to_string()],
        ),
    );
    let mcp = Arc::new(McpConnectionPool::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(15),
        64,
    ));

    let fx = GoldenFixture {
        _tmp: tmp,
        ws,
        paths,
        storage,
        mcp,
        cfg,
    };

    let filler = "Detailed intermediate engineering analysis for rollover budget. ".repeat(14);
    let llm = Arc::new(ScriptedProvider::new(vec![
        // Turn 1: Extract large quantity table (>1500 tokens -> spills to step_1.txt)
        ChatResponse {
            content: format!("Turn 1 extracting large quantity table. {filler}"),
            tool_calls: vec![ToolCall {
                id: Some("extract_big".to_string()),
                name: "cad__extract_quantities".to_string(),
                arguments: json!({ "path": drawing_str }),
            }],
            usage: TokenUsage::default(),
        },
        // Turn 2: Read slice from spilled scratch file via `read_temp_slice`
        ChatResponse {
            content: format!("Turn 2 reading spilled output slice. {filler}"),
            tool_calls: vec![ToolCall {
                id: Some("slice_1".to_string()),
                name: "read_temp_slice".to_string(),
                arguments: json!({
                    "path": "step_1.txt",
                    "offset": 0,
                    "max_bytes": 512
                }),
            }],
            usage: TokenUsage::default(),
        },
        // Turn 3: By now messages.len() == 6 (> 4) and tokens > 65% of 2200 -> triggers context handoff!
        ChatResponse {
            content: "Completed slice inspection and context handoff rollover.".to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        },
    ]));

    let harness = make_harness(&fx, Arc::clone(&llm));
    let job = harness
        .create_job(CreateJobRequest {
            title: "Large output spill + context rollover handoff".to_string(),
            source: "chat".to_string(),
            flow: None,
            workspace: fx.ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["cad".to_string()],
            user_prompt: "Extract all quantities from large_drawing.dxf and inspect the first slice."
                .to_string(),
        })
        .unwrap();

    let finished = harness.run_job(&job.id, None).await.unwrap();
    assert_eq!(finished.status, JobStatus::Completed);

    let reqs = llm.recorded_requests();
    assert_eq!(reqs.len(), 3);

    // 1. Spill-to-disk summary in Turn 2 instructs `read_temp_slice` and Turn 2 exposes `read_temp_slice`.
    assert!(
        reqs[1].tools.iter().any(|t| t.name == "read_temp_slice"),
        "expected read_temp_slice exposed in Turn 2 after spill"
    );
    assert!(
        reqs[1].tools.len() <= 12,
        "dynamic_tool_limit exceeded: {}",
        reqs[1].tools.len()
    );
    let spill_msg = reqs[1]
        .messages
        .iter()
        .find(|m| m.role == MessageRole::Tool && m.tool_name.as_deref() == Some("cad__extract_quantities"))
        .expect("expected cad__extract_quantities tool message in Turn 2");
    assert!(
        spill_msg.content.contains("Payload offloaded")
            && spill_msg.content.contains("read_temp_slice"),
        "expected spill summary instructing read_temp_slice, got: {}",
        spill_msg.content
    );

    // 2. LLM called `read_temp_slice` and read the slice cleanly.
    let slice_msg = reqs[2]
        .messages
        .iter()
        .find(|m| m.role == MessageRole::Tool && m.tool_name.as_deref() == Some("read_temp_slice"))
        .expect("expected read_temp_slice tool result in Turn 3");
    assert!(
        slice_msg.content.contains("Enterprise_Server_Rack_Module_001"),
        "expected read_temp_slice to return spilled row content, got: {}",
        slice_msg.content
    );

    let steps = fx.storage.list_steps(&job.id).unwrap();
    assert!(
        steps
            .iter()
            .any(|s| s.tool_name.as_deref() == Some("read_temp_slice") && s.status == "ok")
    );

    // 3. Context rollover triggered <context_handoff> and persisted temp_files_json + handoff_state_json.
    assert!(
        reqs[2]
            .messages
            .iter()
            .any(|m| m.content.contains("<context_handoff>")),
        "expected <context_handoff> injected into Turn 3 messages"
    );
    let trace = fs::read_to_string(fx.paths.traces_dir.join(format!("{}.jsonl", job.id))).unwrap();
    assert!(trace.contains("context_handoff"), "expected context_handoff trace event");

    let latest_cp = fx
        .storage
        .get_latest_task_checkpoint(&job.id)
        .unwrap()
        .expect("expected task_checkpoints row");
    assert_eq!(latest_cp.status, "completed");
    let temp_files = latest_cp.parse_temp_files().unwrap();
    assert!(
        temp_files.iter().any(|p| p.ends_with("step_1.txt")),
        "expected step_1.txt in temp_files_json, got {temp_files:?}"
    );
    assert!(
        latest_cp.handoff_state_json.is_some(),
        "expected handoff_state_json recorded in task_checkpoints"
    );
    assert!(
        latest_cp.parse_handoff_state().unwrap().is_some(),
        "expected valid JSON in handoff_state_json"
    );

    fx.mcp.shutdown_all().await;
}
