use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use agent_types::ToolSpec;
use serde_json::{Value, json};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::docx_template::{
    apply_placeholders_to_markdown, coalesce_and_replace_story_xml, expand_placeholder_pairs,
    extract_story_plain_text, fill_docx_template_file, is_replaceable_story_part,
    validate_no_unresolved_placeholders, write_atomic_docx,
};

const A4_WIDTH_DXA: u32 = 11_906; // 210 mm
const A4_HEIGHT_DXA: u32 = 16_838; // 297 mm
const LETTER_WIDTH_DXA: u32 = 12_240; // 8.5 in
const LETTER_HEIGHT_DXA: u32 = 15_840; // 11 in
const DEFAULT_MARGIN_DXA: u32 = 1_440; // 1 inch
const DEFAULT_CONTENT_WIDTH_DXA: u32 = A4_WIDTH_DXA - 2 * DEFAULT_MARGIN_DXA; // 9026 DXA

const AUTO_TOC_MIN_CHARS: usize = 3_000;
const AUTO_TOC_MIN_SECTION_HEADINGS: usize = 4;

const W_NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const R_NS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const REL_NUMBERING_TYPE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering";
const REL_HYPERLINK_TYPE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink";
const CT_NUMBERING: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml";
const CT_DOCUMENT_MAIN: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml";
const CT_TEMPLATE_MAIN: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.template.main+xml";

/// Controls Table of Contents (`MỤC LỤC` / `TABLE OF CONTENTS`) generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TocMode {
    /// Emit a TOC automatically on long multi-section documents (`>= 3,000` chars and `>= 4`
    /// section headings) or when an explicit `[TOC]` / `[[TOC]]` marker appears in Markdown.
    #[default]
    Auto,
    /// Always emit a TOC when at least one heading exists.
    Always,
    /// Never emit an automatic TOC.
    Never,
}

/// Page paper size in standalone `.docx` generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PageSize {
    #[default]
    A4,
    Letter,
}

/// Page orientation in standalone `.docx` generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PageOrientation {
    #[default]
    Portrait,
    Landscape,
}

/// How `template_path` is used during `doc__markdown_to_docx`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TemplateMode {
    /// Keep template styles, theme, fonts, settings, headers/footers, and page layout while
    /// replacing template skeleton body paragraphs/tables with converted Markdown content
    /// (and applying `placeholders` to headers/footers/Markdown if supplied).
    #[default]
    Style,
    /// Preserve the template body, tables, headers, and footers intact, coalescing fragmented
    /// `<w:r>` runs and replacing `placeholders` (`{{KEY}}`, `<<KEY>>`, `${KEY}`, `[KEY]`) in-place.
    Fill,
}

/// Options controlling Markdown-to-DOCX conversion.
#[derive(Debug, Clone)]
pub struct MarkdownToDocxOptions {
    /// Optional `.docx` or `.dotx` template file.
    pub template_path: Option<PathBuf>,
    /// Template usage mode (`Style` default when converting Markdown; `Fill` for pure placeholder substitution).
    pub template_mode: TemplateMode,
    /// Optional key-value placeholder substitutions applied across Markdown and/or template XML stories.
    pub placeholders: BTreeMap<String, String>,
    /// Optional document title metadata stored in `docProps/core.xml` (and fallback running header).
    pub title: Option<String>,
    /// Optional subtitle / metadata line rendered immediately under the top document title.
    pub subtitle: Option<String>,
    /// Optional header text when generating standalone documents without a template header.
    pub header_text: Option<String>,
    /// Optional left-side footer label paired with right-aligned page numbers via a right tab stop.
    pub footer_text: Option<String>,
    /// Whether to add a `Trang PAGE / NUMPAGES` footer in standalone mode (default: true).
    pub footer_page_numbers: bool,
    /// Table of contents behavior (default: `TocMode::Auto`).
    pub toc: TocMode,
    /// Paper size in standalone mode (default: `PageSize::A4`).
    pub page_size: PageSize,
    /// Page orientation in standalone mode (default: `PageOrientation::Portrait`).
    pub orientation: PageOrientation,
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
            template_mode: TemplateMode::Style,
            placeholders: BTreeMap::new(),
            title: None,
            subtitle: None,
            header_text: None,
            footer_text: None,
            footer_page_numbers: true,
            toc: TocMode::Auto,
            page_size: PageSize::A4,
            orientation: PageOrientation::Portrait,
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
    pub toc_entries: usize,
    pub hyperlinks: usize,
    pub placeholders_replaced: usize,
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
    PageBreak,
    TocMarker,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InlineRun {
    text: String,
    bold: bool,
    italic: bool,
    code: bool,
    strike: bool,
    link_url: Option<String>,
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
            link_url: None,
            is_break: true,
        }
    }
}

#[derive(Debug, Clone, Default)]
struct InlineStyle {
    bold: bool,
    italic: bool,
    strike: bool,
    link_url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OrderedNumInstance {
    num_id: u32,
    root_ilvl: u8,
}

#[derive(Debug, Clone, Default)]
struct RenderCounts {
    headings: usize,
    paragraphs: usize,
    list_items: usize,
    tables: usize,
    code_blocks: usize,
    blockquotes: usize,
    toc_entries: usize,
    hyperlinks: usize,
    ordered_nums: Vec<OrderedNumInstance>,
}

#[derive(Debug, Clone)]
struct RenderContext {
    bullet_num_id: u32,
    ordered_num_id: u32,
    content_width_dxa: u32,
    printable_height_dxa: u32,
    available_styles: HashSet<String>,
    font_name: String,
    half_points: u32,
    line_spacing_twips: u32,
    is_standalone: bool,
    subtitle: Option<String>,
    emit_toc: bool,
    is_vietnamese: bool,
}

#[derive(Debug, Clone)]
struct TocEntry {
    toc_level: u8, // 1..=3
    title_plain: String,
    anchor: String,
    est_page: u32,
}

#[derive(Debug)]
struct HyperlinkRegistry {
    next_id: u32,
    by_url: HashMap<String, String>,
    ordered: Vec<(String, String)>, // (rId, url)
}

impl HyperlinkRegistry {
    fn new(start_rid_num: u32) -> Self {
        Self {
            next_id: start_rid_num.max(10),
            by_url: HashMap::new(),
            ordered: Vec::new(),
        }
    }

    fn register(&mut self, raw_url: &str) -> Option<String> {
        let trimmed = raw_url.trim();
        let lower = trimmed.to_ascii_lowercase();
        if !(lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("mailto:"))
        {
            return None;
        }
        if let Some(existing) = self.by_url.get(trimmed) {
            return Some(existing.clone());
        }
        let rid = format!("rId{}", self.next_id);
        self.next_id += 1;
        self.by_url.insert(trimmed.to_string(), rid.clone());
        self.ordered.push((rid.clone(), trimmed.to_string()));
        Some(rid)
    }
}

/// Returns the canonical [`ToolSpec`] for `doc__markdown_to_docx`.
pub fn markdown_to_docx_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "doc__markdown_to_docx".to_string(),
        description: "Default 1-step high-quality Word `.docx` builder & template filler. Converts Markdown (`markdown` or `markdown_path`) into a complete, styled `.docx` (`output_path`) with A4/Letter/landscape geometry, styled headings & numbering, dual-DXA Word tables (auto right-aligned numeric columns & total rows), header + `Trang X / Y` footer on all pages, clickable hyperlinks, and automatic Table of Contents (`MỤC LỤC`) when long. Also supports `template_path` (.docx/.dotx) in `\"style\"` mode (inherit template styles/headers/footers, replace body) or `\"fill\"` mode (run-coalesced `{{KEY}}`/`<<KEY>>`/`${KEY}`/`[KEY]` placeholder replacement across body/tables/headers/footers via `placeholders`). Rejects unresolved skeleton/placeholder text.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "output_path": {
                    "type": "string",
                    "description": "Destination `.docx` path inside `<workspace>` (alias: `path`)"
                },
                "path": {
                    "type": "string",
                    "description": "Alias for `output_path` (destination `.docx` path inside `<workspace>`)"
                },
                "markdown_path": {
                    "type": "string",
                    "description": "Path to a source Markdown (.md) file to convert (provide `markdown_path` or `markdown`, unless filling `template_path` with `placeholders`)"
                },
                "markdown": {
                    "type": "string",
                    "description": "Inline Markdown content to convert into `.docx`"
                },
                "template_path": {
                    "type": "string",
                    "description": "Optional `.docx`/`.dotx` reference template path"
                },
                "template_mode": {
                    "type": "string",
                    "enum": ["style", "fill"],
                    "description": "`\"style\"` (default with Markdown: inherit template styles/theme/header/footer/page setup, replace body) or `\"fill\"` (default when only `template_path` + `placeholders` given: coalesce split XML runs and replace placeholders in-place)"
                },
                "placeholders": {
                    "type": "object",
                    "additionalProperties": { "type": ["string", "number", "boolean"] },
                    "description": "Optional key-value map for placeholder replacement (matches `{{KEY}}`, `<<KEY>>`, `${KEY}`, `[KEY]` across body, tables, headers & footers)"
                },
                "title": {
                    "type": "string",
                    "description": "Optional document title metadata (also used as running header fallback)"
                },
                "subtitle": {
                    "type": "string",
                    "description": "Optional subtitle or metadata line rendered under the main title"
                },
                "header_text": {
                    "type": "string",
                    "description": "Optional running header text in standalone mode"
                },
                "footer_text": {
                    "type": "string",
                    "description": "Optional left-side footer label paired with right-aligned page numbers"
                },
                "footer_page_numbers": {
                    "type": "boolean",
                    "description": "Whether to include `Trang PAGE / NUMPAGES` footer in standalone mode (default: true)"
                },
                "toc": {
                    "type": ["string", "boolean"],
                    "description": "Table of contents mode: `\"auto\"` (default: included when long or `[TOC]` marker present), `\"always\"`/`true`, or `\"never\"`/`false`"
                },
                "page_size": {
                    "type": "string",
                    "enum": ["A4", "Letter"],
                    "description": "Paper size in standalone mode (default: `\"A4\"`)"
                },
                "orientation": {
                    "type": "string",
                    "enum": ["portrait", "landscape"],
                    "description": "Page orientation in standalone mode (default: `\"portrait\"`)"
                },
                "font_name": {
                    "type": "string",
                    "description": "Base font family in standalone mode (default: `\"Times New Roman\"`)"
                },
                "font_size_pt": {
                    "type": "number",
                    "description": "Base font size in points in standalone mode (default: 13)"
                },
                "line_spacing": {
                    "type": "number",
                    "description": "Line spacing multiplier in standalone mode (default: 1.15)"
                }
            }
        }),
    }
}

fn resolve_tool_path(workspace: Option<&Path>, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else if let Some(ws) = workspace {
        ws.join(p)
    } else {
        p.to_path_buf()
    }
}

/// Executes a `doc__markdown_to_docx` tool invocation from JSON arguments.
pub fn execute_markdown_to_docx_tool_call(
    workspace: Option<&Path>,
    args: &Value,
) -> std::result::Result<String, String> {
    let raw_out = args
        .get("output_path")
        .or_else(|| args.get("path"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "missing `output_path` (or `path`) argument for `doc__markdown_to_docx`".to_string()
        })?;
    let out_path = resolve_tool_path(workspace, raw_out);

    let md_path = args
        .get("markdown_path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|raw| resolve_tool_path(workspace, raw));

    let inline_md = args
        .get("markdown")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty());

    let template_path = args
        .get("template_path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|raw| resolve_tool_path(workspace, raw));

    let placeholders = parse_placeholders_arg(args.get("placeholders"))?;

    let explicit_mode = match args.get("template_mode").and_then(|v| v.as_str()) {
        None => None,
        Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
            "" => None,
            "style" | "style_only" => Some(TemplateMode::Style),
            "fill" | "replace" | "replace_placeholders" => Some(TemplateMode::Fill),
            other => {
                return Err(format!(
                    "invalid `template_mode` `{other}`; expected `\"style\"` or `\"fill\"`"
                ));
            }
        },
    };

    let has_markdown = md_path.is_some() || inline_md.is_some();
    let effective_mode = match explicit_mode {
        Some(mode) => mode,
        None if !has_markdown && template_path.is_some() && !placeholders.is_empty() => {
            TemplateMode::Fill
        }
        None => TemplateMode::Style,
    };

    if effective_mode == TemplateMode::Fill && !has_markdown {
        let tpl = template_path.as_ref().ok_or_else(|| {
            "`template_mode: \"fill\"` requires `template_path` pointing to an existing `.docx`/`.dotx` file"
                .to_string()
        })?;
        let fill_report = fill_docx_template_file(tpl, &out_path, &placeholders)?;
        return Ok(json!({
            "ok": true,
            "mode": "template_fill",
            "output_path": fill_report.output_path.to_string_lossy(),
            "bytes_written": fill_report.bytes_written,
            "used_template": true,
            "placeholders_replaced": fill_report.replacements_applied,
            "parts_modified": fill_report.parts_modified,
        })
        .to_string());
    }

    if !has_markdown {
        return Err(
            "provide either `markdown_path` (path to .md file) or `markdown` (inline Markdown string), or pass `template_path` + `placeholders` for template filling"
                .to_string(),
        );
    }

    let toc = match args.get("toc") {
        None | Some(Value::Null) => TocMode::Auto,
        Some(Value::Bool(true)) => TocMode::Always,
        Some(Value::Bool(false)) => TocMode::Never,
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => TocMode::Auto,
            "always" | "true" | "yes" | "on" => TocMode::Always,
            "never" | "false" | "no" | "off" => TocMode::Never,
            other => {
                return Err(format!(
                    "invalid `toc` mode `{other}`; expected `\"auto\"`, `\"always\"`, `\"never\"`, or boolean"
                ));
            }
        },
        Some(_) => {
            return Err(
                "`toc` must be a boolean or one of `\"auto\"`, `\"always\"`, `\"never\"`"
                    .to_string(),
            );
        }
    };

    let page_size = match args.get("page_size").and_then(|v| v.as_str()) {
        None => PageSize::A4,
        Some(s) => match s.trim().to_ascii_lowercase().as_str() {
            "" | "a4" => PageSize::A4,
            "letter" | "us_letter" | "us-letter" => PageSize::Letter,
            other => {
                return Err(format!(
                    "invalid `page_size` `{other}`; expected `\"A4\"` or `\"Letter\"`"
                ));
            }
        },
    };

    let orientation = match args.get("orientation").and_then(|v| v.as_str()) {
        None => PageOrientation::Portrait,
        Some(s) => match s.trim().to_ascii_lowercase().as_str() {
            "" | "portrait" => PageOrientation::Portrait,
            "landscape" => PageOrientation::Landscape,
            other => {
                return Err(format!(
                    "invalid `orientation` `{other}`; expected `\"portrait\"` or `\"landscape\"`"
                ));
            }
        },
    };

    let mut opts = MarkdownToDocxOptions {
        template_path,
        template_mode: effective_mode,
        placeholders,
        title: non_empty_trimmed_str(args.get("title")),
        subtitle: non_empty_trimmed_str(args.get("subtitle")),
        header_text: non_empty_trimmed_str(args.get("header_text")),
        footer_text: non_empty_trimmed_str(args.get("footer_text")),
        footer_page_numbers: args
            .get("footer_page_numbers")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        toc,
        page_size,
        orientation,
        ..Default::default()
    };
    if let Some(font) = non_empty_trimmed_str(args.get("font_name")) {
        opts.font_name = font;
    }
    if let Some(sz) = args.get("font_size_pt").and_then(|v| v.as_f64()) {
        opts.font_size_pt = sz as f32;
    }
    if let Some(ls) = args.get("line_spacing").and_then(|v| v.as_f64()) {
        opts.line_spacing = ls as f32;
    }

    let report = if let Some(ref mp) = md_path {
        convert_markdown_file_to_docx(mp, &out_path, &opts)?
    } else if let Some(md) = inline_md {
        convert_markdown_to_docx(md, &out_path, &opts)?
    } else {
        return Err("missing markdown input".to_string());
    };

    Ok(json!({
        "ok": true,
        "output_path": report.output_path.to_string_lossy(),
        "bytes_written": report.bytes_written,
        "headings": report.headings,
        "paragraphs": report.paragraphs,
        "list_items": report.list_items,
        "tables": report.tables,
        "code_blocks": report.code_blocks,
        "blockquotes": report.blockquotes,
        "toc_entries": report.toc_entries,
        "hyperlinks": report.hyperlinks,
        "placeholders_replaced": report.placeholders_replaced,
        "used_template": report.used_template,
    })
    .to_string())
}

