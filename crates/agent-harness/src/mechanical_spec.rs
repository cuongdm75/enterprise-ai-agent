//! Canonical `MechanicalSpec` v1 schema, alias-tolerant deserialization, strict
//! engineering validation, and sample builders shared by `mechanical_dxf.rs`
//! (ISO 128 2D drafting) and `mechanical_solid.rs` (SolidCraft 3D modeling).

use std::f64::consts::PI;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

fn default_schema_version() -> u32 {
    1
}

fn default_units() -> String {
    "mm".to_string()
}

fn default_material() -> String {
    "SUS304".to_string()
}

fn default_tolerance() -> String {
    "ISO 2768-mK".to_string()
}

fn default_surface_finish() -> String {
    "Ra 3.2".to_string()
}

fn default_projection() -> String {
    "first_angle".to_string()
}

fn default_sheet() -> String {
    "A3".to_string()
}

fn default_bracket_type() -> String {
    "L".to_string()
}

fn default_pressure_angle() -> f64 {
    20.0
}

/// Shared canonical mechanical part specification (`schema_version = 1`, `units = "mm"`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MechanicalSpec {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default = "default_units")]
    pub units: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, alias = "dwg_no", alias = "part_no")]
    pub drawing_no: String,
    #[serde(alias = "type", alias = "kind")]
    pub part_type: String,
    #[serde(default = "default_material", alias = "mat")]
    pub material: String,
    #[serde(default = "default_tolerance", alias = "tolerance", alias = "tol")]
    pub general_tolerance: String,
    #[serde(
        default = "default_surface_finish",
        alias = "finish",
        alias = "roughness"
    )]
    pub surface_finish: String,
    #[serde(default = "default_projection", alias = "projection_angle")]
    pub projection: String,
    #[serde(default = "default_sheet", alias = "sheet_size")]
    pub sheet: String,
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub notes: Vec<String>,
    #[serde(default)]
    pub flange: Option<FlangeSpec>,
    #[serde(default)]
    pub shaft: Option<ShaftSpec>,
    #[serde(default)]
    pub bracket: Option<BracketSpec>,
    #[serde(default)]
    pub plate: Option<PlateSpec>,
    #[serde(default)]
    pub gear: Option<GearSpec>,
    #[serde(default)]
    pub custom: Option<CustomPartSpec>,
}

impl MechanicalSpec {
    /// Returns normalized lowercase part type string.
    pub fn normalized_part_type(&self) -> String {
        self.part_type.trim().to_ascii_lowercase()
    }

    /// Returns `true` when projection is ISO First-Angle (default/TCVN).
    pub fn is_first_angle(&self) -> bool {
        !matches!(
            self.projection.trim().to_ascii_lowercase().as_str(),
            "third_angle" | "third" | "asme" | "us"
        )
    }

    /// Returns display title, falling back to a readable part label.
    pub fn effective_title(&self) -> String {
        let t = self.title.trim();
        if !t.is_empty() {
            t.to_string()
        } else {
            format!("CHI TIẾT {}", self.normalized_part_type().to_ascii_uppercase())
        }
    }

    /// Returns display drawing number.
    pub fn effective_drawing_no(&self) -> String {
        let d = self.drawing_no.trim();
        if !d.is_empty() {
            d.to_string()
        } else {
            match self.normalized_part_type().as_str() {
                "flange" => "ME-FLG-001".to_string(),
                "shaft" => "ME-SHF-001".to_string(),
                "bracket" => "ME-BRK-001".to_string(),
                "plate" => "ME-PLT-001".to_string(),
                "gear" => "ME-GR-001".to_string(),
                _ => "ME-CST-001".to_string(),
            }
        }
    }
}

/// Pipe/vessel flange geometry (all dimensions in mm).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlangeSpec {
    #[serde(alias = "od", alias = "outer_diameter", alias = "outer_d", alias = "D")]
    pub od_mm: f64,
    #[serde(
        alias = "id_mm",
        alias = "id",
        alias = "bore",
        alias = "inner_diameter",
        alias = "d"
    )]
    pub bore_mm: f64,
    #[serde(alias = "thickness", alias = "t", alias = "flange_thickness")]
    pub thickness_mm: f64,
    #[serde(
        alias = "pcd",
        alias = "bolt_circle",
        alias = "bolt_circle_d",
        alias = "pitch_circle_diameter"
    )]
    pub pcd_mm: f64,
    #[serde(alias = "holes", alias = "n_bolts", alias = "hole_count", alias = "bolts")]
    pub bolt_count: u32,
    #[serde(
        alias = "bolt_hole_diameter",
        alias = "bolt_d",
        alias = "hole_dia_mm",
        alias = "hole_d",
        alias = "bolt_hole_dia"
    )]
    pub bolt_dia_mm: f64,
    #[serde(default, alias = "hub_d", alias = "hub_diameter", alias = "boss_d")]
    pub hub_d_mm: Option<f64>,
    #[serde(default, alias = "hub_h", alias = "hub_height", alias = "boss_h")]
    pub hub_h_mm: Option<f64>,
    #[serde(
        default,
        alias = "raised_face_d",
        alias = "rf_d",
        alias = "rf_diameter"
    )]
    pub raised_face_d_mm: Option<f64>,
    #[serde(
        default,
        alias = "raised_face_h",
        alias = "rf_h",
        alias = "rf_height"
    )]
    pub raised_face_h_mm: Option<f64>,
    #[serde(default, alias = "chamfer", alias = "edge_chamfer")]
    pub chamfer_mm: Option<f64>,
    #[serde(default, alias = "start_angle_deg", alias = "bolt_offset_deg")]
    pub bolt_angle_offset_deg: f64,
}

impl FlangeSpec {
    /// Returns effective raised-face height (`0.0` when omitted or disabled).
    pub fn eff_rf_h(&self) -> f64 {
        match (self.raised_face_d_mm, self.raised_face_h_mm) {
            (Some(d), Some(h)) if d > self.bore_mm && h > 0.0 => h,
            _ => 0.0,
        }
    }

    /// Returns effective raised-face diameter when active.
    pub fn eff_rf_d(&self) -> Option<f64> {
        if self.eff_rf_h() > 0.0 {
            self.raised_face_d_mm
        } else {
            None
        }
    }

    /// Returns effective hub height (`0.0` when omitted or disabled).
    pub fn eff_hub_h(&self) -> f64 {
        match (self.hub_d_mm, self.hub_h_mm) {
            (Some(d), Some(h)) if d > self.bore_mm && h > 0.0 => h,
            _ => 0.0,
        }
    }

    /// Returns effective hub diameter when active.
    pub fn eff_hub_d(&self) -> Option<f64> {
        if self.eff_hub_h() > 0.0 {
            self.hub_d_mm
        } else {
            None
        }
    }
}

