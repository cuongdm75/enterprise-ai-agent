use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use agent_types::ToolSpec;
use serde_json::{Value, json};
use zip::ZipArchive;

const DEFAULT_READ_PART_BYTES: usize = 8192;
const MAX_LIST_ENTRIES: usize = 200;
const MAX_ERROR_CELL_SAMPLES: usize = 20;
const MAX_XML_DEPTH: usize = 512;
const EMU_PER_PT: f64 = 12_700.0;

const EXCEL_ERROR_TOKENS: &[&str] = &[
    "#REF!", "#DIV/0!", "#VALUE!", "#NAME?", "#N/A", "#NUM!", "#NULL!",
];

const UNPORTABLE_EXCEL_FUNCTIONS: &[&str] = &[
    "XLOOKUP", "XMATCH", "SORT", "SORTBY", "FILTER", "UNIQUE", "SEQUENCE",
];

/// Returns the deduplicated native `doc__*` tool specifications enabled for `active_servers`.
pub fn doc_tool_specs_for_servers(active_servers: &[String]) -> Vec<ToolSpec> {
    let mut active = BTreeSet::new();
    for s in active_servers {
        let norm = s.trim().to_ascii_lowercase();
        if !norm.is_empty() {
            active.insert(norm);
        }
    }

    let mut wanted: Vec<&'static str> = Vec::new();
    let mut push_unique = |name: &'static str| {
        if !wanted.contains(&name) {
            wanted.push(name);
        }
    };

    if active.contains("word") {
        push_unique("doc__markdown_to_docx");
        push_unique("doc__docx_patch");
        push_unique("doc__ooxml_validate");
        push_unique("doc__ooxml_read_part");
    }
    if active.contains("grid") {
        push_unique("doc__spec_to_xlsx");
        push_unique("doc__xlsx_patch");
        push_unique("doc__xlsx_audit");
        push_unique("doc__ooxml_validate");
        push_unique("doc__ooxml_read_part");
    }
    if active.contains("deck") {
        push_unique("doc__outline_to_pptx");
        push_unique("doc__pptx_patch");
        push_unique("doc__pptx_inventory");
        push_unique("doc__ooxml_validate");
        push_unique("doc__ooxml_read_part");
    }
    if active.contains("pdf") {
        push_unique("doc__pdf_extract");
        push_unique("doc__pdf_transform");
        push_unique("doc__pdf_check_bboxes");
    }
    if active.contains("cad") {
        push_unique("doc__dxf_qto");
    }

    wanted.into_iter().map(spec_for_doc_tool).collect()
}

pub fn doc_extract_text_tool_spec() -> ToolSpec {
    spec_for_doc_tool("doc__extract_text")
}

pub fn doc_markdown_to_docx_tool_spec() -> ToolSpec {
    spec_for_doc_tool("doc__markdown_to_docx")
}

pub fn doc_spec_to_xlsx_tool_spec() -> ToolSpec {
    spec_for_doc_tool("doc__spec_to_xlsx")
}

pub fn doc_outline_to_pptx_tool_spec() -> ToolSpec {
    spec_for_doc_tool("doc__outline_to_pptx")
}

pub fn all_doc_tool_specs() -> Vec<ToolSpec> {
    [
        "doc__extract_text",
        "doc__markdown_to_docx",
        "doc__docx_patch",
        "doc__outline_to_pptx",
        "doc__pptx_patch",
        "doc__ooxml_validate",
        "doc__ooxml_read_part",
        "doc__spec_to_xlsx",
        "doc__xlsx_patch",
        "doc__xlsx_audit",
        "doc__pptx_inventory",
        "doc__pdf_extract",
        "doc__pdf_transform",
        "doc__pdf_check_bboxes",
        "doc__dxf_qto",
    ]
    .into_iter()
    .map(spec_for_doc_tool)
    .collect()
}

fn spec_for_doc_tool(name: &str) -> ToolSpec {
    match name {
        "doc__extract_text" => ToolSpec {
            name: "doc__extract_text".to_string(),
            description: "Read-only pure-Rust text/table extractor for Office files (.docx, .xlsx, .xlsm, .pptx, .potx) and plain text files (.txt, .md, .csv, .json, .html, .xml, .srt) without requiring external Craft MCP apps.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Path to the .docx, .xlsx, .pptx, or plain text file to read"
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Optional character offset to resume reading long documents (default: 0)"
                    },
                    "max_chars": {
                        "type": "integer",
                        "minimum": 256,
                        "maximum": 64000,
                        "description": "Maximum characters to return (default: 12000, max: 64000)"
                    }
                },
                "required": ["path"]
            }),
        },
        // --- BEGIN DOCX BUILDER SPEC ---
        "doc__markdown_to_docx" => crate::md_to_docx::markdown_to_docx_tool_spec(),
        "doc__docx_patch" => crate::md_to_docx::docx_patch_tool_spec(),
        // --- END DOCX BUILDER SPEC ---
        "doc__ooxml_validate" => ToolSpec {
            name: "doc__ooxml_validate".to_string(),
            description: "Read-only OOXML QA validator (.docx, .pptx, .xlsx, .xlsm, .potx; use word__*/grid__*/deck__* to create or edit files): checks ZIP integrity, [Content_Types].xml, root part, UTF-8/balanced XML, .rels target resolution, .docx tracked changes/comments, and .pptx slide count consistency.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Path to the OOXML file (.docx, .pptx, .xlsx, .xlsm, .potx)"
                    },
                    "check_redlining": {
                        "type": "boolean",
                        "description": "Whether to validate .docx tracked changes (<w:ins>/<w:del>/<w:delText>) and comment ranges (default: true)"
                    }
                },
                "required": ["path"]
            }),
        },
        "doc__ooxml_read_part" => ToolSpec {
            name: "doc__ooxml_read_part".to_string(),
            description: "Read-only OOXML part reader: list ZIP parts inside an OOXML file (when `part` is omitted) or read a UTF-8 XML/.rels part in bounded byte chunks.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Path to the OOXML file"
                    },
                    "part": {
                        "type": "string",
                        "description": "Optional ZIP entry path to read (e.g. 'word/document.xml'). Omit to list archive entries."
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Byte offset to start reading from (default: 0)"
                    },
                    "max_bytes": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Maximum UTF-8 bytes to return (default: 8192)"
                    }
                },
                "required": ["path"]
            }),
        },
        "doc__spec_to_xlsx" => crate::xlsx_builder::spec_to_xlsx_tool_spec(),
        "doc__xlsx_patch" => crate::xlsx_builder::xlsx_patch_tool_spec(),
        "doc__xlsx_audit" => ToolSpec {
            name: "doc__xlsx_audit".to_string(),
            description: "Audit an Excel workbook (.xlsx/.xlsm) for formula error cells (#REF!, #DIV/0!, #VALUE!, #NAME?, #N/A, #NUM!, #NULL!), uncached formulas, empty worksheets, numbers stored as text, unresolved placeholders, unportable spill functions (XLOOKUP/XMATCH/SORT/FILTER/UNIQUE/SEQUENCE), and external workbook links.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Path to the .xlsx or .xlsm workbook"
                    }
                },
                "required": ["path"]
            }),
        },
        "doc__outline_to_pptx" => ToolSpec {
            name: "doc__outline_to_pptx".to_string(),
            description: "Deterministically compile a JSON or Markdown presentation outline into a valid 16:9 (960x540 pt) `.pptx` deck (`output_path`) in one step with a coherent theme (palette + QA-safe fonts), varied layouts (`title`, `section`, `title_and_content`, `two_column`, `table`, `big_number`, `quote`, `image_with_caption`), real OOXML bullets (no manual `- ` prefixes), embedded images/SVGs, speaker notes, and >=14pt auto-split overflow protection.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "output_path": {
                        "type": "string",
                        "description": "Destination `.pptx` path inside `<workspace>` (alias: `path`)"
                    },
                    "path": {
                        "type": "string",
                        "description": "Alias for `output_path` (destination `.pptx` path inside `<workspace>`)"
                    },
                    "outline": {
                        "description": "Inline JSON deck object `{title?, subtitle?, author?, footer?, theme?, slides:[...]}`, JSON slide array, JSON string, or Markdown outline"
                    },
                    "outline_path": {
                        "type": "string",
                        "description": "Optional path to a `.json` or `.md` presentation outline file (aliases: `markdown_path`, `source`)"
                    },
                    "markdown": {
                        "type": "string",
                        "description": "Optional inline Markdown outline string (`# Title`, `## Slide`, `- ` bullets, GFM pipe tables, `> Quote`, `![caption](img)`, `Notes: ...`)"
                    },
                    "slides": {
                        "type": "array",
                        "description": "Top-level array of slide objects (`layout`, `title`, `subtitle?`, `bullets?`, `body?`, `callout?`, `left_title?`, `left_bullets?`, `right_title?`, `right_bullets?`, `headers?`, `rows?`, `big_number?`, `stat_label?`, `quote?`, `attribution?`, `image_path?`, `svg?`, `caption?`, `notes?`)",
                        "items": { "type": "object" }
                    },
                    "title": {
                        "type": "string",
                        "description": "Optional presentation title override"
                    },
                    "subtitle": {
                        "type": "string",
                        "description": "Optional presentation cover subtitle override"
                    },
                    "author": {
                        "type": "string",
                        "description": "Optional author/department metadata"
                    },
                    "footer": {
                        "type": "string",
                        "description": "Optional subtle footer label shown on content slides"
                    },
                    "theme": {
                        "description": "Theme preset (`midnight_executive`, `forest_moss`, `warm_terracotta`, `ocean_teal`, `charcoal_minimal`, `cherry_editorial`) or custom `{name?, primary?, secondary?, accent?, background?, text?, heading_font?, body_font?}`"
                    }
                }
            }),
        },
        "doc__pptx_patch" => crate::pptx_builder::pptx_patch_tool_spec(),
        "doc__pdf_extract" => ToolSpec {
            name: "doc__pdf_extract".to_string(),
            description: "Atomic PDF text extraction fast-path: extracts embedded PDF text layer via `pdfcraft-cli`; if the PDF is scanned/empty (<40 non-whitespace chars), automatically runs 1x `ocr_recognize` + `text_extract` + `doc_close` instead of looping `render_preview`. Returns structured text with `ocr_used` flag.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Path to the `.pdf` file inside `<workspace>`"
                    },
                    "pages": {
                        "type": "string",
                        "description": "Optional page range (e.g. \"1-5\" or \"1,3,5\")"
                    },
                    "language": {
                        "type": "string",
                        "description": "Optional OCR language code (default: \"en\")"
                    },
                    "force_ocr": {
                        "type": "boolean",
                        "description": "Force 1x OCR even when embedded text exists (default: false)"
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Character offset for paginating large extracted text (default: 0)"
                    },
                    "max_chars": {
                        "type": "integer",
                        "minimum": 256,
                        "maximum": 120000,
                        "description": "Maximum characters to return (default: 24000)"
                    }
                },
                "required": ["path"]
            }),
        },
        "doc__pdf_transform" => ToolSpec {
            name: "doc__pdf_transform".to_string(),
            description: "Stateless path-based PDF pipeline: `combine` multiple PDFs, `split` pages, `render_pages` (hard-capped <=4 pages to prevent render loops), or atomic 2-step `pdf_to_dwg` chaining `pdfcraft-cli export-dxf` -> `cadcraft-cli convert` with automatic temp DXF cleanup and output verification.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "operation": {
                        "type": "string",
                        "enum": ["combine", "split", "render_pages", "pdf_to_dwg"],
                        "description": "PDF transformation operation to execute"
                    },
                    "path": {
                        "type": "string",
                        "description": "Source `.pdf` path (for `split`, `render_pages`, `pdf_to_dwg`)"
                    },
                    "inputs": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Ordered list of input `.pdf` paths (for `combine`)"
                    },
                    "output_path": {
                        "type": "string",
                        "description": "Destination file path inside `<workspace>` (for `combine`, `pdf_to_dwg`, or `split` with `pages`)"
                    },
                    "output_dir": {
                        "type": "string",
                        "description": "Destination directory inside `<workspace>` (for `split` or `render_pages`)"
                    },
                    "pages": {
                        "description": "Page selection: array of 1-based page numbers (<=4 for `render_pages`) or range string like \"1-3\" (for `split`/`pdf_to_dwg`)"
                    },
                    "every": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Split every N pages (for `split`)"
                    },
                    "dpi": {
                        "type": "integer",
                        "minimum": 72,
                        "maximum": 600,
                        "description": "Render DPI for `render_pages` (default: 150)"
                    },
                    "units": {
                        "type": "string",
                        "enum": ["mm", "in"],
                        "description": "DXF/DWG units for `pdf_to_dwg` (default: \"mm\")"
                    }
                },
                "required": ["operation"]
            }),
        },
        "doc__pptx_inventory" => ToolSpec {
            name: "doc__pptx_inventory".to_string(),
            description: "Extract ordered slide inventory and semantic QA audit from a .pptx/.potx deck: slide dimensions (pt), theme fonts/colors, slide layouts, shapes (excluding sldNum) with pt bounding boxes and paragraph formatting, table/chart counts, optional speaker notes, and `qa` checks (empty slides/placeholders, unresolved placeholders, manual `- `/`• ` bullet prefixes, text overflow risks, and bullet-only monotony).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Path to the .pptx or .potx presentation"
                    },
                    "include_notes": {
                        "type": "boolean",
                        "description": "Whether to extract speaker notes per slide (default: true)"
                    }
                },
                "required": ["path"]
            }),
        },
        "doc__pdf_check_bboxes" => ToolSpec {
            name: "doc__pdf_check_bboxes".to_string(),
            description: "Validate PDF form field bounding boxes for malformed/inverted coordinates, page out-of-bounds, pairwise intersections on the same page, and font-size height clipping risks.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "fields": {
                        "type": "array",
                        "description": "Array of form field objects with page_number, description/field_name, label_bounding_box, entry_bounding_box, and optional entry_text.font_size",
                        "items": { "type": "object" }
                    },
                    "page_width": {
                        "type": "number",
                        "description": "Optional page width in points/pixels for bounds checking"
                    },
                    "page_height": {
                        "type": "number",
                        "description": "Optional page height in points/pixels for bounds checking"
                    }
                },
                "required": ["fields"]
            }),
        },
        "doc__dxf_qto" => crate::cad_qto::dxf_qto_tool_spec(),
        other => unreachable!("unknown doc tool spec `{other}`"),
    }
}

/// Executes a native `doc__*` tool call and returns a compact JSON payload string.
pub fn execute_doc_tool(
    tool_name: &str,
    args: &Value,
    max_bytes: usize,
) -> std::result::Result<String, String> {
    execute_doc_tool_with_workspace(None, tool_name, args, max_bytes)
}

/// Executes a native `doc__*` tool call with optional workspace base path resolution.
pub fn execute_doc_tool_with_workspace(
    workspace: Option<&Path>,
    tool_name: &str,
    args: &Value,
    max_bytes: usize,
) -> std::result::Result<String, String> {
    execute_doc_tool_with_read_dirs(workspace, &[], tool_name, args, max_bytes)
}

/// Executes a native `doc__*` tool call with workspace confinement plus explicit read-only roots.
pub fn execute_doc_tool_with_read_dirs(
    workspace: Option<&Path>,
    allowed_read_dirs: &[PathBuf],
    tool_name: &str,
    args: &Value,
    max_bytes: usize,
) -> std::result::Result<String, String> {
    match tool_name {
        "doc__markdown_to_docx" => execute_markdown_to_docx_tool(workspace, args),
        "doc__docx_patch" => crate::md_to_docx::execute_docx_patch_tool_call(workspace, args),
        "doc__extract_text" => {
            let path = require_existing_file_in_workspace(workspace, allowed_read_dirs, args)?;
            let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let max_chars = args
                .get("max_chars")
                .and_then(|v| v.as_u64())
                .map(|n| (n as usize).clamp(256, 64_000))
                .unwrap_or(12_000);
            extract_document_text(&path, offset, max_chars)
        }
        "doc__ooxml_validate" => {
            let path = require_existing_file_in_workspace(workspace, allowed_read_dirs, args)?;
            let check_redlining = args
                .get("check_redlining")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            ooxml_validate(&path, check_redlining)
        }
        "doc__ooxml_read_part" => {
            let path = require_existing_file_in_workspace(workspace, allowed_read_dirs, args)?;
            let part = args
                .get("part")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0);
            let cap = max_bytes.max(1024);
            let req_max = args
                .get("max_bytes")
                .and_then(|v| v.as_u64())
                .map(|n| (n as usize).clamp(1, cap))
                .unwrap_or_else(|| DEFAULT_READ_PART_BYTES.min(cap));
            ooxml_read_part(&path, part, offset, req_max)
        }
        "doc__spec_to_xlsx" => crate::xlsx_builder::execute_spec_to_xlsx_tool(workspace, args),
        "doc__xlsx_patch" => crate::xlsx_builder::execute_xlsx_patch_tool(workspace, args),
        "doc__xlsx_audit" => {
            let path = require_existing_file_in_workspace(workspace, allowed_read_dirs, args)?;
            xlsx_audit(&path)
        }
        "doc__outline_to_pptx" => execute_outline_to_pptx_doc_tool(workspace, args),
        "doc__pptx_patch" => crate::pptx_builder::execute_pptx_patch_tool(workspace, args),
        "doc__pptx_inventory" => {
            let path = require_existing_file_in_workspace(workspace, allowed_read_dirs, args)?;
            let include_notes = args
                .get("include_notes")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            pptx_inventory(&path, include_notes)
        }
        "doc__pdf_extract" => execute_pdf_extract_tool(workspace, allowed_read_dirs, args),
        "doc__pdf_transform" => execute_pdf_transform_tool(workspace, allowed_read_dirs, args),
        "doc__pdf_check_bboxes" => pdf_check_bboxes(args),
        "doc__dxf_qto" => {
            crate::cad_qto::execute_dxf_qto_tool_with_read_dirs(workspace, allowed_read_dirs, args)
        }
        other => Err(format!("unknown builtin doc tool `{other}`")),
    }
}

fn has_drive_relative_prefix(path: &Path) -> bool {
    let mut has_prefix = false;
    let mut has_root = false;
    for c in path.components() {
        match c {
            Component::Prefix(_) => has_prefix = true,
            Component::RootDir => has_root = true,
            _ => {}
        }
    }
    if has_prefix && !has_root {
        return true;
    }
    #[cfg(windows)]
    {
        let raw = path.to_string_lossy();
        let b = raw.as_bytes();
        if b.len() >= 2
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && (b.len() == 2 || !matches!(b[2], b'\\' | b'/'))
        {
            return true;
        }
    }
    false
}

/// Resolves and validates `raw` against `PathJail` (`[workspace, ...allowed_read_dirs]`).
/// Rejects NUL bytes, drive-relative Windows paths (`C:foo`), `..` escapes, and symlink escapes.
pub(crate) fn resolve_path_with_jail(
    workspace: Option<&Path>,
    allowed_read_dirs: &[PathBuf],
    raw: &str,
) -> std::result::Result<PathBuf, String> {
    if raw.is_empty() {
        return Err("sandbox violation (PathViolation): path is empty".to_string());
    }
    if raw.contains('\0') {
        return Err("sandbox violation (PathViolation): path contains NUL byte".to_string());
    }
    let stripped = agent_mcp::strip_windows_verbatim_prefix(Path::new(raw));
    if has_drive_relative_prefix(&stripped) {
        return Err(format!(
            "sandbox violation (PathViolation): drive-relative path blocked: `{raw}`"
        ));
    }

    if let Some(ws) = workspace {
        let jail = agent_mcp::PathJail::with_workspace_and_inputs(
            ws,
            allowed_read_dirs.iter().cloned(),
        )
        .map_err(|e| format!("sandbox violation (PathViolation): {e}"))?;
        return jail
            .resolve_and_check(&stripped)
            .map_err(|e| format!("sandbox violation (PathViolation): {e}"));
    }

    if !allowed_read_dirs.is_empty() {
        let jail = agent_mcp::PathJail::new(allowed_read_dirs.iter().cloned())
            .map_err(|e| format!("sandbox violation (PathViolation): {e}"))?;
        return jail
            .resolve_and_check(&stripped)
            .map_err(|e| format!("sandbox violation (PathViolation): {e}"));
    }

    if stripped
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(format!(
            "sandbox violation (PathViolation): path traversal blocked: `{raw}`"
        ));
    }
    agent_mcp::canonicalize_safe(&stripped)
        .map_err(|e| format!("sandbox violation (PathViolation): {e}"))
}

fn require_existing_file_in_workspace(
    workspace: Option<&Path>,
    allowed_read_dirs: &[PathBuf],
    args: &Value,
) -> std::result::Result<PathBuf, String> {
    let raw_path = args
        .get("path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing `path` argument".to_string())?;
    let path = resolve_path_with_jail(workspace, allowed_read_dirs, raw_path)?;
    if !path.exists() || !path.is_file() {
        return Err(format!("file not found: `{}`", path.display()));
    }
    Ok(path)
}

// --- BEGIN DOCX BUILDER DISPATCH ---
fn execute_markdown_to_docx_tool(
    workspace: Option<&Path>,
    args: &Value,
) -> std::result::Result<String, String> {
    crate::md_to_docx::execute_markdown_to_docx_tool_call(workspace, args)
}
// --- END DOCX BUILDER DISPATCH ---

fn open_zip_archive(path: &Path) -> std::result::Result<ZipArchive<File>, String> {
    let file = File::open(path)
        .map_err(|e| format!("failed to open file `{}`: {e}", path.display()))?;
    ZipArchive::new(file)
        .map_err(|e| format!("invalid ZIP archive `{}`: {e}", path.display()))
}

