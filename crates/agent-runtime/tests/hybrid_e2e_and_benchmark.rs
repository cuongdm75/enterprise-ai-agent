//! Wave 3 Independent Verification & Benchmark Suite:
//! 1. Hot-Install Integration Test (`AppDiscoveryWatcher` + `AgentRuntime` + dormant override
//!    activation + selective `routing_cache.bin` invalidation + `AppIndexUpdatedEvent` +
//!    `HierarchicalRouter` live routing).
//! 2. >= 20 Office Routing Classification Test Cases (EN/VI across Word, Excel, PowerPoint, PDF)
//!    + non-Office Craft app sanity checks (`cad`, `fig`, `mail`, `note`, `photo`, `film`,
//!    `craft-anything`).
//! 3. Legacy MCP-Only vs Adaptive Hybrid Benchmark (latency ms + schema/tool token reduction
//!    using `SchemaCompressionStats` and `select_scoped_turn_tools`).

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_mcp::McpToolInfo;
use agent_runtime::{
    AgentRuntime, AppDiscoveryConfig, AppDiscoveryWatcher, HierarchicalRouter, RoutingTier,
    TaskComplexity,
};
use agent_storage::{InstalledApp, InstalledAppStatus, Storage};
use agent_types::{DataPaths, ToolSpec};
use mcp_router::{
    ActionGroup, AppDomain, ExecutionMode, HybridRetriever, SchemaCompressionStats,
    ScopedTurnRetrievalOptions, SemanticRoutingCache, StickyToolTracker, ToolOverride,
    ToolOverrides, ToolRegistry, bundled_craft_overrides, bundled_craft_tools, default_embedder,
    select_scoped_turn_tools,
};
use serde_json::json;
use tempfile::TempDir;

/// Helper: seeds all 11 audited Craft CLI apps as `Active` in SQLite for routing matrix tests.
fn seed_all_active_craft_apps(storage: &Storage) {
    let apps = [
        ("word", "office.document", "wordcraft-cli.exe", "stdin"),
        ("grid", "office.spreadsheet", "gridcraft-cli.exe", "temp_file"),
        ("deck", "office.presentation", "deckcraft-cli.exe", "temp_file"),
        ("pdf", "office.pdf", "pdfcraft-cli.exe", "temp_file"),
        ("cad", "cad.drawing", "cadcraft-cli.exe", "temp_file"),
        ("fig", "design.ui", "figcraft-cli.exe", "temp_file"),
        ("mail", "comm.mail", "mailcraft-cli.exe", "multi_cmd"),
        ("note", "knowledge.note", "notecraft-cli.exe", "none"),
        ("photo", "media.photo", "photocraft-cli.exe", "serve"),
        ("film", "media.video", "filmcraft-cli.exe", "stdin"),
        (
            "craft-anything",
            "re.craft_anything",
            "craft-anything-cli.exe",
            "none",
        ),
    ];

    for (app_name, domain, bin_name, transport) in apps {
        let mut row = InstalledApp::new(app_name, domain, "v1-test-hash");
        row.cli_path = Some(format!(r"C:\mock-craft\{app_name}\{bin_name}"));
        row.batch_transport = transport.to_string();
        row.status = InstalledAppStatus::Active;
        storage
            .upsert_installed_app(&row)
            .expect("upsert active craft app");
    }
}

