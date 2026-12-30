//! Deterministic pure-Rust ISO 128 / TCVN 2D mechanical fabrication drawing
//! builder (`doc__mechanical_to_dxf`).
//!
//! Emits multi-view orthographic projections and hatched cross-sections
//! (`MẶT CẮT A-A`) on standard engineering layers (`MECH-OUTLINE`, `MECH-HIDDEN`,
//! `MECH-CENTER`, `MECH-HATCH`, `MECH-DIM`, `MECH-TEXT`) using the shared
//! [`DxfDoc`] sheet-scale builder in `dxf_common.rs`.

use std::f64::consts::PI;
use std::path::Path;

use agent_types::ToolSpec;
use serde_json::{Value, json};

use crate::dxf_common::{
    DxfDoc, DxfLayerDef, SheetSize, TitleBlockMeta, export_dxf_formats, parse_export_formats,
    resolve_eng_output_path,
};
use crate::mechanical_spec::{
    BracketSpec, CustomPartSpec, FlangeSpec, GearSpec, HoleFeature, MechanicalSpec, PlateSpec,
    ShaftSpec, SlotFeature, load_mechanical_spec_from_args, validate_mechanical_spec,
};

const L_OUTLINE: &str = "MECH-OUTLINE";
const L_HIDDEN: &str = "MECH-HIDDEN";
const L_CENTER: &str = "MECH-CENTER";
const L_HATCH: &str = "MECH-HATCH";
const L_DIM: &str = "MECH-DIM";
const L_TEXT: &str = "MECH-TEXT";

const MECH_LAYERS: [DxfLayerDef; 6] = [
    DxfLayerDef {
        name: L_OUTLINE,
        color: 7,
        lineweight: 50,
        linetype: "CONTINUOUS",
    },
    DxfLayerDef {
        name: L_HIDDEN,
        color: 8,
        lineweight: 25,
        linetype: "HIDDEN",
    },
    DxfLayerDef {
        name: L_CENTER,
        color: 1,
        lineweight: 18,
        linetype: "CENTER",
    },
    DxfLayerDef {
        name: L_HATCH,
        color: 8,
        lineweight: 13,
        linetype: "CONTINUOUS",
    },
    DxfLayerDef {
        name: L_DIM,
        color: 4,
        lineweight: 18,
        linetype: "CONTINUOUS",
    },
    DxfLayerDef {
        name: L_TEXT,
        color: 2,
        lineweight: 25,
        linetype: "CONTINUOUS",
    },
];

/// Tool specification for `doc__mechanical_to_dxf`.
pub fn mechanical_to_dxf_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "doc__mechanical_to_dxf".to_string(),
        description: "Deterministic pure-Rust ISO 128 / TCVN 2D mechanical part drawing generator. Validates a canonical `MechanicalSpec` v1 (`units: \"mm\"`, `part_type`: flange|shaft|bracket|plate|gear|custom), auto-selects a standard engineering scale (2:1, 1:1, 1:2, 1:5, 1:10), emits multi-view orthographic projections + hatched Section A-A + ISO frame/title block/projection symbol/dimensions to ASCII DXF (`AC1015`), writes `mechanical_spec.json`, and optionally exports `.png`/`.svg`/`.pdf`/`.dwg` via headless `cadcraft-cli`.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "spec": {
                    "type": "object",
                    "description": "Canonical `MechanicalSpec` v1 object (`schema_version: 1`, `units: \"mm\"`, `title`, `drawing_no`, `part_type`, `material`, `general_tolerance`, `surface_finish`, `projection`, `sheet`, plus typed payload `flange`/`shaft`/`bracket`/`plate`/`gear`/`custom`)."
                },
                "spec_path": {
                    "type": "string",
                    "description": "Alternative workspace path to a `MechanicalSpec` JSON file."
                },
                "output_path": {
                    "type": "string",
                    "description": "Target `.dxf` output path inside workspace (default: `mechanical.dxf`)."
                },
                "export_formats": {
                    "type": "array",
                    "items": { "type": "string", "enum": ["png", "svg", "pdf", "dwg"] },
                    "description": "Additional formats exported beside `.dxf` via headless `cadcraft-cli` (default: [\"png\", \"svg\"])."
                },
                "render_exports": {
                    "type": "boolean",
                    "description": "Set false to emit `.dxf` and `mechanical_spec.json` only without invoking `cadcraft-cli` (default: true)."
                }
            }
        }),
    }
}

/// Executes `doc__mechanical_to_dxf` and returns a structured JSON summary.
pub fn execute_mechanical_to_dxf_tool(
    workspace: Option<&Path>,
    args: &Value,
) -> std::result::Result<String, String> {
    let spec = load_mechanical_spec_from_args(workspace, args)?;
    let summary = validate_mechanical_spec(&spec).map_err(|errs| {
        format!(
            "MechanicalSpec validation failed ({} error(s)):\n- {}",
            errs.len(),
            errs.join("\n- ")
        )
    })?;

    let dxf_path = resolve_eng_output_path(workspace, args, "mechanical.dxf")?;
    if let Some(parent) = dxf_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory `{}`: {e}", parent.display()))?;
    }

    let (dxf_text, layers) = emit_mechanical_dxf(&spec);
    std::fs::write(&dxf_path, dxf_text.as_bytes())
        .map_err(|e| format!("failed to write DXF `{}`: {e}", dxf_path.display()))?;

    let spec_path = dxf_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("mechanical_spec.json");
    if let Ok(spec_json) = serde_json::to_string_pretty(&spec) {
        let _ = std::fs::write(&spec_path, spec_json.as_bytes());
    }

    let render_exports = args
        .get("render_exports")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let formats = parse_export_formats(args, &["png", "svg", "pdf", "dwg"], &["png", "svg"]);
    let (exported_files, export_warnings) = if render_exports && !formats.is_empty() {
        export_dxf_formats(workspace, &dxf_path, &formats)
    } else {
        (Vec::new(), Vec::new())
    };

    let mut warnings = summary.warnings;
    warnings.extend(export_warnings);

    serde_json::to_string_pretty(&json!({
        "status": "ok",
        "dxf_path": dxf_path.to_string_lossy(),
        "spec_path": spec_path.to_string_lossy(),
        "part_type": summary.part_type,
        "drawing_no": spec.effective_drawing_no(),
        "sheet": spec.sheet,
        "envelope_mm": summary.envelope_mm,
        "layers": layers,
        "exported_files": exported_files,
        "warnings": warnings,
    }))
    .map_err(|e| format!("failed to serialize tool response: {e}"))
}

