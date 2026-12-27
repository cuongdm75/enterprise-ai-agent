//! End-to-end Stage 2A tests for pure-Rust PDF/DOCX/PPTX/XLSX ingestion, Vietnamese chunking,
//! unchanged-hash tag updates, failed-status persistence, and `IngestionWorker` retry/reindex.

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use agent_knowledge::chunker::{
    ChunkerConfig, DEFAULT_MAX_CHUNK_TOKENS, StructuredChunk, chunk_markdown, estimate_tokens,
};
use agent_knowledge::pdf_fast::{PdfFastOutcome, try_extract_pdf_chunks};
use agent_knowledge::{
    CraftDocumentIngestor, IngestOutcome, IngestionJob, IngestionWorker, IngestionWorkerConfig,
    KnowledgeStore, StaticCliLookup,
};
use rusqlite::params;
use tempfile::TempDir;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

fn write_zip(path: &Path, entries: &[(&str, &str)]) {
    let file = File::create(path).expect("create zip");
    let mut writer = ZipWriter::new(file);
    let opts = SimpleFileOptions::default();
    for (name, body) in entries {
        writer.start_file(*name, opts).expect("start entry");
        writer.write_all(body.as_bytes()).expect("write entry");
    }
    writer.finish().expect("finish zip");
}

