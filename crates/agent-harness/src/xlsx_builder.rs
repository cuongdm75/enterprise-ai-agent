use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use agent_storage::normalize_absolute_path;
use agent_types::ToolSpec;
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

const BANNED_SPILL_FUNCTIONS: &[&str] = &[
    "XLOOKUP", "XMATCH", "SORT", "SORTBY", "FILTER", "UNIQUE", "SEQUENCE",
];

const POST_2007_XLFN_FUNCTIONS: &[&str] = &[
    "TEXTJOIN", "CONCAT", "IFS", "SWITCH", "MAXIFS", "MINIFS",
];

const PLACEHOLDER_PATTERNS: &[(&str, &str)] = &[
    ("chưa có dữ liệu công bố", "chưa có dữ liệu công bố"),
    ("dữ liệu mẫu", "Dữ liệu mẫu"),
    ("vui lòng cập nhật", "Vui lòng cập nhật"),
    ("[giá]", "[Giá]"),
    ("[điền sau]", "[điền sau]"),
    ("[tbd]", "[TBD]"),
    ("[todo]", "[TODO]"),
    ("dd/mm/yyyy", "DD/MM/YYYY"),
];

const FAKE_GRIDCRAFT_COMMAND_HINTS: &[(&str, &str)] = &[
    (
        "workbook.new",
        "use `grid__new_workbook` (or command `file.new`)",
    ),
    (
        "sheet.insert",
        "use command `home.insertSheet` with `{\"name\": \"...\"}`",
    ),
    (
        "insert.sheet",
        "use command `home.insertSheet` with `{\"name\": \"...\"}`",
    ),
    (
        "sheet.add",
        "use command `home.insertSheet` with `{\"name\": \"...\"}`",
    ),
    (
        "sheet.delete",
        "use command `home.deleteSheet` with `{\"sheet\": \"...\"}`",
    ),
    (
        "delete.sheet",
        "use command `home.deleteSheet` with `{\"sheet\": \"...\"}`",
    ),
    ("sheet.list", "use `grid__inspect_workbook`"),
    (
        "commands.list",
        "use `grid__list_commands` (at most once per turn)",
    ),
    (
        "command.list",
        "use `grid__list_commands` (at most once per turn)",
    ),
    (
        "help.listcommands",
        "use `grid__list_commands` (at most once per turn)",
    ),
];

/// Tool specification for `doc__spec_to_xlsx`.
pub fn spec_to_xlsx_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "doc__spec_to_xlsx".to_string(),
        description: "Deterministic 1-step Excel `.xlsx` builder from a JSON workbook specification (`spec` or `spec_path`) or CSV/TSV file (`spec_path`/`csv_path`). Emits valid multi-sheet OOXML `.xlsx` with typed numbers and dates, real Excel `<f>` formulas with precomputed cached `<v>` values (zero uncached formulas, zero formula errors), number formats, bold/filled headers, auto-fitted column widths, freeze panes, autofilter, and financial/executive table styles.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "output_path": {
                    "type": "string",
                    "description": "Destination `.xlsx` path inside `<workspace>` (alias: `path`); missing parent directories inside `<workspace>` are created automatically"
                },
                "path": {
                    "type": "string",
                    "description": "Alias for `output_path` (destination `.xlsx` path inside `<workspace>`)"
                },
                "spec": {
                    "description": "Inline workbook JSON object `{title?, author?, font_name?, font_size_pt?, table_style?, auto_color_formulas?, sheets:[...]}` (or JSON string)",
                    "oneOf": [
                        { "type": "object" },
                        { "type": "string" }
                    ]
                },
                "spec_path": {
                    "type": "string",
                    "description": "Path to a `.json` workbook spec file or `.csv`/`.tsv` data file to convert into `.xlsx` (aliases: `csv_path`, `source`, `input`)"
                },
                "csv_path": {
                    "type": "string",
                    "description": "Optional alias for `spec_path` when converting a `.csv`/`.tsv` file into a formatted `.xlsx` workbook"
                },
                "sheets": {
                    "type": "array",
                    "description": "Top-level shorthand for `spec.sheets`: array of sheet objects `{name, title?, subtitle?, columns?:[{header, width?, number_format?, align?, role?}], headers?:[string], rows:[[scalar | {value?, formula?, type?, number_format?, role?, bold?, italic?, font_color?, fill?, align?}]], freeze_rows?, freeze_cols?, autofilter?, table_style?, zebra_stripes?, show_gridlines?, tab_color?, merges?}`",
                    "items": { "type": "object" }
                },
                "title": {
                    "type": "string",
                    "description": "Optional workbook title metadata (and default banner/sheet title for CSV conversions)"
                },
                "table_style": {
                    "type": "string",
                    "enum": ["navy", "financial", "teal", "slate", "forest", "minimal"],
                    "description": "Workbook table style preset (default: `navy`; `financial` enables blue inputs, black same-sheet formulas, green cross-sheet links, and double-underline totals)"
                },
                "font_name": {
                    "type": "string",
                    "description": "Base professional font family (default: `\"Arial\"`)"
                },
                "font_size_pt": {
                    "type": "number",
                    "description": "Base font size in points (default: `10`)"
                }
            }
        }),
    }
}

/// Summary report returned after building an `.xlsx` workbook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SheetBuildSummary {
    pub name: String,
    pub rows: usize,
    pub cols: usize,
    pub populated_cells: usize,
    pub formulas: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct XlsxBuildReport {
    pub output_path: PathBuf,
    pub bytes_written: usize,
    pub sheet_count: usize,
    pub total_rows: usize,
    pub populated_cells: usize,
    pub formula_cells: usize,
    pub cached_formulas: usize,
    pub sheets: Vec<SheetBuildSummary>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableStylePreset {
    Navy,
    Financial,
    Teal,
    Slate,
    Forest,
    Minimal,
}

impl TableStylePreset {
    fn from_str_opt(raw: Option<&str>) -> std::result::Result<Self, String> {
        let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(Self::Navy);
        };
        match s.to_ascii_lowercase().as_str() {
            "navy" | "executive" | "default" => Ok(Self::Navy),
            "financial" | "wall_street" | "model" => Ok(Self::Financial),
            "teal" => Ok(Self::Teal),
            "slate" => Ok(Self::Slate),
            "forest" | "green" => Ok(Self::Forest),
            "minimal" | "clean" => Ok(Self::Minimal),
            other => Err(format!(
                "unsupported `table_style` `{other}`; expected one of: navy, financial, teal, slate, forest, minimal"
            )),
        }
    }

    fn palette(self) -> TablePalette {
        match self {
            Self::Navy => TablePalette {
                header_fill: Some("1F4E78"),
                header_font: "FFFFFF",
                banner_title_font: "1F4E78",
                zebra_fill: Some("F8FAFC"),
                total_fill: Some("E8EEF5"),
                section_fill: "D9E1F2",
                grid_border: "D9E1F2",
                accent_border: "1F4E78",
            },
            Self::Financial => TablePalette {
                header_fill: Some("1B365D"),
                header_font: "FFFFFF",
                banner_title_font: "1B365D",
                zebra_fill: None,
                total_fill: Some("EEF2F6"),
                section_fill: "E2E8F0",
                grid_border: "E2E8F0",
                accent_border: "1B365D",
            },
            Self::Teal => TablePalette {
                header_fill: Some("0F766E"),
                header_font: "FFFFFF",
                banner_title_font: "115E59",
                zebra_fill: Some("F0FDFA"),
                total_fill: Some("CCFBF1"),
                section_fill: "99F6E4",
                grid_border: "CBD5E1",
                accent_border: "0F766E",
            },
            Self::Slate => TablePalette {
                header_fill: Some("334155"),
                header_font: "FFFFFF",
                banner_title_font: "1E293B",
                zebra_fill: Some("F8FAFC"),
                total_fill: Some("E2E8F0"),
                section_fill: "CBD5E1",
                grid_border: "E2E8F0",
                accent_border: "334155",
            },
            Self::Forest => TablePalette {
                header_fill: Some("166534"),
                header_font: "FFFFFF",
                banner_title_font: "14532D",
                zebra_fill: Some("F0FDF4"),
                total_fill: Some("DCFCE7"),
                section_fill: "BBF7D0",
                grid_border: "D1FAE5",
                accent_border: "166534",
            },
            Self::Minimal => TablePalette {
                header_fill: Some("F1F5F9"),
                header_font: "0F172A",
                banner_title_font: "0F172A",
                zebra_fill: None,
                total_fill: Some("F8FAFC"),
                section_fill: "E2E8F0",
                grid_border: "E2E8F0",
                accent_border: "475569",
            },
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct TablePalette {
    header_fill: Option<&'static str>,
    header_font: &'static str,
    banner_title_font: &'static str,
    zebra_fill: Option<&'static str>,
    total_fill: Option<&'static str>,
    section_fill: &'static str,
    grid_border: &'static str,
    accent_border: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HAlign {
    General,
    Left,
    Center,
    Right,
}

impl HAlign {
    fn from_str_opt(raw: Option<&str>) -> std::result::Result<Option<Self>, String> {
        let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        match s.to_ascii_lowercase().as_str() {
            "left" => Ok(Some(Self::Left)),
            "center" | "centre" | "middle" => Ok(Some(Self::Center)),
            "right" => Ok(Some(Self::Right)),
            "general" | "auto" => Ok(Some(Self::General)),
            other => Err(format!(
                "invalid alignment `{other}`; expected left, center, right, or general"
            )),
        }
    }

    fn xml_str(self) -> Option<&'static str> {
        match self {
            Self::General => None,
            Self::Left => Some("left"),
            Self::Center => Some("center"),
            Self::Right => Some("right"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellRole {
    Normal,
    Input,
    Formula,
    CrossSheet,
    External,
    Assumption,
    Total,
    Header,
    Section,
}

impl CellRole {
    fn from_str_opt(raw: Option<&str>) -> std::result::Result<Option<Self>, String> {
        let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        match s.to_ascii_lowercase().as_str() {
            "normal" | "default" | "data" => Ok(Some(Self::Normal)),
            "input" | "hardcoded" | "lever" => Ok(Some(Self::Input)),
            "formula" | "calc" => Ok(Some(Self::Formula)),
            "cross_sheet" | "cross-sheet" | "link" | "sheet_link" => Ok(Some(Self::CrossSheet)),
            "external" | "external_link" => Ok(Some(Self::External)),
            "assumption" | "key_assumption" => Ok(Some(Self::Assumption)),
            "total" | "subtotal" | "grand_total" | "summary" => Ok(Some(Self::Total)),
            "header" => Ok(Some(Self::Header)),
            "section" | "group" => Ok(Some(Self::Section)),
            other => Err(format!(
                "invalid cell `role` `{other}`; expected input, formula, cross_sheet, external, assumption, total, header, section, or normal"
            )),
        }
    }
}

#[derive(Debug, Clone)]
pub struct WorkbookSpec {
    pub title: Option<String>,
    pub author: Option<String>,
    pub font_name: String,
    pub font_size_pt: f64,
    pub table_style: TableStylePreset,
    pub auto_color_formulas: bool,
    pub color_code_inputs: bool,
    pub allow_placeholders: bool,
    pub allow_formula_errors: bool,
    pub sheets: Vec<SheetSpec>,
}

#[derive(Debug, Clone)]
pub struct ColumnSpec {
    pub header: String,
    pub width: Option<f64>,
    pub number_format: Option<String>,
    pub align: Option<HAlign>,
    pub role: Option<CellRole>,
}

#[derive(Debug, Clone)]
pub struct SheetSpec {
    pub name: String,
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub columns: Vec<ColumnSpec>,
    pub has_header_row: bool,
    pub rows: Vec<Vec<RichCellSpec>>,
    pub freeze_rows: Option<usize>,
    pub freeze_cols: usize,
    pub autofilter: bool,
    pub table_style: Option<TableStylePreset>,
    pub zebra_stripes: Option<bool>,
    pub show_gridlines: bool,
    pub tab_color: Option<String>,
    pub merges: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum CellPayload {
    Empty,
    Number(f64),
    Text(String),
    Bool(bool),
    /// Excel serial day (with optional fractional time) + default format code if none set.
    DateSerial(f64, &'static str),
    /// Formula string WITHOUT leading `=`.
    Formula(String),
}

#[derive(Debug, Clone)]
pub struct RichCellSpec {
    pub payload: CellPayload,
    pub number_format: Option<String>,
    pub role: Option<CellRole>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub font_color: Option<String>,
    pub fill: Option<String>,
    pub align: Option<HAlign>,
}

impl RichCellSpec {
    fn empty() -> Self {
        Self {
            payload: CellPayload::Empty,
            number_format: None,
            role: None,
            bold: None,
            italic: None,
            font_color: None,
            fill: None,
            align: None,
        }
    }
}

/// Executes `doc__spec_to_xlsx` and returns a JSON report string.
pub fn execute_spec_to_xlsx_tool(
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
            "missing `output_path` (or `path`) argument for `doc__spec_to_xlsx`".to_string()
        })?;

    let out_path = resolve_and_prepare_output_path(workspace, raw_out)?;
    if out_path
        .extension()
        .and_then(|e| e.to_str())
        .is_none_or(|ext| !matches!(ext.to_ascii_lowercase().as_str(), "xlsx" | "xlsm" | "xltx"))
    {
        return Err(format!(
            "`output_path` (`{}`) must have an `.xlsx` extension",
            out_path.display()
        ));
    }

    let spec = parse_workbook_spec_from_args(workspace, args)?;
    let report = build_xlsx_from_spec(&spec, &out_path)?;
    crate::verifier::verify_deliverable_file(&report.output_path)?;

    Ok(json!({
        "ok": true,
        "output_path": report.output_path.to_string_lossy(),
        "bytes_written": report.bytes_written,
        "sheet_count": report.sheet_count,
        "total_rows": report.total_rows,
        "populated_cells": report.populated_cells,
        "formula_cells": report.formula_cells,
        "cached_formulas": report.cached_formulas,
        "sheets": report.sheets,
    })
    .to_string())
}

fn resolve_input_path(workspace: Option<&Path>, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else if let Some(ws) = workspace {
        ws.join(p)
    } else {
        p.to_path_buf()
    }
}

fn lexical_join_clean(base: &Path, rel_or_abs: &Path) -> std::result::Result<PathBuf, String> {
    let mut out = if rel_or_abs.is_absolute() {
        PathBuf::new()
    } else {
        base.to_path_buf()
    };
    for comp in rel_or_abs.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return Err(format!(
                        "invalid path `{}`: `..` escapes root",
                        rel_or_abs.display()
                    ));
                }
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    Ok(out)
}

fn resolve_and_prepare_output_path(
    workspace: Option<&Path>,
    raw_out: &str,
) -> std::result::Result<PathBuf, String> {
    let candidate = Path::new(raw_out);
    if let Some(ws) = workspace {
        fs::create_dir_all(ws)
            .map_err(|e| format!("failed to access workspace `{}`: {e}", ws.display()))?;
        let ws_canon = normalize_absolute_path(ws)
            .map_err(|e| format!("failed to canonicalize workspace `{}`: {e}", ws.display()))?;
        let lexical = lexical_join_clean(&ws_canon, candidate)?;
        if !lexical.starts_with(&ws_canon) {
            return Err(format!(
                "sandbox violation: output_path `{raw_out}` resolves outside workspace `{}`",
                ws_canon.display()
            ));
        }
        if lexical == ws_canon || lexical.is_dir() {
            return Err(format!(
                "target `output_path` `{}` must be a file inside workspace, not a directory",
                lexical.display()
            ));
        }
        if let Some(parent) = lexical.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "failed to create output directory `{}`: {e}",
                    parent.display()
                )
            })?;
            let parent_canon = normalize_absolute_path(parent).map_err(|e| {
                format!(
                    "failed to canonicalize output directory `{}`: {e}",
                    parent.display()
                )
            })?;
            if !parent_canon.starts_with(&ws_canon) {
                return Err(format!(
                    "sandbox violation: parent directory `{}` escapes workspace `{}`",
                    parent_canon.display(),
                    ws_canon.display()
                ));
            }
            if let Some(fname) = lexical.file_name() {
                return Ok(parent_canon.join(fname));
            }
        }
        Ok(lexical)
    } else {
        let out = candidate.to_path_buf();
        if let Some(parent) = out.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "failed to create output directory `{}`: {e}",
                    parent.display()
                )
            })?;
        }
        Ok(out)
    }
}

// ============================================================================
// GridCraft Misuse Pre-Validation & Audit Helpers
// ============================================================================

/// Pre-validates `grid__*` arguments against historical audit failure modes (`c56523c5`,
/// `75983ac4`, `3d2c317c`) with actionable hints, and ensures parent output directories inside
/// `workspace` exist before `grid__save_workbook` / `file.saveAs` so `os error 3` never occurs.
pub fn prevalidate_gridcraft_tool_args(
    tool_name: &str,
    args: &Value,
    workspace: Option<&Path>,
) -> std::result::Result<(), String> {
    if let Some(doc_val) = args.get("doc") {
        if doc_val.is_null() {
            return Err(
                "`doc` cannot be `null`; omit `doc` to target the active workbook or pass the positive integer ID returned by `grid__new_workbook` / `grid__open_workbook`"
                    .to_string(),
            );
        }
        if doc_val.as_i64() == Some(0) || doc_val.as_u64() == Some(0) {
            return Err(
                "no open workbook has `doc: 0` (GridCraft IDs start at 1); omit `doc` to target the active workbook or pass the integer ID returned by `grid__new_workbook` / `grid__open_workbook`"
                    .to_string(),
            );
        }
    }

    match tool_name {
        "grid__write_range" => {
            if args.get("sheet").is_some() {
                return Err(
                    "`grid__write_range` does NOT accept a `sheet` argument; encode the sheet name inside `range` using A1 notation, e.g. `\"Summary!A1:E12\"` or `\"'Assumptions Inputs'!A1:D20\"`"
                        .to_string(),
                );
            }
            let parse_formulas = args.get("parse").and_then(|v| v.as_bool()).unwrap_or(true);
            if let Some(rows) = args.get("values").and_then(|v| v.as_array()) {
                for (r_idx, row) in rows.iter().enumerate() {
                    let Some(cells) = row.as_array() else {
                        return Err(format!(
                            "`grid__write_range` `values[{r_idx}]` must be an array of row scalars"
                        ));
                    };
                    for (c_idx, cell) in cells.iter().enumerate() {
                        if cell.is_array() || cell.is_object() {
                            return Err(format!(
                                "`grid__write_range` `values[{r_idx}][{c_idx}]` is a nested array/object; `values` must be a 2D array of scalar primitives (`string | number | boolean | null`)"
                            ));
                        }
                        if parse_formulas
                            && let Some(s) = cell.as_str()
                            && let Some(rest) = s.strip_prefix('=')
                        {
                            validate_formula_text(rest, &format!("values[{r_idx}][{c_idx}]"))?;
                        }
                    }
                }
            }
        }
        "grid__set_cell" => {
            if let Some(s) = args.get("input").and_then(|v| v.as_str())
                && let Some(rest) = s.strip_prefix('=')
            {
                let cell_name = args.get("cell").and_then(|v| v.as_str()).unwrap_or("cell");
                validate_formula_text(rest, cell_name)?;
            }
        }
        "grid__execute_command" => {
            let cmd = args
                .get("command")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if cmd.starts_with("doc__") || cmd.starts_with("file__") || cmd.starts_with("grid__") {
                return Err(format!(
                    "`{cmd}` is a top-level EAA tool, NOT a GridCraft subcommand — call `{cmd}` directly instead of wrapping it inside `grid__execute_command`"
                ));
            }
            let lower = cmd.to_ascii_lowercase();
            for (bad, hint) in FAKE_GRIDCRAFT_COMMAND_HINTS {
                if lower == *bad {
                    return Err(format!(
                        "unknown GridCraft command `{cmd}` — {hint}"
                    ));
                }
            }
            if matches!(
                cmd,
                "file.save" | "file.saveAs" | "file.exportCsv" | "file.exportHtml"
            ) && let Some(raw_path) = args
                .get("params")
                .and_then(|p| p.get("path"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let _ = resolve_and_prepare_output_path(workspace, raw_path)?;
            }
        }
        "grid__save_workbook" => {
            if let Some(raw_path) = args
                .get("path")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let _ = resolve_and_prepare_output_path(workspace, raw_path)?;
            }
        }
        _ => {}
    }

    Ok(())
}

/// Returns `true` when a worksheet string cell value looks like a numeric literal accidentally
/// stored as text (excluding intentional 4-digit years `1900..=2100` per financial modeling
/// convention and leading-zero identifier codes like `"00123"`).
pub fn is_number_stored_as_text(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() {
        return false;
    }
    let unsigned = s
        .strip_prefix('-')
        .or_else(|| s.strip_prefix('+'))
        .unwrap_or(s);
    if unsigned.is_empty() {
        return false;
    }
    // Preserve leading-zero codes/IDs/phone numbers such as "0042" or "0912345678"
    if unsigned.len() > 1 && unsigned.starts_with('0') && !unsigned.starts_with("0.") {
        return false;
    }
    // Preserve 4-digit calendar years ("1900".."2100") per Anthropic financial model convention
    if s.len() == 4
        && s.bytes().all(|b| b.is_ascii_digit())
        && let Ok(yr) = s.parse::<u32>()
        && (1900..=2100).contains(&yr)
    {
        return false;
    }
    // Plain integer or decimal literal
    if is_plain_ascii_number(unsigned) {
        return true;
    }
    // Comma-grouped numeric literal like "1,250" or "12,345.67"
    is_comma_grouped_number(unsigned)
}

fn is_plain_ascii_number(unsigned: &str) -> bool {
    let mut digits = 0usize;
    let mut dots = 0usize;
    for b in unsigned.bytes() {
        if b.is_ascii_digit() {
            digits += 1;
        } else if b == b'.' {
            dots += 1;
            if dots > 1 {
                return false;
            }
        } else {
            return false;
        }
    }
    digits > 0 && !unsigned.ends_with('.') && !unsigned.starts_with('.')
}

fn is_comma_grouped_number(unsigned: &str) -> bool {
    let (int_part, frac_part) = match unsigned.split_once('.') {
        Some((i, f)) => {
            if f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            (i, Some(f))
        }
        None => (unsigned, None),
    };
    let _ = frac_part;
    let groups: Vec<&str> = int_part.split(',').collect();
    if groups.len() < 2 {
        return false;
    }
    if groups[0].is_empty() || groups[0].len() > 3 || !groups[0].bytes().all(|b| b.is_ascii_digit())
    {
        return false;
    }
    groups[1..]
        .iter()
        .all(|g| g.len() == 3 && g.bytes().all(|b| b.is_ascii_digit()))
}

/// Detects unresolved skeleton/template placeholder tokens in spreadsheet text cells.
pub fn find_unresolved_placeholder(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let (Some(open), Some(close)) = (trimmed.find("<<"), trimmed.find(">>"))
        && open + 2 < close
    {
        return Some("<<...>>");
    }
    if let (Some(open), Some(close)) = (trimmed.find("{{"), trimmed.find("}}"))
        && open + 2 < close
    {
        return Some("{{...}}");
    }
    let lower = trimmed.to_lowercase();
    for (needle_lower, label) in PLACEHOLDER_PATTERNS {
        if lower.contains(needle_lower) {
            return Some(label);
        }
    }
    None
}

// ============================================================================
// Workbook JSON / CSV Spec Parser
// ============================================================================

pub fn parse_workbook_spec_from_args(
    workspace: Option<&Path>,
    args: &Value,
) -> std::result::Result<WorkbookSpec, String> {
    let file_arg = args
        .get("spec_path")
        .or_else(|| args.get("csv_path"))
        .or_else(|| args.get("source"))
        .or_else(|| args.get("input"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let root_obj: Value = if let Some(spec_val) = args.get("spec").filter(|v| !v.is_null()) {
        match spec_val {
            Value::Object(_) => spec_val.clone(),
            Value::Array(_) => json!({ "sheets": spec_val }),
            Value::String(s) => {
                let cleaned = s.trim().strip_prefix('\u{feff}').unwrap_or(s.trim());
                serde_json::from_str::<Value>(cleaned)
                    .map_err(|e| format!("invalid JSON in `spec` string: {e}"))?
            }
            _ => {
                return Err("`spec` must be a JSON object (or JSON string)".to_string());
            }
        }
    } else if let Some(raw_path) = file_arg {
        let resolved = resolve_input_path(workspace, raw_path);
        if !resolved.is_file() {
            return Err(format!("spec/data file not found: `{}`", resolved.display()));
        }
        let raw_text = fs::read_to_string(&resolved)
            .map_err(|e| format!("failed to read `{}`: {e}", resolved.display()))?;
        let cleaned = raw_text.strip_prefix('\u{feff}').unwrap_or(&raw_text);
        let ext = resolved
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if matches!(ext.as_str(), "csv" | "tsv") {
            let delim = if ext == "tsv" { '\t' } else { ',' };
            let stem_name = args
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    resolved
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .map(|s| s.replace(['_', '-'], " "))
                })
                .unwrap_or_else(|| "Data".to_string());
            delimited_text_to_spec_json(cleaned, delim, &stem_name)?
        } else {
            let parsed: Value = serde_json::from_str(cleaned)
                .map_err(|e| format!("invalid JSON in `{}`: {e}", resolved.display()))?;
            if parsed.is_array() {
                json!({ "sheets": parsed })
            } else {
                parsed
            }
        }
    } else if args.get("sheets").is_some() {
        args.clone()
    } else {
        return Err(
            "provide `spec` (JSON workbook spec), `spec_path`/`csv_path` (path to .json/.csv/.tsv), or top-level `sheets` array"
                .to_string(),
        );
    };

    parse_workbook_spec_value(&root_obj, Some(args))
}

