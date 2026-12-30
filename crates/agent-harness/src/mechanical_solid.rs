//! Deterministic SolidCraft 3D mechanical part builder (`doc__mechanical_to_solid`).
//!
//! Converts the exact same canonical [`MechanicalSpec`] v1 used by
//! `mechanical_dxf.rs` into verified `solidcraft-cli 0.77.0` JSON commands
//! (`solid.cylinder`, `solid.box`, `appearance.assign`), extending every `"cut"`
//! primitive `2.0 mm` past both faces to avoid coplanar B-rep faces.

use std::path::Path;

use agent_types::ToolSpec;
use serde_json::{Value, json};

use crate::dxf_common::{
    export_solid_script, parse_export_formats, resolve_eng_output_path, strip_double_ext,
};
use crate::mechanical_spec::{
    BracketSpec, CustomPartSpec, FlangeSpec, GearSpec, HoleFeature, MechanicalSpec, PlateSpec,
    ShaftSpec, SlotFeature, load_mechanical_spec_from_args, validate_mechanical_spec,
};

/// Overshoot applied on each end of every through-cut cylinder/box (total `+4.0 mm`)
/// so SolidCraft boolean cuts never hit coplanar B-rep seams.
const CUT_OVERSHOOT_MM: f64 = 2.0;

/// Small overlap applied on joined bosses/steps so boolean unions stay watertight.
const JOIN_OVERLAP_MM: f64 = 0.5;

/// Tool specification for `doc__mechanical_to_solid`.
pub fn mechanical_to_solid_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "doc__mechanical_to_solid".to_string(),
        description: "Deterministic 3D SolidCraft mechanical part generator from the exact same canonical `MechanicalSpec` v1 used by `doc__mechanical_to_dxf`. Builds watertight solid geometry for flange, shaft, bracket, plate, gear, and custom parts using verified `solid.cylinder`, `solid.box`, and `appearance.assign` commands with non-coplanar cut clearances (`±2.0 mm`). Emits `<stem>.solid.json`, writes `mechanical_spec.json`, and runs headless `solidcraft-cli` to export `.sc`, `.step`, `.stl`, `.glb`, and `*_iso.png`.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "spec": {
                    "type": "object",
                    "description": "Canonical `MechanicalSpec` v1 object (`schema_version: 1`, `units: \"mm\"`, `part_type`, plus typed payload `flange`/`shaft`/`bracket`/`plate`/`gear`/`custom`)."
                },
                "spec_path": {
                    "type": "string",
                    "description": "Alternative workspace path to a `MechanicalSpec` JSON file."
                },
                "output_path": {
                    "type": "string",
                    "description": "Output base path inside workspace (e.g. `flange.sc` or `flange.solid.json`; default: `mechanical_3d.sc`)."
                },
                "export_formats": {
                    "type": "array",
                    "items": { "type": "string", "enum": ["sc", "step", "stl", "obj", "3mf", "glb", "png"] },
                    "description": "Output formats produced by headless `solidcraft-cli` (default: [\"sc\", \"step\", \"stl\", \"glb\", \"png\"])."
                },
                "render_exports": {
                    "type": "boolean",
                    "description": "Set false to emit `<stem>.solid.json` and `mechanical_spec.json` only without invoking `solidcraft-cli` (default: true)."
                }
            }
        }),
    }
}

/// Executes `doc__mechanical_to_solid` and returns a structured JSON summary.
pub fn execute_mechanical_to_solid_tool(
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

    let base_out = resolve_eng_output_path(workspace, args, "mechanical_3d.sc")?;
    let stem_path = strip_double_ext(&base_out);
    let script_path = stem_path.with_extension("solid.json");
    if let Some(parent) = script_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory `{}`: {e}", parent.display()))?;
    }

    let commands = build_mechanical_solid_commands(&spec);
    let script_text = serde_json::to_string_pretty(&commands)
        .map_err(|e| format!("failed to serialize SolidCraft script: {e}"))?;
    std::fs::write(&script_path, script_text.as_bytes())
        .map_err(|e| format!("failed to write `{}`: {e}", script_path.display()))?;

    let spec_path = script_path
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
    let formats = parse_export_formats(
        args,
        &["sc", "step", "stl", "obj", "3mf", "glb", "png"],
        &["sc", "step", "stl", "glb", "png"],
    );
    let (step_path, exported_files, export_warnings) = if render_exports && !formats.is_empty() {
        export_solid_script(workspace, &stem_path, &script_path, &formats)
    } else {
        (None, Vec::new(), Vec::new())
    };

    let mut warnings = summary.warnings;
    warnings.extend(export_warnings);

    serde_json::to_string_pretty(&json!({
        "status": "ok",
        "script_path": script_path.to_string_lossy(),
        "spec_path": spec_path.to_string_lossy(),
        "step_path": step_path,
        "part_type": summary.part_type,
        "drawing_no": spec.effective_drawing_no(),
        "material_color": material_color(&spec.material),
        "envelope_mm": summary.envelope_mm,
        "command_count": commands.len(),
        "exported_files": exported_files,
        "warnings": warnings,
    }))
    .map_err(|e| format!("failed to serialize tool response: {e}"))
}

