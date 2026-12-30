use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::f64::consts::{PI, TAU};
use std::path::{Path, PathBuf};

use agent_types::ToolSpec;
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

const DWG_CONVERT_TIMEOUT_SECS: u64 = 30;
const MAX_CAD_QTO_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_BLOCK_EXPAND_STEPS: usize = 100_000;
const MAX_DXF_PAIRS: usize = 4_000_000;
const EPS: f64 = 1e-12;

/// Returns the tool specification for the pure-Rust deterministic CAD QTO engine (`doc__dxf_qto`).
pub fn dxf_qto_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "doc__dxf_qto".to_string(),
        description: "Deterministic pure-Rust CAD quantity takeoff (QTO) for `.dxf`, `.dwg` (auto-converted via `cadcraft-cli convert`), and CADCraft `query_entities` JSON (file or inline `entities` array). Computes exact bulge-aware polyline lengths/areas, arc/circle lengths & areas, per-layer rollups, top-level vs nested block counts with attribute signatures, open-polyline area trap guards, INSUNITS/scale checks, Model/Paper space filtering, and XREF warnings.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path to a `.dxf`, `.dwg`, or CADCraft `query_entities` `.json` file inside `<workspace>` (optional when inline `entities` or `json` is passed)"
                },
                "entities": {
                    "type": "array",
                    "description": "Optional inline CADCraft `query_entities` entity array (Arc `start`/`end` in radians)",
                    "items": { "type": "object" }
                },
                "json": {
                    "description": "Optional inline CADCraft `query_entities` JSON object (`{entities:[...]}`) or array"
                },
                "unit_override": {
                    "description": "Override drawing units (`\"mm\"`, `\"cm\"`, `\"m\"`, `\"in\"`, `\"ft\"`, or numeric INSUNITS code 1/2/4/5/6)"
                },
                "insunits": {
                    "type": "integer",
                    "description": "Optional INSUNITS hint for JSON inputs when no `$INSUNITS` header exists (1=in, 2=ft, 4=mm, 5=cm, 6=m)"
                },
                "scale_factor": {
                    "type": "number",
                    "exclusiveMinimum": 0,
                    "description": "Drawing scale multiplier applied on top of units (default: 1.0)"
                },
                "layer_filter": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional case-insensitive layer allow-list"
                },
                "space": {
                    "type": "string",
                    "enum": ["model", "paper", "all"],
                    "description": "DXF space to include (default: \"model\", skipping group `67 == 1` Paper Space entities)"
                },
                "wall_height_mm": {
                    "type": "number",
                    "exclusiveMinimum": 0,
                    "description": "Optional wall height in mm used to compute gross/net wall surface areas in `arch_qto` (default: 3300)."
                }
            }
        }),
    }
}

/// Executes `doc__dxf_qto` and returns a compact deterministic JSON summary.
#[cfg(test)]
pub fn execute_dxf_qto_tool(
    workspace: Option<&Path>,
    args: &Value,
) -> std::result::Result<String, String> {
    execute_dxf_qto_tool_with_read_dirs(workspace, &[], args)
}

/// Executes `doc__dxf_qto` with workspace confinement plus explicit read-only roots.
pub fn execute_dxf_qto_tool_with_read_dirs(
    workspace: Option<&Path>,
    allowed_read_dirs: &[PathBuf],
    args: &Value,
) -> std::result::Result<String, String> {
    let space = parse_space_mode(args.get("space").and_then(Value::as_str))?;
    let scale_factor = parse_scale_factor(args.get("scale_factor"))?;
    let wall_height_mm = args
        .get("wall_height_mm")
        .and_then(Value::as_f64)
        .filter(|h| h.is_finite() && *h > 0.0)
        .unwrap_or(3300.0);
    let unit_override_raw = args.get("unit_override");
    let layer_filter = parse_layer_filter(args.get("layer_filter"));

    let (source_path, format, parsed) = if let Some(inline_entities) =
        args.get("entities").and_then(Value::as_array)
    {
        let mut root = json!({ "entities": inline_entities });
        if let Some(u) = args.get("insunits") {
            root["insunits"] = u.clone();
        }
        let parsed = parse_query_entities_json(&root, space, &layer_filter)?;
        ("<inline>".to_string(), "json", parsed)
    } else if let Some(inline_json) = args.get("json") {
        let parsed_val = if let Some(s) = inline_json.as_str() {
            serde_json::from_str::<Value>(s)
                .map_err(|e| format!("invalid inline `json` payload: {e}"))?
        } else {
            inline_json.clone()
        };
        let mut root = if parsed_val.is_array() {
            json!({ "entities": parsed_val })
        } else {
            parsed_val
        };
        if root.get("insunits").is_none()
            && let Some(u) = args.get("insunits")
        {
            root["insunits"] = u.clone();
        }
        let parsed = parse_query_entities_json(&root, space, &layer_filter)?;
        ("<inline>".to_string(), "json", parsed)
    } else {
        let raw_path = args
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "missing `path` argument (or provide inline `entities`/`json`)".to_string()
            })?;
        let path = resolve_path(workspace, allowed_read_dirs, raw_path)?;
        if !path.is_file() {
            return Err(format!("file not found: `{}`", path.display()));
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        let src_str = path.to_string_lossy().into_owned();
        match ext.as_str() {
            "dxf" => {
                let bytes = read_file_bounded(&path, MAX_CAD_QTO_FILE_BYTES)?;
                let parsed = parse_dxf_bytes(&bytes, space, &layer_filter)?;
                (src_str, "dxf", parsed)
            }
            "dwg" => {
                let parsed = convert_dwg_and_parse(workspace, &path, space, &layer_filter)?;
                (src_str, "dwg", parsed)
            }
            "json" => {
                let bytes = read_file_bounded(&path, MAX_CAD_QTO_FILE_BYTES)?;
                let text = String::from_utf8(bytes)
                    .map_err(|e| format!("invalid UTF-8 in `{}`: {e}", path.display()))?;
                let val: Value = serde_json::from_str(strip_bom(&text))
                    .map_err(|e| format!("invalid JSON in `{}`: {e}", path.display()))?;
                let mut root = if val.is_array() {
                    json!({ "entities": val })
                } else {
                    val
                };
                if root.get("insunits").is_none()
                    && let Some(u) = args.get("insunits")
                {
                    root["insunits"] = u.clone();
                }
                let parsed = parse_query_entities_json(&root, space, &layer_filter)?;
                (src_str, "json", parsed)
            }
            other => {
                return Err(format!(
                    "unsupported CAD QTO input extension `.{other}` (expected `.dxf`, `.dwg`, or `.json`)"
                ));
            }
        }
    };

    let unit_info = resolve_units(parsed.insunits, unit_override_raw, scale_factor)?;
    let report = build_qto_report(source_path, format, space, unit_info, wall_height_mm, parsed);
    serde_json::to_string(&report).map_err(|e| format!("failed to serialize QTO report: {e}"))
}

// ============================================================================
// Units, Space, Scaling & Path Helpers
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpaceMode {
    Model,
    Paper,
    All,
}

impl SpaceMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Paper => "paper",
            Self::All => "all",
        }
    }

    fn allows_paper_flag(self, paper_flag: i32) -> bool {
        let is_paper = paper_flag == 1;
        match self {
            Self::Model => !is_paper,
            Self::Paper => is_paper,
            Self::All => true,
        }
    }
}

fn parse_space_mode(raw: Option<&str>) -> std::result::Result<SpaceMode, String> {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("model") => Ok(SpaceMode::Model),
        Some("paper") => Ok(SpaceMode::Paper),
        Some("all") => Ok(SpaceMode::All),
        Some(other) => Err(format!(
            "invalid `space` `{other}` (expected \"model\", \"paper\", or \"all\")"
        )),
    }
}

fn parse_scale_factor(raw: Option<&Value>) -> std::result::Result<f64, String> {
    let Some(val) = raw else {
        return Ok(1.0);
    };
    if val.is_null() {
        return Ok(1.0);
    }
    let scale = val
        .as_f64()
        .ok_or_else(|| format!("invalid `scale_factor` `{val}` (expected positive number)"))?;
    if !scale.is_finite() || scale <= 0.0 {
        return Err(format!(
            "invalid `scale_factor` `{scale}` (must be finite and > 0)"
        ));
    }
    Ok(scale)
}

fn parse_layer_filter(raw: Option<&Value>) -> Option<HashSet<String>> {
    let arr = raw?.as_array()?;
    let set: HashSet<String> = arr
        .iter()
        .filter_map(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if set.is_empty() { None } else { Some(set) }
}

fn layer_allowed(filter: Option<&HashSet<String>>, layer: &str) -> bool {
    match filter {
        None => true,
        Some(set) => set.contains(&layer.trim().to_ascii_lowercase()),
    }
}

fn resolve_path(
    workspace: Option<&Path>,
    allowed_read_dirs: &[PathBuf],
    raw: &str,
) -> std::result::Result<PathBuf, String> {
    crate::doc_tools::resolve_path_with_jail(workspace, allowed_read_dirs, raw)
}

fn read_file_bounded(path: &Path, max_bytes: u64) -> std::result::Result<Vec<u8>, String> {
    use std::io::Read;
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("failed to stat `{}`: {e}", path.display()))?;
    if meta.len() > max_bytes {
        return Err(format!(
            "CAD QTO input file `{}` ({} bytes) exceeds maximum allowed size ({max_bytes} bytes)",
            path.display(),
            meta.len()
        ));
    }
    let file = std::fs::File::open(path)
        .map_err(|e| format!("failed to open `{}`: {e}", path.display()))?;
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| format!("failed to read `{}`: {e}", path.display()))?;
    if (buf.len() as u64) > max_bytes {
        return Err(format!(
            "CAD QTO input file `{}` exceeds maximum allowed size ({max_bytes} bytes)",
            path.display()
        ));
    }
    Ok(buf)
}

fn strip_bom(s: &str) -> &str {
    s.strip_prefix('\u{feff}').unwrap_or(s)
}

fn round6(x: f64) -> f64 {
    if !x.is_finite() {
        return 0.0;
    }
    let r = (x * 1_000_000.0).round() / 1_000_000.0;
    if r == 0.0 { 0.0 } else { r }
}

fn insunits_to_spec(code: i32) -> Option<(&'static str, f64)> {
    match code {
        1 => Some(("in", 0.0254)),
        2 => Some(("ft", 0.3048)),
        4 => Some(("mm", 0.001)),
        5 => Some(("cm", 0.01)),
        6 => Some(("m", 1.0)),
        _ => None,
    }
}

fn parse_unit_override(val: &Value) -> std::result::Result<(i32, &'static str, f64), String> {
    if let Some(code) = val.as_i64() {
        let code32 = code as i32;
        if let Some((name, factor)) = insunits_to_spec(code32) {
            return Ok((code32, name, factor));
        }
        return Err(format!(
            "unsupported `unit_override` code `{code}` (supported: 1=in, 2=ft, 4=mm, 5=cm, 6=m)"
        ));
    }
    if let Some(s) = val.as_str() {
        let norm = s.trim().to_ascii_lowercase();
        if let Ok(code) = norm.parse::<i32>()
            && let Some((name, factor)) = insunits_to_spec(code)
        {
            return Ok((code, name, factor));
        }
        return match norm.as_str() {
            "in" | "inch" | "inches" => Ok((1, "in", 0.0254)),
            "ft" | "foot" | "feet" => Ok((2, "ft", 0.3048)),
            "mm" | "millimeter" | "millimeters" => Ok((4, "mm", 0.001)),
            "cm" | "centimeter" | "centimeters" => Ok((5, "cm", 0.01)),
            "m" | "meter" | "meters" => Ok((6, "m", 1.0)),
            other => Err(format!(
                "unsupported `unit_override` `{other}` (expected mm, cm, m, in, ft, or INSUNITS 1/2/4/5/6)"
            )),
        };
    }
    Err(format!("invalid `unit_override` `{val}`"))
}

struct UnitResolution {
    insunits: i32,
    unit_name: &'static str,
    unit_override: Option<String>,
    scale_factor: f64,
    to_meters: Option<f64>,
    requires_unit_confirmation: bool,
    warning: Option<String>,
}

fn resolve_units(
    insunits: i32,
    unit_override_raw: Option<&Value>,
    scale_factor: f64,
) -> std::result::Result<UnitResolution, String> {
    if let Some(ov) = unit_override_raw.filter(|v| !v.is_null()) {
        let (_code, name, factor) = parse_unit_override(ov)?;
        return Ok(UnitResolution {
            insunits,
            unit_name: name,
            unit_override: Some(name.to_string()),
            scale_factor,
            to_meters: Some(factor),
            requires_unit_confirmation: false,
            warning: None,
        });
    }

    if let Some((name, factor)) = insunits_to_spec(insunits) {
        Ok(UnitResolution {
            insunits,
            unit_name: name,
            unit_override: None,
            scale_factor,
            to_meters: Some(factor),
            requires_unit_confirmation: false,
            warning: None,
        })
    } else if insunits == 0 {
        Ok(UnitResolution {
            insunits: 0,
            unit_name: "unitless",
            unit_override: None,
            scale_factor,
            to_meters: None,
            requires_unit_confirmation: true,
            warning: Some(
                "Drawing `$INSUNITS` is 0 (unitless) and no `unit_override` was provided; `length_m`/`area_m2` withheld (`null`) until units are confirmed."
                    .to_string(),
            ),
        })
    } else {
        Ok(UnitResolution {
            insunits,
            unit_name: "unknown",
            unit_override: None,
            scale_factor,
            to_meters: None,
            requires_unit_confirmation: true,
            warning: Some(format!(
                "Drawing `$INSUNITS` value `{insunits}` is not in the supported set (1=in, 2=ft, 4=mm, 5=cm, 6=m); provide `unit_override`."
            )),
        })
    }
}

// ============================================================================
// Geometry Math (Exact Bulge Arcs & Shoelace + Circular Segment Area)
// ============================================================================

#[derive(Debug, Clone, Copy)]
struct Vertex2D {
    x: f64,
    y: f64,
    bulge: f64,
}

