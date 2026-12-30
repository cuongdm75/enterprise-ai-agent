//! Pillar #4 — Deterministic SolidCraft 3D model builder (`doc__floorplan_to_solid`).
//!
//! Converts the exact same canonical `FloorplanManifest` v1 used by `floorplan_dxf.rs`
//! into a SolidCraft JSON command script using verified `solid.box` (`corner` + `targets`)
//! geometry, hollowed walls, floor slabs with stairwell openings, stair treads, crisp
//! door/window cutouts, roof overhang, and `appearance.assign` materials. When
//! `solidcraft-cli` is installed, runs headless to export `.sc`, `.step`, `.stl`, `.glb`
//! and a Vulkan/CPU isometric `.png` snapshot.

use std::path::{Path, PathBuf};

use agent_types::ToolSpec;
use serde_json::{Value, json};

use crate::floorplan_spec::{
    FloorplanManifest, RoomSpec, SolidRef, built_envelope, load_manifest_from_args,
    resolve_output_path, validate_manifest,
};

const SOLID_TIMEOUT_SECS: u64 = 90;
/// Inward clearance kept between a Floor2+ stairwell slab cutout and the inner
/// face of the exterior wall shell (`ext_t`) to avoid coplanar B-rep seams.
const STAIR_CUT_RIM_MARGIN_MM: f64 = 10.0;

/// Tool specification for `doc__floorplan_to_solid`.
pub fn floorplan_to_solid_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "doc__floorplan_to_solid".to_string(),
        description: "Deterministic 3D house massing & architectural shell generator for SolidCraft from the canonical `FloorplanManifest` v1 JSON (shared with `doc__floorplan_to_dxf`). Builds floor slabs (with stairwell cutouts), exterior/interior walls, door/window cutouts, stair treads, roof overhang, and materials (`appearance.assign`). Emits `<stem>.solid.json`, updates `manifest.json`, and runs headless `solidcraft-cli` to export `.sc`, `.step`, `.stl`, `.glb`, and isometric `.png`.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "manifest": {
                    "type": "object",
                    "description": "Canonical `FloorplanManifest` v1 object (units in mm): {schema_version:1, units:\"mm\", plot:{width,length,setback_front?,setback_back?}, walls:{ext_mm,int_mm,slab_mm}, floors:[{id,level,elevation_mm,height_mm,offset_x_mm,rooms:[{id,name,bounds:[x1,y1,x2,y2],openings:[{kind,wall,offset_mm,width_mm,height_mm,sill_mm}]}]}], stairs:[{id,type,side,bounds:[x1,y1,x2,y2],aligned_floors:[1,2],risers,tread_mm,riser_mm}]}."
                },
                "manifest_path": {
                    "type": "string",
                    "description": "Alternative path to a `manifest.json` file inside workspace."
                },
                "output_path": {
                    "type": "string",
                    "description": "Output base path (e.g. `house_3d.sc` or `house_3d.solid.json`) inside workspace (default: `floorplan_3d.sc`)."
                },
                "export_formats": {
                    "type": "array",
                    "items": { "type": "string", "enum": ["sc", "step", "stl", "obj", "3mf", "glb", "png"] },
                    "description": "Output formats produced by headless `solidcraft-cli` (default: [\"sc\", \"step\", \"stl\", \"glb\", \"png\"])."
                },
                "render_exports": {
                    "type": "boolean",
                    "description": "Set false to emit the SolidCraft JSON command script only without invoking `solidcraft-cli` (default: true)."
                }
            }
        }),
    }
}