/// Emits an ISO 128 ASCII DXF (`AC1015`) string and its registered layer list
/// from a validated [`MechanicalSpec`].
pub fn emit_mechanical_dxf(spec: &MechanicalSpec) -> (String, Vec<String>) {
    let sheet = SheetSize::from_name(&spec.sheet);
    let mut doc = DxfDoc::new(sheet, &MECH_LAYERS);
    let (ix1, iy1, ix2, iy2) = doc.drawing_area();
    let (tb_x1, tb_y1, tb_x2, tb_y2) = doc.titleblock_rect();

    // Reserve upper safe drawing area strictly above the title block.
    let vp_x1 = ix1 + 10.0;
    let vp_x2 = ix2 - 10.0;
    let vp_y1 = tb_y2 + 12.0;
    let vp_y2 = iy2 - 10.0;
    let avail_w = (vp_x2 - vp_x1).max(60.0);
    let avail_h = (vp_y2 - vp_y1).max(60.0);

    let (scale, scale_label) = match spec.normalized_part_type().as_str() {
        "flange" => {
            if let Some(f) = &spec.flange {
                let total_h = f.thickness_mm + f.eff_rf_h() + f.eff_hub_h();
                let req_w = f.od_mm + total_h;
                let req_h = f.od_mm;
                let (s, lbl) = pick_standard_scale(req_w, req_h, avail_w - 64.0, avail_h - 42.0);
                draw_flange_views(&mut doc, f, vp_x1, vp_y1, vp_x2, vp_y2, s);
                (s, lbl)
            } else {
                (1.0, "1:1".to_string())
            }
        }
        "shaft" => {
            if let Some(sh) = &spec.shaft {
                let l_tot = sh.total_length_mm();
                let d_max = sh.max_diameter_mm();
                let req_w = l_tot + d_max;
                let req_h = d_max;
                let (s, lbl) = pick_standard_scale(req_w, req_h, avail_w - 68.0, avail_h - 52.0);
                draw_shaft_views(&mut doc, sh, vp_x1, vp_y1, vp_x2, vp_y2, s);
                (s, lbl)
            } else {
                (1.0, "1:1".to_string())
            }
        }
        "bracket" => {
            if let Some(b) = &spec.bracket {
                let req_w = b.base_length_mm + b.width_mm;
                let req_h = b.wall_height_mm + b.width_mm;
                let (s, lbl) = pick_standard_scale(req_w, req_h, avail_w - 68.0, avail_h - 54.0);
                draw_bracket_views(
                    &mut doc,
                    b,
                    spec.is_first_angle(),
                    vp_x1,
                    vp_y1,
                    vp_x2,
                    vp_y2,
                    s,
                );
                (s, lbl)
            } else {
                (1.0, "1:1".to_string())
            }
        }
        "plate" => {
            if let Some(p) = &spec.plate {
                let req_w = p.length_mm + p.thickness_mm;
                let req_h = p.width_mm;
                let (s, lbl) = pick_standard_scale(req_w, req_h, avail_w - 60.0, avail_h - 44.0);
                draw_plate_views(&mut doc, p, vp_x1, vp_y1, vp_x2, vp_y2, s);
                (s, lbl)
            } else {
                (1.0, "1:1".to_string())
            }
        }
        "gear" => {
            if let Some(g) = &spec.gear {
                let da = g.addendum_d();
                let total_w = g.face_width_mm + g.eff_hub_h();
                let req_w = da + total_w;
                let req_h = da;
                let (s, lbl) = pick_standard_scale(req_w, req_h, avail_w - 68.0, avail_h - 48.0);
                draw_gear_views(&mut doc, g, vp_x1, vp_y1, vp_x2, vp_y2, s);
                (s, lbl)
            } else {
                (1.0, "1:1".to_string())
            }
        }
        _ => {
            if let Some(c) = &spec.custom {
                let req_w = c.length_mm + c.thickness_mm;
                let req_h = c.width_mm;
                let (s, lbl) = pick_standard_scale(req_w, req_h, avail_w - 60.0, avail_h - 44.0);
                draw_custom_views(&mut doc, c, vp_x1, vp_y1, vp_x2, vp_y2, s);
                (s, lbl)
            } else {
                (1.0, "1:1".to_string())
            }
        }
    };
    let _ = scale;

    // Frame & ISO title block
    let meta = TitleBlockMeta {
        title: spec.effective_title(),
        drawing_no: spec.effective_drawing_no(),
        standard: format!("ISO 128 / {}", spec.general_tolerance),
        scale: scale_label,
        material_or_discipline: spec.material.clone(),
        revision: spec.revision.clone().unwrap_or_else(|| "A".to_string()),
        author: spec
            .author
            .clone()
            .unwrap_or_else(|| "Enterprise AI CAD".to_string()),
        date: spec
            .date
            .clone()
            .unwrap_or_else(|| "2026-12-30".to_string()),
    };
    doc.draw_iso_frame_and_titleblock(&meta);

    // Draw ISO projection symbol inside the right side of the title block header row.
    let sym_cx = tb_x2 - 11.5;
    let sym_cy = tb_y1 + (tb_y2 - tb_y1) * 0.78;
    doc.draw_iso_projection_symbol(sym_cx, sym_cy, spec.is_first_angle());

    // General technical notes block strictly left of the title block.
    draw_notes_panel(&mut doc, spec, ix1 + 4.0, iy1 + 3.0, tb_x1 - 5.0, tb_y2);

    let layers = doc.layer_names();
    (doc.finish(), layers)
}

fn pick_standard_scale(req_w: f64, req_h: f64, avail_w: f64, avail_h: f64) -> (f64, String) {
    let rw = req_w.max(1.0);
    let rh = req_h.max(1.0);
    let aw = avail_w.max(20.0);
    let ah = avail_h.max(20.0);
    const CANDIDATES: [(f64, &str); 5] = [
        (2.0, "2:1"),
        (1.0, "1:1"),
        (0.5, "1:2"),
        (0.2, "1:5"),
        (0.1, "1:10"),
    ];
    for (s, lbl) in CANDIDATES {
        if rw * s <= aw && rh * s <= ah {
            return (s, lbl.to_string());
        }
    }
    let raw = (aw / rw).min(ah / rh);
    let s = raw.clamp(0.01, 0.1);
    let denom = (1.0 / s).round().max(10.0);
    (s, format!("1:{denom:.0}"))
}

fn fmt_num(v: f64) -> String {
    if (v - v.round()).abs() < 1e-3 {
        format!("{:.0}", v.round())
    } else if (v * 10.0 - (v * 10.0).round()).abs() < 1e-3 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    }
}

fn draw_notes_panel(
    doc: &mut DxfDoc,
    spec: &MechanicalSpec,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
) {
    if x2 - x1 < 45.0 || y2 - y1 < 18.0 {
        return;
    }
    doc.rect(L_TEXT, x1, y1, x2, y2);
    let mut lines = vec![
        format!(
            "Vật liệu: {} | Dung sai chung: {} | Độ nhám: {} | Đơn vị: mm",
            spec.material, spec.general_tolerance, spec.surface_finish
        ),
        format!(
            "Phương pháp chiếu: {}",
            if spec.is_first_angle() {
                "Góc chiếu thứ nhất (ISO-E / TCVN)"
            } else {
                "Góc chiếu thứ ba (ISO-A / ASME)"
            }
        ),
    ];
    for n in spec.notes.iter().take(3) {
        lines.push(format!("- {n}"));
    }

    doc.text(L_TEXT, x1 + 2.5, y2 - 3.6, 2.3, "YÊU CẦU KỸ THUẬT:", 0, 2);
    let line_step = ((y2 - y1 - 8.0) / (lines.len().max(1) as f64)).clamp(3.0, 4.4);
    let mut cy = y2 - 8.0;
    for ln in &lines {
        if cy < y1 + 1.8 {
            break;
        }
        doc.text(L_TEXT, x1 + 2.5, cy, 1.95, ln, 0, 2);
        cy -= line_step;
    }
}

fn draw_crosshair(doc: &mut DxfDoc, cx: f64, cy: f64, half_len: f64) {
    doc.line_lt(L_CENTER, "CENTER", cx - half_len, cy, cx + half_len, cy);
    doc.line_lt(L_CENTER, "CENTER", cx, cy - half_len, cx, cy + half_len);
}

fn draw_view_label(doc: &mut DxfDoc, cx: f64, y: f64, label: &str) {
    doc.text(L_TEXT, cx, y, 3.0, label, 1, 2);
}

/// Subtract sorted cutout intervals from `[lo, hi]`, returning remaining solid intervals.
fn subtract_intervals(lo: f64, hi: f64, cuts: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut sorted: Vec<(f64, f64)> = cuts
        .iter()
        .copied()
        .filter(|(a, b)| b > a && *b > lo && *a < hi)
        .map(|(a, b)| (a.max(lo), b.min(hi)))
        .collect();
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut solid = Vec::new();
    let mut cur = lo;
    for (a, b) in sorted {
        if a > cur + 1e-4 {
            solid.push((cur, a));
        }
        if b > cur {
            cur = b;
        }
    }
    if hi > cur + 1e-4 {
        solid.push((cur, hi));
    }
    solid
}

fn draw_slot_profile(doc: &mut DxfDoc, layer: &str, s: &SlotFeature, ox: f64, oy: f64, sc: f64) {
    let cx = ox + s.x_mm * sc;
    let cy = oy + s.y_mm * sc;
    let r = s.width_mm * 0.5 * sc;
    let half_span = ((s.length_mm - s.width_mm) * 0.5).max(0.0) * sc;
    let rad = s.angle_deg.to_radians();
    let ux = rad.cos();
    let uy = rad.sin();
    let nx = -uy;
    let ny = ux;

    let c1x = cx - ux * half_span;
    let c1y = cy - uy * half_span;
    let c2x = cx + ux * half_span;
    let c2y = cy + uy * half_span;

    doc.line(
        layer,
        c1x + nx * r,
        c1y + ny * r,
        c2x + nx * r,
        c2y + ny * r,
    );
    doc.line(
        layer,
        c1x - nx * r,
        c1y - ny * r,
        c2x - nx * r,
        c2y - ny * r,
    );
    doc.arc(layer, c2x, c2y, r, s.angle_deg - 90.0, s.angle_deg + 90.0);
    doc.arc(layer, c1x, c1y, r, s.angle_deg + 90.0, s.angle_deg + 270.0);

    // Centerline
    let ext = r + 2.5;
    doc.line_lt(
        L_CENTER,
        "CENTER",
        cx - ux * (half_span + ext),
        cy - uy * (half_span + ext),
        cx + ux * (half_span + ext),
        cy + uy * (half_span + ext),
    );
}