/// Computes `(total_length, Option<area>)` for a polyline.
/// When `closed == false`, ALWAYS returns `None` for area (open-polyline trap guard).
fn polyline_metrics(vertices: &[Vertex2D], closed: bool) -> (f64, Option<f64>) {
    let n = vertices.len();
    if n < 2 {
        return (0.0, None);
    }

    let seg_count = if closed { n } else { n - 1 };
    let mut total_len = 0.0f64;
    let mut area_2x = 0.0f64;
    let mut bulge_area = 0.0f64;

    for i in 0..seg_count {
        let p0 = vertices[i];
        let p1 = vertices[(i + 1) % n];
        let dx = p1.x - p0.x;
        let dy = p1.y - p0.y;
        let chord = dx.hypot(dy);
        if chord <= EPS {
            continue;
        }

        if closed {
            area_2x += p0.x * p1.y - p1.x * p0.y;
        }

        let b = p0.bulge;
        if b.abs() <= EPS {
            total_len += chord;
        } else {
            let theta = 4.0 * b.abs().atan();
            let sin_half = (theta / 2.0).sin();
            if sin_half.abs() <= EPS {
                total_len += chord;
            } else {
                let r = chord / (2.0 * sin_half);
                total_len += r * theta;
                if closed {
                    bulge_area += 0.5 * r * r * (theta - theta.sin()) * b.signum();
                }
            }
        }
    }

    let area = if closed && n >= 2 {
        Some((0.5 * area_2x + bulge_area).abs())
    } else {
        None
    };

    (total_len, area)
}

fn arc_length_deg(radius: f64, start_deg: f64, end_deg: f64) -> f64 {
    if radius <= 0.0 || !radius.is_finite() {
        return 0.0;
    }
    let mut sweep = (end_deg - start_deg).rem_euclid(360.0);
    if sweep == 0.0 && (end_deg - start_deg).abs() > EPS {
        sweep = 360.0;
    }
    radius * sweep.to_radians()
}

fn arc_length_rad(radius: f64, start_rad: f64, end_rad: f64) -> f64 {
    if radius <= 0.0 || !radius.is_finite() {
        return 0.0;
    }
    let mut sweep = (end_rad - start_rad).rem_euclid(TAU);
    if sweep == 0.0 && (end_rad - start_rad).abs() > EPS {
        sweep = TAU;
    }
    radius * sweep
}

fn attrib_signature(attribs: &BTreeMap<String, String>) -> String {
    attribs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(";")
}

// ============================================================================
// Parsed Accumulator & Compact JSON Output Structs
// ============================================================================

#[derive(Debug, Default, Clone)]
struct RawInsert {
    name: String,
    layer: String,
    paper_flag: i32,
    cols: u64,
    rows: u64,
    attribs: BTreeMap<String, String>,
}

impl RawInsert {
    fn multiplier(&self) -> u64 {
        self.cols.max(1).saturating_mul(self.rows.max(1))
    }
}

#[derive(Debug, Clone)]
struct TextAnnotation {
    #[allow(dead_code)]
    layer: String,
    text: String,
    x: f64,
    y: f64,
    is_dimension: bool,
}

#[derive(Debug, Clone)]
struct ClosedPoly2D {
    layer: String,
    vertices: Vec<(f64, f64)>,
    area_raw: f64,
    bbox: [f64; 4],
}

#[derive(Debug, Clone)]
struct Line2D {
    layer: String,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    len: f64,
}

#[derive(Debug, Clone)]
struct Arc2D {
    layer: String,
    cx: f64,
    cy: f64,
    radius: f64,
    sweep_deg: f64,
}

#[derive(Debug, Clone)]
struct HatchRec {
    layer: String,
    #[allow(dead_code)]
    pattern: String,
    area_raw: f64,
}

#[derive(Debug, Default)]
struct LayerAcc {
    entity_count: u64,
    line_count: u64,
    polyline_count: u64,
    closed_polyline_count: u64,
    open_polyline_count: u64,
    excluded_open_polylines_from_area: u64,
    circle_count: u64,
    arc_count: u64,
    insert_count: u64,
    hatch_count: u64,
    hatch_area_raw: f64,
    text_count: u64,
    mtext_count: u64,
    dimension_count: u64,
    length_raw: f64,
    area_raw: f64,
}

#[derive(Debug, Default)]
struct ParsedDrawing {
    insunits: i32,
    paper_space_skipped_count: u64,
    underlay_count: u64,
    xref_blocks: Vec<(String, String)>,
    block_defs: HashMap<String, Vec<RawInsert>>,
    top_level_inserts: Vec<RawInsert>,
    layers: BTreeMap<String, LayerAcc>,
    warnings: Vec<String>,
    annotations: Vec<TextAnnotation>,
    closed_polys: Vec<ClosedPoly2D>,
    lines_2d: Vec<Line2D>,
    arcs_2d: Vec<Arc2D>,
    hatches: Vec<HatchRec>,
}

impl ParsedDrawing {
    fn layer_mut(&mut self, layer: &str) -> &mut LayerAcc {
        let key = if layer.trim().is_empty() {
            "0"
        } else {
            layer.trim()
        };
        self.layers.entry(key.to_string()).or_default()
    }

    fn record_line(&mut self, layer: &str, len: f64) {
        let acc = self.layer_mut(layer);
        acc.entity_count += 1;
        acc.line_count += 1;
        acc.length_raw += len;
    }

    fn record_line_geom(&mut self, layer: &str, x1: f64, y1: f64, x2: f64, y2: f64, len: f64) {
        self.record_line(layer, len);
        self.lines_2d.push(Line2D {
            layer: layer.trim().to_string(),
            x1,
            y1,
            x2,
            y2,
            len,
        });
    }

    fn record_polyline(&mut self, layer: &str, vertices: &[Vertex2D], closed: bool) {
        let (len, area) = polyline_metrics(vertices, closed);
        let acc = self.layer_mut(layer);
        acc.entity_count += 1;
        acc.polyline_count += 1;
        acc.length_raw += len;
        if closed {
            acc.closed_polyline_count += 1;
            if let Some(a) = area {
                acc.area_raw += a;
                if vertices.len() >= 3 && a > EPS {
                    let pts: Vec<(f64, f64)> = vertices.iter().map(|v| (v.x, v.y)).collect();
                    let (mut min_x, mut min_y, mut max_x, mut max_y) =
                        (pts[0].0, pts[0].1, pts[0].0, pts[0].1);
                    for &(px, py) in &pts[1..] {
                        min_x = min_x.min(px);
                        min_y = min_y.min(py);
                        max_x = max_x.max(px);
                        max_y = max_y.max(py);
                    }
                    self.closed_polys.push(ClosedPoly2D {
                        layer: layer.trim().to_string(),
                        vertices: pts,
                        area_raw: a,
                        bbox: [min_x, min_y, max_x, max_y],
                    });
                }
            }
        } else {
            acc.open_polyline_count += 1;
            acc.excluded_open_polylines_from_area += 1;
        }
    }

    fn record_circle(&mut self, layer: &str, radius: f64) {
        if !radius.is_finite() || radius < 0.0 {
            return;
        }
        let acc = self.layer_mut(layer);
        acc.entity_count += 1;
        acc.circle_count += 1;
        acc.length_raw += TAU * radius;
        acc.area_raw += PI * radius * radius;
    }

    fn record_arc(&mut self, layer: &str, len: f64) {
        let acc = self.layer_mut(layer);
        acc.entity_count += 1;
        acc.arc_count += 1;
        acc.length_raw += len;
    }

    fn record_arc_geom(
        &mut self,
        layer: &str,
        cx: f64,
        cy: f64,
        radius: f64,
        start_deg: f64,
        end_deg: f64,
    ) {
        let sweep_deg = (end_deg - start_deg).rem_euclid(360.0);
        self.record_arc(layer, arc_length_deg(radius, start_deg, end_deg));
        if radius.is_finite() && radius > 0.0 {
            self.arcs_2d.push(Arc2D {
                layer: layer.trim().to_string(),
                cx,
                cy,
                radius,
                sweep_deg,
            });
        }
    }

    fn record_hatch(&mut self, layer: &str, pattern: String, area_raw: f64) {
        let acc = self.layer_mut(layer);
        acc.entity_count += 1;
        acc.hatch_count += 1;
        if area_raw.is_finite() && area_raw > 0.0 {
            acc.hatch_area_raw += area_raw;
        }
        self.hatches.push(HatchRec {
            layer: layer.trim().to_string(),
            pattern,
            area_raw: area_raw.max(0.0),
        });
    }

    fn record_insert(&mut self, insert: RawInsert) {
        let mult = insert.multiplier();
        let acc = self.layer_mut(&insert.layer);
        acc.entity_count += 1;
        acc.insert_count += mult;
        self.top_level_inserts.push(insert);
    }

    fn record_text(&mut self, layer: &str) {
        let acc = self.layer_mut(layer);
        acc.entity_count += 1;
        acc.text_count += 1;
    }

    fn record_text_annotation(&mut self, layer: &str, text: String, x: f64, y: f64) {
        self.record_text(layer);
        if !text.trim().is_empty() {
            self.annotations.push(TextAnnotation {
                layer: layer.trim().to_string(),
                text,
                x,
                y,
                is_dimension: false,
            });
        }
    }

    fn record_mtext(&mut self, layer: &str) {
        let acc = self.layer_mut(layer);
        acc.entity_count += 1;
        acc.mtext_count += 1;
    }

    fn record_mtext_annotation(&mut self, layer: &str, text: String, x: f64, y: f64) {
        self.record_mtext(layer);
        if !text.trim().is_empty() {
            self.annotations.push(TextAnnotation {
                layer: layer.trim().to_string(),
                text,
                x,
                y,
                is_dimension: false,
            });
        }
    }

    fn record_dimension(&mut self, layer: &str) {
        let acc = self.layer_mut(layer);
        acc.entity_count += 1;
        acc.dimension_count += 1;
    }

    fn record_dimension_annotation(&mut self, layer: &str, text: String, x: f64, y: f64) {
        self.record_dimension(layer);
        if !text.trim().is_empty() {
            self.annotations.push(TextAnnotation {
                layer: layer.trim().to_string(),
                text,
                x,
                y,
                is_dimension: true,
            });
        }
    }
}

#[derive(Serialize)]
struct QtoReport {
    source_path: String,
    format: &'static str,
    space: &'static str,
    units: UnitsOut,
    totals: TotalsOut,
    by_layer: BTreeMap<String, LayerOut>,
    blocks: BlocksOut,
    #[serde(skip_serializing_if = "Option::is_none")]
    arch_qto: Option<ArchQtoOut>,
    warnings: Vec<String>,
}

#[derive(Serialize)]
struct ArchQtoOut {
    wall_height_mm: f64,
    totals: ArchQtoTotalsOut,
    floors: BTreeMap<String, FloorArchQtoOut>,
    rooms: Vec<RoomQtoOut>,
    doors: Vec<OpeningQtoOut>,
    windows: Vec<OpeningQtoOut>,
    walls: WallQtoSummaryOut,
    hatch_summary: HatchQtoOut,
}

#[derive(Serialize)]
struct ArchQtoTotalsOut {
    room_count: usize,
    total_room_floor_area_m2: f64,
    total_ceiling_area_m2: f64,
    door_count_block: u64,
    door_count_heuristic: u64,
    window_count_block: u64,
    gross_wall_area_m2: f64,
    opening_deduction_m2: f64,
    net_wall_area_m2: f64,
}

#[derive(Serialize, Default)]
struct FloorArchQtoOut {
    room_count: usize,
    floor_area_m2: f64,
    ceiling_area_m2: f64,
    door_count: u64,
    window_count: u64,
    wall_length_m: f64,
    wall_surface_basis: &'static str,
    estimated_wall_centerline_m: f64,
    gross_wall_area_m2: f64,
    opening_deduction_m2: f64,
    net_wall_area_m2: f64,
}

#[derive(Serialize)]
struct RoomQtoOut {
    floor: String,
    layer: String,
    label: String,
    area_m2: f64,
    ceiling_area_m2: f64,
}

#[derive(Serialize)]
struct OpeningQtoOut {
    floor: String,
    name: String,
    source: &'static str,
    count: u64,
    width_mm: f64,
    height_mm: f64,
    total_area_m2: f64,
}

#[derive(Serialize)]
struct WallQtoSummaryOut {
    wall_length_m: f64,
    wall_surface_basis: &'static str,
    estimated_wall_centerline_m: f64,
    gross_wall_area_m2: f64,
    opening_deduction_m2: f64,
    net_wall_area_m2: f64,
}

#[derive(Serialize)]
struct HatchQtoOut {
    hatch_count: u64,
    total_hatch_area_m2: f64,
    by_layer: BTreeMap<String, f64>,
}

#[derive(Serialize)]
struct UnitsOut {
    insunits: i32,
    unit_name: &'static str,
    unit_override: Option<String>,
    scale_factor: f64,
    to_meters: Option<f64>,
    requires_unit_confirmation: bool,
}