/// One cylindrical step on a stepped shaft.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShaftSegment {
    #[serde(alias = "length", alias = "l", alias = "len")]
    pub length_mm: f64,
    #[serde(alias = "diameter", alias = "d", alias = "dia")]
    pub diameter_mm: f64,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default, alias = "thread")]
    pub threaded: bool,
    #[serde(default, alias = "pitch", alias = "pitch_mm")]
    pub thread_pitch_mm: Option<f64>,
    #[serde(default)]
    pub chamfer_left_mm: Option<f64>,
    #[serde(default)]
    pub chamfer_right_mm: Option<f64>,
}

/// Parallel keyway cut into a shaft segment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeywaySpec {
    #[serde(default, alias = "segment", alias = "step_index")]
    pub segment_index: usize,
    #[serde(alias = "width", alias = "b", alias = "w")]
    pub width_mm: f64,
    #[serde(alias = "depth", alias = "t1", alias = "h")]
    pub depth_mm: f64,
    #[serde(alias = "length", alias = "l", alias = "len")]
    pub length_mm: f64,
    #[serde(default, alias = "offset", alias = "start_mm")]
    pub offset_mm: Option<f64>,
}

/// Stepped shaft geometry (oriented along +X axis).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShaftSpec {
    #[serde(alias = "steps")]
    pub segments: Vec<ShaftSegment>,
    #[serde(default)]
    pub keyway: Option<KeywaySpec>,
    #[serde(default)]
    pub keyways: Vec<KeywaySpec>,
    #[serde(default, alias = "chamfer", alias = "default_chamfer_mm")]
    pub chamfer_mm: Option<f64>,
}

impl ShaftSpec {
    /// Returns all keyways combining the singular `keyway` field and `keyways` list.
    pub fn all_keyways(&self) -> Vec<&KeywaySpec> {
        let mut out = Vec::with_capacity(self.keyways.len() + usize::from(self.keyway.is_some()));
        if let Some(kw) = &self.keyway {
            out.push(kw);
        }
        for kw in &self.keyways {
            out.push(kw);
        }
        out
    }

    /// Returns total axial length in mm.
    pub fn total_length_mm(&self) -> f64 {
        self.segments.iter().map(|s| s.length_mm.max(0.0)).sum()
    }

    /// Returns maximum step diameter in mm.
    pub fn max_diameter_mm(&self) -> f64 {
        self.segments
            .iter()
            .map(|s| s.diameter_mm.max(0.0))
            .fold(0.0_f64, f64::max)
    }
}

/// Through-hole feature in local part face coordinates (mm).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HoleFeature {
    #[serde(alias = "x", alias = "cx")]
    pub x_mm: f64,
    #[serde(alias = "y", alias = "cy")]
    pub y_mm: f64,
    #[serde(alias = "diameter", alias = "d", alias = "dia", alias = "hole_d")]
    pub diameter_mm: f64,
    #[serde(default)]
    pub face: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
}

/// Rounded stadium slot feature in local face coordinates (mm).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlotFeature {
    #[serde(alias = "x", alias = "cx")]
    pub x_mm: f64,
    #[serde(alias = "y", alias = "cy")]
    pub y_mm: f64,
    #[serde(alias = "length", alias = "l")]
    pub length_mm: f64,
    #[serde(alias = "width", alias = "w")]
    pub width_mm: f64,
    #[serde(default, alias = "angle")]
    pub angle_deg: f64,
}

/// L- or U-shaped structural bracket specification (mm).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BracketSpec {
    #[serde(
        default = "default_bracket_type",
        alias = "kind",
        alias = "style",
        alias = "shape"
    )]
    pub bracket_type: String,
    #[serde(alias = "width", alias = "w", alias = "depth_mm")]
    pub width_mm: f64,
    #[serde(alias = "base_length", alias = "length", alias = "l", alias = "length_mm")]
    pub base_length_mm: f64,
    #[serde(alias = "height", alias = "h", alias = "wall_height", alias = "height_mm")]
    pub wall_height_mm: f64,
    #[serde(alias = "thickness", alias = "t", alias = "wall_thickness")]
    pub thickness_mm: f64,
    #[serde(default, alias = "rib", alias = "has_gusset")]
    pub gusset: bool,
    #[serde(default, alias = "rib_thickness", alias = "gusset_t")]
    pub gusset_thickness_mm: Option<f64>,
    #[serde(default, alias = "fillet", alias = "r", alias = "bend_radius_mm")]
    pub fillet_mm: Option<f64>,
    #[serde(default, alias = "holes")]
    pub base_holes: Vec<HoleFeature>,
    #[serde(default, alias = "side_holes")]
    pub wall_holes: Vec<HoleFeature>,
}

impl BracketSpec {
    /// Returns `true` when bracket shape is a U-channel bracket.
    pub fn is_u_bracket(&self) -> bool {
        self.bracket_type.trim().eq_ignore_ascii_case("u")
    }

    /// Returns effective gusset thickness when enabled.
    pub fn eff_gusset_t(&self) -> f64 {
        if self.gusset {
            self.gusset_thickness_mm
                .unwrap_or((self.thickness_mm * 0.8).max(4.0))
                .min((self.width_mm * 0.5).max(1.0))
        } else {
            0.0
        }
    }
}

/// Flat machined plate with optional corner radii, holes, and slots (mm).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlateSpec {
    #[serde(alias = "length", alias = "l", alias = "width_x")]
    pub length_mm: f64,
    #[serde(alias = "width", alias = "w", alias = "height_y")]
    pub width_mm: f64,
    #[serde(alias = "thickness", alias = "t")]
    pub thickness_mm: f64,
    #[serde(default, alias = "corner_r", alias = "fillet_mm")]
    pub corner_radius_mm: Option<f64>,
    #[serde(default)]
    pub holes: Vec<HoleFeature>,
    #[serde(default)]
    pub slots: Vec<SlotFeature>,
    #[serde(default, alias = "chamfer")]
    pub chamfer_mm: Option<f64>,
}

/// ISO 2203 spur gear specification (module & linear dims in mm).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GearSpec {
    #[serde(alias = "module", alias = "m")]
    pub module_mm: f64,
    #[serde(alias = "z", alias = "tooth_count", alias = "num_teeth")]
    pub teeth: u32,
    #[serde(
        alias = "face_width",
        alias = "width",
        alias = "b",
        alias = "thickness_mm"
    )]
    pub face_width_mm: f64,
    #[serde(alias = "bore", alias = "id_mm", alias = "id", alias = "d")]
    pub bore_mm: f64,
    #[serde(
        default = "default_pressure_angle",
        alias = "pressure_angle",
        alias = "alpha"
    )]
    pub pressure_angle_deg: f64,
    #[serde(default, alias = "hub_d", alias = "hub_diameter")]
    pub hub_d_mm: Option<f64>,
    #[serde(default, alias = "hub_h", alias = "hub_height")]
    pub hub_h_mm: Option<f64>,
    #[serde(default, alias = "keyway_w", alias = "key_width")]
    pub keyway_width_mm: Option<f64>,
    #[serde(default, alias = "keyway_d", alias = "key_depth")]
    pub keyway_depth_mm: Option<f64>,
}