/// Test 1: End-to-end Hot-Install Integration Test.
///
/// Simulates installing `gridcraft-cli.exe` into a temp `apps_dir` while `AgentRuntime` and
/// `AppDiscoveryWatcher` are running with:
/// - a pre-existing `dormant` `grid` row in SQLite `installed_apps` (and an active `word` app),
/// - a pre-existing `dormant = true` override for `grid__write_cells` in `tool_overrides.toml`,
/// - cached entries for 2 domains (`office.spreadsheet` + `office.document`) in `routing_cache.bin`.
///
/// Verifies:
/// 1. Live `notify` watcher detects the newly dropped binary.
/// 2. SQLite `installed_apps` transitions `grid` from `Dormant` -> `Active`.
/// 3. Dormant override in `tool_overrides.toml` is activated (`dormant: false`).
/// 4. ONLY `office.spreadsheet` is invalidated in `routing_cache.bin`; `office.document` is preserved.
/// 5. `AppIndexUpdatedEvent` is emitted on the broadcast channel.
/// 6. `HierarchicalRouter` routes a spreadsheet query to the newly active `grid` CLI app.
#[tokio::test]
async fn hot_install_watcher_activates_dormant_app_selectively_invalidates_cache_and_routes() {
    // 1. Sanity-check `AgentRuntime::open` + `start_app_discovery_watcher` wiring on a temp dir.
    let runtime_smoke_dir = TempDir::new().expect("smoke tempdir");
    let smoke_rt = AgentRuntime::open(Some(runtime_smoke_dir.path().to_path_buf()))
        .expect("open smoke AgentRuntime");
    smoke_rt
        .start_app_discovery_watcher()
        .expect("AgentRuntime::start_app_discovery_watcher should succeed");
    // Calling start_app_discovery_watcher a second time must be idempotent.
    smoke_rt
        .start_app_discovery_watcher()
        .expect("second start_app_discovery_watcher call should be idempotent");
    drop(smoke_rt);

    // 2. Primary hot-install test backed by an open AgentRuntime's paths + SQLite storage,
    //    using `include_system_dirs: false` on the live `AppDiscoveryWatcher` so system-installed
    //    Craft binaries on the developer host do not interfere with selective domain invalidation.
    let temp_dir = TempDir::new().expect("tempdir");
    let runtime =
        AgentRuntime::open(Some(temp_dir.path().to_path_buf())).expect("open AgentRuntime");
    let paths = runtime.paths().clone();
    let storage = runtime.storage().clone();

    // Pre-place an active `wordcraft-cli.exe` so `office.document` remains active & unchanged.
    let word_dir = paths.apps_dir.join("word").join("0.21.0");
    fs::create_dir_all(&word_dir).expect("create word app dir");
    let word_bin = word_dir.join("wordcraft-cli.exe");
    fs::write(&word_bin, b"mock-wordcraft-cli-v0.21.0").expect("write mock word binary");

    let mut word_row = InstalledApp::new("word", "office.document", "word-init-hash");
    word_row.cli_path = Some(word_bin.to_string_lossy().to_string());
    word_row.batch_transport = "stdin".to_string();
    word_row.status = InstalledAppStatus::Active;
    storage
        .upsert_installed_app(&word_row)
        .expect("seed active word app");

    // Seed `grid` as `Dormant` (uninstalled yet).
    let mut grid_row = InstalledApp::new("grid", "office.spreadsheet", "");
    grid_row.cli_path = None;
    grid_row.batch_transport = "temp_file".to_string();
    grid_row.status = InstalledAppStatus::Dormant;
    storage
        .upsert_installed_app(&grid_row)
        .expect("seed dormant grid app");

    // Seed `tool_overrides.toml` with a dormant override for `grid` and an active override for `word`.
    let mut overrides = ToolOverrides::default();
    overrides.tools.insert(
        "grid__write_cells".to_string(),
        ToolOverride {
            description: None,
            append_description: Some("Dormant Excel bulk cell writer".to_string()),
            tags: vec!["excel_bulk".to_string(), "bang_tinh".to_string()],
            replace_tags: false,
            is_core: Some(true),
            is_destructive: None,
            domain: Some(AppDomain::Excel),
            exposure_tier: None,
            dormant: true,
        },
    );
    overrides.tools.insert(
        "word__convert".to_string(),
        ToolOverride {
            description: None,
            append_description: Some("Active Word converter".to_string()),
            tags: vec!["word_convert".to_string()],
            replace_tags: false,
            is_core: Some(true),
            is_destructive: None,
            domain: Some(AppDomain::Word),
            exposure_tier: None,
            dormant: false,
        },
    );
    overrides
        .save_to_path(&paths.tool_overrides_path())
        .expect("save initial tool_overrides.toml");

    // Create isolated watcher and run an initial fast_scan to sync `word`'s real BLAKE3 version_hash
    // BEFORE seeding `routing_cache.bin`, so only the hot-installed `grid` triggers changes later.
    let watcher = Arc::new(AppDiscoveryWatcher::with_config(
        paths.clone(),
        storage.clone(),
        AppDiscoveryConfig {
            extra_search_dirs: Vec::new(),
            extra_watch_dirs: Vec::new(),
            include_system_dirs: false,
            debounce: Duration::from_millis(80),
            probe_version_flag: false,
        },
    ));
    let baseline = watcher.fast_scan().await.expect("baseline fast_scan");
    assert!(
        baseline.discovered_apps.contains(&"word".to_string()),
        "baseline scan should detect pre-existing wordcraft-cli"
    );
    assert!(
        !baseline.discovered_apps.contains(&"grid".to_string()),
        "grid must not be discovered before hot-install"
    );

    // Confirm `grid` is still Dormant and its override is still dormant.
    assert_eq!(
        storage
            .get_installed_app("grid")
            .expect("get grid")
            .expect("grid row")
            .status,
        InstalledAppStatus::Dormant
    );
    let pre_ov =
        ToolOverrides::load_from_path(&paths.tool_overrides_path()).expect("load pre overrides");
    assert!(
        pre_ov.tools["grid__write_cells"].dormant,
        "grid override must start dormant"
    );

    // Seed `routing_cache.bin` with entries for BOTH `office.spreadsheet` (Excel) and `office.document` (Word).
    let mut cache = SemanticRoutingCache::new();
    cache.record(
        vec![1.0, 0.0, 0.0, 0.0],
        Some(AppDomain::Excel),
        vec!["grid__read_sheet".to_string()],
    );
    cache.record(
        vec![0.0, 1.0, 0.0, 0.0],
        Some(AppDomain::Word),
        vec!["word__convert".to_string()],
    );
    cache
        .save_bincode(&paths.routing_cache_path())
        .expect("save routing_cache.bin");
    assert_eq!(
        SemanticRoutingCache::load_bincode(&paths.routing_cache_path())
            .expect("verify saved cache")
            .len(),
        2
    );

    // Subscribe to `AppIndexUpdatedEvent` and start the live `notify` watcher!
    let mut rx = watcher.subscribe();
    let _watch_handle = watcher
        .start_watching()
        .expect("start live notify AppDiscoveryWatcher");
    let router = HierarchicalRouter::new(storage.clone(), Arc::clone(&watcher));

    // Give notify watcher a brief moment to settle its OS directory handle on Windows.
    tokio::time::sleep(Duration::from_millis(120)).await;

    // Simulate hot-installing `gridcraft-cli.exe` into `<apps_dir>/grid/0.22.0/gridcraft-cli.exe`.
    let grid_dir = paths.apps_dir.join("grid").join("0.22.0");
    fs::create_dir_all(&grid_dir).expect("create grid app dir");
    let grid_bin = grid_dir.join("gridcraft-cli.exe");
    fs::write(&grid_bin, b"mock-gridcraft-cli-v0.22.0").expect("drop gridcraft-cli binary");

    // Wait for `AppIndexUpdatedEvent` triggered by the live FS watcher.
    let event = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match rx.recv().await {
                Ok(evt) if evt.added_apps.contains(&"grid".to_string()) => break evt,
                Ok(_) => continue,
                Err(err) => panic!("broadcast channel error while awaiting hot-install: {err}"),
            }
        }
    })
    .await
    .expect("timed out waiting for AppIndexUpdatedEvent after hot-installing gridcraft-cli");

    assert_eq!(event.reason, "fs_watch");
    assert_eq!(event.added_apps, vec!["grid".to_string()]);
    assert_eq!(event.activated_overrides, 1);
    assert_eq!(event.invalidated_cache_entries, 1);
    assert!(
        event
            .affected_domains
            .contains(&"office.spreadsheet".to_string()),
        "affected_domains should include office.spreadsheet: {:?}",
        event.affected_domains
    );
    assert!(
        !event
            .affected_domains
            .contains(&"office.document".to_string()),
        "affected_domains must NOT include unaffected office.document: {:?}",
        event.affected_domains
    );

    // Verify SQLite `installed_apps`: `grid` transitioned from Dormant -> Active.
    let updated_grid = storage
        .get_installed_app("grid")
        .expect("query grid")
        .expect("grid row exists");
    assert_eq!(updated_grid.status, InstalledAppStatus::Active);
    assert_eq!(updated_grid.domain, "office.spreadsheet");
    assert_eq!(
        updated_grid.cli_path.as_deref(),
        Some(grid_bin.to_string_lossy().as_ref())
    );

    // Verify `tool_overrides.toml`: dormant override for `grid__write_cells` is now active.
    let reloaded_ov =
        ToolOverrides::load_from_path(&paths.tool_overrides_path()).expect("reload overrides");
    assert!(
        !reloaded_ov.tools["grid__write_cells"].dormant,
        "grid__write_cells override must be activated after hot-install"
    );
    assert!(
        !reloaded_ov.tools["word__convert"].dormant,
        "word__convert override must remain active"
    );

    // Verify `routing_cache.bin`: ONLY `office.spreadsheet` evicted; `office.document` preserved!
    let reloaded_cache = SemanticRoutingCache::load_bincode(&paths.routing_cache_path())
        .expect("reload routing_cache.bin");
    assert_eq!(
        reloaded_cache.len(),
        1,
        "only the affected domain cache entry should be invalidated"
    );
    assert_eq!(
        reloaded_cache.entries()[0].domain,
        Some(AppDomain::Word),
        "office.document (Word) cache entry must be preserved"
    );
    assert_eq!(
        reloaded_cache.entries()[0].selected_tools,
        vec!["word__convert".to_string()]
    );

    // Verify `HierarchicalRouter` routes a spreadsheet query to the newly active `grid` CLI app.
    let decision = router
        .route(
            "Create a new Q4 budget spreadsheet in Excel with 100 rows",
            &[],
        )
        .await
        .expect("route spreadsheet query after hot-install");
    assert_eq!(decision.domain_scope, "office.spreadsheet");
    assert_eq!(decision.app_name.as_deref(), Some("grid"));
    assert_eq!(
        decision.cli_path.as_deref(),
        Some(grid_bin.to_string_lossy().as_ref())
    );
    assert_eq!(decision.tier, RoutingTier::Tier2IntentComplexity);
    assert_eq!(decision.execution_mode, ExecutionMode::CliBatch);
    assert!(
        decision.est_tokens_saved > 0,
        "CLI routing should record positive estimated token savings"
    );

    // Keep `runtime` alive through the entire hot-install verification.
    assert_eq!(runtime.paths().root, paths.root);
}

