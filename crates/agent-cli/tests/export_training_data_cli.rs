use std::fs;
use std::process::Command;

use agent_storage::{ModelAttribution, Storage};
use agent_types::{DataPaths, Job, Step, SwarmRun};
use serde_json::{Value, json};
use tempfile::TempDir;

fn seed_storage(paths: &DataPaths) {
    paths.ensure_dirs().expect("ensure dirs");
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).expect("open storage");
    let ts = "2026-12-26T09:00:00Z";

    // 1. Good standalone job with PII, secret, IP, and personal path
    let good_job: Job = serde_json::from_value(json!({
        "id": "cli-job-good",
        "title": "Prepare memo",
        "source": "cli",
        "flow_id": null,
        "workspace": "ws",
        "input_path": null,
        "status": "completed",
        "tainted": false,
        "messages_json": json!([
            {
                "role": "user",
                "content": "Send summary to alice@example.com from C:\\Users\\cuong\\notes.md (server 192.168.10.20, phone +84 912 345 678)"
            },
            {
                "role": "assistant",
                "content": "",
                "tool_calls": [{
                    "id": "call-1",
                    "name": "mail.send",
                    "arguments": {
                        "to": "alice@example.com",
                        "auth": "Bearer my_secret_token_999"
                    }
                }]
            },
            {
                "role": "tool",
                "tool_call_id": "call-1",
                "content": "ok via OLLAMA_API_KEY=ol_secret_123"
            },
            {
                "role": "assistant",
                "content": "Sent cleanly to alice@example.com."
            }
        ]).to_string(),
        "active_servers_json": "[]",
        "step_count": 1,
        "verify_attempts": 0,
        "token_in": 10,
        "token_out": 20,
        "cost_usd": 0.0,
        "last_error": null,
        "created_at": ts,
        "updated_at": ts
    }))
    .expect("deserialize good job");
    storage.create_job(&good_job).expect("create good job");

    let good_step: Step = serde_json::from_value(json!({
        "id": "cli-st-1",
        "job_id": "cli-job-good",
        "step_no": 1,
        "phase": "execute",
        "tool_name": "mail.send",
        "args_json": r#"{"to":"alice@example.com"}"#,
        "result_ref": "sent",
        "status": "ok",
        "latency_ms": 50,
        "created_at": ts
    }))
    .expect("deserialize good step");
    storage
        .insert_step_with_attribution(
            &good_step,
            Some(&ModelAttribution {
                effective_provider: Some("webllm".to_string()),
                effective_model: Some("web-model-v1".to_string()),
                requested_route: None,
                fallback_reason: None,
            }),
        )
        .expect("insert good step");

    // 2. Rejected job (command_guard_blocked)
    let blocked_job: Job = serde_json::from_value(json!({
        "id": "cli-job-blocked",
        "title": "Blocked",
        "source": "cli",
        "flow_id": null,
        "workspace": "ws",
        "input_path": null,
        "status": "completed",
        "tainted": false,
        "messages_json": json!([{"role": "user", "content": "rm -rf /"}]).to_string(),
        "active_servers_json": "[]",
        "step_count": 1,
        "verify_attempts": 0,
        "token_in": 5,
        "token_out": 5,
        "cost_usd": 0.0,
        "last_error": null,
        "created_at": ts,
        "updated_at": ts
    }))
    .expect("deserialize blocked job");
    storage.create_job(&blocked_job).expect("create blocked job");

    let blocked_step: Step = serde_json::from_value(json!({
        "id": "cli-st-blocked",
        "job_id": "cli-job-blocked",
        "step_no": 1,
        "phase": "execute",
        "tool_name": "shell.exec",
        "args_json": "{}",
        "result_ref": "blocked",
        "status": "command_guard_blocked",
        "latency_ms": 10,
        "created_at": ts
    }))
    .expect("deserialize blocked step");
    storage.insert_step(&blocked_step).expect("insert blocked step");

    // 3. Good swarm run
    let swarm_job: Job = serde_json::from_value(json!({
        "id": "cli-job-swarm",
        "title": "Swarm task",
        "source": "swarm",
        "flow_id": null,
        "workspace": "ws",
        "input_path": null,
        "status": "completed",
        "tainted": false,
        "messages_json": json!([
            {"role": "user", "content": "Analyze /Users/alice/sales.csv"},
            {"role": "assistant", "content": "Analysis complete."}
        ]).to_string(),
        "active_servers_json": "[]",
        "step_count": 1,
        "verify_attempts": 0,
        "token_in": 15,
        "token_out": 25,
        "cost_usd": 0.0,
        "last_error": null,
        "created_at": ts,
        "updated_at": ts
    }))
    .expect("deserialize swarm job");
    storage.create_job(&swarm_job).expect("create swarm job");

    let swarm_step: Step = serde_json::from_value(json!({
        "id": "cli-st-swarm",
        "job_id": "cli-job-swarm",
        "step_no": 1,
        "phase": "execute",
        "tool_name": "xlsx.analyze",
        "args_json": r#"{"path":"/Users/alice/sales.csv"}"#,
        "result_ref": "ok",
        "status": "ok",
        "latency_ms": 30,
        "created_at": ts
    }))
    .expect("deserialize swarm step");
    storage.insert_step(&swarm_step).expect("insert swarm step");

    let swarm_run: SwarmRun = serde_json::from_value(json!({
        "id": "cli-swarm-good",
        "jobId": "cli-job-swarm",
        "userPrompt": "Analyze /Users/alice/sales.csv",
        "goal": "Sales analysis",
        "status": "completed",
        "plan": null,
        "selectedSkills": [],
        "reworkRound": 0,
        "maxReworkRounds": 2,
        "evaluationScore": 90,
        "evaluationSummary": "Strong",
        "finalOutput": "Sales report ready.",
        "tokenIn": 15,
        "tokenOut": 25,
        "createdAt": ts,
        "updatedAt": ts
    }))
    .expect("deserialize good swarm");
    storage
        .create_swarm_run(&swarm_run)
        .expect("create good swarm");
}

