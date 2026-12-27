//! Structure-aware document chunkers for Word/Markdown, Excel/CSV, PowerPoint, and PDF.
//!
//! All parsers operate on structured JSON / CSV / text outputs produced by Craft CLIs
//! (`wordcraft-cli`, `gridcraft-cli`, `deckcraft-cli`, `pdfcraft-cli`) or native text files —
//! requiring ZERO external PDF or Office binary parser crates.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{KnowledgeError, Result};

pub const DEFAULT_MAX_CHUNK_CHARS: usize = 2_400;
pub const DEFAULT_MAX_CHUNK_TOKENS: usize = 420;
pub const DEFAULT_WORD_OVERLAP_CHARS: usize = 200;
pub const DEFAULT_GRID_ROWS_PER_CHUNK: usize = 30;
pub const DEFAULT_PDF_OVERLAP_RATIO: f64 = 0.12;

/// Vietnamese-aware token estimator for multilingual embedding models (e.g. Multilingual-E5 / BGE-M3).
///
/// Uses ~2.5 chars/token for Vietnamese diacritic-heavy text and ~4.0 chars/token for ASCII text.
pub fn estimate_tokens(text: &str) -> usize {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let mut total_chars: usize = 0;
    let mut ascii_chars: usize = 0;
    let mut non_ascii_alpha: usize = 0;
    let mut total_alpha: usize = 0;

    for ch in trimmed.chars() {
        total_chars += 1;
        if ch.is_ascii() {
            ascii_chars += 1;
            if ch.is_ascii_alphabetic() {
                total_alpha += 1;
            }
        } else if ch.is_alphabetic() {
            non_ascii_alpha += 1;
            total_alpha += 1;
        }
    }

    let is_diacritic_heavy = total_alpha > 0 && (non_ascii_alpha as f64 / total_alpha as f64) >= 0.08;
    let est = if is_diacritic_heavy {
        (total_chars as f64) / 2.5
    } else {
        let non_ascii_chars = total_chars.saturating_sub(ascii_chars);
        (ascii_chars as f64) / 4.0 + (non_ascii_chars as f64) / 2.2
    };
    (est.ceil() as usize).max(1)
}

/// Returns a safe character budget for `text` so chunks never exceed `max_tokens` on 512-token models.
pub fn safe_char_budget(text: &str, max_chars: usize, max_tokens: usize) -> usize {
    let tokens = estimate_tokens(text);
    if tokens == 0 || tokens <= max_tokens {
        return max_chars;
    }
    let total_chars = text.chars().count();
    let ratio = (max_tokens as f64) / (tokens as f64);
    let token_capped = ((total_chars as f64) * ratio).floor() as usize;
    token_capped.max(180).min(max_chars)
}

/// Configuration knobs for structure-aware chunking.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkerConfig {
    /// Maximum character length per chunk for prose documents (Word, Markdown, PDF).
    pub max_chunk_chars: usize,
    /// Character overlap when splitting oversized Word/Markdown sections.
    pub prose_overlap_chars: usize,
    /// Number of data rows per chunk for spreadsheets (recommended 25–40).
    pub grid_rows_per_chunk: usize,
    /// Overlap ratio for PDF consecutive chunks (clamped to `[0.10, 0.15]`).
    pub pdf_overlap_ratio: f64,
}

impl Default for ChunkerConfig {
    fn default() -> Self {
        Self {
            max_chunk_chars: DEFAULT_MAX_CHUNK_CHARS,
            prose_overlap_chars: DEFAULT_WORD_OVERLAP_CHARS,
            grid_rows_per_chunk: DEFAULT_GRID_ROWS_PER_CHUNK,
            pdf_overlap_ratio: DEFAULT_PDF_OVERLAP_RATIO,
        }
    }
}

impl ChunkerConfig {
    /// Returns the PDF overlap ratio clamped strictly to 10–15% (`0.10..=0.15`).
    pub fn effective_pdf_overlap_ratio(&self) -> f64 {
        self.pdf_overlap_ratio.clamp(0.10, 0.15)
    }

    pub fn effective_max_chars(&self) -> usize {
        self.max_chunk_chars.max(200)
    }

    pub fn effective_grid_rows(&self) -> usize {
        self.grid_rows_per_chunk.clamp(1, 200)
    }
}

/// A single structure-aware chunk ready for incremental deduplication, embedding, and storage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuredChunk {
    pub chunk_index: usize,
    pub structural_path: String,
    pub heading: String,
    pub content: String,
    pub content_hash: String,
    pub metadata_json: Option<String>,
}

impl StructuredChunk {
    pub fn new(
        chunk_index: usize,
        structural_path: impl Into<String>,
        heading: impl Into<String>,
        content: impl Into<String>,
        metadata_json: Option<String>,
    ) -> Self {
        let structural_path = structural_path.into();
        let heading = heading.into();
        let content = content.into();
        let content_hash = compute_chunk_content_hash(&structural_path, &heading, &content);
        Self {
            chunk_index,
            structural_path,
            heading,
            content,
            content_hash,
            metadata_json,
        }
    }

    /// Formats this chunk with a deterministic contextual header (`[{file_name} > {structural_path}]`)
    /// for embedding / indexing while keeping [`Self::content`] clean for UI display.
    pub fn contextual_text_for_embedding(&self, file_name: &str) -> String {
        let clean_file = file_name.trim();
        let clean_path = self.structural_path.trim();
        match (clean_file.is_empty(), clean_path.is_empty()) {
            (false, false) => format!("[{clean_file} > {clean_path}]\n{}", self.content),
            (false, true) => format!("[{clean_file}]\n{}", self.content),
            (true, false) => format!("[{clean_path}]\n{}", self.content),
            (true, true) => self.content.clone(),
        }
    }
}

