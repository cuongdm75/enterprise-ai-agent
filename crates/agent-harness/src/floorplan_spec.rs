//! Canonical parametric `FloorplanManifest` v1 shared between:
//! - Pillar #1: deterministic 2D DXF/DWG/SVG/PNG/PDF drafting (`floorplan_dxf.rs`)
//! - Pillar #4: deterministic 3D SolidCraft massing/model generation (`floorplan_solid.rs`)
//! - Pillar #2/#5: standardized layer/block contract & versioned design manifest.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const FLOORPLAN_SCHEMA_VERSION: u32 = 1;
pub const FLOORPLAN_UNITS: &str = "mm";
const MANIFEST_SCHEMA_HINT: &str = "\nExpected FloorplanManifest v1 schema: {\"schema_version\":1,\"units\":\"mm\",\"plot\":{\"width\":8000,\"length\":24000,\"setback_front\":4000,\"setback_back\":2000},\"walls\":{\"ext_mm\":220,\"int_mm\":110,\"slab_mm\":200},\"floors\":[{\"id\":\"F1\",\"level\":1,\"elevation_mm\":0,\"height_mm\":3300,\"offset_x_mm\":0,\"rooms\":[{\"id\":\"living\",\"name\":\"Phòng khách\",\"bounds\":[0,4000,8000,10000],\"openings\":[{\"kind\":\"door\",\"wall\":\"south\",\"offset_mm\":2800,\"width_mm\":1800,\"height_mm\":2200,\"sill_mm\":0}]}]}],\"stairs\":[{\"id\":\"main_stair\",\"type\":\"U\",\"side\":\"right\",\"bounds\":[5800,10000,8000,14000],\"aligned_floors\":[1,2],\"risers\":18,\"tread_mm\":280,\"riser_mm\":183}]}";

/// Canonical `FloorplanManifest` v1 (all linear dimensions in millimetres).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FloorplanManifest {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default = "default_units")]
    pub units: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub plot: PlotSpec,
    #[serde(default, alias = "wall")]
    pub walls: WallSpec,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub defaults_applied: Vec<String>,
    pub floors: Vec<FloorSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stairs: Vec<StairSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roof: Option<RoofSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cad_handles: Option<CadHandles>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub solid_ref: Option<SolidRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_edit_delta: Option<Value>,
}

fn default_schema_version() -> u32 {
    FLOORPLAN_SCHEMA_VERSION
}

