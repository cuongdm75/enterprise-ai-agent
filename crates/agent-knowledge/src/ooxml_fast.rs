//! Pure-Rust OOXML (`.docx`, `.xlsx`, `.pptx`) fast-path extractor for [`crate::CraftDocumentIngestor`].
//!
//! Uses only the existing `zip` crate and `std` to parse OOXML archives directly with
//! **zero external process spawns**, falling back to Craft CLIs only for legacy binary formats
//! (`.doc`, `.rtf`, `.odt`), `.pdf`, encrypted archives, or malformed/unparseable files.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use zip::ZipArchive;

use crate::chunker::{
    ChunkerConfig, DeckSlideData, StructuredChunk, chunk_deck_slides, chunk_grid_sheet_csv,
    chunk_markdown,
};
use crate::ingestor::DocumentSourceKind;

/// Maximum uncompressed bytes read from any single XML part inside an OOXML ZIP archive (16 MiB).
const MAX_OOXML_ENTRY_BYTES: u64 = 16 * 1024 * 1024;

/// Maximum total archive size accepted for pure-Rust fast-path extraction (64 MiB).
const MAX_OOXML_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Returns `true` if `path` and `kind` are eligible for pure-Rust OOXML fast-path extraction
/// (`.docx`, `.xlsx`, `.pptx` only — legacy `.doc`/`.rtf`/`.odt`, `.deckcraft`, and `.pdf`
/// always route to Craft CLIs).
pub fn is_ooxml_fast_path_eligible(path: &Path, kind: DocumentSourceKind) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match kind {
        DocumentSourceKind::Word => ext == "docx",
        DocumentSourceKind::Grid => ext == "xlsx",
        DocumentSourceKind::Deck => ext == "pptx",
        _ => false,
    }
}

/// Attempts pure-Rust extraction of structured chunks from a `.docx`, `.xlsx`, or `.pptx` file.
///
/// Returns `Some(chunks)` on valid OOXML extraction (0 subprocess spawns) or `None` if the file
/// is not eligible, too large, not a valid OOXML ZIP archive, or fails structural parsing
/// (signaling the caller to fall back to Craft CLI extraction).
pub fn try_extract_ooxml_chunks(
    path: &Path,
    kind: DocumentSourceKind,
    config: &ChunkerConfig,
) -> Option<Vec<StructuredChunk>> {
    if !is_ooxml_fast_path_eligible(path, kind) {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() == 0 || meta.len() > MAX_OOXML_FILE_BYTES {
        return None;
    }

    match kind {
        DocumentSourceKind::Word => extract_docx_fast(path, config),
        DocumentSourceKind::Grid => extract_xlsx_fast(path, config),
        DocumentSourceKind::Deck => extract_pptx_fast(path),
        _ => None,
    }
}

fn open_zip(path: &Path) -> Option<ZipArchive<File>> {
    let file = File::open(path).ok()?;
    ZipArchive::new(file).ok()
}

fn read_zip_utf8_bounded(archive: &mut ZipArchive<File>, entry_name: &str) -> Option<String> {
    let entry = archive.by_name(entry_name).ok()?;
    let cap = entry.size().min(MAX_OOXML_ENTRY_BYTES) as usize;
    let mut buf = Vec::with_capacity(cap.min(1024 * 1024));
    entry
        .take(MAX_OOXML_ENTRY_BYTES)
        .read_to_end(&mut buf)
        .ok()?;
    let text = String::from_utf8(buf).ok()?;
    Some(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
}

// ============================================================================
// 1. Minimal Zero-Dependency XML Scanner & Entity Decoder
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
enum XmlToken<'a> {
    Start {
        local_name: &'a str,
        attrs: &'a str,
        self_closing: bool,
    },
    End {
        local_name: &'a str,
    },
    Text(&'a str),
}

fn strip_ns(name: &str) -> &str {
    match name.rsplit_once(':') {
        Some((_, local)) => local,
        None => name,
    }
}

fn tokenize_xml(xml: &str) -> Vec<XmlToken<'_>> {
    let mut tokens = Vec::new();
    let bytes = xml.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        if bytes[i] == b'<' {
            // Comment <!-- ... -->
            if xml[i..].starts_with("<!--") {
                if let Some(end) = xml[i + 4..].find("-->") {
                    i += 4 + end + 3;
                    continue;
                } else {
                    break;
                }
            }
            // CDATA <![CDATA[ ... ]]>
            if xml[i..].starts_with("<![CDATA[") {
                if let Some(end) = xml[i + 9..].find("]]>") {
                    tokens.push(XmlToken::Text(&xml[i + 9..i + 9 + end]));
                    i += 9 + end + 3;
                    continue;
                } else {
                    break;
                }
            }
            // Processing instruction <? ... ?> or DOCTYPE <! ... >
            if xml[i..].starts_with("<?") || xml[i..].starts_with("<!") {
                if let Some(end) = xml[i + 2..].find('>') {
                    i += 2 + end + 1;
                    continue;
                } else {
                    break;
                }
            }

            let Some(rel_end) = xml[i + 1..].find('>') else {
                break;
            };
            let raw_tag = xml[i + 1..i + 1 + rel_end].trim();
            i += 1 + rel_end + 1;

            if raw_tag.is_empty() {
                continue;
            }
            if let Some(rest) = raw_tag.strip_prefix('/') {
                let name = rest.split_whitespace().next().unwrap_or("");
                if !name.is_empty() {
                    tokens.push(XmlToken::End {
                        local_name: strip_ns(name),
                    });
                }
            } else {
                let (inner, self_closing) = match raw_tag.strip_suffix('/') {
                    Some(stripped) => (stripped.trim_end(), true),
                    None => (raw_tag, false),
                };
                let split_at = inner
                    .find(|c: char| c.is_ascii_whitespace())
                    .unwrap_or(inner.len());
                let name = &inner[..split_at];
                let attrs = inner[split_at..].trim();
                if !name.is_empty() {
                    tokens.push(XmlToken::Start {
                        local_name: strip_ns(name),
                        attrs,
                        self_closing,
                    });
                }
            }
        } else {
            let start = i;
            while i < len && bytes[i] != b'<' {
                i += 1;
            }
            let slice = &xml[start..i];
            if !slice.is_empty() {
                tokens.push(XmlToken::Text(slice));
            }
        }
    }

    tokens
}

