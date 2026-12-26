use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::domain_verifier::verify_domain_file;

const SPREADSHEET_ERRORS: &[&str] = &[
    "#REF!", "#DIV/0!", "#VALUE!", "#NAME?", "#N/A", "#NUM!", "#NULL!",
];
const DOC_PLACEHOLDERS: &[&str] = &["[TODO]", "[TBD]", "{{"];
pub(crate) const MAX_OOXML_VERIFY_BYTES: u64 = 32 * 1024 * 1024;
pub(crate) const MAX_TEXT_VERIFY_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct VerificationIssue {
    pub file_path: String,
    pub message: String,
}

pub fn verify_files(paths: &[String]) -> Vec<VerificationIssue> {
    let mut issues = Vec::new();
    for raw in paths {
        let path = Path::new(raw);
        if !path.exists() || !path.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();

        if matches!(ext.as_str(), "docx" | "xlsx" | "pptx" | "pdf" | "dxf" | "dwg" | "svg") {
            match validate_binary_office_or_pdf_file(raw, &ext, path) {
                Err(issue) => {
                    issues.push(issue);
                    continue;
                }
                Ok(Some(_summary)) => {
                    continue;
                }
                Ok(None) => {}
            }
        }

        let Ok(Some(content)) = read_bounded_utf8(path, MAX_TEXT_VERIFY_BYTES) else {
            continue;
        };

        if matches!(ext.as_str(), "csv" | "xlsx") {
            for marker in SPREADSHEET_ERRORS {
                if content.contains(marker) {
                    issues.push(VerificationIssue {
                        file_path: raw.clone(),
                        message: format!("Spreadsheet contains formula error `{marker}`"),
                    });
                }
            }
        } else if matches!(ext.as_str(), "md" | "docx" | "txt") {
            issues.extend(check_doc_placeholders(raw, &content));
            if ext == "md" {
                issues.extend(check_markdown_content(raw, &content));
            }
        }

        issues.extend(verify_domain_file(raw, &ext, &content));
    }
    issues
}

/// Detect empty Markdown outputs or degenerated Markdown files containing only an empty table shell
/// (e.g., header + separator + blank `|  |  |` data rows without actual content).
fn check_markdown_content(file_path: &str, content: &str) -> Vec<VerificationIssue> {
    let non_empty: Vec<&str> = content
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if non_empty.is_empty() {
        return vec![VerificationIssue {
            file_path: file_path.to_string(),
            message: "Markdown output file is empty".to_string(),
        }];
    }

    let all_table_lines = non_empty.iter().all(|l| l.starts_with('|'));
    if all_table_lines && non_empty.len() >= 2 {
        let is_separator = |line: &str| {
            let inner = line.trim_matches('|').trim();
            !inner.is_empty()
                && inner
                    .chars()
                    .all(|c| matches!(c, '-' | ':' | '|' | ' ' | '\t'))
        };
        let has_separator = non_empty.iter().any(|l| is_separator(l));
        if has_separator {
            let mut body_rows = 0usize;
            let mut non_empty_body_rows = 0usize;
            let mut seen_sep = false;
            for line in &non_empty {
                if !seen_sep {
                    if is_separator(line) {
                        seen_sep = true;
                    }
                    continue;
                }
                body_rows += 1;
                let has_cell_text = line
                    .trim_matches('|')
                    .split('|')
                    .any(|cell| !cell.trim().is_empty());
                if has_cell_text {
                    non_empty_body_rows += 1;
                }
            }
            if body_rows == 0 || non_empty_body_rows == 0 {
                return vec![VerificationIssue {
                    file_path: file_path.to_string(),
                    message: "Markdown output contains only an empty table shell with no body content; write real content or export `.docx`"
                        .to_string(),
                }];
            }
        }
    }

    Vec::new()
}

fn check_doc_placeholders(file_path: &str, content: &str) -> Vec<VerificationIssue> {
    let mut issues = Vec::new();
    let mut found_markers: Vec<&'static str> = Vec::new();
    let mut in_fence = false;

    for line in content.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        for marker in DOC_PLACEHOLDERS {
            if *marker == "{{" {
                // Only flag `{{` outside fenced code blocks and outside inline `` `...` `` spans
                // so technical docs/JSON/template snippets do not trigger false-positive retries.
                if !in_fence && !found_markers.contains(marker) {
                    let outside_inline = strip_inline_backticks(line);
                    if outside_inline.contains("{{") {
                        found_markers.push(marker);
                    }
                }
            } else if !found_markers.contains(marker) && line.contains(marker) {
                found_markers.push(marker);
            }
        }
    }
    for marker in found_markers {
        issues.push(VerificationIssue {
            file_path: file_path.to_string(),
            message: format!("Document contains unresolved placeholder `{marker}`"),
        });
    }
    issues
}

fn strip_inline_backticks(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_code = false;
    for ch in line.chars() {
        if ch == '`' {
            in_code = !in_code;
        } else if !in_code {
            out.push(ch);
        }
    }
    out
}

pub(crate) fn read_bounded_utf8(path: &Path, max_bytes: u64) -> std::io::Result<Option<String>> {
    let meta = fs::metadata(path)?;
    let file_len = meta.len();
    let file = File::open(path)?;
    let mut buf = Vec::with_capacity(file_len.min(max_bytes) as usize);
    file.take(max_bytes).read_to_end(&mut buf)?;
    match std::str::from_utf8(&buf) {
        Ok(s) => Ok(Some(s.to_string())),
        Err(e) if e.error_len().is_none() && file_len > max_bytes => {
            Ok(Some(
                std::str::from_utf8(&buf[..e.valid_up_to()])
                    .unwrap_or_default()
                    .to_string(),
            ))
        }
        Err(_) => Ok(None),
    }
}

/// Minimal deliverable/content verification helper invoked by atomic Tier-1/Tier-2 `doc__*`
/// tools before returning success (blocks missing, 0-byte, corrupt, placeholder-laden, or
/// table-cell-trapped files).
pub(crate) fn verify_deliverable_file(path: &Path) -> Result<(), String> {
    if !path.is_file() {
        return Err(format!(
            "deliverable verification failed: file `{}` does not exist on disk",
            path.display()
        ));
    }
    let meta = fs::metadata(path)
        .map_err(|e| format!("deliverable verification failed: cannot stat `{}`: {e}", path.display()))?;
    if meta.len() == 0 {
        return Err(format!(
            "deliverable verification failed: file `{}` is empty (0 bytes)",
            path.display()
        ));
    }
    let raw = path.to_string_lossy().to_string();
    let issues = verify_files(&[raw]);
    if let Some(first) = issues.first() {
        return Err(format!("deliverable verification failed: {}", first.message));
    }
    Ok(())
}

