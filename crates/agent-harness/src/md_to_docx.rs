use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const DEFAULT_PAGE_WIDTH_DXA: u32 = 11_906; // A4 width (210 mm)
const DEFAULT_PAGE_HEIGHT_DXA: u32 = 16_838; // A4 height (297 mm)
const DEFAULT_MARGIN_DXA: u32 = 1_440; // 1 inch
const DEFAULT_CONTENT_WIDTH_DXA: u32 = DEFAULT_PAGE_WIDTH_DXA - 2 * DEFAULT_MARGIN_DXA; // 9026 DXA

const W_NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const R_NS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const REL_NUMBERING_TYPE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering";
const CT_NUMBERING: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml";
const CT_DOCUMENT_MAIN: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml";
const CT_TEMPLATE_MAIN: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.template.main+xml";

/// Options controlling Markdown-to-DOCX conversion.
#[derive(Debug, Clone)]
pub struct MarkdownToDocxOptions {
    /// Optional `.docx` or `.dotx` template file used strictly for styling (styles, theme,
    /// fonts, settings, headers/footers, and `<w:sectPr>` page layout). All placeholder body
    /// content in the template is discarded and replaced with the converted Markdown content.
    pub template_path: Option<PathBuf>,
    /// Optional document title metadata stored in `docProps/core.xml`.
    pub title: Option<String>,
    /// Optional header text when generating standalone documents without a template header.
    pub header_text: Option<String>,
    /// Whether to add a `Trang PAGE / NUMPAGES` footer in standalone mode (default: true).
    pub footer_page_numbers: bool,
    /// Base font name in standalone mode (default: `"Times New Roman"`).
    pub font_name: String,
    /// Base font size in points in standalone mode (default: `13.0`).
    pub font_size_pt: f32,
    /// Paragraph line spacing multiplier in standalone mode (default: `1.15`).
    pub line_spacing: f32,
}

impl Default for MarkdownToDocxOptions {
    fn default() -> Self {
        Self {
            template_path: None,
            title: None,
            header_text: None,
            footer_page_numbers: true,
            font_name: "Times New Roman".to_string(),
            font_size_pt: 13.0,
            line_spacing: 1.15,
        }
    }
}

/// Summary statistics returned after converting Markdown to `.docx`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownToDocxReport {
    pub output_path: PathBuf,
    pub bytes_written: usize,
    pub headings: usize,
    pub paragraphs: usize,
    pub list_items: usize,
    pub tables: usize,
    pub code_blocks: usize,
    pub blockquotes: usize,
    pub used_template: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TableAlign {
    Default,
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MdBlock {
    Heading {
        level: u8,
        text: String,
    },
    Paragraph {
        text: String,
    },
    ListItem {
        ordered: bool,
        level: u8,
        text: String,
    },
    Table {
        headers: Vec<String>,
        alignments: Vec<TableAlign>,
        rows: Vec<Vec<String>>,
    },
    Blockquote {
        paragraphs: Vec<String>,
    },
    CodeBlock {
        lang: Option<String>,
        lines: Vec<String>,
    },
    HorizontalRule,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InlineRun {
    text: String,
    bold: bool,
    italic: bool,
    code: bool,
    strike: bool,
    is_link: bool,
    is_break: bool,
}

impl InlineRun {
    fn line_break() -> Self {
        Self {
            text: String::new(),
            bold: false,
            italic: false,
            code: false,
            strike: false,
            is_link: false,
            is_break: true,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct InlineStyle {
    bold: bool,
    italic: bool,
    strike: bool,
    is_link: bool,
}

#[derive(Debug, Clone, Default)]
struct RenderCounts {
    headings: usize,
    paragraphs: usize,
    list_items: usize,
    tables: usize,
    code_blocks: usize,
    blockquotes: usize,
}

#[derive(Debug, Clone)]
struct RenderContext {
    bullet_num_id: u32,
    ordered_num_id: u32,
    content_width_dxa: u32,
    available_styles: HashSet<String>,
    font_name: String,
    half_points: u32,
    line_spacing_twips: u32,
    is_standalone: bool,
}

/// Converts a Markdown file on disk into a valid `.docx` document at `output_path`.
pub fn convert_markdown_file_to_docx(
    markdown_path: &Path,
    output_path: &Path,
    options: &MarkdownToDocxOptions,
) -> std::result::Result<MarkdownToDocxReport, String> {
    if !markdown_path.is_file() {
        return Err(format!(
            "markdown file not found: `{}`",
            markdown_path.display()
        ));
    }
    let raw = fs::read_to_string(markdown_path).map_err(|e| {
        format!(
            "failed to read markdown file `{}`: {e}",
            markdown_path.display()
        )
    })?;
    convert_markdown_to_docx(&raw, output_path, options)
}

/// Converts Markdown text into a valid `.docx` document at `output_path`.
///
/// When `options.template_path` is provided, the template `.docx`/`.dotx` is used strictly
/// for styling (styles, theme, fonts, settings, headers/footers, and page geometry); its
/// placeholder body paragraphs/tables are discarded and replaced with the full Markdown content.
pub fn convert_markdown_to_docx(
    markdown: &str,
    output_path: &Path,
    options: &MarkdownToDocxOptions,
) -> std::result::Result<MarkdownToDocxReport, String> {
    let cleaned = markdown.strip_prefix('\u{feff}').unwrap_or(markdown);
    if cleaned.trim().is_empty() {
        return Err("markdown content is empty; refusing to generate an empty .docx".to_string());
    }

    let blocks = parse_markdown_blocks(cleaned);
    if blocks.is_empty() {
        return Err(
            "markdown parsed to zero content blocks; refusing to generate an empty .docx"
                .to_string(),
        );
    }

    if let Some(parent) = output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "failed to create output directory `{}`: {e}",
                parent.display()
            )
        })?;
    }

    let (bytes, counts, used_template) = if let Some(ref tpl_path) = options.template_path {
        let (buf, cnt) = build_docx_from_template(&blocks, tpl_path, options)?;
        (buf, cnt, true)
    } else {
        let (buf, cnt) = build_standalone_docx(&blocks, options)?;
        (buf, cnt, false)
    };

    write_atomic(output_path, &bytes)?;

    Ok(MarkdownToDocxReport {
        output_path: output_path.to_path_buf(),
        bytes_written: bytes.len(),
        headings: counts.headings,
        paragraphs: counts.paragraphs,
        list_items: counts.list_items,
        tables: counts.tables,
        code_blocks: counts.code_blocks,
        blockquotes: counts.blockquotes,
        used_template,
    })
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::result::Result<(), String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("output.docx");
    let tmp_path = parent.join(format!(
        ".{file_name}.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let mut f = File::create(&tmp_path)
        .map_err(|e| format!("failed to create temp file `{}`: {e}", tmp_path.display()))?;
    if let Err(e) = f.write_all(bytes).and_then(|_| f.sync_all()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to write temp docx `{}`: {e}", tmp_path.display()));
    }
    drop(f);
    if let Err(rename_err) = fs::rename(&tmp_path, path) {
        // On Windows, renaming over an existing file can fail if target exists; remove then rename.
        if path.exists() {
            let _ = fs::remove_file(path);
            if let Err(e2) = fs::rename(&tmp_path, path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(format!(
                    "failed to move generated docx into `{}`: {e2} (initial: {rename_err})",
                    path.display()
                ));
            }
        } else {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!(
                "failed to move generated docx into `{}`: {rename_err}",
                path.display()
            ));
        }
    }
    Ok(())
}

// ============================================================================
// Markdown Block Parser
// ============================================================================

fn parse_markdown_blocks(input: &str) -> Vec<MdBlock> {
    let raw_lines: Vec<&str> = input.lines().collect();
    let mut i = skip_yaml_frontmatter(&raw_lines);
    let mut blocks = Vec::new();

    while i < raw_lines.len() {
        let line = raw_lines[i];
        let trimmed = line.trim();

        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // 1. Fenced code block (``` or ~~~)
        if let Some((fence_char, fence_len, lang)) = parse_fence_open(trimmed) {
            i += 1;
            let mut code_lines = Vec::new();
            while i < raw_lines.len() {
                let cur_trim = raw_lines[i].trim();
                if is_fence_close(cur_trim, fence_char, fence_len) {
                    i += 1;
                    break;
                }
                code_lines.push(raw_lines[i].to_string());
                i += 1;
            }
            blocks.push(MdBlock::CodeBlock {
                lang,
                lines: code_lines,
            });
            continue;
        }

        // 2. ATX Heading (# .. ######)
        if let Some((level, heading_text)) = parse_atx_heading(trimmed) {
            blocks.push(MdBlock::Heading {
                level,
                text: heading_text,
            });
            i += 1;
            continue;
        }

        // 3. Horizontal rule (---, ***, ___) — only when not a Setext underline for previous text
        if is_horizontal_rule(trimmed) {
            blocks.push(MdBlock::HorizontalRule);
            i += 1;
            continue;
        }

        // 4. GFM Pipe Table (header line + separator line)
        if i + 1 < raw_lines.len()
            && let Some(alignments) = parse_table_separator(raw_lines[i + 1])
            && let Some(headers) = parse_table_row(line, alignments.len())
        {
            i += 2;
            let mut rows = Vec::new();
            while i < raw_lines.len() {
                let row_line = raw_lines[i];
                let row_trim = row_line.trim();
                if row_trim.is_empty()
                    || !row_trim.contains('|')
                    || parse_atx_heading(row_trim).is_some()
                    || parse_fence_open(row_trim).is_some()
                {
                    break;
                }
                if let Some(cells) = parse_table_row(row_line, headers.len()) {
                    rows.push(cells);
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(MdBlock::Table {
                headers,
                alignments,
                rows,
            });
            continue;
        }

        // 5. Blockquote (> ...)
        if trimmed.starts_with('>') {
            let mut quote_paragraphs: Vec<String> = Vec::new();
            let mut cur_para = Vec::new();
            while i < raw_lines.len() {
                let qtrim = raw_lines[i].trim_start();
                if let Some(rest) = qtrim.strip_prefix('>') {
                    let inner = rest.strip_prefix(' ').unwrap_or(rest).trim_end();
                    if inner.trim().is_empty() {
                        if !cur_para.is_empty() {
                            quote_paragraphs.push(cur_para.join(" "));
                            cur_para.clear();
                        }
                    } else {
                        cur_para.push(inner.trim().to_string());
                    }
                    i += 1;
                } else {
                    break;
                }
            }
            if !cur_para.is_empty() {
                quote_paragraphs.push(cur_para.join(" "));
            }
            if !quote_paragraphs.is_empty() {
                blocks.push(MdBlock::Blockquote {
                    paragraphs: quote_paragraphs,
                });
            }
            continue;
        }

        // 6. List item (unordered or ordered)
        if let Some((ordered, level, first_text)) = parse_list_item(line) {
            let mut text = first_text;
            i += 1;
            // Attach indented continuation lines that are not new list items / blocks.
            while i < raw_lines.len() {
                let next = raw_lines[i];
                let next_trim = next.trim();
                if next_trim.is_empty() {
                    break;
                }
                let leading_spaces = count_indent_spaces(next);
                if leading_spaces < 2
                    || parse_list_item(next).is_some()
                    || parse_atx_heading(next_trim).is_some()
                    || parse_fence_open(next_trim).is_some()
                    || next_trim.starts_with('>')
                    || is_horizontal_rule(next_trim)
                {
                    break;
                }
                if !text.is_empty() {
                    text.push(' ');
                }
                text.push_str(next_trim);
                i += 1;
            }
            blocks.push(MdBlock::ListItem {
                ordered,
                level,
                text,
            });
            continue;
        }

        // 7. Setext heading (single text line followed by === or ---)
        if i + 1 < raw_lines.len()
            && let Some(level) = parse_setext_underline(raw_lines[i + 1].trim())
        {
            blocks.push(MdBlock::Heading {
                level,
                text: trimmed.to_string(),
            });
            i += 2;
            continue;
        }

        // 8. Paragraph (collect contiguous prose lines until blank line or next block construct)
        let mut para_lines: Vec<String> = Vec::new();
        while i < raw_lines.len() {
            let cur = raw_lines[i];
            let cur_trim = cur.trim();
            if cur_trim.is_empty() {
                break;
            }
            if !para_lines.is_empty() {
                if parse_atx_heading(cur_trim).is_some()
                    || parse_fence_open(cur_trim).is_some()
                    || cur_trim.starts_with('>')
                    || parse_list_item(cur).is_some()
                    || is_horizontal_rule(cur_trim)
                {
                    break;
                }
                if i + 1 < raw_lines.len()
                    && parse_table_separator(raw_lines[i + 1]).is_some()
                    && cur.contains('|')
                {
                    break;
                }
            }
            let hard_break = cur.ends_with("  ") || cur_trim.ends_with('\\');
            let cleaned_line = if let Some(stripped) = cur_trim.strip_suffix('\\') {
                stripped.trim_end().to_string()
            } else {
                cur_trim.to_string()
            };
            para_lines.push(if hard_break {
                format!("{cleaned_line}\n")
            } else {
                cleaned_line
            });
            i += 1;
        }

        let mut merged = String::new();
        for part in para_lines {
            if let Some(without_nl) = part.strip_suffix('\n') {
                merged.push_str(without_nl);
                merged.push('\n');
            } else {
                if !merged.is_empty() && !merged.ends_with('\n') {
                    merged.push(' ');
                }
                merged.push_str(&part);
            }
        }
        let final_text = merged.trim_end_matches('\n').to_string();
        if !final_text.trim().is_empty() {
            blocks.push(MdBlock::Paragraph { text: final_text });
        }
    }

    blocks
}

fn skip_yaml_frontmatter(lines: &[&str]) -> usize {
    if lines.len() < 3 || lines[0].trim() != "---" {
        return 0;
    }
    for (idx, line) in lines.iter().enumerate().skip(1).take(40) {
        let t = line.trim();
        if t == "---" || t == "..." {
            // Confirm at least one key: value line existed inside frontmatter.
            let has_kv = lines[1..idx].iter().any(|l| {
                let lt = l.trim();
                !lt.is_empty()
                    && !lt.starts_with('#')
                    && lt
                        .split_once(':')
                        .is_some_and(|(k, _)| !k.trim().is_empty() && !k.contains(' '))
            });
            if has_kv {
                return idx + 1;
            }
            return 0;
        }
    }
    0
}

fn parse_fence_open(trimmed: &str) -> Option<(char, usize, Option<String>)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    let rest = trimmed[count..].trim();
    if first == '`' && rest.contains('`') {
        return None;
    }
    let lang = if rest.is_empty() {
        None
    } else {
        rest.split_whitespace().next().map(str::to_string)
    };
    Some((first, count, lang))
}

fn is_fence_close(trimmed: &str, fence_char: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == fence_char).count();
    count >= min_len && trimmed[count..].trim().is_empty()
}

fn parse_atx_heading(trimmed: &str) -> Option<(u8, String)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.is_empty() && !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let mut text = rest.trim();
    // Strip optional closing ATX hashes preceded by whitespace.
    let trimmed_end = text.trim_end_matches('#');
    if trimmed_end.len() < text.len()
        && (trimmed_end.is_empty() || trimmed_end.ends_with(' ') || trimmed_end.ends_with('\t'))
    {
        text = trimmed_end.trim();
    }
    if text.is_empty() {
        return None;
    }
    Some((hashes as u8, text.to_string()))
}

fn parse_setext_underline(trimmed: &str) -> Option<u8> {
    if trimmed.len() < 3 {
        return None;
    }
    if trimmed.chars().all(|c| c == '=') {
        Some(1)
    } else if trimmed.chars().all(|c| c == '-') {
        Some(2)
    } else {
        None
    }
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.len() < 3 {
        return false;
    }
    let first = match compact.chars().next() {
        Some(c @ ('-' | '*' | '_')) => c,
        _ => return false,
    };
    compact.chars().all(|c| c == first)
}

fn count_indent_spaces(line: &str) -> usize {
    let mut spaces = 0usize;
    for ch in line.chars() {
        match ch {
            ' ' => spaces += 1,
            '\t' => spaces += 4,
            _ => break,
        }
    }
    spaces
}

fn parse_list_item(line: &str) -> Option<(bool, u8, String)> {
    let indent = count_indent_spaces(line);
    let trimmed = line.trim_start();
    let level = ((indent / 2).min(8)) as u8;

    // Unordered: `- `, `* `, `+ `
    if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))
    {
        let text = normalize_task_checkbox(rest.trim());
        return Some((false, level, text));
    }

    // Ordered: `1. `, `12) `
    let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 && digits <= 6 {
        let after_digits = &trimmed[digits..];
        if let Some(rest) = after_digits
            .strip_prefix(". ")
            .or_else(|| after_digits.strip_prefix(") "))
        {
            let text = normalize_task_checkbox(rest.trim());
            return Some((true, level, text));
        }
    }

    None
}

