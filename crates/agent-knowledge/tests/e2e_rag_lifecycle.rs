//! Phase 4 End-to-End RAG Lifecycle Integration Test Suite (`crates/agent-knowledge`).
//!
//! Pure-Rust integration test with ZERO external PDF/Office parser or writer crates.
//! Exercises the complete Phase 1–4 lifecycle using real installed Craft CLIs
//! (`wordcraft-cli`, `pdfcraft-cli`, `gridcraft-cli`, `deckcraft-cli`), an independent
//! `eaa_system.db` (`agent_storage::Storage`) + `eaa_knowledge.db` (`KnowledgeStore`),
//! `CraftDocumentIngestor`, `IngestionWorker`, `HybridSearchEngine`, and
//! `KnowledgeStorageManager` (online backup, `.eaa-kb` export/restore, `blake3_hash` merge).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use agent_knowledge::{
    BackupMode, ConflictPolicy, CraftDocumentIngestor, ExportScope, HybridSearchOptions,
    IngestOutcome, IngestionWorker, IngestionWorkerConfig, KnowledgeStore, StorageCliLookup,
    ensure_sqlite_vec_registered,
};
use agent_storage::{InstalledApp, InstalledAppStatus, Storage};
use rusqlite::{Connection, OpenFlags};
use tempfile::TempDir;

/// Auto-discovers installed Craft CLI binaries on Windows, prioritizing EAA-managed
/// `%LOCALAPPDATA%\EnterpriseAIAgent\data\apps\<app>\<ver>\<exe>` over
/// `C:\Program Files\ArtCraft\<Folder>\<exe>`.
fn discover_installed_craft_clis() -> HashMap<String, PathBuf> {
    let mut found = HashMap::new();
    let apps = [
        ("word", "WordCraft", "wordcraft-cli.exe"),
        ("grid", "GridCraft", "gridcraft-cli.exe"),
        ("deck", "DeckCraft", "deckcraft-cli.exe"),
        ("pdf", "PdfCraft", "pdfcraft-cli.exe"),
    ];

    let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    for (app_name, pf_folder, exe_name) in apps {
        let mut candidate: Option<PathBuf> = None;

        // 1. EAA-managed apps directory: %LOCALAPPDATA%\EnterpriseAIAgent\data\apps\<app>\<ver>\<exe>
        if let Some(ref lad) = local_app_data {
            let app_root = lad
                .join("EnterpriseAIAgent")
                .join("data")
                .join("apps")
                .join(app_name);
            if let Ok(entries) = fs::read_dir(&app_root) {
                let mut versions: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path().join(exe_name))
                    .filter(|p| p.is_file())
                    .collect();
                versions.sort();
                // Pick the lexicographically latest version when multiple exist.
                if let Some(latest) = versions.pop() {
                    candidate = Some(latest);
                }
            }
        }

        // 2. Fallback: C:\Program Files\ArtCraft\<Folder>\<exe>
        if candidate.is_none() {
            let pf = PathBuf::from(r"C:\Program Files\ArtCraft")
                .join(pf_folder)
                .join(exe_name);
            if pf.is_file() {
                candidate = Some(pf);
            }
        }

        if let Some(bin) = candidate {
            found.insert(app_name.to_string(), bin);
        }
    }
    found
}

/// Registers discovered Craft CLIs in `eaa_system.db` (`installed_apps` with `status = 'active'`).
fn register_active_clis_in_storage(storage: &Storage, clis: &HashMap<String, PathBuf>) {
    let domains = [
        ("word", "document"),
        ("pdf", "pdf"),
        ("grid", "spreadsheet"),
        ("deck", "presentation"),
    ];
    for (app_name, domain) in domains {
        if let Some(cli_path) = clis.get(app_name) {
            let mut app = InstalledApp::new(app_name, domain, "e2e-test-ver");
            app.status = InstalledAppStatus::Active;
            app.cli_path = Some(cli_path.to_string_lossy().to_string());
            storage
                .upsert_installed_app(&app)
                .expect("upsert active Craft CLI in eaa_system.db");
        }
    }
}