/// Executes `doc__floorplan_to_solid` and returns a structured JSON summary.
pub fn execute_floorplan_to_solid_tool(
    workspace: Option<&Path>,
    args: &Value,
) -> std::result::Result<String, String> {
    let mut manifest = load_manifest_from_args(workspace, args)?;
    let summary = validate_manifest(&manifest).map_err(|errs| {
        format!(
            "FloorplanManifest validation failed ({} error(s)):\n- {}",
            errs.len(),
            errs.join("\n- ")
        )
    })?;

    let raw_out = args
        .get("output_path")
        .or_else(|| args.get("path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            args.get("output_dir")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|d| format!("{}/floorplan_3d.sc", d.trim_end_matches(['/', '\\'])))
        })
        .unwrap_or_else(|| "floorplan_3d.sc".to_string());
    let base_out = resolve_output_path(workspace, &raw_out)?;
    let stem_path = strip_double_ext(&base_out);
    let script_path = stem_path.with_extension("solid.json");
    let sc_path = stem_path.with_extension("sc");

    let commands = build_solidcraft_commands(&manifest);
    let script_text = serde_json::to_string_pretty(&commands)
        .map_err(|e| format!("failed to serialize SolidCraft script: {e}"))?;
    std::fs::write(&script_path, script_text.as_bytes())
        .map_err(|e| format!("failed to write `{}`: {e}", script_path.display()))?;

    let render_exports = args
        .get("render_exports")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let requested_formats: Vec<String> = args
        .get("export_formats")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| matches!(s.as_str(), "sc" | "step" | "stl" | "obj" | "3mf" | "glb" | "png"))
                .collect()
        })
        .unwrap_or_else(|| {
            vec![
                "sc".to_string(),
                "step".to_string(),
                "stl".to_string(),
                "glb".to_string(),
                "png".to_string(),
            ]
        });

    let mut exported_files = Vec::new();
    let mut step_out_path: Option<String> = None;
    let mut saved_sc_path: Option<String> = None;
    let mut warnings = summary.warnings.clone();

    if render_exports && !requested_formats.is_empty() {
        match locate_solidcraft_cli_opt(workspace) {
            Some(sol_cli) => {
                let mut cli_args = vec!["run".to_string(), script_path.to_string_lossy().into_owned()];
                let want_sc = requested_formats.iter().any(|f| f == "sc")
                    || requested_formats.iter().any(|f| f == "png");
                if want_sc {
                    cli_args.push("--save".to_string());
                    cli_args.push(sc_path.to_string_lossy().into_owned());
                }
                for fmt in &requested_formats {
                    if matches!(fmt.as_str(), "step" | "stl" | "obj" | "3mf" | "glb") {
                        let p = stem_path.with_extension(fmt);
                        cli_args.push("--out".to_string());
                        cli_args.push(p.to_string_lossy().into_owned());
                    }
                }
                match crate::doc_tools::run_craft_cli_bounded(
                    &sol_cli,
                    &cli_args,
                    SOLID_TIMEOUT_SECS,
                    "solidcraft-cli run",
                ) {
                    Ok((0, _, _)) => {
                        if want_sc && sc_path.is_file() {
                            let s = sc_path.to_string_lossy().into_owned();
                            saved_sc_path = Some(s.clone());
                            if requested_formats.iter().any(|f| f == "sc") {
                                exported_files.push(s);
                            }
                        }
                        for fmt in &requested_formats {
                            if matches!(fmt.as_str(), "step" | "stl" | "obj" | "3mf" | "glb") {
                                let p = stem_path.with_extension(fmt);
                                if p.is_file() {
                                    let s = p.to_string_lossy().into_owned();
                                    if fmt == "step" {
                                        step_out_path = Some(s.clone());
                                    }
                                    exported_files.push(s);
                                }
                            }
                        }
                        if requested_formats.iter().any(|f| f == "png") && sc_path.is_file() {
                            let png_path = PathBuf::from(format!(
                                "{}_iso.png",
                                stem_path.to_string_lossy()
                            ));
                            let snap_args = vec![
                                "snapshot".to_string(),
                                sc_path.to_string_lossy().into_owned(),
                                "--out".to_string(),
                                png_path.to_string_lossy().into_owned(),
                                "--view".to_string(),
                                "iso".to_string(),
                                "--width".to_string(),
                                "1280".to_string(),
                                "--height".to_string(),
                                "800".to_string(),
                            ];
                            match crate::doc_tools::run_craft_cli_bounded(
                                &sol_cli,
                                &snap_args,
                                SOLID_TIMEOUT_SECS,
                                "solidcraft-cli snapshot",
                            ) {
                                Ok((0, _, _)) if png_path.is_file() => {
                                    exported_files.push(png_path.to_string_lossy().into_owned());
                                }
                                Ok((code, _, stderr)) => warnings.push(format!(
                                    "solidcraft-cli snapshot failed (exit {code}): {}",
                                    stderr.trim()
                                )),
                                Err(err) => {
                                    warnings.push(format!("solidcraft-cli snapshot error: {err}"))
                                }
                            }
                        }
                    }
                    Ok((code, _, stderr)) => warnings.push(format!(
                        "solidcraft-cli run failed (exit {code}): {}",
                        stderr.trim()
                    )),
                    Err(err) => warnings.push(format!("solidcraft-cli run error: {err}")),
                }
            }
            None => warnings.push(
                "`solidcraft-cli` not found; emitted SolidCraft JSON script only".to_string(),
            ),
        }
    }

    manifest.solid_ref = Some(SolidRef {
        script_path: Some(script_path.to_string_lossy().into_owned()),
        sc_path: saved_sc_path,
        step_path: step_out_path,
        exported_files: exported_files.clone(),
    });

    let manifest_path = script_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("manifest.json");
    if let Ok(manifest_json) = serde_json::to_string_pretty(&manifest) {
        let _ = std::fs::write(&manifest_path, manifest_json.as_bytes());
    }

    serde_json::to_string(&json!({
        "status": "ok",
        "script_path": script_path.to_string_lossy(),
        "command_count": commands.len(),
        "exported_files": exported_files,
        "manifest_path": manifest_path.to_string_lossy(),
        "warnings": warnings,
    }))
    .map_err(|e| format!("failed to serialize solid result: {e}"))
}