fn normalize_task_checkbox(text: &str) -> String {
    if let Some(rest) = text
        .strip_prefix("[x] ")
        .or_else(|| text.strip_prefix("[X] "))
    {
        format!("☑ {rest}")
    } else if let Some(rest) = text.strip_prefix("[ ] ") {
        format!("☐ {rest}")
    } else {
        text.to_string()
    }
}

fn split_pipe_cells(line: &str) -> Vec<String> {
    let mut s = line.trim();
    if let Some(stripped) = s.strip_prefix('|') {
        s = stripped;
    }
    if let Some(stripped) = s.strip_suffix('|')
        && !stripped.ends_with('\\')
    {
        s = stripped;
    }
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek() == Some(&'|') {
            current.push('|');
            chars.next();
        } else if ch == '|' {
            cells.push(current.trim().to_string());
            current.clear();
        } else {
            current.push(ch);
        }
    }
    cells.push(current.trim().to_string());
    cells
}

fn parse_table_separator(line: &str) -> Option<Vec<TableAlign>> {
    let trimmed = line.trim();
    if !trimmed.contains('|') && !trimmed.contains('-') {
        return None;
    }
    let cells = split_pipe_cells(trimmed);
    if cells.len() < 2 {
        return None;
    }
    let mut aligns = Vec::with_capacity(cells.len());
    for cell in cells {
        let c = cell.trim();
        if c.is_empty() {
            return None;
        }
        let left_colon = c.starts_with(':');
        let right_colon = c.ends_with(':');
        let inner = c.trim_matches(':');
        if inner.len() < 2 || !inner.chars().all(|ch| ch == '-') {
            return None;
        }
        let align = match (left_colon, right_colon) {
            (true, true) => TableAlign::Center,
            (false, true) => TableAlign::Right,
            (true, false) => TableAlign::Left,
            (false, false) => TableAlign::Default,
        };
        aligns.push(align);
    }
    Some(aligns)
}

fn parse_table_row(line: &str, expected_cols: usize) -> Option<Vec<String>> {
    if !line.contains('|') || expected_cols == 0 {
        return None;
    }
    let mut cells = split_pipe_cells(line);
    if cells.is_empty() {
        return None;
    }
    while cells.len() < expected_cols {
        cells.push(String::new());
    }
    if cells.len() > expected_cols {
        cells.truncate(expected_cols);
    }
    Some(cells)
}

// ============================================================================
// Markdown Inline Parser
// ============================================================================

fn parse_inline_runs(text: &str) -> Vec<InlineRun> {
    let mut out = Vec::new();
    parse_inline_rec(text, InlineStyle::default(), &mut out);
    merge_adjacent_runs(out)
}

fn parse_inline_rec(input: &str, style: InlineStyle, out: &mut Vec<InlineRun>) {
    let mut i = 0usize;
    let bytes = input.as_bytes();
    let mut buf = String::new();

    let flush = |buf: &mut String, style: InlineStyle, out: &mut Vec<InlineRun>| {
        if !buf.is_empty() {
            out.push(InlineRun {
                text: std::mem::take(buf),
                bold: style.bold,
                italic: style.italic,
                code: false,
                strike: style.strike,
                is_link: style.is_link,
                is_break: false,
            });
        }
    };

    while i < input.len() {
        let rest = &input[i..];

        // Hard newline inside paragraph
        if bytes[i] == b'\n' {
            flush(&mut buf, style, out);
            out.push(InlineRun::line_break());
            i += 1;
            continue;
        }

        // HTML line break tag <br> / <br/> / <br />
        if let Some(br_len) = match_html_br(rest) {
            flush(&mut buf, style, out);
            out.push(InlineRun::line_break());
            i += br_len;
            continue;
        }

        // Backslash escape
        if bytes[i] == b'\\' && i + 1 < input.len() {
            let next_ch = rest[1..].chars().next();
            if let Some(ch) = next_ch
                && matches!(
                    ch,
                    '\\' | '*' | '_' | '`' | '[' | ']' | '(' | ')' | '~' | '#' | '|' | '>' | '-'
                )
            {
                buf.push(ch);
                i += 1 + ch.len_utf8();
                continue;
            }
        }

        // Inline code (`...` or ``...``)
        if bytes[i] == b'`' {
            let tick_count = rest.bytes().take_while(|&b| b == b'`').count();
            let delim = &rest[..tick_count];
            if let Some(close_rel) = rest[tick_count..].find(delim) {
                let code_text = &rest[tick_count..tick_count + close_rel];
                flush(&mut buf, style, out);
                out.push(InlineRun {
                    text: code_text.to_string(),
                    bold: style.bold,
                    italic: style.italic,
                    code: true,
                    strike: style.strike,
                    is_link: style.is_link,
                    is_break: false,
                });
                i += tick_count + close_rel + tick_count;
                continue;
            }
        }

        // Image ![alt](url) -> render alt text cleanly
        if rest.starts_with("![")
            && let Some((label, _url, consumed)) = parse_md_link(&rest[1..])
        {
            let display = if label.is_empty() {
                "[Image]".to_string()
            } else {
                label
            };
            flush(&mut buf, style, out);
            parse_inline_rec(&display, style, out);
            i += 1 + consumed;
            continue;
        }

        // Link [label](url)
        if bytes[i] == b'['
            && let Some((label, url, consumed)) = parse_md_link(rest)
        {
            flush(&mut buf, style, out);
            let link_style = InlineStyle {
                is_link: true,
                ..style
            };
            let display = if label.trim().is_empty() {
                url
            } else {
                label
            };
            parse_inline_rec(&display, link_style, out);
            i += consumed;
            continue;
        }

        // Bold + Italic (***...*** or ___...___)
        if (rest.starts_with("***") || (rest.starts_with("___") && is_underscore_opener(input, i)))
            && let Some((inner, consumed)) = find_delimited_span(rest, &rest[..3], rest.starts_with("___"))
        {
            flush(&mut buf, style, out);
            let next_style = InlineStyle {
                bold: true,
                italic: true,
                ..style
            };
            parse_inline_rec(inner, next_style, out);
            i += consumed;
            continue;
        }

        // Bold (**...** or __...__)
        if (rest.starts_with("**") || (rest.starts_with("__") && is_underscore_opener(input, i)))
            && let Some((inner, consumed)) = find_delimited_span(rest, &rest[..2], rest.starts_with("__"))
        {
            flush(&mut buf, style, out);
            let next_style = InlineStyle {
                bold: true,
                ..style
            };
            parse_inline_rec(inner, next_style, out);
            i += consumed;
            continue;
        }

        // Strikethrough (~~...~~)
        if rest.starts_with("~~")
            && let Some((inner, consumed)) = find_delimited_span(rest, "~~", false)
        {
            flush(&mut buf, style, out);
            let next_style = InlineStyle {
                strike: true,
                ..style
            };
            parse_inline_rec(inner, next_style, out);
            i += consumed;
            continue;
        }

        // Italic (*...* or _..._)
        if (bytes[i] == b'*' || (bytes[i] == b'_' && is_underscore_opener(input, i)))
            && let Some((inner, consumed)) = find_delimited_span(rest, &rest[..1], bytes[i] == b'_')
        {
            flush(&mut buf, style, out);
            let next_style = InlineStyle {
                italic: true,
                ..style
            };
            parse_inline_rec(inner, next_style, out);
            i += consumed;
            continue;
        }

        let Some(ch) = rest.chars().next() else {
            break;
        };
        buf.push(ch);
        i += ch.len_utf8();
    }

    flush(&mut buf, style, out);
}

