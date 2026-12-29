//! Opt-in live-LLM `pass^k` (`k >= 3`) evaluation runner test.
//!
//! - In default offline CI (`EAA_LIVE_EVAL` unset), verifies `run_live_pass_k_benchmark` skips
//!   cleanly without `#[ignore]` and performs zero network calls.
//! - In opt-in live CI (`.github/workflows/eval-live-passk.yml`), when `EAA_LIVE_EVAL=1` and a
//!   provider API key env var is set, executes `k` independent live trials (default `k = 3`),
//!   writes the full JSON report to `EAA_LIVE_REPORT_PATH` (default
//!   `eval-reports/live-passk-report.json`), and validates report structure.

use std::fs;
use std::path::PathBuf;

use eval_suite::local_benchmark::{
    DEFAULT_PASS_K_TRIALS, LIVE_EVAL_ENV_FLAG, LivePassKConfig, LivePassKOutcome,
    run_live_pass_k_benchmark,
};

#[tokio::test]
async fn live_pass_k_eval_runs_when_opted_in_or_skips_cleanly() {
    let suite = std::env::var("EAA_LIVE_SUITE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "default".to_string());

    let k = std::env::var("EAA_LIVE_K")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_PASS_K_TRIALS);
    assert!(
        k >= DEFAULT_PASS_K_TRIALS,
        "EAA_LIVE_K must be >= {DEFAULT_PASS_K_TRIALS}, got {k}"
    );

    let provider_route = std::env::var("EAA_LIVE_PROVIDER")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let report_path = std::env::var("EAA_LIVE_REPORT_PATH")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("eval-reports/live-passk-report.json"));

    let outcome = run_live_pass_k_benchmark(LivePassKConfig {
        suite,
        k,
        provider_route,
        data_dir: None,
        prefer_mock_mcp_process: true,
    })
    .await
    .expect("live pass^k evaluation should not return an unexpected error");

    let live_flag_enabled = std::env::var(LIVE_EVAL_ENV_FLAG)
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .is_some_and(|v| matches!(v.as_str(), "1" | "true" | "yes"));

    match outcome {
        LivePassKOutcome::Skipped { reason } => {
            assert!(
                !live_flag_enabled
                    || reason.contains("no live API key env var is set"),
                "unexpected skip reason when {LIVE_EVAL_ENV_FLAG} is enabled: {reason}"
            );
        }
        LivePassKOutcome::Completed(report) => {
            assert_eq!(report.k, k);
            assert_eq!(report.trial_reports.len(), k);
            assert_eq!(report.total_tasks, report.task_results.len());
            assert!((0.0..=1.0).contains(&report.pass_hat_k_rate));

            if let Some(parent) = report_path.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent).expect("create report parent directory");
            }
            let rendered = serde_json::to_string_pretty(&report)
                .expect("serialize live pass^k JSON report");
            fs::write(&report_path, rendered).expect("write live pass^k JSON report");
        }
    }
}