pub(crate) fn validate_binary_office_or_pdf_file(
    raw: &str,
    ext: &str,
    path: &Path,
) -> Result<Option<String>, VerificationIssue> {
    let err = |msg: String| VerificationIssue {
        file_path: raw.to_string(),
        message: msg,
    };

    let Ok(meta) = fs::metadata(path) else {
        return Ok(None);
    };
    let file_len = meta.len();
    if file_len == 0 {
        return Err(err(format!("Output file `.{ext}` is empty (0 bytes)")));
    }

    if ext == "pdf" {
        let Ok(mut file) = File::open(path) else {
            return Ok(None);
        };
        let mut head = Vec::with_capacity(file_len.min(1024) as usize);
        if (&mut file).take(1024).read_to_end(&mut head).is_err() {
            return Ok(None);
        }
        let tail_start = file_len.saturating_sub(2048);
        if file.seek(SeekFrom::Start(tail_start)).is_err() {
            return Ok(None);
        }
        let mut tail = Vec::with_capacity(file_len.min(2048) as usize);
        if (&mut file).take(2048).read_to_end(&mut tail).is_err() {
            return Ok(None);
        }

        let has_header = head.windows(5).any(|w| w == b"%PDF-");
        let has_eof = tail.windows(5).any(|w| w == b"%%EOF");
        if !has_header || !has_eof {
            return Err(err(
                "PDF file is malformed (missing `%PDF-` header or `%%EOF` trailer)".to_string(),
            ));
        }
        let page_count = if file_len <= MAX_TEXT_VERIFY_BYTES {
            let mut full = Vec::with_capacity(file_len as usize);
            if file.seek(SeekFrom::Start(0)).is_ok()
                && file.take(MAX_TEXT_VERIFY_BYTES).read_to_end(&mut full).is_ok()
            {
                count_pdf_pages(&full)
            } else {
                None
            }
        } else {
            None
        };
        if page_count == Some(0) {
            return Err(err("PDF file contains 0 pages (`/Count 0`)".to_string()));
        }
        let version = head
            .windows(5)
            .position(|w| w == b"%PDF-")
            .and_then(|pos| std::str::from_utf8(&head[pos..head.len().min(pos + 8)]).ok())
            .unwrap_or("%PDF-?")
            .trim()
            .to_string();
        let pages_note = page_count
            .map(|n| format!(", {n} page(s)"))
            .unwrap_or_default();
        return Ok(Some(format!(
            "Valid PDF document ({version}, {file_len} bytes{pages_note})"
        )));
    }

    if ext == "svg" {
        let Ok(Some(content)) = read_bounded_utf8(path, MAX_TEXT_VERIFY_BYTES) else {
            return Err(err(
                "SVG file is not valid UTF-8 text".to_string(),
            ));
        };
        if content.trim().is_empty() {
            return Err(err("Output file `.svg` is empty (whitespace only)".to_string()));
        }
        let lower = content.to_ascii_lowercase();
        let Some(svg_start) = lower.find("<svg") else {
            return Err(err("SVG file is malformed (missing `<svg>` root element)".to_string()));
        };
        let has_close = lower.contains("</svg>") || is_self_closing_svg(&lower[svg_start..]);
        if !has_close {
            return Err(err("SVG file is malformed (missing `</svg>` closing tag)".to_string()));
        }
        if count_svg_elements(&content) == 0 {
            return Err(err(
                "SVG file contains 0 drawable elements (`<path>`, `<rect>`, `<circle>`, `<text>`, etc.)"
                    .to_string(),
            ));
        }
        if let Some(ph_err) = detect_office_text_placeholder_issue("svg", &content) {
            return Err(err(ph_err));
        }
        // Return Ok(None) so `domain_verifier::verify_svg` also runs viewBox/dimension/text-fit checks.
        return Ok(None);
    }

    if ext == "dxf" {
        let Ok(Some(content)) = read_bounded_utf8(path, MAX_TEXT_VERIFY_BYTES) else {
            return Err(err(
                "DXF file is not valid UTF-8/ASCII text".to_string(),
            ));
        };
        let upper = content.to_ascii_uppercase();
        if !upper.contains("SECTION") && !upper.contains("EOF") {
            return Err(err(
                "DXF file is malformed (missing `SECTION`/`EOF` markers)".to_string(),
            ));
        }
        let (layers, entities) = inspect_dxf_counts(&content);
        return Ok(Some(format!(
            "Valid ASCII DXF drawing ({file_len} bytes, {layers} layer(s), {entities} entity/entities)"
        )));
    }

    if ext == "dwg" {
        let Ok(file) = File::open(path) else {
            return Ok(None);
        };
        let mut head = Vec::with_capacity(6);
        if file.take(6).read_to_end(&mut head).is_err() {
            return Ok(None);
        }
        if head.len() < 4 || !head.starts_with(b"AC10") {
            return Err(err(
                "DWG file is malformed (missing `AC10xx` AutoCAD binary header)".to_string(),
            ));
        }
        let ver = String::from_utf8_lossy(&head);
        return Ok(Some(format!("Valid DWG drawing ({ver}, {file_len} bytes)")));
    }

    if matches!(ext, "docx" | "xlsx" | "pptx") {
        if file_len > MAX_OOXML_VERIFY_BYTES {
            let Ok(file) = File::open(path) else {
                return Ok(None);
            };
            let mut head = Vec::with_capacity(4);
            if file.take(4).read_to_end(&mut head).is_err() {
                return Ok(None);
            }
            if head.starts_with(b"PK\x03\x04") {
                return Ok(Some(format!(
                    "Valid OOXML `.{ext}` archive ({file_len} bytes; central directory scan skipped above 32 MiB cap)"
                )));
            }
            if ext == "docx" {
                return Err(err(
                    "File `.docx` is plain text/Markdown instead of a valid OOXML ZIP archive (`PK\\x03\\x04`); convert via `doc__markdown_to_docx` or WordCraft".to_string()
                ));
            }
            if read_bounded_utf8(path, MAX_TEXT_VERIFY_BYTES)
                .ok()
                .flatten()
                .is_some()
            {
                return Ok(None);
            }
            return Err(err(format!(
                "File `.{ext}` has invalid binary header (expected ZIP/OOXML `PK\\x03\\x04`)"
            )));
        }

        let Ok(file) = File::open(path) else {
            return Ok(None);
        };
        let mut bytes = Vec::with_capacity(file_len as usize);
        if file
            .take(MAX_OOXML_VERIFY_BYTES)
            .read_to_end(&mut bytes)
            .is_err()
        {
            return Ok(None);
        }
        let res = validate_binary_office_or_pdf(raw, ext, &bytes)?;
        if res.is_some() {
            if ext == "xlsx" {
                verify_xlsx_with_audit(raw, path)?;
            } else if ext == "pptx" {
                verify_pptx_with_inventory(raw, path)?;
            }
        }
        return Ok(res);
    }

    Ok(None)
}