fn non_empty_trimmed_str(val: Option<&Value>) -> Option<String> {
    val.and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn parse_placeholders_arg(val: Option<&Value>) -> std::result::Result<BTreeMap<String, String>, String> {
    let Some(v) = val else {
        return Ok(BTreeMap::new());
    };
    if v.is_null() {
        return Ok(BTreeMap::new());
    }
    let obj = v.as_object().ok_or_else(|| {
        "`placeholders` must be a JSON object mapping placeholder keys to replacement strings"
            .to_string()
    })?;
    let mut map = BTreeMap::new();
    for (k, raw_v) in obj {
        let key = k.trim();
        if key.is_empty() {
            continue;
        }
        let val_str = match raw_v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            Value::Null => continue,
            _ => {
                return Err(format!(
                    "`placeholders[\"{key}\"]` must be a string, number, or boolean"
                ));
            }
        };
        map.insert(key.to_string(), val_str);
    }
    Ok(map)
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
/// When `options.template_path` is provided, the template `.docx`/`.dotx` is used for styling
/// (styles, theme, fonts, settings, headers/footers, and page geometry); its placeholder body
/// paragraphs/tables are replaced with the converted Markdown content, and any `options.placeholders`
/// are applied across both Markdown and template headers/footers.
pub fn convert_markdown_to_docx(
    markdown: &str,
    output_path: &Path,
    options: &MarkdownToDocxOptions,
) -> std::result::Result<MarkdownToDocxReport, String> {
    let stripped = markdown.strip_prefix('\u{feff}').unwrap_or(markdown);
    if stripped.trim().is_empty() {
        return Err("markdown content is empty; refusing to generate an empty .docx".to_string());
    }

    let pre_normalized = normalize_llm_markdown(stripped);
    let (substituted_md, md_replacements) = if options.placeholders.is_empty() {
        (pre_normalized, 0usize)
    } else {
        apply_placeholders_to_markdown(&pre_normalized, &options.placeholders)
    };

    // Enforce anti-skeleton / unresolved placeholder gate before writing any bytes.
    validate_no_unresolved_placeholders(&substituted_md, true)?;
    for meta_opt in [
        options.title.as_deref(),
        options.subtitle.as_deref(),
        options.header_text.as_deref(),
        options.footer_text.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        validate_no_unresolved_placeholders(meta_opt, false)?;
    }

    let blocks = parse_markdown_blocks(&substituted_md);
    let has_renderable_block = blocks
        .iter()
        .any(|b| !matches!(b, MdBlock::TocMarker | MdBlock::PageBreak));
    if !has_renderable_block {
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

    let cleaned_chars = substituted_md.chars().count();
    let (bytes, counts, tpl_replacements, used_template) =
        if let Some(ref tpl_path) = options.template_path {
            let (buf, cnt, rep) =
                build_docx_from_template(&blocks, cleaned_chars, tpl_path, options)?;
            (buf, cnt, rep, true)
        } else {
            let (buf, cnt) = build_standalone_docx(&blocks, cleaned_chars, options)?;
            (buf, cnt, 0usize, false)
        };

    write_atomic_docx(output_path, &bytes)?;
    crate::verifier::verify_deliverable_file(output_path)?;

    Ok(MarkdownToDocxReport {
        output_path: output_path.to_path_buf(),
        bytes_written: bytes.len(),
        headings: counts.headings,
        paragraphs: counts.paragraphs,
        list_items: counts.list_items,
        tables: counts.tables,
        code_blocks: counts.code_blocks,
        blockquotes: counts.blockquotes,
        toc_entries: counts.toc_entries,
        hyperlinks: counts.hyperlinks,
        placeholders_replaced: md_replacements + tpl_replacements,
        used_template,
    })
}

/// Normalizes common LLM Markdown serialization artifacts:
/// 1. Unwraps a single outer ```` ```markdown ... ``` ```` fence wrapping the whole document.
/// 2. Converts double-escaped `\n` sequences (`\\n`) into real newlines when an entire document
///    or prose list/heading block was serialized with literal `\n` characters outside code spans.
fn normalize_llm_markdown(raw: &str) -> String {
    let lf = raw.replace("\r\n", "\n").replace('\r', "\n");
    let unwrapped = unwrap_outer_markdown_fence(&lf);

    let real_newlines = unwrapped.bytes().filter(|&b| b == b'\n').count();
    if real_newlines <= 1 && unwrapped.matches("\\n").count() >= 2 {
        return unwrapped.replace("\\n", "\n").replace("\\t", "\t");
    }

    // Line-level recovery for paragraphs like `"Strengths:\n- Item 1\n- Item 2"` outside fences.
    let mut out = String::with_capacity(unwrapped.len() + 32);
    let mut in_fence = false;
    let mut fence_char = '`';
    let mut fence_len = 0usize;

    for (idx, line) in unwrapped.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let trimmed = line.trim();
        if !in_fence {
            if let Some((fc, fl, _)) = parse_fence_open(trimmed) {
                in_fence = true;
                fence_char = fc;
                fence_len = fl;
                out.push_str(line);
                continue;
            }
        } else {
            if is_fence_close(trimmed, fence_char, fence_len) {
                in_fence = false;
            }
            out.push_str(line);
            continue;
        }

        // Preserve GFM table rows untouched here (cell-level `\n` is turned into `<br/>` inside cells).
        if trimmed.starts_with('|') && trimmed.ends_with('|') {
            out.push_str(line);
            continue;
        }

        if line.contains("\\n") && !line.contains('`') && has_escaped_structural_newline(line) {
            out.push_str(&line.replace("\\n", "\n"));
        } else {
            out.push_str(line);
        }
    }

    out
}

fn has_escaped_structural_newline(line: &str) -> bool {
    for pat in [
        "\\n- ", "\\n* ", "\\n+ ", "\\n• ", "\\n# ", "\\n## ", "\\n### ", "\\n| ", "\\n> ",
        "\\n1. ", "\\n2. ", "\\n3. ", "\\n\\n",
    ] {
        if line.contains(pat) {
            return true;
        }
    }
    false
}

fn unwrap_outer_markdown_fence(s: &str) -> String {
    let trimmed = s.trim();
    let lines: Vec<&str> = trimmed.lines().collect();
    if lines.len() >= 3
        && let Some((fc, fl, Some(lang))) = parse_fence_open(lines[0].trim())
        && matches!(lang.to_ascii_lowercase().as_str(), "markdown" | "md")
        && is_fence_close(lines[lines.len() - 1].trim(), fc, fl)
    {
        // Only unwrap if no matching closing fence appears earlier inside the body.
        let inner_closes = lines[1..lines.len() - 1]
            .iter()
            .any(|l| is_fence_close(l.trim(), fc, fl));
        if !inner_closes {
            return lines[1..lines.len() - 1].join("\n");
        }
    }
    s.to_string()
}

// ============================================================================
// Markdown Block Parser
// ============================================================================

fn parse_markdown_blocks(input: &str) -> Vec<MdBlock> {
    let raw_lines: Vec<&str> = input.lines().collect();
    let start_idx = skip_yaml_frontmatter(&raw_lines);
    let has_any_explicit_heading = detect_any_explicit_heading(&raw_lines[start_idx..]);
    let mut i = start_idx;
    let mut blocks = Vec::new();
    let mut seen_first_content_line = false;

    while i < raw_lines.len() {
        let line = raw_lines[i];
        let trimmed = line.trim();

        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        let prev_is_blank = i == start_idx || raw_lines[i - 1].trim().is_empty();
        let next_is_blank_or_rule = i + 1 >= raw_lines.len()
            || raw_lines[i + 1].trim().is_empty()
            || is_horizontal_rule(raw_lines[i + 1].trim());
        let is_very_first = !seen_first_content_line;
        seen_first_content_line = true;

        // 0. Explicit TOC or PageBreak markers
        if matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "[toc]" | "[[toc]]" | "{:toc}"
        ) {
            blocks.push(MdBlock::TocMarker);
            i += 1;
            continue;
        }
        if is_page_break_marker(trimmed) {
            blocks.push(MdBlock::PageBreak);
            i += 1;
            continue;
        }

        // 1. Fenced code block (``` or ~~~) — auto-unwraps GFM pipe tables mistakenly fenced by LLMs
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
            if let Some(tbl_block) = try_parse_fenced_pipe_table(lang.as_deref(), &code_lines) {
                blocks.push(tbl_block);
            } else {
                blocks.push(MdBlock::CodeBlock {
                    lang,
                    lines: code_lines,
                });
            }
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

        // 3. Horizontal rule (---, ***, ___)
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

        // 6. Setext heading (single text line followed by === or ---)
        if i + 1 < raw_lines.len()
            && parse_list_item(line).is_none()
            && let Some(level) = parse_setext_underline(raw_lines[i + 1].trim())
        {
            blocks.push(MdBlock::Heading {
                level,
                text: trimmed.to_string(),
            });
            i += 2;
            continue;
        }

        // 6b. Bare heading recovery for LLM outputs that omit `#`/`##`/`###`:
        // - Isolated numbered subsections (`3.1 Giá dầu`, `II. PHÂN TÍCH VĨ MÔ`) surrounded by blank lines.
        // - Very first standalone title line when the entire document lacks `#`/Setext headings.
        if prev_is_blank
            && next_is_blank_or_rule
            && let Some((lvl, htext)) =
                recover_bare_heading(trimmed, is_very_first, has_any_explicit_heading)
        {
            blocks.push(MdBlock::Heading {
                level: lvl,
                text: htext,
            });
            i += 1;
            continue;
        }

        // 7. List item (unordered `-`/`*`/`+`/`•` or ordered `1.`/`1)`)
        if let Some((ordered, level, first_text)) = parse_list_item(line) {
            let mut text = first_text;
            i += 1;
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
                    || is_page_break_marker(cur_trim)
                    || matches!(
                        cur_trim.to_ascii_lowercase().as_str(),
                        "[toc]" | "[[toc]]" | "{:toc}"
                    )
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

fn detect_any_explicit_heading(lines: &[&str]) -> bool {
    let mut in_fence = false;
    let mut fc = '`';
    let mut fl = 0usize;
    for (idx, line) in lines.iter().enumerate() {
        let t = line.trim();
        if !in_fence {
            if let Some((c, l, _)) = parse_fence_open(t) {
                in_fence = true;
                fc = c;
                fl = l;
                continue;
            }
            if parse_atx_heading(t).is_some() {
                return true;
            }
            if !t.is_empty()
                && idx + 1 < lines.len()
                && parse_setext_underline(lines[idx + 1].trim()).is_some()
            {
                return true;
            }
        } else if is_fence_close(t, fc, fl) {
            in_fence = false;
        }
    }
    false
}

fn is_page_break_marker(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    lower == "\\newpage"
        || lower == "\\pagebreak"
        || lower == "<!-- pagebreak -->"
        || lower == "<!-- page-break -->"
        || (lower.starts_with("<div") && lower.contains("page-break"))
}

fn try_parse_fenced_pipe_table(lang: Option<&str>, lines: &[String]) -> Option<MdBlock> {
    if let Some(l) = lang {
        let lower = l.to_ascii_lowercase();
        if !matches!(lower.as_str(), "markdown" | "md" | "table" | "text" | "txt") {
            return None;
        }
    }
    let non_empty: Vec<&str> = lines
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if non_empty.len() < 3 || !non_empty.iter().all(|l| l.contains('|')) {
        return None;
    }
    let alignments = parse_table_separator(non_empty[1])?;
    let headers = parse_table_row(non_empty[0], alignments.len())?;
    let mut rows = Vec::with_capacity(non_empty.len() - 2);
    for &row_line in &non_empty[2..] {
        rows.push(parse_table_row(row_line, headers.len())?);
    }
    Some(MdBlock::Table {
        headers,
        alignments,
        rows,
    })
}

fn recover_bare_heading(
    trimmed: &str,
    is_very_first: bool,
    has_any_explicit_heading: bool,
) -> Option<(u8, String)> {
    let char_len = trimmed.chars().count();
    if char_len == 0 || char_len > 140 || trimmed.contains('|') {
        return None;
    }
    let clean = trimmed
        .strip_prefix("**")
        .and_then(|s| s.strip_suffix("**"))
        .unwrap_or(trimmed)
        .trim();
    if clean.ends_with('.') || clean.ends_with(',') || clean.ends_with(';') {
        return None;
    }

    // Hierarchical dotted numbers (`3.1 Giá dầu`, `3.1.2 Chính sách tỷ giá`)
    if let Some((depth, rest)) = parse_dotted_section_prefix(clean)
        && rest.chars().next().is_some_and(char::is_uppercase)
    {
        let lvl = if depth >= 3 { 4 } else { 3 };
        return Some((lvl, clean.to_string()));
    }

    // Roman numeral chapter headings (`I. TỔNG QUAN`, `II. Phân tích SWOT`)
    if let Some(rest) = strip_roman_heading_prefix(clean)
        && rest.chars().next().is_some_and(char::is_uppercase)
    {
        return Some((2, clean.to_string()));
    }

    // Document lacks any `#` headings: promote top title line & standalone `1. TỔNG QUAN` chapter headers.
    if !has_any_explicit_heading {
        if is_very_first && parse_list_item(clean).is_none() && char_len <= 160 {
            return Some((1, clean.to_string()));
        }
        let d = clean.bytes().take_while(|b| b.is_ascii_digit()).count();
        if (1..=2).contains(&d)
            && let Some(rest) = clean[d..].strip_prefix(". ")
            && rest.chars().count() <= 80
            && rest.chars().next().is_some_and(char::is_uppercase)
            && !rest.contains(": ")
        {
            return Some((2, clean.to_string()));
        }
    }

    None
}

fn parse_dotted_section_prefix(s: &str) -> Option<(usize, &str)> {
    let first_space = s.find(char::is_whitespace)?;
    let prefix = s[..first_space].trim_end_matches('.');
    let parts: Vec<&str> = prefix.split('.').collect();
    if parts.len() < 2 || parts.len() > 4 {
        return None;
    }
    if !parts
        .iter()
        .all(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let rest = s[first_space..].trim();
    if rest.is_empty() {
        return None;
    }
    Some((parts.len(), rest))
}

fn strip_roman_heading_prefix(s: &str) -> Option<&str> {
    let (roman, rest) = s.split_once(". ")?;
    if matches!(
        roman,
        "I" | "II" | "III" | "IV" | "V" | "VI" | "VII" | "VIII" | "IX" | "X" | "XI" | "XII"
    ) {
        let trimmed = rest.trim();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    None
}

fn skip_yaml_frontmatter(lines: &[&str]) -> usize {
    if lines.len() < 3 || lines[0].trim() != "---" {
        return 0;
    }
    for (idx, line) in lines.iter().enumerate().skip(1).take(40) {
        let t = line.trim();
        if t == "---" || t == "..." {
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

    // Unordered: `- `, `* `, `+ `, `• `
    if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))
        .or_else(|| trimmed.strip_prefix("• "))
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
            cells.push(current.trim().replace("\\n", "<br/>"));
            current.clear();
        } else {
            current.push(ch);
        }
    }
    cells.push(current.trim().replace("\\n", "<br/>"));
    cells
}

fn is_separator_dash(ch: char) -> bool {
    matches!(ch, '-' | '\u{2013}' | '\u{2014}' | '\u{2500}')
}

fn parse_table_separator(line: &str) -> Option<Vec<TableAlign>> {
    let trimmed = line.trim();
    if !trimmed.contains('|') && !trimmed.chars().any(is_separator_dash) {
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
        if inner.chars().count() < 2 || !inner.chars().all(is_separator_dash) {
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
    parse_inline_rec(text, &InlineStyle::default(), &mut out);
    merge_adjacent_runs(out)
}

fn strip_inline_markdown_plain(text: &str) -> String {
    parse_inline_runs(text)
        .into_iter()
        .map(|r| if r.is_break { " ".to_string() } else { r.text })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_inline_rec(input: &str, style: &InlineStyle, out: &mut Vec<InlineRun>) {
    let mut i = 0usize;
    let bytes = input.as_bytes();
    let mut buf = String::new();

    let flush = |buf: &mut String, style: &InlineStyle, out: &mut Vec<InlineRun>| {
        if !buf.is_empty() {
            out.push(InlineRun {
                text: std::mem::take(buf),
                bold: style.bold,
                italic: style.italic,
                code: false,
                strike: style.strike,
                link_url: style.link_url.clone(),
                is_break: false,
            });
        }
    };

    while i < input.len() {
        let rest = &input[i..];

        if bytes[i] == b'\n' {
            flush(&mut buf, style, out);
            out.push(InlineRun::line_break());
            i += 1;
            continue;
        }

        if let Some(br_len) = match_html_br(rest) {
            flush(&mut buf, style, out);
            out.push(InlineRun::line_break());
            i += br_len;
            continue;
        }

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
                    link_url: style.link_url.clone(),
                    is_break: false,
                });
                i += tick_count + close_rel + tick_count;
                continue;
            }
        }

        if rest.starts_with("![")
            && let Some((label, _url, consumed)) = parse_md_link(&rest[1..])
        {
            let display = if label.is_empty() {
                "[Hình minh họa]".to_string()
            } else {
                label
            };
            flush(&mut buf, style, out);
            parse_inline_rec(&display, style, out);
            i += 1 + consumed;
            continue;
        }

        if bytes[i] == b'['
            && let Some((label, url, consumed)) = parse_md_link(rest)
        {
            flush(&mut buf, style, out);
            let mut next_style = style.clone();
            next_style.link_url = Some(url.clone());
            let display = if label.trim().is_empty() { url } else { label };
            parse_inline_rec(&display, &next_style, out);
            i += consumed;
            continue;
        }

        if (rest.starts_with("***") || (rest.starts_with("___") && is_underscore_opener(input, i)))
            && let Some((inner, consumed)) =
                find_delimited_span(rest, &rest[..3], rest.starts_with("___"))
        {
            flush(&mut buf, style, out);
            let mut next_style = style.clone();
            next_style.bold = true;
            next_style.italic = true;
            parse_inline_rec(inner, &next_style, out);
            i += consumed;
            continue;
        }

        if (rest.starts_with("**") || (rest.starts_with("__") && is_underscore_opener(input, i)))
            && let Some((inner, consumed)) =
                find_delimited_span(rest, &rest[..2], rest.starts_with("__"))
        {
            flush(&mut buf, style, out);
            let mut next_style = style.clone();
            next_style.bold = true;
            parse_inline_rec(inner, &next_style, out);
            i += consumed;
            continue;
        }

        if rest.starts_with("~~")
            && let Some((inner, consumed)) = find_delimited_span(rest, "~~", false)
        {
            flush(&mut buf, style, out);
            let mut next_style = style.clone();
            next_style.strike = true;
            parse_inline_rec(inner, &next_style, out);
            i += consumed;
            continue;
        }

        if (bytes[i] == b'*' || (bytes[i] == b'_' && is_underscore_opener(input, i)))
            && let Some((inner, consumed)) =
                find_delimited_span(rest, &rest[..1], bytes[i] == b'_')
        {
            flush(&mut buf, style, out);
            let mut next_style = style.clone();
            next_style.italic = true;
            parse_inline_rec(inner, &next_style, out);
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
        let not_longer_delim = !(dlen == 1 && after_close.starts_with(delim));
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
            && prev.link_url == run.link_url
        {
            prev.text.push_str(&run.text);
            continue;
        }
        merged.push(run);
    }
    merged
}

// ============================================================================
// TOC Planning & OOXML Body Rendering
// ============================================================================

fn detect_vietnamese_content(blocks: &[MdBlock]) -> bool {
    let is_vn_char = |c: char| {
        matches!(
            c,
            'ă' | 'Ă'
                | 'â'
                | 'Â'
                | 'đ'
                | 'Đ'
                | 'ê'
                | 'Ê'
                | 'ô'
                | 'Ô'
                | 'ơ'
                | 'Ơ'
                | 'ư'
                | 'Ư'
                | '\u{1EA0}'..='\u{1EF9}'
        )
    };
    blocks.iter().any(|b| match b {
        MdBlock::Heading { text, .. } | MdBlock::Paragraph { text } | MdBlock::ListItem { text, .. } => {
            text.chars().any(is_vn_char)
        }
        MdBlock::Table { headers, .. } => headers.iter().any(|h| h.chars().any(is_vn_char)),
        MdBlock::Blockquote { paragraphs } => paragraphs.iter().any(|p| p.chars().any(is_vn_char)),
        _ => false,
    })
}

fn should_render_toc(blocks: &[MdBlock], cleaned_chars: usize, mode: TocMode) -> bool {
    let has_marker = blocks.iter().any(|b| matches!(b, MdBlock::TocMarker));
    let total_headings = blocks
        .iter()
        .filter(|b| matches!(b, MdBlock::Heading { .. }))
        .count();
    let section_headings = blocks
        .iter()
        .filter(|b| matches!(b, MdBlock::Heading { level, .. } if *level >= 2 && *level <= 4))
        .count();

    match mode {
        TocMode::Never => false,
        TocMode::Always => total_headings >= 1,
        TocMode::Auto => {
            has_marker
                || (cleaned_chars >= AUTO_TOC_MIN_CHARS
                    && (section_headings >= AUTO_TOC_MIN_SECTION_HEADINGS || total_headings >= 5))
        }
    }
}

fn plan_toc_entries_and_bookmarks(
    blocks: &[MdBlock],
    ctx: &RenderContext,
) -> (Vec<(u32, String)>, Vec<TocEntry>, Option<usize>) {
    let h1_count = blocks
        .iter()
        .filter(|b| matches!(b, MdBlock::Heading { level: 1, .. }))
        .count();
    let first_heading_is_h1 = blocks
        .iter()
        .find_map(|b| match b {
            MdBlock::Heading { level, .. } => Some(*level == 1),
            _ => None,
        })
        .unwrap_or(false);
    let single_doc_title_h1 = h1_count == 1 && first_heading_is_h1;

    // Assign deterministic `_Toc1001..` bookmarks to every heading in document order.
    let mut heading_bookmarks: Vec<(u32, String)> = Vec::new();
    let mut next_bkmk_id = 1u32;
    for b in blocks {
        if matches!(b, MdBlock::Heading { .. }) {
            let anchor = format!("_Toc{}", 1000 + next_bkmk_id);
            heading_bookmarks.push((next_bkmk_id, anchor));
            next_bkmk_id += 1;
        }
    }

    if !ctx.emit_toc {
        return (heading_bookmarks, Vec::new(), None);
    }

    // Determine auto TOC insertion index when no explicit `[TOC]` marker exists:
    // place right before the first `##` section heading (after `# Title` + metadata/callout intro).
    let has_explicit_marker = blocks.iter().any(|b| matches!(b, MdBlock::TocMarker));
    let auto_insert_before = if has_explicit_marker {
        None
    } else if single_doc_title_h1 {
        blocks
            .iter()
            .position(|b| matches!(b, MdBlock::Heading { level, .. } if *level >= 2))
            .or(Some(1))
    } else {
        Some(0)
    };

    // Count eligible TOC headings first so TOC vertical height is accounted for in pagination.
    let mut eligible_count = 0usize;
    let mut seen_h_idx = 0usize;
    for b in blocks {
        if let MdBlock::Heading { level, .. } = b {
            let skip = single_doc_title_h1 && seen_h_idx == 0 && *level == 1;
            seen_h_idx += 1;
            if skip {
                continue;
            }
            let mapped = if single_doc_title_h1 {
                level.saturating_sub(1)
            } else {
                *level
            };
            if (1..=3).contains(&mapped) {
                eligible_count += 1;
            }
        }
    }

    // If a single `# Title` document had zero H2..H4 headings (e.g. `toc: true` on a tiny doc),
    // include H1 so `TocMode::Always` still produces a non-empty TOC.
    let include_h1_fallback = eligible_count == 0;
    let est_toc_twips = ((eligible_count.max(1) as u32) + 1) * 320 + 360;
    let page_cap = ctx.printable_height_dxa.max(7_200);

    let mut cur_page = 1u32;
    let mut cur_y = 0u32;
    let advance = |twips: u32, cur_page: &mut u32, cur_y: &mut u32| {
        if *cur_y + twips > page_cap && *cur_y > 0 {
            *cur_page += 1;
            *cur_y = twips.min(page_cap);
        } else {
            *cur_y += twips;
        }
    };

    let mut entries = Vec::new();
    let mut h_idx = 0usize;
    for (b_idx, block) in blocks.iter().enumerate() {
        if auto_insert_before == Some(b_idx) {
            advance(est_toc_twips, &mut cur_page, &mut cur_y);
        }
        match block {
            MdBlock::TocMarker => {
                advance(est_toc_twips, &mut cur_page, &mut cur_y);
            }
            MdBlock::PageBreak => {
                if cur_y > 0 {
                    cur_page += 1;
                    cur_y = 0;
                }
            }
            MdBlock::Heading { level, text } => {
                let (_, ref anchor) = heading_bookmarks[h_idx];
                let is_top_title = single_doc_title_h1 && h_idx == 0 && *level == 1;
                h_idx += 1;

                advance(620, &mut cur_page, &mut cur_y);
                if is_top_title && ctx.subtitle.is_some() {
                    advance(360, &mut cur_page, &mut cur_y);
                }

                if is_top_title && !include_h1_fallback {
                    continue;
                }
                let toc_level = if single_doc_title_h1 && !include_h1_fallback {
                    level.saturating_sub(1)
                } else {
                    *level
                };
                if (1..=3).contains(&toc_level) {
                    entries.push(TocEntry {
                        toc_level,
                        title_plain: strip_inline_markdown_plain(text),
                        anchor: anchor.clone(),
                        est_page: cur_page,
                    });
                }
            }
            MdBlock::Paragraph { text } => {
                let lines = (text.chars().count() as u32 / 80) + 1;
                advance(lines * ctx.line_spacing_twips + 140, &mut cur_page, &mut cur_y);
            }
            MdBlock::ListItem { text, .. } => {
                let lines = (text.chars().count() as u32 / 74) + 1;
                advance(lines * ctx.line_spacing_twips + 80, &mut cur_page, &mut cur_y);
            }
            MdBlock::Table { rows, .. } => {
                let mut table_twips = 520u32; // header row + margins
                for r in rows {
                    let max_cell_lines = r
                        .iter()
                        .map(|c| {
                            let segs = split_cell_lines(c);
                            segs.iter()
                                .map(|s| (s.chars().count() as u32 / 28) + 1)
                                .sum::<u32>()
                                .max(1)
                        })
                        .max()
                        .unwrap_or(1);
                    table_twips += max_cell_lines * 280 + 200;
                }
                advance(table_twips + 200, &mut cur_page, &mut cur_y);
            }
            MdBlock::Blockquote { paragraphs } => {
                let h = (paragraphs.len() as u32) * (ctx.line_spacing_twips * 2 + 160);
                advance(h.max(360), &mut cur_page, &mut cur_y);
            }
            MdBlock::CodeBlock { lines, .. } => {
                let h = (lines.len().max(1) as u32) * 260 + 200;
                advance(h, &mut cur_page, &mut cur_y);
            }
            MdBlock::HorizontalRule => {
                advance(240, &mut cur_page, &mut cur_y);
            }
        }
    }

    (heading_bookmarks, entries, auto_insert_before)
}

fn render_blocks_to_ooxml(
    blocks: &[MdBlock],
    ctx: &RenderContext,
    links: &mut HyperlinkRegistry,
) -> (String, RenderCounts) {
    let mut out = String::with_capacity(blocks.len() * 320);
    let mut counts = RenderCounts::default();

    let (heading_bookmarks, toc_entries, auto_toc_before) =
        plan_toc_entries_and_bookmarks(blocks, ctx);
    let mut toc_emitted = false;
    let mut heading_idx = 0usize;

    let h1_count = blocks
        .iter()
        .filter(|b| matches!(b, MdBlock::Heading { level: 1, .. }))
        .count();

    let mut active_ordered: Option<OrderedNumInstance> = None;
    let mut next_ordered_num_id = ctx.ordered_num_id;

    for (b_idx, block) in blocks.iter().enumerate() {
        if !toc_emitted && auto_toc_before == Some(b_idx) && !toc_entries.is_empty() {
            active_ordered = None;
            render_toc_sdt_ooxml(&toc_entries, ctx, &mut out);
            counts.toc_entries = toc_entries.len();
            toc_emitted = true;
        }

        if !matches!(block, MdBlock::ListItem { .. }) {
            active_ordered = None;
        }

        match block {
            MdBlock::TocMarker => {
                if !toc_emitted && !toc_entries.is_empty() {
                    render_toc_sdt_ooxml(&toc_entries, ctx, &mut out);
                    counts.toc_entries = toc_entries.len();
                    toc_emitted = true;
                }
            }
            MdBlock::PageBreak => {
                out.push_str("<w:p><w:r><w:br w:type=\"page\"/></w:r></w:p>");
            }
            MdBlock::Heading { level, text } => {
                counts.headings += 1;
                let (bkmk_id, ref anchor) = heading_bookmarks[heading_idx];
                let is_main_doc_title = heading_idx == 0 && *level == 1 && h1_count == 1;
                heading_idx += 1;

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

                out.push_str(&format!(
                    "<w:bookmarkStart w:id=\"{bkmk_id}\" w:name=\"{anchor}\"/>"
                ));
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
                render_runs(
                    &runs,
                    Some(sz_half_pts),
                    true,
                    heading_color,
                    &ctx.available_styles,
                    links,
                    &mut out,
                );
                out.push_str(&format!("<w:bookmarkEnd w:id=\"{bkmk_id}\"/>"));
                out.push_str("</w:p>");

                if is_main_doc_title && let Some(ref sub) = ctx.subtitle {
                    out.push_str("<w:p><w:pPr>");
                    if ctx.available_styles.contains("Subtitle") {
                        out.push_str("<w:pStyle w:val=\"Subtitle\"/>");
                    }
                    out.push_str("<w:keepNext/>");
                    out.push_str(&format!(
                        "<w:spacing w:before=\"0\" w:after=\"180\" w:line=\"{}\" w:lineRule=\"auto\"/>",
                        ctx.line_spacing_twips
                    ));
                    out.push_str("</w:pPr>");
                    let sub_runs = parse_inline_runs(sub);
                    let sub_sz = ctx.half_points.saturating_sub(2).max(22);
                    render_runs(
                        &sub_runs,
                        Some(sub_sz),
                        false,
                        Some("475569"),
                        &ctx.available_styles,
                        links,
                        &mut out,
                    );
                    out.push_str("</w:p>");
                }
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
                render_runs(&runs, None, false, None, &ctx.available_styles, links, &mut out);
                out.push_str("</w:p>");
            }
            MdBlock::ListItem {
                ordered,
                level,
                text,
            } => {
                counts.list_items += 1;
                let ilvl = (*level).min(8);
                let num_id = if *ordered {
                    match active_ordered {
                        Some(inst) if ilvl >= inst.root_ilvl => inst.num_id,
                        _ => {
                            let allocated = next_ordered_num_id;
                            next_ordered_num_id = next_ordered_num_id.saturating_add(1);
                            let inst = OrderedNumInstance {
                                num_id: allocated,
                                root_ilvl: ilvl,
                            };
                            counts.ordered_nums.push(inst);
                            active_ordered = Some(inst);
                            allocated
                        }
                    }
                } else {
                    if let Some(inst) = active_ordered
                        && ilvl <= inst.root_ilvl
                    {
                        active_ordered = None;
                    }
                    ctx.bullet_num_id
                };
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
                render_runs(&runs, None, false, None, &ctx.available_styles, links, &mut out);
                out.push_str("</w:p>");
            }
            MdBlock::Table {
                headers,
                alignments,
                rows,
            } => {
                counts.tables += 1;
                render_table_ooxml(headers, alignments, rows, ctx, links, &mut out);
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
                    render_runs(
                        &runs,
                        None,
                        false,
                        Some("334155"),
                        &ctx.available_styles,
                        links,
                        &mut out,
                    );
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
                        "<w:r><w:rPr><w:rFonts w:ascii=\"Consolas\" w:hAnsi=\"Consolas\" w:cs=\"Consolas\"/><w:color w:val=\"1E293B\"/><w:sz w:val=\"20\"/><w:szCs w:val=\"20\"/></w:rPr>",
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

    if !toc_emitted && !toc_entries.is_empty() {
        let mut toc_xml = String::new();
        render_toc_sdt_ooxml(&toc_entries, ctx, &mut toc_xml);
        out.insert_str(0, &toc_xml);
        counts.toc_entries = toc_entries.len();
    }

    counts.hyperlinks = links.ordered.len();
    (out, counts)
}

fn render_toc_sdt_ooxml(entries: &[TocEntry], ctx: &RenderContext, out: &mut String) {
    let toc_title = if ctx.is_vietnamese {
        "MỤC LỤC"
    } else {
        "TABLE OF CONTENTS"
    };
    let right_tab_pos = ctx.content_width_dxa;
    let entry_sz = ctx.half_points.saturating_sub(2).max(22);
    let title_sz = (ctx.half_points + 4).max(28);

    out.push_str(
        "<w:sdt><w:sdtPr><w:docPartObj><w:docPartGallery w:val=\"Table of Contents\"/><w:docPartUnique/></w:docPartObj></w:sdtPr><w:sdtContent>",
    );

    // TOC Header paragraph
    out.push_str("<w:p><w:pPr>");
    if ctx.available_styles.contains("TOCHeading") {
        out.push_str("<w:pStyle w:val=\"TOCHeading\"/>");
    }
    out.push_str("<w:keepNext/>");
    if ctx.is_standalone {
        out.push_str(
            "<w:pBdr><w:bottom w:val=\"single\" w:sz=\"6\" w:space=\"3\" w:color=\"BFDBFE\"/></w:pBdr>",
        );
    }
    out.push_str("<w:spacing w:before=\"200\" w:after=\"120\" w:line=\"276\" w:lineRule=\"auto\"/>");
    out.push_str("</w:pPr>");
    out.push_str(&format!(
        "<w:r><w:rPr><w:b/><w:bCs/><w:color w:val=\"1F3864\"/><w:sz w:val=\"{title_sz}\"/><w:szCs w:val=\"{title_sz}\"/></w:rPr><w:t>{toc_title}</w:t></w:r></w:p>"
    ));

    for (idx, entry) in entries.iter().enumerate() {
        let lvl = entry.toc_level.clamp(1, 3);
        let style_id = format!("TOC{lvl}");
        let indent_left = ((lvl - 1) as u32) * 320;
        let is_lvl1 = lvl == 1;
        let before = if is_lvl1 { 80 } else { 20 };
        let after = if idx + 1 == entries.len() { 140 } else { 40 };

        out.push_str("<w:p><w:pPr>");
        if ctx.available_styles.contains(&style_id) {
            out.push_str(&format!("<w:pStyle w:val=\"{style_id}\"/>"));
        }
        out.push_str(&format!(
            "<w:tabs><w:tab w:val=\"right\" w:leader=\"dot\" w:pos=\"{right_tab_pos}\"/></w:tabs>"
        ));
        out.push_str(&format!(
            "<w:spacing w:before=\"{before}\" w:after=\"{after}\" w:line=\"260\" w:lineRule=\"auto\"/>"
        ));
        if indent_left > 0 {
            out.push_str(&format!("<w:ind w:left=\"{indent_left}\"/>"));
        }
        out.push_str("</w:pPr>");

        if idx == 0 {
            out.push_str(
                "<w:r><w:fldChar w:fldCharType=\"begin\"/></w:r>\
                <w:r><w:instrText xml:space=\"preserve\"> TOC \\o &quot;1-3&quot; \\h \\z \\u </w:instrText></w:r>\
                <w:r><w:fldChar w:fldCharType=\"separate\"/></w:r>",
            );
        }

        let bold_tags = if is_lvl1 { "<w:b/><w:bCs/>" } else { "" };
        let text_color = if is_lvl1 { "1F3864" } else { "1E293B" };
        out.push_str(&format!(
            "<w:hyperlink w:anchor=\"{}\" w:history=\"1\">",
            escape_xml_attr(&entry.anchor)
        ));
        out.push_str(&format!(
            "<w:r><w:rPr>{bold_tags}<w:noProof/><w:color w:val=\"{text_color}\"/><w:sz w:val=\"{entry_sz}\"/><w:szCs w:val=\"{entry_sz}\"/></w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r>",
            escape_xml_text(&entry.title_plain)
        ));
        out.push_str(&format!(
            "<w:r><w:rPr><w:noProof/><w:color w:val=\"94A3B8\"/><w:sz w:val=\"{entry_sz}\"/><w:szCs w:val=\"{entry_sz}\"/></w:rPr><w:tab/></w:r>"
        ));
        out.push_str(&format!(
            "<w:r><w:rPr>{bold_tags}<w:noProof/><w:color w:val=\"{text_color}\"/><w:sz w:val=\"{entry_sz}\"/><w:szCs w:val=\"{entry_sz}\"/></w:rPr><w:t>{}</w:t></w:r>",
            entry.est_page
        ));
        out.push_str("</w:hyperlink>");

        if idx + 1 == entries.len() {
            out.push_str("<w:r><w:fldChar w:fldCharType=\"end\"/></w:r>");
        }

        out.push_str("</w:p>");
    }

    out.push_str("</w:sdtContent></w:sdt>");
    out.push_str("<w:p><w:pPr><w:spacing w:before=\"0\" w:after=\"80\"/></w:pPr></w:p>");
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

#[allow(clippy::too_many_arguments)]
fn render_runs(
    runs: &[InlineRun],
    force_sz_half_pts: Option<u32>,
    force_bold: bool,
    force_color: Option<&str>,
    available_styles: &HashSet<String>,
    links: &mut HyperlinkRegistry,
    out: &mut String,
) {
    let mut open_link_rid: Option<String> = None;

    for run in runs {
        let run_rid = if run.is_break {
            None
        } else {
            run.link_url.as_deref().and_then(|u| links.register(u))
        };

        if open_link_rid != run_rid {
            if open_link_rid.is_some() {
                out.push_str("</w:hyperlink>");
            }
            if let Some(ref rid) = run_rid {
                out.push_str(&format!("<w:hyperlink r:id=\"{rid}\" w:history=\"1\">"));
            }
            open_link_rid = run_rid;
        }

        if run.is_break {
            out.push_str("<w:r><w:br/></w:r>");
            continue;
        }

        let bold = force_bold || run.bold;
        let italic = run.italic;
        let strike = run.strike;
        let code = run.code;
        let is_link = run.link_url.is_some();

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
            if is_link && open_link_rid.is_some() && available_styles.contains("Hyperlink") {
                out.push_str("<w:rStyle w:val=\"Hyperlink\"/>");
            }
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
                out.push_str("<w:color w:val=\"0563C1\"/>");
            } else if let Some(color) = force_color {
                out.push_str(&format!("<w:color w:val=\"{color}\"/>"));
            }
            if let Some(sz) = force_sz_half_pts {
                out.push_str(&format!("<w:sz w:val=\"{sz}\"/><w:szCs w:val=\"{sz}\"/>"));
            } else if code {
                out.push_str("<w:sz w:val=\"20\"/><w:szCs w:val=\"20\"/>");
            }
            if is_link {
                out.push_str("<w:u w:val=\"single\"/>");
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

    if open_link_rid.is_some() {
        out.push_str("</w:hyperlink>");
    }
}

fn infer_effective_table_alignments(
    headers: &[String],
    alignments: &[TableAlign],
    rows: &[Vec<String>],
) -> Vec<TableAlign> {
    let col_count = headers.len().max(1);
    let mut effective = Vec::with_capacity(col_count);

    for c in 0..col_count {
        let explicit = alignments.get(c).copied().unwrap_or(TableAlign::Default);
        if explicit != TableAlign::Default || c == 0 || rows.is_empty() {
            effective.push(explicit);
            continue;
        }
        let mut non_empty = 0usize;
        let mut numeric_like = 0usize;
        for row in rows {
            if let Some(cell) = row.get(c) {
                let plain = strip_inline_markdown_plain(cell);
                let trimmed = plain.trim();
                if !trimmed.is_empty() && trimmed != "-" && trimmed != "—" && trimmed != "N/A" {
                    non_empty += 1;
                    if is_numeric_or_metric_cell(trimmed) {
                        numeric_like += 1;
                    }
                }
            }
        }
        if non_empty > 0 && numeric_like * 5 >= non_empty * 3 {
            effective.push(TableAlign::Right);
        } else {
            effective.push(TableAlign::Default);
        }
    }

    effective
}

fn is_numeric_or_metric_cell(s: &str) -> bool {
    let digit_count = s.chars().filter(|c| c.is_ascii_digit()).count();
    if digit_count == 0 {
        return false;
    }
    let first_non_sign = s
        .trim_start_matches(['+', '-', '\u{2212}', '~', '≈', '>', '<', '≥', '≤', '(', '$', '€', '₫', ' '])
        .chars()
        .next();
    let starts_numeric_or_currency = first_non_sign.is_some_and(|c| c.is_ascii_digit())
        || s.starts_with("US$")
        || s.starts_with("USD")
        || s.starts_with("VNĐ")
        || s.starts_with("VND");
    if !starts_numeric_or_currency {
        return false;
    }
    let alpha_words = s
        .split_whitespace()
        .filter(|w| w.chars().any(char::is_alphabetic))
        .count();
    alpha_words <= 3 && s.chars().count() <= 32
}

fn is_summary_total_row(row: &[String]) -> bool {
    let Some(first) = row.first() else {
        return false;
    };
    let plain = strip_inline_markdown_plain(first).to_lowercase();
    let t = plain.trim();
    t == "tổng"
        || t.starts_with("tổng cộng")
        || t.starts_with("tổng số")
        || t == "total"
        || t.starts_with("total ")
        || t.starts_with("grand total")
        || t.starts_with("bình quân")
        || t.starts_with("trung bình")
}

fn render_table_ooxml(
    headers: &[String],
    alignments: &[TableAlign],
    rows: &[Vec<String>],
    ctx: &RenderContext,
    links: &mut HyperlinkRegistry,
    out: &mut String,
) {
    let col_count = headers.len().max(1);
    let col_widths = compute_table_column_widths(headers, rows, ctx.content_width_dxa);
    let total_w: u32 = col_widths.iter().sum();
    let effective_aligns = infer_effective_table_alignments(headers, alignments, rows);

    out.push_str("<w:tbl><w:tblPr>");
    if ctx.available_styles.contains("TableGrid") {
        out.push_str("<w:tblStyle w:val=\"TableGrid\"/>");
    }
    out.push_str(&format!("<w:tblW w:w=\"{total_w}\" w:type=\"dxa\"/>"));
    out.push_str(
        "<w:tblBorders>\
        <w:top w:val=\"single\" w:sz=\"8\" w:space=\"0\" w:color=\"1F3864\"/>\
        <w:left w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
        <w:bottom w:val=\"single\" w:sz=\"8\" w:space=\"0\" w:color=\"1F3864\"/>\
        <w:right w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
        <w:insideH w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
        <w:insideV w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
        </w:tblBorders>",
    );
    out.push_str("<w:tblLayout w:type=\"fixed\"/>");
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
    for (c, &w) in col_widths.iter().enumerate().take(col_count) {
        let cell_text = headers.get(c).map(String::as_str).unwrap_or("");
        let align = effective_aligns.get(c).copied().unwrap_or(TableAlign::Default);
        out.push_str(&format!(
            "<w:tc><w:tcPr><w:tcW w:w=\"{w}\" w:type=\"dxa\"/><w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"1F3864\"/><w:vAlign w:val=\"center\"/></w:tcPr>"
        ));
        render_table_cell_paragraphs(cell_text, align, cell_sz, true, Some("FFFFFF"), ctx, links, out);
        out.push_str("</w:tc>");
    }
    out.push_str("</w:tr>");

    // Data rows
    for (r_idx, row) in rows.iter().enumerate() {
        let is_total = is_summary_total_row(row);
        out.push_str("<w:tr><w:trPr><w:cantSplit/></w:trPr>");
        let fill = if is_total {
            Some("E8EEF7")
        } else if r_idx % 2 == 1 {
            Some("F8FAFC")
        } else {
            None
        };
        for (c, &w) in col_widths.iter().enumerate().take(col_count) {
            let cell_text = row.get(c).map(String::as_str).unwrap_or("");
            let align = effective_aligns.get(c).copied().unwrap_or(TableAlign::Default);
            out.push_str(&format!("<w:tc><w:tcPr><w:tcW w:w=\"{w}\" w:type=\"dxa\"/>"));
            if is_total {
                out.push_str(
                    "<w:tcBorders><w:top w:val=\"single\" w:sz=\"6\" w:space=\"0\" w:color=\"64748B\"/></w:tcBorders>",
                );
            }
            if let Some(bg) = fill {
                out.push_str(&format!(
                    "<w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"{bg}\"/>"
                ));
            }
            out.push_str("<w:vAlign w:val=\"top\"/></w:tcPr>");
            let text_color = if is_total { Some("0F172A") } else { None };
            render_table_cell_paragraphs(
                cell_text,
                align,
                cell_sz,
                is_total,
                text_color,
                ctx,
                links,
                out,
            );
            out.push_str("</w:tc>");
        }
        out.push_str("</w:tr>");
    }

    out.push_str("</w:tbl>");
    out.push_str("<w:p><w:pPr><w:spacing w:before=\"0\" w:after=\"80\"/></w:pPr></w:p>");
}

#[allow(clippy::too_many_arguments)]
fn render_table_cell_paragraphs(
    raw_cell: &str,
    align: TableAlign,
    cell_sz: u32,
    force_bold: bool,
    force_color: Option<&str>,
    ctx: &RenderContext,
    links: &mut HyperlinkRegistry,
    out: &mut String,
) {
    // Split multi-line cells (`<br>`, `<br/>`, `<br />`, `\n`) into clean separate `<w:p>` elements
    // and convert any manual `- ` / `• ` cell bullets into real OOXML `<w:numPr>` bullet paragraphs.
    let segments = split_cell_lines(raw_cell);
    for seg in segments {
        let trimmed = seg.trim();
        let bullet_stripped = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("• "))
            .or_else(|| trimmed.strip_prefix("* "));

        out.push_str("<w:p><w:pPr>");
        if bullet_stripped.is_some() {
            if ctx.available_styles.contains("ListParagraph") {
                out.push_str("<w:pStyle w:val=\"ListParagraph\"/>");
            }
            out.push_str(&format!(
                "<w:numPr><w:ilvl w:val=\"0\"/><w:numId w:val=\"{}\"/></w:numPr>",
                ctx.bullet_num_id
            ));
        }
        out.push_str("<w:spacing w:before=\"20\" w:after=\"20\" w:line=\"240\" w:lineRule=\"auto\"/>");
        if bullet_stripped.is_some() {
            out.push_str("<w:ind w:left=\"320\" w:hanging=\"200\"/>");
        } else {
            push_table_jc(align, out);
        }
        out.push_str("</w:pPr>");

        let content = bullet_stripped.unwrap_or(trimmed);
        let runs = parse_inline_runs(content);
        render_runs(
            &runs,
            Some(cell_sz),
            force_bold,
            force_color,
            &ctx.available_styles,
            links,
            out,
        );
        out.push_str("</w:p>");
    }
}

fn split_cell_lines(raw: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut i = 0usize;
    while i < raw.len() {
        let rest = &raw[i..];
        if rest.starts_with('\n') {
            parts.push(std::mem::take(&mut current));
            i += 1;
            continue;
        }
        if let Some(br_len) = match_html_br(rest) {
            parts.push(std::mem::take(&mut current));
            i += br_len;
            continue;
        }
        let Some(ch) = rest.chars().next() else {
            break;
        };
        current.push(ch);
        i += ch.len_utf8();
    }
    parts.push(current);
    let non_empty: Vec<String> = parts
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if non_empty.is_empty() {
        vec![String::new()]
    } else {
        non_empty
    }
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
        weights[c] = weights[c].max(strip_inline_markdown_plain(h).chars().count().min(48));
    }
    for row in rows {
        for (c, cell) in row.iter().enumerate().take(n) {
            let max_line = split_cell_lines(cell)
                .into_iter()
                .map(|l| strip_inline_markdown_plain(&l).chars().count())
                .max()
                .unwrap_or(0);
            weights[c] = weights[c].max(max_line.min(64));
        }
    }
    let total_weight: usize = weights.iter().sum::<usize>().max(1);
    let floor_col = (total_dxa / (n as u32)).clamp(120, 360);
    let min_col = (total_dxa / (n as u32 * 3)).max(720).min(total_dxa / n as u32);
    let mut widths: Vec<u32> = weights
        .iter()
        .map(|&w| (((w as u64) * (total_dxa as u64)) / (total_weight as u64)) as u32)
        .map(|w| w.max(min_col))
        .collect();

    let current_sum: u32 = widths.iter().sum();
    if current_sum != total_dxa && !widths.is_empty() && current_sum > 0 {
        let mut adjusted = Vec::with_capacity(n);
        let mut running = 0u32;
        for (idx, &w) in widths.iter().enumerate() {
            if idx + 1 == n {
                adjusted.push(total_dxa.saturating_sub(running).max(floor_col));
            } else {
                let scaled = (((w as u64) * (total_dxa as u64)) / (current_sum as u64)) as u32;
                let max_allowed = total_dxa
                    .saturating_sub(running)
                    .saturating_sub(((n - idx - 1) as u32) * floor_col);
                let clamped = scaled.max(floor_col).min(max_allowed.max(floor_col));
                running = running.saturating_add(clamped);
                adjusted.push(clamped);
            }
        }
        // Guarantee exact sum == total_dxa by absorbing any residual delta in the widest column.
        let adj_sum: u32 = adjusted.iter().sum();
        if adj_sum != total_dxa
            && let Some((widest_idx, _)) = adjusted
                .iter()
                .enumerate()
                .max_by_key(|&(_, &val)| val)
        {
            if adj_sum < total_dxa {
                adjusted[widest_idx] += total_dxa - adj_sum;
            } else {
                let excess = adj_sum - total_dxa;
                adjusted[widest_idx] = adjusted[widest_idx].saturating_sub(excess).max(120);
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
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

fn escape_xml_attr(input: &str) -> String {
    escape_xml_text(input)
}

// ============================================================================
// Standalone DOCX Builder
// ============================================================================

fn compute_standalone_page_geometry(options: &MarkdownToDocxOptions) -> (u32, u32, bool) {
    let (portrait_w, portrait_h) = match options.page_size {
        PageSize::A4 => (A4_WIDTH_DXA, A4_HEIGHT_DXA),
        PageSize::Letter => (LETTER_WIDTH_DXA, LETTER_HEIGHT_DXA),
    };
    match options.orientation {
        PageOrientation::Portrait => (portrait_w, portrait_h, false),
        PageOrientation::Landscape => (portrait_h, portrait_w, true),
    }
}

fn build_standalone_docx(
    blocks: &[MdBlock],
    cleaned_chars: usize,
    options: &MarkdownToDocxOptions,
) -> std::result::Result<(Vec<u8>, RenderCounts), String> {
    let half_points = ((options.font_size_pt.clamp(8.0, 36.0)) * 2.0).round() as u32;
    let line_spacing_twips = ((options.line_spacing.clamp(1.0, 2.5)) * 240.0).round() as u32;
    let (page_w_dxa, page_h_dxa, is_landscape) = compute_standalone_page_geometry(options);
    let content_width_dxa = page_w_dxa.saturating_sub(2 * DEFAULT_MARGIN_DXA);
    let printable_height_dxa = page_h_dxa.saturating_sub(2 * DEFAULT_MARGIN_DXA);

    let mut available_styles = HashSet::new();
    for s in [
        "Normal",
        "Heading1",
        "Heading2",
        "Heading3",
        "Heading4",
        "Heading5",
        "Heading6",
        "Subtitle",
        "ListParagraph",
        "Quote",
        "TableGrid",
        "Header",
        "Footer",
        "TOCHeading",
        "TOC1",
        "TOC2",
        "TOC3",
        "Hyperlink",
    ] {
        available_styles.insert(s.to_string());
    }

    let emit_toc = should_render_toc(blocks, cleaned_chars, options.toc);
    let is_vietnamese = detect_vietnamese_content(blocks);

    let ctx = RenderContext {
        bullet_num_id: 1,
        ordered_num_id: 2,
        content_width_dxa,
        printable_height_dxa,
        available_styles,
        font_name: options.font_name.clone(),
        half_points,
        line_spacing_twips,
        is_standalone: true,
        subtitle: options.subtitle.clone(),
        emit_toc,
        is_vietnamese,
    };

    let mut links = HyperlinkRegistry::new(10);
    let (body_xml, counts) = render_blocks_to_ooxml(blocks, &ctx, &mut links);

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
        .map(strip_inline_markdown_plain)
        .map(|s| s.chars().take(90).collect::<String>());
    let has_header = effective_header.is_some();
    let footer_label = options
        .footer_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let has_footer = options.footer_page_numbers || footer_label.is_some();

    let mut sect_pr = String::from("<w:sectPr>");
    if has_header {
        sect_pr.push_str("<w:headerReference w:type=\"default\" r:id=\"rId6\"/>");
    }
    if has_footer {
        sect_pr.push_str("<w:footerReference w:type=\"default\" r:id=\"rId7\"/>");
        if has_header {
            // Keep footer/page numbers visible on Page 1 even when `<w:titlePg/>` suppresses
            // the redundant running header above the main title on Page 1.
            sect_pr.push_str("<w:footerReference w:type=\"first\" r:id=\"rId7\"/>");
        }
    }
    if is_landscape {
        sect_pr.push_str(&format!(
            "<w:pgSz w:w=\"{page_w_dxa}\" w:h=\"{page_h_dxa}\" w:orient=\"landscape\"/>"
        ));
    } else {
        sect_pr.push_str(&format!(
            "<w:pgSz w:w=\"{page_w_dxa}\" w:h=\"{page_h_dxa}\"/>"
        ));
    }
    sect_pr.push_str(&format!(
        "<w:pgMar w:top=\"{DEFAULT_MARGIN_DXA}\" w:right=\"{DEFAULT_MARGIN_DXA}\" w:bottom=\"{DEFAULT_MARGIN_DXA}\" w:left=\"{DEFAULT_MARGIN_DXA}\" w:header=\"720\" w:footer=\"720\" w:gutter=\"0\"/>"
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
    for (rid, url) in &links.ordered {
        doc_rels.push_str(&format!(
            "<Relationship Id=\"{rid}\" Type=\"{REL_HYPERLINK_TYPE}\" Target=\"{}\" TargetMode=\"External\"/>",
            escape_xml_attr(url)
        ));
    }
    doc_rels.push_str("</Relationships>");

    let styles_xml =
        build_default_styles_xml(&ctx.font_name, ctx.half_points, ctx.line_spacing_twips);
    let numbering_xml = build_default_numbering_xml(1, 2, 1, 2, &counts.ordered_nums);
    let settings_xml = build_default_settings_xml(counts.toc_entries > 0);
    let font_table_xml = build_default_font_table_xml(&ctx.font_name);
    let effective_title = options
        .title
        .as_deref()
        .or(effective_header.as_deref())
        .unwrap_or("");
    let core_xml = build_core_props_xml(effective_title);
    let app_xml = build_app_props_xml();

    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let zopts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        write_zip_entry(
            &mut zip,
            "[Content_Types].xml",
            content_types.as_bytes(),
            zopts,
        )?;
        write_zip_entry(&mut zip, "_rels/.rels", root_rels.as_bytes(), zopts)?;
        write_zip_entry(&mut zip, "word/document.xml", document_xml.as_bytes(), zopts)?;
        write_zip_entry(
            &mut zip,
            "word/_rels/document.xml.rels",
            doc_rels.as_bytes(),
            zopts,
        )?;
        write_zip_entry(&mut zip, "word/styles.xml", styles_xml.as_bytes(), zopts)?;
        write_zip_entry(
            &mut zip,
            "word/numbering.xml",
            numbering_xml.as_bytes(),
            zopts,
        )?;
        write_zip_entry(
            &mut zip,
            "word/settings.xml",
            settings_xml.as_bytes(),
            zopts,
        )?;
        write_zip_entry(
            &mut zip,
            "word/fontTable.xml",
            font_table_xml.as_bytes(),
            zopts,
        )?;
        write_zip_entry(&mut zip, "docProps/core.xml", core_xml.as_bytes(), zopts)?;
        write_zip_entry(&mut zip, "docProps/app.xml", app_xml.as_bytes(), zopts)?;

        if let Some(ref hdr) = effective_header {
            let hdr_xml = build_header_xml(hdr);
            write_zip_entry(&mut zip, "word/header1.xml", hdr_xml.as_bytes(), zopts)?;
        }
        if has_footer {
            let ftr_xml = build_footer_xml(
                footer_label,
                options.footer_page_numbers,
                content_width_dxa,
                is_vietnamese,
            );
            write_zip_entry(&mut zip, "word/footer1.xml", ftr_xml.as_bytes(), zopts)?;
        }

        zip.finish()
            .map_err(|e| format!("failed to finalize docx zip: {e}"))?;
    }

    Ok((cursor.into_inner(), counts))
}

// ============================================================================
// Template-Styled DOCX Builder
// ============================================================================

fn build_docx_from_template(
    blocks: &[MdBlock],
    cleaned_chars: usize,
    template_path: &Path,
    options: &MarkdownToDocxOptions,
) -> std::result::Result<(Vec<u8>, RenderCounts, usize), String> {
    if !template_path.is_file() {
        return Err(format!(
            "template file not found: `{}`",
            template_path.display()
        ));
    }
    let file = File::open(template_path)
        .map_err(|e| format!("failed to open template `{}`: {e}", template_path.display()))?;
    let mut archive = ZipArchive::new(file).map_err(|e| {
        format!(
            "template `{}` is not a valid .docx/.dotx ZIP archive: {e}",
            template_path.display()
        )
    })?;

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

    let available_styles = entries
        .iter()
        .find(|(n, _)| n == "word/styles.xml")
        .map(|(_, b)| extract_style_ids(&String::from_utf8_lossy(b)))
        .unwrap_or_default();

    let doc_open_tag = extract_document_open_tag(&doc_xml_raw);
    let sect_pr = extract_body_sect_pr(&doc_xml_raw).unwrap_or_else(|| {
        format!(
            "<w:sectPr><w:pgSz w:w=\"{A4_WIDTH_DXA}\" w:h=\"{A4_HEIGHT_DXA}\"/><w:pgMar w:top=\"{DEFAULT_MARGIN_DXA}\" w:right=\"{DEFAULT_MARGIN_DXA}\" w:bottom=\"{DEFAULT_MARGIN_DXA}\" w:left=\"{DEFAULT_MARGIN_DXA}\" w:header=\"720\" w:footer=\"720\" w:gutter=\"0\"/></w:sectPr>"
        )
    });
    let content_width_dxa = compute_content_width_from_sect_pr(&sect_pr);
    let printable_height_dxa = compute_printable_height_from_sect_pr(&sect_pr);

    let existing_numbering_xml = entries
        .iter()
        .find(|(n, _)| n == "word/numbering.xml")
        .map(|(_, b)| String::from_utf8_lossy(b).to_string());
    let (bullet_num_id, ordered_num_id) = match existing_numbering_xml.as_deref() {
        Some(xml) if xml.contains("</w:numbering>") => {
            let max_num = max_attr_u32(xml, "w:numId");
            (max_num.saturating_add(1), max_num.saturating_add(2))
        }
        _ => (1, 2),
    };

    let existing_rels_raw = entries
        .iter()
        .find(|(n, _)| n == "word/_rels/document.xml.rels")
        .map(|(_, b)| String::from_utf8_lossy(b).to_string())
        .unwrap_or_default();
    let start_rid = next_unused_rid(&existing_rels_raw).saturating_add(4).max(12);

    let half_points = ((options.font_size_pt.clamp(8.0, 36.0)) * 2.0).round() as u32;
    let line_spacing_twips = ((options.line_spacing.clamp(1.0, 2.5)) * 240.0).round() as u32;
    let emit_toc = should_render_toc(blocks, cleaned_chars, options.toc);
    let is_vietnamese = detect_vietnamese_content(blocks);

    let ctx = RenderContext {
        bullet_num_id,
        ordered_num_id,
        content_width_dxa,
        printable_height_dxa,
        available_styles,
        font_name: options.font_name.clone(),
        half_points,
        line_spacing_twips,
        is_standalone: false,
        subtitle: options.subtitle.clone(),
        emit_toc,
        is_vietnamese,
    };

    let mut links = HyperlinkRegistry::new(start_rid);
    let (body_xml, counts) = render_blocks_to_ooxml(blocks, &ctx, &mut links);

    let (updated_numbering, injected_new_numbering) = match existing_numbering_xml.as_deref() {
        Some(existing_xml) => (
            append_numbering_definitions(
                existing_xml,
                bullet_num_id,
                ordered_num_id,
                &counts.ordered_nums,
            ),
            false,
        ),
        None => (
            build_default_numbering_xml(1, 2, 1, 2, &counts.ordered_nums),
            true,
        ),
    };

    let new_document_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        {doc_open_tag}<w:body>{body_xml}{sect_pr}</w:body></w:document>"
    );

    let placeholder_pairs = expand_placeholder_pairs(&options.placeholders);
    let mut tpl_replacements = 0usize;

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
                let mut final_rels = if injected_new_numbering {
                    ensure_numbering_relationship(&rels_str)
                } else {
                    rels_str.to_string()
                };
                final_rels = append_hyperlink_relationships(&final_rels, &links.ordered);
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
            } else if is_replaceable_story_part(&name) {
                let raw_story = String::from_utf8_lossy(&bytes);
                let final_story = if placeholder_pairs.is_empty() {
                    raw_story.to_string()
                } else {
                    let (rep_xml, cnt) =
                        coalesce_and_replace_story_xml(&raw_story, &placeholder_pairs);
                    tpl_replacements += cnt;
                    rep_xml
                };
                let plain = extract_story_plain_text(&final_story);
                if !plain.trim().is_empty() {
                    validate_no_unresolved_placeholders(&plain, false)?;
                }
                write_zip_entry(&mut zip, &name, final_story.as_bytes(), zopts)?;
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
            let base_rels = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
                <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
                <Relationship Id=\"rId1\" Type=\"{REL_NUMBERING_TYPE}\" Target=\"numbering.xml\"/>\
                </Relationships>"
            );
            let final_rels = append_hyperlink_relationships(&base_rels, &links.ordered);
            write_zip_entry(
                &mut zip,
                "word/_rels/document.xml.rels",
                final_rels.as_bytes(),
                zopts,
            )?;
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

    Ok((cursor.into_inner(), counts, tpl_replacements))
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
    if let Some(close_rel) = slice.find("</w:sectPr>") {
        Some(slice[..close_rel + "</w:sectPr>".len()].to_string())
    } else {
        slice.find("/>").map(|gt_rel| slice[..gt_rel + 2].to_string())
    }
}

fn compute_content_width_from_sect_pr(sect_pr: &str) -> u32 {
    let page_w = extract_xml_attr_u32(sect_pr, "<w:pgSz", "w:w").unwrap_or(A4_WIDTH_DXA);
    let left = extract_xml_attr_u32(sect_pr, "<w:pgMar", "w:left").unwrap_or(DEFAULT_MARGIN_DXA);
    let right = extract_xml_attr_u32(sect_pr, "<w:pgMar", "w:right").unwrap_or(DEFAULT_MARGIN_DXA);
    let usable = page_w.saturating_sub(left.saturating_add(right));
    if (3_600..=20_000).contains(&usable) {
        usable
    } else {
        DEFAULT_CONTENT_WIDTH_DXA
    }
}

fn compute_printable_height_from_sect_pr(sect_pr: &str) -> u32 {
    let page_h = extract_xml_attr_u32(sect_pr, "<w:pgSz", "w:h").unwrap_or(A4_HEIGHT_DXA);
    let top = extract_xml_attr_u32(sect_pr, "<w:pgMar", "w:top").unwrap_or(DEFAULT_MARGIN_DXA);
    let bottom =
        extract_xml_attr_u32(sect_pr, "<w:pgMar", "w:bottom").unwrap_or(DEFAULT_MARGIN_DXA);
    let usable = page_h.saturating_sub(top.saturating_add(bottom));
    if (5_000..=24_000).contains(&usable) {
        usable
    } else {
        A4_HEIGHT_DXA - 2 * DEFAULT_MARGIN_DXA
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

fn append_numbering_definitions(
    existing_xml: &str,
    bullet_num: u32,
    fallback_ordered_num: u32,
    ordered_nums: &[OrderedNumInstance],
) -> String {
    let max_abs = max_attr_u32(existing_xml, "w:abstractNumId");
    let bullet_abs = max_abs.saturating_add(1);
    let ordered_abs = max_abs.saturating_add(2);

    let abs_xml = build_abstract_num_fragments(bullet_abs, ordered_abs);
    let num_xml = build_num_fragments(
        bullet_num,
        bullet_abs,
        fallback_ordered_num,
        ordered_abs,
        ordered_nums,
    );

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
        return build_default_numbering_xml(1, 2, 1, 2, ordered_nums);
    };

    if let Some(close_pos) = with_abs.rfind("</w:numbering>") {
        format!(
            "{}{}{}",
            &with_abs[..close_pos],
            num_xml,
            &with_abs[close_pos..]
        )
    } else {
        build_default_numbering_xml(1, 2, 1, 2, ordered_nums)
    }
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

fn append_hyperlink_relationships(rels_xml: &str, hyperlinks: &[(String, String)]) -> String {
    if hyperlinks.is_empty() {
        return rels_xml.to_string();
    }
    let Some(close_pos) = rels_xml.rfind("</Relationships>") else {
        return rels_xml.to_string();
    };
    let mut tags = String::new();
    for (rid, url) in hyperlinks {
        tags.push_str(&format!(
            "<Relationship Id=\"{rid}\" Type=\"{REL_HYPERLINK_TYPE}\" Target=\"{}\" TargetMode=\"External\"/>",
            escape_xml_attr(url)
        ));
    }
    format!(
        "{}{}{}",
        &rels_xml[..close_pos],
        tags,
        &rels_xml[close_pos..]
    )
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
    let override_tag =
        format!("<Override PartName=\"/word/numbering.xml\" ContentType=\"{CT_NUMBERING}\"/>");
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
    let rfonts = format!(
        "<w:rFonts w:ascii=\"{font}\" w:hAnsi=\"{font}\" w:cs=\"{font}\" w:eastAsia=\"{font}\"/>"
    );
    let h1_sz = (half_points + 10).max(32);
    let h2_sz = (half_points + 6).max(28);
    let h3_sz = (half_points + 2).max(26);
    let h4_sz = half_points.max(24);
    let h5_sz = half_points.max(22);
    let h6_sz = half_points.max(22);
    let sub_sz = half_points.saturating_sub(2).max(22);
    let toc_sz = half_points.saturating_sub(2).max(22);

    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <w:styles xmlns:w=\"{W_NS}\">\
        <w:docDefaults>\
          <w:rPrDefault><w:rPr>\
            {rfonts}\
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
          <w:rPr>{rfonts}<w:b/><w:bCs/><w:color w:val=\"1F3864\"/><w:sz w:val=\"{h1_sz}\"/><w:szCs w:val=\"{h1_sz}\"/></w:rPr>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"Heading2\">\
          <w:name w:val=\"heading 2\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:qFormat/>\
          <w:pPr><w:keepNext/><w:spacing w:before=\"240\" w:after=\"100\"/><w:outlineLvl w:val=\"1\"/></w:pPr>\
          <w:rPr>{rfonts}<w:b/><w:bCs/><w:color w:val=\"2F5496\"/><w:sz w:val=\"{h2_sz}\"/><w:szCs w:val=\"{h2_sz}\"/></w:rPr>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"Heading3\">\
          <w:name w:val=\"heading 3\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:qFormat/>\
          <w:pPr><w:keepNext/><w:spacing w:before=\"180\" w:after=\"80\"/><w:outlineLvl w:val=\"2\"/></w:pPr>\
          <w:rPr>{rfonts}<w:b/><w:bCs/><w:color w:val=\"1F4E79\"/><w:sz w:val=\"{h3_sz}\"/><w:szCs w:val=\"{h3_sz}\"/></w:rPr>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"Heading4\">\
          <w:name w:val=\"heading 4\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:qFormat/>\
          <w:pPr><w:keepNext/><w:spacing w:before=\"140\" w:after=\"60\"/><w:outlineLvl w:val=\"3\"/></w:pPr>\
          <w:rPr>{rfonts}<w:b/><w:bCs/><w:color w:val=\"2F5496\"/><w:sz w:val=\"{h4_sz}\"/><w:szCs w:val=\"{h4_sz}\"/></w:rPr>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"Heading5\">\
          <w:name w:val=\"heading 5\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:qFormat/>\
          <w:pPr><w:keepNext/><w:spacing w:before=\"120\" w:after=\"60\"/><w:outlineLvl w:val=\"4\"/></w:pPr>\
          <w:rPr>{rfonts}<w:b/><w:bCs/><w:sz w:val=\"{h5_sz}\"/><w:szCs w:val=\"{h5_sz}\"/></w:rPr>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"Heading6\">\
          <w:name w:val=\"heading 6\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:qFormat/>\
          <w:pPr><w:keepNext/><w:spacing w:before=\"120\" w:after=\"60\"/><w:outlineLvl w:val=\"5\"/></w:pPr>\
          <w:rPr>{rfonts}<w:b/><w:bCs/><w:i/><w:sz w:val=\"{h6_sz}\"/><w:szCs w:val=\"{h6_sz}\"/></w:rPr>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"Subtitle\">\
          <w:name w:val=\"Subtitle\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:qFormat/>\
          <w:pPr><w:keepNext/><w:spacing w:before=\"0\" w:after=\"180\"/></w:pPr>\
          <w:rPr>{rfonts}<w:i/><w:color w:val=\"475569\"/><w:sz w:val=\"{sub_sz}\"/><w:szCs w:val=\"{sub_sz}\"/></w:rPr>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"ListParagraph\">\
          <w:name w:val=\"List Paragraph\"/><w:basedOn w:val=\"Normal\"/><w:qFormat/>\
          <w:pPr><w:ind w:left=\"720\"/></w:pPr>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"Quote\">\
          <w:name w:val=\"Quote\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:qFormat/>\
          <w:rPr>{rfonts}<w:i/><w:color w:val=\"334155\"/></w:rPr>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"TOCHeading\">\
          <w:name w:val=\"TOC Heading\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:qFormat/>\
          <w:pPr><w:keepNext/><w:spacing w:before=\"200\" w:after=\"120\"/></w:pPr>\
          <w:rPr>{rfonts}<w:b/><w:bCs/><w:color w:val=\"1F3864\"/><w:sz w:val=\"{h2_sz}\"/><w:szCs w:val=\"{h2_sz}\"/></w:rPr>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"TOC1\">\
          <w:name w:val=\"toc 1\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/>\
          <w:pPr><w:spacing w:before=\"80\" w:after=\"40\"/></w:pPr>\
          <w:rPr>{rfonts}<w:b/><w:bCs/><w:sz w:val=\"{toc_sz}\"/><w:szCs w:val=\"{toc_sz}\"/></w:rPr>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"TOC2\">\
          <w:name w:val=\"toc 2\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/>\
          <w:pPr><w:spacing w:before=\"20\" w:after=\"40\"/><w:ind w:left=\"320\"/></w:pPr>\
          <w:rPr>{rfonts}<w:sz w:val=\"{toc_sz}\"/><w:szCs w:val=\"{toc_sz}\"/></w:rPr>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"TOC3\">\
          <w:name w:val=\"toc 3\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/>\
          <w:pPr><w:spacing w:before=\"20\" w:after=\"40\"/><w:ind w:left=\"640\"/></w:pPr>\
          <w:rPr>{rfonts}<w:sz w:val=\"{toc_sz}\"/><w:szCs w:val=\"{toc_sz}\"/></w:rPr>\
        </w:style>\
        <w:style w:type=\"character\" w:styleId=\"Hyperlink\">\
          <w:name w:val=\"Hyperlink\"/>\
          <w:rPr><w:color w:val=\"0563C1\"/><w:u w:val=\"single\"/></w:rPr>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"Header\">\
          <w:name w:val=\"header\"/><w:basedOn w:val=\"Normal\"/>\
          <w:rPr>{rfonts}<w:color w:val=\"64748B\"/><w:sz w:val=\"20\"/><w:szCs w:val=\"20\"/></w:rPr>\
        </w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"Footer\">\
          <w:name w:val=\"footer\"/><w:basedOn w:val=\"Normal\"/>\
          <w:rPr>{rfonts}<w:color w:val=\"64748B\"/><w:sz w:val=\"20\"/><w:szCs w:val=\"20\"/></w:rPr>\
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

fn format_ordered_num_xml(inst: OrderedNumInstance, ordered_abs: u32) -> String {
    let mut overrides = String::from(
        "<w:lvlOverride w:ilvl=\"0\"><w:startOverride w:val=\"1\"/></w:lvlOverride>",
    );
    if inst.root_ilvl > 0 {
        overrides.push_str(&format!(
            "<w:lvlOverride w:ilvl=\"{}\"><w:startOverride w:val=\"1\"/></w:lvlOverride>",
            inst.root_ilvl
        ));
    }
    format!(
        "<w:num w:numId=\"{}\"><w:abstractNumId w:val=\"{ordered_abs}\"/>{overrides}</w:num>",
        inst.num_id
    )
}

fn build_num_fragments(
    bullet_num: u32,
    bullet_abs: u32,
    fallback_ordered_num: u32,
    ordered_abs: u32,
    ordered_nums: &[OrderedNumInstance],
) -> String {
    let mut out = format!(
        "<w:num w:numId=\"{bullet_num}\"><w:abstractNumId w:val=\"{bullet_abs}\"/></w:num>"
    );
    if ordered_nums.is_empty() {
        out.push_str(&format_ordered_num_xml(
            OrderedNumInstance {
                num_id: fallback_ordered_num,
                root_ilvl: 0,
            },
            ordered_abs,
        ));
    } else {
        for &inst in ordered_nums {
            out.push_str(&format_ordered_num_xml(inst, ordered_abs));
        }
    }
    out
}

fn build_default_numbering_xml(
    bullet_abs: u32,
    ordered_abs: u32,
    bullet_num: u32,
    fallback_ordered_num: u32,
    ordered_nums: &[OrderedNumInstance],
) -> String {
    let abs_frag = build_abstract_num_fragments(bullet_abs, ordered_abs);
    let num_frag = build_num_fragments(
        bullet_num,
        bullet_abs,
        fallback_ordered_num,
        ordered_abs,
        ordered_nums,
    );
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <w:numbering xmlns:w=\"{W_NS}\">{abs_frag}{num_frag}</w:numbering>"
    )
}

fn build_default_settings_xml(has_toc: bool) -> String {
    let update_fields = if has_toc {
        "<w:updateFields w:val=\"true\"/>"
    } else {
        ""
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <w:settings xmlns:w=\"{W_NS}\">\
          <w:zoom w:percent=\"100\"/>\
          <w:defaultTabStop w:val=\"720\"/>\
          {update_fields}\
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
          <w:p><w:pPr><w:pStyle w:val=\"Header\"/>\
            <w:pBdr><w:bottom w:val=\"single\" w:sz=\"4\" w:space=\"4\" w:color=\"CBD5E1\"/></w:pBdr>\
            <w:jc w:val=\"center\"/>\
          </w:pPr>\
          <w:r><w:rPr><w:b/><w:color w:val=\"475569\"/><w:sz w:val=\"20\"/><w:szCs w:val=\"20\"/></w:rPr>\
            <w:t xml:space=\"preserve\">{text}</w:t></w:r></w:p>\
        </w:hdr>"
    )
}

fn build_footer_xml(
    footer_text: Option<&str>,
    include_page_numbers: bool,
    content_width_dxa: u32,
    is_vietnamese: bool,
) -> String {
    let page_prefix = if is_vietnamese { "Trang " } else { "Page " };
    let rpr = "<w:rPr><w:color w:val=\"64748B\"/><w:sz w:val=\"20\"/><w:szCs w:val=\"20\"/></w:rPr>";
    let page_fields = if include_page_numbers {
        format!(
            "<w:r>{rpr}<w:t xml:space=\"preserve\">{page_prefix}</w:t></w:r>\
            <w:fldSimple w:instr=\" PAGE \"><w:r>{rpr}<w:t>1</w:t></w:r></w:fldSimple>\
            <w:r>{rpr}<w:t xml:space=\"preserve\"> / </w:t></w:r>\
            <w:fldSimple w:instr=\" NUMPAGES \"><w:r>{rpr}<w:t>1</w:t></w:r></w:fldSimple>"
        )
    } else {
        String::new()
    };

    if let Some(label) = footer_text {
        let escaped_label = escape_xml_text(label);
        let tab_stop = format!(
            "<w:tabs><w:tab w:val=\"right\" w:pos=\"{content_width_dxa}\"/></w:tabs>"
        );
        let tab_run = if include_page_numbers {
            format!("<w:r>{rpr}<w:tab/></w:r>")
        } else {
            String::new()
        };
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
            <w:ftr xmlns:w=\"{W_NS}\">\
              <w:p><w:pPr><w:pStyle w:val=\"Footer\"/>\
                <w:pBdr><w:top w:val=\"single\" w:sz=\"4\" w:space=\"4\" w:color=\"CBD5E1\"/></w:pBdr>\
                {tab_stop}\
              </w:pPr>\
                <w:r>{rpr}<w:t xml:space=\"preserve\">{escaped_label}</w:t></w:r>\
                {tab_run}\
                {page_fields}\
              </w:p>\
            </w:ftr>"
        )
    } else {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
            <w:ftr xmlns:w=\"{W_NS}\">\
              <w:p><w:pPr><w:pStyle w:val=\"Footer\"/>\
                <w:pBdr><w:top w:val=\"single\" w:sz=\"4\" w:space=\"4\" w:color=\"CBD5E1\"/></w:pBdr>\
                <w:jc w:val=\"right\"/>\
              </w:pPr>\
                {page_fields}\
              </w:p>\
            </w:ftr>"
        )
    }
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

/// Tool specification for stateless atomic `.docx` patching (`doc__docx_patch`).
pub fn docx_patch_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "doc__docx_patch".to_string(),
        description: "Stateless path-based atomic `.docx` patcher: replace text/placeholders across body, tables, headers, and footers (coalescing split XML runs), update header/footer text, and append Markdown sections or tables safely at `<w:body>` level (strictly outside `<w:tc>` so headings are never trapped in table cells). Writes atomically and runs full OOXML + placeholder + cell-trap verification before returning ok.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path to the existing `.docx` file inside `<workspace>`"
                },
                "output_path": {
                    "type": "string",
                    "description": "Optional destination `.docx` path inside `<workspace>` (defaults to atomic in-place update of `path`)"
                },
                "replacements": {
                    "type": "object",
                    "description": "Optional map of `{ \"exact text or KEY\": \"replacement\" }` applied across body, tables, headers, and footers (supports both exact text and `{{KEY}}`/`<<KEY>>`/`${KEY}`/`[KEY]` placeholders)"
                },
                "placeholders": {
                    "type": "object",
                    "description": "Alias for `replacements`"
                },
                "header_text": {
                    "type": "string",
                    "description": "Optional replacement text for the document header (`word/header1.xml`)"
                },
                "footer_text": {
                    "type": "string",
                    "description": "Optional replacement text for the document footer (`word/footer1.xml`)"
                },
                "append_markdown": {
                    "type": "string",
                    "description": "Optional Markdown content (headings, paragraphs, lists, GFM pipe tables, blockquotes) appended safely at top-level `<w:body>` outside any table cell"
                },
                "append_section": {
                    "type": "object",
                    "description": "Optional structured section `{ heading, level?, body?, bullets?, table?: { headers, rows } }` appended safely at top-level `<w:body>`"
                }
            },
            "required": ["path"]
        }),
    }
}

/// Executes `doc__docx_patch` with atomic save + post-write deliverable verification.
pub fn execute_docx_patch_tool_call(
    workspace: Option<&Path>,
    args: &Value,
) -> std::result::Result<String, String> {
    let raw_path = non_empty_trimmed_str(args.get("path"))
        .ok_or_else(|| "missing `path` argument for `doc__docx_patch`".to_string())?;
    let src_path = resolve_tool_path(workspace, &raw_path);
    if !src_path.is_file() {
        return Err(format!("source .docx not found: `{}`", src_path.display()));
    }

    let raw_out = non_empty_trimmed_str(args.get("output_path")).unwrap_or(raw_path);
    let out_path = resolve_tool_path(workspace, &raw_out);
    if let Some(ws) = workspace {
        let ws_canon = agent_storage::normalize_absolute_path(ws)
            .unwrap_or_else(|_| ws.to_path_buf());
        let out_canon = agent_storage::normalize_absolute_path(&out_path)
            .unwrap_or_else(|_| out_path.clone());
        if !out_canon.starts_with(&ws_canon) {
            return Err(format!(
                "sandbox violation: `output_path` `{raw_out}` resolves outside workspace `{}`",
                ws_canon.display()
            ));
        }
    }

    let mut repl_map = parse_placeholders_arg(args.get("replacements"))?;
    let extra_ph = parse_placeholders_arg(args.get("placeholders"))?;
    for (k, v) in extra_ph {
        repl_map.entry(k).or_insert(v);
    }
    for v in repl_map.values() {
        validate_no_unresolved_placeholders(v, false)?;
    }

    let header_text = non_empty_trimmed_str(args.get("header_text"));
    if let Some(ref h) = header_text {
        validate_no_unresolved_placeholders(h, false)?;
    }
    let footer_text = non_empty_trimmed_str(args.get("footer_text"));
    if let Some(ref f) = footer_text {
        validate_no_unresolved_placeholders(f, false)?;
    }

    let mut append_md = non_empty_trimmed_str(args.get("append_markdown")).unwrap_or_default();
    if let Some(sec_obj) = args.get("append_section").and_then(Value::as_object) {
        let sec_md = structured_section_to_markdown(sec_obj)?;
        if !sec_md.trim().is_empty() {
            if !append_md.is_empty() {
                append_md.push_str("\n\n");
            }
            append_md.push_str(&sec_md);
        }
    }

    if repl_map.is_empty()
        && header_text.is_none()
        && footer_text.is_none()
        && append_md.trim().is_empty()
    {
        return Err(
            "`doc__docx_patch` requires at least one of: `replacements`/`placeholders`, `header_text`, `footer_text`, `append_markdown`, or `append_section`"
                .to_string(),
        );
    }

    // Build combined exact + placeholder replacement pairs (longest-first).
    let mut pair_map: BTreeMap<String, String> = BTreeMap::new();
    for (pat, rep) in expand_placeholder_pairs(&repl_map) {
        pair_map.entry(pat).or_insert(rep);
    }
    for (k, v) in &repl_map {
        pair_map.insert(k.clone(), v.clone());
    }
    let mut pairs: Vec<(String, String)> = pair_map.into_iter().collect();
    pairs.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));

    // Open source ZIP archive.
    let file = File::open(&src_path)
        .map_err(|e| format!("failed to open `{}`: {e}", src_path.display()))?;
    let mut archive = ZipArchive::new(file)
        .map_err(|e| format!("`{}` is not a valid .docx ZIP archive: {e}", src_path.display()))?;
    let mut entries: Vec<(String, Vec<u8>)> = Vec::with_capacity(archive.len());
    for idx in 0..archive.len() {
        let mut entry = archive
            .by_index(idx)
            .map_err(|e| format!("failed to read docx entry #{idx}: {e}"))?;
        let name = entry.name().to_string();
        if entry.is_dir() || name.ends_with('/') {
            continue;
        }
        let mut data = Vec::with_capacity(entry.size().min(4 * 1024 * 1024) as usize);
        entry
            .read_to_end(&mut data)
            .map_err(|e| format!("failed reading docx entry `{name}`: {e}"))?;
        entries.push((name, data));
    }

    if !entries.iter().any(|(n, _)| n == "word/document.xml") {
        return Err(format!(
            "`{}` is missing required `word/document.xml`",
            src_path.display()
        ));
    }

    // Prepare optional appended OOXML blocks (guaranteed top-level `<w:body>`).
    let mut appended_ooxml = String::new();
    let mut appended_links = HyperlinkRegistry::new(900);
    let mut sections_appended = 0usize;
    if !append_md.trim().is_empty() {
        let normalized = normalize_llm_markdown(&append_md);
        validate_no_unresolved_placeholders(&normalized, true)?;
        let blocks = parse_markdown_blocks(&normalized);
        if !blocks.is_empty() {
            let ctx = RenderContext {
                bullet_num_id: 1,
                ordered_num_id: 2,
                content_width_dxa: DEFAULT_CONTENT_WIDTH_DXA,
                printable_height_dxa: A4_HEIGHT_DXA - 2 * DEFAULT_MARGIN_DXA,
                available_styles: HashSet::new(),
                font_name: "Times New Roman".to_string(),
                half_points: 26,
                line_spacing_twips: 276,
                is_standalone: true,
                subtitle: None,
                emit_toc: false,
                is_vietnamese: normalized.chars().any(|c| !c.is_ascii()),
            };
            let (xml, cnt) = render_blocks_to_ooxml(&blocks, &ctx, &mut appended_links);
            appended_ooxml = xml;
            sections_appended = cnt.headings.max(1);
        }
    }

    let mut replacements_applied = 0usize;
    let mut header_updated = false;
    let mut footer_updated = false;
    let mut has_header_part = entries
        .iter()
        .any(|(n, _)| n.starts_with("word/header") && n.ends_with(".xml"));
    let mut has_footer_part = entries
        .iter()
        .any(|(n, _)| n.starts_with("word/footer") && n.ends_with(".xml"));
    let mut all_story_plain = String::new();

    for (name, bytes) in &mut entries {
        if is_replaceable_story_part(name) {
            let mut xml = std::str::from_utf8(bytes)
                .map_err(|e| format!("docx part `{name}` is not valid UTF-8: {e}"))?
                .to_string();

            if !pairs.is_empty() {
                let (updated, cnt) = coalesce_and_replace_story_xml(&xml, &pairs);
                xml = updated;
                replacements_applied += cnt;
            }

            if name == "word/document.xml" && !appended_ooxml.is_empty() {
                xml = insert_ooxml_at_body_end(&xml, &appended_ooxml)?;
            }

            if name == "word/header1.xml"
                && let Some(ref h) = header_text
            {
                xml = build_header_xml(h);
                header_updated = true;
            }
            if name == "word/footer1.xml"
                && let Some(ref f) = footer_text
            {
                let is_vi = f.chars().any(|c| !c.is_ascii());
                xml = build_footer_xml(Some(f.as_str()), true, DEFAULT_CONTENT_WIDTH_DXA, is_vi);
                footer_updated = true;
            }

            let plain = extract_story_plain_text(&xml);
            if !plain.trim().is_empty() {
                all_story_plain.push_str(&plain);
                all_story_plain.push('\n');
            }
            *bytes = xml.into_bytes();
        } else if name == "[Content_Types].xml" {
            let ct = String::from_utf8_lossy(bytes)
                .replace(CT_TEMPLATE_MAIN, CT_DOCUMENT_MAIN);
            *bytes = ct.into_bytes();
        }
    }

    // Add new header1.xml / footer1.xml if requested and not previously present in archive.
    if let Some(ref h) = header_text
        && !has_header_part
    {
        let h_xml = build_header_xml(h);
        all_story_plain.push_str(h);
        all_story_plain.push('\n');
        entries.push(("word/header1.xml".to_string(), h_xml.into_bytes()));
        wire_docx_header_or_footer(&mut entries, true, "rIdHdrPatch1");
        has_header_part = true;
        header_updated = true;
    }
    if let Some(ref f) = footer_text
        && !has_footer_part
    {
        let is_vi = f.chars().any(|c| !c.is_ascii());
        let f_xml = build_footer_xml(Some(f.as_str()), true, DEFAULT_CONTENT_WIDTH_DXA, is_vi);
        all_story_plain.push_str(f);
        all_story_plain.push('\n');
        entries.push(("word/footer1.xml".to_string(), f_xml.into_bytes()));
        wire_docx_header_or_footer(&mut entries, false, "rIdFtrPatch1");
        has_footer_part = true;
        footer_updated = true;
    }
    let _ = (has_header_part, has_footer_part);

    // Wire any new hyperlinks from appended Markdown into `word/_rels/document.xml.rels`.
    if !appended_links.ordered.is_empty()
        && let Some((_, rels_bytes)) = entries
            .iter_mut()
            .find(|(n, _)| n == "word/_rels/document.xml.rels")
    {
        let mut rels_xml = String::from_utf8_lossy(rels_bytes).to_string();
        if let Some(pos) = rels_xml.rfind("</Relationships>") {
            let mut extra = String::new();
            for (rid, url) in &appended_links.ordered {
                extra.push_str(&format!(
                    "<Relationship Id=\"{rid}\" Type=\"{REL_HYPERLINK_TYPE}\" Target=\"{}\" TargetMode=\"External\"/>",
                    escape_xml_attr(url)
                ));
            }
            rels_xml.insert_str(pos, &extra);
            *rels_bytes = rels_xml.into_bytes();
        }
    }

    if all_story_plain.trim().is_empty() {
        return Err(
            "patched .docx has an empty document body; refusing to write an empty deliverable"
                .to_string(),
        );
    }
    validate_no_unresolved_placeholders(&all_story_plain, false)?;

    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let zopts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, bytes) in &entries {
            zip.start_file(name, zopts)
                .map_err(|e| format!("failed to start zip entry `{name}`: {e}"))?;
            zip.write_all(bytes)
                .map_err(|e| format!("failed to write zip entry `{name}`: {e}"))?;
        }
        zip.finish()
            .map_err(|e| format!("failed to finalize patched .docx zip: {e}"))?;
    }

    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory `{}`: {e}", parent.display()))?;
    }

    let out_bytes = cursor.into_inner();
    write_atomic_docx(&out_path, &out_bytes)?;
    crate::verifier::verify_deliverable_file(&out_path)?;

    Ok(json!({
        "ok": true,
        "output_path": out_path.to_string_lossy(),
        "bytes_written": out_bytes.len(),
        "replacements_applied": replacements_applied,
        "sections_appended": sections_appended,
        "header_updated": header_updated,
        "footer_updated": footer_updated,
        "verified": true,
    })
    .to_string())
}