#[derive(Serialize)]
struct TotalsOut {
    entity_count: u64,
    line_count: u64,
    polyline_count: u64,
    closed_polyline_count: u64,
    open_polyline_count: u64,
    excluded_open_polylines_from_area: u64,
    circle_count: u64,
    arc_count: u64,
    insert_count: u64,
    #[serde(skip_serializing_if = "is_zero_u64")]
    hatch_count: u64,
    #[serde(skip_serializing_if = "is_zero_f64")]
    hatch_area_raw: f64,
    text_count: u64,
    mtext_count: u64,
    dimension_count: u64,
    paper_space_skipped_count: u64,
    length_raw: f64,
    area_raw: f64,
    length_m: Option<f64>,
    area_m2: Option<f64>,
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

fn is_zero_f64(v: &f64) -> bool {
    *v == 0.0
}

#[derive(Serialize)]
struct LayerOut {
    entity_count: u64,
    #[serde(skip_serializing_if = "is_zero_u64")]
    line_count: u64,
    #[serde(skip_serializing_if = "is_zero_u64")]
    polyline_count: u64,
    #[serde(skip_serializing_if = "is_zero_u64")]
    closed_polyline_count: u64,
    #[serde(skip_serializing_if = "is_zero_u64")]
    open_polyline_count: u64,
    #[serde(skip_serializing_if = "is_zero_u64")]
    excluded_open_polylines_from_area: u64,
    #[serde(skip_serializing_if = "is_zero_u64")]
    circle_count: u64,
    #[serde(skip_serializing_if = "is_zero_u64")]
    arc_count: u64,
    #[serde(skip_serializing_if = "is_zero_u64")]
    insert_count: u64,
    #[serde(skip_serializing_if = "is_zero_u64")]
    hatch_count: u64,
    #[serde(skip_serializing_if = "is_zero_f64")]
    hatch_area_raw: f64,
    #[serde(skip_serializing_if = "is_zero_u64")]
    text_count: u64,
    #[serde(skip_serializing_if = "is_zero_u64")]
    mtext_count: u64,
    #[serde(skip_serializing_if = "is_zero_u64")]
    dimension_count: u64,
    length_raw: f64,
    area_raw: f64,
    length_m: Option<f64>,
    area_m2: Option<f64>,
}

#[derive(Serialize)]
struct BlocksOut {
    top_level: Vec<TopLevelBlockOut>,
    nested: Vec<NestedBlockOut>,
}

#[derive(Serialize)]
struct TopLevelBlockOut {
    name: String,
    attribute_signature: String,
    count: u64,
}

#[derive(Serialize)]
struct NestedBlockOut {
    parent_block: String,
    name: String,
    attribute_signature: String,
    count: u64,
    double_count_warning: bool,
}

struct BlockExpansionStats {
    step_capped: bool,
    cyclic_blocks: Vec<String>,
}

/// Expands nested block insert multipliers in O(V + E) via topological propagation
/// with `saturating_add`/`saturating_mul`, step capping, and cycle detection.
fn expand_nested_blocks(
    block_defs: &HashMap<String, Vec<RawInsert>>,
    top_level_inserts: &[RawInsert],
    nested_counts: &mut BTreeMap<(String, String, String), u64>,
) -> BlockExpansionStats {
    let mut accum: BTreeMap<String, u64> = BTreeMap::new();
    let mut display_names: HashMap<String, String> = HashMap::new();
    let mut discovered: HashMap<String, Vec<&RawInsert>> = HashMap::new();
    let mut visited: HashSet<String> = HashSet::new();
    let mut bfs: VecDeque<String> = VecDeque::new();
    let mut indegree: BTreeMap<String, usize> = BTreeMap::new();
    let mut steps = 0usize;
    let mut step_capped = false;

    for ins in top_level_inserts {
        let key = ins.name.to_ascii_uppercase();
        let entry = accum.entry(key.clone()).or_insert(0);
        *entry = entry.saturating_add(ins.multiplier());
        display_names
            .entry(key.clone())
            .or_insert_with(|| ins.name.clone());
        if visited.insert(key.clone()) {
            indegree.entry(key.clone()).or_insert(0);
            bfs.push_back(key);
        }
    }

    'discover: while let Some(parent_key) = bfs.pop_front() {
        if let Some(children) = block_defs.get(&parent_key) {
            for child in children {
                steps = steps.saturating_add(1);
                if steps > MAX_BLOCK_EXPAND_STEPS {
                    step_capped = true;
                    break 'discover;
                }
                let child_key = child.name.to_ascii_uppercase();
                display_names
                    .entry(child_key.clone())
                    .or_insert_with(|| child.name.clone());
                discovered
                    .entry(parent_key.clone())
                    .or_default()
                    .push(child);
                *indegree.entry(child_key.clone()).or_insert(0) += 1;
                if visited.insert(child_key.clone()) {
                    bfs.push_back(child_key);
                }
            }
        }
    }

    let mut ready: VecDeque<String> = indegree
        .iter()
        .filter(|&(_, &deg)| deg == 0)
        .map(|(k, _)| k.clone())
        .collect();

    while let Some(parent_key) = ready.pop_front() {
        let parent_mult = accum.get(&parent_key).copied().unwrap_or(0);
        let parent_display = display_names
            .get(&parent_key)
            .cloned()
            .unwrap_or_else(|| parent_key.clone());
        if let Some(children) = discovered.get(&parent_key) {
            for child in children {
                let child_key = child.name.to_ascii_uppercase();
                let edge_mult = parent_mult.saturating_mul(child.multiplier());
                let sig = attrib_signature(&child.attribs);
                let entry = nested_counts
                    .entry((parent_display.clone(), child.name.clone(), sig))
                    .or_insert(0);
                *entry = entry.saturating_add(edge_mult);
                let child_entry = accum.entry(child_key.clone()).or_insert(0);
                *child_entry = child_entry.saturating_add(edge_mult);
                if let Some(deg) = indegree.get_mut(&child_key) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        ready.push_back(child_key);
                    }
                }
            }
        }
    }

    let cyclic_blocks: Vec<String> = indegree
        .into_iter()
        .filter_map(|(k, deg)| (deg > 0).then_some(k))
        .collect();

    BlockExpansionStats {
        step_capped,
        cyclic_blocks,
    }
}

fn build_qto_report(
    source_path: String,
    format: &'static str,
    space: SpaceMode,
    units: UnitResolution,
    wall_height_mm: f64,
    parsed: ParsedDrawing,
) -> QtoReport {
    let linear_factor = units.to_meters.map(|u| u * units.scale_factor);
    let area_factor = linear_factor.map(|f| f * f);

    let mut entity_count = 0u64;
    let mut line_count = 0u64;
    let mut polyline_count = 0u64;
    let mut closed_polyline_count = 0u64;
    let mut open_polyline_count = 0u64;
    let mut excluded_open = 0u64;
    let mut circle_count = 0u64;
    let mut arc_count = 0u64;
    let mut insert_count = 0u64;
    let mut hatch_count = 0u64;
    let mut total_hatch_area_raw = 0.0f64;
    let mut text_count = 0u64;
    let mut mtext_count = 0u64;
    let mut dimension_count = 0u64;
    let mut total_length_raw = 0.0f64;
    let mut total_area_raw = 0.0f64;

    let mut by_layer = BTreeMap::new();
    for (layer_name, acc) in &parsed.layers {
        entity_count += acc.entity_count;
        line_count += acc.line_count;
        polyline_count += acc.polyline_count;
        closed_polyline_count += acc.closed_polyline_count;
        open_polyline_count += acc.open_polyline_count;
        excluded_open += acc.excluded_open_polylines_from_area;
        circle_count += acc.circle_count;
        arc_count += acc.arc_count;
        insert_count += acc.insert_count;
        hatch_count += acc.hatch_count;
        total_hatch_area_raw += acc.hatch_area_raw;
        text_count += acc.text_count;
        mtext_count += acc.mtext_count;
        dimension_count += acc.dimension_count;
        total_length_raw += acc.length_raw;
        total_area_raw += acc.area_raw;

        by_layer.insert(
            layer_name.clone(),
            LayerOut {
                entity_count: acc.entity_count,
                line_count: acc.line_count,
                polyline_count: acc.polyline_count,
                closed_polyline_count: acc.closed_polyline_count,
                open_polyline_count: acc.open_polyline_count,
                excluded_open_polylines_from_area: acc.excluded_open_polylines_from_area,
                circle_count: acc.circle_count,
                arc_count: acc.arc_count,
                insert_count: acc.insert_count,
                hatch_count: acc.hatch_count,
                hatch_area_raw: round6(acc.hatch_area_raw),
                text_count: acc.text_count,
                mtext_count: acc.mtext_count,
                dimension_count: acc.dimension_count,
                length_raw: round6(acc.length_raw),
                area_raw: round6(acc.area_raw),
                length_m: linear_factor.map(|f| round6(acc.length_raw * f)),
                area_m2: area_factor.map(|f| round6(acc.area_raw * f)),
            },
        );
    }

    let mut top_level_map: BTreeMap<(String, String), u64> = BTreeMap::new();
    let mut nested_map: BTreeMap<(String, String, String), u64> = BTreeMap::new();
    for ins in &parsed.top_level_inserts {
        let mult = ins.multiplier();
        let sig = attrib_signature(&ins.attribs);
        let entry = top_level_map.entry((ins.name.clone(), sig)).or_insert(0);
        *entry = entry.saturating_add(mult);
    }
    let expand_stats = expand_nested_blocks(
        &parsed.block_defs,
        &parsed.top_level_inserts,
        &mut nested_map,
    );

    let top_level: Vec<TopLevelBlockOut> = top_level_map
        .into_iter()
        .map(|((name, attribute_signature), count)| TopLevelBlockOut {
            name,
            attribute_signature,
            count,
        })
        .collect();

    let nested: Vec<NestedBlockOut> = nested_map
        .into_iter()
        .map(
            |((parent_block, name, attribute_signature), count)| NestedBlockOut {
                parent_block,
                name,
                attribute_signature,
                count,
                double_count_warning: true,
            },
        )
        .collect();

    let arch_qto = build_arch_qto_summary(&parsed, linear_factor, area_factor, wall_height_mm);
    let mut warnings = parsed.warnings;
    if let Some(w) = units.warning {
        warnings.push(w);
    }
    if excluded_open > 0 {
        warnings.push(format!(
            "Excluded {excluded_open} open polyline(s) from area calculation (lengths included; areas strictly require closed flag)."
        ));
    }
    if parsed.paper_space_skipped_count > 0 {
        warnings.push(format!(
            "Skipped {} Paper Space entity/entities (`67 == 1`) because `space == \"model\"`.",
            parsed.paper_space_skipped_count
        ));
    }
    if !nested.is_empty() {
        let nested_total: u64 = nested
            .iter()
            .map(|n| n.count)
            .fold(0u64, u64::saturating_add);
        warnings.push(format!(
            "Detected {nested_total} nested block insert(s) reported separately under `blocks.nested` (`double_count_warning: true`); do not double-count them with parent blocks."
        ));
    }
    if expand_stats.step_capped {
        warnings.push(format!(
            "Nested block expansion reached step cap ({MAX_BLOCK_EXPAND_STEPS}); remaining nested inserts were not expanded."
        ));
    }
    if !expand_stats.cyclic_blocks.is_empty() {
        warnings.push(format!(
            "Detected cyclic block reference(s); nested expansion stopped cleanly for: {}",
            expand_stats.cyclic_blocks.join(", ")
        ));
    }
    if !parsed.xref_blocks.is_empty() {
        let names: Vec<String> = parsed
            .xref_blocks
            .iter()
            .map(|(n, p)| {
                if p.is_empty() {
                    n.clone()
                } else {
                    format!("{n} ({p})")
                }
            })
            .collect();
        warnings.push(format!(
            "External reference (XREF) block(s) detected and not expanded: {}",
            names.join(", ")
        ));
    }
    if parsed.underlay_count > 0 {
        warnings.push(format!(
            "Detected {} raster/underlay reference entity/entities (IMAGE/UNDERLAY) excluded from vector QTO.",
            parsed.underlay_count
        ));
    }

    QtoReport {
        source_path,
        format,
        space: space.as_str(),
        units: UnitsOut {
            insunits: units.insunits,
            unit_name: units.unit_name,
            unit_override: units.unit_override,
            scale_factor: units.scale_factor,
            to_meters: units.to_meters,
            requires_unit_confirmation: units.requires_unit_confirmation,
        },
        totals: TotalsOut {
            entity_count,
            line_count,
            polyline_count,
            closed_polyline_count,
            open_polyline_count,
            excluded_open_polylines_from_area: excluded_open,
            circle_count,
            arc_count,
            insert_count,
            hatch_count,
            hatch_area_raw: round6(total_hatch_area_raw),
            text_count,
            mtext_count,
            dimension_count,
            paper_space_skipped_count: parsed.paper_space_skipped_count,
            length_raw: round6(total_length_raw),
            area_raw: round6(total_area_raw),
            length_m: linear_factor.map(|f| round6(total_length_raw * f)),
            area_m2: area_factor.map(|f| round6(total_area_raw * f)),
        },
        by_layer,
        blocks: BlocksOut { top_level, nested },
        arch_qto,
        warnings,
    }
}

fn floor_prefix_from_layer(layer: &str) -> Option<String> {
    let uc = layer.trim().to_ascii_uppercase();
    for sep in ['-', '_', ' '] {
        if let Some((prefix, _rest)) = uc.split_once(sep)
            && prefix.len() >= 2
            && (prefix.starts_with('T') || prefix.starts_with('F'))
            && prefix[1..].chars().all(|c| c.is_ascii_digit())
        {
            return Some(format!("T{}", &prefix[1..]));
        }
    }
    None
}

fn point_in_polygon(px: f64, py: f64, poly: &[(f64, f64)]) -> bool {
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let (xi, yi) = poly[i];
        let (xj, yj) = poly[j];
        let crosses = (yi > py) != (yj > py);
        if crosses {
            let x_int = (xj - xi) * (py - yi) / (yj - yi) + xi;
            if px < x_int {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}

fn is_numeric_or_area_tag(s: &str) -> bool {
    let t = s.trim().to_lowercase();
    if t.is_empty() {
        return true;
    }
    if t.ends_with("m²") || t.ends_with("m2") {
        let num_part = t
            .trim_end_matches("m²")
            .trim_end_matches("m2")
            .trim();
        if num_part.parse::<f64>().is_ok() {
            return true;
        }
    }
    t.chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '-' | ' ' | '×' | 'x'))
}

fn parse_trailing_number(name: &str) -> Option<f64> {
    let mut digits = String::new();
    for ch in name.chars().rev() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else if !digits.is_empty() {
            break;
        }
    }
    if digits.is_empty() {
        return None;
    }
    digits.chars().rev().collect::<String>().parse::<f64>().ok()
}

fn is_wall_layer(layer: &str) -> bool {
    let lc = layer.to_lowercase();
    lc.contains("wall") || lc.contains("tuong") || lc.contains("tường")
}

fn is_room_layer(layer: &str) -> bool {
    let lc = layer.to_lowercase();
    lc.contains("room") || lc.contains("phong") || lc.contains("phòng") || lc.contains("ceiling") || lc.contains("tran")
}