fn default_units() -> String {
    FLOORPLAN_UNITS.to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlotSpec {
    pub width: f64,
    pub length: f64,
    #[serde(default)]
    pub setback_front: f64,
    #[serde(default)]
    pub setback_back: f64,
    #[serde(default)]
    pub setback_left: f64,
    #[serde(default)]
    pub setback_right: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WallSpec {
    #[serde(default = "default_ext_wall_mm")]
    pub ext_mm: f64,
    #[serde(default = "default_int_wall_mm")]
    pub int_mm: f64,
    #[serde(default = "default_slab_mm")]
    pub slab_mm: f64,
}

fn default_ext_wall_mm() -> f64 {
    200.0
}
fn default_int_wall_mm() -> f64 {
    100.0
}
fn default_slab_mm() -> f64 {
    200.0
}

impl Default for WallSpec {
    fn default() -> Self {
        Self {
            ext_mm: default_ext_wall_mm(),
            int_mm: default_int_wall_mm(),
            slab_mm: default_slab_mm(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FloorSpec {
    #[serde(default)]
    pub id: String,
    pub level: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub elevation_mm: f64,
    #[serde(default = "default_floor_height_mm")]
    pub height_mm: f64,
    #[serde(default)]
    pub offset_x_mm: f64,
    pub rooms: Vec<RoomSpec>,
}

fn default_floor_height_mm() -> f64 {
    3300.0
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RoomSpec {
    #[serde(default)]
    pub id: String,
    pub name: String,
    /// `[x1, y1, x2, y2]` in floor-local millimetres (`0 <= x1 < x2 <= plot.width`).
    #[serde(deserialize_with = "deserialize_bounds_rect")]
    pub bounds: [f64; 4],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default)]
    pub ceiling_hatch: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub openings: Vec<OpeningSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpeningSpec {
    /// `"door"` or `"window"`.
    #[serde(alias = "type")]
    pub kind: String,
    /// Host wall edge: `"south"` (y1), `"north"` (y2), `"west"` (x1), `"east"` (x2).
    #[serde(alias = "edge", alias = "side")]
    pub wall: String,
    /// Distance from lower X (for south/north) or lower Y (for west/east) end of the wall edge.
    pub offset_mm: f64,
    pub width_mm: f64,
    pub height_mm: f64,
    #[serde(default)]
    pub sill_mm: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swing: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StairSpec {
    #[serde(default)]
    pub id: String,
    /// `"U"`, `"L"`, or `"straight"`.
    #[serde(rename = "type", default = "default_stair_type")]
    pub stair_type: String,
    /// `"left"`, `"right"`, or `"center"`.
    #[serde(default = "default_stair_side")]
    pub side: String,
    /// `[x1, y1, x2, y2]` in floor-local millimetres (shared vertically across `aligned_floors`).
    #[serde(deserialize_with = "deserialize_bounds_rect")]
    pub bounds: [f64; 4],
    #[serde(default)]
    pub aligned_floors: Vec<u32>,
    #[serde(default = "default_risers")]
    pub risers: u32,
    #[serde(default = "default_tread_mm")]
    pub tread_mm: f64,
    #[serde(default = "default_riser_mm")]
    pub riser_mm: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
}

fn deserialize_bounds_rect<'de, D>(deserializer: D) -> std::result::Result<[f64; 4], D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Value::deserialize(deserializer)?;
    if let Some(arr) = val.as_array() {
        if arr.len() == 4 {
            let mut out = [0.0f64; 4];
            for (i, item) in arr.iter().enumerate() {
                out[i] = item.as_f64().ok_or_else(|| {
                    serde::de::Error::custom(format!("bounds[{i}] must be a finite number"))
                })?;
            }
            return Ok(out);
        }
        return Err(serde::de::Error::custom(
            "bounds array must have exactly 4 numbers [x1, y1, x2, y2]",
        ));
    }
    if let Some(obj) = val.as_object() {
        let num = |k: &str| obj.get(k).and_then(Value::as_f64);
        if let (Some(x1), Some(y1), Some(x2), Some(y2)) =
            (num("x1"), num("y1"), num("x2"), num("y2"))
        {
            return Ok([x1, y1, x2, y2]);
        }
        if let (Some(x), Some(y), Some(w), Some(h)) = (
            num("x"),
            num("y"),
            num("w").or_else(|| num("width")),
            num("h").or_else(|| num("height")),
        ) {
            return Ok([x, y, x + w, y + h]);
        }
    }
    Err(serde::de::Error::custom(
        "bounds must be [x1, y1, x2, y2], {\"x\",\"y\",\"w\",\"h\"}, or {\"x1\",\"y1\",\"x2\",\"y2\"}",
    ))
}

fn default_stair_type() -> String {
    "U".to_string()
}
fn default_stair_side() -> String {
    "right".to_string()
}
fn default_risers() -> u32 {
    18
}
fn default_tread_mm() -> f64 {
    280.0
}
fn default_riser_mm() -> f64 {
    183.3
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RoofSpec {
    /// `"flat"` or `"parapet"`.
    #[serde(default = "default_roof_style", alias = "kind")]
    pub style: String,
    #[serde(default = "default_roof_thickness_mm")]
    pub thickness_mm: f64,
    #[serde(default = "default_roof_overhang_mm")]
    pub overhang_mm: f64,
    #[serde(default = "default_roof_color")]
    pub color: String,
}

fn default_roof_style() -> String {
    "flat".to_string()
}
fn default_roof_thickness_mm() -> f64 {
    250.0
}
fn default_roof_overhang_mm() -> f64 {
    250.0
}
fn default_roof_color() -> String {
    "#6E4C3E".to_string()
}

impl Default for RoofSpec {
    fn default() -> Self {
        Self {
            style: default_roof_style(),
            thickness_mm: default_roof_thickness_mm(),
            overhang_mm: default_roof_overhang_mm(),
            color: default_roof_color(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct CadHandles {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_dxf: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_style: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimstyle: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exported_files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct SolidRef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sc_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exported_files: Vec<String>,
}

/// Summary returned by [`validate_manifest`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ValidationSummary {
    pub floor_count: usize,
    pub room_count: usize,
    pub stair_count: usize,
    pub door_count: usize,
    pub window_count: usize,
    pub total_room_area_m2: f64,
    pub warnings: Vec<String>,
}

/// Normalizes missing computed defaults in place:
/// - floor `offset_x_mm` so floors never overlap in 2D Model space (`level_idx * (plot.width + 4000)`).
/// - floor `elevation_mm` stacked cumulatively by `height_mm` when not provided for `level >= 2`.
/// - window default `sill_mm = 900.0` when `0.0`.
/// - stair `aligned_floors` defaulting to all floor levels when empty and `floors.len() >= 2`.
pub fn normalize_manifest(manifest: &mut FloorplanManifest) {
    if manifest.schema_version == 0 {
        manifest.schema_version = FLOORPLAN_SCHEMA_VERSION;
    }
    if manifest.units.trim().is_empty() {
        manifest.units = FLOORPLAN_UNITS.to_string();
    }

    manifest.floors.sort_by_key(|f| f.level);
    let stride = manifest.plot.width.max(1000.0) + 4000.0;
    let all_offsets_zero = manifest.floors.len() > 1
        && manifest.floors.iter().all(|f| f.offset_x_mm.abs() < 1e-6);
    let all_elev_zero = manifest.floors.len() > 1
        && manifest.floors.iter().all(|f| f.elevation_mm.abs() < 1e-6);

    let mut running_elev = 0.0;
    for (idx, floor) in manifest.floors.iter_mut().enumerate() {
        if floor.id.trim().is_empty() {
            floor.id = format!("F{}", floor.level);
        }
        if all_offsets_zero {
            floor.offset_x_mm = idx as f64 * stride;
        }
        if all_elev_zero {
            floor.elevation_mm = running_elev;
        }
        if floor.height_mm <= 0.0 {
            floor.height_mm = default_floor_height_mm();
        }
        running_elev += floor.height_mm;
        for (r_idx, room) in floor.rooms.iter_mut().enumerate() {
            if room.id.trim().is_empty() {
                room.id = format!("room_{}_{}", floor.level, r_idx + 1);
            }
            for op in &mut room.openings {
                let is_window = op.kind.eq_ignore_ascii_case("window");
                if is_window && op.sill_mm <= 0.0 {
                    op.sill_mm = 900.0;
                }
            }
        }
    }

    let floor_levels: Vec<u32> = manifest.floors.iter().map(|f| f.level).collect();
    for (s_idx, stair) in manifest.stairs.iter_mut().enumerate() {
        if stair.id.trim().is_empty() {
            stair.id = format!("stair_{}", s_idx + 1);
        }
        if stair.aligned_floors.is_empty() && floor_levels.len() >= 2 {
            stair.aligned_floors = floor_levels.clone();
        }
    }

    // Auto-infer StairSpec entries when rooms named "Cầu thang"/"stair" exist without a
    // matching top-level `stairs[]` entry (prevents empty stair boxes in 2D/3D output).
    let inferred = infer_missing_stairs_from_rooms(manifest);
    if !inferred.is_empty() {
        manifest.stairs.extend(inferred);
        if !manifest
            .defaults_applied
            .iter()
            .any(|d| d == "auto_inferred_stairs_from_room")
        {
            manifest
                .defaults_applied
                .push("auto_inferred_stairs_from_room".to_string());
        }
    }

    if manifest.roof.is_none() {
        manifest.roof = Some(RoofSpec::default());
        manifest
            .defaults_applied
            .push("roof=flat(250mm, overhang=250mm)".to_string());
    }
}

fn is_stair_room_name(room: &RoomSpec) -> bool {
    if room
        .kind
        .as_deref()
        .is_some_and(|k| k.eq_ignore_ascii_case("stair") || k.eq_ignore_ascii_case("stairwell"))
    {
        return true;
    }
    let lc = room.name.to_lowercase();
    lc.contains("cầu thang")
        || lc.contains("cau thang")
        || lc.contains("staircase")
        || lc.contains("stairwell")
        || lc.split(|c: char| !c.is_alphanumeric()).any(|w| w == "stair" || w == "stairs")
}

fn is_enclosed_room(room: &RoomSpec) -> bool {
    if room.kind.as_deref().is_some_and(|k| {
        matches!(
            k.trim().to_ascii_lowercase().as_str(),
            "wc" | "bedroom" | "storage" | "bathroom" | "closet" | "toilet"
        )
    }) {
        return true;
    }
    let lc = room.name.to_lowercase();
    lc.contains("wc")
        || lc.contains("toilet")
        || lc.contains("phòng ngủ")
        || lc.contains("phong ngu")
        || lc.contains("phòng tắm")
        || lc.contains("phong tam")
        || lc.contains("nhà vệ sinh")
        || lc.contains("nha ve sinh")
        || lc.contains("vệ sinh")
        || lc.contains("ve sinh")
        || lc.contains("kho")
        || lc.contains("bedroom")
        || lc.contains("storage")
}

fn check_stair_proportions(
    subject: &str,
    bounds: [f64; 4],
    eps: f64,
    errors: &mut Vec<String>,
) {
    let [x1, y1, x2, y2] = bounds;
    let stair_long = (x2 - x1).max(y2 - y1);
    let stair_short = (x2 - x1).min(y2 - y1);
    if stair_long > 5500.0 + eps {
        errors.push(format!(
            "{subject} is abnormally long ({stair_long:.0}mm > 5500mm); use a compact stair (typical U-stair 2200x3600..4200mm)"
        ));
    }
    if stair_short > 0.0 && (stair_long / stair_short) > 3.5 {
        errors.push(format!(
            "{subject} has extreme aspect ratio ({:.2} > 3.5) for bounds [{x1},{y1},{x2},{y2}]",
            stair_long / stair_short
        ));
    }
}

fn bounds_nearly_match(a: [f64; 4], b: [f64; 4], tol: f64) -> bool {
    (a[0] - b[0]).abs() <= tol
        && (a[1] - b[1]).abs() <= tol
        && (a[2] - b[2]).abs() <= tol
        && (a[3] - b[3]).abs() <= tol
}

fn infer_missing_stairs_from_rooms(manifest: &FloorplanManifest) -> Vec<StairSpec> {
    let mut groups: Vec<(String, [f64; 4], Vec<u32>, f64)> = Vec::new();
    for floor in &manifest.floors {
        for room in &floor.rooms {
            if !is_stair_room_name(room) {
                continue;
            }
            let [x1, y1, x2, y2] = room.bounds;
            if x2 <= x1 || y2 <= y1 {
                continue;
            }
            // Skip if an existing stair already covers this room on this floor.
            let already_covered = manifest.stairs.iter().any(|s| {
                let covers_floor =
                    s.aligned_floors.is_empty() || s.aligned_floors.contains(&floor.level);
                let ow = x2.min(s.bounds[2]) - x1.max(s.bounds[0]);
                let oh = y2.min(s.bounds[3]) - y1.max(s.bounds[1]);
                covers_floor && ow > 100.0 && oh > 100.0
            });
            if already_covered {
                continue;
            }
            if let Some(grp) = groups
                .iter_mut()
                .find(|(_, b, _, _)| bounds_nearly_match(*b, room.bounds, 300.0))
            {
                if !grp.2.contains(&floor.level) {
                    grp.2.push(floor.level);
                }
            } else {
                groups.push((
                    format!("auto_stair_{}", groups.len() + 1),
                    room.bounds,
                    vec![floor.level],
                    floor.height_mm,
                ));
            }
        }
    }

    let plot_w = manifest.plot.width.max(1.0);
    groups
        .into_iter()
        .map(|(id, bounds, mut levels, height_mm)| {
            levels.sort();
            let risers = ((height_mm.max(2200.0) / 183.0).round() as u32).clamp(12, 24);
            let riser_mm = ((height_mm.max(2200.0) / risers as f64) * 10.0).round() / 10.0;
            let cx = (bounds[0] + bounds[2]) * 0.5;
            let side = if cx < plot_w * 0.4 {
                "left"
            } else if cx > plot_w * 0.6 {
                "right"
            } else {
                "center"
            };
            StairSpec {
                id,
                stair_type: "U".to_string(),
                side: side.to_string(),
                bounds,
                aligned_floors: levels,
                risers,
                tread_mm: 280.0,
                riser_mm,
                direction: Some("up".to_string()),
            }
        })
        .collect()
}

/// Validates geometry, plot containment, room overlaps, wall openings, and vertical stair alignment.
pub fn validate_manifest(
    manifest: &FloorplanManifest,
) -> std::result::Result<ValidationSummary, Vec<String>> {
    const EPS: f64 = 0.5;
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    if manifest.schema_version != FLOORPLAN_SCHEMA_VERSION {
        errors.push(format!(
            "unsupported schema_version `{}` (expected {FLOORPLAN_SCHEMA_VERSION})",
            manifest.schema_version
        ));
    }
    if !manifest.units.eq_ignore_ascii_case(FLOORPLAN_UNITS) {
        errors.push(format!(
            "unsupported units `{}` (expected \"{FLOORPLAN_UNITS}\")",
            manifest.units
        ));
    }

    let pw = manifest.plot.width;
    let pl = manifest.plot.length;
    if !pw.is_finite() || !pl.is_finite() || pw <= 0.0 || pl <= 0.0 {
        errors.push(format!("invalid plot dimensions: width={pw}, length={pl}"));
    }
    if manifest.plot.setback_front < 0.0
        || manifest.plot.setback_back < 0.0
        || manifest.plot.setback_left < 0.0
        || manifest.plot.setback_right < 0.0
    {
        errors.push("plot setbacks must be >= 0".to_string());
    } else if manifest.plot.setback_front + manifest.plot.setback_back >= pl
        || manifest.plot.setback_left + manifest.plot.setback_right >= pw
    {
        errors.push("plot setbacks leave no buildable area".to_string());
    }

    if manifest.walls.ext_mm <= 0.0
        || manifest.walls.int_mm <= 0.0
        || manifest.walls.slab_mm <= 0.0
    {
        errors.push("wall and slab thicknesses must be > 0".to_string());
    }

    if manifest.floors.is_empty() {
        errors.push("manifest must contain at least one floor".to_string());
    }

    let mut seen_levels: BTreeSet<u32> = BTreeSet::new();
    let mut floor_map: BTreeMap<u32, &FloorSpec> = BTreeMap::new();
    let mut room_count = 0usize;
    let mut door_count = 0usize;
    let mut window_count = 0usize;
    let mut total_room_area_m2 = 0.0f64;

    for floor in &manifest.floors {
        if !seen_levels.insert(floor.level) {
            errors.push(format!("duplicate floor level `{}`", floor.level));
        }
        floor_map.insert(floor.level, floor);

        if floor.height_mm <= 0.0 || !floor.height_mm.is_finite() {
            errors.push(format!(
                "floor `{}` has invalid height_mm `{}`",
                floor.id, floor.height_mm
            ));
        } else if floor.height_mm < 2200.0 {
            warnings.push(format!(
                "floor `{}` height {}mm is unusually low (< 2200mm)",
                floor.id, floor.height_mm
            ));
        }

        if floor.rooms.is_empty() {
            warnings.push(format!("floor `{}` has no rooms", floor.id));
        }

        let mut seen_room_ids: BTreeSet<String> = BTreeSet::new();
        for (i, room) in floor.rooms.iter().enumerate() {
            room_count += 1;
            if !seen_room_ids.insert(room.id.clone()) {
                errors.push(format!(
                    "duplicate room id `{}` on floor `{}`",
                    room.id, floor.id
                ));
            }
            let [x1, y1, x2, y2] = room.bounds;
            if !x1.is_finite() || !y1.is_finite() || !x2.is_finite() || !y2.is_finite() {
                errors.push(format!("room `{}` has non-finite bounds", room.id));
                continue;
            }
            if x2 <= x1 || y2 <= y1 {
                errors.push(format!(
                    "room `{}` has invalid bounds [{x1},{y1},{x2},{y2}] (x2>x1 and y2>y1 required)",
                    room.id
                ));
                continue;
            }
            if x1 < -EPS || y1 < -EPS || x2 > pw + EPS || y2 > pl + EPS {
                errors.push(format!(
                    "room `{}` on floor `{}` exceeds plot bounds [0..{pw}, 0..{pl}]: [{x1},{y1},{x2},{y2}]",
                    room.id, floor.id
                ));
            }
            if is_stair_room_name(room) {
                check_stair_proportions(
                    &format!("stair room `{}` ({}) on floor `{}`", room.id, room.name, floor.id),
                    room.bounds,
                    EPS,
                    &mut errors,
                );
            }
            total_room_area_m2 += ((x2 - x1) * (y2 - y1)) / 1_000_000.0;

            // Overlap check against subsequent rooms (shared wall edges are allowed).
            for other in &floor.rooms[(i + 1)..] {
                let [ox1, oy1, ox2, oy2] = other.bounds;
                let ow = x2.min(ox2) - x1.max(ox1);
                let oh = y2.min(oy2) - y1.max(oy1);
                if ow > 1.0 && oh > 1.0 {
                    errors.push(format!(
                        "room `{}` overlaps room `{}` on floor `{}` by {ow:.0}x{oh:.0}mm",
                        room.id, other.id, floor.id
                    ));
                }
            }

            // Opening bounds checks.
            let rw = x2 - x1;
            let rh = y2 - y1;
            let mut room_door_count = 0usize;
            for op in &room.openings {
                let kind_lc = op.kind.trim().to_ascii_lowercase();
                match kind_lc.as_str() {
                    "door" => {
                        door_count += 1;
                        room_door_count += 1;
                    }
                    "window" => window_count += 1,
                    other => {
                        errors.push(format!(
                            "room `{}` has unsupported opening kind `{other}` (expected door|window)",
                            room.id
                        ));
                        continue;
                    }
                }
                let host_len = match op.wall.trim().to_ascii_lowercase().as_str() {
                    "south" | "north" => rw,
                    "west" | "east" => rh,
                    other => {
                        errors.push(format!(
                            "room `{}` opening has invalid wall `{other}` (expected south|north|west|east)",
                            room.id
                        ));
                        continue;
                    }
                };
                if op.width_mm <= 0.0 || op.height_mm <= 0.0 {
                    errors.push(format!(
                        "room `{}` {} has non-positive size {}x{}",
                        room.id, kind_lc, op.width_mm, op.height_mm
                    ));
                }
                if op.offset_mm < -EPS || op.offset_mm + op.width_mm > host_len + EPS {
                    errors.push(format!(
                        "room `{}` {} on `{}` wall (offset={}, width={}) exceeds wall length {host_len:.0}mm",
                        room.id, kind_lc, op.wall, op.offset_mm, op.width_mm
                    ));
                }
                if op.sill_mm < -EPS || op.sill_mm + op.height_mm > floor.height_mm + EPS {
                    errors.push(format!(
                        "room `{}` {} vertical span ({}..{}) exceeds floor `{}` height {}mm",
                        room.id,
                        kind_lc,
                        op.sill_mm,
                        op.sill_mm + op.height_mm,
                        floor.id,
                        floor.height_mm
                    ));
                }
            }
            if is_enclosed_room(room) && room_door_count == 0 {
                warnings.push(format!(
                    "enclosed room `{}` ({}) on floor `{}` has no `door` opening",
                    room.id, room.name, floor.id
                ));
            }
        }
    }

    // Validate stairs & vertical alignment across multi-story floors.
    for stair in &manifest.stairs {
        let [sx1, sy1, sx2, sy2] = stair.bounds;
        if sx2 <= sx1 || sy2 <= sy1 {
            errors.push(format!(
                "stair `{}` has invalid bounds [{sx1},{sy1},{sx2},{sy2}]",
                stair.id
            ));
            continue;
        }
        if sx1 < -EPS || sy1 < -EPS || sx2 > pw + EPS || sy2 > pl + EPS {
            errors.push(format!(
                "stair `{}` exceeds plot bounds [0..{pw}, 0..{pl}]: [{sx1},{sy1},{sx2},{sy2}]",
                stair.id
            ));
        }
        check_stair_proportions(&format!("stair `{}`", stair.id), stair.bounds, EPS, &mut errors);
        if stair.risers == 0 || stair.tread_mm <= 0.0 || stair.riser_mm <= 0.0 {
            errors.push(format!(
                "stair `{}` has invalid riser/tread parameters",
                stair.id
            ));
        }
        if manifest.floors.len() >= 2 && stair.aligned_floors.len() < 2 {
            errors.push(format!(
                "stair `{}` must span at least 2 aligned_floors in a multi-story house",
                stair.id
            ));
        }
        for &lvl in &stair.aligned_floors {
            if !floor_map.contains_key(&lvl) {
                errors.push(format!(
                    "stair `{}` references missing floor level `{lvl}`",
                    stair.id
                ));
            }
        }
        if manifest.floors.len() >= 2 {
            let distinct: BTreeSet<u32> = stair.aligned_floors.iter().copied().collect();
            if distinct.len() < 2 {
                errors.push(format!(
                    "stair `{}` aligned_floors must name at least 2 distinct levels",
                    stair.id
                ));
            }
        }
    }

    if errors.is_empty() {
        Ok(ValidationSummary {
            floor_count: manifest.floors.len(),
            room_count,
            stair_count: manifest.stairs.len(),
            door_count,
            window_count,
            total_room_area_m2,
            warnings,
        })
    } else {
        Err(errors)
    }
}

/// Resolves an output path safely inside `workspace` (when confined).
pub fn resolve_output_path(
    workspace: Option<&Path>,
    raw_path: &str,
) -> std::result::Result<PathBuf, String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err("output path must not be empty".to_string());
    }
    let candidate = Path::new(trimmed);
    let resolved = if let Some(ws) = workspace {
        let ws_canon = agent_storage::normalize_absolute_path(ws)
            .unwrap_or_else(|_| ws.to_path_buf());
        let joined = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            ws_canon.join(candidate)
        };
        let norm = agent_storage::normalize_absolute_path(&joined).unwrap_or(joined);
        if !norm.starts_with(&ws_canon) {
            return Err(format!(
                "sandbox violation: output path `{trimmed}` escapes workspace `{}`",
                ws_canon.display()
            ));
        }
        norm
    } else {
        agent_storage::normalize_absolute_path(candidate)
            .unwrap_or_else(|_| candidate.to_path_buf())
    };
    if let Some(parent) = resolved.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create output directory `{}`: {e}", parent.display()))?;
    }
    Ok(resolved)
}

/// Loads a [`FloorplanManifest`] from inline `manifest` JSON or `manifest_path` inside `workspace`.
pub fn load_manifest_from_args(
    workspace: Option<&Path>,
    args: &Value,
) -> std::result::Result<FloorplanManifest, String> {
    let mut manifest: FloorplanManifest = if let Some(val) = args.get("manifest") {
        if let Some(s) = val.as_str() {
            serde_json::from_str(s)
                .map_err(|e| format!("invalid `manifest` JSON string: {e}{MANIFEST_SCHEMA_HINT}"))?
        } else {
            serde_json::from_value(val.clone())
                .map_err(|e| format!("invalid `manifest` object: {e}{MANIFEST_SCHEMA_HINT}"))?
        }
    } else if let Some(raw_p) = args.get("manifest_path").and_then(Value::as_str) {
        let path = if let Some(ws) = workspace {
            let ws_canon = agent_storage::normalize_absolute_path(ws)
                .unwrap_or_else(|_| ws.to_path_buf());
            let cand = Path::new(raw_p.trim());
            let joined = if cand.is_absolute() {
                cand.to_path_buf()
            } else {
                ws_canon.join(cand)
            };
            let norm = agent_storage::normalize_absolute_path(&joined).unwrap_or(joined);
            if !norm.starts_with(&ws_canon) {
                return Err(format!(
                    "sandbox violation: manifest_path `{raw_p}` escapes workspace `{}`",
                    ws_canon.display()
                ));
            }
            norm
        } else {
            PathBuf::from(raw_p.trim())
        };
        let content = std::fs::read_to_string(&path)
            .map_err(|e| format!("failed to read manifest `{}`: {e}", path.display()))?;
        serde_json::from_str(&content).map_err(|e| {
            format!(
                "invalid JSON in `{}`: {e}{MANIFEST_SCHEMA_HINT}",
                path.display()
            )
        })?
    } else {
        return Err("missing `manifest` object or `manifest_path`".to_string());
    };
    normalize_manifest(&mut manifest);
    Ok(manifest)
}

/// Computes the union bounding box `[min_x, min_y, max_x, max_y]` of all rooms on a floor.
pub fn floor_envelope(floor: &FloorSpec) -> Option<[f64; 4]> {
    let mut iter = floor.rooms.iter();
    let first = iter.next()?.bounds;
    let mut min_x = first[0];
    let mut min_y = first[1];
    let mut max_x = first[2];
    let mut max_y = first[3];
    for r in iter {
        min_x = min_x.min(r.bounds[0]);
        min_y = min_y.min(r.bounds[1]);
        max_x = max_x.max(r.bounds[2]);
        max_y = max_y.max(r.bounds[3]);
    }
    Some([min_x, min_y, max_x, max_y])
}

/// Computes the union bounding box of built (non-courtyard) rooms on a floor, falling back
/// to [`floor_envelope`] when every room is a courtyard.
pub fn built_envelope(floor: &FloorSpec) -> Option<[f64; 4]> {
    let mut iter = floor.rooms.iter().filter(|r| {
        !r.kind
            .as_deref()
            .is_some_and(|k| k.eq_ignore_ascii_case("courtyard"))
    });
    let Some(first) = iter.next() else {
        return floor_envelope(floor);
    };
    let mut min_x = first.bounds[0];
    let mut min_y = first.bounds[1];
    let mut max_x = first.bounds[2];
    let mut max_y = first.bounds[3];
    for r in iter {
        min_x = min_x.min(r.bounds[0]);
        min_y = min_y.min(r.bounds[1]);
        max_x = max_x.max(r.bounds[2]);
        max_y = max_y.max(r.bounds[3]);
    }
    Some([min_x, min_y, max_x, max_y])
}

/// Standard architectural layer name for a floor level and category.
pub fn floor_layer(level: u32, category: &str) -> String {
    format!("T{level}-{category}")
}

/// Sample canonical 8×24m 2-story Vietnamese townhouse manifest used by tests.
#[cfg(test)]
pub fn sample_house_8x24() -> FloorplanManifest {
    let mut m = FloorplanManifest {
        schema_version: 1,
        units: "mm".to_string(),
        title: Some("Nhà 2 tầng 8x24m".to_string()),
        plot: PlotSpec {
            width: 8000.0,
            length: 24000.0,
            setback_front: 4000.0,
            setback_back: 2000.0,
            setback_left: 0.0,
            setback_right: 0.0,
        },
        walls: WallSpec::default(),
        defaults_applied: vec!["floor_height=3300mm".to_string()],
        floors: vec![
            FloorSpec {
                id: "F1".to_string(),
                level: 1,
                name: Some("Tầng 1".to_string()),
                elevation_mm: 0.0,
                height_mm: 3300.0,
                offset_x_mm: 0.0,
                rooms: vec![
                    RoomSpec {
                        id: "front_yard".to_string(),
                        name: "Sân trước".to_string(),
                        bounds: [0.0, 0.0, 8000.0, 4000.0],
                        kind: Some("courtyard".to_string()),
                        ceiling_hatch: true,
                        openings: vec![],
                    },
                    RoomSpec {
                        id: "living".to_string(),
                        name: "Phòng khách".to_string(),
                        bounds: [0.0, 4000.0, 8000.0, 10000.0],
                        kind: Some("living".to_string()),
                        ceiling_hatch: false,
                        openings: vec![
                            OpeningSpec {
                                kind: "door".to_string(),
                                wall: "south".to_string(),
                                offset_mm: 3100.0,
                                width_mm: 1800.0,
                                height_mm: 2400.0,
                                sill_mm: 0.0,
                                swing: Some("in_right".to_string()),
                            },
                            OpeningSpec {
                                kind: "window".to_string(),
                                wall: "east".to_string(),
                                offset_mm: 1800.0,
                                width_mm: 2000.0,
                                height_mm: 1500.0,
                                sill_mm: 900.0,
                                swing: None,
                            },
                        ],
                    },
                    RoomSpec {
                        id: "hall_t1".to_string(),
                        name: "Sảnh thang".to_string(),
                        bounds: [0.0, 10000.0, 8000.0, 14000.0],
                        kind: Some("hallway".to_string()),
                        ceiling_hatch: false,
                        openings: vec![],
                    },
                    RoomSpec {
                        id: "kitchen".to_string(),
                        name: "Phòng bếp & ăn".to_string(),
                        bounds: [0.0, 14000.0, 8000.0, 20000.0],
                        kind: Some("kitchen".to_string()),
                        ceiling_hatch: false,
                        openings: vec![OpeningSpec {
                            kind: "window".to_string(),
                            wall: "east".to_string(),
                            offset_mm: 2000.0,
                            width_mm: 1800.0,
                            height_mm: 1200.0,
                            sill_mm: 1000.0,
                            swing: None,
                        }],
                    },
                    RoomSpec {
                        id: "wc_t1".to_string(),
                        name: "WC".to_string(),
                        bounds: [0.0, 20000.0, 3000.0, 22000.0],
                        kind: Some("wc".to_string()),
                        ceiling_hatch: true,
                        openings: vec![OpeningSpec {
                            kind: "door".to_string(),
                            wall: "south".to_string(),
                            offset_mm: 1000.0,
                            width_mm: 800.0,
                            height_mm: 2100.0,
                            sill_mm: 0.0,
                            swing: Some("in_left".to_string()),
                        }],
                    },
                    RoomSpec {
                        id: "back_yard".to_string(),
                        name: "Sân sau".to_string(),
                        bounds: [0.0, 22000.0, 8000.0, 24000.0],
                        kind: Some("courtyard".to_string()),
                        ceiling_hatch: true,
                        openings: vec![],
                    },
                ],
            },
            FloorSpec {
                id: "F2".to_string(),
                level: 2,
                name: Some("Tầng 2".to_string()),
                elevation_mm: 3300.0,
                height_mm: 3300.0,
                offset_x_mm: 12000.0,
                rooms: vec![
                    RoomSpec {
                        id: "bed1".to_string(),
                        name: "Phòng ngủ 1".to_string(),
                        bounds: [0.0, 4000.0, 8000.0, 10000.0],
                        kind: Some("bedroom".to_string()),
                        ceiling_hatch: false,
                        openings: vec![
                            OpeningSpec {
                                kind: "window".to_string(),
                                wall: "south".to_string(),
                                offset_mm: 1200.0,
                                width_mm: 1800.0,
                                height_mm: 1500.0,
                                sill_mm: 900.0,
                                swing: None,
                            },
                            OpeningSpec {
                                kind: "window".to_string(),
                                wall: "south".to_string(),
                                offset_mm: 5000.0,
                                width_mm: 1800.0,
                                height_mm: 1500.0,
                                sill_mm: 900.0,
                                swing: None,
                            },
                            OpeningSpec {
                                kind: "door".to_string(),
                                wall: "north".to_string(),
                                offset_mm: 2400.0,
                                width_mm: 900.0,
                                height_mm: 2100.0,
                                sill_mm: 0.0,
                                swing: Some("in_left".to_string()),
                            },
                        ],
                    },
                    RoomSpec {
                        id: "hall_t2".to_string(),
                        name: "Hành lang thang".to_string(),
                        bounds: [0.0, 10000.0, 8000.0, 14000.0],
                        kind: Some("hallway".to_string()),
                        ceiling_hatch: false,
                        openings: vec![],
                    },
                    RoomSpec {
                        id: "bed2".to_string(),
                        name: "Phòng ngủ 2".to_string(),
                        bounds: [0.0, 14000.0, 8000.0, 20000.0],
                        kind: Some("bedroom".to_string()),
                        ceiling_hatch: false,
                        openings: vec![
                            OpeningSpec {
                                kind: "door".to_string(),
                                wall: "south".to_string(),
                                offset_mm: 2400.0,
                                width_mm: 900.0,
                                height_mm: 2100.0,
                                sill_mm: 0.0,
                                swing: Some("in_right".to_string()),
                            },
                            OpeningSpec {
                                kind: "window".to_string(),
                                wall: "east".to_string(),
                                offset_mm: 2000.0,
                                width_mm: 1800.0,
                                height_mm: 1500.0,
                                sill_mm: 900.0,
                                swing: None,
                            },
                        ],
                    },
                ],
            },
        ],
        stairs: vec![StairSpec {
            id: "main_stair".to_string(),
            stair_type: "U".to_string(),
            side: "right".to_string(),
            bounds: [5600.0, 10200.0, 7800.0, 13800.0],
            aligned_floors: vec![1, 2],
            risers: 18,
            tread_mm: 280.0,
            riser_mm: 183.3,
            direction: Some("up".to_string()),
        }],
        roof: Some(RoofSpec::default()),
        cad_handles: None,
        solid_ref: None,
        last_edit_delta: None,
    };
    normalize_manifest(&mut m);
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_8x24_two_story_manifest_passes_validation() {
        let m = sample_house_8x24();
        let summary = validate_manifest(&m).expect("valid 8x24 manifest should pass");
        assert_eq!(summary.floor_count, 2);
        assert_eq!(summary.room_count, 9);
        assert_eq!(summary.stair_count, 1);
        assert_eq!(summary.door_count, 4);
        assert_eq!(summary.window_count, 5);
        assert!(summary.total_room_area_m2 > 200.0);
    }

    #[test]
    fn rejects_overlap_out_of_bounds_bad_opening_and_misaligned_stair() {
        let mut m = sample_house_8x24();
        // Overlap living with hall_t1 by 500mm
        m.floors[0].rooms[1].bounds[3] = 10500.0;
        // Push bedroom 2 outside plot width
        m.floors[1].rooms[2].bounds[2] = 9000.0;
        // Opening exceeding host wall length
        m.floors[0].rooms[1].openings[0].offset_mm = 7000.0;
        // Stair referencing only 1 floor in a 2-story house
        m.stairs[0].aligned_floors = vec![1];

        let errs = validate_manifest(&m).expect_err("invalid manifest must fail");
        assert!(errs.iter().any(|e| e.contains("overlaps")), "{errs:?}");
        assert!(errs.iter().any(|e| e.contains("exceeds plot bounds")), "{errs:?}");
        assert!(errs.iter().any(|e| e.contains("exceeds wall length")), "{errs:?}");
        assert!(errs.iter().any(|e| e.contains("at least 2 aligned_floors")), "{errs:?}");
    }

    #[test]
    fn auto_infers_aligned_stair_from_rooms_when_stairs_empty() {
        let mut m = sample_house_8x24();
        m.stairs.clear();
        m.floors[0].rooms.retain(|r| r.id != "hall_t1");
        m.floors[0].rooms.push(RoomSpec {
            id: "stair_f1".to_string(),
            name: "Cầu thang".to_string(),
            bounds: [5800.0, 10000.0, 8000.0, 14000.0],
            kind: None,
            ceiling_hatch: false,
            openings: vec![],
        });
        m.floors[1].rooms.retain(|r| r.id != "hall_t2");
        m.floors[1].rooms.push(RoomSpec {
            id: "stair_f2".to_string(),
            name: "Cầu thang".to_string(),
            bounds: [5800.0, 10000.0, 8000.0, 14000.0],
            kind: None,
            ceiling_hatch: false,
            openings: vec![],
        });

        normalize_manifest(&mut m);
        assert_eq!(m.stairs.len(), 1);
        assert_eq!(m.stairs[0].stair_type, "U");
        assert_eq!(m.stairs[0].side, "right");
        assert_eq!(m.stairs[0].aligned_floors, vec![1, 2]);
        assert_eq!(m.stairs[0].risers, 18);
        assert!(
            m.defaults_applied
                .iter()
                .any(|d| d == "auto_inferred_stairs_from_room")
        );
        validate_manifest(&m).expect("auto-inferred stair manifest should pass validation");
    }

    #[test]
    fn rejects_stretched_stair_length_and_aspect_ratio() {
        let mut m_long = sample_house_8x24();
        // 2200 x 6000 -> long edge > 5500mm (aspect ratio 2.73 <= 3.5)
        m_long.stairs[0].bounds = [5600.0, 10000.0, 7800.0, 16000.0];
        let errs_long = validate_manifest(&m_long).expect_err("stair > 5500mm must fail");
        assert!(
            errs_long.iter().any(|e| e.contains("abnormally long")),
            "{errs_long:?}"
        );
        assert!(
            !errs_long.iter().any(|e| e.contains("aspect ratio")),
            "{errs_long:?}"
        );

        let mut m_ratio = sample_house_8x24();
        // 1000 x 4000 -> long edge 4000mm <= 5500mm, aspect ratio 4.0 > 3.5
        m_ratio.stairs[0].bounds = [6500.0, 10000.0, 7500.0, 14000.0];
        let errs_ratio = validate_manifest(&m_ratio).expect_err("stair ratio > 3.5 must fail");
        assert!(
            errs_ratio.iter().any(|e| e.contains("aspect ratio")),
            "{errs_ratio:?}"
        );
        assert!(
            !errs_ratio.iter().any(|e| e.contains("abnormally long")),
            "{errs_ratio:?}"
        );
    }

    #[test]
    fn warns_when_enclosed_rooms_lack_door_openings() {
        let mut m = sample_house_8x24();
        // Remove door from WC on F1 (matched by kind="wc" & name="WC")
        m.floors[0]
            .rooms
            .iter_mut()
            .find(|r| r.id == "wc_t1")
            .unwrap()
            .openings
            .clear();
        // Remove door from bedroom 2 on F2 (keep only window)
        m.floors[1]
            .rooms
            .iter_mut()
            .find(|r| r.id == "bed2")
            .unwrap()
            .openings
            .retain(|op| !op.kind.eq_ignore_ascii_case("door"));
        // Add a storage room matched by Vietnamese name ("Kho") without a kind or door
        m.floors[0].rooms.push(RoomSpec {
            id: "kho_t1".to_string(),
            name: "Kho đồ".to_string(),
            bounds: [3000.0, 20000.0, 5000.0, 22000.0],
            kind: None,
            ceiling_hatch: false,
            openings: vec![],
        });
        // Add Vietnamese/English wet-room variants without kind or door
        m.floors[0].rooms.push(RoomSpec {
            id: "nvs_t1".to_string(),
            name: "Nhà vệ sinh chung".to_string(),
            bounds: [5000.0, 20000.0, 6000.0, 22000.0],
            kind: None,
            ceiling_hatch: true,
            openings: vec![],
        });
        m.floors[0].rooms.push(RoomSpec {
            id: "tam_t1".to_string(),
            name: "Phòng tắm".to_string(),
            bounds: [6000.0, 20000.0, 7000.0, 22000.0],
            kind: None,
            ceiling_hatch: true,
            openings: vec![],
        });
        m.floors[0].rooms.push(RoomSpec {
            id: "phong_tam_ascii".to_string(),
            name: "Phong tam phu".to_string(),
            bounds: [7000.0, 20000.0, 8000.0, 22000.0],
            kind: None,
            ceiling_hatch: true,
            openings: vec![],
        });
        m.floors[1].rooms.push(RoomSpec {
            id: "toilet_f2".to_string(),
            name: "Guest room bath".to_string(),
            bounds: [3000.0, 20000.0, 5000.0, 22000.0],
            kind: Some("toilet".to_string()),
            ceiling_hatch: true,
            openings: vec![],
        });
        m.floors[1].rooms.push(RoomSpec {
            id: "toilet_by_name".to_string(),
            name: "Toilet khách".to_string(),
            bounds: [5000.0, 20000.0, 7000.0, 22000.0],
            kind: None,
            ceiling_hatch: true,
            openings: vec![],
        });

        let summary = validate_manifest(&m).expect("missing door should warn, not error");
        for id in [
            "wc_t1",
            "bed2",
            "kho_t1",
            "nvs_t1",
            "tam_t1",
            "phong_tam_ascii",
            "toilet_f2",
            "toilet_by_name",
        ] {
            assert!(
                summary.warnings.iter().any(|w| w.contains(id)),
                "missing warning for {id}: {:?}",
                summary.warnings
            );
        }
    }

    #[test]
    fn rejects_stretched_stair_room_even_when_separate_stairs_entry_is_compact() {
        // Long stair room (> 5500mm) alongside a valid compact stairs[] entry
        let mut m_long = sample_house_8x24();
        m_long.floors[0].rooms.retain(|r| r.id != "hall_t1");
        m_long.floors[0].rooms.push(RoomSpec {
            id: "stair_room_long".to_string(),
            name: "Cầu thang".to_string(),
            bounds: [5600.0, 10000.0, 8000.0, 16000.0], // 2400 x 6000 (ratio 2.5)
            kind: None,
            ceiling_hatch: false,
            openings: vec![],
        });
        // Adjust kitchen so there is no overlap
        m_long.floors[0].rooms.iter_mut().find(|r| r.id == "kitchen").unwrap().bounds[1] = 16000.0;
        let errs_long = validate_manifest(&m_long)
            .expect_err("stretched stair room > 5500mm must fail even if stairs[] is compact");
        assert!(
            errs_long
                .iter()
                .any(|e| e.contains("stair room `stair_room_long`") && e.contains("abnormally long")),
            "{errs_long:?}"
        );

        // Extreme aspect-ratio stair room (> 3.5) alongside a valid compact stairs[] entry
        let mut m_ratio = sample_house_8x24();
        m_ratio.floors[1].rooms.retain(|r| r.id != "hall_t2");
        m_ratio.floors[1].rooms.push(RoomSpec {
            id: "stair_room_thin".to_string(),
            name: "Stairwell".to_string(),
            bounds: [6800.0, 10000.0, 7800.0, 14000.0], // 1000 x 4000 (ratio 4.0)
            kind: Some("stairwell".to_string()),
            ceiling_hatch: false,
            openings: vec![],
        });
        let errs_ratio = validate_manifest(&m_ratio)
            .expect_err("stair room ratio > 3.5 must fail even if stairs[] is compact");
        assert!(
            errs_ratio
                .iter()
                .any(|e| e.contains("stair room `stair_room_thin`") && e.contains("aspect ratio")),
            "{errs_ratio:?}"
        );
    }

    #[test]
    fn accepts_common_manifest_aliases_and_appends_schema_hint_on_error() {
        let aliased = serde_json::json!({
            "manifest": {
                "schema_version": 1,
                "units": "mm",
                "plot": { "width": 8000, "length": 24000, "setback_front": 4000, "setback_back": 2000 },
                "wall": { "ext_mm": 220, "int_mm": 110, "slab_mm": 200 },
                "floors": [
                    {
                        "level": 1,
                        "rooms": [
                            {
                                "name": "Phòng khách",
                                "bounds": { "x": 0, "y": 4000, "w": 8000, "h": 6000 },
                                "openings": [
                                    { "type": "door", "edge": "south", "offset_mm": 3000, "width_mm": 1800, "height_mm": 2200 }
                                ]
                            },
                            {
                                "name": "WC",
                                "bounds": { "x1": 0, "y1": 10000, "x2": 3000, "y2": 12000 },
                                "openings": [
                                    { "type": "door", "side": "south", "offset_mm": 800, "width_mm": 800, "height_mm": 2100 }
                                ]
                            }
                        ]
                    },
                    {
                        "level": 2,
                        "rooms": [
                            {
                                "name": "Phòng ngủ 1",
                                "bounds": { "x": 0, "y": 4000, "width": 8000, "height": 6000 },
                                "openings": [
                                    { "type": "door", "edge": "north", "offset_mm": 2000, "width_mm": 900, "height_mm": 2100 }
                                ]
                            }
                        ]
                    }
                ],
                "stairs": [
                    {
                        "type": "U",
                        "side": "right",
                        "bounds": { "x": 5800, "y": 10000, "w": 2200, "h": 3800 },
                        "aligned_floors": [1, 2],
                        "risers": 18,
                        "tread_mm": 280,
                        "riser_mm": 183.3
                    }
                ]
            }
        });

        let m = load_manifest_from_args(None, &aliased).expect("aliased manifest should load");
        assert_eq!(m.walls.ext_mm, 220.0);
        assert_eq!(m.floors[0].id, "F1");
        assert_eq!(m.floors[0].rooms[0].id, "room_1_1");
        assert_eq!(m.floors[0].rooms[0].bounds, [0.0, 4000.0, 8000.0, 10000.0]);
        assert_eq!(m.floors[0].rooms[0].openings[0].kind, "door");
        assert_eq!(m.floors[0].rooms[0].openings[0].wall, "south");
        assert_eq!(m.floors[0].rooms[1].openings[0].wall, "south");
        assert_eq!(m.floors[1].rooms[0].bounds, [0.0, 4000.0, 8000.0, 10000.0]);
        assert_eq!(m.stairs[0].id, "stair_1");
        assert_eq!(m.stairs[0].bounds, [5800.0, 10000.0, 8000.0, 13800.0]);
        validate_manifest(&m).expect("normalized aliased manifest should pass validation");

        let invalid = serde_json::json!({
            "manifest": { "schema_version": 1, "units": "mm" }
        });
        let err = load_manifest_from_args(None, &invalid).expect_err("invalid manifest must fail");
        assert!(
            err.contains("Expected FloorplanManifest v1 schema:"),
            "missing schema hint in error: {err}"
        );
    }
}
