use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use agent_flows::{compile_graph, default_cad_qto_graph, default_media_brief_graph};
use agent_harness::verifier::verify_files;
use agent_harness::{CreateJobRequest, Harness};
use agent_knowledge::KnowledgeStore;
use agent_llm::{
    ScriptedProvider, scripted_cad_qto_responses, scripted_chat_echo,
    scripted_media_brief_responses,
};
use agent_mcp::McpSupervisor;
use agent_storage::Storage;
use agent_types::{
    AppConfig, DataPaths, FlowDefinition, JobStatus, McpServerConfig, PermissionTier,
};
use serde_json::Value;
use tempfile::TempDir;

fn mock_craft_bin() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
    let bin_name = if cfg!(windows) {
        "mock-craft-mcp.exe"
    } else {
        "mock-craft-mcp"
    };
    let candidate = workspace_root.join("target").join("debug").join(bin_name);
    let status = Command::new("cargo")
        .args(["build", "-p", "mock-craft-mcp"])
        .current_dir(workspace_root)
        .status()
        .expect("build mock-craft-mcp");
    assert!(status.success(), "mock-craft-mcp build failed");
    candidate
}

fn sample_path(rel: &str) -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
    workspace_root.join(rel)
}

fn build_cfg(apps: &[&str]) -> AppConfig {
    let bin = mock_craft_bin().to_string_lossy().to_string();
    let mut cfg = AppConfig::default();
    for app in apps {
        if *app == "board" {
            continue;
        }
        cfg.mcp.servers.insert(
            (*app).to_string(),
            McpServerConfig::stdio(bin.clone(), vec!["--app".to_string(), (*app).to_string()]),
        );
    }
    cfg
}

#[tokio::test]
async fn e2e_cad_qto_standards_quantities_and_rollback() {
    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws_cad");
    fs::create_dir_all(&ws).unwrap();

    let cfg = build_cfg(&["cad", "pdf", "grid", "word"]);
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let kb = KnowledgeStore::new(storage.clone()).unwrap();
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(10),
        40,
    ));

    let sample = sample_path("samples/cad/nha_xuong_A.dwg.txt");
    let llm = Arc::new(ScriptedProvider::new(scripted_cad_qto_responses(
        &sample.to_string_lossy(),
        &ws.to_string_lossy(),
    )));

    let flow = compile_graph(&default_cad_qto_graph()).unwrap();
    let harness = Harness::new(storage, kb, Arc::clone(&mcp), llm, paths, &cfg);
    let job = harness
        .create_job(CreateJobRequest {
            title: flow.name.clone(),
            source: "test".into(),
            flow: Some(flow.clone()),
            workspace: ws.to_string_lossy().to_string(),
            input_path: Some(sample.to_string_lossy().to_string()),
            tainted: flow.tainted_input,
            servers: flow.servers.clone(),
            user_prompt: "Check CAD drawing and extract QTO".into(),
        })
        .unwrap();

    let done = harness.run_job(&job.id, Some(&flow)).await.unwrap();
    assert_eq!(done.status, JobStatus::Completed);

    let csv_path = ws.join("khoi_luong_du_toan.csv");
    let md_path = ws.join("ban_ve_review.md");
    assert!(csv_path.exists());
    assert!(md_path.exists());

    let csv = fs::read_to_string(&csv_path).unwrap();
    assert!(csv.contains("GRAND_TOTAL,,,185400000.00"), "csv={csv}");

    let md = fs::read_to_string(&md_path).unwrap();
    assert!(md.contains("KT-01"), "md={md}");
    assert!(md.contains("Layer1"), "md={md}");
    assert!(md.contains("Phat hien 4 loi"), "md={md}");

    let restored = harness.rollback_job(&job.id).unwrap();
    assert!(!restored.is_empty());
    assert!(!csv_path.exists());
    assert!(!md_path.exists());

    mcp.shutdown_all().await;
}

#[tokio::test]
async fn e2e_media_brief_produces_verified_assets_and_waits_for_mail_approval() {
    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws_media");
    fs::create_dir_all(&ws).unwrap();

    let cfg = build_cfg(&["vector", "photo", "film", "deck", "mail"]);
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let kb = KnowledgeStore::new(storage.clone()).unwrap();
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(10),
        40,
    ));

    let sample = sample_path("samples/media/brief_tet_campaign.md");
    let llm = Arc::new(ScriptedProvider::new(scripted_media_brief_responses(
        &sample.to_string_lossy(),
        &ws.to_string_lossy(),
    )));

    let flow = compile_graph(&default_media_brief_graph()).unwrap();
    let harness = Harness::new(storage.clone(), kb, Arc::clone(&mcp), llm, paths, &cfg);
    let job = harness
        .create_job(CreateJobRequest {
            title: flow.name.clone(),
            source: "test".into(),
            flow: Some(flow.clone()),
            workspace: ws.to_string_lossy().to_string(),
            input_path: Some(sample.to_string_lossy().to_string()),
            tainted: flow.tainted_input,
            servers: flow.servers.clone(),
            user_prompt: "Produce media assets from brief".into(),
        })
        .unwrap();

    let waiting = harness.run_job(&job.id, Some(&flow)).await.unwrap();
    assert_eq!(waiting.status, JobStatus::WaitingApproval);
    let pending = storage.get_pending_approval(&job.id).unwrap().unwrap();
    assert_eq!(pending.tool_name, "mail__send");

    let completed = harness
        .approve_job(&job.id, Some("Approved for client".into()), Some(&flow))
        .await
        .unwrap();
    assert_eq!(completed.status, JobStatus::Completed);

    let expected_files = [
        "banner_1080x1080.svg",
        "banner_1200x628.svg",
        "banner_1080x1920.svg",
        "teaser_15s.srt",
        "storyboard.md",
        "review_deck.md",
    ];
    let full_paths: Vec<String> = expected_files
        .iter()
        .map(|f| {
            let p = ws.join(f);
            assert!(p.exists(), "missing output file {}", p.display());
            p.to_string_lossy().to_string()
        })
        .collect();

    let issues = verify_files(&full_paths);
    assert!(
        issues.is_empty(),
        "expected 0 domain/structural issues, got: {issues:?}"
    );

    mcp.shutdown_all().await;
}