/// Builds deterministic `solidcraft-cli 0.77.0` JSON commands for `spec`.
pub fn build_mechanical_solid_commands(spec: &MechanicalSpec) -> Vec<Value> {
    let color = material_color(&spec.material);
    match spec.normalized_part_type().as_str() {
        "flange" => spec
            .flange
            .as_ref()
            .map(|f| build_flange_commands(f, color))
            .unwrap_or_default(),
        "shaft" => spec
            .shaft
            .as_ref()
            .map(|s| build_shaft_commands(s, color))
            .unwrap_or_default(),
        "bracket" => spec
            .bracket
            .as_ref()
            .map(|b| build_bracket_commands(b, color))
            .unwrap_or_default(),
        "plate" => spec
            .plate
            .as_ref()
            .map(|p| build_plate_commands(p, color))
            .unwrap_or_default(),
        "gear" => spec
            .gear
            .as_ref()
            .map(|g| build_gear_commands(g, color))
            .unwrap_or_default(),
        _ => spec
            .custom
            .as_ref()
            .map(|c| build_custom_commands(c, color))
            .unwrap_or_default(),
    }
}

fn material_color(material: &str) -> &'static str {
    let m = material.trim().to_ascii_lowercase();
    if m.contains("sus")
        || m.contains("stainless")
        || m.contains("304")
        || m.contains("316")
        || m.contains("inox")
    {
        "#b8c2cc"
    } else if m.contains("brass")
        || m.contains("bronze")
        || m.contains("copper")
        || m.contains("dong")
        || m.contains("đồng")
    {
        "#c49a6c"
    } else if m.contains("al")
        || m.contains("alum")
        || m.contains("nhom")
        || m.contains("nhôm")
        || m.contains("6061")
        || m.contains("7075")
    {
        "#cdd4dc"
    } else {
        "#9aa5b1"
    }
}

fn cyl_cmd(
    diameter: f64,
    height: f64,
    base: [f64; 3],
    axis: &str,
    operation: &str,
    targets: Option<&[&str]>,
    body_name: &str,
) -> Value {
    let mut params = json!({
        "diameter": round3(diameter),
        "height": round3(height),
        "base": [round3(base[0]), round3(base[1]), round3(base[2])],
        "axis": axis,
        "operation": operation,
        "body_name": body_name,
    });
    if let Some(tgts) = targets
        && let Some(obj) = params.as_object_mut()
    {
        obj.insert("targets".to_string(), json!(tgts));
    }
    json!({
        "command": "solid.cylinder",
        "params": params,
    })
}

fn box_cmd(
    length: f64,
    width: f64,
    height: f64,
    corner: [f64; 3],
    operation: &str,
    targets: Option<&[&str]>,
    body_name: &str,
) -> Value {
    let mut params = json!({
        "length": round3(length),
        "width": round3(width),
        "height": round3(height),
        "corner": [round3(corner[0]), round3(corner[1]), round3(corner[2])],
        "operation": operation,
        "body_name": body_name,
    });
    if let Some(tgts) = targets
        && let Some(obj) = params.as_object_mut()
    {
        obj.insert("targets".to_string(), json!(tgts));
    }
    json!({
        "command": "solid.box",
        "params": params,
    })
}