/// Deterministic `blake3` hash of a chunk's semantic payload (`structural_path`, `heading`, `content`).
pub fn compute_chunk_content_hash(structural_path: &str, heading: &str, content: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(structural_path.as_bytes());
    hasher.update(b"\x1f");
    hasher.update(heading.as_bytes());
    hasher.update(b"\x1f");
    hasher.update(content.as_bytes());
    hasher.finalize().to_hex().to_string()
}

// ============================================================================
// 1. Word (`wordcraft-cli inspect`) & Markdown Heading-Tree Chunker
// ============================================================================

/// Parses `wordcraft-cli inspect <file>` JSON output and splits it by Heading tree
/// (`Heading 1 > Heading 2 > Paragraph`), preserving the full ancestor breadcrumb
/// in `structural_path`.
pub fn chunk_word_inspect_json(
    inspect_json: &str,
    config: &ChunkerConfig,
) -> Result<Vec<StructuredChunk>> {
    let root: Value = serde_json::from_str(inspect_json)?;
    let blocks = root
        .get("blocks")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            KnowledgeError::InvalidBundle(
                "wordcraft-cli inspect JSON missing `blocks` array".to_string(),
            )
        })?;

    let mut heading_stack: Vec<(usize, String)> = Vec::new();
    let mut current_heading = "Overview".to_string();
    let mut current_path = "Overview".to_string();
    let mut current_body = String::new();
    let mut sections: Vec<(String, String, String)> = Vec::new();

    for block in blocks {
        let block_type = block
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("paragraph")
            .to_ascii_lowercase();
        let style = block
            .get("style")
            .and_then(Value::as_str)
            .unwrap_or_default();

        let text = extract_word_block_text(block, &block_type);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }

        if let Some(level) = parse_word_heading_level(style, &block_type) {
            flush_word_section(&mut sections, &current_path, &current_heading, &current_body);
            current_body.clear();

            while heading_stack.last().is_some_and(|(lvl, _)| *lvl >= level) {
                heading_stack.pop();
            }
            heading_stack.push((level, trimmed.to_string()));
            current_heading = trimmed.to_string();
            current_path = heading_stack
                .iter()
                .map(|(_, h)| h.as_str())
                .collect::<Vec<_>>()
                .join(" > ");
        } else {
            if !current_body.is_empty() {
                current_body.push_str("\n\n");
            }
            current_body.push_str(trimmed);
        }
    }

    flush_word_section(&mut sections, &current_path, &current_heading, &current_body);

    // If a document consisted solely of headings with no body paragraphs, emit the headings.
    if sections.is_empty() && !heading_stack.is_empty() {
        let path = heading_stack
            .iter()
            .map(|(_, h)| h.as_str())
            .collect::<Vec<_>>()
            .join(" > ");
        if let Some((_, last_h)) = heading_stack.last() {
            sections.push((path.clone(), last_h.clone(), path));
        }
    }

    Ok(finalize_prose_sections(sections, config, "word"))
}

fn extract_word_block_text(block: &Value, block_type: &str) -> String {
    if let Some(t) = block.get("text").and_then(Value::as_str)
        && !t.trim().is_empty()
    {
        return t.to_string();
    }
    // Support table blocks that may carry `rows` or `cells`
    if block_type == "table"
        && let Some(rows) = block
            .get("rows")
            .or_else(|| block.get("cells"))
            .and_then(Value::as_array)
    {
        let mut lines = Vec::new();
        for row in rows {
            if let Some(cells) = row.as_array() {
                let rendered: Vec<String> = cells
                    .iter()
                    .map(|c| {
                        c.as_str()
                            .or_else(|| c.get("text").and_then(Value::as_str))
                            .unwrap_or_default()
                            .trim()
                            .replace('\n', " ")
                    })
                    .collect();
                if rendered.iter().any(|s| !s.is_empty()) {
                    lines.push(format!("| {} |", rendered.join(" | ")));
                }
            }
        }
        return lines.join("\n");
    }
    String::new()
}

fn parse_word_heading_level(style: &str, block_type: &str) -> Option<usize> {
    let normalized = style.trim().to_ascii_lowercase().replace([' ', '_', '-'], "");
    if normalized == "title" {
        return Some(1);
    }
    if let Some(rest) = normalized.strip_prefix("heading")
        && let Ok(lvl) = rest.parse::<usize>()
        && (1..=6).contains(&lvl)
    {
        return Some(lvl);
    }
    if let Some(rest) = normalized.strip_prefix('h')
        && let Ok(lvl) = rest.parse::<usize>()
        && (1..=6).contains(&lvl)
    {
        return Some(lvl);
    }
    if block_type == "heading" {
        return Some(1);
    }
    None
}

fn flush_word_section(
    sections: &mut Vec<(String, String, String)>,
    structural_path: &str,
    heading: &str,
    body: &str,
) {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return;
    }
    let content = if structural_path != heading && !structural_path.is_empty() {
        format!("[{structural_path}]\n{trimmed}")
    } else {
        trimmed.to_string()
    };
    sections.push((
        structural_path.to_string(),
        heading.to_string(),
        content,
    ));
}