fn delimited_text_to_spec_json(
    content: &str,
    delimiter: char,
    sheet_title: &str,
) -> std::result::Result<Value, String> {
    let parsed_rows = parse_delimited_records(content, delimiter);
    let non_empty: Vec<Vec<String>> = parsed_rows
        .into_iter()
        .filter(|r| r.iter().any(|c| !c.trim().is_empty()))
        .collect();
    if non_empty.is_empty() {
        return Err("CSV/TSV input contains zero non-empty rows".to_string());
    }
    let headers = non_empty[0].clone();
    let mut data_rows: Vec<Vec<Value>> = Vec::with_capacity(non_empty.len().saturating_sub(1));
    for row in non_empty.iter().skip(1) {
        let mut out_row = Vec::with_capacity(headers.len().max(row.len()));
        for cell in row {
            out_row.push(infer_delimited_scalar(cell));
        }
        data_rows.push(out_row);
    }
    Ok(json!({
        "title": sheet_title,
        "sheets": [
            {
                "name": sanitize_sheet_name(sheet_title, 0),
                "headers": headers,
                "rows": data_rows,
                "freeze_rows": 1,
                "autofilter": true
            }
        ]
    }))
}

fn infer_delimited_scalar(raw: &str) -> Value {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Value::Null;
    }
    if trimmed.starts_with('=') {
        return Value::String(trimmed.to_string());
    }
    if trimmed.eq_ignore_ascii_case("true") {
        return Value::Bool(true);
    }
    if trimmed.eq_ignore_ascii_case("false") {
        return Value::Bool(false);
    }
    // Keep 4-digit years or leading-zero codes as strings
    let unsigned = trimmed
        .strip_prefix('-')
        .or_else(|| trimmed.strip_prefix('+'))
        .unwrap_or(trimmed);
    let is_leading_zero =
        unsigned.len() > 1 && unsigned.starts_with('0') && !unsigned.starts_with("0.");
    let is_year = trimmed.len() == 4
        && trimmed.bytes().all(|b| b.is_ascii_digit())
        && trimmed
            .parse::<u32>()
            .is_ok_and(|y| (1900..=2100).contains(&y));
    if !is_leading_zero
        && !is_year
        && is_plain_ascii_number(unsigned)
        && let Ok(num) = trimmed.parse::<f64>()
        && num.is_finite()
    {
        return json!(num);
    }
    Value::String(trimmed.to_string())
}

fn parse_delimited_records(input: &str, delimiter: char) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut cur_row = Vec::new();
    let mut cur_field = String::new();
    let mut in_quotes = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    cur_field.push('"');
                    chars.next();
                } else {
                    in_quotes = false;
                }
            } else {
                cur_field.push(ch);
            }
        } else if ch == '"' && cur_field.is_empty() {
            in_quotes = true;
        } else if ch == delimiter {
            cur_row.push(std::mem::take(&mut cur_field));
        } else if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            cur_row.push(std::mem::take(&mut cur_field));
            rows.push(std::mem::take(&mut cur_row));
        } else if ch == '\n' {
            cur_row.push(std::mem::take(&mut cur_field));
            rows.push(std::mem::take(&mut cur_row));
        } else {
            cur_field.push(ch);
        }
    }
    if !cur_field.is_empty() || !cur_row.is_empty() {
        cur_row.push(cur_field);
        rows.push(cur_row);
    }
    rows
}

pub fn parse_workbook_spec_value(
    spec_obj: &Value,
    top_overrides: Option<&Value>,
) -> std::result::Result<WorkbookSpec, String> {
    let get_field = |key: &str| -> Option<&Value> {
        top_overrides
            .and_then(|o| o.get(key))
            .filter(|v| !v.is_null())
            .or_else(|| spec_obj.get(key).filter(|v| !v.is_null()))
    };

    let title = get_field("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let author = get_field("author")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let font_name = get_field("font_name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Arial")
        .to_string();
    let font_size_pt = get_field("font_size_pt")
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite() && *v >= 6.0 && *v <= 36.0)
        .unwrap_or(10.0);
    let table_style = TableStylePreset::from_str_opt(
        get_field("table_style").and_then(|v| v.as_str()),
    )?;
    let auto_color_formulas = get_field("auto_color_formulas")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let color_code_inputs = get_field("color_code_inputs")
        .and_then(|v| v.as_bool())
        .unwrap_or(table_style == TableStylePreset::Financial);
    let allow_placeholders = get_field("allow_placeholders")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let allow_formula_errors = get_field("allow_formula_errors")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let raw_sheets = spec_obj
        .get("sheets")
        .or_else(|| top_overrides.and_then(|o| o.get("sheets")))
        .and_then(|v| v.as_array())
        .ok_or_else(|| "workbook `spec` is missing non-empty `sheets` array".to_string())?;
    if raw_sheets.is_empty() {
        return Err("workbook `sheets` array cannot be empty".to_string());
    }

    let mut used_names_lower = HashSet::new();
    let mut sheets = Vec::with_capacity(raw_sheets.len());
    for (idx, sh_val) in raw_sheets.iter().enumerate() {
        let sheet = parse_single_sheet_spec(
            sh_val,
            idx,
            &mut used_names_lower,
            allow_placeholders,
        )?;
        sheets.push(sheet);
    }

    Ok(WorkbookSpec {
        title,
        author,
        font_name,
        font_size_pt,
        table_style,
        auto_color_formulas,
        color_code_inputs,
        allow_placeholders,
        allow_formula_errors,
        sheets,
    })
}

fn sanitize_sheet_name(raw: &str, fallback_idx: usize) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|ch| match ch {
            ':' | '\\' | '/' | '?' | '*' | '[' | ']' => '-',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('\'').trim();
    let base = if trimmed.is_empty() {
        format!("Sheet{}", fallback_idx + 1)
    } else {
        trimmed.to_string()
    };
    truncate_utf16_units(&base, 31)
}

fn truncate_utf16_units(s: &str, max_units: usize) -> String {
    let mut units = 0usize;
    let mut out = String::new();
    for ch in s.chars() {
        let u = ch.len_utf16();
        if units + u > max_units {
            break;
        }
        units += u;
        out.push(ch);
    }
    out
}

fn deduplicate_sheet_name(raw: &str, idx: usize, used_lower: &mut HashSet<String>) -> String {
    let base = sanitize_sheet_name(raw, idx);
    if used_lower.insert(base.to_lowercase()) {
        return base;
    }
    for n in 2..1000 {
        let suffix = format!(" ({n})");
        let max_base = 31usize.saturating_sub(suffix.len());
        let candidate = format!("{}{suffix}", truncate_utf16_units(&base, max_base));
        if used_lower.insert(candidate.to_lowercase()) {
            return candidate;
        }
    }
    format!("Sheet{}", idx + 1)
}

fn parse_single_sheet_spec(
    sh_val: &Value,
    sheet_idx: usize,
    used_names_lower: &mut HashSet<String>,
    allow_placeholders: bool,
) -> std::result::Result<SheetSpec, String> {
    let Some(obj) = sh_val.as_object() else {
        return Err(format!("`sheets[{sheet_idx}]` must be a JSON object"));
    };

    let raw_name = obj
        .get("name")
        .or_else(|| obj.get("sheet_name"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let name = deduplicate_sheet_name(raw_name, sheet_idx, used_names_lower);

    let title = obj
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let subtitle = obj
        .get("subtitle")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if !allow_placeholders {
        for banner in [title.as_deref(), subtitle.as_deref()].into_iter().flatten() {
            if let Some(ph) = find_unresolved_placeholder(banner) {
                return Err(format!(
                    "Sheet `{name}` banner contains unresolved placeholder `{ph}` (`{banner}`)"
                ));
            }
        }
    }

    let mut columns = Vec::new();
    let mut has_header_row = false;
    if let Some(cols_arr) = obj.get("columns").and_then(|v| v.as_array()) {
        for (c_idx, col_val) in cols_arr.iter().enumerate() {
            if let Some(s) = col_val.as_str() {
                if !s.trim().is_empty() {
                    has_header_row = true;
                }
                columns.push(ColumnSpec {
                    header: s.trim().to_string(),
                    width: None,
                    number_format: None,
                    align: None,
                    role: None,
                });
            } else if let Some(c_obj) = col_val.as_object() {
                let header = c_obj
                    .get("header")
                    .or_else(|| c_obj.get("name"))
                    .or_else(|| c_obj.get("title"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string();
                if !header.is_empty() {
                    has_header_row = true;
                    if !allow_placeholders
                        && let Some(ph) = find_unresolved_placeholder(&header)
                    {
                        return Err(format!(
                            "Sheet `{name}` column {} header contains unresolved placeholder `{ph}`",
                            c_idx + 1
                        ));
                    }
                }
                let width = c_obj
                    .get("width")
                    .and_then(|v| v.as_f64())
                    .filter(|w| w.is_finite() && *w > 1.0);
                let number_format = c_obj
                    .get("number_format")
                    .or_else(|| c_obj.get("format"))
                    .or_else(|| c_obj.get("num_fmt"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                if let Some(ref nf) = number_format {
                    validate_number_format_code(nf, &format!("{name} column {}", c_idx + 1))?;
                }
                let align = HAlign::from_str_opt(c_obj.get("align").and_then(|v| v.as_str()))?;
                let role = CellRole::from_str_opt(c_obj.get("role").and_then(|v| v.as_str()))?;
                columns.push(ColumnSpec {
                    header,
                    width,
                    number_format,
                    align,
                    role,
                });
            } else {
                return Err(format!(
                    "Sheet `{name}` `columns[{c_idx}]` must be a string or object"
                ));
            }
        }
    } else if let Some(hdrs) = obj.get("headers").and_then(|v| v.as_array()) {
        for (c_idx, h) in hdrs.iter().enumerate() {
            let header = h
                .as_str()
                .map(str::trim)
                .ok_or_else(|| format!("Sheet `{name}` `headers[{c_idx}]` must be a string"))?
                .to_string();
            if !header.is_empty() {
                has_header_row = true;
                if !allow_placeholders
                    && let Some(ph) = find_unresolved_placeholder(&header)
                {
                    return Err(format!(
                        "Sheet `{name}` header `{header}` contains unresolved placeholder `{ph}`"
                    ));
                }
            }
            columns.push(ColumnSpec {
                header,
                width: None,
                number_format: None,
                align: None,
                role: None,
            });
        }
    }

    let raw_rows = obj
        .get("rows")
        .or_else(|| obj.get("data"))
        .and_then(|v| v.as_array())
        .ok_or_else(|| format!("Sheet `{name}` is missing `rows` array"))?;

    let mut rows = Vec::with_capacity(raw_rows.len());
    let mut non_empty_cells = if has_header_row {
        columns.iter().filter(|c| !c.header.is_empty()).count()
    } else {
        0
    };

    for (r_idx, row_val) in raw_rows.iter().enumerate() {
        let Some(row_arr) = row_val.as_array() else {
            return Err(format!(
                "Sheet `{name}` `rows[{r_idx}]` must be an array of cell values"
            ));
        };
        let mut parsed_row = Vec::with_capacity(row_arr.len());
        for (c_idx, cell_val) in row_arr.iter().enumerate() {
            let col_fmt = columns
                .get(c_idx)
                .and_then(|c| c.number_format.as_deref());
            let cell_loc = format!("{name}!{}{}", col_index_to_letters(c_idx), r_idx + 1);
            let cell = parse_cell_spec(cell_val, col_fmt, &cell_loc, allow_placeholders)?;
            if !matches!(cell.payload, CellPayload::Empty) {
                non_empty_cells += 1;
            }
            parsed_row.push(cell);
        }
        rows.push(parsed_row);
    }

    if non_empty_cells == 0 {
        return Err(format!(
            "Sheet `{name}` has zero populated cells; refusing to emit an empty worksheet"
        ));
    }

    let (freeze_rows, freeze_cols) = parse_freeze_panes(obj)?;
    let autofilter = obj
        .get("autofilter")
        .or_else(|| obj.get("auto_filter"))
        .and_then(|v| v.as_bool())
        .unwrap_or(has_header_row);
    let table_style = match obj.get("table_style").and_then(|v| v.as_str()) {
        Some(s) if !s.trim().is_empty() => Some(TableStylePreset::from_str_opt(Some(s))?),
        _ => None,
    };
    let zebra_stripes = obj
        .get("zebra_stripes")
        .or_else(|| obj.get("banded_rows"))
        .and_then(|v| v.as_bool());
    let show_gridlines = obj
        .get("show_gridlines")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let tab_color = match obj.get("tab_color").and_then(|v| v.as_str()) {
        Some(c) if !c.trim().is_empty() => Some(normalize_hex_rgb(c, "tab_color")?),
        _ => None,
    };

    let mut merges = Vec::new();
    if let Some(m_arr) = obj.get("merges").and_then(|v| v.as_array()) {
        for m in m_arr {
            if let Some(r) = m.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                validate_a1_range_ref(r, &name)?;
                merges.push(r.to_ascii_uppercase());
            }
        }
    }

    Ok(SheetSpec {
        name,
        title,
        subtitle,
        columns,
        has_header_row,
        rows,
        freeze_rows,
        freeze_cols,
        autofilter,
        table_style,
        zebra_stripes,
        show_gridlines,
        tab_color,
        merges,
    })
}

fn parse_freeze_panes(
    obj: &serde_json::Map<String, Value>,
) -> std::result::Result<(Option<usize>, usize), String> {
    if let Some(fp) = obj.get("freeze_panes") {
        if let Some(b) = fp.as_bool() {
            return Ok((if b { None } else { Some(0) }, 0));
        }
        if let Some(fp_obj) = fp.as_object() {
            let r = fp_obj
                .get("row")
                .or_else(|| fp_obj.get("rows"))
                .and_then(|v| v.as_u64())
                .map(|n| n as usize);
            let c = fp_obj
                .get("col")
                .or_else(|| fp_obj.get("cols"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            return Ok((r, c));
        }
    }
    let freeze_rows = obj
        .get("freeze_rows")
        .or_else(|| obj.get("freeze_row"))
        .and_then(|v| v.as_u64())
        .map(|n| n as usize);
    let freeze_cols = obj
        .get("freeze_cols")
        .or_else(|| obj.get("freeze_col"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as usize;
    Ok((freeze_rows, freeze_cols))
}

fn parse_cell_spec(
    val: &Value,
    col_number_format: Option<&str>,
    cell_loc: &str,
    allow_placeholders: bool,
) -> std::result::Result<RichCellSpec, String> {
    match val {
        Value::Null => Ok(RichCellSpec::empty()),
        Value::Bool(b) => Ok(RichCellSpec {
            payload: CellPayload::Bool(*b),
            ..RichCellSpec::empty()
        }),
        Value::Number(n) => {
            let f = n
                .as_f64()
                .filter(|v| v.is_finite())
                .ok_or_else(|| format!("non-finite number at `{cell_loc}`"))?;
            Ok(RichCellSpec {
                payload: CellPayload::Number(f),
                ..RichCellSpec::empty()
            })
        }
        Value::String(s) => {
            let payload = parse_string_payload(s, None, col_number_format, cell_loc, allow_placeholders)?;
            Ok(RichCellSpec {
                payload,
                ..RichCellSpec::empty()
            })
        }
        Value::Array(_) => Err(format!(
            "cell at `{cell_loc}` is a nested array; each cell must be a scalar (`string | number | boolean | null`) or a cell object `{{value?, formula?, ...}}`"
        )),
        Value::Object(map) => {
            let explicit_type = map
                .get("type")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase());
            let number_format = map
                .get("number_format")
                .or_else(|| map.get("format"))
                .or_else(|| map.get("num_fmt"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if let Some(ref nf) = number_format {
                validate_number_format_code(nf, cell_loc)?;
            }
            let effective_fmt = number_format.as_deref().or(col_number_format);
            let role = CellRole::from_str_opt(map.get("role").and_then(|v| v.as_str()))?;
            let bold = map.get("bold").and_then(|v| v.as_bool());
            let italic = map.get("italic").and_then(|v| v.as_bool());
            let font_color = match map
                .get("font_color")
                .or_else(|| map.get("color"))
                .and_then(|v| v.as_str())
            {
                Some(c) if !c.trim().is_empty() => Some(normalize_hex_rgb(c, cell_loc)?),
                _ => None,
            };
            let fill = match map
                .get("fill")
                .or_else(|| map.get("bg_color"))
                .and_then(|v| v.as_str())
            {
                Some(c) if !c.trim().is_empty() => Some(normalize_hex_rgb(c, cell_loc)?),
                _ => None,
            };
            let align = HAlign::from_str_opt(map.get("align").and_then(|v| v.as_str()))?;

            let payload = if let Some(raw_f) = map
                .get("formula")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let stripped = raw_f.strip_prefix('=').unwrap_or(raw_f).trim();
                let normalized = validate_and_normalize_formula(stripped, cell_loc)?;
                CellPayload::Formula(normalized)
            } else if let Some(inner_val) = map.get("value") {
                match inner_val {
                    Value::Null => CellPayload::Empty,
                    Value::Bool(b) => CellPayload::Bool(*b),
                    Value::Number(n) => {
                        let f = n
                            .as_f64()
                            .filter(|v| v.is_finite())
                            .ok_or_else(|| format!("non-finite number at `{cell_loc}`"))?;
                        if explicit_type.as_deref() == Some("text") {
                            CellPayload::Text(inner_val.to_string())
                        } else {
                            CellPayload::Number(f)
                        }
                    }
                    Value::String(s) => parse_string_payload(
                        s,
                        explicit_type.as_deref(),
                        effective_fmt,
                        cell_loc,
                        allow_placeholders,
                    )?,
                    Value::Array(_) | Value::Object(_) => {
                        return Err(format!(
                            "`value` inside cell object at `{cell_loc}` must be a scalar"
                        ));
                    }
                }
            } else {
                CellPayload::Empty
            };

            Ok(RichCellSpec {
                payload,
                number_format,
                role,
                bold,
                italic,
                font_color,
                fill,
                align,
            })
        }
    }
}

fn parse_string_payload(
    raw: &str,
    explicit_type: Option<&str>,
    effective_fmt: Option<&str>,
    cell_loc: &str,
    allow_placeholders: bool,
) -> std::result::Result<CellPayload, String> {
    if explicit_type == Some("text") {
        if !allow_placeholders
            && let Some(ph) = find_unresolved_placeholder(raw)
        {
            return Err(format!(
                "cell `{cell_loc}` contains unresolved placeholder `{ph}` (`{raw}`)"
            ));
        }
        return Ok(if raw.is_empty() {
            CellPayload::Empty
        } else {
            CellPayload::Text(raw.to_string())
        });
    }

    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(CellPayload::Empty);
    }

    if explicit_type == Some("formula") || trimmed.starts_with('=') {
        let stripped = trimmed.strip_prefix('=').unwrap_or(trimmed).trim();
        let normalized = validate_and_normalize_formula(stripped, cell_loc)?;
        return Ok(CellPayload::Formula(normalized));
    }

    if explicit_type == Some("bool") || explicit_type == Some("boolean") {
        return match trimmed.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Ok(CellPayload::Bool(true)),
            "false" | "0" | "no" => Ok(CellPayload::Bool(false)),
            _ => Err(format!("invalid boolean string `{trimmed}` at `{cell_loc}`")),
        };
    }

    if explicit_type == Some("number") {
        let cleaned = trimmed.replace(',', "");
        let num = cleaned
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(|| format!("invalid number string `{trimmed}` at `{cell_loc}`"))?;
        return Ok(CellPayload::Number(num));
    }

    if explicit_type == Some("date") {
        let (serial, default_fmt) = parse_date_serial(trimmed, true)
            .ok_or_else(|| format!("invalid date `{trimmed}` at `{cell_loc}` (expected YYYY-MM-DD or DD/MM/YYYY)"))?;
        return Ok(CellPayload::DateSerial(serial, default_fmt));
    }

    // Auto-detect strict ISO 8601 date / datetime strings ("YYYY-MM-DD" or "YYYY-MM-DD HH:MM")
    if let Some((serial, default_fmt)) = parse_date_serial(trimmed, false) {
        return Ok(CellPayload::DateSerial(serial, default_fmt));
    }

    // If column/cell explicitly declares a numeric number_format, coerce clean numeric strings to f64
    // so numbers are never stored as text in numeric columns!
    if effective_fmt.is_some_and(is_numeric_format_spec) && is_number_stored_as_text(trimmed) {
        let cleaned = trimmed.replace(',', "");
        if let Ok(num) = cleaned.parse::<f64>()
            && num.is_finite()
        {
            return Ok(CellPayload::Number(num));
        }
    }

    if !allow_placeholders
        && let Some(ph) = find_unresolved_placeholder(trimmed)
    {
        return Err(format!(
            "cell `{cell_loc}` contains unresolved placeholder `{ph}` (`{trimmed}`)"
        ));
    }

    Ok(CellPayload::Text(raw.to_string()))
}

fn is_numeric_format_spec(fmt: &str) -> bool {
    let lower = fmt.trim().to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "text" | "@" | "date" | "iso_date" | "date_vn" | "datetime"
    ) {
        return false;
    }
    matches!(
        lower.as_str(),
        "int"
            | "integer"
            | "number_int"
            | "float"
            | "decimal"
            | "number"
            | "currency"
            | "usd"
            | "currency2"
            | "usd2"
            | "vnd"
            | "percent"
            | "percentage"
            | "percent2"
            | "percent0"
            | "multiple"
    ) || lower.contains('0')
        || lower.contains('#')
}

fn parse_date_serial(s: &str, allow_dmy_slash: bool) -> Option<(f64, &'static str)> {
    // 1. Strict ISO date: YYYY-MM-DD
    if s.len() == 10 && s.as_bytes().get(4) == Some(&b'-') && s.as_bytes().get(7) == Some(&b'-') {
        let y = s[0..4].parse::<i32>().ok()?;
        let m = s[5..7].parse::<u32>().ok()?;
        let d = s[8..10].parse::<u32>().ok()?;
        if (1900..=9999).contains(&y) {
            let date = NaiveDate::from_ymd_opt(y, m, d)?;
            return Some((naive_date_to_excel_serial(date)?, "yyyy-mm-dd"));
        }
    }
    // 2. ISO datetime: YYYY-MM-DD[T ]HH:MM(:SS)?
    if s.len() >= 16
        && s.as_bytes().get(4) == Some(&b'-')
        && s.as_bytes().get(7) == Some(&b'-')
        && matches!(s.as_bytes().get(10), Some(b'T' | b' '))
    {
        let y = s[0..4].parse::<i32>().ok()?;
        let m = s[5..7].parse::<u32>().ok()?;
        let d = s[8..10].parse::<u32>().ok()?;
        if (1900..=9999).contains(&y) {
            let date = NaiveDate::from_ymd_opt(y, m, d)?;
            let time_part = s[11..].trim_end_matches('Z');
            let parts: Vec<&str> = time_part.split(':').collect();
            if parts.len() >= 2 && parts.len() <= 3 {
                let hh = parts[0].parse::<u32>().ok()?;
                let mm = parts[1].parse::<u32>().ok()?;
                let ss = if parts.len() == 3 {
                    parts[2].split('.').next()?.parse::<u32>().ok()?
                } else {
                    0
                };
                if hh < 24 && mm < 60 && ss < 60 {
                    let base = naive_date_to_excel_serial(date)?;
                    let frac = (hh as f64 * 3600.0 + mm as f64 * 60.0 + ss as f64) / 86_400.0;
                    return Some((base + frac, "yyyy-mm-dd hh:mm"));
                }
            }
        }
    }
    // 3. Explicit DD/MM/YYYY when type="date"
    if allow_dmy_slash {
        let parts: Vec<&str> = s.split('/').collect();
        if parts.len() == 3 {
            let d = parts[0].parse::<u32>().ok()?;
            let m = parts[1].parse::<u32>().ok()?;
            let y = parts[2].parse::<i32>().ok()?;
            if (1900..=9999).contains(&y) {
                let date = NaiveDate::from_ymd_opt(y, m, d)?;
                return Some((naive_date_to_excel_serial(date)?, "dd/mm/yyyy"));
            }
        }
    }
    None
}

pub fn naive_date_to_excel_serial(date: NaiveDate) -> Option<f64> {
    let march_1_1900 = NaiveDate::from_ymd_opt(1900, 3, 1)?;
    if date >= march_1_1900 {
        let epoch = NaiveDate::from_ymd_opt(1899, 12, 30)?;
        Some((date - epoch).num_days() as f64)
    } else {
        let jan_1_1900 = NaiveDate::from_ymd_opt(1900, 1, 1)?;
        if date < jan_1_1900 {
            return None;
        }
        let epoch_1899_12_31 = NaiveDate::from_ymd_opt(1899, 12, 31)?;
        Some((date - epoch_1899_12_31).num_days() as f64)
    }
}

fn validate_number_format_code(code: &str, loc: &str) -> std::result::Result<(), String> {
    let mut in_quotes = false;
    let mut escaped = false;
    for ch in code.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && !in_quotes {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
        }
    }
    if in_quotes {
        return Err(format!(
            "unclosed double quote in `number_format` `{code}` at `{loc}`"
        ));
    }
    Ok(())
}

fn normalize_hex_rgb(raw: &str, loc: &str) -> std::result::Result<String, String> {
    let hex = raw.trim().trim_start_matches('#');
    if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(format!("FF{}", hex.to_ascii_uppercase()))
    } else if hex.len() == 8 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(hex.to_ascii_uppercase())
    } else {
        Err(format!(
            "invalid hex color `{raw}` at `{loc}` (expected `#RRGGBB` or `AARRGGBB`)"
        ))
    }
}

fn validate_a1_range_ref(range: &str, sheet_name: &str) -> std::result::Result<(), String> {
    let parts: Vec<&str> = range.split(':').collect();
    if parts.len() != 2 {
        return Err(format!(
            "Sheet `{sheet_name}` merge range `{range}` must have `START:END` A1 format (e.g. `A1:D1`)"
        ));
    }
    let (c1, r1) = parse_a1_coord(parts[0]).ok_or_else(|| {
        format!("Sheet `{sheet_name}` merge range `{range}` has invalid start cell")
    })?;
    let (c2, r2) = parse_a1_coord(parts[1]).ok_or_else(|| {
        format!("Sheet `{sheet_name}` merge range `{range}` has invalid end cell")
    })?;
    if c1 > c2 || r1 > r2 || (c1 == c2 && r1 == r2) {
        return Err(format!(
            "Sheet `{sheet_name}` merge range `{range}` is inverted or single-cell"
        ));
    }
    Ok(())
}

fn validate_formula_text(formula_no_eq: &str, loc: &str) -> std::result::Result<(), String> {
    let trimmed = formula_no_eq.trim();
    if trimmed.is_empty() {
        return Err(format!(
            "empty formula `=` at `{loc}` (pass `parse: false` or `type: \"text\"` for literal `=`)"
        ));
    }

    let mut in_str = false;
    let mut in_sheet_quote = false;
    let mut paren_depth: i32 = 0;
    let mut chars = trimmed.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_str {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                } else {
                    in_str = false;
                }
            }
            continue;
        }
        if in_sheet_quote {
            if ch == '\'' {
                if chars.peek() == Some(&'\'') {
                    chars.next();
                } else {
                    in_sheet_quote = false;
                }
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '\'' => in_sheet_quote = true,
            '(' => paren_depth += 1,
            ')' => {
                paren_depth -= 1;
                if paren_depth < 0 {
                    return Err(format!(
                        "unbalanced closing `)` in formula `={trimmed}` at `{loc}`"
                    ));
                }
            }
            '–' | '—' | '‘' | '’' | '“' | '”' => {
                return Err(format!(
                    "formula `={trimmed}` at `{loc}` contains Unicode punctuation (`{ch}`) outside quotes; use ASCII `-` / `\"` / `'` in formulas, or store descriptive text without a leading `=`"
                ));
            }
            _ => {}
        }
    }

    if in_str {
        return Err(format!(
            "unclosed string quote `\"` in formula `={trimmed}` at `{loc}`"
        ));
    }
    if in_sheet_quote {
        return Err(format!(
            "unclosed sheet single-quote `'` in formula `={trimmed}` at `{loc}`"
        ));
    }
    if paren_depth != 0 {
        return Err(format!(
            "unbalanced parentheses in formula `={trimmed}` at `{loc}`"
        ));
    }

    // Check banned dynamic-array spill functions outside string/sheet quotes
    if let Some(banned) = find_called_functions(trimmed, BANNED_SPILL_FUNCTIONS)
        .into_iter()
        .next()
    {
        return Err(format!(
            "unportable dynamic-array function `{banned}` in formula `={trimmed}` at `{loc}`; use portable Excel 2007+ functions (`INDEX`/`MATCH`, `SUMIFS`, `COUNTIFS`, `IFERROR`) or pre-sort/filter rows in the spec"
        ));
    }

    Ok(())
}

fn validate_and_normalize_formula(
    formula_no_eq: &str,
    loc: &str,
) -> std::result::Result<String, String> {
    validate_formula_text(formula_no_eq, loc)?;
    Ok(prefix_post_2007_xlfn(formula_no_eq.trim()))
}

fn find_called_functions<'a>(formula: &str, targets: &[&'a str]) -> Vec<&'a str> {
    let stripped = strip_quoted_spans(formula);
    let upper = stripped.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    let mut found = Vec::new();
    for &func in targets {
        let needle = func.as_bytes();
        let mut pos = 0usize;
        while let Some(rel) = upper[pos..].find(func) {
            let idx = pos + rel;
            let after = idx + needle.len();
            let before_ok = idx == 0
                || (!bytes[idx - 1].is_ascii_alphanumeric()
                    && bytes[idx - 1] != b'_'
                    && bytes[idx - 1] != b'.');
            let mut k = after;
            while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                k += 1;
            }
            if before_ok && k < bytes.len() && bytes[k] == b'(' {
                found.push(func);
                break;
            }
            pos = after;
        }
    }
    found
}

