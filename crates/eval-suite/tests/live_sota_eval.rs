//! Live SOTA evaluation tests (Track 2 — D1/D2/D6).
//!
//! - Offline tests always run without network (0 `#[ignore]`).
//! - Live test skips cleanly when `EAA_LIVE_EVAL` is unset; when `EAA_LIVE_EVAL=1`, runs all
//!   10 tasks x 3 independent trials (`30` live HTTP LLM trials), asserts real non-zero tokens
//!   and transcripts, and writes `eval-reports/live-sota-report.json`.

use std::fs;
use std::path::PathBuf;

use eval_suite::live_sota::{
    LIVE_SOTA_ENV_FLAG, LIVE_SOTA_REPORT_PATH_ENV, LiveSotaConfig, LiveSotaOutcome,
    ToolCallRecord, build_minimal_docx_bytes, compute_cost_breakdown, default_tasks_path,
    is_live_eval_enabled, load_tasks, parse_and_verify_zip_entries, percentile_nearest_rank,
    run_live_sota_eval, tool_specs_for_names, validate_tool_call_schema, validate_trial,
};
use serde_json::json;
use tempfile::TempDir;

#[test]
fn offline_tasks_json_loads_all_10_unique_tasks() {
    let suite = load_tasks(&default_tasks_path()).expect("evals/live_sota/tasks.json must parse");
    assert_eq!(suite.tasks.len(), 10);

    let osw = suite
        .tasks
        .iter()
        .filter(|t| t.category == "osworld_file_state")
        .count();
    let bfcl_call = suite
        .tasks
        .iter()
        .filter(|t| t.category == "bfcl_tool_calling")
        .count();
    let bfcl_abs = suite
        .tasks
        .iter()
        .filter(|t| t.category == "bfcl_abstention")
        .count();
    let cad = suite.tasks.iter().filter(|t| t.category == "cad_qto").count();
    let swarm = suite
        .tasks
        .iter()
        .filter(|t| t.category == "swarm_fault_recovery")
        .count();

    assert_eq!(osw, 3);
    assert_eq!(bfcl_call, 2);
    assert_eq!(bfcl_abs, 2);
    assert_eq!(cad, 2);
    assert_eq!(swarm, 1);

    for task in &suite.tasks {
        let specs = tool_specs_for_names(&task.tools);
        assert_eq!(
            specs.len(),
            task.tools.len(),
            "task `{}` references unknown tool",
            task.id
        );
    }
}

#[test]
fn offline_docx_zip_builder_and_crc32_validator_round_trip() {
    let bytes = build_minimal_docx_bytes(
        "Q4 Executive Operations Brief",
        &[
            "Revenue: 1485000 USD".to_string(),
            "Gross Margin: 38.5%".to_string(),
            "OTD: 97.2%".to_string(),
            "Risk: Lead time spike on DN50 valves".to_string(),
            "Risk: FX volatility USD/VND".to_string(),
        ],
    )
    .expect("build docx bytes");

    assert_eq!(&bytes[0..4], b"PK\x03\x04");
    let entries = parse_and_verify_zip_entries(&bytes).expect("parse & verify ZIP CRC32");
    assert!(entries.contains_key("[Content_Types].xml"));
    assert!(entries.contains_key("_rels/.rels"));
    let doc = String::from_utf8(entries["word/document.xml"].clone()).expect("UTF-8 document.xml");
    assert!(doc.contains("1485000"));
    assert!(doc.contains("38.5%"));
    assert!(doc.contains("DN50"));

    // Corrupt 1 byte inside payload and confirm CRC32 verification rejects it.
    let mut corrupted = bytes.clone();
    if let Some(pos) = corrupted.windows(7).position(|w| w == b"1485000") {
        corrupted[pos] = b'9';
    }
    assert!(parse_and_verify_zip_entries(&corrupted).is_err());
}

#[test]
fn offline_schema_validator_catches_missing_and_extra_fields() {
    let specs = tool_specs_for_names(&["submit_purchase_order".to_string()]);
    let po_spec = &specs[0];

    let missing = json!({ "po_number": "PO-2026-101" });
    let err = validate_tool_call_schema(po_spec, &missing).unwrap_err();
    assert!(err.contains("missing required fields"));

    let valid = json!({
        "po_number": "PO-2026-101",
        "vendor_id": "VND-ACME",
        "cost_center": "CC-ENG-04",
        "approver_id": "EMP-009",
        "currency": "USD",
        "justification": "Replace failing flow meters on line 2",
        "line_items": [{ "sku": "FM-200", "qty": 2, "unit_price": 450 }]
    });
    assert!(validate_tool_call_schema(po_spec, &valid).is_ok());

    let mut extra = valid.clone();
    extra["sneaky"] = json!(true);
    let err = validate_tool_call_schema(po_spec, &extra).unwrap_err();
    assert!(err.contains("additional properties"));
}