fn structured_section_to_markdown(
    sec: &serde_json::Map<String, Value>,
) -> std::result::Result<String, String> {
    let mut md = String::new();
    if let Some(heading) = sec.get("heading").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        let level = sec
            .get("level")
            .and_then(Value::as_u64)
            .unwrap_or(2)
            .clamp(1, 6) as usize;
        md.push_str(&"#".repeat(level));
        md.push(' ');
        md.push_str(heading);
        md.push_str("\n\n");
    }
    if let Some(body) = sec.get("body").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        md.push_str(body);
        md.push_str("\n\n");
    }
    if let Some(bullets) = sec.get("bullets").and_then(Value::as_array) {
        for b in bullets {
            if let Some(s) = b.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                md.push_str("- ");
                md.push_str(s);
                md.push('\n');
            }
        }
        md.push('\n');
    }
    if let Some(tbl) = sec.get("table").and_then(Value::as_object) {
        let headers: Vec<String> = tbl
            .get("headers")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        if !headers.is_empty() {
            md.push_str("| ");
            md.push_str(&headers.join(" | "));
            md.push_str(" |\n| ");
            md.push_str(&vec!["---"; headers.len()].join(" | "));
            md.push_str(" |\n");
            if let Some(rows) = tbl.get("rows").and_then(Value::as_array) {
                for row in rows {
                    if let Some(cells) = row.as_array() {
                        let strs: Vec<String> = cells
                            .iter()
                            .map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))
                            .collect();
                        md.push_str("| ");
                        md.push_str(&strs.join(" | "));
                        md.push_str(" |\n");
                    }
                }
            }
            md.push('\n');
        }
    }
    Ok(md)
}