fn strip_quoted_spans(formula: &str) -> String {
    let mut out = String::with_capacity(formula.len());
    let mut in_str = false;
    let mut in_sheet = false;
    let mut chars = formula.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_str {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                } else {
                    in_str = false;
                }
            }
            out.push(' ');
        } else if in_sheet {
            if ch == '\'' {
                if chars.peek() == Some(&'\'') {
                    chars.next();
                } else {
                    in_sheet = false;
                }
            }
            out.push(' ');
        } else if ch == '"' {
            in_str = true;
            out.push(' ');
        } else if ch == '\'' {
            in_sheet = true;
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

/// Prefixes bare post-2007 Excel functions (`IFS`, `MAXIFS`, `MINIFS`, `TEXTJOIN`, `CONCAT`, `SWITCH`)
/// with `_xlfn.` outside string/sheet quotes so Excel never displays `#NAME?`.
fn prefix_post_2007_xlfn(formula: &str) -> String {
    let mut out = String::with_capacity(formula.len() + 16);
    let mut chars = formula.char_indices().peekable();
    let mut in_str = false;
    let mut in_sheet = false;

    while let Some((idx, ch)) = chars.next() {
        if in_str {
            out.push(ch);
            if ch == '"'
                && let Some(&(_, '"')) = chars.peek()
            {
                out.push('"');
                chars.next();
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        if in_sheet {
            out.push(ch);
            if ch == '\''
                && let Some(&(_, '\'')) = chars.peek()
            {
                out.push('\'');
                chars.next();
            } else if ch == '\'' {
                in_sheet = false;
            }
            continue;
        }
        if ch == '"' {
            in_str = true;
            out.push(ch);
            continue;
        }
        if ch == '\'' {
            in_sheet = true;
            out.push(ch);
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = idx;
            let mut end = idx + ch.len_utf8();
            while let Some(&(next_idx, next_ch)) = chars.peek() {
                if next_ch.is_ascii_alphanumeric() || next_ch == '_' || next_ch == '.' {
                    end = next_idx + next_ch.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            let ident = &formula[start..end];
            let rest = formula[end..].trim_start();
            let is_call = rest.starts_with('(');
            let upper = ident.to_ascii_uppercase();
            if is_call && POST_2007_XLFN_FUNCTIONS.contains(&upper.as_str()) {
                out.push_str("_xlfn.");
                out.push_str(&upper);
            } else {
                out.push_str(ident);
            }
            continue;
        }
        out.push(ch);
    }
    out
}

fn formula_references_another_sheet(formula: &str, current_sheet: &str) -> bool {
    let mut chars = formula.char_indices().peekable();
    let mut in_str = false;
    while let Some((idx, ch)) = chars.next() {
        if in_str {
            if ch == '"' {
                if let Some(&(_, '"')) = chars.peek() {
                    chars.next();
                } else {
                    in_str = false;
                }
            }
            continue;
        }
        if ch == '"' {
            in_str = true;
            continue;
        }
        if ch == '\'' {
            let mut sheet_name = String::new();
            while let Some((_, c2)) = chars.next() {
                if c2 == '\'' {
                    if let Some(&(_, '\'')) = chars.peek() {
                        sheet_name.push('\'');
                        chars.next();
                    } else {
                        break;
                    }
                } else {
                    sheet_name.push(c2);
                }
            }
            if let Some(&(_, '!')) = chars.peek() {
                chars.next();
                if !sheet_name.eq_ignore_ascii_case(current_sheet)
                    && sheet_name.to_lowercase() != current_sheet.to_lowercase()
                {
                    return true;
                }
            }
            continue;
        }
        if ch.is_alphabetic() || ch == '_' {
            let start = idx;
            let mut end = idx + ch.len_utf8();
            while let Some(&(ni, nc)) = chars.peek() {
                if nc.is_alphanumeric() || nc == '_' || nc == '.' {
                    end = ni + nc.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            if let Some(&(_, '!')) = chars.peek() {
                chars.next();
                let sheet_name = &formula[start..end];
                if sheet_name.to_lowercase() != current_sheet.to_lowercase() {
                    return true;
                }
            }
        }
    }
    false
}

// ============================================================================
// Coordinate & Style Helpers
// ============================================================================

pub fn col_index_to_letters(mut col_zero_based: usize) -> String {
    let mut chars = Vec::new();
    loop {
        let rem = (col_zero_based % 26) as u8;
        chars.push((b'A' + rem) as char);
        if col_zero_based < 26 {
            break;
        }
        col_zero_based = col_zero_based / 26 - 1;
    }
    chars.into_iter().rev().collect()
}

pub fn parse_a1_coord(raw: &str) -> Option<(usize, usize)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut col: usize = 0;
    let mut has_col = false;
    let mut row_str = "";
    let mut chars = trimmed.char_indices().peekable();

    if let Some(&(_, '$')) = chars.peek() {
        chars.next();
    }
    while let Some(&(idx, ch)) = chars.peek() {
        if ch.is_ascii_alphabetic() {
            has_col = true;
            col = col
                .checked_mul(26)?
                .checked_add((ch.to_ascii_uppercase() as u8 - b'A') as usize + 1)?;
            chars.next();
        } else {
            row_str = &trimmed[idx..];
            break;
        }
    }
    if !has_col || col == 0 || row_str.is_empty() {
        return None;
    }
    let row_digits = row_str.strip_prefix('$').unwrap_or(row_str);
    if row_digits.is_empty() || !row_digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let row_1based = row_digits.parse::<usize>().ok()?;
    if row_1based == 0 {
        return None;
    }
    Some((col - 1, row_1based - 1))
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FontDef {
    name: String,
    size_tenths_pt: u32,
    bold: bool,
    italic: bool,
    color_argb: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum BorderPreset {
    None,
    GridThin(&'static str),
    HeaderBox(&'static str),
    MinimalHeader(&'static str),
    AccountingTotal(&'static str),
    BannerBottom(&'static str),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct XfKey {
    num_fmt_id: u32,
    font_id: usize,
    fill_id: usize,
    border_id: usize,
    h_align: Option<&'static str>,
    wrap_text: bool,
}

struct StyleRegistry {
    custom_num_fmts: Vec<(u32, String)>,
    num_fmt_by_code: HashMap<String, u32>,
    next_num_fmt_id: u32,
    fonts: Vec<FontDef>,
    font_map: HashMap<FontDef, usize>,
    fills: Vec<Option<String>>, // index 0 = None, index 1 = gray125, 2+ = Some(ARGB)
    fill_map: HashMap<String, usize>,
    borders: Vec<BorderPreset>,
    border_map: HashMap<BorderPreset, usize>,
    xfs: Vec<XfKey>,
    xf_map: HashMap<XfKey, usize>,
}

impl StyleRegistry {
    fn new(base_font_name: &str, base_size_pt: f64) -> Self {
        let base_font = FontDef {
            name: base_font_name.to_string(),
            size_tenths_pt: (base_size_pt * 10.0).round() as u32,
            bold: false,
            italic: false,
            color_argb: "FF000000".to_string(),
        };
        let mut font_map = HashMap::new();
        font_map.insert(base_font.clone(), 0);

        let mut border_map = HashMap::new();
        border_map.insert(BorderPreset::None, 0);

        let default_xf = XfKey {
            num_fmt_id: 0,
            font_id: 0,
            fill_id: 0,
            border_id: 0,
            h_align: None,
            wrap_text: false,
        };
        let mut xf_map = HashMap::new();
        xf_map.insert(default_xf.clone(), 0);

        Self {
            custom_num_fmts: Vec::new(),
            num_fmt_by_code: HashMap::new(),
            next_num_fmt_id: 164,
            fonts: vec![base_font],
            font_map,
            fills: vec![None, None],
            fill_map: HashMap::new(),
            borders: vec![BorderPreset::None],
            border_map,
            xfs: vec![default_xf],
            xf_map,
        }
    }

    fn resolve_num_fmt(&mut self, spec: Option<&str>) -> u32 {
        let Some(raw) = spec.map(str::trim).filter(|s| !s.is_empty()) else {
            return 0;
        };
        let lower = raw.to_ascii_lowercase();
        match lower.as_str() {
            "general" => return 0,
            "0" => return 1,
            "0.00" => return 2,
            "#,##0" => return 3,
            "#,##0.00" => return 4,
            "0%" | "percent0" => return 9,
            "0.00%" | "percent2" => return 10,
            "text" | "@" => return 49,
            _ => {}
        }
        let canonical = match lower.as_str() {
            "int" | "integer" | "number_int" => "#,##0;(#,##0);\"-\"",
            "float" | "decimal" | "number" => "#,##0.00;(#,##0.00);\"-\"",
            "currency" | "usd" => "$#,##0;($#,##0);\"-\"",
            "currency2" | "usd2" => "$#,##0.00;($#,##0.00);\"-\"",
            "vnd" => "#,##0\" ₫\";(#,##0\" ₫\");\"-\"",
            "percent" | "percentage" => "0.0%",
            "multiple" => "0.0\"x\"",
            "date" | "iso_date" => "yyyy-mm-dd",
            "date_vn" => "dd/mm/yyyy",
            "datetime" => "yyyy-mm-dd hh:mm",
            _ => raw,
        };
        if let Some(&id) = self.num_fmt_by_code.get(canonical) {
            return id;
        }
        let id = self.next_num_fmt_id;
        self.next_num_fmt_id += 1;
        self.custom_num_fmts.push((id, canonical.to_string()));
        self.num_fmt_by_code.insert(canonical.to_string(), id);
        id
    }

    fn intern_font(&mut self, font: FontDef) -> usize {
        if let Some(&idx) = self.font_map.get(&font) {
            return idx;
        }
        let idx = self.fonts.len();
        self.fonts.push(font.clone());
        self.font_map.insert(font, idx);
        idx
    }

    fn intern_fill(&mut self, argb_opt: Option<&str>) -> usize {
        let Some(raw) = argb_opt.map(str::trim).filter(|s| !s.is_empty()) else {
            return 0;
        };
        let norm = if raw.len() == 6 {
            format!("FF{}", raw.to_ascii_uppercase())
        } else {
            raw.to_ascii_uppercase()
        };
        if let Some(&idx) = self.fill_map.get(&norm) {
            return idx;
        }
        let idx = self.fills.len();
        self.fills.push(Some(norm.clone()));
        self.fill_map.insert(norm, idx);
        idx
    }

    fn intern_border(&mut self, preset: BorderPreset) -> usize {
        if let Some(&idx) = self.border_map.get(&preset) {
            return idx;
        }
        let idx = self.borders.len();
        self.borders.push(preset.clone());
        self.border_map.insert(preset, idx);
        idx
    }

    fn intern_xf(&mut self, key: XfKey) -> usize {
        if let Some(&idx) = self.xf_map.get(&key) {
            return idx;
        }
        let idx = self.xfs.len();
        self.xfs.push(key.clone());
        self.xf_map.insert(key, idx);
        idx
    }

    fn to_styles_xml(&self) -> String {
        let mut xml = String::with_capacity(4096);
        xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>");
        xml.push_str("<styleSheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">");

        if !self.custom_num_fmts.is_empty() {
            xml.push_str(&format!("<numFmts count=\"{}\">", self.custom_num_fmts.len()));
            for (id, code) in &self.custom_num_fmts {
                xml.push_str(&format!(
                    "<numFmt numFmtId=\"{id}\" formatCode=\"{}\"/>",
                    escape_xml_attr(code)
                ));
            }
            xml.push_str("</numFmts>");
        }

        xml.push_str(&format!("<fonts count=\"{}\">", self.fonts.len()));
        for f in &self.fonts {
            let sz = format_clean_f64(f.size_tenths_pt as f64 / 10.0);
            xml.push_str("<font>");
            if f.bold {
                xml.push_str("<b/>");
            }
            if f.italic {
                xml.push_str("<i/>");
            }
            xml.push_str(&format!(
                "<sz val=\"{sz}\"/><color rgb=\"{}\"/><name val=\"{}\"/><family val=\"2\"/>",
                f.color_argb,
                escape_xml_attr(&f.name)
            ));
            xml.push_str("</font>");
        }
        xml.push_str("</fonts>");

        xml.push_str(&format!("<fills count=\"{}\">", self.fills.len()));
        xml.push_str("<fill><patternFill patternType=\"none\"/></fill>");
        xml.push_str("<fill><patternFill patternType=\"gray125\"/></fill>");
        for fill_argb in self.fills.iter().skip(2).flatten() {
            xml.push_str(&format!(
                "<fill><patternFill patternType=\"solid\"><fgColor rgb=\"{fill_argb}\"/><bgColor indexed=\"64\"/></patternFill></fill>"
            ));
        }
        xml.push_str("</fills>");

        xml.push_str(&format!("<borders count=\"{}\">", self.borders.len()));
        for b in &self.borders {
            match b {
                BorderPreset::None => {
                    xml.push_str("<border><left/><right/><top/><bottom/><diagonal/></border>");
                }
                BorderPreset::GridThin(c) => {
                    xml.push_str(&format!(
                        "<border><left style=\"thin\"><color rgb=\"FF{c}\"/></left><right style=\"thin\"><color rgb=\"FF{c}\"/></right><top style=\"thin\"><color rgb=\"FF{c}\"/></top><bottom style=\"thin\"><color rgb=\"FF{c}\"/></bottom><diagonal/></border>"
                    ));
                }
                BorderPreset::HeaderBox(c) => {
                    xml.push_str(&format!(
                        "<border><left style=\"thin\"><color rgb=\"FF{c}\"/></left><right style=\"thin\"><color rgb=\"FF{c}\"/></right><top style=\"medium\"><color rgb=\"FF{c}\"/></top><bottom style=\"medium\"><color rgb=\"FF{c}\"/></bottom><diagonal/></border>"
                    ));
                }
                BorderPreset::MinimalHeader(c) => {
                    xml.push_str(&format!(
                        "<border><left/><right/><top style=\"thin\"><color rgb=\"FF{c}\"/></top><bottom style=\"medium\"><color rgb=\"FF{c}\"/></bottom><diagonal/></border>"
                    ));
                }
                BorderPreset::AccountingTotal(c) => {
                    xml.push_str(&format!(
                        "<border><left/><right/><top style=\"thin\"><color rgb=\"FF{c}\"/></top><bottom style=\"double\"><color rgb=\"FF{c}\"/></bottom><diagonal/></border>"
                    ));
                }
                BorderPreset::BannerBottom(c) => {
                    xml.push_str(&format!(
                        "<border><left/><right/><top/><bottom style=\"medium\"><color rgb=\"FF{c}\"/></bottom><diagonal/></border>"
                    ));
                }
            }
        }
        xml.push_str("</borders>");

        xml.push_str("<cellStyleXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/></cellStyleXfs>");

        xml.push_str(&format!("<cellXfs count=\"{}\">", self.xfs.len()));
        for (idx, xf) in self.xfs.iter().enumerate() {
            if idx == 0 {
                xml.push_str("<xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\"/>");
                continue;
            }
            let apply_nf = if xf.num_fmt_id != 0 { " applyNumberFormat=\"1\"" } else { "" };
            let apply_font = if xf.font_id != 0 { " applyFont=\"1\"" } else { "" };
            let apply_fill = if xf.fill_id != 0 { " applyFill=\"1\"" } else { "" };
            let apply_border = if xf.border_id != 0 { " applyBorder=\"1\"" } else { "" };
            let has_align = xf.h_align.is_some() || xf.wrap_text;
            let apply_align = if has_align { " applyAlignment=\"1\"" } else { "" };
            xml.push_str(&format!(
                "<xf numFmtId=\"{}\" fontId=\"{}\" fillId=\"{}\" borderId=\"{}\" xfId=\"0\"{apply_nf}{apply_font}{apply_fill}{apply_border}{apply_align}>",
                xf.num_fmt_id, xf.font_id, xf.fill_id, xf.border_id
            ));
            xml.push_str("<alignment vertical=\"center\"");
            if let Some(h) = xf.h_align {
                xml.push_str(&format!(" horizontal=\"{h}\""));
            }
            if xf.wrap_text {
                xml.push_str(" wrapText=\"1\"");
            }
            xml.push_str("/></xf>");
        }
        xml.push_str("</cellXfs>");
        xml.push_str("<cellStyles count=\"1\"><cellStyle name=\"Normal\" xfId=\"0\" builtinId=\"0\"/></cellStyles>");
        xml.push_str("<dxfs count=\"0\"/>");
        xml.push_str("</styleSheet>");
        xml
    }
}

struct SharedStrings {
    strings: Vec<String>,
    index_map: HashMap<String, usize>,
    total_refs: usize,
}

impl SharedStrings {
    fn new() -> Self {
        Self {
            strings: Vec::new(),
            index_map: HashMap::new(),
            total_refs: 0,
        }
    }

    fn intern(&mut self, raw: &str) -> usize {
        let sanitized = sanitize_xml_chars(raw);
        self.total_refs += 1;
        if let Some(&idx) = self.index_map.get(&sanitized) {
            return idx;
        }
        let idx = self.strings.len();
        self.strings.push(sanitized.clone());
        self.index_map.insert(sanitized, idx);
        idx
    }

    fn to_xml(&self) -> String {
        let mut xml = String::with_capacity(self.strings.len() * 48 + 160);
        xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>");
        xml.push_str(&format!(
            "<sst xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" count=\"{}\" uniqueCount=\"{}\">",
            self.total_refs,
            self.strings.len()
        ));
        for s in &self.strings {
            let needs_preserve = s.starts_with(char::is_whitespace)
                || s.ends_with(char::is_whitespace)
                || s.contains('\n')
                || s.contains('\t');
            if needs_preserve {
                xml.push_str(&format!(
                    "<si><t xml:space=\"preserve\">{}</t></si>",
                    escape_xml_text(s)
                ));
            } else {
                xml.push_str(&format!("<si><t>{}</t></si>", escape_xml_text(s)));
            }
        }
        xml.push_str("</sst>");
        xml
    }
}

// ============================================================================
// Workbook Layout & Deterministic Formula Evaluator
// ============================================================================

#[derive(Debug, Clone)]
struct PositionedSheet {
    name: String,
    spec_idx: usize,
    banner_rows: usize,
    header_row_idx: Option<usize>, // 0-based worksheet row index
    data_start_row_idx: usize,     // 0-based worksheet row index
    total_rows: usize,
    total_cols: usize,
    grid: BTreeMap<(usize, usize), GridCell>, // (0-based row, 0-based col)
    auto_merges: Vec<String>,
}

#[derive(Debug, Clone)]
struct GridCell {
    payload: CellPayload,
    xf_id: usize,
    display_len_hint: usize,
}

#[derive(Debug, Clone, PartialEq)]
enum EvalVal {
    Empty,
    Number(f64),
    Text(String),
    Bool(bool),
    Error(&'static str),
}

impl EvalVal {
    fn as_number_coerced(&self) -> std::result::Result<f64, &'static str> {
        match self {
            Self::Empty => Ok(0.0),
            Self::Number(n) => Ok(*n),
            Self::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
            Self::Text(s) => {
                let t = s.trim();
                if t.is_empty() {
                    Ok(0.0)
                } else {
                    t.parse::<f64>().ok().filter(|v| v.is_finite()).ok_or("#VALUE!")
                }
            }
            Self::Error(e) => Err(e),
        }
    }

    fn as_bool_coerced(&self) -> std::result::Result<bool, &'static str> {
        match self {
            Self::Bool(b) => Ok(*b),
            Self::Number(n) => Ok(*n != 0.0),
            Self::Empty => Ok(false),
            Self::Text(s) => match s.trim().to_ascii_lowercase().as_str() {
                "true" => Ok(true),
                "false" => Ok(false),
                _ => Err("#VALUE!"),
            },
            Self::Error(e) => Err(e),
        }
    }

    fn as_string_coerced(&self) -> std::result::Result<String, &'static str> {
        match self {
            Self::Empty => Ok(String::new()),
            Self::Number(n) => Ok(format_clean_f64(*n)),
            Self::Text(s) => Ok(s.clone()),
            Self::Bool(b) => Ok(if *b { "TRUE".to_string() } else { "FALSE".to_string() }),
            Self::Error(e) => Err(e),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CacheState {
    Visiting,
}

struct WorkbookEvalEngine<'a> {
    sheets: &'a [PositionedSheet],
    sheet_index_by_lower: HashMap<String, usize>,
    memo: HashMap<(usize, usize, usize), EvalVal>,
    visiting: HashMap<(usize, usize, usize), CacheState>,
}

impl<'a> WorkbookEvalEngine<'a> {
    fn new(sheets: &'a [PositionedSheet]) -> Self {
        let mut sheet_index_by_lower = HashMap::new();
        for (idx, sh) in sheets.iter().enumerate() {
            sheet_index_by_lower.insert(sh.name.to_lowercase(), idx);
        }
        Self {
            sheets,
            sheet_index_by_lower,
            memo: HashMap::new(),
            visiting: HashMap::new(),
        }
    }

    fn eval_cell(&mut self, sheet_idx: usize, row: usize, col: usize) -> EvalVal {
        let key = (sheet_idx, row, col);
        if let Some(cached) = self.memo.get(&key) {
            return cached.clone();
        }
        if self.visiting.contains_key(&key) {
            return EvalVal::Error("#REF!");
        }
        let Some(sheet) = self.sheets.get(sheet_idx) else {
            return EvalVal::Error("#REF!");
        };
        let Some(cell) = sheet.grid.get(&(row, col)) else {
            return EvalVal::Empty;
        };
        let val = match &cell.payload {
            CellPayload::Empty => EvalVal::Empty,
            CellPayload::Number(n) | CellPayload::DateSerial(n, _) => EvalVal::Number(*n),
            CellPayload::Text(s) => EvalVal::Text(s.clone()),
            CellPayload::Bool(b) => EvalVal::Bool(*b),
            CellPayload::Formula(expr) => {
                self.visiting.insert(key, CacheState::Visiting);
                let computed = self.eval_formula_str(sheet_idx, row, col, expr);
                self.visiting.remove(&key);
                computed
            }
        };
        self.memo.insert(key, val.clone());
        val
    }

    fn eval_formula_str(
        &mut self,
        sheet_idx: usize,
        cur_row: usize,
        cur_col: usize,
        expr: &str,
    ) -> EvalVal {
        let tokens = match tokenize_formula(expr) {
            Ok(t) => t,
            Err(code) => return EvalVal::Error(code),
        };
        let mut parser = FormulaParser {
            tokens: &tokens,
            pos: 0,
            engine: self,
            cur_sheet: sheet_idx,
            cur_row,
            cur_col,
        };
        match parser.parse_expr() {
            Ok( node_val ) => {
                if parser.pos < parser.tokens.len() {
                    EvalVal::Error("#VALUE!")
                } else {
                    parser.node_to_scalar(node_val)
                }
            }
            Err(code) => EvalVal::Error(code),
        }
    }

    fn resolve_sheet(&self, raw_sheet: Option<&str>, default_sheet: usize) -> Option<usize> {
        match raw_sheet {
            None => Some(default_sheet),
            Some(name) => self.sheet_index_by_lower.get(&name.to_lowercase()).copied(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum FToken {
    Num(f64),
    Str(String),
    Bool(bool),
    Ident(String),
    QuotedSheet(String),
    Bang,
    Colon,
    Comma,
    LParen,
    RParen,
    Plus,
    Minus,
    Star,
    Slash,
    Caret,
    Percent,
    Amp,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

fn tokenize_formula(expr: &str) -> std::result::Result<Vec<FToken>, &'static str> {
    let mut out = Vec::new();
    let mut chars = expr.char_indices().peekable();

    while let Some((idx, ch)) = chars.next() {
        if ch.is_whitespace() {
            continue;
        }
        match ch {
            '+' => out.push(FToken::Plus),
            '-' => out.push(FToken::Minus),
            '*' => out.push(FToken::Star),
            '/' => out.push(FToken::Slash),
            '^' => out.push(FToken::Caret),
            '%' => out.push(FToken::Percent),
            '&' => out.push(FToken::Amp),
            '!' => out.push(FToken::Bang),
            ':' => out.push(FToken::Colon),
            ',' | ';' => out.push(FToken::Comma),
            '(' => out.push(FToken::LParen),
            ')' => out.push(FToken::RParen),
            '=' => out.push(FToken::Eq),
            '<' => {
                if let Some(&(_, '=')) = chars.peek() {
                    chars.next();
                    out.push(FToken::Le);
                } else if let Some(&(_, '>')) = chars.peek() {
                    chars.next();
                    out.push(FToken::Ne);
                } else {
                    out.push(FToken::Lt);
                }
            }
            '>' => {
                if let Some(&(_, '=')) = chars.peek() {
                    chars.next();
                    out.push(FToken::Ge);
                } else {
                    out.push(FToken::Gt);
                }
            }
            '"' => {
                let mut s = String::new();
                let mut closed = false;
                while let Some((_, c2)) = chars.next() {
                    if c2 == '"' {
                        if let Some(&(_, '"')) = chars.peek() {
                            s.push('"');
                            chars.next();
                        } else {
                            closed = true;
                            break;
                        }
                    } else {
                        s.push(c2);
                    }
                }
                if !closed {
                    return Err("#VALUE!");
                }
                out.push(FToken::Str(s));
            }
            '\'' => {
                let mut s = String::new();
                let mut closed = false;
                while let Some((_, c2)) = chars.next() {
                    if c2 == '\'' {
                        if let Some(&(_, '\'')) = chars.peek() {
                            s.push('\'');
                            chars.next();
                        } else {
                            closed = true;
                            break;
                        }
                    } else {
                        s.push(c2);
                    }
                }
                if !closed {
                    return Err("#REF!");
                }
                out.push(FToken::QuotedSheet(s));
            }
            c if c.is_ascii_digit() || c == '.' => {
                let start = idx;
                let mut end = idx + c.len_utf8();
                let mut seen_dot = c == '.';
                while let Some(&(ni, nc)) = chars.peek() {
                    if nc.is_ascii_digit() {
                        end = ni + nc.len_utf8();
                        chars.next();
                    } else if nc == '.' && !seen_dot {
                        seen_dot = true;
                        end = ni + 1;
                        chars.next();
                    } else if matches!(nc, 'e' | 'E') {
                        end = ni + 1;
                        chars.next();
                        if let Some(&(si, sc)) = chars.peek()
                            && matches!(sc, '+' | '-')
                        {
                            end = si + 1;
                            chars.next();
                        }
                    } else {
                        break;
                    }
                }
                let num = expr[start..end]
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .ok_or("#NUM!")?;
                out.push(FToken::Num(num));
            }
            c if c.is_alphabetic() || matches!(c, '$' | '_') => {
                let start = idx;
                let mut end = idx + c.len_utf8();
                while let Some(&(ni, nc)) = chars.peek() {
                    if nc.is_alphanumeric() || matches!(nc, '$' | '_' | '.') {
                        end = ni + nc.len_utf8();
                        chars.next();
                    } else {
                        break;
                    }
                }
                let ident = &expr[start..end];
                let next_is_lparen = chars
                    .clone()
                    .find(|(_, ch)| !ch.is_whitespace())
                    .is_some_and(|(_, ch)| ch == '(');
                if !next_is_lparen && ident.eq_ignore_ascii_case("TRUE") {
                    out.push(FToken::Bool(true));
                } else if !next_is_lparen && ident.eq_ignore_ascii_case("FALSE") {
                    out.push(FToken::Bool(false));
                } else {
                    out.push(FToken::Ident(ident.to_string()));
                }
            }
            '#' => {
                // Literal Excel error token inside formula such as #N/A or #REF!
                let start = idx;
                let mut end = idx + 1;
                while let Some(&(ni, nc)) = chars.peek() {
                    if nc.is_ascii_alphanumeric() || matches!(nc, '/' | '!' | '?') {
                        end = ni + 1;
                        chars.next();
                        if matches!(nc, '!' | '?') {
                            break;
                        }
                    } else {
                        break;
                    }
                }
                let tok = &expr[start..end];
                return Err(match tok.to_ascii_uppercase().as_str() {
                    "#DIV/0!" => "#DIV/0!",
                    "#REF!" => "#REF!",
                    "#NAME?" => "#NAME?",
                    "#N/A" => "#N/A",
                    "#NUM!" => "#NUM!",
                    "#NULL!" => "#NULL!",
                    _ => "#VALUE!",
                });
            }
            _ => return Err("#VALUE!"),
        }
    }
    Ok(out)
}

#[derive(Debug, Clone)]
enum ExprVal {
    Scalar(EvalVal),
    CellRef {
        sheet: usize,
        row: usize,
        col: usize,
    },
    Range {
        sheet: usize,
        r1: usize,
        c1: usize,
        r2: usize,
        c2: usize,
    },
}

struct FormulaParser<'t, 'a> {
    tokens: &'t [FToken],
    pos: usize,
    engine: &'t mut WorkbookEvalEngine<'a>,
    cur_sheet: usize,
    cur_row: usize,
    cur_col: usize,
}

impl<'t, 'a> FormulaParser<'t, 'a> {
    fn peek(&self) -> Option<&'t FToken> {
        self.tokens.get(self.pos)
    }

    fn next_tok(&mut self) -> Option<&'t FToken> {
        let tok = self.tokens.get(self.pos);
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    fn node_to_scalar(&mut self, node: ExprVal) -> EvalVal {
        match node {
            ExprVal::Scalar(v) => v,
            ExprVal::CellRef { sheet, row, col } => self.engine.eval_cell(sheet, row, col),
            ExprVal::Range { sheet, r1, c1, r2, c2 } => {
                if r1 == r2 && c1 == c2 {
                    self.engine.eval_cell(sheet, r1, c1)
                } else {
                    EvalVal::Error("#VALUE!")
                }
            }
        }
    }

    fn parse_expr(&mut self) -> std::result::Result<ExprVal, &'static str> {
        self.parse_comparison()
    }

    fn parse_comparison(&mut self) -> std::result::Result<ExprVal, &'static str> {
        let mut left = self.parse_concat()?;
        while let Some(op) = self.peek() {
            let cmp_op = match op {
                FToken::Eq => 0,
                FToken::Ne => 1,
                FToken::Lt => 2,
                FToken::Le => 3,
                FToken::Gt => 4,
                FToken::Ge => 5,
                _ => break,
            };
            self.pos += 1;
            let right_node = self.parse_concat()?;
            let lv = self.node_to_scalar(left);
            if let EvalVal::Error(e) = lv {
                left = ExprVal::Scalar(EvalVal::Error(e));
                continue;
            }
            let rv = self.node_to_scalar(right_node);
            if let EvalVal::Error(e) = rv {
                left = ExprVal::Scalar(EvalVal::Error(e));
                continue;
            }
            let ord = compare_excel_scalars(&lv, &rv);
            let res = match cmp_op {
                0 => ord == std::cmp::Ordering::Equal,
                1 => ord != std::cmp::Ordering::Equal,
                2 => ord == std::cmp::Ordering::Less,
                3 => ord != std::cmp::Ordering::Greater,
                4 => ord == std::cmp::Ordering::Greater,
                _ => ord != std::cmp::Ordering::Less,
            };
            left = ExprVal::Scalar(EvalVal::Bool(res));
        }
        Ok(left)
    }

    fn parse_concat(&mut self) -> std::result::Result<ExprVal, &'static str> {
        let mut left = self.parse_additive()?;
        while matches!(self.peek(), Some(FToken::Amp)) {
            self.pos += 1;
            let right = self.parse_additive()?;
            let lv = self.node_to_scalar(left);
            let rv = self.node_to_scalar(right);
            let ls = lv.as_string_coerced()?;
            let rs = rv.as_string_coerced()?;
            left = ExprVal::Scalar(EvalVal::Text(format!("{ls}{rs}")));
        }
        Ok(left)
    }

    fn parse_additive(&mut self) -> std::result::Result<ExprVal, &'static str> {
        let mut left = self.parse_multiplicative()?;
        while let Some(op) = self.peek() {
            let is_add = match op {
                FToken::Plus => true,
                FToken::Minus => false,
                _ => break,
            };
            self.pos += 1;
            let right = self.parse_multiplicative()?;
            let ln = self.node_to_scalar(left).as_number_coerced()?;
            let rn = self.node_to_scalar(right).as_number_coerced()?;
            let res = if is_add { ln + rn } else { ln - rn };
            if !res.is_finite() {
                return Err("#NUM!");
            }
            left = ExprVal::Scalar(EvalVal::Number(res));
        }
        Ok(left)
    }

    fn parse_multiplicative(&mut self) -> std::result::Result<ExprVal, &'static str> {
        let mut left = self.parse_power()?;
        while let Some(op) = self.peek() {
            let is_mul = match op {
                FToken::Star => true,
                FToken::Slash => false,
                _ => break,
            };
            self.pos += 1;
            let right = self.parse_power()?;
            let ln = self.node_to_scalar(left).as_number_coerced()?;
            let rn = self.node_to_scalar(right).as_number_coerced()?;
            let res = if is_mul {
                ln * rn
            } else {
                if rn == 0.0 {
                    return Ok(ExprVal::Scalar(EvalVal::Error("#DIV/0!")));
                }
                ln / rn
            };
            if !res.is_finite() {
                return Err("#NUM!");
            }
            left = ExprVal::Scalar(EvalVal::Number(res));
        }
        Ok(left)
    }

    fn parse_power(&mut self) -> std::result::Result<ExprVal, &'static str> {
        let mut left = self.parse_unary()?;
        while matches!(self.peek(), Some(FToken::Caret)) {
            self.pos += 1;
            let right = self.parse_unary()?;
            let ln = self.node_to_scalar(left).as_number_coerced()?;
            let rn = self.node_to_scalar(right).as_number_coerced()?;
            let res = ln.powf(rn);
            if !res.is_finite() {
                return Err("#NUM!");
            }
            left = ExprVal::Scalar(EvalVal::Number(res));
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> std::result::Result<ExprVal, &'static str> {
        if matches!(self.peek(), Some(FToken::Minus)) {
            self.pos += 1;
            let inner = self.parse_unary()?;
            let n = self.node_to_scalar(inner).as_number_coerced()?;
            return Ok(ExprVal::Scalar(EvalVal::Number(-n)));
        }
        if matches!(self.peek(), Some(FToken::Plus)) {
            self.pos += 1;
            let inner = self.parse_unary()?;
            let n = self.node_to_scalar(inner).as_number_coerced()?;
            return Ok(ExprVal::Scalar(EvalVal::Number(n)));
        }
        let mut prim = self.parse_primary()?;
        while matches!(self.peek(), Some(FToken::Percent)) {
            self.pos += 1;
            let n = self.node_to_scalar(prim).as_number_coerced()?;
            prim = ExprVal::Scalar(EvalVal::Number(n / 100.0));
        }
        Ok(prim)
    }

    fn parse_primary(&mut self) -> std::result::Result<ExprVal, &'static str> {
        let Some(tok) = self.next_tok().cloned() else {
            return Err("#VALUE!");
        };
        match tok {
            FToken::Num(n) => Ok(ExprVal::Scalar(EvalVal::Number(n))),
            FToken::Str(s) => Ok(ExprVal::Scalar(EvalVal::Text(s))),
            FToken::Bool(b) => Ok(ExprVal::Scalar(EvalVal::Bool(b))),
            FToken::LParen => {
                let inner = self.parse_expr()?;
                if !matches!(self.next_tok(), Some(FToken::RParen)) {
                    return Err("#VALUE!");
                }
                Ok(inner)
            }
            FToken::QuotedSheet(sheet_name) => {
                if !matches!(self.next_tok(), Some(FToken::Bang)) {
                    return Err("#REF!");
                }
                let Some(sheet_idx) = self.engine.resolve_sheet(Some(&sheet_name), self.cur_sheet)
                else {
                    return Ok(ExprVal::Scalar(EvalVal::Error("#REF!")));
                };
                let Some(FToken::Ident(first_ref)) = self.next_tok().cloned() else {
                    return Err("#REF!");
                };
                self.finish_cell_or_range(sheet_idx, &first_ref)
            }
            FToken::Ident(ident) => {
                if matches!(self.peek(), Some(FToken::Bang)) {
                    self.pos += 1;
                    let Some(sheet_idx) = self.engine.resolve_sheet(Some(&ident), self.cur_sheet)
                    else {
                        return Ok(ExprVal::Scalar(EvalVal::Error("#REF!")));
                    };
                    let Some(FToken::Ident(first_ref)) = self.next_tok().cloned() else {
                        return Err("#REF!");
                    };
                    return self.finish_cell_or_range(sheet_idx, &first_ref);
                }
                if matches!(self.peek(), Some(FToken::LParen)) {
                    self.pos += 1;
                    return self.eval_function_call(&ident);
                }
                self.finish_cell_or_range(self.cur_sheet, &ident)
            }
            _ => Err("#VALUE!"),
        }
    }

    fn finish_cell_or_range(
        &mut self,
        sheet_idx: usize,
        first_ref: &str,
    ) -> std::result::Result<ExprVal, &'static str> {
        let Some((c1, r1)) = parse_a1_coord(first_ref) else {
            return Ok(ExprVal::Scalar(EvalVal::Error("#NAME?")));
        };
        if matches!(self.peek(), Some(FToken::Colon)) {
            self.pos += 1;
            let Some(FToken::Ident(second_ref)) = self.next_tok().cloned() else {
                return Err("#REF!");
            };
            let Some((c2, r2)) = parse_a1_coord(&second_ref) else {
                return Ok(ExprVal::Scalar(EvalVal::Error("#REF!")));
            };
            Ok(ExprVal::Range {
                sheet: sheet_idx,
                r1: r1.min(r2),
                c1: c1.min(c2),
                r2: r1.max(r2),
                c2: c1.max(c2),
            })
        } else {
            Ok(ExprVal::CellRef {
                sheet: sheet_idx,
                row: r1,
                col: c1,
            })
        }
    }

    fn parse_raw_args(&mut self) -> std::result::Result<Vec<ExprVal>, &'static str> {
        let mut args = Vec::new();
        if matches!(self.peek(), Some(FToken::RParen)) {
            self.pos += 1;
            return Ok(args);
        }
        loop {
            if matches!(self.peek(), Some(FToken::Comma)) {
                args.push(ExprVal::Scalar(EvalVal::Empty));
            } else {
                args.push(self.parse_expr()?);
            }
            match self.next_tok() {
                Some(FToken::Comma) => continue,
                Some(FToken::RParen) => break,
                _ => return Err("#VALUE!"),
            }
        }
        Ok(args)
    }

    fn collect_numbers_from_args(
        &mut self,
        args: &[ExprVal],
    ) -> std::result::Result<Vec<f64>, &'static str> {
        let mut nums = Vec::new();
        for arg in args {
            match arg {
                ExprVal::Range { sheet, r1, c1, r2, c2 } => {
                    for r in *r1..=*r2 {
                        for c in *c1..=*c2 {
                            match self.engine.eval_cell(*sheet, r, c) {
                                EvalVal::Number(n) => nums.push(n),
                                EvalVal::Error(e) => return Err(e),
                                _ => {}
                            }
                        }
                    }
                }
                ExprVal::CellRef { sheet, row, col } => {
                    match self.engine.eval_cell(*sheet, *row, *col) {
                        EvalVal::Number(n) => nums.push(n),
                        EvalVal::Error(e) => return Err(e),
                        _ => {}
                    }
                }
                ExprVal::Scalar(v) => {
                    if let EvalVal::Error(e) = v {
                        return Err(e);
                    }
                    if !matches!(v, EvalVal::Empty) {
                        nums.push(v.as_number_coerced()?);
                    }
                }
            }
        }
        Ok(nums)
    }

    fn expand_range_2d(&mut self, arg: &ExprVal) -> std::result::Result<Vec<Vec<EvalVal>>, &'static str> {
        match arg {
            ExprVal::Range { sheet, r1, c1, r2, c2 } => {
                let mut rows = Vec::with_capacity(r2 - r1 + 1);
                for r in *r1..=*r2 {
                    let mut row = Vec::with_capacity(c2 - c1 + 1);
                    for c in *c1..=*c2 {
                        row.push(self.engine.eval_cell(*sheet, r, c));
                    }
                    rows.push(row);
                }
                Ok(rows)
            }
            ExprVal::CellRef { sheet, row, col } => {
                Ok(vec![vec![self.engine.eval_cell(*sheet, *row, *col)]])
            }
            ExprVal::Scalar(v) => Ok(vec![vec![v.clone()]]),
        }
    }

    fn eval_function_call(&mut self, raw_name: &str) -> std::result::Result<ExprVal, &'static str> {
        let upper_full = raw_name.to_ascii_uppercase();
        let fn_name = upper_full
            .strip_prefix("_XLFN.")
            .unwrap_or(&upper_full);

        // Short-circuit lazy functions (IF, IFERROR, IFNA, IFS) carefully
        if fn_name == "IF" {
            let cond_node = self.parse_expr()?;
            let cond_val = self.node_to_scalar(cond_node);
            if !matches!(self.next_tok(), Some(FToken::Comma)) {
                return Err("#VALUE!");
            }
            let true_branch = self.parse_expr()?;
            let false_branch = if matches!(self.peek(), Some(FToken::Comma)) {
                self.pos += 1;
                let fb = self.parse_expr()?;
                if !matches!(self.next_tok(), Some(FToken::RParen)) {
                    return Err("#VALUE!");
                }
                Some(fb)
            } else if matches!(self.next_tok(), Some(FToken::RParen)) {
                None
            } else {
                return Err("#VALUE!");
            };
            if let EvalVal::Error(e) = cond_val {
                return Ok(ExprVal::Scalar(EvalVal::Error(e)));
            }
            return if cond_val.as_bool_coerced()? {
                Ok(ExprVal::Scalar(self.node_to_scalar(true_branch)))
            } else if let Some(fb) = false_branch {
                Ok(ExprVal::Scalar(self.node_to_scalar(fb)))
            } else {
                Ok(ExprVal::Scalar(EvalVal::Bool(false)))
            };
        }

        if fn_name == "IFERROR" || fn_name == "IFNA" {
            let primary = self.parse_expr()?;
            if !matches!(self.next_tok(), Some(FToken::Comma)) {
                return Err("#VALUE!");
            }
            let fallback = self.parse_expr()?;
            if !matches!(self.next_tok(), Some(FToken::RParen)) {
                return Err("#VALUE!");
            }
            let pv = self.node_to_scalar(primary);
            return match pv {
                EvalVal::Error(code) if fn_name == "IFERROR" || code == "#N/A" => {
                    Ok(ExprVal::Scalar(self.node_to_scalar(fallback)))
                }
                other => Ok(ExprVal::Scalar(other)),
            };
        }

        let args = self.parse_raw_args()?;
        let val = match fn_name {
            "TRUE" => EvalVal::Bool(true),
            "FALSE" => EvalVal::Bool(false),
            "SUM" => {
                let nums = self.collect_numbers_from_args(&args)?;
                EvalVal::Number(nums.into_iter().sum())
            }
            "PRODUCT" => {
                let nums = self.collect_numbers_from_args(&args)?;
                EvalVal::Number(if nums.is_empty() {
                    0.0
                } else {
                    nums.into_iter().product()
                })
            }
            "AVERAGE" => {
                let nums = self.collect_numbers_from_args(&args)?;
                if nums.is_empty() {
                    EvalVal::Error("#DIV/0!")
                } else {
                    EvalVal::Number(nums.iter().sum::<f64>() / nums.len() as f64)
                }
            }
            "MIN" => {
                let nums = self.collect_numbers_from_args(&args)?;
                EvalVal::Number(
                    nums.into_iter()
                        .fold(f64::INFINITY, f64::min)
                        .min(f64::MAX),
                )
            }
            "MAX" => {
                let nums = self.collect_numbers_from_args(&args)?;
                if nums.is_empty() {
                    EvalVal::Number(0.0)
                } else {
                    EvalVal::Number(nums.into_iter().fold(f64::NEG_INFINITY, f64::max))
                }
            }
            "MEDIAN" => {
                let mut nums = self.collect_numbers_from_args(&args)?;
                if nums.is_empty() {
                    EvalVal::Error("#NUM!")
                } else {
                    nums.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                    let mid = nums.len() / 2;
                    let med = if nums.len() % 2 == 1 {
                        nums[mid]
                    } else {
                        (nums[mid - 1] + nums[mid]) / 2.0
                    };
                    EvalVal::Number(med)
                }
            }
            "STDEV" | "STDEV.S" | "VAR" | "VAR.S" => {
                let nums = self.collect_numbers_from_args(&args)?;
                if nums.len() < 2 {
                    EvalVal::Error("#DIV/0!")
                } else {
                    let mean = nums.iter().sum::<f64>() / nums.len() as f64;
                    let var = nums.iter().map(|x| (x - mean).powi(2)).sum::<f64>()
                        / (nums.len() as f64 - 1.0);
                    EvalVal::Number(if fn_name.starts_with("STDEV") {
                        var.sqrt()
                    } else {
                        var
                    })
                }
            }
            "STDEVP" | "STDEV.P" | "VARP" | "VAR.P" => {
                let nums = self.collect_numbers_from_args(&args)?;
                if nums.is_empty() {
                    EvalVal::Error("#DIV/0!")
                } else {
                    let mean = nums.iter().sum::<f64>() / nums.len() as f64;
                    let var =
                        nums.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / nums.len() as f64;
                    EvalVal::Number(if fn_name.starts_with("STDEV") {
                        var.sqrt()
                    } else {
                        var
                    })
                }
            }
            "COUNT" => {
                let nums = self.collect_numbers_from_args(&args)?;
                EvalVal::Number(nums.len() as f64)
            }
            "COUNTA" => {
                let mut cnt = 0usize;
                for arg in &args {
                    for row in self.expand_range_2d(arg)? {
                        for cell in row {
                            if !matches!(cell, EvalVal::Empty) {
                                cnt += 1;
                            }
                        }
                    }
                }
                EvalVal::Number(cnt as f64)
            }
            "COUNTBLANK" => {
                if args.len() != 1 {
                    return Err("#VALUE!");
                }
                let mut cnt = 0usize;
                for row in self.expand_range_2d(&args[0])? {
                    for cell in row {
                        if matches!(cell, EvalVal::Empty)
                            || matches!(&cell, EvalVal::Text(s) if s.is_empty())
                        {
                            cnt += 1;
                        }
                    }
                }
                EvalVal::Number(cnt as f64)
            }
            "SUMPRODUCT" => {
                if args.is_empty() {
                    return Err("#VALUE!");
                }
                let first = self.expand_range_2d(&args[0])?;
                let rows_len = first.len();
                let cols_len = first.first().map_or(0, Vec::len);
                let mut matrices = vec![first];
                for arg in args.iter().skip(1) {
                    let m = self.expand_range_2d(arg)?;
                    if m.len() != rows_len || m.first().map_or(0, Vec::len) != cols_len {
                        return Ok(ExprVal::Scalar(EvalVal::Error("#VALUE!")));
                    }
                    matrices.push(m);
                }
                let mut total = 0.0;
                for r in 0..rows_len {
                    for c in 0..cols_len {
                        let mut prod = 1.0;
                        for m in &matrices {
                            match &m[r][c] {
                                EvalVal::Number(n) => prod *= *n,
                                EvalVal::Error(e) => return Ok(ExprVal::Scalar(EvalVal::Error(e))),
                                _ => prod *= 0.0,
                            }
                        }
                        total += prod;
                    }
                }
                EvalVal::Number(total)
            }
            "ABS" => {
                let n = self
                    .node_to_scalar(args.first().cloned().ok_or("#VALUE!")?)
                    .as_number_coerced()?;
                EvalVal::Number(n.abs())
            }
            "SIGN" => {
                let n = self
                    .node_to_scalar(args.first().cloned().ok_or("#VALUE!")?)
                    .as_number_coerced()?;
                EvalVal::Number(if n > 0.0 {
                    1.0
                } else if n < 0.0 {
                    -1.0
                } else {
                    0.0
                })
            }
            "SQRT" => {
                let n = self
                    .node_to_scalar(args.first().cloned().ok_or("#VALUE!")?)
                    .as_number_coerced()?;
                if n < 0.0 {
                    EvalVal::Error("#NUM!")
                } else {
                    EvalVal::Number(n.sqrt())
                }
            }
            "LN" => {
                let n = self
                    .node_to_scalar(args.first().cloned().ok_or("#VALUE!")?)
                    .as_number_coerced()?;
                if n <= 0.0 {
                    EvalVal::Error("#NUM!")
                } else {
                    EvalVal::Number(n.ln())
                }
            }
            "LOG10" => {
                let n = self
                    .node_to_scalar(args.first().cloned().ok_or("#VALUE!")?)
                    .as_number_coerced()?;
                if n <= 0.0 {
                    EvalVal::Error("#NUM!")
                } else {
                    EvalVal::Number(n.log10())
                }
            }
            "EXP" => {
                let n = self
                    .node_to_scalar(args.first().cloned().ok_or("#VALUE!")?)
                    .as_number_coerced()?;
                let r = n.exp();
                if !r.is_finite() {
                    EvalVal::Error("#NUM!")
                } else {
                    EvalVal::Number(r)
                }
            }
            "INT" => {
                let n = self
                    .node_to_scalar(args.first().cloned().ok_or("#VALUE!")?)
                    .as_number_coerced()?;
                EvalVal::Number(n.floor())
            }
            "TRUNC" => {
                let n = self
                    .node_to_scalar(args.first().cloned().ok_or("#VALUE!")?)
                    .as_number_coerced()?;
                let digits = if let Some(d_arg) = args.get(1) {
                    self.node_to_scalar(d_arg.clone()).as_number_coerced()?.trunc() as i32
                } else {
                    0
                };
                let factor = 10f64.powi(digits);
                EvalVal::Number((n * factor).trunc() / factor)
            }
            "ROUND" | "ROUNDUP" | "ROUNDDOWN" => {
                if args.len() != 2 {
                    return Err("#VALUE!");
                }
                let n = self.node_to_scalar(args[0].clone()).as_number_coerced()?;
                let digits = self
                    .node_to_scalar(args[1].clone())
                    .as_number_coerced()?
                    .trunc() as i32;
                let factor = 10f64.powi(digits);
                let scaled = n * factor;
                let rounded = match fn_name {
                    "ROUNDUP" => {
                        if scaled >= 0.0 {
                            scaled.ceil()
                        } else {
                            scaled.floor()
                        }
                    }
                    "ROUNDDOWN" => scaled.trunc(),
                    _ => excel_half_away_from_zero(scaled),
                };
                EvalVal::Number(rounded / factor)
            }
            "MOD" => {
                if args.len() != 2 {
                    return Err("#VALUE!");
                }
                let n = self.node_to_scalar(args[0].clone()).as_number_coerced()?;
                let d = self.node_to_scalar(args[1].clone()).as_number_coerced()?;
                if d == 0.0 {
                    EvalVal::Error("#DIV/0!")
                } else {
                    EvalVal::Number(n - d * (n / d).floor())
                }
            }
            "POWER" => {
                if args.len() != 2 {
                    return Err("#VALUE!");
                }
                let base = self.node_to_scalar(args[0].clone()).as_number_coerced()?;
                let exp = self.node_to_scalar(args[1].clone()).as_number_coerced()?;
                let r = base.powf(exp);
                if !r.is_finite() {
                    EvalVal::Error("#NUM!")
                } else {
                    EvalVal::Number(r)
                }
            }
            "LARGE" | "SMALL" => {
                if args.len() != 2 {
                    return Err("#VALUE!");
                }
                let mut nums = self.collect_numbers_from_args(&args[..1])?;
                let k = self
                    .node_to_scalar(args[1].clone())
                    .as_number_coerced()?
                    .trunc() as isize;
                if k < 1 || (k as usize) > nums.len() {
                    EvalVal::Error("#NUM!")
                } else {
                    nums.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                    let idx = if fn_name == "SMALL" {
                        (k as usize) - 1
                    } else {
                        nums.len() - (k as usize)
                    };
                    EvalVal::Number(nums[idx])
                }
            }
            "AND" | "OR" => {
                if args.is_empty() {
                    return Err("#VALUE!");
                }
                let is_and = fn_name == "AND";
                let mut acc = is_and;
                for arg in &args {
                    for row in self.expand_range_2d(arg)? {
                        for cell in row {
                            if matches!(cell, EvalVal::Empty) {
                                continue;
                            }
                            let b = cell.as_bool_coerced()?;
                            if is_and {
                                acc = acc && b;
                            } else {
                                acc = acc || b;
                            }
                        }
                    }
                }
                EvalVal::Bool(acc)
            }
            "NOT" => {
                let b = self
                    .node_to_scalar(args.first().cloned().ok_or("#VALUE!")?)
                    .as_bool_coerced()?;
                EvalVal::Bool(!b)
            }
            "IFS" => {
                if args.len() < 2 || !args.len().is_multiple_of(2) {
                    return Err("#VALUE!");
                }
                let mut matched = None;
                let mut pair_it = args.iter();
                while let (Some(cond_arg), Some(val_arg)) = (pair_it.next(), pair_it.next()) {
                    let c = self.node_to_scalar(cond_arg.clone()).as_bool_coerced()?;
                    if c {
                        matched = Some(self.node_to_scalar(val_arg.clone()));
                        break;
                    }
                }
                matched.unwrap_or(EvalVal::Error("#N/A"))
            }
            "CHOOSE" => {
                if args.len() < 2 {
                    return Err("#VALUE!");
                }
                let idx = self
                    .node_to_scalar(args[0].clone())
                    .as_number_coerced()?
                    .trunc() as isize;
                if idx < 1 || (idx as usize) >= args.len() {
                    EvalVal::Error("#VALUE!")
                } else {
                    self.node_to_scalar(args[idx as usize].clone())
                }
            }
            "COUNTIF" => {
                if args.len() != 2 {
                    return Err("#VALUE!");
                }
                let grid = flatten_2d(self.expand_range_2d(&args[0])?);
                let crit = self.node_to_scalar(args[1].clone());
                let cnt = grid
                    .iter()
                    .filter(|v| matches_excel_criteria(v, &crit))
                    .count();
                EvalVal::Number(cnt as f64)
            }
            "COUNTIFS" => {
                if args.len() < 2 || !args.len().is_multiple_of(2) {
                    return Err("#VALUE!");
                }
                let first_cells = flatten_2d(self.expand_range_2d(&args[0])?);
                let len = first_cells.len();
                let first_crit = self.node_to_scalar(args[1].clone());
                let mut pairs = vec![(first_cells, first_crit)];
                let mut rem_it = args[2..].iter();
                while let (Some(range_arg), Some(crit_arg)) = (rem_it.next(), rem_it.next()) {
                    let cells = flatten_2d(self.expand_range_2d(range_arg)?);
                    if cells.len() != len {
                        return Ok(ExprVal::Scalar(EvalVal::Error("#VALUE!")));
                    }
                    let crit = self.node_to_scalar(crit_arg.clone());
                    pairs.push((cells, crit));
                }
                let mut cnt = 0usize;
                for i in 0..len {
                    if pairs
                        .iter()
                        .all(|(cells, crit)| matches_excel_criteria(&cells[i], crit))
                    {
                        cnt += 1;
                    }
                }
                EvalVal::Number(cnt as f64)
            }
            "SUMIF" | "AVERAGEIF" => {
                if args.len() < 2 || args.len() > 3 {
                    return Err("#VALUE!");
                }
                let crit_cells = flatten_2d(self.expand_range_2d(&args[0])?);
                let crit = self.node_to_scalar(args[1].clone());
                let sum_cells = if let Some(s_arg) = args.get(2) {
                    flatten_2d(self.expand_range_2d(s_arg)?)
                } else {
                    crit_cells.clone()
                };
                let n = crit_cells.len().min(sum_cells.len());
                let mut sum = 0.0;
                let mut cnt = 0usize;
                for i in 0..n {
                    if matches_excel_criteria(&crit_cells[i], &crit)
                        && let EvalVal::Number(v) = sum_cells[i]
                    {
                        sum += v;
                        cnt += 1;
                    }
                }
                if fn_name == "AVERAGEIF" {
                    if cnt == 0 {
                        EvalVal::Error("#DIV/0!")
                    } else {
                        EvalVal::Number(sum / cnt as f64)
                    }
                } else {
                    EvalVal::Number(sum)
                }
            }
            "SUMIFS" | "AVERAGEIFS" | "MAXIFS" | "MINIFS" => {
                if args.len() < 3 || args.len().is_multiple_of(2) {
                    return Err("#VALUE!");
                }
                let target_cells = flatten_2d(self.expand_range_2d(&args[0])?);
                let len = target_cells.len();
                let mut crit_pairs = Vec::new();
                let mut rem_it = args[1..].iter();
                while let (Some(range_arg), Some(crit_arg)) = (rem_it.next(), rem_it.next()) {
                    let cells = flatten_2d(self.expand_range_2d(range_arg)?);
                    if cells.len() != len {
                        return Ok(ExprVal::Scalar(EvalVal::Error("#VALUE!")));
                    }
                    let crit = self.node_to_scalar(crit_arg.clone());
                    crit_pairs.push((cells, crit));
                }
                let mut matched_nums = Vec::new();
                for (i, target_cell) in target_cells.iter().enumerate() {
                    if crit_pairs
                        .iter()
                        .all(|(cells, crit)| matches_excel_criteria(&cells[i], crit))
                        && let EvalVal::Number(v) = target_cell
                    {
                        matched_nums.push(*v);
                    }
                }
                match fn_name {
                    "SUMIFS" => EvalVal::Number(matched_nums.into_iter().sum()),
                    "AVERAGEIFS" => {
                        if matched_nums.is_empty() {
                            EvalVal::Error("#DIV/0!")
                        } else {
                            EvalVal::Number(
                                matched_nums.iter().sum::<f64>() / matched_nums.len() as f64,
                            )
                        }
                    }
                    "MAXIFS" => EvalVal::Number(
                        matched_nums
                            .into_iter()
                            .fold(0.0f64, f64::max),
                    ),
                    _ => EvalVal::Number(if matched_nums.is_empty() {
                        0.0
                    } else {
                        matched_nums.into_iter().fold(f64::INFINITY, f64::min)
                    }),
                }
            }
            "INDEX" => {
                if args.len() < 2 || args.len() > 3 {
                    return Err("#VALUE!");
                }
                let grid = self.expand_range_2d(&args[0])?;
                let row_num = self
                    .node_to_scalar(args[1].clone())
                    .as_number_coerced()?
                    .trunc() as isize;
                let col_num = if let Some(c_arg) = args.get(2) {
                    self.node_to_scalar(c_arg.clone())
                        .as_number_coerced()?
                        .trunc() as isize
                } else {
                    1
                };
                if grid.len() == 1 && args.len() == 2 {
                    // 1D horizontal vector INDEX(A1:E1, k)
                    let idx = row_num - 1;
                    if idx < 0 || (idx as usize) >= grid[0].len() {
                        EvalVal::Error("#REF!")
                    } else {
                        grid[0][idx as usize].clone()
                    }
                } else {
                    let r_idx = row_num.max(1) - 1;
                    let c_idx = col_num.max(1) - 1;
                    if (r_idx as usize) >= grid.len()
                        || (c_idx as usize) >= grid[r_idx as usize].len()
                    {
                        EvalVal::Error("#REF!")
                    } else {
                        grid[r_idx as usize][c_idx as usize].clone()
                    }
                }
            }
            "MATCH" => {
                if args.len() < 2 || args.len() > 3 {
                    return Err("#VALUE!");
                }
                let needle = self.node_to_scalar(args[0].clone());
                let hay = flatten_2d(self.expand_range_2d(&args[1])?);
                let match_type = if let Some(m_arg) = args.get(2) {
                    self.node_to_scalar(m_arg.clone())
                        .as_number_coerced()?
                        .trunc() as i32
                } else {
                    1
                };
                eval_excel_match(&needle, &hay, match_type)
            }
            "VLOOKUP" => {
                if args.len() < 3 || args.len() > 4 {
                    return Err("#VALUE!");
                }
                let needle = self.node_to_scalar(args[0].clone());
                let grid = self.expand_range_2d(&args[1])?;
                let col_idx_1 = self
                    .node_to_scalar(args[2].clone())
                    .as_number_coerced()?
                    .trunc() as isize;
                let approx = if let Some(r_arg) = args.get(3) {
                    self.node_to_scalar(r_arg.clone()).as_bool_coerced()?
                } else {
                    true
                };
                if col_idx_1 < 1 {
                    EvalVal::Error("#VALUE!")
                } else {
                    let first_col: Vec<EvalVal> = grid
                        .iter()
                        .map(|r| r.first().cloned().unwrap_or(EvalVal::Empty))
                        .collect();
                    match eval_excel_match(&needle, &first_col, if approx { 1 } else { 0 }) {
                        EvalVal::Number(pos_1) => {
                            let r = (pos_1 as usize).saturating_sub(1);
                            let c = (col_idx_1 as usize) - 1;
                            if r < grid.len() && c < grid[r].len() {
                                grid[r][c].clone()
                            } else {
                                EvalVal::Error("#REF!")
                            }
                        }
                        err => err,
                    }
                }
            }
            "HLOOKUP" => {
                if args.len() < 3 || args.len() > 4 {
                    return Err("#VALUE!");
                }
                let needle = self.node_to_scalar(args[0].clone());
                let grid = self.expand_range_2d(&args[1])?;
                let row_idx_1 = self
                    .node_to_scalar(args[2].clone())
                    .as_number_coerced()?
                    .trunc() as isize;
                let approx = if let Some(r_arg) = args.get(3) {
                    self.node_to_scalar(r_arg.clone()).as_bool_coerced()?
                } else {
                    true
                };
                if row_idx_1 < 1 || grid.is_empty() {
                    EvalVal::Error("#VALUE!")
                } else {
                    match eval_excel_match(&needle, &grid[0], if approx { 1 } else { 0 }) {
                        EvalVal::Number(pos_1) => {
                            let r = (row_idx_1 as usize) - 1;
                            let c = (pos_1 as usize).saturating_sub(1);
                            if r < grid.len() && c < grid[r].len() {
                                grid[r][c].clone()
                            } else {
                                EvalVal::Error("#REF!")
                            }
                        }
                        err => err,
                    }
                }
            }
            "ROW" => {
                if let Some(arg) = args.first() {
                    match arg {
                        ExprVal::CellRef { row, .. } => EvalVal::Number((*row + 1) as f64),
                        ExprVal::Range { r1, .. } => EvalVal::Number((*r1 + 1) as f64),
                        _ => EvalVal::Error("#VALUE!"),
                    }
                } else {
                    EvalVal::Number((self.cur_row + 1) as f64)
                }
            }
            "COLUMN" => {
                if let Some(arg) = args.first() {
                    match arg {
                        ExprVal::CellRef { col, .. } => EvalVal::Number((*col + 1) as f64),
                        ExprVal::Range { c1, .. } => EvalVal::Number((*c1 + 1) as f64),
                        _ => EvalVal::Error("#VALUE!"),
                    }
                } else {
                    EvalVal::Number((self.cur_col + 1) as f64)
                }
            }
            "ROWS" => match args.first() {
                Some(ExprVal::Range { r1, r2, .. }) => EvalVal::Number((*r2 - *r1 + 1) as f64),
                Some(_) => EvalVal::Number(1.0),
                None => return Err("#VALUE!"),
            },
            "COLUMNS" => match args.first() {
                Some(ExprVal::Range { c1, c2, .. }) => EvalVal::Number((*c2 - *c1 + 1) as f64),
                Some(_) => EvalVal::Number(1.0),
                None => return Err("#VALUE!"),
            },
            "LEN" => {
                let s = self
                    .node_to_scalar(args.first().cloned().ok_or("#VALUE!")?)
                    .as_string_coerced()?;
                EvalVal::Number(s.chars().count() as f64)
            }
            "TRIM" => {
                let s = self
                    .node_to_scalar(args.first().cloned().ok_or("#VALUE!")?)
                    .as_string_coerced()?;
                let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
                EvalVal::Text(collapsed)
            }
            "UPPER" => {
                let s = self
                    .node_to_scalar(args.first().cloned().ok_or("#VALUE!")?)
                    .as_string_coerced()?;
                EvalVal::Text(s.to_uppercase())
            }
            "LOWER" => {
                let s = self
                    .node_to_scalar(args.first().cloned().ok_or("#VALUE!")?)
                    .as_string_coerced()?;
                EvalVal::Text(s.to_lowercase())
            }
            "LEFT" => {
                if args.is_empty() || args.len() > 2 {
                    return Err("#VALUE!");
                }
                let s = self.node_to_scalar(args[0].clone()).as_string_coerced()?;
                let k = if let Some(k_arg) = args.get(1) {
                    self.node_to_scalar(k_arg.clone()).as_number_coerced()?.trunc() as isize
                } else {
                    1
                };
                if k < 0 {
                    EvalVal::Error("#VALUE!")
                } else {
                    EvalVal::Text(s.chars().take(k as usize).collect())
                }
            }
            "RIGHT" => {
                if args.is_empty() || args.len() > 2 {
                    return Err("#VALUE!");
                }
                let s = self.node_to_scalar(args[0].clone()).as_string_coerced()?;
                let k = if let Some(k_arg) = args.get(1) {
                    self.node_to_scalar(k_arg.clone()).as_number_coerced()?.trunc() as isize
                } else {
                    1
                };
                if k < 0 {
                    EvalVal::Error("#VALUE!")
                } else {
                    let chars: Vec<char> = s.chars().collect();
                    let start = chars.len().saturating_sub(k as usize);
                    EvalVal::Text(chars[start..].iter().collect())
                }
            }
            "MID" => {
                if args.len() != 3 {
                    return Err("#VALUE!");
                }
                let s = self.node_to_scalar(args[0].clone()).as_string_coerced()?;
                let start_1 = self
                    .node_to_scalar(args[1].clone())
                    .as_number_coerced()?
                    .trunc() as isize;
                let count = self
                    .node_to_scalar(args[2].clone())
                    .as_number_coerced()?
                    .trunc() as isize;
                if start_1 < 1 || count < 0 {
                    EvalVal::Error("#VALUE!")
                } else {
                    EvalVal::Text(
                        s.chars()
                            .skip((start_1 as usize) - 1)
                            .take(count as usize)
                            .collect(),
                    )
                }
            }
            "CONCATENATE" | "CONCAT" => {
                let mut out = String::new();
                for arg in &args {
                    for row in self.expand_range_2d(arg)? {
                        for cell in row {
                            out.push_str(&cell.as_string_coerced()?);
                        }
                    }
                }
                EvalVal::Text(out)
            }
            "TEXTJOIN" => {
                if args.len() < 3 {
                    return Err("#VALUE!");
                }
                let delim = self.node_to_scalar(args[0].clone()).as_string_coerced()?;
                let ignore_empty = self.node_to_scalar(args[1].clone()).as_bool_coerced()?;
                let mut parts = Vec::new();
                for arg in &args[2..] {
                    for row in self.expand_range_2d(arg)? {
                        for cell in row {
                            let s = cell.as_string_coerced()?;
                            if ignore_empty && s.is_empty() {
                                continue;
                            }
                            parts.push(s);
                        }
                    }
                }
                EvalVal::Text(parts.join(&delim))
            }
            "DATE" => {
                if args.len() != 3 {
                    return Err("#VALUE!");
                }
                let y = self
                    .node_to_scalar(args[0].clone())
                    .as_number_coerced()?
                    .trunc() as i32;
                let m = self
                    .node_to_scalar(args[1].clone())
                    .as_number_coerced()?
                    .trunc() as u32;
                let d = self
                    .node_to_scalar(args[2].clone())
                    .as_number_coerced()?
                    .trunc() as u32;
                let year = if (0..1900).contains(&y) { 1900 + y } else { y };
                match NaiveDate::from_ymd_opt(year, m, d).and_then(naive_date_to_excel_serial) {
                    Some(serial) => EvalVal::Number(serial),
                    None => EvalVal::Error("#NUM!"),
                }
            }
            "YEAR" | "MONTH" | "DAY" => {
                let serial = self
                    .node_to_scalar(args.first().cloned().ok_or("#VALUE!")?)
                    .as_number_coerced()?
                    .floor() as i64;
                match excel_serial_to_naive_date(serial) {
                    Some(dt) => {
                        use chrono::Datelike;
                        let part = match fn_name {
                            "YEAR" => dt.year() as f64,
                            "MONTH" => dt.month() as f64,
                            _ => dt.day() as f64,
                        };
                        EvalVal::Number(part)
                    }
                    None => EvalVal::Error("#NUM!"),
                }
            }
            "DAYS" => {
                if args.len() != 2 {
                    return Err("#VALUE!");
                }
                let end_d = self.node_to_scalar(args[0].clone()).as_number_coerced()?;
                let start_d = self.node_to_scalar(args[1].clone()).as_number_coerced()?;
                EvalVal::Number(end_d.trunc() - start_d.trunc())
            }
            "NPV" => {
                if args.len() < 2 {
                    return Err("#VALUE!");
                }
                let rate = self.node_to_scalar(args[0].clone()).as_number_coerced()?;
                if rate <= -1.0 {
                    EvalVal::Error("#DIV/0!")
                } else {
                    let flows = self.collect_numbers_from_args(&args[1..])?;
                    let mut npv = 0.0;
                    for (i, cf) in flows.into_iter().enumerate() {
                        npv += cf / (1.0 + rate).powi((i + 1) as i32);
                    }
                    EvalVal::Number(npv)
                }
            }
            "PMT" => {
                if args.len() < 3 || args.len() > 5 {
                    return Err("#VALUE!");
                }
                let rate = self.node_to_scalar(args[0].clone()).as_number_coerced()?;
                let nper = self.node_to_scalar(args[1].clone()).as_number_coerced()?;
                let pv = self.node_to_scalar(args[2].clone()).as_number_coerced()?;
                let fv = if let Some(a) = args.get(3) {
                    self.node_to_scalar(a.clone()).as_number_coerced()?
                } else {
                    0.0
                };
                let ptype = if let Some(a) = args.get(4) {
                    if self.node_to_scalar(a.clone()).as_number_coerced()? != 0.0 {
                        1.0
                    } else {
                        0.0
                    }
                } else {
                    0.0
                };
                if nper == 0.0 {
                    EvalVal::Error("#NUM!")
                } else if rate.abs() < 1e-12 {
                    EvalVal::Number(-(pv + fv) / nper)
                } else {
                    let factor = (1.0 + rate).powf(nper);
                    let pmt =
                        -rate * (pv * factor + fv) / ((1.0 + rate * ptype) * (factor - 1.0));
                    EvalVal::Number(pmt)
                }
            }
            "PV" => {
                if args.len() < 3 || args.len() > 5 {
                    return Err("#VALUE!");
                }
                let rate = self.node_to_scalar(args[0].clone()).as_number_coerced()?;
                let nper = self.node_to_scalar(args[1].clone()).as_number_coerced()?;
                let pmt = self.node_to_scalar(args[2].clone()).as_number_coerced()?;
                let fv = if let Some(a) = args.get(3) {
                    self.node_to_scalar(a.clone()).as_number_coerced()?
                } else {
                    0.0
                };
                let ptype = if let Some(a) = args.get(4) {
                    if self.node_to_scalar(a.clone()).as_number_coerced()? != 0.0 {
                        1.0
                    } else {
                        0.0
                    }
                } else {
                    0.0
                };
                if rate.abs() < 1e-12 {
                    EvalVal::Number(-pmt * nper - fv)
                } else {
                    let factor = (1.0 + rate).powf(nper);
                    let pv = (-pmt * (1.0 + rate * ptype) * ((factor - 1.0) / rate) - fv) / factor;
                    EvalVal::Number(pv)
                }
            }
            "FV" => {
                if args.len() < 3 || args.len() > 5 {
                    return Err("#VALUE!");
                }
                let rate = self.node_to_scalar(args[0].clone()).as_number_coerced()?;
                let nper = self.node_to_scalar(args[1].clone()).as_number_coerced()?;
                let pmt = self.node_to_scalar(args[2].clone()).as_number_coerced()?;
                let pv = if let Some(a) = args.get(3) {
                    self.node_to_scalar(a.clone()).as_number_coerced()?
                } else {
                    0.0
                };
                let ptype = if let Some(a) = args.get(4) {
                    if self.node_to_scalar(a.clone()).as_number_coerced()? != 0.0 {
                        1.0
                    } else {
                        0.0
                    }
                } else {
                    0.0
                };
                if rate.abs() < 1e-12 {
                    EvalVal::Number(-pv - pmt * nper)
                } else {
                    let factor = (1.0 + rate).powf(nper);
                    let fv = -pv * factor - pmt * (1.0 + rate * ptype) * (factor - 1.0) / rate;
                    EvalVal::Number(fv)
                }
            }
            "IRR" => {
                if args.is_empty() || args.len() > 2 {
                    return Err("#VALUE!");
                }
                let flows = self.collect_numbers_from_args(&args[..1])?;
                let guess = if let Some(g) = args.get(1) {
                    self.node_to_scalar(g.clone()).as_number_coerced()?
                } else {
                    0.1
                };
                match compute_irr(&flows, guess) {
                    Some(irr) => EvalVal::Number(irr),
                    None => EvalVal::Error("#NUM!"),
                }
            }
            "SWITCH" => {
                if args.len() < 3 {
                    return Err("#VALUE!");
                }
                let target = self.node_to_scalar(args[0].clone());
                let rem = &args[1..];
                let pairs_len = rem.len() / 2;
                let mut hit = None;
                for i in 0..pairs_len {
                    let k = self.node_to_scalar(rem[i * 2].clone());
                    if compare_excel_scalars(&target, &k) == std::cmp::Ordering::Equal {
                        hit = Some(self.node_to_scalar(rem[i * 2 + 1].clone()));
                        break;
                    }
                }
                if let Some(v) = hit {
                    v
                } else if rem.len() % 2 == 1 {
                    self.node_to_scalar(rem[rem.len() - 1].clone())
                } else {
                    EvalVal::Error("#N/A")
                }
            }
            _ => EvalVal::Error("#NAME?"),
        };

        Ok(ExprVal::Scalar(val))
    }
}

fn excel_half_away_from_zero(v: f64) -> f64 {
    if v >= 0.0 {
        (v + 0.5).floor()
    } else {
        (v - 0.5).ceil()
    }
}

fn excel_serial_to_naive_date(serial: i64) -> Option<NaiveDate> {
    if serial < 1 {
        return None;
    }
    if serial < 60 {
        let base = NaiveDate::from_ymd_opt(1899, 12, 31)?;
        base.checked_add_signed(chrono::Duration::days(serial))
    } else {
        let base = NaiveDate::from_ymd_opt(1899, 12, 30)?;
        base.checked_add_signed(chrono::Duration::days(serial))
    }
}

fn compute_irr(flows: &[f64], guess: f64) -> Option<f64> {
    let has_pos = flows.iter().any(|&x| x > 0.0);
    let has_neg = flows.iter().any(|&x| x < 0.0);
    if !has_pos || !has_neg {
        return None;
    }
    let mut r = guess.max(-0.9);
    for _ in 0..80 {
        let mut f = 0.0;
        let mut df = 0.0;
        let base = 1.0 + r;
        if base <= 1e-9 {
            r = -0.5;
            continue;
        }
        for (t, &cf) in flows.iter().enumerate() {
            let denom = base.powi(t as i32);
            f += cf / denom;
            if t > 0 {
                df -= (t as f64) * cf / base.powi((t + 1) as i32);
            }
        }
        if f.abs() < 1e-10 {
            return Some(r);
        }
        if df.abs() < 1e-14 {
            break;
        }
        let next = r - f / df;
        if (next - r).abs() < 1e-10 {
            return Some(next);
        }
        r = next.clamp(-0.9999, 100.0);
    }
    None
}

fn flatten_2d(grid: Vec<Vec<EvalVal>>) -> Vec<EvalVal> {
    grid.into_iter().flatten().collect()
}

fn compare_excel_scalars(a: &EvalVal, b: &EvalVal) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let normalize = |v: &EvalVal| -> (u8, f64, String, bool) {
        match v {
            EvalVal::Empty => (0, 0.0, String::new(), false),
            EvalVal::Number(n) => (1, *n, String::new(), false),
            EvalVal::Text(s) => (2, 0.0, s.to_lowercase(), false),
            EvalVal::Bool(bv) => (3, 0.0, String::new(), *bv),
            EvalVal::Error(_) => (4, 0.0, String::new(), false),
        }
    };
    match (a, b) {
        (EvalVal::Empty, EvalVal::Number(n)) => 0.0f64.partial_cmp(n).unwrap_or(Ordering::Equal),
        (EvalVal::Number(n), EvalVal::Empty) => n.partial_cmp(&0.0).unwrap_or(Ordering::Equal),
        (EvalVal::Empty, EvalVal::Text(s)) => "".cmp(s.as_str()),
        (EvalVal::Text(s), EvalVal::Empty) => s.as_str().cmp(""),
        (EvalVal::Empty, EvalVal::Bool(bv)) => false.cmp(bv),
        (EvalVal::Bool(bv), EvalVal::Empty) => bv.cmp(&false),
        _ => {
            let (ta, na, sa, ba) = normalize(a);
            let (tb, nb, sb, bb) = normalize(b);
            match ta.cmp(&tb) {
                Ordering::Equal => match ta {
                    1 => {
                        if (na - nb).abs() <= 1e-12 {
                            Ordering::Equal
                        } else {
                            na.partial_cmp(&nb).unwrap_or(Ordering::Equal)
                        }
                    }
                    2 => sa.cmp(&sb),
                    3 => ba.cmp(&bb),
                    _ => Ordering::Equal,
                },
                ord => ord,
            }
        }
    }
}

fn matches_excel_criteria(val: &EvalVal, crit: &EvalVal) -> bool {
    if matches!(val, EvalVal::Error(_)) {
        return false;
    }
    match crit {
        EvalVal::Number(cn) => matches!(val, EvalVal::Number(vn) if (*vn - *cn).abs() <= 1e-12),
        EvalVal::Bool(cb) => matches!(val, EvalVal::Bool(vb) if vb == cb),
        EvalVal::Empty => matches!(val, EvalVal::Empty),
        EvalVal::Text(raw_crit) => {
            let s = raw_crit.trim();
            let (op, rest) = if let Some(r) = s.strip_prefix("<=") {
                ("<=", r.trim())
            } else if let Some(r) = s.strip_prefix(">=") {
                (">=", r.trim())
            } else if let Some(r) = s.strip_prefix("<>") {
                ("<>", r.trim())
            } else if let Some(r) = s.strip_prefix('<') {
                ("<", r.trim())
            } else if let Some(r) = s.strip_prefix('>') {
                (">", r.trim())
            } else if let Some(r) = s.strip_prefix('=') {
                ("=", r.trim())
            } else {
                ("=", s)
            };

            if let Ok(num_target) = rest.parse::<f64>()
                && num_target.is_finite()
            {
                let Some(vn) = (match val {
                    EvalVal::Number(n) => Some(*n),
                    _ => None,
                }) else {
                    return op == "<>";
                };
                return match op {
                    "=" => (vn - num_target).abs() <= 1e-12,
                    "<>" => (vn - num_target).abs() > 1e-12,
                    "<" => vn < num_target,
                    "<=" => vn <= num_target + 1e-12,
                    ">" => vn > num_target,
                    ">=" => vn + 1e-12 >= num_target,
                    _ => false,
                };
            }

            let val_text = match val {
                EvalVal::Text(t) => t.as_str(),
                EvalVal::Empty => "",
                EvalVal::Number(_) | EvalVal::Bool(_) | EvalVal::Error(_) => {
                    return op == "<>";
                }
            };
            if op == "=" && (rest.contains('*') || rest.contains('?')) {
                wildcard_match_ci(&val_text.to_lowercase(), &rest.to_lowercase())
            } else if op == "<>" && (rest.contains('*') || rest.contains('?')) {
                !wildcard_match_ci(&val_text.to_lowercase(), &rest.to_lowercase())
            } else {
                let ord = val_text.to_lowercase().cmp(&rest.to_lowercase());
                match op {
                    "=" => ord == std::cmp::Ordering::Equal,
                    "<>" => ord != std::cmp::Ordering::Equal,
                    "<" => ord == std::cmp::Ordering::Less,
                    "<=" => ord != std::cmp::Ordering::Greater,
                    ">" => ord == std::cmp::Ordering::Greater,
                    ">=" => ord != std::cmp::Ordering::Less,
                    _ => false,
                }
            }
        }
        EvalVal::Error(_) => false,
    }
}

fn wildcard_match_ci(text: &str, pat: &str) -> bool {
    let t: Vec<char> = text.chars().collect();
    let p: Vec<char> = pat.chars().collect();
    let (mut ti, mut pi) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            ti += 1;
            pi += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn eval_excel_match(needle: &EvalVal, hay: &[EvalVal], match_type: i32) -> EvalVal {
    if match_type == 0 {
        for (idx, item) in hay.iter().enumerate() {
            if matches_excel_criteria(item, needle)
                || compare_excel_scalars(item, needle) == std::cmp::Ordering::Equal
            {
                return EvalVal::Number((idx + 1) as f64);
            }
        }
        EvalVal::Error("#N/A")
    } else if match_type > 0 {
        let mut best: Option<usize> = None;
        for (idx, item) in hay.iter().enumerate() {
            if matches!(item, EvalVal::Empty | EvalVal::Error(_)) {
                continue;
            }
            if compare_excel_scalars(item, needle) != std::cmp::Ordering::Greater {
                best = Some(idx);
            }
        }
        best.map(|i| EvalVal::Number((i + 1) as f64))
            .unwrap_or(EvalVal::Error("#N/A"))
    } else {
        let mut best: Option<usize> = None;
        for (idx, item) in hay.iter().enumerate() {
            if matches!(item, EvalVal::Empty | EvalVal::Error(_)) {
                continue;
            }
            if compare_excel_scalars(item, needle) != std::cmp::Ordering::Less {
                best = Some(idx);
            }
        }
        best.map(|i| EvalVal::Number((i + 1) as f64))
            .unwrap_or(EvalVal::Error("#N/A"))
    }
}

// ============================================================================
// Core OOXML `.xlsx` Archive Builder
// ============================================================================

pub fn build_xlsx_from_spec(
    spec: &WorkbookSpec,
    output_path: &Path,
) -> std::result::Result<XlsxBuildReport, String> {
    if spec.sheets.is_empty() {
        return Err("cannot build `.xlsx` with zero sheets".to_string());
    }

    let mut styles = StyleRegistry::new(&spec.font_name, spec.font_size_pt);
    let mut sst = SharedStrings::new();
    let mut positioned_sheets = Vec::with_capacity(spec.sheets.len());

    let base_tenths = (spec.font_size_pt * 10.0).round() as u32;
    let title_tenths = ((spec.font_size_pt + 4.0) * 10.0).round() as u32;

    for (spec_idx, sh) in spec.sheets.iter().enumerate() {
        let style_preset = sh.table_style.unwrap_or(spec.table_style);
        let palette = style_preset.palette();
        let zebra_enabled = sh
            .zebra_stripes
            .unwrap_or(palette.zebra_fill.is_some());

        let max_row_cols = sh.rows.iter().map(Vec::len).max().unwrap_or(0);
        let total_cols = sh.columns.len().max(max_row_cols).max(1);

        let mut grid: BTreeMap<(usize, usize), GridCell> = BTreeMap::new();
        let mut auto_merges = Vec::new();
        let mut cur_row = 0usize;

        // Optional Sheet Banner Title + Subtitle above the table
        if let Some(ref banner_title) = sh.title {
            let font_id = styles.intern_font(FontDef {
                name: spec.font_name.clone(),
                size_tenths_pt: title_tenths,
                bold: true,
                italic: false,
                color_argb: format!("FF{}", palette.banner_title_font),
            });
            let border_id = if sh.subtitle.is_none() {
                styles.intern_border(BorderPreset::BannerBottom(palette.accent_border))
            } else {
                0
            };
            let xf_id = styles.intern_xf(XfKey {
                num_fmt_id: 0,
                font_id,
                fill_id: 0,
                border_id,
                h_align: Some("left"),
                wrap_text: false,
            });
            grid.insert(
                (cur_row, 0),
                GridCell {
                    payload: CellPayload::Text(banner_title.clone()),
                    xf_id,
                    display_len_hint: 0, // merged across columns; do not bloat col A width
                },
            );
            for c in 1..total_cols {
                grid.insert(
                    (cur_row, c),
                    GridCell {
                        payload: CellPayload::Empty,
                        xf_id,
                        display_len_hint: 0,
                    },
                );
            }
            if total_cols > 1 {
                auto_merges.push(format!(
                    "A{}:{}{}",
                    cur_row + 1,
                    col_index_to_letters(total_cols - 1),
                    cur_row + 1
                ));
            }
            cur_row += 1;
        }

        if let Some(ref sub) = sh.subtitle {
            let font_id = styles.intern_font(FontDef {
                name: spec.font_name.clone(),
                size_tenths_pt: base_tenths,
                bold: false,
                italic: true,
                color_argb: "FF475569".to_string(),
            });
            let border_id = styles.intern_border(BorderPreset::BannerBottom(palette.accent_border));
            let xf_id = styles.intern_xf(XfKey {
                num_fmt_id: 0,
                font_id,
                fill_id: 0,
                border_id,
                h_align: Some("left"),
                wrap_text: false,
            });
            grid.insert(
                (cur_row, 0),
                GridCell {
                    payload: CellPayload::Text(sub.clone()),
                    xf_id,
                    display_len_hint: 0,
                },
            );
            for c in 1..total_cols {
                grid.insert(
                    (cur_row, c),
                    GridCell {
                        payload: CellPayload::Empty,
                        xf_id,
                        display_len_hint: 0,
                    },
                );
            }
            if total_cols > 1 {
                auto_merges.push(format!(
                    "A{}:{}{}",
                    cur_row + 1,
                    col_index_to_letters(total_cols - 1),
                    cur_row + 1
                ));
            }
            cur_row += 1;
        }

        let banner_rows = cur_row;
        let header_row_idx = if sh.has_header_row {
            let hdr_font_id = styles.intern_font(FontDef {
                name: spec.font_name.clone(),
                size_tenths_pt: base_tenths,
                bold: true,
                italic: false,
                color_argb: format!("FF{}", palette.header_font),
            });
            let hdr_fill_id = styles.intern_fill(palette.header_fill);
            let hdr_border_id = if style_preset == TableStylePreset::Minimal {
                styles.intern_border(BorderPreset::MinimalHeader(palette.accent_border))
            } else {
                styles.intern_border(BorderPreset::HeaderBox(palette.accent_border))
            };

            for c in 0..total_cols {
                let col_spec = sh.columns.get(c);
                let header_text = col_spec
                    .map(|cs| cs.header.clone())
                    .unwrap_or_else(|| format!("Column {}", c + 1));
                let h_align = col_spec
                    .and_then(|cs| cs.align)
                    .and_then(HAlign::xml_str)
                    .or_else(|| {
                        if col_spec
                            .and_then(|cs| cs.number_format.as_deref())
                            .is_some_and(is_numeric_format_spec)
                        {
                            Some("right")
                        } else {
                            Some("left")
                        }
                    });
                let xf_id = styles.intern_xf(XfKey {
                    num_fmt_id: 0,
                    font_id: hdr_font_id,
                    fill_id: hdr_fill_id,
                    border_id: hdr_border_id,
                    h_align,
                    wrap_text: true,
                });
                let len_hint = visual_char_width(&header_text) + 3;
                grid.insert(
                    (cur_row, c),
                    GridCell {
                        payload: CellPayload::Text(header_text),
                        xf_id,
                        display_len_hint: len_hint,
                    },
                );
            }
            let hr = cur_row;
            cur_row += 1;
            Some(hr)
        } else {
            None
        };

        let data_start_row_idx = cur_row;

        for (data_r_idx, row_cells) in sh.rows.iter().enumerate() {
            let ws_row = data_start_row_idx + data_r_idx;
            let row_is_auto_total = is_auto_total_row(row_cells);

            for c in 0..total_cols {
                let cell_spec = row_cells.get(c).cloned().unwrap_or_else(RichCellSpec::empty);
                let col_spec = sh.columns.get(c);

                let effective_role = cell_spec
                    .role
                    .or(row_is_auto_total.then_some(CellRole::Total))
                    .or_else(|| col_spec.and_then(|cs| cs.role))
                    .unwrap_or_else(|| infer_default_role(&cell_spec.payload, &sh.name, c, col_spec, spec));

                let fmt_spec = cell_spec
                    .number_format
                    .as_deref()
                    .or_else(|| col_spec.and_then(|cs| cs.number_format.as_deref()))
                    .or(match cell_spec.payload {
                        CellPayload::DateSerial(_, default_date_fmt) => Some(default_date_fmt),
                        _ => None,
                    });
                let num_fmt_id = styles.resolve_num_fmt(fmt_spec);

                let bold = cell_spec.bold.unwrap_or(matches!(
                    effective_role,
                    CellRole::Total | CellRole::Header | CellRole::Section
                ));
                let italic = cell_spec.italic.unwrap_or(false);

                let color_argb = if let Some(ref custom) = cell_spec.font_color {
                    custom.clone()
                } else {
                    match effective_role {
                        CellRole::Input | CellRole::Assumption => "FF0000FF".to_string(),
                        CellRole::CrossSheet => "FF008000".to_string(),
                        CellRole::External => "FFFF0000".to_string(),
                        CellRole::Header => format!("FF{}", palette.header_font),
                        _ => "FF000000".to_string(),
                    }
                };

                let fill_argb: Option<&str> = if let Some(ref custom_fill) = cell_spec.fill {
                    Some(custom_fill.as_str())
                } else {
                    match effective_role {
                        CellRole::Assumption => Some("FFF2CC"),
                        CellRole::Total => palette.total_fill,
                        CellRole::Header => palette.header_fill,
                        CellRole::Section => Some(palette.section_fill),
                        _ if zebra_enabled && data_r_idx % 2 == 1 => palette.zebra_fill,
                        _ => None,
                    }
                };

                let border_preset = match effective_role {
                    CellRole::Total => BorderPreset::AccountingTotal(palette.accent_border),
                    CellRole::Header => BorderPreset::HeaderBox(palette.accent_border),
                    _ => BorderPreset::GridThin(palette.grid_border),
                };

                let h_align = cell_spec
                    .align
                    .or_else(|| col_spec.and_then(|cs| cs.align))
                    .and_then(HAlign::xml_str)
                    .or(match &cell_spec.payload {
                        CellPayload::Number(_) | CellPayload::Formula(_) => Some("right"),
                        CellPayload::DateSerial(_, _) | CellPayload::Bool(_) => Some("center"),
                        CellPayload::Text(_) => None,
                        CellPayload::Empty => None,
                    });

                let font_id = styles.intern_font(FontDef {
                    name: spec.font_name.clone(),
                    size_tenths_pt: base_tenths,
                    bold,
                    italic,
                    color_argb,
                });
                let fill_id = styles.intern_fill(fill_argb);
                let border_id = styles.intern_border(border_preset);
                let xf_id = styles.intern_xf(XfKey {
                    num_fmt_id,
                    font_id,
                    fill_id,
                    border_id,
                    h_align,
                    wrap_text: false,
                });

                let display_len_hint = estimate_cell_display_width(&cell_spec.payload, fmt_spec);
                grid.insert(
                    (ws_row, c),
                    GridCell {
                        payload: cell_spec.payload,
                        xf_id,
                        display_len_hint,
                    },
                );
            }
            cur_row += 1;
        }

        positioned_sheets.push(PositionedSheet {
            name: sh.name.clone(),
            spec_idx,
            banner_rows,
            header_row_idx,
            data_start_row_idx,
            total_rows: cur_row.max(1),
            total_cols,
            grid,
            auto_merges,
        });
    }

    // Evaluate all formulas across all sheets for cached `<v>` values & zero-error verification!
    let mut eval_engine = WorkbookEvalEngine::new(&positioned_sheets);
    let mut cached_results: HashMap<(usize, usize, usize), EvalVal> = HashMap::new();

    for (sh_idx, pos_sheet) in positioned_sheets.iter().enumerate() {
        let coords: Vec<(usize, usize, String)> = pos_sheet
            .grid
            .iter()
            .filter_map(|(&(r, c), cell)| match &cell.payload {
                CellPayload::Formula(f) => Some((r, c, f.clone())),
                _ => None,
            })
            .collect();
        for (r, c, f_text) in coords {
            let val = eval_engine.eval_cell(sh_idx, r, c);
            if let EvalVal::Error(code) = val
                && !spec.allow_formula_errors
            {
                let a1 = format!("{}{}", col_index_to_letters(c), r + 1);
                return Err(format!(
                    "formula error `{code}` in `{}`!{a1} (`={f_text}`) — guard zero denominators with `IFERROR` / `IF(den=0,0,...)` and verify cell/sheet references",
                    pos_sheet.name
                ));
            }
            cached_results.insert((sh_idx, r, c), val);
        }
    }

    // Build worksheet XML strings and intern shared strings
    let mut worksheet_xmls = Vec::with_capacity(positioned_sheets.len());
    let mut sheet_summaries = Vec::with_capacity(positioned_sheets.len());
    let mut grand_total_rows = 0usize;
    let mut grand_populated = 0usize;
    let mut grand_formulas = 0usize;
    let mut grand_cached = 0usize;

    for (sh_idx, pos_sh) in positioned_sheets.iter().enumerate() {
        let sh_spec = &spec.sheets[pos_sh.spec_idx];
        let (ws_xml, summary, cached_cnt) = render_worksheet_xml(
            sh_idx,
            pos_sh,
            sh_spec,
            &mut sst,
            &cached_results,
        );
        grand_total_rows += summary.rows;
        grand_populated += summary.populated_cells;
        grand_formulas += summary.formulas;
        grand_cached += cached_cnt;
        worksheet_xmls.push(ws_xml);
        sheet_summaries.push(summary);
    }

    // Assemble ZIP archive in memory and atomically write to disk
    let mut zip_buf = Vec::with_capacity(16 * 1024);
    {
        let cursor = std::io::Cursor::new(&mut zip_buf);
        let mut zip = ZipWriter::new(cursor);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        let include_sst = !sst.strings.is_empty();
        write_zip_str(
            &mut zip,
            "[Content_Types].xml",
            &build_content_types_xml(worksheet_xmls.len(), include_sst),
            opts,
        )?;
        write_zip_str(&mut zip, "_rels/.rels", &build_root_rels_xml(), opts)?;
        write_zip_str(
            &mut zip,
            "xl/workbook.xml",
            &build_workbook_xml(&positioned_sheets),
            opts,
        )?;
        write_zip_str(
            &mut zip,
            "xl/_rels/workbook.xml.rels",
            &build_workbook_rels_xml(worksheet_xmls.len(), include_sst),
            opts,
        )?;
        write_zip_str(&mut zip, "xl/styles.xml", &styles.to_styles_xml(), opts)?;
        write_zip_str(&mut zip, "xl/theme/theme1.xml", OFFICE_THEME_XML, opts)?;
        if include_sst {
            write_zip_str(&mut zip, "xl/sharedStrings.xml", &sst.to_xml(), opts)?;
        }
        for (i, ws_xml) in worksheet_xmls.iter().enumerate() {
            let entry_name = format!("xl/worksheets/sheet{}.xml", i + 1);
            write_zip_str(&mut zip, &entry_name, ws_xml, opts)?;
        }
        write_zip_str(
            &mut zip,
            "docProps/core.xml",
            &build_core_props_xml(spec.title.as_deref(), spec.author.as_deref()),
            opts,
        )?;
        write_zip_str(
            &mut zip,
            "docProps/app.xml",
            &build_app_props_xml(&positioned_sheets),
            opts,
        )?;

        zip.finish()
            .map_err(|e| format!("failed to finalize `.xlsx` ZIP archive: {e}"))?;
    }

    write_atomic(output_path, &zip_buf)?;

    Ok(XlsxBuildReport {
        output_path: output_path.to_path_buf(),
        bytes_written: zip_buf.len(),
        sheet_count: positioned_sheets.len(),
        total_rows: grand_total_rows,
        populated_cells: grand_populated,
        formula_cells: grand_formulas,
        cached_formulas: grand_cached,
        sheets: sheet_summaries,
    })
}

fn is_auto_total_row(row_cells: &[RichCellSpec]) -> bool {
    let has_formula = row_cells
        .iter()
        .any(|c| matches!(c.payload, CellPayload::Formula(_)));
    if !has_formula {
        return false;
    }
    let first_text = row_cells.iter().find_map(|c| match &c.payload {
        CellPayload::Text(s) if !s.trim().is_empty() => Some(s.trim().to_lowercase()),
        _ => None,
    });
    let Some(label) = first_text else {
        return false;
    };
    label.starts_with("total")
        || label.starts_with("grand total")
        || label.starts_with("grand_total")
        || label.starts_with("subtotal")
        || label.starts_with("sub-total")
        || label.starts_with("tổng cộng")
        || label.starts_with("tổng")
        || label.starts_with("cộng")
}

fn infer_default_role(
    payload: &CellPayload,
    sheet_name: &str,
    col_idx: usize,
    col_spec: Option<&ColumnSpec>,
    wb_spec: &WorkbookSpec,
) -> CellRole {
    match payload {
        CellPayload::Formula(f) => {
            if wb_spec.auto_color_formulas {
                if f.contains('[') && f.contains(']') {
                    return CellRole::External;
                }
                if formula_references_another_sheet(f, sheet_name) {
                    return CellRole::CrossSheet;
                }
            }
            CellRole::Formula
        }
        CellPayload::Number(_) if wb_spec.color_code_inputs => {
            // Avoid coloring row index / STT column 0 blue unless explicitly tagged as input
            let is_index_col = col_idx == 0
                && col_spec.is_some_and(|cs| {
                    let h = cs.header.trim().to_lowercase();
                    matches!(h.as_str(), "stt" | "#" | "no" | "no." | "id")
                });
            if is_index_col {
                CellRole::Normal
            } else {
                CellRole::Input
            }
        }
        _ => CellRole::Normal,
    }
}

fn visual_char_width(s: &str) -> usize {
    s.lines()
        .map(|line| {
            line.chars()
                .map(|c| if c as u32 > 0x2E80 { 2 } else { 1 })
                .sum::<usize>()
        })
        .max()
        .unwrap_or(0)
}

fn estimate_cell_display_width(payload: &CellPayload, fmt_spec: Option<&str>) -> usize {
    let extra = if fmt_spec.is_some_and(|f| {
        let l = f.to_ascii_lowercase();
        l.contains("currency") || l.contains("vnd") || l.contains('$') || l.contains('₫')
    }) {
        5
    } else {
        2
    };
    match payload {
        CellPayload::Empty => 0,
        CellPayload::Bool(_) => 7,
        CellPayload::DateSerial(_, fmt) => fmt.len() + 2,
        CellPayload::Number(n) => format_clean_f64(*n).len() + extra + 2,
        CellPayload::Text(s) => visual_char_width(s) + 2,
        CellPayload::Formula(_) => 12 + extra,
    }
}

fn render_worksheet_xml(
    sh_idx: usize,
    pos_sh: &PositionedSheet,
    sh_spec: &SheetSpec,
    sst: &mut SharedStrings,
    cached_results: &HashMap<(usize, usize, usize), EvalVal>,
) -> (String, SheetBuildSummary, usize) {
    let last_col_letters = col_index_to_letters(pos_sh.total_cols.saturating_sub(1));
    let dim_ref = format!("A1:{}{}", last_col_letters, pos_sh.total_rows);

    // Compute auto-fitted column widths considering headers, values, and cached formula outputs
    let mut col_widths = vec![10.0f64; pos_sh.total_cols];
    for (c, col_w) in col_widths.iter_mut().enumerate() {
        if let Some(explicit_w) = sh_spec.columns.get(c).and_then(|cs| cs.width) {
            *col_w = explicit_w.clamp(4.0, 120.0);
            continue;
        }
        let mut max_chars = 10usize;
        for r in 0..pos_sh.total_rows {
            if let Some(cell) = pos_sh.grid.get(&(r, c)) {
                max_chars = max_chars.max(cell.display_len_hint);
                if matches!(cell.payload, CellPayload::Formula(_))
                    && let Some(ev) = cached_results.get(&(sh_idx, r, c))
                    && let Ok(s) = ev.as_string_coerced()
                {
                    max_chars = max_chars.max(visual_char_width(&s) + 6);
                }
            }
        }
        *col_w = (max_chars as f64 * 1.12 + 2.0).clamp(10.0, 56.0);
    }

    let mut xml = String::with_capacity(pos_sh.grid.len() * 64 + 1024);
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>");
    xml.push_str("<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">");

    // 1. <sheetPr>
    if let Some(ref tab_argb) = sh_spec.tab_color {
        xml.push_str(&format!("<sheetPr><tabColor rgb=\"{tab_argb}\"/></sheetPr>"));
    }

    // 2. <dimension>
    xml.push_str(&format!("<dimension ref=\"{dim_ref}\"/>"));

    // 3. <sheetViews> (with optional freeze panes)
    let tab_sel = if sh_idx == 0 { " tabSelected=\"1\"" } else { "" };
    let grid_attr = if sh_spec.show_gridlines {
        ""
    } else {
        " showGridLines=\"0\""
    };
    let default_freeze_rows = if sh_spec.has_header_row {
        pos_sh.banner_rows + 1
    } else {
        0
    };
    let freeze_r = sh_spec
        .freeze_rows
        .unwrap_or(default_freeze_rows)
        .min(pos_sh.total_rows.saturating_sub(1));
    let freeze_c = sh_spec
        .freeze_cols
        .min(pos_sh.total_cols.saturating_sub(1));

    xml.push_str(&format!(
        "<sheetViews><sheetView{tab_sel}{grid_attr} workbookViewId=\"0\">"
    ));
    if freeze_r > 0 || freeze_c > 0 {
        let top_left = format!("{}{}", col_index_to_letters(freeze_c), freeze_r + 1);
        match (freeze_c > 0, freeze_r > 0) {
            (false, true) => {
                xml.push_str(&format!(
                    "<pane ySplit=\"{freeze_r}\" topLeftCell=\"{top_left}\" activePane=\"bottomLeft\" state=\"frozen\"/><selection pane=\"bottomLeft\" activeCell=\"{top_left}\" sqref=\"{top_left}\"/>"
                ));
            }
            (true, false) => {
                xml.push_str(&format!(
                    "<pane xSplit=\"{freeze_c}\" topLeftCell=\"{top_left}\" activePane=\"topRight\" state=\"frozen\"/><selection pane=\"topRight\" activeCell=\"{top_left}\" sqref=\"{top_left}\"/>"
                ));
            }
            (true, true) => {
                xml.push_str(&format!(
                    "<pane xSplit=\"{freeze_c}\" ySplit=\"{freeze_r}\" topLeftCell=\"{top_left}\" activePane=\"bottomRight\" state=\"frozen\"/><selection pane=\"bottomRight\" activeCell=\"{top_left}\" sqref=\"{top_left}\"/>"
                ));
            }
            (false, false) => {}
        }
    }
    xml.push_str("</sheetView></sheetViews>");

    // 4. <sheetFormatPr>
    xml.push_str("<sheetFormatPr defaultRowHeight=\"18\"/>");

    // 5. <cols>
    xml.push_str("<cols>");
    for (c, &w) in col_widths.iter().enumerate() {
        let col_1 = c + 1;
        xml.push_str(&format!(
            "<col min=\"{col_1}\" max=\"{col_1}\" width=\"{w:.2}\" customWidth=\"1\"/>"
        ));
    }
    xml.push_str("</cols>");

    // 6. <sheetData>
    xml.push_str("<sheetData>");
    let mut populated_cells = 0usize;
    let mut formula_cells = 0usize;
    let mut cached_formulas = 0usize;

    for r in 0..pos_sh.total_rows {
        let row_1 = r + 1;
        let row_ht_attr = if r == 0 && sh_spec.title.is_some() {
            " ht=\"26\" customHeight=\"1\""
        } else if pos_sh.header_row_idx == Some(r) {
            " ht=\"24\" customHeight=\"1\""
        } else {
            " ht=\"19\" customHeight=\"1\""
        };
        xml.push_str(&format!("<row r=\"{row_1}\"{row_ht_attr}>"));

        for c in 0..pos_sh.total_cols {
            let Some(cell) = pos_sh.grid.get(&(r, c)) else {
                continue;
            };
            let cell_ref = format!("{}{row_1}", col_index_to_letters(c));
            let s_attr = if cell.xf_id > 0 {
                format!(" s=\"{}\"", cell.xf_id)
            } else {
                String::new()
            };

            match &cell.payload {
                CellPayload::Empty => {
                    if cell.xf_id > 0 {
                        xml.push_str(&format!("<c r=\"{cell_ref}\"{s_attr}/>"));
                    }
                }
                CellPayload::Number(n) | CellPayload::DateSerial(n, _) => {
                    populated_cells += 1;
                    xml.push_str(&format!(
                        "<c r=\"{cell_ref}\"{s_attr}><v>{}</v></c>",
                        format_clean_f64(*n)
                    ));
                }
                CellPayload::Bool(b) => {
                    populated_cells += 1;
                    let v = if *b { "1" } else { "0" };
                    xml.push_str(&format!("<c r=\"{cell_ref}\"{s_attr} t=\"b\"><v>{v}</v></c>"));
                }
                CellPayload::Text(s) => {
                    populated_cells += 1;
                    let ss_idx = sst.intern(s);
                    xml.push_str(&format!(
                        "<c r=\"{cell_ref}\"{s_attr} t=\"s\"><v>{ss_idx}</v></c>"
                    ));
                }
                CellPayload::Formula(f_expr) => {
                    populated_cells += 1;
                    formula_cells += 1;
                    let escaped_f = escape_xml_text(f_expr);
                    match cached_results.get(&(sh_idx, r, c)) {
                        Some(EvalVal::Number(n)) => {
                            cached_formulas += 1;
                            xml.push_str(&format!(
                                "<c r=\"{cell_ref}\"{s_attr}><f>{escaped_f}</f><v>{}</v></c>",
                                format_clean_f64(*n)
                            ));
                        }
                        Some(EvalVal::Empty) => {
                            cached_formulas += 1;
                            xml.push_str(&format!(
                                "<c r=\"{cell_ref}\"{s_attr}><f>{escaped_f}</f><v>0</v></c>"
                            ));
                        }
                        Some(EvalVal::Bool(b)) => {
                            cached_formulas += 1;
                            let v = if *b { "1" } else { "0" };
                            xml.push_str(&format!(
                                "<c r=\"{cell_ref}\"{s_attr} t=\"b\"><f>{escaped_f}</f><v>{v}</v></c>"
                            ));
                        }
                        Some(EvalVal::Text(s)) => {
                            cached_formulas += 1;
                            xml.push_str(&format!(
                                "<c r=\"{cell_ref}\"{s_attr} t=\"str\"><f>{escaped_f}</f><v>{}</v></c>",
                                escape_xml_text(&sanitize_xml_chars(s))
                            ));
                        }
                        Some(EvalVal::Error(code)) => {
                            cached_formulas += 1;
                            xml.push_str(&format!(
                                "<c r=\"{cell_ref}\"{s_attr} t=\"e\"><f>{escaped_f}</f><v>{}</v></c>",
                                escape_xml_text(code)
                            ));
                        }
                        None => {
                            xml.push_str(&format!(
                                "<c r=\"{cell_ref}\"{s_attr}><f>{escaped_f}</f></c>"
                            ));
                        }
                    }
                }
            }
        }
        xml.push_str("</row>");
    }
    xml.push_str("</sheetData>");

    // 7. <autoFilter> (must precede <mergeCells> in ECMA-376 CT_Worksheet sequence)
    if sh_spec.autofilter
        && let Some(hdr_r) = pos_sh.header_row_idx
        && pos_sh.total_rows > hdr_r + 1
    {
        let af_ref = format!(
            "A{}:{}{}",
            hdr_r + 1,
            last_col_letters,
            pos_sh.total_rows
        );
        xml.push_str(&format!("<autoFilter ref=\"{af_ref}\"/>"));
    }

    // 8. <mergeCells>
    let mut all_merges = pos_sh.auto_merges.clone();
    for m in &sh_spec.merges {
        if !all_merges.contains(m) {
            all_merges.push(m.clone());
        }
    }
    if !all_merges.is_empty() {
        xml.push_str(&format!("<mergeCells count=\"{}\">", all_merges.len()));
        for m in &all_merges {
            xml.push_str(&format!("<mergeCell ref=\"{}\"/>", escape_xml_attr(m)));
        }
        xml.push_str("</mergeCells>");
    }

    // 9. <pageMargins>
    xml.push_str("<pageMargins left=\"0.7\" right=\"0.7\" top=\"0.75\" bottom=\"0.75\" header=\"0.3\" footer=\"0.3\"/>");
    xml.push_str("</worksheet>");

    let summary = SheetBuildSummary {
        name: pos_sh.name.clone(),
        rows: pos_sh.total_rows.saturating_sub(pos_sh.data_start_row_idx),
        cols: pos_sh.total_cols,
        populated_cells,
        formulas: formula_cells,
    };

    (xml, summary, cached_formulas)
}

fn format_clean_f64(n: f64) -> String {
    if n == 0.0 {
        return "0".to_string();
    }
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        let s = format!("{n:.12}");
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        if trimmed == "-0" || trimmed.is_empty() {
            "0".to_string()
        } else {
            trimmed.to_string()
        }
    }
}

fn sanitize_xml_chars(raw: &str) -> String {
    raw.chars()
        .filter(|&c| matches!(c, '\t' | '\n' | '\r') || (c as u32) >= 0x20)
        .collect()
}

fn escape_xml_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
    out
}

fn escape_xml_attr(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

fn build_content_types_xml(sheet_count: usize, include_sst: bool) -> String {
    let mut xml = String::with_capacity(1024);
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>");
    xml.push_str("<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">");
    xml.push_str("<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>");
    xml.push_str("<Default Extension=\"xml\" ContentType=\"application/xml\"/>");
    xml.push_str("<Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>");
    for i in 1..=sheet_count {
        xml.push_str(&format!(
            "<Override PartName=\"/xl/worksheets/sheet{i}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>"
        ));
    }
    xml.push_str("<Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>");
    xml.push_str("<Override PartName=\"/xl/theme/theme1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.theme+xml\"/>");
    if include_sst {
        xml.push_str("<Override PartName=\"/xl/sharedStrings.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml\"/>");
    }
    xml.push_str("<Override PartName=\"/docProps/core.xml\" ContentType=\"application/vnd.openxmlformats-package.core-properties+xml\"/>");
    xml.push_str("<Override PartName=\"/docProps/app.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.extended-properties+xml\"/>");
    xml.push_str("</Types>");
    xml
}

fn build_root_rels_xml() -> String {
    concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>",
        "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
        "<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/>",
        "<Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties\" Target=\"docProps/core.xml\"/>",
        "<Relationship Id=\"rId3\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties\" Target=\"docProps/app.xml\"/>",
        "</Relationships>"
    )
    .to_string()
}

fn build_workbook_xml(sheets: &[PositionedSheet]) -> String {
    let mut xml = String::with_capacity(512);
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>");
    xml.push_str("<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">");
    xml.push_str("<fileVersion appName=\"xl\" lastEdited=\"7\" lowestEdited=\"7\" rupBuild=\"24729\"/>");
    xml.push_str("<workbookPr/>");
    xml.push_str("<bookViews><workbookView activeTab=\"0\"/></bookViews>");
    xml.push_str("<sheets>");
    for (idx, sh) in sheets.iter().enumerate() {
        let id = idx + 1;
        xml.push_str(&format!(
            "<sheet name=\"{}\" sheetId=\"{id}\" r:id=\"rId{id}\"/>",
            escape_xml_attr(&sh.name)
        ));
    }
    xml.push_str("</sheets>");
    xml.push_str("<calcPr calcId=\"191029\"/>");
    xml.push_str("</workbook>");
    xml
}

fn build_workbook_rels_xml(sheet_count: usize, include_sst: bool) -> String {
    let mut xml = String::with_capacity(512);
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>");
    xml.push_str("<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">");
    for i in 1..=sheet_count {
        xml.push_str(&format!(
            "<Relationship Id=\"rId{i}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{i}.xml\"/>"
        ));
    }
    let styles_rid = sheet_count + 1;
    let theme_rid = sheet_count + 2;
    xml.push_str(&format!(
        "<Relationship Id=\"rId{styles_rid}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/>"
    ));
    xml.push_str(&format!(
        "<Relationship Id=\"rId{theme_rid}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme\" Target=\"theme/theme1.xml\"/>"
    ));
    if include_sst {
        let sst_rid = sheet_count + 3;
        xml.push_str(&format!(
            "<Relationship Id=\"rId{sst_rid}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings\" Target=\"sharedStrings.xml\"/>"
        ));
    }
    xml.push_str("</Relationships>");
    xml
}

fn build_core_props_xml(title: Option<&str>, author: Option<&str>) -> String {
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let title_tag = title
        .filter(|s| !s.is_empty())
        .map(|t| format!("<dc:title>{}</dc:title>", escape_xml_text(t)))
        .unwrap_or_default();
    let creator = escape_xml_text(author.unwrap_or("Enterprise AI Agent"));
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <cp:coreProperties xmlns:cp=\"http://schemas.openxmlformats.org/package/2006/metadata/core-properties\" \
          xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
          xmlns:dcterms=\"http://purl.org/dc/terms/\" \
          xmlns:dcmitype=\"http://purl.org/dc/dcmitype/\" \
          xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\
          {title_tag}\
          <dc:creator>{creator}</dc:creator>\
          <dcterms:created xsi:type=\"dcterms:W3CDTF\">{now}</dcterms:created>\
          <dcterms:modified xsi:type=\"dcterms:W3CDTF\">{now}</dcterms:modified>\
        </cp:coreProperties>"
    )
}

fn build_app_props_xml(sheets: &[PositionedSheet]) -> String {
    let mut xml = String::with_capacity(512);
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>");
    xml.push_str("<Properties xmlns=\"http://schemas.openxmlformats.org/officeDocument/2006/extended-properties\" xmlns:vt=\"http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes\">");
    xml.push_str("<Application>Enterprise AI Agent</Application>");
    xml.push_str(&format!(
        "<HeadingPairs><vt:vector size=\"2\" baseType=\"variant\"><vt:variant><vt:lpstr>Worksheets</vt:lpstr></vt:variant><vt:variant><vt:i4>{}</vt:i4></vt:variant></vt:vector></HeadingPairs>",
        sheets.len()
    ));
    xml.push_str(&format!(
        "<TitlesOfParts><vt:vector size=\"{}\" baseType=\"lpstr\">",
        sheets.len()
    ));
    for sh in sheets {
        xml.push_str(&format!("<vt:lpstr>{}</vt:lpstr>", escape_xml_text(&sh.name)));
    }
    xml.push_str("</vt:vector></TitlesOfParts></Properties>");
    xml
}

const OFFICE_THEME_XML: &str = concat!(
    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>",
    "<a:theme xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" name=\"Office Theme\">",
    "<a:themeElements>",
    "<a:clrScheme name=\"Office\">",
    "<a:dk1><a:sysClr val=\"windowText\" lastClr=\"000000\"/></a:dk1>",
    "<a:lt1><a:sysClr val=\"window\" lastClr=\"FFFFFF\"/></a:lt1>",
    "<a:dk2><a:srgbClr val=\"1F4E78\"/></a:dk2>",
    "<a:lt2><a:srgbClr val=\"E7E6E6\"/></a:lt2>",
    "<a:accent1><a:srgbClr val=\"2F5597\"/></a:accent1>",
    "<a:accent2><a:srgbClr val=\"ED7D31\"/></a:accent2>",
    "<a:accent3><a:srgbClr val=\"A5A5A5\"/></a:accent3>",
    "<a:accent4><a:srgbClr val=\"FFC000\"/></a:accent4>",
    "<a:accent5><a:srgbClr val=\"5B9BD5\"/></a:accent5>",
    "<a:accent6><a:srgbClr val=\"70AD47\"/></a:accent6>",
    "<a:hlink><a:srgbClr val=\"0563C1\"/></a:hlink>",
    "<a:folHlink><a:srgbClr val=\"954F72\"/></a:folHlink>",
    "</a:clrScheme>",
    "<a:fontScheme name=\"Office\">",
    "<a:majorFont><a:latin typeface=\"Arial\"/><a:ea typeface=\"\"/><a:cs typeface=\"\"/></a:majorFont>",
    "<a:minorFont><a:latin typeface=\"Arial\"/><a:ea typeface=\"\"/><a:cs typeface=\"\"/></a:minorFont>",
    "</a:fontScheme>",
    "<a:fmtScheme name=\"Office\">",
    "<a:fillStyleLst><a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill><a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill><a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill></a:fillStyleLst>",
    "<a:lnStyleLst><a:ln w=\"9525\"><a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill></a:ln><a:ln w=\"19050\"><a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill></a:ln><a:ln w=\"25400\"><a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill></a:ln></a:lnStyleLst>",
    "<a:effectStyleLst><a:effectStyle><a:effectLst/></a:effectStyle><a:effectStyle><a:effectLst/></a:effectStyle><a:effectStyle><a:effectLst/></a:effectStyle></a:effectStyleLst>",
    "<a:bgFillStyleLst><a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill><a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill><a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill></a:bgFillStyleLst>",
    "</a:fmtScheme>",
    "</a:themeElements>",
    "</a:theme>"
);

fn write_zip_str<W: Write + std::io::Seek>(
    zip: &mut ZipWriter<W>,
    name: &str,
    content: &str,
    opts: SimpleFileOptions,
) -> std::result::Result<(), String> {
    zip.start_file(name, opts)
        .map_err(|e| format!("failed to create ZIP entry `{name}`: {e}"))?;
    zip.write_all(content.as_bytes())
        .map_err(|e| format!("failed to write ZIP entry `{name}`: {e}"))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::result::Result<(), String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("output.xlsx");
    let tmp_path = parent.join(format!(
        ".{file_name}.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let mut f = File::create(&tmp_path)
        .map_err(|e| format!("failed to create temp file `{}`: {e}", tmp_path.display()))?;
    if let Err(e) = f.write_all(bytes).and_then(|_| f.sync_all()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "failed to write temp xlsx `{}`: {e}",
            tmp_path.display()
        ));
    }
    drop(f);
    if let Err(rename_err) = fs::rename(&tmp_path, path) {
        if path.exists() {
            let _ = fs::remove_file(path);
            if let Err(e2) = fs::rename(&tmp_path, path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(format!(
                    "failed to move generated xlsx into `{}`: {e2} (initial: {rename_err})",
                    path.display()
                ));
            }
        } else {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!(
                "failed to move generated xlsx into `{}`: {rename_err}",
                path.display()
            ));
        }
    }
    Ok(())
}

/// Tool specification for stateless atomic `.xlsx` patching (`doc__xlsx_patch`).
pub fn xlsx_patch_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "doc__xlsx_patch".to_string(),
        description: "Stateless path-based atomic `.xlsx` patcher: update cells or 2D ranges using `'Sheet Name'!A1` / `Sheet1!A1:C5` (also accepts optional `sheet` fallback without failing), add new sheets, rename sheets, and set Excel formulas with automatic cached `<v>` evaluation and zero-error audit. Writes atomically and verifies via `doc__xlsx_audit` before returning ok.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path to the existing `.xlsx` workbook inside `<workspace>`"
                },
                "output_path": {
                    "type": "string",
                    "description": "Optional destination `.xlsx` path inside `<workspace>` (defaults to atomic in-place update of `path`)"
                },
                "updates": {
                    "type": "array",
                    "description": "List of cell/range updates: `{ range: \"'Sheet 1'!A1\" | \"A1:C3\", sheet?: \"Sheet 1\", value?: scalar | rich_cell, values?: [[scalar]], formula?: \"=SUM(B2:B5)\" }`",
                    "items": { "type": "object" }
                },
                "add_sheets": {
                    "type": "array",
                    "description": "Optional list of new sheet specs `{ name, headers?, columns?, rows: [[...]] }` to append",
                    "items": { "type": "object" }
                },
                "rename_sheets": {
                    "type": "array",
                    "description": "Optional list of `{ from: \"OldName\", to: \"NewName\" }` sheet renames",
                    "items": { "type": "object" }
                }
            },
            "required": ["path"]
        }),
    }
}

