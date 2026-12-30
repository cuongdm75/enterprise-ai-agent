//! Pillar #1 — Deterministic pure-Rust 2D architectural DXF builder (`doc__floorplan_to_dxf`).
//!
//! Emits clean ASCII DXF (`AC1015`) with standardized floor-prefixed layers
//! (`PLOT`, `T{n}-WALL-EXT`, `T{n}-WALL-INT`, `T{n}-DOOR`, `T{n}-WINDOW`, `T{n}-STAIR`,
//! `T{n}-HATCH`, `T{n}-ROOM`, `T{n}-TEXT`, `T{n}-DIM`), `DOOR_<W>`/`WIN_<W>` blocks with
//! attributes (`WIDTH_MM`, `HEIGHT_MM`, `FLOOR`), TrueType `VN` (`Arial`) Vietnamese text style,
//! scaled `ARCH_MM` dimstyle, split U-stair treads around landing divider, and optional headless
//! `cadcraft-cli` rendering/export (`.png`, `.svg`, `.pdf`, `.dwg`).

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use agent_types::ToolSpec;
use serde_json::{Value, json};

use crate::floorplan_spec::{
    CadHandles, FloorplanManifest, OpeningSpec, RoomSpec, StairSpec, built_envelope, floor_layer,
    load_manifest_from_args, resolve_output_path, validate_manifest,
};

const CAD_FONT_FALLBACK: &str = "Arial,Segoe UI,Noto Sans,DejaVu Sans";
const CAD_EXPORT_TIMEOUT_SECS: u64 = 45;

/// Tool specification for `doc__floorplan_to_dxf`.
pub fn floorplan_to_dxf_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "doc__floorplan_to_dxf".to_string(),
        description: "REQUIRED for >=2 floors: populate top-level `stairs[]` (rooms named `Cầu thang`/`stair` auto-infer a U-stair fallback). Deterministic pure-Rust architectural 2D floorplan generator. Validates a canonical `FloorplanManifest` v1 JSON (units in mm), emits layer-standardized ASCII DXF (`PLOT`, `T{n}-WALL-EXT/INT`, `T{n}-DOOR`, `T{n}-WINDOW`, `T{n}-STAIR`, `T{n}-HATCH`, `T{n}-ROOM`, `T{n}-TEXT`, `T{n}-DIM`) with `DOOR_<W>`/`WIN_<W>` blocks + attributes, TrueType `VN` (`Arial`) Vietnamese text style, scaled `ARCH_MM` dimstyle, split U-stair treads, saves `manifest.json`, and optionally exports `.png`/`.svg`/`.pdf`/`.dwg` via headless `cadcraft-cli`.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "manifest": {
                    "type": "object",
                    "description": "Canonical `FloorplanManifest` v1 object (`schema_version: 1`, `units: \"mm\"`, `plot`, `walls`, `floors[]`, `stairs[]`, optional `roof`)."
                },
                "manifest_path": {
                    "type": "string",
                    "description": "Alternative path to a `manifest.json` file inside workspace."
                },
                "output_path": {
                    "type": "string",
                    "description": "Target `.dxf` file path inside workspace (default: `floorplan.dxf`)."
                },
                "export_formats": {
                    "type": "array",
                    "items": { "type": "string", "enum": ["png", "svg", "pdf", "dwg"] },
                    "description": "Additional formats exported beside `.dxf` via headless `cadcraft-cli` (default: [\"png\", \"svg\"])."
                },
                "render_exports": {
                    "type": "boolean",
                    "description": "Set false to emit DXF + manifest.json only without invoking `cadcraft-cli` (default: true)."
                }
            }
        }),
    }
}