/// Builds a minimal, valid PDF 1.4 file containing the provided ASCII text lines on 1 page.
fn build_minimal_pdf(lines: &[&str]) -> Vec<u8> {
    let mut content = String::from("BT\n/F1 12 Tf\n72 720 Td\n16 TL\n");
    for (i, line) in lines.iter().enumerate() {
        let escaped = line
            .replace('\\', "\\\\")
            .replace('(', "\\(")
            .replace(')', "\\)");
        if i == 0 {
            content.push_str(&format!("({escaped}) Tj\n"));
        } else {
            content.push_str(&format!("T* ({escaped}) Tj\n"));
        }
    }
    content.push_str("ET\n");

    let objs: Vec<String> = vec![
        "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_string(),
        "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_string(),
        "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>\nendobj\n".to_string(),
        format!(
            "4 0 obj\n<< /Length {} >>\nstream\n{}endstream\nendobj\n",
            content.len(),
            content
        ),
        "5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".to_string(),
    ];

    let mut pdf = Vec::from(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".as_slice());
    let mut offsets = vec![0usize];
    for obj in &objs {
        offsets.push(pdf.len());
        pdf.extend_from_slice(obj.as_bytes());
    }
    let xref_offset = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n", objs.len() + 1).as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for off in offsets.iter().skip(1) {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            objs.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

fn count_fts_and_vec(kb: &KnowledgeStore, doc_id: &str) -> (i64, i64) {
    kb.with_conn(|conn| {
        let fts: i64 = conn.query_row(
            r#"
            SELECT COUNT(*) FROM chunks_fts
            WHERE rowid IN (SELECT id FROM document_chunks WHERE doc_id = ?1)
            "#,
            params![doc_id],
            |r| r.get(0),
        )?;
        let vec_rows: i64 = conn.query_row(
            r#"
            SELECT COUNT(*) FROM chunks_vec
            WHERE chunk_id IN (SELECT id FROM document_chunks WHERE doc_id = ?1)
            "#,
            params![doc_id],
            |r| r.get(0),
        )?;
        Ok((fts, vec_rows))
    })
    .expect("count fts & vec")
}

#[tokio::test]
async fn zero_cli_ingestion_for_pdf_docx_pptx_xlsx_populates_fts_and_vec() {
    let tmp = TempDir::new().expect("tempdir");
    let kb = KnowledgeStore::open(&tmp.path().join("kb.db")).expect("open kb");
    // Empty CLI lookup — proves ZERO Craft CLIs are required for `.pdf`, `.docx`, `.pptx`, `.xlsx`!
    let ingestor = CraftDocumentIngestor::with_local_embedder(kb.clone(), Arc::new(StaticCliLookup::new()));

    // 1. Real minimal PDF with clean extractable text
    let pdf_path = tmp.path().join("sop_security.pdf");
    let pdf_bytes = build_minimal_pdf(&[
        "Enterprise Security Standard SEC-2026-8810",
        "All production API tokens must rotate every 90 days with audit logging.",
        "Approval requires written sign-off from Engineering Lead and CISO.",
    ]);
    fs::write(&pdf_path, &pdf_bytes).expect("write pdf");

    let pdf_out = ingestor
        .ingest_file("ws_fmt", &pdf_path, "Security")
        .await
        .expect("ingest pdf without CLI");
    let pdf_doc_id = match pdf_out {
        IngestOutcome::Indexed {
            doc_id,
            total_chunks,
            ..
        } => {
            assert!(total_chunks >= 1);
            doc_id
        }
        other => panic!("expected Indexed for PDF fast-path, got {other:?}"),
    };
    let (pdf_fts, pdf_vec) = count_fts_and_vec(&kb, &pdf_doc_id);
    assert!(pdf_fts >= 1 && pdf_vec >= 1 && pdf_fts == pdf_vec);

    // 2. Scanned/low-text PDF triggers NeedsOcrFallback + failed persistence when no pdfcraft-cli
    let scanned_pdf = tmp.path().join("scanned.pdf");
    fs::write(&scanned_pdf, build_minimal_pdf(&["Scan 1"])).expect("write scanned pdf");
    let scanned_outcome = try_extract_pdf_chunks(&scanned_pdf, &ChunkerConfig::default());
    assert!(matches!(
        scanned_outcome,
        PdfFastOutcome::NeedsOcrFallback { .. }
    ));
    let scan_err = ingestor.ingest_file("ws_fmt", &scanned_pdf, "Scan").await;
    assert!(scan_err.is_err(), "scanned PDF without OCR CLI should return error with needs_ocr");

    // 3. DOCX with nested table + header + footnote + endnote + Vietnamese text
    let docx_path = tmp.path().join("quy_che.docx");
    write_zip(
        &docx_path,
        &[
            (
                "word/document.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Chương 1: Quy định thanh toán</w:t></w:r></w:p>
    <w:p><w:r><w:t>Áp dụng cho mọi khoản chi theo mẫu BM-12/TC.</w:t></w:r></w:p>
    <w:tbl>
      <w:tr>
        <w:tc><w:p><w:r><w:t>Cấp duyệt</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>Chi tiết lồng nhau</w:t></w:r></w:p></w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:p><w:r><w:t>Giám đốc</w:t></w:r></w:p></w:tc>
        <w:tc>
          <w:tbl>
            <w:tr><w:tc><w:p><w:r><w:t>Mốc</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Hạn mức</w:t></w:r></w:p></w:tc></w:tr>
            <w:tr><w:tc><w:p><w:r><w:t>Mức A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>200 triệu VND</w:t></w:r></w:p></w:tc></w:tr>
          </w:tbl>
        </w:tc>
      </w:tr>
    </w:tbl>
  </w:body>
</w:document>"#,
            ),
            (
                "word/header1.xml",
                r#"<w:hdr><w:p><w:r><w:t>MÃ TÀI LIỆU: QC-TC-2026</w:t></w:r></w:p></w:hdr>"#,
            ),
            (
                "word/footnotes.xml",
                r#"<w:footnotes><w:footnote w:id="1"><w:p><w:r><w:t>Ghi chú chân trang: cần hóa đơn đỏ VAT.</w:t></w:r></w:p></w:footnote></w:footnotes>"#,
            ),
            (
                "word/endnotes.xml",
                r#"<w:endnotes><w:endnote w:id="1"><w:p><w:r><w:t>Phụ lục cuối tài liệu: đối chiếu quý.</w:t></w:r></w:p></w:endnote></w:endnotes>"#,
            ),
        ],
    );

    let docx_out = ingestor
        .ingest_file("ws_fmt", &docx_path, "Finance")
        .await
        .expect("ingest docx without CLI");
    let docx_doc_id = match docx_out {
        IngestOutcome::Indexed {
            doc_id,
            total_chunks,
            ..
        } => {
            assert!(total_chunks >= 1);
            doc_id
        }
        other => panic!("expected Indexed for DOCX fast-path, got {other:?}"),
    };
    let (docx_fts, docx_vec) = count_fts_and_vec(&kb, &docx_doc_id);
    assert!(docx_fts >= 1 && docx_fts == docx_vec);

    let docx_joined = kb
        .with_conn(|conn| {
            let mut stmt =
                conn.prepare("SELECT content FROM document_chunks WHERE doc_id = ?1")?;
            let rows = stmt.query_map(params![&docx_doc_id], |r| r.get::<_, String>(0))?;
            Ok(rows.filter_map(|r| r.ok()).collect::<Vec<_>>().join("\n"))
        })
        .unwrap();
    assert!(docx_joined.contains("Cấp duyệt"));
    assert!(docx_joined.contains("200 triệu VND"), "nested table content must be preserved");
    assert!(docx_joined.contains("QC-TC-2026"), "header content must be extracted");
    assert!(docx_joined.contains("Ghi chú chân trang"), "footnote content must be extracted");
    assert!(docx_joined.contains("Phụ lục cuối tài liệu"), "endnote content must be extracted");

    // 4. PPTX with non-matching notesSlide number resolved via `.rels` + `a:tbl` table
    let pptx_path = tmp.path().join("roadmap.pptx");
    write_zip(
        &pptx_path,
        &[
            (
                "ppt/presentation.xml",
                r#"<p:presentation xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst></p:presentation>"#,
            ),
            (
                "ppt/_rels/presentation.xml.rels",
                r#"<Relationships><Relationship Id="rId1" Target="slides/slide1.xml"/></Relationships>"#,
            ),
            (
                "ppt/slides/slide1.xml",
                r#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <p:cSld><p:spTree>
    <p:sp><p:nvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>Kế hoạch Q4 2026</a:t></a:r></a:p></p:txBody></p:sp>
    <p:sp><p:nvSpPr><p:nvPr/></p:nvSpPr><p:txBody><a:p><a:r><a:t>Tăng trưởng ARR 45%</a:t></a:r></a:p></p:txBody></p:sp>
    <p:graphicFrame><a:tbl>
      <a:tr><a:tc><a:txBody><a:p><a:r><a:t>Khu vực</a:t></a:r></a:p></a:txBody></a:tc><a:tc><a:txBody><a:p><a:r><a:t>Doanh thu</a:t></a:r></a:p></a:txBody></a:tc></a:tr>
      <a:tr><a:tc><a:txBody><a:p><a:r><a:t>Việt Nam</a:t></a:r></a:p></a:txBody></a:tc><a:tc><a:txBody><a:p><a:r><a:t>18 tỷ</a:t></a:r></a:p></a:txBody></a:tc></a:tr>
    </a:tbl></p:graphicFrame>
  </p:spTree></p:cSld>
</p:sld>"#,
            ),
            (
                "ppt/slides/_rels/slide1.xml.rels",
                r#"<Relationships><Relationship Id="rId9" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide" Target="../notesSlides/notesSlide9.xml"/></Relationships>"#,
            ),
            (
                "ppt/notesSlides/notesSlide9.xml",
                r#"<p:notes><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>Nhấn mạnh mở rộng thị trường miền Trung.</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:notes>"#,
            ),
        ],
    );

    let pptx_out = ingestor
        .ingest_file("ws_fmt", &pptx_path, "Strategy")
        .await
        .expect("ingest pptx without CLI");
    let pptx_doc_id = match pptx_out {
        IngestOutcome::Indexed { doc_id, .. } => doc_id,
        other => panic!("expected Indexed for PPTX fast-path, got {other:?}"),
    };
    let pptx_joined = kb
        .with_conn(|conn| {
            let mut stmt =
                conn.prepare("SELECT content FROM document_chunks WHERE doc_id = ?1")?;
            let rows = stmt.query_map(params![&pptx_doc_id], |r| r.get::<_, String>(0))?;
            Ok(rows.filter_map(|r| r.ok()).collect::<Vec<_>>().join("\n"))
        })
        .unwrap();
    assert!(pptx_joined.contains("Kế hoạch Q4 2026"));
    assert!(pptx_joined.contains("| Việt Nam | 18 tỷ |"));
    assert!(
        pptx_joined.contains("Nhấn mạnh mở rộng thị trường miền Trung"),
        "notesSlide9.xml linked via .rels must be attached to slide1"
    );

    // 5. XLSX multi-sheet with Vietnamese headers, numbers, booleans, cached formula, hidden sheet
    let xlsx_path = tmp.path().join("bao_cao.xlsx");
    let mut sheet1_rows = String::from(
        r#"<row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c><c r="C1" t="s"><v>2</v></c><c r="D1" t="s"><v>3</v></c></row>"#,
    );
    for i in 1..=35 {
        sheet1_rows.push_str(&format!(
            r#"<row r="{}"><c r="A{}" t="inlineStr"><is><t>Mục {i}</t></is></c><c r="B{}"><v>{}</v></c><c r="C{}" t="b"><v>{}</v></c><c r="D{}"><f>B{}*2</f><v>{}</v></c></row>"#,
            i + 1,
            i + 1,
            i + 1,
            i * 100,
            i + 1,
            if i % 2 == 0 { 1 } else { 0 },
            i + 1,
            i + 1,
            i * 200
        ));
    }
    write_zip(
        &xlsx_path,
        &[
            (
                "[Content_Types].xml",
                r#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
  <Override PartName="/xl/worksheets/sheet2.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
  <Override PartName="/xl/worksheets/sheet3.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
  <Override PartName="/xl/sharedStrings.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/>
</Types>"#,
            ),
            (
                "_rels/.rels",
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets>
    <sheet name="DoanhThu" sheetId="1" r:id="rId1"/>
    <sheet name="TổngHợp" sheetId="2" r:id="rId2"/>
    <sheet name="Ẩn" sheetId="3" state="hidden" r:id="rId3"/>
  </sheets>
</workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet3.xml"/>
  <Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" Target="sharedStrings.xml"/>
</Relationships>"#,
            ),
            (
                "xl/sharedStrings.xml",
                r#"<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="4" uniqueCount="4"><si><t>Hạng mục</t></si><si><t>Số tiền</t></si><si><t>Đã duyệt</t></si><si><t>Gấp đôi</t></si></sst>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                &format!(
                    r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{sheet1_rows}</sheetData></worksheet>"#
                ),
            ),
            (
                "xl/worksheets/sheet2.xml",
                r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Chỉ tiêu</t></is></c><c r="B1" t="inlineStr"><is><t>Giá trị</t></is></c></row><row r="2"><c r="A2" t="inlineStr"><is><t>Lợi nhuận ròng</t></is></c><c r="B2"><v>999000</v></c></row></sheetData></worksheet>"#,
            ),
            (
                "xl/worksheets/sheet3.xml",
                r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>HIDDEN_SECRET_VALUE</t></is></c></row></sheetData></worksheet>"#,
            ),
        ],
    );

    let xlsx_out = ingestor
        .ingest_file("ws_fmt", &xlsx_path, "Finance")
        .await
        .expect("ingest xlsx without CLI");
    let xlsx_doc_id = match xlsx_out {
        IngestOutcome::Indexed {
            doc_id,
            total_chunks,
            ..
        } => {
            assert!(total_chunks >= 3, "expected 2 row-group chunks on sheet1 + 1 chunk on sheet2");
            doc_id
        }
        other => panic!("expected Indexed for XLSX fast-path, got {other:?}"),
    };
    let (xlsx_fts, xlsx_vec) = count_fts_and_vec(&kb, &xlsx_doc_id);
    assert_eq!(xlsx_fts, xlsx_vec);

    let xlsx_chunks = kb
        .with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT structural_path, content FROM document_chunks WHERE doc_id = ?1 ORDER BY chunk_index ASC",
            )?;
            let rows = stmt.query_map(params![&xlsx_doc_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            Ok(rows.filter_map(|r| r.ok()).collect::<Vec<_>>())
        })
        .unwrap();
    let doanhthu_chunks: Vec<_> = xlsx_chunks
        .iter()
        .filter(|(p, _)| p.starts_with("DoanhThu"))
        .collect();
    assert_eq!(doanhthu_chunks.len(), 2);
    for (_, content) in doanhthu_chunks {
        assert!(
            content.contains("Hạng mục, Số tiền, Đã duyệt, Gấp đôi"),
            "Vietnamese header row must repeat on every row-group chunk"
        );
    }
    assert!(xlsx_chunks.iter().any(|(_, c)| c.contains("TRUE")));
    assert!(xlsx_chunks.iter().any(|(_, c)| c.contains("7000"))); // cached formula 35*200
    assert!(xlsx_chunks.iter().any(|(_, c)| c.contains("Lợi nhuận ròng") && c.contains("999000")));
    assert!(!xlsx_chunks.iter().any(|(_, c)| c.contains("HIDDEN_SECRET_VALUE")));
}

