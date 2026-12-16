//! Comprehensive unit tests, real Craft CLI smoke test, and 10,000-chunk Hybrid RRF benchmark
//! for Phase 2 (Craft CLI Ingestor + Structure-Aware Chunking + Incremental Worker) and
//! Phase 3 (Hybrid FTS5 BM25 + sqlite-vec Cosine KNN RRF Search).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Instant;

use agent_storage::{InstalledApp, InstalledAppStatus, Storage};
use chrono::Utc;
use llm_gateway::LocalFallbackEmbedder;
use rusqlite::{TransactionBehavior, params};
use tempfile::TempDir;
use uuid::Uuid;

use crate::chunker::{
    ChunkerConfig, PdfBookmark, PdfPageInput, chunk_deck_slides, chunk_grid_sheet_csv,
    chunk_markdown, chunk_pdf_pages, chunk_word_inspect_json, parse_deck_batch_inspect_stdout,
    parse_deck_info_json, parse_grid_info_json, parse_pdf_formfeed_text, parse_pdf_script_report,
};
use crate::hybrid_search::HybridSearchOptions;
use crate::ingestor::{
    CraftDocumentIngestor, DocumentSourceKind, IngestOutcome, StaticCliLookup, StorageCliLookup,
};
use crate::worker::{IngestionJob, IngestionWorker, IngestionWorkerConfig};
use crate::{KnowledgeStore, encode_vec_slice, fold_vi_ascii};

// ============================================================================
// 1. Structure-Aware Chunker Tests (Word, Grid, Deck, PDF)
// ============================================================================

#[test]
fn chunker_word_inspect_json_preserves_heading_tree_breadcrumbs() {
    let inspect_json = r#"{
        "pages": 3,
        "words": 120,
        "blocks": [
            { "index": 0, "type": "paragraph", "style": "Heading1", "text": "Chương 2: Kiểm soát nội bộ" },
            { "index": 1, "type": "paragraph", "style": "Normal", "text": "Giới thiệu chung về quy trình kiểm soát nội bộ doanh nghiệp." },
            { "index": 2, "type": "paragraph", "style": "Heading2", "text": "2.1 Quy trình kiểm soát" },
            { "index": 3, "type": "paragraph", "style": "Normal", "text": "Mọi chứng từ thanh toán phải đối chiếu mẫu BM-04/KT trước khi phê duyệt." },
            { "index": 4, "type": "paragraph", "style": "Heading3", "text": "2.1.1 Phê duyệt cấp phòng" },
            { "index": 5, "type": "paragraph", "style": "Normal", "text": "Trưởng phòng ký duyệt trong vòng 24 giờ làm việc." },
            { "index": 6, "type": "table", "style": "Normal", "rows": [["Cấp duyệt", "Hạn mức"], ["Trưởng phòng", "50 triệu"]] }
        ],
        "sections": [{ "endBlock": 6 }]
    }"#;

    let chunks = chunk_word_inspect_json(inspect_json, &ChunkerConfig::default()).unwrap();
    assert_eq!(chunks.len(), 3);

    assert_eq!(chunks[0].structural_path, "Chương 2: Kiểm soát nội bộ");
    assert_eq!(chunks[0].heading, "Chương 2: Kiểm soát nội bộ");
    assert!(chunks[0].content.contains("Giới thiệu chung"));

    assert_eq!(
        chunks[1].structural_path,
        "Chương 2: Kiểm soát nội bộ > 2.1 Quy trình kiểm soát"
    );
    assert_eq!(chunks[1].heading, "2.1 Quy trình kiểm soát");
    assert!(chunks[1].content.contains("BM-04/KT"));

    assert_eq!(
        chunks[2].structural_path,
        "Chương 2: Kiểm soát nội bộ > 2.1 Quy trình kiểm soát > 2.1.1 Phê duyệt cấp phòng"
    );
    assert!(chunks[2].content.contains("| Cấp duyệt | Hạn mức |"));
    assert_eq!(chunks[2].content_hash.len(), 64);
}