/// Extracts an XML attribute value by local name (e.g. `"val"` matches `w:val="Heading1"` or `val="Heading1"`).
fn get_attr(attrs: &str, target_local: &str) -> Option<String> {
    let bytes = attrs.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let name_start = i;
        while i < len && bytes[i] != b'=' && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let attr_name = &attrs[name_start..i];
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len || bytes[i] != b'=' {
            while i < len && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            continue;
        }
        i += 1; // skip '='
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        let quote = bytes[i];
        if quote != b'"' && quote != b'\'' {
            let val_start = i;
            while i < len && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if strip_ns(attr_name) == target_local {
                return Some(decode_xml_entities(&attrs[val_start..i]));
            }
            continue;
        }
        i += 1; // skip opening quote
        let val_start = i;
        while i < len && bytes[i] != quote {
            i += 1;
        }
        let raw_val = &attrs[val_start..i];
        if i < len {
            i += 1; // skip closing quote
        }
        if strip_ns(attr_name) == target_local {
            return Some(decode_xml_entities(raw_val));
        }
    }
    None
}

fn decode_xml_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let entity = &after[..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                num if num.starts_with("#x") || num.starts_with("#X") => {
                    u32::from_str_radix(&num[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                num if num.starts_with('#') => num[1..].parse::<u32>().ok().and_then(char::from_u32),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
            } else {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
            rest = &after[semi + 1..];
        } else {
            out.push('&');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

// ============================================================================
// 2. DOCX Pure-Rust Extractor (`word/document.xml` -> Markdown -> Chunks)
// ============================================================================

struct DocxTableFrame {
    rows: Vec<Vec<String>>,
    current_row: Vec<String>,
    current_cell_paras: Vec<String>,
}

impl DocxTableFrame {
    fn new() -> Self {
        Self {
            rows: Vec::new(),
            current_row: Vec::new(),
            current_cell_paras: Vec::new(),
        }
    }

    fn render_markdown(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let col_count = self.rows.iter().map(Vec::len).max().unwrap_or(0);
        if col_count == 0 {
            return lines;
        }
        for (r_idx, row) in self.rows.iter().enumerate() {
            let mut cells = row.clone();
            cells.resize(col_count, String::new());
            lines.push(format!("| {} |", cells.join(" | ")));
            if r_idx == 0 {
                let sep = vec!["---"; col_count].join(" | ");
                lines.push(format!("| {sep} |"));
            }
        }
        lines
    }
}

fn parse_docx_xml_to_markdown(xml: &str) -> Vec<String> {
    let tokens = tokenize_xml(xml);
    let mut md_lines: Vec<String> = Vec::new();

    let mut tbl_stack: Vec<DocxTableFrame> = Vec::new();
    let mut deferred_nested_tables: Vec<Vec<String>> = Vec::new();

    let mut p_depth: usize = 0;
    let mut p_stack: Vec<(String, Option<u8>)> = Vec::new();
    let mut in_t = false;
    let mut del_depth: usize = 0;

    for tok in tokens {
        match tok {
            XmlToken::Start {
                local_name,
                attrs,
                self_closing,
            } => match local_name {
                "del" => {
                    if !self_closing {
                        del_depth += 1;
                    }
                }
                "tbl" => {
                    if !self_closing {
                        tbl_stack.push(DocxTableFrame::new());
                    }
                }
                "tr" if !tbl_stack.is_empty() => {
                    if !self_closing
                        && let Some(frame) = tbl_stack.last_mut()
                    {
                        frame.current_row.clear();
                    }
                }
                "tc" if !tbl_stack.is_empty() => {
                    if !self_closing
                        && let Some(frame) = tbl_stack.last_mut()
                    {
                        frame.current_cell_paras.clear();
                    }
                }
                "p" => {
                    if !self_closing {
                        p_depth += 1;
                        p_stack.push((String::new(), None));
                    }
                }
                "pStyle" if p_depth > 0 => {
                    if let Some(val) = get_attr(attrs, "val")
                        && let Some(lvl) = parse_docx_heading_style(&val)
                        && let Some((_, h)) = p_stack.last_mut()
                    {
                        *h = Some(lvl);
                    }
                }
                "outlineLvl" if p_depth > 0 => {
                    if let Some(val) = get_attr(attrs, "val")
                        && let Ok(lvl) = val.parse::<u8>()
                        && lvl < 6
                        && let Some((_, h)) = p_stack.last_mut()
                        && h.is_none()
                    {
                        *h = Some(lvl + 1);
                    }
                }
                "t" if p_depth > 0 && del_depth == 0 => {
                    if !self_closing {
                        in_t = true;
                    }
                }
                "tab" if p_depth > 0 && del_depth == 0 => {
                    if let Some((buf, _)) = p_stack.last_mut() {
                        buf.push('\t');
                    }
                }
                "br" | "cr" if p_depth > 0 && del_depth == 0 => {
                    if let Some((buf, _)) = p_stack.last_mut() {
                        buf.push('\n');
                    }
                }
                _ => {}
            },
            XmlToken::End { local_name } => match local_name {
                "del" => {
                    del_depth = del_depth.saturating_sub(1);
                }
                "t" => {
                    in_t = false;
                }
                "p" if p_depth > 0 => {
                    p_depth = p_depth.saturating_sub(1);
                    if let Some((p_text, p_heading_level)) = p_stack.pop() {
                        let trimmed = p_text.trim();
                        if !trimmed.is_empty() {
                            if let Some(frame) = tbl_stack.last_mut() {
                                frame.current_cell_paras.push(trimmed.replace('\n', " "));
                            } else if let Some(lvl) = p_heading_level {
                                let hashes = "#".repeat((lvl as usize).clamp(1, 6));
                                md_lines.push(format!("{hashes} {trimmed}"));
                            } else {
                                md_lines.push(trimmed.to_string());
                            }
                        }
                    }
                }
                "tc" if !tbl_stack.is_empty() => {
                    if let Some(frame) = tbl_stack.last_mut() {
                        let joined = frame.current_cell_paras.join(" ").replace('|', "\\|");
                        frame.current_row.push(joined);
                        frame.current_cell_paras.clear();
                    }
                }
                "tr" if !tbl_stack.is_empty() => {
                    if let Some(frame) = tbl_stack.last_mut()
                        && !frame.current_row.is_empty()
                    {
                        let row = std::mem::take(&mut frame.current_row);
                        frame.rows.push(row);
                    }
                }
                "tbl" if !tbl_stack.is_empty() => {
                    if let Some(finished) = tbl_stack.pop() {
                        let rendered = finished.render_markdown();
                        if !rendered.is_empty() {
                            if let Some(parent) = tbl_stack.last_mut() {
                                // Preserve compact inline summary in parent cell AND emit full
                                // nested table cleanly after the outer table closes.
                                let summary = finished
                                    .rows
                                    .iter()
                                    .map(|r| r.join(" "))
                                    .collect::<Vec<_>>()
                                    .join("; ");
                                if !summary.trim().is_empty() {
                                    parent.current_cell_paras.push(summary);
                                }
                                deferred_nested_tables.push(rendered);
                            } else {
                                md_lines.push(rendered.join("\n"));
                                for nested in deferred_nested_tables.drain(..) {
                                    md_lines.push(nested.join("\n"));
                                }
                            }
                        }
                    }
                }
                _ => {}
            },
            XmlToken::Text(t) if in_t && del_depth == 0 => {
                if let Some((buf, _)) = p_stack.last_mut() {
                    buf.push_str(&decode_xml_entities(t));
                }
            }
            _ => {}
        }
    }

    // Flush any unclosed tables safely (defensive against malformed OOXML).
    while let Some(frame) = tbl_stack.pop() {
        let rendered = frame.render_markdown();
        if !rendered.is_empty() {
            md_lines.push(rendered.join("\n"));
        }
    }
    for nested in deferred_nested_tables {
        md_lines.push(nested.join("\n"));
    }

    md_lines
}

fn extract_docx_fast(path: &Path, config: &ChunkerConfig) -> Option<Vec<StructuredChunk>> {
    let mut archive = open_zip(path)?;
    let xml = read_zip_utf8_bounded(&mut archive, "word/document.xml")?;
    let mut md_lines = parse_docx_xml_to_markdown(&xml);

    // Collect header, footnote, and endnote XML parts deterministically.
    let mut header_parts: Vec<String> = Vec::new();
    let mut has_footnotes = false;
    let mut has_endnotes = false;
    for idx in 0..archive.len() {
        if let Ok(entry) = archive.by_index(idx) {
            let name = entry.name();
            if name.starts_with("word/header") && name.ends_with(".xml") {
                header_parts.push(name.to_string());
            } else if name == "word/footnotes.xml" {
                has_footnotes = true;
            } else if name == "word/endnotes.xml" {
                has_endnotes = true;
            }
        }
    }
    header_parts.sort();

    let mut header_lines: Vec<String> = Vec::new();
    for hp in header_parts {
        if let Some(hxml) = read_zip_utf8_bounded(&mut archive, &hp) {
            for line in parse_docx_xml_to_markdown(&hxml) {
                let t = line.trim();
                if !t.is_empty() && !header_lines.contains(&t.to_string()) {
                    header_lines.push(t.to_string());
                }
            }
        }
    }
    if !header_lines.is_empty() {
        md_lines.push("## Document Headers".to_string());
        md_lines.extend(header_lines);
    }

    if has_footnotes
        && let Some(fxml) = read_zip_utf8_bounded(&mut archive, "word/footnotes.xml")
    {
        let fn_lines: Vec<String> = parse_docx_xml_to_markdown(&fxml)
            .into_iter()
            .filter(|l| !l.trim().is_empty())
            .collect();
        if !fn_lines.is_empty() {
            md_lines.push("## Footnotes".to_string());
            md_lines.extend(fn_lines);
        }
    }

    if has_endnotes
        && let Some(exml) = read_zip_utf8_bounded(&mut archive, "word/endnotes.xml")
    {
        let en_lines: Vec<String> = parse_docx_xml_to_markdown(&exml)
            .into_iter()
            .filter(|l| !l.trim().is_empty())
            .collect();
        if !en_lines.is_empty() {
            md_lines.push("## Endnotes".to_string());
            md_lines.extend(en_lines);
        }
    }

    let markdown = md_lines.join("\n\n");
    Some(chunk_markdown(&markdown, config))
}

fn parse_docx_heading_style(style: &str) -> Option<u8> {
    let lower = style.trim().to_ascii_lowercase();
    if lower == "title" {
        return Some(1);
    }
    for prefix in ["heading", "tiêu đề", "tieu de", "heading "] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let digits: String = rest
                .trim()
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(lvl) = digits.parse::<u8>()
                && (1..=6).contains(&lvl)
            {
                return Some(lvl);
            }
        }
    }
    None
}

// ============================================================================
// 3. XLSX Pure-Rust Extractor (`xl/workbook.xml` + sheets -> CSV -> Chunks)
// ============================================================================

struct XlsxSheetMeta {
    name: String,
    rel_id: String,
    visible: bool,
}

fn format_calamine_cell(cell: &calamine::Data) -> String {
    match cell {
        calamine::Data::Empty | calamine::Data::Error(_) => String::new(),
        calamine::Data::Int(n) => n.to_string(),
        calamine::Data::Float(f) => {
            if f.is_finite() && f.fract() == 0.0 && f.abs() < 1e15 {
                format!("{:.0}", f)
            } else {
                f.to_string()
            }
        }
        calamine::Data::String(s) => s.trim().to_string(),
        calamine::Data::Bool(b) => {
            if *b {
                "TRUE".to_string()
            } else {
                "FALSE".to_string()
            }
        }
        calamine::Data::DateTime(dt) => {
            if let Some(ndt) = dt.as_datetime() {
                if ndt.time() == chrono::NaiveTime::MIN {
                    ndt.date().format("%Y-%m-%d").to_string()
                } else {
                    ndt.format("%Y-%m-%d %H:%M:%S").to_string()
                }
            } else {
                dt.as_f64().to_string()
            }
        }
        calamine::Data::DateTimeIso(s) | calamine::Data::DurationIso(s) => s.trim().to_string(),
    }
}

fn try_extract_xlsx_calamine(path: &Path, config: &ChunkerConfig) -> Option<Vec<StructuredChunk>> {
    use calamine::{Reader, SheetVisible, Xlsx, open_workbook};

    let mut workbook: Xlsx<_> = open_workbook(path).ok()?;
    let visible_sheets: Vec<String> = workbook
        .sheets_metadata()
        .iter()
        .filter(|s| s.visible == SheetVisible::Visible)
        .map(|s| s.name.clone())
        .collect();
    if visible_sheets.is_empty() {
        return Some(Vec::new());
    }

    let mut all_chunks: Vec<StructuredChunk> = Vec::new();
    for sheet_name in visible_sheets {
        let Ok(range) = workbook.worksheet_range(&sheet_name) else {
            continue;
        };
        let mut csv_lines: Vec<String> = Vec::new();
        for row in range.rows() {
            let formatted: Vec<String> = row.iter().map(format_calamine_cell).collect();
            if formatted.iter().any(|c| !c.trim().is_empty()) {
                let line = formatted
                    .iter()
                    .map(|c| escape_csv_cell(c))
                    .collect::<Vec<_>>()
                    .join(",");
                csv_lines.push(line);
            }
        }
        if csv_lines.is_empty() {
            continue;
        }
        let csv_text = csv_lines.join("\n");
        let mut sheet_chunks = chunk_grid_sheet_csv(&sheet_name, &csv_text, Some(1), config);
        for chunk in &mut sheet_chunks {
            chunk.chunk_index = all_chunks.len();
            all_chunks.push(chunk.clone());
        }
    }

    Some(all_chunks)
}

fn extract_xlsx_fast(path: &Path, config: &ChunkerConfig) -> Option<Vec<StructuredChunk>> {
    if let Some(chunks) = try_extract_xlsx_calamine(path, config)
        && !chunks.is_empty()
    {
        return Some(chunks);
    }
    extract_xlsx_xml_fallback(path, config)
}

fn extract_xlsx_xml_fallback(path: &Path, config: &ChunkerConfig) -> Option<Vec<StructuredChunk>> {
    let mut archive = open_zip(path)?;
    let wb_xml = read_zip_utf8_bounded(&mut archive, "xl/workbook.xml")?;
    let rels_xml = read_zip_utf8_bounded(&mut archive, "xl/_rels/workbook.xml.rels")?;

    let rel_targets = parse_rels_targets(&rels_xml);
    let sheets = parse_xlsx_workbook_sheets(&wb_xml);
    if sheets.is_empty() {
        return Some(Vec::new());
    }

    let shared_strings = read_zip_utf8_bounded(&mut archive, "xl/sharedStrings.xml")
        .map(|s| parse_xlsx_shared_strings(&s))
        .unwrap_or_default();

    let mut all_chunks: Vec<StructuredChunk> = Vec::new();

    for sheet in sheets.into_iter().filter(|s| s.visible) {
        let Some(target) = rel_targets.get(&sheet.rel_id) else {
            continue;
        };
        let entry_path = normalize_xlsx_target(target);
        let Some(sheet_xml) = read_zip_utf8_bounded(&mut archive, &entry_path) else {
            continue;
        };
        let (csv_text, freeze_row) = parse_xlsx_sheet_to_csv(&sheet_xml, &shared_strings);
        if csv_text.trim().is_empty() {
            continue;
        }
        let mut sheet_chunks =
            chunk_grid_sheet_csv(&sheet.name, &csv_text, freeze_row, config);
        for chunk in &mut sheet_chunks {
            chunk.chunk_index = all_chunks.len();
            all_chunks.push(chunk.clone());
        }
    }

    Some(all_chunks)
}

fn parse_rels_targets(rels_xml: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for tok in tokenize_xml(rels_xml) {
        if let XmlToken::Start {
            local_name: "Relationship",
            attrs,
            ..
        } = tok
            && let (Some(id), Some(target)) = (get_attr(attrs, "Id"), get_attr(attrs, "Target"))
        {
            map.insert(id, target);
        }
    }
    map
}

fn normalize_xlsx_target(target: &str) -> String {
    let cleaned = target.trim().trim_start_matches('/');
    if cleaned.starts_with("xl/") {
        cleaned.to_string()
    } else if let Some(rest) = cleaned.strip_prefix("../") {
        rest.to_string()
    } else {
        format!("xl/{cleaned}")
    }
}

fn parse_xlsx_workbook_sheets(wb_xml: &str) -> Vec<XlsxSheetMeta> {
    let mut out = Vec::new();
    for tok in tokenize_xml(wb_xml) {
        if let XmlToken::Start {
            local_name: "sheet",
            attrs,
            ..
        } = tok
            && let (Some(name), Some(rel_id)) = (get_attr(attrs, "name"), get_attr(attrs, "id"))
        {
            let state = get_attr(attrs, "state").unwrap_or_default();
            let visible = !matches!(
                state.to_ascii_lowercase().as_str(),
                "hidden" | "veryhidden"
            );
            out.push(XlsxSheetMeta {
                name,
                rel_id,
                visible,
            });
        }
    }
    out
}

fn parse_xlsx_shared_strings(ss_xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_si = false;
    let mut in_t = false;
    let mut current = String::new();

    for tok in tokenize_xml(ss_xml) {
        match tok {
            XmlToken::Start {
                local_name,
                self_closing,
                ..
            } => match local_name {
                "si" if !self_closing => {
                    in_si = true;
                    current.clear();
                }
                "t" if in_si && !self_closing => {
                    in_t = true;
                }
                _ => {}
            },
            XmlToken::End { local_name } => match local_name {
                "t" => in_t = false,
                "si" if in_si => {
                    in_si = false;
                    out.push(std::mem::take(&mut current));
                }
                _ => {}
            },
            XmlToken::Text(t) if in_t => {
                current.push_str(&decode_xml_entities(t));
            }
            _ => {}
        }
    }
    out
}

fn col_letters_to_index(cell_ref: &str) -> Option<usize> {
    let mut col: usize = 0;
    let mut has_letter = false;
    for b in cell_ref.bytes() {
        if b.is_ascii_alphabetic() {
            has_letter = true;
            col = col
                .checked_mul(26)?
                .checked_add((b.to_ascii_uppercase() - b'A') as usize + 1)?;
        } else {
            break;
        }
    }
    has_letter.then(|| col.saturating_sub(1))
}

fn escape_csv_cell(val: &str) -> String {
    if val.contains(',') || val.contains('"') || val.contains('\n') || val.contains('\r') {
        format!("\"{}\"", val.replace('"', "\"\""))
    } else {
        val.to_string()
    }
}

fn parse_xlsx_sheet_to_csv(sheet_xml: &str, shared_strings: &[String]) -> (String, Option<usize>) {
    let mut rows_out: Vec<Vec<String>> = Vec::new();
    let mut freeze_row: Option<usize> = None;

    let mut in_row = false;
    let mut row_cells: Vec<String> = Vec::new();
    let mut in_cell = false;
    let mut cell_type = String::new();
    let mut cell_col_idx: Option<usize> = None;
    let mut in_v = false;
    let mut in_is_t = false;
    let mut cell_buf = String::new();

    for tok in tokenize_xml(sheet_xml) {
        match tok {
            XmlToken::Start {
                local_name,
                attrs,
                self_closing,
            } => match local_name {
                "pane" => {
                    if let Some(y_split) = get_attr(attrs, "ySplit")
                        && let Ok(n) = y_split.parse::<f64>()
                        && n >= 1.0
                    {
                        freeze_row = Some(n as usize);
                    }
                }
                "row" if !self_closing => {
                    in_row = true;
                    row_cells.clear();
                }
                "c" if in_row && !self_closing => {
                    in_cell = true;
                    cell_type = get_attr(attrs, "t").unwrap_or_default();
                    cell_col_idx = get_attr(attrs, "r").and_then(|r| col_letters_to_index(&r));
                    cell_buf.clear();
                }
                "v" if in_cell && !self_closing => {
                    in_v = true;
                }
                "t" if in_cell && !self_closing => {
                    in_is_t = true;
                }
                _ => {}
            },
            XmlToken::End { local_name } => match local_name {
                "v" => in_v = false,
                "t" => in_is_t = false,
                "c" if in_cell => {
                    in_cell = false;
                    let resolved = if cell_type == "s" {
                        cell_buf
                            .trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|idx| shared_strings.get(idx))
                            .cloned()
                            .unwrap_or_default()
                    } else if cell_type == "b" {
                        if cell_buf.trim() == "1" {
                            "TRUE".to_string()
                        } else {
                            "FALSE".to_string()
                        }
                    } else {
                        cell_buf.trim().to_string()
                    };

                    if let Some(col_idx) = cell_col_idx {
                        if col_idx < 256 {
                            if row_cells.len() <= col_idx {
                                row_cells.resize(col_idx + 1, String::new());
                            }
                            row_cells[col_idx] = resolved;
                        }
                    } else if row_cells.len() < 256 {
                        row_cells.push(resolved);
                    }
                    cell_buf.clear();
                }
                "row" if in_row => {
                    in_row = false;
                    if row_cells.iter().any(|c| !c.trim().is_empty()) {
                        rows_out.push(std::mem::take(&mut row_cells));
                    }
                }
                _ => {}
            },
            XmlToken::Text(t) if in_v || in_is_t => {
                cell_buf.push_str(&decode_xml_entities(t));
            }
            _ => {}
        }
    }

    let csv_lines: Vec<String> = rows_out
        .into_iter()
        .map(|row| {
            row.iter()
                .map(|c| escape_csv_cell(c))
                .collect::<Vec<_>>()
                .join(",")
        })
        .collect();
    (csv_lines.join("\n"), freeze_row)
}

// ============================================================================
// 4. PPTX Pure-Rust Extractor (`ppt/slides/slideN.xml` -> `DeckSlideData` -> Chunks)
// ============================================================================

fn normalize_pptx_rel_target(base_dir: &str, target: &str) -> String {
    let cleaned = target.trim().replace('\\', "/");
    if let Some(abs) = cleaned.strip_prefix('/') {
        return abs.to_string();
    }
    let mut parts: Vec<&str> = base_dir
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    for seg in cleaned.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn find_linked_notes_target(rels_xml: &str) -> Option<String> {
    for tok in tokenize_xml(rels_xml) {
        if let XmlToken::Start {
            local_name: "Relationship",
            attrs,
            ..
        } = tok
        {
            let rel_type = get_attr(attrs, "Type").unwrap_or_default().to_ascii_lowercase();
            let target = get_attr(attrs, "Target").unwrap_or_default();
            if (rel_type.contains("notesslide") || target.to_ascii_lowercase().contains("notesslide"))
                && !target.trim().is_empty()
            {
                return Some(normalize_pptx_rel_target("ppt/slides", &target));
            }
        }
    }
    None
}

fn ordered_pptx_slide_entries(archive: &mut ZipArchive<File>) -> Vec<(usize, String)> {
    // 1. Prefer authoritative order from ppt/presentation.xml + ppt/_rels/presentation.xml.rels
    if let (Some(pres_xml), Some(pres_rels)) = (
        read_zip_utf8_bounded(archive, "ppt/presentation.xml"),
        read_zip_utf8_bounded(archive, "ppt/_rels/presentation.xml.rels"),
    ) {
        let rel_map = parse_rels_targets(&pres_rels);
        let mut ordered = Vec::new();
        for tok in tokenize_xml(&pres_xml) {
            if let XmlToken::Start {
                local_name: "sldId",
                attrs,
                ..
            } = tok
                && let Some(rid) = get_attr(attrs, "id")
                && let Some(target) = rel_map.get(&rid)
            {
                let entry_name = normalize_pptx_rel_target("ppt", target);
                let num = entry_name
                    .rsplit('/')
                    .next()
                    .and_then(|f| f.strip_prefix("slide"))
                    .and_then(|s| s.strip_suffix(".xml"))
                    .and_then(|n| n.parse::<usize>().ok())
                    .unwrap_or(ordered.len() + 1);
                ordered.push((num, entry_name));
            }
        }
        if !ordered.is_empty() {
            return ordered;
        }
    }

    // 2. Fallback: numeric sort over ppt/slides/slideN.xml
    let mut slide_entries: Vec<(usize, String)> = Vec::new();
    for idx in 0..archive.len() {
        if let Ok(entry) = archive.by_index(idx) {
            let name = entry.name().to_string();
            if let Some(rest) = name
                .strip_prefix("ppt/slides/slide")
                .and_then(|s| s.strip_suffix(".xml"))
                && let Ok(slide_num) = rest.parse::<usize>()
            {
                slide_entries.push((slide_num, name));
            }
        }
    }
    slide_entries.sort_by_key(|(num, _)| *num);
    slide_entries
}

fn extract_pptx_fast(path: &Path) -> Option<Vec<StructuredChunk>> {
    let mut archive = open_zip(path)?;
    // Validate required presentation root part exists.
    if archive.by_name("ppt/presentation.xml").is_err() {
        return None;
    }

    let slide_entries = ordered_pptx_slide_entries(&mut archive);
    if slide_entries.is_empty() {
        return Some(Vec::new());
    }

    let mut slides: Vec<DeckSlideData> = Vec::with_capacity(slide_entries.len());
    for (order_idx, (slide_num, entry_name)) in slide_entries.into_iter().enumerate() {
        let Some(slide_xml) = read_zip_utf8_bounded(&mut archive, &entry_name) else {
            continue;
        };
        let (title, body_texts, tables) = parse_pptx_slide_xml(&slide_xml);

        // Resolve exact linked notes slide via ppt/slides/_rels/<slide>.xml.rels first.
        let file_part = entry_name.rsplit('/').next().unwrap_or("slide1.xml");
        let rels_entry = format!("ppt/slides/_rels/{file_part}.rels");
        let notes_entry = read_zip_utf8_bounded(&mut archive, &rels_entry)
            .and_then(|rels_xml| find_linked_notes_target(&rels_xml))
            .unwrap_or_else(|| format!("ppt/notesSlides/notesSlide{slide_num}.xml"));

        let notes = read_zip_utf8_bounded(&mut archive, &notes_entry)
            .map(|xml| extract_pptx_notes_text(&xml))
            .unwrap_or_default();

        slides.push(DeckSlideData {
            index: order_idx,
            title,
            body_texts,
            tables,
            notes,
        });
    }

    Some(chunk_deck_slides(&slides))
}

struct PptxShapeFrame {
    is_title: bool,
    paras: Vec<String>,
}

struct PptxTableFrame {
    rows: Vec<Vec<String>>,
    current_row: Vec<String>,
    current_cell_paras: Vec<String>,
}

fn parse_pptx_slide_xml(xml: &str) -> (String, Vec<String>, Vec<Vec<Vec<String>>>) {
    let mut title = String::new();
    let mut body_texts: Vec<String> = Vec::new();
    let mut tables: Vec<Vec<Vec<String>>> = Vec::new();

    let mut sp_stack: Vec<PptxShapeFrame> = Vec::new();
    let mut tbl_stack: Vec<PptxTableFrame> = Vec::new();

    let mut p_depth: usize = 0;
    let mut p_buf = String::new();
    let mut in_t = false;

    for tok in tokenize_xml(xml) {
        match tok {
            XmlToken::Start {
                local_name,
                attrs,
                self_closing,
            } => match local_name {
                "sp" if !self_closing => {
                    sp_stack.push(PptxShapeFrame {
                        is_title: false,
                        paras: Vec::new(),
                    });
                }
                "ph" if !sp_stack.is_empty() => {
                    if let Some(ph_type) = get_attr(attrs, "type")
                        && matches!(
                            ph_type.to_ascii_lowercase().as_str(),
                            "title" | "ctrtitle"
                        )
                        && let Some(sp) = sp_stack.last_mut()
                    {
                        sp.is_title = true;
                    }
                }
                "tbl" if !self_closing => {
                    tbl_stack.push(PptxTableFrame {
                        rows: Vec::new(),
                        current_row: Vec::new(),
                        current_cell_paras: Vec::new(),
                    });
                }
                "tr" if !tbl_stack.is_empty() && !self_closing => {
                    if let Some(tbl) = tbl_stack.last_mut() {
                        tbl.current_row.clear();
                    }
                }
                "tc" if !tbl_stack.is_empty() && !self_closing => {
                    if let Some(tbl) = tbl_stack.last_mut() {
                        tbl.current_cell_paras.clear();
                    }
                }
                "p" if (!sp_stack.is_empty() || !tbl_stack.is_empty()) && !self_closing => {
                    p_depth += 1;
                    p_buf.clear();
                }
                "t" if p_depth > 0 && !self_closing => {
                    in_t = true;
                }
                "br" if p_depth > 0 => {
                    p_buf.push('\n');
                }
                _ => {}
            },
            XmlToken::End { local_name } => match local_name {
                "t" => in_t = false,
                "p" if p_depth > 0 => {
                    p_depth = p_depth.saturating_sub(1);
                    let trimmed = p_buf.trim();
                    if !trimmed.is_empty() {
                        if let Some(tbl) = tbl_stack.last_mut() {
                            tbl.current_cell_paras.push(trimmed.to_string());
                        } else if let Some(sp) = sp_stack.last_mut() {
                            sp.paras.push(trimmed.to_string());
                        }
                    }
                    p_buf.clear();
                }
                "sp" if !sp_stack.is_empty() => {
                    if let Some(sp) = sp_stack.pop() {
                        let joined = sp.paras.join("\n");
                        if !joined.trim().is_empty() {
                            if sp.is_title && title.is_empty() {
                                title = joined;
                            } else {
                                body_texts.push(joined);
                            }
                        }
                    }
                }
                "tc" if !tbl_stack.is_empty() => {
                    if let Some(tbl) = tbl_stack.last_mut() {
                        tbl.current_row.push(tbl.current_cell_paras.join(" "));
                        tbl.current_cell_paras.clear();
                    }
                }
                "tr" if !tbl_stack.is_empty() => {
                    if let Some(tbl) = tbl_stack.last_mut()
                        && !tbl.current_row.is_empty()
                    {
                        let row = std::mem::take(&mut tbl.current_row);
                        tbl.rows.push(row);
                    }
                }
                "tbl" if !tbl_stack.is_empty() => {
                    if let Some(tbl) = tbl_stack.pop()
                        && !tbl.rows.is_empty()
                    {
                        tables.push(tbl.rows);
                    }
                }
                _ => {}
            },
            XmlToken::Text(t) if in_t => {
                p_buf.push_str(&decode_xml_entities(t));
            }
            _ => {}
        }
    }

    if title.is_empty() && !body_texts.is_empty() {
        title = body_texts.remove(0);
    }

    (title, body_texts, tables)
}

fn extract_pptx_notes_text(xml: &str) -> String {
    let mut paras: Vec<String> = Vec::new();
    let mut in_p = false;
    let mut in_t = false;
    let mut buf = String::new();

    for tok in tokenize_xml(xml) {
        match tok {
            XmlToken::Start {
                local_name,
                self_closing,
                ..
            } => match local_name {
                "p" if !self_closing => {
                    in_p = true;
                    buf.clear();
                }
                "t" if in_p && !self_closing => {
                    in_t = true;
                }
                _ => {}
            },
            XmlToken::End { local_name } => match local_name {
                "t" => in_t = false,
                "p" if in_p => {
                    in_p = false;
                    let trimmed = buf.trim();
                    // Skip lone slide-number footer digits in notes slides
                    if !trimmed.is_empty() && !trimmed.chars().all(|c| c.is_ascii_digit()) {
                        paras.push(trimmed.to_string());
                    }
                    buf.clear();
                }
                _ => {}
            },
            XmlToken::Text(t) if in_t => {
                buf.push_str(&decode_xml_entities(t));
            }
            _ => {}
        }
    }

    paras.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::Arc;
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    use crate::KnowledgeStore;
    use crate::ingestor::{CraftDocumentIngestor, IngestOutcome, StaticCliLookup};

    fn write_zip(path: &Path, entries: &[(&str, &str)]) {
        let file = File::create(path).expect("create zip");
        let mut writer = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        for (name, body) in entries {
            writer.start_file(*name, opts).expect("start zip entry");
            writer.write_all(body.as_bytes()).expect("write zip entry");
        }
        writer.finish().expect("finish zip");
    }

    #[test]
    fn extracts_docx_xlsx_pptx_with_zero_process_spawns() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cfg = ChunkerConfig::default();

        // 1. DOCX
        let docx = tmp.path().join("policy.docx");
        write_zip(
            &docx,
            &[(
                "word/document.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Procurement Policy</w:t></w:r></w:p>
    <w:p><w:r><w:t>Orders above 50M VND require CFO sign-off &amp; audit trail.</w:t></w:r></w:p>
    <w:tbl>
      <w:tr><w:tc><w:p><w:r><w:t>Tier</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Limit</w:t></w:r></w:p></w:tc></w:tr>
      <w:tr><w:tc><w:p><w:r><w:t>CFO</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>50M VND</w:t></w:r></w:p></w:tc></w:tr>
    </w:tbl>
  </w:body>
</w:document>"#,
            )],
        );
        let docx_chunks =
            try_extract_ooxml_chunks(&docx, DocumentSourceKind::Word, &cfg).expect("docx fast");
        assert!(!docx_chunks.is_empty());
        assert!(docx_chunks
            .iter()
            .any(|c| c.content.contains("CFO sign-off & audit trail")));
        assert!(docx_chunks.iter().any(|c| c.content.contains("| Tier | Limit |")));

        // 2. XLSX (2 visible sheets + 1 hidden sheet)
        let xlsx = tmp.path().join("budget.xlsx");
        write_zip(
            &xlsx,
            &[
                (
                    "xl/workbook.xml",
                    r#"<?xml version="1.0"?>
<workbook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets>
    <sheet name="Q1" sheetId="1" r:id="rId1"/>
    <sheet name="HiddenCalc" sheetId="2" state="hidden" r:id="rId2"/>
  </sheets>
</workbook>"#,
                ),
                (
                    "xl/_rels/workbook.xml.rels",
                    r#"<?xml version="1.0"?>
<Relationships>
  <Relationship Id="rId1" Target="worksheets/sheet1.xml"/>
  <Relationship Id="rId2" Target="worksheets/sheet2.xml"/>
</Relationships>"#,
                ),
                (
                    "xl/sharedStrings.xml",
                    r#"<?xml version="1.0"?>
<sst><si><t>Dept</t></si><si><t>Budget</t></si><si><t>Engineering</t></si></sst>"#,
                ),
                (
                    "xl/worksheets/sheet1.xml",
                    r#"<?xml version="1.0"?>
<worksheet><sheetData>
  <row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row>
  <row r="2"><c r="A2" t="s"><v>2</v></c><c r="B2"><v>120000</v></c></row>
</sheetData></worksheet>"#,
                ),
                (
                    "xl/worksheets/sheet2.xml",
                    r#"<?xml version="1.0"?>
<worksheet><sheetData>
  <row r="1"><c r="A1" t="inlineStr"><is><t>SECRET</t></is></c></row>
</sheetData></worksheet>"#,
                ),
            ],
        );
        let xlsx_chunks =
            try_extract_ooxml_chunks(&xlsx, DocumentSourceKind::Grid, &cfg).expect("xlsx fast");
        assert!(!xlsx_chunks.is_empty());
        assert!(xlsx_chunks.iter().any(|c| c.content.contains("Engineering")));
        assert!(xlsx_chunks.iter().any(|c| c.content.contains("120000")));
        assert!(!xlsx_chunks.iter().any(|c| c.content.contains("SECRET")));

        // 3. PPTX
        let pptx = tmp.path().join("deck.pptx");
        write_zip(
            &pptx,
            &[
                ("ppt/presentation.xml", r#"<p:presentation/>"#),
                (
                    "ppt/slides/slide1.xml",
                    r#"<?xml version="1.0"?>
<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <p:cSld><p:spTree>
    <p:sp><p:nvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>Q4 Revenue Review</a:t></a:r></a:p></p:txBody></p:sp>
    <p:sp><p:nvSpPr><p:nvPr/></p:nvSpPr><p:txBody><a:p><a:r><a:t>ARR grew 42% YoY</a:t></a:r></a:p></p:txBody></p:sp>
  </p:spTree></p:cSld>
</p:sld>"#,
                ),
                (
                    "ppt/notesSlides/notesSlide1.xml",
                    r#"<p:notes><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>Mention APAC expansion</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:notes>"#,
                ),
            ],
        );
        let pptx_chunks =
            try_extract_ooxml_chunks(&pptx, DocumentSourceKind::Deck, &cfg).expect("pptx fast");
        assert!(!pptx_chunks.is_empty());
        assert!(pptx_chunks.iter().any(|c| c.content.contains("Q4 Revenue Review")));
        assert!(pptx_chunks.iter().any(|c| c.content.contains("ARR grew 42% YoY")));
        assert!(pptx_chunks
            .iter()
            .any(|c| c.content.contains("Mention APAC expansion")));
    }

    #[tokio::test]
    async fn ingestor_indexes_real_ooxml_with_zero_cli_spawns() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let kb = KnowledgeStore::open(&tmp.path().join("kb.db")).expect("open kb");
        // Point `word` to a nonexistent binary — if ingest_file attempted to spawn a CLI
        // process it would fail; succeeding proves 0 CLI processes were spawned!
        let lookup = StaticCliLookup::new()
            .with_cli("word", tmp.path().join("nonexistent-wordcraft-cli.exe"));
        let ingestor = CraftDocumentIngestor::with_local_embedder(kb, Arc::new(lookup));

        let docx = tmp.path().join("sop.docx");
        write_zip(
            &docx,
            &[(
                "word/document.xml",
                r#"<w:document><w:body><w:p><w:r><w:t>Zero-spawn pure-Rust OOXML ingestion works.</w:t></w:r></w:p></w:body></w:document>"#,
            )],
        );

        let outcome = ingestor
            .ingest_file("default", &docx, "SOP")
            .await
            .expect("ingest_file");
        match outcome {
            IngestOutcome::Indexed { total_chunks, .. } => assert!(total_chunks >= 1),
            other => panic!("expected Indexed via pure-Rust OOXML fast-path, got {other:?}"),
        }
    }
}