impl GearSpec {
    /// Pitch circle diameter `d = m * z`.
    pub fn pitch_d(&self) -> f64 {
        self.module_mm * f64::from(self.teeth)
    }

    /// Addendum (tip) circle diameter `da = m * (z + 2)`.
    pub fn addendum_d(&self) -> f64 {
        self.module_mm * (f64::from(self.teeth) + 2.0)
    }

    /// Dedendum (root) circle diameter `df = m * (z - 2.5)`.
    pub fn dedendum_d(&self) -> f64 {
        self.module_mm * (f64::from(self.teeth) - 2.5)
    }

    /// Effective hub height (`0.0` when omitted).
    pub fn eff_hub_h(&self) -> f64 {
        match (self.hub_d_mm, self.hub_h_mm) {
            (Some(d), Some(h)) if d > self.bore_mm && h > 0.0 => h,
            _ => 0.0,
        }
    }

    /// Effective hub diameter when active.
    pub fn eff_hub_d(&self) -> Option<f64> {
        if self.eff_hub_h() > 0.0 {
            self.hub_d_mm
        } else {
            None
        }
    }
}

/// Custom flat/extruded part with optional polygonal outer contour.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomPartSpec {
    #[serde(alias = "length", alias = "l", alias = "width_x")]
    pub length_mm: f64,
    #[serde(alias = "width", alias = "w", alias = "height_y")]
    pub width_mm: f64,
    #[serde(alias = "thickness", alias = "t")]
    pub thickness_mm: f64,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub holes: Vec<HoleFeature>,
    #[serde(default)]
    pub slots: Vec<SlotFeature>,
    #[serde(default)]
    pub outline: Vec<[f64; 2]>,
}

/// Result summary emitted by [`validate_mechanical_spec`].
#[derive(Debug, Clone, Serialize)]
pub struct MechanicalValidationSummary {
    pub part_type: String,
    pub envelope_mm: [f64; 3],
    pub feature_count: usize,
    pub warnings: Vec<String>,
}

fn is_pos(v: f64) -> bool {
    v.is_finite() && v > 0.0
}

fn is_non_neg(v: f64) -> bool {
    v.is_finite() && v >= 0.0
}

/// Strictly validates a [`MechanicalSpec`] v1, returning engineering envelope
/// and warnings on success or a list of actionable errors on failure.
pub fn validate_mechanical_spec(
    spec: &MechanicalSpec,
) -> std::result::Result<MechanicalValidationSummary, Vec<String>> {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    if spec.schema_version != 1 {
        errors.push(format!(
            "unsupported schema_version {} (expected 1)",
            spec.schema_version
        ));
    }

    if !spec.units.trim().eq_ignore_ascii_case("mm") {
        errors.push(format!(
            "unsupported units `{}` (only \"mm\" is supported)",
            spec.units
        ));
    }

    let proj = spec.projection.trim().to_ascii_lowercase();
    if !matches!(
        proj.as_str(),
        "first_angle" | "third_angle" | "first" | "third" | "iso" | "asme" | "us"
    ) {
        errors.push(format!(
            "invalid projection `{}` (expected \"first_angle\" or \"third_angle\")",
            spec.projection
        ));
    }

    let part_type = spec.normalized_part_type();
    let mut envelope_mm = [0.0_f64; 3];
    let mut feature_count = 0_usize;

    match part_type.as_str() {
        "flange" => match &spec.flange {
            None => errors.push("part_type is \"flange\" but `flange` payload is missing".into()),
            Some(f) => {
                validate_flange(f, &mut errors, &mut warnings);
                let total_h = f.thickness_mm.max(0.0) + f.eff_rf_h() + f.eff_hub_h();
                envelope_mm = [f.od_mm.max(0.0), f.od_mm.max(0.0), total_h];
                feature_count = f.bolt_count as usize + 1;
            }
        },
        "shaft" => match &spec.shaft {
            None => errors.push("part_type is \"shaft\" but `shaft` payload is missing".into()),
            Some(s) => {
                validate_shaft(s, &mut errors, &mut warnings);
                let d_max = s.max_diameter_mm();
                envelope_mm = [s.total_length_mm(), d_max, d_max];
                feature_count = s.segments.len() + s.all_keyways().len();
            }
        },
        "bracket" => match &spec.bracket {
            None => {
                errors.push("part_type is \"bracket\" but `bracket` payload is missing".into())
            }
            Some(b) => {
                validate_bracket(b, &mut errors, &mut warnings);
                envelope_mm = [
                    b.base_length_mm.max(0.0),
                    b.width_mm.max(0.0),
                    b.wall_height_mm.max(0.0),
                ];
                feature_count = b.base_holes.len() + b.wall_holes.len() + usize::from(b.gusset);
            }
        },
        "plate" => match &spec.plate {
            None => errors.push("part_type is \"plate\" but `plate` payload is missing".into()),
            Some(p) => {
                validate_plate(p, &mut errors, &mut warnings);
                envelope_mm = [
                    p.length_mm.max(0.0),
                    p.width_mm.max(0.0),
                    p.thickness_mm.max(0.0),
                ];
                feature_count = p.holes.len() + p.slots.len();
            }
        },
        "gear" => match &spec.gear {
            None => errors.push("part_type is \"gear\" but `gear` payload is missing".into()),
            Some(g) => {
                validate_gear(g, &mut errors, &mut warnings);
                let da = g.addendum_d().max(0.0);
                envelope_mm = [da, da, g.face_width_mm.max(0.0) + g.eff_hub_h()];
                feature_count = g.teeth as usize + usize::from(g.keyway_width_mm.is_some());
            }
        },
        "custom" => match &spec.custom {
            None => errors.push("part_type is \"custom\" but `custom` payload is missing".into()),
            Some(c) => {
                validate_custom(c, &mut errors, &mut warnings);
                envelope_mm = [
                    c.length_mm.max(0.0),
                    c.width_mm.max(0.0),
                    c.thickness_mm.max(0.0),
                ];
                feature_count = c.holes.len() + c.slots.len() + usize::from(!c.outline.is_empty());
            }
        },
        other => errors.push(format!(
            "unsupported part_type `{other}` (expected flange|shaft|bracket|plate|gear|custom)"
        )),
    }

    if errors.is_empty() {
        Ok(MechanicalValidationSummary {
            part_type,
            envelope_mm,
            feature_count,
            warnings,
        })
    } else {
        Err(errors)
    }
}