/// Test 2: >= 20 Office Routing Classification Cases (EN/VI across Word, Excel, PowerPoint, PDF)
/// plus non-Office Craft App sanity checks (`cad`, `fig`, `mail`, `note`, `photo`, `film`,
/// `craft-anything`).
#[tokio::test]
async fn office_and_craft_routing_classification_matrix() {
    let temp_dir = TempDir::new().expect("tempdir");
    let paths = DataPaths::from_root(temp_dir.path().to_path_buf());
    paths.ensure_dirs().expect("ensure dirs");
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).expect("open storage");
    seed_all_active_craft_apps(&storage);

    let discovery = Arc::new(AppDiscoveryWatcher::with_config(
        paths,
        storage.clone(),
        AppDiscoveryConfig {
            include_system_dirs: false,
            probe_version_flag: false,
            debounce: Duration::from_millis(50),
            ..Default::default()
        },
    ));
    let router = HierarchicalRouter::new(storage, discovery);

    struct RoutingCase<'a> {
        id: &'a str,
        prompt: &'a str,
        files: &'a [&'a str],
        expected_domain: &'a str,
        expected_app: &'a str,
        expected_tier: RoutingTier,
        expected_mode: ExecutionMode,
        expected_complexity: Option<TaskComplexity>,
    }

    // 29 distinct EN/VI Office routing cases covering Word, Excel, PowerPoint, and PDF
    // across Tier 1 Deterministic Fast-Path, Tier 2 Inspect, Tier 2 Micro-Edit,
    // Tier 2 Create-from-Scratch/Bulk, and Multi-step Pipeline (Hybrid).
    let office_cases: &[RoutingCase<'_>] = &[
        // --- Word (office.document) ---
        RoutingCase {
            id: "word_t1_en_convert",
            prompt: "Convert quarterly_report.docx to pdf",
            files: &["quarterly_report.docx"],
            expected_domain: "office.document",
            expected_app: "word",
            expected_tier: RoutingTier::Tier1Deterministic,
            expected_mode: ExecutionMode::CliDirect,
            expected_complexity: None,
        },
        RoutingCase {
            id: "word_t1_vi_convert",
            prompt: "Chuyển đổi hop_dong.docx sang pdf",
            files: &["hop_dong.docx"],
            expected_domain: "office.document",
            expected_app: "word",
            expected_tier: RoutingTier::Tier1Deterministic,
            expected_mode: ExecutionMode::CliDirect,
            expected_complexity: None,
        },
        RoutingCase {
            id: "word_t1_en_validate",
            prompt: "Validate formatting and structure of proposal.docx",
            files: &["proposal.docx"],
            expected_domain: "office.document",
            expected_app: "word",
            expected_tier: RoutingTier::Tier1Deterministic,
            expected_mode: ExecutionMode::CliDirect,
            expected_complexity: None,
        },
        RoutingCase {
            id: "word_t2_en_inspect",
            prompt: "Read the outline and headings of spec.docx",
            files: &["spec.docx"],
            expected_domain: "office.document",
            expected_app: "word",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::CliDirect,
            expected_complexity: Some(TaskComplexity::Inspect),
        },
        RoutingCase {
            id: "word_t2_en_micro_edit",
            prompt: "Fix typo in paragraph 3 of memo.docx",
            files: &["memo.docx"],
            expected_domain: "office.document",
            expected_app: "word",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::McpStateful,
            expected_complexity: Some(TaskComplexity::MicroEdit),
        },
        RoutingCase {
            id: "word_t2_vi_micro_edit",
            prompt: "Sửa chữ trong đoạn mở đầu của văn bản word",
            files: &[],
            expected_domain: "office.document",
            expected_app: "word",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::McpStateful,
            expected_complexity: Some(TaskComplexity::MicroEdit),
        },
        RoutingCase {
            id: "word_t2_en_create_scratch",
            prompt: "Create a new document for Q4 executive report in Word",
            files: &[],
            expected_domain: "office.document",
            expected_app: "word",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::CliBatch,
            expected_complexity: Some(TaskComplexity::CreateOrBulk),
        },
        RoutingCase {
            id: "word_t2_vi_create_scratch",
            prompt: "Tạo báo cáo word tổng kết doanh thu năm 2026",
            files: &[],
            expected_domain: "office.document",
            expected_app: "word",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::CliBatch,
            expected_complexity: Some(TaskComplexity::CreateOrBulk),
        },
        RoutingCase {
            id: "word_t2_en_hybrid_pipeline",
            prompt: "Read sections of contract.docx and then update the appendix",
            files: &["contract.docx"],
            expected_domain: "office.document",
            expected_app: "word",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::Hybrid,
            expected_complexity: Some(TaskComplexity::MultiStepPipeline),
        },
        // --- Excel (office.spreadsheet) ---
        RoutingCase {
            id: "excel_t1_en_convert",
            prompt: "Convert sales_q4.xlsx to csv",
            files: &["sales_q4.xlsx"],
            expected_domain: "office.spreadsheet",
            expected_app: "grid",
            expected_tier: RoutingTier::Tier1Deterministic,
            expected_mode: ExecutionMode::CliDirect,
            expected_complexity: None,
        },
        RoutingCase {
            id: "excel_t1_en_bulk_export",
            prompt: "Bulk export all worksheets from ledger.xlsx",
            files: &["ledger.xlsx"],
            expected_domain: "office.spreadsheet",
            expected_app: "grid",
            expected_tier: RoutingTier::Tier1Deterministic,
            expected_mode: ExecutionMode::CliBatch,
            expected_complexity: Some(TaskComplexity::CreateOrBulk),
        },
        RoutingCase {
            id: "excel_t1_en_check_formula",
            prompt: "Check formula integrity in budget.xlsx",
            files: &["budget.xlsx"],
            expected_domain: "office.spreadsheet",
            expected_app: "grid",
            expected_tier: RoutingTier::Tier1Deterministic,
            expected_mode: ExecutionMode::CliDirect,
            expected_complexity: None,
        },
        RoutingCase {
            id: "excel_t2_en_inspect",
            prompt: "List sheet names and summary of revenue.xlsx",
            files: &["revenue.xlsx"],
            expected_domain: "office.spreadsheet",
            expected_app: "grid",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::CliDirect,
            expected_complexity: Some(TaskComplexity::Inspect),
        },
        RoutingCase {
            id: "excel_t2_en_micro_edit",
            prompt: "Change cell B12 to 45000 in forecast.xlsx",
            files: &["forecast.xlsx"],
            expected_domain: "office.spreadsheet",
            expected_app: "grid",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::McpStateful,
            expected_complexity: Some(TaskComplexity::MicroEdit),
        },
        RoutingCase {
            id: "excel_t2_en_create_bulk",
            prompt: "Create a new spreadsheet with 100 rows of payroll data in Excel",
            files: &[],
            expected_domain: "office.spreadsheet",
            expected_app: "grid",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::CliBatch,
            expected_complexity: Some(TaskComplexity::CreateOrBulk),
        },
        RoutingCase {
            id: "excel_t2_vi_create_bulk",
            prompt: "Tạo bảng tính doanh thu hàng loạt theo tháng trong Excel",
            files: &[],
            expected_domain: "office.spreadsheet",
            expected_app: "grid",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::CliBatch,
            expected_complexity: Some(TaskComplexity::CreateOrBulk),
        },
        RoutingCase {
            id: "excel_t2_vi_hybrid_pipeline",
            prompt: "Đọc và cập nhật dữ liệu trong bảng tính chi_phi.xlsx sau đó tính tổng",
            files: &["chi_phi.xlsx"],
            expected_domain: "office.spreadsheet",
            expected_app: "grid",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::Hybrid,
            expected_complexity: Some(TaskComplexity::MultiStepPipeline),
        },
        // --- PowerPoint (office.presentation) ---
        RoutingCase {
            id: "deck_t1_en_render",
            prompt: "Render preview png of all slides in pitch.pptx",
            files: &["pitch.pptx"],
            expected_domain: "office.presentation",
            expected_app: "deck",
            expected_tier: RoutingTier::Tier1Deterministic,
            expected_mode: ExecutionMode::CliDirect,
            expected_complexity: None,
        },
        RoutingCase {
            id: "deck_t1_vi_export_pdf",
            prompt: "Xuất pdf từ bài trình chiếu slides_q4.pptx",
            files: &["slides_q4.pptx"],
            expected_domain: "office.presentation",
            expected_app: "deck",
            expected_tier: RoutingTier::Tier1Deterministic,
            expected_mode: ExecutionMode::CliDirect,
            expected_complexity: None,
        },
        RoutingCase {
            id: "deck_t2_en_inspect",
            prompt: "Inspect slide titles and speaker notes in deck.pptx",
            files: &["deck.pptx"],
            expected_domain: "office.presentation",
            expected_app: "deck",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::CliDirect,
            expected_complexity: Some(TaskComplexity::Inspect),
        },
        RoutingCase {
            id: "deck_t2_en_micro_edit",
            prompt: "Rename slide 2 heading in roadmap.pptx",
            files: &["roadmap.pptx"],
            expected_domain: "office.presentation",
            expected_app: "deck",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::McpStateful,
            expected_complexity: Some(TaskComplexity::MicroEdit),
        },
        RoutingCase {
            id: "deck_t2_en_create_bulk",
            prompt: "Create a new presentation with 12 slides for board review in PowerPoint",
            files: &[],
            expected_domain: "office.presentation",
            expected_app: "deck",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::CliBatch,
            expected_complexity: Some(TaskComplexity::CreateOrBulk),
        },
        RoutingCase {
            id: "deck_t2_en_hybrid_pipeline",
            prompt: "Inspect slide layout in review.pptx and then apply unified styling",
            files: &["review.pptx"],
            expected_domain: "office.presentation",
            expected_app: "deck",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::Hybrid,
            expected_complexity: Some(TaskComplexity::MultiStepPipeline),
        },
        // --- PDF (office.pdf) ---
        RoutingCase {
            id: "pdf_t1_en_merge",
            prompt: "Merge invoice_1.pdf and invoice_2.pdf into Q4.pdf",
            files: &["invoice_1.pdf", "invoice_2.pdf"],
            expected_domain: "office.pdf",
            expected_app: "pdf",
            expected_tier: RoutingTier::Tier1Deterministic,
            expected_mode: ExecutionMode::CliDirect,
            expected_complexity: None,
        },
        RoutingCase {
            id: "pdf_t1_vi_split",
            prompt: "Tách trang 1 đến 5 của tài liệu contract.pdf",
            files: &["contract.pdf"],
            expected_domain: "office.pdf",
            expected_app: "pdf",
            expected_tier: RoutingTier::Tier1Deterministic,
            expected_mode: ExecutionMode::CliDirect,
            expected_complexity: None,
        },
        RoutingCase {
            id: "pdf_t1_vi_extract",
            prompt: "Trích xuất nội dung từ báo cáo annual.pdf",
            files: &["annual.pdf"],
            expected_domain: "office.pdf",
            expected_app: "pdf",
            expected_tier: RoutingTier::Tier1Deterministic,
            expected_mode: ExecutionMode::CliDirect,
            expected_complexity: None,
        },
        RoutingCase {
            id: "pdf_t1_en_audit",
            prompt: "Audit pdf accessibility and fonts in brochure.pdf",
            files: &["brochure.pdf"],
            expected_domain: "office.pdf",
            expected_app: "pdf",
            expected_tier: RoutingTier::Tier1Deterministic,
            expected_mode: ExecutionMode::CliDirect,
            expected_complexity: None,
        },
        RoutingCase {
            id: "pdf_t2_en_inspect",
            prompt: "Inspect page count and metadata of manual.pdf",
            files: &["manual.pdf"],
            expected_domain: "office.pdf",
            expected_app: "pdf",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::CliDirect,
            expected_complexity: Some(TaskComplexity::Inspect),
        },
        RoutingCase {
            id: "pdf_t2_en_hybrid_pipeline",
            prompt: "Read tables from pdf to excel workflow",
            files: &["report.pdf"],
            expected_domain: "office.pdf",
            expected_app: "pdf",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::Hybrid,
            expected_complexity: Some(TaskComplexity::MultiStepPipeline),
        },
    ];

    assert!(
        office_cases.len() >= 20,
        "must have at least 20 Office routing test cases"
    );

    // Non-Office Craft app sanity checks across cad, fig, mail, note, photo, film, craft-anything.
    let non_office_cases: &[RoutingCase<'_>] = &[
        RoutingCase {
            id: "cad_t2_create_batch",
            prompt: "Create a new floorplan drawing in CAD",
            files: &[],
            expected_domain: "cad.drawing",
            expected_app: "cad",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::CliBatch,
            expected_complexity: Some(TaskComplexity::CreateOrBulk),
        },
        RoutingCase {
            id: "fig_t2_heavy_micro_edit_hybrid",
            prompt: "Fix typo on submit button label in FigCraft",
            files: &[],
            expected_domain: "design.ui",
            expected_app: "fig",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::Hybrid,
            expected_complexity: Some(TaskComplexity::MicroEdit),
        },
        RoutingCase {
            id: "fig_t2_create_batch",
            prompt: "Create a new dashboard UI design in FigCraft",
            files: &[],
            expected_domain: "design.ui",
            expected_app: "fig",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::CliBatch,
            expected_complexity: Some(TaskComplexity::CreateOrBulk),
        },
        RoutingCase {
            id: "mail_t2_hitl_send_mcp",
            prompt: "Send email to legal@corp.com with signed NDA",
            files: &[],
            expected_domain: "comm.mail",
            expected_app: "mail",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::McpStateful,
            expected_complexity: None,
        },
        RoutingCase {
            id: "mail_t2_inspect_cli",
            prompt: "List unread messages in inbox",
            files: &[],
            expected_domain: "comm.mail",
            expected_app: "mail",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::CliDirect,
            expected_complexity: Some(TaskComplexity::Inspect),
        },
        RoutingCase {
            id: "note_t2_prefer_mcp",
            prompt: "Create a new note page in NoteCraft for architecture review",
            files: &[],
            expected_domain: "knowledge.note",
            expected_app: "note",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::McpStateful,
            expected_complexity: Some(TaskComplexity::CreateOrBulk),
        },
        RoutingCase {
            id: "photo_t1_render",
            prompt: "Render preview png of banner.psd",
            files: &["banner.psd"],
            expected_domain: "media.photo",
            expected_app: "photo",
            expected_tier: RoutingTier::Tier1Deterministic,
            expected_mode: ExecutionMode::CliDirect,
            expected_complexity: None,
        },
        RoutingCase {
            id: "photo_t2_heavy_micro_edit_hybrid",
            prompt: "Tweak exposure on hero.psd",
            files: &["hero.psd"],
            expected_domain: "media.photo",
            expected_app: "photo",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::Hybrid,
            expected_complexity: Some(TaskComplexity::MicroEdit),
        },
        RoutingCase {
            id: "film_t2_create_batch",
            prompt: "Create a new promo video sequence in FilmCraft",
            files: &[],
            expected_domain: "media.video",
            expected_app: "film",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::CliBatch,
            expected_complexity: Some(TaskComplexity::CreateOrBulk),
        },
        RoutingCase {
            id: "craft_anything_t2_inspect_cli",
            prompt: "Triage binary firmware.cany and inspect symbols",
            files: &["firmware.cany"],
            expected_domain: "re.craft_anything",
            expected_app: "craft-anything",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::CliDirect,
            expected_complexity: Some(TaskComplexity::Inspect),
        },
        RoutingCase {
            id: "craft_anything_t2_heavy_micro_edit_hybrid",
            prompt: "Rename function sub_401000 in firmware.cany",
            files: &["firmware.cany"],
            expected_domain: "re.craft_anything",
            expected_app: "craft-anything",
            expected_tier: RoutingTier::Tier2IntentComplexity,
            expected_mode: ExecutionMode::Hybrid,
            expected_complexity: Some(TaskComplexity::MicroEdit),
        },
    ];

    for case in office_cases.iter().chain(non_office_cases.iter()) {
        let paths: Vec<&Path> = case.files.iter().map(Path::new).collect();
        let dec = router
            .route(case.prompt, &paths)
            .await
            .unwrap_or_else(|e| panic!("case `{}` failed to route: {e}", case.id));

        assert_eq!(
            dec.domain_scope, case.expected_domain,
            "case `{}` domain_scope mismatch (rationale: {})",
            case.id, dec.rationale
        );
        assert_eq!(
            dec.app_name.as_deref(),
            Some(case.expected_app),
            "case `{}` app_name mismatch (rationale: {})",
            case.id,
            dec.rationale
        );
        assert_eq!(
            dec.tier, case.expected_tier,
            "case `{}` tier mismatch (rationale: {})",
            case.id, dec.rationale
        );
        assert_eq!(
            dec.execution_mode, case.expected_mode,
            "case `{}` execution_mode mismatch (rationale: {})",
            case.id, dec.rationale
        );
        if let Some(expected_cx) = case.expected_complexity {
            assert_eq!(
                dec.complexity, expected_cx,
                "case `{}` complexity mismatch (rationale: {})",
                case.id, dec.rationale
            );
        }
    }

    println!(
        "[PASS] Routing matrix verified: {} Office EN/VI cases + {} non-Office Craft app sanity checks ({} total)",
        office_cases.len(),
        non_office_cases.len(),
        office_cases.len() + non_office_cases.len()
    );
}

