use std::fs;
use std::path::PathBuf;
use std::process::Command;

use mcp_router::{AppDomain, RoutingDiagnosticReport, ToolRegistry};
use tempfile::TempDir;

fn resolve_or_build_mock_craft_mcp() -> PathBuf {
    let exe_name = if cfg!(windows) {
        "mock-craft-mcp.exe"
    } else {
        "mock-craft-mcp"
    };
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf();
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root.join("target"));
    let bin = target_dir.join("debug").join(exe_name);
    if !bin.is_file() {
        let status = Command::new("cargo")
            .args(["build", "-p", "mock-craft-mcp"])
            .current_dir(&workspace_root)
            .status()
            .expect("invoke cargo build -p mock-craft-mcp");
        assert!(status.success(), "cargo build -p mock-craft-mcp failed");
    }
    assert!(
        bin.is_file(),
        "expected mock-craft-mcp binary at {}",
        bin.display()
    );
    bin
}

#[test]
fn eaa_sync_tools_with_apps_config_and_overrides_then_diagnose_routing() {
    let mock_bin = resolve_or_build_mock_craft_mcp();
    let eaa_bin = env!("CARGO_BIN_EXE_eaa");

    let temp = TempDir::new().unwrap();
    let data_dir = temp.path().join("data");
    let cfg_dir = temp.path().join("cfg");
    fs::create_dir_all(&cfg_dir).unwrap();

    // Copy mock binary next to apps.toml so we also exercise relative `./` command resolution.
    let local_bin_name = if cfg!(windows) {
        "mock-craft-mcp.exe"
    } else {
        "mock-craft-mcp"
    };
    let local_bin = cfg_dir.join(local_bin_name);
    fs::copy(&mock_bin, &local_bin).unwrap();

    let overrides_path = cfg_dir.join("tool_overrides.toml");
    fs::write(
        &overrides_path,
        r#"
[tools."grid__write_range"]
domain = "excel"
append_description = " Ghi dữ liệu bảng tính ngân sách doanh thu Excel theo vùng ô."
tags = ["ngan sach", "doanh thu", "bang tinh", "excel"]

[tools."word__insert_table"]
domain = "word"
append_description = " Chèn bảng tổng hợp báo cáo tài chính vào tài liệu Word."
tags = ["bang bieu", "tai chinh", "bao cao"]
"#,
    )
    .unwrap();

    let apps_path = cfg_dir.join("apps.toml");
    fs::write(
        &apps_path,
        format!(
            r#"
[apps.word]
command = "./{local_bin_name}"
args = ["--app", "word"]

[apps.grid]
command = "./{local_bin_name}"
args = ["--app", "grid"]

[apps.deck]
command = "./{local_bin_name}"
args = ["--app", "deck"]

[apps.cad]
command = "./{local_bin_name}"
args = ["--app", "cad"]

[apps.pdf]
command = "./{local_bin_name}"
args = ["--app", "pdf"]
"#
        ),
    )
    .unwrap();

    // 1. Run `eaa sync-tools --config <apps.toml> --overrides <tool_overrides.toml>`
    let sync_out = Command::new(eaa_bin)
        .args([
            "--data-dir",
            data_dir.to_string_lossy().as_ref(),
            "sync-tools",
            "--config",
            apps_path.to_string_lossy().as_ref(),
            "--overrides",
            overrides_path.to_string_lossy().as_ref(),
        ])
        .output()
        .expect("run eaa sync-tools");
    let sync_stdout = String::from_utf8_lossy(&sync_out.stdout);
    let sync_stderr = String::from_utf8_lossy(&sync_out.stderr);
    assert!(
        sync_out.status.success(),
        "eaa sync-tools failed:\nstdout:\n{sync_stdout}\nstderr:\n{sync_stderr}"
    );
    assert!(
        sync_stdout.contains("Synced servers (5):"),
        "expected 5 synced servers, got:\n{sync_stdout}"
    );
    assert!(
        sync_stdout.contains("Overrides applied: 2"),
        "expected 2 overrides applied, got:\n{sync_stdout}"
    );

    let index_path = data_dir.join("tools_index.bin");
    assert!(index_path.is_file(), "tools_index.bin must exist");
    let registry = ToolRegistry::load_bincode(&index_path).unwrap();
    let grid_entry = registry.get_entry("grid__write_range").unwrap();
    assert!(grid_entry.description.contains("ngân sách doanh thu"));

    // 2. Run `eaa diagnose-routing` in table mode (Top 15 default)
    let diag_out = Command::new(eaa_bin)
        .args([
            "--data-dir",
            data_dir.to_string_lossy().as_ref(),
            "diagnose-routing",
            "ghi bảng tính ngân sách doanh thu Excel",
        ])
        .output()
        .expect("run eaa diagnose-routing");
    let diag_stdout = String::from_utf8_lossy(&diag_out.stdout);
    let diag_stderr = String::from_utf8_lossy(&diag_out.stderr);
    assert!(
        diag_out.status.success(),
        "eaa diagnose-routing failed:\nstdout:\n{diag_stdout}\nstderr:\n{diag_stderr}"
    );
    assert!(diag_stdout.contains("semantic_score"));
    assert!(diag_stdout.contains("keyword_score"));
    assert!(diag_stdout.contains("total_score"));
    assert!(diag_stdout.contains("grid__write_range"));

    // 3. Run `eaa diagnose-routing --domain word --json`
    let json_out = Command::new(eaa_bin)
        .args([
            "--data-dir",
            data_dir.to_string_lossy().as_ref(),
            "diagnose-routing",
            "chèn bảng báo cáo tài chính",
            "--domain",
            "word",
            "--top-k",
            "5",
            "--json",
        ])
        .output()
        .expect("run eaa diagnose-routing --json");
    let json_stdout = String::from_utf8_lossy(&json_out.stdout);
    let json_stderr = String::from_utf8_lossy(&json_out.stderr);
    assert!(
        json_out.status.success(),
        "eaa diagnose-routing --json failed:\nstdout:\n{json_stdout}\nstderr:\n{json_stderr}"
    );
    let report: RoutingDiagnosticReport =
        serde_json::from_str(&json_stdout).expect("parse diagnose-routing JSON");
    assert_eq!(report.filter_domain, Some(AppDomain::Word));
    assert_eq!(report.top_k, 5);
    assert!(!report.rows.is_empty());
    assert!(
        report
            .rows
            .iter()
            .take(3)
            .any(|r| r.full_name == "word__insert_table"),
        "expected word__insert_table in top 3, got: {:?}",
        report.rows
    );

    // 4. Missing index gives helpful hint to run `eaa sync-tools`
    let missing_dir = temp.path().join("empty_data");
    let missing_out = Command::new(eaa_bin)
        .args([
            "--data-dir",
            missing_dir.to_string_lossy().as_ref(),
            "diagnose-routing",
            "test",
        ])
        .output()
        .expect("run eaa diagnose-routing on missing index");
    assert!(!missing_out.status.success());
    let missing_stderr = String::from_utf8_lossy(&missing_out.stderr);
    assert!(
        missing_stderr.contains("eaa sync-tools"),
        "expected helpful eaa sync-tools hint, got:\n{missing_stderr}"
    );
}