fn validate_flange(f: &FlangeSpec, errors: &mut Vec<String>, warnings: &mut Vec<String>) {
    if !is_pos(f.od_mm) {
        errors.push(format!("flange.od_mm must be > 0 (got {})", f.od_mm));
    }
    if !is_pos(f.bore_mm) {
        errors.push(format!("flange.bore_mm must be > 0 (got {})", f.bore_mm));
    }
    if !is_pos(f.thickness_mm) {
        errors.push(format!(
            "flange.thickness_mm must be > 0 (got {})",
            f.thickness_mm
        ));
    }
    if !is_pos(f.pcd_mm) {
        errors.push(format!("flange.pcd_mm must be > 0 (got {})", f.pcd_mm));
    }
    if !is_pos(f.bolt_dia_mm) {
        errors.push(format!(
            "flange.bolt_dia_mm must be > 0 (got {})",
            f.bolt_dia_mm
        ));
    }
    if f.bolt_count == 0 {
        errors.push("flange.bolt_count must be >= 1".to_string());
    } else if f.bolt_count < 3 {
        warnings.push(format!(
            "flange.bolt_count={} is unusually low (< 3)",
            f.bolt_count
        ));
    }

    if is_pos(f.od_mm) && is_pos(f.bore_mm) && f.bore_mm >= f.od_mm {
        errors.push(format!(
            "flange.bore_mm ({}) must be < flange.od_mm ({})",
            f.bore_mm, f.od_mm
        ));
    }

    if is_pos(f.pcd_mm) && is_pos(f.bore_mm) && is_pos(f.od_mm) && is_pos(f.bolt_dia_mm) {
        let pcd_min = f.bore_mm + f.bolt_dia_mm + 4.0;
        let pcd_max = f.od_mm - f.bolt_dia_mm - 4.0;
        if f.pcd_mm < pcd_min || f.pcd_mm > pcd_max {
            errors.push(format!(
                "flange.pcd_mm ({}) out of safe bounds [{pcd_min:.2}, {pcd_max:.2}]",
                f.pcd_mm
            ));
        }

        if f.bolt_count >= 2 {
            let chord = (PI / f64::from(f.bolt_count)).sin() * f.pcd_mm;
            let min_chord = f.bolt_dia_mm + 2.0;
            if chord <= min_chord {
                errors.push(format!(
                    "flange bolt hole interference: chord spacing {chord:.2}mm <= bolt_dia + 2 ({min_chord:.2}mm) for {} holes",
                    f.bolt_count
                ));
            }
        }
    }

    if let Some(hub_d) = f.hub_d_mm {
        if !is_pos(hub_d) {
            errors.push(format!("flange.hub_d_mm must be > 0 (got {hub_d})"));
        } else {
            if is_pos(f.bore_mm) && hub_d <= f.bore_mm {
                errors.push(format!(
                    "flange.hub_d_mm ({hub_d}) must be > bore_mm ({})",
                    f.bore_mm
                ));
            }
            if is_pos(f.pcd_mm) && is_pos(f.bolt_dia_mm) && hub_d >= f.pcd_mm - f.bolt_dia_mm {
                errors.push(format!(
                    "flange.hub_d_mm ({hub_d}) must be < pcd_mm - bolt_dia_mm ({:.2})",
                    f.pcd_mm - f.bolt_dia_mm
                ));
            }
        }
        match f.hub_h_mm {
            Some(hh) if !is_pos(hh) => {
                errors.push(format!("flange.hub_h_mm must be > 0 (got {hh})"));
            }
            None => warnings.push("flange.hub_d_mm set without hub_h_mm; hub omitted".into()),
            _ => {}
        }
    } else if let Some(hh) = f.hub_h_mm
        && !is_non_neg(hh)
    {
        errors.push(format!("flange.hub_h_mm must be >= 0 (got {hh})"));
    }

    if let Some(rf_d) = f.raised_face_d_mm {
        if !is_pos(rf_d) {
            errors.push(format!("flange.raised_face_d_mm must be > 0 (got {rf_d})"));
        } else if is_pos(f.bore_mm) && rf_d <= f.bore_mm {
            errors.push(format!(
                "flange.raised_face_d_mm ({rf_d}) must be > bore_mm ({})",
                f.bore_mm
            ));
        } else if is_pos(f.od_mm) && rf_d >= f.od_mm {
            errors.push(format!(
                "flange.raised_face_d_mm ({rf_d}) must be < od_mm ({})",
                f.od_mm
            ));
        }
    }
    if let Some(rf_h) = f.raised_face_h_mm
        && !is_pos(rf_h)
    {
        errors.push(format!("flange.raised_face_h_mm must be > 0 (got {rf_h})"));
    }

    if let Some(ch) = f.chamfer_mm
        && (!is_pos(ch) || (is_pos(f.thickness_mm) && ch >= f.thickness_mm * 0.5))
    {
        errors.push(format!(
            "flange.chamfer_mm ({ch}) must be > 0 and < thickness_mm / 2"
        ));
    }
}

