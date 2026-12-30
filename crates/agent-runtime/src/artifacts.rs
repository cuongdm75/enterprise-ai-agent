use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use agent_storage::normalize_absolute_path;
use agent_types::{Job, SnapshotRecord, SwarmAgentNode};
use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::{DateTime, Utc};
use flate2::read::DeflateDecoder;
use serde::{Deserialize, Serialize};

use crate::runtime::PreviewImageDto;

const MAX_TEXT_PREVIEW_BYTES: usize = 64 * 1024;
const TEXT_PREVIEW_READ_CAP: u64 = MAX_TEXT_PREVIEW_BYTES as u64 + 4096;
const MAX_IMAGE_PREVIEW_BYTES: usize = 4 * 1024 * 1024;
const MAX_TABLE_ROWS: usize = 120;
const MAX_TABLE_COLS: usize = 24;
const MAX_ZIP_ENTRY_BYTES: usize = 8 * 1024 * 1024;
const MAX_BINARY_PREVIEW_BYTES: u64 = (MAX_ZIP_ENTRY_BYTES * 2) as u64;
/// Maximum number of workspace files scanned when assembling artifact lists.
pub const MAX_WORKSPACE_SCAN_FILES: usize = 500;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactDto {
    pub id: String,
    pub name: String,
    pub file_path: String,
    pub extension: String,
    pub kind: String,
    pub app_label: String,
    pub size_bytes: u64,
    pub modified_at: DateTime<Utc>,
    pub exists: bool,
    pub preview_image_url: Option<String>,
    pub job_id: Option<String>,
    pub producer: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactPreviewDto {
    pub artifact: ArtifactDto,
    pub preview_kind: String,
    pub text_content: Option<String>,
    pub table_rows: Option<Vec<Vec<String>>>,
    pub image_data_url: Option<String>,
    pub summary_note: Option<String>,
    pub truncated: bool,
}

/// Classify a file path into `(extension, kind, app_label, mcp_server_opt)`.
pub fn classify_artifact(path: &Path) -> (String, &'static str, &'static str, Option<&'static str>) {
    let lower_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if lower_name.ends_with(".dwg.txt") {
        return ("dwg.txt".to_string(), "cad", "CADCraft", Some("cad"));
    }
    if lower_name.ends_with(".model.txt") {
        return ("model.txt".to_string(), "cad", "SolidCraft", Some("solid"));
    }
    if lower_name.ends_with(".pdf.txt") {
        return ("pdf.txt".to_string(), "pdf", "PdfCraft", Some("pdf"));
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    match ext.as_str() {
        "docx" | "doc" | "odt" | "rtf" => (ext, "document", "WordCraft", Some("word")),
        "xlsx" | "xls" | "ods" | "csv" | "tsv" => (ext, "spreadsheet", "GridCraft", Some("grid")),
        "pptx" | "ppt" | "odp" => (ext, "presentation", "DeckCraft", Some("deck")),
        "pdf" => (ext, "pdf", "PdfCraft", Some("pdf")),
        "dwg" | "dxf" => (ext, "cad", "CADCraft", Some("cad")),
        "step" | "stp" | "stl" => (ext, "cad", "SolidCraft", Some("solid")),
        "svg" => (ext, "vector", "VectorCraft", Some("vector")),
        "png" | "jpg" | "jpeg" | "webp" | "gif" => (ext, "image", "PhotoCraft", Some("photo")),
        "mp4" | "mov" | "mkv" | "webm" | "avi" | "m4v" | "fcproj" | "fcgt" => {
            (ext, "video", "FilmCraft", Some("film"))
        }
        "srt" | "vtt" => (ext, "subtitle", "FilmCraft", Some("film")),
        "ecproj" | "ecprojx" | "ectemplate" | "aep" | "aepx" | "lottie" => {
            (ext, "vfx", "EffectCraft", Some("effect"))
        }
        "fig" | "figcraft" => (ext, "design", "FigCraft", Some("fig")),
        "md" | "markdown" => (ext, "markdown", "WordCraft", Some("word")),
        "txt" | "json" | "toml" | "yaml" | "yml" | "xml" | "html" | "css" | "js" | "ts"
        | "rs" | "py" => (ext, "text", "Tài liệu", None),
        _ => (ext, "file", "Tệp hệ thống", None),
    }
}

fn canonical_dedup_key(path: &Path) -> String {
    let normalized = normalize_absolute_path(path).unwrap_or_else(|_| path.to_path_buf());
    let s = normalized.to_string_lossy().to_string();
    #[cfg(windows)]
    {
        s.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        s
    }
}

fn is_hidden_or_internal(path: &Path) -> bool {
    path.file_name()
        .and_then(|s| s.to_str())
        .map(|name| name.starts_with('.'))
        .unwrap_or(false)
}

fn scan_workspace_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 4 || !dir.is_dir() || out.len() >= MAX_WORKSPACE_SCAN_FILES {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_WORKSPACE_SCAN_FILES {
            break;
        }
        let p = entry.path();
        if is_hidden_or_internal(&p) {
            continue;
        }
        if p.is_file() {
            out.push(p);
        } else if p.is_dir() && depth < 4 {
            scan_workspace_files(&p, depth + 1, out);
        }
    }
}

fn find_sibling_preview_png(file_path: &Path) -> Option<PathBuf> {
    let parent = file_path.parent()?;
    let previews_dir = parent.join(".previews");
    if !previews_dir.is_dir() {
        return None;
    }
    let file_name = file_path.file_name().and_then(|s| s.to_str())?;
    let candidate1 = previews_dir.join(format!("{file_name}.png"));
    if candidate1.is_file() {
        return Some(candidate1);
    }
    if let Some(stem) = file_path.file_stem().and_then(|s| s.to_str()) {
        let candidate2 = previews_dir.join(format!("{stem}.png"));
        if candidate2.is_file() {
            return Some(candidate2);
        }
    }
    None
}

fn encode_png_data_url(png_path: &Path) -> Option<String> {
    encode_image_data_url(png_path, "png")
}

fn image_mime_for_extension(ext: &str) -> Option<&'static str> {
    match ext.trim().to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        "svg" => Some("image/svg+xml"),
        _ => None,
    }
}

fn encode_image_data_url(img_path: &Path, extension: &str) -> Option<String> {
    let mime = image_mime_for_extension(extension)?;
    let meta = fs::metadata(img_path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() as usize > MAX_IMAGE_PREVIEW_BYTES {
        return None;
    }
    let bytes = fs::read(img_path).ok()?;
    Some(format!("data:{mime};base64,{}", BASE64.encode(bytes)))
}

fn stable_artifact_id(file_path: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in file_path.as_bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("art-{hash:016x}")
}

fn build_artifact_dto(
    path: &Path,
    job_id: Option<&str>,
    producer: Option<String>,
) -> ArtifactDto {
    let norm = normalize_absolute_path(path).unwrap_or_else(|_| path.to_path_buf());
    let file_path = norm.to_string_lossy().to_string();
    let name = norm
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&file_path)
        .to_string();
    let (extension, kind, app_label, _) = classify_artifact(&norm);

    let meta = fs::metadata(&norm).ok();
    let exists = meta.as_ref().map(|m| m.is_file()).unwrap_or(false);
    let size_bytes = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let modified_at = meta
        .and_then(|m| m.modified().ok())
        .map(DateTime::<Utc>::from)
        .unwrap_or_else(Utc::now);

    let id = stable_artifact_id(&file_path);

    ArtifactDto {
        id,
        name,
        file_path,
        extension,
        kind: kind.to_string(),
        app_label: app_label.to_string(),
        size_bytes,
        modified_at,
        exists,
        preview_image_url: None,
        job_id: job_id.map(str::to_string),
        producer,
    }
}