/// Validates binary OOXML (`.docx`, `.xlsx`, `.pptx`) ZIP containers and `.pdf` files.
/// Returns:
/// - `Ok(Some(summary))` when the file is a valid binary OOXML or PDF document.
/// - `Ok(None)` when an Office-extension file is plain UTF-8 text (e.g., mock outputs) so text checks apply.
/// - `Err(VerificationIssue)` when the file is empty or structurally invalid.
pub(crate) fn validate_binary_office_or_pdf(
    raw: &str,
    ext: &str,
    bytes: &[u8],
) -> Result<Option<String>, VerificationIssue> {
    let err = |msg: String| VerificationIssue {
        file_path: raw.to_string(),
        message: msg,
    };

    if bytes.is_empty() {
        return Err(err(format!("Output file `.{ext}` is empty (0 bytes)")));
    }

    if ext == "pdf" {
        let head = &bytes[..bytes.len().min(1024)];
        let has_header = head.windows(5).any(|w| w == b"%PDF-");
        let tail_start = bytes.len().saturating_sub(2048);
        let tail = &bytes[tail_start..];
        let has_eof = tail.windows(5).any(|w| w == b"%%EOF");
        if !has_header || !has_eof {
            return Err(err(
                "PDF file is malformed (missing `%PDF-` header or `%%EOF` trailer)".to_string(),
            ));
        }
        let page_count = count_pdf_pages(bytes);
        if page_count == Some(0) {
            return Err(err("PDF file contains 0 pages (`/Count 0`)".to_string()));
        }
        let version = head
            .windows(5)
            .position(|w| w == b"%PDF-")
            .and_then(|pos| std::str::from_utf8(&head[pos..head.len().min(pos + 8)]).ok())
            .unwrap_or("%PDF-?")
            .trim()
            .to_string();
        let pages_note = page_count
            .map(|n| format!(", {n} page(s)"))
            .unwrap_or_default();
        return Ok(Some(format!(
            "Valid PDF document ({version}, {} bytes{pages_note})",
            bytes.len()
        )));
    }

    if matches!(ext, "docx" | "xlsx" | "pptx") {
        if bytes.starts_with(b"PK\x03\x04") {
            let entries = parse_zip_central_directory_entries(bytes).map_err(err)?;
            if !entries.iter().any(|e| e.name == "[Content_Types].xml") {
                return Err(err(format!(
                    "OOXML `.{ext}` archive missing `[Content_Types].xml`"
                )));
            }
            let required_part = match ext {
                "docx" => "word/document.xml",
                "xlsx" => "xl/workbook.xml",
                "pptx" => "ppt/presentation.xml",
                _ => unreachable!(),
            };
            if !entries.iter().any(|e| e.name == required_part) {
                return Err(err(format!(
                    "OOXML `.{ext}` archive missing required part `{required_part}`"
                )));
            }
            // Inspect XML parts (both stored and deflated ZIP entries) for formula errors,
            // unresolved placeholders, or empty `.docx` body content.
            let mut inspected_entries: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            if let Ok(mut archive) = zip::ZipArchive::new(std::io::Cursor::new(bytes)) {
                for idx in 0..archive.len() {
                    let Ok(mut entry) = archive.by_index(idx) else {
                        continue;
                    };
                    let entry_name = entry.name().to_string();
                    if !entry_name.ends_with(".xml") || entry.size() > MAX_TEXT_VERIFY_BYTES {
                        continue;
                    }
                    let mut xml_bytes = Vec::with_capacity(entry.size().min(1024 * 1024) as usize);
                    if entry
                        .by_ref()
                        .take(MAX_TEXT_VERIFY_BYTES)
                        .read_to_end(&mut xml_bytes)
                        .is_err()
                    {
                        continue;
                    }
                    let Ok(xml_str) = std::str::from_utf8(&xml_bytes) else {
                        continue;
                    };
                    inspected_entries.insert(entry_name.clone());
                    check_ooxml_part_xml(ext, &entry_name, xml_str).map_err(err)?;
                }
            }
            // Fallback for synthetic stored ZIP entries whose header CRC was omitted in tests.
            for entry in &entries {
                if entry.compression == 0
                    && entry.name.ends_with(".xml")
                    && !inspected_entries.contains(&entry.name)
                    && let Some(xml_bytes) = extract_stored_zip_entry(bytes, entry)
                    && let Ok(xml_str) = std::str::from_utf8(xml_bytes)
                {
                    check_ooxml_part_xml(ext, &entry.name, xml_str).map_err(err)?;
                }
            }
            return Ok(Some(format!(
                "Valid OOXML `.{ext}` archive ({} bytes, {} entries, verified `{required_part}`)",
                bytes.len(),
                entries.len()
            )));
        }

        if ext == "docx" {
            return Err(err(
                "File `.docx` is plain text/Markdown instead of a valid OOXML ZIP archive (`PK\\x03\\x04`); convert via `doc__markdown_to_docx` or WordCraft".to_string()
            ));
        }

        if std::str::from_utf8(bytes).is_ok() {
            return Ok(None);
        }

        return Err(err(format!(
            "File `.{ext}` has invalid binary header (expected ZIP/OOXML `PK\\x03\\x04`)"
        )));
    }

    Ok(None)
}

fn check_ooxml_part_xml(ext: &str, entry_name: &str, xml_str: &str) -> Result<(), String> {
    if ext == "xlsx" {
        for marker in SPREADSHEET_ERRORS {
            if xml_str.contains(marker) {
                return Err(format!(
                    "OOXML `.xlsx` part `{entry_name}` contains formula error `{marker}`"
                ));
            }
        }
    } else if matches!(ext, "docx" | "pptx") {
        for marker in DOC_PLACEHOLDERS {
            if xml_str.contains(marker) {
                return Err(format!(
                    "OOXML `.{ext}` part `{entry_name}` contains unresolved placeholder `{marker}`"
                ));
            }
        }
        if ext == "docx"
            && entry_name == "word/document.xml"
            && let Some(issue_msg) = inspect_docx_body_xml(xml_str)
        {
            return Err(issue_msg);
        }
    }
    Ok(())
}