/// Executes `doc__floorplan_to_dxf` and returns a structured JSON summary.
pub fn execute_floorplan_to_dxf_tool(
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
                .map(|d| format!("{}/floorplan.dxf", d.trim_end_matches(['/', '\\'])))
        })
        .unwrap_or_else(|| "floorplan.dxf".to_string());
    let dxf_path = resolve_output_path(workspace, &raw_out)?;

    let (dxf_text, layers, blocks) = emit_floorplan_dxf(&manifest);
    std::fs::write(&dxf_path, dxf_text.as_bytes())
        .map_err(|e| format!("failed to write DXF `{}`: {e}", dxf_path.display()))?;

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
                .filter(|s| matches!(s.as_str(), "png" | "svg" | "pdf" | "dwg"))
                .collect()
        })
        .unwrap_or_else(|| vec!["png".to_string(), "svg".to_string()]);

    let mut exported_files = Vec::new();
    let mut warnings = summary.warnings.clone();

    if render_exports && !requested_formats.is_empty() {
        match locate_cadcraft_cli_opt(workspace) {
            Some(cad_cli) => {
                for fmt in &requested_formats {
                    let out_path = dxf_path.with_extension(fmt);
                    let mut cli_args = vec![
                        "convert".to_string(),
                        "--fontfallback".to_string(),
                        CAD_FONT_FALLBACK.to_string(),
                        dxf_path.to_string_lossy().into_owned(),
                        out_path.to_string_lossy().into_owned(),
                    ];
                    // `convert` for dwg ignores --fontfallback cleanly on cadcraft-cli 0.22.1;
                    // drop it for non-image formats just in case.
                    if fmt == "dwg" {
                        cli_args = vec![
                            "convert".to_string(),
                            dxf_path.to_string_lossy().into_owned(),
                            out_path.to_string_lossy().into_owned(),
                        ];
                    }
                    match crate::doc_tools::run_craft_cli_bounded(
                        &cad_cli,
                        &cli_args,
                        CAD_EXPORT_TIMEOUT_SECS,
                        "cadcraft-cli convert",
                    ) {
                        Ok((0, _, _)) if out_path.is_file() => {
                            exported_files.push(out_path.to_string_lossy().into_owned());
                        }
                        Ok((code, _, stderr)) => {
                            warnings.push(format!(
                                "cadcraft-cli export `.{fmt}` failed (exit {code}): {}",
                                stderr.trim()
                            ));
                        }
                        Err(err) => {
                            warnings.push(format!("cadcraft-cli export `.{fmt}` error: {err}"));
                        }
                    }
                }
            }
            None => warnings.push(
                "`cadcraft-cli` not found; emitted DXF and manifest.json without raster/vector exports".to_string(),
            ),
        }
    }

    manifest.cad_handles = Some(CadHandles {
        active_dxf: Some(dxf_path.to_string_lossy().into_owned()),
        layers: layers.clone(),
        blocks: blocks.clone(),
        text_style: Some("VN".to_string()),
        dimstyle: Some("ARCH_MM".to_string()),
        exported_files: exported_files.clone(),
    });

    let manifest_path = dxf_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("manifest.json");
    let manifest_json = serde_json::to_string_pretty(&manifest)
        .map_err(|e| format!("failed to serialize manifest.json: {e}"))?;
    std::fs::write(&manifest_path, manifest_json.as_bytes())
        .map_err(|e| format!("failed to write `{}`: {e}", manifest_path.display()))?;

    let dxf_bytes = std::fs::metadata(&dxf_path).map(|m| m.len()).unwrap_or(0);
    serde_json::to_string(&json!({
        "status": "ok",
        "dxf_path": dxf_path.to_string_lossy(),
        "dxf_bytes": dxf_bytes,
        "manifest_path": manifest_path.to_string_lossy(),
        "exported_files": exported_files,
        "layers": layers,
        "blocks": blocks,
        "validation": {
            "floor_count": summary.floor_count,
            "room_count": summary.room_count,
            "stair_count": summary.stair_count,
            "door_count": summary.door_count,
            "window_count": summary.window_count,
            "total_room_area_m2": (summary.total_room_area_m2 * 100.0).round() / 100.0,
        },
        "warnings": warnings,
    }))
    .map_err(|e| format!("failed to serialize floorplan result: {e}"))
}

fn locate_cadcraft_cli_opt(workspace: Option<&Path>) -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        "cadcraft-cli.exe"
    } else {
        "cadcraft-cli"
    };
    if let Some(ws) = workspace {
        for rel in ["../../apps/cad", "../apps/cad"] {
            if let Some(found) = crate::cli_discovery::discover_highest_semver_cli(
                &ws.join(rel),
                exe_name,
            ) {
                return Some(found);
            }
        }
    }
    crate::doc_tools::resolve_craft_cli_binary("EAA_CAD_CLI", "cad", "cadcraft-cli", "CADCraft")
        .ok()
}