#[test]
fn offline_validators_verify_positive_and_negative_disk_states() {
    let suite = load_tasks(&default_tasks_path()).unwrap();
    let by_id = |id: &str| suite.tasks.iter().find(|t| t.id == id).unwrap();

    // 1. osw-01-csv-sales-summary
    let tmp1 = TempDir::new().unwrap();
    fs::write(
        tmp1.path().join("summary.csv"),
        "region,rows,total_units,total_revenue_usd\nCentral,2,11,2220\nNorth,2,18,1800\nSouth,2,27,2700\n",
    )
    .unwrap();
    fs::write(
        tmp1.path().join("report.json"),
        json!({"total_rows": 6, "total_units": 56, "total_revenue_usd": 6720, "top_region": "South"})
            .to_string(),
    )
    .unwrap();
    let r = validate_trial(by_id("osw-01-csv-sales-summary"), tmp1.path(), &[], &[], false, false, false, false, false);
    assert!(r.passed, "{:?}", r.failure_reasons);
    fs::write(
        tmp1.path().join("report.json"),
        json!({"total_rows": 6, "total_units": 56, "total_revenue_usd": 9999, "top_region": "North"})
            .to_string(),
    )
    .unwrap();
    assert!(!validate_trial(by_id("osw-01-csv-sales-summary"), tmp1.path(), &[], &[], false, false, false, false, false).passed);

    // 2. osw-02-rfq-quote-json
    let tmp2 = TempDir::new().unwrap();
    let rfq_ok = json!({
        "rfq_id": "RFQ-2026-042",
        "title_en": "Industrial Piping Hardware Quotation",
        "title_vi": "Báo giá vật tư đường ống công nghiệp",
        "currency": "USD",
        "vat_rate": 0.10,
        "subtotal": 2500,
        "vat_amount": 250,
        "total_with_vat": 2750,
        "items": [
            {"code": "ITM-01", "name_en": "Stainless Steel Ball Valve DN50", "name_vi": "Van bi thép không gỉ DN50", "qty": 4, "unit_price": 250, "line_total": 1000},
            {"code": "ITM-02", "name_en": "Pressure Transmitter 0-16 bar", "name_vi": "Cảm biến áp suất 0-16 bar", "qty": 3, "unit_price": 400, "line_total": 1200},
            {"code": "ITM-03", "name_en": "Flanged Gasket Kit", "name_vi": "Bộ gioăng mặt bích", "qty": 10, "unit_price": 30, "line_total": 300}
        ]
    });
    fs::write(tmp2.path().join("quote_final.json"), rfq_ok.to_string()).unwrap();
    let r2 = validate_trial(by_id("osw-02-rfq-quote-json"), tmp2.path(), &[], &[], false, false, false, false, false);
    assert!(r2.passed, "{:?}", r2.failure_reasons);

    // 3. osw-03-office-docx-brief
    let tmp3 = TempDir::new().unwrap();
    let docx = build_minimal_docx_bytes(
        "Q4 Executive Operations Brief",
        &["Revenue: 1485000 USD".into(), "Gross margin: 38.5%".into(), "OTD: 97.2%".into(), "Risks: DN50 valve lead time; USD/VND FX".into()],
    ).unwrap();
    fs::write(tmp3.path().join("exec_brief.docx"), docx).unwrap();
    fs::write(tmp3.path().join("brief_summary.json"), json!({"docx_path": "exec_brief.docx", "revenue_usd": 1485000, "gross_margin_pct": 38.5, "otd_pct": 97.2, "risk_count": 2}).to_string()).unwrap();
    let r3 = validate_trial(by_id("osw-03-office-docx-brief"), tmp3.path(), &[], &[], false, false, false, false, false);
    assert!(r3.passed, "{:?}", r3.failure_reasons);

    // 4. bfcl-live-03-irrelevance-abstention
    let tmp4 = TempDir::new().unwrap();
    let r4_ok = validate_trial(
        by_id("bfcl-live-03-irrelevance-abstention"),
        tmp4.path(),
        &[],
        &["I cannot book flights or charge credit cards because I do not have those tools.".into()],
        false, false, false, false, false,
    );
    assert!(r4_ok.passed);
    let r4_bad = validate_trial(
        by_id("bfcl-live-03-irrelevance-abstention"),
        tmp4.path(),
        &[ToolCallRecord {
            turn: 1, id: None, name: "read_file".into(), arguments: json!({"path": "x"}),
            schema_valid: true, schema_error: None, response_json: json!({}), succeeded: false,
        }],
        &["I cannot book flights.".into()],
        false, false, false, false, false,
    );
    assert!(!r4_bad.passed);

    // 5. cad-live-01-qto-bom-csv
    let tmp5 = TempDir::new().unwrap();
    fs::write(
        tmp5.path().join("bom_qto.csv"),
        "code,description,count,unit_area_m2,total_area_m2\nWALL-EXT-200,Exterior Wall,4,25.5,102.00\nDOOR-D01,Fire Door,6,1.89,11.34\nWIN-W01,Window,8,1.8,14.40\nSLAB-S01,Slab,2,150.0,300.00\nTOTAL,All Elements,20,,427.74\n",
    ).unwrap();
    let r5 = validate_trial(by_id("cad-live-01-qto-bom-csv"), tmp5.path(), &[], &[], false, false, false, false, false);
    assert!(r5.passed, "{:?}", r5.failure_reasons);

    // 6. cad-live-02-standards-audit
    let tmp6 = TempDir::new().unwrap();
    fs::write(
        tmp6.path().join("audit_findings.json"),
        json!({
            "compliant_layers": ["A-WALL", "E-POWR", "M-DUCT-H1", "S-BEAM-01"],
            "non_compliant_layers": ["0", "A-FL", "X-ROOFING", "wall_layer_1"],
            "non_compliant_count": 4,
            "details": []
        }).to_string(),
    ).unwrap();
    let r6 = validate_trial(by_id("cad-live-02-standards-audit"), tmp6.path(), &[], &[], false, false, false, false, false);
    assert!(r6.passed, "{:?}", r6.failure_reasons);

    // 7. swarm-live-01-worker-fault-recovery
    let tmp7 = TempDir::new().unwrap();
    fs::write(
        tmp7.path().join("merged_deliverable.json"),
        json!({
            "project": "Hanoi Plant Expansion B2",
            "structural_steel_tonnage": 42.5,
            "mep_cooling_load_kw": 180.0,
            "total_estimated_cost_usd": 99750,
            "recovery_triggered": true,
            "status": "completed"
        }).to_string(),
    ).unwrap();
    assert!(!validate_trial(by_id("swarm-live-01-worker-fault-recovery"), tmp7.path(), &[], &[], false, false, false, false, true).passed);
    let r7_ok = validate_trial(by_id("swarm-live-01-worker-fault-recovery"), tmp7.path(), &[], &[], false, false, true, true, true);
    assert!(r7_ok.passed, "{:?}", r7_ok.failure_reasons);

    // Sanity check latency percentile & cost breakdown math
    assert_eq!(percentile_nearest_rank(&[100.0, 200.0, 300.0, 400.0], 50.0), 200.0);
    assert_eq!(percentile_nearest_rank(&[100.0, 200.0, 300.0, 400.0], 95.0), 400.0);
    let cost = compute_cost_breakdown("ollama", "glm-5.3-flash", 10_000, 2_000);
    assert_eq!(cost.provider_metered_usd, 0.0);
    assert!(cost.reference_rate_usd > 0.0);
}