/// Executes `doc__xlsx_patch` with atomic save + `doc__xlsx_audit` deliverable verification.
pub fn execute_xlsx_patch_tool(
    workspace: Option<&Path>,
    args: &Value,
) -> std::result::Result<String, String> {
    let raw_path = args
        .get("path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing `path` argument for `doc__xlsx_patch`".to_string())?;
    let src_path = resolve_input_path(workspace, raw_path);
    if !src_path.is_file() {
        return Err(format!("source .xlsx not found: `{}`", src_path.display()));
    }

    let raw_out = args
        .get("output_path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(raw_path);
    let out_path = resolve_and_prepare_output_path(workspace, raw_out)?;

    let mut spec = load_xlsx_into_workbook_spec(&src_path)?;
    let mut cells_updated = 0usize;
    let mut sheets_added = 0usize;
    let mut sheets_renamed = 0usize;

    // 1. Rename sheets
    if let Some(renames) = args.get("rename_sheets").and_then(Value::as_array) {
        for (idx, item) in renames.iter().enumerate() {
            let from = item
                .get("from")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("`rename_sheets[{idx}].from` must be a non-empty string"))?;
            let to = item
                .get("to")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("`rename_sheets[{idx}].to` must be a non-empty string"))?;
            let target = spec
                .sheets
                .iter_mut()
                .find(|s| s.name.eq_ignore_ascii_case(from))
                .ok_or_else(|| format!("sheet `{from}` not found for rename"))?;
            target.name = to.to_string();
            sheets_renamed += 1;
        }
    }

    // 2. Add sheets
    if let Some(add_arr) = args.get("add_sheets").and_then(Value::as_array) {
        let mut used_names_lower: HashSet<String> = spec
            .sheets
            .iter()
            .map(|s| s.name.to_ascii_lowercase())
            .collect();
        for (idx, sh_val) in add_arr.iter().enumerate() {
            let new_sheet = parse_single_sheet_spec(
                sh_val,
                spec.sheets.len() + idx,
                &mut used_names_lower,
                false,
            )?;
            spec.sheets.push(new_sheet);
            sheets_added += 1;
        }
    }

    // 3. Apply cell / range / formula updates
    if let Some(updates) = args.get("updates").and_then(Value::as_array) {
        for (u_idx, upd) in updates.iter().enumerate() {
            let Some(obj) = upd.as_object() else {
                return Err(format!("`updates[{u_idx}]` must be a JSON object"));
            };
            let raw_range = obj
                .get("range")
                .or_else(|| obj.get("cell"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("`updates[{u_idx}]` missing `range` (e.g. `'Sheet1'!A1`)"))?;
            let fallback_sheet = obj
                .get("sheet")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let (sheet_name_opt, a1_part) = split_sheet_and_range(raw_range);
            let effective_sheet_name = sheet_name_opt.or(fallback_sheet);

            let sheet_idx = if let Some(target_name) = effective_sheet_name {
                spec.sheets
                    .iter()
                    .position(|s| s.name.eq_ignore_ascii_case(target_name))
                    .ok_or_else(|| {
                        let available: Vec<&str> =
                            spec.sheets.iter().map(|s| s.name.as_str()).collect();
                        format!(
                            "`updates[{u_idx}]` references unknown sheet `{target_name}` (available: {})",
                            available.join(", ")
                        )
                    })?
            } else if !spec.sheets.is_empty() {
                0
            } else {
                return Err("workbook has no sheets to update".to_string());
            };

            let start_coord_str = a1_part.split(':').next().unwrap_or(a1_part).trim();
            let (start_col, start_row) = parse_a1_coord(start_coord_str).ok_or_else(|| {
                format!(
                    "`updates[{u_idx}]` has invalid A1 coordinate `{start_coord_str}` in `{raw_range}`"
                )
            })?;

            let sheet = &mut spec.sheets[sheet_idx];
            flatten_sheet_to_grid(sheet);

            if let Some(matrix) = obj.get("values").and_then(Value::as_array) {
                for (r_off, row_val) in matrix.iter().enumerate() {
                    let row_cells = row_val.as_array().ok_or_else(|| {
                        format!("`updates[{u_idx}].values[{r_off}]` must be an array of cell values")
                    })?;
                    let r = start_row + r_off;
                    ensure_sheet_grid_size(sheet, r + 1, start_col + row_cells.len());
                    for (c_off, cell_val) in row_cells.iter().enumerate() {
                        let c = start_col + c_off;
                        let loc = format!("{}!{}{}", sheet.name, col_index_to_letters(c), r + 1);
                        sheet.rows[r][c] = parse_cell_spec(cell_val, None, &loc, false)?;
                        cells_updated += 1;
                    }
                }
            } else if let Some(formula_str) = obj.get("formula").and_then(Value::as_str) {
                let normalized = if formula_str.trim().starts_with('=') {
                    formula_str.trim().to_string()
                } else {
                    format!("={}", formula_str.trim())
                };
                ensure_sheet_grid_size(sheet, start_row + 1, start_col + 1);
                let loc = format!(
                    "{}!{}{}",
                    sheet.name,
                    col_index_to_letters(start_col),
                    start_row + 1
                );
                sheet.rows[start_row][start_col] =
                    parse_cell_spec(&Value::String(normalized), None, &loc, false)?;
                cells_updated += 1;
            } else if let Some(val) = obj.get("value") {
                ensure_sheet_grid_size(sheet, start_row + 1, start_col + 1);
                let loc = format!(
                    "{}!{}{}",
                    sheet.name,
                    col_index_to_letters(start_col),
                    start_row + 1
                );
                sheet.rows[start_row][start_col] = parse_cell_spec(val, None, &loc, false)?;
                cells_updated += 1;
            } else {
                return Err(format!(
                    "`updates[{u_idx}]` must specify one of `value`, `values`, or `formula`"
                ));
            }
        }
    }

    if cells_updated == 0 && sheets_added == 0 && sheets_renamed == 0 {
        return Err(
            "`doc__xlsx_patch` requires at least one of: `updates`, `add_sheets`, or `rename_sheets`"
                .to_string(),
        );
    }

    let report = build_xlsx_from_spec(&spec, &out_path)?;
    crate::verifier::verify_deliverable_file(&report.output_path)?;

    Ok(json!({
        "ok": true,
        "output_path": report.output_path.to_string_lossy(),
        "bytes_written": report.bytes_written,
        "sheet_count": report.sheet_count,
        "cells_updated": cells_updated,
        "sheets_added": sheets_added,
        "sheets_renamed": sheets_renamed,
        "formula_cells": report.formula_cells,
        "cached_formulas": report.cached_formulas,
        "verified": true,
    })
    .to_string())
}

