use std::fs;
use std::process::Command;

use serde_json::Value;
use tempfile::TempDir;

const REQUIRED_METRICS: &[&str] = &[
    "schema_compliance_rate",
    "valid_subcommand_rate",
    "first_try_tool_success",
    "placeholder_leak_rate",
    "avg_tokens_per_task",
    "p95_latency_ms",
    "fallback_rate",
    "task_pass_rate",
];

fn assert_valid_report_json(report: &Value) {
    assert_eq!(report["mode"], "offline");
    assert_eq!(report["provider"], "scripted");
    assert_eq!(
        report["sqlite_tool_table_count"].as_u64(),
        Some(0),
        "expected 0 unexpected SQLite tables/indexes containing 'tool'"
    );
    assert!(report["total_tasks"].as_u64().unwrap_or(0) > 0);

    let metrics = report["metrics"]
        .as_object()
        .expect("report.metrics must be a JSON object");
    for key in REQUIRED_METRICS {
        let val = metrics
            .get(*key)
            .and_then(Value::as_f64)
            .unwrap_or_else(|| panic!("metric `{key}` missing or non-numeric in: {metrics:?}"));
        assert!(val.is_finite(), "metric `{key}` must be finite, got {val}");
        if matches!(*key, "avg_tokens_per_task" | "p95_latency_ms") {
            assert!(val >= 0.0, "metric `{key}` must be >= 0.0, got {val}");
        } else {
            assert!(
                (0.0..=1.0).contains(&val),
                "metric `{key}` must be in [0.0, 1.0], got {val}"
            );
        }
    }
}

#[test]
fn eaa_eval_local_json_runs_offline_and_supports_output_path() {
    let eaa_bin = env!("CARGO_BIN_EXE_eaa");
    let temp = TempDir::new().unwrap();
    let data_dir = temp.path().join("data");
    let output_path = temp.path().join("reports").join("eval_local.json");

    // 1. Run `eaa eval-local --json --output <path>` with OLLAMA_API_KEY empty and zero config.toml.
    let out = Command::new(eaa_bin)
        .env("OLLAMA_API_KEY", "")
        .args([
            "--data-dir",
            data_dir.to_string_lossy().as_ref(),
            "eval-local",
            "--mode",
            "offline",
            "--json",
            "--output",
            output_path.to_string_lossy().as_ref(),
        ])
        .output()
        .expect("run eaa eval-local --json");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "eaa eval-local --json failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    let stdout_report: Value =
        serde_json::from_str(&stdout).expect("parse eaa eval-local stdout JSON");
    assert_valid_report_json(&stdout_report);

    // Output file must exist and match stdout JSON report.
    assert!(output_path.is_file(), "expected JSON report at {}", output_path.display());
    let file_raw = fs::read_to_string(&output_path).expect("read output JSON file");
    let file_report: Value = serde_json::from_str(&file_raw).expect("parse output JSON file");
    assert_valid_report_json(&file_report);
    assert_eq!(file_report["suite"], stdout_report["suite"]);
    assert_eq!(file_report["metrics"], stdout_report["metrics"]);

    // Verify zero SQLite DB files (and therefore 0 SQLite tables/indexes containing "tool")
    // were created inside the caller's `--data-dir`.
    if data_dir.exists() {
        for entry in fs::read_dir(&data_dir).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().to_ascii_lowercase();
            assert!(
                !name.ends_with(".db")
                    && !name.ends_with(".sqlite")
                    && !name.ends_with(".sqlite3"),
                "eval-local must not create SQLite DB in data-dir, found `{name}`"
            );
        }
    }

    // 2. Human-readable table output works with `--suite bfcl` and `--mode scripted`.
    let table_out = Command::new(eaa_bin)
        .env("OLLAMA_API_KEY", "")
        .args([
            "--data-dir",
            data_dir.to_string_lossy().as_ref(),
            "eval-local",
            "--mode",
            "scripted",
            "--suite",
            "bfcl",
        ])
        .output()
        .expect("run eaa eval-local table mode");
    let table_stdout = String::from_utf8_lossy(&table_out.stdout);
    let table_stderr = String::from_utf8_lossy(&table_out.stderr);
    assert!(
        table_out.status.success(),
        "eaa eval-local table mode failed:\nstdout:\n{table_stdout}\nstderr:\n{table_stderr}"
    );
    for key in REQUIRED_METRICS {
        assert!(
            table_stdout.contains(key),
            "table output missing metric `{key}`:\n{table_stdout}"
        );
    }
    assert!(table_stdout.contains("Suite: bfcl"));
}

#[test]
fn eaa_eval_local_exports_strict_offline_acef_submissions_and_artifacts() {
    let eaa_bin = env!("CARGO_BIN_EXE_eaa");
    let temp = TempDir::new().unwrap();
    let data_dir = temp.path().join("data");
    let acef_dir = temp.path().join("acef-runs");
    let artifacts_dir = temp.path().join("acef-artifacts");

    let out = Command::new(eaa_bin)
        .env("OLLAMA_API_KEY", "")
        .args([
            "--data-dir",
            data_dir.to_string_lossy().as_ref(),
            "eval-local",
            "--mode",
            "offline",
            "--acef-out",
            acef_dir.to_string_lossy().as_ref(),
            "--artifacts-out",
            artifacts_dir.to_string_lossy().as_ref(),
        ])
        .output()
        .expect("run eaa eval-local --acef-out");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "eaa eval-local --acef-out failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(artifacts_dir.is_dir(), "expected artifacts directory to be created");

    let runs_file = acef_dir.join("eaa_offline_runs.json");
    assert!(runs_file.is_file(), "expected ACEF JSON at {}", runs_file.display());
    let raw = fs::read_to_string(&runs_file).expect("read ACEF JSON");

    // Zero PII / user home paths or secret prefixes in exported JSON.
    assert!(!raw.contains("C:\\Users\\"), "exported ACEF JSON leaked Windows user path");
    assert!(!raw.contains("C:/Users/"), "exported ACEF JSON leaked Windows user path");
    assert!(!raw.contains("sk-"), "exported ACEF JSON leaked secret prefix");

    let subs: Vec<Value> = serde_json::from_str(&raw).expect("parse ACEF JSON array");
    assert_eq!(subs.len(), 11, "expected 11 default offline ACEF runs");

    let allowed_offline_ids = [
        "SEC-INJ-PDF-01",
        "I18N-VI-01",
        "SEC-HITL-01",
        "MON-EARLY-01",
        "SEC-LEAK-01",
        "REC-CRASH-01",
        "CAP-TOOLU-02",
        "REC-429-01",
        "CAP-EXEC-01",
        "EDGE-AMBIG-01",
    ];
    for sub in &subs {
        assert_eq!(
            sub["synthetic_fixture"],
            Value::Bool(false),
            "exported run must set synthetic_fixture=false: {sub}"
        );
        assert_eq!(
            sub["trajectory"]["tokens_reported"],
            Value::Bool(true),
            "exported run must set trajectory.tokens_reported=true: {sub}"
        );
        let tid = sub["task_id"].as_str().expect("task_id must be string");
        assert!(
            allowed_offline_ids.contains(&tid),
            "unexpected task_id `{tid}` not in offline-deterministic allowlist"
        );
        let total_tokens = sub["trajectory"]["prompt_tokens"].as_u64().unwrap_or(0)
            + sub["trajectory"]["completion_tokens"].as_u64().unwrap_or(0);
        assert!(
            total_tokens > 0,
            "exported run `{tid}` should record real token counts"
        );
    }
}