#[test]
fn eaa_export_training_data_offline_json_and_dry_run() {
    let eaa_bin = env!("CARGO_BIN_EXE_eaa");
    let temp = TempDir::new().expect("tempdir");
    let data_dir = temp.path().join("data");
    let paths = DataPaths::from_root(data_dir.clone());
    seed_storage(&paths);

    // 1. Dry-run creates no file and returns valid JSON summary.
    let dry_out_path = temp.path().join("dry_exports").join("training.jsonl");
    let dry_res = Command::new(eaa_bin)
        .env("OLLAMA_API_KEY", "")
        .args([
            "--data-dir",
            data_dir.to_string_lossy().as_ref(),
            "export-training-data",
            "--output",
            dry_out_path.to_string_lossy().as_ref(),
            "--dry-run",
            "--json",
        ])
        .output()
        .expect("run eaa export-training-data --dry-run --json");

    let dry_stdout = String::from_utf8_lossy(&dry_res.stdout);
    let dry_stderr = String::from_utf8_lossy(&dry_res.stderr);
    assert!(
        dry_res.status.success(),
        "dry-run failed:\nstdout:\n{dry_stdout}\nstderr:\n{dry_stderr}"
    );
    assert!(!dry_out_path.exists(), "dry-run must not create output file");

    let dry_report: Value = serde_json::from_str(&dry_stdout).expect("parse dry-run JSON");
    assert_eq!(dry_report["dry_run"], true);
    assert_eq!(dry_report["exported_records"], 2);
    assert_eq!(dry_report["skipped_failed_qa"], 1);
    assert!(dry_report["redactions_applied"].as_u64().unwrap_or(0) >= 6);

    // 2. Real export writes valid, anonymized JSONL lines.
    let out_path = temp.path().join("exports").join("training.jsonl");
    let res = Command::new(eaa_bin)
        .env("OLLAMA_API_KEY", "")
        .args([
            "--data-dir",
            data_dir.to_string_lossy().as_ref(),
            "export-training-data",
            "--output",
            out_path.to_string_lossy().as_ref(),
            "--json",
        ])
        .output()
        .expect("run eaa export-training-data --json");

    let stdout = String::from_utf8_lossy(&res.stdout);
    let stderr = String::from_utf8_lossy(&res.stderr);
    assert!(
        res.status.success(),
        "export failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let report: Value = serde_json::from_str(&stdout).expect("parse export JSON");
    assert_eq!(report["dry_run"], false);
    assert_eq!(report["exported_records"], 2);

    let jsonl = fs::read_to_string(&out_path).expect("read exported jsonl");
    let lines: Vec<&str> = jsonl.lines().collect();
    assert_eq!(lines.len(), 2);

    for secret_or_pii in [
        "alice@example.com",
        "C:\\Users\\cuong",
        "/Users/alice",
        "192.168.10.20",
        "+84 912 345 678",
        "my_secret_token_999",
        "ol_secret_123",
    ] {
        assert!(
            !jsonl.contains(secret_or_pii),
            "exported JSONL leaked `{secret_or_pii}`:\n{jsonl}"
        );
    }

    for line in lines {
        let rec: Value = serde_json::from_str(line).expect("parse JSONL record");
        assert!(rec["messages"].is_array());
        assert!(rec["tools"].is_array());
        assert!(rec["metadata"].is_object());
    }
}
