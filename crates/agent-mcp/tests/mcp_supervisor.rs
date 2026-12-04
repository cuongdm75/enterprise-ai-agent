use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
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
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "pdf__extract_tables");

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

    sup.shutdown_all().await;
}