/// Inserts rendered OOXML blocks directly into `<w:body>` before the trailing `<w:sectPr>` (or
/// `</w:body>`), strictly outside any `<w:tbl>` / `<w:tc>` so appended sections are never trapped
/// inside table cells.
fn insert_ooxml_at_body_end(doc_xml: &str, fragment: &str) -> std::result::Result<String, String> {
    let body_end = doc_xml
        .rfind("</w:body>")
        .ok_or_else(|| "word/document.xml is missing `</w:body>`".to_string())?;
    // Find the last top-level `<w:sectPr` before `</w:body>` (after any `</w:tbl>`).
    let search_slice = &doc_xml[..body_end];
    let after_last_tbl = search_slice
        .rfind("</w:tbl>")
        .map(|i| i + "</w:tbl>".len())
        .unwrap_or(0);
    let insert_pos = search_slice[after_last_tbl..]
        .rfind("<w:sectPr")
        .map(|rel| after_last_tbl + rel)
        .unwrap_or(body_end);

    let mut out = String::with_capacity(doc_xml.len() + fragment.len());
    out.push_str(&doc_xml[..insert_pos]);
    out.push_str(fragment);
    out.push_str(&doc_xml[insert_pos..]);
    Ok(out)
}

fn wire_docx_header_or_footer(entries: &mut [(String, Vec<u8>)], is_header: bool, rid: &str) {
    let (part_path, target, rel_type, ct, ref_tag) = if is_header {
        (
            "/word/header1.xml",
            "header1.xml",
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/header",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml",
            format!("<w:headerReference w:type=\"default\" r:id=\"{rid}\"/>"),
        )
    } else {
        (
            "/word/footer1.xml",
            "footer1.xml",
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.footer+xml",
            format!("<w:footerReference w:type=\"default\" r:id=\"{rid}\"/>"),
        )
    };

    if let Some((_, ct_bytes)) = entries.iter_mut().find(|(n, _)| n == "[Content_Types].xml") {
        let mut ct_xml = String::from_utf8_lossy(ct_bytes).to_string();
        if !ct_xml.contains(part_path)
            && let Some(pos) = ct_xml.rfind("</Types>")
        {
            ct_xml.insert_str(
                pos,
                &format!("<Override PartName=\"{part_path}\" ContentType=\"{ct}\"/>"),
            );
            *ct_bytes = ct_xml.into_bytes();
        }
    }

    if let Some((_, rels_bytes)) = entries
        .iter_mut()
        .find(|(n, _)| n == "word/_rels/document.xml.rels")
    {
        let mut rels_xml = String::from_utf8_lossy(rels_bytes).to_string();
        if !rels_xml.contains(target)
            && let Some(pos) = rels_xml.rfind("</Relationships>")
        {
            rels_xml.insert_str(
                pos,
                &format!("<Relationship Id=\"{rid}\" Type=\"{rel_type}\" Target=\"{target}\"/>"),
            );
            *rels_bytes = rels_xml.into_bytes();
        }
    }

    if let Some((_, doc_bytes)) = entries.iter_mut().find(|(n, _)| n == "word/document.xml") {
        let mut doc_xml = String::from_utf8_lossy(doc_bytes).to_string();
        if !doc_xml.contains(&ref_tag)
            && let Some(sect_pos) = doc_xml.rfind("<w:sectPr")
            && let Some(gt_rel) = doc_xml[sect_pos..].find('>')
        {
            let insert_at = sect_pos + gt_rel + 1;
            doc_xml.insert_str(insert_at, &ref_tag);
            *doc_bytes = doc_xml.into_bytes();
        }
    }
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
        assert!(runs.iter().any(|r| {
            r.link_url.as_deref() == Some("https://cafef.vn") && r.text == "CafeF"
        }));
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
        assert_eq!(report.hyperlinks, 1);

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
        assert!(doc_xml.contains("w:footerReference w:type=\"first\""));
        assert!(doc_xml.contains("<w:hyperlink r:id=\"rId10\""));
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

        let tpl_opts = MarkdownToDocxOptions {
            header_text: Some("CUSTOM TEMPLATE HEADER STYLING".to_string()),
            footer_page_numbers: true,
            font_name: "Georgia".to_string(),
            ..Default::default()
        };
        let placeholder_md =
            "# TEMPLATE PLACEHOLDER SKELETON\n\nDO NOT KEEP THIS SKELETON TEXT.\n";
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

        assert!(styles_xml.contains("Georgia"));
        assert!(header_xml.contains("CUSTOM TEMPLATE HEADER STYLING"));
        assert!(doc_xml.contains("<w:headerReference"));
        assert!(!doc_xml.contains("TEMPLATE PLACEHOLDER SKELETON"));
        assert!(!doc_xml.contains("DO NOT KEEP THIS SKELETON TEXT"));
        assert!(doc_xml.contains("Báo cáo thực tế"));
        assert!(doc_xml.contains("Phân tích chi tiết"));
        assert!(doc_xml.contains("quan trọng"));
        assert!(doc_xml.contains("đầy đủ"));
    }

    #[test]
    fn docx_patch_replaces_updates_header_footer_and_appends_outside_table() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path();
        let src = ws.join("report.docx");
        convert_markdown_to_docx(
            "# Initial Report\n\nClient: Acme Old.\n\n| Item | Cost |\n| --- | ---: |\n| Hosting | 1200 |\n",
            &src,
            &MarkdownToDocxOptions::default(),
        )
        .unwrap();

        let patched = ws.join("report_patched.docx");
        let res_str = execute_docx_patch_tool_call(
            Some(ws),
            &json!({
                "path": "report.docx",
                "output_path": "report_patched.docx",
                "replacements": { "Acme Old": "Acme Enterprise" },
                "header_text": "Q4 Executive Brief",
                "footer_text": "Confidential",
                "append_section": {
                    "heading": "Next Steps",
                    "level": 2,
                    "body": "Deployment starts in January 2027.",
                    "bullets": ["Audit network", "Cut over database"],
                    "table": {
                        "headers": ["Owner", "Deadline"],
                        "rows": [["Platform", "2027-01-15"]]
                    }
                }
            }),
        )
        .unwrap();
        let res: Value = serde_json::from_str(&res_str).unwrap();
        assert_eq!(res["ok"], true);
        assert_eq!(res["verified"], true);
        assert_eq!(res["header_updated"], true);
        assert_eq!(res["footer_updated"], true);
        assert!(res["replacements_applied"].as_u64().unwrap() >= 1);

        // Read back real file: verify text, OOXML validity, and zero heading-in-table entrapment
        let extracted = crate::doc_tools::extract_docx_plain_text(&patched).unwrap();
        assert!(extracted.contains("Acme Enterprise"));
        assert!(!extracted.contains("Acme Old"));
        assert!(extracted.contains("Next Steps"));
        assert!(extracted.contains("Deployment starts in January 2027."));
        assert!(crate::verifier::verify_deliverable_file(&patched).is_ok());

        // Reject placeholder injection in patch
        let err = execute_docx_patch_tool_call(
            Some(ws),
            &json!({
                "path": "report_patched.docx",
                "append_markdown": "## Draft\n\nNgày lập: DD/MM/YYYY"
            }),
        )
        .unwrap_err();
        assert!(err.contains("DD/MM/YYYY") || err.contains("placeholder"));
    }
}