fn match_html_br(rest: &str) -> Option<usize> {
    let lower_prefix: String = rest.chars().take(7).collect::<String>().to_ascii_lowercase();
    for pat in ["<br/>", "<br />", "<br>"] {
        if lower_prefix.starts_with(pat) {
            return Some(pat.len());
        }
    }
    None
}

fn is_underscore_opener(full: &str, idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    full[..idx]
        .chars()
        .next_back()
        .is_none_or(|c| !c.is_alphanumeric())
}

fn find_delimited_span<'a>(
    rest: &'a str,
    delim: &str,
    word_boundary_close: bool,
) -> Option<(&'a str, usize)> {
    let dlen = delim.len();
    if rest.len() <= dlen * 2 || !rest.starts_with(delim) {
        return None;
    }
    let after_open = &rest[dlen..];
    // Opening delimiter must not be immediately followed by whitespace.
    if after_open.chars().next().is_some_and(char::is_whitespace) {
        return None;
    }
    let mut search_pos = 0usize;
    while let Some(rel) = after_open[search_pos..].find(delim) {
        let close_pos = search_pos + rel;
        let inner = &after_open[..close_pos];
        let after_close = &after_open[close_pos + dlen..];
        let valid_close_inner =
            !inner.is_empty() && !inner.chars().next_back().is_some_and(char::is_whitespace);
        let valid_boundary = !word_boundary_close
            || after_close
                .chars()
                .next()
                .is_none_or(|c| !c.is_alphanumeric());
        // Avoid matching the start of a longer delimiter run (e.g., `*` matching `**`).
        let not_longer_delim =
            !(dlen == 1 && after_close.starts_with(delim));
        if valid_close_inner && valid_boundary && not_longer_delim {
            return Some((inner, dlen + close_pos + dlen));
        }
        search_pos = close_pos + 1;
        while search_pos < after_open.len() && !after_open.is_char_boundary(search_pos) {
            search_pos += 1;
        }
    }
    None
}

fn parse_md_link(rest: &str) -> Option<(String, String, usize)> {
    if !rest.starts_with('[') {
        return None;
    }
    let mut depth = 0usize;
    let mut close_bracket = None;
    let mut chars = rest.char_indices();
    while let Some((idx, ch)) = chars.next() {
        if ch == '\\' {
            let _ = chars.next();
            continue;
        }
        if ch == '[' {
            depth += 1;
        } else if ch == ']' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                close_bracket = Some(idx);
                break;
            }
        }
    }
    let cb = close_bracket?;
    let after_bracket = &rest[cb + 1..];
    if !after_bracket.starts_with('(') {
        return None;
    }
    let mut p_depth = 0usize;
    let mut close_paren = None;
    for (idx, ch) in after_bracket.char_indices() {
        if ch == '(' {
            p_depth += 1;
        } else if ch == ')' {
            p_depth = p_depth.saturating_sub(1);
            if p_depth == 0 {
                close_paren = Some(idx);
                break;
            }
        }
    }
    let cp = close_paren?;
    let label = rest[1..cb].to_string();
    let url = after_bracket[1..cp].trim().to_string();
    let consumed = (cb + 1) + (cp + 1);
    Some((label, url, consumed))
}

fn merge_adjacent_runs(runs: Vec<InlineRun>) -> Vec<InlineRun> {
    let mut merged: Vec<InlineRun> = Vec::with_capacity(runs.len());
    for run in runs {
        if !run.is_break && run.text.is_empty() {
            continue;
        }
        if !run.is_break
            && let Some(prev) = merged.last_mut()
            && !prev.is_break
            && prev.bold == run.bold
            && prev.italic == run.italic
            && prev.code == run.code
            && prev.strike == run.strike
            && prev.is_link == run.is_link
        {
            prev.text.push_str(&run.text);
            continue;
        }
        merged.push(run);
    }
    merged
}

// ============================================================================
// OOXML Body Rendering
// ============================================================================

fn render_blocks_to_ooxml(blocks: &[MdBlock], ctx: &RenderContext) -> (String, RenderCounts) {
    let mut out = String::with_capacity(blocks.len() * 256);
    let mut counts = RenderCounts::default();

    for block in blocks {
        match block {
            MdBlock::Heading { level, text } => {
                counts.headings += 1;
                let lvl = (*level).clamp(1, 6);
                let style_id = format!("Heading{lvl}");
                out.push_str("<w:p><w:pPr>");
                if ctx.available_styles.contains(&style_id) {
                    out.push_str(&format!("<w:pStyle w:val=\"{style_id}\"/>"));
                }
                out.push_str("<w:keepNext/>");
                if ctx.is_standalone {
                    match lvl {
                        1 => out.push_str(
                            "<w:pBdr><w:bottom w:val=\"single\" w:sz=\"12\" w:space=\"4\" w:color=\"1F3864\"/></w:pBdr>",
                        ),
                        2 => out.push_str(
                            "<w:pBdr><w:bottom w:val=\"single\" w:sz=\"6\" w:space=\"3\" w:color=\"BFDBFE\"/></w:pBdr>",
                        ),
                        _ => {}
                    }
                }
                let (before, after, sz_half_pts) = heading_metrics(lvl, ctx.half_points);
                out.push_str(&format!(
                    "<w:spacing w:before=\"{before}\" w:after=\"{after}\" w:line=\"{}\" w:lineRule=\"auto\"/>",
                    ctx.line_spacing_twips
                ));
                out.push_str(&format!("<w:outlineLvl w:val=\"{}\"/>", lvl - 1));
                out.push_str("</w:pPr>");
                let heading_color = if ctx.is_standalone {
                    match lvl {
                        1 => Some("1F3864"),
                        2 => Some("2F5496"),
                        3 => Some("1F4E79"),
                        4 => Some("2F5496"),
                        _ => None,
                    }
                } else {
                    None
                };
                let runs = parse_inline_runs(text);
                render_runs(&runs, Some(sz_half_pts), true, heading_color, &mut out);
                out.push_str("</w:p>");
            }
            MdBlock::Paragraph { text } => {
                counts.paragraphs += 1;
                out.push_str("<w:p><w:pPr>");
                if ctx.available_styles.contains("Normal") {
                    out.push_str("<w:pStyle w:val=\"Normal\"/>");
                }
                if ctx.is_standalone {
                    out.push_str("<w:widowControl/>");
                }
                out.push_str(&format!(
                    "<w:spacing w:after=\"120\" w:line=\"{}\" w:lineRule=\"auto\"/>",
                    ctx.line_spacing_twips
                ));
                if ctx.is_standalone {
                    out.push_str("<w:jc w:val=\"both\"/>");
                }
                out.push_str("</w:pPr>");
                let runs = parse_inline_runs(text);
                render_runs(&runs, None, false, None, &mut out);
                out.push_str("</w:p>");
            }
            MdBlock::ListItem {
                ordered,
                level,
                text,
            } => {
                counts.list_items += 1;
                let num_id = if *ordered {
                    ctx.ordered_num_id
                } else {
                    ctx.bullet_num_id
                };
                let ilvl = (*level).min(8);
                let indent_left = 720 + (ilvl as u32) * 360;
                out.push_str("<w:p><w:pPr>");
                if ctx.available_styles.contains("ListParagraph") {
                    out.push_str("<w:pStyle w:val=\"ListParagraph\"/>");
                }
                out.push_str(&format!(
                    "<w:numPr><w:ilvl w:val=\"{ilvl}\"/><w:numId w:val=\"{num_id}\"/></w:numPr>"
                ));
                out.push_str(&format!(
                    "<w:spacing w:after=\"80\" w:line=\"{}\" w:lineRule=\"auto\"/>",
                    ctx.line_spacing_twips
                ));
                out.push_str(&format!(
                    "<w:ind w:left=\"{indent_left}\" w:hanging=\"360\"/>"
                ));
                out.push_str("</w:pPr>");
                let runs = parse_inline_runs(text);
                render_runs(&runs, None, false, None, &mut out);
                out.push_str("</w:p>");
            }
            MdBlock::Table {
                headers,
                alignments,
                rows,
            } => {
                counts.tables += 1;
                render_table_ooxml(headers, alignments, rows, ctx, &mut out);
            }
            MdBlock::Blockquote { paragraphs } => {
                counts.blockquotes += 1;
                for qtext in paragraphs {
                    out.push_str("<w:p><w:pPr>");
                    if ctx.available_styles.contains("Quote") {
                        out.push_str("<w:pStyle w:val=\"Quote\"/>");
                    }
                    out.push_str(
                        "<w:pBdr><w:left w:val=\"single\" w:sz=\"18\" w:space=\"8\" w:color=\"4472C4\"/></w:pBdr>",
                    );
                    out.push_str("<w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"F5F7FA\"/>");
                    out.push_str(&format!(
                        "<w:spacing w:before=\"60\" w:after=\"100\" w:line=\"{}\" w:lineRule=\"auto\"/>",
                        ctx.line_spacing_twips
                    ));
                    out.push_str("<w:ind w:left=\"420\" w:right=\"240\"/>");
                    out.push_str("</w:pPr>");
                    let runs = parse_inline_runs(qtext);
                    render_runs(&runs, None, false, Some("334155"), &mut out);
                    out.push_str("</w:p>");
                }
            }
            MdBlock::CodeBlock { lang: _, lines } => {
                counts.code_blocks += 1;
                let code_lines: &[String] = if lines.is_empty() {
                    &[String::new()]
                } else {
                    lines
                };
                for (idx, line) in code_lines.iter().enumerate() {
                    let before = if idx == 0 { 80 } else { 0 };
                    let after = if idx + 1 == code_lines.len() { 120 } else { 0 };
                    out.push_str("<w:p><w:pPr>");
                    out.push_str(
                        "<w:pBdr><w:left w:val=\"single\" w:sz=\"8\" w:space=\"6\" w:color=\"CBD5E1\"/></w:pBdr>",
                    );
                    out.push_str("<w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"F1F5F9\"/>");
                    out.push_str(&format!(
                        "<w:spacing w:before=\"{before}\" w:after=\"{after}\" w:line=\"240\" w:lineRule=\"auto\"/>"
                    ));
                    out.push_str("<w:ind w:left=\"240\" w:right=\"240\"/>");
                    out.push_str("</w:pPr>");
                    out.push_str(
                        "<w:r><w:rPr><w:rFonts w:ascii=\"Consolas\" w:hAnsi=\"Consolas\" w:cs=\"Consolas\"/><w:sz w:val=\"20\"/><w:szCs w:val=\"20\"/><w:color w:val=\"1E293B\"/></w:rPr>",
                    );
                    out.push_str("<w:t xml:space=\"preserve\">");
                    out.push_str(&escape_xml_text(line));
                    out.push_str("</w:t></w:r></w:p>");
                }
            }
            MdBlock::HorizontalRule => {
                out.push_str(
                    "<w:p><w:pPr><w:pBdr><w:bottom w:val=\"single\" w:sz=\"6\" w:space=\"1\" w:color=\"CBD5E1\"/></w:pBdr><w:spacing w:before=\"120\" w:after=\"120\"/></w:pPr></w:p>",
                );
            }
        }
    }

    (out, counts)
}