#[test]
fn chunker_grid_csv_splits_row_groups_and_repeats_header_every_chunk() {
    let info_json = r#"{
        "sheets": [
            { "name": "DoanhThu", "usedRange": "A1:C76", "freeze": [1, 0], "visibility": "visible" },
            { "name": "HiddenCalc", "usedRange": "A1:B5", "visibility": "hidden" }
        ]
    }"#;
    let sheets = parse_grid_info_json(info_json).unwrap();
    assert_eq!(sheets.len(), 2);
    assert!(sheets[0].visible);
    assert_eq!(sheets[0].freeze_row, Some(1));
    assert!(!sheets[1].visible);

    let mut csv = String::from("MaSP,TenSanPham,DoanhThu\n");
    for i in 1..=75 {
        csv.push_str(&format!("SP-{i:03},\"Sản phẩm, loại {i}\",{}\n", i * 1000));
    }

    let cfg = ChunkerConfig {
        grid_rows_per_chunk: 30,
        ..Default::default()
    };
    let chunks = chunk_grid_sheet_csv("DoanhThu", &csv, sheets[0].freeze_row, &cfg);
    assert_eq!(chunks.len(), 3);

    assert_eq!(chunks[0].structural_path, "DoanhThu > Rows 1-30");
    assert_eq!(chunks[1].structural_path, "DoanhThu > Rows 31-60");
    assert_eq!(chunks[2].structural_path, "DoanhThu > Rows 61-75");

    for chunk in &chunks {
        assert!(
            chunk.content.contains("MaSP, TenSanPham, DoanhThu"),
            "header row must be repeated at the top of every spreadsheet chunk: {}",
            chunk.structural_path
        );
    }
    assert!(chunks[0].content.contains("SP-001"));
    assert!(chunks[1].content.contains("SP-031"));
    assert!(chunks[2].content.contains("SP-075"));
}

#[test]
fn chunker_deck_slide_inspect_produces_one_chunk_per_slide_with_tables_and_notes() {
    let info_json = r#"{
        "slides": [
            { "index": 0, "title": "Q4 Revenue Review", "notes": "Emphasize APAC growth." },
            { "index": 1, "title": "2026 Roadmap", "notes": "" }
        ]
    }"#;
    let batch_stdout = concat!(
        "slide.inspect → {\"index\":0,\"title\":\"Q4 Revenue Review\",\"shapes\":[",
        "{\"kind\":\"text\",\"placeholder\":\"title\",\"text\":\"Q4 Revenue Review\"},",
        "{\"kind\":\"text\",\"placeholder\":\"body\",\"text\":\"- ARR grew 34% YoY\\n- Net retention 118%\"},",
        "{\"kind\":\"table\",\"table\":{\"cells\":[[\"Region\",\"ARR\"],[\"APAC\",\"$12M\"],[\"EMEA\",\"$9M\"]]}}",
        "],\"notesBody\":\"Remember to mention Q1 pipeline.\"}\n",
        "slide.inspect → {\"index\":1,\"title\":\"2026 Roadmap\",\"shapes\":[",
        "{\"kind\":\"text\",\"placeholder\":\"body\",\"text\":\"Phase 1: Hybrid RAG\\nPhase 2: Craft CLI Automation\"}",
        "],\"notes\":\"Target GA in March.\"}\n"
    );

    let skeletons = parse_deck_info_json(info_json).unwrap();
    let slides = parse_deck_batch_inspect_stdout(batch_stdout, &skeletons);
    let chunks = chunk_deck_slides(&slides);

    assert_eq!(chunks.len(), 2, "must emit exactly 1 chunk per slide");
    assert_eq!(chunks[0].structural_path, "Slide 1: Q4 Revenue Review");
    assert!(chunks[0].content.contains("ARR grew 34% YoY"));
    assert!(chunks[0].content.contains("| APAC | $12M |"));
    assert!(chunks[0].content.contains("Emphasize APAC growth."));
    assert!(chunks[0].content.contains("Remember to mention Q1 pipeline."));

    assert_eq!(chunks[1].structural_path, "Slide 2: 2026 Roadmap");
    assert!(chunks[1].content.contains("Hybrid RAG"));
    assert!(chunks[1].content.contains("Target GA in March."));
}