/// Pure-Rust emitter returning `(dxf_ascii, layer_names, block_names)`.
pub fn emit_floorplan_dxf(manifest: &FloorplanManifest) -> (String, Vec<String>, Vec<String>) {
    let mut layer_defs: Vec<(String, i32, i32)> = vec![
        ("0".to_string(), 7, 18),
        ("PLOT".to_string(), 8, 13),
    ];
    let mut layer_set: BTreeSet<String> = BTreeSet::new();
    layer_set.insert("0".to_string());
    layer_set.insert("PLOT".to_string());

    let mut door_widths: BTreeSet<u32> = BTreeSet::new();
    let mut win_widths: BTreeSet<u32> = BTreeSet::new();

    for floor in &manifest.floors {
        for (cat, color, lw) in [
            ("WALL-EXT", 7, 35),
            ("WALL-INT", 7, 25),
            ("DOOR", 3, 18),
            ("WINDOW", 4, 18),
            ("STAIR", 1, 18),
            ("HATCH", 8, 9),
            ("ROOM", 9, 13),
            ("TEXT", 2, 18),
            ("DIM", 4, 13),
        ] {
            let name = floor_layer(floor.level, cat);
            if layer_set.insert(name.clone()) {
                layer_defs.push((name, color, lw));
            }
        }
        for room in &floor.rooms {
            for op in &room.openings {
                let w = op.width_mm.round().max(1.0) as u32;
                if op.kind.eq_ignore_ascii_case("door") {
                    door_widths.insert(w);
                } else if op.kind.eq_ignore_ascii_case("window") {
                    win_widths.insert(w);
                }
            }
        }
    }

    let mut block_names = Vec::new();
    let mut out = String::with_capacity(32 * 1024);

    // ---- HEADER ----
    pair(&mut out, 0, "SECTION");
    pair(&mut out, 2, "HEADER");
    pair(&mut out, 9, "$ACADVER");
    pair(&mut out, 1, "AC1015");
    pair(&mut out, 9, "$INSUNITS");
    pair_i(&mut out, 70, 4); // 4 = Millimeters
    pair(&mut out, 9, "$MEASUREMENT");
    pair_i(&mut out, 70, 1); // 1 = Metric
    pair(&mut out, 9, "$LUNITS");
    pair_i(&mut out, 70, 2); // Decimal
    pair(&mut out, 9, "$LUPREC");
    pair_i(&mut out, 70, 0);
    pair(&mut out, 9, "$DIMTXT");
    pair_f(&mut out, 40, 350.0);
    pair(&mut out, 9, "$DIMASZ");
    pair_f(&mut out, 40, 200.0);
    pair(&mut out, 9, "$DIMEXO");
    pair_f(&mut out, 40, 100.0);
    pair(&mut out, 9, "$DIMEXE");
    pair_f(&mut out, 40, 150.0);
    pair(&mut out, 9, "$DIMDEC");
    pair_i(&mut out, 70, 0);
    pair(&mut out, 9, "$TEXTSTYLE");
    pair(&mut out, 7, "VN");
    pair(&mut out, 9, "$DIMSTYLE");
    pair(&mut out, 2, "ARCH_MM");
    pair(&mut out, 0, "ENDSEC");

    // ---- TABLES ----
    pair(&mut out, 0, "SECTION");
    pair(&mut out, 2, "TABLES");

    // LTYPE table
    pair(&mut out, 0, "TABLE");
    pair(&mut out, 2, "LTYPE");
    pair_i(&mut out, 70, 2);
    write_ltype(&mut out, "CONTINUOUS", "Solid line", &[]);
    write_ltype(&mut out, "DASHED", "Dashed __ __ __", &[400.0, -200.0]);
    pair(&mut out, 0, "ENDTAB");

    // LAYER table
    pair(&mut out, 0, "TABLE");
    pair(&mut out, 2, "LAYER");
    pair_i(&mut out, 70, layer_defs.len() as i32);
    for (name, color, lw) in &layer_defs {
        let lt = if name == "PLOT" { "DASHED" } else { "CONTINUOUS" };
        write_layer(&mut out, name, *color, *lw, lt);
    }
    pair(&mut out, 0, "ENDTAB");

    // STYLE table (`Standard` + `VN` TrueType Arial)
    pair(&mut out, 0, "TABLE");
    pair(&mut out, 2, "STYLE");
    pair_i(&mut out, 70, 2);
    write_text_style(&mut out, "Standard", "txt");
    write_text_style(&mut out, "VN", "arial.ttf");
    pair(&mut out, 0, "ENDTAB");

    // DIMSTYLE table (`Standard` + `ARCH_MM`)
    pair(&mut out, 0, "TABLE");
    pair(&mut out, 2, "DIMSTYLE");
    pair_i(&mut out, 70, 2);
    write_dimstyle(&mut out, "Standard", 2.5, 2.5, 0.625, 1.25);
    write_dimstyle(&mut out, "ARCH_MM", 350.0, 200.0, 100.0, 150.0);
    pair(&mut out, 0, "ENDTAB");

    pair(&mut out, 0, "ENDSEC");

    // ---- BLOCKS (`DOOR_<W>`, `WIN_<W>`) ----
    pair(&mut out, 0, "SECTION");
    pair(&mut out, 2, "BLOCKS");
    for w in &door_widths {
        let name = format!("DOOR_{w}");
        block_names.push(name.clone());
        write_door_block(&mut out, &name, *w as f64);
    }
    for w in &win_widths {
        let name = format!("WIN_{w}");
        block_names.push(name.clone());
        write_window_block(&mut out, &name, *w as f64, manifest.walls.ext_mm);
    }
    pair(&mut out, 0, "ENDSEC");

    // ---- ENTITIES ----
    pair(&mut out, 0, "SECTION");
    pair(&mut out, 2, "ENTITIES");

    let ext_t = manifest.walls.ext_mm;
    let int_t = manifest.walls.int_mm;

    for floor in &manifest.floors {
        let ox = floor.offset_x_mm;
        let lvl = floor.level;
        let l_wall_ext = floor_layer(lvl, "WALL-EXT");
        let l_wall_int = floor_layer(lvl, "WALL-INT");
        let l_door = floor_layer(lvl, "DOOR");
        let l_win = floor_layer(lvl, "WINDOW");
        let l_stair = floor_layer(lvl, "STAIR");
        let l_hatch = floor_layer(lvl, "HATCH");
        let l_room = floor_layer(lvl, "ROOM");
        let l_text = floor_layer(lvl, "TEXT");
        let l_dim = floor_layer(lvl, "DIM");

        // 1. Plot boundary on PLOT
        write_closed_rect(
            &mut out,
            "PLOT",
            ox,
            0.0,
            ox + manifest.plot.width,
            manifest.plot.length,
        );

        // 2. Exterior building envelope double-line wall shell (excludes open courtyards)
        if let Some([ex1, ey1, ex2, ey2]) = built_envelope(floor) {
            // Draw perimeter thick bands (outer & inner edges + wall end caps)
            write_closed_rect(&mut out, &l_wall_ext, ox + ex1, ey1, ox + ex2, ey1 + ext_t);
            write_closed_rect(&mut out, &l_wall_ext, ox + ex1, ey2 - ext_t, ox + ex2, ey2);
            write_closed_rect(&mut out, &l_wall_ext, ox + ex1, ey1, ox + ex1 + ext_t, ey2);
            write_closed_rect(&mut out, &l_wall_ext, ox + ex2 - ext_t, ey1, ox + ex2, ey2);
        }

        // 3. Rooms: closed ROOM polyline, interior walls, optional wet/courtyard hatch, labels, openings
        for room in &floor.rooms {
            let [x1, y1, x2, y2] = room.bounds;
            let rw = x2 - x1;
            let rh = y2 - y1;
            let is_courtyard = room
                .kind
                .as_deref()
                .is_some_and(|k| k.eq_ignore_ascii_case("courtyard"));

            // Closed room polyline for deterministic QTO / ceiling area
            write_closed_rect(&mut out, &l_room, ox + x1, y1, ox + x2, y2);

            // Interior partition bands on non-courtyard rooms
            if !is_courtyard {
                let ht = int_t * 0.5;
                write_closed_rect(&mut out, &l_wall_int, ox + x1, y1 - ht, ox + x2, y1 + ht);
                write_closed_rect(&mut out, &l_wall_int, ox + x1, y2 - ht, ox + x2, y2 + ht);
                write_closed_rect(&mut out, &l_wall_int, ox + x1 - ht, y1, ox + x1 + ht, y2);
                write_closed_rect(&mut out, &l_wall_int, ox + x2 - ht, y1, ox + x2 + ht, y2);
            }

            // Diagonal hatch lines for wet areas / courtyards
            if room.ceiling_hatch {
                write_hatch_grid(
                    &mut out,
                    &l_hatch,
                    ox + x1 + 100.0,
                    y1 + 100.0,
                    ox + x2 - 100.0,
                    y2 - 100.0,
                    if is_courtyard { 600.0 } else { 350.0 },
                );
            }

            // Room label + area (m²) centered cleanly inside room (skip overlapping center
            // text when a StairSpec renders treads inside this exact stairwell box)
            let overlaps_stair = floor.rooms.len() > 1
                && manifest.stairs.iter().any(|s| {
                    let on_lvl = s.aligned_floors.is_empty() || s.aligned_floors.contains(&lvl);
                    let ow = x2.min(s.bounds[2]) - x1.max(s.bounds[0]);
                    let oh = y2.min(s.bounds[3]) - y1.max(s.bounds[1]);
                    let room_area = rw * rh;
                    on_lvl && ow > 0.0 && oh > 0.0 && (ow * oh) >= room_area * 0.65
                });
            if !overlaps_stair {
                let area_m2 = (rw * rh) / 1_000_000.0;
                let label_h = (rw.min(rh) * 0.085).clamp(180.0, 320.0);
                let cx = ox + (x1 + x2) * 0.5;
                let cy = (y1 + y2) * 0.5;
                write_text(&mut out, &l_text, cx, cy + label_h * 0.75, label_h, &room.name, "VN", 1, 2);
                write_text(
                    &mut out,
                    &l_text,
                    cx,
                    cy - label_h * 0.75,
                    label_h * 0.78,
                    &format!("{area_m2:.1} m²"),
                    "VN",
                    1,
                    2,
                );
            }

            // Doors & windows as block INSERTs with attributes
            for op in &room.openings {
                write_opening_insert(
                    &mut out,
                    room,
                    op,
                    lvl,
                    ox,
                    if op.kind.eq_ignore_ascii_case("door") {
                        &l_door
                    } else {
                        &l_win
                    },
                );
            }
        }

        // 4. Stairs assigned to this floor
        for stair in &manifest.stairs {
            let on_floor = stair.aligned_floors.is_empty()
                || stair.aligned_floors.contains(&lvl);
            if on_floor {
                write_stair(&mut out, &l_stair, &l_text, stair, ox);
            }
        }

        // 5. Floor title + legible overall plot dimensions (`width`, `length`)
        let floor_label = floor
            .name
            .clone()
            .unwrap_or_else(|| format!("TẦNG {lvl}"));
        let title_line = format!(
            "{} ({:.1}m × {:.1}m)",
            floor_label.to_uppercase(),
            manifest.plot.width / 1000.0,
            manifest.plot.length / 1000.0
        );
        write_text(
            &mut out,
            &l_text,
            ox + manifest.plot.width * 0.5,
            -2200.0,
            420.0,
            &title_line,
            "VN",
            1,
            2,
        );

        // Overall horizontal width dimension (below plot)
        write_linear_dim(
            &mut out,
            &l_dim,
            ox,
            0.0,
            ox + manifest.plot.width,
            0.0,
            ox + manifest.plot.width * 0.5,
            -1100.0,
            manifest.plot.width,
            true,
        );
        // Overall vertical length dimension (right of plot)
        write_linear_dim(
            &mut out,
            &l_dim,
            ox + manifest.plot.width,
            0.0,
            ox + manifest.plot.width,
            manifest.plot.length,
            ox + manifest.plot.width + 1100.0,
            manifest.plot.length * 0.5,
            manifest.plot.length,
            false,
        );
    }

    pair(&mut out, 0, "ENDSEC");
    pair(&mut out, 0, "EOF");

    let layer_names: Vec<String> = layer_defs.into_iter().map(|(n, _, _)| n).collect();
    (out, layer_names, block_names)
}