// =========================================================================
// 1. FLANGE — Front View + Full Section A-A
// =========================================================================

fn draw_flange_views(
    doc: &mut DxfDoc,
    f: &FlangeSpec,
    vp_x1: f64,
    vp_y1: f64,
    vp_x2: f64,
    vp_y2: f64,
    s: f64,
) {
    let r_od = f.od_mm * 0.5 * s;
    let r_bore = f.bore_mm * 0.5 * s;
    let r_pcd = f.pcd_mm * 0.5 * s;
    let r_bolt = f.bolt_dia_mm * 0.5 * s;
    let t = f.thickness_mm * s;
    let rf_h = f.eff_rf_h() * s;
    let rf_r = f.eff_rf_d().map(|d| d * 0.5 * s);
    let hub_h = f.eff_hub_h() * s;
    let hub_r = f.eff_hub_d().map(|d| d * 0.5 * s);
    let sec_w = rf_h + t + hub_h;

    let gap = 36.0;
    let total_pair_w = 2.0 * r_od + gap + sec_w;
    let cy = (vp_y1 + vp_y2) * 0.5 + 3.0;
    let left_x = (vp_x1 + vp_x2 - total_pair_w) * 0.5;
    let f_cx = left_x + r_od;
    let s_x0 = f_cx + r_od + gap;

    // ---- Front View ----
    doc.circle(L_OUTLINE, f_cx, cy, r_od);
    if let Some(rr) = rf_r {
        doc.circle(L_OUTLINE, f_cx, cy, rr);
    }
    if let Some(hr) = hub_r {
        // Hub lies on the back side when looking at the gasket face -> hidden circle.
        doc.circle_lt(L_HIDDEN, "HIDDEN", f_cx, cy, hr);
    }
    doc.circle(L_OUTLINE, f_cx, cy, r_bore);
    doc.circle_lt(L_CENTER, "CENTER", f_cx, cy, r_pcd);

    let mut cut_gaps_pos: Vec<(f64, f64)> = Vec::new();
    let mut cut_gaps_neg: Vec<(f64, f64)> = Vec::new();
    let mut sample_hole_pos = (f_cx + r_pcd, cy);
    for i in 0..f.bolt_count {
        let deg = f.bolt_angle_offset_deg + (f64::from(i) * 360.0 / f64::from(f.bolt_count));
        let rad = deg.to_radians();
        let hx_off = r_pcd * rad.cos();
        let hy_off = r_pcd * rad.sin();
        let hx = f_cx + hx_off;
        let hy = cy + hy_off;
        if i == 0 {
            sample_hole_pos = (hx, hy);
        }
        doc.circle(L_OUTLINE, hx, hy, r_bolt);
        draw_crosshair(doc, hx, hy, r_bolt + 2.2);

        // Check intersection with vertical cutting plane A-A (x = f_cx).
        if hx_off.abs() < r_bolt - 1e-4 {
            let chord_half_y = (r_bolt * r_bolt - hx_off * hx_off).max(0.0).sqrt();
            let lo = hy_off - chord_half_y;
            let hi = hy_off + chord_half_y;
            if hy_off >= 0.0 {
                cut_gaps_pos.push((lo.max(r_bore), hi.min(r_od)));
            } else {
                cut_gaps_neg.push((lo.max(-r_od), hi.min(-r_bore)));
            }
        }
    }

    // Main centerlines
    let cl_ext = 6.0;
    doc.line_lt(
        L_CENTER,
        "CENTER",
        f_cx - r_od - cl_ext,
        cy,
        f_cx + r_od + cl_ext,
        cy,
    );
    doc.line_lt(
        L_CENTER,
        "CENTER",
        f_cx,
        cy - r_od - cl_ext,
        f_cx,
        cy + r_od + cl_ext,
    );

    // Section A-A cut markers on vertical centerline (top & bottom).
    let cut_top_y = cy + r_od + 9.0;
    let cut_bot_y = cy - r_od - 9.0;
    doc.line(L_OUTLINE, f_cx, cut_top_y - 3.5, f_cx, cut_top_y + 2.0);
    doc.line(L_OUTLINE, f_cx, cut_bot_y - 2.0, f_cx, cut_bot_y + 3.5);
    doc.line(L_DIM, f_cx - 7.0, cut_top_y, f_cx, cut_top_y);
    doc.arrow_head(L_DIM, f_cx, cut_top_y, 1.0, 0.0, 3.0, 1.2);
    doc.text(L_TEXT, f_cx - 8.5, cut_top_y + 1.5, 3.2, "A", 2, 1);
    doc.line(L_DIM, f_cx - 7.0, cut_bot_y, f_cx, cut_bot_y);
    doc.arrow_head(L_DIM, f_cx, cut_bot_y, 1.0, 0.0, 3.0, 1.2);
    doc.text(L_TEXT, f_cx - 8.5, cut_bot_y - 1.5, 3.2, "A", 2, 3);

    // Diameter dimensions on Front View
    doc.set_dim_scale(2.8, 2.3, 1.0, 1.4);
    doc.dim_diameter(
        L_DIM,
        f_cx,
        cy,
        r_od,
        135.0,
        10.0,
        &format!("Ø{}", fmt_num(f.od_mm)),
    );
    doc.dim_diameter(
        L_DIM,
        f_cx,
        cy,
        r_pcd,
        218.0,
        14.0,
        &format!("PCD Ø{}", fmt_num(f.pcd_mm)),
    );
    doc.dim_diameter(
        L_DIM,
        f_cx,
        cy,
        r_bore,
        -35.0,
        r_od - r_bore + 8.0,
        &format!("Ø{}", fmt_num(f.bore_mm)),
    );
    // Bolt callout leader
    let (shx, shy) = sample_hole_pos;
    let dx = shx - f_cx;
    let dy = shy - cy;
    let dlen = (dx * dx + dy * dy).sqrt().max(1.0);
    let ux = dx / dlen;
    let uy = dy / dlen;
    let lx1 = shx + ux * r_bolt;
    let ly1 = shy + uy * r_bolt;
    let lx2 = lx1 + ux * 11.0;
    let ly2 = ly1 + uy * 11.0;
    doc.line(L_DIM, lx1, ly1, lx2, ly2);
    doc.arrow_head(L_DIM, lx1, ly1, -ux, -uy, 2.3, 0.8);
    let bolt_lbl = format!("{}xØ{}", f.bolt_count, fmt_num(f.bolt_dia_mm));
    let shelf_dir = if ux >= 0.0 { 1.0 } else { -1.0 };
    let lx3 = lx2 + shelf_dir * 16.0;
    doc.line(L_DIM, lx2, ly2, lx3, ly2);
    doc.text(
        L_DIM,
        (lx2 + lx3) * 0.5,
        ly2 + 1.4,
        2.6,
        &bolt_lbl,
        1,
        1,
    );

    draw_view_label(doc, f_cx, cy - r_od - 17.5, "HÌNH CHIẾU ĐỨNG");

    // ---- Full Section A-A ----
    let x_rf_l = s_x0;
    let x_disc_l = s_x0 + rf_h;
    let x_disc_r = x_disc_l + t;
    let x_hub_r = x_disc_r + hub_h;
    let hatch_sp = 2.4;

    // Axis centerline
    doc.line_lt(
        L_CENTER,
        "CENTER",
        x_rf_l - 6.0,
        cy,
        x_hub_r + 6.0,
        cy,
    );

    // Outer stepped profile lines (top & bottom halves symmetric)
    for sign in [1.0_f64, -1.0_f64] {
        // Bore inner edge
        doc.line(L_OUTLINE, x_rf_l, cy + sign * r_bore, x_hub_r, cy + sign * r_bore);
        // Raised face
        if let Some(rr) = rf_r {
            doc.line(L_OUTLINE, x_rf_l, cy + sign * r_bore, x_rf_l, cy + sign * rr);
            doc.line(L_OUTLINE, x_rf_l, cy + sign * rr, x_disc_l, cy + sign * rr);
            doc.line(L_OUTLINE, x_disc_l, cy + sign * rr, x_disc_l, cy + sign * r_od);
            let (y_lo, y_hi) = if sign > 0.0 {
                (cy + r_bore, cy + rr)
            } else {
                (cy - rr, cy - r_bore)
            };
            doc.hatch_rect_45(L_HATCH, x_rf_l, y_lo, x_disc_l, y_hi, hatch_sp);
        } else {
            doc.line(
                L_OUTLINE,
                x_disc_l,
                cy + sign * r_bore,
                x_disc_l,
                cy + sign * r_od,
            );
        }

        // Flange disc outer horizontal rim & right vertical face
        doc.line(L_OUTLINE, x_disc_l, cy + sign * r_od, x_disc_r, cy + sign * r_od);
        if let Some(hr) = hub_r {
            doc.line(L_OUTLINE, x_disc_r, cy + sign * r_od, x_disc_r, cy + sign * hr);
            doc.line(L_OUTLINE, x_disc_r, cy + sign * hr, x_hub_r, cy + sign * hr);
            doc.line(L_OUTLINE, x_hub_r, cy + sign * hr, x_hub_r, cy + sign * r_bore);
            let (y_lo, y_hi) = if sign > 0.0 {
                (cy + r_bore, cy + hr)
            } else {
                (cy - hr, cy - r_bore)
            };
            doc.hatch_rect_45(L_HATCH, x_disc_r, y_lo, x_hub_r, y_hi, hatch_sp);
        } else {
            doc.line(
                L_OUTLINE,
                x_disc_r,
                cy + sign * r_od,
                x_disc_r,
                cy + sign * r_bore,
            );
        }

        // Solid metal bands of flange disc (strictly excluding cut bolt holes & bore).
        let (band_lo, band_hi, cuts) = if sign > 0.0 {
            (r_bore, r_od, &cut_gaps_pos)
        } else {
            (-r_od, -r_bore, &cut_gaps_neg)
        };
        let solid_bands = subtract_intervals(band_lo, band_hi, cuts);
        for (y_a, y_b) in solid_bands {
            doc.hatch_rect_45(L_HATCH, x_disc_l, cy + y_a, x_disc_r, cy + y_b, hatch_sp);
        }

        // Bolt hole walls and centerlines when cut by section plane A-A.
        if cuts.is_empty() {
            // Bolt circle does not cross cut plane: draw hidden projection centerline.
            let y_b = cy + sign * r_pcd;
            doc.line_lt(L_CENTER, "CENTER", x_disc_l - 3.0, y_b, x_disc_r + 3.0, y_b);
            doc.line_lt(
                L_HIDDEN,
                "HIDDEN",
                x_disc_l,
                y_b - r_bolt,
                x_disc_r,
                y_b - r_bolt,
            );
            doc.line_lt(
                L_HIDDEN,
                "HIDDEN",
                x_disc_l,
                y_b + r_bolt,
                x_disc_r,
                y_b + r_bolt,
            );
        } else {
            for &(ca, cb) in cuts {
                doc.line(L_OUTLINE, x_disc_l, cy + ca, x_disc_r, cy + ca);
                doc.line(L_OUTLINE, x_disc_l, cy + cb, x_disc_r, cy + cb);
                let y_mid = cy + (ca + cb) * 0.5;
                doc.line_lt(
                    L_CENTER,
                    "CENTER",
                    x_disc_l - 3.5,
                    y_mid,
                    x_disc_r + 3.5,
                    y_mid,
                );
            }
        }
    }

    // Section A-A dimensions
    doc.dim_linear_h(
        L_DIM,
        x_disc_l,
        x_disc_r,
        cy + r_od,
        cy + r_od + 9.0,
        &fmt_num(f.thickness_mm),
    );
    if hub_h > 0.0 {
        doc.dim_linear_h(
            L_DIM,
            x_disc_r,
            x_hub_r,
            cy + hub_r.unwrap_or(r_od),
            cy + r_od + 9.0,
            &fmt_num(f.eff_hub_h()),
        );
    }
    if rf_h > 0.0 || hub_h > 0.0 {
        let total_mm = f.thickness_mm + f.eff_rf_h() + f.eff_hub_h();
        doc.dim_linear_h(
            L_DIM,
            x_rf_l,
            x_hub_r,
            cy + r_od,
            cy + r_od + 18.0,
            &fmt_num(total_mm),
        );
    }
    if let Some(hr) = hub_r {
        doc.dim_linear_v(
            L_DIM,
            cy - hr,
            cy + hr,
            x_hub_r,
            x_hub_r + 10.0,
            &format!("Ø{}", fmt_num(f.hub_d_mm.unwrap_or(0.0))),
        );
    }
    if let Some(rr) = rf_r {
        doc.dim_linear_v(
            L_DIM,
            cy - rr,
            cy + rr,
            x_rf_l,
            x_rf_l - 10.0,
            &format!("Ø{}", fmt_num(f.raised_face_d_mm.unwrap_or(0.0))),
        );
    }
    if let Some(ch) = f.chamfer_mm {
        doc.text(
            L_TEXT,
            (x_rf_l + x_hub_r) * 0.5,
            cy - r_od - 8.0,
            2.4,
            &format!("Vát mép: C{}×45°", fmt_num(ch)),
            1,
            2,
        );
    }

    draw_view_label(
        doc,
        (x_rf_l + x_hub_r) * 0.5,
        cy - r_od - 17.5,
        "MẶT CẮT A-A",
    );
}