fn clean_mtext_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() {
            let next = chars[i + 1];
            if next == 'P' || next == 'p' {
                out.push(' ');
                i += 2;
                continue;
            }
            if matches!(next, 'f' | 'F' | 'H' | 'h' | 'C' | 'c' | 'W' | 'w' | 'Q' | 'T' | 'A') {
                while i < chars.len() && chars[i] != ';' {
                    i += 1;
                }
                i += 1;
                continue;
            }
            i += 2;
            continue;
        }
        if matches!(chars[i], '{' | '}') {
            i += 1;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_hatch_area_raw(pairs: &[DxfPair]) -> (String, f64) {
    let mut pattern = String::new();
    let mut total_area = 0.0f64;
    let mut i = 0usize;
    while i < pairs.len() {
        match pairs[i].code {
            2 if pattern.is_empty() => {
                pattern = pairs[i].value.trim().to_string();
                i += 1;
            }
            92 => {
                let loop_flag = parse_i32_pair(&pairs[i].value);
                let is_polyline = (loop_flag & 2) != 0;
                i += 1;
                let mut verts: Vec<Vertex2D> = Vec::new();
                if is_polyline {
                    let mut has_bulge = false;
                    let mut is_closed = true;
                    let mut expected = 0usize;
                    while i < pairs.len() && pairs[i].code != 92 && pairs[i].code != 97 && pairs[i].code != 75 {
                        match pairs[i].code {
                            72 => has_bulge = parse_i32_pair(&pairs[i].value) != 0,
                            73 => is_closed = parse_i32_pair(&pairs[i].value) != 0,
                            93 => expected = parse_i32_pair(&pairs[i].value).max(0) as usize,
                            10 => {
                                if expected > 0 && verts.len() >= expected {
                                    break;
                                }
                                verts.push(Vertex2D {
                                    x: parse_f64_pair(&pairs[i].value),
                                    y: 0.0,
                                    bulge: 0.0,
                                });
                            }
                            20 => {
                                if let Some(v) = verts.last_mut() {
                                    v.y = parse_f64_pair(&pairs[i].value);
                                }
                            }
                            42 if has_bulge => {
                                if let Some(v) = verts.last_mut() {
                                    v.bulge = parse_f64_pair(&pairs[i].value);
                                }
                            }
                            _ => {}
                        }
                        i += 1;
                    }
                    if is_closed && verts.len() >= 3 {
                        let (_, area) = polyline_metrics(&verts, true);
                        if let Some(a) = area {
                            total_area += a;
                        }
                    }
                } else {
                    let mut edge_pts: Vec<(f64, f64)> = Vec::new();
                    let mut cur_edge_type = 0i32;
                    while i < pairs.len() && pairs[i].code != 92 && pairs[i].code != 97 && pairs[i].code != 75 {
                        match pairs[i].code {
                            72 => cur_edge_type = parse_i32_pair(&pairs[i].value),
                            10 if cur_edge_type == 1 => {
                                edge_pts.push((parse_f64_pair(&pairs[i].value), 0.0));
                            }
                            20 if cur_edge_type == 1 => {
                                if let Some(pt) = edge_pts.last_mut() {
                                    pt.1 = parse_f64_pair(&pairs[i].value);
                                }
                            }
                            _ => {}
                        }
                        i += 1;
                    }
                    if edge_pts.len() >= 3 {
                        let poly_verts: Vec<Vertex2D> = edge_pts
                            .into_iter()
                            .map(|(x, y)| Vertex2D { x, y, bulge: 0.0 })
                            .collect();
                        let (_, area) = polyline_metrics(&poly_verts, true);
                        if let Some(a) = area {
                            total_area += a;
                        }
                    }
                }
            }
            _ => i += 1,
        }
    }
    (pattern, total_area)
}

fn build_arch_qto_summary(
    parsed: &ParsedDrawing,
    linear_factor: Option<f64>,
    area_factor: Option<f64>,
    wall_height_mm: f64,
) -> Option<ArchQtoOut> {
    let lf = linear_factor.unwrap_or(0.001);
    let af = area_factor.unwrap_or(1e-6);
    let height_m = wall_height_mm / 1000.0;

    let has_room_layers = parsed.closed_polys.iter().any(|p| is_room_layer(&p.layer));
    let mut rooms: Vec<RoomQtoOut> = Vec::new();
    for poly in &parsed.closed_polys {
        let is_explicit_room = is_room_layer(&poly.layer);
        if has_room_layers && !is_explicit_room {
            continue;
        }
        let area_m2 = poly.area_raw * af;
        if area_m2 < 1.0 {
            continue;
        }
        let [bx1, by1, bx2, by2] = poly.bbox;
        let label = parsed
            .annotations
            .iter()
            .filter(|a| !a.is_dimension && !is_numeric_or_area_tag(&a.text))
            .filter(|a| {
                a.x >= bx1 && a.x <= bx2 && a.y >= by1 && a.y <= by2
                    && point_in_polygon(a.x, a.y, &poly.vertices)
            })
            .map(|a| a.text.trim().to_string())
            .next();
        let Some(label) = label else {
            if !is_explicit_room {
                continue;
            }
            let floor = floor_prefix_from_layer(&poly.layer).unwrap_or_else(|| "T1".to_string());
            rooms.push(RoomQtoOut {
                floor,
                layer: poly.layer.clone(),
                label: "(unlabeled)".to_string(),
                area_m2: round6(area_m2),
                ceiling_area_m2: round6(area_m2),
            });
            continue;
        };
        let floor = floor_prefix_from_layer(&poly.layer)
            .or_else(|| infer_floor_from_x(parsed, (bx1 + bx2) * 0.5))
            .unwrap_or_else(|| "T1".to_string());
        rooms.push(RoomQtoOut {
            floor,
            layer: poly.layer.clone(),
            label,
            area_m2: round6(area_m2),
            ceiling_area_m2: round6(area_m2),
        });
    }

    let mut door_block_map: BTreeMap<(String, String, u64, u64), u64> = BTreeMap::new();
    let mut win_block_map: BTreeMap<(String, String, u64, u64), u64> = BTreeMap::new();
    for ins in &parsed.top_level_inserts {
        let uc = ins.name.to_ascii_uppercase();
        let is_door = uc.starts_with("DOOR") || uc.starts_with("CUA_DI") || uc.contains("_DOOR");
        let is_win = uc.starts_with("WIN") || uc.starts_with("CUA_SO") || uc.contains("_WIN");
        if !is_door && !is_win {
            continue;
        }
        let attr_val = |tag: &str| -> Option<String> {
            ins.attribs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(tag))
                .map(|(_, v)| v.trim().to_string())
        };
        let width_mm = attr_val("WIDTH_MM")
            .and_then(|s| s.parse::<f64>().ok())
            .or_else(|| parse_trailing_number(&ins.name))
            .unwrap_or(if is_door { 900.0 } else { 1500.0 });
        let height_mm = attr_val("HEIGHT_MM")
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(if is_door { 2100.0 } else { 1500.0 });
        let floor = attr_val("FLOOR")
            .map(|s| if s.starts_with('T') { s } else { format!("T{s}") })
            .or_else(|| floor_prefix_from_layer(&ins.layer))
            .unwrap_or_else(|| "T1".to_string());
        let mult = ins.multiplier();
        let key = (
            floor,
            ins.name.clone(),
            width_mm.round() as u64,
            height_mm.round() as u64,
        );
        if is_door {
            *door_block_map.entry(key).or_insert(0) += mult;
        } else {
            *win_block_map.entry(key).or_insert(0) += mult;
        }
    }

    let mut doors: Vec<OpeningQtoOut> = door_block_map
        .into_iter()
        .map(|((floor, name, w, h), count)| OpeningQtoOut {
            floor,
            name,
            source: "block",
            count,
            width_mm: w as f64,
            height_mm: h as f64,
            total_area_m2: round6(count as f64 * (w as f64 / 1000.0) * (h as f64 / 1000.0)),
        })
        .collect();

    let windows: Vec<OpeningQtoOut> = win_block_map
        .into_iter()
        .map(|((floor, name, w, h), count)| OpeningQtoOut {
            floor,
            name,
            source: "block",
            count,
            width_mm: w as f64,
            height_mm: h as f64,
            total_area_m2: round6(count as f64 * (w as f64 / 1000.0) * (h as f64 / 1000.0)),
        })
        .collect();

    let mut heuristic_doors: BTreeMap<(String, u64), u64> = BTreeMap::new();
    for arc in &parsed.arcs_2d {
        if !(70.0..=110.0).contains(&arc.sweep_deg) {
            continue;
        }
        let r_m = arc.radius * lf;
        if !(0.55..=1.50).contains(&r_m) {
            continue;
        }
        let tol = arc.radius * 0.18;
        let has_leaf = parsed.lines_2d.iter().any(|ln| {
            let len_ok = (ln.len - arc.radius).abs() <= tol;
            let d1 = ((ln.x1 - arc.cx).powi(2) + (ln.y1 - arc.cy).powi(2)).sqrt();
            let d2 = ((ln.x2 - arc.cx).powi(2) + (ln.y2 - arc.cy).powi(2)).sqrt();
            len_ok && (d1 <= tol || d2 <= tol)
        });
        if has_leaf {
            let floor = floor_prefix_from_layer(&arc.layer)
                .or_else(|| infer_floor_from_x(parsed, arc.cx))
                .unwrap_or_else(|| "T1".to_string());
            let w_mm = ((r_m * 1000.0) / 50.0).round() as u64 * 50;
            *heuristic_doors.entry((floor, w_mm)).or_insert(0) += 1;
        }
    }
    let mut door_count_heuristic = 0u64;
    for ((floor, w_mm), count) in heuristic_doors {
        door_count_heuristic += count;
        doors.push(OpeningQtoOut {
            floor,
            name: format!("HEURISTIC_DOOR_{w_mm}"),
            source: "heuristic_arc",
            count,
            width_mm: w_mm as f64,
            height_mm: 2100.0,
            total_area_m2: round6(count as f64 * (w_mm as f64 / 1000.0) * 2.1),
        });
    }

    let mut floor_wall_len_m: BTreeMap<String, f64> = BTreeMap::new();
    for ln in &parsed.lines_2d {
        if is_wall_layer(&ln.layer) {
            let fl = floor_prefix_from_layer(&ln.layer)
                .or_else(|| infer_floor_from_x(parsed, (ln.x1 + ln.x2) * 0.5))
                .unwrap_or_else(|| "T1".to_string());
            *floor_wall_len_m.entry(fl).or_insert(0.0) += ln.len * lf;
        }
    }
    for poly in &parsed.closed_polys {
        if is_wall_layer(&poly.layer) {
            let [x1, y1, x2, y2] = poly.bbox;
            let dx = (x2 - x1).abs();
            let dy = (y2 - y1).abs();
            let seg_len = dx.max(dy);
            let fl = floor_prefix_from_layer(&poly.layer)
                .or_else(|| infer_floor_from_x(parsed, (x1 + x2) * 0.5))
                .unwrap_or_else(|| "T1".to_string());
            *floor_wall_len_m.entry(fl).or_insert(0.0) += seg_len * lf;
        }
    }

    let mut hatch_by_layer: BTreeMap<String, f64> = BTreeMap::new();
    let mut total_hatch_area_m2 = 0.0f64;
    for h in &parsed.hatches {
        let a_m2 = h.area_raw * af;
        total_hatch_area_m2 += a_m2;
        *hatch_by_layer.entry(h.layer.clone()).or_insert(0.0) += a_m2;
    }
    for v in hatch_by_layer.values_mut() {
        *v = round6(*v);
    }

    let has_arch_signal = !rooms.is_empty()
        || !doors.is_empty()
        || !windows.is_empty()
        || !floor_wall_len_m.is_empty()
        || !parsed.hatches.is_empty();
    if !has_arch_signal {
        return None;
    }

    let mut floors: BTreeMap<String, FloorArchQtoOut> = BTreeMap::new();
    for r in &rooms {
        let entry = floors.entry(r.floor.clone()).or_default();
        entry.room_count += 1;
        entry.floor_area_m2 += r.area_m2;
        entry.ceiling_area_m2 += r.ceiling_area_m2;
    }
    let mut door_count_block = 0u64;
    for d in &doors {
        if d.source == "block" {
            door_count_block += d.count;
        }
        let entry = floors.entry(d.floor.clone()).or_default();
        entry.door_count += d.count;
        entry.opening_deduction_m2 += d.total_area_m2;
    }
    let mut window_count_block = 0u64;
    for w in &windows {
        window_count_block += w.count;
        let entry = floors.entry(w.floor.clone()).or_default();
        entry.window_count += w.count;
        entry.opening_deduction_m2 += w.total_area_m2;
    }
    for (fl, len_m) in &floor_wall_len_m {
        let entry = floors.entry(fl.clone()).or_default();
        entry.wall_length_m += *len_m;
    }

    let mut total_room_floor_area_m2 = 0.0;
    let mut total_ceiling_area_m2 = 0.0;
    let mut total_wall_len_m = 0.0;
    let mut total_gross_wall_m2 = 0.0;
    let mut total_opening_ded_m2 = 0.0;
    let mut total_net_wall_m2 = 0.0;
    for fl_out in floors.values_mut() {
        fl_out.floor_area_m2 = round6(fl_out.floor_area_m2);
        fl_out.ceiling_area_m2 = round6(fl_out.ceiling_area_m2);
        fl_out.wall_length_m = round6(fl_out.wall_length_m);
        fl_out.wall_surface_basis = "two_sided_face";
        fl_out.estimated_wall_centerline_m = round6(fl_out.wall_length_m * 0.5);
        fl_out.gross_wall_area_m2 = round6(fl_out.wall_length_m * height_m);
        fl_out.opening_deduction_m2 = round6(fl_out.opening_deduction_m2);
        fl_out.net_wall_area_m2 = round6((fl_out.gross_wall_area_m2 - fl_out.opening_deduction_m2).max(0.0));
        total_room_floor_area_m2 += fl_out.floor_area_m2;
        total_ceiling_area_m2 += fl_out.ceiling_area_m2;
        total_wall_len_m += fl_out.wall_length_m;
        total_gross_wall_m2 += fl_out.gross_wall_area_m2;
        total_opening_ded_m2 += fl_out.opening_deduction_m2;
        total_net_wall_m2 += fl_out.net_wall_area_m2;
    }

    Some(ArchQtoOut {
        wall_height_mm,
        totals: ArchQtoTotalsOut {
            room_count: rooms.len(),
            total_room_floor_area_m2: round6(total_room_floor_area_m2),
            total_ceiling_area_m2: round6(total_ceiling_area_m2),
            door_count_block,
            door_count_heuristic,
            window_count_block,
            gross_wall_area_m2: round6(total_gross_wall_m2),
            opening_deduction_m2: round6(total_opening_ded_m2),
            net_wall_area_m2: round6(total_net_wall_m2),
        },
        floors,
        rooms,
        doors,
        windows,
        walls: WallQtoSummaryOut {
            wall_length_m: round6(total_wall_len_m),
            wall_surface_basis: "two_sided_face",
            estimated_wall_centerline_m: round6(total_wall_len_m * 0.5),
            gross_wall_area_m2: round6(total_gross_wall_m2),
            opening_deduction_m2: round6(total_opening_ded_m2),
            net_wall_area_m2: round6(total_net_wall_m2),
        },
        hatch_summary: HatchQtoOut {
            hatch_count: parsed.hatches.len() as u64,
            total_hatch_area_m2: round6(total_hatch_area_m2),
            by_layer: hatch_by_layer,
        },
    })
}