fn strip_double_ext(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(stripped) = s.strip_suffix(".solid.json") {
        PathBuf::from(stripped)
    } else {
        path.with_extension("")
    }
}

fn locate_solidcraft_cli_opt(workspace: Option<&Path>) -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        "solidcraft-cli.exe"
    } else {
        "solidcraft-cli"
    };
    if let Some(ws) = workspace {
        for rel in ["../../apps/solid", "../apps/solid"] {
            if let Some(found) = crate::cli_discovery::discover_highest_semver_cli(
                &ws.join(rel),
                exe_name,
            ) {
                return Some(found);
            }
        }
    }
    crate::doc_tools::resolve_craft_cli_binary(
        "EAA_SOLID_CLI",
        "solid",
        "solidcraft-cli",
        "SolidCraft",
    )
    .ok()
}

/// Builds deterministic SolidCraft JSON commands (`solid.box` using verified `corner` + `targets`
/// schema and `appearance.assign`).
pub fn build_solidcraft_commands(manifest: &FloorplanManifest) -> Vec<Value> {
    let mut cmds = Vec::new();
    let ext_t = manifest.walls.ext_mm;
    let slab_t = manifest.walls.slab_mm;

    let mut roof_envelope: Option<[f64; 4]> = None;
    let mut top_z = 0.0f64;

    for floor in &manifest.floors {
        let Some([ex1, ey1, ex2, ey2]) = built_envelope(floor) else {
            continue;
        };
        let z0 = floor.elevation_mm;
        let fh = floor.height_mm;
        let ew = (ex2 - ex1).max(ext_t * 2.0 + 100.0);
        let el = (ey2 - ey1).max(ext_t * 2.0 + 100.0);
        let slab_x2 = ex1 + ew;
        let slab_y2 = ey1 + el;
        let body_shell = format!("Floor{}Shell", floor.level);
        let body_slab = format!("Floor{}Slab", floor.level);

        // Floor slab (cut stairwell hole on level >= 2)
        cmds.push(json!({
            "command": "solid.box",
            "params": {
                "corner": [ex1, ey1, z0],
                "length": ew,
                "width": el,
                "height": slab_t,
                "operation": "new",
                "body_name": body_slab,
            }
        }));
        if floor.level >= 2 {
            for stair in &manifest.stairs {
                if stair.aligned_floors.is_empty() || stair.aligned_floors.contains(&floor.level) {
                    let [sx1, sy1, sx2, sy2] = stair.bounds;
                    let rim = ext_t + STAIR_CUT_RIM_MARGIN_MM;
                    let cut_x1 = sx1.max(ex1 + rim);
                    let cut_y1 = sy1.max(ey1 + rim);
                    let cut_x2 = sx2.min(slab_x2 - rim);
                    let cut_y2 = sy2.min(slab_y2 - rim);
                    let cut_len = cut_x2 - cut_x1;
                    let cut_wid = cut_y2 - cut_y1;
                    if cut_len <= 1.0 || cut_wid <= 1.0 {
                        continue;
                    }
                    cmds.push(json!({
                        "command": "solid.box",
                        "params": {
                            "corner": [cut_x1, cut_y1, z0 - 50.0],
                            "length": cut_len,
                            "width": cut_wid,
                            "height": slab_t + 100.0,
                            "operation": "cut",
                            "targets": [body_slab],
                        }
                    }));
                }
            }
        }
        cmds.push(json!({
            "command": "appearance.assign",
            "params": { "bodies": [body_slab], "color": "#C8C2B4" }
        }));

        // Hollow exterior wall shell (open top/interior box cut cleanly above slab)
        let wall_z = z0 + slab_t;
        let wall_h = (fh - slab_t).max(500.0);
        cmds.push(json!({
            "command": "solid.box",
            "params": {
                "corner": [ex1, ey1, wall_z],
                "length": ew,
                "width": el,
                "height": wall_h,
                "operation": "new",
                "body_name": body_shell,
            }
        }));
        cmds.push(json!({
            "command": "solid.box",
            "params": {
                "corner": [ex1 + ext_t, ey1 + ext_t, wall_z - 10.0],
                "length": (ew - 2.0 * ext_t).max(100.0),
                "width": (el - 2.0 * ext_t).max(100.0),
                "height": wall_h + 20.0,
                "operation": "cut",
                "targets": [body_shell],
            }
        }));

        // Cut exterior door & window openings where room edge sits on the floor envelope
        for room in &floor.rooms {
            for op in &room.openings {
                if let Some(cut_cmd) =
                    build_opening_cut(room, op, [ex1, ey1, ex2, ey2], wall_z, ext_t, &body_shell)
                {
                    cmds.push(cut_cmd);
                }
            }
        }

        cmds.push(json!({
            "command": "appearance.assign",
            "params": { "bodies": [body_shell], "color": "#EAE4D3" }
        }));

        // Simple solid stair treads connecting this floor to the next
        if floor.level < manifest.floors.len() as u32 {
            for (si, stair) in manifest.stairs.iter().enumerate() {
                if stair.aligned_floors.is_empty() || stair.aligned_floors.contains(&floor.level) {
                    let [sx1, sy1, sx2, sy2] = stair.bounds;
                    let sw = sx2 - sx1;
                    let sh = sy2 - sy1;
                    let steps = (stair.risers / 2).clamp(4, 12) as usize;
                    let riser_step = fh / (steps as f64 * 2.0);
                    for i in 0..steps {
                        let ty = sy1 + sh * 0.65 * (i as f64 / steps as f64);
                        let td = (sh * 0.65 / steps as f64).max(180.0);
                        let tz = wall_z + riser_step * i as f64;
                        let body_name = format!("Stair{}_{}_{}", floor.level, si, i);
                        cmds.push(json!({
                            "command": "solid.box",
                            "params": {
                                "corner": [sx1 + 50.0, ty, tz],
                                "length": (sw * 0.48).max(400.0),
                                "width": td,
                                "height": riser_step.max(120.0),
                                "operation": "new",
                                "body_name": body_name,
                            }
                        }));
                        cmds.push(json!({
                            "command": "appearance.assign",
                            "params": { "bodies": [body_name], "color": "#A68B6B" }
                        }));
                    }
                }
            }
        }

        roof_envelope = Some(match roof_envelope {
            None => [ex1, ey1, ex2, ey2],
            Some([ax1, ay1, ax2, ay2]) => [ax1.min(ex1), ay1.min(ey1), ax2.max(ex2), ay2.max(ey2)],
        });
        top_z = top_z.max(z0 + fh);
    }

    // Roof slab with overhang
    if let Some([rx1, ry1, rx2, ry2]) = roof_envelope {
        let roof = manifest.roof.clone().unwrap_or_default();
        let oh = roof.overhang_mm.max(0.0);
        let rt = roof.thickness_mm.max(100.0);
        cmds.push(json!({
            "command": "solid.box",
            "params": {
                "corner": [rx1 - oh, ry1 - oh, top_z],
                "length": (rx2 - rx1) + 2.0 * oh,
                "width": (ry2 - ry1) + 2.0 * oh,
                "height": rt,
                "operation": "new",
                "body_name": "RoofSlab",
            }
        }));
        cmds.push(json!({
            "command": "appearance.assign",
            "params": { "bodies": ["RoofSlab"], "color": roof.color }
        }));
    }

    cmds
}