fn heading_metrics(level: u8, base_half_pts: u32) -> (u32, u32, u32) {
    match level {
        1 => (280, 140, (base_half_pts + 10).max(32)),
        2 => (240, 100, (base_half_pts + 6).max(28)),
        3 => (180, 80, (base_half_pts + 2).max(26)),
        4 => (140, 60, base_half_pts.max(24)),
        _ => (120, 60, base_half_pts.max(22)),
    }
}

fn render_runs(
    runs: &[InlineRun],
    force_sz_half_pts: Option<u32>,
    force_bold: bool,
    force_color: Option<&str>,
    out: &mut String,
) {
    for run in runs {
        if run.is_break {
            out.push_str("<w:r><w:br/></w:r>");
            continue;
        }
        let bold = force_bold || run.bold;
        let italic = run.italic;
        let strike = run.strike;
        let code = run.code;
        let is_link = run.is_link;

        out.push_str("<w:r>");
        let has_rpr = bold
            || italic
            || strike
            || code
            || is_link
            || force_sz_half_pts.is_some()
            || force_color.is_some();
        if has_rpr {
            out.push_str("<w:rPr>");
            if code {
                out.push_str(
                    "<w:rFonts w:ascii=\"Consolas\" w:hAnsi=\"Consolas\" w:cs=\"Consolas\"/>",
                );
            }
            if bold {
                out.push_str("<w:b/><w:bCs/>");
            }
            if italic {
                out.push_str("<w:i/><w:iCs/>");
            }
            if strike {
                out.push_str("<w:strike/>");
            }
            if is_link {
                out.push_str("<w:color w:val=\"0563C1\"/><w:u w:val=\"single\"/>");
            } else if let Some(color) = force_color {
                out.push_str(&format!("<w:color w:val=\"{color}\"/>"));
            }
            if let Some(sz) = force_sz_half_pts {
                out.push_str(&format!("<w:sz w:val=\"{sz}\"/><w:szCs w:val=\"{sz}\"/>"));
            } else if code {
                out.push_str("<w:sz w:val=\"20\"/><w:szCs w:val=\"20\"/>");
            }
            if code {
                out.push_str("<w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"F1F5F9\"/>");
            }
            out.push_str("</w:rPr>");
        }
        out.push_str("<w:t xml:space=\"preserve\">");
        out.push_str(&escape_xml_text(&run.text));
        out.push_str("</w:t></w:r>");
    }
}

fn render_table_ooxml(
    headers: &[String],
    alignments: &[TableAlign],
    rows: &[Vec<String>],
    ctx: &RenderContext,
    out: &mut String,
) {
    let col_count = headers.len().max(1);
    let col_widths = compute_table_column_widths(headers, rows, ctx.content_width_dxa);
    let total_w: u32 = col_widths.iter().sum();

    out.push_str("<w:tbl><w:tblPr>");
    if ctx.available_styles.contains("TableGrid") {
        out.push_str("<w:tblStyle w:val=\"TableGrid\"/>");
    }
    out.push_str(&format!("<w:tblW w:w=\"{total_w}\" w:type=\"dxa\"/>"));
    out.push_str("<w:tblLayout w:type=\"fixed\"/>");
    out.push_str(
        "<w:tblBorders>\
        <w:top w:val=\"single\" w:sz=\"6\" w:space=\"0\" w:color=\"94A3B8\"/>\
        <w:left w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
        <w:bottom w:val=\"single\" w:sz=\"6\" w:space=\"0\" w:color=\"94A3B8\"/>\
        <w:right w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
        <w:insideH w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
        <w:insideV w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
        </w:tblBorders>",
    );
    out.push_str(
        "<w:tblCellMar>\
        <w:top w:w=\"80\" w:type=\"dxa\"/>\
        <w:left w:w=\"120\" w:type=\"dxa\"/>\
        <w:bottom w:w=\"80\" w:type=\"dxa\"/>\
        <w:right w:w=\"120\" w:type=\"dxa\"/>\
        </w:tblCellMar>",
    );
    out.push_str("</w:tblPr><w:tblGrid>");
    for &w in &col_widths {
        out.push_str(&format!("<w:gridCol w:w=\"{w}\"/>"));
    }
    out.push_str("</w:tblGrid>");

    let cell_sz = ctx.half_points.saturating_sub(2).max(20);

    // Header row
    out.push_str("<w:tr><w:trPr><w:tblHeader/><w:cantSplit/></w:trPr>");
    for c in 0..col_count {
        let cell_text = headers.get(c).map(String::as_str).unwrap_or("");
        let align = alignments.get(c).copied().unwrap_or(TableAlign::Default);
        let w = col_widths[c];
        out.push_str(&format!(
            "<w:tc><w:tcPr><w:tcW w:w=\"{w}\" w:type=\"dxa\"/><w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"D9E2F3\"/><w:vAlign w:val=\"center\"/></w:tcPr>"
        ));
        out.push_str("<w:p><w:pPr>");
        push_table_jc(align, out);
        out.push_str("<w:spacing w:before=\"20\" w:after=\"20\" w:line=\"240\" w:lineRule=\"auto\"/>");
        out.push_str("</w:pPr>");
        let runs = parse_inline_runs(cell_text);
        render_runs(&runs, Some(cell_sz), true, Some("0F172A"), out);
        out.push_str("</w:p></w:tc>");
    }
    out.push_str("</w:tr>");

    // Data rows
    for (r_idx, row) in rows.iter().enumerate() {
        out.push_str("<w:tr><w:trPr><w:cantSplit/></w:trPr>");
        let fill = if r_idx % 2 == 1 { Some("F8FAFC") } else { None };
        for c in 0..col_count {
            let cell_text = row.get(c).map(String::as_str).unwrap_or("");
            let align = alignments.get(c).copied().unwrap_or(TableAlign::Default);
            let w = col_widths[c];
            out.push_str(&format!(
                "<w:tc><w:tcPr><w:tcW w:w=\"{w}\" w:type=\"dxa\"/>"
            ));
            if let Some(bg) = fill {
                out.push_str(&format!(
                    "<w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"{bg}\"/>"
                ));
            }
            out.push_str("<w:vAlign w:val=\"top\"/></w:tcPr>");
            out.push_str("<w:p><w:pPr>");
            push_table_jc(align, out);
            out.push_str(
                "<w:spacing w:before=\"20\" w:after=\"20\" w:line=\"240\" w:lineRule=\"auto\"/>",
            );
            out.push_str("</w:pPr>");
            let runs = parse_inline_runs(cell_text);
            render_runs(&runs, Some(cell_sz), false, None, out);
            out.push_str("</w:p></w:tc>");
        }
        out.push_str("</w:tr>");
    }

    out.push_str("</w:tbl>");
    // Trailing spacer paragraph after table so Word keeps spacing clean and avoids adjacent tables merging.
    out.push_str("<w:p><w:pPr><w:spacing w:before=\"0\" w:after=\"80\"/></w:pPr></w:p>");
}

fn push_table_jc(align: TableAlign, out: &mut String) {
    match align {
        TableAlign::Center => out.push_str("<w:jc w:val=\"center\"/>"),
        TableAlign::Right => out.push_str("<w:jc w:val=\"right\"/>"),
        TableAlign::Left => out.push_str("<w:jc w:val=\"left\"/>"),
        TableAlign::Default => {}
    }
}

fn compute_table_column_widths(
    headers: &[String],
    rows: &[Vec<String>],
    total_dxa: u32,
) -> Vec<u32> {
    let n = headers.len().max(1);
    let mut weights = vec![6usize; n];
    for (c, h) in headers.iter().enumerate() {
        weights[c] = weights[c].max(h.chars().count().min(48));
    }
    for row in rows {
        for (c, cell) in row.iter().enumerate().take(n) {
            weights[c] = weights[c].max(cell.chars().count().min(64));
        }
    }
    let total_weight: usize = weights.iter().sum::<usize>().max(1);
    let min_col = (total_dxa / (n as u32 * 3)).max(720).min(total_dxa / n as u32);
    let mut widths: Vec<u32> = weights
        .iter()
        .map(|&w| (((w as u64) * (total_dxa as u64)) / (total_weight as u64)) as u32)
        .map(|w| w.max(min_col))
        .collect();
    // Normalize exact sum to total_dxa
    let current_sum: u32 = widths.iter().sum();
    if current_sum != total_dxa && !widths.is_empty() {
        let mut adjusted = Vec::with_capacity(n);
        let mut running = 0u32;
        for (idx, &w) in widths.iter().enumerate() {
            if idx + 1 == n {
                adjusted.push(total_dxa.saturating_sub(running).max(360));
            } else {
                let scaled = (((w as u64) * (total_dxa as u64)) / (current_sum as u64)) as u32;
                let clamped = scaled.max(360);
                running = running.saturating_add(clamped);
                adjusted.push(clamped);
            }
        }
        widths = adjusted;
    }
    widths
}

fn escape_xml_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(' '),
            c if (c as u32) < 0x20 => {} // strip illegal XML 1.0 control chars
            c => out.push(c),
        }
    }
    out
}

// ============================================================================
// Standalone DOCX Builder
// ============================================================================