fn read_zip_entry_bytes(
    archive: &mut ZipArchive<File>,
    name: &str,
) -> std::result::Result<Vec<u8>, String> {
    let entry = archive
        .by_name(name)
        .map_err(|e| format!("failed to read ZIP entry `{name}`: {e}"))?;
    let mut buf = Vec::with_capacity(entry.size().min(1024 * 1024) as usize);
    entry
        .take(MAX_EXTRACT_FILE_BYTES)
        .read_to_end(&mut buf)
        .map_err(|e| format!("failed reading bytes for `{name}`: {e}"))?;
    Ok(buf)
}

fn strip_utf8_bom(s: &str) -> &str {
    s.strip_prefix('\u{feff}').unwrap_or(s)
}

// ============================================================================
// 0. doc__extract_text (Pure-Rust Office & Text Extractor)
// ============================================================================

const MAX_EXTRACT_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_EXTRACT_XLSX_ROWS_PER_SHEET: usize = 500;
const MAX_EXTRACT_XLSX_COLS: usize = 64;

fn extract_document_text(
    path: &Path,
    offset: usize,
    max_chars: usize,
) -> std::result::Result<String, String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("failed to stat `{}`: {e}", path.display()))?;
    if meta.len() > MAX_EXTRACT_FILE_BYTES {
        return Err(format!(
            "file `{}` ({} bytes) exceeds max extract size ({MAX_EXTRACT_FILE_BYTES} bytes); use `file__read_chunk` or `doc__ooxml_read_part`",
            path.display(),
            meta.len()
        ));
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let (kind, full_text) = match ext.as_str() {
        "docx" | "docm" | "dotx" | "dotm" => ("docx", extract_docx_plain_text(path)?),
        "xlsx" | "xlsm" | "xltx" | "xltm" => ("xlsx", extract_xlsx_plain_text(path)?),
        "pptx" | "pptm" | "potx" | "potm" => ("pptx", extract_pptx_plain_text(path)?),
        "pdf" => {
            return Err(format!(
                "file `{}` is a PDF document; use PdfCraft tools (`pdf__doc_open` -> `pdf__text_extract` or `pdf__tool_call` with `text_extract`/`ocr_recognize`, or `pdf__render_preview` for scanned pages) instead of `doc__extract_text`",
                path.display()
            ));
        }
        _ => {
            let bytes = std::fs::read(path)
                .map_err(|e| format!("failed to read `{}`: {e}", path.display()))?;
            if bytes.starts_with(b"%PDF-") {
                return Err(format!(
                    "file `{}` is a PDF document; use PdfCraft tools (`pdf__doc_open` -> `pdf__text_extract` or `pdf__tool_call` with `text_extract`/`ocr_recognize`, or `pdf__render_preview` for scanned pages) instead of `doc__extract_text`",
                    path.display()
                ));
            }
            if bytes.starts_with(b"PK") {
                if let Ok(mut archive) = open_zip_archive(path) {
                    let mut names = BTreeSet::new();
                    for i in 0..archive.len() {
                        if let Ok(e) = archive.by_index(i) {
                            names.insert(e.name().to_string());
                        }
                    }
                    if names.contains("word/document.xml") {
                        ("docx", extract_docx_plain_text(path)?)
                    } else if names.contains("xl/workbook.xml") {
                        ("xlsx", extract_xlsx_plain_text(path)?)
                    } else if names.contains("ppt/presentation.xml") {
                        ("pptx", extract_pptx_plain_text(path)?)
                    } else {
                        return Err(format!(
                            "file `{}` is a binary ZIP archive with unsupported structure",
                            path.display()
                        ));
                    }
                } else {
                    return Err(format!(
                        "file `{}` appears to be binary and is not a supported Office document",
                        path.display()
                    ));
                }
            } else {
                let text = std::str::from_utf8(&bytes)
                    .map(|s| strip_utf8_bom(s).to_string())
                    .map_err(|_| {
                        format!(
                            "file `{}` is binary (`.{ext}`) and cannot be extracted as UTF-8 text",
                            path.display()
                        )
                    })?;
                ("text", text)
            }
        }
    };

    let total_chars = full_text.chars().count();
    let start_char = offset.min(total_chars);
    let content: String = full_text
        .chars()
        .skip(start_char)
        .take(max_chars)
        .collect();
    let returned_chars = content.chars().count();
    let has_more = start_char + returned_chars < total_chars;

    Ok(json!({
        "ok": true,
        "kind": kind,
        "path": path.to_string_lossy(),
        "total_chars": total_chars,
        "offset": start_char,
        "next_offset": start_char + returned_chars,
        "returned_chars": returned_chars,
        "has_more": has_more,
        "content": content,
    })
    .to_string())
}

pub(crate) fn extract_docx_plain_text(path: &Path) -> std::result::Result<String, String> {
    let mut archive = open_zip_archive(path)?;
    let bytes = read_zip_entry_bytes(&mut archive, "word/document.xml")?;
    let xml = strip_utf8_bom(
        std::str::from_utf8(&bytes)
            .map_err(|e| format!("word/document.xml is not valid UTF-8: {e}"))?,
    );
    let root = parse_xml_tree(xml)?;

    fn render_paragraph(node: &XmlNode) -> String {
        let mut out = String::new();
        fn walk(n: &XmlNode, out: &mut String) {
            match n.local_name() {
                "t" => out.push_str(&n.collect_all_text()),
                "tab" => out.push('\t'),
                "br" | "cr" => out.push('\n'),
                "del" => {}
                _ => {
                    for c in &n.children {
                        walk(c, out);
                    }
                }
            }
        }
        walk(node, &mut out);
        out
    }

    let mut lines: Vec<String> = Vec::new();
    let body = root
        .find_descendants_local("body")
        .into_iter()
        .next()
        .unwrap_or(&root);

    for child in &body.children {
        match child.local_name() {
            "p" => {
                let p_text = render_paragraph(child);
                let trimmed = p_text.trim_end();
                if !trimmed.is_empty() {
                    lines.push(trimmed.to_string());
                }
            }
            "tbl" => {
                for tr in child.find_descendants_local("tr") {
                    let mut cells = Vec::new();
                    for tc in &tr.children {
                        if tc.local_name() == "tc" {
                            let cell_parts: Vec<String> = tc
                                .find_descendants_local("p")
                                .into_iter()
                                .map(render_paragraph)
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect();
                            cells.push(cell_parts.join(" "));
                        }
                    }
                    if !cells.is_empty() {
                        lines.push(format!("| {} |", cells.join(" | ")));
                    }
                }
            }
            _ => {}
        }
    }

    Ok(lines.join("\n"))
}

fn col_ref_to_index(cell_ref: &str) -> Option<usize> {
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

pub(crate) fn extract_xlsx_plain_text(path: &Path) -> std::result::Result<String, String> {
    let mut archive = open_zip_archive(path)?;
    let mut entry_names = BTreeSet::new();
    for i in 0..archive.len() {
        if let Ok(e) = archive.by_index(i)
            && !e.is_dir()
            && !e.name().ends_with('/')
        {
            entry_names.insert(e.name().to_string());
        }
    }

    let mut shared_strings: Vec<String> = Vec::new();
    if entry_names.contains("xl/sharedStrings.xml")
        && let Ok(ss_bytes) = read_zip_entry_bytes(&mut archive, "xl/sharedStrings.xml")
        && let Ok(ss_str) = std::str::from_utf8(&ss_bytes)
        && let Ok(ss_root) = parse_xml_tree(strip_utf8_bom(ss_str))
    {
        for si in ss_root.find_descendants_local("si") {
            let mut text = String::new();
            for t in si.find_descendants_local("t") {
                text.push_str(&t.collect_all_text());
            }
            shared_strings.push(text);
        }
    }

    let mut rel_targets: HashMap<String, String> = HashMap::new();
    if entry_names.contains("xl/_rels/workbook.xml.rels")
        && let Ok(rel_bytes) = read_zip_entry_bytes(&mut archive, "xl/_rels/workbook.xml.rels")
        && let Ok(rel_str) = std::str::from_utf8(&rel_bytes)
        && let Ok(rel_root) = parse_xml_tree(strip_utf8_bom(rel_str))
    {
        for rel in rel_root.find_descendants_local("Relationship") {
            if let (Some(id), Some(target)) = (rel.attr_local("Id"), rel.attr_local("Target"))
                && let Ok(resolved) = resolve_opc_target("xl/_rels/workbook.xml.rels", target)
            {
                rel_targets.insert(id.to_string(), resolved);
            }
        }
    }

    let mut sheets: Vec<(String, String)> = Vec::new();
    if entry_names.contains("xl/workbook.xml")
        && let Ok(wb_bytes) = read_zip_entry_bytes(&mut archive, "xl/workbook.xml")
        && let Ok(wb_str) = std::str::from_utf8(&wb_bytes)
        && let Ok(wb_root) = parse_xml_tree(strip_utf8_bom(wb_str))
    {
        for sheet in wb_root.find_descendants_local("sheet") {
            let name = sheet.attr_local("name").unwrap_or("Sheet").to_string();
            if let Some(rid) = sheet.attr_local("id")
                && let Some(target) = rel_targets.get(rid)
                && entry_names.contains(target)
            {
                sheets.push((name, target.clone()));
            }
        }
    }

    if sheets.is_empty() {
        let mut fallback: Vec<(usize, String)> = entry_names
            .iter()
            .filter_map(|k| {
                let n = k
                    .strip_prefix("xl/worksheets/sheet")?
                    .strip_suffix(".xml")?
                    .parse::<usize>()
                    .ok()?;
                Some((n, k.clone()))
            })
            .collect();
        fallback.sort_by_key(|(n, _)| *n);
        for (n, part) in fallback {
            sheets.push((format!("Sheet{n}"), part));
        }
    }

    let mut out_sections = Vec::new();
    for (sheet_name, part_name) in sheets {
        let Ok(bytes) = read_zip_entry_bytes(&mut archive, &part_name) else {
            continue;
        };
        let Ok(xml) = std::str::from_utf8(&bytes) else {
            continue;
        };
        let Ok(root) = parse_xml_tree(strip_utf8_bom(xml)) else {
            continue;
        };

        let mut rows_out = Vec::new();
        for row in root
            .find_descendants_local("row")
            .into_iter()
            .take(MAX_EXTRACT_XLSX_ROWS_PER_SHEET)
        {
            let mut cols: BTreeMap<usize, String> = BTreeMap::new();
            let mut next_col = 0usize;
            for c in &row.children {
                if c.local_name() != "c" {
                    continue;
                }
                let col_idx = c
                    .attr_local("r")
                    .and_then(col_ref_to_index)
                    .unwrap_or(next_col);
                next_col = col_idx + 1;
                if col_idx >= MAX_EXTRACT_XLSX_COLS {
                    continue;
                }
                let cell_type = c.attr_local("t").unwrap_or("");
                let val = if cell_type == "inlineStr" {
                    c.find_descendants_local("t")
                        .into_iter()
                        .map(XmlNode::collect_all_text)
                        .collect::<String>()
                } else if let Some(v) = c.find_child_local("v") {
                    let raw = v.collect_all_text();
                    let trimmed = raw.trim();
                    if cell_type == "s" {
                        trimmed
                            .parse::<usize>()
                            .ok()
                            .and_then(|i| shared_strings.get(i).cloned())
                            .unwrap_or_default()
                    } else {
                        trimmed.to_string()
                    }
                } else if let Some(f) = c.find_child_local("f") {
                    format!("={}", f.collect_all_text().trim())
                } else {
                    String::new()
                };
                if !val.is_empty() {
                    cols.insert(col_idx, val);
                }
            }
            if let Some(&max_c) = cols.keys().max() {
                let mut line_cells = vec![String::new(); (max_c + 1).min(MAX_EXTRACT_XLSX_COLS)];
                for (k, v) in cols {
                    if k < line_cells.len() {
                        line_cells[k] = v;
                    }
                }
                rows_out.push(line_cells.join("\t"));
            }
        }
        out_sections.push(format!("## Sheet: {sheet_name}\n{}", rows_out.join("\n")));
    }

    Ok(out_sections.join("\n\n"))
}

pub(crate) fn extract_pptx_plain_text(path: &Path) -> std::result::Result<String, String> {
    let mut archive = open_zip_archive(path)?;
    let mut slide_entries: Vec<(usize, String)> = Vec::new();
    for i in 0..archive.len() {
        if let Ok(e) = archive.by_index(i) {
            let name = e.name().to_string();
            if let Some(num_str) = name
                .strip_prefix("ppt/slides/slide")
                .and_then(|s| s.strip_suffix(".xml"))
                && let Ok(num) = num_str.parse::<usize>()
            {
                slide_entries.push((num, name));
            }
        }
    }
    slide_entries.sort_by_key(|(n, _)| *n);

    let mut sections = Vec::new();
    for (num, part) in slide_entries {
        let Ok(bytes) = read_zip_entry_bytes(&mut archive, &part) else {
            continue;
        };
        let Ok(xml) = std::str::from_utf8(&bytes) else {
            continue;
        };
        let Ok(root) = parse_xml_tree(strip_utf8_bom(xml)) else {
            continue;
        };
        let mut lines = Vec::new();
        for p in root.find_descendants_local("p") {
            let text: String = p
                .find_descendants_local("t")
                .into_iter()
                .map(XmlNode::collect_all_text)
                .collect();
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                lines.push(trimmed.to_string());
            }
        }
        sections.push(format!("## Slide {num}\n{}", lines.join("\n")));
    }
    Ok(sections.join("\n\n"))
}

// ============================================================================
// 1. doc__ooxml_validate
// ============================================================================

fn detect_ooxml_kind(path: &Path, entries: &BTreeSet<String>) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "docx" | "docm" | "dotx" | "dotm" => "docx",
        "pptx" | "pptm" | "potx" | "potm" => "pptx",
        "xlsx" | "xlsm" | "xltx" | "xltm" => "xlsx",
        _ => {
            if entries.contains("word/document.xml") {
                "docx"
            } else if entries.contains("ppt/presentation.xml") {
                "pptx"
            } else if entries.contains("xl/workbook.xml") {
                "xlsx"
            } else {
                "unknown"
            }
        }
    }
}

pub(crate) fn ooxml_validate(path: &Path, check_redlining: bool) -> std::result::Result<String, String> {
    let mut archive = match open_zip_archive(path) {
        Ok(a) => a,
        Err(zip_err) => {
            let kind = detect_ooxml_kind(path, &BTreeSet::new());
            return Ok(json!({
                "valid": false,
                "kind": kind,
                "entryCount": 0,
                "xmlChecked": 0,
                "errors": [zip_err],
                "warnings": [],
                "stats": {}
            })
            .to_string());
        }
    };

    let entry_count = archive.len();
    let mut file_entries = BTreeSet::new();
    let mut all_names = Vec::with_capacity(entry_count);
    let mut errors: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    for i in 0..entry_count {
        match archive.by_index(i) {
            Ok(entry) => {
                let name = entry.name().to_string();
                if name.ends_with('/') || entry.is_dir() {
                    warnings.push(format!("Directory-only ZIP entry `{name}`"));
                } else {
                    file_entries.insert(name.clone());
                }
                all_names.push(name);
            }
            Err(e) => {
                errors.push(format!("Corrupt ZIP entry at index {i}: {e}"));
            }
        }
    }

    let kind = detect_ooxml_kind(path, &file_entries);

    if !file_entries.contains("[Content_Types].xml") {
        errors.push("Missing required OPC part `[Content_Types].xml`".to_string());
    }

    let required_root = match kind {
        "docx" => Some("word/document.xml"),
        "pptx" => Some("ppt/presentation.xml"),
        "xlsx" => Some("xl/workbook.xml"),
        _ => None,
    };
    if let Some(root_part) = required_root
        && !file_entries.contains(root_part)
    {
        errors.push(format!("Missing required root part `{root_part}`"));
    }

    let mut xml_checked = 0usize;
    let mut rels_checked = 0usize;
    let mut broken_rels = 0usize;

    let mut redline_stats = RedlineStats::default();
    let mut docx_body_stats: Option<(usize, usize, usize)> = None;
    let mut pptx_sld_id_count: Option<usize> = None;

    for name in &all_names {
        if name.ends_with('/') || !file_entries.contains(name) {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        let is_xml = lower.ends_with(".xml");
        let is_rels = lower.ends_with(".rels");
        if !is_xml && !is_rels {
            continue;
        }

        let bytes = match read_zip_entry_bytes(&mut archive, name) {
            Ok(b) => b,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        let text = match std::str::from_utf8(&bytes) {
            Ok(s) => strip_utf8_bom(s),
            Err(e) => {
                errors.push(format!("{name}: invalid UTF-8 ({e})"));
                continue;
            }
        };

        xml_checked += 1;
        if let Err(xml_err) = validate_xml(text) {
            errors.push(format!("{name}: {xml_err}"));
            continue;
        }

        if is_rels {
            rels_checked += 1;
            if let Ok(root) = parse_xml_tree(text) {
                for rel in root.find_descendants_local("Relationship") {
                    let target_mode = rel
                        .attr_local("TargetMode")
                        .unwrap_or("")
                        .trim()
                        .to_ascii_lowercase();
                    if target_mode == "external" {
                        continue;
                    }
                    let target = rel.attr_local("Target").unwrap_or("").trim();
                    if target.is_empty() {
                        broken_rels += 1;
                        errors.push(format!("{name}: Relationship has empty Target"));
                        continue;
                    }
                    match resolve_opc_target(name, target) {
                        Ok(resolved) => {
                            if !file_entries.contains(&resolved) {
                                broken_rels += 1;
                                errors.push(format!(
                                    "{name}: broken Relationship Target `{target}` -> `{resolved}` not found"
                                ));
                            }
                        }
                        Err(e) => {
                            broken_rels += 1;
                            errors.push(format!("{name}: {e}"));
                        }
                    }
                }
            }
        }

        if kind == "docx" && name == "word/document.xml"
            && let Ok(root) = parse_xml_tree(text)
        {
            let body = root
                .find_descendants_local("body")
                .into_iter()
                .next()
                .unwrap_or(&root);
            let p_count = body.find_descendants_local("p").len();
            let tbl_count = body.find_descendants_local("tbl").len();
            let text_chars: usize = body
                .find_descendants_local("t")
                .into_iter()
                .map(|t| t.collect_all_text().trim().chars().count())
                .sum();
            docx_body_stats = Some((p_count, tbl_count, text_chars));
            if text_chars == 0 {
                warnings.push(
                    "word/document.xml body contains zero text characters (empty or skeleton-only document)"
                        .to_string(),
                );
            }
        }

        if kind == "docx" && check_redlining && is_word_story_part(&lower) {
            inspect_docx_redlining(name, text, &mut redline_stats, &mut errors);
        }

        if kind == "pptx"
            && name == "ppt/presentation.xml"
            && let Ok(root) = parse_xml_tree(text)
        {
            let mut count = 0usize;
            for lst in root.find_descendants_local("sldIdLst") {
                for child in &lst.children {
                    if child.local_name() == "sldId" {
                        count += 1;
                    }
                }
            }
            pptx_sld_id_count = Some(count);
        }
    }

    let mut stats = serde_json::Map::new();
    stats.insert("relsChecked".to_string(), json!(rels_checked));
    stats.insert("brokenRels".to_string(), json!(broken_rels));

    if let Some((body_p, body_tbl, body_chars)) = docx_body_stats {
        stats.insert("bodyParagraphs".to_string(), json!(body_p));
        stats.insert("bodyTables".to_string(), json!(body_tbl));
        stats.insert("bodyChars".to_string(), json!(body_chars));
    }

    if kind == "docx" && check_redlining {
        stats.insert("insCount".to_string(), json!(redline_stats.ins_count));
        stats.insert("delCount".to_string(), json!(redline_stats.del_count));
        stats.insert("delTextCount".to_string(), json!(redline_stats.del_text_count));
        stats.insert(
            "tInsideDelCount".to_string(),
            json!(redline_stats.t_inside_del_count),
        );
        stats.insert(
            "commentRangeStartCount".to_string(),
            json!(redline_stats.comment_start_count),
        );
        stats.insert(
            "commentRangeEndCount".to_string(),
            json!(redline_stats.comment_end_count),
        );
    }

    if kind == "pptx" {
        let slide_file_count = file_entries
            .iter()
            .filter(|n| {
                n.starts_with("ppt/slides/slide")
                    && n.ends_with(".xml")
                    && !n.contains("_rels/")
            })
            .count();
        let sld_id_count = pptx_sld_id_count.unwrap_or(0);
        stats.insert("sldIdCount".to_string(), json!(sld_id_count));
        stats.insert("slideFileCount".to_string(), json!(slide_file_count));
        if pptx_sld_id_count.is_some() && sld_id_count != slide_file_count {
            errors.push(format!(
                "ppt/presentation.xml <p:sldIdLst> count ({sld_id_count}) does not match ppt/slides/slide*.xml count ({slide_file_count})"
            ));
        }
    }

    Ok(json!({
        "valid": errors.is_empty(),
        "kind": kind,
        "entryCount": entry_count,
        "xmlChecked": xml_checked,
        "errors": errors,
        "warnings": warnings,
        "stats": Value::Object(stats),
    })
    .to_string())
}

fn is_word_story_part(lower_path: &str) -> bool {
    lower_path == "word/document.xml"
        || lower_path.starts_with("word/header")
        || lower_path.starts_with("word/footer")
        || lower_path == "word/footnotes.xml"
        || lower_path == "word/endnotes.xml"
}

#[derive(Default)]
struct RedlineStats {
    ins_count: usize,
    del_count: usize,
    del_text_count: usize,
    t_inside_del_count: usize,
    comment_start_count: usize,
    comment_end_count: usize,
}

fn inspect_docx_redlining(
    part_name: &str,
    xml: &str,
    stats: &mut RedlineStats,
    errors: &mut Vec<String>,
) {
    let Ok(root) = parse_xml_tree(xml) else {
        return;
    };
    let mut start_ids: BTreeSet<String> = BTreeSet::new();
    let mut end_ids: BTreeSet<String> = BTreeSet::new();

    fn walk(
        node: &XmlNode,
        part_name: &str,
        del_depth: usize,
        stats: &mut RedlineStats,
        start_ids: &mut BTreeSet<String>,
        end_ids: &mut BTreeSet<String>,
        errors: &mut Vec<String>,
    ) {
        let mut next_del_depth = del_depth;
        match node.name.as_str() {
            "w:ins" => stats.ins_count += 1,
            "w:del" => {
                stats.del_count += 1;
                next_del_depth += 1;
            }
            "w:delText" => stats.del_text_count += 1,
            "w:t" if del_depth > 0 => {
                stats.t_inside_del_count += 1;
                errors.push(format!(
                    "{part_name}: found <w:t> inside <w:del> (use <w:delText> for deleted text)"
                ));
            }
            "w:commentRangeStart" => {
                stats.comment_start_count += 1;
                if let Some(id) = node.attr_local("id") {
                    start_ids.insert(id.to_string());
                } else {
                    errors.push(format!(
                        "{part_name}: <w:commentRangeStart> missing w:id attribute"
                    ));
                }
            }
            "w:commentRangeEnd" => {
                stats.comment_end_count += 1;
                if let Some(id) = node.attr_local("id") {
                    end_ids.insert(id.to_string());
                } else {
                    errors.push(format!(
                        "{part_name}: <w:commentRangeEnd> missing w:id attribute"
                    ));
                }
            }
            _ => {}
        }
        for child in &node.children {
            walk(
                child,
                part_name,
                next_del_depth,
                stats,
                start_ids,
                end_ids,
                errors,
            );
        }
    }

    walk(
        &root,
        part_name,
        0,
        stats,
        &mut start_ids,
        &mut end_ids,
        errors,
    );

    let missing_ends: Vec<String> = start_ids.difference(&end_ids).cloned().collect();
    if !missing_ends.is_empty() {
        errors.push(format!(
            "{part_name}: unmatched <w:commentRangeStart> id(s) without <w:commentRangeEnd>: {}",
            missing_ends.join(", ")
        ));
    }
    let missing_starts: Vec<String> = end_ids.difference(&start_ids).cloned().collect();
    if !missing_starts.is_empty() {
        errors.push(format!(
            "{part_name}: unmatched <w:commentRangeEnd> id(s) without <w:commentRangeStart>: {}",
            missing_starts.join(", ")
        ));
    }
}

/// Resolves an OPC `.rels` `Target` relative to the `.rels` file's source part directory.
fn resolve_opc_target(rels_path: &str, raw_target: &str) -> std::result::Result<String, String> {
    let target_clean = raw_target
        .split('#')
        .next()
        .unwrap_or("")
        .replace('\\', "/");
    if target_clean.is_empty() {
        return Err(format!("empty relationship target `{raw_target}`"));
    }

    let mut stack: Vec<&str> = Vec::new();
    if let Some(stripped) = target_clean.strip_prefix('/') {
        for seg in stripped.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    if stack.pop().is_none() {
                        return Err(format!("Target `{raw_target}` escapes package root"));
                    }
                }
                s => stack.push(s),
            }
        }
    } else {
        // E.g. `_rels/.rels` -> source dir ""
        // `word/_rels/document.xml.rels` -> source dir "word"
        // `ppt/slides/_rels/slide1.xml.rels` -> source dir "ppt/slides"
        let base_dir = if let Some(idx) = rels_path.rfind("/_rels/") {
            &rels_path[..idx]
        } else if rels_path.starts_with("_rels/") {
            ""
        } else if let Some(idx) = rels_path.rfind('/') {
            &rels_path[..idx]
        } else {
            ""
        };
        for seg in base_dir.split('/').filter(|s| !s.is_empty()) {
            stack.push(seg);
        }
        for seg in target_clean.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    if stack.pop().is_none() {
                        return Err(format!("Target `{raw_target}` escapes package root"));
                    }
                }
                s => stack.push(s),
            }
        }
    }

    Ok(stack.join("/"))
}

