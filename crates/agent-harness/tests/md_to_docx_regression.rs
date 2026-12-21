use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};

use agent_harness::builtin::execute_doc_tool_with_workspace;
use agent_harness::doc_tools::execute_doc_tool;
use agent_harness::policy::{PolicyDecision, PolicyEngine};
use agent_harness::verifier::verify_files;
use agent_types::PermissionTier;
use serde_json::{Value, json};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const RICH_MARKDOWN_FIXTURE: &str = r#"# BÁO CÁO PHÂN TÍCH THỊ TRƯỜNG CHỨNG KHOÁN VIỆT NAM – TUẦN 14–21/12/2026

> **Lưu ý phương pháp:** Toàn bộ số liệu dưới đây được tổng hợp từ *nguồn công bố chính thức* (CafeF, VnEconomy, NHNN) và đã đối chiếu chéo.

## 1. Tóm tắt điều hành

Phiên giao dịch ngày 21/12/2026 ghi nhận **VN-Index giảm gần 25 điểm**, đưa chỉ số tiến sát ngưỡng hỗ trợ kỹ thuật *1.625 điểm* trong bối cảnh ***áp lực bán ròng tập trung tại nhóm bluechip***.

- **Chỉ số chính**: Lực cản tăng dần từ tuần 14–18/12 trước khi điều chỉnh mạnh đầu tuần 21/12.
  - Vùng kiểm định cầu ngắn hạn: `1.625` điểm.
  - Kháng cự gần nhất: `1.680` điểm.
- **Dòng vốn ngoại**: Một mã vốn hóa lớn ghi nhận lực bán ròng vượt **500 tỷ đồng** trong phiên.
- **Vĩ mô trong nước**: Tỷ giá liên ngân hàng tăng trở lại nhưng vẫn *thấp hơn đầu năm*; thu nhập bình quân vượt 10 triệu đồng/tháng.

## 2. Diễn biến thị trường và bảng số liệu