/// Detects Vietnamese legal/SOP structural anchors (`Chương`, `Mục`, `Điều`, `Khoản`) at line start.
///
/// Returns `(hierarchy_level, trimmed_heading)` where:
/// - `Chương` -> level 2
/// - `Mục`    -> level 3
/// - `Điều`   -> level 4
/// - `Khoản`  -> level 5
fn parse_vietnamese_legal_anchor(line: &str) -> Option<(usize, String)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 160 {
        return None;
    }
    let lower = trimmed.to_lowercase();
    let (level, prefix_len, allow_roman) = if lower.starts_with("chương ") {
        (2, "chương ".len(), true)
    } else if lower.starts_with("mục ") {
        (3, "mục ".len(), true)
    } else if lower.starts_with("điều ") {
        (4, "điều ".len(), false)
    } else if lower.starts_with("khoản ") {
        (5, "khoản ".len(), false)
    } else {
        return None;
    };

    // Safely advance past prefix using char count (avoids UTF-8 lowercasing length mismatches)
    let prefix_chars = lower[..prefix_len].chars().count();
    let after: String = trimmed.chars().skip(prefix_chars).collect();
    let token: String = after
        .chars()
        .take_while(|c| !c.is_whitespace() && !matches!(c, '.' | ':' | '-' | '–' | '—'))
        .collect();
    if token.is_empty() {
        return None;
    }
    let valid_token = if allow_roman {
        token
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, 'I' | 'V' | 'X' | 'L' | 'C' | 'D' | 'M' | 'i' | 'v' | 'x' | 'l' | 'c' | 'd' | 'm'))
    } else {
        token.chars().all(|c| c.is_ascii_digit())
    };
    if !valid_token {
        return None;
    }

    let rest: String = after.chars().skip(token.chars().count()).collect();
    let has_explicit_sep = rest
        .chars()
        .next()
        .is_some_and(|c| matches!(c, '.' | ':' | '-' | '–' | '—'));
    // Avoid splitting ordinary prose sentences starting with "Điều 1 của hợp đồng này..."
    let looks_like_heading = has_explicit_sep
        || (rest.is_empty() && trimmed.chars().count() <= 40)
        || (rest.starts_with(' ')
            && trimmed.chars().count() <= 80
            && !trimmed.ends_with('.')
            && !lower.contains(" của "));

    looks_like_heading.then(|| (level, trimmed.to_string()))
}

/// Splits Markdown text by ATX Heading tree (`#`..`######`) and Vietnamese legal/SOP structural
/// anchors (`Chương`, `Mục`, `Điều`, `Khoản`), ignoring headings inside fenced code blocks,
/// preserving full ancestor breadcrumbs in `structural_path`.
pub fn chunk_markdown(text: &str, config: &ChunkerConfig) -> Vec<StructuredChunk> {
    let mut sections: Vec<(String, String, String)> = Vec::new();
    let mut heading_stack: Vec<(usize, String)> = Vec::new();
    let mut current_heading = "Overview".to_string();
    let mut current_path = "Overview".to_string();
    let mut current_body = String::new();
    let mut in_fence = false;
    let mut fence_marker = "";

    for line in text.lines() {
        let trimmed = line.trim_start();
        if in_fence {
            if trimmed.starts_with(fence_marker) {
                in_fence = false;
                fence_marker = "";
            }
            current_body.push_str(line);
            current_body.push('\n');
            continue;
        }
        if trimmed.starts_with("```") {
            in_fence = true;
            fence_marker = "```";
            current_body.push_str(line);
            current_body.push('\n');
            continue;
        }
        if trimmed.starts_with("~~~") {
            in_fence = true;
            fence_marker = "~~~";
            current_body.push_str(line);
            current_body.push('\n');
            continue;
        }

        if trimmed.starts_with('#') {
            let hashes = trimmed.chars().take_while(|c| *c == '#').count();
            let rest = trimmed[hashes..].trim();
            if (1..=6).contains(&hashes)
                && !rest.is_empty()
                && trimmed.chars().nth(hashes) == Some(' ')
            {
                flush_word_section(&mut sections, &current_path, &current_heading, &current_body);
                current_body.clear();

                while heading_stack.last().is_some_and(|(lvl, _)| *lvl >= hashes) {
                    heading_stack.pop();
                }
                heading_stack.push((hashes, rest.to_string()));
                current_heading = rest.to_string();
                current_path = heading_stack
                    .iter()
                    .map(|(_, h)| h.as_str())
                    .collect::<Vec<_>>()
                    .join(" > ");
                continue;
            }
        } else if let Some((lvl, anchor_heading)) = parse_vietnamese_legal_anchor(trimmed) {
            flush_word_section(&mut sections, &current_path, &current_heading, &current_body);
            current_body.clear();

            while heading_stack.last().is_some_and(|(l, _)| *l >= lvl) {
                heading_stack.pop();
            }
            heading_stack.push((lvl, anchor_heading.clone()));
            current_heading = anchor_heading;
            current_path = heading_stack
                .iter()
                .map(|(_, h)| h.as_str())
                .collect::<Vec<_>>()
                .join(" > ");
            continue;
        }
        current_body.push_str(line);
        current_body.push('\n');
    }

    flush_word_section(&mut sections, &current_path, &current_heading, &current_body);

    // If a document consisted solely of headings/anchors with no body text, emit the headings.
    if sections.is_empty() && !heading_stack.is_empty() {
        let path = heading_stack
            .iter()
            .map(|(_, h)| h.as_str())
            .collect::<Vec<_>>()
            .join(" > ");
        if let Some((_, last_h)) = heading_stack.last() {
            sections.push((path.clone(), last_h.clone(), path));
        }
    }

    finalize_prose_sections(sections, config, "markdown")
}

fn is_markdown_table_row(line: &str) -> bool {
    let t = line.trim();
    t.starts_with('|') && t.ends_with('|') && t.len() >= 3
}