fn build_standalone_docx(
    blocks: &[MdBlock],
    options: &MarkdownToDocxOptions,
) -> std::result::Result<(Vec<u8>, RenderCounts), String> {
    let half_points = ((options.font_size_pt.clamp(8.0, 36.0)) * 2.0).round() as u32;
    let line_spacing_twips = ((options.line_spacing.clamp(1.0, 2.5)) * 240.0).round() as u32;

    let mut available_styles = HashSet::new();
    for s in [
        "Normal",
        "Heading1",
        "Heading2",
        "Heading3",
        "Heading4",
        "Heading5",
        "Heading6",
        "ListParagraph",
        "Quote",
        "TableGrid",
        "Header",
        "Footer",
    ] {
        available_styles.insert(s.to_string());
    }

    let ctx = RenderContext {
        bullet_num_id: 1,
        ordered_num_id: 2,
        content_width_dxa: DEFAULT_CONTENT_WIDTH_DXA,
        available_styles,
        font_name: options.font_name.clone(),
        half_points,
        line_spacing_twips,
        is_standalone: true,
    };

    let (body_xml, counts) = render_blocks_to_ooxml(blocks, &ctx);

    let effective_header: Option<String> = options
        .header_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            options
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            blocks.iter().find_map(|b| match b {
                MdBlock::Heading { level: 1, text } => {
                    let t = text.trim();
                    if t.is_empty() { None } else { Some(t) }
                }
                _ => None,
            })
        })
        .map(|s| s.chars().take(90).collect::<String>());
    let has_header = effective_header.is_some();
    let has_footer = options.footer_page_numbers;

    let mut sect_pr = String::from("<w:sectPr>");
    if has_header {
        sect_pr.push_str("<w:headerReference w:type=\"default\" r:id=\"rId6\"/>");
    }
    if has_footer {
        sect_pr.push_str("<w:footerReference w:type=\"default\" r:id=\"rId7\"/>");
    }
    sect_pr.push_str(&format!(
        "<w:pgSz w:w=\"{DEFAULT_PAGE_WIDTH_DXA}\" w:h=\"{DEFAULT_PAGE_HEIGHT_DXA}\"/>\
        <w:pgMar w:top=\"{DEFAULT_MARGIN_DXA}\" w:right=\"{DEFAULT_MARGIN_DXA}\" w:bottom=\"{DEFAULT_MARGIN_DXA}\" w:left=\"{DEFAULT_MARGIN_DXA}\" w:header=\"720\" w:footer=\"720\" w:gutter=\"0\"/>"
    ));
    if has_header {
        sect_pr.push_str("<w:titlePg/>");
    }
    sect_pr.push_str("</w:sectPr>");

    let document_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <w:document xmlns:w=\"{W_NS}\" xmlns:r=\"{R_NS}\">\
        <w:body>{body_xml}{sect_pr}</w:body></w:document>"
    );

    let mut content_types = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
        <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
        <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
        <Override PartName=\"/word/document.xml\" ContentType=\"{DOC_MAIN}\"/>\
        <Override PartName=\"/word/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml\"/>\
        <Override PartName=\"/word/numbering.xml\" ContentType=\"{NUM_CT}\"/>\
        <Override PartName=\"/word/settings.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml\"/>\
        <Override PartName=\"/word/fontTable.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.fontTable+xml\"/>\
        <Override PartName=\"/docProps/core.xml\" ContentType=\"application/vnd.openxmlformats-package.core-properties+xml\"/>\
        <Override PartName=\"/docProps/app.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.extended-properties+xml\"/>",
    )
    .replace("{DOC_MAIN}", CT_DOCUMENT_MAIN)
    .replace("{NUM_CT}", CT_NUMBERING);

    if has_header {
        content_types.push_str(
            "<Override PartName=\"/word/header1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml\"/>",
        );
    }
    if has_footer {
        content_types.push_str(
            "<Override PartName=\"/word/footer1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.footer+xml\"/>",
        );
    }
    content_types.push_str("</Types>");

    let root_rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
        <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/>\
        <Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties\" Target=\"docProps/core.xml\"/>\
        <Relationship Id=\"rId3\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties\" Target=\"docProps/app.xml\"/>\
        </Relationships>";

    let mut doc_rels = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
        <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/>\
        <Relationship Id=\"rId2\" Type=\"{REL_NUMBERING_TYPE}\" Target=\"numbering.xml\"/>\
        <Relationship Id=\"rId3\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings\" Target=\"settings.xml\"/>\
        <Relationship Id=\"rId4\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/fontTable\" Target=\"fontTable.xml\"/>"
    );
    if has_header {
        doc_rels.push_str(
            "<Relationship Id=\"rId6\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/header\" Target=\"header1.xml\"/>",
        );
    }
    if has_footer {
        doc_rels.push_str(
            "<Relationship Id=\"rId7\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer\" Target=\"footer1.xml\"/>",
        );
    }
    doc_rels.push_str("</Relationships>");

    let styles_xml = build_default_styles_xml(&ctx.font_name, ctx.half_points, ctx.line_spacing_twips);
    let numbering_xml = build_default_numbering_xml(1, 2, 1, 2);
    let settings_xml = build_default_settings_xml();
    let font_table_xml = build_default_font_table_xml(&ctx.font_name);
    let core_xml = build_core_props_xml(options.title.as_deref().unwrap_or(""));
    let app_xml = build_app_props_xml();

    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let zopts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        write_zip_entry(&mut zip, "[Content_Types].xml", content_types.as_bytes(), zopts)?;
        write_zip_entry(&mut zip, "_rels/.rels", root_rels.as_bytes(), zopts)?;
        write_zip_entry(&mut zip, "word/document.xml", document_xml.as_bytes(), zopts)?;
        write_zip_entry(&mut zip, "word/_rels/document.xml.rels", doc_rels.as_bytes(), zopts)?;
        write_zip_entry(&mut zip, "word/styles.xml", styles_xml.as_bytes(), zopts)?;
        write_zip_entry(&mut zip, "word/numbering.xml", numbering_xml.as_bytes(), zopts)?;
        write_zip_entry(&mut zip, "word/settings.xml", settings_xml.as_bytes(), zopts)?;
        write_zip_entry(&mut zip, "word/fontTable.xml", font_table_xml.as_bytes(), zopts)?;
        write_zip_entry(&mut zip, "docProps/core.xml", core_xml.as_bytes(), zopts)?;
        write_zip_entry(&mut zip, "docProps/app.xml", app_xml.as_bytes(), zopts)?;

        if let Some(ref hdr) = effective_header {
            let hdr_xml = build_header_xml(hdr);
            write_zip_entry(&mut zip, "word/header1.xml", hdr_xml.as_bytes(), zopts)?;
        }
        if has_footer {
            let ftr_xml = build_footer_xml();
            write_zip_entry(&mut zip, "word/footer1.xml", ftr_xml.as_bytes(), zopts)?;
        }

        zip.finish()
            .map_err(|e| format!("failed to finalize docx zip: {e}"))?;
    }

    Ok((cursor.into_inner(), counts))
}

// ============================================================================
// Template-Styled DOCX Builder (Template Used Strictly as Styling)
// ============================================================================

fn build_docx_from_template(
    blocks: &[MdBlock],
    template_path: &Path,
    options: &MarkdownToDocxOptions,
) -> std::result::Result<(Vec<u8>, RenderCounts), String> {
    if !template_path.is_file() {
        return Err(format!(
            "template file not found: `{}`",
            template_path.display()
        ));
    }
    let file = File::open(template_path).map_err(|e| {
        format!(
            "failed to open template `{}`: {e}",
            template_path.display()
        )
    })?;
    let mut archive = ZipArchive::new(file).map_err(|e| {
        format!(
            "template `{}` is not a valid .docx/.dotx ZIP archive: {e}",
            template_path.display()
        )
    })?;

    // Read all non-directory entries from the template archive.
    let mut entries: Vec<(String, Vec<u8>)> = Vec::with_capacity(archive.len());
    for idx in 0..archive.len() {
        let mut entry = archive
            .by_index(idx)
            .map_err(|e| format!("failed to read template entry #{idx}: {e}"))?;
        let name = entry.name().to_string();
        if entry.is_dir() || name.ends_with('/') {
            continue;
        }
        let mut data = Vec::with_capacity(entry.size().min(4 * 1024 * 1024) as usize);
        entry
            .read_to_end(&mut data)
            .map_err(|e| format!("failed reading template entry `{name}`: {e}"))?;
        entries.push((name, data));
    }

    let doc_xml_raw = entries
        .iter()
        .find(|(n, _)| n == "word/document.xml")
        .map(|(_, b)| String::from_utf8_lossy(b).to_string())
        .ok_or_else(|| {
            format!(
                "template `{}` is missing required `word/document.xml`",
                template_path.display()
            )
        })?;

    // Inspect template styles.xml to discover valid style IDs so we never dangle REF-STYLE.
    let available_styles = entries
        .iter()
        .find(|(n, _)| n == "word/styles.xml")
        .map(|(_, b)| extract_style_ids(&String::from_utf8_lossy(b)))
        .unwrap_or_default();

    // Extract template `<w:document ...>` opening tag and `<w:sectPr>...</w:sectPr>` page setup.
    let doc_open_tag = extract_document_open_tag(&doc_xml_raw);
    let sect_pr = extract_body_sect_pr(&doc_xml_raw).unwrap_or_else(|| {
        format!(
            "<w:sectPr><w:pgSz w:w=\"{DEFAULT_PAGE_WIDTH_DXA}\" w:h=\"{DEFAULT_PAGE_HEIGHT_DXA}\"/><w:pgMar w:top=\"{DEFAULT_MARGIN_DXA}\" w:right=\"{DEFAULT_MARGIN_DXA}\" w:bottom=\"{DEFAULT_MARGIN_DXA}\" w:left=\"{DEFAULT_MARGIN_DXA}\" w:header=\"720\" w:footer=\"720\" w:gutter=\"0\"/></w:sectPr>"
        )
    });
    let content_width_dxa = compute_content_width_from_sect_pr(&sect_pr);

    // Prepare numbering.xml (preserve existing template numbering and append non-colliding list defs,
    // or inject a fresh numbering.xml + relationship + content type if template lacks one).
    let (bullet_num_id, ordered_num_id, updated_numbering, injected_new_numbering) =
        if let Some((_, existing_num_bytes)) = entries.iter().find(|(n, _)| n == "word/numbering.xml")
        {
            let existing_xml = String::from_utf8_lossy(existing_num_bytes);
            let (b_id, o_id, merged_xml) = append_numbering_definitions(&existing_xml);
            (b_id, o_id, merged_xml, false)
        } else {
            let fresh = build_default_numbering_xml(1, 2, 1, 2);
            (1, 2, fresh, true)
        };

    let half_points = ((options.font_size_pt.clamp(8.0, 36.0)) * 2.0).round() as u32;
    let line_spacing_twips = ((options.line_spacing.clamp(1.0, 2.5)) * 240.0).round() as u32;

    let ctx = RenderContext {
        bullet_num_id,
        ordered_num_id,
        content_width_dxa,
        available_styles,
        font_name: options.font_name.clone(),
        half_points,
        line_spacing_twips,
        is_standalone: false,
    };

    let (body_xml, counts) = render_blocks_to_ooxml(blocks, &ctx);

    let new_document_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        {doc_open_tag}<w:body>{body_xml}{sect_pr}</w:body></w:document>"
    );

    // Build final ZIP preserving all template styling assets and replacing only document body.
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let zopts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let mut wrote_numbering = false;
        let mut wrote_doc_rels = false;
        let mut wrote_content_types = false;

        for (name, bytes) in entries {
            if name == "word/document.xml" {
                write_zip_entry(&mut zip, &name, new_document_xml.as_bytes(), zopts)?;
            } else if name == "word/numbering.xml" {
                write_zip_entry(&mut zip, &name, updated_numbering.as_bytes(), zopts)?;
                wrote_numbering = true;
            } else if name == "word/_rels/document.xml.rels" {
                let rels_str = String::from_utf8_lossy(&bytes);
                let final_rels = if injected_new_numbering {
                    ensure_numbering_relationship(&rels_str)
                } else {
                    rels_str.to_string()
                };
                write_zip_entry(&mut zip, &name, final_rels.as_bytes(), zopts)?;
                wrote_doc_rels = true;
            } else if name == "[Content_Types].xml" {
                let ct_str = String::from_utf8_lossy(&bytes);
                let mut final_ct = ct_str.replace(CT_TEMPLATE_MAIN, CT_DOCUMENT_MAIN);
                if injected_new_numbering {
                    final_ct = ensure_numbering_content_type(&final_ct);
                }
                write_zip_entry(&mut zip, &name, final_ct.as_bytes(), zopts)?;
                wrote_content_types = true;
            } else {
                write_zip_entry(&mut zip, &name, &bytes, zopts)?;
            }
        }

        if !wrote_numbering {
            write_zip_entry(
                &mut zip,
                "word/numbering.xml",
                updated_numbering.as_bytes(),
                zopts,
            )?;
        }
        if !wrote_doc_rels {
            let rels = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
                <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
                <Relationship Id=\"rId1\" Type=\"{REL_NUMBERING_TYPE}\" Target=\"numbering.xml\"/>\
                </Relationships>"
            );
            write_zip_entry(&mut zip, "word/_rels/document.xml.rels", rels.as_bytes(), zopts)?;
        }
        if !wrote_content_types {
            let ct = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
                <Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
                <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
                <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
                <Override PartName=\"/word/document.xml\" ContentType=\"{CT_DOCUMENT_MAIN}\"/>\
                <Override PartName=\"/word/numbering.xml\" ContentType=\"{CT_NUMBERING}\"/>\
                </Types>"
            );
            write_zip_entry(&mut zip, "[Content_Types].xml", ct.as_bytes(), zopts)?;
        }

        zip.finish()
            .map_err(|e| format!("failed to finalize template-styled docx zip: {e}"))?;
    }

    Ok((cursor.into_inner(), counts))
}