fn appearance_cmd(body: &str, color: &str) -> Value {
    json!({
        "command": "appearance.assign",
        "params": {
            "bodies": [body],
            "color": color,
        }
    })
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn build_flange_commands(f: &FlangeSpec, color: &str) -> Vec<Value> {
    let body = "Flange";
    let mut cmds = Vec::new();
    let rf_h = f.eff_rf_h();
    let hub_h = f.eff_hub_h();
    let z_min = -rf_h;
    let total_h = rf_h + f.thickness_mm + hub_h;

    // Main flange disc
    cmds.push(cyl_cmd(
        f.od_mm,
        f.thickness_mm,
        [0.0, 0.0, 0.0],
        "Z",
        "new",
        None,
        body,
    ));

    // Optional raised face below disc
    if let Some(rf_d) = f.eff_rf_d() {
        cmds.push(cyl_cmd(
            rf_d,
            rf_h + JOIN_OVERLAP_MM,
            [0.0, 0.0, -rf_h],
            "Z",
            "join",
            Some(&[body]),
            body,
        ));
    }

    // Optional hub above disc
    if let Some(hub_d) = f.eff_hub_d() {
        cmds.push(cyl_cmd(
            hub_d,
            hub_h + JOIN_OVERLAP_MM,
            [0.0, 0.0, f.thickness_mm - JOIN_OVERLAP_MM],
            "Z",
            "join",
            Some(&[body]),
            body,
        ));
    }

    // Central bore cut with +-2.0 mm overshoot
    cmds.push(cyl_cmd(
        f.bore_mm,
        total_h + 2.0 * CUT_OVERSHOOT_MM,
        [0.0, 0.0, z_min - CUT_OVERSHOOT_MM],
        "Z",
        "cut",
        Some(&[body]),
        "BoreCut",
    ));

    // Exact N bolt holes on PCD with +-2.0 mm overshoot
    let r_pcd = f.pcd_mm * 0.5;
    for i in 0..f.bolt_count {
        let deg = f.bolt_angle_offset_deg + (f64::from(i) * 360.0 / f64::from(f.bolt_count));
        let rad = deg.to_radians();
        let bx = r_pcd * rad.cos();
        let by = r_pcd * rad.sin();
        cmds.push(cyl_cmd(
            f.bolt_dia_mm,
            total_h + 2.0 * CUT_OVERSHOOT_MM,
            [bx, by, z_min - CUT_OVERSHOOT_MM],
            "Z",
            "cut",
            Some(&[body]),
            &format!("BoltHole_{}", i + 1),
        ));
    }

    cmds.push(appearance_cmd(body, color));
    cmds
}

fn build_shaft_commands(sh: &ShaftSpec, color: &str) -> Vec<Value> {
    let body = "Shaft";
    let mut cmds = Vec::new();
    let mut x_cur = 0.0_f64;
    let mut seg_starts: Vec<f64> = Vec::with_capacity(sh.segments.len());

    for (idx, seg) in sh.segments.iter().enumerate() {
        seg_starts.push(x_cur);
        if idx == 0 {
            cmds.push(cyl_cmd(
                seg.diameter_mm,
                seg.length_mm,
                [x_cur, 0.0, 0.0],
                "X",
                "new",
                None,
                body,
            ));
        } else {
            cmds.push(cyl_cmd(
                seg.diameter_mm,
                seg.length_mm + JOIN_OVERLAP_MM,
                [x_cur - JOIN_OVERLAP_MM, 0.0, 0.0],
                "X",
                "join",
                Some(&[body]),
                body,
            ));
        }
        x_cur += seg.length_mm;
    }

    for (kidx, kw) in sh.all_keyways().iter().enumerate() {
        let Some(seg) = sh.segments.get(kw.segment_index) else {
            continue;
        };
        let sx0 = seg_starts.get(kw.segment_index).copied().unwrap_or(0.0);
        let offset = kw
            .offset_mm
            .unwrap_or(((seg.length_mm - kw.length_mm) * 0.5).max(0.0));
        let r = seg.diameter_mm * 0.5;
        let x_start = sx0 + offset - if offset <= 1e-4 { CUT_OVERSHOOT_MM } else { 0.0 };
        let k_len = kw.length_mm
            + if offset <= 1e-4 { CUT_OVERSHOOT_MM } else { 0.0 }
            + if offset + kw.length_mm >= seg.length_mm - 1e-4 {
                CUT_OVERSHOOT_MM
            } else {
                0.0
            };
        cmds.push(box_cmd(
            k_len,
            kw.width_mm,
            kw.depth_mm + CUT_OVERSHOOT_MM,
            [x_start, -kw.width_mm * 0.5, r - kw.depth_mm],
            "cut",
            Some(&[body]),
            &format!("Keyway_{}", kidx + 1),
        ));
    }

    cmds.push(appearance_cmd(body, color));
    cmds
}

fn build_bracket_commands(b: &BracketSpec, color: &str) -> Vec<Value> {
    let body = "Bracket";
    let mut cmds = Vec::new();
    let t = b.thickness_mm;

    // Base plate
    cmds.push(box_cmd(
        b.base_length_mm,
        b.width_mm,
        t,
        [0.0, 0.0, 0.0],
        "new",
        None,
        body,
    ));

    // Left vertical wall
    cmds.push(box_cmd(
        t,
        b.width_mm,
        b.wall_height_mm - t + JOIN_OVERLAP_MM,
        [0.0, 0.0, t - JOIN_OVERLAP_MM],
        "join",
        Some(&[body]),
        body,
    ));

    // Optional right vertical wall for U-bracket
    if b.is_u_bracket() {
        cmds.push(box_cmd(
            t,
            b.width_mm,
            b.wall_height_mm - t + JOIN_OVERLAP_MM,
            [b.base_length_mm - t, 0.0, t - JOIN_OVERLAP_MM],
            "join",
            Some(&[body]),
            body,
        ));
    } else if b.gusset {
        // Stepped triangular rib approximation using verified solid.box primitives.
        let gt = b.eff_gusset_t();
        let y0 = (b.width_mm - gt) * 0.5;
        let rib_len = (b.base_length_mm * 0.65).max(t);
        let rib_h = (b.wall_height_mm * 0.68).max(t);
        let steps = 6_usize;
        let step_h = rib_h / (steps as f64);
        for i in 0..steps {
            let frac = 1.0 - (i as f64) / (steps as f64);
            let len_i = (rib_len * frac).max(4.0);
            let z_i = t + (i as f64) * step_h - JOIN_OVERLAP_MM;
            cmds.push(box_cmd(
                len_i + JOIN_OVERLAP_MM,
                gt,
                step_h + JOIN_OVERLAP_MM,
                [t - JOIN_OVERLAP_MM, y0, z_i],
                "join",
                Some(&[body]),
                body,
            ));
        }
    }

    // Base hole cuts along Z (+-2.0 mm overshoot)
    for (i, h) in b.base_holes.iter().enumerate() {
        cmds.push(cyl_cmd(
            h.diameter_mm,
            t + 2.0 * CUT_OVERSHOOT_MM,
            [h.x_mm, h.y_mm, -CUT_OVERSHOOT_MM],
            "Z",
            "cut",
            Some(&[body]),
            &format!("BaseHole_{}", i + 1),
        ));
    }

    // Wall hole cuts along X (+-2.0 mm overshoot)
    for (i, h) in b.wall_holes.iter().enumerate() {
        let on_right = b.is_u_bracket()
            && h.face
                .as_deref()
                .is_some_and(|fc| fc.eq_ignore_ascii_case("right_wall"));
        let bx = if on_right {
            b.base_length_mm - t - CUT_OVERSHOOT_MM
        } else {
            -CUT_OVERSHOOT_MM
        };
        cmds.push(cyl_cmd(
            h.diameter_mm,
            t + 2.0 * CUT_OVERSHOOT_MM,
            [bx, h.x_mm, h.y_mm],
            "X",
            "cut",
            Some(&[body]),
            &format!("WallHole_{}", i + 1),
        ));
    }

    cmds.push(appearance_cmd(body, color));
    cmds
}

fn build_plate_commands(p: &PlateSpec, color: &str) -> Vec<Value> {
    let body = "Plate";
    let mut cmds = Vec::new();
    cmds.push(box_cmd(
        p.length_mm,
        p.width_mm,
        p.thickness_mm,
        [0.0, 0.0, 0.0],
        "new",
        None,
        body,
    ));
    append_hole_and_slot_cuts(&mut cmds, body, p.thickness_mm, &p.holes, &p.slots);
    cmds.push(appearance_cmd(body, color));
    cmds
}

fn build_gear_commands(g: &GearSpec, color: &str) -> Vec<Value> {
    let body = "Gear";
    let mut cmds = Vec::new();
    let hub_h = g.eff_hub_h();
    let total_h = g.face_width_mm + hub_h;

    // Gear blank cylinder at addendum (tip) diameter
    cmds.push(cyl_cmd(
        g.addendum_d(),
        g.face_width_mm,
        [0.0, 0.0, 0.0],
        "Z",
        "new",
        None,
        body,
    ));

    // Optional hub
    if let Some(hub_d) = g.eff_hub_d() {
        cmds.push(cyl_cmd(
            hub_d,
            hub_h + JOIN_OVERLAP_MM,
            [0.0, 0.0, g.face_width_mm - JOIN_OVERLAP_MM],
            "Z",
            "join",
            Some(&[body]),
            body,
        ));
    }

    // Central bore cut with +-2.0 mm overshoot
    cmds.push(cyl_cmd(
        g.bore_mm,
        total_h + 2.0 * CUT_OVERSHOOT_MM,
        [0.0, 0.0, -CUT_OVERSHOOT_MM],
        "Z",
        "cut",
        Some(&[body]),
        "BoreCut",
    ));

    // Optional bore keyway cut with +-2.0 mm overshoot
    if let (Some(kw), Some(kd)) = (g.keyway_width_mm, g.keyway_depth_mm)
        && kw > 0.0
        && kd > 0.0
    {
        let r_bore = g.bore_mm * 0.5;
        cmds.push(box_cmd(
            kw,
            kd + CUT_OVERSHOOT_MM,
            total_h + 2.0 * CUT_OVERSHOOT_MM,
            [-kw * 0.5, r_bore - CUT_OVERSHOOT_MM, -CUT_OVERSHOOT_MM],
            "cut",
            Some(&[body]),
            "KeywayCut",
        ));
    }

    cmds.push(appearance_cmd(body, color));
    cmds
}

fn build_custom_commands(c: &CustomPartSpec, color: &str) -> Vec<Value> {
    let body = "CustomPart";
    let mut cmds = Vec::new();
    cmds.push(box_cmd(
        c.length_mm,
        c.width_mm,
        c.thickness_mm,
        [0.0, 0.0, 0.0],
        "new",
        None,
        body,
    ));
    append_hole_and_slot_cuts(&mut cmds, body, c.thickness_mm, &c.holes, &c.slots);
    cmds.push(appearance_cmd(body, color));
    cmds
}

fn append_hole_and_slot_cuts(
    cmds: &mut Vec<Value>,
    body: &str,
    thickness_mm: f64,
    holes: &[HoleFeature],
    slots: &[SlotFeature],
) {
    let cut_h = thickness_mm + 2.0 * CUT_OVERSHOOT_MM;
    let cut_z = -CUT_OVERSHOOT_MM;

    for (i, h) in holes.iter().enumerate() {
        cmds.push(cyl_cmd(
            h.diameter_mm,
            cut_h,
            [h.x_mm, h.y_mm, cut_z],
            "Z",
            "cut",
            Some(&[body]),
            &format!("Hole_{}", i + 1),
        ));
    }

    for (i, s) in slots.iter().enumerate() {
        let half_span = ((s.length_mm - s.width_mm) * 0.5).max(0.0);
        let rad = s.angle_deg.to_radians();
        let dx = half_span * rad.cos();
        let dy = half_span * rad.sin();
        let (bl, bw) = if (rad.sin()).abs() > (rad.cos()).abs() {
            (s.width_mm, (s.length_mm - s.width_mm).max(0.5))
        } else {
            ((s.length_mm - s.width_mm).max(0.5), s.width_mm)
        };
        cmds.push(box_cmd(
            bl,
            bw,
            cut_h,
            [s.x_mm - bl * 0.5, s.y_mm - bw * 0.5, cut_z],
            "cut",
            Some(&[body]),
            &format!("SlotMid_{}", i + 1),
        ));
        cmds.push(cyl_cmd(
            s.width_mm,
            cut_h,
            [s.x_mm - dx, s.y_mm - dy, cut_z],
            "Z",
            "cut",
            Some(&[body]),
            &format!("SlotEndA_{}", i + 1),
        ));
        cmds.push(cyl_cmd(
            s.width_mm,
            cut_h,
            [s.x_mm + dx, s.y_mm + dy, cut_z],
            "Z",
            "cut",
            Some(&[body]),
            &format!("SlotEndB_{}", i + 1),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mechanical_spec::{
        GearSpec, PlateSpec, sample_flange_dn100, sample_l_bracket, sample_stepped_shaft,
    };

    #[test]
    fn flange_commands_have_exact_cuts_and_non_coplanar_clearance() {
        let spec = sample_flange_dn100();
        let cmds = build_mechanical_solid_commands(&spec);

        let cyl_cuts: Vec<&Value> = cmds
            .iter()
            .filter(|c| c["command"] == "solid.cylinder" && c["params"]["operation"] == "cut")
            .collect();
        // 1 bore + 8 bolt holes = 9 cuts
        assert_eq!(cyl_cuts.len(), 9);
        for c in &cyl_cuts {
            let base_z = c["params"]["base"][2].as_f64().expect("base z");
            let h = c["params"]["height"].as_f64().expect("height");
            // Total thickness = rf(2) + disc(24) + hub(18) = 44 -> base_z=-4, h=48
            assert_eq!(base_z, -4.0);
            assert_eq!(h, 48.0);
        }

        let app = cmds
            .iter()
            .find(|c| c["command"] == "appearance.assign")
            .expect("appearance");
        assert_eq!(app["params"]["color"], "#b8c2cc");
    }

    #[test]
    fn shaft_bracket_plate_gear_commands_follow_schema() {
        let shf_cmds = build_mechanical_solid_commands(&sample_stepped_shaft());
        let shf_cyls = shf_cmds
            .iter()
            .filter(|c| c["command"] == "solid.cylinder")
            .count();
        assert_eq!(shf_cyls, 5);
        assert!(shf_cmds.iter().any(|c| c["command"] == "solid.box"
            && c["params"]["operation"] == "cut"
            && c["params"]["body_name"] == "Keyway_1"));

        let brk_cmds = build_mechanical_solid_commands(&sample_l_bracket());
        assert!(brk_cmds.iter().any(|c| c["command"] == "solid.cylinder"
            && c["params"]["axis"] == "Z"
            && c["params"]["operation"] == "cut"));
        assert!(brk_cmds.iter().any(|c| c["command"] == "solid.cylinder"
            && c["params"]["axis"] == "X"
            && c["params"]["operation"] == "cut"));

        let plate = MechanicalSpec {
            schema_version: 1,
            units: "mm".to_string(),
            title: "Bronze Plate".to_string(),
            drawing_no: "P-2".to_string(),
            part_type: "plate".to_string(),
            material: "Bronze".to_string(),
            general_tolerance: "ISO 2768-mK".to_string(),
            surface_finish: "Ra 3.2".to_string(),
            projection: "first_angle".to_string(),
            sheet: "A3".to_string(),
            revision: None,
            author: None,
            date: None,
            notes: vec![],
            flange: None,
            shaft: None,
            bracket: None,
            plate: Some(PlateSpec {
                length_mm: 100.0,
                width_mm: 60.0,
                thickness_mm: 10.0,
                corner_radius_mm: None,
                holes: vec![HoleFeature {
                    x_mm: 20.0,
                    y_mm: 30.0,
                    diameter_mm: 8.0,
                    face: None,
                    label: None,
                }],
                slots: vec![SlotFeature {
                    x_mm: 60.0,
                    y_mm: 30.0,
                    length_mm: 24.0,
                    width_mm: 8.0,
                    angle_deg: 0.0,
                }],
                chamfer_mm: None,
            }),
            gear: None,
            custom: None,
        };
        let plt_cmds = build_mechanical_solid_commands(&plate);
        assert_eq!(
            plt_cmds.last().expect("last")["params"]["color"],
            "#c49a6c"
        );
        for cut in plt_cmds
            .iter()
            .filter(|c| c["params"]["operation"] == "cut")
        {
            assert_eq!(cut["params"]["height"].as_f64().expect("h"), 14.0);
        }

        let gear = MechanicalSpec {
            schema_version: 1,
            units: "mm".to_string(),
            title: "Al Gear".to_string(),
            drawing_no: "G-2".to_string(),
            part_type: "gear".to_string(),
            material: "Al6061".to_string(),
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
                module_mm: 2.0,
                teeth: 20,
                face_width_mm: 16.0,
                bore_mm: 14.0,
                pressure_angle_deg: 20.0,
                hub_d_mm: Some(26.0),
                hub_h_mm: Some(8.0),
                keyway_width_mm: Some(5.0),
                keyway_depth_mm: Some(2.3),
            }),
            custom: None,
        };
        let gear_cmds = build_mechanical_solid_commands(&gear);
        assert_eq!(gear_cmds[0]["params"]["diameter"], 44.0);
        assert_eq!(
            gear_cmds.last().expect("last")["params"]["color"],
            "#cdd4dc"
        );
    }

    #[test]
    fn execute_tool_writes_script_and_spec_without_cli() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let resp = execute_mechanical_to_solid_tool(
            Some(tmp.path()),
            &json!({
                "spec": sample_flange_dn100(),
                "output_path": "flange_3d.solid.json",
                "render_exports": false
            }),
        )
        .expect("execute_mechanical_to_solid_tool");
        let val: Value = serde_json::from_str(&resp).expect("json response");
        assert_eq!(val["status"], "ok");
        assert!(tmp.path().join("flange_3d.solid.json").is_file());
        assert!(tmp.path().join("mechanical_spec.json").is_file());
    }
}