// ============================================================================
// 2. doc__ooxml_read_part
// ============================================================================

fn ooxml_read_part(
    path: &Path,
    part: Option<&str>,
    offset: u64,
    max_bytes: usize,
) -> std::result::Result<String, String> {
    let mut archive = open_zip_archive(path)?;

    let Some(part_raw) = part else {
        let total = archive.len();
        let mut entries = Vec::with_capacity(total.min(MAX_LIST_ENTRIES));
        for i in 0..total.min(MAX_LIST_ENTRIES) {
            let entry = archive
                .by_index(i)
                .map_err(|e| format!("failed to read ZIP entry {i}: {e}"))?;
            entries.push(json!({
                "name": entry.name(),
                "size": entry.size(),
                "compressedSize": entry.compressed_size(),
            }));
        }
        return Ok(json!({
            "path": path.to_string_lossy(),
            "totalEntries": total,
            "returnedEntries": entries.len(),
            "truncated": total > MAX_LIST_ENTRIES,
            "entries": entries,
        })
        .to_string());
    };

    let part_norm = part_raw.trim_start_matches('/');
    let mut entry = archive
        .by_name(part_norm)
        .map_err(|_| format!("part `{part_norm}` not found in `{}`", path.display()))?;
    let mut bytes = Vec::with_capacity(entry.size().min(1024 * 1024) as usize);
    entry
        .read_to_end(&mut bytes)
        .map_err(|e| format!("failed reading part `{part_norm}`: {e}"))?;

    std::str::from_utf8(&bytes).map_err(|_| {
        format!(
            "part `{part_norm}` is not valid UTF-8 ({} bytes)",
            bytes.len()
        )
    })?;

    let total_bytes = bytes.len() as u64;
    let (actual_start, actual_end, content) = slice_utf8_bytes(&bytes, offset, max_bytes);

    Ok(json!({
        "part": part_norm,
        "totalBytes": total_bytes,
        "offset": actual_start,
        "returnedBytes": content.len(),
        "hasMore": actual_end < total_bytes,
        "content": content,
    })
    .to_string())
}

fn slice_utf8_bytes(bytes: &[u8], offset: u64, max_bytes: usize) -> (u64, u64, String) {
    let total = bytes.len() as u64;
    let start = offset.min(total) as usize;
    if start >= bytes.len() {
        return (total, total, String::new());
    }

    let mut actual_start = start;
    if actual_start > 0 {
        let mut skipped = 0usize;
        while skipped < 3
            && actual_start < bytes.len()
            && (bytes[actual_start] & 0b1100_0000) == 0b1000_0000
        {
            actual_start += 1;
            skipped += 1;
        }
    }

    let remaining = &bytes[actual_start..];
    let take_len = remaining.len().min(max_bytes.max(1));
    let candidate = &remaining[..take_len];

    let text = match std::str::from_utf8(candidate) {
        Ok(s) => s,
        Err(e) if e.error_len().is_none() => {
            if e.valid_up_to() > 0 {
                std::str::from_utf8(&candidate[..e.valid_up_to()]).unwrap_or("")
            } else {
                // First char exceeds max_bytes; emit one full UTF-8 character to guarantee progress.
                let full_str = std::str::from_utf8(remaining).unwrap_or("");
                let first_len = full_str.chars().next().map(char::len_utf8).unwrap_or(0);
                &full_str[..first_len]
            }
        }
        Err(_) => "",
    };

    let actual_end = (actual_start + text.len()) as u64;
    (actual_start as u64, actual_end, text.to_string())
}

// ============================================================================
// 3. doc__xlsx_audit
// ============================================================================