fn pair(out: &mut String, code: i32, val: &str) {
    let _ = writeln!(out, "{code:>3}\n{val}");
}
fn pair_i(out: &mut String, code: i32, val: i32) {
    let _ = writeln!(out, "{code:>3}\n{val}");
}
fn pair_f(out: &mut String, code: i32, val: f64) {
    let _ = writeln!(out, "{code:>3}\n{val:.3}");
}

fn write_ltype(out: &mut String, name: &str, desc: &str, dashes: &[f64]) {
    pair(out, 0, "LTYPE");
    pair(out, 2, name);
    pair_i(out, 70, 0);
    pair(out, 3, desc);
    pair_i(out, 72, 65);
    pair_i(out, 73, dashes.len() as i32);
    let total: f64 = dashes.iter().map(|d| d.abs()).sum();
    pair_f(out, 40, total);
    for d in dashes {
        pair_f(out, 49, *d);
        pair_i(out, 74, 0);
    }
}

fn write_layer(out: &mut String, name: &str, color: i32, lineweight: i32, linetype: &str) {
    pair(out, 0, "LAYER");
    pair(out, 2, name);
    pair_i(out, 70, 0);
    pair_i(out, 62, color);
    pair(out, 6, linetype);
    pair_i(out, 370, lineweight);
}