fn write_zip_entry<W: Write + std::io::Seek>(
    zip: &mut ZipWriter<W>,
    name: &str,
    data: &[u8],
    opts: SimpleFileOptions,
) -> std::result::Result<(), String> {
    zip.start_file(name, opts)
        .map_err(|e| format!("failed to start zip entry `{name}`: {e}"))?;
    zip.write_all(data)
        .map_err(|e| format!("failed to write zip entry `{name}`: {e}"))?;
    Ok(())
}

// ============================================================================
// Template XML Inspection & Patching Helpers
// ============================================================================

fn extract_style_ids(styles_xml: &str) -> HashSet<String> {
    let mut ids = HashSet::new();
    let needle = "w:styleId=\"";
    let mut cursor = 0usize;
    while let Some(rel) = styles_xml[cursor..].find(needle) {
        let start = cursor + rel + needle.len();
        if let Some(end_rel) = styles_xml[start..].find('"') {
            ids.insert(styles_xml[start..start + end_rel].to_string());
            cursor = start + end_rel + 1;
        } else {
            break;
        }
    }
    ids
}

fn extract_document_open_tag(doc_xml: &str) -> String {
    if let Some(start) = doc_xml.find("<w:document")
        && let Some(rel_end) = doc_xml[start..].find('>')
    {
        return doc_xml[start..start + rel_end + 1].to_string();
    }
    format!("<w:document xmlns:w=\"{W_NS}\" xmlns:r=\"{R_NS}\">")
}

fn extract_body_sect_pr(doc_xml: &str) -> Option<String> {
    let body_end = doc_xml.rfind("</w:body>")?;
    let before_body_end = &doc_xml[..body_end];
    let sect_start = before_body_end.rfind("<w:sectPr")?;
    let slice = &before_body_end[sect_start..];
    // Handle self-closing `<w:sectPr .../>` or paired `<w:sectPr ...>...</w:sectPr>`
    if let Some(close_rel) = slice.find("</w:sectPr>") {
        Some(slice[..close_rel + "</w:sectPr>".len()].to_string())
    } else if let Some(gt_rel) = slice.find("/>") {
        Some(slice[..gt_rel + 2].to_string())
    } else {
        None
    }
}

fn compute_content_width_from_sect_pr(sect_pr: &str) -> u32 {
    let page_w = extract_xml_attr_u32(sect_pr, "<w:pgSz", "w:w").unwrap_or(DEFAULT_PAGE_WIDTH_DXA);
    let left = extract_xml_attr_u32(sect_pr, "<w:pgMar", "w:left").unwrap_or(DEFAULT_MARGIN_DXA);
    let right = extract_xml_attr_u32(sect_pr, "<w:pgMar", "w:right").unwrap_or(DEFAULT_MARGIN_DXA);
    let usable = page_w.saturating_sub(left.saturating_add(right));
    if usable >= 3_600 && usable <= 20_000 {
        usable
    } else {
        DEFAULT_CONTENT_WIDTH_DXA
    }
}

fn extract_xml_attr_u32(xml: &str, tag_prefix: &str, attr: &str) -> Option<u32> {
    let tag_start = xml.find(tag_prefix)?;
    let tag_end = xml[tag_start..].find('>')?;
    let tag = &xml[tag_start..tag_start + tag_end + 1];
    let pat = format!("{attr}=\"");
    let attr_start = tag.find(&pat)? + pat.len();
    let attr_end = tag[attr_start..].find('"')?;
    tag[attr_start..attr_start + attr_end].parse::<u32>().ok()
}

fn max_attr_u32(xml: &str, attr: &str) -> u32 {
    let pat = format!("{attr}=\"");
    let mut max_val = 0u32;
    let mut cursor = 0usize;
    while let Some(rel) = xml[cursor..].find(&pat) {
        let start = cursor + rel + pat.len();
        if let Some(end_rel) = xml[start..].find('"') {
            if let Ok(v) = xml[start..start + end_rel].parse::<u32>() {
                max_val = max_val.max(v);
            }
            cursor = start + end_rel + 1;
        } else {
            break;
        }
    }
    max_val
}

fn append_numbering_definitions(existing_xml: &str) -> (u32, u32, String) {
    let max_abs = max_attr_u32(existing_xml, "w:abstractNumId");
    let max_num = max_attr_u32(existing_xml, "w:numId");
    let bullet_abs = max_abs.saturating_add(1);
    let ordered_abs = max_abs.saturating_add(2);
    let bullet_num = max_num.saturating_add(1);
    let ordered_num = max_num.saturating_add(2);

    let abs_xml = build_abstract_num_fragments(bullet_abs, ordered_abs);
    let num_xml = build_num_fragments(bullet_num, bullet_abs, ordered_num, ordered_abs);

    // Maintain strict WordprocessingML order: `<w:abstractNum>*` BEFORE `<w:num>*`.
    let with_abs = if let Some(first_num) = existing_xml.find("<w:num ") {
        format!(
            "{}{}{}",
            &existing_xml[..first_num],
            abs_xml,
            &existing_xml[first_num..]
        )
    } else if let Some(close_pos) = existing_xml.rfind("</w:numbering>") {
        format!(
            "{}{}{}",
            &existing_xml[..close_pos],
            abs_xml,
            &existing_xml[close_pos..]
        )
    } else {
        return (
            1,
            2,
            build_default_numbering_xml(1, 2, 1, 2),
        );
    };

    let merged = if let Some(close_pos) = with_abs.rfind("</w:numbering>") {
        format!(
            "{}{}{}",
            &with_abs[..close_pos],
            num_xml,
            &with_abs[close_pos..]
        )
    } else {
        return (1, 2, build_default_numbering_xml(1, 2, 1, 2));
    };

    (bullet_num, ordered_num, merged)
}

fn ensure_numbering_relationship(rels_xml: &str) -> String {
    if rels_xml.contains(REL_NUMBERING_TYPE) {
        return rels_xml.to_string();
    }
    let next_rid = next_unused_rid(rels_xml);
    let rel_tag = format!(
        "<Relationship Id=\"rId{next_rid}\" Type=\"{REL_NUMBERING_TYPE}\" Target=\"numbering.xml\"/>"
    );
    if let Some(close_pos) = rels_xml.rfind("</Relationships>") {
        format!(
            "{}{}{}",
            &rels_xml[..close_pos],
            rel_tag,
            &rels_xml[close_pos..]
        )
    } else {
        rels_xml.to_string()
    }
}

fn next_unused_rid(rels_xml: &str) -> u32 {
    let pat = "Id=\"rId";
    let mut max_id = 0u32;
    let mut cursor = 0usize;
    while let Some(rel) = rels_xml[cursor..].find(pat) {
        let start = cursor + rel + pat.len();
        if let Some(end_rel) = rels_xml[start..].find('"') {
            if let Ok(v) = rels_xml[start..start + end_rel].parse::<u32>() {
                max_id = max_id.max(v);
            }
            cursor = start + end_rel + 1;
        } else {
            break;
        }
    }
    max_id.saturating_add(1)
}

fn ensure_numbering_content_type(ct_xml: &str) -> String {
    if ct_xml.contains("/word/numbering.xml") {
        return ct_xml.to_string();
    }
    let override_tag = format!(
        "<Override PartName=\"/word/numbering.xml\" ContentType=\"{CT_NUMBERING}\"/>"
    );
    if let Some(close_pos) = ct_xml.rfind("</Types>") {
        format!(
            "{}{}{}",
            &ct_xml[..close_pos],
            override_tag,
            &ct_xml[close_pos..]
        )
    } else {
        ct_xml.to_string()
    }
}

// ============================================================================
// Standard OOXML Supporting Parts
// ============================================================================