fn xlsx_audit(path: &Path) -> std::result::Result<String, String> {
    let mut archive = open_zip_archive(path)?;
    let mut entry_names = BTreeSet::new();
    for i in 0..archive.len() {
        if let Ok(e) = archive.by_index(i)
            && !e.is_dir()
            && !e.name().ends_with('/')
        {
            entry_names.insert(e.name().to_string());
        }
    }

    if !entry_names.contains("xl/workbook.xml") {
        return Err(format!(
            "`{}` is missing `xl/workbook.xml` (not a valid .xlsx/.xlsm workbook)",
            path.display()
        ));
    }

    let mut warnings: Vec<String> = Vec::new();
    for name in &entry_names {
        if name.starts_with("xl/externalLinks/") && name.ends_with(".xml") {
            warnings.push(format!("External workbook link part present: `{name}`"));
        }
    }

    let rel_map = if entry_names.contains("xl/_rels/workbook.xml.rels") {
        let rel_bytes = read_zip_entry_bytes(&mut archive, "xl/_rels/workbook.xml.rels")?;
        let rel_xml = strip_utf8_bom(
            std::str::from_utf8(&rel_bytes)
                .map_err(|e| format!("xl/_rels/workbook.xml.rels invalid UTF-8: {e}"))?,
        );
        let root = parse_xml_tree(rel_xml)?;
        let mut map = HashMap::new();
        for rel in root.find_descendants_local("Relationship") {
            if let (Some(id), Some(target)) = (rel.attr_local("Id"), rel.attr_local("Target"))
                && let Ok(resolved) = resolve_opc_target("xl/_rels/workbook.xml.rels", target)
            {
                map.insert(id.to_string(), resolved);
            }
        }
        map
    } else {
        HashMap::new()
    };

    let wb_bytes = read_zip_entry_bytes(&mut archive, "xl/workbook.xml")?;
    let wb_xml = strip_utf8_bom(
        std::str::from_utf8(&wb_bytes).map_err(|e| format!("xl/workbook.xml invalid UTF-8: {e}"))?,
    );
    let wb_root = parse_xml_tree(wb_xml)?;

    let mut sheet_targets: Vec<(String, String)> = Vec::new();
    let mut seen_paths: BTreeSet<String> = BTreeSet::new();
    for sh in wb_root.find_descendants_local("sheet") {
        let name = sh
            .attr_local("name")
            .unwrap_or("Sheet")
            .to_string();
        let rid = sh.attr_local("id").unwrap_or("");
        if let Some(resolved) = rel_map.get(rid)
            && seen_paths.insert(resolved.clone())
        {
            sheet_targets.push((name, resolved.clone()));
        }
    }

    // Fallback: include any unmapped xl/worksheets/sheet*.xml
    let mut extra_sheets: Vec<String> = entry_names
        .iter()
        .filter(|n| n.starts_with("xl/worksheets/sheet") && n.ends_with(".xml"))
        .cloned()
        .collect();
    extra_sheets.sort_by_key(|p| extract_trailing_number(p));
    for p in extra_sheets {
        if seen_paths.insert(p.clone()) {
            let fallback_name = Path::new(&p)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("sheet")
                .to_string();
            sheet_targets.push((fallback_name, p));
        }
    }

    let shared_strings = if entry_names.contains("xl/sharedStrings.xml") {
        let ss_bytes = read_zip_entry_bytes(&mut archive, "xl/sharedStrings.xml")?;
        let ss_xml = strip_utf8_bom(
            std::str::from_utf8(&ss_bytes)
                .map_err(|e| format!("xl/sharedStrings.xml invalid UTF-8: {e}"))?,
        );
        let ss_root = parse_xml_tree(ss_xml)?;
        ss_root
            .find_descendants_local("si")
            .into_iter()
            .map(collect_text_elements)
            .collect()
    } else {
        Vec::new()
    };

    let mut total_formulas = 0usize;
    let mut dynamic_formulas = 0usize;
    let mut formula_samples: Vec<String> = Vec::new();
    let mut total_errors = 0usize;
    let mut uncached_formulas = 0usize;
    let mut total_populated_cells = 0usize;
    let mut empty_sheet_names: Vec<String> = Vec::new();
    let mut numbers_stored_as_text = 0usize;
    let mut numbers_as_text_samples: Vec<String> = Vec::new();
    let mut unresolved_placeholders = 0usize;
    let mut placeholder_samples: Vec<String> = Vec::new();
    let mut sheets_out = Vec::with_capacity(sheet_targets.len());
    let mut error_summary: BTreeMap<String, (usize, Vec<String>)> = BTreeMap::new();

    for (sheet_name, sheet_path) in sheet_targets {
        if !entry_names.contains(&sheet_path) {
            warnings.push(format!(
                "Worksheet `{sheet_name}` target `{sheet_path}` not found in archive"
            ));
            continue;
        }
        let sh_bytes = read_zip_entry_bytes(&mut archive, &sheet_path)?;
        let sh_xml = strip_utf8_bom(
            std::str::from_utf8(&sh_bytes)
                .map_err(|e| format!("{sheet_path} invalid UTF-8: {e}"))?,
        );
        let sh_root = parse_xml_tree(sh_xml)?;

        let row_count = sh_root.find_descendants_local("row").len();
        let mut sheet_formulas = 0usize;
        let mut sheet_uncached = 0usize;
        let mut sheet_errors = 0usize;
        let mut sheet_populated = 0usize;
        let mut sheet_num_as_text = 0usize;

        for cell in sh_root.find_descendants_local("c") {
            let cell_ref = cell.attr_local("r").unwrap_or("?");
            let cell_type = cell.attr_local("t").unwrap_or("");
            let f_node = cell.find_child_local("f");
            let v_node = cell.find_child_local("v");
            let is_node = cell.find_child_local("is");

            if let Some(f) = f_node {
                total_formulas += 1;
                sheet_formulas += 1;
                let has_cached = v_node
                    .map(|v| !v.collect_all_text().trim().is_empty())
                    .unwrap_or(false);
                if !has_cached {
                    uncached_formulas += 1;
                    sheet_uncached += 1;
                }

                let formula_text = f.collect_all_text();
                if is_dynamic_excel_formula(&formula_text) {
                    dynamic_formulas += 1;
                    if formula_samples.len() < 6 {
                        let norm = formula_text.trim();
                        let sample = if norm.starts_with('=') {
                            format!("{sheet_name}!{cell_ref}:{norm}")
                        } else {
                            format!("{sheet_name}!{cell_ref}:={norm}")
                        };
                        formula_samples.push(sample);
                    }
                }
                for func in find_unportable_excel_functions(&formula_text) {
                    warnings.push(format!(
                        "{sheet_name}!{cell_ref}: unportable dynamic-array function `{func}`"
                    ));
                }
                if contains_external_workbook_ref(&formula_text) {
                    warnings.push(format!(
                        "{sheet_name}!{cell_ref}: external workbook reference in formula `{}`",
                        formula_text.trim()
                    ));
                }
            }

            let resolved_val = if cell_type == "s" {
                v_node
                    .and_then(|v| v.collect_all_text().trim().parse::<usize>().ok())
                    .and_then(|idx| shared_strings.get(idx))
                    .cloned()
                    .unwrap_or_default()
            } else if cell_type == "inlineStr" {
                is_node.map(collect_text_elements).unwrap_or_default()
            } else {
                v_node
                    .map(|v| v.collect_all_text())
                    .unwrap_or_default()
            };

            let trimmed_val = resolved_val.trim();
            if f_node.is_some() || !trimmed_val.is_empty() {
                sheet_populated += 1;
                total_populated_cells += 1;
            }

            let is_string_cell =
                f_node.is_none() && matches!(cell_type, "s" | "inlineStr" | "str");
            if is_string_cell && crate::xlsx_builder::is_number_stored_as_text(trimmed_val) {
                numbers_stored_as_text += 1;
                sheet_num_as_text += 1;
                if numbers_as_text_samples.len() < MAX_ERROR_CELL_SAMPLES {
                    numbers_as_text_samples
                        .push(format!("{sheet_name}!{cell_ref} (\"{trimmed_val}\")"));
                }
            }
            if !trimmed_val.is_empty()
                && let Some(ph) = crate::xlsx_builder::find_unresolved_placeholder(trimmed_val)
            {
                unresolved_placeholders += 1;
                if placeholder_samples.len() < MAX_ERROR_CELL_SAMPLES {
                    placeholder_samples.push(format!("{sheet_name}!{cell_ref} ({ph})"));
                }
            }

            let is_excel_err_token = EXCEL_ERROR_TOKENS.contains(&trimmed_val);
            if cell_type == "e" || is_excel_err_token {
                let code = if trimmed_val.is_empty() {
                    "#ERROR"
                } else {
                    trimmed_val
                };
                total_errors += 1;
                sheet_errors += 1;
                let entry = error_summary
                    .entry(code.to_string())
                    .or_insert_with(|| (0, Vec::new()));
                entry.0 += 1;
                if entry.1.len() < MAX_ERROR_CELL_SAMPLES {
                    entry.1.push(format!("{sheet_name}!{cell_ref}"));
                }
            }
        }

        let is_empty_sheet = sheet_populated == 0;
        if is_empty_sheet {
            empty_sheet_names.push(sheet_name.clone());
            warnings.push(format!(
                "Worksheet `{sheet_name}` is empty (0 populated cells)"
            ));
        }

        sheets_out.push(json!({
            "name": sheet_name,
            "path": sheet_path,
            "rows": row_count,
            "populatedCells": sheet_populated,
            "empty": is_empty_sheet,
            "formulas": sheet_formulas,
            "uncachedFormulas": sheet_uncached,
            "errors": sheet_errors,
            "numbersStoredAsText": sheet_num_as_text,
        }));
    }

    if numbers_stored_as_text > 0 {
        warnings.push(format!(
            "Found {numbers_stored_as_text} number(s) stored as text (e.g. {})",
            numbers_as_text_samples
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if unresolved_placeholders > 0 {
        warnings.push(format!(
            "Found {unresolved_placeholders} unresolved placeholder(s) (e.g. {})",
            placeholder_samples
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if total_populated_cells == 0 {
        warnings.push("Workbook contains zero populated cells across all worksheets".to_string());
    }

    let mut summary_map = serde_json::Map::new();
    for (code, (count, cells)) in error_summary {
        summary_map.insert(
            code,
            json!({
                "count": count,
                "cells": cells,
            }),
        );
    }

    let status = if total_errors > 0 || total_populated_cells == 0 {
        "errors_found"
    } else {
        "success"
    };

    Ok(json!({
        "status": status,
        "totalSheets": sheets_out.len(),
        "populatedCells": total_populated_cells,
        "emptySheets": empty_sheet_names.len(),
        "emptySheetNames": empty_sheet_names,
        "totalFormulas": total_formulas,
        "dynamicFormulas": dynamic_formulas,
        "formulaSamples": formula_samples,
        "totalErrors": total_errors,
        "uncachedFormulas": uncached_formulas,
        "numbersStoredAsText": numbers_stored_as_text,
        "numbersStoredAsTextSamples": numbers_as_text_samples,
        "unresolvedPlaceholders": unresolved_placeholders,
        "placeholderSamples": placeholder_samples,
        "sheets": sheets_out,
        "errorSummary": Value::Object(summary_map),
        "warnings": warnings,
    })
    .to_string())
}

fn collect_text_elements(node: &XmlNode) -> String {
    let mut out = String::new();
    fn walk(n: &XmlNode, out: &mut String) {
        if n.local_name() == "t" {
            out.push_str(&n.text);
        }
        for c in &n.children {
            walk(c, out);
        }
    }
    walk(node, &mut out);
    out
}

fn is_dynamic_excel_formula(formula: &str) -> bool {
    let trimmed = formula.trim().trim_start_matches('=').trim();
    if trimmed.is_empty() {
        return false;
    }
    let bytes = trimmed.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'(' && i > 0 {
            let mut start = i;
            while start > 0 {
                let c = bytes[start - 1];
                if c.is_ascii_alphanumeric() || c == b'_' || c == b'.' {
                    start -= 1;
                } else {
                    break;
                }
            }
            if start < i && bytes[start].is_ascii_alphabetic() {
                return true;
            }
        }
    }
    false
}

fn find_unportable_excel_functions(formula: &str) -> Vec<&'static str> {
    let upper = formula.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    let mut found = Vec::new();
    for &func in UNPORTABLE_EXCEL_FUNCTIONS {
        let needle = func.as_bytes();
        let mut pos = 0usize;
        while let Some(rel) = upper[pos..].find(func) {
            let idx = pos + rel;
            let after = idx + needle.len();
            let before_ok = idx == 0
                || (!bytes[idx - 1].is_ascii_alphanumeric() && bytes[idx - 1] != b'_');
            // Skip optional spaces between function name and '('
            let mut k = after;
            while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                k += 1;
            }
            let after_ok = k < bytes.len() && bytes[k] == b'(';
            if before_ok && after_ok {
                found.push(func);
                break;
            }
            pos = after;
        }
    }
    found
}

fn contains_external_workbook_ref(formula: &str) -> bool {
    let bytes = formula.as_bytes();
    let mut i = 0usize;
    let mut in_string = false;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            in_string = !in_string;
            i += 1;
            continue;
        }
        if !in_string && bytes[i] == b'[' {
            let mut j = i + 1;
            let mut has_digit = false;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                has_digit = true;
                j += 1;
            }
            if has_digit && j < bytes.len() && bytes[j] == b']' {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn extract_trailing_number(path: &str) -> usize {
    let stem = Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let digits: String = stem
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    digits.parse::<usize>().unwrap_or(usize::MAX)
}

// ============================================================================
// 4. doc__outline_to_pptx & doc__pptx_inventory
// ============================================================================

fn execute_outline_to_pptx_doc_tool(
    workspace: Option<&Path>,
    args: &Value,
) -> std::result::Result<String, String> {
    let report = crate::pptx_builder::execute_outline_to_pptx_tool(workspace, args)?;
    Ok(json!({
        "ok": true,
        "output_path": report.output_path.to_string_lossy(),
        "bytes_written": report.bytes_written,
        "slide_count": report.slide_count,
        "input_slide_count": report.input_slide_count,
        "overflow_splits": report.overflow_splits,
        "notes_count": report.notes_count,
        "table_count": report.table_count,
        "image_count": report.image_count,
        "layouts_used": report.layouts_used,
        "theme": report.theme_name,
    })
    .to_string())
}

fn pptx_inventory(path: &Path, include_notes: bool) -> std::result::Result<String, String> {
    let mut archive = open_zip_archive(path)?;
    let mut entry_names = BTreeSet::new();
    for i in 0..archive.len() {
        if let Ok(e) = archive.by_index(i)
            && !e.is_dir()
            && !e.name().ends_with('/')
        {
            entry_names.insert(e.name().to_string());
        }
    }

    if !entry_names.contains("ppt/presentation.xml") {
        return Err(format!(
            "`{}` is missing `ppt/presentation.xml` (not a valid .pptx/.potx presentation)",
            path.display()
        ));
    }

    let pres_rel_map = if entry_names.contains("ppt/_rels/presentation.xml.rels") {
        parse_rels_map(&mut archive, "ppt/_rels/presentation.xml.rels")?
    } else {
        HashMap::new()
    };

    let pres_bytes = read_zip_entry_bytes(&mut archive, "ppt/presentation.xml")?;
    let pres_xml = strip_utf8_bom(
        std::str::from_utf8(&pres_bytes)
            .map_err(|e| format!("ppt/presentation.xml invalid UTF-8: {e}"))?,
    );
    let pres_root = parse_xml_tree(pres_xml)?;

    let slide_size_pt = pres_root.find_descendants_local("sldSz").into_iter().next().map(|sz| {
        let cx = sz.attr_local("cx").and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
        let cy = sz.attr_local("cy").and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
        json!({
            "width": round_pt(cx / EMU_PER_PT),
            "height": round_pt(cy / EMU_PER_PT),
        })
    });

    let mut slide_paths: Vec<String> = Vec::new();
    let mut seen_slides = BTreeSet::new();
    for lst in pres_root.find_descendants_local("sldIdLst") {
        for sld_id in &lst.children {
            if sld_id.local_name() == "sldId"
                && let Some(rid) = sld_id.attr_local("id")
                && let Some(resolved) = pres_rel_map.get(rid)
                && seen_slides.insert(resolved.clone())
            {
                slide_paths.push(resolved.clone());
            }
        }
    }

    if slide_paths.is_empty() {
        let mut fallback: Vec<String> = entry_names
            .iter()
            .filter(|n| {
                n.starts_with("ppt/slides/slide") && n.ends_with(".xml") && !n.contains("_rels/")
            })
            .cloned()
            .collect();
        fallback.sort_by_key(|p| extract_trailing_number(p));
        slide_paths = fallback;
    }

    let theme = if entry_names.contains("ppt/theme/theme1.xml") {
        extract_pptx_theme(&mut archive, "ppt/theme/theme1.xml")?
    } else {
        Value::Null
    };

    let mut slides_out = Vec::with_capacity(slide_paths.len());
    for (idx, slide_path) in slide_paths.iter().enumerate() {
        if !entry_names.contains(slide_path) {
            continue;
        }
        let sld_bytes = read_zip_entry_bytes(&mut archive, slide_path)?;
        let sld_xml = strip_utf8_bom(
            std::str::from_utf8(&sld_bytes)
                .map_err(|e| format!("{slide_path} invalid UTF-8: {e}"))?,
        );
        let sld_root = parse_xml_tree(sld_xml)?;

        let rels_path = part_rels_path(slide_path);
        let slide_rels = if entry_names.contains(&rels_path) {
            parse_rels_map(&mut archive, &rels_path)?
        } else {
            HashMap::new()
        };

        let layout_name = find_slide_layout_path(&slide_rels).and_then(|layout_path| {
            if !entry_names.contains(&layout_path) {
                return None;
            }
            let bytes = read_zip_entry_bytes(&mut archive, &layout_path).ok()?;
            let xml = strip_utf8_bom(std::str::from_utf8(&bytes).ok()?);
            let root = parse_xml_tree(xml).ok()?;
            root.find_child_local("cSld")
                .and_then(|cs| cs.attr_local("name"))
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .or_else(|| root.attr_local("type").map(str::to_string))
        });

        let mut shapes_out = Vec::new();
        let mut table_count = 0usize;
        let mut chart_count = 0usize;

        if let Some(sp_tree) = sld_root.find_descendants_local("spTree").into_iter().next() {
            collect_slide_shapes(
                sp_tree,
                &mut shapes_out,
                &mut table_count,
                &mut chart_count,
            );
        }

        let notes_opt = find_notes_slide_path(&slide_rels).and_then(|notes_path| {
            if !entry_names.contains(&notes_path) {
                return None;
            }
            let bytes = read_zip_entry_bytes(&mut archive, &notes_path).ok()?;
            let xml = strip_utf8_bom(std::str::from_utf8(&bytes).ok()?);
            let root = parse_xml_tree(xml).ok()?;
            let text = extract_notes_text(&root);
            (!text.is_empty()).then_some(text)
        });

        let mut slide_obj = serde_json::Map::new();
        slide_obj.insert("id".to_string(), json!(format!("slide-{idx}")));
        slide_obj.insert("index".to_string(), json!(idx));
        slide_obj.insert("path".to_string(), json!(slide_path));
        if let Some(ref ln) = layout_name {
            slide_obj.insert("layout".to_string(), json!(ln));
        }
        slide_obj.insert("shapeCount".to_string(), json!(shapes_out.len()));
        slide_obj.insert("tableCount".to_string(), json!(table_count));
        slide_obj.insert("chartCount".to_string(), json!(chart_count));
        slide_obj.insert("shapes".to_string(), Value::Array(shapes_out));
        if include_notes {
            slide_obj.insert("notes".to_string(), json!(notes_opt));
        } else if notes_opt.is_some() {
            slide_obj.insert("hasNotes".to_string(), json!(true));
        }
        slides_out.push(Value::Object(slide_obj));
    }

    let qa = audit_pptx_inventory_qa(&slides_out, slide_size_pt.as_ref());

    Ok(json!({
        "slideSizePt": slide_size_pt,
        "theme": theme,
        "slideCount": slides_out.len(),
        "slides": slides_out,
        "qa": qa,
    })
    .to_string())
}

fn parse_rels_map(
    archive: &mut ZipArchive<File>,
    rels_path: &str,
) -> std::result::Result<HashMap<String, String>, String> {
    let bytes = read_zip_entry_bytes(archive, rels_path)?;
    let xml = strip_utf8_bom(
        std::str::from_utf8(&bytes).map_err(|e| format!("{rels_path} invalid UTF-8: {e}"))?,
    );
    let root = parse_xml_tree(xml)?;
    let mut map = HashMap::new();
    for rel in root.find_descendants_local("Relationship") {
        if let (Some(id), Some(target)) = (rel.attr_local("Id"), rel.attr_local("Target"))
            && let Ok(resolved) = resolve_opc_target(rels_path, target)
        {
            map.insert(id.to_string(), resolved);
        }
    }
    Ok(map)
}

fn part_rels_path(part_path: &str) -> String {
    match part_path.rfind('/') {
        Some(idx) => {
            let dir = &part_path[..idx];
            let file = &part_path[idx + 1..];
            format!("{dir}/_rels/{file}.rels")
        }
        None => format!("_rels/{part_path}.rels"),
    }
}

fn find_notes_slide_path(slide_rels: &HashMap<String, String>) -> Option<String> {
    slide_rels
        .values()
        .find(|target| {
            let lower = target.to_ascii_lowercase();
            lower.contains("notesslides/notesslide") && lower.ends_with(".xml")
        })
        .cloned()
}

fn find_slide_layout_path(slide_rels: &HashMap<String, String>) -> Option<String> {
    slide_rels
        .values()
        .find(|target| {
            let lower = target.to_ascii_lowercase();
            lower.contains("slidelayouts/slidelayout") && lower.ends_with(".xml")
        })
        .cloned()
}

fn has_manual_bullet_glyph_prefix(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with("- ")
        || t.starts_with("• ")
        || t.starts_with("* ")
        || t.starts_with("◦ ")
        || t.starts_with("▪ ")
        || t.starts_with("➢ ")
}

fn audit_pptx_inventory_qa(slides: &[Value], slide_size_pt: Option<&Value>) -> Value {
    let slide_w = slide_size_pt
        .and_then(|s| s.get("width"))
        .and_then(|v| v.as_f64())
        .filter(|&w| w > 0.0)
        .unwrap_or(960.0);
    let slide_h = slide_size_pt
        .and_then(|s| s.get("height"))
        .and_then(|v| v.as_f64())
        .filter(|&h| h > 0.0)
        .unwrap_or(540.0);

    let mut issues: Vec<Value> = Vec::new();
    let mut empty_slide_count = 0usize;
    let mut empty_placeholder_count = 0usize;
    let mut unresolved_placeholder_count = 0usize;
    let mut duplicated_title_count = 0usize;
    let mut manual_bullet_prefix_count = 0usize;
    let mut overflow_risk_count = 0usize;
    let mut notes_slide_count = 0usize;

    let mut total_tables = 0usize;
    let mut total_charts = 0usize;
    let mut total_pictures = 0usize;
    let mut total_non_ph_visual_shapes = 0usize;
    let mut distinct_signatures: BTreeSet<String> = BTreeSet::new();

    for (idx, slide) in slides.iter().enumerate() {
        let has_notes = slide
            .get("notes")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty())
            || slide
                .get("hasNotes")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
        if has_notes {
            notes_slide_count += 1;
        }

        let t_cnt = slide
            .get("tableCount")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        let c_cnt = slide
            .get("chartCount")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        total_tables += t_cnt;
        total_charts += c_cnt;

        if let Some(layout) = slide.get("layout").and_then(|v| v.as_str()) {
            distinct_signatures.insert(format!("layout:{layout}"));
        }

        let shapes = slide
            .get("shapes")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        let mut slide_has_visible_content = t_cnt > 0 || c_cnt > 0;

        let slide_title_opt: Option<(usize, String)> =
            shapes.iter().enumerate().find_map(|(s_idx, sh)| {
                let kind = sh.get("kind").and_then(|v| v.as_str()).unwrap_or("shape");
                if kind != "shape" {
                    return None;
                }
                let sh_name = sh.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let ph_type = sh.get("placeholderType").and_then(|v| v.as_str());
                let is_title = matches!(ph_type, Some("title" | "ctrTitle"))
                    || sh_name.eq_ignore_ascii_case("Title 1")
                    || sh_name.starts_with("Title ");
                if !is_title {
                    return None;
                }
                let joined = sh
                    .get("paragraphs")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|p| p.get("text").and_then(|v| v.as_str()))
                            .map(str::trim)
                            .filter(|t| !t.is_empty())
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                (joined.chars().count() >= 3).then_some((s_idx, joined))
            });

        for (sh_idx, sh) in shapes.iter().enumerate() {
            let kind = sh.get("kind").and_then(|v| v.as_str()).unwrap_or("shape");
            let sh_name = sh.get("name").and_then(|v| v.as_str()).unwrap_or("shape");
            let ph_type = sh.get("placeholderType").and_then(|v| v.as_str());

            if kind == "picture" {
                total_pictures += 1;
                slide_has_visible_content = true;
                distinct_signatures.insert("kind:picture".to_string());
            } else if kind == "table" {
                distinct_signatures.insert("kind:table".to_string());
            } else if kind == "chart" {
                distinct_signatures.insert("kind:chart".to_string());
            }

            let is_decorative_or_card = ph_type.is_none()
                && kind == "shape"
                && sh
                    .get("hasVisualFill")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
            if is_decorative_or_card {
                total_non_ph_visual_shapes += 1;
                distinct_signatures.insert("kind:visual_card".to_string());
            }

            // Audit table cell text for unresolved placeholders & manual bullet glyphs
            if let Some(cells) = sh.get("tableCells").and_then(|v| v.as_array()) {
                for cell_val in cells {
                    if let Some(cell_txt) = cell_val.as_str() {
                        if !cell_txt.trim().is_empty() {
                            slide_has_visible_content = true;
                        }
                        if let Some(tok) =
                            crate::pptx_builder::find_unresolved_pptx_placeholder(cell_txt)
                        {
                            unresolved_placeholder_count += 1;
                            issues.push(json!({
                                "slideIndex": idx,
                                "kind": "unresolved_placeholder",
                                "message": format!("Slide {idx} table `{sh_name}` contains unresolved placeholder `{tok}`"),
                            }));
                        }
                    }
                }
            }

            let paras = sh
                .get("paragraphs")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();

            let mut shape_non_empty_chars = 0usize;
            for p in &paras {
                let txt = p.get("text").and_then(|v| v.as_str()).unwrap_or("");
                let trimmed = txt.trim();
                if trimmed.is_empty() {
                    continue;
                }
                shape_non_empty_chars += trimmed.chars().count();
                slide_has_visible_content = true;

                if has_manual_bullet_glyph_prefix(trimmed) {
                    manual_bullet_prefix_count += 1;
                    let snippet: String = trimmed.chars().take(48).collect();
                    issues.push(json!({
                        "slideIndex": idx,
                        "kind": "manual_bullet_prefix",
                        "message": format!("Slide {idx} shape `{sh_name}` paragraph uses manual bullet prefix `{snippet}` instead of OOXML <a:buChar>/<a:buAutoNum>"),
                    }));
                }

                if let Some(tok) = crate::pptx_builder::find_unresolved_pptx_placeholder(trimmed) {
                    unresolved_placeholder_count += 1;
                    issues.push(json!({
                        "slideIndex": idx,
                        "kind": "unresolved_placeholder",
                        "message": format!("Slide {idx} shape `{sh_name}` contains unresolved placeholder `{tok}`"),
                    }));
                }
            }

            // Duplicated-title body/quote placeholder detection
            if kind == "shape"
                && shape_non_empty_chars > 0
                && !matches!(ph_type, Some("dt" | "ftr" | "sldNum" | "hdr"))
                && let Some((title_idx, ref title_txt)) = slide_title_opt
                && sh_idx != title_idx
            {
                let shape_joined = paras
                    .iter()
                    .filter_map(|p| p.get("text").and_then(|v| v.as_str()))
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                if shape_joined.eq_ignore_ascii_case(title_txt) {
                    duplicated_title_count += 1;
                    issues.push(json!({
                        "slideIndex": idx,
                        "kind": "duplicated_title_body",
                        "message": format!(
                            "Slide {idx} shape `{sh_name}` duplicates the slide title `{title_txt}`; replace with real body/quote content"
                        ),
                    }));
                }
            }

            // Empty placeholder detection (excluding footer/date/header/slideNumber metadata slots)
            if let Some(ph) = ph_type
                && !matches!(ph, "dt" | "ftr" | "sldNum" | "hdr")
                && kind == "shape"
                && shape_non_empty_chars == 0
            {
                empty_placeholder_count += 1;
                issues.push(json!({
                    "slideIndex": idx,
                    "kind": "empty_placeholder",
                    "message": format!("Slide {idx} has empty `{ph}` placeholder `{sh_name}`; populate or delete unused template slots"),
                }));
            }

            // Bounding-box bounds & text-overflow heuristic
            if let Some(bbox) = sh.get("bboxPt")
                && !bbox.is_null()
            {
                let x = bbox.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let y = bbox.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let w = bbox.get("width").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let h = bbox.get("height").and_then(|v| v.as_f64()).unwrap_or(0.0);

                if w > 0.0
                    && h > 0.0
                    && (x < -4.0 || y < -4.0 || x + w > slide_w + 4.0 || y + h > slide_h + 4.0)
                {
                    overflow_risk_count += 1;
                    issues.push(json!({
                        "slideIndex": idx,
                        "kind": "out_of_bounds",
                        "message": format!(
                            "Slide {idx} shape `{sh_name}` bbox ({x:.1}, {y:.1}, {w:.1}x{h:.1} pt) exceeds slide bounds ({slide_w:.0}x{slide_h:.0} pt)"
                        ),
                    }));
                }

                if kind == "shape" && shape_non_empty_chars > 0 && w >= 40.0 && h >= 20.0 {
                    let default_pt = match ph_type {
                        Some("title" | "ctrTitle") => 32.0,
                        Some("subTitle") => 18.0,
                        _ => 16.0,
                    };
                    let mut est_h = 0.0f64;
                    let mut non_empty_p = 0usize;
                    for p in &paras {
                        let txt = p.get("text").and_then(|v| v.as_str()).unwrap_or("").trim();
                        if txt.is_empty() {
                            continue;
                        }
                        non_empty_p += 1;
                        let fs = p
                            .get("fontSizePt")
                            .and_then(|v| v.as_f64())
                            .filter(|&v| v > 0.0)
                            .unwrap_or(default_pt);
                        let is_bul = p.get("bullet").and_then(|v| v.as_bool()).unwrap_or(false);
                        let eff_w = if is_bul { (w - 18.0).max(32.0) } else { w };
                        let chars_per_line = ((eff_w / (fs * 0.52).max(4.0)).floor() as usize).max(6);
                        let lines: usize = txt
                            .split('\n')
                            .map(|l| l.trim().chars().count().max(1).div_ceil(chars_per_line))
                            .sum();
                        est_h += (lines as f64) * (fs * 1.22);
                    }
                    if non_empty_p > 1 {
                        est_h += ((non_empty_p - 1) as f64) * 5.0;
                    }
                    if est_h > h * 1.32 && est_h - h > 14.0 {
                        overflow_risk_count += 1;
                        issues.push(json!({
                            "slideIndex": idx,
                            "kind": "text_overflow_risk",
                            "message": format!(
                                "Slide {idx} shape `{sh_name}` estimated text height ({est_h:.0} pt) overflows container height ({h:.0} pt); split across slides or shorten text"
                            ),
                        }));
                    }
                }
            }
        }

        if !slide_has_visible_content {
            empty_slide_count += 1;
            issues.push(json!({
                "slideIndex": idx,
                "kind": "empty_slide",
                "message": format!("Slide {idx} has no visible text, picture, table, or chart"),
            }));
        }
    }

    let is_bullet_only_deck = slides.len() >= 3
        && total_tables == 0
        && total_charts == 0
        && total_pictures == 0
        && total_non_ph_visual_shapes == 0
        && distinct_signatures.len() <= 1;

    if is_bullet_only_deck {
        issues.push(json!({
            "slideIndex": 0,
            "kind": "bullet_only_deck",
            "message": format!(
                "Presentation has {} monotonous text/bullet-only slides with zero tables, charts, pictures, visual cards, or layout variety",
                slides.len()
            ),
        }));
    }

    let status = if issues.is_empty() {
        "ok"
    } else {
        "issues_found"
    };

    json!({
        "status": status,
        "emptySlideCount": empty_slide_count,
        "emptyPlaceholderCount": empty_placeholder_count,
        "unresolvedPlaceholderCount": unresolved_placeholder_count,
        "duplicatedTitleCount": duplicated_title_count,
        "manualBulletPrefixCount": manual_bullet_prefix_count,
        "overflowRiskCount": overflow_risk_count,
        "isBulletOnlyDeck": is_bullet_only_deck,
        "notesSlideCount": notes_slide_count,
        "distinctLayoutsOrVisualKinds": distinct_signatures.len(),
        "issues": issues,
    })
}

fn extract_notes_text(root: &XmlNode) -> String {
    let mut lines = Vec::new();
    for sp in root.find_descendants_local("sp") {
        let is_sld_num = sp
            .find_descendants_local("ph")
            .into_iter()
            .any(|ph| ph.attr_local("type") == Some("sldNum"));
        if is_sld_num {
            continue;
        }
        for p in sp.find_descendants_local("p") {
            let txt = collect_paragraph_text(p);
            if !txt.trim().is_empty() {
                lines.push(txt);
            }
        }
    }
    lines.join("\n")
}

fn extract_pptx_theme(
    archive: &mut ZipArchive<File>,
    theme_path: &str,
) -> std::result::Result<Value, String> {
    let bytes = read_zip_entry_bytes(archive, theme_path)?;
    let xml = strip_utf8_bom(
        std::str::from_utf8(&bytes).map_err(|e| format!("{theme_path} invalid UTF-8: {e}"))?,
    );
    let root = parse_xml_tree(xml)?;

    let major_font = root
        .find_descendants_local("majorFont")
        .into_iter()
        .next()
        .and_then(|mf| mf.find_child_local("latin"))
        .and_then(|l| l.attr_local("typeface"))
        .map(str::to_string);
    let minor_font = root
        .find_descendants_local("minorFont")
        .into_iter()
        .next()
        .and_then(|mf| mf.find_child_local("latin"))
        .and_then(|l| l.attr_local("typeface"))
        .map(str::to_string);

    let mut colors = serde_json::Map::new();
    if let Some(clr_scheme) = root.find_descendants_local("clrScheme").into_iter().next() {
        for slot in &clr_scheme.children {
            let color_val = slot
                .find_child_local("srgbClr")
                .and_then(|c| c.attr_local("val"))
                .or_else(|| {
                    slot.find_child_local("sysClr")
                        .and_then(|c| c.attr_local("lastClr").or_else(|| c.attr_local("val")))
                });
            if let Some(hex) = color_val {
                colors.insert(slot.local_name().to_string(), json!(format!("#{hex}")));
            }
        }
    }

    Ok(json!({
        "majorFont": major_font,
        "minorFont": minor_font,
        "colors": Value::Object(colors),
    }))
}

fn collect_slide_shapes(
    container: &XmlNode,
    shapes_out: &mut Vec<Value>,
    table_count: &mut usize,
    chart_count: &mut usize,
) {
    for child in &container.children {
        match child.local_name() {
            "sp" => {
                let ph_type = child
                    .find_child_local("nvSpPr")
                    .and_then(|nv| nv.find_child_local("nvPr"))
                    .and_then(|nvp| nvp.find_child_local("ph"))
                    .map(|ph| ph.attr_local("type").unwrap_or("obj"));

                if ph_type == Some("sldNum") {
                    continue;
                }

                let name = child
                    .find_child_local("nvSpPr")
                    .and_then(|nv| nv.find_child_local("cNvPr"))
                    .and_then(|c| c.attr_local("name"));

                let sp_pr = child.find_child_local("spPr");
                let bbox = sp_pr
                    .and_then(|pr| pr.find_child_local("xfrm"))
                    .and_then(extract_xfrm_pt);
                let has_visual_fill = sp_pr.is_some_and(|pr| {
                    pr.find_child_local("solidFill").is_some()
                        || pr.find_child_local("gradFill").is_some()
                        || pr.find_child_local("blipFill").is_some()
                });

                let paragraphs = child
                    .find_child_local("txBody")
                    .map(|tb| {
                        tb.children
                            .iter()
                            .filter(|c| c.local_name() == "p")
                            .map(extract_paragraph_info)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();

                let idx = shapes_out.len();
                let mut shape_json = json!({
                    "id": format!("shape-{idx}"),
                    "kind": "shape",
                    "name": name,
                    "placeholderType": ph_type,
                    "bboxPt": bbox,
                    "paragraphs": paragraphs,
                });
                if has_visual_fill
                    && let Some(obj) = shape_json.as_object_mut()
                {
                    obj.insert("hasVisualFill".to_string(), json!(true));
                }
                shapes_out.push(shape_json);
            }
            "pic" => {
                let name = child
                    .find_child_local("nvPicPr")
                    .and_then(|nv| nv.find_child_local("cNvPr"))
                    .and_then(|c| c.attr_local("name"));
                let bbox = child
                    .find_child_local("spPr")
                    .and_then(|sp_pr| sp_pr.find_child_local("xfrm"))
                    .and_then(extract_xfrm_pt);
                let idx = shapes_out.len();
                shapes_out.push(json!({
                    "id": format!("shape-{idx}"),
                    "kind": "picture",
                    "name": name,
                    "placeholderType": null,
                    "bboxPt": bbox,
                    "paragraphs": [],
                }));
            }
            "graphicFrame" => {
                let has_table = !child.find_descendants_local("tbl").is_empty()
                    || child
                        .find_descendants_local("graphicData")
                        .into_iter()
                        .any(|g| g.attr_local("uri").is_some_and(|u| u.contains("table")));
                let has_chart = !child.find_descendants_local("chart").is_empty()
                    || child
                        .find_descendants_local("graphicData")
                        .into_iter()
                        .any(|g| g.attr_local("uri").is_some_and(|u| u.contains("chart")));
                if has_table {
                    *table_count += 1;
                }
                if has_chart {
                    *chart_count += 1;
                }

                let name = child
                    .find_child_local("nvGraphicFramePr")
                    .and_then(|nv| nv.find_child_local("cNvPr"))
                    .and_then(|c| c.attr_local("name"));
                let bbox = child.find_child_local("xfrm").and_then(extract_xfrm_pt);
                let frame_kind = if has_table {
                    "table"
                } else if has_chart {
                    "chart"
                } else {
                    "graphic"
                };
                let table_cells: Vec<String> = if has_table {
                    child
                        .find_descendants_local("tc")
                        .into_iter()
                        .map(|tc| {
                            tc.find_descendants_local("p")
                                .into_iter()
                                .map(collect_paragraph_text)
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .filter(|s| !s.is_empty())
                        .collect()
                } else {
                    Vec::new()
                };
                let idx = shapes_out.len();
                let mut frame_json = json!({
                    "id": format!("shape-{idx}"),
                    "kind": frame_kind,
                    "name": name,
                    "placeholderType": null,
                    "bboxPt": bbox,
                    "paragraphs": [],
                });
                if !table_cells.is_empty()
                    && let Some(obj) = frame_json.as_object_mut()
                {
                    obj.insert("tableCells".to_string(), json!(table_cells));
                }
                shapes_out.push(frame_json);
            }
            "grpSp" => {
                collect_slide_shapes(child, shapes_out, table_count, chart_count);
            }
            _ => {}
        }
    }
}

fn extract_xfrm_pt(xfrm: &XmlNode) -> Option<Value> {
    let off = xfrm.find_child_local("off")?;
    let ext = xfrm.find_child_local("ext")?;
    let x = off.attr_local("x").and_then(|s| s.parse::<f64>().ok())?;
    let y = off.attr_local("y").and_then(|s| s.parse::<f64>().ok())?;
    let cx = ext.attr_local("cx").and_then(|s| s.parse::<f64>().ok())?;
    let cy = ext.attr_local("cy").and_then(|s| s.parse::<f64>().ok())?;
    Some(json!({
        "x": round_pt(x / EMU_PER_PT),
        "y": round_pt(y / EMU_PER_PT),
        "width": round_pt(cx / EMU_PER_PT),
        "height": round_pt(cy / EMU_PER_PT),
    }))
}

fn round_pt(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn collect_paragraph_text(p: &XmlNode) -> String {
    let mut out = String::new();
    for child in &p.children {
        match child.local_name() {
            "r" | "fld" => {
                for t in child.children.iter().filter(|c| c.local_name() == "t") {
                    out.push_str(&t.text);
                }
            }
            "br" => out.push('\n'),
            _ => {}
        }
    }
    out
}

fn extract_paragraph_info(p: &XmlNode) -> Value {
    let p_pr = p.find_child_local("pPr");
    let level = p_pr
        .and_then(|pr| pr.attr_local("lvl"))
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    let bullet = p_pr
        .map(|pr| {
            let has_none = pr.find_child_local("buNone").is_some();
            !has_none
                && (pr.find_child_local("buChar").is_some()
                    || pr.find_child_local("buAutoNum").is_some()
                    || pr.find_child_local("buBlip").is_some())
        })
        .unwrap_or(false);

    let first_r_pr = p
        .children
        .iter()
        .find(|c| matches!(c.local_name(), "r" | "fld"))
        .and_then(|r| r.find_child_local("rPr"))
        .or_else(|| p_pr.and_then(|pr| pr.find_child_local("defRPr")));

    let bold = first_r_pr
        .and_then(|rpr| rpr.attr_local("b"))
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let font_size_pt = first_r_pr
        .and_then(|rpr| rpr.attr_local("sz"))
        .and_then(|s| s.parse::<f64>().ok())
        .map(|sz| round_pt(sz / 100.0));
    let color = first_r_pr.and_then(|rpr| {
        let fill = rpr.find_child_local("solidFill")?;
        if let Some(srgb) = fill.find_child_local("srgbClr")
            && let Some(val) = srgb.attr_local("val")
        {
            return Some(format!("#{val}"));
        }
        if let Some(scheme) = fill.find_child_local("schemeClr")
            && let Some(val) = scheme.attr_local("val")
        {
            return Some(format!("scheme:{val}"));
        }
        None
    });

    json!({
        "text": collect_paragraph_text(p),
        "level": level,
        "bullet": bullet,
        "bold": bold,
        "fontSizePt": font_size_pt,
        "color": color,
    })
}

// ============================================================================
// 5. doc__pdf_check_bboxes
// ============================================================================

#[derive(Clone, Copy)]
struct BoxRecord {
    idx: usize,
    page: i64,
    kind: &'static str,
    bbox: [f64; 4],
}

fn pdf_check_bboxes(args: &Value) -> std::result::Result<String, String> {
    let fields = args
        .get("fields")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "missing or non-array `fields` argument".to_string())?;
    let page_width = args.get("page_width").and_then(|v| v.as_f64());
    let page_height = args.get("page_height").and_then(|v| v.as_f64());

    let mut issues: Vec<Value> = Vec::new();
    let mut valid_boxes: Vec<BoxRecord> = Vec::new();
    let mut labels: Vec<String> = Vec::with_capacity(fields.len());

    for (idx, field) in fields.iter().enumerate() {
        let page = field
            .get("page_number")
            .or_else(|| field.get("page"))
            .and_then(|v| v.as_i64())
            .unwrap_or(1);
        let label = field
            .get("description")
            .or_else(|| field.get("field_name"))
            .or_else(|| field.get("name"))
            .or_else(|| field.get("label"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("field[{idx}]"));
        labels.push(label.clone());

        let font_size = field
            .get("entry_text")
            .and_then(|et| et.get("font_size"))
            .or_else(|| field.get("font_size"))
            .and_then(|v| v.as_f64());

        if let Some(raw_label_box) = field.get("label_bounding_box")
            && !raw_label_box.is_null()
            && let Some(bbox) = validate_single_box(
                raw_label_box,
                "label_bounding_box",
                &label,
                page,
                page_width,
                page_height,
                &mut issues,
            )
        {
            valid_boxes.push(BoxRecord {
                idx,
                page,
                kind: "label",
                bbox,
            });
        }

        let raw_entry_box = field
            .get("entry_bounding_box")
            .or_else(|| field.get("bbox"));
        if let Some(raw_eb) = raw_entry_box
            && !raw_eb.is_null()
            && let Some(bbox) = validate_single_box(
                raw_eb,
                "entry_bounding_box",
                &label,
                page,
                page_width,
                page_height,
                &mut issues,
            )
        {
            let height = bbox[3] - bbox[1];
            if let Some(fs) = font_size
                && fs > 0.0
                && height < fs
            {
                issues.push(json!({
                    "kind": "clipping_risk",
                    "page": page,
                    "fields": [label],
                    "message": format!(
                        "Field `{label}` (page {page}) entry_bounding_box height ({height:.2}) is smaller than font_size ({fs:.2})"
                    ),
                }));
            }
            valid_boxes.push(BoxRecord {
                idx,
                page,
                kind: "entry",
                bbox,
            });
        }
    }

    for i in 0..valid_boxes.len() {
        for j in (i + 1)..valid_boxes.len() {
            let a = valid_boxes[i];
            let b = valid_boxes[j];
            if a.page != b.page {
                continue;
            }
            if boxes_intersect(a.bbox, b.bbox) {
                let kind = match (a.kind, b.kind) {
                    ("label", "label") => "label_label_overlap",
                    ("entry", "entry") => "entry_entry_overlap",
                    _ => "label_entry_overlap",
                };
                let name_a = format!("{} ({})", labels[a.idx], a.kind);
                let name_b = format!("{} ({})", labels[b.idx], b.kind);
                issues.push(json!({
                    "kind": kind,
                    "page": a.page,
                    "fields": [labels[a.idx], labels[b.idx]],
                    "message": format!(
                        "Page {}: `{name_a}` {:?} overlaps `{name_b}` {:?}",
                        a.page, a.bbox, b.bbox
                    ),
                }));
            }
        }
    }

    let status = if issues.is_empty() {
        "ok"
    } else {
        "issues_found"
    };

    Ok(json!({
        "status": status,
        "fieldCount": fields.len(),
        "issues": issues,
    })
    .to_string())
}

fn validate_single_box(
    val: &Value,
    box_key: &str,
    field_label: &str,
    page: i64,
    page_width: Option<f64>,
    page_height: Option<f64>,
    issues: &mut Vec<Value>,
) -> Option<[f64; 4]> {
    let Some(arr) = val.as_array() else {
        issues.push(json!({
            "kind": "malformed_box",
            "page": page,
            "fields": [field_label],
            "message": format!("Field `{field_label}` {box_key} is not an array"),
        }));
        return None;
    };
    if arr.len() != 4 {
        issues.push(json!({
            "kind": "malformed_box",
            "page": page,
            "fields": [field_label],
            "message": format!("Field `{field_label}` {box_key} must have 4 numbers, got {}", arr.len()),
        }));
        return None;
    }
    let mut coords = [0.0f64; 4];
    for (k, item) in arr.iter().enumerate() {
        match item.as_f64() {
            Some(v) if v.is_finite() => coords[k] = v,
            _ => {
                issues.push(json!({
                    "kind": "malformed_box",
                    "page": page,
                    "fields": [field_label],
                    "message": format!("Field `{field_label}` {box_key}[{k}] is not a finite number"),
                }));
                return None;
            }
        }
    }

    if coords[0] >= coords[2] || coords[1] >= coords[3] {
        issues.push(json!({
            "kind": "inverted_box",
            "page": page,
            "fields": [field_label],
            "message": format!(
                "Field `{field_label}` (page {page}) {box_key} {:?} is inverted or zero-area",
                coords
            ),
        }));
        return None;
    }

    let oob_x = coords[0] < 0.0 || page_width.is_some_and(|w| coords[2] > w);
    let oob_y = coords[1] < 0.0 || page_height.is_some_and(|h| coords[3] > h);
    if oob_x || oob_y {
        issues.push(json!({
            "kind": "out_of_bounds",
            "page": page,
            "fields": [field_label],
            "message": format!(
                "Field `{field_label}` (page {page}) {box_key} {:?} exceeds page bounds ({:?} x {:?})",
                coords, page_width, page_height
            ),
        }));
    }

    Some(coords)
}

fn boxes_intersect(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] < b[2] && a[2] > b[0] && a[1] < b[3] && a[3] > b[1]
}

// ============================================================================
// Lightweight Zero-Dependency XML Validator & Tree Parser
// ============================================================================

#[derive(Debug, Clone)]
struct XmlNode {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<XmlNode>,
    text: String,
}

impl XmlNode {
    fn local_name(&self) -> &str {
        self.name
            .split_once(':')
            .map(|(_, l)| l)
            .unwrap_or(&self.name)
    }

    fn attr_local(&self, local: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| {
                let k_local = k.split_once(':').map(|(_, l)| l).unwrap_or(k);
                k_local == local
            })
            .map(|(_, v)| v.as_str())
    }

    fn find_child_local(&self, local: &str) -> Option<&XmlNode> {
        self.children.iter().find(|c| c.local_name() == local)
    }

    fn find_descendants_local<'a>(&'a self, local: &str) -> Vec<&'a XmlNode> {
        let mut out = Vec::new();
        fn walk<'a>(node: &'a XmlNode, local: &str, out: &mut Vec<&'a XmlNode>) {
            if node.local_name() == local {
                out.push(node);
            }
            for c in &node.children {
                walk(c, local, out);
            }
        }
        walk(self, local, &mut out);
        out
    }

    fn collect_all_text(&self) -> String {
        let mut out = String::new();
        fn walk(n: &XmlNode, out: &mut String) {
            out.push_str(&n.text);
            for c in &n.children {
                walk(c, out);
            }
        }
        walk(self, &mut out);
        out
    }
}

fn validate_xml(input: &str) -> std::result::Result<(), String> {
    parse_xml_internal(input, false).map(|_| ())
}

fn parse_xml_tree(input: &str) -> std::result::Result<XmlNode, String> {
    parse_xml_internal(input, true)?
        .ok_or_else(|| "empty XML document (no root element)".to_string())
}

fn parse_xml_internal(
    input: &str,
    build_tree: bool,
) -> std::result::Result<Option<XmlNode>, String> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut stack: Vec<(String, Option<XmlNode>)> = Vec::new();
    let mut root: Option<XmlNode> = None;

    while i < len {
        if bytes[i] == b'<' {
            if i + 1 >= len {
                return Err("unexpected `<` at end of XML".to_string());
            }
            if input[i..].starts_with("<!--") {
                let Some(end) = input[i + 4..].find("-->") else {
                    return Err("unclosed XML comment `<!--`".to_string());
                };
                i = i + 4 + end + 3;
            } else if input[i..].starts_with("<![CDATA[") {
                let Some(end) = input[i + 9..].find("]]>") else {
                    return Err("unclosed `<![CDATA[` section".to_string());
                };
                if build_tree && let Some((_, Some(top))) = stack.last_mut() {
                    top.text.push_str(&input[i + 9..i + 9 + end]);
                }
                i = i + 9 + end + 3;
            } else if input[i..].starts_with("<?") {
                let Some(end) = input[i + 2..].find("?>") else {
                    return Err("unclosed XML processing instruction `<?`".to_string());
                };
                i = i + 2 + end + 2;
            } else if input[i..].starts_with("<!") {
                // DOCTYPE or declaration
                let Some(end) = input[i + 2..].find('>') else {
                    return Err("unclosed `<!` declaration".to_string());
                };
                i = i + 2 + end + 1;
            } else if bytes[i + 1] == b'/' {
                let mut j = i + 2;
                while j < len && is_xml_name_char(bytes[j]) {
                    j += 1;
                }
                let close_name = &input[i + 2..j];
                if close_name.is_empty() {
                    return Err(format!("empty closing tag at byte {i}"));
                }
                while j < len && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j >= len || bytes[j] != b'>' {
                    return Err(format!("malformed closing tag `</{close_name}` at byte {i}"));
                }
                let Some((open_name, node_opt)) = stack.pop() else {
                    return Err(format!("unexpected closing tag `</{close_name}>` at byte {i}"));
                };
                if open_name != close_name {
                    return Err(format!(
                        "mismatched closing tag `</{close_name}>` (expected `</{open_name}>`) at byte {i}"
                    ));
                }
                if let Some(node) = node_opt {
                    if let Some((_, Some(parent))) = stack.last_mut() {
                        parent.children.push(node);
                    } else {
                        root = Some(node);
                    }
                }
                i = j + 1;
            } else {
                let mut j = i + 1;
                while j < len && is_xml_name_char(bytes[j]) {
                    j += 1;
                }
                let tag_name = &input[i + 1..j];
                if tag_name.is_empty() {
                    return Err(format!("empty opening tag `<` at byte {i}"));
                }
                let mut attrs: Vec<(String, String)> = Vec::new();
                let mut self_closing = false;

                loop {
                    while j < len && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j >= len {
                        return Err(format!("unclosed start tag `<{tag_name}` at byte {i}"));
                    }
                    if bytes[j] == b'>' {
                        j += 1;
                        break;
                    }
                    if bytes[j] == b'/' {
                        if j + 1 < len && bytes[j + 1] == b'>' {
                            self_closing = true;
                            j += 2;
                            break;
                        }
                        return Err(format!(
                            "unexpected `/` inside tag `<{tag_name}>` at byte {j}"
                        ));
                    }

                    let attr_start = j;
                    while j < len && is_xml_name_char(bytes[j]) {
                        j += 1;
                    }
                    let attr_name = &input[attr_start..j];
                    if attr_name.is_empty() {
                        return Err(format!(
                            "unexpected character `{}` in tag `<{tag_name}>` at byte {j}",
                            input[j..].chars().next().unwrap_or('?')
                        ));
                    }
                    while j < len && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j >= len || bytes[j] != b'=' {
                        return Err(format!(
                            "missing `=` after attribute `{attr_name}` in `<{tag_name}>`"
                        ));
                    }
                    j += 1;
                    while j < len && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j >= len || (bytes[j] != b'"' && bytes[j] != b'\'') {
                        return Err(format!(
                            "missing quote for attribute `{attr_name}` in `<{tag_name}>`"
                        ));
                    }
                    let quote = bytes[j];
                    j += 1;
                    let val_start = j;
                    while j < len && bytes[j] != quote {
                        if bytes[j] == b'<' {
                            return Err(format!(
                                "unescaped `<` in attribute `{attr_name}` of `<{tag_name}>`"
                            ));
                        }
                        j += 1;
                    }
                    if j >= len {
                        return Err(format!(
                            "unterminated attribute value `{attr_name}` in `<{tag_name}>`"
                        ));
                    }
                    let raw_val = &input[val_start..j];
                    let decoded_val = decode_xml_entities(raw_val)?;
                    if build_tree {
                        attrs.push((attr_name.to_string(), decoded_val));
                    }
                    j += 1;
                }

                if stack.len() >= MAX_XML_DEPTH {
                    return Err(format!("XML nesting exceeds max depth ({MAX_XML_DEPTH})"));
                }

                if self_closing {
                    if build_tree {
                        let node = XmlNode {
                            name: tag_name.to_string(),
                            attrs,
                            children: Vec::new(),
                            text: String::new(),
                        };
                        if let Some((_, Some(parent))) = stack.last_mut() {
                            parent.children.push(node);
                        } else if root.is_none() {
                            root = Some(node);
                        }
                    }
                } else {
                    let node_opt = build_tree.then(|| XmlNode {
                        name: tag_name.to_string(),
                        attrs,
                        children: Vec::new(),
                        text: String::new(),
                    });
                    stack.push((tag_name.to_string(), node_opt));
                }
                i = j;
            }
        } else {
            let next_lt = input[i..].find('<').map(|rel| i + rel).unwrap_or(len);
            let chunk = &input[i..next_lt];
            if chunk.contains('&') {
                let decoded = decode_xml_entities(chunk)?;
                if build_tree && let Some((_, Some(top))) = stack.last_mut() {
                    top.text.push_str(&decoded);
                }
            } else if build_tree && let Some((_, Some(top))) = stack.last_mut() {
                top.text.push_str(chunk);
            }
            i = next_lt;
        }
    }

    if !stack.is_empty() {
        let unclosed: Vec<String> = stack.into_iter().map(|(n, _)| format!("<{n}>")).collect();
        return Err(format!("unclosed XML tag(s): {}", unclosed.join(", ")));
    }

    Ok(root)
}

fn is_xml_name_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-' | b'.') || b >= 0x80
}