fn write_text_style(out: &mut String, name: &str, font: &str) {
    pair(out, 0, "STYLE");
    pair(out, 2, name);
    pair_i(out, 70, 0);
    pair_f(out, 40, 0.0);
    pair_f(out, 41, 1.0);
    pair_f(out, 50, 0.0);
    pair_i(out, 71, 0);
    pair_f(out, 42, 250.0);
    pair(out, 3, font);
    pair(out, 4, "");
}

fn write_dimstyle(out: &mut String, name: &str, txt_h: f64, asz: f64, exo: f64, exe: f64) {
    pair(out, 0, "DIMSTYLE");
    pair(out, 2, name);
    pair_i(out, 70, 0);
    pair_f(out, 41, asz);
    pair_f(out, 42, exo);
    pair_f(out, 44, exe);
    pair_f(out, 140, txt_h);
    pair_i(out, 271, 0);
}

fn write_line(out: &mut String, layer: &str, x1: f64, y1: f64, x2: f64, y2: f64) {
    pair(out, 0, "LINE");
    pair(out, 8, layer);
    pair_f(out, 10, x1);
    pair_f(out, 20, y1);
    pair_f(out, 30, 0.0);
    pair_f(out, 11, x2);
    pair_f(out, 21, y2);
    pair_f(out, 31, 0.0);
}

fn write_arc(
    out: &mut String,
    layer: &str,
    cx: f64,
    cy: f64,
    radius: f64,
    start_deg: f64,
    end_deg: f64,
) {
    pair(out, 0, "ARC");
    pair(out, 8, layer);
    pair_f(out, 10, cx);
    pair_f(out, 20, cy);
    pair_f(out, 30, 0.0);
    pair_f(out, 40, radius);
    pair_f(out, 50, start_deg);
    pair_f(out, 51, end_deg);
}

fn write_closed_rect(out: &mut String, layer: &str, x1: f64, y1: f64, x2: f64, y2: f64) {
    pair(out, 0, "LWPOLYLINE");
    pair(out, 8, layer);
    pair_i(out, 90, 4);
    pair_i(out, 70, 1); // Closed
    for (x, y) in [(x1, y1), (x2, y1), (x2, y2), (x1, y2)] {
        pair_f(out, 10, x);
        pair_f(out, 20, y);
    }
}