#[tokio::test]
async fn e2e_lazy_toolset_caps_at_40_reserves_board_and_prioritizes_preferred() {
    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws_lazy");
    fs::create_dir_all(&ws).unwrap();

    let servers = vec![
        "photo".to_string(),
        "vector".to_string(),
        "fig".to_string(),
        "film".to_string(),
        "deck".to_string(),
        "mail".to_string(),
        "board".to_string(),
    ];
    let mut cfg = build_cfg(&["photo", "vector", "fig", "film", "deck", "mail"]);
    cfg.harness.max_active_tools = 40;
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let kb = KnowledgeStore::new(storage.clone()).unwrap();
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(10),
        40,
    ));

    // Run 1: no flow -> 42 MCP tools + 1 board tool + 4 builtin file tools + 3 builtin doc tools = 50 available, must cap at 40 and keep board, file & doc tools.
    let llm1 = Arc::new(ScriptedProvider::new(scripted_chat_echo("test lazy")));
    let harness1 = Harness::new(
        storage.clone(),
        kb,
        Arc::clone(&mcp),
        Arc::clone(&llm1) as Arc<dyn agent_llm::LlmProvider>,
        paths.clone(),
        &cfg,
    );
    let job1 = harness1
        .create_job(CreateJobRequest {
            title: "Lazy cap test".into(),
            source: "chat".into(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: servers.clone(),
            user_prompt: "hello".into(),
        })
        .unwrap();
    let res1 = harness1.run_job(&job1.id, None).await.unwrap();
    assert_eq!(res1.status, JobStatus::Completed);

    let reqs1 = llm1.recorded_requests();
    assert!(!reqs1.is_empty());
    for req in &reqs1 {
        assert!(req.tools.len() <= 40, "tools.len() = {}", req.tools.len());
        assert!(
            req.tools.iter().any(|t| t.name == "board__create_task"),
            "board__create_task must be reserved"
        );
        assert!(
            req.tools.iter().any(|t| t.name == "file__inspect"),
            "file__inspect must be reserved"
        );
        assert!(
            req.tools.iter().any(|t| t.name == "file__read_chunk"),
            "file__read_chunk must be reserved"
        );
    }

    let trace_raw =
        fs::read_to_string(paths.traces_dir.join(format!("{}.jsonl", job1.id))).unwrap();
    let loaded_event: Value = trace_raw
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v.get("event").and_then(|e| e.as_str()) == Some("toolset_loaded"))
        .expect("toolset_loaded trace event");
    let dropped = loaded_event["data"]["dropped"].as_array().unwrap();
    assert!(!dropped.is_empty(), "expected non-empty dropped tools");
    assert_eq!(loaded_event["data"]["available"].as_u64(), Some(57));
    assert_eq!(loaded_event["data"]["active"].as_u64(), Some(40));

    // Run 2: with preferred tool_tiers including mail__send and deck__create_deck (which were at the tail).
    let mut tool_tiers = BTreeMap::new();
    tool_tiers.insert("mail__send".to_string(), PermissionTier::ExternalSideEffect);
    tool_tiers.insert("deck__create_deck".to_string(), PermissionTier::DraftWrite);
    let flow = FlowDefinition {
        id: "preferred-test".into(),
        name: "Preferred Test".into(),
        description: "Ensure preferred tail tools stay in cap".into(),
        tainted_input: false,
        servers: servers.clone(),
        tool_tiers,
        steps: Vec::new(),
    };

    let llm2 = Arc::new(ScriptedProvider::new(scripted_chat_echo("preferred")));
    let harness2 = Harness::new(
        storage.clone(),
        KnowledgeStore::new(storage).unwrap(),
        Arc::clone(&mcp),
        Arc::clone(&llm2) as Arc<dyn agent_llm::LlmProvider>,
        paths,
        &cfg,
    );
    let job2 = harness2
        .create_job(CreateJobRequest {
            title: "Preferred cap test".into(),
            source: "flow".into(),
            flow: Some(flow.clone()),
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers,
            user_prompt: "preferred".into(),
        })
        .unwrap();
    let res2 = harness2.run_job(&job2.id, Some(&flow)).await.unwrap();
    assert_eq!(res2.status, JobStatus::Completed);

    let reqs2 = llm2.recorded_requests();
    assert!(reqs2[0].tools.len() <= 40);
    assert!(reqs2[0].tools.iter().any(|t| t.name == "mail__send"));
    assert!(reqs2[0].tools.iter().any(|t| t.name == "deck__create_deck"));
    assert!(
        reqs2[0]
            .tools
            .iter()
            .any(|t| t.name == "board__create_task")
    );

    mcp.shutdown_all().await;
}