fn build_default_styles_xml(font_name: &str, half_points: u32, line_spacing_twips: u32) -> String {
    let font = escape_xml_text(font_name);
    let h1_sz = (half_points + 10).max(32);
    let h2_sz = (half_points + 6).max(28);
    let h3_sz = (half_points + 2).max(26);
    let h4_sz = half_points.max(24);
    let h5_sz = half_points.max(22);
    let h6_sz = half_points.max(22);

    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <w:styles xmlns:w=\"{W_NS}\">\
        <w:docDefaults>\
          <w:rPrDefault><w:rPr>\
            <w:rFonts w:ascii=\"{font}\" w:hAnsi=\"{font}\" w:cs=\"{font}\" w:eastAsia=\"{font}\"/>\
            <w:sz w:val=\"{half_points}\"/><w:szCs w:val=\"{half_points}\"/>\
            <w:lang w:val=\"vi-VN\" w:eastAsia=\"vi-VN\" w:bidi=\"ar-SA\"/>\
          </w:rPr></w:rPrDefault>\
          <w:pPrDefault><w:pPr>\
            <w:spacing w:after=\"120\" w:line=\"{line_spacing_twips}\" w:lineRule=\"auto\"/>\
          </w:pPr></w:pPrDefault>\
        </w:docDefaults>\
        <w:style w:type=\"paragraph\" w:default=\"1\" w:styleId=\"Normal\">\
          <w:name w:val=\"Normal\"/><w:qFormat/>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"Heading1\">\
          <w:name w:val=\"heading 1\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:qFormat/>\
          <w:pPr><w:keepNext/><w:spacing w:before=\"280\" w:after=\"140\"/><w:outlineLvl w:val=\"0\"/></w:pPr>\
          <w:rPr><w:b/><w:bCs/><w:color w:val=\"1F3864\"/><w:sz w:val=\"{h1_sz}\"/><w:szCs w:val=\"{h1_sz}\"/></w:rPr>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"Heading2\">\
          <w:name w:val=\"heading 2\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:qFormat/>\
          <w:pPr><w:keepNext/><w:spacing w:before=\"240\" w:after=\"100\"/><w:outlineLvl w:val=\"1\"/></w:pPr>\
          <w:rPr><w:b/><w:bCs/><w:color w:val=\"2F5496\"/><w:sz w:val=\"{h2_sz}\"/><w:szCs w:val=\"{h2_sz}\"/></w:rPr>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"Heading3\">\
          <w:name w:val=\"heading 3\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:qFormat/>\
          <w:pPr><w:keepNext/><w:spacing w:before=\"180\" w:after=\"80\"/><w:outlineLvl w:val=\"2\"/></w:pPr>\
          <w:rPr><w:b/><w:bCs/><w:color w:val=\"1F4E79\"/><w:sz w:val=\"{h3_sz}\"/><w:szCs w:val=\"{h3_sz}\"/></w:rPr>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"Heading4\">\
          <w:name w:val=\"heading 4\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:qFormat/>\
          <w:pPr><w:keepNext/><w:spacing w:before=\"140\" w:after=\"60\"/><w:outlineLvl w:val=\"3\"/></w:pPr>\
          <w:rPr><w:b/><w:bCs/><w:color w:val=\"2F5496\"/><w:sz w:val=\"{h4_sz}\"/><w:szCs w:val=\"{h4_sz}\"/></w:rPr>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"Heading5\">\
          <w:name w:val=\"heading 5\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:qFormat/>\
          <w:pPr><w:keepNext/><w:spacing w:before=\"120\" w:after=\"60\"/><w:outlineLvl w:val=\"4\"/></w:pPr>\
          <w:rPr><w:b/><w:bCs/><w:sz w:val=\"{h5_sz}\"/><w:szCs w:val=\"{h5_sz}\"/></w:rPr>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"Heading6\">\
          <w:name w:val=\"heading 6\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:qFormat/>\
          <w:pPr><w:keepNext/><w:spacing w:before=\"120\" w:after=\"60\"/><w:outlineLvl w:val=\"5\"/></w:pPr>\
          <w:rPr><w:b/><w:bCs/><w:i/><w:sz w:val=\"{h6_sz}\"/><w:szCs w:val=\"{h6_sz}\"/></w:rPr>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"ListParagraph\">\
          <w:name w:val=\"List Paragraph\"/><w:basedOn w:val=\"Normal\"/><w:qFormat/>\
          <w:pPr><w:ind w:left=\"720\"/></w:pPr>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"Quote\">\
          <w:name w:val=\"Quote\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:qFormat/>\
          <w:rPr><w:i/><w:color w:val=\"334155\"/></w:rPr>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"Header\">\
          <w:name w:val=\"header\"/><w:basedOn w:val=\"Normal\"/>\
          <w:rPr><w:sz w:val=\"20\"/><w:szCs w:val=\"20\"/><w:color w:val=\"64748B\"/></w:rPr>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"Footer\">\
          <w:name w:val=\"footer\"/><w:basedOn w:val=\"Normal\"/>\
          <w:rPr><w:sz w:val=\"20\"/><w:szCs w:val=\"20\"/><w:color w:val=\"64748B\"/></w:rPr>\
        </w:style>\
        <w:style w:type=\"table\" w:styleId=\"TableGrid\">\
          <w:name w:val=\"Table Grid\"/>\
          <w:tblPr>\
            <w:tblBorders>\
              <w:top w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
              <w:left w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
              <w:bottom w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
              <w:right w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
              <w:insideH w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
              <w:insideV w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
            </w:tblBorders>\
          </w:tblPr>\
        </w:style>\
        </w:styles>"
    )
}

fn build_abstract_num_fragments(bullet_abs: u32, ordered_abs: u32) -> String {
    let mut out = String::new();

    // Unordered bullets (levels 0..8)
    out.push_str(&format!(
        "<w:abstractNum w:abstractNumId=\"{bullet_abs}\"><w:multiLevelType w:val=\"hybridMultilevel\"/>"
    ));
    let bullet_glyphs = ["•", "◦", "▪", "•", "◦", "▪", "•", "◦", "▪"];
    for (lvl, glyph) in bullet_glyphs.iter().enumerate() {
        let left = 720 + (lvl as u32) * 360;
        out.push_str(&format!(
            "<w:lvl w:ilvl=\"{lvl}\">\
              <w:start w:val=\"1\"/>\
              <w:numFmt w:val=\"bullet\"/>\
              <w:lvlText w:val=\"{glyph}\"/>\
              <w:lvlJc w:val=\"left\"/>\
              <w:pPr><w:ind w:left=\"{left}\" w:hanging=\"360\"/></w:pPr>\
            </w:lvl>"
        ));
    }
    out.push_str("</w:abstractNum>");

    // Ordered decimal list (levels 0..8)
    out.push_str(&format!(
        "<w:abstractNum w:abstractNumId=\"{ordered_abs}\"><w:multiLevelType w:val=\"hybridMultilevel\"/>"
    ));
    for lvl in 0..9u32 {
        let left = 720 + lvl * 360;
        let fmt = match lvl % 3 {
            0 => "decimal",
            1 => "lowerLetter",
            _ => "lowerRoman",
        };
        let placeholder = format!("%{}.", lvl + 1);
        out.push_str(&format!(
            "<w:lvl w:ilvl=\"{lvl}\">\
              <w:start w:val=\"1\"/>\
              <w:numFmt w:val=\"{fmt}\"/>\
              <w:lvlText w:val=\"{placeholder}\"/>\
              <w:lvlJc w:val=\"left\"/>\
              <w:pPr><w:ind w:left=\"{left}\" w:hanging=\"360\"/></w:pPr>\
            </w:lvl>"
        ));
    }
    out.push_str("</w:abstractNum>");
    out
}

fn build_num_fragments(
    bullet_num: u32,
    bullet_abs: u32,
    ordered_num: u32,
    ordered_abs: u32,
) -> String {
    format!(
        "<w:num w:numId=\"{bullet_num}\"><w:abstractNumId w:val=\"{bullet_abs}\"/></w:num>\
        <w:num w:numId=\"{ordered_num}\"><w:abstractNumId w:val=\"{ordered_abs}\"/></w:num>"
    )
}

fn build_default_numbering_xml(
    bullet_abs: u32,
    ordered_abs: u32,
    bullet_num: u32,
    ordered_num: u32,
) -> String {
    let abs_frag = build_abstract_num_fragments(bullet_abs, ordered_abs);
    let num_frag = build_num_fragments(bullet_num, bullet_abs, ordered_num, ordered_abs);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <w:numbering xmlns:w=\"{W_NS}\">{abs_frag}{num_frag}</w:numbering>"
    )
}

fn build_default_settings_xml() -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <w:settings xmlns:w=\"{W_NS}\">\
          <w:zoom w:percent=\"100\"/>\
          <w:defaultTabStop w:val=\"720\"/>\
          <w:compat><w:compatSetting w:name=\"compatibilityMode\" w:uri=\"http://schemas.microsoft.com/office/word\" w:val=\"15\"/></w:compat>\
        </w:settings>"
    )
}

fn build_default_font_table_xml(font_name: &str) -> String {
    let font = escape_xml_text(font_name);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <w:fonts xmlns:w=\"{W_NS}\">\
          <w:font w:name=\"{font}\"><w:charset w:val=\"00\"/><w:family w:val=\"roman\"/></w:font>\
          <w:font w:name=\"Consolas\"><w:charset w:val=\"00\"/><w:family w:val=\"modern\"/><w:pitch w:val=\"fixed\"/></w:font>\
        </w:fonts>"
    )
}

fn build_header_xml(header_text: &str) -> String {
    let text = escape_xml_text(header_text);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <w:hdr xmlns:w=\"{W_NS}\">\
          <w:p><w:pPr><w:pStyle w:val=\"Header\"/><w:jc w:val=\"center\"/>\
            <w:pBdr><w:bottom w:val=\"single\" w:sz=\"4\" w:space=\"4\" w:color=\"CBD5E1\"/></w:pBdr>\
          </w:pPr>\
          <w:r><w:rPr><w:b/><w:sz w:val=\"20\"/><w:szCs w:val=\"20\"/><w:color w:val=\"475569\"/></w:rPr>\
            <w:t xml:space=\"preserve\">{text}</w:t></w:r></w:p>\
        </w:hdr>"
    )
}

fn build_footer_xml() -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <w:ftr xmlns:w=\"{W_NS}\">\
          <w:p><w:pPr><w:pStyle w:val=\"Footer\"/><w:jc w:val=\"right\"/>\
            <w:pBdr><w:top w:val=\"single\" w:sz=\"4\" w:space=\"4\" w:color=\"CBD5E1\"/></w:pBdr>\
          </w:pPr>\
            <w:r><w:rPr><w:sz w:val=\"20\"/><w:szCs w:val=\"20\"/><w:color w:val=\"64748B\"/></w:rPr><w:t xml:space=\"preserve\">Trang </w:t></w:r>\
            <w:fldSimple w:instr=\" PAGE \"><w:r><w:t>1</w:t></w:r></w:fldSimple>\
            <w:r><w:rPr><w:sz w:val=\"20\"/><w:szCs w:val=\"20\"/><w:color w:val=\"64748B\"/></w:rPr><w:t xml:space=\"preserve\"> / </w:t></w:r>\
            <w:fldSimple w:instr=\" NUMPAGES \"><w:r><w:t>1</w:t></w:r></w:fldSimple>\
          </w:p>\
        </w:ftr>"
    )
}

fn build_core_props_xml(title: &str) -> String {
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let escaped_title = escape_xml_text(title);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <cp:coreProperties xmlns:cp=\"http://schemas.openxmlformats.org/package/2006/metadata/core-properties\" \
          xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
          xmlns:dcterms=\"http://purl.org/dc/terms/\" \
          xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\
          <dc:title>{escaped_title}</dc:title>\
          <dc:creator>Enterprise AI Agent</dc:creator>\
          <dcterms:created xsi:type=\"dcterms:W3CDTF\">{now}</dcterms:created>\
          <dcterms:modified xsi:type=\"dcterms:W3CDTF\">{now}</dcterms:modified>\
        </cp:coreProperties>"
    )
}