/// Collect unified, deduplicated artifacts produced by a Job (Swarm agents, snapshots, and workspace files).
pub fn collect_job_artifacts(
    job: &Job,
    snapshots: &[SnapshotRecord],
    _previews: &[PreviewImageDto],
    swarm_agents: &[SwarmAgentNode],
) -> Vec<ArtifactDto> {
    let mut ordered_paths: Vec<(String, PathBuf, Option<String>)> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();

    let mut push_candidate = |p: PathBuf, producer: Option<String>| {
        if !p.is_file() {
            return;
        }
        if p.components().any(|c| c.as_os_str() == ".previews") {
            return;
        }
        let key = canonical_dedup_key(&p);
        if let Some(&idx) = seen.get(&key) {
            if ordered_paths[idx].2.is_none() && producer.is_some() {
                ordered_paths[idx].2 = producer;
            }
            return;
        }
        seen.insert(key.clone(), ordered_paths.len());
        ordered_paths.push((key, p, producer));
    };

    for agent in swarm_agents {
        for art in &agent.artifacts {
            push_candidate(PathBuf::from(art), Some(agent.name.clone()));
        }
    }

    for snap in snapshots {
        push_candidate(PathBuf::from(&snap.file_path), None);
    }

    let mut ws_files = Vec::new();
    scan_workspace_files(Path::new(&job.workspace), 0, &mut ws_files);
    for p in ws_files {
        push_candidate(p, None);
    }

    let mut out: Vec<ArtifactDto> = ordered_paths
        .into_iter()
        .map(|(_, p, prod)| build_artifact_dto(&p, Some(&job.id), prod))
        .collect();

    out.sort_by(|a, b| {
        b.modified_at
            .cmp(&a.modified_at)
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

fn truncate_utf8(input: &str, max_bytes: usize) -> (String, bool) {
    if input.len() <= max_bytes {
        return (input.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    (input[..end].to_string(), true)
}

fn parse_delimited_table(text: &str, delimiter: char) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut current_row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == delimiter {
            if current_row.len() < MAX_TABLE_COLS {
                current_row.push(field.trim().to_string());
            }
            field.clear();
        } else if ch == '\n' || ch == '\r' {
            if ch == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            if current_row.len() < MAX_TABLE_COLS {
                current_row.push(field.trim().to_string());
            }
            field.clear();
            if !current_row.is_empty() && !(current_row.len() == 1 && current_row[0].is_empty()) {
                rows.push(std::mem::take(&mut current_row));
                if rows.len() >= MAX_TABLE_ROWS {
                    return rows;
                }
            } else {
                current_row.clear();
            }
        } else {
            field.push(ch);
        }
    }

    if !field.is_empty() || !current_row.is_empty() {
        if current_row.len() < MAX_TABLE_COLS {
            current_row.push(field.trim().to_string());
        }
        if !current_row.is_empty() {
            rows.push(current_row);
        }
    }

    rows
}

fn read_u16_le(buf: &[u8], offset: usize) -> Option<u16> {
    let slice = buf.get(offset..offset + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(buf: &[u8], offset: usize) -> Option<u32> {
    let slice = buf.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

struct ZipEntryMeta {
    method: u16,
    compressed_size: usize,
    uncompressed_size: usize,
    local_header_offset: usize,
}

fn parse_zip_central_directory(bytes: &[u8]) -> Option<HashMap<String, ZipEntryMeta>> {
    if bytes.len() < 22 {
        return None;
    }
    let min_offset = bytes.len().saturating_sub(22 + 65_535);
    let mut eocd_pos = None;
    let mut i = bytes.len() - 22;
    loop {
        if bytes.get(i..i + 4) == Some(&[0x50, 0x4b, 0x05, 0x06]) {
            eocd_pos = Some(i);
            break;
        }
        if i <= min_offset {
            break;
        }
        i -= 1;
    }
    let eocd = eocd_pos?;
    let cd_size = read_u32_le(bytes, eocd + 12)? as usize;
    let cd_offset = read_u32_le(bytes, eocd + 16)? as usize;
    let cd_end = cd_offset.checked_add(cd_size)?.min(bytes.len());

    let mut entries = HashMap::new();
    let mut pos = cd_offset;
    while pos + 46 <= cd_end {
        if bytes.get(pos..pos + 4) != Some(&[0x50, 0x4b, 0x01, 0x02]) {
            break;
        }
        let method = read_u16_le(bytes, pos + 10)?;
        let compressed_size = read_u32_le(bytes, pos + 20)? as usize;
        let uncompressed_size = read_u32_le(bytes, pos + 24)? as usize;
        let name_len = read_u16_le(bytes, pos + 28)? as usize;
        let extra_len = read_u16_le(bytes, pos + 30)? as usize;
        let comment_len = read_u16_le(bytes, pos + 32)? as usize;
        let local_header_offset = read_u32_le(bytes, pos + 42)? as usize;

        let name_start = pos + 46;
        let name_end = name_start.checked_add(name_len)?;
        let name_bytes = bytes.get(name_start..name_end)?;
        let name = String::from_utf8_lossy(name_bytes).to_string();

        entries.insert(
            name,
            ZipEntryMeta {
                method,
                compressed_size,
                uncompressed_size,
                local_header_offset,
            },
        );

        pos = name_end + extra_len + comment_len;
    }
    Some(entries)
}

fn read_zip_entry_bytes(
    bytes: &[u8],
    entries: &HashMap<String, ZipEntryMeta>,
    entry_name: &str,
) -> Option<Vec<u8>> {
    let meta = entries.get(entry_name)?;
    if meta.uncompressed_size > MAX_ZIP_ENTRY_BYTES {
        return None;
    }
    let lh = meta.local_header_offset;
    if bytes.get(lh..lh + 4) != Some(&[0x50, 0x4b, 0x03, 0x04]) {
        return None;
    }
    let name_len = read_u16_le(bytes, lh + 26)? as usize;
    let extra_len = read_u16_le(bytes, lh + 28)? as usize;
    let data_start = lh + 30 + name_len + extra_len;
    let data_end = data_start.checked_add(meta.compressed_size)?;
    let comp = bytes.get(data_start..data_end)?;

    match meta.method {
        0 => Some(comp.to_vec()),
        8 => {
            let decoder = DeflateDecoder::new(comp);
            let mut out = Vec::with_capacity(meta.uncompressed_size.min(MAX_ZIP_ENTRY_BYTES));
            decoder
                .take(MAX_ZIP_ENTRY_BYTES as u64)
                .read_to_end(&mut out)
                .ok()?;
            Some(out)
        }
        _ => None,
    }
}

fn decode_xml_entities(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn extract_docx_text(xml: &str) -> String {
    let prepared = xml
        .replace("</w:p>", "\n")
        .replace("</w:tr>", "\n")
        .replace("</w:tc>", " | ")
        .replace("<w:br/>", "\n")
        .replace("<w:br />", "\n")
        .replace("<w:tab/>", "\t");
    let text = strip_xml_tags(&prepared);
    collapse_blank_lines(&decode_xml_entities(&text))
}

fn extract_generic_xml_text(xml: &str) -> String {
    let prepared = xml
        .replace("</a:p>", "\n")
        .replace("</p>", "\n")
        .replace("<a:br/>", "\n");
    let text = strip_xml_tags(&prepared);
    collapse_blank_lines(&decode_xml_entities(&text))
}

fn strip_xml_tags(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len() / 2);
    let mut in_tag = false;
    for ch in xml.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn collapse_blank_lines(input: &str) -> String {
    let mut lines = Vec::new();
    let mut prev_empty = false;
    for line in input.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !prev_empty && !lines.is_empty() {
                lines.push(String::new());
            }
            prev_empty = true;
        } else {
            lines.push(trimmed.to_string());
            prev_empty = false;
        }
    }
    lines.join("\n")
}

fn extract_tag_inner<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut results = Vec::new();
    let mut cursor = 0usize;
    while let Some(rel_start) = xml[cursor..].find(&open) {
        let start = cursor + rel_start;
        let boundary = xml.as_bytes().get(start + open.len()).copied();
        if !matches!(
            boundary,
            Some(b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r')
        ) {
            cursor = start + open.len();
            continue;
        }
        let Some(rel_gt) = xml[start..].find('>') else {
            break;
        };
        let content_start = start + rel_gt + 1;
        // Self-closing tag check
        if xml[start..content_start].ends_with("/>") {
            cursor = content_start;
            continue;
        }
        let Some(rel_end) = xml[content_start..].find(&close) else {
            break;
        };
        let content_end = content_start + rel_end;
        results.push(&xml[content_start..content_end]);
        cursor = content_end + close.len();
    }
    results
}

fn strip_tag_block(xml: &str, tag: &str) -> String {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    if !xml.contains(&open) {
        return xml.to_string();
    }
    let mut out = String::with_capacity(xml.len());
    let mut cursor = 0usize;
    while let Some(rel_start) = xml[cursor..].find(&open) {
        let start = cursor + rel_start;
        let boundary = xml.as_bytes().get(start + open.len()).copied();
        if !matches!(
            boundary,
            Some(b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r')
        ) {
            out.push_str(&xml[cursor..start + open.len()]);
            cursor = start + open.len();
            continue;
        }
        out.push_str(&xml[cursor..start]);
        let Some(rel_gt) = xml[start..].find('>') else {
            cursor = xml.len();
            break;
        };
        let content_start = start + rel_gt + 1;
        if xml[start..content_start].ends_with("/>") {
            cursor = content_start;
            continue;
        }
        if let Some(rel_end) = xml[content_start..].find(&close) {
            cursor = content_start + rel_end + close.len();
        } else {
            cursor = xml.len();
            break;
        }
    }
    if cursor < xml.len() {
        out.push_str(&xml[cursor..]);
    }
    out
}

fn parse_xlsx_shared_strings(xml: &str) -> Vec<String> {
    extract_tag_inner(xml, "si")
        .into_iter()
        .map(|si| {
            let clean_si = strip_tag_block(si, "rPh");
            let text = strip_xml_tags(&clean_si);
            decode_xml_entities(text.trim())
        })
        .collect()
}

fn col_letters_to_index(cell_ref: &str) -> Option<usize> {
    let mut idx = 0usize;
    let mut has_alpha = false;
    for ch in cell_ref.chars() {
        if ch.is_ascii_alphabetic() {
            has_alpha = true;
            let val = (ch.to_ascii_uppercase() as u8 - b'A') as usize + 1;
            idx = idx * 26 + val;
        } else {
            break;
        }
    }
    if has_alpha && idx > 0 {
        Some(idx - 1)
    } else {
        None
    }
}

fn parse_xlsx_sheet_rows(xml: &str, shared_strings: &[String]) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    for row_xml in extract_tag_inner(xml, "row") {
        let mut cells: BTreeMap<usize, String> = BTreeMap::new();
        let mut fallback_col = 0usize;
        let mut cursor = 0usize;
        while let Some(rel_c) = row_xml[cursor..].find("<c") {
            let c_start = cursor + rel_c;
            let boundary = row_xml.as_bytes().get(c_start + 2).copied();
            if !matches!(
                boundary,
                Some(b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r')
            ) {
                cursor = c_start + 2;
                continue;
            }
            let Some(rel_gt) = row_xml[c_start..].find('>') else {
                break;
            };
            let header = &row_xml[c_start..c_start + rel_gt + 1];
            let body_start = c_start + rel_gt + 1;
            let (c_body, next_cursor) = if header.ends_with("/>") {
                ("", body_start)
            } else if let Some(rel_end) = row_xml[body_start..].find("</c>") {
                (&row_xml[body_start..body_start + rel_end], body_start + rel_end + 4)
            } else {
                ("", body_start)
            };
            cursor = next_cursor;

            let col_idx = header
                .split("r=\"")
                .nth(1)
                .and_then(|s| s.split('"').next())
                .and_then(col_letters_to_index)
                .unwrap_or(fallback_col);
            fallback_col = col_idx + 1;

            let cell_type = header
                .split("t=\"")
                .nth(1)
                .and_then(|s| s.split('"').next())
                .unwrap_or("");

            let val = if cell_type == "inlineStr" {
                decode_xml_entities(strip_xml_tags(c_body).trim())
            } else if let Some(v_inner) = extract_tag_inner(c_body, "v").first() {
                if cell_type == "s" {
                    v_inner
                        .trim()
                        .parse::<usize>()
                        .ok()
                        .and_then(|i| shared_strings.get(i).cloned())
                        .unwrap_or_default()
                } else {
                    decode_xml_entities(v_inner.trim())
                }
            } else {
                String::new()
            };

            if col_idx < MAX_TABLE_COLS {
                cells.insert(col_idx, val);
            }
        }
        if !cells.is_empty() {
            let max_col = *cells.keys().max().unwrap_or(&0);
            let mut row_vec = vec![String::new(); (max_col + 1).min(MAX_TABLE_COLS)];
            for (c, v) in cells {
                if c < row_vec.len() {
                    row_vec[c] = v;
                }
            }
            rows.push(row_vec);
            if rows.len() >= MAX_TABLE_ROWS {
                break;
            }
        }
    }
    rows
}

fn preview_ooxml_or_fallback(
    bytes: &[u8],
    ext: &str,
    artifact: ArtifactDto,
    sibling_png_url: Option<String>,
) -> ArtifactPreviewDto {
    if bytes.starts_with(b"PK")
        && let Some(entries) = parse_zip_central_directory(bytes)
    {
        match ext {
            "docx" => {
                if let Some(doc_xml) = read_zip_entry_bytes(bytes, &entries, "word/document.xml") {
                    let xml_str = String::from_utf8_lossy(&doc_xml);
                    let extracted = extract_docx_text(&xml_str);
                    let (text, truncated) = truncate_utf8(&extracted, MAX_TEXT_PREVIEW_BYTES);
                    return ArtifactPreviewDto {
                        artifact,
                        preview_kind: "ooxml_text".to_string(),
                        text_content: Some(text),
                        table_rows: None,
                        image_data_url: sibling_png_url,
                        summary_note: Some(
                            "Nội dung trích xuất trực tiếp từ Word (.docx / word/document.xml)."
                                .to_string(),
                        ),
                        truncated,
                    };
                }
            }
            "xlsx" => {
                let shared = read_zip_entry_bytes(bytes, &entries, "xl/sharedStrings.xml")
                    .map(|b| parse_xlsx_shared_strings(&String::from_utf8_lossy(&b)))
                    .unwrap_or_default();
                let mut sheet_entries: Vec<(usize, String)> = entries
                    .keys()
                    .filter(|k| k.starts_with("xl/worksheets/sheet") && k.ends_with(".xml"))
                    .map(|k| {
                        let num = k
                            .strip_prefix("xl/worksheets/sheet")
                            .and_then(|s| s.strip_suffix(".xml"))
                            .and_then(|s| s.parse::<usize>().ok())
                            .unwrap_or(usize::MAX);
                        (num, k.clone())
                    })
                    .collect();
                sheet_entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                if let Some((_, first_sheet)) = sheet_entries.first()
                    && let Some(sheet_bytes) = read_zip_entry_bytes(bytes, &entries, first_sheet)
                {
                    let rows =
                        parse_xlsx_sheet_rows(&String::from_utf8_lossy(&sheet_bytes), &shared);
                    if !rows.is_empty() {
                        return ArtifactPreviewDto {
                            artifact,
                            preview_kind: "table".to_string(),
                            text_content: None,
                            table_rows: Some(rows),
                            image_data_url: sibling_png_url,
                            summary_note: Some(format!(
                                "Dữ liệu bảng tính trích xuất từ {first_sheet} ({} sheet).",
                                sheet_entries.len()
                            )),
                            truncated: false,
                        };
                    }
                }
            }
            "pptx" => {
                let mut slide_entries: Vec<(usize, String)> = entries
                    .keys()
                    .filter_map(|k| {
                        let num_str = k
                            .strip_prefix("ppt/slides/slide")?
                            .strip_suffix(".xml")?;
                        let num = num_str.parse::<usize>().ok()?;
                        Some((num, k.clone()))
                    })
                    .collect();
                slide_entries.sort_by_key(|(n, _)| *n);
                if !slide_entries.is_empty() {
                    let mut out = String::new();
                    for (num, key) in &slide_entries {
                        if let Some(slide_bytes) = read_zip_entry_bytes(bytes, &entries, key) {
                            let txt =
                                extract_generic_xml_text(&String::from_utf8_lossy(&slide_bytes));
                            if !txt.trim().is_empty() {
                                out.push_str(&format!("## Slide {num}\n{txt}\n\n"));
                            }
                        }
                    }
                    let (text, truncated) = truncate_utf8(out.trim(), MAX_TEXT_PREVIEW_BYTES);
                    return ArtifactPreviewDto {
                        artifact,
                        preview_kind: "ooxml_text".to_string(),
                        text_content: Some(text),
                        table_rows: None,
                        image_data_url: sibling_png_url,
                        summary_note: Some(format!(
                            "Nội dung trích xuất từ {} slide trong tệp PowerPoint (.pptx).",
                            slide_entries.len()
                        )),
                        truncated,
                    };
                }
            }
            _ => {}
        }
    }

    // Fallback when file is plain UTF-8 text/markdown saved with Office extension or unreadable ZIP.
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        let (text, truncated) = truncate_utf8(utf8, MAX_TEXT_PREVIEW_BYTES);
        return ArtifactPreviewDto {
            artifact,
            preview_kind: "text".to_string(),
            text_content: Some(text),
            table_rows: None,
            image_data_url: sibling_png_url,
            summary_note: Some("Hiển thị nội dung văn bản của tệp.".to_string()),
            truncated,
        };
    }

    ArtifactPreviewDto {
        artifact,
        preview_kind: "binary".to_string(),
        text_content: None,
        table_rows: None,
        image_data_url: sibling_png_url,
        summary_note: Some(
            "Tệp nhị phân — nhấn \"Mở bằng ứng dụng\" để xem trực tiếp.".to_string(),
        ),
        truncated: false,
    }
}

fn preview_pdf(
    bytes: &[u8],
    artifact: ArtifactDto,
    sibling_png_url: Option<String>,
) -> ArtifactPreviewDto {
    if let Ok(utf8) = std::str::from_utf8(bytes)
        && !utf8.starts_with("%PDF-")
    {
        let (text, truncated) = truncate_utf8(utf8, MAX_TEXT_PREVIEW_BYTES);
        return ArtifactPreviewDto {
            artifact,
            preview_kind: "text".to_string(),
            text_content: Some(text),
            table_rows: None,
            image_data_url: sibling_png_url,
            summary_note: Some("Nội dung văn bản PDF nguồn.".to_string()),
            truncated,
        };
    }

    let lossy = String::from_utf8_lossy(bytes);
    let pdf_ver = lossy
        .lines()
        .next()
        .and_then(|l| l.strip_prefix("%PDF-"))
        .map(|v| v.trim().to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let page_count = lossy.matches("/Type /Page").count().saturating_sub(lossy.matches("/Type /Pages").count());

    let summary = format!(
        "Tài liệu PDF (phiên bản {pdf_ver}, ước tính {page_count} trang, {} bytes).",
        bytes.len()
    );

    let details_text = format!(
        "Định dạng: PDF {pdf_ver}\nSố trang ước tính: {page_count}\nDung lượng: {} bytes\nĐường dẫn: {}",
        bytes.len(),
        artifact.file_path
    );

    ArtifactPreviewDto {
        artifact,
        preview_kind: "pdf_info".to_string(),
        text_content: Some(details_text),
        table_rows: None,
        image_data_url: sibling_png_url,
        summary_note: Some(summary),
        truncated: false,
    }
}

fn preview_cad(
    bytes: &[u8],
    artifact: ArtifactDto,
    sibling_png_url: Option<String>,
) -> ArtifactPreviewDto {
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        let mut blocks = 0usize;
        let mut lines = 0usize;
        let mut layers = HashSet::new();
        for raw in utf8.lines() {
            let trimmed = raw.trim();
            if trimmed.starts_with("BLOCK ") {
                blocks += 1;
            } else if trimmed.starts_with("LINE ") {
                lines += 1;
            }
            for tok in trimmed.split_whitespace() {
                if let Some(val) = tok.strip_prefix("layer=") {
                    layers.insert(val.to_string());
                }
            }
        }
        let note = if blocks > 0 || lines > 0 {
            format!(
                "Bản vẽ CAD text/DXF: {} block, {} đường nét, {} layer.",
                blocks,
                lines,
                layers.len()
            )
        } else {
            "Tóm tắt dữ liệu bản vẽ kỹ thuật CAD / DXF.".to_string()
        };
        let (text, truncated) = truncate_utf8(utf8, MAX_TEXT_PREVIEW_BYTES);
        return ArtifactPreviewDto {
            artifact,
            preview_kind: "cad_summary".to_string(),
            text_content: Some(text),
            table_rows: None,
            image_data_url: sibling_png_url,
            summary_note: Some(note),
            truncated,
        };
    }

    let sig = bytes
        .get(0..6)
        .map(|b| String::from_utf8_lossy(b).to_string())
        .unwrap_or_else(|| "BINARY".to_string());
    let summary = format!("Tệp CAD nhị phân (header `{sig}`, {} bytes).", bytes.len());
    ArtifactPreviewDto {
        artifact,
        preview_kind: "cad_summary".to_string(),
        text_content: Some(format!(
            "Chữ ký DWG/CAD: {sig}\nDung lượng: {} bytes\nNhấn \"Mở bằng CADCraft\" để xem bản vẽ đầy đủ.",
            bytes.len()
        )),
        table_rows: None,
        image_data_url: sibling_png_url,
        summary_note: Some(summary),
        truncated: false,
    }
}

fn read_bounded_bytes(path: &Path, max_bytes: u64) -> Result<Vec<u8>> {
    let file = fs::File::open(path)
        .with_context(|| format!("Không thể mở artifact {}", path.display()))?;
    let mut buf = Vec::new();
    file.take(max_bytes)
        .read_to_end(&mut buf)
        .with_context(|| format!("Không thể đọc artifact {}", path.display()))?;
    Ok(buf)
}

fn trim_incomplete_utf8_tail(bytes: &[u8]) -> &[u8] {
    match std::str::from_utf8(bytes) {
        Ok(_) => bytes,
        Err(e) if e.error_len().is_none() => &bytes[..e.valid_up_to()],
        Err(_) => bytes,
    }
}

fn read_bounded_text_preview(path: &Path, total_size: u64) -> Result<(String, bool)> {
    let bytes = read_bounded_bytes(path, TEXT_PREVIEW_READ_CAP)?;
    let read_len = bytes.len() as u64;
    let text_raw = String::from_utf8_lossy(trim_incomplete_utf8_tail(&bytes));
    let (text, text_truncated) = truncate_utf8(&text_raw, MAX_TEXT_PREVIEW_BYTES);
    Ok((text, total_size > read_len || text_truncated))
}

/// Read a multi-format preview of an Artifact from disk without unbounded reads.
pub fn read_artifact_preview(file_path: &Path) -> Result<ArtifactPreviewDto> {
    let norm = normalize_absolute_path(file_path)?;
    if !norm.is_file() {
        bail!("Artifact không tồn tại: {}", norm.display());
    }

    let sibling_png = find_sibling_preview_png(&norm).and_then(|p| encode_png_data_url(&p));
    let artifact = build_artifact_dto(&norm, None, None);
    let total_size = fs::metadata(&norm)
        .with_context(|| format!("Không thể đọc metadata artifact {}", norm.display()))?
        .len();

    let ext = artifact.extension.clone();
    match ext.as_str() {
        "md" | "markdown" => {
            let (text, truncated) = read_bounded_text_preview(&norm, total_size)?;
            Ok(ArtifactPreviewDto {
                artifact,
                preview_kind: "markdown".to_string(),
                text_content: Some(text),
                table_rows: None,
                image_data_url: sibling_png,
                summary_note: None,
                truncated,
            })
        }
        "csv" | "tsv" => {
            let bytes = read_bounded_bytes(&norm, TEXT_PREVIEW_READ_CAP)?;
            let read_len = bytes.len() as u64;
            let text_raw = String::from_utf8_lossy(trim_incomplete_utf8_tail(&bytes));
            let delim = if ext == "tsv" { '\t' } else { ',' };
            let rows = parse_delimited_table(&text_raw, delim);
            let (text, text_truncated) = truncate_utf8(&text_raw, MAX_TEXT_PREVIEW_BYTES);
            Ok(ArtifactPreviewDto {
                artifact,
                preview_kind: "table".to_string(),
                text_content: Some(text),
                table_rows: Some(rows),
                image_data_url: sibling_png,
                summary_note: None,
                truncated: total_size > read_len || text_truncated,
            })
        }
        "svg" => {
            if total_size <= MAX_IMAGE_PREVIEW_BYTES as u64 {
                let bytes = read_bounded_bytes(&norm, MAX_IMAGE_PREVIEW_BYTES as u64)?;
                let read_len = bytes.len() as u64;
                let text_raw = String::from_utf8_lossy(trim_incomplete_utf8_tail(&bytes));
                let (text, text_truncated) = truncate_utf8(&text_raw, MAX_TEXT_PREVIEW_BYTES);
                let data_url = Some(format!("data:image/svg+xml;base64,{}", BASE64.encode(&bytes)));
                Ok(ArtifactPreviewDto {
                    artifact,
                    preview_kind: "svg".to_string(),
                    text_content: Some(text),
                    table_rows: None,
                    image_data_url: data_url,
                    summary_note: None,
                    truncated: total_size > read_len || text_truncated,
                })
            } else {
                let (text, truncated) = read_bounded_text_preview(&norm, total_size)?;
                Ok(ArtifactPreviewDto {
                    artifact,
                    preview_kind: "svg".to_string(),
                    text_content: Some(text),
                    table_rows: None,
                    image_data_url: sibling_png,
                    summary_note: None,
                    truncated,
                })
            }
        }
        "png" | "jpg" | "jpeg" | "webp" | "gif" => {
            let mime = match ext.as_str() {
                "png" => "image/png",
                "jpg" | "jpeg" => "image/jpeg",
                "webp" => "image/webp",
                "gif" => "image/gif",
                _ => "application/octet-stream",
            };
            if total_size <= MAX_IMAGE_PREVIEW_BYTES as u64 {
                let bytes = read_bounded_bytes(&norm, MAX_IMAGE_PREVIEW_BYTES as u64)?;
                Ok(ArtifactPreviewDto {
                    artifact,
                    preview_kind: "image".to_string(),
                    text_content: None,
                    table_rows: None,
                    image_data_url: Some(format!("data:{mime};base64,{}", BASE64.encode(&bytes))),
                    summary_note: None,
                    truncated: false,
                })
            } else {
                Ok(ArtifactPreviewDto {
                    artifact,
                    preview_kind: "image".to_string(),
                    text_content: None,
                    table_rows: None,
                    image_data_url: None,
                    summary_note: Some("Ảnh quá lớn để xem trực tiếp (>4MB).".to_string()),
                    truncated: false,
                })
            }
        }
        "docx" | "xlsx" | "pptx" => {
            if total_size > MAX_BINARY_PREVIEW_BYTES {
                Ok(ArtifactPreviewDto {
                    artifact,
                    preview_kind: "binary".to_string(),
                    text_content: None,
                    table_rows: None,
                    image_data_url: sibling_png,
                    summary_note: Some(format!(
                        "Tệp quá lớn để xem trước trực tiếp ({total_size} bytes > {MAX_BINARY_PREVIEW_BYTES} bytes) — nhấn \"Mở bằng ứng dụng\" để xem."
                    )),
                    truncated: true,
                })
            } else {
                let bytes = read_bounded_bytes(&norm, MAX_BINARY_PREVIEW_BYTES)?;
                Ok(preview_ooxml_or_fallback(&bytes, ext.as_str(), artifact, sibling_png))
            }
        }
        "pdf" => {
            if total_size > MAX_BINARY_PREVIEW_BYTES {
                Ok(ArtifactPreviewDto {
                    artifact,
                    preview_kind: "pdf_info".to_string(),
                    text_content: None,
                    table_rows: None,
                    image_data_url: sibling_png,
                    summary_note: Some(format!(
                        "Tệp PDF quá lớn để xem trước trực tiếp ({total_size} bytes > {MAX_BINARY_PREVIEW_BYTES} bytes) — nhấn \"Mở bằng ứng dụng\" để xem."
                    )),
                    truncated: true,
                })
            } else {
                let bytes = read_bounded_bytes(&norm, MAX_BINARY_PREVIEW_BYTES)?;
                Ok(preview_pdf(&bytes, artifact, sibling_png))
            }
        }
        "pdf.txt" => {
            let bytes = read_bounded_bytes(&norm, TEXT_PREVIEW_READ_CAP)?;
            let read_len = bytes.len() as u64;
            let clean = trim_incomplete_utf8_tail(&bytes);
            let mut dto = preview_pdf(clean, artifact, sibling_png);
            dto.truncated = dto.truncated || total_size > read_len;
            Ok(dto)
        }
        "dwg" | "dxf" | "dwg.txt" | "model.txt" => {
            let bytes = read_bounded_bytes(&norm, TEXT_PREVIEW_READ_CAP)?;
            let read_len = bytes.len() as u64;
            let clean = trim_incomplete_utf8_tail(&bytes);
            let mut dto = preview_cad(clean, artifact, sibling_png);
            dto.truncated = dto.truncated || total_size > read_len;
            Ok(dto)
        }
        "txt" | "json" | "toml" | "yaml" | "yml" | "xml" | "html" | "css" | "js" | "ts"
        | "rs" | "py" | "srt" | "vtt" => {
            let (text, truncated) = read_bounded_text_preview(&norm, total_size)?;
            Ok(ArtifactPreviewDto {
                artifact,
                preview_kind: "text".to_string(),
                text_content: Some(text),
                table_rows: None,
                image_data_url: sibling_png,
                summary_note: None,
                truncated,
            })
        }
        _ => {
            let bytes = read_bounded_bytes(&norm, TEXT_PREVIEW_READ_CAP)?;
            let read_len = bytes.len() as u64;
            let clean = trim_incomplete_utf8_tail(&bytes);
            if let Ok(utf8) = std::str::from_utf8(clean) {
                let (text, text_truncated) = truncate_utf8(utf8, MAX_TEXT_PREVIEW_BYTES);
                Ok(ArtifactPreviewDto {
                    artifact,
                    preview_kind: "text".to_string(),
                    text_content: Some(text),
                    table_rows: None,
                    image_data_url: sibling_png,
                    summary_note: None,
                    truncated: total_size > read_len || text_truncated,
                })
            } else {
                Ok(ArtifactPreviewDto {
                    artifact,
                    preview_kind: "binary".to_string(),
                    text_content: None,
                    table_rows: None,
                    image_data_url: sibling_png,
                    summary_note: Some(
                        "Tệp nhị phân — nhấn \"Mở bằng ứng dụng\" để xem trực tiếp.".to_string(),
                    ),
                    truncated: total_size > read_len,
                })
            }
        }
    }
}

/// Export a Markdown file (`.md`/`.markdown`) to a fully formatted Word `.docx` document,
/// preserving headings, lists, pipe tables, blockquotes, code blocks, and bold/italic formatting.
/// When `template_path` is provided, the template `.docx`/`.dotx` is used strictly for styling
/// (styles, theme, fonts, header/footer, page geometry) and its placeholder body is discarded.
pub fn export_markdown_to_docx(
    md_path: &Path,
    output_path: Option<&Path>,
    template_path: Option<&Path>,
) -> Result<ArtifactDto> {
    let norm_md = normalize_absolute_path(md_path)?;
    if !norm_md.is_file() {
        bail!("Tệp Markdown không tồn tại: {}", norm_md.display());
    }
    let target = match output_path {
        Some(out) => normalize_absolute_path(out)?,
        None => {
            let mut derived = norm_md.clone();
            derived.set_extension("docx");
            derived
        }
    };
    let norm_template = match template_path {
        Some(tpl) => Some(normalize_absolute_path(tpl)?),
        None => None,
    };

    let stem_title = norm_md
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.replace(['_', '-'], " "));

    let opts = agent_harness::md_to_docx::MarkdownToDocxOptions {
        template_path: norm_template,
        title: stem_title,
        ..Default::default()
    };

    agent_harness::md_to_docx::convert_markdown_file_to_docx(&norm_md, &target, &opts)
        .map_err(|msg| anyhow::anyhow!("Không thể xuất Markdown sang DOCX: {msg}"))?;

    Ok(build_artifact_dto(&target, None, None))
}

/// Reveal an artifact in the OS file manager (Explorer / Finder / xdg-open).
pub fn reveal_in_file_manager(file_path: &Path) -> Result<()> {
    let norm = normalize_absolute_path(file_path)?;
    if !norm.exists() {
        bail!("Tệp không tồn tại: {}", norm.display());
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new("explorer.exe")
            .arg(format!("/select,{}", norm.display()))
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .context("Không thể mở Windows Explorer")?;
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .args(["-R"])
            .arg(&norm)
            .spawn()
            .context("Không thể mở Finder")?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let target = norm.parent().unwrap_or(&norm);
        Command::new("xdg-open")
            .arg(target)
            .spawn()
            .context("Không thể mở trình quản lý tệp")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_types::{JobStatus, SwarmAgentRole, SwarmAgentStatus};
    use flate2::Compression;
    use flate2::write::DeflateEncoder;
    use std::io::Write;
    use tempfile::TempDir;

    fn build_test_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut cd = Vec::new();

        for (name, raw) in entries {
            let local_offset = buf.len() as u32;
            let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(raw).unwrap();
            let comp = encoder.finish().unwrap();

            let name_bytes = name.as_bytes();
            let crc = 0u32;

            // Local file header
            buf.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
            buf.extend_from_slice(&20u16.to_le_bytes()); // version
            buf.extend_from_slice(&0u16.to_le_bytes()); // flags
            buf.extend_from_slice(&8u16.to_le_bytes()); // deflate
            buf.extend_from_slice(&0u16.to_le_bytes()); // time
            buf.extend_from_slice(&0u16.to_le_bytes()); // date
            buf.extend_from_slice(&crc.to_le_bytes());
            buf.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            buf.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            buf.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes()); // extra len
            buf.extend_from_slice(name_bytes);
            buf.extend_from_slice(&comp);

            // Central directory header
            cd.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&8u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&crc.to_le_bytes());
            cd.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&local_offset.to_le_bytes());
            cd.extend_from_slice(name_bytes);
        }

        let cd_offset = buf.len() as u32;
        let cd_size = cd.len() as u32;
        buf.extend_from_slice(&cd);

        let count = entries.len() as u16;
        buf.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&cd_size.to_le_bytes());
        buf.extend_from_slice(&cd_offset.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf
    }

    #[test]
    fn previews_csv_markdown_svg_cad_and_docx_zip() {
        let tmp = TempDir::new().unwrap();

        // 1. CSV table
        let csv_path = tmp.path().join("budget.csv");
        fs::write(&csv_path, "Item,Qty,Price\n\"Server, Pro\",2,1500\nSupport,1,300\n").unwrap();
        let csv_prev = read_artifact_preview(&csv_path).unwrap();
        assert_eq!(csv_prev.preview_kind, "table");
        let rows = csv_prev.table_rows.unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1], vec!["Server, Pro", "2", "1500"]);

        // 2. Markdown
        let md_path = tmp.path().join("report.md");
        fs::write(&md_path, "# Báo cáo\n\n- Mục 1\n").unwrap();
        let md_prev = read_artifact_preview(&md_path).unwrap();
        assert_eq!(md_prev.preview_kind, "markdown");
        assert!(md_prev.text_content.unwrap().contains("# Báo cáo"));

        // 3. SVG
        let svg_path = tmp.path().join("banner.svg");
        fs::write(&svg_path, "<svg viewBox=\"0 0 100 100\"><rect width=\"100\" height=\"100\"/></svg>").unwrap();
        let svg_prev = read_artifact_preview(&svg_path).unwrap();
        assert_eq!(svg_prev.preview_kind, "svg");
        assert!(svg_prev.image_data_url.unwrap().starts_with("data:image/svg+xml;base64,"));

        // 4. CAD compound extension
        let cad_path = tmp.path().join("plan.dwg.txt");
        fs::write(&cad_path, "BLOCK DOOR_D900 count=4\nLINE layer=A-WALL length_mm=3000\n").unwrap();
        let cad_prev = read_artifact_preview(&cad_path).unwrap();
        assert_eq!(cad_prev.artifact.extension, "dwg.txt");
        assert_eq!(cad_prev.artifact.app_label, "CADCraft");
        assert_eq!(cad_prev.preview_kind, "cad_summary");
        assert!(cad_prev.summary_note.unwrap().contains("1 block"));

        // 5. Real deflated DOCX XML extraction
        let docx_path = tmp.path().join("contract.docx");
        let doc_xml = br#"<?xml version="1.0"?><w:document><w:body><w:p><w:r><w:t>Hop dong &amp; Bao gia</w:t></w:r></w:p><w:p><w:r><w:t>Tong cong: 1000</w:t></w:r></w:p></w:body></w:document>"#;
        fs::write(&docx_path, build_test_zip(&[("word/document.xml", doc_xml)])).unwrap();
        let docx_prev = read_artifact_preview(&docx_path).unwrap();
        assert_eq!(docx_prev.preview_kind, "ooxml_text");
        let extracted = docx_prev.text_content.unwrap();
        assert!(extracted.contains("Hop dong & Bao gia"));
        assert!(extracted.contains("Tong cong: 1000"));
    }

    #[test]
    fn collect_job_artifacts_deduplicates_and_skips_previews() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        let previews_dir = ws.join(".previews");
        fs::create_dir_all(&previews_dir).unwrap();

        let report = ws.join("bao_cao.md");
        let sheet = ws.join("bang_tinh.xlsx");
        let hidden_png = previews_dir.join("bao_cao.md.png");
        fs::write(&report, "# Bao cao").unwrap();
        fs::write(&sheet, "placeholder").unwrap();
        fs::write(&hidden_png, b"\x89PNG\r\n\x1a\n").unwrap();

        let job = Job {
            id: "job-1".to_string(),
            title: "Test".to_string(),
            source: "swarm".to_string(),
            flow_id: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            status: JobStatus::Completed,
            tainted: false,
            messages_json: "[]".to_string(),
            active_servers_json: "[]".to_string(),
            step_count: 1,
            verify_attempts: 0,
            token_in: 0,
            token_out: 0,
            cost_usd: 0.0,
            last_error: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };

        let snaps = vec![SnapshotRecord {
            id: "s1".to_string(),
            job_id: "job-1".to_string(),
            file_path: report.to_string_lossy().to_string(),
            existed: false,
            blake3_hash: None,
            compressed_size: 0,
            created_at: Utc::now(),
        }];

        let agents = vec![SwarmAgentNode {
            id: "a1".to_string(),
            swarm_id: "sw1".to_string(),
            agent_key: "drafter".to_string(),
            name: "Deliverable Drafter".to_string(),
            role: SwarmAgentRole::Subagent,
            status: SwarmAgentStatus::Completed,
            model: None,
            assigned_skills: vec![],
            servers: vec![],
            depends_on: vec![],
            objective: String::new(),
            attempt: 1,
            output_summary: None,
            artifacts: vec![report.to_string_lossy().to_string()],
            error: None,
            token_in: 0,
            token_out: 0,
            started_at: None,
            finished_at: None,
        }];

        let artifacts = collect_job_artifacts(&job, &snaps, &[], &agents);
        assert_eq!(artifacts.len(), 2);
        let md_art = artifacts.iter().find(|a| a.name == "bao_cao.md").unwrap();
        assert_eq!(md_art.producer.as_deref(), Some("Deliverable Drafter"));
        // Eager base64 encoding is disabled in artifact listings; previews are served on demand.
        assert!(md_art.preview_image_url.is_none());
        let prev = read_artifact_preview(&report).unwrap();
        assert!(prev
            .image_data_url
            .as_deref()
            .is_some_and(|u| u.starts_with("data:image/png;base64,")));
    }

    #[test]
    fn bounded_preview_truncates_multi_megabyte_csv_and_oversized_binary() {
        let tmp = TempDir::new().unwrap();

        // 1. Multi-megabyte CSV (~2.4 MiB)
        let csv_path = tmp.path().join("huge.csv");
        let row_line = "SKU_123456,100,250000,Active\n";
        let mut big_csv = String::with_capacity(2_500_000);
        big_csv.push_str("sku,qty,price,status\n");
        for _ in 0..85_000 {
            big_csv.push_str(row_line);
        }
        fs::write(&csv_path, &big_csv).unwrap();

        let csv_prev = read_artifact_preview(&csv_path).unwrap();
        assert_eq!(csv_prev.preview_kind, "table");
        assert!(csv_prev.truncated);
        assert!(csv_prev.artifact.size_bytes > 2_000_000);
        assert!(csv_prev.text_content.as_ref().unwrap().len() <= MAX_TEXT_PREVIEW_BYTES);
        assert!(csv_prev.table_rows.as_ref().unwrap().len() <= MAX_TABLE_ROWS);

        // 2. Multi-megabyte text file (~2 MiB)
        let txt_path = tmp.path().join("huge.txt");
        let big_txt = "Báo cáo chi tiết dòng dữ liệu tiếng Việt.\n".repeat(45_000);
        fs::write(&txt_path, &big_txt).unwrap();

        let txt_prev = read_artifact_preview(&txt_path).unwrap();
        assert_eq!(txt_prev.preview_kind, "text");
        assert!(txt_prev.truncated);
        assert!(txt_prev.text_content.as_ref().unwrap().len() <= MAX_TEXT_PREVIEW_BYTES);

        // 3. Oversized DOCX (> 16 MiB) returns metadata-only preview with truncated=true
        let big_docx = tmp.path().join("oversized.docx");
        let f = fs::File::create(&big_docx).unwrap();
        f.set_len(MAX_BINARY_PREVIEW_BYTES + 1024).unwrap();
        let docx_prev = read_artifact_preview(&big_docx).unwrap();
        assert!(docx_prev.truncated);
        assert!(docx_prev.text_content.is_none());
        assert!(
            docx_prev
                .summary_note
                .as_deref()
                .is_some_and(|n| n.contains("bytes"))
        );
    }

    #[test]
    fn xlsx_numeric_sheet_sort_tag_boundaries_and_nested_artifacts() {
        let tmp = TempDir::new().unwrap();

        // 1. Numeric sheet ordering: sheet2.xml must be picked before sheet10.xml,
        //    <siPr> must not break <si> extraction, and <col> must not break <c> cells.
        let xlsx_path = tmp.path().join("multi.xlsx");
        let shared_xml = br#"<sst><siPr val="1"/><si><t>Doanh thu</t><rPh><t>phonetic</t></rPh></si></sst>"#;
        let sheet2_xml = br#"<worksheet><cols><col min="1" max="1"/></cols><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1"><v>999</v></c></row></sheetData></worksheet>"#;
        let sheet10_xml = br#"<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>WrongSheet10</t></is></c></row></sheetData></worksheet>"#;
        fs::write(
            &xlsx_path,
            build_test_zip(&[
                ("xl/sharedStrings.xml", shared_xml),
                ("xl/worksheets/sheet10.xml", sheet10_xml),
                ("xl/worksheets/sheet2.xml", sheet2_xml),
            ]),
        )
        .unwrap();

        let prev = read_artifact_preview(&xlsx_path).unwrap();
        assert_eq!(prev.preview_kind, "table");
        assert!(prev.summary_note.unwrap().contains("sheet2.xml"));
        let rows = prev.table_rows.unwrap();
        assert_eq!(rows[0], vec!["Doanh thu", "999"]);

        // 2. Workspace whose own path contains ".previews" still collects nested depth-4 artifacts,
        //    while skipping the actual ".previews" thumbnail folder.
        let ws = tmp.path().join("project.previews_demo").join("ws");
        let nested = ws.join("a").join("b").join("c");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir_all(ws.join(".previews")).unwrap();
        fs::write(nested.join("deep.md"), "# Deep").unwrap();
        fs::write(ws.join(".previews").join("thumb.png"), b"PNG").unwrap();

        let job = Job {
            id: "j-deep".to_string(),
            title: "Deep".to_string(),
            source: "chat".to_string(),
            flow_id: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            status: JobStatus::Completed,
            tainted: false,
            messages_json: "[]".to_string(),
            active_servers_json: "[]".to_string(),
            step_count: 1,
            verify_attempts: 0,
            token_in: 0,
            token_out: 0,
            cost_usd: 0.0,
            last_error: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let arts = collect_job_artifacts(&job, &[], &[], &[]);
        assert_eq!(arts.len(), 1);
        assert_eq!(arts[0].name, "deep.md");
    }

    #[test]
    fn image_and_svg_artifacts_populate_preview_image_url_directly() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws_imgs");
        fs::create_dir_all(&ws).unwrap();

        let png_path = ws.join("poem_card.png");
        let jpg_path = ws.join("banner.jpg");
        let svg_path = ws.join("chart.svg");
        let oversized_png = ws.join("huge.png");

        fs::write(&png_path, b"\x89PNG\r\n\x1a\nfake_png_bytes").unwrap();
        fs::write(&jpg_path, b"\xff\xd8\xff\xe0fake_jpg_bytes").unwrap();
        fs::write(&svg_path, b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>").unwrap();
        let big = fs::File::create(&oversized_png).unwrap();
        big.set_len((MAX_IMAGE_PREVIEW_BYTES + 1024) as u64).unwrap();

        let job = Job {
            id: "j-img".to_string(),
            title: "Image Artifacts".to_string(),
            source: "chat".to_string(),
            flow_id: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            status: JobStatus::Completed,
            tainted: false,
            messages_json: "[]".to_string(),
            active_servers_json: "[]".to_string(),
            step_count: 1,
            verify_attempts: 0,
            token_in: 0,
            token_out: 0,
            cost_usd: 0.0,
            last_error: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };

        let arts = collect_job_artifacts(&job, &[], &[], &[]);
        for art in &arts {
            assert!(
                art.preview_image_url.is_none(),
                "expected no eager base64 preview_image_url on {}",
                art.name
            );
        }
        // On-demand preview endpoint still serves image data URLs.
        assert!(
            read_artifact_preview(&png_path)
                .unwrap()
                .image_data_url
                .as_deref()
                .is_some_and(|u| u.starts_with("data:image/png;base64,"))
        );
        assert!(
            read_artifact_preview(&jpg_path)
                .unwrap()
                .image_data_url
                .as_deref()
                .is_some_and(|u| u.starts_with("data:image/jpeg;base64,"))
        );
        assert!(
            read_artifact_preview(&svg_path)
                .unwrap()
                .image_data_url
                .as_deref()
                .is_some_and(|u| u.starts_with("data:image/svg+xml;base64,"))
        );
    }

    #[test]
    fn collect_job_artifacts_caps_workspace_scan_and_skips_preview_cloning() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws_many");
        fs::create_dir_all(&ws).unwrap();
        for i in 0..(MAX_WORKSPACE_SCAN_FILES + 25) {
            fs::write(ws.join(format!("file_{i:04}.txt")), b"x").unwrap();
        }
        let img = ws.join("sample.png");
        fs::write(&img, b"\x89PNG\r\n\x1a\npng").unwrap();

        let job = Job {
            id: "j-cap".to_string(),
            title: "Cap".to_string(),
            source: "chat".to_string(),
            flow_id: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            status: JobStatus::Completed,
            tainted: false,
            messages_json: "[]".to_string(),
            active_servers_json: "[]".to_string(),
            step_count: 1,
            verify_attempts: 0,
            token_in: 0,
            token_out: 0,
            cost_usd: 0.0,
            last_error: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let fake_previews = vec![PreviewImageDto {
            file_path: img.to_string_lossy().to_string(),
            png_path: img.to_string_lossy().to_string(),
            data_url: "data:image/png;base64,AAA=".to_string(),
        }];

        let arts = collect_job_artifacts(&job, &[], &fake_previews, &[]);
        assert_eq!(arts.len(), MAX_WORKSPACE_SCAN_FILES);
        assert!(arts.iter().all(|a| a.preview_image_url.is_none()));
    }

    #[test]
    fn export_markdown_to_docx_preserves_full_content_and_template_styling() {
        let tmp = TempDir::new().unwrap();
        let md_path = tmp.path().join("summary_report.md");
        let md_content = concat!(
            "# BÁO CÁO PHÂN TÍCH TỔNG HỢP\n\n",
            "## 1. Tóm tắt điều hành\n\n",
            "Báo cáo gồm **dữ liệu định lượng** và *nhận định xu hướng*.\n\n",
            "- Điểm nhấn 1: VN-Index kiểm định vùng 1.625 điểm.\n",
            "- Điểm nhấn 2: Khối ngoại bán ròng 500 tỷ đồng.\n\n",
            "## 2. Bảng chỉ số\n\n",
            "| Chỉ số | Biến động | Ghi chú |\n",
            "| --- | ---: | --- |\n",
            "| VN-Index | -25 điểm | Áp lực bán cuối phiên |\n",
            "| USD/VND | Tăng nhẹ | Thấp hơn đầu năm |\n\n",
            "## 3. Khuyến nghị\n\n",
            "1. Giữ tỷ trọng tiền mặt an toàn.\n",
            "2. Giải ngân từng phần khi xác nhận đáy.\n"
        );
        fs::write(&md_path, md_content).unwrap();

        let exported = export_markdown_to_docx(&md_path, None, None).unwrap();
        assert_eq!(exported.extension, "docx");
        assert!(exported.exists);
        assert!(exported.size_bytes > 2_000);

        let preview = read_artifact_preview(Path::new(&exported.file_path)).unwrap();
        assert_eq!(preview.preview_kind, "ooxml_text");
        let text = preview.text_content.unwrap();
        for needle in [
            "BÁO CÁO PHÂN TÍCH TỔNG HỢP",
            "1. Tóm tắt điều hành",
            "dữ liệu định lượng",
            "nhận định xu hướng",
            "VN-Index kiểm định vùng 1.625 điểm",
            "2. Bảng chỉ số",
            "-25 điểm",
            "3. Khuyến nghị",
            "Giữ tỷ trọng tiền mặt an toàn",
        ] {
            assert!(
                text.contains(needle),
                "exported docx preview missing `{needle}`:\n{text}"
            );
        }
    }

    #[test]
    fn classify_artifact_splits_video_subtitle_and_vfx() {
        for vid in [
            "intro.mp4",
            "overlay.mov",
            "cut.mkv",
            "clip.webm",
            "raw.avi",
            "mobile.m4v",
            "edit.fcproj",
            "lower_third.fcgt",
        ] {
            let (_, kind, label, srv) = classify_artifact(Path::new(vid));
            assert_eq!(kind, "video", "{vid} should classify as video");
            assert_eq!(label, "FilmCraft");
            assert_eq!(srv, Some("film"));
        }

        for sub in ["captions.srt", "captions.vtt"] {
            let (_, kind, label, srv) = classify_artifact(Path::new(sub));
            assert_eq!(kind, "subtitle", "{sub} should classify as subtitle");
            assert_eq!(label, "FilmCraft");
            assert_eq!(srv, Some("film"));
        }

        for vfx in [
            "comp.ecproj",
            "bundle.ecprojx",
            "title.ectemplate",
            "legacy.aep",
            "legacy.aepx",
            "anim.lottie",
        ] {
            let (_, kind, label, srv) = classify_artifact(Path::new(vfx));
            assert_eq!(kind, "vfx", "{vfx} should classify as vfx");
            assert_eq!(label, "EffectCraft");
            assert_eq!(srv, Some("effect"));
        }
    }
}