// =========================================================================
// 2. SHAFT — Front View + Cross-Section A-A
// =========================================================================

fn draw_shaft_views(
    doc: &mut DxfDoc,
    sh: &ShaftSpec,
    vp_x1: f64,
    vp_y1: f64,
    vp_x2: f64,
    vp_y2: f64,
    s: f64,
) {
    let total_l = sh.total_length_mm() * s;
    let d_max = sh.max_diameter_mm() * s;
    let r_max = d_max * 0.5;
    let keyways = sh.all_keyways();

    // Target segment for cross-section A-A (first keyway segment, or largest step).
    let sec_idx = keyways
        .first()
        .map(|k| k.segment_index)
        .unwrap_or_else(|| {
            sh.segments
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.diameter_mm.total_cmp(&b.1.diameter_mm))
                .map(|(i, _)| i)
                .unwrap_or(0)
        });
    let Some(sec_seg) = sh.segments.get(sec_idx).or_else(|| sh.segments.first()) else {
        return;
    };
    let sec_r = sec_seg.diameter_mm * 0.5 * s;

    let gap = 36.0;
    let pair_w = total_l + gap + sec_r * 2.0;
    let x0 = (vp_x1 + vp_x2 - pair_w) * 0.5;
    let cy = (vp_y1 + vp_y2) * 0.5 + 4.0;

    doc.set_dim_scale(2.6, 2.2, 1.0, 1.3);

    // Centerline along shaft axis
    doc.line_lt(L_CENTER, "CENTER", x0 - 7.0, cy, x0 + total_l + 7.0, cy);

    let mut x_cur = x0;
    let mut seg_bounds: Vec<(f64, f64, f64)> = Vec::with_capacity(sh.segments.len());

    for (idx, seg) in sh.segments.iter().enumerate() {
        let sl = seg.length_mm * s;
        let sr = seg.diameter_mm * 0.5 * s;
        let x_next = x_cur + sl;
        let ch_l = seg
            .chamfer_left_mm
            .or(if idx == 0 { sh.chamfer_mm } else { None })
            .unwrap_or(0.0)
            .min(seg.diameter_mm * 0.15)
            * s;
        let ch_r = seg
            .chamfer_right_mm
            .or(if idx + 1 == sh.segments.len() {
                sh.chamfer_mm
            } else {
                None
            })
            .unwrap_or(0.0)
            .min(seg.diameter_mm * 0.15)
            * s;

        seg_bounds.push((x_cur, x_next, sr));

        // Top and bottom outline with optional end chamfers
        let tl_x = x_cur + ch_l;
        let tr_x = x_next - ch_r;
        doc.line(L_OUTLINE, tl_x, cy + sr, tr_x, cy + sr);
        doc.line(L_OUTLINE, tl_x, cy - sr, tr_x, cy - sr);
        if ch_l > 0.1 {
            doc.line(L_OUTLINE, x_cur, cy + sr - ch_l, tl_x, cy + sr);
            doc.line(L_OUTLINE, x_cur, cy - sr + ch_l, tl_x, cy - sr);
            doc.line(L_OUTLINE, x_cur, cy - sr + ch_l, x_cur, cy + sr - ch_l);
            doc.line(L_OUTLINE, tl_x, cy - sr, tl_x, cy + sr);
        } else {
            doc.line(L_OUTLINE, x_cur, cy - sr, x_cur, cy + sr);
        }
        if ch_r > 0.1 {
            doc.line(L_OUTLINE, tr_x, cy + sr, x_next, cy + sr - ch_r);
            doc.line(L_OUTLINE, tr_x, cy - sr, x_next, cy - sr + ch_r);
            doc.line(L_OUTLINE, x_next, cy - sr + ch_r, x_next, cy + sr - ch_r);
            doc.line(L_OUTLINE, tr_x, cy - sr, tr_x, cy + sr);
        } else {
            doc.line(L_OUTLINE, x_next, cy - sr, x_next, cy + sr);
        }

        // ISO 6410 thread representation (thin minor-diameter lines)
        if seg.threaded {
            let minor_off = (seg.thread_pitch_mm.unwrap_or(1.5) * 0.65 * s).min(sr * 0.2);
            doc.line(
                L_HATCH,
                tl_x,
                cy + sr - minor_off,
                tr_x,
                cy + sr - minor_off,
            );
            doc.line(
                L_HATCH,
                tl_x,
                cy - sr + minor_off,
                tr_x,
                cy - sr + minor_off,
            );
        }

        // Step length linear dimension below
        doc.dim_linear_h(
            L_DIM,
            x_cur,
            x_next,
            cy - r_max,
            cy - r_max - 10.0,
            &fmt_num(seg.length_mm),
        );

        // Diameter label above (alternating tier height to keep labels crisp)
        let tier_y = cy + r_max + if idx % 2 == 0 { 9.0 } else { 18.0 };
        doc.line(L_DIM, (x_cur + x_next) * 0.5, cy + sr, (x_cur + x_next) * 0.5, tier_y);
        doc.text(
            L_DIM,
            (x_cur + x_next) * 0.5,
            tier_y + 1.5,
            2.4,
            &format!("Ø{}", fmt_num(seg.diameter_mm)),
            1,
            1,
        );

        x_cur = x_next;
    }

    // Overall length dimension tier
    doc.dim_linear_h(
        L_DIM,
        x0,
        x0 + total_l,
        cy - r_max,
        cy - r_max - 20.0,
        &fmt_num(sh.total_length_mm()),
    );

    // Keyway projections on Front View
    for kw in &keyways {
        if let Some(&(sx0, sx1, sr)) = seg_bounds.get(kw.segment_index) {
            let kl = kw.length_mm * s;
            let off = kw
                .offset_mm
                .map(|o| o * s)
                .unwrap_or(((sx1 - sx0) - kl) * 0.5);
            let kx1 = sx0 + off;
            let kx2 = kx1 + kl;
            let kd = kw.depth_mm * s;
            // Hidden depth line showing keyway slot floor at top of shaft
            doc.line_lt(L_HIDDEN, "HIDDEN", kx1, cy + sr - kd, kx2, cy + sr - kd);
            doc.line(L_OUTLINE, kx1, cy + sr - kd, kx1, cy + sr);
            doc.line(L_OUTLINE, kx2, cy + sr - kd, kx2, cy + sr);
        }
    }

    // Section A-A cut marker on target segment
    if let Some(&(sx0, sx1, sr)) = seg_bounds.get(sec_idx) {
        let cut_x = (sx0 + sx1) * 0.5;
        let top = cy + sr + 5.5;
        let bot = cy - sr - 5.5;
        doc.line(L_OUTLINE, cut_x, top - 2.0, cut_x, top + 2.5);
        doc.line(L_OUTLINE, cut_x, bot - 2.5, cut_x, bot + 2.0);
        doc.arrow_head(L_DIM, cut_x, top, 1.0, 0.0, 2.5, 1.0);
        doc.text(L_TEXT, cut_x - 3.5, top + 1.0, 2.8, "A", 2, 1);
        doc.arrow_head(L_DIM, cut_x, bot, 1.0, 0.0, 2.5, 1.0);
        doc.text(L_TEXT, cut_x - 3.5, bot - 1.0, 2.8, "A", 2, 3);
    }

    draw_view_label(doc, x0 + total_l * 0.5, cy - r_max - 28.0, "HÌNH CHIẾU ĐỨNG");

    // ---- Cross-Section A-A ----
    let scx = x0 + total_l + gap + sec_r;
    draw_crosshair(doc, scx, cy, sec_r + 5.0);

    let sec_kw = keyways.iter().find(|k| k.segment_index == sec_idx).copied();
    let poly = build_circle_keyway_polygon(
        scx,
        cy,
        sec_r,
        sec_kw.map(|k| (k.width_mm * s, k.depth_mm * s)),
    );
    doc.polyline(L_OUTLINE, &poly, true);
    doc.hatch_polygon_45(L_HATCH, &poly, 2.2);

    doc.dim_diameter(
        L_DIM,
        scx,
        cy,
        sec_r,
        -40.0,
        10.0,
        &format!("Ø{}", fmt_num(sec_seg.diameter_mm)),
    );
    if let Some(kw) = sec_kw {
        let khw = kw.width_mm * 0.5 * s;
        doc.dim_linear_h(
            L_DIM,
            scx - khw,
            scx + khw,
            cy + sec_r,
            cy + sec_r + 9.0,
            &fmt_num(kw.width_mm),
        );
        doc.text(
            L_TEXT,
            scx,
            cy + sec_r + 16.0,
            2.3,
            &format!("Rãnh then: {}×{}", fmt_num(kw.width_mm), fmt_num(kw.depth_mm)),
            1,
            2,
        );
    }

    draw_view_label(doc, scx, cy - r_max - 28.0, "MẶT CẮT A-A");
}