fn build_opening_cut(
    room: &RoomSpec,
    op: &crate::floorplan_spec::OpeningSpec,
    env: [f64; 4],
    wall_z: f64,
    ext_t: f64,
    target_body: &str,
) -> Option<Value> {
    const TOL: f64 = 5.0;
    let [x1, y1, x2, y2] = room.bounds;
    let [ex1, ey1, ex2, ey2] = env;
    let oz = wall_z + op.sill_mm;
    let oh = op.height_mm.max(100.0);
    let ow = op.width_mm.max(100.0);
    let cut_d = ext_t + 300.0;

    let (cx, cy, cl, cw) = match op.wall.trim().to_ascii_lowercase().as_str() {
        "south" if (y1 - ey1).abs() <= TOL => (x1 + op.offset_mm, ey1 - 150.0, ow, cut_d),
        "north" if (y2 - ey2).abs() <= TOL => (x1 + op.offset_mm, ey2 - ext_t - 150.0, ow, cut_d),
        "west" if (x1 - ex1).abs() <= TOL => (ex1 - 150.0, y1 + op.offset_mm, cut_d, ow),
        "east" if (x2 - ex2).abs() <= TOL => (ex2 - ext_t - 150.0, y1 + op.offset_mm, cut_d, ow),
        _ => return None,
    };

    Some(json!({
        "command": "solid.box",
        "params": {
            "corner": [cx, cy, oz],
            "length": cl,
            "width": cw,
            "height": oh,
            "operation": "cut",
            "targets": [target_body],
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::floorplan_spec::sample_house_8x24;

    #[test]
    fn builds_valid_solidcraft_json_using_corner_and_targets_schema() {
        let manifest = sample_house_8x24();
        let cmds = build_solidcraft_commands(&manifest);
        assert!(cmds.len() >= 15, "expected slabs, shells, cuts, stairs, roof");

        // Every solid.box MUST use `corner` (never `origin`), and cuts MUST use `targets`.
        let mut saw_cut = false;
        let mut saw_roof = false;
        let mut saw_floor2_shell = false;
        for c in &cmds {
            if c["command"] == "solid.box" {
                let p = &c["params"];
                assert!(p.get("corner").is_some(), "missing corner in {c}");
                assert!(p.get("origin").is_none(), "forbidden origin in {c}");
                if p["operation"] == "cut" {
                    assert!(p.get("targets").is_some(), "cut missing targets in {c}");
                    saw_cut = true;
                }
                if p["body_name"] == "RoofSlab" {
                    saw_roof = true;
                }
                if p["body_name"] == "Floor2Shell" {
                    saw_floor2_shell = true;
                }
            }
        }
        assert!(saw_cut);
        assert!(saw_roof);
        assert!(saw_floor2_shell);

        let tmp = tempfile::tempdir().expect("tempdir");
        let raw = execute_floorplan_to_solid_tool(
            Some(tmp.path()),
            &json!({
                "manifest": serde_json::to_value(&manifest).unwrap(),
                "output_path": "house_3d.sc",
                "render_exports": false
            }),
        )
        .expect("floorplan_to_solid should emit script cleanly");
        let res: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(res["status"], json!("ok"));
        assert!(tmp.path().join("house_3d.solid.json").is_file());
        assert!(tmp.path().join("manifest.json").is_file());
    }

    #[test]
    fn stairwell_slab_cut_clamps_inward_by_ext_t_plus_margin_and_preserves_seams() {
        let mut manifest = sample_house_8x24();
        let ext_t = manifest.walls.ext_mm;
        let rim = ext_t + STAIR_CUT_RIM_MARGIN_MM;
        let floor1 = manifest
            .floors
            .iter()
            .find(|f| f.level == 1)
            .expect("floor 1");
        let floor2 = manifest
            .floors
            .iter()
            .find(|f| f.level == 2)
            .expect("floor 2");
        let [f1_ex1, _, f1_ex2, _] = built_envelope(floor1).expect("floor 1 envelope");
        let [ex1, ey1, ex2, ey2] = built_envelope(floor2).expect("floor 2 envelope");

        // Verify Floor1 and Floor2 built X envelopes align on left/right edges.
        assert!((f1_ex1 - ex1).abs() < 1e-6);
        assert!((f1_ex2 - ex2).abs() < 1e-6);

        // Even the default sample stair (whose x2 == ex2 - ext_t) must stay strictly
        // inward from Floor2Shell's inner wall face by STAIR_CUT_RIM_MARGIN_MM.
        let default_cmds = build_solidcraft_commands(&manifest);
        let default_cut = default_cmds
            .iter()
            .find(|c| {
                c["command"] == "solid.box"
                    && c["params"]["operation"] == "cut"
                    && c["params"]["targets"] == json!(["Floor2Slab"])
            })
            .expect("expected default Floor2Slab stairwell cut");
        let dp = &default_cut["params"];
        let def_cut_x2 = dp["corner"][0].as_f64().unwrap() + dp["length"].as_f64().unwrap();
        assert!((def_cut_x2 - (ex2 - rim)).abs() < 1e-6, "def_cut_x2={def_cut_x2}");
        assert!(def_cut_x2 < ex2 - ext_t, "cut must not be coplanar with inner wall face");

        // Place stair flush against the right exterior wall (ex2).
        manifest.stairs[0].bounds = [ex2 - 2200.0, ey1 + 4000.0, ex2, ey1 + 7800.0];

        let cmds = build_solidcraft_commands(&manifest);

        let slab_cut = cmds
            .iter()
            .find(|c| {
                c["command"] == "solid.box"
                    && c["params"]["operation"] == "cut"
                    && c["params"]["targets"] == json!(["Floor2Slab"])
            })
            .expect("expected Floor2Slab stairwell cut");
        let p = &slab_cut["params"];
        let cut_x1 = p["corner"][0].as_f64().unwrap();
        let cut_y1 = p["corner"][1].as_f64().unwrap();
        let cut_x2 = cut_x1 + p["length"].as_f64().unwrap();
        let cut_y2 = cut_y1 + p["width"].as_f64().unwrap();

        assert!(cut_x1 >= ex1 + rim, "cut_x1={cut_x1} < ex1+rim={}", ex1 + rim);
        assert!(cut_y1 >= ey1 + rim, "cut_y1={cut_y1} < ey1+rim={}", ey1 + rim);
        assert!(cut_x2 <= ex2 - rim, "cut_x2={cut_x2} > ex2-rim={}", ex2 - rim);
        assert!(cut_y2 <= ey2 - rim, "cut_y2={cut_y2} > ey2-rim={}", ey2 - rim);
        assert!((cut_x2 - (ex2 - rim)).abs() < 1e-6);

        // Verify Floor1Shell top is flush with Floor2Slab bottom (z0 + fh == next_z0)
        // and outer right faces match across Floor1Shell, Floor2Slab, and Floor2Shell.
        let f1_shell = cmds
            .iter()
            .find(|c| c["command"] == "solid.box" && c["params"]["body_name"] == "Floor1Shell")
            .expect("Floor1Shell");
        let f2_slab = cmds
            .iter()
            .find(|c| c["command"] == "solid.box" && c["params"]["body_name"] == "Floor2Slab")
            .expect("Floor2Slab");
        let f2_shell = cmds
            .iter()
            .find(|c| c["command"] == "solid.box" && c["params"]["body_name"] == "Floor2Shell")
            .expect("Floor2Shell");
        let f1_top = f1_shell["params"]["corner"][2].as_f64().unwrap()
            + f1_shell["params"]["height"].as_f64().unwrap();
        let f2_bottom = f2_slab["params"]["corner"][2].as_f64().unwrap();
        assert!(
            (f1_top - f2_bottom).abs() < 1e-6,
            "Floor1Shell top {f1_top} != Floor2Slab bottom {f2_bottom}"
        );
        let right_edge = |b: &Value| {
            b["params"]["corner"][0].as_f64().unwrap() + b["params"]["length"].as_f64().unwrap()
        };
        assert!((right_edge(f1_shell) - right_edge(f2_slab)).abs() < 1e-6);
        assert!((right_edge(f2_slab) - right_edge(f2_shell)).abs() < 1e-6);

        // When Floor 2 has a narrower right built envelope than Floor 1, cutout clamps
        // to Floor 2's own rim without breaching Floor2Slab's exterior wall.
        let mut m_narrow = sample_house_8x24();
        for r in &mut m_narrow.floors[1].rooms {
            r.bounds[2] = r.bounds[2].min(7400.0);
        }
        m_narrow.stairs[0].bounds = [5600.0, ey1 + 4000.0, 7800.0, ey1 + 7800.0];
        let narrow_cmds = build_solidcraft_commands(&m_narrow);
        let narrow_cut = narrow_cmds
            .iter()
            .find(|c| {
                c["command"] == "solid.box"
                    && c["params"]["operation"] == "cut"
                    && c["params"]["targets"] == json!(["Floor2Slab"])
            })
            .expect("expected narrowed Floor2Slab cut");
        let np = &narrow_cut["params"];
        let narrow_cut_x2 = np["corner"][0].as_f64().unwrap() + np["length"].as_f64().unwrap();
        assert!((narrow_cut_x2 - (7400.0 - rim)).abs() < 1e-6);

        // A stair completely inside the exterior wall rim produces no slab cut.
        manifest.stairs[0].bounds = [ex2 - ext_t * 0.5, ey1 + 4000.0, ex2, ey1 + 7800.0];
        let cmds_skipped = build_solidcraft_commands(&manifest);
        let has_cut = cmds_skipped.iter().any(|c| {
            c["command"] == "solid.box"
                && c["params"]["operation"] == "cut"
                && c["params"]["targets"] == json!(["Floor2Slab"])
        });
        assert!(!has_cut, "expected cutout wholly inside exterior rim to be skipped");
    }
}