fn inspect_docx_body_xml(xml: &str) -> Option<String> {
    let body_start = xml.find("<w:body")?;
    let body_open_rel = xml[body_start..].find('>')?;
    let body_open_end = body_start + body_open_rel + 1;
    if xml[body_start..body_open_end].trim_end().ends_with("/>") {
        return Some(
            "OOXML `.docx` `word/document.xml` body is empty (self-closing `<w:body/>`)"
                .to_string(),
        );
    }
    let body_end = xml.rfind("</w:body>").unwrap_or(xml.len());
    if body_open_end > body_end {
        return None;
    }
    let body = &xml[body_open_end..body_end];

    let mut plain = String::new();
    let mut cursor = 0usize;
    while let Some(rel) = body[cursor..].find("<w:t") {
        let tag_start = cursor + rel;
        let next_byte = body.as_bytes().get(tag_start + 4).copied();
        if !matches!(next_byte, Some(b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/')) {
            cursor = tag_start + 4;
            continue;
        }
        let Some(gt_rel) = body[tag_start..].find('>') else {
            break;
        };
        let text_start = tag_start + gt_rel + 1;
        if body[tag_start..text_start].ends_with("/>") {
            cursor = text_start;
            continue;
        }
        let Some(close_rel) = body[text_start..].find("</w:t>") else {
            break;
        };
        let raw_t = &body[text_start..text_start + close_rel];
        plain.push_str(raw_t);
        plain.push(' ');
        cursor = text_start + close_rel + "</w:t>".len();
    }

    let decoded = plain
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'");

    if decoded.trim().is_empty() {
        return Some(
            "OOXML `.docx` `word/document.xml` body is empty (contains no document text)"
                .to_string(),
        );
    }

    if let Some(placeholder_err) = detect_office_text_placeholder_issue("docx", &decoded) {
        return Some(placeholder_err);
    }

    if decoded.matches("\\n").count() >= 2 {
        return Some(
            "OOXML `.docx` body contains literal `\\n` escape sequences instead of real Word paragraphs; generate via `doc__markdown_to_docx`"
                .to_string(),
        );
    }

    // Catch raw unparsed Markdown pipe-table separator lines dumped directly into `<w:t>`.
    if decoded.contains("| ---") || decoded.contains("|---") {
        return Some(
            "OOXML `.docx` body contains raw unparsed Markdown pipe-table syntax (`| --- |`); convert Markdown tables via `doc__markdown_to_docx`"
                .to_string(),
        );
    }

    // Catch heading paragraphs and stuffed multi-section prose trapped inside a table cell (`<w:tc>`),
    // e.g. from missing `caret.docEnd` after `word__insert_table`.
    if let Some(cell_trap_err) = detect_docx_table_cell_issues(body).into_iter().next() {
        return Some(cell_trap_err);
    }

    // Catch heading-only skeleton `.docx` (2+ non-empty paragraphs, 0 tables, 100% heading/title styles).
    if !body.contains("<w:tbl") && is_heading_only_docx_body(body) {
        return Some(
            "OOXML `.docx` body contains only section headings with zero body paragraphs or tables"
                .to_string(),
        );
    }

    None
}

/// Detects Word heading styles (`Heading1`..`Heading6`) trapped inside `<w:tc>...</w:tc>` table cells.
pub fn detect_docx_heading_in_table_cell(body_xml: &str) -> Option<String> {
    let mut cursor = 0usize;
    while let Some(rel) = body_xml[cursor..].find("<w:tc") {
        let tc_start = cursor + rel;
        let next_b = body_xml.as_bytes().get(tc_start + 5).copied();
        if !matches!(next_b, Some(b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/')) {
            cursor = tc_start + 5;
            continue;
        }
        let Some(gt_rel) = body_xml[tc_start..].find('>') else {
            break;
        };
        let open_end = tc_start + gt_rel + 1;
        if body_xml[tc_start..open_end].ends_with("/>") {
            cursor = open_end;
            continue;
        }
        let Some(close_rel) = body_xml[open_end..].find("</w:tc>") else {
            break;
        };
        let tc_inner = &body_xml[open_end..open_end + close_rel];
        cursor = open_end + close_rel + "</w:tc>".len();

        let tc_lower = tc_inner.to_ascii_lowercase();
        if tc_lower.contains("w:pstyle")
            && (tc_lower.contains("\"heading1\"")
                || tc_lower.contains("\"heading2\"")
                || tc_lower.contains("\"heading3\"")
                || tc_lower.contains("\"heading4\"")
                || tc_lower.contains("\"heading5\"")
                || tc_lower.contains("\"heading6\"")
                || tc_lower.contains("'heading1'")
                || tc_lower.contains("'heading2'")
                || tc_lower.contains("'heading3'")
                || tc_lower.contains("heading 1")
                || tc_lower.contains("heading 2")
                || tc_lower.contains("heading 3"))
        {
            return Some(
                "OOXML `.docx` contains heading paragraph(s) trapped inside a table cell (`<w:tc>`); move section headings outside `<w:tbl>` or use `doc__markdown_to_docx` / `doc__docx_patch`"
                    .to_string(),
            );
        }
    }
    None
}

fn is_heading_only_docx_body(body_xml: &str) -> bool {
    let mut non_empty_paras = 0usize;
    let mut heading_paras = 0usize;
    let mut cursor = 0usize;
    while let Some(rel) = body_xml[cursor..].find("<w:p") {
        let p_start = cursor + rel;
        let next_b = body_xml.as_bytes().get(p_start + 4).copied();
        if !matches!(next_b, Some(b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/')) {
            cursor = p_start + 4;
            continue;
        }
        let Some(gt_rel) = body_xml[p_start..].find('>') else {
            break;
        };
        let open_end = p_start + gt_rel + 1;
        if body_xml[p_start..open_end].ends_with("/>") {
            cursor = open_end;
            continue;
        }
        let Some(close_rel) = body_xml[open_end..].find("</w:p>") else {
            break;
        };
        let p_inner = &body_xml[open_end..open_end + close_rel];
        cursor = open_end + close_rel + "</w:p>".len();

        if !p_inner.contains("<w:t") {
            continue;
        }
        non_empty_paras += 1;
        let p_lower = p_inner.to_ascii_lowercase();
        let is_heading = p_lower.contains("w:pstyle")
            && (p_lower.contains("heading")
                || p_lower.contains("\"title\"")
                || p_lower.contains("\"subtitle\"")
                || p_lower.contains("tieude"));
        if is_heading {
            heading_paras += 1;
        }
    }
    non_empty_paras >= 2 && heading_paras == non_empty_paras
}

/// Detects heading paragraphs, Markdown headings, or stuffed multi-section prose trapped inside
/// `<w:tc>...</w:tc>` table cells (e.g., from missing `caret.docEnd` after `word__insert_table`).
pub fn detect_docx_table_cell_issues(body_xml: &str) -> Vec<String> {
    let mut issues = Vec::new();
    let mut cursor = 0usize;
    let mut cell_idx = 0usize;
    while let Some(rel) = body_xml[cursor..].find("<w:tc") {
        let tc_start = cursor + rel;
        let next_b = body_xml.as_bytes().get(tc_start + 5).copied();
        if !matches!(next_b, Some(b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/')) {
            cursor = tc_start + 5;
            continue;
        }
        let Some(gt_rel) = body_xml[tc_start..].find('>') else {
            break;
        };
        let open_end = tc_start + gt_rel + 1;
        if body_xml[tc_start..open_end].ends_with("/>") {
            cursor = open_end;
            continue;
        }
        let Some(close_rel) = body_xml[open_end..].find("</w:tc>") else {
            break;
        };
        let tc_inner = &body_xml[open_end..open_end + close_rel];
        cursor = open_end + close_rel + "</w:tc>".len();
        cell_idx += 1;

        let tc_lower = tc_inner.to_ascii_lowercase();
        let has_heading_style = tc_lower.contains("w:pstyle")
            && (tc_lower.contains("\"heading1\"")
                || tc_lower.contains("\"heading2\"")
                || tc_lower.contains("\"heading3\"")
                || tc_lower.contains("\"heading4\"")
                || tc_lower.contains("\"heading5\"")
                || tc_lower.contains("\"heading6\"")
                || tc_lower.contains("'heading1'")
                || tc_lower.contains("'heading2'")
                || tc_lower.contains("'heading3'")
                || tc_lower.contains("'heading4'")
                || tc_lower.contains("'heading5'")
                || tc_lower.contains("'heading6'")
                || tc_lower.contains("heading 1")
                || tc_lower.contains("heading 2")
                || tc_lower.contains("heading 3")
                || tc_lower.contains("\"title\"")
                || tc_lower.contains("\"subtitle\""));
        if has_heading_style {
            issues.push(
                "OOXML `.docx` contains heading paragraph(s) trapped inside a table cell (`<w:tc>`); move section headings outside `<w:tbl>` or use `doc__markdown_to_docx` / `doc__docx_patch`"
                    .to_string(),
            );
            continue;
        }

        // Extract paragraph texts within this table cell to catch leaked/stuffed report prose.
        let mut cell_paras: Vec<String> = Vec::new();
        let mut p_cursor = 0usize;
        while let Some(p_rel) = tc_inner[p_cursor..].find("<w:p") {
            let p_start = p_cursor + p_rel;
            let pb = tc_inner.as_bytes().get(p_start + 4).copied();
            if !matches!(pb, Some(b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/')) {
                p_cursor = p_start + 4;
                continue;
            }
            let Some(p_gt) = tc_inner[p_start..].find('>') else {
                break;
            };
            let p_open_end = p_start + p_gt + 1;
            if tc_inner[p_start..p_open_end].ends_with("/>") {
                p_cursor = p_open_end;
                continue;
            }
            let Some(p_close) = tc_inner[p_open_end..].find("</w:p>") else {
                break;
            };
            let p_inner = &tc_inner[p_open_end..p_open_end + p_close];
            p_cursor = p_open_end + p_close + "</w:p>".len();

            let mut p_txt = String::new();
            let mut t_cursor = 0usize;
            while let Some(t_rel) = p_inner[t_cursor..].find("<w:t") {
                let t_start = t_cursor + t_rel;
                let tb = p_inner.as_bytes().get(t_start + 4).copied();
                if !matches!(tb, Some(b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/')) {
                    t_cursor = t_start + 4;
                    continue;
                }
                let Some(t_gt) = p_inner[t_start..].find('>') else {
                    break;
                };
                let t_open_end = t_start + t_gt + 1;
                if p_inner[t_start..t_open_end].ends_with("/>") {
                    t_cursor = t_open_end;
                    continue;
                }
                let Some(t_close) = p_inner[t_open_end..].find("</w:t>") else {
                    break;
                };
                p_txt.push_str(&p_inner[t_open_end..t_open_end + t_close]);
                t_cursor = t_open_end + t_close + "</w:t>".len();
            }
            let trimmed = p_txt.trim();
            if !trimmed.is_empty() {
                cell_paras.push(trimmed.to_string());
            }
        }

        let total_chars: usize = cell_paras.iter().map(|s| s.chars().count()).sum();
        let has_md_heading = cell_paras
            .iter()
            .any(|p| p.starts_with("# ") || p.starts_with("## ") || p.starts_with("### "));
        let numbered_section_count = cell_paras
            .iter()
            .filter(|p| {
                let mut chars = p.chars();
                let Some(first) = chars.next() else {
                    return false;
                };
                if !first.is_ascii_digit() {
                    return false;
                }
                let mut saw_dot = false;
                for c in chars.by_ref() {
                    if c.is_ascii_digit() {
                        continue;
                    }
                    if c == '.' {
                        saw_dot = true;
                        break;
                    }
                    return false;
                }
                saw_dot
                    && chars.next() == Some(' ')
                    && chars.next().is_some_and(|c| c.is_uppercase())
            })
            .count();

        if has_md_heading {
            issues.push(format!(
                "OOXML `.docx` table cell #{cell_idx} (`<w:tc>`) contains leaked Markdown heading syntax (`# ` / `## `)"
            ));
        } else if numbered_section_count >= 2 && total_chars >= 200 {
            issues.push(format!(
                "OOXML `.docx` table cell #{cell_idx} (`<w:tc>`) contains stuffed multi-section text ({numbered_section_count} numbered headings, {total_chars} chars)"
            ));
        } else if total_chars >= 2500 {
            issues.push(format!(
                "OOXML `.docx` table cell #{cell_idx} (`<w:tc>`) contains excessive stuffed body text ({total_chars} chars)"
            ));
        }
    }
    issues
}

/// Counts PDF pages using `/Type /Page` (excluding `/Type /Pages`) and falling back to `/Count N`.
/// Returns `Some(0)` when an explicit `/Count 0` is found with zero `/Page` objects.
pub(crate) fn count_pdf_pages(bytes: &[u8]) -> Option<usize> {
    let text = String::from_utf8_lossy(bytes);
    let mut page_obj_count = 0usize;
    let mut cursor = 0usize;
    while let Some(rel) = text[cursor..].find("/Type") {
        let pos = cursor + rel + "/Type".len();
        let rest = text[pos..].trim_start();
        if let Some(after_page) = rest.strip_prefix("/Page") {
            let next = after_page.chars().next();
            if !next.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
                page_obj_count += 1;
            }
        }
        cursor = pos;
    }
    if page_obj_count > 0 {
        return Some(page_obj_count);
    }

    let mut max_count: Option<usize> = None;
    let mut c_cursor = 0usize;
    while let Some(rel) = text[c_cursor..].find("/Count") {
        let pos = c_cursor + rel + "/Count".len();
        let rest = text[pos..].trim_start();
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty()
            && let Ok(n) = digits.parse::<usize>()
        {
            max_count = Some(max_count.map_or(n, |cur| cur.max(n)));
        }
        c_cursor = pos;
    }
    max_count
}

/// Counts `(layers, entities)` inside an ASCII DXF document.
pub(crate) fn inspect_dxf_counts(content: &str) -> (usize, usize) {
    let lines: Vec<&str> = content.lines().map(str::trim).collect();
    let mut layers = 0usize;
    let mut entities = 0usize;
    let mut section: Option<String> = None;
    let mut in_layer_table = false;
    let mut i = 0usize;
    while i + 1 < lines.len() {
        let code = lines[i];
        let val = lines[i + 1].to_ascii_uppercase();
        if code == "0" && val == "SECTION" {
            if i + 3 < lines.len() && lines[i + 2] == "2" {
                section = Some(lines[i + 3].to_ascii_uppercase());
                i += 4;
                continue;
            }
        } else if code == "0" && val == "ENDSEC" {
            section = None;
            in_layer_table = false;
        } else if section.as_deref() == Some("TABLES") {
            if code == "0" && val == "TABLE" && i + 3 < lines.len() && lines[i + 2] == "2" {
                in_layer_table = lines[i + 3].eq_ignore_ascii_case("LAYER");
                i += 4;
                continue;
            } else if code == "0" && val == "ENDTAB" {
                in_layer_table = false;
            } else if in_layer_table && code == "0" && val == "LAYER" {
                layers += 1;
            }
        } else if section.as_deref() == Some("ENTITIES")
            && code == "0"
            && matches!(
                val.as_str(),
                "LINE"
                    | "LWPOLYLINE"
                    | "POLYLINE"
                    | "CIRCLE"
                    | "ARC"
                    | "TEXT"
                    | "MTEXT"
                    | "INSERT"
                    | "HATCH"
                    | "SPLINE"
                    | "POINT"
                    | "ELLIPSE"
                    | "SOLID"
                    | "3DFACE"
                    | "DIMENSION"
                    | "LEADER"
                    | "MLINE"
                    | "TRACE"
            )
        {
            entities += 1;
        }
        i += 2;
    }
    (layers, entities)
}

fn is_self_closing_svg(from_svg_open_lower: &str) -> bool {
    let Some(gt_rel) = from_svg_open_lower.find('>') else {
        return false;
    };
    from_svg_open_lower[..gt_rel].trim_end().ends_with('/')
}

/// Counts drawable SVG elements (`<path>`, `<rect>`, `<circle>`, `<ellipse>`, `<line>`,
/// `<polyline>`, `<polygon>`, `<text>`, `<image>`, `<use>`).
pub(crate) fn count_svg_elements(content: &str) -> usize {
    let lower = content.to_ascii_lowercase();
    let tags = [
        "path", "rect", "circle", "ellipse", "line", "polyline", "polygon", "text", "image", "use",
    ];
    let mut count = 0usize;
    for tag in tags {
        let needle = format!("<{tag}");
        let mut cursor = 0usize;
        while let Some(rel) = lower[cursor..].find(&needle) {
            let after = cursor + rel + needle.len();
            let next_b = lower.as_bytes().get(after).copied();
            if matches!(next_b, Some(b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/')) {
                count += 1;
            }
            cursor = after;
        }
    }
    count
}

pub(crate) fn detect_office_text_placeholder_issue(ext: &str, text: &str) -> Option<String> {
    if let Some(open_idx) = text.find("{{")
        && let Some(close_rel) = text[open_idx + 2..].find("}}")
        && close_rel <= 80
    {
        let token = &text[open_idx..open_idx + 2 + close_rel + 2];
        return Some(format!(
            "OOXML `.{ext}` body contains unresolved template placeholder `{token}`"
        ));
    }

    if let Some(open_idx) = text.find("<<")
        && let Some(close_rel) = text[open_idx + 2..].find(">>")
        && close_rel > 0
        && close_rel <= 80
    {
        let token = &text[open_idx..open_idx + 2 + close_rel + 2];
        return Some(format!(
            "OOXML `.{ext}` body contains unresolved template placeholder `{token}`"
        ));
    }

    for marker in [
        "[TODO]",
        "[TBD]",
        "[PLACEHOLDER]",
        "[điền sau]",
        "[điền vào]",
        "[cập nhật sau]",
        "[Giá]",
        "[Lãi suất]",
        "[Tỷ giá]",
        "[Số liệu]",
        "Tiêu đề bài – ngày đăng DD/MM/YYYY",
    ] {
        if text.contains(marker) {
            return Some(format!(
                "OOXML `.{ext}` body contains unresolved skeleton placeholder `{marker}`"
            ));
        }
    }

    // Bare uppercase standalone `TODO` / `TBD` placeholder markers (word-bounded to avoid false positives).
    for token in ["TODO", "TBD"] {
        if contains_ascii_word(text, token) {
            return Some(format!(
                "OOXML `.{ext}` body contains unresolved placeholder `{token}`"
            ));
        }
    }

    if let Some(open_idx) = text.find("${")
        && let Some(close_rel) = text[open_idx + 2..].find('}')
        && close_rel >= 2
        && close_rel <= 60
    {
        let inner = text[open_idx + 2..open_idx + 2 + close_rel].trim();
        if inner.chars().filter(|c| c.is_alphabetic()).count() >= 2
            && inner
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ' '))
        {
            let token = &text[open_idx..open_idx + 2 + close_rel + 1];
            return Some(format!(
                "OOXML `.{ext}` body contains unresolved template placeholder `{token}`"
            ));
        }
    }

    let folded = crate::skills::fold_vietnamese_ascii(text);
    for (needle, label) in [
        ("chua co du lieu cong bo", "chưa có dữ liệu công bố"),
        ("chua co du lieu", "chưa có dữ liệu"),
        ("khong co du lieu", "không có dữ liệu"),
        ("can cap nhat du lieu", "cần cập nhật dữ liệu"),
        ("du lieu mau", "Dữ liệu mẫu"),
        ("vui long cap nhat", "Vui lòng cập nhật"),
        ("click to edit master", "Click to edit Master"),
        ("click to add title", "Click to add title"),
        ("click to add text", "Click to add text"),
        ("lorem ipsum", "lorem ipsum"),
        ("[dien ", "[Điền ...]"),
        ("[nhap ", "[Nhập ...]"),
        ("[insert ", "[Insert ...]"),
        ("[fill ", "[Fill ...]"),
    ] {
        if folded.contains(needle) {
            return Some(format!(
                "OOXML `.{ext}` body contains unresolved placeholder/no-data stub `{label}`"
            ));
        }
    }

    for date_pat in ["dd/mm/yyyy", "mm/dd/yyyy"] {
        if let Some(pos) = folded.find(date_pat) {
            let wrapped_in_parens = pos > 0
                && folded.as_bytes().get(pos - 1) == Some(&b'(')
                && folded.as_bytes().get(pos + date_pat.len()) == Some(&b')');
            if !wrapped_in_parens {
                return Some(format!(
                    "OOXML `.{ext}` body contains unfilled date placeholder `{}`",
                    date_pat.to_ascii_uppercase()
                ));
            }
        }
    }

    None
}

fn contains_ascii_word(haystack: &str, word: &str) -> bool {
    let mut start = 0usize;
    while let Some(rel) = haystack[start..].find(word) {
        let abs = start + rel;
        let end = abs + word.len();
        let prev_ok = abs == 0
            || !haystack[..abs]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric());
        let next_ok = end == haystack.len()
            || !haystack[end..]
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric());
        if prev_ok && next_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

fn verify_xlsx_with_audit(raw: &str, path: &Path) -> Result<(), VerificationIssue> {
    let err = |message: String| VerificationIssue {
        file_path: raw.to_string(),
        message,
    };

    // Skip audit on synthetic stored-ZIP unit test fixtures that have no worksheet entries.
    let Ok(file) = File::open(path) else {
        return Ok(());
    };
    let Ok(mut archive) = zip::ZipArchive::new(file) else {
        return Ok(());
    };
    let mut has_worksheet_part = false;
    for i in 0..archive.len() {
        if let Ok(entry) = archive.by_index(i)
            && entry.name().starts_with("xl/worksheets/sheet")
            && entry.name().ends_with(".xml")
        {
            has_worksheet_part = true;
            break;
        }
    }
    if !has_worksheet_part {
        return Ok(());
    }

    if let Ok(audit_json) = crate::doc_tools::execute_doc_tool(
        "doc__xlsx_audit",
        &serde_json::json!({ "path": path.to_string_lossy() }),
        65_536,
    ) && let Ok(v) = serde_json::from_str::<serde_json::Value>(&audit_json)
    {
        let total_errors = v
            .get("totalErrors")
            .and_then(|x| x.as_u64())
            .unwrap_or(0);
        if total_errors > 0 || v.get("status").and_then(|s| s.as_str()) == Some("errors_found") {
            let mut codes = Vec::new();
            if let Some(map) = v.get("errorSummary").and_then(|m| m.as_object()) {
                for (code, info) in map {
                    let cells: Vec<&str> = info
                        .get("cells")
                        .and_then(|c| c.as_array())
                        .map(|arr| arr.iter().filter_map(|x| x.as_str()).take(4).collect())
                        .unwrap_or_default();
                    if cells.is_empty() {
                        codes.push(code.clone());
                    } else {
                        codes.push(format!("{code} at {}", cells.join(", ")));
                    }
                }
            }
            let detail = if codes.is_empty() {
                format!("{total_errors} error cell(s)")
            } else {
                codes.join("; ")
            };
            return Err(err(format!(
                "`doc__xlsx_audit` failed: workbook contains formula/cell errors ({detail})"
            )));
        }

        if let Some(ph_cnt) = v.get("unresolvedPlaceholders").and_then(|x| x.as_u64())
            && ph_cnt > 0
        {
            let samples: Vec<&str> = v
                .get("placeholderSamples")
                .and_then(|a| a.as_array())
                .map(|arr| arr.iter().filter_map(|x| x.as_str()).take(3).collect())
                .unwrap_or_default();
            return Err(err(format!(
                "`doc__xlsx_audit` failed: workbook contains {ph_cnt} unresolved placeholder cell(s) ({})",
                samples.join(", ")
            )));
        }

        if let Some(pop) = v.get("populatedCells").and_then(|x| x.as_u64())
            && pop == 0
        {
            return Err(err(
                "`doc__xlsx_audit` failed: workbook has 0 populated cells (empty sheets)".to_string(),
            ));
        }
    }

    if let Ok(plain) = crate::doc_tools::extract_xlsx_plain_text(path) {
        let has_data_cell = plain
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with("## Sheet:"))
            .any(|l| {
                l.trim_matches('|')
                    .split('|')
                    .any(|c| !c.trim().is_empty())
            });
        if !has_data_cell {
            return Err(err(
                "`doc__xlsx_audit` failed: Excel workbook contains only empty worksheet(s) with no cell data"
                    .to_string(),
            ));
        }
        if let Some(ph_issue) = detect_office_text_placeholder_issue("xlsx", &plain) {
            return Err(err(ph_issue));
        }
    }

    Ok(())
}

fn verify_pptx_with_inventory(raw: &str, path: &Path) -> Result<(), VerificationIssue> {
    let err = |message: String| VerificationIssue {
        file_path: raw.to_string(),
        message,
    };

    let Ok(file) = File::open(path) else {
        return Ok(());
    };
    let Ok(mut archive) = zip::ZipArchive::new(file) else {
        return Ok(());
    };
    let mut has_pres_part = false;
    for i in 0..archive.len() {
        if let Ok(entry) = archive.by_index(i)
            && entry.name() == "ppt/presentation.xml"
        {
            has_pres_part = true;
            break;
        }
    }
    if !has_pres_part {
        return Ok(());
    }

    if let Ok(inv_json) = crate::doc_tools::execute_doc_tool(
        "doc__pptx_inventory",
        &serde_json::json!({ "path": path.to_string_lossy(), "include_notes": true }),
        65_536,
    ) && let Ok(v) = serde_json::from_str::<serde_json::Value>(&inv_json)
    {
        let slide_count = v
            .get("slideCount")
            .and_then(|x| x.as_u64())
            .unwrap_or(0) as usize;
        if slide_count == 0 {
            return Err(err(
                "`doc__pptx_inventory` failed: presentation `.pptx` contains 0 slides".to_string(),
            ));
        }

        if let Some(qa) = v.get("qa").and_then(|q| q.as_object()) {
            let ph_cnt = qa
                .get("unresolvedPlaceholderCount")
                .and_then(|x| x.as_u64())
                .unwrap_or(0);
            if ph_cnt > 0 {
                return Err(err(format!(
                    "`doc__pptx_inventory` failed: deck contains {ph_cnt} unresolved placeholder(s)"
                )));
            }
            let empty_slides = qa
                .get("emptySlideCount")
                .and_then(|x| x.as_u64())
                .unwrap_or(0) as usize;
            if empty_slides >= slide_count {
                return Err(err(
                    "`doc__pptx_inventory` failed: all slides in `.pptx` are empty".to_string(),
                ));
            }
            let manual_bullets = qa
                .get("manualBulletPrefixCount")
                .and_then(|x| x.as_u64())
                .unwrap_or(0);
            if manual_bullets >= 3 {
                return Err(err(format!(
                    "`doc__pptx_inventory` failed: slides contain {manual_bullets} manual `- `/`• ` bullet text prefixes instead of native PowerPoint bullets; rebuild via `doc__outline_to_pptx`"
                )));
            }
        }
    }

    if let Ok(plain) = crate::doc_tools::extract_pptx_plain_text(path) {
        let mut body_lines = 0usize;
        let mut manual_dash_lines = 0usize;
        for line in plain.lines() {
            let t = line.trim();
            if t.is_empty() || t.starts_with("## Slide ") {
                continue;
            }
            body_lines += 1;
            if t.starts_with("- ") || t.starts_with("* ") {
                manual_dash_lines += 1;
            }
        }
        if body_lines == 0 {
            return Err(err(
                "`doc__pptx_inventory` failed: presentation `.pptx` contains 0 readable text lines across slides"
                    .to_string(),
            ));
        }
        if let Some(ph_issue) = detect_office_text_placeholder_issue("pptx", &plain) {
            return Err(err(ph_issue));
        }
        if body_lines >= 4 && manual_dash_lines * 2 >= body_lines {
            return Err(err(format!(
                "`doc__pptx_inventory` failed: {manual_dash_lines}/{body_lines} slide lines use raw Markdown `- `/`* ` bullet prefixes; rebuild with native bullets via `doc__outline_to_pptx`"
            )));
        }
        if plain.matches("\\n").count() >= 2 {
            return Err(err(
                "`doc__pptx_inventory` failed: slides contain literal `\\n` escape sequences instead of real slide paragraphs"
                    .to_string(),
            ));
        }
    }

    Ok(())
}

struct ZipEntryMeta {
    name: String,
    compression: u16,
    compressed_size: usize,
    local_header_offset: usize,
}

fn extract_stored_zip_entry<'a>(bytes: &'a [u8], entry: &ZipEntryMeta) -> Option<&'a [u8]> {
    if entry.compression != 0 {
        return None;
    }
    let off = entry.local_header_offset;
    if off + 30 > bytes.len() || &bytes[off..off + 4] != b"PK\x03\x04" {
        return None;
    }
    let name_len = u16::from_le_bytes([bytes[off + 26], bytes[off + 27]]) as usize;
    let extra_len = u16::from_le_bytes([bytes[off + 28], bytes[off + 29]]) as usize;
    let data_start = off + 30 + name_len + extra_len;
    let data_end = data_start.checked_add(entry.compressed_size)?;
    if data_end > bytes.len() {
        return None;
    }
    Some(&bytes[data_start..data_end])
}

fn parse_zip_central_directory_entries(bytes: &[u8]) -> Result<Vec<ZipEntryMeta>, String> {
    if bytes.len() < 22 {
        return Err("ZIP archive too small (< 22 bytes)".to_string());
    }
    let search_start = bytes.len().saturating_sub(65_557);
    let mut eocd_pos = None;
    for i in (search_start..=bytes.len() - 22).rev() {
        if &bytes[i..i + 4] == b"PK\x05\x06" {
            let comment_len = u16::from_le_bytes([bytes[i + 20], bytes[i + 21]]) as usize;
            if i + 22 + comment_len == bytes.len() {
                eocd_pos = Some(i);
                break;
            }
        }
    }
    let eocd = eocd_pos.ok_or_else(|| "ZIP End-of-Central-Directory (EOCD) not found".to_string())?;
    let total_entries = u16::from_le_bytes([bytes[eocd + 10], bytes[eocd + 11]]) as usize;
    let cd_size =
        u32::from_le_bytes([bytes[eocd + 12], bytes[eocd + 13], bytes[eocd + 14], bytes[eocd + 15]])
            as usize;
    let cd_offset =
        u32::from_le_bytes([bytes[eocd + 16], bytes[eocd + 17], bytes[eocd + 18], bytes[eocd + 19]])
            as usize;

    if cd_offset.saturating_add(cd_size) > eocd {
        return Err("ZIP Central Directory exceeds archive bounds".to_string());
    }

    let mut entries = Vec::with_capacity(total_entries);
    let mut cursor = cd_offset;
    let cd_end = cd_offset + cd_size;
    while cursor + 46 <= cd_end {
        if &bytes[cursor..cursor + 4] != b"PK\x01\x02" {
            return Err("Corrupt ZIP Central Directory entry header".to_string());
        }
        let compression = u16::from_le_bytes([bytes[cursor + 10], bytes[cursor + 11]]);
        let compressed_size = u32::from_le_bytes([
            bytes[cursor + 20],
            bytes[cursor + 21],
            bytes[cursor + 22],
            bytes[cursor + 23],
        ]) as usize;
        let name_len = u16::from_le_bytes([bytes[cursor + 28], bytes[cursor + 29]]) as usize;
        let extra_len = u16::from_le_bytes([bytes[cursor + 30], bytes[cursor + 31]]) as usize;
        let comment_len = u16::from_le_bytes([bytes[cursor + 32], bytes[cursor + 33]]) as usize;
        let local_header_offset = u32::from_le_bytes([
            bytes[cursor + 42],
            bytes[cursor + 43],
            bytes[cursor + 44],
            bytes[cursor + 45],
        ]) as usize;
        let name_start = cursor + 46;
        let next = name_start + name_len + extra_len + comment_len;
        if next > cd_end {
            return Err("Truncated ZIP Central Directory entry".to_string());
        }
        let name = String::from_utf8_lossy(&bytes[name_start..name_start + name_len]).to_string();
        entries.push(ZipEntryMeta {
            name,
            compression,
            compressed_size,
            local_header_offset,
        });
        cursor = next;
    }
    if entries.is_empty() {
        return Err("ZIP archive contains zero entries".to_string());
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn build_minimal_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for (name, data) in entries {
            let local_offset = out.len() as u32;
            let name_bytes = name.as_bytes();
            // Local file header
            out.extend_from_slice(b"PK\x03\x04");
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(data);

            // Central directory header
            cd.extend_from_slice(b"PK\x01\x02");
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&local_offset.to_le_bytes());
            cd.extend_from_slice(name_bytes);
        }
        let cd_offset = out.len() as u32;
        let cd_size = cd.len() as u32;
        out.extend_from_slice(&cd);
        // EOCD
        out.extend_from_slice(b"PK\x05\x06");
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn verifies_binary_ooxml_and_pdf_and_catches_corruption() {
        let tmp = TempDir::new().unwrap();
        let good_docx = tmp.path().join("good.docx");
        fs::write(
            &good_docx,
            build_minimal_zip(&[
                ("[Content_Types].xml", b"<Types/>"),
                ("word/document.xml", b"<w:document/>"),
            ]),
        )
        .unwrap();

        let bad_docx = tmp.path().join("bad.docx");
        fs::write(
            &bad_docx,
            build_minimal_zip(&[("[Content_Types].xml", b"<Types/>")]),
        )
        .unwrap();

        let good_xlsx = tmp.path().join("good.xlsx");
        fs::write(
            &good_xlsx,
            build_minimal_zip(&[
                ("[Content_Types].xml", b"<Types/>"),
                ("xl/workbook.xml", b"<workbook/>"),
            ]),
        )
        .unwrap();

        let good_pdf = tmp.path().join("good.pdf");
        fs::write(&good_pdf, b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n").unwrap();

        let bad_pdf = tmp.path().join("bad.pdf");
        fs::write(&bad_pdf, b"NOT A PDF").unwrap();

        assert!(verify_files(&[good_docx.to_string_lossy().to_string()]).is_empty());
        assert!(verify_files(&[good_xlsx.to_string_lossy().to_string()]).is_empty());
        assert!(verify_files(&[good_pdf.to_string_lossy().to_string()]).is_empty());

        let bad_docx_issues = verify_files(&[bad_docx.to_string_lossy().to_string()]);
        assert_eq!(bad_docx_issues.len(), 1);
        assert!(bad_docx_issues[0].message.contains("word/document.xml"));

        let plaintext_docx = tmp.path().join("plaintext.docx");
        fs::write(&plaintext_docx, "# Báo cáo mẫu\n\nNội dung Markdown thuần.\n").unwrap();
        let plaintext_docx_issues = verify_files(&[plaintext_docx.to_string_lossy().to_string()]);
        assert_eq!(plaintext_docx_issues.len(), 1);
        assert!(plaintext_docx_issues[0].message.contains("OOXML ZIP"));

        let bad_pdf_issues = verify_files(&[bad_pdf.to_string_lossy().to_string()]);
        assert_eq!(bad_pdf_issues.len(), 1);
        assert!(bad_pdf_issues[0].message.contains("PDF"));

        // Bounded PDF streaming works even with large filler between %PDF- header and %%EOF trailer
        let big_pdf = tmp.path().join("big.pdf");
        {
            use std::io::Write;
            let mut f = File::create(&big_pdf).unwrap();
            f.write_all(b"%PDF-1.7\n").unwrap();
            let chunk = vec![b' '; 64 * 1024];
            for _ in 0..32 {
                f.write_all(&chunk).unwrap();
            }
            f.write_all(b"\n%%EOF\n").unwrap();
        }
        assert!(verify_files(&[big_pdf.to_string_lossy().to_string()]).is_empty());

        // Stored OOXML formula error & placeholder detection
        let bad_xlsx = tmp.path().join("err.xlsx");
        fs::write(
            &bad_xlsx,
            build_minimal_zip(&[
                ("[Content_Types].xml", b"<Types/>"),
                ("xl/workbook.xml", b"<workbook/>"),
                ("xl/worksheets/sheet1.xml", b"<worksheet><c><v>#DIV/0!</v></c></worksheet>"),
            ]),
        )
        .unwrap();
        let xlsx_issues = verify_files(&[bad_xlsx.to_string_lossy().to_string()]);
        assert!(xlsx_issues.iter().any(|i| i.message.contains("#DIV/0!")));

        // Fenced & inline `{{var}}` in Markdown must NOT false-positive, while prose `{{name}}` is caught
        let tech_md = tmp.path().join("tech.md");
        fs::write(
            &tech_md,
            "# Template Guide\n\nUse `{{variable}}` in code:\n\n```handlebars\nHello {{user}}\n```\n",
        )
        .unwrap();
        assert!(verify_files(&[tech_md.to_string_lossy().to_string()]).is_empty());

        let unfinished_md = tmp.path().join("unfinished.md");
        fs::write(&unfinished_md, "# Letter\n\nDear {{client_name}},\n").unwrap();
        let md_issues = verify_files(&[unfinished_md.to_string_lossy().to_string()]);
        assert!(md_issues.iter().any(|i| i.message.contains("{{")));

        // Empty Markdown and empty-table-only Markdown must fail verification; valid short Markdown passes
        let empty_md = tmp.path().join("empty.md");
        fs::write(&empty_md, "   \n\n").unwrap();
        assert!(
            verify_files(&[empty_md.to_string_lossy().to_string()])
                .iter()
                .any(|i| i.message.contains("empty"))
        );

        let empty_table_md = tmp.path().join("empty_table.md");
        fs::write(
            &empty_table_md,
            "| BAO GIA DICH VU |  |\n| --- | --- |\n|  |  |\n",
        )
        .unwrap();
        assert!(
            verify_files(&[empty_table_md.to_string_lossy().to_string()])
                .iter()
                .any(|i| i.message.contains("empty table shell"))
        );

        let valid_table_md = tmp.path().join("valid_table.md");
        fs::write(
            &valid_table_md,
            "| Hang muc | Thanh tien |\n| --- | --- |\n| Server | 3000 |\n",
        )
        .unwrap();
        assert!(verify_files(&[valid_table_md.to_string_lossy().to_string()]).is_empty());
    }

    #[test]
    fn detects_docx_heading_in_table_cell_placeholders_and_dxf_dwg() {
        let trapped_body = "<w:tbl><w:tr><w:tc><w:p><w:pPr><w:pStyle w:val=\"Heading2\"/></w:pPr><w:r><w:t>2. Summary</w:t></w:r></w:p></w:tc></w:tr></w:tbl>";
        let trap_err = detect_docx_heading_in_table_cell(trapped_body);
        assert!(
            trap_err.is_some_and(|m| m.contains("<w:tc>")),
            "expected heading-in-table-cell trap error"
        );

        let clean_body = "<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cell Value</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p><w:pPr><w:pStyle w:val=\"Heading2\"/></w:pPr><w:r><w:t>2. Outside</w:t></w:r></w:p>";
        assert!(detect_docx_heading_in_table_cell(clean_body).is_none());

        assert!(detect_office_text_placeholder_issue("docx", "Giá: [Giá] VND").is_some());
        assert!(detect_office_text_placeholder_issue("docx", "Ngày lập: DD/MM/YYYY").is_some());
        assert!(detect_office_text_placeholder_issue("docx", "Trạng thái: chưa có dữ liệu công bố").is_some());
        assert!(detect_office_text_placeholder_issue("docx", "Khách hàng: ${CLIENT_NAME}").is_some());

        let tmp = TempDir::new().unwrap();
        let good_dxf = tmp.path().join("plan.dxf");
        fs::write(&good_dxf, "0\nSECTION\n2\nENTITIES\n0\nENDSEC\n0\nEOF\n").unwrap();
        assert!(verify_deliverable_file(&good_dxf).is_ok());

        let bad_dxf = tmp.path().join("bad.dxf");
        fs::write(&bad_dxf, "not a dxf file").unwrap();
        assert!(verify_deliverable_file(&bad_dxf).is_err());

        let good_dwg = tmp.path().join("plan.dwg");
        fs::write(&good_dwg, b"AC1032\x00\x00\x00\x00dummy_dwg_body").unwrap();
        assert!(verify_deliverable_file(&good_dwg).is_ok());

        let bad_dwg = tmp.path().join("bad.dwg");
        fs::write(&bad_dwg, b"NOT_DWG_HEADER").unwrap();
        assert!(verify_deliverable_file(&bad_dwg).is_err());
    }
}