/// Generates real Office/PDF fixture files into `workspace_dir` using ONLY installed Craft CLIs.
/// Returns the map of generated file names -> expected `app_source`.
fn generate_real_office_fixtures(
    staging_dir: &Path,
    workspace_dir: &Path,
    clis: &HashMap<String, PathBuf>,
) -> HashMap<String, &'static str> {
    fs::create_dir_all(staging_dir).expect("create staging dir");
    fs::create_dir_all(workspace_dir).expect("create workspace dir");
    let mut generated = HashMap::new();

    // 1. Real `.docx` via `wordcraft-cli convert sample.md sample.docx`
    if let Some(word_cli) = clis.get("word") {
        let src_md = staging_dir.join("credit_policy.md");
        let out_docx = workspace_dir.join("credit_policy.docx");
        fs::write(
            &src_md,
            concat!(
                "# Chương 1: Quy trình Kiểm soát Rủi ro Tín dụng\n\n",
                "Tài liệu quy định nguyên tắc thẩm định hồ sơ doanh nghiệp trên toàn hệ thống.\n\n",
                "## 1.1 Phê duyệt Hạn mức Tín dụng\n\n",
                "Mã quy trình chuẩn: DOC-SOP-2026-8841. Mọi hồ sơ vay vốn trên 50 tỷ đồng ",
                "phải qua Hội đồng Tín dụng Trung ương phê duyệt trong vòng 48 giờ làm việc.\n\n",
                "## 1.2 Kiểm tra Tài sản Bảo đảm\n\n",
                "Định giá tài sản bảo đảm được cập nhật định kỳ 6 tháng một lần bởi đơn vị độc lập.\n"
            ),
        )
        .expect("write credit_policy.md");

        let out = Command::new(word_cli)
            .arg("convert")
            .arg(&src_md)
            .arg(&out_docx)
            .output()
            .expect("spawn wordcraft-cli convert to docx");
        assert!(
            out.status.success() && out_docx.is_file(),
            "wordcraft-cli convert .md -> .docx failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        generated.insert("credit_policy.docx".to_string(), "word");

        // 2. Real `.pdf` via `wordcraft-cli convert audit_report.md audit_report.pdf`
        //    (subsequently extracted by `pdfcraft-cli` during ingestion!)
        if clis.contains_key("pdf") {
            let pdf_src_md = staging_dir.join("audit_report.md");
            let out_pdf = workspace_dir.join("audit_report.pdf");
            fs::write(
                &pdf_src_md,
                concat!(
                    "# Báo cáo Kiểm toán An toàn Thông tin Nội bộ 2026\n\n",
                    "Mã hồ sơ kiểm toán: PDF-AUDIT-9927.\n\n",
                    "Kết quả đánh giá hệ thống lưu trữ tri thức doanh nghiệp cho thấy ",
                    "tất cả phân vùng dữ liệu đã được mã hóa đầu cuối và sao lưu định kỳ hàng ngày.\n\n",
                    "Khuyến nghị tiếp theo: duy trì diễn tập khôi phục thảm họa mỗi quý một lần.\n"
                ),
            )
            .expect("write audit_report.md");

            let out_p = Command::new(word_cli)
                .arg("convert")
                .arg(&pdf_src_md)
                .arg(&out_pdf)
                .output()
                .expect("spawn wordcraft-cli convert to pdf");
            assert!(
                out_p.status.success() && out_pdf.is_file(),
                "wordcraft-cli convert .md -> .pdf failed: {}",
                String::from_utf8_lossy(&out_p.stderr)
            );
            generated.insert("audit_report.pdf".to_string(), "pdf");
        }
    }

    // 3. Real `.xlsx` via `gridcraft-cli convert financial_q4.csv financial_q4.xlsx`
    //    Write 36 data rows so header-repetition chunking (default 30 rows/chunk) creates >= 2 chunks.
    if let Some(grid_cli) = clis.get("grid") {
        let src_csv = staging_dir.join("financial_q4.csv");
        let out_xlsx = workspace_dir.join("financial_q4.xlsx");
        let mut csv_body = String::from("MaSanPham,DanhMuc,DoanhThuVND,GhiChu\n");
        for i in 1..=36 {
            if i == 33 {
                csv_body.push_str(
                    "SKU-VN-7742,HaTangCloud,4850000000,Goi hop dong nang cap trung tam du lieu quy 4\n",
                );
            } else {
                csv_body.push_str(&format!(
                    "SKU-GEN-{i:04},PhanMemDoanhNghiep,{},Doanh thu dinh ky thang 12 muc {i}\n",
                    100_000_000 + i * 5_000_000
                ));
            }
        }
        fs::write(&src_csv, csv_body).expect("write financial_q4.csv");

        let out = Command::new(grid_cli)
            .arg("convert")
            .arg(&src_csv)
            .arg(&out_xlsx)
            .output()
            .expect("spawn gridcraft-cli convert to xlsx");
        assert!(
            out.status.success() && out_xlsx.is_file(),
            "gridcraft-cli convert .csv -> .xlsx failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        generated.insert("financial_q4.xlsx".to_string(), "grid");
    }

    // 4. Real `.pptx` via `deckcraft-cli run --cmd-file deck_cmds.txt --save executive_okr.pptx`
    if let Some(deck_cli) = clis.get("deck") {
        let cmd_file = staging_dir.join("deck_cmds.txt");
        let out_pptx = workspace_dir.join("executive_okr.pptx");
        let deck_cmds = concat!(
            "slide.new={\"layout\":\"titleOnly\",\"title\":\"Chiến lược Chuyển đổi Số 2026\"}\n",
            "insert.textBox={\"rect\":[80,140,760,180],\"text\":\"Mục tiêu trọng tâm: triển khai Hybrid RAG nội bộ đạt độ trễ dưới 30ms. Mã theo dõi: PPTX-OKR-2026-09.\"}\n",
            "slide.notes={\"text\":\"Ghi chú diễn giả: nhấn mạnh cam kết không rò rỉ dữ liệu ra đám mây công cộng.\"}\n"
        );
        fs::write(&cmd_file, deck_cmds).expect("write deck_cmds.txt");

        let out = Command::new(deck_cli)
            .arg("run")
            .arg("--cmd-file")
            .arg(&cmd_file)
            .arg("--save")
            .arg(&out_pptx)
            .output()
            .expect("spawn deckcraft-cli run to pptx");
        assert!(
            out.status.success() && out_pptx.is_file(),
            "deckcraft-cli run --save .pptx failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        generated.insert("executive_okr.pptx".to_string(), "deck");
    }

    generated
}

fn verify_backup_sqlite_integrity(backup_path: &Path, expected_docs: i64, expected_chunks: i64) {
    ensure_sqlite_vec_registered();
    assert!(backup_path.is_file(), "backup file must exist on disk");
    let conn = Connection::open_with_flags(
        backup_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .expect("open backup sqlite read-only");
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .expect("run PRAGMA integrity_check on backup");
    assert_eq!(integrity.to_lowercase(), "ok", "backup integrity_check failed");

    let doc_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM documents", [], |r| r.get(0))
        .expect("count documents in backup");
    let chunk_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM document_chunks", [], |r| r.get(0))
        .expect("count document_chunks in backup");
    assert_eq!(doc_count, expected_docs, "backup document count mismatch");
    assert_eq!(chunk_count, expected_chunks, "backup chunk count mismatch");
}

fn count_kb_rows(kb: &KnowledgeStore) -> (i64, i64, i64) {
    kb.with_conn(|conn| {
        let docs: i64 = conn.query_row("SELECT COUNT(*) FROM documents", [], |r| r.get(0))?;
        let chunks: i64 =
            conn.query_row("SELECT COUNT(*) FROM document_chunks", [], |r| r.get(0))?;
        let vecs: i64 = conn.query_row("SELECT COUNT(*) FROM chunks_vec", [], |r| r.get(0))?;
        Ok((docs, chunks, vecs))
    })
    .expect("query KB row counts")
}

#[tokio::test]
async fn e2e_phase1_to_phase4_full_rag_lifecycle() {
    let clis = discover_installed_craft_clis();
    if clis.is_empty() {
        eprintln!("SKIP: no installed Craft CLIs found on this machine");
        return;
    }
    eprintln!("=== [E2E] Discovered Craft CLIs ({}) ===", clis.len());
    for (app, path) in &clis {
        eprintln!("  - {app}: {}", path.display());
    }

    let tmp = TempDir::new().expect("create e2e temp dir");
    let staging_dir = tmp.path().join("staging");
    let workspace_dir = tmp.path().join("enterprise_docs");
    let backups_dir = tmp.path().join("backups");
    let sys_db_path = tmp.path().join("eaa_system.db");
    let kb_db_path = tmp.path().join("eaa_knowledge.db");

    // ------------------------------------------------------------------------
    // 1. Real Craft CLI Fixture Generation & Ingestion (Dual-DB Isolated)
    // ------------------------------------------------------------------------
    let generated_files = generate_real_office_fixtures(&staging_dir, &workspace_dir, &clis);
    assert!(
        !generated_files.is_empty(),
        "Expected real Office/PDF fixtures to be generated by Craft CLIs"
    );
    eprintln!(
        "=== [E2E] Generated {} real Craft fixtures: {:?} ===",
        generated_files.len(),
        generated_files
    );

    // Register active CLIs in real `eaa_system.db` (`agent_storage::Storage`)
    let sys_snapshots_dir = tmp.path().join("sys_snapshots");
    let storage = Storage::open(&sys_db_path, &sys_snapshots_dir).expect("open eaa_system.db");
    register_active_clis_in_storage(&storage, &clis);

    // Open completely independent `eaa_knowledge.db` (`KnowledgeStore`)
    let kb = KnowledgeStore::open(&kb_db_path).expect("open eaa_knowledge.db");
    assert_ne!(sys_db_path, kb_db_path);

    // Verify Dual-DB isolation: `eaa_knowledge.db` has zero system/MCP tool tables
    let has_system_tables: i64 = kb
        .with_conn(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('installed_apps', 'mcp_tools', 'command_index')",
                [],
                |r| r.get(0),
            )?;
            Ok(count)
        })
        .expect("check dual-db isolation");
    assert_eq!(
        has_system_tables, 0,
        "eaa_knowledge.db must remain strictly isolated from system/tool tables"
    );

    let ws_id = "ws_enterprise_e2e";
    kb.ensure_workspace(ws_id, "Enterprise E2E Workspace", Some(&workspace_dir))
        .expect("ensure e2e workspace");

    let cli_lookup = Arc::new(StorageCliLookup::new(storage.clone()));
    let ingestor = Arc::new(CraftDocumentIngestor::with_local_embedder(
        kb.clone(),
        cli_lookup,
    ));
    let worker = IngestionWorker::new(
        ingestor,
        IngestionWorkerConfig {
            max_concurrent_jobs: 2,
            rate_limit_delay: None,
        },
    );

    let ingest_results = worker
        .ingest_directory(ws_id, &workspace_dir, "EnterpriseSOP")
        .await
        .expect("ingest workspace directory");
    assert_eq!(
        ingest_results.len(),
        generated_files.len(),
        "Every generated Craft document must be discovered and ingested"
    );
    for (path, outcome) in &ingest_results {
        match outcome {
            Ok(IngestOutcome::Indexed { total_chunks, .. }) => {
                assert!(
                    *total_chunks >= 1,
                    "Expected >= 1 chunk for {}",
                    path.display()
                );
            }
            other => panic!("Expected Indexed for {}, got {other:?}", path.display()),
        }
    }

    // ------------------------------------------------------------------------
    // 2. Structure-Aware Chunking & Hybrid Search Verification
    // ------------------------------------------------------------------------
    let docs = kb
        .list_documents(Some(ws_id))
        .expect("list indexed documents");
    let total_docs = docs.len();
    assert_eq!(total_docs, generated_files.len());

    let mut total_chunks_i64: i64 = 0;
    for doc in &docs {
        assert_eq!(
            doc.index_status, "indexed",
            "doc {} must be indexed",
            doc.file_name
        );
        assert_eq!(
            doc.blake3_hash.len(),
            64,
            "doc {} must have valid 64-hex blake3_hash",
            doc.file_name
        );
        assert!(
            doc.blake3_hash.chars().all(|c| c.is_ascii_hexdigit()),
            "blake3_hash must be hex"
        );
        assert!(doc.chunk_count >= 1, "doc {} must have chunks", doc.file_name);
        assert!(
            doc.indexed_at.is_some(),
            "doc {} must have indexed_at timestamp",
            doc.file_name
        );
        let expected_source = generated_files
            .get(&doc.file_name)
            .unwrap_or_else(|| panic!("unexpected file {}", doc.file_name));
        assert_eq!(
            doc.app_source, *expected_source,
            "app_source mismatch for {}",
            doc.file_name
        );
        total_chunks_i64 += doc.chunk_count;
        eprintln!(
            "  [Doc] {} | app_source={} | chunks={} | blake3={}..",
            doc.file_name,
            doc.app_source,
            doc.chunk_count,
            &doc.blake3_hash[..12]
        );
    }

    let (row_docs, row_chunks, row_vecs) = count_kb_rows(&kb);
    assert_eq!(row_docs, total_docs as i64);
    assert_eq!(row_chunks, total_chunks_i64);
    assert_eq!(
        row_vecs, row_chunks,
        "every document_chunk must have a matching chunks_vec embedding"
    );

    let engine = kb.hybrid_search_engine();
    let search_opts = HybridSearchOptions::new(5).with_workspace(ws_id);

    // Track baseline (query, expected_file, expected_app_source, top_structural_path)
    // so we can assert identical recovery after wipe + restore!
    let mut baseline_queries: Vec<(&str, String, String, String)> = Vec::new();

    // 2a. Word `.docx` exact code (FTS5) + heading breadcrumb citation
    if generated_files.contains_key("credit_policy.docx") {
        let hits = engine
            .search("DOC-SOP-2026-8841", &search_opts)
            .expect("search docx exact code");
        assert!(!hits.is_empty(), "DOC-SOP-2026-8841 must return hits");
        assert_eq!(hits[0].file_name, "credit_policy.docx");
        assert_eq!(hits[0].app_source, "word");
        assert!(hits[0].fts_rank.is_some(), "exact code must match FTS5");
        assert!(
            hits[0].structural_path.contains("Phê duyệt Hạn mức Tín dụng")
                || hits[0].structural_path.contains("Quy trình Kiểm soát Rủi ro"),
            "docx structural_path should preserve heading breadcrumb, got: {}",
            hits[0].structural_path
        );
        eprintln!("  [Hit docx-code] {}", hits[0].citation());
        baseline_queries.push((
            "DOC-SOP-2026-8841",
            hits[0].file_name.clone(),
            hits[0].app_source.clone(),
            hits[0].structural_path.clone(),
        ));

        // Vietnamese semantic / diacritic-folded query (sqlite-vec + RRF)
        let vi_hits = engine
            .search("quy trinh phe duyet han muc tin dung hoi dong", &search_opts)
            .expect("search Vietnamese semantic query");
        assert!(!vi_hits.is_empty(), "Vietnamese query must return hits");
        assert_eq!(vi_hits[0].file_name, "credit_policy.docx");
        assert!(
            vi_hits[0].vec_rank.is_some(),
            "semantic query must engage sqlite-vec KNN"
        );
        assert!(vi_hits[0].rrf_score > 0.0);
        eprintln!("  [Hit docx-vi]   {}", vi_hits[0].citation());
        baseline_queries.push((
            "quy trinh phe duyet han muc tin dung hoi dong",
            vi_hits[0].file_name.clone(),
            vi_hits[0].app_source.clone(),
            vi_hits[0].structural_path.clone(),
        ));
    }

    // 2b. PDF `.pdf` exact code + page citation
    if generated_files.contains_key("audit_report.pdf") {
        let hits = engine
            .search("PDF-AUDIT-9927", &search_opts)
            .expect("search pdf exact code");
        assert!(!hits.is_empty(), "PDF-AUDIT-9927 must return hits");
        assert_eq!(hits[0].file_name, "audit_report.pdf");
        assert_eq!(hits[0].app_source, "pdf");
        assert!(hits[0].fts_rank.is_some());
        assert!(
            hits[0].structural_path.contains("Page "),
            "pdf structural_path must include page citation, got: {}",
            hits[0].structural_path
        );
        eprintln!("  [Hit pdf-code]  {}", hits[0].citation());
        baseline_queries.push((
            "PDF-AUDIT-9927",
            hits[0].file_name.clone(),
            hits[0].app_source.clone(),
            hits[0].structural_path.clone(),
        ));
    }

    // 2c. Excel `.xlsx` exact SKU in row 33 + sheet/row-range citation + repeated header verification
    if generated_files.contains_key("financial_q4.xlsx") {
        let hits = engine
            .search("SKU-VN-7742", &search_opts)
            .expect("search xlsx exact code");
        assert!(!hits.is_empty(), "SKU-VN-7742 must return hits");
        assert_eq!(hits[0].file_name, "financial_q4.xlsx");
        assert_eq!(hits[0].app_source, "grid");
        assert!(hits[0].fts_rank.is_some());
        assert!(
            hits[0].structural_path.contains("Rows "),
            "xlsx structural_path must include sheet/row range, got: {}",
            hits[0].structural_path
        );
        assert!(
            hits[0].content.contains("MaSanPham"),
            "xlsx chunk for row 33 must repeat the header row (`MaSanPham`), got: {}",
            hits[0].content
        );
        eprintln!("  [Hit xlsx-code] {}", hits[0].citation());
        baseline_queries.push((
            "SKU-VN-7742",
            hits[0].file_name.clone(),
            hits[0].app_source.clone(),
            hits[0].structural_path.clone(),
        ));
    }

    // 2d. PowerPoint `.pptx` exact OKR code + Slide citation + speaker notes
    if generated_files.contains_key("executive_okr.pptx") {
        let hits = engine
            .search("PPTX-OKR-2026-09", &search_opts)
            .expect("search pptx exact code");
        assert!(!hits.is_empty(), "PPTX-OKR-2026-09 must return hits");
        assert_eq!(hits[0].file_name, "executive_okr.pptx");
        assert_eq!(hits[0].app_source, "deck");
        assert!(hits[0].fts_rank.is_some());
        assert!(
            hits[0].structural_path.contains("Slide "),
            "pptx structural_path must include Slide citation, got: {}",
            hits[0].structural_path
        );
        assert!(
            hits[0].content.contains("rò rỉ dữ liệu"),
            "pptx slide chunk must include speaker notes text, got: {}",
            hits[0].content
        );
        eprintln!("  [Hit pptx-code] {}", hits[0].citation());
        baseline_queries.push((
            "PPTX-OKR-2026-09",
            hits[0].file_name.clone(),
            hits[0].app_source.clone(),
            hits[0].structural_path.clone(),
        ));
    }

    assert!(
        !baseline_queries.is_empty(),
        "At least one Craft document search baseline must have been verified"
    );

    // ------------------------------------------------------------------------
    // 3. Online Backup -> Export `.eaa-kb` -> Wipe Data -> Restore -> Verify Recovery
    // ------------------------------------------------------------------------
    let storage_mgr = kb.storage_manager(backups_dir.clone());

    // 3a. Online Backup (Live & Compacted)
    let live_backup_path = backups_dir.join("online_live.sqlite");
    let live_report = storage_mgr
        .backup_online(&live_backup_path, BackupMode::Live)
        .expect("run live online backup");
    assert_eq!(live_report.mode, BackupMode::Live);
    assert!(live_report.size_bytes > 0);
    assert_eq!(live_report.blake3_hash.len(), 64);
    verify_backup_sqlite_integrity(&live_backup_path, row_docs, row_chunks);

    let compacted_backup_path = backups_dir.join("online_compacted.sqlite");
    let compacted_report = storage_mgr
        .backup_online(&compacted_backup_path, BackupMode::Compacted)
        .expect("run compacted online backup");
    assert_eq!(compacted_report.mode, BackupMode::Compacted);
    assert!(compacted_report.size_bytes > 0);
    assert_eq!(compacted_report.blake3_hash.len(), 64);
    verify_backup_sqlite_integrity(&compacted_backup_path, row_docs, row_chunks);
    eprintln!(
        "=== [E2E] Online backups verified (live={}B, compacted={}B) ===",
        live_report.size_bytes, compacted_report.size_bytes
    );

    // 3b. Export workspace to `.eaa-kb`
    let bundle_path = tmp.path().join("enterprise_e2e_export.eaa-kb");
    let export_report = storage_mgr
        .export_bundle(&bundle_path, ExportScope::Workspace(ws_id.to_string()))
        .expect("export workspace .eaa-kb bundle");
    assert!(bundle_path.is_file());
    assert!(export_report.bundle_size_bytes > 0);
    assert_eq!(export_report.manifest.doc_count, total_docs);
    assert_eq!(export_report.manifest.chunk_count, row_chunks as usize);
    assert_eq!(export_report.manifest.embedder_dim, kb.embedder_dim());
    eprintln!(
        "=== [E2E] Exported .eaa-kb bundle ({}B, docs={}, chunks={}) ===",
        export_report.bundle_size_bytes,
        export_report.manifest.doc_count,
        export_report.manifest.chunk_count
    );

    // 3c. Delete workspace / wipe all documents & chunks -> assert 0 hits
    let deleted = kb.delete_workspace(ws_id).expect("delete workspace");
    assert!(deleted, "workspace should have been deleted");
    assert!(
        kb.list_documents(Some(ws_id))
            .expect("list docs after wipe")
            .is_empty(),
        "documents must be empty after workspace wipe"
    );
    let (wiped_docs, wiped_chunks, wiped_vecs) = count_kb_rows(&kb);
    assert_eq!(wiped_docs, 0);
    assert_eq!(wiped_chunks, 0);
    assert_eq!(wiped_vecs, 0);

    for (query, _, _, _) in &baseline_queries {
        let hits = engine
            .search(query, &search_opts)
            .expect("search wiped workspace");
        assert!(
            hits.is_empty(),
            "Expected 0 hits after wipe for query `{query}`, got {}",
            hits.len()
        );
    }
    eprintln!("=== [E2E] Workspace wiped -> Hybrid Search verified 0 hits ===");

    // 3d. Restore from `.eaa-kb` -> assert pre-restore snapshot -> verify identical recovery
    let restore_report = storage_mgr
        .restore_bundle(&bundle_path)
        .expect("restore .eaa-kb bundle");
    assert!(
        restore_report.pre_restore_snapshot_path.is_file(),
        "pre_restore_snapshot_path must exist on disk"
    );
    let pre_snap_len = fs::metadata(&restore_report.pre_restore_snapshot_path)
        .expect("stat pre_restore snapshot")
        .len();
    assert!(pre_snap_len > 0, "pre_restore snapshot must be non-empty");
    assert_eq!(restore_report.docs_restored, total_docs);
    assert_eq!(restore_report.chunks_restored, row_chunks as usize);
    assert!(restore_report.embedder_mismatch_warning.is_none());

    let (restored_docs, restored_chunks, restored_vecs) = count_kb_rows(&kb);
    assert_eq!(restored_docs, row_docs);
    assert_eq!(restored_chunks, row_chunks);
    assert_eq!(restored_vecs, row_vecs);

    for (query, expected_file, expected_app, expected_path) in &baseline_queries {
        let hits = engine
            .search(query, &search_opts)
            .expect("search restored workspace");
        assert!(
            !hits.is_empty(),
            "Query `{query}` must recover hits after restore"
        );
        assert_eq!(
            &hits[0].file_name, expected_file,
            "Recovered top file mismatch for `{query}`"
        );
        assert_eq!(
            &hits[0].app_source, expected_app,
            "Recovered app_source mismatch for `{query}`"
        );
        assert_eq!(
            &hits[0].structural_path, expected_path,
            "Recovered structural_path mismatch for `{query}`"
        );
    }
    eprintln!(
        "=== [E2E] Restored from .eaa-kb (pre-snapshot={}B) & verified {} queries identically ===",
        pre_snap_len,
        baseline_queries.len()
    );

    // ------------------------------------------------------------------------
    // 4. Merge Deduplication (`blake3_hash`) -> Zero Duplicates
    // ------------------------------------------------------------------------
    let merge_report = storage_mgr
        .merge_bundle(&bundle_path, Some(ws_id), ConflictPolicy::KeepNewer)
        .expect("merge .eaa-kb bundle into restored DB");
    assert!(
        merge_report.pre_merge_snapshot_path.is_file(),
        "pre_merge_snapshot_path must exist on disk"
    );
    assert_eq!(
        merge_report.docs_skipped_dedup, total_docs,
        "all existing docs must be deduplicated by blake3_hash"
    );
    assert_eq!(
        merge_report.docs_inserted, 0,
        "zero new docs should be inserted on duplicate merge"
    );
    assert_eq!(merge_report.docs_updated, 0);
    assert_eq!(merge_report.chunks_inserted, 0);
    assert_eq!(merge_report.reembed_queued, 0);

    let (after_merge_docs, after_merge_chunks, after_merge_vecs) = count_kb_rows(&kb);
    assert_eq!(after_merge_docs, row_docs, "no duplicate documents");
    assert_eq!(after_merge_chunks, row_chunks, "no duplicate chunks");
    assert_eq!(after_merge_vecs, row_vecs, "no duplicate vectors");
    eprintln!(
        "=== [E2E] Merge dedup verified: skipped={}, inserted={}, chunks_inserted={} ===",
        merge_report.docs_skipped_dedup, merge_report.docs_inserted, merge_report.chunks_inserted
    );
}

#[tokio::test]
async fn e2e_pending_cli_deferred_queue_and_drain_with_real_wordcraft_cli() {
    let clis = discover_installed_craft_clis();
    let Some(word_cli) = clis.get("word") else {
        eprintln!("SKIP: wordcraft-cli not installed on this machine");
        return;
    };

    let tmp = TempDir::new().expect("create temp dir");
    let src_md = tmp.path().join("deferred.md");
    // Use a real `.rtf` fixture generated by `wordcraft-cli convert` so this test exercises the
    // real deferred `QueuedMissingCli` -> `pending_cli` -> `drain_pending_for_app` CLI path while
    // keeping `.docx` pure-Rust fast-path enabled by default.
    let rtf_path = tmp.path().join("deferred_sop.rtf");
    fs::write(
        &src_md,
        "# Quy định Bảo mật\n\n## 3.1 Quản lý Khóa\nMã quy định SEC-KEY-2026-4410 yêu cầu luân chuyển khóa mỗi 90 ngày.\n",
    )
    .expect("write deferred.md");

    let conv = Command::new(word_cli)
        .arg("convert")
        .arg(&src_md)
        .arg(&rtf_path)
        .output()
        .expect("run wordcraft-cli convert");
    assert!(conv.status.success() && rtf_path.is_file());

    // Start with empty `eaa_system.db` (WordCraft not yet active)
    let storage = Storage::open(
        &tmp.path().join("eaa_system.db"),
        &tmp.path().join("sys_snapshots"),
    )
    .expect("open eaa_system.db");
    let kb = KnowledgeStore::open(&tmp.path().join("eaa_knowledge.db")).expect("open kb");
    let ingestor = Arc::new(CraftDocumentIngestor::with_local_embedder(
        kb.clone(),
        Arc::new(StorageCliLookup::new(storage.clone())),
    ));
    let worker = IngestionWorker::new(ingestor, IngestionWorkerConfig::default());

    let outcome = worker
        .run_job(agent_knowledge::IngestionJob::new(
            "ws_deferred",
            &rtf_path,
            "Security",
        ))
        .await
        .expect("ingest while CLI missing");
    assert!(matches!(
        outcome,
        IngestOutcome::QueuedMissingCli { ref required_app, .. } if required_app == "word"
    ));

    let docs_before = kb.list_documents(Some("ws_deferred")).expect("list docs");
    assert_eq!(docs_before.len(), 1);
    assert_eq!(docs_before[0].index_status, "pending_cli");
    assert_eq!(docs_before[0].required_app.as_deref(), Some("word"));

    // Activate WordCraft in `eaa_system.db` and drain the pending queue via IngestionWorker
    let mut active_word = InstalledApp::new("word", "document", "e2e-ver");
    active_word.status = InstalledAppStatus::Active;
    active_word.cli_path = Some(word_cli.to_string_lossy().to_string());
    storage
        .upsert_installed_app(&active_word)
        .expect("activate word CLI");

    let drain = worker
        .drain_pending_for_app("word")
        .await
        .expect("drain pending word docs");
    assert_eq!(drain.attempted, 1);
    assert_eq!(drain.indexed, 1);
    assert_eq!(drain.failed, 0);

    let hits = kb
        .hybrid_search_engine()
        .search(
            "SEC-KEY-2026-4410",
            &HybridSearchOptions::new(3).with_workspace("ws_deferred"),
        )
        .expect("search drained rtf");
    assert!(!hits.is_empty());
    assert_eq!(hits[0].file_name, "deferred_sop.rtf");
    assert_eq!(hits[0].app_source, "word");
    assert!(hits[0].structural_path.contains("Quản lý Khóa"));
}