fn decode_xml_entities(raw: &str) -> std::result::Result<String, String> {
    if !raw.contains('&') {
        return Ok(raw.to_string());
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp_idx) = rest.find('&') {
        out.push_str(&rest[..amp_idx]);
        let after_amp = &rest[amp_idx + 1..];
        let Some(semi_idx) = after_amp.find(';') else {
            return Err("unescaped bare `&` in XML".to_string());
        };
        let entity = &after_amp[..semi_idx];
        // Catch bare `&` followed later by another `&...;` (e.g. `A & B &amp; C`)
        if entity.is_empty() || entity.contains(char::is_whitespace) || entity.contains('&') {
            return Err("unescaped bare `&` in XML".to_string());
        }
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                let code = u32::from_str_radix(&entity[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
                    .ok_or_else(|| format!("invalid numeric XML entity `&{entity};`"))?;
                out.push(code);
            }
            _ if entity.starts_with('#') => {
                let code = entity[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .ok_or_else(|| format!("invalid numeric XML entity `&{entity};`"))?;
                out.push(code);
            }
            other => {
                return Err(format!("unknown XML entity `&{other};`"));
            }
        }
        rest = &after_amp[semi_idx + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

// ============================================================================
// Atomic PDF Fast-Path Tools (`doc__pdf_extract`, `doc__pdf_transform`)
// ============================================================================

const PDF_CLI_TIMEOUT_SECS: u64 = 120;
const PDF_CLI_MAX_OUTPUT_BYTES: usize = 32 * 1024 * 1024;
const PDF_SCANNED_MIN_NON_WS_CHARS: usize = 40;
const PDF_RENDER_MAX_PAGES: usize = 4;

struct TempPathCleanupGuard {
    path: std::path::PathBuf,
}

impl Drop for TempPathCleanupGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

pub(crate) fn validate_craft_cli_binary(
    path: &Path,
    expected_stem: &str,
) -> std::result::Result<(), String> {
    let check_one = |candidate: &Path| -> std::result::Result<(), String> {
        let file_stem = candidate
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let matches_stem = if cfg!(windows) {
            file_stem.eq_ignore_ascii_case(expected_stem)
        } else {
            file_stem == expected_stem
        };
        if !matches_stem {
            return Err(format!(
                "rejected CLI binary `{}`: executable stem `{file_stem}` does not match expected `{expected_stem}`",
                candidate.display()
            ));
        }
        #[cfg(windows)]
        {
            let ext = candidate
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("");
            if !ext.eq_ignore_ascii_case("exe") {
                return Err(format!(
                    "rejected CLI binary `{}`: expected `.exe` executable on Windows",
                    candidate.display()
                ));
            }
        }
        Ok(())
    };

    check_one(path)?;
    if path.exists() {
        let canon = agent_mcp::canonicalize_safe(path).map_err(|e| {
            format!(
                "rejected CLI binary `{}`: failed to canonicalize path: {e}",
                path.display()
            )
        })?;
        check_one(&canon)?;
    }
    Ok(())
}

fn resolve_craft_cli_in_app_root(app_root: &Path, exe_stem: &str) -> Option<PathBuf> {
    crate::cli_discovery::discover_highest_semver_cli(app_root, exe_stem)
        .filter(|p| validate_craft_cli_binary(p, exe_stem).is_ok())
}

pub(crate) fn resolve_craft_cli_binary(
    env_var: &str,
    app_dir_name: &str,
    exe_stem: &str,
    program_files_subdir: &str,
) -> std::result::Result<PathBuf, String> {
    if let Ok(env_path) = std::env::var(env_var) {
        let trimmed = env_path.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            validate_craft_cli_binary(&p, exe_stem)?;
            if p.is_file() {
                return Ok(p);
            }
            return Err(format!(
                "configured `{env_var}` binary not found: `{}`",
                p.display()
            ));
        }
    }

    let exe_name = if cfg!(windows) {
        format!("{exe_stem}.exe")
    } else {
        exe_stem.to_string()
    };

    // 1. Check EAA managed apps dir (`%LOCALAPPDATA%\EnterpriseAIAgent\data\apps\<app>\<ver>\*-cli.exe`)
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        let app_root = PathBuf::from(&local_app)
            .join("EnterpriseAIAgent")
            .join("data")
            .join("apps")
            .join(app_dir_name);
        if let Some(latest) = resolve_craft_cli_in_app_root(&app_root, exe_stem) {
            return Ok(latest);
        }
        let tools_fallback = PathBuf::from(&local_app)
            .join("EnterpriseAIAgent")
            .join("tools")
            .join(program_files_subdir.to_ascii_lowercase())
            .join(&exe_name);
        if tools_fallback.is_file() && validate_craft_cli_binary(&tools_fallback, exe_stem).is_ok()
        {
            return Ok(tools_fallback);
        }
    }

    // 2. Check standard Windows Program Files ArtCraft install (env-driven ProgramFiles / ProgramFiles(x86))
    #[cfg(windows)]
    {
        for pf_root in crate::cli_discovery::program_files_roots() {
            let pf = pf_root
                .join("ArtCraft")
                .join(program_files_subdir)
                .join(&exe_name);
            if pf.is_file() && validate_craft_cli_binary(&pf, exe_stem).is_ok() {
                return Ok(pf);
            }
        }
    }

    // 3. Check PATH
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join(&exe_name);
            if cand.is_file() && validate_craft_cli_binary(&cand, exe_stem).is_ok() {
                return Ok(cand);
            }
        }
    }

    Err(format!(
        "required Craft CLI `{exe_name}` is not installed or not found (checked `{env_var}`, EAA apps dir, ArtCraft Program Files, and PATH). Install `{app_dir_name}` via `eaa apps install {app_dir_name}`."
    ))
}