fn build_circle_keyway_polygon(
    cx: f64,
    cy: f64,
    r: f64,
    keyway: Option<(f64, f64)>,
) -> Vec<(f64, f64)> {
    let steps = 72_usize;
    let Some((kw, kd)) = keyway else {
        return (0..steps)
            .map(|i| {
                let a = (i as f64) * 2.0 * PI / (steps as f64);
                (cx + r * a.cos(), cy + r * a.sin())
            })
            .collect();
    };

    let hw = (kw * 0.5).min(r * 0.92);
    let y_floor = (cy + r - kd).max(cy - r * 0.5);
    let half_ang = (hw / r).asin();
    let start_ang = PI * 0.5 + half_ang;
    let end_ang = PI * 2.5 - half_ang;

    let mut pts = Vec::with_capacity(steps + 4);
    for i in 0..=steps {
        let t = (i as f64) / (steps as f64);
        let a = start_ang + t * (end_ang - start_ang);
        pts.push((cx + r * a.cos(), cy + r * a.sin()));
    }
    pts.push((cx + hw, y_floor));
    pts.push((cx - hw, y_floor));
    pts
}

// =========================================================================
// 3. BRACKET (L / U) — 3 Orthographic Views
// =========================================================================

#[allow(clippy::too_many_arguments)]
fn draw_bracket_views(
    doc: &mut DxfDoc,
    b: &BracketSpec,
    first_angle: bool,
    vp_x1: f64,
    vp_y1: f64,
    vp_x2: f64,
    vp_y2: f64,
    s: f64,
) {
    let l = b.base_length_mm * s;
    let w = b.width_mm * s;
    let h = b.wall_height_mm * s;
    let t = b.thickness_mm * s;
    let gt = b.eff_gusset_t() * s;

    let gap_x = 28.0;
    let gap_y = 26.0;
    let tot_w = l + gap_x + w;
    let tot_h = h + gap_y + w;
    let ox = (vp_x1 + vp_x2 - tot_w) * 0.5;
    let oy = (vp_y1 + vp_y2 - tot_h) * 0.5 + 3.0;

    // ISO-E (first-angle): Top view below Front, Side view to right of Front.
    // ISO-A (third-angle): Top view above Front, Side view to right of Front.
    let (fx, fy, tx, ty, sx, sy) = if first_angle {
        (ox, oy + w + gap_y, ox, oy, ox + l + gap_x, oy + w + gap_y)
    } else {
        (ox, oy, ox, oy + h + gap_y, ox + l + gap_x, oy)
    };

    doc.set_dim_scale(2.5, 2.1, 1.0, 1.2);

    // ---- Front View (side profile showing L or U) ----
    if b.is_u_bracket() {
        let profile = [
            (fx, fy),
            (fx + l, fy),
            (fx + l, fy + h),
            (fx + l - t, fy + h),
            (fx + l - t, fy + t),
            (fx + t, fy + t),
            (fx + t, fy + h),
            (fx, fy + h),
        ];
        doc.polyline(L_OUTLINE, &profile, true);
    } else {
        let profile = [
            (fx, fy),
            (fx + l, fy),
            (fx + l, fy + t),
            (fx + t, fy + t),
            (fx + t, fy + h),
            (fx, fy + h),
        ];
        doc.polyline(L_OUTLINE, &profile, true);
        if b.gusset {
            doc.triangle(
                L_OUTLINE,
                (fx + t, fy + t),
                (fx + l * 0.72, fy + t),
                (fx + t, fy + h * 0.78),
                true,
            );
        }
    }
    // Hidden lines for base holes & wall holes
    for hole in &b.base_holes {
        let hx = fx + hole.x_mm * s;
        let r = hole.diameter_mm * 0.5 * s;
        doc.line_lt(L_HIDDEN, "HIDDEN", hx - r, fy, hx - r, fy + t);
        doc.line_lt(L_HIDDEN, "HIDDEN", hx + r, fy, hx + r, fy + t);
        doc.line_lt(L_CENTER, "CENTER", hx, fy - 2.5, hx, fy + t + 2.5);
    }
    for hole in &b.wall_holes {
        let hy = fy + hole.y_mm * s;
        let r = hole.diameter_mm * 0.5 * s;
        doc.line_lt(L_HIDDEN, "HIDDEN", fx, hy - r, fx + t, hy - r);
        doc.line_lt(L_HIDDEN, "HIDDEN", fx, hy + r, fx + t, hy + r);
        doc.line_lt(L_CENTER, "CENTER", fx - 2.5, hy, fx + t + 2.5, hy);
    }
    doc.dim_linear_h(L_DIM, fx, fx + l, fy, fy - 9.0, &fmt_num(b.base_length_mm));
    doc.dim_linear_v(L_DIM, fy, fy + h, fx, fx - 9.0, &fmt_num(b.wall_height_mm));
    doc.dim_linear_h(
        L_DIM,
        fx,
        fx + t,
        fy + h,
        fy + h + 8.0,
        &fmt_num(b.thickness_mm),
    );
    draw_view_label(doc, fx + l * 0.5, fy - 15.5, "HÌNH CHIẾU ĐỨNG");

    // ---- Top View ----
    doc.rect(L_OUTLINE, tx, ty, tx + l, ty + w);
    doc.line(L_OUTLINE, tx + t, ty, tx + t, ty + w);
    if b.is_u_bracket() {
        doc.line(L_OUTLINE, tx + l - t, ty, tx + l - t, ty + w);
    } else if b.gusset && gt > 0.0 {
        let yc = ty + w * 0.5;
        doc.rect(L_OUTLINE, tx + t, yc - gt * 0.5, tx + l * 0.72, yc + gt * 0.5);
    }
    for hole in &b.base_holes {
        let hx = tx + hole.x_mm * s;
        let hy = ty + hole.y_mm * s;
        let r = hole.diameter_mm * 0.5 * s;
        doc.circle(L_OUTLINE, hx, hy, r);
        draw_crosshair(doc, hx, hy, r + 2.2);
    }
    for hole in &b.wall_holes {
        let hy = ty + hole.x_mm * s;
        let r = hole.diameter_mm * 0.5 * s;
        doc.line_lt(L_HIDDEN, "HIDDEN", tx, hy - r, tx + t, hy - r);
        doc.line_lt(L_HIDDEN, "HIDDEN", tx, hy + r, tx + t, hy + r);
    }
    doc.dim_linear_v(L_DIM, ty, ty + w, tx, tx - 9.0, &fmt_num(b.width_mm));
    draw_view_label(doc, tx + l * 0.5, ty - 10.5, "HÌNH CHIẾU BẰNG");

    // ---- Side View ----
    doc.rect(L_OUTLINE, sx, sy, sx + w, sy + h);
    doc.line_lt(L_HIDDEN, "HIDDEN", sx, sy + t, sx + w, sy + t);
    if !b.is_u_bracket() && b.gusset && gt > 0.0 {
        let xc = sx + w * 0.5;
        doc.rect(L_OUTLINE, xc - gt * 0.5, sy + t, xc + gt * 0.5, sy + h * 0.78);
    }
    for hole in &b.wall_holes {
        let hx = sx + hole.x_mm * s;
        let hy = sy + hole.y_mm * s;
        let r = hole.diameter_mm * 0.5 * s;
        doc.circle(L_OUTLINE, hx, hy, r);
        draw_crosshair(doc, hx, hy, r + 2.2);
    }
    for hole in &b.base_holes {
        let hx = sx + hole.y_mm * s;
        let r = hole.diameter_mm * 0.5 * s;
        doc.line_lt(L_HIDDEN, "HIDDEN", hx - r, sy, hx - r, sy + t);
        doc.line_lt(L_HIDDEN, "HIDDEN", hx + r, sy, hx + r, sy + t);
    }
    doc.dim_linear_h(L_DIM, sx, sx + w, sy, sy - 9.0, &fmt_num(b.width_mm));
    draw_view_label(doc, sx + w * 0.5, sy - 15.5, "HÌNH CHIẾU CẠNH");
}