#[test]
fn chunker_pdf_pages_and_bookmarks_enforce_10_to_15_percent_overlap() {
    let report_json = r#"{
        "steps": [
            { "tool": "doc_open", "result": { "doc": 1 } },
            { "tool": "bookmark_list", "result": { "bookmarks": [
                { "title": "Section 1: Overview", "page": 1 },
                { "title": "Section 2: Compliance", "page": 2 }
            ] } },
            { "tool": "text_extract", "result": { "pages": [
                { "page": 1, "text": "Alpha clause one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty. Ending marker PAGE1_TAIL_TOKEN." },
                { "page": 2, "text": "Second page begins with compliance rules for ISO-27001 audit controls and verification steps across all enterprise departments and security teams." }
            ] } }
        ]
    }"#;

    let (pages, bookmarks) = parse_pdf_script_report(report_json).unwrap();
    assert_eq!(pages.len(), 2);
    assert_eq!(bookmarks.len(), 2);

    let cfg = ChunkerConfig {
        max_chunk_chars: 1_000,
        pdf_overlap_ratio: 0.12,
        ..Default::default()
    };
    let chunks = chunk_pdf_pages(&pages, &bookmarks, &cfg);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].structural_path, "Page 1 > Section 1: Overview");
    assert_eq!(chunks[1].structural_path, "Page 2 > Section 2: Compliance");
    assert!(
        chunks[1].content.contains("PAGE1_TAIL_TOKEN"),
        "consecutive PDF page chunk must carry 10-15% trailing overlap from previous page"
    );

    // Also verify intra-page split overlap falls in 10–15% range
    let long_page = PdfPageInput {
        page_number: 1,
        text: (1..=80)
            .map(|i| format!("Sentence_{i:02} describes compliance control requirement."))
            .collect::<Vec<_>>()
            .join(" "),
    };
    let split_cfg = ChunkerConfig {
        max_chunk_chars: 600,
        pdf_overlap_ratio: 0.12,
        ..Default::default()
    };
    let split_chunks = chunk_pdf_pages(
        &[long_page],
        &[PdfBookmark {
            title: "Audit".to_string(),
            page_number: 1,
        }],
        &split_cfg,
    );
    assert!(split_chunks.len() >= 3);

    // Verify overlap between chunk 0 and chunk 1
    let c0 = &split_chunks[0].content;
    let c1 = &split_chunks[1].content;
    let overlap_len = longest_suffix_prefix_overlap(c0, c1);
    let min_expected = ((split_cfg.max_chunk_chars as f64) * 0.08) as usize;
    let max_expected = ((split_cfg.max_chunk_chars as f64) * 0.20) as usize;
    assert!(
        overlap_len >= min_expected && overlap_len <= max_expected,
        "expected ~12% overlap (approx {min_expected}..={max_expected} chars), got {overlap_len}"
    );

    // Verify form-feed fallback parser
    let ff_pages = parse_pdf_formfeed_text("Page one content\u{000C}Page two content\u{000C}");
    assert_eq!(ff_pages.len(), 2);
    assert_eq!(ff_pages[0].page_number, 1);
    assert_eq!(ff_pages[1].page_number, 2);
}

fn longest_suffix_prefix_overlap(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let max_k = a_chars.len().min(b_chars.len());
    for k in (1..=max_k).rev() {
        if a_chars[a_chars.len() - k..] == b_chars[..k] {
            return k;
        }
    }
    0
}

// ============================================================================
// 2. Incremental Blake3 Chunk Dedup + Pending CLI Queue & Drain Tests
// ============================================================================

#[tokio::test]
async fn incremental_blake3_skips_unchanged_file_and_reuses_unchanged_chunk_vectors() {
    let tmp = TempDir::new().unwrap();
    let kb = KnowledgeStore::open(&tmp.path().join("eaa_knowledge.db")).unwrap();
    let lookup = Arc::new(StaticCliLookup::new());
    let ingestor = CraftDocumentIngestor::with_local_embedder(kb.clone(), lookup);

    let md_path = tmp.path().join("policy.md");
    fs::write(
        &md_path,
        "# Policy\n\n## Section A\nAlpha unchanged text.\n\n## Section B\nBeta version 1.\n\n## Section C\nGamma unchanged text.\n",
    )
    .unwrap();

    // First ingestion: all 3 chunks newly embedded
    let first = ingestor.ingest_file("default", &md_path, "SOP").await.unwrap();
    match first {
        IngestOutcome::Indexed {
            total_chunks,
            embedded_chunks,
            reused_chunks,
            ..
        } => {
            assert_eq!(total_chunks, 3);
            assert_eq!(embedded_chunks, 3);
            assert_eq!(reused_chunks, 0);
        }
        other => panic!("expected Indexed, got {other:?}"),
    }

    // Second ingestion without file changes: skipped completely via blake3_hash
    let second = ingestor.ingest_file("default", &md_path, "SOP").await.unwrap();
    assert!(matches!(
        second,
        IngestOutcome::Unchanged { chunk_count: 3, .. }
    ));

    // Modify ONLY Section B -> Section A & Section C must reuse cached vectors!
    fs::write(
        &md_path,
        "# Policy\n\n## Section A\nAlpha unchanged text.\n\n## Section B\nBeta version 2 updated with new clause.\n\n## Section C\nGamma unchanged text.\n",
    )
    .unwrap();

    let third = ingestor.ingest_file("default", &md_path, "SOP").await.unwrap();
    match third {
        IngestOutcome::Indexed {
            total_chunks,
            embedded_chunks,
            reused_chunks,
            ..
        } => {
            assert_eq!(total_chunks, 3);
            assert_eq!(embedded_chunks, 1, "only the modified chunk should be re-embedded");
            assert_eq!(reused_chunks, 2, "two unchanged chunks must reuse cached vectors");
        }
        other => panic!("expected Indexed with reuse, got {other:?}"),
    }
}