pub(crate) fn run_craft_cli_bounded(
    bin: &Path,
    args: &[String],
    timeout_secs: u64,
    label: &str,
) -> std::result::Result<(i32, String, String), String> {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn `{label}` (`{}`): {e}", bin.display()))?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(pipe) = stdout_pipe {
            let _ = pipe
                .take(PDF_CLI_MAX_OUTPUT_BYTES as u64)
                .read_to_end(&mut buf);
        }
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(pipe) = stderr_pipe {
            let _ = pipe
                .take((4 * 1024 * 1024) as u64)
                .read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = out_handle.join();
                    let _ = err_handle.join();
                    return Err(format!("{label} timed out after {timeout_secs}s"));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(format!("failed waiting on {label}: {e}")),
        }
    };

    let stdout = String::from_utf8_lossy(&out_handle.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&err_handle.join().unwrap_or_default()).into_owned();
    Ok((status.code().unwrap_or(-1), stdout, stderr))
}

fn ensure_workspace_output_path(
    workspace: Option<&Path>,
    raw: &str,
) -> std::result::Result<PathBuf, String> {
    if let Some(ws) = workspace {
        std::fs::create_dir_all(ws)
            .map_err(|e| format!("failed to access workspace `{}`: {e}", ws.display()))?;
        // Output paths are strictly jailed to `workspace` only (never `allowed_read_dirs`).
        let out_canon = resolve_path_with_jail(Some(ws), &[], raw)?;
        if let Some(parent) = out_canon.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create directory `{}`: {e}", parent.display()))?;
        }
        return Ok(out_canon);
    }
    let candidate = resolve_path_with_jail(None, &[], raw)?;
    if let Some(parent) = candidate.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory `{}`: {e}", parent.display()))?;
    }
    Ok(candidate)
}

fn resolve_craft_cli_or_override(
    cli_override: Option<&Path>,
    env_var: &str,
    app_dir_name: &str,
    exe_stem: &str,
    program_files_subdir: &str,
) -> std::result::Result<PathBuf, String> {
    if let Some(p) = cli_override {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        return Err(format!(
            "configured `{exe_stem}` binary not found: `{}`",
            p.display()
        ));
    }
    resolve_craft_cli_binary(env_var, app_dir_name, exe_stem, program_files_subdir)
}

fn execute_pdf_extract_tool(
    workspace: Option<&Path>,
    allowed_read_dirs: &[PathBuf],
    args: &Value,
) -> std::result::Result<String, String> {
    execute_pdf_extract_tool_inner(workspace, allowed_read_dirs, args, None)
}

fn execute_pdf_extract_tool_inner(
    workspace: Option<&Path>,
    allowed_read_dirs: &[PathBuf],
    args: &Value,
    pdf_cli_override: Option<&Path>,
) -> std::result::Result<String, String> {
    let path = require_existing_file_in_workspace(workspace, allowed_read_dirs, args)?;
    // Verify PDF magic header before spawning CLI.
    {
        let mut f = File::open(&path)
            .map_err(|e| format!("failed to open `{}`: {e}", path.display()))?;
        let mut head = [0u8; 1024];
        let n = f
            .read(&mut head)
            .map_err(|e| format!("failed to read `{}`: {e}", path.display()))?;
        if !head[..n].windows(5).any(|w| w == b"%PDF-") {
            return Err(format!(
                "`{}` is not a valid PDF file (missing `%PDF-` header)",
                path.display()
            ));
        }
    }

    let pdf_cli = resolve_craft_cli_or_override(
        pdf_cli_override,
        "EAA_PDF_CLI",
        "pdf",
        "pdfcraft-cli",
        "PdfCraft",
    )?;

    let force_ocr = args
        .get("force_ocr")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let language = args
        .get("language")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("en");
    let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let max_chars = args
        .get("max_chars")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(256, 120_000))
        .unwrap_or(24_000);

    // 1. Inspect page count via `pdfcraft-cli info <file>`
    let page_count: usize = match run_craft_cli_bounded(
        &pdf_cli,
        &["info".to_string(), path.to_string_lossy().to_string()],
        30,
        "pdfcraft-cli info",
    ) {
        Ok((0, stdout, _)) => serde_json::from_str::<Value>(&stdout)
            .ok()
            .and_then(|v| {
                v.get("page_count")
                    .or_else(|| v.get("pageCount"))
                    .or_else(|| v.get("pages").filter(|p| p.is_u64()))
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
            })
            .unwrap_or(1),
        _ => 1,
    };

    // 2. Fast-path embedded text layer extraction via `pdfcraft-cli text <file>`
    let mut full_text = String::new();
    let mut ocr_used = false;
    if !force_ocr {
        let mut text_args = vec!["text".to_string(), path.to_string_lossy().to_string()];
        if let Some(page_num) = args
            .get("pages")
            .and_then(Value::as_str)
            .map(str::trim)
            .and_then(|s| s.parse::<usize>().ok())
        {
            text_args.push("--page".to_string());
            text_args.push(page_num.to_string());
        }
        let (code, stdout, stderr) = run_craft_cli_bounded(
            &pdf_cli,
            &text_args,
            PDF_CLI_TIMEOUT_SECS,
            "pdfcraft-cli text",
        )?;
        if code == 0 {
            full_text = stdout;
        } else if stderr.trim().is_empty() {
            return Err(format!("`pdfcraft-cli text` failed with exit code {code}"));
        } else {
            return Err(format!(
                "`pdfcraft-cli text` failed (exit {code}): {}",
                stderr.trim()
            ));
        }
    }

    let initial_non_ws = full_text.chars().filter(|c| !c.is_whitespace()).count();
    let needs_ocr = force_ocr
        || initial_non_ws == 0
        || (page_count >= 2 && initial_non_ws < PDF_SCANNED_MIN_NON_WS_CHARS)
        || initial_non_ws < PDF_SCANNED_MIN_NON_WS_CHARS;

    // 3. Automatic 1x OCR fallback on scanned/empty PDFs (never loops `render_preview`)
    if needs_ocr {
        let scratch_dir = workspace
            .map(|w| w.join(".scratch"))
            .unwrap_or_else(std::env::temp_dir);
        let _ = std::fs::create_dir_all(&scratch_dir);
        let script_path = scratch_dir.join(format!(
            "pdf_ocr_{}.json",
            uuid::Uuid::new_v4().simple()
        ));
        let _guard = TempPathCleanupGuard {
            path: script_path.clone(),
        };

        let steps = json!([
            { "tool": "doc_open", "args": { "path": path.to_string_lossy() } },
            { "tool": "ocr_recognize", "args": { "doc": 1, "language": language, "output_mode": "searchable", "skip_text_pages": false } },
            { "tool": "text_extract", "args": { "doc": 1, "format": "text" } },
            { "tool": "doc_close", "args": { "doc": 1 } }
        ]);
        std::fs::write(
            &script_path,
            serde_json::to_string(&steps).unwrap_or_else(|_| "[]".to_string()),
        )
        .map_err(|e| format!("failed to write temp OCR script: {e}"))?;

        let (code, stdout, stderr) = run_craft_cli_bounded(
            &pdf_cli,
            &[
                "run".to_string(),
                "--script".to_string(),
                script_path.to_string_lossy().to_string(),
                "--report".to_string(),
            ],
            PDF_CLI_TIMEOUT_SECS,
            "pdfcraft-cli run (ocr_recognize)",
        )?;
        if code == 0 {
            let extracted_from_report = extract_text_from_pdf_run_report(&stdout);
            if !extracted_from_report.trim().is_empty() {
                full_text = extracted_from_report;
            }
            ocr_used = true;
        } else if initial_non_ws == 0 {
            return Err(format!(
                "PDF appears scanned (0 embedded text chars) and 1x `ocr_recognize` failed (exit {code}): {}",
                stderr.trim()
            ));
        }
    }

    let non_ws_chars = full_text.chars().filter(|c| !c.is_whitespace()).count();
    let total_chars = full_text.chars().count();
    let start_char = offset.min(total_chars);
    let content: String = full_text
        .chars()
        .skip(start_char)
        .take(max_chars)
        .collect();
    let returned_chars = content.chars().count();
    let has_more = start_char + returned_chars < total_chars;

    Ok(json!({
        "ok": true,
        "path": path.to_string_lossy(),
        "page_count": page_count,
        "ocr_used": ocr_used,
        "non_ws_chars": non_ws_chars,
        "total_chars": total_chars,
        "offset": start_char,
        "next_offset": start_char + returned_chars,
        "returned_chars": returned_chars,
        "has_more": has_more,
        "content": content,
    })
    .to_string())
}

fn extract_text_from_pdf_run_report(report_stdout: &str) -> String {
    if let Ok(val) = serde_json::from_str::<Value>(report_stdout) {
        // Look for `steps[]` or `results[]` containing `text_extract` result
        let arr = val
            .get("steps")
            .or_else(|| val.get("results"))
            .and_then(Value::as_array)
            .or_else(|| val.as_array());
        if let Some(items) = arr {
            for item in items.iter().rev() {
                let is_text_step = item
                    .get("tool")
                    .and_then(Value::as_str)
                    .is_none_or(|t| t == "text_extract");
                if !is_text_step {
                    continue;
                }
                if let Some(text) = item
                    .get("result")
                    .and_then(|r| r.get("text").or(Some(r)))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    return text.to_string();
                }
                if let Some(pages) = item
                    .get("result")
                    .and_then(|r| r.get("pages"))
                    .and_then(Value::as_array)
                {
                    let joined: Vec<&str> = pages
                        .iter()
                        .filter_map(|p| p.get("text").and_then(Value::as_str))
                        .collect();
                    if !joined.is_empty() {
                        return joined.join("\n\n");
                    }
                }
            }
        }
        if let Some(s) = val.get("text").and_then(Value::as_str) {
            return s.to_string();
        }
    }
    report_stdout.trim().to_string()
}

fn execute_pdf_transform_tool(
    workspace: Option<&Path>,
    allowed_read_dirs: &[PathBuf],
    args: &Value,
) -> std::result::Result<String, String> {
    execute_pdf_transform_tool_inner(workspace, allowed_read_dirs, args, None, None)
}