fn split_sheet_and_range(raw: &str) -> (Option<&str>, &str) {
    let trimmed = raw.trim();
    if let Some(bang) = trimmed.rfind('!') {
        let raw_sheet = trimmed[..bang].trim();
        let a1 = trimmed[bang + 1..].trim();
        let sheet = raw_sheet
            .strip_prefix('\'')
            .and_then(|s| s.strip_suffix('\''))
            .unwrap_or(raw_sheet)
            .trim();
        let sheet_opt = (!sheet.is_empty()).then_some(sheet);
        (sheet_opt, a1)
    } else {
        (None, trimmed)
    }
}

fn flatten_sheet_to_grid(sheet: &mut SheetSpec) {
    if sheet.has_header_row && !sheet.columns.is_empty() {
        let header_row: Vec<RichCellSpec> = sheet
            .columns
            .iter()
            .map(|c| RichCellSpec {
                payload: CellPayload::Text(c.header.clone()),
                bold: Some(true),
                ..RichCellSpec::empty()
            })
            .collect();
        sheet.rows.insert(0, header_row);
        sheet.columns.clear();
        sheet.has_header_row = false;
    }
    if let Some(sub) = sheet.subtitle.take() {
        sheet.rows.insert(
            0,
            vec![RichCellSpec {
                payload: CellPayload::Text(sub),
                ..RichCellSpec::empty()
            }],
        );
    }
    if let Some(title) = sheet.title.take() {
        sheet.rows.insert(
            0,
            vec![RichCellSpec {
                payload: CellPayload::Text(title),
                bold: Some(true),
                ..RichCellSpec::empty()
            }],
        );
    }
}