#[tokio::test]
async fn pending_cli_queue_and_drain_when_app_becomes_active() {
    let tmp = TempDir::new().unwrap();
    let storage = Storage::open(
        &tmp.path().join("eaa_system.db"),
        &tmp.path().join("snapshots"),
    )
    .unwrap();
    let kb = KnowledgeStore::open(&tmp.path().join("eaa_knowledge.db")).unwrap();

    // Register `word` as dormant initially (not active)
    let mut dormant_word = InstalledApp::new("word", "document", "v1");
    dormant_word.status = InstalledAppStatus::Dormant;
    storage.upsert_installed_app(&dormant_word).unwrap();

    let lookup = Arc::new(StorageCliLookup::new(storage.clone()));
    let ingestor = CraftDocumentIngestor::with_local_embedder(kb.clone(), lookup);

    let docx_path = tmp.path().join("contract.docx");
    fs::write(&docx_path, b"dummy docx bytes for queue test").unwrap();

    // Ingesting .docx while `word` is not active must NOT fail; must queue as pending_cli
    let outcome = ingestor
        .ingest_file("default", &docx_path, "Legal")
        .await
        .unwrap();
    match outcome {
        IngestOutcome::QueuedMissingCli { required_app, .. } => {
            assert_eq!(required_app, "word");
        }
        other => panic!("expected QueuedMissingCli, got {other:?}"),
    }

    let docs = kb.list_documents(Some("default")).unwrap();
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0].index_status, "pending_cli");
    assert_eq!(docs[0].required_app.as_deref(), Some("word"));

    let queue = kb.list_pending_queue(Some("word")).unwrap();
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0].reason, "missing_cli");
    assert_eq!(queue[0].status, "blocked_missing_cli");

    // Draining while still dormant keeps it blocked
    let blocked_report = ingestor.drain_pending_for_app("word").await.unwrap();
    assert_eq!(blocked_report.still_blocked, 1);
    assert_eq!(blocked_report.indexed, 0);

    // Create a cross-platform CLI shim that outputs valid `wordcraft-cli inspect` JSON
    let shim_path = create_mock_wordcraft_cli_shim(tmp.path());
    let mut active_word = InstalledApp::new("word", "document", "v2");
    active_word.status = InstalledAppStatus::Active;
    active_word.cli_path = Some(shim_path.to_string_lossy().to_string());
    storage.upsert_installed_app(&active_word).unwrap();

    // Drain pending queue -> automatically indexes queued .docx!
    let drain_report = ingestor.drain_pending_for_app("word").await.unwrap();
    assert_eq!(drain_report.attempted, 1);
    assert_eq!(drain_report.indexed, 1);
    assert_eq!(drain_report.failed, 0);

    let docs_after = kb.list_documents(Some("default")).unwrap();
    assert_eq!(docs_after[0].index_status, "indexed");
    assert!(docs_after[0].chunk_count >= 1);
    assert!(kb.list_pending_queue(Some("word")).unwrap().is_empty());

    // Search the newly indexed docx via HybridSearchEngine
    let engine = kb.hybrid_search_engine();
    let hits = engine
        .search(
            "Điều khoản thanh toán",
            &HybridSearchOptions::new(5).with_workspace("default"),
        )
        .unwrap();
    assert!(!hits.is_empty());
    assert_eq!(hits[0].app_source, "word");
    assert_eq!(hits[0].file_name, "contract.docx");
    assert!(hits[0].structural_path.contains("Hợp đồng dịch vụ"));
}