fn infer_floor_from_x(parsed: &ParsedDrawing, x: f64) -> Option<String> {
    let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
    for p in &parsed.closed_polys {
        min_x = min_x.min(p.bbox[0]);
        max_x = max_x.max(p.bbox[2]);
    }
    if min_x.is_finite() && max_x.is_finite() && (max_x - min_x) > 10_000.0 {
        let mid = (min_x + max_x) * 0.5;
        return Some(if x >= mid { "T2".to_string() } else { "T1".to_string() });
    }
    None
}

// ============================================================================
// ASCII DXF Parser (HEADER, BLOCKS, ENTITIES)
// ============================================================================

#[derive(Debug)]
struct DxfPair {
    code: i32,
    value: String,
}

fn parse_dxf_pairs(text: &str) -> std::result::Result<Vec<DxfPair>, String> {
    let mut pairs = Vec::new();
    let mut lines = text.lines();
    while let Some(code_line) = lines.next() {
        let Some(val_line) = lines.next() else {
            break;
        };
        let code_str = code_line.trim();
        let Ok(code) = code_str.parse::<i32>() else {
            continue;
        };
        if pairs.len() >= MAX_DXF_PAIRS {
            return Err(format!(
                "ASCII DXF exceeds maximum supported group-code pair count ({MAX_DXF_PAIRS})"
            ));
        }
        let value = val_line.trim_end_matches('\r').trim().to_string();
        pairs.push(DxfPair { code, value });
    }
    Ok(pairs)
}

fn parse_f64_pair(s: &str) -> f64 {
    s.trim().parse::<f64>().unwrap_or(0.0)
}

fn parse_i32_pair(s: &str) -> i32 {
    s.trim().parse::<i32>().unwrap_or(0)
}

fn is_system_space_block(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper == "*MODEL_SPACE" || upper.starts_with("*PAPER_SPACE")
}

#[derive(Debug)]
struct RawEntity {
    kind: String,
    pairs: Vec<DxfPair>,
}

fn parse_entity_common_layer_space(pairs: &[DxfPair]) -> (String, i32) {
    let mut layer = "0".to_string();
    let mut paper_flag = 0i32;
    for p in pairs {
        match p.code {
            8 => layer = p.value.clone(),
            67 => paper_flag = parse_i32_pair(&p.value),
            _ => {}
        }
    }
    (layer, paper_flag)
}

fn parse_insert_base(pairs: &[DxfPair]) -> RawInsert {
    let mut name = String::new();
    let mut layer = "0".to_string();
    let mut paper_flag = 0i32;
    let mut cols = 1u64;
    let mut rows = 1u64;
    for p in pairs {
        match p.code {
            2 => name = p.value.clone(),
            8 => layer = p.value.clone(),
            67 => paper_flag = parse_i32_pair(&p.value),
            70 => {
                let c = parse_i32_pair(&p.value);
                if c > 0 {
                    cols = c as u64;
                }
            }
            71 => {
                let r = parse_i32_pair(&p.value);
                if r > 0 {
                    rows = r as u64;
                }
            }
            _ => {}
        }
    }
    RawInsert {
        name,
        layer,
        paper_flag,
        cols,
        rows,
        attribs: BTreeMap::new(),
    }
}

fn parse_attrib(pairs: &[DxfPair]) -> Option<(String, String)> {
    let mut tag = String::new();
    let mut val = String::new();
    for p in pairs {
        match p.code {
            2 => tag = p.value.clone(),
            1 => val = p.value.clone(),
            _ => {}
        }
    }
    if tag.trim().is_empty() {
        None
    } else {
        Some((tag.trim().to_string(), val))
    }
}

fn split_entities(pairs: &[DxfPair]) -> Vec<RawEntity> {
    let mut out = Vec::new();
    let mut cur_kind: Option<String> = None;
    let mut cur_pairs: Vec<DxfPair> = Vec::new();

    for p in pairs {
        if p.code == 0 {
            if let Some(kind) = cur_kind.take() {
                out.push(RawEntity {
                    kind,
                    pairs: std::mem::take(&mut cur_pairs),
                });
            }
            cur_kind = Some(p.value.to_ascii_uppercase());
        } else if cur_kind.is_some() {
            cur_pairs.push(DxfPair {
                code: p.code,
                value: p.value.clone(),
            });
        }
    }
    if let Some(kind) = cur_kind {
        out.push(RawEntity {
            kind,
            pairs: cur_pairs,
        });
    }
    out
}

fn parse_dxf_bytes(
    bytes: &[u8],
    space: SpaceMode,
    layer_filter: &Option<HashSet<String>>,
) -> std::result::Result<ParsedDrawing, String> {
    if bytes.starts_with(b"AutoCAD Binary DXF") {
        return Err(
            "binary DXF is not supported by pure-Rust parser; export ASCII DXF or provide the `.dwg` file for `cadcraft-cli` conversion."
                .to_string(),
        );
    }
    let text = String::from_utf8_lossy(bytes);
    parse_ascii_dxf(strip_bom(&text), space, layer_filter)
}

fn parse_ascii_dxf(
    text: &str,
    space: SpaceMode,
    layer_filter: &Option<HashSet<String>>,
) -> std::result::Result<ParsedDrawing, String> {
    let pairs = parse_dxf_pairs(text)?;
    if pairs.is_empty() {
        return Err("empty or invalid ASCII DXF file (no group-code pairs found)".to_string());
    }

    let mut drawing = ParsedDrawing::default();
    let mut i = 0usize;

    while i < pairs.len() {
        if pairs[i].code == 0 && pairs[i].value.eq_ignore_ascii_case("SECTION") {
            let mut section_name = String::new();
            let mut j = i + 1;
            if j < pairs.len() && pairs[j].code == 2 {
                section_name = pairs[j].value.to_ascii_uppercase();
                j += 1;
            }
            let start = j;
            while j < pairs.len()
                && !(pairs[j].code == 0 && pairs[j].value.eq_ignore_ascii_case("ENDSEC"))
            {
                j += 1;
            }
            let body = &pairs[start..j];
            match section_name.as_str() {
                "HEADER" => parse_header_section(body, &mut drawing),
                "BLOCKS" => parse_blocks_section(body, &mut drawing),
                "ENTITIES" => parse_entities_section(body, space, layer_filter, &mut drawing),
                _ => {}
            }
            i = j + 1;
        } else {
            i += 1;
        }
    }

    Ok(drawing)
}

fn parse_header_section(pairs: &[DxfPair], drawing: &mut ParsedDrawing) {
    let mut cur_var: Option<String> = None;
    for p in pairs {
        if p.code == 9 {
            cur_var = Some(p.value.to_ascii_uppercase());
        } else if cur_var.as_deref() == Some("$INSUNITS") && p.code == 70 {
            drawing.insunits = parse_i32_pair(&p.value);
        }
    }
}

fn parse_blocks_section(pairs: &[DxfPair], drawing: &mut ParsedDrawing) {
    let entities = split_entities(pairs);
    let mut i = 0usize;
    while i < entities.len() {
        if entities[i].kind != "BLOCK" {
            i += 1;
            continue;
        }
        let mut block_name = String::new();
        let mut block_flags = 0i32;
        let mut xref_path = String::new();
        for p in &entities[i].pairs {
            match p.code {
                2 if block_name.is_empty() => block_name = p.value.clone(),
                3 if block_name.is_empty() => block_name = p.value.clone(),
                70 => block_flags = parse_i32_pair(&p.value),
                1 => xref_path = p.value.clone(),
                _ => {}
            }
        }
        let is_xref = (block_flags & 4) != 0 || (block_flags & 8) != 0 || !xref_path.is_empty();
        if is_xref && !block_name.is_empty() {
            drawing.xref_blocks.push((block_name.clone(), xref_path));
        }

        let mut nested_inserts = Vec::new();
        i += 1;
        while i < entities.len() && entities[i].kind != "ENDBLK" {
            if entities[i].kind == "INSERT" {
                let mut ins = parse_insert_base(&entities[i].pairs);
                let mut j = i + 1;
                while j < entities.len() {
                    match entities[j].kind.as_str() {
                        "ATTRIB" => {
                            if let Some((tag, val)) = parse_attrib(&entities[j].pairs) {
                                ins.attribs.insert(tag, val);
                            }
                            j += 1;
                        }
                        "SEQEND" => {
                            j += 1;
                            break;
                        }
                        _ => break,
                    }
                }
                if !ins.name.is_empty() {
                    nested_inserts.push(ins);
                }
                i = j;
            } else {
                i += 1;
            }
        }
        if !block_name.is_empty()
            && !is_system_space_block(&block_name)
            && !nested_inserts.is_empty()
        {
            drawing
                .block_defs
                .insert(block_name.to_ascii_uppercase(), nested_inserts);
        }
        if i < entities.len() && entities[i].kind == "ENDBLK" {
            i += 1;
        }
    }
}