#[tokio::test]
async fn tag_update_on_unchanged_hash_and_failed_status_persistence_and_retry() {
    let tmp = TempDir::new().expect("tempdir");
    let kb = KnowledgeStore::open(&tmp.path().join("kb.db")).expect("open kb");
    let ingestor = Arc::new(CraftDocumentIngestor::with_local_embedder(
        kb.clone(),
        Arc::new(StaticCliLookup::new()),
    ));
    let worker = IngestionWorker::new(Arc::clone(&ingestor), IngestionWorkerConfig::default());

    let md_path = tmp.path().join("policy.md");
    fs::write(&md_path, "# Quy chế\n\nNội dung chuẩn cho kiểm thử.\n").expect("write md");

    let first = ingestor.ingest_file("ws_ops", &md_path, "Draft").await.unwrap();
    assert!(matches!(first, IngestOutcome::Indexed { .. }));
    let epoch_before = kb.mutation_epoch();

    // Re-ingest unchanged content with new tag -> updates tag + bumps mutation_epoch
    let second = ingestor.ingest_file("ws_ops", &md_path, "Approved").await.unwrap();
    assert!(matches!(second, IngestOutcome::Unchanged { .. }));
    assert!(kb.mutation_epoch() > epoch_before, "mutation_epoch must bump when tag changes");
    let docs = kb.list_documents(Some("ws_ops")).unwrap();
    assert_eq!(docs[0].tag, "Approved");

    // Force reindex succeeds even with unchanged hash
    let forced = worker
        .reindex_file("ws_ops", &md_path, "Approved")
        .await
        .unwrap();
    assert!(matches!(forced, IngestOutcome::Indexed { .. }));

    // Failed ingestion persists `index_status='failed'`, `error_message`, and `indexing_queue` retry row
    let bad_pdf = tmp.path().join("broken_scan.pdf");
    fs::write(&bad_pdf, build_minimal_pdf(&["x"])).expect("write broken pdf");
    let err = ingestor.ingest_file("ws_ops", &bad_pdf, "Scan").await;
    assert!(err.is_err());

    let bad_row: (String, Option<String>) = kb
        .with_conn(|conn| {
            conn.query_row(
                "SELECT index_status, error_message FROM documents WHERE workspace_id = 'ws_ops' AND file_name = 'broken_scan.pdf'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(bad_row.0, "failed");
    assert!(bad_row.1.as_deref().unwrap_or("").contains("needs_ocr"));

    let q_items = kb.list_pending_queue(None).unwrap();
    assert!(
        q_items
            .iter()
            .any(|q| q.file_path.ends_with("broken_scan.pdf")
                && q.status == "failed"
                && q.reason == "retry"),
        "expected failed retry entry in indexing_queue, got {q_items:?}"
    );

    // Replace broken PDF with readable PDF and retry via worker
    fs::write(
        &bad_pdf,
        build_minimal_pdf(&[
            "Recovered PDF Document RECOVER-2026-9901",
            "Now contains plenty of readable enterprise policy text for indexing.",
        ]),
    )
    .expect("rewrite valid pdf");
    let retried = worker.retry_failed_in_workspace("ws_ops").await.unwrap();
    assert_eq!(retried.len(), 1);
    assert!(matches!(retried[0].1.as_ref().unwrap(), IngestOutcome::Indexed { .. }));

    let recovered_status: String = kb
        .with_conn(|conn| {
            conn.query_row(
                "SELECT index_status FROM documents WHERE workspace_id = 'ws_ops' AND file_name = 'broken_scan.pdf'",
                [],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(recovered_status, "indexed");

    // Verify bounded background channel executes cleanly
    let (handle, loop_handle) = worker.spawn_background_channel(4);
    handle
        .enqueue(IngestionJob::new("ws_ops", &md_path, "Final"))
        .await
        .unwrap();
    drop(handle);
    loop_handle.await.unwrap();
}

#[test]
fn vietnamese_legal_anchors_token_estimator_and_table_splitting() {
    // Token estimator distinguishes Vietnamese diacritics from ASCII
    let en = "Standard operating procedure for quarterly review and audit verification.";
    let vi = "Quy định kiểm soát nội bộ và phê duyệt chứng từ thanh toán doanh nghiệp.";
    assert!(estimate_tokens(vi) > estimate_tokens(en));

    // Legal anchors build hierarchical breadcrumbs
    let legal_md = concat!(
        "# Quy chế nội bộ\n\n",
        "Chương I: Quy định chung\n\n",
        "Mục 1. Phạm vi áp dụng\n\n",
        "Điều 1. Đối tượng áp dụng\n",
        "Khoản 1. Nhân viên chính thức\n",
        "Áp dụng toàn công ty cho tất cả phòng ban.\n",
        "Khoản 2. Cộng tác viên\n",
        "Áp dụng theo hợp đồng dịch vụ đã ký kết.\n"
    );
    let chunks = chunk_markdown(legal_md, &ChunkerConfig::default());
    assert!(chunks.iter().any(|c| {
        c.structural_path.contains("Chương I: Quy định chung")
            && c.structural_path.contains("Mục 1. Phạm vi áp dụng")
            && c.structural_path.contains("Điều 1. Đối tượng áp dụng")
            && c.structural_path.contains("Khoản 2. Cộng tác viên")
    }));

    // Contextual embedding text wraps cleanly while leaving `content` clean
    let sc = StructuredChunk::new(0, "Chương I > Điều 1", "Điều 1", "Nội dung sạch", None);
    let ctx = sc.contextual_text_for_embedding("quy_che.pdf");
    assert_eq!(ctx, "[quy_che.pdf > Chương I > Điều 1]\nNội dung sạch");
    assert_eq!(sc.content, "Nội dung sạch");

    // Oversized Markdown table repeats header + separator row on every chunk
    let mut big_table = String::from("# Bảng giá\n\n| Mã SP | Tên sản phẩm tiếng Việt | Đơn giá |\n| --- | --- | --- |\n");
    for i in 1..=60 {
        big_table.push_str(&format!(
            "| SP-{i:03} | Sản phẩm thiết bị văn phòng cao cấp mã số {i} | {} VND |\n",
            i * 100_000
        ));
    }
    let cfg = ChunkerConfig {
        max_chunk_chars: 700,
        ..Default::default()
    };
    let t_chunks = chunk_markdown(&big_table, &cfg);
    assert!(t_chunks.len() >= 2, "big table should split into multiple row-group chunks");
    for c in &t_chunks {
        assert!(c.content.contains("| Mã SP | Tên sản phẩm tiếng Việt | Đơn giá |"));
        assert!(c.content.contains("| --- | --- | --- |"));
        assert!(estimate_tokens(&c.content) <= DEFAULT_MAX_CHUNK_TOKENS + 50);
    }
}