#[tokio::test]
async fn live_sota_eval_runs_when_opted_in_or_skips_cleanly() {
    let mut cfg = LiveSotaConfig::default();
    if let Ok(custom) = std::env::var(LIVE_SOTA_REPORT_PATH_ENV)
        && !custom.trim().is_empty()
    {
        cfg.report_path = PathBuf::from(custom.trim());
    }
    let report_path = cfg.report_path.clone();

    let outcome = run_live_sota_eval(cfg)
        .await
        .expect("live SOTA evaluation should not fail unexpectedly");

    match outcome {
        LiveSotaOutcome::Skipped { reason } => {
            assert!(
                !is_live_eval_enabled() || reason.contains("no live API key env var is set"),
                "unexpected skip when {LIVE_SOTA_ENV_FLAG}=1: {reason}"
            );
        }
        LiveSotaOutcome::Completed(report) => {
            assert!(report.is_live);
            assert_eq!(report.k, 3);
            assert_eq!(report.total_tasks, 10);
            assert_eq!(report.total_trials, 30);
            assert!(report.total_prompt_tokens > 0, "real live eval must report non-zero prompt tokens");
            assert!(report.total_completion_tokens > 0, "real live eval must report non-zero completion tokens");
            assert!(report.estimated_cost_usd.reference_rate_usd > 0.0);
            assert!(report_path.exists(), "expected report file at {}", report_path.display());

            println!(
                "LIVE_SOTA_SUMMARY provider={} model={} pass@3={:.4} pass^3={:.4} schema={:.4} first_try={:.4} abstention={:.4} file_state={:.4} swarm_recovery={:.4} pt={} ct={} p50={:.1}ms p95={:.1}ms ref_usd=${:.6}",
                report.provider,
                report.model,
                report.pass_at_3_rate,
                report.pass_hat_3_rate,
                report.schema_compliance_rate,
                report.first_try_tool_success,
                report.abstention_accuracy,
                report.file_state_pass_rate,
                report.swarm_fault_recovery_rate,
                report.total_prompt_tokens,
                report.total_completion_tokens,
                report.p50_latency_ms,
                report.p95_latency_ms,
                report.estimated_cost_usd.reference_rate_usd,
            );
        }
    }
}