fn ensure_sheet_grid_size(sheet: &mut SheetSpec, min_rows: usize, min_cols: usize) {
    while sheet.rows.len() < min_rows {
        sheet.rows.push(Vec::new());
    }
    for row in &mut sheet.rows {
        while row.len() < min_cols {
            row.push(RichCellSpec::empty());
        }
    }
}

fn load_xlsx_into_workbook_spec(path: &Path) -> std::result::Result<WorkbookSpec, String> {
    use std::io::Read;
    let file = File::open(path)
        .map_err(|e| format!("failed to open `{}`: {e}", path.display()))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| format!("`{}` is not a valid .xlsx ZIP archive: {e}", path.display()))?;

    let read_opt = |arch: &mut zip::ZipArchive<File>, name: &str| -> Option<String> {
        let mut entry = arch.by_name(name).ok()?;
        let mut buf = Vec::new();
        entry.read_to_end(&mut buf).ok()?;
        String::from_utf8(buf).ok()
    };

    let wb_xml = read_opt(&mut archive, "xl/workbook.xml")
        .ok_or_else(|| "missing `xl/workbook.xml`".to_string())?;
    let rels_xml = read_opt(&mut archive, "xl/_rels/workbook.xml.rels").unwrap_or_default();
    let shared_xml = read_opt(&mut archive, "xl/sharedStrings.xml").unwrap_or_default();

    let shared_strings = parse_shared_strings_simple(&shared_xml);
    let rel_targets = parse_workbook_rels_simple(&rels_xml);
    let sheet_entries = parse_workbook_sheets_simple(&wb_xml);

    let mut sheets = Vec::new();
    for (idx, (sheet_name, rid)) in sheet_entries.into_iter().enumerate() {
        let target = rel_targets
            .get(&rid)
            .cloned()
            .unwrap_or_else(|| format!("worksheets/sheet{}.xml", idx + 1));
        let full_target = if target.starts_with("xl/") {
            target
        } else {
            format!("xl/{}", target.trim_start_matches('/'))
        };
        let ws_xml = read_opt(&mut archive, &full_target).unwrap_or_default();
        let rows = parse_worksheet_cells_simple(&ws_xml, &shared_strings);
        sheets.push(SheetSpec {
            name: sheet_name,
            title: None,
            subtitle: None,
            columns: Vec::new(),
            has_header_row: false,
            rows,
            freeze_rows: None,
            freeze_cols: 0,
            autofilter: false,
            table_style: None,
            zebra_stripes: None,
            show_gridlines: true,
            tab_color: None,
            merges: Vec::new(),
        });
    }

    if sheets.is_empty() {
        return Err(format!("workbook `{}` contains 0 sheets", path.display()));
    }

    Ok(WorkbookSpec {
        title: None,
        author: None,
        font_name: "Arial".to_string(),
        font_size_pt: 10.0,
        table_style: TableStylePreset::Navy,
        auto_color_formulas: true,
        color_code_inputs: false,
        allow_placeholders: false,
        allow_formula_errors: false,
        sheets,
    })
}