fn is_markdown_table_separator(line: &str) -> bool {
    let t = line.trim();
    if !is_markdown_table_row(t) {
        return false;
    }
    let inner = &t[1..t.len() - 1];
    let cells: Vec<&str> = inner.split('|').map(str::trim).collect();
    !cells.is_empty()
        && cells
            .iter()
            .all(|c| !c.is_empty() && c.chars().all(|ch| matches!(ch, '-' | ':')))
}

enum SectionBlock {
    Prose(String),
    Table {
        header: String,
        separator: String,
        rows: Vec<String>,
    },
}

fn parse_section_blocks(body: &str) -> Vec<SectionBlock> {
    let lines: Vec<&str> = body.lines().collect();
    let mut blocks: Vec<SectionBlock> = Vec::new();
    let mut prose_lines: Vec<&str> = Vec::new();
    let mut i = 0usize;

    while i < lines.len() {
        if i + 1 < lines.len()
            && is_markdown_table_row(lines[i])
            && is_markdown_table_separator(lines[i + 1])
        {
            if !prose_lines.is_empty() {
                let text = prose_lines.join("\n");
                if !text.trim().is_empty() {
                    blocks.push(SectionBlock::Prose(text.trim().to_string()));
                }
                prose_lines.clear();
            }
            let header = lines[i].trim().to_string();
            let separator = lines[i + 1].trim().to_string();
            let mut rows = Vec::new();
            i += 2;
            while i < lines.len() && is_markdown_table_row(lines[i]) {
                rows.push(lines[i].trim().to_string());
                i += 1;
            }
            blocks.push(SectionBlock::Table {
                header,
                separator,
                rows,
            });
            continue;
        }
        prose_lines.push(lines[i]);
        i += 1;
    }

    if !prose_lines.is_empty() {
        let text = prose_lines.join("\n");
        if !text.trim().is_empty() {
            blocks.push(SectionBlock::Prose(text.trim().to_string()));
        }
    }
    blocks
}

fn split_table_with_repeated_header(
    header: &str,
    separator: &str,
    rows: &[String],
    max_chars: usize,
    max_tokens: usize,
) -> Vec<String> {
    let full = if rows.is_empty() {
        format!("{header}\n{separator}")
    } else {
        format!("{header}\n{separator}\n{}", rows.join("\n"))
    };
    if full.chars().count() <= max_chars && estimate_tokens(&full) <= max_tokens {
        return vec![full];
    }

    let mut chunks = Vec::new();
    let header_block = format!("{header}\n{separator}");
    let mut current = header_block.clone();
    let mut row_count = 0usize;

    for row in rows {
        let candidate = format!("{current}\n{row}");
        let over_budget =
            candidate.chars().count() > max_chars || estimate_tokens(&candidate) > max_tokens;
        if row_count > 0 && over_budget {
            chunks.push(current);
            current = format!("{header_block}\n{row}");
            row_count = 1;
        } else {
            current = candidate;
            row_count += 1;
        }
    }
    if row_count > 0 || chunks.is_empty() {
        chunks.push(current);
    }
    chunks
}

fn finalize_prose_sections(
    sections: Vec<(String, String, String)>,
    config: &ChunkerConfig,
    source_kind: &str,
) -> Vec<StructuredChunk> {
    let max_chars = config.effective_max_chars();
    let max_tokens = DEFAULT_MAX_CHUNK_TOKENS;
    let overlap = config.prose_overlap_chars.min(max_chars / 2);
    let mut out = Vec::new();

    for (structural_path, heading, body) in sections {
        let blocks = parse_section_blocks(&body);
        let mut parts: Vec<String> = Vec::new();

        // Keep short combined sections (prose + small table) together when they fit comfortably.
        let total_chars = body.chars().count();
        let total_tokens = estimate_tokens(&body);
        if total_chars <= max_chars && total_tokens <= max_tokens {
            if !body.trim().is_empty() {
                parts.push(body.trim().to_string());
            }
        } else {
            for block in blocks {
                match block {
                    SectionBlock::Prose(p) => {
                        let eff_max = safe_char_budget(&p, max_chars, max_tokens);
                        let eff_overlap = overlap.min(eff_max / 2);
                        parts.extend(split_text_with_overlap(&p, eff_max, eff_overlap));
                    }
                    SectionBlock::Table {
                        header,
                        separator,
                        rows,
                    } => {
                        parts.extend(split_table_with_repeated_header(
                            &header, &separator, &rows, max_chars, max_tokens,
                        ));
                    }
                }
            }
        }

        let total_parts = parts.len();
        for (part_idx, part_body) in parts.into_iter().enumerate() {
            let chunk_heading = if total_parts > 1 {
                format!("{heading} (part {}/{total_parts})", part_idx + 1)
            } else {
                heading.clone()
            };
            let meta = serde_json::json!({
                "source": source_kind,
                "part": part_idx + 1,
                "total_parts": total_parts,
                "token_estimate": estimate_tokens(&part_body),
            })
            .to_string();
            out.push(StructuredChunk::new(
                out.len(),
                structural_path.clone(),
                chunk_heading,
                part_body,
                Some(meta),
            ));
        }
    }

    out
}

// ============================================================================
// 2. Excel / Spreadsheet (`gridcraft-cli`) Sheet & Row-Group Chunker
// ============================================================================

/// Metadata for a single sheet discovered from `gridcraft-cli info <file> --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridSheetInfo {
    pub name: String,
    pub used_range: Option<String>,
    pub freeze_row: Option<usize>,
    pub visible: bool,
}