fn validate_shaft(s: &ShaftSpec, errors: &mut Vec<String>, warnings: &mut Vec<String>) {
    if s.segments.is_empty() {
        errors.push("shaft.segments must not be empty".to_string());
        return;
    }

    let mut min_dia = f64::INFINITY;
    for (idx, seg) in s.segments.iter().enumerate() {
        if !is_pos(seg.length_mm) {
            errors.push(format!(
                "shaft.segments[{idx}].length_mm must be > 0 (got {})",
                seg.length_mm
            ));
        }
        if !is_pos(seg.diameter_mm) {
            errors.push(format!(
                "shaft.segments[{idx}].diameter_mm must be > 0 (got {})",
                seg.diameter_mm
            ));
        } else if seg.diameter_mm < min_dia {
            min_dia = seg.diameter_mm;
        }
        if let Some(pitch) = seg.thread_pitch_mm
            && !is_pos(pitch)
        {
            errors.push(format!(
                "shaft.segments[{idx}].thread_pitch_mm must be > 0 (got {pitch})"
            ));
        }
    }

    if let Some(ch) = s.chamfer_mm
        && (!is_pos(ch) || (min_dia.is_finite() && ch >= min_dia * 0.25))
    {
        errors.push(format!(
            "shaft.chamfer_mm ({ch}) must be > 0 and < min_diameter / 4 ({:.2})",
            min_dia * 0.25
        ));
    }

    for (kidx, kw) in s.all_keyways().iter().enumerate() {
        let Some(seg) = s.segments.get(kw.segment_index) else {
            errors.push(format!(
                "shaft keyway[{kidx}].segment_index ({}) out of range (0..{})",
                kw.segment_index,
                s.segments.len()
            ));
            continue;
        };
        if !is_pos(kw.width_mm) {
            errors.push(format!(
                "shaft keyway[{kidx}].width_mm must be > 0 (got {})",
                kw.width_mm
            ));
        } else if is_pos(seg.diameter_mm) && kw.width_mm >= seg.diameter_mm {
            errors.push(format!(
                "shaft keyway[{kidx}].width_mm ({}) must be < segment diameter ({})",
                kw.width_mm, seg.diameter_mm
            ));
        }
        if !is_pos(kw.depth_mm) {
            errors.push(format!(
                "shaft keyway[{kidx}].depth_mm must be > 0 (got {})",
                kw.depth_mm
            ));
        } else if is_pos(seg.diameter_mm) && kw.depth_mm >= seg.diameter_mm * 0.5 {
            errors.push(format!(
                "shaft keyway[{kidx}].depth_mm ({}) must be < shaft radius ({:.2})",
                kw.depth_mm,
                seg.diameter_mm * 0.5
            ));
        }
        if !is_pos(kw.length_mm) {
            errors.push(format!(
                "shaft keyway[{kidx}].length_mm must be > 0 (got {})",
                kw.length_mm
            ));
        } else if is_pos(seg.length_mm) && kw.length_mm > seg.length_mm {
            errors.push(format!(
                "shaft keyway[{kidx}].length_mm ({}) exceeds segment length ({})",
                kw.length_mm, seg.length_mm
            ));
        }
        if let Some(off) = kw.offset_mm {
            if !is_non_neg(off) || (is_pos(seg.length_mm) && off + kw.length_mm > seg.length_mm + 1e-6)
            {
                errors.push(format!(
                    "shaft keyway[{kidx}] offset ({off}) + length ({}) exceeds segment length ({})",
                    kw.length_mm, seg.length_mm
                ));
            }
        }
    }

    if s.total_length_mm() > 2000.0 {
        warnings.push(format!(
            "shaft total length {:.1}mm is very long for A3 sheet",
            s.total_length_mm()
        ));
    }
}

fn validate_bracket(b: &BracketSpec, errors: &mut Vec<String>, _warnings: &mut Vec<String>) {
    let kind = b.bracket_type.trim().to_ascii_lowercase();
    if !matches!(kind.as_str(), "l" | "u") {
        errors.push(format!(
            "bracket.bracket_type `{}` must be \"L\" or \"U\"",
            b.bracket_type
        ));
    }
    if !is_pos(b.width_mm) {
        errors.push(format!("bracket.width_mm must be > 0 (got {})", b.width_mm));
    }
    if !is_pos(b.base_length_mm) {
        errors.push(format!(
            "bracket.base_length_mm must be > 0 (got {})",
            b.base_length_mm
        ));
    }
    if !is_pos(b.wall_height_mm) {
        errors.push(format!(
            "bracket.wall_height_mm must be > 0 (got {})",
            b.wall_height_mm
        ));
    }
    if !is_pos(b.thickness_mm) {
        errors.push(format!(
            "bracket.thickness_mm must be > 0 (got {})",
            b.thickness_mm
        ));
    }
    if is_pos(b.thickness_mm) && is_pos(b.base_length_mm) {
        let wall_factor = if kind == "u" { 2.0 } else { 1.0 };
        if b.thickness_mm * wall_factor >= b.base_length_mm {
            errors.push(format!(
                "bracket.thickness_mm ({}) leaves no clear base length ({})",
                b.thickness_mm, b.base_length_mm
            ));
        }
    }
    if is_pos(b.thickness_mm) && is_pos(b.wall_height_mm) && b.thickness_mm >= b.wall_height_mm {
        errors.push(format!(
            "bracket.thickness_mm ({}) must be < wall_height_mm ({})",
            b.thickness_mm, b.wall_height_mm
        ));
    }
    if let Some(gt) = b.gusset_thickness_mm
        && (!is_pos(gt) || (is_pos(b.width_mm) && gt >= b.width_mm))
    {
        errors.push(format!(
            "bracket.gusset_thickness_mm ({gt}) must be > 0 and < width_mm ({})",
            b.width_mm
        ));
    }

    for (i, h) in b.base_holes.iter().enumerate() {
        validate_hole_in_rect(
            &format!("bracket.base_holes[{i}]"),
            h,
            b.base_length_mm,
            b.width_mm,
            errors,
        );
    }
    for (i, h) in b.wall_holes.iter().enumerate() {
        validate_hole_in_rect(
            &format!("bracket.wall_holes[{i}]"),
            h,
            b.width_mm,
            b.wall_height_mm,
            errors,
        );
    }
}

fn validate_plate(p: &PlateSpec, errors: &mut Vec<String>, _warnings: &mut Vec<String>) {
    if !is_pos(p.length_mm) {
        errors.push(format!("plate.length_mm must be > 0 (got {})", p.length_mm));
    }
    if !is_pos(p.width_mm) {
        errors.push(format!("plate.width_mm must be > 0 (got {})", p.width_mm));
    }
    if !is_pos(p.thickness_mm) {
        errors.push(format!(
            "plate.thickness_mm must be > 0 (got {})",
            p.thickness_mm
        ));
    }
    if let Some(cr) = p.corner_radius_mm
        && (!is_non_neg(cr)
            || (is_pos(p.length_mm)
                && is_pos(p.width_mm)
                && cr >= p.length_mm.min(p.width_mm) * 0.5))
    {
        errors.push(format!(
            "plate.corner_radius_mm ({cr}) must be >= 0 and < min(L, W)/2"
        ));
    }
    for (i, h) in p.holes.iter().enumerate() {
        validate_hole_in_rect(&format!("plate.holes[{i}]"), h, p.length_mm, p.width_mm, errors);
    }
    for (i, s) in p.slots.iter().enumerate() {
        validate_slot_in_rect(&format!("plate.slots[{i}]"), s, p.length_mm, p.width_mm, errors);
    }
}