fn parse_shared_strings_simple(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    while let Some(si_rel) = xml[cursor..].find("<si") {
        let si_start = cursor + si_rel;
        let Some(close_rel) = xml[si_start..].find("</si>") else {
            break;
        };
        let si_block = &xml[si_start..si_start + close_rel];
        let mut text = String::new();
        let mut t_cur = 0usize;
        while let Some(t_rel) = si_block[t_cur..].find("<t") {
            let t_start = t_cur + t_rel;
            let Some(gt_rel) = si_block[t_start..].find('>') else {
                break;
            };
            let content_start = t_start + gt_rel + 1;
            if si_block[t_start..content_start].ends_with("/>") {
                t_cur = content_start;
                continue;
            }
            let Some(t_end_rel) = si_block[content_start..].find("</t>") else {
                break;
            };
            text.push_str(&unescape_xml_basic(
                &si_block[content_start..content_start + t_end_rel],
            ));
            t_cur = content_start + t_end_rel + 4;
        }
        out.push(text);
        cursor = si_start + close_rel + 5;
    }
    out
}

fn parse_workbook_rels_simple(xml: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut cursor = 0usize;
    while let Some(rel) = xml[cursor..].find("<Relationship ") {
        let start = cursor + rel;
        let Some(gt) = xml[start..].find('>') else {
            break;
        };
        let tag = &xml[start..=start + gt];
        if let (Some(id), Some(target)) = (
            extract_xml_attr_simple(tag, "Id"),
            extract_xml_attr_simple(tag, "Target"),
        ) {
            map.insert(id, target);
        }
        cursor = start + gt + 1;
    }
    map
}