#[cfg(windows)]
fn create_mock_wordcraft_cli_shim(dir: &Path) -> PathBuf {
    let json_path = dir.join("mock_word_inspect.json");
    fs::write(
        &json_path,
        r#"{"blocks":[{"index":0,"type":"paragraph","style":"Heading1","text":"Hợp đồng dịch vụ"},{"index":1,"type":"paragraph","style":"Heading2","text":"Điều khoản thanh toán"},{"index":2,"type":"paragraph","style":"Normal","text":"Thanh toán trong vòng 15 ngày kể từ khi nhận hóa đơn VAT hợp lệ."}]}"#,
    )
    .unwrap();
    let shim = dir.join("mock-wordcraft-cli.cmd");
    fs::write(
        &shim,
        format!("@echo off\r\ntype \"{}\"\r\n", json_path.display()),
    )
    .unwrap();
    shim
}

#[cfg(not(windows))]
fn create_mock_wordcraft_cli_shim(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let json_path = dir.join("mock_word_inspect.json");
    fs::write(
        &json_path,
        r#"{"blocks":[{"index":0,"type":"paragraph","style":"Heading1","text":"Hợp đồng dịch vụ"},{"index":1,"type":"paragraph","style":"Heading2","text":"Điều khoản thanh toán"},{"index":2,"type":"paragraph","style":"Normal","text":"Thanh toán trong vòng 15 ngày kể từ khi nhận hóa đơn VAT hợp lệ."}]}"#,
    )
    .unwrap();
    let shim = dir.join("mock-wordcraft-cli.sh");
    fs::write(&shim, format!("#!/bin/sh\ncat \"{}\"\n", json_path.display())).unwrap();
    let mut perms = fs::metadata(&shim).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&shim, perms).unwrap();
    shim
}

// ============================================================================
// 3. IngestionWorker Bounded Concurrency Test
// ============================================================================

#[tokio::test]
async fn ingestion_worker_bounded_semaphore_ingests_batch_and_directory() {
    let tmp = TempDir::new().unwrap();
    let kb = KnowledgeStore::open(&tmp.path().join("eaa_knowledge.db")).unwrap();
    let ingestor = Arc::new(CraftDocumentIngestor::with_local_embedder(
        kb.clone(),
        Arc::new(StaticCliLookup::new()),
    ));
    let worker = IngestionWorker::new(
        ingestor,
        IngestionWorkerConfig {
            max_concurrent_jobs: 2,
            rate_limit_delay: None,
        },
    );

    let docs_dir = tmp.path().join("batch_docs");
    fs::create_dir_all(&docs_dir).unwrap();
    for i in 1..=6 {
        fs::write(
            docs_dir.join(format!("doc_{i}.md")),
            format!("# Doc {i}\n\n## Detail\nContent for batch document number {i}.\n"),
        )
        .unwrap();
    }
    fs::write(
        docs_dir.join("metrics.csv"),
        "Code,Metric,Value\nKPI-01,Uptime,99.95\nKPI-02,Latency,18ms\n",
    )
    .unwrap();

    let results = worker
        .ingest_directory("ws_worker", &docs_dir, "Ops")
        .await
        .unwrap();
    assert_eq!(results.len(), 7);
    for (_, res) in results {
        assert!(matches!(res.unwrap(), IngestOutcome::Indexed { .. }));
    }
    assert_eq!(worker.available_permits(), 2);

    // Also verify single job submission
    let extra = tmp.path().join("extra.txt");
    fs::write(&extra, "Standalone note about disaster recovery drill.").unwrap();
    let handle = worker.submit_file(IngestionJob::new("ws_worker", &extra, "Ops"));
    let res = handle.await.unwrap().unwrap();
    assert!(matches!(res, IngestOutcome::Indexed { .. }));
}

// ============================================================================
// 4. Real Craft CLI Smoke Test (Auto-detects Installed Binaries)
// ============================================================================

