use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;
use std::time::Duration;

use agent_mcp::McpConnectionPool;
use agent_types::McpServerConfig;
use eval_suite::{collect_files_recursive, resolve_mock_craft_mcp_bin};
use serde_json::json;
use tempfile::TempDir;

fn dry_run_config(bin: &std::path::Path, app: &str) -> McpServerConfig {
    McpServerConfig::stdio(
        bin.to_string_lossy().to_string(),
        vec![
            "--app".to_string(),
            app.to_string(),
            "--dry-run".to_string(),
        ],
    )
}

#[tokio::test]
async fn dry_run_pool_lazy_spawn_zero_disk_writes_schema_validation_health_and_reaper() {
    let bin = resolve_mock_craft_mcp_bin();
    let workspace = TempDir::new().unwrap();

    // Seed one existing file inside the temp workspace and verify it is never modified.
    let seed_file = workspace.path().join("existing_input.csv");
    let seed_contents = b"item,qty,price\nServer,1,2000\n";
    fs::write(&seed_file, seed_contents).unwrap();
    let seed_meta_before = fs::metadata(&seed_file).unwrap().modified().unwrap();

    let mut configs = BTreeMap::new();
    for app in ["word", "grid", "deck", "cad", "pdf"] {
        configs.insert(app.to_string(), dry_run_config(&bin, app));
    }

    let pool = Arc::new(McpConnectionPool::new(configs, Duration::from_secs(10), 64));

    // 1. Lazy spawn: 0 running servers initially.
    assert!(
        pool.running_servers().await.is_empty(),
        "expected 0 running servers before first call"
    );
    let pre_health = pool.health_check("word").await.unwrap();
    assert!(!pre_health.alive);
    assert_eq!(pre_health.ping_ok, None);
    assert_eq!(pre_health.restart_count, 0);

    // Ephemeral discovery spawns temporarily and leaves 0 running servers behind.
    let ephem_cad = pool
        .list_tools_ephemeral("cad", Duration::from_secs(5))
        .await
        .unwrap();
    assert!(ephem_cad.iter().any(|t| t.name == "draw_polyline"));
    assert!(ephem_cad.iter().any(|t| t.name == "delete_layer"));
    assert!(
        pool.running_servers().await.is_empty(),
        "ephemeral listing must leave 0 running servers"
    );

    // 2. First tool call lazily spawns ONLY `word` (1 running server).
    let out_report = workspace.path().join("never_created_report.md");
    let ok_word = pool
        .call_tool(
            "word__insert_table",
            json!({
                "output": out_report.to_string_lossy(),
                "headers": ["Item", "Qty"],
                "rows": [["Rack", "4"]],
                "alignment": "center"
            }),
        )
        .await
        .unwrap();
    assert!(!ok_word.is_error);
    let sc = ok_word.structured.unwrap();
    assert_eq!(sc["dry_run"], json!(true));
    assert_eq!(sc["app"], json!("word"));
    assert_eq!(sc["tool"], json!("insert_table"));
    assert_eq!(sc["validated"], json!(true));

    assert_eq!(
        pool.running_servers().await,
        vec!["word".to_string()],
        "expected exactly 1 running server (`word`) after first tool call"
    );

    // 3. Valid dry-run calls on other apps do not create or modify any files in temp workspace.
    let out_pdf = workspace.path().join("never_created_redacted.pdf");
    let ok_pdf = pool
        .call_tool(
            "pdf__redact_region",
            json!({
                "path": seed_file.to_string_lossy(),
                "output": out_pdf.to_string_lossy(),
                "page": 1,
                "x": 10.0,
                "y": 20.0,
                "width": 80.0,
                "height": 25.0,
                "reason": "confidential"
            }),
        )
        .await
        .unwrap();
    assert!(!ok_pdf.is_error);
    assert_eq!(ok_pdf.structured.unwrap()["dry_run"], json!(true));

    let out_cad = workspace.path().join("never_created_plan.dwg");
    let ok_cad = pool
        .call_tool(
            "cad__draw_polyline",
            json!({
                "path": workspace.path().join("missing_in.dwg").to_string_lossy(),
                "output": out_cad.to_string_lossy(),
                "layer": "A-WALL",
                "points": [{ "x": 0.0, "y": 0.0 }, { "x": 100.0, "y": 0.0 }],
                "closed": false,
                "line_type": "dashed"
            }),
        )
        .await
        .unwrap();
    assert!(!ok_cad.is_error);
    assert_eq!(ok_cad.structured.unwrap()["dry_run"], json!(true));

    let files_after = collect_files_recursive(workspace.path()).unwrap();
    assert_eq!(
        files_after,
        vec![seed_file.clone()],
        "dry-run must not create any files in temp workspace"
    );
    assert_eq!(fs::read(&seed_file).unwrap(), seed_contents);
    assert_eq!(
        fs::metadata(&seed_file).unwrap().modified().unwrap(),
        seed_meta_before
    );

    // 4. Schema validation rejection (isError: true) on bad arguments.
    // 4a. Missing required field
    let missing_arg = pool
        .call_tool(
            "word__insert_table",
            json!({
                "output": out_report.to_string_lossy(),
                "headers": ["A"]
            }),
        )
        .await
        .unwrap();
    assert!(missing_arg.is_error);
    assert!(missing_arg.text.contains("missing required parameter"));

    // 4b. Wrong JSON type (float passed for integer `page`)
    let wrong_type = pool
        .call_tool(
            "pdf__redact_region",
            json!({
                "path": "in.pdf",
                "output": out_pdf.to_string_lossy(),
                "page": 1.5,
                "x": 0,
                "y": 0,
                "width": 10,
                "height": 10
            }),
        )
        .await
        .unwrap();
    assert!(wrong_type.is_error);
    assert!(wrong_type.text.contains("invalid type"));

    // 4c. Invalid enum value
    let bad_enum = pool
        .call_tool(
            "cad__draw_polyline",
            json!({
                "path": "in.dwg",
                "output": out_cad.to_string_lossy(),
                "layer": "A-WALL",
                "points": [{ "x": 0, "y": 0 }],
                "line_type": "zigzag"
            }),
        )
        .await
        .unwrap();
    assert!(bad_enum.is_error);
    assert!(bad_enum.text.contains("invalid enum value"));

    // 5. health_check & health_check_all verify alive + ping_ok.
    let word_health = pool.health_check("word").await.unwrap();
    assert!(word_health.alive);
    assert_eq!(word_health.ping_ok, Some(true));
    assert_eq!(word_health.restart_count, 0);

    let all_health = pool.health_check_all().await;
    assert_eq!(all_health.len(), 5);
    for h in &all_health {
        match h.server_id.as_str() {
            "word" | "pdf" | "cad" => {
                assert!(h.alive, "expected {} to be alive", h.server_id);
                assert_eq!(h.ping_ok, Some(true));
            }
            "grid" | "deck" => {
                assert!(!h.alive, "expected {} to remain unspawned", h.server_id);
                assert_eq!(h.ping_ok, None);
            }
            other => panic!("unexpected server {other}"),
        }
    }

    // 6. shutdown_idle and start_idle_reaper cleanly shut down idle servers.
    tokio::time::sleep(Duration::from_millis(60)).await;
    let reaped = pool.shutdown_idle(Duration::from_millis(30)).await;
    assert_eq!(reaped, 3);
    assert!(pool.running_servers().await.is_empty());

    // Respawn `grid` in dry-run mode and let background idle reaper shut it down.
    let grid_ok = pool
        .call_tool(
            "grid__write_range",
            json!({
                "range": "A1:B2",
                "values": [["K", 10], ["M", 20]],
                "value_input_option": "user_entered"
            }),
        )
        .await
        .unwrap();
    assert!(!grid_ok.is_error);
    assert_eq!(pool.running_servers().await, vec!["grid".to_string()]);

    let reaper = pool.start_idle_reaper(Duration::from_millis(15), Duration::from_millis(25));
    tokio::time::sleep(Duration::from_millis(140)).await;
    assert!(
        pool.running_servers().await.is_empty(),
        "idle reaper should have shut down idle `grid` server"
    );
    reaper.stop().await;

    pool.shutdown_all().await;
}