// =========================================================================
// 4. PLATE — Front View + Section A-A
// =========================================================================

fn draw_plate_views(
    doc: &mut DxfDoc,
    p: &PlateSpec,
    vp_x1: f64,
    vp_y1: f64,
    vp_x2: f64,
    vp_y2: f64,
    s: f64,
) {
    let l = p.length_mm * s;
    let w = p.width_mm * s;
    let t = p.thickness_mm * s;
    let gap = 30.0;
    let ox = (vp_x1 + vp_x2 - (l + gap + t)) * 0.5;
    let oy = (vp_y1 + vp_y2 - w) * 0.5 + 3.0;

    doc.set_dim_scale(2.6, 2.2, 1.0, 1.3);

    // Rounded or sharp plate outline
    let cr = p.corner_radius_mm.unwrap_or(0.0) * s;
    if cr > 0.2 {
        doc.line(L_OUTLINE, ox + cr, oy, ox + l - cr, oy);
        doc.line(L_OUTLINE, ox + cr, oy + w, ox + l - cr, oy + w);
        doc.line(L_OUTLINE, ox, oy + cr, ox, oy + w - cr);
        doc.line(L_OUTLINE, ox + l, oy + cr, ox + l, oy + w - cr);
        doc.arc(L_OUTLINE, ox + cr, oy + cr, cr, 180.0, 270.0);
        doc.arc(L_OUTLINE, ox + l - cr, oy + cr, cr, 270.0, 360.0);
        doc.arc(L_OUTLINE, ox + l - cr, oy + w - cr, cr, 0.0, 90.0);
        doc.arc(L_OUTLINE, ox + cr, oy + w - cr, cr, 90.0, 180.0);
    } else {
        doc.rect(L_OUTLINE, ox, oy, ox + l, oy + w);
    }

    draw_holes_and_slots_on_front_and_section(
        doc, &p.holes, &p.slots, ox, oy, l, w, t, gap, p.length_mm, p.width_mm, p.thickness_mm, s,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_holes_and_slots_on_front_and_section(
    doc: &mut DxfDoc,
    holes: &[HoleFeature],
    slots: &[SlotFeature],
    ox: f64,
    oy: f64,
    l: f64,
    w: f64,
    t: f64,
    gap: f64,
    len_mm: f64,
    wid_mm: f64,
    thk_mm: f64,
    s: f64,
) {
    let mut y_cuts: Vec<(f64, f64)> = Vec::new();
    for h in holes {
        let hx = ox + h.x_mm * s;
        let hy = oy + h.y_mm * s;
        let r = h.diameter_mm * 0.5 * s;
        doc.circle(L_OUTLINE, hx, hy, r);
        draw_crosshair(doc, hx, hy, r + 2.2);
        y_cuts.push((hy - oy - r, hy - oy + r));
    }
    for sl in slots {
        draw_slot_profile(doc, L_OUTLINE, sl, ox, oy, s);
        let r = sl.width_mm * 0.5 * s;
        let hy = sl.y_mm * s;
        y_cuts.push((hy - r, hy + r));
    }

    doc.dim_linear_h(L_DIM, ox, ox + l, oy, oy - 9.5, &fmt_num(len_mm));
    doc.dim_linear_v(L_DIM, oy, oy + w, ox, ox - 9.5, &fmt_num(wid_mm));
    draw_view_label(doc, ox + l * 0.5, oy - 16.5, "HÌNH CHIẾU ĐỨNG");

    // Section A-A
    let sx = ox + l + gap;
    doc.rect(L_OUTLINE, sx, oy, sx + t, oy + w);
    let solids = subtract_intervals(0.0, w, &y_cuts);
    for (ya, yb) in solids {
        doc.hatch_rect_45(L_HATCH, sx, oy + ya, sx + t, oy + yb, 2.4);
    }
    for &(ya, yb) in &y_cuts {
        let lo = ya.max(0.0);
        let hi = yb.min(w);
        if hi > lo + 0.1 {
            doc.line(L_OUTLINE, sx, oy + lo, sx + t, oy + lo);
            doc.line(L_OUTLINE, sx, oy + hi, sx + t, oy + hi);
            doc.line_lt(
                L_CENTER,
                "CENTER",
                sx - 3.0,
                oy + (lo + hi) * 0.5,
                sx + t + 3.0,
                oy + (lo + hi) * 0.5,
            );
        }
    }
    doc.dim_linear_h(L_DIM, sx, sx + t, oy, oy - 9.5, &fmt_num(thk_mm));
    draw_view_label(doc, sx + t * 0.5, oy - 16.5, "MẶT CẮT A-A");
}

// =========================================================================
// 5. GEAR — ISO 2203 Front View + Hatched Section A-A
// =========================================================================

fn draw_gear_views(
    doc: &mut DxfDoc,
    g: &GearSpec,
    vp_x1: f64,
    vp_y1: f64,
    vp_x2: f64,
    vp_y2: f64,
    s: f64,
) {
    let r_a = g.addendum_d() * 0.5 * s;
    let r_p = g.pitch_d() * 0.5 * s;
    let r_f = g.dedendum_d() * 0.5 * s;
    let r_bore = g.bore_mm * 0.5 * s;
    let b = g.face_width_mm * s;
    let hub_h = g.eff_hub_h() * s;
    let hub_r = g.eff_hub_d().map(|d| d * 0.5 * s);
    let total_w = b + hub_h;

    let gap = 34.0;
    let ox = (vp_x1 + vp_x2 - (r_a * 2.0 + gap + total_w)) * 0.5;
    let f_cx = ox + r_a;
    let cy = (vp_y1 + vp_y2) * 0.5 + 4.0;
    let sx0 = f_cx + r_a + gap;

    doc.set_dim_scale(2.6, 2.2, 1.0, 1.3);

    // Front View per ISO 2203
    doc.circle(L_OUTLINE, f_cx, cy, r_a);
    doc.circle_lt(L_CENTER, "CENTER", f_cx, cy, r_p);
    doc.circle(L_HATCH, f_cx, cy, r_f);
    if let Some(hr) = hub_r {
        doc.circle_lt(L_HIDDEN, "HIDDEN", f_cx, cy, hr);
    }

    let kw_pair = match (g.keyway_width_mm, g.keyway_depth_mm) {
        (Some(kw), Some(kd)) if kw > 0.0 && kd > 0.0 => Some((kw * s, kd * s)),
        _ => None,
    };
    let bore_poly = build_bore_keyway_polygon(f_cx, cy, r_bore, kw_pair);
    doc.polyline(L_OUTLINE, &bore_poly, true);
    draw_crosshair(doc, f_cx, cy, r_a + 6.0);

    doc.dim_diameter(
        L_DIM,
        f_cx,
        cy,
        r_a,
        135.0,
        9.0,
        &format!("Øda={}", fmt_num(g.addendum_d())),
    );
    doc.dim_diameter(
        L_DIM,
        f_cx,
        cy,
        r_p,
        220.0,
        11.0,
        &format!("Ød={}", fmt_num(g.pitch_d())),
    );
    doc.dim_diameter(
        L_DIM,
        f_cx,
        cy,
        r_bore,
        -35.0,
        r_a - r_bore + 8.0,
        &format!("Ø{}", fmt_num(g.bore_mm)),
    );
    doc.text(
        L_TEXT,
        f_cx,
        cy - r_a - 11.0,
        2.4,
        &format!(
            "m={} | z={} | α={}° | b={}",
            fmt_num(g.module_mm),
            g.teeth,
            fmt_num(g.pressure_angle_deg),
            fmt_num(g.face_width_mm)
        ),
        1,
        2,
    );
    draw_view_label(doc, f_cx, cy - r_a - 18.0, "HÌNH CHIẾU ĐỨNG");

    // Full Section A-A (teeth unhatched per ISO 2203)
    let sx1 = sx0 + b;
    let sx2 = sx1 + hub_h;
    doc.line_lt(L_CENTER, "CENTER", sx0 - 6.0, cy, sx2 + 6.0, cy);
    for sign in [1.0_f64, -1.0_f64] {
        // Unhatched tooth band between root r_f and tip r_a with pitch centerline
        doc.line(L_OUTLINE, sx0, cy + sign * r_a, sx1, cy + sign * r_a);
        doc.line(L_OUTLINE, sx0, cy + sign * r_f, sx1, cy + sign * r_f);
        doc.line(L_OUTLINE, sx0, cy + sign * r_bore, sx0, cy + sign * r_a);
        doc.line(L_OUTLINE, sx1, cy + sign * r_bore, sx1, cy + sign * r_a);
        doc.line_lt(
            L_CENTER,
            "CENTER",
            sx0 - 3.0,
            cy + sign * r_p,
            sx1 + 3.0,
            cy + sign * r_p,
        );
        // Bore inner edge
        doc.line(L_OUTLINE, sx0, cy + sign * r_bore, sx2, cy + sign * r_bore);
        // Hatched gear body web [r_bore, r_f]
        let (ylo, yhi) = if sign > 0.0 {
            (cy + r_bore, cy + r_f)
        } else {
            (cy - r_f, cy - r_bore)
        };
        doc.hatch_rect_45(L_HATCH, sx0, ylo, sx1, yhi, 2.3);
        if let Some(hr) = hub_r {
            doc.line(L_OUTLINE, sx1, cy + sign * hr, sx2, cy + sign * hr);
            doc.line(L_OUTLINE, sx2, cy + sign * hr, sx2, cy + sign * r_bore);
            let (hlo, hhi) = if sign > 0.0 {
                (cy + r_bore, cy + hr)
            } else {
                (cy - hr, cy - r_bore)
            };
            doc.hatch_rect_45(L_HATCH, sx1, hlo, sx2, hhi, 2.3);
        }
    }
    if let Some((_, kd)) = kw_pair {
        // Keyway floor line at top of bore
        doc.line(L_OUTLINE, sx0, cy + r_bore + kd, sx2, cy + r_bore + kd);
    }

    doc.dim_linear_h(
        L_DIM,
        sx0,
        sx1,
        cy + r_a,
        cy + r_a + 9.0,
        &fmt_num(g.face_width_mm),
    );
    if hub_h > 0.0 {
        doc.dim_linear_h(
            L_DIM,
            sx0,
            sx2,
            cy + r_a,
            cy + r_a + 18.0,
            &fmt_num(g.face_width_mm + g.eff_hub_h()),
        );
    }
    draw_view_label(doc, (sx0 + sx2) * 0.5, cy - r_a - 18.0, "MẶT CẮT A-A");
}

fn build_bore_keyway_polygon(
    cx: f64,
    cy: f64,
    r: f64,
    keyway: Option<(f64, f64)>,
) -> Vec<(f64, f64)> {
    let steps = 64_usize;
    let Some((kw, kd)) = keyway else {
        return (0..steps)
            .map(|i| {
                let a = (i as f64) * 2.0 * PI / (steps as f64);
                (cx + r * a.cos(), cy + r * a.sin())
            })
            .collect();
    };
    let hw = (kw * 0.5).min(r * 0.9);
    let y_top = cy + r + kd;
    let half_ang = (hw / r).asin();
    let start_ang = PI * 0.5 + half_ang;
    let end_ang = PI * 2.5 - half_ang;
    let mut pts = Vec::with_capacity(steps + 4);
    for i in 0..=steps {
        let t = (i as f64) / (steps as f64);
        let a = start_ang + t * (end_ang - start_ang);
        pts.push((cx + r * a.cos(), cy + r * a.sin()));
    }
    pts.push((cx + hw, y_top));
    pts.push((cx - hw, y_top));
    pts
}

// =========================================================================
// 6. CUSTOM — Outline/Plate Front View + Side/Section View
// =========================================================================

fn draw_custom_views(
    doc: &mut DxfDoc,
    c: &CustomPartSpec,
    vp_x1: f64,
    vp_y1: f64,
    vp_x2: f64,
    vp_y2: f64,
    s: f64,
) {
    let l = c.length_mm * s;
    let w = c.width_mm * s;
    let t = c.thickness_mm * s;
    let gap = 30.0;
    let ox = (vp_x1 + vp_x2 - (l + gap + t)) * 0.5;
    let oy = (vp_y1 + vp_y2 - w) * 0.5 + 3.0;

    doc.set_dim_scale(2.6, 2.2, 1.0, 1.3);

    if c.outline.len() >= 3 {
        let pts: Vec<(f64, f64)> = c
            .outline
            .iter()
            .map(|&[px, py]| (ox + px * s, oy + py * s))
            .collect();
        doc.polyline(L_OUTLINE, &pts, true);
    } else {
        doc.rect(L_OUTLINE, ox, oy, ox + l, oy + w);
    }

    draw_holes_and_slots_on_front_and_section(
        doc, &c.holes, &c.slots, ox, oy, l, w, t, gap, c.length_mm, c.width_mm, c.thickness_mm, s,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mechanical_spec::{
        GearSpec, PlateSpec, sample_flange_dn100, sample_l_bracket, sample_stepped_shaft,
    };

    #[test]
    fn emits_flange_dxf_with_views_hatch_and_dims() {
        let (dxf, layers) = emit_mechanical_dxf(&sample_flange_dn100());
        for expected in [L_OUTLINE, L_HIDDEN, L_CENTER, L_HATCH, L_DIM, L_TEXT] {
            assert!(
                layers.contains(&expected.to_string()),
                "missing layer {expected}"
            );
        }
        assert!(dxf.contains("$ACADVER\n  1\nAC1015\n"));
        assert!(dxf.contains("HÌNH CHIẾU ĐỨNG"));
        assert!(dxf.contains("MẶT CẮT A-A"));
        assert!(dxf.contains("Ø220"));
        assert!(dxf.contains("PCD Ø180"));
        assert!(dxf.contains("Ø100"));
        assert!(dxf.contains("8xØ18"));
        assert!(dxf.contains("SUS304"));
        assert!(dxf.contains("  0\nEOF\n"));
    }

    #[test]
    fn emits_shaft_bracket_plate_gear_dxfs() {
        let (shf_dxf, _) = emit_mechanical_dxf(&sample_stepped_shaft());
        assert!(shf_dxf.contains("HÌNH CHIẾU ĐỨNG"));
        assert!(shf_dxf.contains("MẶT CẮT A-A"));
        assert!(shf_dxf.contains("Ø52"));
        assert!(shf_dxf.contains("265"));

        let (brk_dxf, _) = emit_mechanical_dxf(&sample_l_bracket());
        assert!(brk_dxf.contains("HÌNH CHIẾU ĐỨNG"));
        assert!(brk_dxf.contains("HÌNH CHIẾU BẰNG"));
        assert!(brk_dxf.contains("HÌNH CHIẾU CẠNH"));

        let plate_spec = MechanicalSpec {
            schema_version: 1,
            units: "mm".to_string(),
            title: "Tấm bích chữ nhật".to_string(),
            drawing_no: "ME-PLT-001".to_string(),
            part_type: "plate".to_string(),
            material: "SUS304".to_string(),
            general_tolerance: "ISO 2768-mK".to_string(),
            surface_finish: "Ra 3.2".to_string(),
            projection: "third_angle".to_string(),
            sheet: "A4".to_string(),
            revision: None,
            author: None,
            date: None,
            notes: vec![],
            flange: None,
            shaft: None,
            bracket: None,
            plate: Some(PlateSpec {
                length_mm: 160.0,
                width_mm: 100.0,
                thickness_mm: 12.0,
                corner_radius_mm: Some(8.0),
                holes: vec![HoleFeature {
                    x_mm: 20.0,
                    y_mm: 20.0,
                    diameter_mm: 10.0,
                    face: None,
                    label: None,
                }],
                slots: vec![SlotFeature {
                    x_mm: 80.0,
                    y_mm: 50.0,
                    length_mm: 40.0,
                    width_mm: 12.0,
                    angle_deg: 0.0,
                }],
                chamfer_mm: None,
            }),
            gear: None,
            custom: None,
        };
        let (plt_dxf, _) = emit_mechanical_dxf(&plate_spec);
        assert!(plt_dxf.contains("160"));
        assert!(plt_dxf.contains("100"));
        assert!(plt_dxf.contains("MẶT CẮT A-A"));

        let gear_spec = MechanicalSpec {
            schema_version: 1,
            units: "mm".to_string(),
            title: "Bánh răng trụ thẳng m3 z24".to_string(),
            drawing_no: "ME-GR-001".to_string(),
            part_type: "gear".to_string(),
            material: "S45C".to_string(),
            general_tolerance: "ISO 2768-mK".to_string(),
            surface_finish: "Ra 1.6".to_string(),
            projection: "first_angle".to_string(),
            sheet: "A3".to_string(),
            revision: None,
            author: None,
            date: None,
            notes: vec![],
            flange: None,
            shaft: None,
            bracket: None,
            plate: None,
            gear: Some(GearSpec {
                module_mm: 3.0,
                teeth: 24,
                face_width_mm: 28.0,
                bore_mm: 22.0,
                pressure_angle_deg: 20.0,
                hub_d_mm: Some(42.0),
                hub_h_mm: Some(12.0),
                keyway_width_mm: Some(6.0),
                keyway_depth_mm: Some(2.8),
            }),
            custom: None,
        };
        let (gear_dxf, _) = emit_mechanical_dxf(&gear_spec);
        assert!(gear_dxf.contains("Øda=78"));
        assert!(gear_dxf.contains("Ød=72"));
        assert!(gear_dxf.contains("m=3 | z=24"));
    }

    #[test]
    fn scale_picker_prefers_standard_scales() {
        assert_eq!(pick_standard_scale(50.0, 50.0, 200.0, 150.0).1, "2:1");
        assert_eq!(pick_standard_scale(150.0, 100.0, 200.0, 150.0).1, "1:1");
        assert_eq!(pick_standard_scale(320.0, 220.0, 200.0, 150.0).1, "1:2");
        assert_eq!(pick_standard_scale(900.0, 600.0, 200.0, 150.0).1, "1:5");
        assert_eq!(pick_standard_scale(1800.0, 1200.0, 200.0, 150.0).1, "1:10");
    }

    #[test]
    fn execute_tool_writes_dxf_and_spec_without_cli() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let resp = execute_mechanical_to_dxf_tool(
            Some(tmp.path()),
            &json!({
                "spec": sample_flange_dn100(),
                "output_path": "flange_dn100.dxf",
                "render_exports": false
            }),
        )
        .expect("execute_mechanical_to_dxf_tool");
        let val: Value = serde_json::from_str(&resp).expect("json response");
        assert_eq!(val["status"], "ok");
        assert!(tmp.path().join("flange_dn100.dxf").is_file());
        assert!(tmp.path().join("mechanical_spec.json").is_file());
    }
}