fn validate_gear(g: &GearSpec, errors: &mut Vec<String>, warnings: &mut Vec<String>) {
    if !is_pos(g.module_mm) || g.module_mm > 100.0 {
        errors.push(format!(
            "gear.module_mm must be in (0, 100] (got {})",
            g.module_mm
        ));
    }
    if g.teeth < 6 {
        errors.push(format!("gear.teeth must be >= 6 (got {})", g.teeth));
    } else if g.teeth < 14 {
        warnings.push(format!(
            "gear.teeth={} is below typical undercut threshold (14-17 for 20 deg)",
            g.teeth
        ));
    }
    if !is_pos(g.face_width_mm) {
        errors.push(format!(
            "gear.face_width_mm must be > 0 (got {})",
            g.face_width_mm
        ));
    }
    if !is_pos(g.bore_mm) {
        errors.push(format!("gear.bore_mm must be > 0 (got {})", g.bore_mm));
    }
    if !(g.pressure_angle_deg.is_finite()
        && g.pressure_angle_deg > 0.0
        && g.pressure_angle_deg < 45.0)
    {
        errors.push(format!(
            "gear.pressure_angle_deg must be in (0, 45) (got {})",
            g.pressure_angle_deg
        ));
    }

    let df = g.dedendum_d();
    if is_pos(g.module_mm) && g.teeth >= 6 && is_pos(g.bore_mm) && df <= g.bore_mm {
        errors.push(format!(
            "gear dedendum diameter df={df:.2}mm must be > bore_mm ({})",
            g.bore_mm
        ));
    }

    if let Some(hub_d) = g.hub_d_mm {
        if !is_pos(hub_d) {
            errors.push(format!("gear.hub_d_mm must be > 0 (got {hub_d})"));
        } else {
            if is_pos(g.bore_mm) && hub_d <= g.bore_mm {
                errors.push(format!(
                    "gear.hub_d_mm ({hub_d}) must be > bore_mm ({})",
                    g.bore_mm
                ));
            }
            if is_pos(df) && hub_d > df {
                errors.push(format!(
                    "gear.hub_d_mm ({hub_d}) must be <= dedendum diameter df ({df:.2})"
                ));
            }
        }
        if let Some(hh) = g.hub_h_mm
            && !is_pos(hh)
        {
            errors.push(format!("gear.hub_h_mm must be > 0 (got {hh})"));
        }
    }

    if let Some(kw) = g.keyway_width_mm
        && (!is_pos(kw) || (is_pos(g.bore_mm) && kw >= g.bore_mm))
    {
        errors.push(format!(
            "gear.keyway_width_mm ({kw}) must be > 0 and < bore_mm ({})",
            g.bore_mm
        ));
    }
    if let Some(kd) = g.keyway_depth_mm
        && (!is_pos(kd) || (is_pos(df) && is_pos(g.bore_mm) && kd >= (df - g.bore_mm) * 0.5))
    {
        errors.push(format!(
            "gear.keyway_depth_mm ({kd}) exceeds radial wall between bore and root circle"
        ));
    }
}

fn validate_custom(c: &CustomPartSpec, errors: &mut Vec<String>, _warnings: &mut Vec<String>) {
    if !is_pos(c.length_mm) {
        errors.push(format!("custom.length_mm must be > 0 (got {})", c.length_mm));
    }
    if !is_pos(c.width_mm) {
        errors.push(format!("custom.width_mm must be > 0 (got {})", c.width_mm));
    }
    if !is_pos(c.thickness_mm) {
        errors.push(format!(
            "custom.thickness_mm must be > 0 (got {})",
            c.thickness_mm
        ));
    }
    if !c.outline.is_empty() && c.outline.len() < 3 {
        errors.push("custom.outline must have at least 3 vertices when specified".to_string());
    }
    for (i, h) in c.holes.iter().enumerate() {
        validate_hole_in_rect(&format!("custom.holes[{i}]"), h, c.length_mm, c.width_mm, errors);
    }
    for (i, s) in c.slots.iter().enumerate() {
        validate_slot_in_rect(&format!("custom.slots[{i}]"), s, c.length_mm, c.width_mm, errors);
    }
}

fn validate_hole_in_rect(
    label: &str,
    h: &HoleFeature,
    max_x: f64,
    max_y: f64,
    errors: &mut Vec<String>,
) {
    if !is_pos(h.diameter_mm) {
        errors.push(format!(
            "{label}.diameter_mm must be > 0 (got {})",
            h.diameter_mm
        ));
        return;
    }
    let r = h.diameter_mm * 0.5;
    if !h.x_mm.is_finite() || !h.y_mm.is_finite() {
        errors.push(format!("{label} coordinates must be finite"));
        return;
    }
    if is_pos(max_x) && is_pos(max_y) {
        if h.x_mm - r < -1e-6
            || h.x_mm + r > max_x + 1e-6
            || h.y_mm - r < -1e-6
            || h.y_mm + r > max_y + 1e-6
        {
            errors.push(format!(
                "{label} (x={}, y={}, d={}) exceeds face bounds [0..{max_x}, 0..{max_y}]",
                h.x_mm, h.y_mm, h.diameter_mm
            ));
        }
    }
}

fn validate_slot_in_rect(
    label: &str,
    s: &SlotFeature,
    max_x: f64,
    max_y: f64,
    errors: &mut Vec<String>,
) {
    if !is_pos(s.length_mm) || !is_pos(s.width_mm) {
        errors.push(format!(
            "{label} length ({}) and width ({}) must be > 0",
            s.length_mm, s.width_mm
        ));
        return;
    }
    if s.length_mm < s.width_mm {
        errors.push(format!(
            "{label}.length_mm ({}) must be >= width_mm ({})",
            s.length_mm, s.width_mm
        ));
    }
    if !s.x_mm.is_finite() || !s.y_mm.is_finite() || !s.angle_deg.is_finite() {
        errors.push(format!("{label} coordinates/angle must be finite"));
        return;
    }
    let rad = s.angle_deg.to_radians();
    let half_span = (s.length_mm - s.width_mm) * 0.5;
    let r = s.width_mm * 0.5;
    let hx = (half_span * rad.cos()).abs() + r;
    let hy = (half_span * rad.sin()).abs() + r;
    if is_pos(max_x) && is_pos(max_y) {
        if s.x_mm - hx < -1e-6
            || s.x_mm + hx > max_x + 1e-6
            || s.y_mm - hy < -1e-6
            || s.y_mm + hy > max_y + 1e-6
        {
            errors.push(format!(
                "{label} (x={}, y={}, l={}, w={}) exceeds face bounds [0..{max_x}, 0..{max_y}]",
                s.x_mm, s.y_mm, s.length_mm, s.width_mm
            ));
        }
    }
}