#[allow(clippy::too_many_arguments)]
fn write_text(
    out: &mut String,
    layer: &str,
    x: f64,
    y: f64,
    height: f64,
    text: &str,
    style: &str,
    halign: i32,
    valign: i32,
) {
    pair(out, 0, "TEXT");
    pair(out, 8, layer);
    pair_f(out, 10, x);
    pair_f(out, 20, y);
    pair_f(out, 30, 0.0);
    pair_f(out, 40, height);
    pair(out, 1, text);
    pair(out, 7, style);
    pair_i(out, 72, halign);
    pair_f(out, 11, x);
    pair_f(out, 21, y);
    pair_f(out, 31, 0.0);
    pair_i(out, 73, valign);
}

fn write_attdef(out: &mut String, layer: &str, tag: &str, default_val: &str) {
    pair(out, 0, "ATTDEF");
    pair(out, 8, layer);
    pair_f(out, 10, 0.0);
    pair_f(out, 20, 0.0);
    pair_f(out, 30, 0.0);
    pair_f(out, 40, 100.0);
    pair(out, 1, default_val);
    pair(out, 3, tag);
    pair(out, 2, tag);
    pair_i(out, 70, 1); // Invisible attribute
}

fn write_attrib(out: &mut String, layer: &str, tag: &str, val: &str, x: f64, y: f64) {
    pair(out, 0, "ATTRIB");
    pair(out, 8, layer);
    pair_f(out, 10, x);
    pair_f(out, 20, y);
    pair_f(out, 30, 0.0);
    pair_f(out, 40, 100.0);
    pair(out, 1, val);
    pair(out, 2, tag);
    pair_i(out, 70, 1); // Invisible attribute (still extracted by QTO)
}

fn write_door_block(out: &mut String, name: &str, width_mm: f64) {
    pair(out, 0, "BLOCK");
    pair(out, 8, "0");
    pair(out, 2, name);
    pair_i(out, 70, 2); // Has attribute definitions
    pair_f(out, 10, 0.0);
    pair_f(out, 20, 0.0);
    pair_f(out, 30, 0.0);
    pair(out, 3, name);
    // Leaf line opening toward +Y + 90-degree swing arc
    write_line(out, "0", 0.0, 0.0, 0.0, width_mm);
    write_line(out, "0", 0.0, 0.0, width_mm, 0.0);
    write_arc(out, "0", 0.0, 0.0, width_mm, 0.0, 90.0);
    write_attdef(out, "0", "WIDTH_MM", &format!("{width_mm:.0}"));
    write_attdef(out, "0", "HEIGHT_MM", "2100");
    write_attdef(out, "0", "FLOOR", "1");
    pair(out, 0, "ENDBLK");
    pair(out, 8, "0");
}

fn write_window_block(out: &mut String, name: &str, width_mm: f64, wall_t: f64) {
    let ht = wall_t * 0.5;
    pair(out, 0, "BLOCK");
    pair(out, 8, "0");
    pair(out, 2, name);
    pair_i(out, 70, 2);
    pair_f(out, 10, 0.0);
    pair_f(out, 20, 0.0);
    pair_f(out, 30, 0.0);
    pair(out, 3, name);
    // Frame + double glazing lines
    write_closed_rect(out, "0", 0.0, -ht, width_mm, ht);
    write_line(out, "0", 0.0, -ht * 0.3, width_mm, -ht * 0.3);
    write_line(out, "0", 0.0, ht * 0.3, width_mm, ht * 0.3);
    write_attdef(out, "0", "WIDTH_MM", &format!("{width_mm:.0}"));
    write_attdef(out, "0", "HEIGHT_MM", "1500");
    write_attdef(out, "0", "FLOOR", "1");
    pair(out, 0, "ENDBLK");
    pair(out, 8, "0");
}

fn write_opening_insert(
    out: &mut String,
    room: &RoomSpec,
    op: &OpeningSpec,
    floor_lvl: u32,
    offset_x: f64,
    layer: &str,
) {
    let [x1, y1, x2, y2] = room.bounds;
    let is_door = op.kind.eq_ignore_ascii_case("door");
    let w_key = op.width_mm.round().max(1.0) as u32;
    let block_name = if is_door {
        format!("DOOR_{w_key}")
    } else {
        format!("WIN_{w_key}")
    };

    let (ix, iy, rot_deg) = match op.wall.trim().to_ascii_lowercase().as_str() {
        "south" => (offset_x + x1 + op.offset_mm, y1, 0.0),
        "north" => (offset_x + x1 + op.offset_mm + op.width_mm, y2, 180.0),
        "east" => (offset_x + x2, y1 + op.offset_mm, 90.0),
        "west" => (offset_x + x1, y1 + op.offset_mm + op.width_mm, 270.0),
        _ => (offset_x + x1 + op.offset_mm, y1, 0.0),
    };

    pair(out, 0, "INSERT");
    pair(out, 8, layer);
    pair_i(out, 66, 1); // Attributes follow
    pair(out, 2, &block_name);
    pair_f(out, 10, ix);
    pair_f(out, 20, iy);
    pair_f(out, 30, 0.0);
    pair_f(out, 41, 1.0);
    pair_f(out, 42, 1.0);
    pair_f(out, 43, 1.0);
    pair_f(out, 50, rot_deg);

    write_attrib(out, layer, "WIDTH_MM", &format!("{:.0}", op.width_mm), ix, iy);
    write_attrib(out, layer, "HEIGHT_MM", &format!("{:.0}", op.height_mm), ix, iy);
    write_attrib(out, layer, "FLOOR", &floor_lvl.to_string(), ix, iy);
    pair(out, 0, "SEQEND");
    pair(out, 8, layer);
}