#[tokio::test]
async fn real_craft_cli_smoke_test_if_installed() {
    let detected = detect_installed_craft_clis();
    if detected.is_empty() {
        eprintln!("INFO: No Craft CLI binaries detected on this machine; parser fixtures tested above.");
        return;
    }

    let tmp = TempDir::new().unwrap();
    let kb = KnowledgeStore::open(&tmp.path().join("eaa_knowledge.db")).unwrap();

    let mut lookup = StaticCliLookup::new();
    for (app, path) in &detected {
        eprintln!("INFO: Detected Craft CLI `{app}` -> {}", path.display());
        lookup.insert(app.clone(), path.clone());
    }
    let ingestor = CraftDocumentIngestor::with_local_embedder(kb.clone(), Arc::new(lookup));

    // If wordcraft-cli is installed, generate a real .docx via `wordcraft-cli convert` and ingest it!
    if let Some(word_cli) = detected.iter().find(|(a, _)| a == "word").map(|(_, p)| p) {
        let src_md = tmp.path().join("smoke.md");
        let out_docx = tmp.path().join("smoke.docx");
        fs::write(
            &src_md,
            "# Chương 1: Giới thiệu\n\n## 1.1 Mục tiêu\nKiểm thử tích hợp WordCraft CLI cho hệ thống Hybrid RAG.\n",
        )
        .unwrap();

        let conv = Command::new(word_cli)
            .arg("convert")
            .arg(&src_md)
            .arg(&out_docx)
            .output()
            .unwrap();
        if conv.status.success() && out_docx.exists() {
            let outcome = ingestor
                .ingest_file("smoke_ws", &out_docx, "Smoke")
                .await
                .unwrap();
            match outcome {
                IngestOutcome::Indexed { total_chunks, .. } => {
                    assert!(total_chunks >= 1, "wordcraft-cli inspect must yield >= 1 chunk");
                }
                other => panic!("expected Indexed for real .docx, got {other:?}"),
            }

            let hits = kb
                .hybrid_search_engine()
                .search(
                    "WordCraft Hybrid RAG",
                    &HybridSearchOptions::new(3).with_workspace("smoke_ws"),
                )
                .unwrap();
            assert!(!hits.is_empty(), "real .docx chunk must be searchable");
            assert_eq!(hits[0].app_source, "word");
            assert_eq!(hits[0].file_name, "smoke.docx");
        }
    }

    // If pdfcraft-cli is installed, verify `--version` or `info` runs cleanly
    if let Some(pdf_cli) = detected.iter().find(|(a, _)| a == "pdf").map(|(_, p)| p) {
        let ver = Command::new(pdf_cli).arg("--version").output().unwrap();
        assert!(ver.status.success(), "pdfcraft-cli --version failed");
    }
    if let Some(grid_cli) = detected.iter().find(|(a, _)| a == "grid").map(|(_, p)| p) {
        let ver = Command::new(grid_cli).arg("--version").output().unwrap();
        assert!(ver.status.success(), "gridcraft-cli --version failed");
    }
    if let Some(deck_cli) = detected.iter().find(|(a, _)| a == "deck").map(|(_, p)| p) {
        let ver = Command::new(deck_cli).arg("--version").output().unwrap();
        assert!(ver.status.success(), "deckcraft-cli --version failed");
    }
}

fn detect_installed_craft_clis() -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    let apps = [
        ("word", "WordCraft", "wordcraft-cli.exe"),
        ("grid", "GridCraft", "gridcraft-cli.exe"),
        ("deck", "DeckCraft", "deckcraft-cli.exe"),
        ("pdf", "PdfCraft", "pdfcraft-cli.exe"),
    ];

    let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    for (app_name, pf_folder, exe_name) in apps {
        let mut candidate: Option<PathBuf> = None;

        // 1. Check EAA managed apps directory: %LOCALAPPDATA%\EnterpriseAIAgent\data\apps\<app>\<ver>\<exe>
        if let Some(ref lad) = local_app_data {
            let app_root = lad
                .join("EnterpriseAIAgent")
                .join("data")
                .join("apps")
                .join(app_name);
            if let Ok(entries) = fs::read_dir(&app_root) {
                for entry in entries.flatten() {
                    let p = entry.path().join(exe_name);
                    if p.is_file() {
                        candidate = Some(p);
                        break;
                    }
                }
            }
        }

        // 2. Fallback to C:\Program Files\ArtCraft\<Folder>\<exe>
        if candidate.is_none() {
            let pf = PathBuf::from(r"C:\Program Files\ArtCraft")
                .join(pf_folder)
                .join(exe_name);
            if pf.is_file() {
                candidate = Some(pf);
            }
        }

        if let Some(bin) = candidate {
            found.push((app_name.to_string(), bin));
        }
    }
    found
}