/// Generates representative Craft-Anything MCP tool definitions (the 11th audited Craft app)
/// so the benchmark reflects the full 11-app MCP catalog (~227+ tools).
fn synthetic_craft_anything_tools() -> Vec<(String, McpToolInfo)> {
    let tool_names = [
        ("project_info", "Inspect Craft Anything project metadata, architecture, entrypoints, and loaded binary segments."),
        ("list_functions", "List recovered functions with addresses, sizes, calling conventions, and cross-reference counts."),
        ("decompile_function", "Decompile a target function address into readable C-like pseudocode with local variable types."),
        ("disassemble_range", "Disassemble a range of virtual addresses into annotated assembly instructions."),
        ("search_strings", "Search ASCII and UTF-16 string literals embedded in binary sections with xrefs."),
        ("rename_symbol", "Rename a function, global variable, or label across the analysis database."),
        ("find_xrefs", "Find all code and data cross-references targeting a given virtual address or symbol."),
        ("inspect_imports", "Inspect imported DLLs, shared libraries, and external API thunks."),
        ("inspect_exports", "Inspect exported symbols and ordinal tables in the loaded binary."),
        ("analyze_cfg", "Extract basic blocks and control-flow graph edges for a target function."),
        ("search_bytes", "Search raw byte patterns with wildcards across executable and read-only sections."),
        ("apply_struct_type", "Apply or update a C struct definition at a memory address or function parameter."),
        ("extract_sections", "List PE/ELF/Mach-O sections with virtual size, raw size, entropy, and permissions."),
        ("detect_packers", "Run entropy and signature heuristics to detect packers, obfuscators, or compilers."),
        ("export_report", "Export structured reverse-engineering findings and annotations to JSON or Markdown."),
    ];

    tool_names
        .into_iter()
        .map(|(name, desc)| {
            (
                "craft-anything".to_string(),
                McpToolInfo {
                    name: name.to_string(),
                    description: format!(
                        "{desc} Supports multi-architecture PE, ELF, Mach-O, and firmware images."
                    ),
                    input_schema: json!({
                        "$schema": "https://json-schema.org/draft/2020-12/schema",
                        "title": format!("CraftAnything_{name}_Args"),
                        "type": "object",
                        "properties": {
                            "project_path": {
                                "type": "string",
                                "description": "Absolute path to the .cany reverse engineering project or target binary file.",
                                "examples": ["C:\\samples\\firmware.cany"]
                            },
                            "address": {
                                "type": "string",
                                "description": "Hexadecimal virtual address or symbol name to inspect or modify.",
                                "examples": ["0x401000", "main"]
                            },
                            "limit": {
                                "type": "integer",
                                "minimum": 1,
                                "maximum": 500,
                                "default": 50,
                                "description": "Maximum number of results to return in a single paginated response."
                            },
                            "format": {
                                "type": "string",
                                "enum": ["json", "text", "markdown"],
                                "default": "json",
                                "description": "Output serialization format for analysis results."
                            }
                        },
                        "required": ["project_path"],
                        "additionalProperties": false
                    }),
                    annotations: None,
                },
            )
        })
        .collect()
}

