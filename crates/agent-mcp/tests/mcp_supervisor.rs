use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use agent_mcp::McpSupervisor;
use agent_types::McpServerConfig;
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

#[tokio::test]
async fn supervisor_lists_tools_calls_and_restarts_after_crash() {
    let bin = mock_craft_bin();
    let tmp = TempDir::new().unwrap();
    let sample_pdf = tmp.path().join("quote.pdf.txt");
    std::fs::write(&sample_pdf, "item,qty,price\nLaptop,2,1200\nMouse,5,25\n").unwrap();

    let crash_marker = tmp.path().join("crash.marker");
    let mut env = BTreeMap::new();
    env.insert("MOCK_CRASH_ONCE".to_string(), "1".to_string());
    env.insert(
        "MOCK_CRASH_MARKER".to_string(),
        crash_marker.to_string_lossy().to_string(),
    );

    let mut servers = BTreeMap::new();
    servers.insert(
        "pdf".to_string(),
        McpServerConfig {
            command: bin.to_string_lossy().to_string(),
            args: vec!["--app".to_string(), "pdf".to_string()],
            env,
            ..Default::default()
        },
    );

    let sup = McpSupervisor::new(servers, Duration::from_secs(10), 40);

    let tools = sup.list_active_tools(&["pdf".to_string()]).await.unwrap();
    assert_eq!(tools.len(), 2);
    assert!(tools.iter().any(|t| t.name == "pdf__extract_tables"));
    assert!(tools.iter().any(|t| t.name == "pdf__redact_region"));

    // First call crashes child via MOCK_CRASH_ONCE=1, Supervisor restarts and succeeds!
    let res = sup
        .call_tool(
            "pdf__extract_tables",
            json!({ "path": sample_pdf.to_string_lossy() }),
        )
        .await
        .unwrap();

    assert!(!res.is_error);
    assert!(crash_marker.exists(), "mock should have crashed once");
    let structured = res.structured.unwrap();
    assert_eq!(structured["rows"].as_array().unwrap().len(), 2);

    let health = sup.health_check("pdf").await.unwrap();
    assert!(health.alive);
    assert_eq!(health.ping_ok, Some(true));
    assert_eq!(health.restart_count, 1);

    sup.shutdown_all().await;
}

#[tokio::test]
async fn supervisor_does_not_auto_retry_non_idempotent_tool_and_uses_tools_cache() {
    let bin = mock_craft_bin();
    let tmp = TempDir::new().unwrap();
    let crash_marker = tmp.path().join("mail_crash.marker");
    let mut mail_env = BTreeMap::new();
    mail_env.insert("MOCK_CRASH_ONCE".to_string(), "1".to_string());
    mail_env.insert(
        "MOCK_CRASH_MARKER".to_string(),
        crash_marker.to_string_lossy().to_string(),
    );

    let mut servers = BTreeMap::new();
    servers.insert(
        "mail".to_string(),
        McpServerConfig {
            command: bin.to_string_lossy().to_string(),
            args: vec!["--app".to_string(), "mail".to_string()],
            env: mail_env,
            ..Default::default()
        },
    );
    servers.insert(
        "note".to_string(),
        McpServerConfig::stdio(
            bin.to_string_lossy().to_string(),
            vec!["--app".to_string(), "note".to_string()],
        ),
    );

    let sup = Arc::new(McpSupervisor::new(servers, Duration::from_secs(10), 4));

    // Concurrent list_active_tools from 4 tasks should spawn cleanly and distribute cap=4 round-robin
    let mut handles = Vec::new();
    for _ in 0..4 {
        let s = Arc::clone(&sup);
        handles.push(tokio::spawn(async move {
            s.list_active_tools(&["mail".to_string(), "note".to_string()])
                .await
                .unwrap()
        }));
    }
    for h in handles {
        let tools = h.await.unwrap();
        assert_eq!(tools.len(), 4);
        assert!(tools.iter().any(|t| t.name.starts_with("mail__")));
        assert!(tools.iter().any(|t| t.name.starts_with("note__")));
    }

    // Mutating mail__send crash must NOT auto-retry (prevents duplicate sends)
    let err = sup
        .call_tool(
            "mail__send",
            json!({ "to": "a@b.c", "subject": "Hi", "body": "Body" }),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, agent_mcp::McpError::TransportClosed));
    assert!(crash_marker.exists());

    // Subsequent explicit call after dead client cleanup succeeds
    let ok = sup
        .call_tool(
            "mail__send",
            json!({ "to": "a@b.c", "subject": "Hi", "body": "Body" }),
        )
        .await
        .unwrap();
    assert!(!ok.is_error);

    sup.shutdown_all().await;
}

#[tokio::test]
async fn dry_run_mock_validates_schema_and_never_touches_disk() {
    let bin = mock_craft_bin();
    let tmp = TempDir::new().unwrap();
    let out_file = tmp.path().join("should_not_exist.md");

    let mut servers = BTreeMap::new();
    servers.insert(
        "word".to_string(),
        McpServerConfig::stdio(
            bin.to_string_lossy().to_string(),
            vec![
                "--app".to_string(),
                "word".to_string(),
                "--dry-run".to_string(),
            ],
        ),
    );

    let sup = McpSupervisor::new(servers, Duration::from_secs(10), 40);

    // Ephemeral listing leaves no running server behind
    let ephem_tools = sup
        .list_tools_ephemeral("word", Duration::from_secs(5))
        .await
        .unwrap();
    assert!(ephem_tools.iter().any(|t| t.name == "insert_table"));
    assert!(ephem_tools.iter().any(|t| t.name == "export_pdf"));
    assert!(sup.running_servers().await.is_empty());

    // Valid dry-run call succeeds without writing output file
    let ok = sup
        .call_tool(
            "word__insert_table",
            json!({
                "output": out_file.to_string_lossy(),
                "headers": ["Item", "Qty"],
                "rows": [["Server", "2"]],
                "alignment": "center"
            }),
        )
        .await
        .unwrap();
    assert!(!ok.is_error);
    assert!(!out_file.exists(), "dry-run must never write files to disk");
    let structured = ok.structured.unwrap();
    assert_eq!(structured["dry_run"], true);
    assert_eq!(structured["validated"], true);

    // Invalid enum returns isError: true with diagnostic
    let bad_enum = sup
        .call_tool(
            "word__insert_table",
            json!({
                "output": out_file.to_string_lossy(),
                "headers": ["Item"],
                "rows": [["Server"]],
                "alignment": "diagonal"
            }),
        )
        .await
        .unwrap();
    assert!(bad_enum.is_error);
    assert!(bad_enum.text.contains("alignment"));

    sup.shutdown_all().await;
}