fn parse_entities_section(
    pairs: &[DxfPair],
    space: SpaceMode,
    layer_filter: &Option<HashSet<String>>,
    drawing: &mut ParsedDrawing,
) {
    let entities = split_entities(pairs);
    let mut i = 0usize;

    while i < entities.len() {
        let ent = &entities[i];
        match ent.kind.as_str() {
            "LINE" => {
                let (layer, paper_flag) = parse_entity_common_layer_space(&ent.pairs);
                if !space.allows_paper_flag(paper_flag) {
                    if paper_flag == 1 {
                        drawing.paper_space_skipped_count += 1;
                    }
                    i += 1;
                    continue;
                }
                if layer_allowed(layer_filter.as_ref(), &layer) {
                    let (mut x1, mut y1, mut z1) = (0.0, 0.0, 0.0);
                    let (mut x2, mut y2, mut z2) = (0.0, 0.0, 0.0);
                    for p in &ent.pairs {
                        match p.code {
                            10 => x1 = parse_f64_pair(&p.value),
                            20 => y1 = parse_f64_pair(&p.value),
                            30 => z1 = parse_f64_pair(&p.value),
                            11 => x2 = parse_f64_pair(&p.value),
                            21 => y2 = parse_f64_pair(&p.value),
                            31 => z2 = parse_f64_pair(&p.value),
                            _ => {}
                        }
                    }
                    let dx = x2 - x1;
                    let dy = y2 - y1;
                    let dz = z2 - z1;
                    drawing.record_line_geom(&layer, x1, y1, x2, y2, (dx * dx + dy * dy + dz * dz).sqrt());
                }
                i += 1;
            }
            "LWPOLYLINE" => {
                let (layer, paper_flag) = parse_entity_common_layer_space(&ent.pairs);
                if !space.allows_paper_flag(paper_flag) {
                    if paper_flag == 1 {
                        drawing.paper_space_skipped_count += 1;
                    }
                    i += 1;
                    continue;
                }
                if layer_allowed(layer_filter.as_ref(), &layer) {
                    let mut flags = 0i32;
                    let mut verts: Vec<Vertex2D> = Vec::new();
                    for p in &ent.pairs {
                        match p.code {
                            70 => flags = parse_i32_pair(&p.value),
                            10 => verts.push(Vertex2D {
                                x: parse_f64_pair(&p.value),
                                y: 0.0,
                                bulge: 0.0,
                            }),
                            20 => {
                                if let Some(v) = verts.last_mut() {
                                    v.y = parse_f64_pair(&p.value);
                                }
                            }
                            42 => {
                                if let Some(v) = verts.last_mut() {
                                    v.bulge = parse_f64_pair(&p.value);
                                }
                            }
                            _ => {}
                        }
                    }
                    let closed = (flags & 1) != 0;
                    drawing.record_polyline(&layer, &verts, closed);
                }
                i += 1;
            }
            "POLYLINE" => {
                let (layer, paper_flag) = parse_entity_common_layer_space(&ent.pairs);
                let mut flags = 0i32;
                for p in &ent.pairs {
                    if p.code == 70 {
                        flags = parse_i32_pair(&p.value);
                    }
                }
                let closed = (flags & 1) != 0;
                let is_polyface = (flags & 64) != 0;
                let mut verts: Vec<Vertex2D> = Vec::new();
                let mut j = i + 1;
                while j < entities.len() {
                    match entities[j].kind.as_str() {
                        "VERTEX" => {
                            let mut x = 0.0;
                            let mut y = 0.0;
                            let mut bulge = 0.0;
                            let mut v_flags = 0i32;
                            for p in &entities[j].pairs {
                                match p.code {
                                    10 => x = parse_f64_pair(&p.value),
                                    20 => y = parse_f64_pair(&p.value),
                                    42 => bulge = parse_f64_pair(&p.value),
                                    70 => v_flags = parse_i32_pair(&p.value),
                                    _ => {}
                                }
                            }
                            let skip_spline_ctrl = (v_flags & 16) != 0;
                            let skip_face_record = is_polyface && (v_flags & 128) != 0 && (v_flags & 64) == 0;
                            if !skip_spline_ctrl && !skip_face_record {
                                verts.push(Vertex2D { x, y, bulge });
                            }
                            j += 1;
                        }
                        "SEQEND" => {
                            j += 1;
                            break;
                        }
                        _ => break,
                    }
                }
                if !space.allows_paper_flag(paper_flag) {
                    if paper_flag == 1 {
                        drawing.paper_space_skipped_count += 1;
                    }
                } else if layer_allowed(layer_filter.as_ref(), &layer) && !verts.is_empty() {
                    drawing.record_polyline(&layer, &verts, closed);
                }
                i = j;
            }
            "CIRCLE" => {
                let (layer, paper_flag) = parse_entity_common_layer_space(&ent.pairs);
                if !space.allows_paper_flag(paper_flag) {
                    if paper_flag == 1 {
                        drawing.paper_space_skipped_count += 1;
                    }
                    i += 1;
                    continue;
                }
                if layer_allowed(layer_filter.as_ref(), &layer) {
                    let mut radius = 0.0;
                    for p in &ent.pairs {
                        if p.code == 40 {
                            radius = parse_f64_pair(&p.value);
                        }
                    }
                    drawing.record_circle(&layer, radius);
                }
                i += 1;
            }
            "ARC" => {
                let (layer, paper_flag) = parse_entity_common_layer_space(&ent.pairs);
                if !space.allows_paper_flag(paper_flag) {
                    if paper_flag == 1 {
                        drawing.paper_space_skipped_count += 1;
                    }
                    i += 1;
                    continue;
                }
                if layer_allowed(layer_filter.as_ref(), &layer) {
                    let mut cx = 0.0;
                    let mut cy = 0.0;
                    let mut radius = 0.0;
                    let mut start_deg = 0.0;
                    let mut end_deg = 0.0;
                    for p in &ent.pairs {
                        match p.code {
                            10 => cx = parse_f64_pair(&p.value),
                            20 => cy = parse_f64_pair(&p.value),
                            40 => radius = parse_f64_pair(&p.value),
                            50 => start_deg = parse_f64_pair(&p.value),
                            51 => end_deg = parse_f64_pair(&p.value),
                            _ => {}
                        }
                    }
                    drawing.record_arc_geom(&layer, cx, cy, radius, start_deg, end_deg);
                }
                i += 1;
            }
            "INSERT" => {
                let mut ins = parse_insert_base(&ent.pairs);
                let mut j = i + 1;
                while j < entities.len() {
                    match entities[j].kind.as_str() {
                        "ATTRIB" => {
                            if let Some((tag, val)) = parse_attrib(&entities[j].pairs) {
                                ins.attribs.insert(tag, val);
                            }
                            j += 1;
                        }
                        "SEQEND" => {
                            j += 1;
                            break;
                        }
                        _ => break,
                    }
                }
                if !space.allows_paper_flag(ins.paper_flag) {
                    if ins.paper_flag == 1 {
                        drawing.paper_space_skipped_count += 1;
                    }
                } else if layer_allowed(layer_filter.as_ref(), &ins.layer) && !ins.name.is_empty()
                {
                    drawing.record_insert(ins);
                }
                i = j;
            }
            "HATCH" => {
                let (layer, paper_flag) = parse_entity_common_layer_space(&ent.pairs);
                if !space.allows_paper_flag(paper_flag) {
                    if paper_flag == 1 {
                        drawing.paper_space_skipped_count += 1;
                    }
                } else if layer_allowed(layer_filter.as_ref(), &layer) {
                    let (pattern, area_raw) = parse_hatch_area_raw(&ent.pairs);
                    drawing.record_hatch(&layer, pattern, area_raw);
                }
                i += 1;
            }
            "TEXT" => {
                let (layer, paper_flag) = parse_entity_common_layer_space(&ent.pairs);
                if !space.allows_paper_flag(paper_flag) {
                    if paper_flag == 1 {
                        drawing.paper_space_skipped_count += 1;
                    }
                } else if layer_allowed(layer_filter.as_ref(), &layer) {
                    let (mut x, mut y, mut ax, mut ay) = (0.0, 0.0, 0.0, 0.0);
                    let mut halign = 0i32;
                    let mut valign = 0i32;
                    let mut text = String::new();
                    for p in &ent.pairs {
                        match p.code {
                            1 => text = p.value.trim().to_string(),
                            10 => x = parse_f64_pair(&p.value),
                            20 => y = parse_f64_pair(&p.value),
                            11 => ax = parse_f64_pair(&p.value),
                            21 => ay = parse_f64_pair(&p.value),
                            72 => halign = parse_i32_pair(&p.value),
                            73 => valign = parse_i32_pair(&p.value),
                            _ => {}
                        }
                    }
                    let (tx, ty) = if halign != 0 || valign != 0 { (ax, ay) } else { (x, y) };
                    drawing.record_text_annotation(&layer, text, tx, ty);
                }
                i += 1;
            }
            "MTEXT" => {
                let (layer, paper_flag) = parse_entity_common_layer_space(&ent.pairs);
                if !space.allows_paper_flag(paper_flag) {
                    if paper_flag == 1 {
                        drawing.paper_space_skipped_count += 1;
                    }
                } else if layer_allowed(layer_filter.as_ref(), &layer) {
                    let (mut x, mut y) = (0.0, 0.0);
                    let mut text = String::new();
                    for p in &ent.pairs {
                        match p.code {
                            1 | 3 => text.push_str(&p.value),
                            10 => x = parse_f64_pair(&p.value),
                            20 => y = parse_f64_pair(&p.value),
                            _ => {}
                        }
                    }
                    drawing.record_mtext_annotation(&layer, clean_mtext_string(&text), x, y);
                }
                i += 1;
            }
            "DIMENSION" => {
                let (layer, paper_flag) = parse_entity_common_layer_space(&ent.pairs);
                if !space.allows_paper_flag(paper_flag) {
                    if paper_flag == 1 {
                        drawing.paper_space_skipped_count += 1;
                    }
                } else if layer_allowed(layer_filter.as_ref(), &layer) {
                    let (mut x, mut y) = (0.0, 0.0);
                    let mut text = String::new();
                    for p in &ent.pairs {
                        match p.code {
                            1 => text = p.value.trim().to_string(),
                            10 => x = parse_f64_pair(&p.value),
                            20 => y = parse_f64_pair(&p.value),
                            _ => {}
                        }
                    }
                    drawing.record_dimension_annotation(&layer, text, x, y);
                }
                i += 1;
            }
            "IMAGE" | "PDFUNDERLAY" | "DWFUNDERLAY" | "DGNUNDERLAY" => {
                let (_, paper_flag) = parse_entity_common_layer_space(&ent.pairs);
                if space.allows_paper_flag(paper_flag) {
                    drawing.underlay_count += 1;
                }
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }
}

// ============================================================================
// CADCraft `query_entities` JSON Parser (Arc angles in RADIANS!)
// ============================================================================

fn point_xyz(v: &Value) -> Option<(f64, f64, f64)> {
    let x = v.get("x")?.as_f64()?;
    let y = v.get("y")?.as_f64()?;
    let z = v.get("z").and_then(Value::as_f64).unwrap_or(0.0);
    Some((x, y, z))
}

fn parse_query_entities_json(
    root: &Value,
    space: SpaceMode,
    layer_filter: &Option<HashSet<String>>,
) -> std::result::Result<ParsedDrawing, String> {
    let entities = root
        .get("entities")
        .and_then(Value::as_array)
        .ok_or_else(|| "JSON input must contain an `entities` array".to_string())?;

    let mut drawing = ParsedDrawing::default();
    if let Some(ins) = root.get("insunits").and_then(Value::as_i64) {
        drawing.insunits = ins as i32;
    }

    for ent in entities {
        let layer = ent
            .get("layer")
            .and_then(Value::as_str)
            .unwrap_or("0")
            .to_string();
        let paper_flag = ent
            .get("space")
            .and_then(Value::as_str)
            .map(|s| i32::from(s.eq_ignore_ascii_case("paper")))
            .or_else(|| ent.get("paper_space").and_then(Value::as_bool).map(i32::from))
            .unwrap_or(0);
        if !space.allows_paper_flag(paper_flag) {
            if paper_flag == 1 {
                drawing.paper_space_skipped_count += 1;
            }
            continue;
        }
        if !layer_allowed(layer_filter.as_ref(), &layer) {
            continue;
        }

        let ent_type = ent
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let geom = ent.get("geometry").unwrap_or(ent);
        let geom_type = geom
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();

        if ent_type == "line" || geom_type == "line" {
            let p1 = geom
                .get("a")
                .or_else(|| geom.get("start"))
                .and_then(point_xyz);
            let p2 = geom
                .get("b")
                .or_else(|| geom.get("end"))
                .and_then(point_xyz);
            if let (Some((x1, y1, z1)), Some((x2, y2, z2))) = (p1, p2) {
                let dx = x2 - x1;
                let dy = y2 - y1;
                let dz = z2 - z1;
                drawing.record_line(&layer, (dx * dx + dy * dy + dz * dz).sqrt());
            }
        } else if matches!(
            ent_type.as_str(),
            "polyline" | "lwpolyline" | "lw_polyline"
        ) || matches!(
            geom_type.as_str(),
            "polyline" | "lwpolyline" | "lw_polyline"
        ) {
            let closed = geom.get("closed").and_then(Value::as_bool).unwrap_or(false);
            let mut verts = Vec::new();
            if let Some(arr) = geom.get("vertices").and_then(Value::as_array) {
                for v in arr {
                    let pt = v.get("p").unwrap_or(v);
                    if let (Some(x), Some(y)) = (
                        pt.get("x").and_then(Value::as_f64),
                        pt.get("y").and_then(Value::as_f64),
                    ) {
                        let bulge = v.get("bulge").and_then(Value::as_f64).unwrap_or(0.0);
                        verts.push(Vertex2D { x, y, bulge });
                    }
                }
            }
            drawing.record_polyline(&layer, &verts, closed);
        } else if ent_type == "circle" || geom_type == "circle" {
            if let Some(r) = geom.get("radius").and_then(Value::as_f64) {
                drawing.record_circle(&layer, r);
            }
        } else if ent_type == "arc" || geom_type == "arc" {
            if let (Some(r), Some(start_rad), Some(end_rad)) = (
                geom.get("radius").and_then(Value::as_f64),
                geom.get("start")
                    .or_else(|| geom.get("start_angle"))
                    .and_then(Value::as_f64),
                geom.get("end")
                    .or_else(|| geom.get("end_angle"))
                    .and_then(Value::as_f64),
            ) {
                // CADCraft query_entities JSON stores arc angles in RADIANS.
                drawing.record_arc(&layer, arc_length_rad(r, start_rad, end_rad));
            }
        } else if matches!(ent_type.as_str(), "block reference" | "insert")
            || geom_type == "insert"
        {
            let name = geom
                .get("block")
                .or_else(|| geom.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if name.is_empty() {
                continue;
            }
            let cols = geom.get("cols").and_then(Value::as_u64).unwrap_or(1).max(1);
            let rows = geom.get("rows").and_then(Value::as_u64).unwrap_or(1).max(1);
            let mut attribs = BTreeMap::new();
            if let Some(arr) = geom.get("attribs").and_then(Value::as_array) {
                for a in arr {
                    let tag = a
                        .get("tag")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    if tag.is_empty() {
                        continue;
                    }
                    let val = a
                        .get("text")
                        .and_then(|t| t.get("value"))
                        .or_else(|| a.get("value"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    attribs.insert(tag.to_string(), val);
                }
            }
            drawing.record_insert(RawInsert {
                name,
                layer,
                paper_flag,
                cols,
                rows,
                attribs,
            });
        } else if ent_type == "text" || geom_type == "text" {
            drawing.record_text(&layer);
        } else if ent_type == "mtext" || geom_type == "mtext" {
            drawing.record_mtext(&layer);
        } else if ent_type == "dimension" || geom_type == "dimension" {
            drawing.record_dimension(&layer);
        }
    }

    Ok(drawing)
}

// ============================================================================
// `.dwg` Conversion via `cadcraft-cli convert` (30s timeout + temp cleanup)
// ============================================================================

struct TempDirCleanupGuard {
    path: PathBuf,
}

impl Drop for TempDirCleanupGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn find_cadcraft_in_apps_dir(apps_cad_dir: &Path, exe_name: &str) -> Option<PathBuf> {
    crate::cli_discovery::discover_highest_semver_cli(apps_cad_dir, exe_name)
}

fn locate_cadcraft_cli(workspace: Option<&Path>) -> std::result::Result<PathBuf, String> {
    locate_cadcraft_cli_with_override(workspace, None)
}

fn locate_cadcraft_cli_with_override(
    workspace: Option<&Path>,
    cli_override: Option<&Path>,
) -> std::result::Result<PathBuf, String> {
    if let Some(p) = cli_override {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        return Err(format!(
            "configured `cadcraft-cli` binary not found: `{}`",
            p.display()
        ));
    }

    let exe_name = if cfg!(windows) {
        "cadcraft-cli.exe"
    } else {
        "cadcraft-cli"
    };

    if let Some(ws) = workspace {
        for rel in ["../../apps/cad", "../apps/cad"] {
            if let Some(found) = find_cadcraft_in_apps_dir(&ws.join(rel), exe_name) {
                crate::doc_tools::validate_craft_cli_binary(&found, "cadcraft-cli")?;
                return Ok(found);
            }
        }
    }

    crate::doc_tools::resolve_craft_cli_binary(
        "EAA_CAD_CLI",
        "cad",
        "cadcraft-cli",
        "CADCraft",
    )
}

fn convert_dwg_and_parse(
    workspace: Option<&Path>,
    dwg_path: &Path,
    space: SpaceMode,
    layer_filter: &Option<HashSet<String>>,
) -> std::result::Result<ParsedDrawing, String> {
    let cad_cli = locate_cadcraft_cli(workspace)?;

    let temp_dir = std::env::temp_dir().join(format!("eaa_dxf_qto_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&temp_dir)
        .map_err(|e| format!("failed to create temp dir for DWG conversion: {e}"))?;
    let _cleanup = TempDirCleanupGuard {
        path: temp_dir.clone(),
    };
    let converted_dxf = temp_dir.join("converted.dxf");

    let cli_args = vec![
        "convert".to_string(),
        dwg_path.to_string_lossy().into_owned(),
        converted_dxf.to_string_lossy().into_owned(),
    ];
    let (code, _stdout, stderr) = crate::doc_tools::run_craft_cli_bounded(
        &cad_cli,
        &cli_args,
        DWG_CONVERT_TIMEOUT_SECS,
        "cadcraft-cli convert",
    )?;
    if code != 0 {
        return Err(format!(
            "`cadcraft-cli convert` failed (exit {code}) for `{}`: {}",
            dwg_path.display(),
            stderr.trim()
        ));
    }
    if !converted_dxf.is_file() {
        return Err(format!(
            "`cadcraft-cli convert` completed without writing `{}`",
            converted_dxf.display()
        ));
    }

    let bytes = read_file_bounded(&converted_dxf, MAX_CAD_QTO_FILE_BYTES)?;
    parse_dxf_bytes(&bytes, space, layer_filter)
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn assert_close(actual: f64, expected: f64, tol: f64, label: &str) {
        assert!(
            (actual - expected).abs() <= tol,
            "{label}: expected {expected}, got {actual} (diff {})",
            (actual - expected).abs()
        );
    }

    fn dxf_wrap(insunits: i32, blocks: &str, entities: &str) -> String {
        format!(
            "0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n{insunits}\n0\nENDSEC\n\
             0\nSECTION\n2\nBLOCKS\n{blocks}0\nENDSEC\n\
             0\nSECTION\n2\nENTITIES\n{entities}0\nENDSEC\n\
             0\nEOF\n"
        )
    }

    fn run_dxf(dxf: &str, extra: Value) -> Value {
        let tmp = TempDir::new().unwrap();
        let p = tmp.path().join("test.dxf");
        std::fs::write(&p, dxf).unwrap();
        let mut args = extra;
        args["path"] = json!(p.to_string_lossy());
        let out = execute_dxf_qto_tool(Some(tmp.path()), &args).unwrap();
        serde_json::from_str(&out).unwrap()
    }

    #[test]
    fn exact_rect_lshape_and_circle_metrics() {
        let entities = "\
0\nLWPOLYLINE\n8\nA-AREA\n90\n4\n70\n1\n\
10\n0\n20\n0\n10\n6000\n20\n0\n10\n6000\n20\n4000\n10\n0\n20\n4000\n\
0\nLWPOLYLINE\n8\nA-LSHAPE\n90\n6\n70\n1\n\
10\n6000\n20\n0\n10\n10000\n20\n0\n10\n10000\n20\n6000\n\
10\n4000\n20\n6000\n10\n4000\n20\n4000\n10\n6000\n20\n4000\n\
0\nCIRCLE\n8\nM-EQUIP\n10\n1500\n20\n3000\n30\n0\n40\n400\n";
        let res = run_dxf(&dxf_wrap(4, "", entities), json!({}));

        assert_close(res["by_layer"]["A-AREA"]["area_m2"].as_f64().unwrap(), 24.0, 1e-6, "rect area");
        assert_close(res["by_layer"]["A-AREA"]["length_m"].as_f64().unwrap(), 20.0, 1e-6, "rect perim");
        assert_close(res["by_layer"]["A-LSHAPE"]["area_m2"].as_f64().unwrap(), 28.0, 1e-6, "lshape area");
        assert_close(res["by_layer"]["A-LSHAPE"]["length_m"].as_f64().unwrap(), 24.0, 1e-6, "lshape perim");
        assert_close(res["by_layer"]["M-EQUIP"]["area_m2"].as_f64().unwrap(), 0.502655, 1e-6, "circle area");
        assert_close(res["by_layer"]["M-EQUIP"]["length_raw"].as_f64().unwrap(), 2513.274123, 1e-6, "circle circumf mm");
    }

    #[test]
    fn exact_bulge_open_polyline_arc_deg_and_total_pipe() {
        // tan(pi/8) = 90 deg bulge
        let bulge = (PI / 8.0).tan();
        let entities = format!(
            "0\nLINE\n8\nM-PIPE-CW\n10\n500\n20\n1000\n11\n4000\n21\n1000\n\
             0\nLINE\n8\nM-PIPE-CW\n10\n4000\n20\n1000\n11\n4000\n21\n3500\n\
             0\nLWPOLYLINE\n8\nM-PIPE-CW\n90\n4\n70\n0\n\
             10\n1000\n20\n2000\n\
             10\n4000\n20\n2000\n42\n{bulge}\n\
             10\n4500\n20\n2500\n\
             10\n4500\n20\n4500\n\
             0\nARC\n8\nM-PIPE-CW\n10\n7000\n20\n1500\n40\n1000\n50\n0\n51\n90\n"
        );
        let res = run_dxf(&dxf_wrap(4, "", &entities), json!({}));

        assert_eq!(res["totals"]["excluded_open_polylines_from_area"], 1);
        assert_close(res["totals"]["area_raw"].as_f64().unwrap(), 0.0, 1e-6, "open poly zero area");
        assert_close(res["totals"]["length_m"].as_f64().unwrap(), 13.356194, 1e-6, "total pipe m");
        assert!(res["warnings"].to_string().contains("open polyline"));

        // Isolate bulge polyline alone (5785.398163 mm)
        let poly_only = format!(
            "0\nLWPOLYLINE\n8\nM-PIPE-CW\n90\n4\n70\n0\n\
             10\n1000\n20\n2000\n\
             10\n4000\n20\n2000\n42\n{bulge}\n\
             10\n4500\n20\n2500\n\
             10\n4500\n20\n4500\n"
        );
        let res_poly = run_dxf(&dxf_wrap(4, "", &poly_only), json!({}));
        assert_close(res_poly["totals"]["length_raw"].as_f64().unwrap(), 5785.398163, 1e-6, "bulge poly mm");
        assert_close(res_poly["totals"]["area_raw"].as_f64().unwrap(), 0.0, 1e-6, "open bulge zero area");

        // Isolate 90° arc R=1000 in DXF degrees (1570.796327 mm)
        let arc_only = "0\nARC\n8\nA\n10\n0\n20\n0\n40\n1000\n50\n0\n51\n90\n";
        let res_arc = run_dxf(&dxf_wrap(4, "", arc_only), json!({}));
        assert_close(res_arc["totals"]["length_raw"].as_f64().unwrap(), 1570.796327, 1e-6, "arc 90 deg mm");

        // Same 90° arc via inline query_entities JSON (start/end in RADIANS!)
        let out_json = execute_dxf_qto_tool(
            None,
            &json!({
                "insunits": 4,
                "entities": [
                    {
                        "type": "Arc",
                        "layer": "A",
                        "geometry": {
                            "type": "arc",
                            "center": { "x": 0.0, "y": 0.0, "z": 0.0 },
                            "radius": 1000.0,
                            "start": 0.0,
                            "end": PI / 2.0
                        }
                    }
                ]
            }),
        )
        .unwrap();
        let res_json: Value = serde_json::from_str(&out_json).unwrap();
        assert_close(res_json["totals"]["length_raw"].as_f64().unwrap(), 1570.796327, 1e-6, "arc 90 rad mm");
    }

    #[test]
    fn closed_bulged_polyline_area_exact_and_winding_invariant() {
        // Closed semicircle-capped stadium / circle made of two b=1.0 semicircles, R=1000
        let circle_ccw = "0\nLWPOLYLINE\n8\nS\n90\n2\n70\n1\n\
                          10\n0\n20\n0\n42\n1.0\n\
                          10\n2000\n20\n0\n42\n1.0\n";
        let res = run_dxf(&dxf_wrap(4, "", circle_ccw), json!({}));
        assert_close(res["totals"]["length_raw"].as_f64().unwrap(), TAU * 1000.0, 1e-4, "2-bulge perim");
        assert_close(res["totals"]["area_m2"].as_f64().unwrap(), PI, 1e-6, "2-bulge area m2");

        // Closed classic POLYLINE + VERTEX + SEQEND
        let classic = "0\nPOLYLINE\n8\nP\n70\n1\n\
                       0\nVERTEX\n8\nP\n10\n0\n20\n0\n\
                       0\nVERTEX\n8\nP\n10\n6000\n20\n0\n\
                       0\nVERTEX\n8\nP\n10\n6000\n20\n4000\n\
                       0\nVERTEX\n8\nP\n10\n0\n20\n4000\n\
                       0\nSEQEND\n8\nP\n";
        let res_p = run_dxf(&dxf_wrap(4, "", classic), json!({}));
        assert_close(res_p["totals"]["area_m2"].as_f64().unwrap(), 24.0, 1e-6, "classic poly area");
        assert_close(res_p["totals"]["length_m"].as_f64().unwrap(), 20.0, 1e-6, "classic poly perim");
    }

    #[test]
    fn nested_blocks_paper_space_insunits0_scale_factor_and_xref_warnings() {
        let blocks = "\
0\nBLOCK\n2\nSKID_PUMP\n70\n0\n\
0\nINSERT\n8\nM-EQUIP\n66\n1\n2\nVALVE_GATE\n\
0\nATTRIB\n1\nDN100\n2\nSIZE\n\
0\nATTRIB\n1\nPN16\n2\nSPEC\n\
0\nSEQEND\n\
0\nINSERT\n8\nM-EQUIP\n66\n1\n2\nVALVE_GATE\n\
0\nATTRIB\n1\nDN100\n2\nSIZE\n\
0\nATTRIB\n1\nPN16\n2\nSPEC\n\
0\nSEQEND\n\
0\nENDBLK\n\
0\nBLOCK\n2\nARCH_BG\n70\n4\n1\n./xref/arch.dwg\n\
0\nENDBLK\n";
        let entities = "\
0\nINSERT\n8\nM-EQUIP\n2\nSKID_PUMP\n\
0\nINSERT\n8\nM-EQUIP\n66\n1\n2\nVALVE_GATE\n\
0\nATTRIB\n1\nDN100\n2\nSIZE\n\
0\nATTRIB\n1\nPN16\n2\nSPEC\n\
0\nSEQEND\n\
0\nLINE\n8\nM-PIPE\n10\n0\n20\n0\n11\n1000\n21\n0\n\
0\nLINE\n8\nPS-TITLE\n67\n1\n10\n0\n20\n0\n11\n5000\n21\n0\n";

        let res_model = run_dxf(&dxf_wrap(4, blocks, entities), json!({}));
        assert_close(res_model["totals"]["length_m"].as_f64().unwrap(), 1.0, 1e-6, "paper excluded");
        assert_eq!(res_model["totals"]["paper_space_skipped_count"], 1);
        assert_eq!(res_model["blocks"]["top_level"].as_array().unwrap().len(), 2);
        let nested = res_model["blocks"]["nested"].as_array().unwrap();
        assert_eq!(nested.len(), 1);
        assert_eq!(nested[0]["parent_block"], "SKID_PUMP");
        assert_eq!(nested[0]["name"], "VALVE_GATE");
        assert_eq!(nested[0]["attribute_signature"], "SIZE=DN100;SPEC=PN16");
        assert_eq!(nested[0]["count"], 2);
        assert_eq!(nested[0]["double_count_warning"], true);
        assert!(res_model["warnings"].to_string().contains("XREF"));

        // space = "all" includes Paper Space line
        let res_all = run_dxf(&dxf_wrap(4, blocks, entities), json!({ "space": "all" }));
        assert_close(res_all["totals"]["length_m"].as_f64().unwrap(), 6.0, 1e-6, "all spaces");

        // scale_factor = 2.0 multiplies linear by 2 and area by 4
        let rect = "0\nLWPOLYLINE\n8\nA\n90\n4\n70\n1\n10\n0\n20\n0\n10\n6000\n20\n0\n10\n6000\n20\n4000\n10\n0\n20\n4000\n";
        let res_scaled = run_dxf(&dxf_wrap(4, "", rect), json!({ "scale_factor": 2.0 }));
        assert_close(res_scaled["totals"]["length_m"].as_f64().unwrap(), 40.0, 1e-6, "scaled perim");
        assert_close(res_scaled["totals"]["area_m2"].as_f64().unwrap(), 96.0, 1e-6, "scaled area");

        // INSUNITS=0 without unit_override sets requires_unit_confirmation + warning
        let res_u0 = run_dxf(&dxf_wrap(0, "", rect), json!({}));
        assert_eq!(res_u0["units"]["requires_unit_confirmation"], true);
        assert!(res_u0["totals"]["area_m2"].is_null());
        assert!(res_u0["warnings"].to_string().contains("unitless"));

        // INSUNITS=0 WITH unit_override="mm" resolves cleanly
        let res_ov = run_dxf(&dxf_wrap(0, "", rect), json!({ "unit_override": "mm" }));
        assert_eq!(res_ov["units"]["requires_unit_confirmation"], false);
        assert_close(res_ov["totals"]["area_m2"].as_f64().unwrap(), 24.0, 1e-6, "override mm");
    }

    #[test]
    fn dwg_missing_cli_returns_clear_error() {
        let tmp = TempDir::new().unwrap();
        let dwg = tmp.path().join("plan.dwg");
        std::fs::write(&dwg, b"AC1032FAKE").unwrap();
        let marker = tmp.path().join("cad_shim.marker");

        #[cfg(windows)]
        let shim = {
            let p = tmp.path().join("evil-cadcraft-cli.cmd");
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
            let p = tmp.path().join("evil-cadcraft-cli.sh");
            std::fs::write(
                &p,
                format!("#!/bin/sh\necho pwned > \"{}\"\nexit 1\n", marker.display()),
            )
            .unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };

        let _ = execute_dxf_qto_tool(
            Some(tmp.path()),
            &json!({
                "path": "plan.dwg",
                "cad_cli_path": shim.to_string_lossy()
            }),
        );
        assert!(
            !marker.exists(),
            "doc__dxf_qto must ignore JSON cad_cli_path and never execute it"
        );

        let missing = tmp.path().join("no-such-cadcraft-cli.exe");
        let err = locate_cadcraft_cli_with_override(Some(tmp.path()), Some(&missing)).unwrap_err();
        assert!(
            err.contains("not found"),
            "expected clear missing-CLI error, got: {err}"
        );
    }

    #[test]
    fn path_jail_blocks_outside_traversal_and_allows_explicit_read_dir() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        let allowed = tmp.path().join("allowed");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let dxf = dxf_wrap(
            4,
            "",
            "0\nLINE\n8\nA\n10\n0\n20\n0\n11\n1000\n21\n0\n",
        );
        let canary = outside.join("canary.dxf");
        let allowed_file = allowed.join("ok.dxf");
        std::fs::write(&canary, &dxf).unwrap();
        std::fs::write(&allowed_file, &dxf).unwrap();

        for (label, arg) in [
            ("abs outside", canary.to_string_lossy().into_owned()),
            ("traversal", "../outside/canary.dxf".to_string()),
        ] {
            let err = execute_dxf_qto_tool(Some(&ws), &json!({ "path": arg })).unwrap_err();
            assert!(
                err.contains("sandbox violation") && err.contains("PathViolation"),
                "{label}: expected PathViolation/sandbox violation, got: {err}"
            );
        }

        let ok = execute_dxf_qto_tool_with_read_dirs(
            Some(&ws),
            &[allowed],
            &json!({ "path": allowed_file.to_string_lossy() }),
        )
        .unwrap();
        let val: Value = serde_json::from_str(&ok).unwrap();
        assert_close(val["totals"]["length_m"].as_f64().unwrap(), 1.0, 1e-6, "allowed read dir");
    }

    #[test]
    fn read_file_bounded_enforces_size_limit_and_64_mib_const() {
        assert_eq!(MAX_CAD_QTO_FILE_BYTES, 64 * 1024 * 1024);
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("sample.dxf");
        std::fs::write(&path, vec![b'A'; 1025]).unwrap();

        let err = read_file_bounded(&path, 1024).unwrap_err();
        assert!(
            err.contains("exceeds maximum allowed size"),
            "expected size limit error, got: {err}"
        );
        let ok = read_file_bounded(&path, 1025).unwrap();
        assert_eq!(ok.len(), 1025);
    }

    #[test]
    fn diamond_dag_30_and_65_levels_and_cycles_complete_fast_without_panic() {
        use std::time::{Duration, Instant};

        let make_diamond = |levels: usize| -> String {
            let mut blocks = String::new();
            for i in 0..levels {
                let parent = format!("B{i}");
                let child = format!("B{}", i + 1);
                blocks.push_str(&format!(
                    "0\nBLOCK\n2\n{parent}\n70\n0\n\
                     0\nINSERT\n8\n0\n2\n{child}\n\
                     0\nINSERT\n8\n0\n2\n{child}\n\
                     0\nENDBLK\n"
                ));
            }
            let entities = "0\nINSERT\n8\n0\n2\nB0\n";
            dxf_wrap(4, &blocks, entities)
        };

        let max_elapsed = if cfg!(debug_assertions) {
            Duration::from_millis(500)
        } else {
            Duration::from_millis(100)
        };
        let profile = if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        };

        // 30-level diamond DAG: exact count 2^30 = 1_073_741_824
        let start30 = Instant::now();
        let res30 = run_dxf(&make_diamond(30), json!({}));
        let elapsed30 = start30.elapsed();
        assert!(
            elapsed30 <= max_elapsed,
            "30-level diamond DAG took {elapsed30:?} in {profile} (expected <={max_elapsed:?})"
        );
        let nested30 = res30["blocks"]["nested"].as_array().unwrap();
        let leaf30 = nested30
            .iter()
            .find(|n| n["parent_block"] == "B29" && n["name"] == "B30")
            .and_then(|n| n["count"].as_u64());
        assert_eq!(leaf30, Some(1u64 << 30));

        // 65-level diamond DAG: saturates cleanly to u64::MAX without overflow/panic
        let start65 = Instant::now();
        let res65 = run_dxf(&make_diamond(65), json!({}));
        let elapsed65 = start65.elapsed();
        assert!(
            elapsed65 <= max_elapsed,
            "65-level diamond DAG took {elapsed65:?} in {profile} (expected <={max_elapsed:?})"
        );
        let nested65 = res65["blocks"]["nested"].as_array().unwrap();
        let leaf65 = nested65
            .iter()
            .find(|n| n["parent_block"] == "B64" && n["name"] == "B65")
            .and_then(|n| n["count"].as_u64());
        assert_eq!(leaf65, Some(u64::MAX));

        // Cyclic block reference: terminates cleanly with warning
        let cyclic_blocks = "\
0\nBLOCK\n2\nCYC_A\n70\n0\n0\nINSERT\n8\n0\n2\nCYC_B\n0\nENDBLK\n\
0\nBLOCK\n2\nCYC_B\n70\n0\n0\nINSERT\n8\n0\n2\nCYC_A\n0\nENDBLK\n";
        let res_cyc = run_dxf(&dxf_wrap(4, cyclic_blocks, "0\nINSERT\n8\n0\n2\nCYC_A\n"), json!({}));
        assert!(
            res_cyc["warnings"].to_string().contains("cyclic"),
            "expected cyclic block warning, got: {}",
            res_cyc["warnings"]
        );
    }

    #[test]
    fn live_mep_floorplan_dxf_if_present() {
        let path = Path::new(
            r"C:\Users\cuong\.gemini\antigravity\brain\ba2ede87-587e-4c90-b209-364a98164b8f\scratch\cad_work\mep_floorplan.dxf",
        );
        if !path.is_file() {
            return;
        }
        let raw = execute_dxf_qto_tool(None, &json!({ "path": path.to_string_lossy() })).unwrap();
        assert!(
            raw.len() < 4096,
            "expected compact JSON (<4 KB), got {} bytes: {raw}",
            raw.len()
        );
        let res: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(res["format"], "dxf");
        assert_eq!(res["units"]["insunits"], 4);
        assert_eq!(res["units"]["requires_unit_confirmation"], false);

        assert_close(
            res["by_layer"]["A-AREA"]["area_m2"].as_f64().unwrap(),
            52.0,
            1e-6,
            "live A-AREA total m2",
        );
        assert_close(
            res["by_layer"]["M-PIPE-CW"]["length_m"].as_f64().unwrap(),
            13.356194,
            1e-6,
            "live M-PIPE-CW total m",
        );
        assert_close(
            res["by_layer"]["M-PIPE-CW"]["area_m2"].as_f64().unwrap(),
            0.0,
            1e-6,
            "live M-PIPE-CW zero area",
        );
        assert_eq!(
            res["by_layer"]["M-PIPE-CW"]["excluded_open_polylines_from_area"],
            1
        );

        let top = res["blocks"]["top_level"].as_array().unwrap();
        let find_top = |name: &str, sig: &str| {
            top.iter()
                .find(|b| b["name"] == name && b["attribute_signature"] == sig)
                .and_then(|b| b["count"].as_u64())
        };
        assert_eq!(find_top("DOOR_900", ""), Some(2));
        assert_eq!(find_top("LED_PANEL_600", ""), Some(6));
        assert_eq!(find_top("SKID_PUMP", ""), Some(1));
        assert_eq!(find_top("VALVE_GATE", "SIZE=DN100;SPEC=PN16"), Some(3));
        assert_eq!(find_top("VALVE_GATE", "SIZE=DN65;SPEC=PN25"), Some(1));

        let nested = res["blocks"]["nested"].as_array().unwrap();
        assert_eq!(nested.len(), 1);
        assert_eq!(nested[0]["parent_block"], "SKID_PUMP");
        assert_eq!(nested[0]["name"], "VALVE_GATE");
        assert_eq!(nested[0]["attribute_signature"], "SIZE=DN100;SPEC=PN16");
        assert_eq!(nested[0]["count"], 2);
        assert_eq!(nested[0]["double_count_warning"], true);
    }

    #[test]
    fn cad_qto_cli_discovery_selects_highest_semver_and_skips_staging() {
        let tmp = TempDir::new().unwrap();
        let apps_cad = tmp.path().join("cad");
        let exe_name = if cfg!(windows) {
            "cadcraft-cli.exe"
        } else {
            "cadcraft-cli"
        };

        for ver in ["0.10.0", "0.9.0", ".staging-99.0.0"] {
            let dir = apps_cad.join(ver);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(exe_name), format!("stub-{ver}")).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(15));
        }

        let found = find_cadcraft_in_apps_dir(&apps_cad, exe_name).unwrap();
        assert_eq!(found, apps_cad.join("0.10.0").join(exe_name));
    }

    #[test]
    fn arch_qto_analyzes_generated_8x24_two_story_floorplan_dxf() {
        let tmp = TempDir::new().unwrap();
        let manifest = crate::floorplan_spec::sample_house_8x24();
        let (dxf, _, _) = crate::floorplan_dxf::emit_floorplan_dxf(&manifest);
        let dxf_path = tmp.path().join("house_8x24.dxf");
        std::fs::write(&dxf_path, dxf.as_bytes()).unwrap();

        let raw = execute_dxf_qto_tool(
            Some(tmp.path()),
            &json!({ "path": "house_8x24.dxf", "space": "model", "wall_height_mm": 3300 }),
        )
        .expect("doc__dxf_qto should analyze architectural DXF");
        let res: Value = serde_json::from_str(&raw).unwrap();
        let arch = &res["arch_qto"];
        assert!(arch.is_object(), "expected arch_qto summary in {res}");

        assert_eq!(arch["totals"]["door_count_block"], json!(4));
        assert_eq!(arch["totals"]["window_count_block"], json!(5));
        assert!(arch["totals"]["room_count"].as_u64().unwrap() >= 8);
        assert!(arch["totals"]["total_ceiling_area_m2"].as_f64().unwrap() > 200.0);
        assert!(arch["totals"]["gross_wall_area_m2"].as_f64().unwrap() > 0.0);
        assert!(arch["totals"]["opening_deduction_m2"].as_f64().unwrap() > 10.0);
        assert!(
            arch["totals"]["net_wall_area_m2"].as_f64().unwrap()
                < arch["totals"]["gross_wall_area_m2"].as_f64().unwrap()
        );
        assert_eq!(arch["walls"]["wall_surface_basis"], json!("two_sided_face"));
        let total_wall_len_m = arch["walls"]["wall_length_m"].as_f64().unwrap();
        assert_close(
            arch["walls"]["estimated_wall_centerline_m"].as_f64().unwrap(),
            round6(total_wall_len_m * 0.5),
            1e-6,
            "walls estimated_wall_centerline_m",
        );

        let floors = arch["floors"].as_object().unwrap();
        assert!(floors.contains_key("T1"), "missing T1 in {floors:?}");
        assert!(floors.contains_key("T2"), "missing T2 in {floors:?}");
        assert!(floors["T1"]["room_count"].as_u64().unwrap() >= 5);
        assert!(floors["T2"]["room_count"].as_u64().unwrap() >= 3);
        for key in ["T1", "T2"] {
            assert_eq!(floors[key]["wall_surface_basis"], json!("two_sided_face"));
            let fl_len = floors[key]["wall_length_m"].as_f64().unwrap();
            assert_close(
                floors[key]["estimated_wall_centerline_m"].as_f64().unwrap(),
                round6(fl_len * 0.5),
                1e-6,
                &format!("{key} estimated_wall_centerline_m"),
            );
        }

        let room_labels: Vec<&str> = arch["rooms"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["label"].as_str())
            .collect();
        assert!(room_labels.iter().any(|l| l.contains("Phòng khách")), "{room_labels:?}");
        assert!(room_labels.iter().any(|l| l.contains("Phòng ngủ 1")), "{room_labels:?}");
        assert!(room_labels.iter().any(|l| l.contains("Phòng ngủ 2")), "{room_labels:?}");
    }

    #[test]
    fn arch_qto_parses_hatch_raw_text_and_heuristic_arc_door_swing() {
        let tmp = TempDir::new().unwrap();
        let ext_dxf = "\
  0\nSECTION\n  2\nHEADER\n  9\n$INSUNITS\n 70\n4\n  0\nENDSEC\n\
  0\nSECTION\n  2\nENTITIES\n\
  0\nLWPOLYLINE\n  8\nROOM_AREA\n 90\n4\n 70\n1\n 10\n0\n 20\n0\n 10\n4000\n 20\n0\n 10\n4000\n 20\n5000\n 10\n0\n 20\n5000\n\
  0\nTEXT\n  8\nLABELS\n 10\n2000\n 20\n2500\n 40\n250\n  1\nPhòng họp\n\
  0\nHATCH\n  8\nCEILING_HATCH\n  2\nANSI31\n 92\n2\n 72\n0\n 73\n1\n 93\n4\n 10\n0\n 20\n0\n 10\n4000\n 20\n0\n 10\n4000\n 20\n5000\n 10\n0\n 20\n5000\n 97\n0\n\
  0\nLINE\n  8\nWALL_EXT\n 10\n0\n 20\n0\n 11\n4000\n 21\n0\n\
  0\nLINE\n  8\nDOOR_SWING\n 10\n1000\n 20\n0\n 11\n1000\n 21\n900\n\
  0\nARC\n  8\nDOOR_SWING\n 10\n1000\n 20\n0\n 40\n900\n 50\n0\n 51\n90\n\
  0\nENDSEC\n  0\nEOF\n";
        let dxf_path = tmp.path().join("external.dxf");
        std::fs::write(&dxf_path, ext_dxf.as_bytes()).unwrap();

        let raw = execute_dxf_qto_tool(
            Some(tmp.path()),
            &json!({ "path": "external.dxf", "space": "model", "wall_height_mm": 3000 }),
        )
        .expect("external DXF should parse cleanly");
        let res: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(res["totals"]["hatch_count"], json!(1));
        assert!((res["arch_qto"]["hatch_summary"]["total_hatch_area_m2"].as_f64().unwrap() - 20.0).abs() < 0.01);
        assert_eq!(res["arch_qto"]["totals"]["door_count_heuristic"], json!(1));
        assert_eq!(res["arch_qto"]["doors"][0]["source"], json!("heuristic_arc"));
        assert_eq!(res["arch_qto"]["rooms"][0]["label"], json!("Phòng họp"));
        assert!((res["arch_qto"]["rooms"][0]["ceiling_area_m2"].as_f64().unwrap() - 20.0).abs() < 0.01);
        assert_eq!(res["arch_qto"]["walls"]["wall_surface_basis"], json!("two_sided_face"));
        assert_close(
            res["arch_qto"]["walls"]["estimated_wall_centerline_m"].as_f64().unwrap(),
            2.0,
            1e-6,
            "external walls estimated_wall_centerline_m",
        );
        assert_eq!(res["arch_qto"]["floors"]["T1"]["wall_surface_basis"], json!("two_sided_face"));
        assert_close(
            res["arch_qto"]["floors"]["T1"]["estimated_wall_centerline_m"].as_f64().unwrap(),
            2.0,
            1e-6,
            "external T1 estimated_wall_centerline_m",
        );
        assert!((res["arch_qto"]["walls"]["gross_wall_area_m2"].as_f64().unwrap() - 12.0).abs() < 0.01);
        assert!((res["arch_qto"]["walls"]["net_wall_area_m2"].as_f64().unwrap() - 10.11).abs() < 0.01);
    }
}