/// Test 3: Legacy MCP-Only vs Adaptive Hybrid Benchmark.
///
/// Compares:
/// - **Legacy MCP-Only**: Full unminified MCP tool schemas across all 11 Craft apps loaded into
///   every LLM turn (measuring total tools, serialized schema bytes, estimated tokens, and
///   end-to-end tool-payload preparation latency).
/// - **Adaptive Hybrid (Scoped + Compressed MCP Turn)**: `select_scoped_turn_tools` filtered to
///   active domain + action group (`5..=10` tools) with `aggressive_minify = true`, measured via
///   `SchemaCompressionStats`.
/// - **Adaptive Hybrid (Tier-1 Deterministic Fast-Path / 1-Shot `CliBatch`)**: `HierarchicalRouter`
///   bypassing MCP schema injection entirely (`0` MCP tool schema tokens for Tier-1 deterministic
///   dispatch).
#[tokio::test]
async fn benchmark_mcp_only_vs_adaptive_hybrid_latency_and_tokens() {
    let mut all_tools = bundled_craft_tools().expect("load bundled craft tools");
    let existing_servers: BTreeSet<String> = all_tools
        .iter()
        .map(|(srv, _)| srv.to_ascii_lowercase())
        .collect();
    if !existing_servers.contains("craft-anything") {
        all_tools.extend(synthetic_craft_anything_tools());
    }

    let app_servers: BTreeSet<String> = all_tools
        .iter()
        .map(|(srv, _)| srv.to_ascii_lowercase())
        .collect();
    assert!(
        app_servers.len() >= 11,
        "benchmark must span all 11 Craft apps; got {:?}",
        app_servers
    );

    let overrides = bundled_craft_overrides().expect("load bundled craft overrides");
    let embedder = default_embedder();
    let registry = Arc::new(
        ToolRegistry::build_from_tools_with_overrides(
            all_tools.clone(),
            embedder.as_ref(),
            Some(&overrides),
        )
        .expect("build 11-app ToolRegistry"),
    );
    let retriever = HybridRetriever::new(Arc::clone(&registry), Arc::clone(&embedder));

    // Build full legacy unminified ToolSpecs across all 11 apps.
    let legacy_specs: Vec<ToolSpec> = all_tools
        .iter()
        .map(|(srv, info)| ToolSpec {
            name: format!("{srv}__{}", info.name),
            description: info.description.clone(),
            input_schema: info.input_schema.clone(),
        })
        .collect();

    const BENCH_ITERS: usize = 25;

    // --- Benchmark 1: Legacy MCP-Only (serialize & prepare all 11-app schemas per turn) ---
    let legacy_start = Instant::now();
    let mut legacy_payload_bytes = 0usize;
    for _ in 0..BENCH_ITERS {
        let mut cloned_specs = Vec::with_capacity(registry.entries.len());
        for idx in 0..registry.entries.len() {
            cloned_specs.push(registry.to_tool_spec(idx).expect("materialize legacy spec"));
        }
        let serialized = serde_json::to_vec(&cloned_specs).expect("serialize legacy tools");
        legacy_payload_bytes = serialized.len();
    }
    let legacy_total_ms = legacy_start.elapsed().as_secs_f64() * 1000.0;
    let legacy_avg_ms = legacy_total_ms / BENCH_ITERS as f64;

    // --- Benchmark 2: Adaptive Hybrid Scoped + Aggressive Compressed MCP Turn ---
    let tracker = StickyToolTracker::default();
    let active_excel = vec!["grid".to_string()];
    let scoped_opts = ScopedTurnRetrievalOptions {
        domain_scope: Some("office.spreadsheet"),
        action_group: Some(ActionGroup::WriteData),
        active_apps: Some(&active_excel),
        max_tools: 8,
        aggressive_minify: true,
    };
    let scoped_query = "Update Q4 revenue formulas and format totals in budget.xlsx";

    let hybrid_scoped_start = Instant::now();
    let mut last_scoped_tools: Vec<ToolSpec> = Vec::new();
    for _ in 0..BENCH_ITERS {
        let sel = select_scoped_turn_tools(
            &registry,
            &retriever,
            &tracker,
            scoped_query,
            &scoped_opts,
            None,
        )
        .expect("select_scoped_turn_tools");
        let _serialized = serde_json::to_vec(&sel.tools).expect("serialize scoped tools");
        last_scoped_tools = sel.tools;
    }
    let hybrid_scoped_total_ms = hybrid_scoped_start.elapsed().as_secs_f64() * 1000.0;
    let hybrid_scoped_avg_ms = hybrid_scoped_total_ms / BENCH_ITERS as f64;

    let compression_stats =
        SchemaCompressionStats::from_tool_specs(&legacy_specs, &last_scoped_tools);

    // --- Benchmark 3: Adaptive Hybrid Tier-1 Deterministic Fast-Path & 1-Shot CliBatch ---
    let temp_dir = TempDir::new().expect("tempdir");
    let paths = DataPaths::from_root(temp_dir.path().to_path_buf());
    paths.ensure_dirs().expect("ensure dirs");
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).expect("open storage");
    seed_all_active_craft_apps(&storage);
    let discovery = Arc::new(AppDiscoveryWatcher::with_config(
        paths,
        storage.clone(),
        AppDiscoveryConfig {
            include_system_dirs: false,
            probe_version_flag: false,
            debounce: Duration::from_millis(50),
            ..Default::default()
        },
    ));
    let router = HierarchicalRouter::new(storage, discovery);

    let tier1_start = Instant::now();
    let mut tier1_est_saved = 0i64;
    for _ in 0..BENCH_ITERS {
        let dec = router
            .route(
                "Merge invoice_1.pdf and invoice_2.pdf into final.pdf",
                &[Path::new("invoice_1.pdf")],
            )
            .await
            .expect("route tier1");
        assert_eq!(dec.tier, RoutingTier::Tier1Deterministic);
        assert_eq!(dec.execution_mode, ExecutionMode::CliDirect);
        tier1_est_saved = dec.est_tokens_saved;
    }
    let tier1_total_ms = tier1_start.elapsed().as_secs_f64() * 1000.0;
    let tier1_avg_ms = tier1_total_ms / BENCH_ITERS as f64;

    // Also measure 1-shot Tier-2 `CliBatch` dispatch latency.
    let batch_start = Instant::now();
    let mut batch_est_saved = 0i64;
    for _ in 0..BENCH_ITERS {
        let dec = router
            .route(
                "Create a new spreadsheet with 100 rows of Q4 expenses in Excel",
                &[],
            )
            .await
            .expect("route cli batch");
        assert_eq!(dec.tier, RoutingTier::Tier2IntentComplexity);
        assert_eq!(dec.execution_mode, ExecutionMode::CliBatch);
        batch_est_saved = dec.est_tokens_saved;
    }
    let batch_total_ms = batch_start.elapsed().as_secs_f64() * 1000.0;
    let batch_avg_ms = batch_total_ms / BENCH_ITERS as f64;

    let speedup_scoped = legacy_avg_ms / hybrid_scoped_avg_ms.max(0.0001);
    let speedup_tier1 = legacy_avg_ms / tier1_avg_ms.max(0.0001);

    println!("\n================ MCP-ONLY vs ADAPTIVE HYBRID BENCHMARK ================");
    println!(
        "Catalog Scope            : {} Craft apps, {} total MCP tools",
        app_servers.len(),
        legacy_specs.len()
    );
    println!(
        "Legacy MCP-Only          : {} tools | {} bytes | ~{} tokens/turn | {:.3} ms/turn",
        legacy_specs.len(),
        compression_stats.original_bytes,
        compression_stats.original_tokens_est,
        legacy_avg_ms
    );
    println!(
        "Hybrid Scoped+Compressed : {} tools | {} bytes | ~{} tokens/turn | {:.3} ms/turn ({:.2}x faster)",
        last_scoped_tools.len(),
        compression_stats.compressed_bytes,
        compression_stats.compressed_tokens_est,
        hybrid_scoped_avg_ms,
        speedup_scoped
    );
    println!(
        "Schema Token Reduction   : -{} tokens/turn (-{} bytes, {:.2}% saved)",
        compression_stats.saved_tokens_est,
        compression_stats.saved_bytes,
        compression_stats.savings_percent()
    );
    println!(
        "Hybrid Tier-1 Fast-Path  : 0 MCP schema tokens | {:.3} ms/turn ({:.2}x faster vs legacy) | est_tokens_saved={}",
        tier1_avg_ms,
        speedup_tier1,
        tier1_est_saved
    );
    println!(
        "Hybrid 1-Shot CliBatch   : 0 MCP schema tokens | {:.3} ms/turn | est_tokens_saved={}",
        batch_avg_ms,
        batch_est_saved
    );
    println!("Legacy serialized payload: {} bytes", legacy_payload_bytes);
    println!("=======================================================================\n");

    // Concrete assertions proving significant token reduction and latency win.
    assert!(
        legacy_specs.len() >= 150,
        "expected full 11-app catalog with >= 150 tools, got {}",
        legacy_specs.len()
    );
    assert!(
        (1..=10).contains(&last_scoped_tools.len()),
        "scoped hybrid turn must select 1..=10 tools, got {}",
        last_scoped_tools.len()
    );
    assert!(
        compression_stats.savings_percent() >= 85.0,
        "expected >= 85% schema token savings, got {:.2}%",
        compression_stats.savings_percent()
    );
    assert!(
        compression_stats.saved_tokens_est > 10_000,
        "expected > 10,000 tokens saved per turn vs legacy 11-app MCP catalog, got {}",
        compression_stats.saved_tokens_est
    );
    assert!(
        hybrid_scoped_avg_ms < legacy_avg_ms,
        "expected Adaptive Hybrid scoped turn ({:.3} ms) to beat Legacy MCP-Only ({:.3} ms)",
        hybrid_scoped_avg_ms,
        legacy_avg_ms
    );
    assert!(
        tier1_avg_ms < legacy_avg_ms,
        "expected Tier-1 Deterministic Fast-Path ({:.3} ms) to beat Legacy MCP-Only ({:.3} ms)",
        tier1_avg_ms,
        legacy_avg_ms
    );
}