/// Parses `gridcraft-cli info <file> --json` output into sheet descriptors.
pub fn parse_grid_info_json(info_json: &str) -> Result<Vec<GridSheetInfo>> {
    let root: Value = serde_json::from_str(info_json)?;
    let sheets = root
        .get("sheets")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            KnowledgeError::InvalidBundle(
                "gridcraft-cli info JSON missing `sheets` array".to_string(),
            )
        })?;

    let mut out = Vec::with_capacity(sheets.len());
    for sheet in sheets {
        let Some(name) = sheet.get("name").and_then(Value::as_str) else {
            continue;
        };
        let used_range = sheet
            .get("usedRange")
            .or_else(|| sheet.get("used_range"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let freeze_row = sheet
            .get("freeze")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(Value::as_u64)
            .map(|r| r as usize)
            .filter(|&r| r > 0);
        let visibility = sheet
            .get("visibility")
            .and_then(Value::as_str)
            .unwrap_or("visible")
            .to_ascii_lowercase();
        let visible = visibility == "visible";

        out.push(GridSheetInfo {
            name: name.to_string(),
            used_range,
            freeze_row,
            visible,
        });
    }
    Ok(out)
}

/// Splits a single spreadsheet sheet's CSV output into logical row groups (default 30 rows/chunk),
/// repeating the header row(s) at the top of EVERY chunk.
///
/// `structural_path` format: `{sheet_name} > Rows {start}-{end}` (1-indexed data rows).
pub fn chunk_grid_sheet_csv(
    sheet_name: &str,
    csv_text: &str,
    freeze_row: Option<usize>,
    config: &ChunkerConfig,
) -> Vec<StructuredChunk> {
    chunk_delimited_sheet(sheet_name, csv_text, ',', freeze_row, config)
}

/// Splits CSV or TSV text into header-repeating row-group chunks.
pub fn chunk_delimited_sheet(
    sheet_name: &str,
    text: &str,
    delimiter: char,
    freeze_row: Option<usize>,
    config: &ChunkerConfig,
) -> Vec<StructuredChunk> {
    let rows = parse_delimited_rows(text, delimiter);
    let non_empty_rows: Vec<Vec<String>> = rows
        .into_iter()
        .filter(|r| r.iter().any(|c| !c.trim().is_empty()))
        .collect();

    if non_empty_rows.is_empty() {
        return Vec::new();
    }

    let header_count = freeze_row
        .filter(|&f| f > 0 && f < non_empty_rows.len())
        .map(|f| f.min(5))
        .unwrap_or(1);

    let header_rows = &non_empty_rows[..header_count];
    let data_rows = &non_empty_rows[header_count..];

    let rendered_headers: Vec<String> = header_rows.iter().map(|r| format_csv_row(r)).collect();
    let header_block = rendered_headers.join("\n");

    let safe_sheet = if sheet_name.trim().is_empty() {
        "Sheet1"
    } else {
        sheet_name.trim()
    };

    if data_rows.is_empty() {
        let path = format!("{safe_sheet} > Rows 1-{}", header_rows.len());
        let heading = format!("{safe_sheet} (Header)");
        let meta = serde_json::json!({
            "source": "grid",
            "sheet": safe_sheet,
            "row_start": 1,
            "row_end": header_rows.len(),
            "header_rows": header_count,
        })
        .to_string();
        return vec![StructuredChunk::new(
            0,
            path,
            heading,
            format!("Sheet: {safe_sheet}\n{header_block}"),
            Some(meta),
        )];
    }

    let rows_per_chunk = config.effective_grid_rows();
    let mut chunks = Vec::new();

    for (group_idx, group) in data_rows.chunks(rows_per_chunk).enumerate() {
        let start_row = group_idx * rows_per_chunk + 1;
        let end_row = start_row + group.len() - 1;
        let structural_path = format!("{safe_sheet} > Rows {start_row}-{end_row}");
        let heading = format!("{safe_sheet} (Rows {start_row}-{end_row})");

        let mut content = String::new();
        content.push_str(&format!("Sheet: {safe_sheet}\n"));
        content.push_str(&header_block);
        for row in group {
            content.push('\n');
            content.push_str(&format_csv_row(row));
        }

        let meta = serde_json::json!({
            "source": "grid",
            "sheet": safe_sheet,
            "row_start": start_row,
            "row_end": end_row,
            "header_rows": header_count,
        })
        .to_string();

        chunks.push(StructuredChunk::new(
            chunks.len(),
            structural_path,
            heading,
            content,
            Some(meta),
        ));
    }

    chunks
}

/// Pure-Rust RFC-4180 delimited row parser (supports quoted fields, escaped quotes, embedded newlines).
pub fn parse_delimited_rows(input: &str, delimiter: char) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut current_row: Vec<String> = Vec::new();
    let mut current_field = String::new();
    let mut in_quotes = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    current_field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                current_field.push(ch);
            }
        } else if ch == '"' && current_field.is_empty() {
            in_quotes = true;
        } else if ch == delimiter {
            current_row.push(current_field.trim().to_string());
            current_field.clear();
        } else if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            current_row.push(current_field.trim().to_string());
            current_field.clear();
            rows.push(std::mem::take(&mut current_row));
        } else if ch == '\n' {
            current_row.push(current_field.trim().to_string());
            current_field.clear();
            rows.push(std::mem::take(&mut current_row));
        } else {
            current_field.push(ch);
        }
    }

    if !current_field.is_empty() || !current_row.is_empty() {
        current_row.push(current_field.trim().to_string());
        rows.push(current_row);
    }

    rows
}