fn write_stair(out: &mut String, l_stair: &str, l_text: &str, stair: &StairSpec, offset_x: f64) {
    let [x1, y1, x2, y2] = stair.bounds;
    let sx1 = offset_x + x1;
    let sx2 = offset_x + x2;
    let sw = sx2 - sx1;
    let sh = y2 - y1;

    // Outer stairwell enclosure
    write_closed_rect(out, l_stair, sx1, y1, sx2, y2);

    let stair_type = stair.stair_type.to_ascii_lowercase();
    if stair_type == "straight" {
        let steps = stair.risers.max(4) as usize;
        for i in 1..steps {
            let y = y1 + sh * (i as f64 / steps as f64);
            write_line(out, l_stair, sx1, y, sx2, y);
        }
        // Center direction arrow
        let cx = (sx1 + sx2) * 0.5;
        write_line(out, l_stair, cx, y1 + 200.0, cx, y2 - 200.0);
        write_line(out, l_stair, cx - 180.0, y2 - 500.0, cx, y2 - 200.0);
        write_line(out, l_stair, cx + 180.0, y2 - 500.0, cx, y2 - 200.0);
    } else {
        // U-stair (default) or L-stair: split treads cleanly around central landing divider
        let mid_x = (sx1 + sx2) * 0.5;
        let landing_depth = (sw * 0.45).min(sh * 0.32).max(800.0);
        let landing_y = y2 - landing_depth;
        let flight_h = (landing_y - y1).max(400.0);
        let treads_per_flight = (stair.risers / 2).max(4) as usize;

        // Landing divider & flight divider wall (does NOT run into landing)
        write_line(out, l_stair, sx1, landing_y, sx2, landing_y);
        write_line(out, l_stair, mid_x, y1, mid_x, landing_y);

        // Left flight treads (strictly sx1..mid_x)
        for i in 1..treads_per_flight {
            let y = y1 + flight_h * (i as f64 / treads_per_flight as f64);
            write_line(out, l_stair, sx1, y, mid_x, y);
        }
        // Right flight treads (strictly mid_x..sx2)
        for i in 1..treads_per_flight {
            let y = y1 + flight_h * (i as f64 / treads_per_flight as f64);
            write_line(out, l_stair, mid_x, y, sx2, y);
        }

        // Direction arrow: up left flight -> across landing -> down right flight
        let lx = (sx1 + mid_x) * 0.5;
        let rx = (mid_x + sx2) * 0.5;
        let ly_mid = (landing_y + y2) * 0.5;
        write_line(out, l_stair, lx, y1 + 150.0, lx, ly_mid);
        write_line(out, l_stair, lx, ly_mid, rx, ly_mid);
        write_line(out, l_stair, rx, ly_mid, rx, y1 + 150.0);
        write_line(out, l_stair, rx - 130.0, y1 + 420.0, rx, y1 + 150.0);
        write_line(out, l_stair, rx + 130.0, y1 + 420.0, rx, y1 + 150.0);
    }

    write_text(
        out,
        l_text,
        (sx1 + sx2) * 0.5,
        y2 - 380.0,
        180.0,
        &format!("THANG {} bậc", stair.risers),
        "VN",
        1,
        2,
    );
}

fn write_hatch_grid(
    out: &mut String,
    layer: &str,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    step: f64,
) {
    if x2 <= x1 || y2 <= y1 || step <= 10.0 {
        return;
    }
    let span = (x2 - x1) + (y2 - y1);
    let max_lines = 40;
    let effective_step = (span / max_lines as f64).max(step);
    let mut d = effective_step;
    while d < span {
        let sx = (x1 + d).min(x2);
        let sy = y1 + (d - (sx - x1));
        let ey = (y1 + d).min(y2);
        let ex = x1 + (d - (ey - y1));
        if ex >= x1 && sy <= y2 && (sx - ex).abs() + (ey - sy).abs() > 1.0 {
            write_line(out, layer, ex, ey, sx, sy);
        }
        d += effective_step;
    }
}