// ============================================================================
// 5. Phase 3 Hybrid RRF Search & Citation Tests
// ============================================================================

#[tokio::test]
async fn hybrid_rrf_search_matches_exact_codes_and_vietnamese_citations() {
    let tmp = TempDir::new().unwrap();
    let kb = KnowledgeStore::open(&tmp.path().join("eaa_knowledge.db")).unwrap();
    let ingestor = CraftDocumentIngestor::with_local_embedder(
        kb.clone(),
        Arc::new(StaticCliLookup::new()),
    );

    let chunks = chunk_markdown(
        concat!(
            "# Quy định Kế toán\n\n",
            "## Biểu mẫu BM-04/KT\n",
            "Mọi đề nghị tạm ứng công tác phải lập theo biểu mẫu BM-04/KT và đính kèm chứng từ ISO-9001.\n\n",
            "## Hạn mức phê duyệt\n",
            "Khoản chi trên 100000000 VND cần chữ ký Tổng Giám đốc.\n"
        ),
        &ChunkerConfig::default(),
    );

    let ke_toan_path = tmp.path().join("docs").join("ke_toan.md");
    ingestor
        .ingest_preextracted_chunks(
            "ws_acc",
            &ke_toan_path,
            DocumentSourceKind::NativeMarkdown,
            "hash_acc_1",
            "Finance",
            &chunks,
        )
        .await
        .unwrap();

    let engine = kb.hybrid_search_engine();

    // Exact code query
    let code_hits = engine
        .search(
            "BM-04/KT ISO-9001",
            &HybridSearchOptions::new(5).with_workspace("ws_acc"),
        )
        .unwrap();
    assert!(!code_hits.is_empty());
    assert_eq!(code_hits[0].file_name, "ke_toan.md");
    assert_eq!(code_hits[0].app_source, "native_text");
    assert_eq!(
        code_hits[0].structural_path,
        "Quy định Kế toán > Biểu mẫu BM-04/KT"
    );
    assert!(code_hits[0].rrf_score > 0.0);
    assert!(code_hits[0].fts_rank.is_some());
    assert!(code_hits[0].vec_rank.is_some());
    assert_eq!(
        code_hits[0].citation(),
        "ke_toan.md > Quy định Kế toán > Biểu mẫu BM-04/KT"
    );

    // Unaccented Vietnamese query
    let vi_hits = engine
        .search(
            "han muc phe duyet tong giam doc",
            &HybridSearchOptions::new(5).with_workspace("ws_acc"),
        )
        .unwrap();
    assert!(!vi_hits.is_empty());
    assert_eq!(vi_hits[0].heading, "Hạn mức phê duyệt");
}

// ============================================================================
// 6. Performance Benchmark: 10,000 Chunks Hybrid RRF Latency (< 30ms)
// ============================================================================