fn format_csv_row(cells: &[String]) -> String {
    cells
        .iter()
        .map(|cell| {
            let clean = cell.replace('\n', " ");
            if clean.contains(',') || clean.contains('"') {
                format!("\"{}\"", clean.replace('"', "\"\""))
            } else {
                clean
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

// ============================================================================
// 3. PowerPoint (`deckcraft-cli info` + batched `slide.inspect`) Chunker
// ============================================================================

/// Structured representation of a single slide extracted from `deckcraft-cli`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeckSlideData {
    /// 0-based slide index from `deckcraft-cli`.
    pub index: usize,
    pub title: String,
    pub body_texts: Vec<String>,
    pub tables: Vec<Vec<Vec<String>>>,
    pub notes: String,
}

/// Parses `deckcraft-cli info <file>` JSON into initial slide skeletons (index, title, notes).
pub fn parse_deck_info_json(info_json: &str) -> Result<Vec<DeckSlideData>> {
    let root: Value = serde_json::from_str(info_json)?;
    let slides = root
        .get("slides")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            KnowledgeError::InvalidBundle(
                "deckcraft-cli info JSON missing `slides` array".to_string(),
            )
        })?;

    let mut out = Vec::with_capacity(slides.len());
    for (fallback_idx, slide) in slides.iter().enumerate() {
        let index = slide
            .get("index")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(fallback_idx);
        let title = slide
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        let notes = slide
            .get("notes")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();

        out.push(DeckSlideData {
            index,
            title,
            body_texts: Vec::new(),
            tables: Vec::new(),
            notes,
        });
    }
    Ok(out)
}

/// Parses batched `deckcraft-cli run --in <file> --print --cmd-file <cmds.txt>` stdout
/// (lines of `slide.inspect → {json}` or `slide.inspect -> {json}` or raw JSON) and merges
/// them with the `info` slide skeletons.
pub fn parse_deck_batch_inspect_stdout(
    batch_stdout: &str,
    info_slides: &[DeckSlideData],
) -> Vec<DeckSlideData> {
    let mut by_index: BTreeMap<usize, DeckSlideData> = BTreeMap::new();
    for s in info_slides {
        by_index.insert(s.index, s.clone());
    }

    let mut next_fallback_idx = 0usize;
    for raw_line in batch_stdout.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let json_slice = if let Some(pos) = line.find('{') {
            &line[pos..]
        } else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(json_slice) else {
            continue;
        };

        let idx = val
            .get("index")
            .or_else(|| val.get("slideIndex"))
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(next_fallback_idx);
        next_fallback_idx = idx + 1;

        let entry = by_index.entry(idx).or_insert_with(|| DeckSlideData {
            index: idx,
            ..Default::default()
        });

        if let Some(t) = val.get("title").and_then(Value::as_str)
            && !t.trim().is_empty()
        {
            entry.title = t.trim().to_string();
        }

        // Speaker notes (`notes` or `notesBody`)
        for key in ["notes", "notesBody"] {
            if let Some(n) = val.get(key).and_then(Value::as_str) {
                let nt = n.trim();
                if !nt.is_empty() && !entry.notes.contains(nt) {
                    if !entry.notes.is_empty() {
                        entry.notes.push('\n');
                    }
                    entry.notes.push_str(nt);
                }
            }
        }

        // Shapes (title placeholder, text/bullets, and `table.cells`)
        if let Some(shapes) = val.get("shapes").and_then(Value::as_array) {
            for shape in shapes {
                let placeholder = shape
                    .get("placeholder")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_ascii_lowercase();

                if let Some(text) = shape.get("text").and_then(Value::as_str) {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        if (placeholder == "title" || placeholder == "ctrtitle")
                            && entry.title.is_empty()
                        {
                            entry.title = trimmed.to_string();
                        } else if trimmed != entry.title {
                            entry.body_texts.push(trimmed.to_string());
                        }
                    }
                }

                if let Some(table_cells) = shape
                    .get("table")
                    .and_then(|t| t.get("cells"))
                    .and_then(Value::as_array)
                {
                    let mut parsed_table: Vec<Vec<String>> = Vec::new();
                    for row in table_cells {
                        if let Some(row_cells) = row.as_array() {
                            let row_vals: Vec<String> = row_cells
                                .iter()
                                .map(|c| {
                                    c.as_str()
                                        .or_else(|| c.get("text").and_then(Value::as_str))
                                        .unwrap_or_default()
                                        .trim()
                                        .replace('\n', " ")
                                })
                                .collect();
                            if row_vals.iter().any(|s| !s.is_empty()) {
                                parsed_table.push(row_vals);
                            }
                        }
                    }
                    if !parsed_table.is_empty() {
                        entry.tables.push(parsed_table);
                    }
                }
            }
        }
    }

    by_index.into_values().collect()
}

/// Converts PowerPoint slides into structure-aware chunks where **1 Slide = 1 independent chunk**.
///
/// `structural_path` format: `Slide {X}: {title}` (1-based slide number).
pub fn chunk_deck_slides(slides: &[DeckSlideData]) -> Vec<StructuredChunk> {
    let mut chunks = Vec::with_capacity(slides.len());

    for slide in slides {
        let slide_num = slide.index + 1;
        let title_clean = slide.title.trim();
        let structural_path = if title_clean.is_empty() {
            format!("Slide {slide_num}")
        } else {
            format!("Slide {slide_num}: {title_clean}")
        };
        let heading = structural_path.clone();

        let mut parts: Vec<String> = Vec::new();
        if !title_clean.is_empty() {
            parts.push(format!("# {title_clean}"));
        }
        for body in &slide.body_texts {
            let trimmed = body.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed.to_string());
            }
        }
        for table in &slide.tables {
            if let Some(first_row) = table.first() {
                let col_count = table.iter().map(Vec::len).max().unwrap_or(first_row.len());
                if col_count > 0 {
                    let mut rendered_rows: Vec<String> = Vec::with_capacity(table.len() + 1);
                    for (r_idx, r) in table.iter().enumerate() {
                        let mut cells = r.clone();
                        cells.resize(col_count, String::new());
                        rendered_rows.push(format!("| {} |", cells.join(" | ")));
                        if r_idx == 0 {
                            let sep = vec!["---"; col_count].join(" | ");
                            rendered_rows.push(format!("| {sep} |"));
                        }
                    }
                    parts.push(rendered_rows.join("\n"));
                }
            }
        }
        if !slide.notes.trim().is_empty() {
            parts.push(format!("[Speaker Notes]\n{}", slide.notes.trim()));
        }

        let content = parts.join("\n\n");
        if content.trim().is_empty() {
            continue;
        }

        let meta = serde_json::json!({
            "source": "deck",
            "slide_index": slide.index,
            "slide_number": slide_num,
            "has_notes": !slide.notes.trim().is_empty(),
            "table_count": slide.tables.len(),
        })
        .to_string();

        chunks.push(StructuredChunk::new(
            chunks.len(),
            structural_path,
            heading,
            content,
            Some(meta),
        ));
    }

    chunks
}

