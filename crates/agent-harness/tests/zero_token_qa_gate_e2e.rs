use std::fs;
use std::future::Future;
use std::io::Write;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use agent_harness::evaluator::{
    EvaluationOutcome, EvaluationStatus, enforce_rubric_and_caps, run_pre_eval_evidence_gate,
};
use agent_harness::swarm::{CreateSwarmRequest, SwarmOrchestrator};
use agent_knowledge::KnowledgeStore;
use agent_llm::{ChatRequest, ChatResponse, LlmProvider, TokenUsage};
use agent_mcp::McpSupervisor;
use agent_storage::Storage;
use agent_types::{
    AppConfig, DataPaths, SwarmAgentNode, SwarmAgentRole, SwarmAgentStatus, SwarmMessageKind,
    SwarmPlan, SwarmPlanTask,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use zip::CompressionMethod;
use zip::write::SimpleFileOptions;

fn make_plan(expected_outputs: Vec<String>) -> SwarmPlan {
    SwarmPlan {
        goal: "Produce verified deliverables".to_string(),
        analysis: "Single writer".to_string(),
        selected_skills: Vec::new(),
        tasks: vec![SwarmPlanTask {
            agent_key: "writer".to_string(),
            name: "Writer".to_string(),
            objective: "Generate deliverable".to_string(),
            assigned_skills: Vec::new(),
            servers: Vec::new(),
            depends_on: Vec::new(),
            expected_outputs,
            model: None,
            write_scope: Vec::new(),
            concurrency_hint: None,
        }],
    }
}

fn make_worker(key: &str, artifacts: Vec<String>, summary: &str) -> SwarmAgentNode {
    SwarmAgentNode {
        id: format!("sw:{key}"),
        swarm_id: "sw-qa-gate".to_string(),
        agent_key: key.to_string(),
        name: key.to_string(),
        role: SwarmAgentRole::Subagent,
        status: SwarmAgentStatus::Completed,
        model: None,
        assigned_skills: Vec::new(),
        servers: Vec::new(),
        depends_on: Vec::new(),
        objective: "Produce deliverable".to_string(),
        attempt: 1,
        output_summary: Some(summary.to_string()),
        artifacts,
        error: None,
        token_in: 0,
        token_out: 0,
        started_at: None,
        finished_at: None,
    }
}

fn mock_eval_95_approved(quoted_evidence: Vec<String>) -> EvaluationOutcome {
    EvaluationOutcome {
        approved: true,
        score: 95,
        summary: "Mock evaluator rubber-stamped this deliverable 95/100.".to_string(),
        findings: Vec::new(),
        rework_targets: Vec::new(),
        requirement_checks: Vec::new(),
        quoted_evidence,
        applied_caps: Vec::new(),
        score_band: None,
        status: EvaluationStatus::Evaluated,
    }
}

fn write_docx_xml(path: &Path, body_inner_xml: &str) {
    let file = fs::File::create(path).expect("create docx");
    let mut zip = zip::ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    zip.start_file("[Content_Types].xml", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#,
    )
    .unwrap();
    zip.start_file("_rels/.rels", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#,
    )
    .unwrap();
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{body_inner_xml}</w:body></w:document>"#
    );
    zip.start_file("word/document.xml", opts).unwrap();
    zip.write_all(xml.as_bytes()).unwrap();
    zip.finish().unwrap();
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn write_docx_paragraphs(path: &Path, paragraphs: &[&str]) {
    let mut body = String::new();
    for p in paragraphs {
        body.push_str(&format!("<w:p><w:r><w:t>{}</w:t></w:r></w:p>", xml_escape(p)));
    }
    write_docx_xml(path, &body);
}

fn write_xlsx_sheet_xml(path: &Path, sheet_data_xml: &str) {
    let file = fs::File::create(path).expect("create xlsx");
    let mut zip = zip::ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    zip.start_file("[Content_Types].xml", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/></Types>"#,
    )
    .unwrap();
    zip.start_file("xl/workbook.xml", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheets><sheet name="Summary" sheetId="1" r:id="rId1" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"/></sheets></workbook>"#,
    )
    .unwrap();
    zip.start_file("xl/_rels/workbook.xml.rels", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#,
    )
    .unwrap();
    let sheet_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{sheet_data_xml}</sheetData></worksheet>"#
    );
    zip.start_file("xl/worksheets/sheet1.xml", opts).unwrap();
    zip.write_all(sheet_xml.as_bytes()).unwrap();
    zip.finish().unwrap();
}

