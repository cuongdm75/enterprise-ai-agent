use eval_suite::{
    BenchmarkMode, LocalBenchmarkConfig, available_suites, detect_placeholder_leaks,
    format_benchmark_table, run_local_benchmark, run_offline_default_benchmark,
};

fn assert_bounded_unit(label: &str, value: f64) {
    assert!(
        value.is_finite() && (0.0..=1.0).contains(&value),
        "metric `{label}` out of [0.0, 1.0]: {value}"
    );
}

#[tokio::test]
async fn offline_default_suite_returns_all_8_valid_metrics_and_zero_unexpected_sqlite_tool_objects() {
    let report = run_offline_default_benchmark()
        .await
        .expect("offline default benchmark should succeed without Ollama/internet");

    assert_eq!(report.mode, "offline");
    assert_eq!(report.provider, "scripted");
    assert_eq!(report.suite, "default");
    assert!(report.total_tasks >= 8);
    assert!(report.passed_tasks > 0);
    assert!(report.total_tool_calls > 0);
    assert_eq!(
        report.sqlite_tool_table_count, 0,
        "unexpected SQLite tables/indexes containing 'tool' detected"
    );

    let m = &report.metrics;
    assert_bounded_unit("schema_compliance_rate", m.schema_compliance_rate);
    assert_bounded_unit("valid_subcommand_rate", m.valid_subcommand_rate);
    assert_bounded_unit("first_try_tool_success", m.first_try_tool_success);
    assert_bounded_unit("placeholder_leak_rate", m.placeholder_leak_rate);
    assert_bounded_unit("fallback_rate", m.fallback_rate);
    assert_bounded_unit("task_pass_rate", m.task_pass_rate);
    assert!(m.avg_tokens_per_task.is_finite() && m.avg_tokens_per_task > 0.0);
    assert!(m.p95_latency_ms.is_finite() && m.p95_latency_ms >= 0.0);

    // Default suite includes 1 preflight retry & 1 subcommand guard recovery -> genuine non-1.0 rates!
    assert!(m.schema_compliance_rate < 1.0 && m.schema_compliance_rate > 0.5);
    assert!(m.valid_subcommand_rate < 1.0 && m.valid_subcommand_rate > 0.5);
    assert!(m.first_try_tool_success < 1.0 && m.first_try_tool_success > 0.5);
    assert_eq!(m.placeholder_leak_rate, 0.0);
    assert_eq!(m.fallback_rate, 0.0);

    // Verify JSON round-trip preserves all 8 mandatory metric keys.
    let json_str = serde_json::to_string_pretty(&report).expect("serialize benchmark report");
    let json_val: serde_json::Value = serde_json::from_str(&json_str).expect("parse JSON");
    for key in [
        "schema_compliance_rate",
        "valid_subcommand_rate",
        "first_try_tool_success",
        "placeholder_leak_rate",
        "avg_tokens_per_task",
        "p95_latency_ms",
        "fallback_rate",
        "task_pass_rate",
    ] {
        assert!(
            json_val["metrics"].get(key).is_some(),
            "missing mandatory metric key `{key}` in JSON output"
        );
    }

    // Verify human-readable table includes all 8 metric labels.
    let table = format_benchmark_table(&report);
    for key in [
        "schema_compliance_rate",
        "valid_subcommand_rate",
        "first_try_tool_success",
        "placeholder_leak_rate",
        "avg_tokens_per_task",
        "p95_latency_ms",
        "fallback_rate",
        "task_pass_rate",
    ] {
        assert!(table.contains(key), "summary table missing `{key}`:\n{table}");
    }
}

#[tokio::test]
async fn adversarial_suite_triggers_placeholder_schema_subcommand_and_fallback_detectors() {
    let report = run_local_benchmark(LocalBenchmarkConfig {
        mode: BenchmarkMode::Offline,
        suite: "adversarial".to_string(),
        provider_route: None,
        data_dir: None,
        prefer_mock_mcp_process: false,
    })
    .await
    .expect("adversarial suite should execute offline");

    assert_eq!(report.suite, "adversarial");
    assert_eq!(report.total_tasks, 3);
    assert_eq!(report.passed_tasks, 0);
    assert_eq!(report.sqlite_tool_table_count, 0);

    let m = &report.metrics;
    assert!(m.placeholder_leak_rate > 0.0, "expected placeholder leak detected");
    assert!(m.schema_compliance_rate < 1.0, "expected schema error detected");
    assert!(m.valid_subcommand_rate < 1.0, "expected invalid subcommand detected");
    assert!(m.fallback_rate > 0.0, "expected fallback event recorded");
    assert_eq!(m.task_pass_rate, 0.0);
    assert_eq!(m.first_try_tool_success, 0.0);
}

#[tokio::test]
async fn named_suites_and_in_process_mode_work_offline() {
    for suite in available_suites() {
        let report = run_local_benchmark(LocalBenchmarkConfig {
            mode: BenchmarkMode::Offline,
            suite: (*suite).to_string(),
            provider_route: None,
            data_dir: None,
            prefer_mock_mcp_process: false,
        })
        .await
        .unwrap_or_else(|e| panic!("suite `{suite}` failed: {e}"));
        assert!(report.total_tasks > 0, "suite `{suite}` returned 0 tasks");
        assert_eq!(report.sqlite_tool_table_count, 0);
        assert_bounded_unit("task_pass_rate", report.metrics.task_pass_rate);
    }

    let err = run_local_benchmark(LocalBenchmarkConfig {
        suite: "does-not-exist".to_string(),
        ..Default::default()
    })
    .await
    .expect_err("unknown suite must return Err");
    assert!(err.contains("unknown benchmark suite"));
}

#[test]
fn placeholder_leak_detector_catches_standard_tokens_without_false_positives() {
    let leaks = detect_placeholder_leaks(
        "Giá [Giá] ngày DD/MM/YYYY cho <<TEN_CTY>> - {{total}} chưa có dữ liệu công bố TODO",
    );
    assert!(leaks.contains(&"[giá]".to_string()));
    assert!(leaks.contains(&"dd/mm/yyyy".to_string()));
    assert!(leaks.contains(&"<<...>>".to_string()));
    assert!(leaks.contains(&"{{...}}".to_string()));
    assert!(leaks.contains(&"chưa có dữ liệu công bố".to_string()));
    assert!(leaks.contains(&"TODO".to_string()));

    let clean = detect_placeholder_leaks(
        "Doanh thu Q4/2026 đạt 1.500.000 USD vào ngày 26/12/2026 với biên lợi nhuận 31%.",
    );
    assert!(clean.is_empty(), "unexpected false positive leaks: {clean:?}");
}