// ============================================================================
// 4. PDF (`pdfcraft-cli`) Page/Section Chunker with 10–15% Overlap
// ============================================================================

/// A single extracted PDF page (1-based page number).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PdfPageInput {
    pub page_number: usize,
    pub text: String,
}

/// A PDF outline/bookmark entry mapping a section title to a 1-based starting page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PdfBookmark {
    pub title: String,
    pub page_number: usize,
}

/// Splits `pdfcraft-cli text <file>` output (form-feed `\f` delimited) into 1-based pages.
pub fn parse_pdf_formfeed_text(raw_text: &str) -> Vec<PdfPageInput> {
    raw_text
        .split('\u{000C}')
        .enumerate()
        .filter_map(|(idx, page_txt)| {
            let trimmed = page_txt.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(PdfPageInput {
                    page_number: idx + 1,
                    text: trimmed.to_string(),
                })
            }
        })
        .collect()
}

/// Parses `pdfcraft-cli run --script <steps.json> --report` JSON output for bookmarks and per-page text.
pub fn parse_pdf_script_report(report_json: &str) -> Result<(Vec<PdfPageInput>, Vec<PdfBookmark>)> {
    let root: Value = serde_json::from_str(report_json)?;
    let mut bookmarks: Vec<PdfBookmark> = Vec::new();
    let mut pages_map: BTreeMap<usize, String> = BTreeMap::new();

    let steps = root
        .get("steps")
        .or_else(|| root.get("results"))
        .and_then(Value::as_array)
        .or_else(|| root.as_array());

    if let Some(step_list) = steps {
        for step in step_list {
            let tool = step
                .get("tool")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let result = step
                .get("result")
                .or_else(|| step.get("output"))
                .unwrap_or(step);

            if tool == "bookmark_list" {
                collect_pdf_bookmarks(result, &mut bookmarks);
            } else if tool == "text_extract" {
                collect_pdf_extracted_pages(result, &mut pages_map);
            }
        }
    }

    let pages = pages_map
        .into_iter()
        .filter(|(_, text)| !text.trim().is_empty())
        .map(|(page_number, text)| PdfPageInput { page_number, text })
        .collect();

    Ok((pages, bookmarks))
}

fn collect_pdf_bookmarks(val: &Value, out: &mut Vec<PdfBookmark>) {
    if let Some(arr) = val
        .get("bookmarks")
        .or_else(|| val.get("items"))
        .and_then(Value::as_array)
        .or_else(|| val.as_array())
    {
        for item in arr {
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim();
            let page = item
                .get("page")
                .or_else(|| item.get("page_number"))
                .and_then(Value::as_u64)
                .map(|p| p as usize);
            if !title.is_empty()
                && let Some(page_number) = page
                && page_number > 0
            {
                out.push(PdfBookmark {
                    title: title.to_string(),
                    page_number,
                });
            }
            if let Some(children) = item.get("children") {
                collect_pdf_bookmarks(children, out);
            }
        }
    }
}