#[tokio::test]
async fn crash_respawn_increments_restart_count_and_recovers() {
    let bin = resolve_mock_craft_mcp_bin();
    let marker_dir = TempDir::new().unwrap();
    let crash_marker = marker_dir.path().join("mail_crash_once.marker");

    let mut env = BTreeMap::new();
    env.insert("MOCK_CRASH_ONCE".to_string(), "1".to_string());
    env.insert(
        "MOCK_CRASH_MARKER".to_string(),
        crash_marker.to_string_lossy().to_string(),
    );

    let mut configs = BTreeMap::new();
    configs.insert(
        "mail".to_string(),
        McpServerConfig {
            command: bin.to_string_lossy().to_string(),
            args: vec!["--app".to_string(), "mail".to_string()],
            env,
            ..Default::default()
        },
    );

    let pool = McpConnectionPool::new(configs, Duration::from_secs(10), 32);
    assert!(pool.running_servers().await.is_empty());

    // First call on read-only `mail__read_inbox` triggers simulated crash (exit 1),
    // which MpcConnectionPool detects as TransportClosed, respawns, and retries.
    let res = pool.call_tool("mail__read_inbox", json!({})).await.unwrap();
    assert!(!res.is_error);
    assert!(crash_marker.exists(), "mock server should have crashed once");

    let health = pool.health_check("mail").await.unwrap();
    assert!(health.alive);
    assert_eq!(health.ping_ok, Some(true));
    assert_eq!(health.restart_count, 1);

    pool.shutdown_all().await;
}