#[allow(clippy::too_many_arguments)]
fn write_linear_dim(
    out: &mut String,
    layer: &str,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    tx: f64,
    ty: f64,
    value_mm: f64,
    horizontal: bool,
) {
    // Emit both a real geometric dimension line + ticks + legible VN text AND a clean
    // visual representation so every DXF/SVG/PNG renderer shows exact legible numbers.
    if horizontal {
        let dy = ty;
        write_line(out, layer, x1, y1, x1, dy - 180.0);
        write_line(out, layer, x2, y2, x2, dy - 180.0);
        write_line(out, layer, x1, dy, x2, dy);
        // Architectural slash ticks
        write_line(out, layer, x1 - 140.0, dy - 140.0, x1 + 140.0, dy + 140.0);
        write_line(out, layer, x2 - 140.0, dy - 140.0, x2 + 140.0, dy + 140.0);
        write_text(
            out,
            layer,
            tx,
            dy + 260.0,
            340.0,
            &format!("{value_mm:.0}"),
            "VN",
            1,
            2,
        );
    } else {
        let dx = tx;
        write_line(out, layer, x1, y1, dx + 180.0, y1);
        write_line(out, layer, x2, y2, dx + 180.0, y2);
        write_line(out, layer, dx, y1, dx, y2);
        write_line(out, layer, dx - 140.0, y1 - 140.0, dx + 140.0, y1 + 140.0);
        write_line(out, layer, dx - 140.0, y2 - 140.0, dx + 140.0, y2 + 140.0);
        pair(out, 0, "TEXT");
        pair(out, 8, layer);
        pair_f(out, 10, dx - 260.0);
        pair_f(out, 20, ty);
        pair_f(out, 30, 0.0);
        pair_f(out, 40, 340.0);
        pair_f(out, 50, 90.0);
        pair(out, 1, &format!("{value_mm:.0}"));
        pair(out, 7, "VN");
        pair_i(out, 72, 1);
        pair_f(out, 11, dx - 260.0);
        pair_f(out, 21, ty);
        pair_f(out, 31, 0.0);
        pair_i(out, 73, 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::floorplan_spec::sample_house_8x24;

    #[test]
    fn emits_valid_dxf_with_standard_layers_blocks_vn_style_and_extents() {
        let manifest = sample_house_8x24();
        let (dxf, layers, blocks) = emit_floorplan_dxf(&manifest);

        assert!(dxf.starts_with("  0\nSECTION\n"));
        assert!(dxf.contains("$ACADVER\n  1\nAC1015\n"));
        assert!(dxf.contains("$INSUNITS\n 70\n4\n"));
        assert!(dxf.contains("VN\n"));
        assert!(dxf.contains("arial.ttf\n"));
        assert!(dxf.contains("ARCH_MM\n"));
        assert!(dxf.contains("Phòng khách\n"));
        assert!(dxf.contains("Phòng bếp & ăn\n"));
        assert!(dxf.contains("Phòng ngủ 1\n"));
        assert!(dxf.contains("Phòng ngủ 2\n"));
        assert!(dxf.contains("8000\n"));
        assert!(dxf.contains("24000\n"));
        assert!(dxf.contains("EOF\n"));

        for expected in [
            "PLOT",
            "T1-WALL-EXT",
            "T1-WALL-INT",
            "T1-DOOR",
            "T1-WINDOW",
            "T1-STAIR",
            "T1-HATCH",
            "T1-ROOM",
            "T1-TEXT",
            "T1-DIM",
            "T2-WALL-EXT",
            "T2-ROOM",
            "T2-STAIR",
        ] {
            assert!(layers.contains(&expected.to_string()), "missing layer {expected}");
        }
        assert!(blocks.contains(&"DOOR_1800".to_string()));
        assert!(blocks.contains(&"DOOR_900".to_string()));
        assert!(blocks.contains(&"WIN_1800".to_string()));

        // Verify pure-Rust `doc__dxf_qto` can parse our generated DXF cleanly!
        let tmp = tempfile::tempdir().expect("tempdir");
        let args = json!({
            "manifest": serde_json::to_value(&manifest).unwrap(),
            "output_path": "house_8x24.dxf",
            "render_exports": false
        });
        let raw_res = execute_floorplan_to_dxf_tool(Some(tmp.path()), &args)
            .expect("floorplan_to_dxf should succeed");
        let res: Value = serde_json::from_str(&raw_res).unwrap();
        assert_eq!(res["status"], json!("ok"));
        assert!(tmp.path().join("house_8x24.dxf").is_file());
        assert!(tmp.path().join("manifest.json").is_file());

        let qto_raw = crate::cad_qto::execute_dxf_qto_tool(
            Some(tmp.path()),
            &json!({ "path": "house_8x24.dxf", "space": "model" }),
        )
        .expect("doc__dxf_qto should parse generated DXF");
        let qto: Value = serde_json::from_str(&qto_raw).unwrap();
        assert_eq!(qto["units"]["insunits"], json!(4));
        assert!(qto["totals"]["closed_polyline_count"].as_u64().unwrap() >= 9);
        assert!(qto["totals"]["insert_count"].as_u64().unwrap() >= 9);
    }
}