fn write_pptx_slides(path: &Path, slides: &[&[&str]]) {
    let file = fs::File::create(path).expect("create pptx");
    let mut zip = zip::ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    zip.start_file("[Content_Types].xml", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/></Types>"#,
    )
    .unwrap();

    let mut sld_ids = String::new();
    for i in 0..slides.len() {
        sld_ids.push_str(&format!(r#"<p:sldId id="{}" r:id="rId{}"/>"#, 256 + i, i + 1));
    }
    zip.start_file("ppt/presentation.xml", opts).unwrap();
    zip.write_all(
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst>{sld_ids}</p:sldIdLst></p:presentation>"#
        )
        .as_bytes(),
    )
    .unwrap();

    for (i, lines) in slides.iter().enumerate() {
        let mut body = String::from(
            r#"<?xml version="1.0" encoding="UTF-8"?><p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:txBody>"#,
        );
        for line in *lines {
            body.push_str(&format!(
                "<a:p><a:r><a:t>{}</a:t></a:r></a:p>",
                xml_escape(line)
            ));
        }
        body.push_str("</p:txBody></p:sp></p:spTree></p:cSld></p:sld>");
        zip.start_file(format!("ppt/slides/slide{}.xml", i + 1), opts)
            .unwrap();
        zip.write_all(body.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

#[test]
fn stub_and_placeholder_docx_hard_rejected_even_when_mock_eval_scores_95() {
    let cases: &[(&str, Vec<&str>)] = &[
        (
            "price_placeholder",
            vec![
                "Báo cáo tài chính doanh nghiệp quý 4 năm 2026 với đầy đủ phân tích biên lợi nhuận và dòng tiền hoạt động kinh doanh.",
                "Mục tiêu giá cổ phiếu: [Giá] VND/cp sau điều chỉnh cổ tức.",
            ],
        ),
        (
            "angle_placeholder",
            vec![
                "Báo cáo cập nhật kết quả kinh doanh hợp nhất toàn tập đoàn và kế hoạch vốn đầu tư cho năm tài chính tiếp theo.",
                "Giá dầu Brent tham chiếu: <<Gia Brent Q4>> USD/thùng.",
            ],
        ),
        (
            "date_placeholder",
            vec![
                "Tổng hợp số liệu kinh tế vĩ mô, lạm phát tiêu dùng, lãi suất điều hành và tỷ giá hối đoái trong năm 2026.",
                "Ngày phát hành báo cáo: DD/MM/YYYY.",
            ],
        ),
        (
            "no_data_vietnamese",
            vec![
                "Phân tích thị trường chứng khoán Việt Nam cùng các chỉ báo thanh khoản, định giá và dòng vốn khối ngoại.",
                "Trạng thái cập nhật lợi nhuận quý 4: chưa có dữ liệu công bố.",
            ],
        ),
        (
            "bare_todo",
            vec![
                "Báo cáo chiến lược tăng trưởng thị phần mảng dịch vụ điện toán đám mây cho khách hàng tổ chức.",
                "TODO: bổ sung bảng so sánh đối thủ cạnh tranh.",
            ],
        ),
        (
            "bare_tbd",
            vec![
                "Kế hoạch phân bổ ngân sách tiếp thị đa kênh và dự phóng hiệu quả chuyển đổi khách hàng mới trong năm.",
                "Mốc hoàn thành giai đoạn 2: TBD.",
            ],
        ),
        (
            "bracket_todo",
            vec![
                "Báo cáo đánh giá rủi ro tín dụng danh mục cho vay doanh nghiệp vừa và nhỏ tại khu vực phía Nam.",
                "Phần phân tích độ nhạy: [TODO]",
            ],
        ),
        (
            "mustache_placeholder",
            vec![
                "Thư đề xuất cung cấp giải pháp tự động hóa quy trình quản trị kho vận cho doanh nghiệp sản xuất.",
                "Kính gửi {{TEN_KHACH_HANG}}, chúng tôi trân trọng gửi đề xuất.",
            ],
        ),
    ];

    for (label, paras) in cases {
        let tmp = TempDir::new().unwrap();
        let docx_path = tmp.path().join("report.docx");
        write_docx_paragraphs(&docx_path, paras);

        let plan = make_plan(vec!["report.docx".to_string()]);
        let workers = vec![make_worker(
            "writer",
            vec![docx_path.to_string_lossy().to_string()],
            "Đã tạo report.docx thành công.",
        )];

        let evidence = run_pre_eval_evidence_gate(
            "Soạn báo cáo phân tích và xuất file report.docx",
            &tmp.path().to_string_lossy(),
            None,
            &plan,
            &workers,
        );
        assert!(
            evidence.has_hard_reject_defect(),
            "case `{label}` must be flagged by 0-token gate"
        );

        let enforced = enforce_rubric_and_caps(
            mock_eval_95_approved(vec![format!("report.docx: '{}'", paras[0])]),
            &evidence,
            &workers,
        );
        assert!(
            !enforced.approved,
            "case `{label}` must be hard-rejected even with 95/100 mock eval"
        );
        assert!(
            enforced.score <= 50,
            "case `{label}` score must be capped <= 50, got {}",
            enforced.score
        );
    }

    // Empty / 0-byte stub `.docx`
    let tmp_zero = TempDir::new().unwrap();
    let zero_docx = tmp_zero.path().join("empty.docx");
    fs::write(&zero_docx, b"").unwrap();
    let zero_ev = run_pre_eval_evidence_gate(
        "Xuất file empty.docx",
        &tmp_zero.path().to_string_lossy(),
        None,
        &make_plan(vec!["empty.docx".to_string()]),
        &[make_worker(
            "writer",
            vec![zero_docx.to_string_lossy().to_string()],
            "Saved empty.docx",
        )],
    );
    assert!(zero_ev.has_hard_reject_defect());
    let zero_enforced = enforce_rubric_and_caps(
        mock_eval_95_approved(vec![]),
        &zero_ev,
        &[],
    );
    assert!(!zero_enforced.approved);
    assert!(zero_enforced.score <= 35);

    // Leaked heading trapped inside `<w:tc>` table cell
    let tmp_tc = TempDir::new().unwrap();
    let tc_docx = tmp_tc.path().join("leaked_cell.docx");
    write_docx_xml(
        &tc_docx,
        r#"<w:tbl><w:tr><w:tc><w:p><w:pPr><w:pStyle w:val="Heading2"/></w:pPr><w:r><w:t>2. Kết luận quan trọng</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p><w:r><w:t>Nội dung bổ sung bên ngoài bảng dữ liệu để mô phỏng báo cáo đầy đủ.</w:t></w:r></w:p>"#,
    );
    let tc_ev = run_pre_eval_evidence_gate(
        "Xuất file leaked_cell.docx",
        &tmp_tc.path().to_string_lossy(),
        None,
        &make_plan(vec!["leaked_cell.docx".to_string()]),
        &[make_worker(
            "writer",
            vec![tc_docx.to_string_lossy().to_string()],
            "Saved leaked_cell.docx",
        )],
    );
    let tc_art = tc_ev.artifacts.iter().find(|a| a.extension == "docx").unwrap();
    assert!(!tc_art.docx_table_cell_issues.is_empty());
    let tc_enforced = enforce_rubric_and_caps(mock_eval_95_approved(vec![]), &tc_ev, &[]);
    assert!(!tc_enforced.approved);
    assert!(tc_enforced.score <= 50);

    // Valid `.docx` records bodyParagraphs / bodyTables / bodyChars and passes!
    let tmp_ok = TempDir::new().unwrap();
    let ok_docx = tmp_ok.path().join("clean_report.docx");
    write_docx_xml(
        &ok_docx,
        r#"<w:p><w:r><w:t>Báo cáo tổng kết hoạt động kinh doanh quý 4 năm 2026 đạt doanh thu hợp nhất 245 tỷ đồng, tăng trưởng 18% so với cùng kỳ.</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>Chỉ tiêu</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>245 tỷ</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p><w:r><w:t>Biên lợi nhuận gộp duy trì vững chắc ở mức 62%, tạo dòng tiền hoạt động dương 58 tỷ đồng cho đầu tư năm 2027.</w:t></w:r></w:p>"#,
    );
    let ok_ev = run_pre_eval_evidence_gate(
        "Xuất file clean_report.docx",
        &tmp_ok.path().to_string_lossy(),
        None,
        &make_plan(vec!["clean_report.docx".to_string()]),
        &[make_worker(
            "writer",
            vec![ok_docx.to_string_lossy().to_string()],
            "Đã lưu clean_report.docx.",
        )],
    );
    assert!(
        !ok_ev.has_hard_reject_defect(),
        "clean docx should have 0 hard defects: {:?}",
        ok_ev.hard_reject_reasons()
    );
    let ok_art = ok_ev.artifacts.iter().find(|a| a.extension == "docx").unwrap();
    assert!(ok_art.docx_body_paragraphs.unwrap_or(0) >= 2);
    assert_eq!(ok_art.docx_body_tables, Some(1));
    assert!(ok_art.docx_body_chars.unwrap_or(0) > 100);
    let snap = ok_ev.to_snapshot_json();
    assert!(snap["artifacts"][0]["docxBodyTables"].as_u64() == Some(1));
}

#[test]
fn xlsx_formula_errors_hard_rejected_and_dynamic_formulas_pass() {
    for err_code in ["#REF!", "#NAME?", "#VALUE!", "#DIV/0!", "#N/A"] {
        let tmp = TempDir::new().unwrap();
        let xlsx_path = tmp.path().join("model.xlsx");
        let sheet_xml = format!(
            r#"<row r="1"><c r="A1" t="inlineStr"><is><t>Revenue</t></is></c><c r="B1"><v>100</v></c></row>
               <row r="2"><c r="A2" t="inlineStr"><is><t>Metric</t></is></c><c r="B2" t="e"><f>SUM(B1:B1)</f><v>{err_code}</v></c></row>"#
        );
        write_xlsx_sheet_xml(&xlsx_path, &sheet_xml);

        let plan = make_plan(vec!["model.xlsx".to_string()]);
        let workers = vec![make_worker(
            "writer",
            vec![xlsx_path.to_string_lossy().to_string()],
            "Created model.xlsx",
        )];
        let ev = run_pre_eval_evidence_gate(
            "Xuất bảng tính model.xlsx",
            &tmp.path().to_string_lossy(),
            None,
            &plan,
            &workers,
        );
        assert!(
            ev.has_hard_reject_defect(),
            "xlsx with `{err_code}` must trigger hard-reject defect"
        );
        let art = ev.artifacts.iter().find(|a| a.extension == "xlsx").unwrap();
        assert!(
            art.xlsx_audit_errors >= 1,
            "expected xlsx_audit_errors >= 1 for `{err_code}`"
        );
        assert!(
            art.xlsx_formula_error_codes.iter().any(|c| c == err_code),
            "expected error code `{err_code}` recorded, got {:?}",
            art.xlsx_formula_error_codes
        );

        let enforced = enforce_rubric_and_caps(
            mock_eval_95_approved(vec!["model.xlsx: 'Revenue 100'".to_string()]),
            &ev,
            &workers,
        );
        assert!(
            !enforced.approved,
            "xlsx with `{err_code}` must be hard-rejected even when mock eval returns 95/100"
        );
        assert!(
            enforced.score <= 45,
            "xlsx with `{err_code}` score must be capped <= 45, got {}",
            enforced.score
        );
    }

    // Clean `.xlsx` with dynamic `=SUM` and `=AVERAGE` formulas passes 0-token gate cleanly.
    let tmp_ok = TempDir::new().unwrap();
    let ok_xlsx = tmp_ok.path().join("clean_model.xlsx");
    let clean_sheet_xml = r#"
        <row r="1"><c r="A1" t="inlineStr"><is><t>Q1</t></is></c><c r="B1"><v>120</v></c></row>
        <row r="2"><c r="A2" t="inlineStr"><is><t>Q2</t></is></c><c r="B2"><v>180</v></c></row>
        <row r="3"><c r="A3" t="inlineStr"><is><t>Total</t></is></c><c r="B3"><f>SUM(B1:B2)</f><v>300</v></c></row>
        <row r="4"><c r="A4" t="inlineStr"><is><t>Average</t></is></c><c r="B4"><f>AVERAGE(B1:B2)</f><v>150</v></c></row>
    "#;
    write_xlsx_sheet_xml(&ok_xlsx, clean_sheet_xml);
    let ok_ev = run_pre_eval_evidence_gate(
        "Xuất bảng tính clean_model.xlsx",
        &tmp_ok.path().to_string_lossy(),
        None,
        &make_plan(vec!["clean_model.xlsx".to_string()]),
        &[make_worker(
            "writer",
            vec![ok_xlsx.to_string_lossy().to_string()],
            "Đã lưu clean_model.xlsx.",
        )],
    );
    assert!(
        !ok_ev.has_hard_reject_defect(),
        "clean xlsx with dynamic formulas must pass: {:?}",
        ok_ev.hard_reject_reasons()
    );
    let ok_art = ok_ev.artifacts.iter().find(|a| a.extension == "xlsx").unwrap();
    assert_eq!(ok_art.xlsx_total_sheets, 1);
    assert_eq!(ok_art.xlsx_populated_cells, Some(8));
    assert_eq!(ok_art.xlsx_total_formulas, 2);
    assert_eq!(ok_art.xlsx_dynamic_formulas, 2);
    assert_eq!(ok_art.xlsx_audit_errors, 0);

    let enforced_ok = enforce_rubric_and_caps(
        mock_eval_95_approved(vec!["clean_model.xlsx: 'Total 300 Average 150'".to_string()]),
        &ok_ev,
        &[],
    );
    assert!(
        enforced_ok.approved,
        "clean xlsx must be approved, caps={:?}",
        enforced_ok.applied_caps
    );
    assert_eq!(enforced_ok.score, 95);
}

#[test]
fn empty_pptx_pdf_svg_hard_rejected_and_valid_files_pass() {
    // 1. Empty `.pptx`, `.pdf`, `.svg` -> hard-rejected even when mock eval returns 95/100.
    let tmp_bad = TempDir::new().unwrap();
    let empty_pptx = tmp_bad.path().join("empty.pptx");
    write_pptx_slides(&empty_pptx, &[]);
    let empty_pdf = tmp_bad.path().join("empty.pdf");
    fs::write(&empty_pdf, b"").unwrap();
    let zero_page_pdf = tmp_bad.path().join("zero_pages.pdf");
    fs::write(
        &zero_page_pdf,
        b"%PDF-1.7\n1 0 obj\n<< /Type /Pages /Count 0 >>\nendobj\n%%EOF\n",
    )
    .unwrap();
    let empty_svg = tmp_bad.path().join("empty.svg");
    fs::write(&empty_svg, r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"></svg>"#).unwrap();

    for (name, path, prompt) in [
        ("empty.pptx", &empty_pptx, "Tạo slide empty.pptx"),
        ("empty.pdf", &empty_pdf, "Xuất file pdf empty.pdf"),
        ("zero_pages.pdf", &zero_page_pdf, "Xuất file pdf zero_pages.pdf"),
        ("empty.svg", &empty_svg, "Xuất svg empty.svg"),
    ] {
        let ev = run_pre_eval_evidence_gate(
            prompt,
            &tmp_bad.path().to_string_lossy(),
            None,
            &make_plan(vec![name.to_string()]),
            &[make_worker(
                "writer",
                vec![path.to_string_lossy().to_string()],
                "Created file.",
            )],
        );
        assert!(
            ev.has_hard_reject_defect(),
            "`{name}` must be caught by 0-token gate"
        );
        let enforced = enforce_rubric_and_caps(mock_eval_95_approved(vec![]), &ev, &[]);
        assert!(
            !enforced.approved,
            "`{name}` must be hard-rejected even when mock eval returns 95/100"
        );
        assert!(
            enforced.score <= 45,
            "`{name}` score must be capped <= 45, got {}",
            enforced.score
        );
    }

    // 2. Valid `.pptx` (with rendered PNG preview), `.pdf`, `.svg`, `.dxf`, `.dwg` pass!
    let tmp_good = TempDir::new().unwrap();
    let good_pptx = tmp_good.path().join("deck.pptx");
    write_pptx_slides(
        &good_pptx,
        &[
            &[
                "Chiến lược Năm 2027",
                "Tăng trưởng doanh thu hợp nhất 24% nhờ mở rộng kênh đối tác doanh nghiệp.",
            ],
            &[
                "Phân bổ Đầu tư",
                "Dành 60% ngân sách R&D cho tự động hóa và 40% cho phát triển thị trường mới.",
            ],
        ],
    );
    let previews_dir = tmp_good.path().join(".previews");
    fs::create_dir_all(&previews_dir).unwrap();
    fs::write(
        previews_dir.join("deck_slide_1.png"),
        b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR",
    )
    .unwrap();

    let good_pdf = tmp_good.path().join("summary.pdf");
    fs::write(
        &good_pdf,
        b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n<< /Type /Pages /Count 2 /Kids [3 0 R 4 0 R] >>\nendobj\n3 0 obj\n<< /Type /Page /Parent 2 0 R >>\nendobj\n4 0 obj\n<< /Type /Page /Parent 2 0 R >>\nendobj\n%%EOF\n",
    )
    .unwrap();

    let good_svg = tmp_good.path().join("diagram.svg");
    fs::write(
        &good_svg,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="800" height="400" viewBox="0 0 800 400"><rect x="10" y="10" width="780" height="380" fill="#ffffff"/><text x="40" y="80" font-size="24">Quarterly Revenue Chart</text></svg>"##,
    )
    .unwrap();

    let good_dxf = tmp_good.path().join("floorplan.dxf");
    fs::write(
        &good_dxf,
        "0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLAYER\n0\nLAYER\n2\nWALLS\n0\nENDTAB\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n0\nLINE\n8\nWALLS\n0\nCIRCLE\n8\nWALLS\n0\nENDSEC\n0\nEOF\n",
    )
    .unwrap();

    let good_dwg = tmp_good.path().join("floorplan.dwg");
    fs::write(&good_dwg, b"AC1032\x00\x00\x00\x00valid_cad_payload").unwrap();

    let good_ev = run_pre_eval_evidence_gate(
        "Xuất deck.pptx, summary.pdf, diagram.svg, floorplan.dxf và floorplan.dwg",
        &tmp_good.path().to_string_lossy(),
        None,
        &make_plan(vec![
            "deck.pptx".to_string(),
            "summary.pdf".to_string(),
            "diagram.svg".to_string(),
            "floorplan.dxf".to_string(),
            "floorplan.dwg".to_string(),
        ]),
        &[make_worker(
            "writer",
            vec![
                good_pptx.to_string_lossy().to_string(),
                good_pdf.to_string_lossy().to_string(),
                good_svg.to_string_lossy().to_string(),
                good_dxf.to_string_lossy().to_string(),
                good_dwg.to_string_lossy().to_string(),
            ],
            "All valid deliverables generated.",
        )],
    );
    assert!(
        !good_ev.has_hard_reject_defect(),
        "valid artifacts must pass 0-token gate, got: {:?}",
        good_ev.hard_reject_reasons()
    );

    let pptx_art = good_ev.artifacts.iter().find(|a| a.extension == "pptx").unwrap();
    assert_eq!(pptx_art.pptx_slide_count, Some(2));
    assert_eq!(pptx_art.pptx_rendered_png_count, 1);

    let pdf_art = good_ev.artifacts.iter().find(|a| a.extension == "pdf").unwrap();
    assert_eq!(pdf_art.pdf_valid, Some(true));
    assert_eq!(pdf_art.pdf_page_count, Some(2));

    let svg_art = good_ev.artifacts.iter().find(|a| a.extension == "svg").unwrap();
    assert_eq!(svg_art.svg_valid, Some(true));
    assert_eq!(svg_art.svg_element_count, Some(2));
    assert!(svg_art.svg_has_viewbox);

    let dxf_art = good_ev.artifacts.iter().find(|a| a.extension == "dxf").unwrap();
    assert_eq!(dxf_art.dxf_valid, Some(true));
    assert_eq!(dxf_art.dxf_layer_count, Some(1));
    assert_eq!(dxf_art.dxf_entity_count, Some(2));

    let dwg_art = good_ev.artifacts.iter().find(|a| a.extension == "dwg").unwrap();
    assert_eq!(dwg_art.dwg_valid, Some(true));
    assert_eq!(dwg_art.dwg_version.as_deref(), Some("AC1032"));
}

struct RubberStampEvalLlm;

impl LlmProvider for RubberStampEvalLlm {
    fn model_name(&self) -> &str {
        "rubber-stamp-mock-eval"
    }

    fn chat<'life0, 'async_trait>(
        &'life0 self,
        req: ChatRequest,
    ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        let sys = req.messages.first().map(|m| m.content.as_str()).unwrap_or("");
        let content = if sys.contains("Swarm Orchestrator Planner") {
            json!({
                "goal": "Create quarterly docx report",
                "analysis": "Single writer",
                "selectedSkills": [],
                "tasks": [{
                    "agentKey": "writer",
                    "name": "Writer",
                    "objective": "Write quarterly.docx",
                    "assignedSkills": [],
                    "servers": [],
                    "dependsOn": [],
                    "expectedOutputs": ["quarterly.docx"]
                }]
            })
            .to_string()
        } else if sys.contains("Swarm Quality Evaluator") {
            json!({
                "approved": true,
                "score": 95,
                "summary": "Rubber-stamped 95/100 despite placeholder leak.",
                "findings": [],
                "reworkTargets": []
            })
            .to_string()
        } else {
            "Đã tạo và lưu quarterly.docx thành công.".to_string()
        };
        Box::pin(async move {
            Ok(ChatResponse {
                content,
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    prompt_tokens: 10,
                    completion_tokens: 10,
                },
            })
        })
    }
}

#[tokio::test]
async fn swarm_orchestrator_hard_rejects_placeholder_docx_even_with_95_mock_eval() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let docx = ws.join("quarterly.docx");
    write_docx_paragraphs(
        &docx,
        &[
            "Báo cáo tài chính quý 4 năm 2026.",
            "Doanh thu thuần: [Giá] tỷ đồng (TODO).",
        ],
    );

    let data_dir = tmp.path().join("data");
    let paths = DataPaths::from_root(data_dir);
    paths.ensure_dirs().unwrap();
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
    let cfg = AppConfig::default();
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(5),
        40,
    ));
    let llm: Arc<dyn LlmProvider> = Arc::new(RubberStampEvalLlm);
    let orchestrator = SwarmOrchestrator::new(storage, knowledge, mcp, llm, paths, &cfg);

    let run = orchestrator
        .create_run(CreateSwarmRequest {
            prompt: "Soạn báo cáo quý 4 và xuất file quarterly.docx".to_string(),
            input_path: None,
            workspace: ws.to_string_lossy().to_string(),
            max_rework_rounds: 0,
            skill_hints: Vec::new(),
            auto_apply_skill_improvements: false,
        })
        .unwrap();

    let detail = orchestrator.execute_run(&run.id, &[], false).await.unwrap();
    let score = detail
        .run
        .evaluation_score
        .expect("evaluation score must be present");
    assert!(
        score <= 50,
        "expected hard-capped eval score <= 50 even when mock evaluator returned 95/100, got {score}"
    );
    let eval_msg = detail
        .messages
        .iter()
        .find(|m| m.kind == SwarmMessageKind::Evaluation)
        .expect("evaluation message");
    let meta: Value = eval_msg.metadata.clone().expect("evaluation metadata");
    assert_eq!(
        meta["approved"],
        json!(false),
        "placeholder .docx must be hard-rejected (approved=false) even with 95/100 mock eval"
    );
}
