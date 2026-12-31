//! Pillar #1 — Deterministic pure-Rust 2D architectural DXF builder (`doc__floorplan_to_dxf`).
//!
//! Emits clean ASCII DXF (`AC1015`) with standardized floor-prefixed layers
//! (`PLOT`, `T{n}-WALL-EXT`, `T{n}-WALL-INT`, `T{n}-DOOR`, `T{n}-WINDOW`, `T{n}-STAIR`,
//! `T{n}-HATCH`, `T{n}-ROOM`, `T{n}-TEXT`, `T{n}-DIM`), `DOOR_<W>`/`WIN_<W>` blocks with
//! attributes (`WIDTH_MM`, `HEIGHT_MM`, `FLOOR`), TrueType `VN` (`Arial`) Vietnamese text style,
//! scaled `ARCH_MM` dimstyle, split U-stair treads around landing divider, and optional
//! Construction Document (BVTC) views (`A-GRID`, `A-ELEV`, `A-SECT`, `A-ANNO-SYMB`, `A-SCHED`,
//! `A-TITLE`) plus headless `cadcraft-cli` rendering/export (`.png`, `.svg`, `.pdf`, `.dwg`).

use std::collections::{BTreeMap, BTreeSet};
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
        description: "REQUIRED for >=2 floors: populate top-level `stairs[]` (rooms named `Cầu thang`/`stair` auto-infer a U-stair fallback). Deterministic pure-Rust architectural 2D floorplan & Construction Document (BVTC) generator. Validates a canonical `FloorplanManifest` v1 JSON (units in mm), emits layer-standardized ASCII DXF (`PLOT`, `T{n}-WALL-EXT/INT`, `T{n}-DOOR`, `T{n}-WINDOW`, `T{n}-STAIR`, `T{n}-HATCH`, `T{n}-ROOM`, `T{n}-TEXT`, `T{n}-DIM`) with `DOOR_<W>`/`WIN_<W>` blocks + attributes, TrueType `VN` (`Arial`) Vietnamese text style, scaled `ARCH_MM` dimstyle, split U-stair treads, and (by default `include_cd_views: true`) structural grids (`A-GRID`), opening tags & section cut callouts (`A-ANNO-SYMB`), Front Elevation `MẶT ĐỨNG CHÍNH` (`A-ELEV`), Longitudinal Section `MẶT CẮT A-A` (`A-SECT`), synchronized Door/Window & Room Area Schedules (`A-SCHED`), and Sheet Frame + Title Block (`A-TITLE`). Saves `manifest.json` and optionally exports `.png`/`.svg`/`.pdf`/`.dwg` via headless `cadcraft-cli`.".to_string(),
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
                "include_cd_views": {
                    "type": "boolean",
                    "description": "Emit full Construction Document (BVTC) views beside floor plans: grids (`A-GRID`), opening tags & section cut `A-A` (`A-ANNO-SYMB`), Front Elevation (`A-ELEV`), Longitudinal Section A-A (`A-SECT`), Door/Window & Room Area Schedules (`A-SCHED`), and Sheet Frame + Title Block (`A-TITLE`) (default: true)."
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

    let include_cd_views = args
        .get("include_cd_views")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let emitted = emit_floorplan_dxf_detailed(&manifest, include_cd_views);
    let (dxf_text, layers, blocks, cd_meta) = (
        emitted.dxf,
        emitted.layers,
        emitted.blocks,
        emitted.cd_views,
    );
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
        "cd_views": {
            "enabled": cd_meta.enabled,
            "front_elevation": cd_meta.front_elevation,
            "section_aa": cd_meta.section_aa,
            "door_window_schedule_rows": cd_meta.door_window_schedule_rows,
            "room_schedule_rows": cd_meta.room_schedule_rows,
            "grid_x_count": cd_meta.grid_x_count,
            "grid_y_count": cd_meta.grid_y_count,
            "opening_tags": cd_meta.opening_tags,
        },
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

/// Metadata describing emitted Construction Document (BVTC) views.
#[derive(Debug, Clone, Default)]
pub struct CdViewsMeta {
    pub enabled: bool,
    pub front_elevation: bool,
    pub section_aa: bool,
    pub door_window_schedule_rows: usize,
    pub room_schedule_rows: usize,
    pub grid_x_count: usize,
    pub grid_y_count: usize,
    pub opening_tags: usize,
}

/// Output returned by [`emit_floorplan_dxf_detailed`].
pub struct FloorplanDxfOutput {
    pub dxf: String,
    pub layers: Vec<String>,
    pub blocks: Vec<String>,
    pub cd_views: CdViewsMeta,
}

/// Pure-Rust emitter returning `(dxf_ascii, layer_names, block_names)`.
/// Enables full Construction Document (BVTC) views by default.
pub fn emit_floorplan_dxf(manifest: &FloorplanManifest) -> (String, Vec<String>, Vec<String>) {
    let emitted = emit_floorplan_dxf_detailed(manifest, true);
    (emitted.dxf, emitted.layers, emitted.blocks)
}

/// Pure-Rust emitter with explicit toggle for Construction Document (BVTC) views.
pub fn emit_floorplan_dxf_with_options(
    manifest: &FloorplanManifest,
    include_cd_views: bool,
) -> (String, Vec<String>, Vec<String>) {
    let emitted = emit_floorplan_dxf_detailed(manifest, include_cd_views);
    (emitted.dxf, emitted.layers, emitted.blocks)
}

/// Detailed pure-Rust emitter returning DXF text, layer/block lists, and CD view summary.
pub fn emit_floorplan_dxf_detailed(
    manifest: &FloorplanManifest,
    include_cd_views: bool,
) -> FloorplanDxfOutput {
    let mut layer_defs: Vec<(String, i32, i32)> = vec![
        ("0".to_string(), 7, 18),
        ("PLOT".to_string(), 8, 13),
    ];
    let mut layer_set: BTreeSet<String> = BTreeSet::new();
    layer_set.insert("0".to_string());
    layer_set.insert("PLOT".to_string());

    if include_cd_views {
        // Dedicated non-QTO layers (none contain wall/tuong/room/phong/ceiling/tran).
        for (name, color, lw) in [
            ("A-GRID", 8, 13),
            ("A-ELEV", 7, 25),
            ("A-SECT", 7, 35),
            ("A-ANNO-SYMB", 1, 18),
            ("A-SCHED", 7, 18),
            ("A-TITLE", 7, 25),
        ] {
            if layer_set.insert(name.to_string()) {
                layer_defs.push((name.to_string(), color, lw));
            }
        }
    }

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

    let opening_catalog = build_opening_catalog(manifest);
    let (grid_x, grid_y) = if include_cd_views {
        compute_structural_grids(manifest)
    } else {
        (Vec::new(), Vec::new())
    };
    let cut_x = compute_section_cut_x(manifest);

    let mut block_names = Vec::new();
    let mut out = String::with_capacity(if include_cd_views { 64 * 1024 } else { 32 * 1024 });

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
    pair_i(&mut out, 70, 3);
    write_ltype(&mut out, "CONTINUOUS", "Solid line", &[]);
    write_ltype(&mut out, "DASHED", "Dashed __ __ __", &[400.0, -200.0]);
    write_ltype(
        &mut out,
        "DASHDOT",
        "Dash dot __ . __ . __",
        &[600.0, -150.0, 60.0, -150.0],
    );
    pair(&mut out, 0, "ENDTAB");

    // LAYER table
    pair(&mut out, 0, "TABLE");
    pair(&mut out, 2, "LAYER");
    pair_i(&mut out, 70, layer_defs.len() as i32);
    for (name, color, lw) in &layer_defs {
        let lt = match name.as_str() {
            "PLOT" => "DASHED",
            "A-GRID" => "DASHDOT",
            _ => "CONTINUOUS",
        };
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
    let mut opening_tag_count = 0usize;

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
                if include_cd_views
                    && let Some(mark) = opening_catalog.mark_for(op)
                {
                    write_opening_tag(&mut out, "A-ANNO-SYMB", room, op, ox, mark);
                    opening_tag_count += 1;
                }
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

        // 4b. Structural gridlines, chain dims, and section cut marker A-A (CD mode)
        if include_cd_views {
            write_floor_grids_and_dims(
                &mut out,
                "A-GRID",
                &l_dim,
                "A-ANNO-SYMB",
                ox,
                manifest.plot.width,
                manifest.plot.length,
                &grid_x,
                &grid_y,
                cut_x,
            );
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

    let cd_views = if include_cd_views {
        let roof_t = manifest.roof.as_ref().map(|r| r.thickness_mm).unwrap_or(250.0);
        let parapet_h = manifest
            .roof
            .as_ref()
            .filter(|r| r.style.eq_ignore_ascii_case("parapet"))
            .map(|_| 900.0)
            .unwrap_or(0.0);
        let top_floor_z = manifest
            .floors
            .iter()
            .map(|f| f.elevation_mm + f.height_mm)
            .fold(3300.0_f64, f64::max);
        let total_h = top_floor_z + roof_t + parapet_h;
        let row2_y = -(total_h + 7500.0);

        // Front Elevation (MẶT ĐỨNG CHÍNH)
        write_front_elevation(&mut out, manifest, 0.0, row2_y, &grid_x, &opening_catalog);

        // Longitudinal Section A-A (MẶT CẮT A-A)
        let sect_x = manifest.plot.width + 8000.0;
        write_section_aa(&mut out, manifest, sect_x, row2_y, cut_x);

        // Synchronized Schedules column (Door/Window & Room Area)
        let plans_max_x = manifest
            .floors
            .iter()
            .map(|f| f.offset_x_mm + manifest.plot.width)
            .fold(manifest.plot.width, f64::max);
        let sect_max_x = sect_x + manifest.plot.length;
        let sched_x = plans_max_x.max(sect_max_x) + 5500.0;
        let sched_w = 12800.0;
        let (sched_bottom_y, room_rows) = write_cd_schedules(
            &mut out,
            manifest,
            &opening_catalog,
            sched_x,
            manifest.plot.length,
            sched_w,
        );

        // Architectural Drawing Frame & Title Block
        let content_min_x = manifest
            .floors
            .iter()
            .map(|f| f.offset_x_mm - 2600.0)
            .fold(-2600.0_f64, f64::min);
        let content_max_x = sched_x + sched_w;
        let content_max_y = manifest.plot.length + 2800.0;
        let views_min_y = (row2_y - 2400.0).min(sched_bottom_y - 1200.0);
        write_sheet_frame_and_titleblock(
            &mut out,
            manifest,
            &opening_catalog,
            content_min_x,
            views_min_y,
            content_max_x,
            content_max_y,
            sched_x,
            sched_w,
        );

        CdViewsMeta {
            enabled: true,
            front_elevation: true,
            section_aa: true,
            door_window_schedule_rows: opening_catalog.entries.len(),
            room_schedule_rows: room_rows,
            grid_x_count: grid_x.len(),
            grid_y_count: grid_y.len(),
            opening_tags: opening_tag_count,
        }
    } else {
        CdViewsMeta::default()
    };

    pair(&mut out, 0, "ENDSEC");
    pair(&mut out, 0, "EOF");

    let layer_names: Vec<String> = layer_defs.into_iter().map(|(n, _, _)| n).collect();
    FloorplanDxfOutput {
        dxf: out,
        layers: layer_names,
        blocks: block_names,
        cd_views,
    }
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

// ============================================================================
// Construction Document (BVTC) views: grids, tags, elevation, section, schedules, title block
// ============================================================================

#[derive(Debug, Clone)]
struct OpeningCatalogEntry {
    mark: String,
    is_door: bool,
    width_mm: u32,
    height_mm: u32,
    sill_mm: u32,
    counts_by_floor: BTreeMap<u32, usize>,
    total_count: usize,
}

#[derive(Debug, Clone, Default)]
struct OpeningCatalog {
    entries: Vec<OpeningCatalogEntry>,
    door_key_to_mark: BTreeMap<(u32, u32), String>,
    win_key_to_mark: BTreeMap<(u32, u32, u32), String>,
    total_doors: usize,
    total_windows: usize,
}

impl OpeningCatalog {
    fn mark_for(&self, op: &OpeningSpec) -> Option<&str> {
        let w = op.width_mm.round().max(1.0) as u32;
        let h = op.height_mm.round().max(1.0) as u32;
        if op.kind.eq_ignore_ascii_case("door") {
            self.door_key_to_mark.get(&(w, h)).map(String::as_str)
        } else {
            let s = op.sill_mm.round().max(0.0) as u32;
            self.win_key_to_mark.get(&(w, h, s)).map(String::as_str)
        }
    }
}

fn build_opening_catalog(manifest: &FloorplanManifest) -> OpeningCatalog {
    let mut doors: BTreeMap<(u32, u32), BTreeMap<u32, usize>> = BTreeMap::new();
    let mut wins: BTreeMap<(u32, u32, u32), BTreeMap<u32, usize>> = BTreeMap::new();

    for floor in &manifest.floors {
        for room in &floor.rooms {
            for op in &room.openings {
                let w = op.width_mm.round().max(1.0) as u32;
                let h = op.height_mm.round().max(1.0) as u32;
                if op.kind.eq_ignore_ascii_case("door") {
                    *doors
                        .entry((w, h))
                        .or_default()
                        .entry(floor.level)
                        .or_insert(0) += 1;
                } else if op.kind.eq_ignore_ascii_case("window") {
                    let s = op.sill_mm.round().max(0.0) as u32;
                    *wins
                        .entry((w, h, s))
                        .or_default()
                        .entry(floor.level)
                        .or_insert(0) += 1;
                }
            }
        }
    }

    let mut door_keys: Vec<(u32, u32)> = doors.keys().copied().collect();
    door_keys.sort_by(|a, b| b.cmp(a));
    let mut win_keys: Vec<(u32, u32, u32)> = wins.keys().copied().collect();
    win_keys.sort_by(|a, b| b.cmp(a));

    let mut catalog = OpeningCatalog::default();
    for (idx, key) in door_keys.into_iter().enumerate() {
        let mark = format!("D{}", idx + 1);
        let counts_by_floor = doors.remove(&key).unwrap_or_default();
        let total_count: usize = counts_by_floor.values().sum();
        catalog.total_doors += total_count;
        catalog.door_key_to_mark.insert(key, mark.clone());
        catalog.entries.push(OpeningCatalogEntry {
            mark,
            is_door: true,
            width_mm: key.0,
            height_mm: key.1,
            sill_mm: 0,
            counts_by_floor,
            total_count,
        });
    }
    for (idx, key) in win_keys.into_iter().enumerate() {
        let mark = format!("W{}", idx + 1);
        let counts_by_floor = wins.remove(&key).unwrap_or_default();
        let total_count: usize = counts_by_floor.values().sum();
        catalog.total_windows += total_count;
        catalog.win_key_to_mark.insert(key, mark.clone());
        catalog.entries.push(OpeningCatalogEntry {
            mark,
            is_door: false,
            width_mm: key.0,
            height_mm: key.1,
            sill_mm: key.2,
            counts_by_floor,
            total_count,
        });
    }
    catalog
}

fn write_line_lt(
    out: &mut String,
    layer: &str,
    linetype: &str,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
) {
    pair(out, 0, "LINE");
    pair(out, 8, layer);
    pair(out, 6, linetype);
    pair_f(out, 10, x1);
    pair_f(out, 20, y1);
    pair_f(out, 30, 0.0);
    pair_f(out, 11, x2);
    pair_f(out, 21, y2);
    pair_f(out, 31, 0.0);
}

fn write_circle(out: &mut String, layer: &str, cx: f64, cy: f64, r: f64) {
    if r <= 0.0 {
        return;
    }
    pair(out, 0, "CIRCLE");
    pair(out, 8, layer);
    pair_f(out, 10, cx);
    pair_f(out, 20, cy);
    pair_f(out, 30, 0.0);
    pair_f(out, 40, r);
}

fn write_text_rot(
    out: &mut String,
    layer: &str,
    x: f64,
    y: f64,
    height: f64,
    rot_deg: f64,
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
    if rot_deg.abs() > 1e-6 {
        pair_f(out, 50, rot_deg);
    }
    pair(out, 1, text);
    pair(out, 7, style);
    pair_i(out, 72, halign);
    pair_f(out, 11, x);
    pair_f(out, 21, y);
    pair_f(out, 31, 0.0);
    pair_i(out, 73, valign);
}

fn build_grid_axes(mut raw: Vec<f64>, tol: f64, max_axes: usize) -> Vec<f64> {
    raw.retain(|v| v.is_finite());
    if raw.is_empty() {
        return Vec::new();
    }
    raw.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let last_val = *raw.last().unwrap();

    let mut axes: Vec<f64> = Vec::new();
    for v in raw {
        if axes.last().is_none_or(|prev| (v - prev).abs() > tol) {
            axes.push(v);
        }
    }
    if let Some(last) = axes.last_mut() {
        *last = last_val;
    }

    if axes.len() > max_axes && max_axes >= 2 {
        let mut sampled = Vec::with_capacity(max_axes);
        sampled.push(axes[0]);
        let inner_target = max_axes - 2;
        let last_idx = axes.len() - 1;
        for i in 1..=inner_target {
            let idx = (i * last_idx) / (max_axes - 1);
            if idx > 0 && idx < last_idx && sampled.last().is_none_or(|p| (*p - axes[idx]).abs() > tol) {
                sampled.push(axes[idx]);
            }
        }
        sampled.push(axes[last_idx]);
        return sampled;
    }
    axes
}

fn compute_structural_grids(manifest: &FloorplanManifest) -> (Vec<f64>, Vec<f64>) {
    let mut xs = vec![0.0, manifest.plot.width];
    let mut ys = vec![0.0, manifest.plot.length];
    for floor in &manifest.floors {
        if let Some([ex1, ey1, ex2, ey2]) = built_envelope(floor) {
            xs.push(ex1);
            xs.push(ex2);
            ys.push(ey1);
            ys.push(ey2);
        }
        for room in &floor.rooms {
            let [x1, y1, x2, y2] = room.bounds;
            xs.push(x1);
            xs.push(x2);
            ys.push(y1);
            ys.push(y2);
        }
    }
    (build_grid_axes(xs, 350.0, 8), build_grid_axes(ys, 350.0, 10))
}

fn y_grid_label(idx: usize) -> String {
    let ch = (b'A' + (idx % 26) as u8) as char;
    if idx < 26 {
        ch.to_string()
    } else {
        format!("{ch}{}", idx / 26)
    }
}

fn compute_section_cut_x(manifest: &FloorplanManifest) -> f64 {
    let pw = manifest.plot.width.max(1000.0);
    if let Some(stair) = manifest.stairs.first() {
        let mid = (stair.bounds[0] + stair.bounds[2]) * 0.5;
        mid.clamp(pw * 0.15, pw * 0.85)
    } else {
        pw * 0.5
    }
}

fn write_opening_tag(
    out: &mut String,
    layer: &str,
    room: &RoomSpec,
    op: &OpeningSpec,
    offset_x: f64,
    mark: &str,
) {
    let [x1, y1, x2, y2] = room.bounds;
    let center = op.offset_mm + op.width_mm * 0.5;
    let (tx, ty) = match op.wall.trim().to_ascii_lowercase().as_str() {
        "south" => (offset_x + x1 + center, y1 - 240.0),
        "north" => (offset_x + x1 + center, y2 + 240.0),
        "east" => (offset_x + x2 + 240.0, y1 + center),
        "west" => (offset_x + x1 - 240.0, y1 + center),
        _ => (offset_x + x1 + center, y1 - 240.0),
    };
    write_text(out, layer, tx, ty, 150.0, mark, "VN", 1, 2);
}

#[allow(clippy::too_many_arguments)]
fn write_floor_grids_and_dims(
    out: &mut String,
    l_grid: &str,
    l_dim: &str,
    l_sym: &str,
    ox: f64,
    plot_w: f64,
    plot_l: f64,
    grid_x: &[f64],
    grid_y: &[f64],
    cut_x: f64,
) {
    let bubble_r = 360.0;
    // Vertical grid axes (1, 2, 3...)
    for (idx, gx) in grid_x.iter().enumerate() {
        let x = ox + *gx;
        write_line(out, l_grid, x, -600.0, x, plot_l + 1400.0);
        let by = plot_l + 1400.0 + bubble_r;
        write_circle(out, l_grid, x, by, bubble_r);
        write_text(out, l_sym, x, by, 260.0, &(idx + 1).to_string(), "VN", 1, 2);
    }
    // Chained X grid dimensions along top
    if grid_x.len() > 2 {
        let dy = plot_l + 850.0;
        for pair_x in grid_x.windows(2) {
            let x1 = ox + pair_x[0];
            let x2 = ox + pair_x[1];
            let span = pair_x[1] - pair_x[0];
            if span >= 400.0 {
                write_chain_dim_h(out, l_dim, x1, x2, dy, span);
            }
        }
    }

    // Horizontal grid axes (A, B, C...)
    for (idx, gy) in grid_y.iter().enumerate() {
        let y = *gy;
        write_line(out, l_grid, ox - 1400.0, y, ox + plot_w + 600.0, y);
        let bx = ox - 1400.0 - bubble_r;
        write_circle(out, l_grid, bx, y, bubble_r);
        write_text(out, l_sym, bx, y, 260.0, &y_grid_label(idx), "VN", 1, 2);
    }
    // Chained Y grid dimensions along left
    if grid_y.len() > 2 {
        let dx = ox - 850.0;
        for pair_y in grid_y.windows(2) {
            let y1 = pair_y[0];
            let y2 = pair_y[1];
            let span = y2 - y1;
            if span >= 400.0 {
                write_chain_dim_v(out, l_dim, y1, y2, dx, span);
            }
        }
    }

    // Section cut marker A — A
    let sx = ox + cut_x;
    let sy_bot = -400.0;
    let sy_top = plot_l + 400.0;
    write_line_lt(out, l_sym, "DASHDOT", sx, sy_bot, sx, sy_top);
    let sym_r = 340.0;
    for y_end in [sy_bot, sy_top] {
        // Bold cut tick + directional left-facing arrow + circled A bubble
        write_line(out, l_sym, sx - 320.0, y_end, sx + 320.0, y_end);
        write_line(out, l_sym, sx, y_end, sx - 580.0, y_end);
        write_line(out, l_sym, sx - 580.0, y_end, sx - 400.0, y_end + 110.0);
        write_line(out, l_sym, sx - 580.0, y_end, sx - 400.0, y_end - 110.0);
        let bx = sx + 620.0;
        write_circle(out, l_sym, bx, y_end, sym_r);
        write_text(out, l_sym, bx, y_end, 260.0, "A", "VN", 1, 2);
    }
}

fn write_chain_dim_h(out: &mut String, layer: &str, x1: f64, x2: f64, dy: f64, val: f64) {
    write_line(out, layer, x1, dy, x2, dy);
    write_line(out, layer, x1, dy - 160.0, x1, dy + 160.0);
    write_line(out, layer, x2, dy - 160.0, x2, dy + 160.0);
    write_line(out, layer, x1 - 100.0, dy - 100.0, x1 + 100.0, dy + 100.0);
    write_line(out, layer, x2 - 100.0, dy - 100.0, x2 + 100.0, dy + 100.0);
    write_text(
        out,
        layer,
        (x1 + x2) * 0.5,
        dy + 210.0,
        220.0,
        &format!("{val:.0}"),
        "VN",
        1,
        2,
    );
}

fn write_chain_dim_v(out: &mut String, layer: &str, y1: f64, y2: f64, dx: f64, val: f64) {
    write_line(out, layer, dx, y1, dx, y2);
    write_line(out, layer, dx - 160.0, y1, dx + 160.0, y1);
    write_line(out, layer, dx - 160.0, y2, dx + 160.0, y2);
    write_line(out, layer, dx - 100.0, y1 - 100.0, dx + 100.0, y1 + 100.0);
    write_line(out, layer, dx - 100.0, y2 - 100.0, dx + 100.0, y2 + 100.0);
    write_text_rot(
        out,
        layer,
        dx - 210.0,
        (y1 + y2) * 0.5,
        220.0,
        90.0,
        &format!("{val:.0}"),
        "VN",
        1,
        2,
    );
}

fn write_level_flag(out: &mut String, l_sym: &str, x_edge: f64, y: f64, elev_mm: f64) {
    let fx = x_edge + 1400.0;
    let label = if elev_mm.abs() < 1.0 {
        "±0.000".to_string()
    } else if elev_mm > 0.0 {
        format!("+{:.3}", elev_mm / 1000.0)
    } else {
        format!("{:.3}", elev_mm / 1000.0)
    };
    write_line(out, l_sym, x_edge, y, fx + 1500.0, y);
    write_line(out, l_sym, fx, y, fx - 180.0, y + 260.0);
    write_line(out, l_sym, fx, y, fx + 180.0, y + 260.0);
    write_line(out, l_sym, fx - 180.0, y + 260.0, fx + 180.0, y + 260.0);
    write_text(out, l_sym, fx + 240.0, y + 180.0, 220.0, &label, "VN", 0, 2);
}

fn write_front_elevation(
    out: &mut String,
    manifest: &FloorplanManifest,
    ox: f64,
    oy: f64,
    grid_x: &[f64],
    catalog: &OpeningCatalog,
) {
    let l_elev = "A-ELEV";
    let l_grid = "A-GRID";
    let l_sym = "A-ANNO-SYMB";
    let l_dim = if let Some(first) = manifest.floors.first() {
        floor_layer(first.level, "DIM")
    } else {
        "A-ANNO-SYMB".to_string()
    };

    let pw = manifest.plot.width;
    let slab_t = manifest.walls.slab_mm.max(120.0);
    let roof_t = manifest.roof.as_ref().map(|r| r.thickness_mm).unwrap_or(250.0);
    let overhang = manifest.roof.as_ref().map(|r| r.overhang_mm).unwrap_or(250.0);
    let parapet_h = manifest
        .roof
        .as_ref()
        .filter(|r| r.style.eq_ignore_ascii_case("parapet"))
        .map(|_| 900.0)
        .unwrap_or(0.0);

    // Ground datum line ±0.000
    write_line(out, l_elev, ox - 1500.0, oy, ox + pw + 1500.0, oy);
    write_level_flag(out, l_sym, ox + pw, oy, 0.0);

    let mut env_x1 = 0.0_f64;
    let mut env_x2 = pw;
    let mut top_z = 0.0_f64;

    for floor in &manifest.floors {
        let Some([ex1, ey1, ex2, _ey2]) = built_envelope(floor) else {
            continue;
        };
        if floor.level == manifest.floors.first().map(|f| f.level).unwrap_or(1) {
            env_x1 = ex1;
            env_x2 = ex2;
        }
        let z0 = floor.elevation_mm;
        let z1 = z0 + floor.height_mm;
        top_z = top_z.max(z1);

        // Facade shell rectangle
        write_closed_rect(out, l_elev, ox + ex1, oy + z0, ox + ex2, oy + z1);
        // Floor slab projection band at floor top
        write_closed_rect(
            out,
            l_elev,
            ox + ex1,
            oy + z1 - slab_t,
            ox + ex2,
            oy + z1,
        );

        // Project south-facing openings on frontmost rooms (NO INSERT / NO ARC -> QTO stays pure!)
        for room in &floor.rooms {
            let [rx1, ry1, _rx2, _ry2] = room.bounds;
            if (ry1 - ey1).abs() > 400.0 {
                continue;
            }
            for op in &room.openings {
                if !op.wall.trim().eq_ignore_ascii_case("south") {
                    continue;
                }
                let x_a = ox + rx1 + op.offset_mm;
                let x_b = x_a + op.width_mm;
                let is_door = op.kind.eq_ignore_ascii_case("door");
                let y_a = oy + z0 + if is_door { 0.0 } else { op.sill_mm };
                let y_b = (y_a + op.height_mm).min(oy + z1 - slab_t);
                if y_b <= y_a + 100.0 {
                    continue;
                }
                write_closed_rect(out, l_elev, x_a, y_a, x_b, y_b);
                let inset = if is_door { 60.0 } else { 50.0 };
                if x_b - x_a > inset * 3.0 && y_b - y_a > inset * 3.0 {
                    write_closed_rect(
                        out,
                        l_elev,
                        x_a + inset,
                        y_a + inset,
                        x_b - inset,
                        y_b - inset,
                    );
                }
                if is_door && op.width_mm >= 1400.0 {
                    let xm = (x_a + x_b) * 0.5;
                    write_line(out, l_elev, xm, y_a + inset, xm, y_b - inset);
                } else if !is_door {
                    if op.width_mm >= 1200.0 {
                        let xm = (x_a + x_b) * 0.5;
                        write_line(out, l_elev, xm, y_a + inset, xm, y_b - inset);
                    }
                    // Subtle glass reflection diagonal lines
                    let gx = x_a + (x_b - x_a) * 0.25;
                    let gy = y_a + (y_b - y_a) * 0.35;
                    write_line(out, l_elev, gx, gy, gx + 220.0, gy + 260.0);
                    write_line(out, l_elev, gx + 120.0, gy - 40.0, gx + 340.0, gy + 220.0);
                }
                if let Some(mark) = catalog.mark_for(op) {
                    write_text(
                        out,
                        l_sym,
                        (x_a + x_b) * 0.5,
                        y_b + 180.0,
                        150.0,
                        mark,
                        "VN",
                        1,
                        2,
                    );
                }
            }
        }

        write_level_flag(out, l_sym, ox + pw, oy + z1, z1);
        write_chain_dim_v(out, &l_dim, oy + z0, oy + z1, ox - 1200.0, floor.height_mm);
    }

    // Roof slab + optional parapet
    write_closed_rect(
        out,
        l_elev,
        ox + env_x1 - overhang,
        oy + top_z,
        ox + env_x2 + overhang,
        oy + top_z + roof_t,
    );
    let roof_top_z = top_z + roof_t + parapet_h;
    if parapet_h > 0.0 {
        write_closed_rect(
            out,
            l_elev,
            ox + env_x1,
            oy + top_z + roof_t,
            ox + env_x2,
            oy + roof_top_z,
        );
    }
    write_level_flag(out, l_sym, ox + pw, oy + roof_top_z, roof_top_z);

    // Overall vertical height dimension
    if manifest.floors.len() >= 1 {
        write_chain_dim_v(out, &l_dim, oy, oy + roof_top_z, ox - 2100.0, roof_top_z);
    }

    // Project X grid axes upward above roof
    let bubble_r = 340.0;
    for (idx, gx) in grid_x.iter().enumerate() {
        let x = ox + *gx;
        write_line(out, l_grid, x, oy - 300.0, x, oy + roof_top_z + 1050.0);
        let by = oy + roof_top_z + 1050.0 + bubble_r;
        write_circle(out, l_grid, x, by, bubble_r);
        write_text(out, l_sym, x, by, 240.0, &(idx + 1).to_string(), "VN", 1, 2);
    }

    write_text(
        out,
        l_sym,
        ox + pw * 0.5,
        oy - 1400.0,
        400.0,
        "MẶT ĐỨNG CHÍNH (TỶ LỆ 1:100)",
        "VN",
        1,
        2,
    );
}

fn write_section_aa(
    out: &mut String,
    manifest: &FloorplanManifest,
    ox: f64,
    oy: f64,
    cut_x: f64,
) {
    let l_sect = "A-SECT";
    let l_sym = "A-ANNO-SYMB";
    let l_hatch = manifest
        .floors
        .first()
        .map(|f| floor_layer(f.level, "HATCH"))
        .unwrap_or_else(|| "A-SECT".to_string());
    let l_dim = manifest
        .floors
        .first()
        .map(|f| floor_layer(f.level, "DIM"))
        .unwrap_or_else(|| "A-ANNO-SYMB".to_string());

    let pl = manifest.plot.length;
    let ext_t = manifest.walls.ext_mm.max(150.0);
    let int_t = manifest.walls.int_mm.max(80.0);
    let slab_t = manifest.walls.slab_mm.max(120.0);
    let roof_t = manifest.roof.as_ref().map(|r| r.thickness_mm).unwrap_or(250.0);
    let overhang = manifest.roof.as_ref().map(|r| r.overhang_mm).unwrap_or(250.0);
    let parapet_h = manifest
        .roof
        .as_ref()
        .filter(|r| r.style.eq_ignore_ascii_case("parapet"))
        .map(|_| 900.0)
        .unwrap_or(0.0);

    // Ground datum line ±0.000
    write_line(out, l_sect, ox - 1500.0, oy, ox + pl + 1500.0, oy);
    write_level_flag(out, l_sym, ox + pl, oy, 0.0);

    let mut env_y1 = 0.0_f64;
    let mut env_y2 = pl;
    let mut top_z = 0.0_f64;
    let mut has_foundation = false;

    for floor in &manifest.floors {
        let Some([_ex1, ey1, _ex2, ey2]) = built_envelope(floor) else {
            continue;
        };
        if !has_foundation {
            env_y1 = ey1;
            env_y2 = ey2;
            has_foundation = true;
            // Simplified strip foundation footings beneath exterior walls
            write_closed_rect(out, l_sect, ox + ey1 - 250.0, oy - 650.0, ox + ey1 + ext_t + 250.0, oy);
            write_closed_rect(out, l_sect, ox + ey2 - ext_t - 250.0, oy - 650.0, ox + ey2 + 250.0, oy);
            write_closed_rect(out, l_sect, ox + ey1, oy - 220.0, ox + ey2, oy);
        }

        let z0 = floor.elevation_mm;
        let z1 = z0 + floor.height_mm;
        top_z = top_z.max(z1);

        // Floor slab cut (split around stairwell opening on level >= 2 if cut_x hits stair)
        let active_stair = manifest.stairs.iter().find(|s| {
            let on_lvl = s.aligned_floors.is_empty() || s.aligned_floors.contains(&floor.level);
            let x_hit = cut_x >= s.bounds[0] - 50.0 && cut_x <= s.bounds[2] + 50.0;
            on_lvl && x_hit
        });
        if floor.level >= 2
            && let Some(st) = active_stair
        {
            let sy1 = st.bounds[1].max(ey1 + ext_t);
            let sy2 = st.bounds[3].min(ey2 - ext_t);
            if sy1 > ey1 + 50.0 {
                write_closed_rect(out, l_sect, ox + ey1, oy + z0 - slab_t, ox + sy1, oy + z0);
            }
            if ey2 > sy2 + 50.0 {
                write_closed_rect(out, l_sect, ox + sy2, oy + z0 - slab_t, ox + ey2, oy + z0);
            }
        } else {
            write_closed_rect(out, l_sect, ox + ey1, oy + z0 - slab_t, ox + ey2, oy + z0);
        }

        // Exterior cut walls (south + north) with diagonal cut hatch
        write_closed_rect(out, l_sect, ox + ey1, oy + z0, ox + ey1 + ext_t, oy + z1);
        write_closed_rect(out, l_sect, ox + ey2 - ext_t, oy + z0, ox + ey2, oy + z1);
        write_hatch_grid(out, &l_hatch, ox + ey1, oy + z0, ox + ey1 + ext_t, oy + z1, 220.0);
        write_hatch_grid(out, &l_hatch, ox + ey2 - ext_t, oy + z0, ox + ey2, oy + z1, 220.0);

        // Interior cut partitions & room labels for rooms intersected by cut_x
        let mut inner_ys: Vec<i64> = Vec::new();
        for room in &floor.rooms {
            let [rx1, ry1, rx2, ry2] = room.bounds;
            if cut_x < rx1 - 1.0 || cut_x > rx2 + 1.0 {
                continue;
            }
            for ry in [ry1, ry2] {
                if ry > ey1 + ext_t + 50.0 && ry < ey2 - ext_t - 50.0 {
                    let key = ry.round() as i64;
                    if !inner_ys.iter().any(|p| (*p - key).abs() <= 50) {
                        inner_ys.push(key);
                        write_closed_rect(
                            out,
                            l_sect,
                            ox + ry - int_t * 0.5,
                            oy + z0,
                            ox + ry + int_t * 0.5,
                            oy + z1 - slab_t,
                        );
                    }
                }
            }
            let stair_overlap = active_stair.is_some_and(|s| {
                let ow = rx2.min(s.bounds[2]) - rx1.max(s.bounds[0]);
                let oh = ry2.min(s.bounds[3]) - ry1.max(s.bounds[1]);
                ow > 0.0 && oh > 0.0 && ow * oh >= (rx2 - rx1) * (ry2 - ry1) * 0.5
            });
            if !stair_overlap && ry2 - ry1 >= 1200.0 {
                write_text(
                    out,
                    l_sym,
                    ox + (ry1 + ry2) * 0.5,
                    oy + z0 + floor.height_mm * 0.5,
                    200.0,
                    &room.name,
                    "VN",
                    1,
                    2,
                );
            }
        }

        // Stepped staircase profile when cut intersects stair (or within 1500mm)
        let profile_stair = active_stair.or_else(|| {
            manifest.stairs.iter().find(|s| {
                let on_lvl = s.aligned_floors.is_empty() || s.aligned_floors.contains(&floor.level);
                let cx = (s.bounds[0] + s.bounds[2]) * 0.5;
                on_lvl && (cx - cut_x).abs() <= 1500.0
            })
        });
        if let Some(st) = profile_stair
            && floor.level < manifest.floors.iter().map(|f| f.level).max().unwrap_or(1)
        {
            let sy1 = st.bounds[1];
            let sy2 = st.bounds[3];
            let steps = st.risers.max(6) as usize;
            let dy = (sy2 - sy1) / steps as f64;
            let dz = floor.height_mm / steps as f64;
            let mut pts = Vec::with_capacity(steps * 2 + 1);
            for i in 0..steps {
                let px = ox + sy1 + dy * i as f64;
                let py = oy + z0 + dz * i as f64;
                pts.push((px, py));
                pts.push((px, py + dz));
            }
            pts.push((ox + sy2, oy + z1));
            pair(out, 0, "LWPOLYLINE");
            pair(out, 8, l_sect);
            pair_i(out, 90, pts.len() as i32);
            pair_i(out, 70, 0);
            for (x, y) in pts {
                pair_f(out, 10, x);
                pair_f(out, 20, y);
            }
            // Stair soffit slab line underneath
            write_line(out, l_sect, ox + sy1 + dy, oy + z0, ox + sy2, oy + z1 - 150.0);
        }

        write_level_flag(out, l_sym, ox + pl, oy + z1, z1);
        write_chain_dim_v(out, &l_dim, oy + z0, oy + z1, ox - 1200.0, floor.height_mm);
    }

    // Cut roof slab + optional parapet
    write_closed_rect(
        out,
        l_sect,
        ox + env_y1 - overhang,
        oy + top_z,
        ox + env_y2 + overhang,
        oy + top_z + roof_t,
    );
    write_hatch_grid(
        out,
        &l_hatch,
        ox + env_y1 - overhang,
        oy + top_z,
        ox + env_y2 + overhang,
        oy + top_z + roof_t,
        240.0,
    );
    let roof_top_z = top_z + roof_t + parapet_h;
    if parapet_h > 0.0 {
        write_closed_rect(out, l_sect, ox + env_y1, oy + top_z + roof_t, ox + env_y1 + ext_t, oy + roof_top_z);
        write_closed_rect(out, l_sect, ox + env_y2 - ext_t, oy + top_z + roof_t, ox + env_y2, oy + roof_top_z);
    }
    write_level_flag(out, l_sym, ox + pl, oy + roof_top_z, roof_top_z);
    write_chain_dim_v(out, &l_dim, oy, oy + roof_top_z, ox - 2100.0, roof_top_z);

    write_text(
        out,
        l_sym,
        ox + pl * 0.5,
        oy - 1400.0,
        400.0,
        "MẶT CẮT A-A (TỶ LỆ 1:100)",
        "VN",
        1,
        2,
    );
}

fn format_floor_counts(counts: &BTreeMap<u32, usize>) -> String {
    counts
        .iter()
        .map(|(lvl, cnt)| {
            if *cnt > 1 {
                format!("T{lvl}×{cnt}")
            } else {
                format!("T{lvl}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn draw_table_row(
    out: &mut String,
    layer: &str,
    x0: f64,
    y_top: f64,
    row_h: f64,
    col_widths: &[f64],
    cells: &[&str],
    text_h: f64,
) {
    let total_w: f64 = col_widths.iter().sum();
    write_closed_rect(out, layer, x0, y_top - row_h, x0 + total_w, y_top);
    let mut cx = x0;
    for (idx, cw) in col_widths.iter().enumerate() {
        if idx > 0 {
            write_line(out, layer, cx, y_top, cx, y_top - row_h);
        }
        if let Some(val) = cells.get(idx) {
            write_text(
                out,
                layer,
                cx + *cw * 0.5,
                y_top - row_h * 0.5,
                text_h,
                val,
                "VN",
                1,
                2,
            );
        }
        cx += *cw;
    }
}

fn write_cd_schedules(
    out: &mut String,
    manifest: &FloorplanManifest,
    catalog: &OpeningCatalog,
    x0: f64,
    top_y: f64,
    table_w: f64,
) -> (f64, usize) {
    let l_sched = "A-SCHED";
    let hdr_h = 900.0;
    let row_h = 720.0;

    // ---- Table 1: Door & Window Schedule ----
    let mut cur_y = top_y;
    write_text(
        out,
        l_sched,
        x0 + table_w * 0.5,
        cur_y + 420.0,
        360.0,
        "BẢNG THỐNG KÊ CỬA ĐI & CỬA SỔ",
        "VN",
        1,
        2,
    );
    let dw_cols = [1500.0, 2000.0, 3100.0, 1600.0, 3100.0, 1500.0];
    draw_table_row(
        out,
        l_sched,
        x0,
        cur_y,
        hdr_h,
        &dw_cols,
        &["Ký hiệu", "Loại", "KT R×C (mm)", "Bậu (mm)", "Tầng", "SL"],
        210.0,
    );
    cur_y -= hdr_h;

    for entry in &catalog.entries {
        let kind_lbl = if entry.is_door { "Cửa đi" } else { "Cửa sổ" };
        let dim_lbl = format!("{}×{}", entry.width_mm, entry.height_mm);
        let sill_lbl = if entry.is_door {
            "—".to_string()
        } else {
            entry.sill_mm.to_string()
        };
        let fl_lbl = format_floor_counts(&entry.counts_by_floor);
        let qty_lbl = entry.total_count.to_string();
        draw_table_row(
            out,
            l_sched,
            x0,
            cur_y,
            row_h,
            &dw_cols,
            &[&entry.mark, kind_lbl, &dim_lbl, &sill_lbl, &fl_lbl, &qty_lbl],
            200.0,
        );
        cur_y -= row_h;
    }

    let dw_sum = format!(
        "TỔNG CỘNG: {} cửa đi, {} cửa sổ",
        catalog.total_doors, catalog.total_windows
    );
    draw_table_row(
        out,
        l_sched,
        x0,
        cur_y,
        row_h,
        &[table_w],
        &[&dw_sum],
        210.0,
    );
    cur_y -= row_h + 1600.0;

    // ---- Table 2: Room Area Schedule ----
    write_text(
        out,
        l_sched,
        x0 + table_w * 0.5,
        cur_y + 420.0,
        360.0,
        "BẢNG THỐNG KÊ DIỆN TÍCH PHÒNG",
        "VN",
        1,
        2,
    );
    let rm_cols = [1500.0, 5600.0, 3200.0, 2500.0];
    draw_table_row(
        out,
        l_sched,
        x0,
        cur_y,
        hdr_h,
        &rm_cols,
        &["Tầng", "Tên phòng", "Kích thước (m)", "Diện tích (m²)"],
        210.0,
    );
    cur_y -= hdr_h;

    let mut total_area_m2 = 0.0_f64;
    let mut room_rows = 0usize;
    for floor in &manifest.floors {
        let fl_tag = format!("T{}", floor.level);
        for room in &floor.rooms {
            let rw_m = (room.bounds[2] - room.bounds[0]) / 1000.0;
            let rh_m = (room.bounds[3] - room.bounds[1]) / 1000.0;
            let area = rw_m * rh_m;
            total_area_m2 += area;
            let size_lbl = format!("{rw_m:.1}×{rh_m:.1}");
            let area_lbl = format!("{area:.1}");
            draw_table_row(
                out,
                l_sched,
                x0,
                cur_y,
                row_h,
                &rm_cols,
                &[&fl_tag, &room.name, &size_lbl, &area_lbl],
                200.0,
            );
            cur_y -= row_h;
            room_rows += 1;
        }
    }

    let sum_area_lbl = format!("{total_area_m2:.1}");
    draw_table_row(
        out,
        l_sched,
        x0,
        cur_y,
        row_h,
        &[10300.0, 2500.0],
        &["TỔNG DIỆN TÍCH SÀN (m²)", &sum_area_lbl],
        210.0,
    );
    cur_y -= row_h;

    (cur_y, room_rows)
}

#[allow(clippy::too_many_arguments)]
fn write_sheet_frame_and_titleblock(
    out: &mut String,
    manifest: &FloorplanManifest,
    catalog: &OpeningCatalog,
    content_min_x: f64,
    views_min_y: f64,
    content_max_x: f64,
    content_max_y: f64,
    tb_x: f64,
    tb_w: f64,
) {
    let l_title = "A-TITLE";
    let tb_h = 3600.0;
    let margin_x = 2200.0;
    let margin_top = 2200.0;
    let fx1 = content_min_x - margin_x;
    let fx2 = content_max_x + margin_x;
    let fy2 = content_max_y + margin_top;
    // Reserve dedicated bottom band for title block so it never overlaps any view/table.
    let fy1 = views_min_y - tb_h - 1400.0;

    // Double architectural border frame
    write_closed_rect(out, l_title, fx1 - 220.0, fy1 - 220.0, fx2 + 220.0, fy2 + 220.0);
    write_closed_rect(out, l_title, fx1, fy1, fx2, fy2);

    // Bottom-right Title Block (aligned under schedule column)
    let bx1 = tb_x;
    let bx2 = tb_x + tb_w;
    let by1 = fy1 + 400.0;
    let by2 = by1 + tb_h;
    write_closed_rect(out, l_title, bx1, by1, bx2, by2);

    let y_r1 = by2 - 1050.0;
    let y_r2 = y_r1 - 850.0;
    let y_r3 = y_r2 - 850.0;
    write_line(out, l_title, bx1, y_r1, bx2, y_r1);
    write_line(out, l_title, bx1, y_r2, bx2, y_r2);
    write_line(out, l_title, bx1, y_r3, bx2, y_r3);

    let project_title = manifest
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("HỒ SƠ BẢN VẼ THI CÔNG KIẾN TRÚC");
    write_text(
        out,
        l_title,
        (bx1 + bx2) * 0.5,
        (by2 + y_r1) * 0.5,
        340.0,
        project_title,
        "VN",
        1,
        2,
    );
    write_text(
        out,
        l_title,
        (bx1 + bx2) * 0.5,
        (y_r1 + y_r2) * 0.5,
        230.0,
        "MẶT BẰNG - MẶT ĐỨNG - MẶT CẮT - THỐNG KÊ",
        "VN",
        1,
        2,
    );

    let total_area_m2: f64 = manifest
        .floors
        .iter()
        .flat_map(|f| &f.rooms)
        .map(|r| ((r.bounds[2] - r.bounds[0]) * (r.bounds[3] - r.bounds[1])) / 1_000_000.0)
        .sum();
    let mid_x = bx1 + tb_w * 0.55;
    write_line(out, l_title, mid_x, y_r3, mid_x, y_r2);
    write_text(
        out,
        l_title,
        (bx1 + mid_x) * 0.5,
        (y_r2 + y_r3) * 0.5,
        200.0,
        "TCVN 5671 / ISO 128",
        "VN",
        1,
        2,
    );
    write_text(
        out,
        l_title,
        (mid_x + bx2) * 0.5,
        (y_r2 + y_r3) * 0.5,
        200.0,
        "ĐV: mm | TL: 1:100",
        "VN",
        1,
        2,
    );

    let split_code = bx1 + tb_w * 0.72;
    let split_rev = bx1 + tb_w * 0.87;
    write_line(out, l_title, split_code, by1, split_code, y_r3);
    write_line(out, l_title, split_rev, by1, split_rev, y_r3);
    let summary_txt = format!(
        "{} tầng | {:.1} m² | {} cửa đi, {} cửa sổ",
        manifest.floors.len(),
        total_area_m2,
        catalog.total_doors,
        catalog.total_windows
    );
    write_text(
        out,
        l_title,
        (bx1 + split_code) * 0.5,
        (y_r3 + by1) * 0.5,
        195.0,
        &summary_txt,
        "VN",
        1,
        2,
    );
    write_text(
        out,
        l_title,
        (split_code + split_rev) * 0.5,
        (y_r3 + by1) * 0.5,
        240.0,
        "KT-01",
        "VN",
        1,
        2,
    );
    write_text(
        out,
        l_title,
        (split_rev + bx2) * 0.5,
        (y_r3 + by1) * 0.5,
        220.0,
        "REV 01",
        "VN",
        1,
        2,
    );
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
        assert!(dxf.contains("DASHDOT\n"));
        assert!(dxf.contains("Phòng khách\n"));
        assert!(dxf.contains("Phòng bếp & ăn\n"));
        assert!(dxf.contains("Phòng ngủ 1\n"));
        assert!(dxf.contains("Phòng ngủ 2\n"));
        assert!(dxf.contains("8000\n"));
        assert!(dxf.contains("24000\n"));
        assert!(dxf.contains("EOF\n"));

        for expected in [
            "PLOT",
            "A-GRID",
            "A-ELEV",
            "A-SECT",
            "A-ANNO-SYMB",
            "A-SCHED",
            "A-TITLE",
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
        assert_eq!(res["cd_views"]["enabled"], json!(true));
        assert_eq!(res["cd_views"]["front_elevation"], json!(true));
        assert_eq!(res["cd_views"]["section_aa"], json!(true));
        assert!(res["cd_views"]["door_window_schedule_rows"].as_u64().unwrap() >= 4);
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

    #[test]
    fn emits_full_cd_views_elevations_section_schedules_and_keeps_qto_pure() {
        let manifest = sample_house_8x24();
        let (dxf_cd, layers_cd, _) = emit_floorplan_dxf_with_options(&manifest, true);
        let (dxf_bare, layers_bare, _) = emit_floorplan_dxf_with_options(&manifest, false);

        for expected in ["A-GRID", "A-ELEV", "A-SECT", "A-ANNO-SYMB", "A-SCHED", "A-TITLE"] {
            assert!(layers_cd.contains(&expected.to_string()), "missing CD layer {expected}");
            assert!(!layers_bare.contains(&expected.to_string()), "bare mode must omit {expected}");
        }
        for needle in [
            "DASHDOT\n",
            "MẶT ĐỨNG CHÍNH",
            "MẶT CẮT A-A",
            "BẢNG THỐNG KÊ CỬA ĐI & CỬA SỔ",
            "BẢNG THỐNG KÊ DIỆN TÍCH PHÒNG",
            "D1\n",
            "W1\n",
            "+3.300\n",
            "KT-01\n",
        ] {
            assert!(dxf_cd.contains(needle), "missing CD marker `{needle}` in DXF");
        }

        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(tmp.path().join("cd.dxf"), dxf_cd.as_bytes()).unwrap();
        std::fs::write(tmp.path().join("bare.dxf"), dxf_bare.as_bytes()).unwrap();

        let qto_cd: Value = serde_json::from_str(
            &crate::cad_qto::execute_dxf_qto_tool(
                Some(tmp.path()),
                &json!({ "path": "cd.dxf", "space": "model", "wall_height_mm": 3300 }),
            )
            .unwrap(),
        )
        .unwrap();
        let qto_bare: Value = serde_json::from_str(
            &crate::cad_qto::execute_dxf_qto_tool(
                Some(tmp.path()),
                &json!({ "path": "bare.dxf", "space": "model", "wall_height_mm": 3300 }),
            )
            .unwrap(),
        )
        .unwrap();

        let a_cd = &qto_cd["arch_qto"];
        let a_bare = &qto_bare["arch_qto"];
        assert_eq!(a_cd["totals"]["door_count_block"], json!(4));
        assert_eq!(a_cd["totals"]["window_count_block"], json!(5));
        assert_eq!(a_cd["totals"]["door_count_heuristic"], json!(0));
        assert_eq!(a_cd["totals"]["door_count_block"], a_bare["totals"]["door_count_block"]);
        assert_eq!(a_cd["totals"]["window_count_block"], a_bare["totals"]["window_count_block"]);
        assert_eq!(a_cd["totals"]["door_count_heuristic"], a_bare["totals"]["door_count_heuristic"]);
        assert_eq!(a_cd["totals"]["room_count"], a_bare["totals"]["room_count"]);
        assert_eq!(
            a_cd["totals"]["total_ceiling_area_m2"],
            a_bare["totals"]["total_ceiling_area_m2"]
        );
        assert_eq!(a_cd["walls"]["wall_length_m"], a_bare["walls"]["wall_length_m"]);
        assert_eq!(a_cd["totals"]["net_wall_area_m2"], a_bare["totals"]["net_wall_area_m2"]);
    }
}