| Chỉ tiêu | Giá trị ghi nhận | Xu hướng tuần | Nguồn tham chiếu |
| :--- | ---: | :---: | :--- |
| **VN-Index (phiên 21/12)** | -25 điểm | Điều chỉnh | [CafeF](https://cafef.vn) |
| **Ngưỡng kiểm định kỹ thuật** | 1.625 điểm | Hỗ trợ | *VnEconomy* |
| **Bán ròng bluechip tiêu biểu** | -500 tỷ VNĐ | Khối ngoại bán | CafeF & sàn HOSE |
| **Tỷ giá liên ngân hàng** | Tăng trở lại | Thấp hơn đầu năm | VnEconomy |

## 3. Các yếu tố vĩ mô và tác động

### 3.1. Tỷ giá & Chính sách tiền tệ

Tỷ giá USD tự do duy trì thấp hơn giá niêm yết tại ngân hàng thương mại. Thuế quan không còn là yếu tố chi phối chính tâm lý ngắn hạn.

### 3.2. Yếu tố khu vực & quốc tế

Xuất khẩu công nghệ của Malaysia tăng trưởng mạnh, tạo *tín hiệu tích cực gián tiếp* cho chu kỳ công nghệ & xuất khẩu khu vực Đông Nam Á.

## 4. Rủi ro chính và kịch bản hành động

1. **Kịch bản cơ sở (60%)**: VN-Index giữ vững vùng `1.625` điểm và tích lũy thanh khoản thấp.
2. **Kịch bản thận trọng (40%)**: Áp lực bán ròng khối ngoại kéo dài khiến chỉ số lùi sâu hơn, cần quản trị tỷ lệ đòn bẩy chặt chẽ.

| Mức ưu tiên | Hành động khuyến nghị | Đối tượng áp dụng | KPI theo dõi |
| :---: | :--- | :--- | ---: |
| **Cao** | Giữ tỷ trọng tiền mặt tối thiểu 30% | Nhà đầu tư ngắn hạn | VN-Index >= 1.625 |
| **Trung bình** | Giải ngân từng phần nhóm đầu ngành | Nhà đầu tư trung hạn | Khối ngoại < 200 tỷ |

## 5. Quy tắc giám sát định lượng

```
IF vn_index < 1625 AND foreign_net_sell > 500_000_000_000:
    reduce_margin_exposure(target_equity_ratio=0.50)
```

---

## 6. Phụ lục nguồn tham chiếu

- [CafeF – Diễn biến VN-Index phiên 21/12/2026](https://cafef.vn/vn-index-21-12-2026.chn) (21/12/2026)
- [VnEconomy – Cập nhật tỷ giá & vĩ mô tuần 3 tháng 12](https://vneconomy.vn/ty-gia-21-12-2026.htm) (21/12/2026)
"#;

fn create_styled_template_with_skeleton_body(path: &std::path::Path) {
    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>
  <Override PartName="/word/header1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml"/>
  <Override PartName="/word/footer1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.footer+xml"/>
</Types>"#;

    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;

    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer" Target="footer1.xml"/>
</Relationships>"#;

    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii="Palatino Linotype" w:hAnsi="Palatino Linotype" w:cs="Palatino Linotype"/><w:sz w:val="24"/></w:rPr></w:rPrDefault></w:docDefaults>
  <w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>
  <w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:rPr><w:b/><w:color w:val="8B0000"/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/><w:rPr><w:b/><w:color w:val="003366"/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="Heading3"><w:name w:val="heading 3"/><w:rPr><w:b/></w:rPr></w:style>
  <w:style w:type="table" w:styleId="TableGrid"><w:name w:val="Table Grid"/></w:style>
</w:styles>"#;

    let header_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p><w:r><w:t>CORPORATE CONFIDENTIAL HEADER</w:t></w:r></w:p>
</w:hdr>"#;

    let footer_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p><w:r><w:t>Corporate Footer Page 1</w:t></w:r></w:p>
</w:ftr>"#;

    // Template carries skeleton placeholder body paragraphs that MUST be replaced during conversion.
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <w:body>
    <w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>SKELETON_PLACEHOLDER_HEADER</w:t></w:r></w:p>
    <w:p><w:r><w:t>chưa có dữ liệu công bố — &lt;&lt;Giá WTI Tháng 9&gt;&gt;</w:t></w:r></w:p>
    <w:p><w:r><w:t>Nguồn 1: Tiêu đề bài – ngày đăng DD/MM/YYYY</w:t></w:r></w:p>
    <w:sectPr>
      <w:headerReference w:type="default" r:id="rId2"/>
      <w:footerReference w:type="default" r:id="rId3"/>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1134" w:right="1134" w:bottom="1134" w:left="1134" w:header="720" w:footer="720" w:gutter="0"/>
    </w:sectPr>
  </w:body>
</w:document>"#;

    let file = File::create(path).unwrap();
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for (name, content) in [
        ("[Content_Types].xml", content_types),
        ("_rels/.rels", root_rels),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/styles.xml", styles_xml),
        ("word/header1.xml", header_xml),
        ("word/footer1.xml", footer_xml),
        ("word/document.xml", doc_xml),
    ] {
        zip.start_file(name, opts).unwrap();
        zip.write_all(content.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

#[test]
fn converts_rich_markdown_fixture_preserving_all_sections_headings_lists_tables_and_inline_styles() {
    let tmp = TempDir::new().unwrap();
    let md_path = tmp.path().join("ghi_chu_nghien_cuu_thi_truong.md");
    fs::write(&md_path, RICH_MARKDOWN_FIXTURE).unwrap();

    let out_docx = tmp.path().join("Bao_cao_phan_tich_TTCK.docx");
    let raw_res = execute_doc_tool_with_workspace(
        Some(tmp.path()),
        "doc__markdown_to_docx",
        &json!({
            "markdown_path": "ghi_chu_nghien_cuu_thi_truong.md",
            "output_path": "Bao_cao_phan_tich_TTCK.docx",
            "header_text": "BÁO CÁO PHÂN TÍCH THỊ TRƯỜNG CHỨNG KHOÁN VIỆT NAM",
            "footer_page_numbers": true
        }),
        32_768,
    )
    .unwrap();

    let res: Value = serde_json::from_str(&raw_res).unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(res["used_template"], false);
    assert_eq!(res["headings"].as_u64().unwrap(), 9);
    assert_eq!(res["tables"].as_u64().unwrap(), 2);
    assert_eq!(res["list_items"].as_u64().unwrap(), 9);
    assert_eq!(res["code_blocks"].as_u64().unwrap(), 1);
    assert_eq!(res["blockquotes"].as_u64().unwrap(), 1);

    // 1. OOXML validator must report valid with non-empty body stats
    let val: Value = serde_json::from_str(
        &execute_doc_tool(
            "doc__ooxml_validate",
            &json!({ "path": out_docx, "check_redlining": false }),
            16_384,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(val["valid"], true, "doc__ooxml_validate failed: {val}");
    assert_eq!(val["errors"].as_array().unwrap().len(), 0);
    assert_eq!(val["warnings"].as_array().unwrap().len(), 0);
    assert_eq!(val["stats"]["bodyTables"].as_u64().unwrap(), 2);
    assert!(val["stats"]["bodyChars"].as_u64().unwrap() > 1_000);

    // 2. Deterministic verifier must pass with zero issues
    let issues = verify_files(&[out_docx.to_string_lossy().to_string()]);
    assert!(issues.is_empty(), "verify_files reported issues: {issues:?}");

    // 3. Extracted body text must contain EVERY section, table cell, list item, quote, and code line
    let ext: Value = serde_json::from_str(
        &execute_doc_tool(
            "doc__extract_text",
            &json!({ "path": out_docx, "max_chars": 64_000 }),
            64_000,
        )
        .unwrap(),
    )
    .unwrap();
    let body_text = ext["content"].as_str().unwrap();
    for required_section in [
        "BÁO CÁO PHÂN TÍCH THỊ TRƯỜNG CHỨNG KHOÁN VIỆT NAM – TUẦN 14–21/12/2026",
        "Lưu ý phương pháp:",
        "1. Tóm tắt điều hành",
        "VN-Index giảm gần 25 điểm",
        "1.625",
        "500 tỷ đồng",
        "2. Diễn biến thị trường và bảng số liệu",
        "-500 tỷ VNĐ",
        "CafeF & sàn HOSE",
        "3. Các yếu tố vĩ mô và tác động",
        "3.1. Tỷ giá & Chính sách tiền tệ",
        "3.2. Yếu tố khu vực & quốc tế",
        "Xuất khẩu công nghệ của Malaysia tăng trưởng mạnh",
        "4. Rủi ro chính và kịch bản hành động",
        "Kịch bản cơ sở (60%)",
        "Kịch bản thận trọng (40%)",
        "Giữ tỷ trọng tiền mặt tối thiểu 30%",
        "5. Quy tắc giám sát định lượng",
        "reduce_margin_exposure(target_equity_ratio=0.50)",
        "6. Phụ lục nguồn tham chiếu",
        "VnEconomy – Cập nhật tỷ giá & vĩ mô tuần 3 tháng 12",
    ] {
        assert!(
            body_text.contains(required_section),
            "DOCX body missing expected content `{required_section}`:\n{body_text}"
        );
    }

    // 4. Inspect word/document.xml directly for structural OOXML formatting elements
    let mut archive = ZipArchive::new(File::open(&out_docx).unwrap()).unwrap();
    let mut doc_xml = String::new();
    archive
        .by_name("word/document.xml")
        .unwrap()
        .read_to_string(&mut doc_xml)
        .unwrap();
    assert!(doc_xml.contains("w:pStyle w:val=\"Heading1\""));
    assert!(doc_xml.contains("w:pStyle w:val=\"Heading2\""));
    assert!(doc_xml.contains("w:pStyle w:val=\"Heading3\""));
    assert!(doc_xml.contains("<w:numPr>"));
    assert!(doc_xml.contains("<w:tbl>"));
    assert!(doc_xml.contains("<w:b/>"));
    assert!(doc_xml.contains("<w:i/>"));
}

#[test]
fn template_docx_used_strictly_as_styling_replaces_skeleton_body_with_full_markdown() {
    let tmp = TempDir::new().unwrap();
    let tpl_path = tmp.path().join("template.docx");
    create_styled_template_with_skeleton_body(&tpl_path);

    let md_path = tmp.path().join("report.md");
    fs::write(&md_path, RICH_MARKDOWN_FIXTURE).unwrap();

    let out_docx = tmp.path().join("styled_report.docx");
    let raw_res = execute_doc_tool_with_workspace(
        Some(tmp.path()),
        "doc__markdown_to_docx",
        &json!({
            "markdown_path": "report.md",
            "output_path": "styled_report.docx",
            "template_path": "template.docx"
        }),
        32_768,
    )
    .unwrap();
    let res: Value = serde_json::from_str(&raw_res).unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(res["used_template"], true);

    // Valid OOXML package with zero errors & warnings
    let val: Value = serde_json::from_str(
        &execute_doc_tool(
            "doc__ooxml_validate",
            &json!({ "path": out_docx, "check_redlining": false }),
            16_384,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(val["valid"], true, "template-styled docx invalid: {val}");
    assert_eq!(val["errors"].as_array().unwrap().len(), 0);
    assert_eq!(val["warnings"].as_array().unwrap().len(), 0);

    // Deterministic verifier passes cleanly (no template skeleton leaked)
    let issues = verify_files(&[out_docx.to_string_lossy().to_string()]);
    assert!(issues.is_empty(), "verify_files reported issues: {issues:?}");

    // Inspect parts: template styles/headers/footers/page geometry preserved, skeleton body gone
    let mut archive = ZipArchive::new(File::open(&out_docx).unwrap()).unwrap();
    let mut styles_xml = String::new();
    archive
        .by_name("word/styles.xml")
        .unwrap()
        .read_to_string(&mut styles_xml)
        .unwrap();
    let mut header_xml = String::new();
    archive
        .by_name("word/header1.xml")
        .unwrap()
        .read_to_string(&mut header_xml)
        .unwrap();
    let mut footer_xml = String::new();
    archive
        .by_name("word/footer1.xml")
        .unwrap()
        .read_to_string(&mut footer_xml)
        .unwrap();
    let mut doc_xml = String::new();
    archive
        .by_name("word/document.xml")
        .unwrap()
        .read_to_string(&mut doc_xml)
        .unwrap();

    assert!(styles_xml.contains("Palatino Linotype"));
    assert!(styles_xml.contains("8B0000"));
    assert!(header_xml.contains("CORPORATE CONFIDENTIAL HEADER"));
    assert!(footer_xml.contains("Corporate Footer Page 1"));
    assert!(doc_xml.contains("w:headerReference"));
    assert!(doc_xml.contains("w:footerReference"));
    assert!(doc_xml.contains("w:top=\"1134\""));

    // Template skeleton placeholders MUST NOT appear anywhere in word/document.xml
    for leaked in [
        "SKELETON_PLACEHOLDER_HEADER",
        "chưa có dữ liệu công bố",
        "Giá WTI Tháng 9",
        "Tiêu đề bài – ngày đăng DD/MM/YYYY",
    ] {
        assert!(
            !doc_xml.contains(leaked),
            "template skeleton text `{leaked}` leaked into output document.xml"
        );
    }

    // All rich Markdown sections MUST appear in extracted body text
    let ext: Value = serde_json::from_str(
        &execute_doc_tool(
            "doc__extract_text",
            &json!({ "path": out_docx, "max_chars": 64_000 }),
            64_000,
        )
        .unwrap(),
    )
    .unwrap();
    let body_text = ext["content"].as_str().unwrap();
    for section in [
        "1. Tóm tắt điều hành",
        "2. Diễn biến thị trường và bảng số liệu",
        "3. Các yếu tố vĩ mô và tác động",
        "4. Rủi ro chính và kịch bản hành động",
        "5. Quy tắc giám sát định lượng",
        "6. Phụ lục nguồn tham chiếu",
    ] {
        assert!(
            body_text.contains(section),
            "template-styled output missing section `{section}`"
        );
    }
}

#[test]
fn verifier_catches_skeleton_placeholder_and_empty_body_in_deflated_docx() {
    let tmp = TempDir::new().unwrap();

    // 1. Deflated .docx with skeleton placeholders (mirrors real last-run failure)
    let skeleton_docx = tmp.path().join("skeleton.docx");
    create_styled_template_with_skeleton_body(&skeleton_docx);
    let skeleton_issues = verify_files(&[skeleton_docx.to_string_lossy().to_string()]);
    assert!(
        !skeleton_issues.is_empty(),
        "verifier must reject deflated .docx containing unresolved <<...>> / skeleton placeholders"
    );

    // 2. Deflated .docx with empty <w:body> (e.g., content mistakenly placed in footer)
    let empty_body_docx = tmp.path().join("empty_body.docx");
    {
        let file = File::create(&empty_body_docx).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zip.start_file("[Content_Types].xml", opts).unwrap();
        zip.write_all(b"<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"/>")
            .unwrap();
        zip.start_file("word/document.xml", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p/><w:sectPr/></w:body></w:document>"#,
        )
        .unwrap();
        zip.finish().unwrap();
    }
    let empty_issues = verify_files(&[empty_body_docx.to_string_lossy().to_string()]);
    assert!(
        empty_issues.iter().any(|i| i.message.contains("body is empty")),
        "verifier must reject deflated .docx with empty body, got: {empty_issues:?}"
    );
}

#[test]
fn policy_classifies_doc_markdown_to_docx_as_draft_write_with_workspace_guard() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&outside).unwrap();

    let policy = PolicyEngine::new(BTreeMap::new(), BTreeMap::new());
    assert_eq!(
        policy.classify("doc__markdown_to_docx"),
        PermissionTier::DraftWrite
    );

    // Writing inside workspace is allowed (with snapshot)
    let ok_args = json!({
        "markdown_path": ws.join("notes.md").to_string_lossy(),
        "output_path": ws.join("report.docx").to_string_lossy(),
    });
    let (decision_ok, _) = policy
        .evaluate("doc__markdown_to_docx", &ok_args, &ws, None, false)
        .unwrap();
    assert!(
        matches!(decision_ok, PolicyDecision::SnapshotThenAllow { .. }),
        "expected SnapshotThenAllow inside workspace, got: {decision_ok:?}"
    );

    // Writing outside workspace must be blocked as a sandbox violation
    let bad_args = json!({
        "markdown_path": ws.join("notes.md").to_string_lossy(),
        "output_path": outside.join("escape.docx").to_string_lossy(),
    });
    let err = policy
        .evaluate("doc__markdown_to_docx", &bad_args, &ws, None, false)
        .expect_err("expected sandbox violation error outside workspace");
    assert!(
        err.contains("sandbox violation") || err.contains("outside workspace"),
        "unexpected error: {err}"
    );
}