fn collect_pdf_extracted_pages(val: &Value, pages_map: &mut BTreeMap<usize, String>) {
    if let Some(arr) = val
        .get("pages")
        .and_then(Value::as_array)
        .or_else(|| val.as_array())
    {
        for (idx, item) in arr.iter().enumerate() {
            let page_num = item
                .get("page")
                .or_else(|| item.get("page_number"))
                .and_then(Value::as_u64)
                .map(|p| p as usize)
                .unwrap_or(idx + 1);
            let text = item
                .get("text")
                .or_else(|| item.get("content"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim();
            if !text.is_empty() {
                pages_map.insert(page_num, text.to_string());
            }
        }
    } else if let Some(text) = val.get("text").and_then(Value::as_str) {
        for p in parse_pdf_formfeed_text(text) {
            pages_map.insert(p.page_number, p.text);
        }
    }
}

/// Splits PDF pages by page/section boundaries (`Page X` / `Page X > Section`) with
/// **10–15% overlap** between consecutive chunks (both intra-page and cross-page).
pub fn chunk_pdf_pages(
    pages: &[PdfPageInput],
    bookmarks: &[PdfBookmark],
    config: &ChunkerConfig,
) -> Vec<StructuredChunk> {
    let max_chars = config.effective_max_chars();
    let overlap_ratio = config.effective_pdf_overlap_ratio();
    let intra_overlap_chars = ((max_chars as f64) * overlap_ratio).round() as usize;

    let mut sorted_bookmarks = bookmarks.to_vec();
    sorted_bookmarks.sort_by_key(|b| b.page_number);

    let mut raw_chunks: Vec<(usize, Option<String>, String)> = Vec::new();

    for page in pages {
        let trimmed = page.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let section = active_bookmark_for_page(page.page_number, &sorted_bookmarks);
        let eff_max = safe_char_budget(trimmed, max_chars, DEFAULT_MAX_CHUNK_TOKENS);
        let eff_overlap = ((eff_max as f64) * overlap_ratio).round() as usize;
        let parts = split_text_with_overlap(trimmed, eff_max, eff_overlap.max(intra_overlap_chars.min(eff_max / 2)));
        for part in parts {
            raw_chunks.push((page.page_number, section.clone(), part));
        }
    }

    // Apply 10–15% cross-page overlap between consecutive chunks from different pages
    // so sentences split across page breaks remain retrievable in the following chunk.
    let mut out: Vec<StructuredChunk> = Vec::with_capacity(raw_chunks.len());
    let mut prev_body: Option<String> = None;
    let mut prev_page: Option<usize> = None;

    for (idx, (page_num, section, body)) in raw_chunks.into_iter().enumerate() {
        let final_body = if let (Some(pb), Some(pp)) = (&prev_body, prev_page)
            && pp != page_num
        {
            let target_overlap = (((pb.chars().count().min(body.chars().count())) as f64)
                * overlap_ratio)
                .round() as usize;
            let tail = extract_trailing_overlap_chars(pb, target_overlap.max(1));
            if !tail.is_empty() && !body.starts_with(&tail) {
                format!("{tail}\n{body}")
            } else {
                body.clone()
            }
        } else {
            body.clone()
        };

        prev_body = Some(body);
        prev_page = Some(page_num);

        let structural_path = match &section {
            Some(sec) if !sec.is_empty() => format!("Page {page_num} > {sec}"),
            _ => format!("Page {page_num}"),
        };
        let heading = structural_path.clone();
        let meta = serde_json::json!({
            "source": "pdf",
            "page": page_num,
            "section": section,
            "overlap_ratio": overlap_ratio,
        })
        .to_string();

        out.push(StructuredChunk::new(
            idx,
            structural_path,
            heading,
            final_body,
            Some(meta),
        ));
    }

    out
}

fn active_bookmark_for_page(page_number: usize, sorted_bookmarks: &[PdfBookmark]) -> Option<String> {
    let mut active: Option<&PdfBookmark> = None;
    for bm in sorted_bookmarks {
        if bm.page_number <= page_number {
            active = Some(bm);
        } else {
            break;
        }
    }
    active.map(|b| b.title.clone())
}

// ============================================================================
// Shared UTF-8-safe overlap text splitting helpers
// ============================================================================

/// Splits `text` into UTF-8-safe chunks of at most `max_chars` characters with
/// `overlap_chars` overlap between consecutive chunks.
pub fn split_text_with_overlap(
    text: &str,
    max_chars: usize,
    overlap_chars: usize,
) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let char_offsets: Vec<usize> = trimmed
        .char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(trimmed.len()))
        .collect();
    let total_chars = char_offsets.len().saturating_sub(1);

    if total_chars <= max_chars {
        return vec![trimmed.to_string()];
    }

    let effective_overlap = overlap_chars.min(max_chars / 2);
    let min_step_chars = (max_chars / 3).max(effective_overlap + 1);

    let mut chunks = Vec::new();
    let mut start_c = 0usize;

    while start_c < total_chars {
        let max_end_c = (start_c + max_chars).min(total_chars);
        let end_c = if max_end_c == total_chars {
            total_chars
        } else {
            let start_b = char_offsets[start_c];
            let max_end_b = char_offsets[max_end_c];
            let slice = &trimmed[start_b..max_end_b];
            let min_c = (start_c + min_step_chars).min(max_end_c);
            let min_rel_b = char_offsets[min_c] - start_b;

            let break_rel_b = slice
                .rfind("\n\n")
                .filter(|&p| p >= min_rel_b)
                .or_else(|| slice.rfind('\n').filter(|&p| p >= min_rel_b))
                .or_else(|| slice.rfind(char::is_whitespace).filter(|&p| p >= min_rel_b));

            match break_rel_b {
                Some(rel_b) => char_offsets
                    .binary_search(&(start_b + rel_b))
                    .unwrap_or(max_end_c),
                None => max_end_c,
            }
        };

        let chunk = trimmed[char_offsets[start_c]..char_offsets[end_c]].trim();
        if !chunk.is_empty() {
            chunks.push(chunk.to_string());
        }

        if end_c >= total_chars {
            break;
        }

        let mut next_start_c = end_c.saturating_sub(effective_overlap);
        if next_start_c <= start_c {
            next_start_c = end_c;
        }
        start_c = next_start_c;
    }

    chunks
}

fn extract_trailing_overlap_chars(text: &str, overlap_chars: usize) -> String {
    if overlap_chars == 0 || text.is_empty() {
        return String::new();
    }
    let char_offsets: Vec<usize> = text
        .char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(text.len()))
        .collect();
    let total_chars = char_offsets.len().saturating_sub(1);
    let start_c = total_chars.saturating_sub(overlap_chars);
    let raw_tail = &text[char_offsets[start_c]..];

    // Snap forward to the first whitespace boundary if it's within the first 25% of the tail
    // so we don't slice mid-word while keeping the overlap ratio inside 10–15%.
    if start_c > 0
        && let Some(ws_pos) = raw_tail.find(char::is_whitespace)
        && ws_pos < raw_tail.len() / 4
    {
        return raw_tail[ws_pos..].trim().to_string();
    }
    raw_tail.trim().to_string()
}