fn parse_workbook_sheets_simple(xml: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    while let Some(rel) = xml[cursor..].find("<sheet ") {
        let start = cursor + rel;
        let Some(gt) = xml[start..].find('>') else {
            break;
        };
        let tag = &xml[start..=start + gt];
        if let Some(name) = extract_xml_attr_simple(tag, "name") {
            let rid = extract_xml_attr_simple(tag, "r:id").unwrap_or_default();
            out.push((unescape_xml_basic(&name), rid));
        }
        cursor = start + gt + 1;
    }
    out
}

fn parse_worksheet_cells_simple(xml: &str, shared_strings: &[String]) -> Vec<Vec<RichCellSpec>> {
    let mut coords: Vec<(usize, usize, RichCellSpec)> = Vec::new();
    let mut max_row = 0usize;
    let mut max_col = 0usize;
    let mut cursor = 0usize;

    while let Some(rel) = xml[cursor..].find("<c ") {
        let start = cursor + rel;
        let Some(gt_rel) = xml[start..].find('>') else {
            break;
        };
        let open_end = start + gt_rel + 1;
        let open_tag = &xml[start..open_end];
        let is_self_closing = open_tag.ends_with("/>");
        let inner = if is_self_closing {
            cursor = open_end;
            ""
        } else if let Some(close_rel) = xml[open_end..].find("</c>") {
            let s = &xml[open_end..open_end + close_rel];
            cursor = open_end + close_rel + 4;
            s
        } else {
            cursor = open_end;
            ""
        };

        let Some(r_attr) = extract_xml_attr_simple(open_tag, "r") else {
            continue;
        };
        let Some((col, row)) = parse_a1_coord(&r_attr) else {
            continue;
        };
        let cell_type = extract_xml_attr_simple(open_tag, "t").unwrap_or_default();

        let payload = if let Some(f_inner) = extract_tag_inner_simple(inner, "f") {
            let cleaned = unescape_xml_basic(&f_inner);
            CellPayload::Formula(cleaned.trim_start_matches('=').to_string())
        } else if cell_type == "s" {
            let idx = extract_tag_inner_simple(inner, "v")
                .and_then(|v| v.trim().parse::<usize>().ok());
            match idx.and_then(|i| shared_strings.get(i)) {
                Some(s) => CellPayload::Text(s.clone()),
                None => CellPayload::Empty,
            }
        } else if cell_type == "inlineStr" {
            let t = extract_tag_inner_simple(inner, "t")
                .map(|s| unescape_xml_basic(&s))
                .unwrap_or_default();
            CellPayload::Text(t)
        } else if cell_type == "str" {
            let v = extract_tag_inner_simple(inner, "v")
                .map(|s| unescape_xml_basic(&s))
                .unwrap_or_default();
            CellPayload::Text(v)
        } else if cell_type == "b" {
            let b = extract_tag_inner_simple(inner, "v")
                .is_some_and(|v| v.trim() == "1" || v.trim().eq_ignore_ascii_case("true"));
            CellPayload::Bool(b)
        } else if let Some(v_raw) = extract_tag_inner_simple(inner, "v") {
            if let Ok(num) = v_raw.trim().parse::<f64>() {
                CellPayload::Number(num)
            } else {
                CellPayload::Text(unescape_xml_basic(&v_raw))
            }
        } else {
            CellPayload::Empty
        };

        if !matches!(payload, CellPayload::Empty) {
            max_row = max_row.max(row + 1);
            max_col = max_col.max(col + 1);
            coords.push((
                row,
                col,
                RichCellSpec {
                    payload,
                    ..RichCellSpec::empty()
                },
            ));
        }
    }

    let mut rows = vec![vec![RichCellSpec::empty(); max_col]; max_row];
    for (r, c, cell) in coords {
        rows[r][c] = cell;
    }
    rows
}

fn extract_xml_attr_simple(tag: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=\"");
    let pos = tag.find(&needle)?;
    let rest = &tag[pos + needle.len()..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn extract_tag_inner_simple(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let start = xml.find(&open)?;
    let next_b = xml.as_bytes().get(start + open.len()).copied();
    if !matches!(next_b, Some(b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/')) {
        return None;
    }
    let gt = xml[start..].find('>')?;
    let content_start = start + gt + 1;
    if xml[start..content_start].ends_with("/>") {
        return Some(String::new());
    }
    let close = format!("</{tag}>");
    let end_rel = xml[content_start..].find(&close)?;
    Some(xml[content_start..content_start + end_rel].to_string())
}

fn unescape_xml_basic(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc_tools::execute_doc_tool;
    use std::io::Read;
    use tempfile::TempDir;
    use zip::ZipArchive;

    #[test]
    fn excel_serial_date_matches_anthropic_45337_reference_and_1900_leap_bug() {
        let d_2024 = NaiveDate::from_ymd_opt(2024, 2, 15).unwrap();
        assert_eq!(naive_date_to_excel_serial(d_2024), Some(45_337.0));

        let d_jan1 = NaiveDate::from_ymd_opt(1900, 1, 1).unwrap();
        assert_eq!(naive_date_to_excel_serial(d_jan1), Some(1.0));

        let d_feb28 = NaiveDate::from_ymd_opt(1900, 2, 28).unwrap();
        assert_eq!(naive_date_to_excel_serial(d_feb28), Some(59.0));

        let d_mar1 = NaiveDate::from_ymd_opt(1900, 3, 1).unwrap();
        assert_eq!(naive_date_to_excel_serial(d_mar1), Some(61.0));
    }

    #[test]
    fn number_stored_as_text_detector_preserves_4digit_years_and_leading_zero_codes() {
        assert!(is_number_stored_as_text("81.73"));
        assert!(is_number_stored_as_text("-500.25"));
        assert!(is_number_stored_as_text("1,250.50"));
        assert!(is_number_stored_as_text("42"));
        assert!(!is_number_stored_as_text("2026")); // Anthropic financial year-as-text rule
        assert!(!is_number_stored_as_text("1999"));
        assert!(!is_number_stored_as_text("00123")); // Leading-zero code/ID
        assert!(!is_number_stored_as_text("0912345678"));
        assert!(!is_number_stored_as_text("Revenue"));
    }

    #[test]
    fn prevalidates_historical_gridcraft_misuse_patterns() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path();

        // 1. Unexpected "sheet" key on grid__write_range (Jobs c56523c5, 75983ac4)
        let err_sheet = prevalidate_gridcraft_tool_args(
            "grid__write_range",
            &json!({ "sheet": "Summary", "range": "A1:B2", "values": [[1, 2]] }),
            Some(ws),
        )
        .unwrap_err();
        assert!(err_sheet.contains("Summary!A1"));

        // 2. Nested 3D array in values (Job c56523c5 /values/37/4)
        let err_nested = prevalidate_gridcraft_tool_args(
            "grid__write_range",
            &json!({ "range": "A1:B1", "values": [["ok", ["nested"]]] }),
            Some(ws),
        )
        .unwrap_err();
        assert!(err_nested.contains("nested array"));

        // 3. Unescaped Unicode en-dash after '=' in formula (Job c56523c5)
        let err_unicode = prevalidate_gridcraft_tool_args(
            "grid__write_range",
            &json!({ "range": "A1", "values": [["=C5–D5"]] }),
            Some(ws),
        )
        .unwrap_err();
        assert!(err_unicode.contains("Unicode punctuation"));

        // 4. Hallucinated commands & doc:0 & doc__xlsx_audit inside grid__execute_command (Jobs 3d2c317c, c56523c5)
        for bad_cmd in [
            "workbook.new",
            "sheet.insert",
            "insert.sheet",
            "sheet.delete",
            "sheet.list",
            "commands.list",
            "help.listCommands",
            "doc__xlsx_audit",
        ] {
            let err = prevalidate_gridcraft_tool_args(
                "grid__execute_command",
                &json!({ "command": bad_cmd }),
                Some(ws),
            )
            .unwrap_err();
            assert!(!err.is_empty());
        }
        let err_doc0 = prevalidate_gridcraft_tool_args(
            "grid__execute_command",
            &json!({ "command": "sheet.rename", "doc": 0, "params": { "name": "S1" } }),
            Some(ws),
        )
        .unwrap_err();
        assert!(err_doc0.contains("doc: 0"));

        // 5. Saving into nonexistent subdirectory inside workspace creates parent dir automatically
        prevalidate_gridcraft_tool_args(
            "grid__save_workbook",
            &json!({ "path": "outputs/sub/model.xlsx" }),
            Some(ws),
        )
        .unwrap();
        assert!(ws.join("outputs").join("sub").is_dir());
    }

    #[test]
    fn builds_multi_sheet_typed_formula_workbook_and_passes_ooxml_validate_and_audit() {
        let tmp = TempDir::new().unwrap();
        let out_path = tmp.path().join("nested_dir/financial_model.xlsx");

        let res_str = execute_spec_to_xlsx_tool(
            Some(tmp.path()),
            &json!({
                "output_path": "nested_dir/financial_model.xlsx",
                "spec": {
                    "title": "Mô hình Dự phóng Tài chính",
                    "table_style": "financial",
                    "sheets": [
                        {
                            "name": "Giả định & Đầu vào",
                            "title": "GIẢ ĐỊNH VĨ MÔ & ĐẦU VÀO",
                            "columns": [
                                { "header": "Tham số", "width": 28 },
                                { "header": "Giá trị", "number_format": "percent" },
                                { "header": "Ngày cập nhật", "number_format": "date" },
                                { "header": "Nguồn tham chiếu" }
                            ],
                            "rows": [
                                [
                                    "Tăng trưởng doanh thu",
                                    { "value": 0.15, "role": "assumption" },
                                    "2026-12-22",
                                    "Source: Báo cáo thường niên 2025, tr.42"
                                ],
                                [
                                    "Biên lợi nhuận gộp",
                                    { "value": 0.40, "role": "assumption" },
                                    "2026-12-22",
                                    "Source: BCTC Kiểm toán Q4/2025"
                                ]
                            ]
                        },
                        {
                            "name": "Dự phóng KQKD",
                            "columns": [
                                { "header": "Chỉ tiêu (Tỷ VNĐ)", "width": 26 },
                                { "header": "2026", "number_format": "decimal" },
                                { "header": "2027", "number_format": "decimal" },
                                { "header": "Tăng trưởng (%)", "number_format": "percent" }
                            ],
                            "rows": [
                                [
                                    "Doanh thu thuần",
                                    1000.0,
                                    "=B2*(1+'Giả định & Đầu vào'!$B$3)",
                                    "=IFERROR((C2-B2)/B2, 0)"
                                ],
                                [
                                    "Lợi nhuận gộp",
                                    "=B2*'Giả định & Đầu vào'!$B$4",
                                    "=C2*'Giả định & Đầu vào'!$B$4",
                                    "=IFERROR((C3-B3)/B3, 0)"
                                ],
                                [
                                    "Tổng cộng",
                                    "=SUM(B2:B3)",
                                    "=SUM(C2:C3)",
                                    "=IFERROR((C4-B4)/B4, 0)"
                                ]
                            ]
                        }
                    ]
                }
            }),
        )
        .unwrap();

        let report: Value = serde_json::from_str(&res_str).unwrap();
        assert_eq!(report["ok"], true);
        assert_eq!(report["sheet_count"], 2);
        assert_eq!(report["formula_cells"], 8);
        assert_eq!(report["cached_formulas"], 8);

        // Validate OOXML structure
        let val: Value = serde_json::from_str(
            &execute_doc_tool("doc__ooxml_validate", &json!({ "path": out_path }), 16_384).unwrap(),
        )
        .unwrap();
        assert_eq!(val["valid"], true, "ooxml_validate failed: {val}");
        assert!(val["errors"].as_array().unwrap().is_empty());

        // Audit workbook
        let audit: Value = serde_json::from_str(
            &execute_doc_tool("doc__xlsx_audit", &json!({ "path": out_path }), 16_384).unwrap(),
        )
        .unwrap();
        assert_eq!(audit["status"], "success", "xlsx_audit failed: {audit}");
        assert_eq!(audit["totalErrors"], 0);
        assert_eq!(audit["uncachedFormulas"], 0);
        assert_eq!(audit["totalFormulas"], 8);

        // Extract text & confirm precomputed cached values (1000 * 1.15 = 1150; 1150 * 0.40 = 460; sum = 1610)
        let ext: Value = serde_json::from_str(
            &execute_doc_tool("doc__extract_text", &json!({ "path": out_path }), 16_384).unwrap(),
        )
        .unwrap();
        let text = ext["content"].as_str().unwrap();
        assert!(text.contains("1150"), "expected cached 1150 in:\n{text}");
        assert!(text.contains("460"), "expected cached 460 in:\n{text}");
        assert!(text.contains("1610"), "expected cached 1610 in:\n{text}");

        // Inspect sheet2.xml for real <f> formulas, freeze pane, autofilter, and styles.xml colors
        let mut archive = ZipArchive::new(File::open(&out_path).unwrap()).unwrap();
        let mut sheet2_xml = String::new();
        archive
            .by_name("xl/worksheets/sheet2.xml")
            .unwrap()
            .read_to_string(&mut sheet2_xml)
            .unwrap();
        assert!(sheet2_xml.contains("<f>SUM(B2:B3)</f><v>1400</v>"));
        assert!(sheet2_xml.contains("<f>SUM(C2:C3)</f><v>1610</v>"));
        assert!(sheet2_xml.contains("state=\"frozen\""));
        assert!(sheet2_xml.contains("<autoFilter ref=\"A1:D4\"/>"));

        let mut styles_xml = String::new();
        archive
            .by_name("xl/styles.xml")
            .unwrap()
            .read_to_string(&mut styles_xml)
            .unwrap();
        assert!(styles_xml.contains("FF0000FF")); // Blue inputs
        assert!(styles_xml.contains("FF008000")); // Green cross-sheet links
        assert!(styles_xml.contains("FFFFF2CC")); // Yellow assumption fill
        assert!(styles_xml.contains("style=\"double\"")); // Accounting double underline on total
    }

    #[test]
    fn rejects_formula_errors_placeholders_spills_and_workspace_escapes() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();

        // 1. Unprotected #DIV/0! formula rejected by default
        let div0_err = execute_spec_to_xlsx_tool(
            Some(&ws),
            &json!({
                "output_path": "bad.xlsx",
                "sheets": [{
                    "name": "Test",
                    "headers": ["A", "B", "Ratio"],
                    "rows": [[10, 0, "=A2/B2"]]
                }]
            }),
        )
        .unwrap_err();
        assert!(div0_err.contains("#DIV/0!"));

        // 2. Banned XLOOKUP spill function rejected
        let spill_err = execute_spec_to_xlsx_tool(
            Some(&ws),
            &json!({
                "output_path": "bad.xlsx",
                "sheets": [{
                    "name": "Test",
                    "headers": ["A", "B"],
                    "rows": [["x", "=XLOOKUP(A2, A2:A5, B2:B5)"]]
                }]
            }),
        )
        .unwrap_err();
        assert!(spill_err.contains("XLOOKUP"));

        // 3. Skeleton placeholder rejected
        let ph_err = execute_spec_to_xlsx_tool(
            Some(&ws),
            &json!({
                "output_path": "bad.xlsx",
                "sheets": [{
                    "name": "Test",
                    "headers": ["Mục", "Giá trị"],
                    "rows": [["Giá dầu Brent", "[Giá] USD/bbl"]]
                }]
            }),
        )
        .unwrap_err();
        assert!(ph_err.contains("[Giá]"));

        // 4. Sandbox traversal rejected
        let esc_err = execute_spec_to_xlsx_tool(
            Some(&ws),
            &json!({
                "output_path": "../escape.xlsx",
                "sheets": [{
                    "name": "Test",
                    "headers": ["A"],
                    "rows": [[1]]
                }]
            }),
        )
        .unwrap_err();
        assert!(esc_err.contains("sandbox violation") || esc_err.contains("outside workspace"));
    }

    #[test]
    fn xlsx_patch_updates_range_with_formula_add_and_rename_sheets_real_file() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path();
        execute_spec_to_xlsx_tool(
            Some(ws),
            &json!({
                "output_path": "budget.xlsx",
                "sheets": [{
                    "name": "Q1 Data",
                    "headers": ["Item", "Amount"],
                    "rows": [
                        ["Cloud", 1000],
                        ["Support", 500],
                        ["Total", "=SUM(B2:B3)"]
                    ]
                }]
            }),
        )
        .unwrap();

        let patched_str = execute_xlsx_patch_tool(
            Some(ws),
            &json!({
                "path": "budget.xlsx",
                "output_path": "budget_v2.xlsx",
                "rename_sheets": [{ "from": "Q1 Data", "to": "Summary" }],
                "updates": [
                    { "range": "'Summary'!B2", "value": 1500 },
                    { "range": "B4", "sheet": "Summary", "formula": "=SUM(B2:B3)" }
                ],
                "add_sheets": [{
                    "name": "Notes",
                    "headers": ["Key", "Value"],
                    "rows": [["Owner", "Finance Team"]]
                }]
            }),
        )
        .unwrap();
        let res: Value = serde_json::from_str(&patched_str).unwrap();
        assert_eq!(res["ok"], true);
        assert_eq!(res["verified"], true);
        assert_eq!(res["sheet_count"], 2);
        assert_eq!(res["sheets_renamed"], 1);
        assert_eq!(res["sheets_added"], 1);
        assert_eq!(res["cells_updated"], 2);

        let patched = ws.join("budget_v2.xlsx");
        let audit_str = execute_doc_tool(
            "doc__xlsx_audit",
            &json!({ "path": patched.to_string_lossy() }),
            65_536,
        )
        .unwrap();
        let audit: Value = serde_json::from_str(&audit_str).unwrap();
        assert_eq!(audit["status"], "success");
        assert_eq!(audit["totalErrors"], 0);
        assert_eq!(audit["uncachedFormulas"], 0);

        let text = crate::doc_tools::extract_xlsx_plain_text(&patched).unwrap();
        assert!(text.contains("## Sheet: Summary"));
        assert!(text.contains("## Sheet: Notes"));
        assert!(text.contains("2000"));
        assert!(text.contains("Finance Team"));

        // Placeholder rejection on patch
        let ph_err = execute_xlsx_patch_tool(
            Some(ws),
            &json!({
                "path": "budget_v2.xlsx",
                "updates": [{ "range": "'Summary'!A2", "value": "[Giá]" }]
            }),
        )
        .unwrap_err();
        assert!(ph_err.contains("[Giá]") || ph_err.contains("placeholder"));
    }
}