/// Loads a [`MechanicalSpec`] from tool args supporting `spec`, `spec_path`,
/// `manifest` alias, and `manifest_path` alias.
pub fn load_mechanical_spec_from_args(
    workspace: Option<&Path>,
    args: &Value,
) -> std::result::Result<MechanicalSpec, String> {
    if let Some(inline) = args.get("spec").or_else(|| args.get("manifest")) {
        if inline.is_object() {
            return serde_json::from_value::<MechanicalSpec>(inline.clone())
                .map_err(|e| format!("invalid inline MechanicalSpec: {e}"));
        }
        if let Some(raw_str) = inline.as_str() {
            return serde_json::from_str::<MechanicalSpec>(raw_str)
                .map_err(|e| format!("invalid inline MechanicalSpec JSON string: {e}"));
        }
    }

    if let Some(path_str) = args
        .get("spec_path")
        .or_else(|| args.get("manifest_path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let resolved = crate::floorplan_spec::resolve_output_path(workspace, path_str)?;
        let content = std::fs::read_to_string(&resolved)
            .map_err(|e| format!("failed to read spec `{}`: {e}", resolved.display()))?;
        return serde_json::from_str::<MechanicalSpec>(&content)
            .map_err(|e| format!("invalid MechanicalSpec in `{}`: {e}", resolved.display()));
    }

    Err(
        "missing mechanical specification: provide `spec` (object) or `spec_path` (workspace JSON path)"
            .to_string(),
    )
}

/// Sample DN100 PN16 weld-neck/hub flange in SUS304 (matches SKILL.md).
pub fn sample_flange_dn100() -> MechanicalSpec {
    MechanicalSpec {
        schema_version: 1,
        units: "mm".to_string(),
        title: "Mặt bích cổ hàn DN100 PN16".to_string(),
        drawing_no: "ME-FLG-DN100".to_string(),
        part_type: "flange".to_string(),
        material: "SUS304".to_string(),
        general_tolerance: "ISO 2768-mK".to_string(),
        surface_finish: "Ra 3.2".to_string(),
        projection: "first_angle".to_string(),
        sheet: "A3".to_string(),
        revision: Some("A".to_string()),
        author: Some("Enterprise AI CAD".to_string()),
        date: None,
        notes: vec![
            "Khử bavia toàn bộ cạnh sắc C0.5 nếu không ghi khác.".to_string(),
            "Bề mặt làm kín tiện rãnh đồng tâm Ra 3.2.".to_string(),
        ],
        flange: Some(FlangeSpec {
            od_mm: 220.0,
            bore_mm: 100.0,
            thickness_mm: 24.0,
            pcd_mm: 180.0,
            bolt_count: 8,
            bolt_dia_mm: 18.0,
            hub_d_mm: Some(135.0),
            hub_h_mm: Some(18.0),
            raised_face_d_mm: Some(158.0),
            raised_face_h_mm: Some(2.0),
            chamfer_mm: Some(1.5),
            bolt_angle_offset_deg: 0.0,
        }),
        shaft: None,
        bracket: None,
        plate: None,
        gear: None,
        custom: None,
    }
}

/// Sample 5-step transmission shaft in S45C with keyway (matches SKILL.md).
pub fn sample_stepped_shaft() -> MechanicalSpec {
    MechanicalSpec {
        schema_version: 1,
        units: "mm".to_string(),
        title: "Trục bậc truyền động 3 cấp".to_string(),
        drawing_no: "ME-SHF-001".to_string(),
        part_type: "shaft".to_string(),
        material: "S45C".to_string(),
        general_tolerance: "ISO 2768-mK".to_string(),
        surface_finish: "Ra 1.6".to_string(),
        projection: "first_angle".to_string(),
        sheet: "A3".to_string(),
        revision: Some("A".to_string()),
        author: Some("Enterprise AI CAD".to_string()),
        date: None,
        notes: vec!["Tôi cải thiện đạt 24-28 HRC.".to_string()],
        flange: None,
        shaft: Some(ShaftSpec {
            segments: vec![
                ShaftSegment {
                    length_mm: 45.0,
                    diameter_mm: 30.0,
                    label: Some("D1 (khớp nối)".to_string()),
                    threaded: false,
                    thread_pitch_mm: None,
                    chamfer_left_mm: Some(1.5),
                    chamfer_right_mm: None,
                },
                ShaftSegment {
                    length_mm: 35.0,
                    diameter_mm: 40.0,
                    label: Some("D2 (ổ bi trái)".to_string()),
                    threaded: false,
                    thread_pitch_mm: None,
                    chamfer_left_mm: None,
                    chamfer_right_mm: None,
                },
                ShaftSegment {
                    length_mm: 110.0,
                    diameter_mm: 52.0,
                    label: Some("D3 (thân trục)".to_string()),
                    threaded: false,
                    thread_pitch_mm: None,
                    chamfer_left_mm: None,
                    chamfer_right_mm: None,
                },
                ShaftSegment {
                    length_mm: 35.0,
                    diameter_mm: 40.0,
                    label: Some("D4 (ổ bi phải)".to_string()),
                    threaded: false,
                    thread_pitch_mm: None,
                    chamfer_left_mm: None,
                    chamfer_right_mm: None,
                },
                ShaftSegment {
                    length_mm: 40.0,
                    diameter_mm: 30.0,
                    label: Some("D5 (đầu trục)".to_string()),
                    threaded: true,
                    thread_pitch_mm: Some(2.0),
                    chamfer_left_mm: None,
                    chamfer_right_mm: Some(1.5),
                },
            ],
            keyway: Some(KeywaySpec {
                segment_index: 0,
                width_mm: 8.0,
                depth_mm: 4.0,
                length_mm: 32.0,
                offset_mm: Some(6.0),
            }),
            keyways: vec![],
            chamfer_mm: Some(1.5),
        }),
        bracket: None,
        plate: None,
        gear: None,
        custom: None,
    }
}

/// Sample gusseted L-bracket in SS400 steel with base and wall mounting holes.
pub fn sample_l_bracket() -> MechanicalSpec {
    MechanicalSpec {
        schema_version: 1,
        units: "mm".to_string(),
        title: "Giá đỡ chữ L có gân tăng cứng".to_string(),
        drawing_no: "ME-BRK-001".to_string(),
        part_type: "bracket".to_string(),
        material: "SS400".to_string(),
        general_tolerance: "ISO 2768-mK".to_string(),
        surface_finish: "Ra 6.3".to_string(),
        projection: "first_angle".to_string(),
        sheet: "A3".to_string(),
        revision: Some("A".to_string()),
        author: Some("Enterprise AI CAD".to_string()),
        date: None,
        notes: vec!["Sơn tĩnh điện màu xám công nghiệp sau gia công.".to_string()],
        flange: None,
        shaft: None,
        bracket: Some(BracketSpec {
            bracket_type: "L".to_string(),
            width_mm: 80.0,
            base_length_mm: 120.0,
            wall_height_mm: 95.0,
            thickness_mm: 10.0,
            gusset: true,
            gusset_thickness_mm: Some(8.0),
            fillet_mm: Some(4.0),
            base_holes: vec![
                HoleFeature {
                    x_mm: 55.0,
                    y_mm: 20.0,
                    diameter_mm: 11.0,
                    face: Some("base".to_string()),
                    label: None,
                },
                HoleFeature {
                    x_mm: 55.0,
                    y_mm: 60.0,
                    diameter_mm: 11.0,
                    face: Some("base".to_string()),
                    label: None,
                },
                HoleFeature {
                    x_mm: 100.0,
                    y_mm: 20.0,
                    diameter_mm: 11.0,
                    face: Some("base".to_string()),
                    label: None,
                },
                HoleFeature {
                    x_mm: 100.0,
                    y_mm: 60.0,
                    diameter_mm: 11.0,
                    face: Some("base".to_string()),
                    label: None,
                },
            ],
            wall_holes: vec![
                HoleFeature {
                    x_mm: 20.0,
                    y_mm: 65.0,
                    diameter_mm: 10.0,
                    face: Some("wall".to_string()),
                    label: None,
                },
                HoleFeature {
                    x_mm: 60.0,
                    y_mm: 65.0,
                    diameter_mm: 10.0,
                    face: Some("wall".to_string()),
                    label: None,
                },
            ],
        }),
        plate: None,
        gear: None,
        custom: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sample_specs_validate_cleanly() {
        let flg = validate_mechanical_spec(&sample_flange_dn100()).expect("valid flange");
        assert_eq!(flg.part_type, "flange");
        assert_eq!(flg.envelope_mm, [220.0, 220.0, 44.0]);

        let shf = validate_mechanical_spec(&sample_stepped_shaft()).expect("valid shaft");
        assert_eq!(shf.part_type, "shaft");
        assert_eq!(shf.envelope_mm[0], 265.0);
        assert_eq!(shf.envelope_mm[1], 52.0);

        let brk = validate_mechanical_spec(&sample_l_bracket()).expect("valid bracket");
        assert_eq!(brk.part_type, "bracket");
        assert_eq!(brk.envelope_mm, [120.0, 80.0, 95.0]);
    }

    #[test]
    fn deserializes_skill_aliases() {
        let raw = json!({
            "schema_version": 1,
            "units": "mm",
            "title": "Alias Flange",
            "drawing_no": "F-1",
            "part_type": "flange",
            "flange": {
                "od": 200,
                "id_mm": 90,
                "thickness": 20,
                "pcd": 160,
                "holes": 6,
                "bolt_hole_diameter": 16,
                "hub_d": 120,
                "hub_h": 15
            }
        });
        let spec: MechanicalSpec = serde_json::from_value(raw).expect("parse alias flange");
        let f = spec.flange.as_ref().expect("flange payload");
        assert_eq!(f.od_mm, 200.0);
        assert_eq!(f.bore_mm, 90.0);
        assert_eq!(f.pcd_mm, 160.0);
        assert_eq!(f.bolt_count, 6);
        assert_eq!(f.bolt_dia_mm, 16.0);
        assert!(validate_mechanical_spec(&spec).is_ok());
    }

    #[test]
    fn rejects_invalid_flange_and_shaft_and_gear() {
        let mut flg = sample_flange_dn100();
        if let Some(f) = flg.flange.as_mut() {
            f.bore_mm = 230.0; // >= od
            f.bolt_count = 32; // interference
            f.hub_d_mm = Some(250.0); // >= pcd - bolt_d
        }
        let errs = validate_mechanical_spec(&flg).expect_err("must reject invalid flange");
        assert!(errs.iter().any(|e| e.contains("bore_mm")));
        assert!(errs.iter().any(|e| e.contains("interference")));
        assert!(errs.iter().any(|e| e.contains("hub_d_mm")));

        let mut shf = sample_stepped_shaft();
        if let Some(s) = shf.shaft.as_mut() {
            if let Some(kw) = s.keyway.as_mut() {
                kw.width_mm = 35.0; // >= 30
                kw.depth_mm = 18.0; // >= radius 15
            }
        }
        let shf_errs = validate_mechanical_spec(&shf).expect_err("must reject bad keyway");
        assert!(shf_errs.iter().any(|e| e.contains("width_mm")));
        assert!(shf_errs.iter().any(|e| e.contains("depth_mm")));

        let mut empty_shf = sample_stepped_shaft();
        if let Some(s) = empty_shf.shaft.as_mut() {
            s.segments.clear();
        }
        assert!(validate_mechanical_spec(&empty_shf).is_err());

        let bad_gear = MechanicalSpec {
            schema_version: 1,
            units: "mm".to_string(),
            title: "Bad Gear".to_string(),
            drawing_no: "G-0".to_string(),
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
                module_mm: 2.0,
                teeth: 4,
                face_width_mm: 20.0,
                bore_mm: 15.0,
                pressure_angle_deg: 20.0,
                hub_d_mm: None,
                hub_h_mm: None,
                keyway_width_mm: None,
                keyway_depth_mm: None,
            }),
            custom: None,
        };
        assert!(validate_mechanical_spec(&bad_gear).is_err());
    }

    #[test]
    fn loads_spec_from_args_inline_and_path_aliases() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let spec_file = tmp.path().join("flange_spec.json");
        let json_text =
            serde_json::to_string_pretty(&sample_flange_dn100()).expect("serialize flange");
        std::fs::write(&spec_file, json_text).expect("write spec");

        let from_spec = load_mechanical_spec_from_args(
            Some(tmp.path()),
            &json!({ "spec": sample_stepped_shaft() }),
        )
        .expect("inline spec");
        assert_eq!(from_spec.part_type, "shaft");

        let from_manifest = load_mechanical_spec_from_args(
            Some(tmp.path()),
            &json!({ "manifest": sample_l_bracket() }),
        )
        .expect("inline manifest alias");
        assert_eq!(from_manifest.part_type, "bracket");

        let from_path = load_mechanical_spec_from_args(
            Some(tmp.path()),
            &json!({ "spec_path": "flange_spec.json" }),
        )
        .expect("spec_path");
        assert_eq!(from_path.part_type, "flange");

        let from_manifest_path = load_mechanical_spec_from_args(
            Some(tmp.path()),
            &json!({ "manifest_path": "flange_spec.json" }),
        )
        .expect("manifest_path alias");
        assert_eq!(from_manifest_path.drawing_no, "ME-FLG-DN100");
    }

    #[test]
    fn rejects_out_of_bounds_plate_holes() {
        let plate_spec = MechanicalSpec {
            schema_version: 1,
            units: "mm".to_string(),
            title: "Plate".to_string(),
            drawing_no: "P-1".to_string(),
            part_type: "plate".to_string(),
            material: "Al6061".to_string(),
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
                length_mm: 100.0,
                width_mm: 60.0,
                thickness_mm: 8.0,
                corner_radius_mm: Some(5.0),
                holes: vec![HoleFeature {
                    x_mm: 98.0,
                    y_mm: 30.0,
                    diameter_mm: 10.0,
                    face: None,
                    label: None,
                }],
                slots: vec![],
                chamfer_mm: None,
            }),
            gear: None,
            custom: None,
        };
        let errs = validate_mechanical_spec(&plate_spec).expect_err("hole out of bounds");
        assert!(errs.iter().any(|e| e.contains("plate.holes[0]")));
    }
}