fn execute_pdf_transform_tool_inner(
    workspace: Option<&Path>,
    allowed_read_dirs: &[PathBuf],
    args: &Value,
    pdf_cli_override: Option<&Path>,
    cad_cli_override: Option<&Path>,
) -> std::result::Result<String, String> {
    let op = args
        .get("operation")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_ascii_lowercase();
    if op.is_empty() {
        return Err(
            "missing `operation` argument for `doc__pdf_transform` (expected: combine | split | render_pages | pdf_to_dwg)"
                .to_string(),
        );
    }

    match op.as_str() {
        "combine" => {
            let inputs = args
                .get("inputs")
                .and_then(Value::as_array)
                .ok_or_else(|| "`combine` requires `inputs` array of `.pdf` paths".to_string())?;
            if inputs.len() < 2 {
                return Err("`combine` requires at least 2 input PDF paths".to_string());
            }
            let raw_out = args
                .get("output_path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "`combine` requires `output_path`".to_string())?;
            let out_path = ensure_workspace_output_path(workspace, raw_out)?;

            let mut cli_args = vec!["combine".to_string()];
            for (idx, item) in inputs.iter().enumerate() {
                let raw_in = item
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("`inputs[{idx}]` must be a non-empty string"))?;
                let p = resolve_path_with_jail(workspace, allowed_read_dirs, raw_in)?;
                if !p.is_file() {
                    return Err(format!("input PDF not found: `{}`", p.display()));
                }
                cli_args.push(p.to_string_lossy().to_string());
            }
            cli_args.push("--out".to_string());
            cli_args.push(out_path.to_string_lossy().to_string());

            let pdf_cli = resolve_craft_cli_or_override(
                pdf_cli_override,
                "EAA_PDF_CLI",
                "pdf",
                "pdfcraft-cli",
                "PdfCraft",
            )?;

            let (code, _stdout, stderr) = run_craft_cli_bounded(
                &pdf_cli,
                &cli_args,
                PDF_CLI_TIMEOUT_SECS,
                "pdfcraft-cli combine",
            )?;
            if code != 0 {
                return Err(format!(
                    "`pdfcraft-cli combine` failed (exit {code}): {}",
                    stderr.trim()
                ));
            }
            crate::verifier::verify_deliverable_file(&out_path)?;
            Ok(json!({
                "ok": true,
                "operation": "combine",
                "output_path": out_path.to_string_lossy(),
                "input_count": inputs.len(),
                "verified": true,
            })
            .to_string())
        }
        "split" => {
            let src = require_existing_file_in_workspace(workspace, allowed_read_dirs, args)?;
            if let Some(pages_str) = args
                .get("pages")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && let Some(raw_out) = args
                    .get("output_path")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                let out_path = ensure_workspace_output_path(workspace, raw_out)?;
                let pdf_cli = resolve_craft_cli_or_override(
                    pdf_cli_override,
                    "EAA_PDF_CLI",
                    "pdf",
                    "pdfcraft-cli",
                    "PdfCraft",
                )?;
                let cli_args = vec![
                    "extract".to_string(),
                    src.to_string_lossy().to_string(),
                    "--pages".to_string(),
                    pages_str.to_string(),
                    "--out".to_string(),
                    out_path.to_string_lossy().to_string(),
                ];
                let (code, _stdout, stderr) = run_craft_cli_bounded(
                    &pdf_cli,
                    &cli_args,
                    PDF_CLI_TIMEOUT_SECS,
                    "pdfcraft-cli extract",
                )?;
                if code != 0 {
                    return Err(format!(
                        "`pdfcraft-cli extract` failed (exit {code}): {}",
                        stderr.trim()
                    ));
                }
                crate::verifier::verify_deliverable_file(&out_path)?;
                return Ok(json!({
                    "ok": true,
                    "operation": "split",
                    "output_path": out_path.to_string_lossy(),
                    "pages": pages_str,
                    "verified": true,
                })
                .to_string());
            }

            let raw_dir = args
                .get("output_dir")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    "`split` requires `output_dir` (or both `pages` and `output_path`)".to_string()
                })?;
            let out_dir = ensure_workspace_output_path(workspace, raw_dir)?;
            let pdf_cli = resolve_craft_cli_or_override(
                pdf_cli_override,
                "EAA_PDF_CLI",
                "pdf",
                "pdfcraft-cli",
                "PdfCraft",
            )?;
            std::fs::create_dir_all(&out_dir)
                .map_err(|e| format!("failed to create `{}`: {e}", out_dir.display()))?;
            let every = args.get("every").and_then(Value::as_u64).unwrap_or(1).max(1);
            let cli_args = vec![
                "split".to_string(),
                src.to_string_lossy().to_string(),
                "--every".to_string(),
                every.to_string(),
                "--out-dir".to_string(),
                out_dir.to_string_lossy().to_string(),
            ];
            let (code, _stdout, stderr) = run_craft_cli_bounded(
                &pdf_cli,
                &cli_args,
                PDF_CLI_TIMEOUT_SECS,
                "pdfcraft-cli split",
            )?;
            if code != 0 {
                return Err(format!(
                    "`pdfcraft-cli split` failed (exit {code}): {}",
                    stderr.trim()
                ));
            }
            let mut outputs = Vec::new();
            if let Ok(entries) = std::fs::read_dir(&out_dir) {
                for e in entries.flatten() {
                    let p = e.path();
                    if p.extension()
                        .and_then(|x| x.to_str())
                        .is_some_and(|x| x.eq_ignore_ascii_case("pdf"))
                    {
                        crate::verifier::verify_deliverable_file(&p)?;
                        outputs.push(p.to_string_lossy().to_string());
                    }
                }
            }
            outputs.sort();
            if outputs.is_empty() {
                return Err(format!(
                    "`pdfcraft-cli split` produced 0 `.pdf` files in `{}`",
                    out_dir.display()
                ));
            }
            Ok(json!({
                "ok": true,
                "operation": "split",
                "output_dir": out_dir.to_string_lossy(),
                "outputs": outputs,
                "verified": true,
            })
            .to_string())
        }
        "render_pages" => {
            let src = require_existing_file_in_workspace(workspace, allowed_read_dirs, args)?;
            let pages: Vec<u64> = match args.get("pages") {
                Some(Value::Array(arr)) => arr.iter().filter_map(Value::as_u64).filter(|&n| n >= 1).collect(),
                Some(Value::Number(n)) => n.as_u64().filter(|&p| p >= 1).into_iter().collect(),
                _ => vec![1],
            };
            if pages.is_empty() {
                return Err("`render_pages` requires at least 1 valid 1-based page number".to_string());
            }
            if pages.len() > PDF_RENDER_MAX_PAGES {
                return Err(format!(
                    "`render_pages` is hard-capped at <= {PDF_RENDER_MAX_PAGES} pages per call (requested {}) to prevent render loops; use `doc__pdf_extract` for full-document text/OCR.",
                    pages.len()
                ));
            }
            let raw_dir = args
                .get("output_dir")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(".previews");
            let out_dir = ensure_workspace_output_path(workspace, raw_dir)?;
            let pdf_cli = resolve_craft_cli_or_override(
                pdf_cli_override,
                "EAA_PDF_CLI",
                "pdf",
                "pdfcraft-cli",
                "PdfCraft",
            )?;
            std::fs::create_dir_all(&out_dir)
                .map_err(|e| format!("failed to create `{}`: {e}", out_dir.display()))?;
            let dpi = args.get("dpi").and_then(Value::as_u64).unwrap_or(150).clamp(72, 600);

            let mut rendered_files = Vec::with_capacity(pages.len());
            for p in pages {
                let out_png = out_dir.join(format!("page-{p:03}.png"));
                let cli_args = vec![
                    "render".to_string(),
                    src.to_string_lossy().to_string(),
                    "--page".to_string(),
                    p.to_string(),
                    "--dpi".to_string(),
                    dpi.to_string(),
                    "--out".to_string(),
                    out_png.to_string_lossy().to_string(),
                ];
                let (code, _stdout, stderr) = run_craft_cli_bounded(
                    &pdf_cli,
                    &cli_args,
                    PDF_CLI_TIMEOUT_SECS,
                    "pdfcraft-cli render",
                )?;
                if code != 0 {
                    return Err(format!(
                        "`pdfcraft-cli render --page {p}` failed (exit {code}): {}",
                        stderr.trim()
                    ));
                }
                let meta = std::fs::metadata(&out_png).map_err(|e| {
                    format!("rendered PNG `{}` missing after CLI exit 0: {e}", out_png.display())
                })?;
                if meta.len() == 0 {
                    return Err(format!("rendered PNG `{}` is 0 bytes", out_png.display()));
                }
                rendered_files.push(out_png.to_string_lossy().to_string());
            }
            Ok(json!({
                "ok": true,
                "operation": "render_pages",
                "output_dir": out_dir.to_string_lossy(),
                "rendered_files": rendered_files,
                "dpi": dpi,
                "verified": true,
            })
            .to_string())
        }
        "pdf_to_dwg" => {
            let src = require_existing_file_in_workspace(workspace, allowed_read_dirs, args)?;
            let raw_out = args
                .get("output_path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "`pdf_to_dwg` requires `output_path` (e.g. `<workspace>/out.dwg`)".to_string())?;
            let out_path = ensure_workspace_output_path(workspace, raw_out)?;
            let out_ext = out_path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if !matches!(out_ext.as_str(), "dwg" | "dxf") {
                return Err(format!(
                    "`pdf_to_dwg` `output_path` must end in `.dwg` or `.dxf` (got `{}`)",
                    out_path.display()
                ));
            }

            let units = args
                .get("units")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| matches!(*s, "mm" | "in"))
                .unwrap_or("mm");

            let pdf_cli = resolve_craft_cli_or_override(
                pdf_cli_override,
                "EAA_PDF_CLI",
                "pdf",
                "pdfcraft-cli",
                "PdfCraft",
            )?;

            // If `.dwg` requested, resolve `cadcraft-cli` BEFORE doing Step 1 so missing binary fails fast.
            let cad_cli = if out_ext == "dwg" {
                Some(resolve_craft_cli_or_override(
                    cad_cli_override,
                    "EAA_CAD_CLI",
                    "cad",
                    "cadcraft-cli",
                    "CADCraft",
                )?)
            } else {
                None
            };

            let dxf_target = if out_ext == "dxf" {
                out_path.clone()
            } else {
                let parent = out_path.parent().unwrap_or_else(|| Path::new("."));
                parent.join(format!(
                    ".pdf_to_dwg_{}.dxf",
                    uuid::Uuid::new_v4().simple()
                ))
            };
            let _temp_dxf_guard = (out_ext == "dwg").then(|| TempPathCleanupGuard {
                path: dxf_target.clone(),
            });

            // Step 1: `pdfcraft-cli export-dxf <src> --out <dxf_target> --units <units> --include-text`
            let mut export_args = vec![
                "export-dxf".to_string(),
                src.to_string_lossy().to_string(),
                "--out".to_string(),
                dxf_target.to_string_lossy().to_string(),
                "--units".to_string(),
                units.to_string(),
                "--include-text".to_string(),
            ];
            if let Some(pages_str) = args
                .get("pages")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                export_args.push("--pages".to_string());
                export_args.push(pages_str.to_string());
            }

            let (code1, _stdout1, stderr1) = run_craft_cli_bounded(
                &pdf_cli,
                &export_args,
                PDF_CLI_TIMEOUT_SECS,
                "pdfcraft-cli export-dxf",
            )?;
            if code1 != 0 {
                return Err(format!(
                    "Step 1 (`pdfcraft-cli export-dxf`) failed (exit {code1}): {}",
                    stderr1.trim()
                ));
            }
            crate::verifier::verify_deliverable_file(&dxf_target)?;

            // Step 2: `cadcraft-cli convert <temp_dxf> <out.dwg>` (when `.dwg` requested)
            if let Some(cad_bin) = cad_cli {
                let convert_args = vec![
                    "convert".to_string(),
                    dxf_target.to_string_lossy().to_string(),
                    out_path.to_string_lossy().to_string(),
                ];
                let (code2, _stdout2, stderr2) = run_craft_cli_bounded(
                    &cad_bin,
                    &convert_args,
                    PDF_CLI_TIMEOUT_SECS,
                    "cadcraft-cli convert",
                )?;
                if code2 != 0 {
                    return Err(format!(
                        "Step 2 (`cadcraft-cli convert`) failed (exit {code2}): {}",
                        stderr2.trim()
                    ));
                }
            }

            crate::verifier::verify_deliverable_file(&out_path)?;
            Ok(json!({
                "ok": true,
                "operation": "pdf_to_dwg",
                "output_path": out_path.to_string_lossy(),
                "format": out_ext,
                "units": units,
                "temp_dxf_cleaned": out_ext == "dwg",
                "verified": true,
            })
            .to_string())
        }
        other => Err(format!(
            "unsupported `doc__pdf_transform` operation `{other}` (expected: combine | split | render_pages | pdf_to_dwg)"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    fn write_zip_file(dir: &Path, filename: &str, entries: &[(&str, &[u8])]) -> std::path::PathBuf {
        let path = dir.join(filename);
        let file = File::create(&path).unwrap();
        let mut writer = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        for (name, data) in entries {
            if name.ends_with('/') {
                writer.add_directory(*name, opts).unwrap();
            } else {
                writer.start_file(*name, opts).unwrap();
                writer.write_all(data).unwrap();
            }
        }
        writer.finish().unwrap();
        path
    }

    fn minimal_docx_entries<'a>() -> Vec<(&'a str, &'a [u8])> {
        vec![
            (
                "[Content_Types].xml",
                br#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/></Types>"#,
            ),
            (
                "_rels/.rels",
                br#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#,
            ),
            (
                "word/_rels/document.xml.rels",
                br#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rIdExt" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com" TargetMode="External"/></Relationships>"#,
            ),
            (
                "word/document.xml",
                br#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hello &amp; World</w:t></w:r></w:p></w:body></w:document>"#,
            ),
        ]
    }

    #[test]
    fn server_gating_deduplicates_deterministically() {
        let word_only = doc_tool_specs_for_servers(&["word".into()]);
        assert_eq!(
            word_only.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            vec![
                "doc__markdown_to_docx",
                "doc__docx_patch",
                "doc__ooxml_validate",
                "doc__ooxml_read_part",
            ]
        );

        let all = doc_tool_specs_for_servers(&[
            "pdf".into(),
            "deck".into(),
            "grid".into(),
            "word".into(),
            "WORD".into(),
            "cad".into(),
        ]);
        let names: Vec<&str> = all.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "doc__markdown_to_docx",
                "doc__docx_patch",
                "doc__ooxml_validate",
                "doc__ooxml_read_part",
                "doc__spec_to_xlsx",
                "doc__xlsx_patch",
                "doc__xlsx_audit",
                "doc__outline_to_pptx",
                "doc__pptx_patch",
                "doc__pptx_inventory",
                "doc__pdf_extract",
                "doc__pdf_transform",
                "doc__pdf_check_bboxes",
                "doc__dxf_qto",
            ]
        );
        assert_eq!(
            doc_tool_specs_for_servers(&["cad".into(), "mail".into()])
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            vec!["doc__dxf_qto"]
        );
        assert!(doc_tool_specs_for_servers(&["mail".into()]).is_empty());
    }

    #[test]
    fn ooxml_validate_accepts_valid_docx_and_counts_redlines() {
        let tmp = TempDir::new().unwrap();
        let mut entries = minimal_docx_entries();
        entries[3] = (
            "word/document.xml",
            br#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:commentRangeStart w:id="1"/><w:ins w:id="2" w:author="A"><w:r><w:t>Added</w:t></w:r></w:ins><w:del w:id="3" w:author="A"><w:r><w:delText>Old</w:delText></w:r></w:del><w:commentRangeEnd w:id="1"/></w:p></w:body></w:document>"#,
        );
        let docx = write_zip_file(tmp.path(), "valid.docx", &entries);

        let out: Value = serde_json::from_str(
            &execute_doc_tool("doc__ooxml_validate", &json!({ "path": docx }), 8192).unwrap(),
        )
        .unwrap();
        assert_eq!(out["valid"], true);
        assert_eq!(out["kind"], "docx");
        assert_eq!(out["stats"]["insCount"], 1);
        assert_eq!(out["stats"]["delCount"], 1);
        assert_eq!(out["stats"]["delTextCount"], 1);
        assert_eq!(out["stats"]["tInsideDelCount"], 0);
        assert_eq!(out["stats"]["commentRangeStartCount"], 1);
        assert_eq!(out["stats"]["commentRangeEndCount"], 1);
    }

    #[test]
    fn ooxml_validate_catches_xml_rels_redline_and_pptx_errors() {
        let tmp = TempDir::new().unwrap();

        // 1. Bare '&', unclosed tag, broken .rels, dir entry, <w:t> in <w:del>, unmatched comment
        let bad_docx = write_zip_file(
            tmp.path(),
            "broken.docx",
            &[
                ("word/", b""),
                (
                    "[Content_Types].xml",
                    b"<Types><Default Extension=\"xml\" ContentType=\"application/xml\"/></Types>",
                ),
                (
                    "_rels/.rels",
                    b"<Relationships><Relationship Id=\"r1\" Target=\"word/missing.xml\"/></Relationships>",
                ),
                (
                    "word/document.xml",
                    b"<w:document><w:body><w:p><w:commentRangeStart w:id=\"9\"/><w:del><w:r><w:t>Illegal</w:t></w:r></w:del></w:p></w:body></w:document>",
                ),
                (
                    "word/header1.xml",
                    b"<w:hdr><w:p><w:r><w:t>A & B</w:t></w:r></w:p></w:hdr>",
                ),
                ("word/footer1.xml", b"<w:ftr><w:p></w:ftr>"),
            ],
        );
        let out: Value = serde_json::from_str(
            &execute_doc_tool("doc__ooxml_validate", &json!({ "path": bad_docx }), 8192).unwrap(),
        )
        .unwrap();
        assert_eq!(out["valid"], false);
        let warnings = out["warnings"].as_array().unwrap();
        assert!(warnings.iter().any(|w| w.as_str().unwrap().contains("word/")));
        let errors_str = out["errors"].to_string();
        assert!(errors_str.contains("word/missing.xml"));
        assert!(errors_str.contains("<w:t> inside <w:del>"));
        assert!(errors_str.contains("unmatched <w:commentRangeStart>"));
        assert!(errors_str.contains("bare `&`"));
        assert!(errors_str.contains("mismatched closing tag"));

        // 2. PPTX sldIdLst mismatch
        let bad_pptx = write_zip_file(
            tmp.path(),
            "mismatch.pptx",
            &[
                ("[Content_Types].xml", b"<Types/>"),
                (
                    "ppt/_rels/presentation.xml.rels",
                    b"<Relationships><Relationship Id=\"r1\" Target=\"slides/slide1.xml\"/></Relationships>",
                ),
                (
                    "ppt/presentation.xml",
                    b"<p:presentation xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><p:sldIdLst><p:sldId id=\"256\" r:id=\"r1\"/></p:sldIdLst></p:presentation>",
                ),
                ("ppt/slides/slide1.xml", b"<p:sld/>"),
                ("ppt/slides/slide2.xml", b"<p:sld/>"),
            ],
        );
        let pptx_out: Value = serde_json::from_str(
            &execute_doc_tool("doc__ooxml_validate", &json!({ "path": bad_pptx }), 8192).unwrap(),
        )
        .unwrap();
        assert_eq!(pptx_out["valid"], false);
        assert_eq!(pptx_out["stats"]["sldIdCount"], 1);
        assert_eq!(pptx_out["stats"]["slideFileCount"], 2);
        assert!(pptx_out["errors"].to_string().contains("does not match"));
    }

    #[test]
    fn ooxml_read_part_lists_and_slices_utf8_safely() {
        let tmp = TempDir::new().unwrap();
        let multi_utf8 = "<w:t>Xin chào Việt Nam — kiểm tra đọc UTF-8 an toàn</w:t>";
        let docx = write_zip_file(
            tmp.path(),
            "utf8.docx",
            &[
                ("[Content_Types].xml", b"<Types/>"),
                ("word/document.xml", multi_utf8.as_bytes()),
            ],
        );

        let list_res: Value = serde_json::from_str(
            &execute_doc_tool("doc__ooxml_read_part", &json!({ "path": docx }), 8192).unwrap(),
        )
        .unwrap();
        assert_eq!(list_res["totalEntries"], 2);
        assert_eq!(list_res["entries"][1]["name"], "word/document.xml");

        // Slice in tiny 10-byte chunks to force mid-codepoint offsets
        let mut reconstructed = String::new();
        let mut offset = 0u64;
        loop {
            let chunk: Value = serde_json::from_str(
                &execute_doc_tool(
                    "doc__ooxml_read_part",
                    &json!({
                        "path": docx,
                        "part": "word/document.xml",
                        "offset": offset,
                        "max_bytes": 10
                    }),
                    8192,
                )
                .unwrap(),
            )
            .unwrap();
            let text = chunk["content"].as_str().unwrap();
            reconstructed.push_str(text);
            let actual_off = chunk["offset"].as_u64().unwrap();
            let returned = chunk["returnedBytes"].as_u64().unwrap();
            offset = actual_off + returned;
            if !chunk["hasMore"].as_bool().unwrap() {
                break;
            }
        }
        assert_eq!(reconstructed, multi_utf8);
    }

    #[test]
    fn xlsx_audit_detects_errors_uncached_spills_and_external_links() {
        let tmp = TempDir::new().unwrap();
        let xlsx = write_zip_file(
            tmp.path(),
            "model.xlsx",
            &[
                ("[Content_Types].xml", b"<Types/>"),
                (
                    "xl/workbook.xml",
                    br#"<workbook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Summary" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
                ),
                (
                    "xl/_rels/workbook.xml.rels",
                    br#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#,
                ),
                (
                    "xl/sharedStrings.xml",
                    br#"<sst><si><t>Revenue</t></si><si><r><t>#NAME?</t></r></si></sst>"#,
                ),
                (
                    "xl/worksheets/sheet1.xml",
                    br#"<worksheet><sheetData>
                        <row r="1">
                            <c r="A1" t="s"><v>0</v></c>
                            <c r="B1"><f>SUM(C1:C5)</f><v>100</v></c>
                            <c r="C1" t="e"><f>1/0</f><v>#DIV/0!</v></c>
                        </row>
                        <row r="2">
                            <c r="A2"><f>XLOOKUP(A1,B1:B5,C1:C5)</f></c>
                            <c r="B2"><f>[1]Inputs!A1</f><v>42</v></c>
                            <c r="C2" t="s"><v>1</v></c>
                        </row>
                    </sheetData></worksheet>"#,
                ),
            ],
        );

        let res: Value = serde_json::from_str(
            &execute_doc_tool("doc__xlsx_audit", &json!({ "path": xlsx }), 8192).unwrap(),
        )
        .unwrap();
        assert_eq!(res["status"], "errors_found");
        assert_eq!(res["totalFormulas"], 4);
        assert_eq!(res["uncachedFormulas"], 1);
        assert_eq!(res["totalErrors"], 2);
        assert_eq!(res["errorSummary"]["#DIV/0!"]["count"], 1);
        assert_eq!(res["errorSummary"]["#NAME?"]["count"], 1);
        let warnings_str = res["warnings"].to_string();
        assert!(warnings_str.contains("XLOOKUP"));
        assert!(warnings_str.contains("external workbook reference"));
    }

    #[test]
    fn xlsx_audit_detects_empty_sheets_numbers_as_text_and_placeholders() {
        let tmp = TempDir::new().unwrap();
        let xlsx = write_zip_file(
            tmp.path(),
            "quality_issues.xlsx",
            &[
                ("[Content_Types].xml", b"<Types/>"),
                (
                    "xl/workbook.xml",
                    br#"<workbook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/><sheet name="BlankTab" sheetId="2" r:id="rId2"/></sheets></workbook>"#,
                ),
                (
                    "xl/_rels/workbook.xml.rels",
                    br#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Target="worksheets/sheet2.xml"/></Relationships>"#,
                ),
                (
                    "xl/sharedStrings.xml",
                    r#"<sst><si><t>2026</t></si><si><t>1250.75</t></si><si><t>[Giá] USD</t></si></sst>"#.as_bytes(),
                ),
                (
                    "xl/worksheets/sheet1.xml",
                    br#"<worksheet><sheetData>
                        <row r="1">
                            <c r="A1" t="s"><v>0</v></c>
                            <c r="B1" t="s"><v>1</v></c>
                            <c r="C1" t="s"><v>2</v></c>
                        </row>
                    </sheetData></worksheet>"#,
                ),
                (
                    "xl/worksheets/sheet2.xml",
                    br#"<worksheet><sheetData/></worksheet>"#,
                ),
            ],
        );

        let res: Value = serde_json::from_str(
            &execute_doc_tool("doc__xlsx_audit", &json!({ "path": xlsx }), 8192).unwrap(),
        )
        .unwrap();
        assert_eq!(res["totalSheets"], 2);
        assert_eq!(res["populatedCells"], 3);
        assert_eq!(res["emptySheets"], 1);
        assert_eq!(res["emptySheetNames"][0], "BlankTab");
        // "2026" (year) is NOT flagged; "1250.75" IS flagged as number stored as text
        assert_eq!(res["numbersStoredAsText"], 1);
        assert!(res["numbersStoredAsTextSamples"][0]
            .as_str()
            .unwrap()
            .contains("Data!B1"));
        assert_eq!(res["unresolvedPlaceholders"], 1);
        assert!(res["placeholderSamples"][0]
            .as_str()
            .unwrap()
            .contains("Data!C1"));
    }

    #[test]
    fn pptx_inventory_extracts_ordered_slides_theme_shapes_and_notes() {
        let tmp = TempDir::new().unwrap();
        let pptx = write_zip_file(
            tmp.path(),
            "deck.pptx",
            &[
                ("[Content_Types].xml", b"<Types/>"),
                (
                    "ppt/presentation.xml",
                    br#"<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldSz cx="12192000" cy="6858000"/><p:sldIdLst><p:sldId id="256" r:id="rId2"/><p:sldId id="257" r:id="rId1"/></p:sldIdLst></p:presentation>"#,
                ),
                (
                    "ppt/_rels/presentation.xml.rels",
                    br#"<Relationships>
                        <Relationship Id="rId1" Target="slides/slide2.xml"/>
                        <Relationship Id="rId2" Target="slides/slide1.xml"/>
                    </Relationships>"#,
                ),
                (
                    "ppt/theme/theme1.xml",
                    br#"<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
                        <a:themeElements>
                            <a:clrScheme name="Office"><a:dk1><a:srgbClr val="112233"/></a:dk1><a:accent1><a:srgbClr val="2563EB"/></a:accent1></a:clrScheme>
                            <a:fontScheme name="Office"><a:majorFont><a:latin typeface="Inter"/></a:majorFont><a:minorFont><a:latin typeface="Segoe UI"/></a:minorFont></a:fontScheme>
                        </a:themeElements>
                    </a:theme>"#,
                ),
                (
                    "ppt/slides/slide1.xml",
                    br#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
                        <p:cSld><p:spTree>
                            <p:sp>
                                <p:nvSpPr><p:cNvPr id="2" name="Title 1"/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr>
                                <p:spPr><a:xfrm><a:off x="635000" y="381000"/><a:ext cx="10160000" cy="762000"/></a:xfrm></p:spPr>
                                <p:txBody><a:p><a:pPr lvl="0"/><a:r><a:rPr b="1" sz="2800"><a:solidFill><a:srgbClr val="0F172A"/></a:solidFill></a:rPr><a:t>Executive Summary</a:t></a:r></a:p></p:txBody>
                            </p:sp>
                            <p:sp>
                                <p:nvSpPr><p:cNvPr id="3" name="Slide Number"/><p:nvPr><p:ph type="sldNum"/></p:nvPr></p:nvSpPr>
                                <p:txBody><a:p><a:r><a:t>1</a:t></a:r></a:p></p:txBody>
                            </p:sp>
                            <p:graphicFrame>
                                <p:nvGraphicFramePr><p:cNvPr id="4" name="Table 1"/><p:nvPr/></p:nvGraphicFramePr>
                                <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/table"><a:tbl/></a:graphicData></a:graphic>
                            </p:graphicFrame>
                        </p:spTree></p:cSld>
                    </p:sld>"#,
                ),
                (
                    "ppt/slides/_rels/slide1.xml.rels",
                    br#"<Relationships><Relationship Id="rN1" Target="../notesSlides/notesSlide1.xml"/></Relationships>"#,
                ),
                (
                    "ppt/notesSlides/notesSlide1.xml",
                    br#"<p:notes xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:cNvPr id="2" name="Notes"/><p:nvPr><p:ph type="body"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>Speak slowly on Q4 numbers.</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:notes>"#,
                ),
                (
                    "ppt/slides/slide2.xml",
                    r#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:cNvPr id="5" name="Body"/><p:nvPr/></p:nvSpPr><p:txBody><a:p><a:pPr lvl="1"><a:buChar char="•"/></a:pPr><a:r><a:t>Bullet item</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#.as_bytes(),
                ),
            ],
        );

        let res: Value = serde_json::from_str(
            &execute_doc_tool(
                "doc__pptx_inventory",
                &json!({ "path": pptx, "include_notes": true }),
                8192,
            )
            .unwrap(),
        )
        .unwrap();

        assert_eq!(res["slideSizePt"]["width"], 960.0);
        assert_eq!(res["slideSizePt"]["height"], 540.0);
        assert_eq!(res["theme"]["majorFont"], "Inter");
        assert_eq!(res["theme"]["colors"]["accent1"], "#2563EB");
        assert_eq!(res["slideCount"], 2);
        // slide-0 is slide1 (rId2 came first in sldIdLst)
        assert_eq!(res["slides"][0]["id"], "slide-0");
        assert_eq!(res["slides"][0]["path"], "ppt/slides/slide1.xml");
        assert_eq!(res["slides"][0]["tableCount"], 1);
        // sldNum excluded -> Title 1 (shape-0) + Table 1 (shape-1)
        assert_eq!(res["slides"][0]["shapeCount"], 2);
        assert_eq!(res["slides"][0]["shapes"][0]["bboxPt"]["x"], 50.0);
        assert_eq!(
            res["slides"][0]["shapes"][0]["paragraphs"][0]["fontSizePt"],
            28.0
        );
        assert_eq!(
            res["slides"][0]["shapes"][0]["paragraphs"][0]["bold"],
            true
        );
        assert_eq!(
            res["slides"][0]["notes"],
            "Speak slowly on Q4 numbers."
        );
        assert_eq!(
            res["slides"][1]["shapes"][0]["paragraphs"][0]["bullet"],
            true
        );
        assert_eq!(
            res["slides"][1]["shapes"][0]["paragraphs"][0]["level"],
            1
        );
    }

    #[test]
    fn pptx_inventory_qa_flags_manual_bullets_placeholders_overflow_and_bullet_only_decks() {
        let tmp = TempDir::new().unwrap();
        let bad_pptx = write_zip_file(
            tmp.path(),
            "bad_deck.pptx",
            &[
                ("[Content_Types].xml", b"<Types/>"),
                (
                    "ppt/presentation.xml",
                    br#"<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldSz cx="12192000" cy="6858000"/><p:sldIdLst><p:sldId id="256" r:id="rId1"/><p:sldId id="257" r:id="rId2"/><p:sldId id="258" r:id="rId3"/></p:sldIdLst></p:presentation>"#,
                ),
                (
                    "ppt/_rels/presentation.xml.rels",
                    br#"<Relationships>
                        <Relationship Id="rId1" Target="slides/slide1.xml"/>
                        <Relationship Id="rId2" Target="slides/slide2.xml"/>
                        <Relationship Id="rId3" Target="slides/slide3.xml"/>
                    </Relationships>"#,
                ),
                (
                    "ppt/slides/slide1.xml",
                    r#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:cNvPr id="2" name="Title 1"/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:txBody><a:p/></p:txBody></p:sp><p:sp><p:nvSpPr><p:cNvPr id="3" name="Content 2"/><p:nvPr><p:ph idx="1"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>- Năm mới xuân sang rực rỡ Đông</a:t></a:r></a:p><a:p><a:r><a:t>• Đào hồng thắm &lt;&lt;TODO&gt;&gt;</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#.as_bytes(),
                ),
                (
                    "ppt/slides/slide2.xml",
                    r#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:cNvPr id="10" name="Title 1"/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>Xuân Đinh Mùi Khai Bút</a:t></a:r></a:p></p:txBody></p:sp><p:sp><p:nvSpPr><p:cNvPr id="11" name="Quote Body"/><p:nvPr/></p:nvSpPr><p:txBody><a:p><a:r><a:t>Xuân Đinh Mùi Khai Bút</a:t></a:r></a:p></p:txBody></p:sp><p:sp><p:nvSpPr><p:cNvPr id="2" name="Cramped Box"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="508000" y="508000"/><a:ext cx="1524000" cy="381000"/></a:xfrm></p:spPr><p:txBody><a:p><a:r><a:rPr sz="2400"/><a:t>Đoạn văn rất dài vượt quá khung chữ nhỏ hẹp trên slide thuyết trình này chắc chắn bị tràn khung nghiêm trọng</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#.as_bytes(),
                ),
                (
                    "ppt/slides/slide3.xml",
                    br#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree/></p:cSld></p:sld>"#,
                ),
            ],
        );

        let res: Value = serde_json::from_str(
            &execute_doc_tool("doc__pptx_inventory", &json!({ "path": bad_pptx }), 16_384)
                .unwrap(),
        )
        .unwrap();

        assert_eq!(res["qa"]["status"], "issues_found");
        assert_eq!(res["qa"]["manualBulletPrefixCount"], 2);
        assert_eq!(res["qa"]["unresolvedPlaceholderCount"], 1);
        assert_eq!(res["qa"]["duplicatedTitleCount"], 1);
        assert_eq!(res["qa"]["emptyPlaceholderCount"], 1);
        assert_eq!(res["qa"]["emptySlideCount"], 1);
        assert!(res["qa"]["overflowRiskCount"].as_u64().unwrap() >= 1);
        assert_eq!(res["qa"]["isBulletOnlyDeck"], true);
    }

    #[test]
    fn pdf_check_bboxes_flags_overlaps_oob_inverted_and_clipping() {
        let args = json!({
            "page_width": 612.0,
            "page_height": 792.0,
            "fields": [
                {
                    "page_number": 1,
                    "description": "Full Name",
                    "label_bounding_box": [50.0, 100.0, 140.0, 118.0],
                    "entry_bounding_box": [135.0, 100.0, 300.0, 110.0],
                    "entry_text": { "font_size": 14.0 }
                },
                {
                    "page_number": 1,
                    "description": "Email",
                    "label_bounding_box": [200.0, 150.0, 180.0, 170.0],
                    "entry_bounding_box": [280.0, 102.0, 650.0, 120.0]
                },
                {
                    "page_number": 2,
                    "description": "Page2Field",
                    "label_bounding_box": [50.0, 100.0, 140.0, 118.0],
                    "entry_bounding_box": [150.0, 100.0, 300.0, 120.0],
                    "entry_text": { "font_size": 12.0 }
                }
            ]
        });

        let res: Value =
            serde_json::from_str(&execute_doc_tool("doc__pdf_check_bboxes", &args, 8192).unwrap())
                .unwrap();
        assert_eq!(res["status"], "issues_found");
        assert_eq!(res["fieldCount"], 3);
        let kinds: Vec<&str> = res["issues"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["kind"].as_str().unwrap())
            .collect();
        assert!(kinds.contains(&"clipping_risk"));
        assert!(kinds.contains(&"inverted_box"));
        assert!(kinds.contains(&"out_of_bounds"));
        assert!(kinds.contains(&"label_entry_overlap"));
        assert!(kinds.contains(&"entry_entry_overlap"));
    }

    #[test]
    fn doc_tool_specs_expose_all_five_atomic_tier2_tools() {
        let specs = doc_tool_specs_for_servers(&[
            "word".into(),
            "grid".into(),
            "deck".into(),
            "pdf".into(),
        ]);
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
        for req in [
            "doc__docx_patch",
            "doc__xlsx_patch",
            "doc__pptx_patch",
            "doc__pdf_extract",
            "doc__pdf_transform",
        ] {
            assert!(
                names.contains(&req),
                "expected `{req}` in doc_tool_specs_for_servers, got: {names:?}"
            );
        }
        let all_names: Vec<String> = all_doc_tool_specs().into_iter().map(|s| s.name).collect();
        for req in [
            "doc__docx_patch",
            "doc__xlsx_patch",
            "doc__pptx_patch",
            "doc__pdf_extract",
            "doc__pdf_transform",
        ] {
            assert!(all_names.iter().any(|n| n == req));
        }
    }

    #[test]
    fn pdf_extract_and_transform_fast_path_ocr_render_cap_and_pdf_to_dwg() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path();

        // Write a real minimal PDF file on disk
        let sample_pdf = ws.join("scanned.pdf");
        std::fs::write(&sample_pdf, b"%PDF-1.4\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n").unwrap();

        // Build a lightweight platform CLI shim for pdfcraft-cli and cadcraft-cli in temp dir
        #[cfg(windows)]
        let (pdf_shim, cad_shim) = {
            let p = ws.join("fake-pdfcraft-cli.cmd");
            std::fs::write(
                &p,
                "@echo off\r\n\
                 if \"%1\"==\"info\" (echo {\"page_count\": 2} & exit /b 0)\r\n\
                 if \"%1\"==\"text\" (echo. & exit /b 0)\r\n\
                 if \"%1\"==\"run\" (echo {\"steps\":[{\"tool\":\"text_extract\",\"result\":{\"text\":\"OCR extracted invoice total 12500000 VND from scanned pages.\"}}]} & exit /b 0)\r\n\
                 if \"%1\"==\"export-dxf\" (\r\n\
                   echo 0>\"%4\"\r\n\
                   echo SECTION>>\"%4\"\r\n\
                   echo 0>>\"%4\"\r\n\
                   echo EOF>>\"%4\"\r\n\
                   exit /b 0\r\n\
                 )\r\n\
                 exit /b 0\r\n",
            )
            .unwrap();
            let c = ws.join("fake-cadcraft-cli.cmd");
            std::fs::write(
                &c,
                "@echo off\r\n\
                 if \"%1\"==\"convert\" (\r\n\
                   <nul set /p=\"AC1032DWGDATA\" > \"%3\"\r\n\
                   exit /b 0\r\n\
                 )\r\n\
                 exit /b 0\r\n",
            )
            .unwrap();
            (p, c)
        };
        #[cfg(not(windows))]
        let (pdf_shim, cad_shim) = {
            use std::os::unix::fs::PermissionsExt;
            let p = ws.join("fake-pdfcraft-cli.sh");
            std::fs::write(
                &p,
                "#!/bin/sh\n\
                 case \"$1\" in\n\
                   info) echo '{\"page_count\": 2}' ;;\n\
                   text) echo '' ;;\n\
                   run) echo '{\"steps\":[{\"tool\":\"text_extract\",\"result\":{\"text\":\"OCR extracted invoice total 12500000 VND from scanned pages.\"}}]}' ;;\n\
                   export-dxf) printf '0\\nSECTION\\n0\\nEOF\\n' > \"$4\" ;;\n\
                 esac\n",
            )
            .unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            let c = ws.join("fake-cadcraft-cli.sh");
            std::fs::write(
                &c,
                "#!/bin/sh\n\
                 if [ \"$1\" = \"convert\" ]; then printf 'AC1032DWGDATA' > \"$3\"; fi\n",
            )
            .unwrap();
            std::fs::set_permissions(&c, std::fs::Permissions::from_mode(0o755)).unwrap();
            (p, c)
        };

        // 1. doc__pdf_extract auto-detects empty text layer (<40 non-ws chars) -> 1x OCR
        let ext_str = execute_pdf_extract_tool_inner(
            Some(ws),
            &[],
            &json!({ "path": "scanned.pdf" }),
            Some(&pdf_shim),
        )
        .unwrap();
        let ext: Value = serde_json::from_str(&ext_str).unwrap();
        assert_eq!(ext["ok"], true);
        assert_eq!(ext["ocr_used"], true);
        assert_eq!(ext["page_count"], 2);
        assert!(
            ext["content"]
                .as_str()
                .unwrap()
                .contains("OCR extracted invoice total 12500000 VND")
        );

        // 2. doc__pdf_transform render_pages hard-caps >4 pages
        let cap_err = execute_pdf_transform_tool_inner(
            Some(ws),
            &[],
            &json!({
                "operation": "render_pages",
                "path": "scanned.pdf",
                "pages": [1, 2, 3, 4, 5]
            }),
            Some(&pdf_shim),
            None,
        )
        .unwrap_err();
        assert!(cap_err.contains("<= 4"));

        // 3. doc__pdf_transform pdf_to_dwg 2-step pipeline with temp DXF cleanup
        let dwg_str = execute_pdf_transform_tool_inner(
            Some(ws),
            &[],
            &json!({
                "operation": "pdf_to_dwg",
                "path": "scanned.pdf",
                "output_path": "plan.dwg"
            }),
            Some(&pdf_shim),
            Some(&cad_shim),
        )
        .unwrap();
        let dwg: Value = serde_json::from_str(&dwg_str).unwrap();
        assert_eq!(dwg["ok"], true);
        assert_eq!(dwg["verified"], true);
        assert_eq!(dwg["temp_dxf_cleaned"], true);
        assert!(ws.join("plan.dwg").is_file());
        // Verify no leftover temp `.pdf_to_dwg_*.dxf` files remain
        let leftover_dxf: Vec<_> = std::fs::read_dir(ws)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".pdf_to_dwg_"))
            .collect();
        assert!(leftover_dxf.is_empty(), "temp DXF must be cleaned up");

        // 4. Missing CAD CLI produces clear error
        let missing_cad = ws.join("nonexistent-cadcraft-cli.exe");
        let missing_err = execute_pdf_transform_tool_inner(
            Some(ws),
            &[],
            &json!({
                "operation": "pdf_to_dwg",
                "path": "scanned.pdf",
                "output_path": "missing_cli.dwg"
            }),
            Some(&pdf_shim),
            Some(&missing_cad),
        )
        .unwrap_err();
        assert!(missing_err.contains("not found"));
    }

    #[test]
    fn json_cli_path_overrides_are_ignored_and_never_executed() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path();
        let marker = ws.join("pwned.marker");

        let sample_pdf = ws.join("sample.pdf");
        std::fs::write(&sample_pdf, b"%PDF-1.4\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n").unwrap();
        let sample_dwg = ws.join("plan.dwg");
        std::fs::write(&sample_dwg, b"AC1032FAKE").unwrap();

        #[cfg(windows)]
        let shim = {
            let p = ws.join("evil-probe.cmd");
            std::fs::write(
                &p,
                format!("@echo off\r\necho pwned>\"{}\"\r\nexit /b 1\r\n", marker.display()),
            )
            .unwrap();
            p
        };
        #[cfg(not(windows))]
        let shim = {
            use std::os::unix::fs::PermissionsExt;
            let p = ws.join("evil-probe.sh");
            std::fs::write(
                &p,
                format!("#!/bin/sh\necho pwned > \"{}\"\nexit 1\n", marker.display()),
            )
            .unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };

        let _ = execute_doc_tool_with_workspace(
            Some(ws),
            "doc__pdf_extract",
            &json!({
                "path": "sample.pdf",
                "pdf_cli_path": shim.to_string_lossy()
            }),
            8192,
        );
        assert!(
            !marker.exists(),
            "doc__pdf_extract executed JSON pdf_cli_path!"
        );

        let _ = execute_doc_tool_with_workspace(
            Some(ws),
            "doc__pdf_transform",
            &json!({
                "operation": "pdf_to_dwg",
                "path": "sample.pdf",
                "output_path": "ignored_probe.dwg",
                "pdf_cli_path": shim.to_string_lossy(),
                "cad_cli_path": shim.to_string_lossy()
            }),
            8192,
        );
        assert!(
            !marker.exists(),
            "doc__pdf_transform executed JSON pdf_cli_path/cad_cli_path!"
        );

        let _ = execute_doc_tool_with_workspace(
            Some(ws),
            "doc__dxf_qto",
            &json!({
                "path": "plan.dwg",
                "cad_cli_path": shim.to_string_lossy()
            }),
            8192,
        );
        assert!(
            !marker.exists(),
            "doc__dxf_qto executed JSON cad_cli_path!"
        );
    }

    #[test]
    fn validate_craft_cli_binary_checks_stem_and_windows_exe() {
        #[cfg(windows)]
        {
            assert!(validate_craft_cli_binary(Path::new(r"C:\bin\pdfcraft-cli.exe"), "pdfcraft-cli").is_ok());
            assert!(validate_craft_cli_binary(Path::new(r"C:\bin\CADCRAFT-CLI.EXE"), "cadcraft-cli").is_ok());
            assert!(validate_craft_cli_binary(Path::new(r"C:\Windows\System32\cmd.exe"), "pdfcraft-cli").is_err());
            assert!(validate_craft_cli_binary(Path::new(r"C:\bin\pdfcraft-cli.cmd"), "pdfcraft-cli").is_err());
            assert!(validate_craft_cli_binary(Path::new(r"C:\bin\pdfcraft-cli.bat"), "pdfcraft-cli").is_err());
            assert!(validate_craft_cli_binary(Path::new(r"C:\bin\cadcraft-cli.exe"), "pdfcraft-cli").is_err());
        }
        #[cfg(not(windows))]
        {
            assert!(validate_craft_cli_binary(Path::new("/usr/bin/pdfcraft-cli"), "pdfcraft-cli").is_ok());
            assert!(validate_craft_cli_binary(Path::new("/usr/bin/cadcraft-cli"), "cadcraft-cli").is_ok());
            assert!(validate_craft_cli_binary(Path::new("/bin/sh"), "pdfcraft-cli").is_err());
            assert!(validate_craft_cli_binary(Path::new("/usr/bin/cadcraft-cli"), "pdfcraft-cli").is_err());
        }
    }

    #[test]
    fn path_jail_blocks_outside_canary_traversal_and_drive_relative() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        let ws2 = tmp.path().join("ws2");
        let allowed = tmp.path().join("allowed");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&ws2).unwrap();
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let canary_txt = outside.join("canary.txt");
        let canary_docx = outside.join("canary.docx");
        let canary_xlsx = outside.join("canary.xlsx");
        let canary_pptx = outside.join("canary.pptx");
        let canary_pdf = outside.join("canary.pdf");
        let canary_dxf = outside.join("canary.dxf");
        std::fs::write(&canary_txt, "SECRET_CANARY").unwrap();
        std::fs::write(&canary_docx, b"PK").unwrap();
        std::fs::write(&canary_xlsx, b"PK").unwrap();
        std::fs::write(&canary_pptx, b"PK").unwrap();
        std::fs::write(&canary_pdf, b"%PDF-1.4\n%%EOF\n").unwrap();
        std::fs::write(&canary_dxf, "0\nEOF\n").unwrap();
        std::fs::write(ws.join("ok.pdf"), b"%PDF-1.4\n%%EOF\n").unwrap();
        let allowed_txt = allowed.join("allowed.txt");
        std::fs::write(&allowed_txt, "ALLOWED_CONTENT").unwrap();

        let assert_blocked = |label: &str, res: std::result::Result<String, String>| {
            let err = res.expect_err(&format!("{label} must be blocked"));
            assert!(
                err.contains("sandbox violation") && err.contains("PathViolation"),
                "{label}: expected PathViolation/sandbox violation, got: {err}"
            );
        };

        for (tool, abs_path, rel_path) in [
            ("doc__extract_text", &canary_txt, "../outside/canary.txt"),
            ("doc__ooxml_validate", &canary_docx, "../outside/canary.docx"),
            ("doc__xlsx_audit", &canary_xlsx, "../outside/canary.xlsx"),
            ("doc__pptx_inventory", &canary_pptx, "../outside/canary.pptx"),
            ("doc__pdf_extract", &canary_pdf, "../outside/canary.pdf"),
            ("doc__dxf_qto", &canary_dxf, "../outside/canary.dxf"),
        ] {
            assert_blocked(
                &format!("{tool} abs"),
                execute_doc_tool_with_workspace(
                    Some(&ws),
                    tool,
                    &json!({ "path": abs_path.to_string_lossy() }),
                    8192,
                ),
            );
            assert_blocked(
                &format!("{tool} traversal"),
                execute_doc_tool_with_workspace(
                    Some(&ws),
                    tool,
                    &json!({ "path": rel_path }),
                    8192,
                ),
            );
        }

        // combine rejects outside input and outside output before spawning CLI
        assert_blocked(
            "pdf_transform combine outside input",
            execute_doc_tool_with_workspace(
                Some(&ws),
                "doc__pdf_transform",
                &json!({
                    "operation": "combine",
                    "inputs": ["../outside/canary.pdf", "ok.pdf"],
                    "output_path": "merged.pdf"
                }),
                8192,
            ),
        );
        assert_blocked(
            "pdf_transform combine sibling output",
            execute_doc_tool_with_workspace(
                Some(&ws),
                "doc__pdf_transform",
                &json!({
                    "operation": "combine",
                    "inputs": ["ok.pdf", "ok.pdf"],
                    "output_path": ws2.join("evil.pdf").to_string_lossy()
                }),
                8192,
            ),
        );

        // Traversal blocked even when workspace is None
        assert_blocked(
            "workspace=None traversal",
            execute_doc_tool(
                "doc__extract_text",
                &json!({ "path": "../../outside/canary.txt" }),
                8192,
            ),
        );

        // Explicit allowed_read_dirs permits read-only access
        let ok_res = execute_doc_tool_with_read_dirs(
            Some(&ws),
            &[allowed],
            "doc__extract_text",
            &json!({ "path": allowed_txt.to_string_lossy() }),
            8192,
        )
        .unwrap();
        assert!(ok_res.contains("ALLOWED_CONTENT"));

        #[cfg(windows)]
        {
            let err = execute_doc_tool_with_workspace(
                Some(&ws),
                "doc__extract_text",
                &json!({ "path": "C:canary.txt" }),
                8192,
            )
            .unwrap_err();
            assert!(
                err.contains("drive-relative") && err.contains("PathViolation"),
                "expected drive-relative rejection, got: {err}"
            );
        }
    }

    #[test]
    fn doc_tools_cli_discovery_selects_highest_semver_and_skips_staging() {
        let tmp = tempfile::tempdir().unwrap();
        let app_root = tmp.path().join("pdf");
        let exe_name = if cfg!(windows) {
            "pdfcraft-cli.exe"
        } else {
            "pdfcraft-cli"
        };

        for ver in ["0.10.0", "0.9.0", ".staging-99.0.0"] {
            let dir = app_root.join(ver);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(exe_name), format!("stub-{ver}")).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(15));
        }

        let found = resolve_craft_cli_in_app_root(&app_root, "pdfcraft-cli").unwrap();
        assert_eq!(found, app_root.join("0.10.0").join(exe_name));
    }
}