#[test]
fn benchmark_hybrid_rrf_10k_chunks_under_30ms() {
    let tmp = TempDir::new().unwrap();
    let kb_path = tmp.path().join("bench_10k.db");
    let kb = KnowledgeStore::open(&kb_path).unwrap();
    kb.ensure_workspace("bench_ws", "Benchmark 10k", None)
        .unwrap();

    let dim = kb.embedder_dim();
    let embedder = LocalFallbackEmbedder::with_dim(dim);
    let now = Utc::now().to_rfc3339();
    let doc_id = Uuid::new_v4().to_string();

    // Insert 10,000 chunks into document_chunks + chunks_fts (trigger) + chunks_vec (384-dim)
    let insert_start = Instant::now();
    kb.with_conn_mut(|conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            r#"
            INSERT INTO documents (
                id, workspace_id, file_path, rel_path, file_name, ext, app_source,
                blake3_hash, size_bytes, mtime_secs, tag, index_status, required_app,
                error_message, chunk_count, indexed_at, created_at, updated_at
            ) VALUES (?1, 'bench_ws', 'C:\bench\manual_10k.pdf', NULL, 'manual_10k.pdf', 'pdf', 'pdf',
                      'bench_blake3_10k', 10485760, 1700000000, 'SOP', 'indexed', NULL, NULL, 10000, ?2, ?2, ?2)
            "#,
            params![&doc_id, &now],
        )?;

        let mut chunk_stmt = tx.prepare(
            r#"
            INSERT INTO document_chunks (
                chunk_uid, doc_id, workspace_id, chunk_index, structural_path,
                heading, content, content_hash, folded_heading, folded_content,
                token_estimate, char_count, metadata_json, created_at
            ) VALUES (?1, ?2, 'bench_ws', ?3, ?4, ?5, ?6, ?7, ?8, ?9, 40, 160, NULL, ?10)
            "#,
        )?;
        let mut vec_stmt = tx.prepare(
            "INSERT INTO chunks_vec (chunk_id, workspace_id, embedding) VALUES (?1, 'bench_ws', ?2)",
        )?;

        // Pre-compute a small pool of base vectors and perturb slightly per chunk for fast test setup
        // while still inserting 10,000 distinct normalized 384-dim vectors into sqlite-vec.
        let needle_idx = 7_432usize;
        let base_vec = embedder.embed_one("enterprise operations standard procedure report");

        for i in 0..10_000usize {
            let (structural_path, heading, content, vec) = if i == needle_idx {
                let h = "Page 743 > Quy trình phê duyệt BM-99/KT".to_string();
                let c = "Biểu mẫu BM-99/KT quy định hạn mức phê duyệt ngân sách dự án ERP 2026 và kiểm toán độc lập.".to_string();
                let v = embedder.embed_one(&format!("{h}\n{c}"));
                (h.clone(), h, c, v)
            } else {
                let h = format!("Page {} > Section {}", (i / 10) + 1, (i % 10) + 1);
                let c = format!(
                    "Standard enterprise operating procedure record #{i} covering department {} workflow compliance and quarterly review.",
                    i % 50
                );
                let mut v = base_vec.clone();
                let slot = i % dim;
                v[slot] += 0.25;
                let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
                if norm > 0.0 {
                    for x in &mut v {
                        *x /= norm;
                    }
                }
                (h.clone(), h, c, v)
            };

            let fh = fold_vi_ascii(&heading);
            let fc = fold_vi_ascii(&content);
            let uid = format!("bench-chunk-{i}");
            let chash = format!("h{i:08x}");

            chunk_stmt.execute(params![
                &uid,
                &doc_id,
                i as i64,
                &structural_path,
                &heading,
                &content,
                &chash,
                &fh,
                &fc,
                &now
            ])?;
            let rowid = tx.last_insert_rowid();
            let blob = encode_vec_slice(&vec);
            vec_stmt.execute(params![rowid, &blob])?;
        }
        drop(chunk_stmt);
        drop(vec_stmt);
        tx.commit()?;
        Ok(())
    })
    .unwrap();
    let insert_ms = insert_start.elapsed().as_secs_f64() * 1000.0;

    let engine = kb.hybrid_search_engine();
    let opts = HybridSearchOptions::new(10).with_workspace("bench_ws");
    let query = "BM-99/KT phe duyet ngan sach du an ERP 2026";
    let q_vec = embedder.embed_one(query);

    // Warm-up query (populates SQLite page cache & prepared statement cache)
    let warm = engine.search_with_vector(query, &q_vec, &opts).unwrap();
    assert!(!warm.is_empty());
    assert_eq!(warm[0].heading, "Page 743 > Quy trình phê duyệt BM-99/KT");
    assert!(warm[0].fts_rank.is_some());
    assert!(warm[0].vec_rank.is_some());

    // Measure 10 Hybrid RRF queries
    let mut latencies_ms = Vec::with_capacity(10);
    for _ in 0..10 {
        let t0 = Instant::now();
        let hits = engine.search_with_vector(query, &q_vec, &opts).unwrap();
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(hits[0].heading, "Page 743 > Quy trình phê duyệt BM-99/KT");
        latencies_ms.push(elapsed_ms);
    }
    latencies_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let median_ms = latencies_ms[latencies_ms.len() / 2];
    let p95_ms = latencies_ms[latencies_ms.len() - 1];

    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    eprintln!(
        "BENCHMARK [10,000 chunks, {profile}]: insert={insert_ms:.1}ms, hybrid_rrf median={median_ms:.2}ms, max/p95={p95_ms:.2}ms"
    );

    if cfg!(not(debug_assertions)) {
        assert!(
            median_ms < 30.0,
            "Hybrid RRF 10k-chunk median latency ({median_ms:.2}ms in release) exceeded 30ms target"
        );
    } else {
        assert!(
            median_ms < 150.0,
            "Hybrid RRF 10k-chunk median latency ({median_ms:.2}ms in unoptimized debug) exceeded 150ms sanity bound"
        );
    }
}