fn build_app_props_xml() -> String {
    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
    <Properties xmlns=\"http://schemas.openxmlformats.org/officeDocument/2006/extended-properties\">\
      <Application>Enterprise AI Agent</Application>\
    </Properties>"
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc_tools::execute_doc_tool;
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn parses_inline_bold_italic_code_links_without_breaking_snake_case() {
        let runs = parse_inline_runs(
            "Check **bold text**, *italic text*, ***both styles***, `inline_code`, my_var_name, and [CafeF](https://cafef.vn).",
        );
        assert!(runs.iter().any(|r| r.bold && !r.italic && r.text == "bold text"));
        assert!(runs.iter().any(|r| r.italic && !r.bold && r.text == "italic text"));
        assert!(runs.iter().any(|r| r.bold && r.italic && r.text == "both styles"));
        assert!(runs.iter().any(|r| r.code && r.text == "inline_code"));
        assert!(runs.iter().any(|r| !r.italic && r.text.contains("my_var_name")));
        assert!(runs.iter().any(|r| r.is_link && r.text == "CafeF"));
    }

    #[test]
    fn converts_rich_markdown_with_headings_lists_tables_and_formatting_to_valid_docx() {
        let tmp = TempDir::new().unwrap();
        let md = r#"# BÁO CÁO PHÂN TÍCH THỊ TRƯỜNG CHỨNG KHOÁN VIỆT NAM

> **Lưu ý phương pháp:** Mọi số liệu đều có *nguồn kiểm chứng* và ngày công bố cụ thể.

## 1. Tóm tắt điều hành

Thị trường phiên 21/12/2026 ghi nhận **VN-Index giảm gần 25 điểm**, kiểm định vùng hỗ trợ *1.625 điểm* với ***áp lực bán ròng mạnh*** từ khối ngoại.

- **Diễn biến chỉ số**: Lực cản nặng dần trong tuần 14–18/12.
  - Ngưỡng hỗ trợ kỹ thuật quan trọng: `1.625` điểm.
- **Khối ngoại**: Một mã bluechip bị xả hơn **500 tỷ đồng**.

1. Duy trì tỷ trọng tiền mặt phòng thủ.
2. Quan sát phản ứng tại vùng hỗ trợ trước khi giải ngân mới.

## 2. Bảng số liệu thị trường

| Chỉ tiêu | Giá trị | Xu hướng | Nguồn |
| :--- | ---: | :---: | :--- |
| **VN-Index** | -25 điểm | Giảm | [CafeF](https://cafef.vn) |
| **Khối ngoại** | -500 tỷ VNĐ | Bán ròng | *VnEconomy* |
| **Tỷ giá liên ngân hàng** | Tăng trở lại | Thấp hơn đầu năm | NHNN & báo chí |

## 3. Khuyến nghị & Mã tham chiếu

```
RULE: Giữ tỷ trọng cổ phiếu <= 60% khi VN-Index < 1650
```

---

Kết luận cuối cùng: ưu tiên quản trị rủi ro & chọn lọc cổ phiếu đầu ngành.
"#;

        let out_docx = tmp.path().join("rich_report.docx");
        let opts = MarkdownToDocxOptions {
            title: Some("Báo cáo phân tích TTCK".to_string()),
            header_text: Some("BÁO CÁO PHÂN TÍCH TTCK VIỆT NAM".to_string()),
            footer_page_numbers: true,
            ..Default::default()
        };

        let report = convert_markdown_to_docx(md, &out_docx, &opts).unwrap();
        assert!(!report.used_template);
        assert!(report.bytes_written > 2_000);
        assert_eq!(report.headings, 4);
        assert_eq!(report.tables, 1);
        assert_eq!(report.list_items, 5);
        assert_eq!(report.code_blocks, 1);
        assert_eq!(report.blockquotes, 1);

        // Validate OOXML package integrity via doc__ooxml_validate
        let val_raw = execute_doc_tool(
            "doc__ooxml_validate",
            &json!({ "path": out_docx, "check_redlining": false }),
            16_384,
        )
        .unwrap();
        let val: serde_json::Value = serde_json::from_str(&val_raw).unwrap();
        assert_eq!(val["valid"], true, "ooxml_validate failed: {val}");
        assert_eq!(val["errors"].as_array().unwrap().len(), 0);
        assert_eq!(val["warnings"].as_array().unwrap().len(), 0);

        // Extract plain text via doc__extract_text and assert all sections exist
        let ext_raw = execute_doc_tool(
            "doc__extract_text",
            &json!({ "path": out_docx, "max_chars": 32_000 }),
            32_000,
        )
        .unwrap();
        let ext: serde_json::Value = serde_json::from_str(&ext_raw).unwrap();
        let body = ext["content"].as_str().unwrap();
        for expected in [
            "BÁO CÁO PHÂN TÍCH THỊ TRƯỜNG CHỨNG KHOÁN VIỆT NAM",
            "1. Tóm tắt điều hành",
            "VN-Index giảm gần 25 điểm",
            "500 tỷ đồng",
            "2. Bảng số liệu thị trường",
            "-500 tỷ VNĐ",
            "3. Khuyến nghị & Mã tham chiếu",
            "RULE: Giữ tỷ trọng cổ phiếu <= 60%",
            "ưu tiên quản trị rủi ro & chọn lọc cổ phiếu đầu ngành",
        ] {
            assert!(
                body.contains(expected),
                "extracted docx text missing `{expected}`:\n{body}"
            );
        }

        // Inspect word/document.xml directly for Heading styles, lists, tables, bold, italic
        let mut archive = ZipArchive::new(File::open(&out_docx).unwrap()).unwrap();
        let mut doc_xml = String::new();
        archive
            .by_name("word/document.xml")
            .unwrap()
            .read_to_string(&mut doc_xml)
            .unwrap();
        assert!(doc_xml.contains("w:pStyle w:val=\"Heading1\""));
        assert!(doc_xml.contains("w:pStyle w:val=\"Heading2\""));
        assert!(doc_xml.contains("w:color w:val=\"1F3864\""));
        assert!(doc_xml.contains("w:color w:val=\"2F5496\""));
        assert!(doc_xml.contains("w:color=\"1F3864\""));
        assert!(doc_xml.contains("w:color=\"BFDBFE\""));
        assert!(doc_xml.contains("<w:jc w:val=\"both\"/>"));
        assert!(doc_xml.contains("<w:titlePg/>"));
        assert!(doc_xml.contains("<w:numPr>"));
        assert!(doc_xml.contains("<w:tbl>"));
        assert!(doc_xml.contains("<w:b/>"));
        assert!(doc_xml.contains("<w:i/>"));
    }

    #[test]
    fn standalone_auto_derives_running_header_from_h1_and_template_keeps_own_styling() {
        let tmp = TempDir::new().unwrap();
        let md = "# Báo cáo Vĩ mô Quý 4\n\n## 1. Tổng quan\n\nNội dung phân tích chi tiết.\n";
        let standalone_path = tmp.path().join("auto_header.docx");
        convert_markdown_to_docx(md, &standalone_path, &MarkdownToDocxOptions::default()).unwrap();

        let mut archive = ZipArchive::new(File::open(&standalone_path).unwrap()).unwrap();
        let mut hdr_xml = String::new();
        archive
            .by_name("word/header1.xml")
            .unwrap()
            .read_to_string(&mut hdr_xml)
            .unwrap();
        assert!(hdr_xml.contains("Báo cáo Vĩ mô Quý 4"));

        let mut ftr_xml = String::new();
        archive
            .by_name("word/footer1.xml")
            .unwrap()
            .read_to_string(&mut ftr_xml)
            .unwrap();
        assert!(ftr_xml.contains("w:top w:val=\"single\""));

        let mut doc_xml = String::new();
        archive
            .by_name("word/document.xml")
            .unwrap()
            .read_to_string(&mut doc_xml)
            .unwrap();
        assert!(doc_xml.contains("<w:titlePg/>"));

        // Template mode must NOT inject standalone heading border/color overrides or justify body.
        let from_tpl_path = tmp.path().join("from_tpl.docx");
        convert_markdown_to_docx(
            md,
            &from_tpl_path,
            &MarkdownToDocxOptions {
                template_path: Some(standalone_path),
                ..Default::default()
            },
        )
        .unwrap();
        let mut tpl_archive = ZipArchive::new(File::open(&from_tpl_path).unwrap()).unwrap();
        let mut tpl_doc_xml = String::new();
        tpl_archive
            .by_name("word/document.xml")
            .unwrap()
            .read_to_string(&mut tpl_doc_xml)
            .unwrap();
        assert!(!tpl_doc_xml.contains("w:color=\"BFDBFE\""));
        assert!(!tpl_doc_xml.contains("<w:jc w:val=\"both\"/>"));
    }

    #[test]
    fn template_is_used_strictly_as_styling_and_placeholder_body_is_replaced() {
        let tmp = TempDir::new().unwrap();
        let tpl_path = tmp.path().join("corp_template.docx");

        // Build a template .docx with custom style marker, custom header/footer, and placeholder body text.
        let tpl_opts = MarkdownToDocxOptions {
            header_text: Some("CUSTOM TEMPLATE HEADER STYLING".to_string()),
            footer_page_numbers: true,
            font_name: "Georgia".to_string(),
            ..Default::default()
        };
        let placeholder_md = "# TEMPLATE PLACEHOLDER SKELETON\n\nDO NOT KEEP THIS SKELETON TEXT.\n";
        convert_markdown_to_docx(placeholder_md, &tpl_path, &tpl_opts).unwrap();

        let real_md = "# Báo cáo thực tế\n\n## Phân tích chi tiết\n\nNội dung **quan trọng** và *đầy đủ*.\n\n- Mục 1\n- Mục 2\n";
        let out_path = tmp.path().join("final_from_template.docx");
        let report = convert_markdown_to_docx(
            real_md,
            &out_path,
            &MarkdownToDocxOptions {
                template_path: Some(tpl_path),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(report.used_template);

        // Validate OOXML structure
        let val_raw = execute_doc_tool(
            "doc__ooxml_validate",
            &json!({ "path": out_path, "check_redlining": false }),
            16_384,
        )
        .unwrap();
        let val: serde_json::Value = serde_json::from_str(&val_raw).unwrap();
        assert_eq!(val["valid"], true, "template-styled docx invalid: {val}");

        let mut archive = ZipArchive::new(File::open(&out_path).unwrap()).unwrap();
        let mut doc_xml = String::new();
        archive
            .by_name("word/document.xml")
            .unwrap()
            .read_to_string(&mut doc_xml)
            .unwrap();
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

        // Template styling preserved
        assert!(styles_xml.contains("Georgia"));
        assert!(header_xml.contains("CUSTOM TEMPLATE HEADER STYLING"));
        assert!(doc_xml.contains("<w:headerReference"));

        // Template placeholder body completely replaced by real Markdown content
        assert!(!doc_xml.contains("TEMPLATE PLACEHOLDER SKELETON"));
        assert!(!doc_xml.contains("DO NOT KEEP THIS SKELETON TEXT"));
        assert!(doc_xml.contains("Báo cáo thực tế"));
        assert!(doc_xml.contains("Phân tích chi tiết"));
        assert!(doc_xml.contains("quan trọng"));
        assert!(doc_xml.contains("đầy đủ"));
    }
}
