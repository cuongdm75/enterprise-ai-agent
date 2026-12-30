//! Deterministic pure-Rust ISA-5.1 / ISO 10628 P&ID 2D DXF builder (`doc__pid_to_dxf`).
//!
//! Validates a canonical [`PidSpec`] v1 JSON, applies topological left-to-right
//! auto-layout (vertical parallel standby stacking with manifold tees, centered
//! inline valves, and de-overlapped ISA-5.1 instrument bubbles), emits crisp
//! vector symbols on standardized layers (`PID-EQUIP`, `PID-PIPE-MAIN`,
//! `PID-PIPE-MINOR`, `PID-VALVE`, `PID-INST`, `PID-SIGNAL`, `PID-TEXT`,
//! `PID-TABLE`), draws bottom-left schedule tables above the sheet margin, and
//! optionally exports `.png`/`.svg`/`.pdf`/`.dwg` via headless `cadcraft-cli`.

use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::PI;
use std::path::Path;

use agent_types::ToolSpec;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::dxf_common::{
    DxfDoc, DxfLayerDef, SheetSize, TitleBlockMeta, export_dxf_formats, parse_export_formats,
    resolve_eng_output_path,
};

const PID_LAYERS: &[DxfLayerDef] = &[
    DxfLayerDef {
        name: "PID-EQUIP",
        color: 7,
        lineweight: 35,
        linetype: "CONTINUOUS",
    },
    DxfLayerDef {
        name: "PID-PIPE-MAIN",
        color: 7,
        lineweight: 50,
        linetype: "CONTINUOUS",
    },
    DxfLayerDef {
        name: "PID-PIPE-MINOR",
        color: 4,
        lineweight: 25,
        linetype: "CONTINUOUS",
    },
    DxfLayerDef {
        name: "PID-VALVE",
        color: 1,
        lineweight: 25,
        linetype: "CONTINUOUS",
    },
    DxfLayerDef {
        name: "PID-INST",
        color: 3,
        lineweight: 20,
        linetype: "CONTINUOUS",
    },
    DxfLayerDef {
        name: "PID-SIGNAL",
        color: 5,
        lineweight: 18,
        linetype: "DASHED",
    },
    DxfLayerDef {
        name: "PID-TEXT",
        color: 7,
        lineweight: 18,
        linetype: "CONTINUOUS",
    },
    DxfLayerDef {
        name: "PID-TABLE",
        color: 8,
        lineweight: 18,
        linetype: "CONTINUOUS",
    },
];

const INST_BUBBLE_RADIUS: f64 = 5.8;
const INST_MIN_SPACING_X: f64 = 19.0;
const INST_OFFSET_Y: f64 = 25.0;
const PARALLEL_MIN_PITCH_Y: f64 = 44.0;
const VALVE_HALF_LEN: f64 = 4.6;
const VALVE_HALF_H: f64 = 3.0;
const CONTROL_STEM_H: f64 = 5.6;
const CONTROL_DOME_R: f64 = 3.8;

// ---- Serde defaults ----

fn default_schema_version() -> u32 {
    1
}

fn default_sheet() -> String {
    "A3".to_string()
}

fn default_standard() -> String {
    "ISA-5.1 / ISO 10628".to_string()
}

fn default_revision() -> String {
    "0".to_string()
}

fn default_true() -> bool {
    true
}

fn default_field_mounting() -> String {
    "field".to_string()
}

fn default_process_class() -> String {
    "process".to_string()
}

// ---- Public PidSpec v1 data model ----

/// Canonical P&ID specification (`PidSpec` v1) matching `skills/pid-drafting/SKILL.md`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PidSpec {
    #[serde(default = "default_schema_version", alias = "version")]
    pub schema_version: u32,
    #[serde(default, alias = "name")]
    pub title: String,
    #[serde(default, alias = "drawing_number", alias = "doc_no")]
    pub drawing_no: String,
    #[serde(
        default = "default_sheet",
        alias = "sheet_size",
        alias = "paper_size"
    )]
    pub sheet: String,
    #[serde(default = "default_standard")]
    pub standard: String,
    #[serde(default = "default_revision", alias = "rev")]
    pub revision: String,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(
        default,
        alias = "equipments",
        alias = "units",
        alias = "assets"
    )]
    pub equipment: Vec<PidEquipment>,
    #[serde(default, alias = "inline_valves")]
    pub valves: Vec<PidValve>,
    #[serde(default, alias = "instrumentation", alias = "loops")]
    pub instruments: Vec<PidInstrument>,
    #[serde(
        default,
        alias = "pipes",
        alias = "streams",
        alias = "connections",
        alias = "piping"
    )]
    pub lines: Vec<PidLine>,
    #[serde(
        default = "default_true",
        alias = "include_schedule",
        alias = "schedule"
    )]
    pub show_schedule: bool,
}

/// Process equipment entry in [`PidSpec`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PidEquipment {
    #[serde(alias = "id", alias = "code")]
    pub tag: String,
    #[serde(alias = "type", alias = "category", alias = "equipment_type")]
    pub kind: String,
    #[serde(default, alias = "title", alias = "description")]
    pub name: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub spec: Option<String>,
    #[serde(default)]
    pub x: Option<f64>,
    #[serde(default)]
    pub y: Option<f64>,
}

impl PidEquipment {
    fn display_name(&self) -> &str {
        self.name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.label.as_deref().filter(|s| !s.trim().is_empty()))
            .unwrap_or("")
    }
}

/// Inline or relief valve entry in [`PidSpec`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PidValve {
    #[serde(alias = "id", alias = "code")]
    pub tag: String,
    #[serde(alias = "type", alias = "valve_type")]
    pub kind: String,
    #[serde(default, alias = "on_line", alias = "line", alias = "pipe_tag")]
    pub line_tag: Option<String>,
    #[serde(default, alias = "source")]
    pub from: Option<String>,
    #[serde(default, alias = "target")]
    pub to: Option<String>,
    #[serde(default)]
    pub size: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub x: Option<f64>,
    #[serde(default)]
    pub y: Option<f64>,
}

/// ISA-5.1 instrument bubble entry in [`PidSpec`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PidInstrument {
    #[serde(alias = "id", alias = "code")]
    pub tag: String,
    #[serde(default, alias = "func", alias = "type", alias = "letters")]
    pub function: String,
    #[serde(default, alias = "loop", alias = "loop_no", alias = "number")]
    pub loop_id: String,
    #[serde(
        default = "default_field_mounting",
        alias = "mount",
        alias = "location",
        alias = "kind"
    )]
    pub mounting: String,
    #[serde(
        default,
        alias = "attach_to",
        alias = "line_tag",
        alias = "on_line",
        alias = "host"
    )]
    pub attached_to: Option<String>,
    #[serde(default, alias = "valve", alias = "controls")]
    pub target_valve: Option<String>,
    #[serde(default, alias = "description", alias = "label")]
    pub name: Option<String>,
    #[serde(default)]
    pub x: Option<f64>,
    #[serde(default)]
    pub y: Option<f64>,
}

impl PidInstrument {
    fn bubble_labels(&self) -> (String, String) {
        let mut func = self.function.trim().to_ascii_uppercase();
        let mut loop_id = self.loop_id.trim().to_string();
        let (parsed_func, parsed_loop) = parse_instrument_tag(&self.tag);
        if func.is_empty()
            || func.len() > 4
            || func.contains('_')
            || func.chars().any(char::is_whitespace)
        {
            let isa_code: String = parsed_func
                .chars()
                .take_while(|c| c.is_ascii_alphabetic())
                .collect();
            if !isa_code.is_empty() && isa_code.len() <= 5 {
                func = isa_code;
            } else if func.is_empty() {
                func = parsed_func;
            }
        }
        if loop_id.is_empty() {
            loop_id = parsed_loop;
        }
        if !func.is_empty() {
            let upper_loop = loop_id.to_ascii_uppercase();
            let mut stripped_exact = false;
            for sep in ['-', '_', ' '] {
                let prefix = format!("{func}{sep}");
                if upper_loop.starts_with(&prefix)
                    && let Some(stripped) = loop_id.get(prefix.len()..).map(str::trim)
                    && !stripped.is_empty()
                {
                    loop_id = stripped.to_string();
                    stripped_exact = true;
                    break;
                }
            }
            // Also strip generic ISA prefix like `FIC-101` attached to `FT-101` -> `101`.
            if !stripped_exact
                && let Some(sep_pos) = loop_id.find(['-', '_', ' '])
                && (1..=5).contains(&sep_pos)
                && loop_id
                    .get(..sep_pos)
                    .is_some_and(|pfx| pfx.bytes().all(|b| b.is_ascii_alphabetic()))
                && let Some(rest) = loop_id.get(sep_pos + 1..).map(str::trim)
                && !rest.is_empty()
                && rest.bytes().any(|b| b.is_ascii_digit())
            {
                loop_id = rest.to_string();
            }
        }
        (func, loop_id)
    }
}

/// Piping or signal connection in [`PidSpec`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PidLine {
    #[serde(alias = "id", alias = "line_tag", alias = "name")]
    pub tag: String,
    #[serde(alias = "source", alias = "start")]
    pub from: String,
    #[serde(alias = "target", alias = "end")]
    pub to: String,
    #[serde(
        default = "default_process_class",
        alias = "service",
        alias = "type",
        alias = "class",
        alias = "kind"
    )]
    pub line_class: String,
    #[serde(default, alias = "diameter", alias = "dn", alias = "nps")]
    pub size: Option<String>,
    #[serde(default, alias = "rating", alias = "piping_spec", alias = "material")]
    pub spec: Option<String>,
    #[serde(default, alias = "signal_type", alias = "fluid")]
    pub signal: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
}

/// Summary returned by [`validate_pid_spec`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PidValidationSummary {
    pub equipment_count: usize,
    pub valve_count: usize,
    pub instrument_count: usize,
    pub line_count: usize,
    pub external_nodes: Vec<String>,
    pub warnings: Vec<String>,
}

// ---- Normalized enums ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EquipKind {
    Tank,
    VesselVertical,
    VesselHorizontal,
    Pump,
    Compressor,
    HeatExchanger,
    Column,
    Filter,
    Reactor,
    Mixer,
}

impl EquipKind {
    fn parse(raw: &str) -> (Self, bool) {
        let key = norm_key(raw);
        match key.as_str() {
            "tank" | "storage_tank" | "feed_tank" | "buffer_tank" | "day_tank" => {
                (Self::Tank, true)
            }
            "vessel_vertical" | "vertical_vessel" | "separator" | "drum" | "knockout_drum"
            | "flash_drum" | "vessel" => (Self::VesselVertical, true),
            "vessel_horizontal" | "horizontal_vessel" | "horizontal_drum" => {
                (Self::VesselHorizontal, true)
            }
            "pump" | "centrifugal_pump" | "booster_pump" | "feed_pump" | "dosing_pump" => {
                (Self::Pump, true)
            }
            "compressor" | "blower" | "fan" => (Self::Compressor, true),
            "heat_exchanger" | "exchanger" | "hx" | "cooler" | "heater" | "condenser"
            | "reboiler" => (Self::HeatExchanger, true),
            "column" | "tower" | "distillation_column" | "absorber" | "stripper" | "scrubber" => {
                (Self::Column, true)
            }
            "filter" | "strainer" | "bag_filter" | "cartridge_filter" => (Self::Filter, true),
            "reactor" | "cstr" | "pfr" | "autoclave" | "fermenter" => (Self::Reactor, true),
            "mixer" | "agitator" | "blender" | "static_mixer" => (Self::Mixer, true),
            _ => (Self::VesselVertical, false),
        }
    }

    fn short_label(self) -> &'static str {
        match self {
            Self::Tank => "Tank",
            Self::VesselVertical => "Vessel (V)",
            Self::VesselHorizontal => "Vessel (H)",
            Self::Pump => "Pump",
            Self::Compressor => "Compressor",
            Self::HeatExchanger => "Heat Exch.",
            Self::Column => "Column",
            Self::Filter => "Filter",
            Self::Reactor => "Reactor",
            Self::Mixer => "Mixer",
        }
    }

    /// Approximate bounding box half-extents `(half_w, half_h)` around center `(cx, cy)`.
    fn half_extents(self) -> (f64, f64) {
        match self {
            Self::Tank => (11.5, 16.5),
            Self::VesselVertical => (9.5, 19.0),
            Self::VesselHorizontal => (20.0, 10.0),
            Self::Pump => (11.5, 12.0),
            Self::Compressor => (11.5, 12.0),
            Self::HeatExchanger => (11.5, 11.5),
            Self::Column => (8.5, 25.0),
            Self::Filter => (8.5, 13.5),
            Self::Reactor => (10.5, 18.0),
            Self::Mixer => (10.0, 14.0),
        }
    }

    fn ports(self, cx: f64, cy: f64) -> NodePorts {
        match self {
            Self::Tank => NodePorts {
                left: (cx - 11.0, cy - 6.0),
                right: (cx + 11.0, cy - 6.0),
                top: (cx, cy + 16.5),
                bottom: (cx, cy - 14.0),
            },
            Self::VesselVertical => NodePorts {
                left: (cx - 9.0, cy),
                right: (cx + 9.0, cy),
                top: (cx, cy + 19.0),
                bottom: (cx, cy - 19.0),
            },
            Self::VesselHorizontal => NodePorts {
                left: (cx - 20.0, cy),
                right: (cx + 20.0, cy),
                top: (cx, cy + 8.0),
                bottom: (cx, cy - 8.0),
            },
            Self::Pump => NodePorts {
                left: (cx - 11.5, cy),
                right: (cx + 11.5, cy + 8.5),
                top: (cx, cy + 8.5),
                bottom: (cx, cy - 12.0),
            },
            Self::Compressor => NodePorts {
                left: (cx - 11.5, cy),
                right: (cx + 11.5, cy),
                top: (cx, cy + 9.5),
                bottom: (cx, cy - 12.0),
            },
            Self::HeatExchanger => NodePorts {
                left: (cx - 11.5, cy),
                right: (cx + 11.5, cy),
                top: (cx, cy + 11.5),
                bottom: (cx, cy - 11.5),
            },
            Self::Column => NodePorts {
                left: (cx - 8.0, cy),
                right: (cx + 8.0, cy),
                top: (cx, cy + 25.0),
                bottom: (cx, cy - 25.0),
            },
            Self::Filter => NodePorts {
                left: (cx - 8.0, cy),
                right: (cx + 8.0, cy),
                top: (cx, cy + 11.0),
                bottom: (cx, cy - 14.0),
            },
            Self::Reactor => NodePorts {
                left: (cx - 10.0, cy),
                right: (cx + 10.0, cy),
                top: (cx, cy + 18.0),
                bottom: (cx, cy - 18.0),
            },
            Self::Mixer => NodePorts {
                left: (cx - 10.0, cy),
                right: (cx + 10.0, cy),
                top: (cx, cy + 14.0),
                bottom: (cx, cy - 8.5),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ValveKind {
    Gate,
    Globe,
    Ball,
    Butterfly,
    Check,
    Control,
    Psv,
    ThreeWay,
}

impl ValveKind {
    fn parse(raw: &str) -> (Self, bool) {
        let key = norm_key(raw);
        match key.as_str() {
            "gate" | "isolation" | "block" | "hand" | "manual" | "hv" | "gate_valve" => {
                (Self::Gate, true)
            }
            "globe" | "globe_valve" => (Self::Globe, true),
            "ball" | "ball_valve" => (Self::Ball, true),
            "butterfly" | "bfv" | "butterfly_valve" => (Self::Butterfly, true),
            "check" | "non_return" | "nrv" | "cv" | "check_valve" => (Self::Check, true),
            "control" | "control_valve" | "fcv" | "pcv" | "tcv" | "lcv" | "regulating" => {
                (Self::Control, true)
            }
            "psv" | "prv" | "relief" | "safety" | "safety_relief" | "relief_valve" => {
                (Self::Psv, true)
            }
            "three_way" | "3way" | "3_way" | "diverting" | "mixing" => (Self::ThreeWay, true),
            _ => (Self::Gate, false),
        }
    }

    fn short_label(self) -> &'static str {
        match self {
            Self::Gate => "Gate",
            Self::Globe => "Globe",
            Self::Ball => "Ball",
            Self::Butterfly => "Butterfly",
            Self::Check => "Check",
            Self::Control => "Control",
            Self::Psv => "PSV",
            Self::ThreeWay => "3-Way",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InstMounting {
    Field,
    LocalPanel,
    Dcs,
    Sis,
}

impl InstMounting {
    fn parse(raw: &str) -> (Self, bool) {
        let key = norm_key(raw);
        match key.as_str() {
            "field" | "local" | "primary" | "inline" | "" => (Self::Field, true),
            "local_panel" | "panel" | "aux_panel" | "board" => (Self::LocalPanel, true),
            "dcs" | "shared_display" | "control_room" | "plc" | "scada" => (Self::Dcs, true),
            "sis" | "esd" | "safety" | "interlock" | "trip" => (Self::Sis, true),
            _ => (Self::Field, false),
        }
    }

    fn short_label(self) -> &'static str {
        match self {
            Self::Field => "Field",
            Self::LocalPanel => "Local Panel",
            Self::Dcs => "DCS",
            Self::Sis => "SIS",
        }
    }

    fn outer_radius(self) -> f64 {
        match self {
            Self::Sis => INST_BUBBLE_RADIUS * 1.28,
            _ => INST_BUBBLE_RADIUS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineClass {
    Process,
    Utility,
    SignalElectric,
    SignalPneumatic,
}

impl LineClass {
    fn parse(raw: &str, signal_hint: Option<&str>) -> (Self, bool) {
        let key = norm_key(raw);
        match key.as_str() {
            "process" | "main" | "product" | "feed" | "" => (Self::Process, true),
            "utility" | "cw" | "cooling_water" | "steam" | "air" | "nitrogen" | "n2"
            | "water" | "drain" | "vent" | "minor" => (Self::Utility, true),
            "signal_electric" | "electric" | "electrical" | "electronic" | "digital"
            | "4_20ma" => (Self::SignalElectric, true),
            "signal_pneumatic" | "pneumatic" | "air_signal" | "3_15psi" => {
                (Self::SignalPneumatic, true)
            }
            "signal" | "instrument" | "control_signal" => {
                let hint = signal_hint.unwrap_or("").to_ascii_lowercase();
                if hint.contains("psi") || hint.contains("pneu") || hint.contains("bar") {
                    (Self::SignalPneumatic, true)
                } else {
                    (Self::SignalElectric, true)
                }
            }
            _ => (Self::Process, false),
        }
    }

    fn is_signal(self) -> bool {
        matches!(self, Self::SignalElectric | Self::SignalPneumatic)
    }
}

#[derive(Debug, Clone, Copy)]
struct NodePorts {
    left: (f64, f64),
    right: (f64, f64),
    top: (f64, f64),
    bottom: (f64, f64),
}

// ---- Tag / string helpers ----

fn norm_key(s: &str) -> String {
    s.trim()
        .to_ascii_lowercase()
        .replace(['-', ' ', '/'], "_")
}

fn tag_key(s: &str) -> String {
    s.trim().to_ascii_uppercase()
}

fn is_external_stub(raw: &str) -> bool {
    let norm = raw.trim().to_ascii_uppercase().replace(['-', ' '], "_");
    if norm.is_empty() {
        return false;
    }
    const EXACT: &[&str] = &[
        "INLET",
        "OUTLET",
        "VENT",
        "DRAIN",
        "PROCESS_IN",
        "PROCESS_OUT",
        "FEED",
        "PRODUCT",
        "CW_IN",
        "CW_OUT",
        "SUPPLY",
        "DISCHARGE",
        "FLARE",
        "ATM",
        "RETURN",
        "BYPASS",
        "MAKEUP",
        "STEAM_IN",
        "STEAM_OUT",
        "COND_OUT",
        "UTILITY_IN",
        "UTILITY_OUT",
        "AIR_IN",
        "N2_IN",
    ];
    if EXACT.contains(&norm.as_str()) {
        return true;
    }
    norm.starts_with("EXT_")
        || norm.starts_with("IN_")
        || norm.starts_with("OUT_")
        || norm.starts_with("CW_")
        || norm.starts_with("STM_")
        || norm.starts_with("UTL_")
}

fn is_utility_stub(raw: &str) -> bool {
    let norm = raw.trim().to_ascii_uppercase().replace(['-', ' '], "_");
    matches!(
        norm.as_str(),
        "CW_IN"
            | "CW_OUT"
            | "STEAM_IN"
            | "STEAM_OUT"
            | "COND_OUT"
            | "UTILITY_IN"
            | "UTILITY_OUT"
            | "AIR_IN"
            | "N2_IN"
            | "VENT"
            | "DRAIN"
            | "FLARE"
            | "ATM"
    ) || norm.starts_with("CW_")
        || norm.starts_with("STM_")
        || norm.starts_with("UTL_")
}

fn base_equipment_tag(tag: &str) -> String {
    let upper = tag.trim().to_ascii_uppercase();
    let chars: Vec<char> = upper.chars().collect();
    if chars.len() >= 3
        && let Some(&last) = chars.last()
        && let Some(&prev) = chars.get(chars.len() - 2)
        && last.is_ascii_alphabetic()
        && prev.is_ascii_digit()
    {
        return chars[..chars.len() - 1].iter().collect();
    }
    upper
}

fn parse_instrument_tag(tag: &str) -> (String, String) {
    let trimmed = tag.trim().to_ascii_uppercase();
    if let Some((left, right)) = trimmed.split_once('-') {
        return (left.trim().to_string(), right.trim().to_string());
    }
    let split_idx = trimmed
        .find(|c: char| c.is_ascii_digit())
        .unwrap_or(trimmed.len());
    (
        trimmed[..split_idx].to_string(),
        trimmed[split_idx..].to_string(),
    )
}

fn has_explicit_xy(x: Option<f64>, y: Option<f64>) -> bool {
    matches!((x, y), (Some(xv), Some(yv)) if xv.is_finite() && yv.is_finite() && (xv.abs() > 1e-6 || yv.abs() > 1e-6))
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(2)).collect();
    out.push_str("..");
    out
}

// ---- Strict validation ----

/// Validates a [`PidSpec`] v1 specification, returning a structured summary or
/// a list of actionable validation errors.
pub fn validate_pid_spec(spec: &PidSpec) -> std::result::Result<PidValidationSummary, Vec<String>> {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    if spec.equipment.is_empty() && spec.lines.is_empty() {
        errors.push("PidSpec must declare at least one equipment item or one line".to_string());
    }

    let mut seen_tags: BTreeMap<String, String> = BTreeMap::new();
    let mut equip_tags: BTreeSet<String> = BTreeSet::new();
    let mut valve_tags: BTreeSet<String> = BTreeSet::new();
    let mut inst_tags: BTreeSet<String> = BTreeSet::new();

    let mut register_tag = |raw: &str, category: &str, errors: &mut Vec<String>| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            errors.push(format!("{category} contains an empty tag"));
            return;
        }
        let key = tag_key(trimmed);
        if let Some(prev) = seen_tags.get(&key) {
            errors.push(format!(
                "duplicate tag `{trimmed}` (already declared in {prev}, duplicated in {category})"
            ));
        } else {
            seen_tags.insert(key, category.to_string());
        }
    };

    for (idx, eq) in spec.equipment.iter().enumerate() {
        register_tag(&eq.tag, "equipment", &mut errors);
        let key = tag_key(&eq.tag);
        if !key.is_empty() {
            equip_tags.insert(key);
        }
        if let Some(x) = eq.x
            && !x.is_finite()
        {
            errors.push(format!("equipment[{idx}] (`{}`) has non-finite `x`", eq.tag));
        }
        if let Some(y) = eq.y
            && !y.is_finite()
        {
            errors.push(format!("equipment[{idx}] (`{}`) has non-finite `y`", eq.tag));
        }
        let (_, known) = EquipKind::parse(&eq.kind);
        if !known {
            warnings.push(format!(
                "equipment `{}` has unrecognized kind `{}`; rendering as vertical vessel",
                eq.tag, eq.kind
            ));
        }
    }

    for (idx, v) in spec.valves.iter().enumerate() {
        register_tag(&v.tag, "valves", &mut errors);
        let key = tag_key(&v.tag);
        if !key.is_empty() {
            valve_tags.insert(key);
        }
        if let Some(x) = v.x
            && !x.is_finite()
        {
            errors.push(format!("valves[{idx}] (`{}`) has non-finite `x`", v.tag));
        }
        if let Some(y) = v.y
            && !y.is_finite()
        {
            errors.push(format!("valves[{idx}] (`{}`) has non-finite `y`", v.tag));
        }
        let (_, known) = ValveKind::parse(&v.kind);
        if !known {
            warnings.push(format!(
                "valve `{}` has unrecognized kind `{}`; rendering as gate valve",
                v.tag, v.kind
            ));
        }
    }

    for (idx, ins) in spec.instruments.iter().enumerate() {
        register_tag(&ins.tag, "instruments", &mut errors);
        let key = tag_key(&ins.tag);
        if !key.is_empty() {
            inst_tags.insert(key);
        }
        if let Some(x) = ins.x
            && !x.is_finite()
        {
            errors.push(format!(
                "instruments[{idx}] (`{}`) has non-finite `x`",
                ins.tag
            ));
        }
        if let Some(y) = ins.y
            && !y.is_finite()
        {
            errors.push(format!(
                "instruments[{idx}] (`{}`) has non-finite `y`",
                ins.tag
            ));
        }
        let (_, known) = InstMounting::parse(&ins.mounting);
        if !known {
            warnings.push(format!(
                "instrument `{}` has unrecognized mounting `{}`; rendering as field",
                ins.tag, ins.mounting
            ));
        }
    }

    let mut line_tags: BTreeSet<String> = BTreeSet::new();
    let mut external_nodes: BTreeSet<String> = BTreeSet::new();

    for (idx, line) in spec.lines.iter().enumerate() {
        let lt = line.tag.trim();
        if lt.is_empty() {
            errors.push(format!("lines[{idx}] has an empty tag"));
        } else {
            let lkey = tag_key(lt);
            if !line_tags.insert(lkey) {
                warnings.push(format!("duplicate line tag `{lt}`"));
            }
        }

        let (_, known_cls) = LineClass::parse(&line.line_class, line.signal.as_deref());
        if !known_cls {
            warnings.push(format!(
                "line `{lt}` has unrecognized line_class `{}`; rendering as process line",
                line.line_class
            ));
        }

        for (role, node) in [("from", line.from.trim()), ("to", line.to.trim())] {
            if node.is_empty() {
                errors.push(format!("lines[{idx}] (`{lt}`) has empty `{role}` reference"));
                continue;
            }
            let key = tag_key(node);
            if equip_tags.contains(&key)
                || valve_tags.contains(&key)
                || inst_tags.contains(&key)
            {
                continue;
            }
            if is_external_stub(node) {
                external_nodes.insert(node.to_string());
                continue;
            }
            errors.push(format!(
                "lines[{idx}] (`{lt}`) has invalid `{role}` node reference `{node}` (not declared in equipment/valves/instruments and not a recognized external boundary stub)"
            ));
        }
    }

    for v in &spec.valves {
        if let Some(lt) = v.line_tag.as_deref().map(str::trim).filter(|s| !s.is_empty())
            && !line_tags.contains(&tag_key(lt))
        {
            warnings.push(format!(
                "valve `{}` references unknown line_tag `{lt}`",
                v.tag
            ));
        }
    }

    for ins in &spec.instruments {
        if let Some(att) = ins
            .attached_to
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let key = tag_key(att);
            if !line_tags.contains(&key)
                && !equip_tags.contains(&key)
                && !valve_tags.contains(&key)
                && !inst_tags.contains(&key)
            {
                warnings.push(format!(
                    "instrument `{}` attached_to `{att}` not found in lines/equipment/valves",
                    ins.tag
                ));
            }
        }
        if let Some(tv) = ins
            .target_valve
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !valve_tags.contains(&tag_key(tv))
        {
            warnings.push(format!(
                "instrument `{}` target_valve `{tv}` not found in valves",
                ins.tag
            ));
        }
    }

    if !errors.is_empty() {
        return Err(errors);
    }

    Ok(PidValidationSummary {
        equipment_count: spec.equipment.len(),
        valve_count: spec.valves.len(),
        instrument_count: spec.instruments.len(),
        line_count: spec.lines.len(),
        external_nodes: external_nodes.into_iter().collect(),
        warnings,
    })
}

// ---- Computed layout model ----

#[derive(Debug, Clone)]
struct PlacedEquip {
    tag: String,
    key: String,
    kind: EquipKind,
    cx: f64,
    cy: f64,
}

#[derive(Debug, Clone)]
struct RoutedLine {
    index: usize,
    tag: String,
    from_key: String,
    to_key: String,
    class: LineClass,
    pts: Vec<(f64, f64)>,
    /// Main horizontal segment indices `(start_idx, end_idx)` for inline valves / labels.
    valve_seg: Option<(usize, usize)>,
}

#[derive(Debug, Clone)]
struct PlacedValve {
    tag: String,
    key: String,
    kind: ValveKind,
    cx: f64,
    cy: f64,
    rot_deg: f64,
    /// Pipe tap point when valve is mounted on a spur (PSV).
    spur_tap: Option<(f64, f64)>,
}

#[derive(Debug, Clone)]
struct PlacedInst {
    #[cfg_attr(not(test), allow(dead_code))]
    tag: String,
    key: String,
    func: String,
    loop_id: String,
    mounting: InstMounting,
    cx: f64,
    cy: f64,
    /// Tap point on attached pipe/equipment (None for controller bubbles without process tap).
    tap: Option<(f64, f64)>,
}

struct PidLayout {
    equip: Vec<PlacedEquip>,
    #[cfg_attr(not(test), allow(dead_code))]
    equip_idx: BTreeMap<String, usize>,
    ext_pos: BTreeMap<String, (f64, f64)>,
    lines: Vec<RoutedLine>,
    junctions: Vec<(f64, f64)>,
    valves: Vec<PlacedValve>,
    instruments: Vec<PlacedInst>,
    inst_idx: BTreeMap<String, usize>,
}

fn drawing_zone(sheet: SheetSize) -> (f64, f64, f64, f64) {
    let (w, h) = sheet.dimensions_mm();
    let x_min = 42.0_f64.min(w * 0.14);
    let x_max = (w - 48.0).max(x_min + 80.0);
    let y_min = 105.0_f64.min(h * 0.42);
    let y_max = (h - 38.0).max(y_min + 40.0);
    (x_min, y_min, x_max, y_max)
}

fn compute_layout(spec: &PidSpec, sheet: SheetSize) -> PidLayout {
    let (x_min, y_min, x_max, y_max) = drawing_zone(sheet);
    let y_mid = (y_min + y_max) * 0.5 + 3.0;
    let equip_keys: BTreeSet<String> = spec.equipment.iter().map(|e| tag_key(&e.tag)).collect();
    let valve_keys: BTreeSet<String> = spec.valves.iter().map(|v| tag_key(&v.tag)).collect();

    // 1. Compute topological stages across equipment for process lines.
    let n_eq = spec.equipment.len();
    let mut eq_key_to_i: BTreeMap<String, usize> = BTreeMap::new();
    for (i, eq) in spec.equipment.iter().enumerate() {
        eq_key_to_i.insert(tag_key(&eq.tag), i);
    }

    let mut edges: Vec<(usize, usize)> = Vec::new();
    let mut seen_edges: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut raw_adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut has_left_ext = false;
    let mut has_right_ext = false;
    for line in &spec.lines {
        let (cls, _) = LineClass::parse(&line.line_class, line.signal.as_deref());
        if cls != LineClass::Process {
            continue;
        }
        let fk = tag_key(&line.from);
        let tk = tag_key(&line.to);
        raw_adj.entry(fk.clone()).or_default().push(tk.clone());
        match (eq_key_to_i.get(&fk).copied(), eq_key_to_i.get(&tk).copied()) {
            (Some(u), Some(v)) if u != v => {
                if seen_edges.insert((u, v)) {
                    edges.push((u, v));
                }
            }
            (None, Some(_)) if is_external_stub(&line.from) && !is_utility_stub(&line.from) => {
                has_left_ext = true;
            }
            (Some(_), None) if is_external_stub(&line.to) && !is_utility_stub(&line.to) => {
                has_right_ext = true;
            }
            _ => {}
        }
    }

    // Add transitive equipment edges across intermediate valves (e.g. `P-101A -> FCV-101 -> E-101`).
    for (u, eq) in spec.equipment.iter().enumerate() {
        let uk = tag_key(&eq.tag);
        let mut queue: Vec<String> = Vec::new();
        let mut visited: BTreeSet<String> = BTreeSet::new();
        visited.insert(uk.clone());
        if let Some(nbrs) = raw_adj.get(&uk) {
            for nb in nbrs {
                if visited.insert(nb.clone()) {
                    queue.push(nb.clone());
                }
            }
        }
        while let Some(cur) = queue.pop() {
            if let Some(&v) = eq_key_to_i.get(&cur) {
                if u != v && seen_edges.insert((u, v)) {
                    edges.push((u, v));
                }
                continue;
            }
            if valve_keys.contains(&cur)
                && let Some(nbrs) = raw_adj.get(&cur)
            {
                for nb in nbrs {
                    if visited.insert(nb.clone()) {
                        queue.push(nb.clone());
                    }
                }
            }
        }
    }

    // Filter back-edges (recycle/return loops) via DFS so cyclic specs still lay out L->R.
    let mut in_deg = vec![0usize; n_eq];
    for &(_, v) in &edges {
        if let Some(d) = in_deg.get_mut(v) {
            *d += 1;
        }
    }
    let mut start_order: Vec<usize> = Vec::with_capacity(n_eq);
    let mut queued = vec![false; n_eq];
    for i in 0..n_eq {
        if in_deg[i] == 0 {
            start_order.push(i);
            queued[i] = true;
        }
    }
    for (i, eq) in spec.equipment.iter().enumerate() {
        if !queued[i] {
            let (k, _) = EquipKind::parse(&eq.kind);
            if matches!(
                k,
                EquipKind::Tank | EquipKind::VesselVertical | EquipKind::VesselHorizontal
            ) {
                start_order.push(i);
                queued[i] = true;
            }
        }
    }
    for i in 0..n_eq {
        if !queued[i] {
            start_order.push(i);
        }
    }
    let dag_edges = filter_dag_edges(n_eq, &edges, &start_order);

    let mut stage = vec![0usize; n_eq];
    if n_eq > 1 {
        let max_stage = n_eq - 1;
        for _ in 0..n_eq {
            let mut changed = false;
            for &(u, v) in &dag_edges {
                let cand = (stage[u] + 1).min(max_stage);
                if cand > stage[v] {
                    stage[v] = cand;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    // Compact stage numbers contiguously.
    let used_stages: BTreeSet<usize> = stage.iter().copied().collect();
    let stage_map: BTreeMap<usize, usize> = used_stages
        .into_iter()
        .enumerate()
        .map(|(new_s, old_s)| (old_s, new_s))
        .collect();
    for s in &mut stage {
        if let Some(&ns) = stage_map.get(s) {
            *s = ns;
        }
    }
    let num_stages = stage_map.len().max(1);

    // Reserve breathing room for external left/right stubs so exit control valves fit cleanly.
    let left_pad = if has_left_ext { 28.0 } else { 12.0 };
    let right_pad = if has_right_ext { 64.0 } else { 16.0 };
    let eff_x_min = (x_min + left_pad).min((x_min + x_max) * 0.5 - 10.0);
    let eff_x_max = (x_max - right_pad).max(eff_x_min + 20.0);
    let span_x = eff_x_max - eff_x_min;

    let stage_x = |s: usize| -> f64 {
        if num_stages <= 1 {
            (eff_x_min + eff_x_max) * 0.5
        } else {
            let step = (span_x / ((num_stages - 1) as f64)).min(130.0);
            let used_w = step * ((num_stages - 1) as f64);
            let start_x = eff_x_min + (span_x - used_w) * 0.5;
            start_x + (s as f64) * step
        }
    };

    // Group equipment by stage preserving declaration order (parallel standby share base prefix).
    let mut stage_groups: Vec<Vec<usize>> = vec![Vec::new(); num_stages];
    for (i, &s) in stage.iter().enumerate() {
        if let Some(bucket) = stage_groups.get_mut(s) {
            bucket.push(i);
        }
    }
    for bucket in &mut stage_groups {
        // Stable grouping so e.g. P-101A, P-101B stay adjacent.
        let mut ordered: Vec<usize> = Vec::with_capacity(bucket.len());
        let mut prefix_pos: BTreeMap<String, usize> = BTreeMap::new();
        for &idx in bucket.iter() {
            if let Some(eq) = spec.equipment.get(idx) {
                let pfx = base_equipment_tag(&eq.tag);
                if let Some(&pos) = prefix_pos.get(&pfx) {
                    let insert_at = pos + 1;
                    ordered.insert(insert_at, idx);
                    for v in prefix_pos.values_mut() {
                        if *v >= insert_at {
                            *v += 1;
                        }
                    }
                    prefix_pos.insert(pfx, insert_at);
                } else {
                    let insert_at = ordered.len();
                    ordered.push(idx);
                    prefix_pos.insert(pfx, insert_at);
                }
            }
        }
        *bucket = ordered;
    }

    let any_explicit_eq = spec
        .equipment
        .iter()
        .any(|e| has_explicit_xy(e.x, e.y));

    let mut placed_equip: Vec<PlacedEquip> = Vec::with_capacity(n_eq);
    for (i, eq) in spec.equipment.iter().enumerate() {
        let (kind, _) = EquipKind::parse(&eq.kind);
        placed_equip.push(PlacedEquip {
            tag: eq.tag.trim().to_string(),
            key: tag_key(&eq.tag),
            kind,
            cx: stage_x(stage[i]),
            cy: y_mid,
        });
    }

    let avail_h = (y_max - y_min).max(40.0);
    for bucket in &stage_groups {
        let count = bucket.len();
        if count <= 1 {
            continue;
        }
        let max_fit_pitch = avail_h / (count as f64);
        let pitch = PARALLEL_MIN_PITCH_Y.max(max_fit_pitch.min(54.0));
        let total_span = pitch * ((count - 1) as f64);
        let top_y = (y_mid + total_span * 0.5).min(y_max - 18.0);
        for (k, &idx) in bucket.iter().enumerate() {
            if let Some(pe) = placed_equip.get_mut(idx) {
                pe.cy = top_y - (k as f64) * pitch;
            }
        }
    }

    // Apply explicit non-zero coordinates where supplied.
    if any_explicit_eq {
        for (i, eq) in spec.equipment.iter().enumerate() {
            if has_explicit_xy(eq.x, eq.y)
                && let (Some(x), Some(y), Some(pe)) = (eq.x, eq.y, placed_equip.get_mut(i))
            {
                pe.cx = x;
                pe.cy = y;
            }
        }
    }

    let mut equip_idx: BTreeMap<String, usize> = BTreeMap::new();
    for (i, pe) in placed_equip.iter().enumerate() {
        equip_idx.insert(pe.key.clone(), i);
    }

    // 1b. Pre-populate known valve and instrument coordinates so valve-chained
    //     lines (e.g. `T-101 -> HV-101A -> P-101A`) and external stubs attached
    //     to valves (`FCV-101 -> OUTLET`) route cleanly.
    let mut valve_pos: BTreeMap<String, (f64, f64)> = BTreeMap::new();
    for v in &spec.valves {
        if has_explicit_xy(v.x, v.y) {
            valve_pos.insert(tag_key(&v.tag), (v.x.unwrap_or(0.0), v.y.unwrap_or(0.0)));
        }
    }
    let mut inst_pos_hint: BTreeMap<String, (f64, f64)> = BTreeMap::new();
    for ins in &spec.instruments {
        if has_explicit_xy(ins.x, ins.y) {
            inst_pos_hint.insert(
                tag_key(&ins.tag),
                (ins.x.unwrap_or(0.0), ins.y.unwrap_or(0.0)),
            );
        }
    }

    // Infer positions for valves referenced in lines without explicit (x, y).
    // Weight upstream/downstream centroids separately so a valve merging parallel
    // pumps into downstream equipment leaves generous room on the branch segments.
    for _ in 0..2 {
        for v in &spec.valves {
            let vk = tag_key(&v.tag);
            if valve_pos.contains_key(&vk) {
                continue;
            }
            let mut up_x = 0.0;
            let mut up_y = 0.0;
            let mut up_cnt = 0usize;
            let mut dn_x = 0.0;
            let mut dn_y = 0.0;
            let mut dn_cnt = 0usize;
            for line in &spec.lines {
                let (cls, _) = LineClass::parse(&line.line_class, line.signal.as_deref());
                if cls.is_signal() {
                    continue;
                }
                let fk = tag_key(&line.from);
                let tk = tag_key(&line.to);
                if tk == vk {
                    let pt = equip_idx
                        .get(&fk)
                        .map(|&i| (placed_equip[i].cx, placed_equip[i].cy))
                        .or_else(|| valve_pos.get(&fk).copied())
                        .or_else(|| inst_pos_hint.get(&fk).copied());
                    if let Some((px, py)) = pt {
                        up_x += px;
                        up_y += py;
                        up_cnt += 1;
                    }
                } else if fk == vk {
                    let pt = equip_idx
                        .get(&tk)
                        .map(|&i| (placed_equip[i].cx, placed_equip[i].cy))
                        .or_else(|| valve_pos.get(&tk).copied())
                        .or_else(|| inst_pos_hint.get(&tk).copied());
                    if let Some((px, py)) = pt {
                        dn_x += px;
                        dn_y += py;
                        dn_cnt += 1;
                    }
                }
            }
            if up_cnt > 0 && dn_cnt > 0 {
                let ux = up_x / (up_cnt as f64);
                let uy = up_y / (up_cnt as f64);
                let dx = dn_x / (dn_cnt as f64);
                let dy = dn_y / (dn_cnt as f64);
                valve_pos.insert(vk, (ux * 0.38 + dx * 0.62, uy * 0.5 + dy * 0.5));
            } else if up_cnt > 0 {
                valve_pos.insert(vk, (up_x / (up_cnt as f64), up_y / (up_cnt as f64)));
            } else if dn_cnt > 0 {
                valve_pos.insert(vk, (dn_x / (dn_cnt as f64), dn_y / (dn_cnt as f64)));
            }
        }
    }

    // 2. Position external boundary stubs cleanly relative to their connected equipment or valve.
    let mut ext_pos: BTreeMap<String, (f64, f64)> = BTreeMap::new();
    let (fx1, fy1, fx2, fy2) = {
        let (w, h) = sheet.dimensions_mm();
        let m = sheet.margin_mm();
        (m + 8.0, m + 8.0, w - m - 8.0, h - m - 14.0)
    };

    for line in &spec.lines {
        let (cls, _) = LineClass::parse(&line.line_class, line.signal.as_deref());
        if cls.is_signal() {
            continue;
        }
        let fk = tag_key(&line.from);
        let tk = tag_key(&line.to);
        if !equip_keys.contains(&fk)
            && !valve_keys.contains(&fk)
            && is_external_stub(&line.from)
            && !ext_pos.contains_key(&fk)
        {
            if let Some(&ti) = equip_idx.get(&tk) {
                let pe = &placed_equip[ti];
                let ports = pe.kind.ports(pe.cx, pe.cy);
                let pos = if cls == LineClass::Utility || is_utility_stub(&line.from) {
                    (pe.cx - 12.0, (pe.cy + 36.0).min(fy2 - 8.0).max(fy1 + 20.0))
                } else {
                    ((ports.left.0 - 30.0).max(fx1 + 16.0), ports.left.1)
                };
                ext_pos.insert(fk.clone(), pos);
            } else if let Some(&(vx, vy)) = valve_pos.get(&tk) {
                let pos = if cls == LineClass::Utility || is_utility_stub(&line.from) {
                    (vx, (vy + 28.0).min(fy2 - 8.0).max(fy1 + 20.0))
                } else {
                    ((vx - VALVE_HALF_LEN - 26.0).max(fx1 + 16.0), vy)
                };
                ext_pos.insert(fk.clone(), pos);
            } else {
                ext_pos.insert(fk.clone(), (x_min - 18.0, y_mid));
            }
        }
        if !equip_keys.contains(&tk)
            && !valve_keys.contains(&tk)
            && is_external_stub(&line.to)
            && !ext_pos.contains_key(&tk)
        {
            if let Some(&fi) = equip_idx.get(&fk) {
                let pe = &placed_equip[fi];
                let ports = pe.kind.ports(pe.cx, pe.cy);
                let upper_to = tk.replace('-', "_");
                let pos = if upper_to == "VENT" || upper_to == "FLARE" || upper_to == "ATM" {
                    (pe.cx, (ports.top.1 + 20.0).min(fy2 - 4.0))
                } else if upper_to == "DRAIN"
                    || cls == LineClass::Utility
                    || is_utility_stub(&line.to)
                {
                    (pe.cx + 12.0, (ports.bottom.1 - 24.0).max(fy1 + 40.0))
                } else {
                    ((ports.right.0 + 74.0).min(fx2 - 16.0), ports.right.1)
                };
                ext_pos.insert(tk, pos);
            } else if let Some(&(vx, vy)) = valve_pos.get(&fk) {
                let upper_to = tk.replace('-', "_");
                let pos = if upper_to == "VENT" || upper_to == "FLARE" || upper_to == "ATM" {
                    (vx, (vy + 22.0).min(fy2 - 4.0))
                } else if upper_to == "DRAIN"
                    || cls == LineClass::Utility
                    || is_utility_stub(&line.to)
                {
                    (vx, (vy - 24.0).max(fy1 + 40.0))
                } else {
                    ((vx + VALVE_HALF_LEN + 34.0).min(fx2 - 16.0), vy)
                };
                ext_pos.insert(tk, pos);
            } else {
                ext_pos.insert(tk, (x_max + 20.0, y_mid));
            }
        }
    }

    // 3. Detect parallel split and merge manifolds for clean orthogonal headers.
    let mut split_groups: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
    let mut merge_groups: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();

    for (li, line) in spec.lines.iter().enumerate() {
        let (cls, _) = LineClass::parse(&line.line_class, line.signal.as_deref());
        if cls != LineClass::Process {
            continue;
        }
        let fk = tag_key(&line.from);
        let tk = tag_key(&line.to);
        if equip_idx.contains_key(&fk) && equip_idx.contains_key(&tk) {
            split_groups
                .entry((fk.clone(), base_equipment_tag(&tk)))
                .or_default()
                .push(li);
            merge_groups
                .entry((base_equipment_tag(&fk), tk.clone()))
                .or_default()
                .push(li);
        } else if equip_idx.contains_key(&fk) && valve_pos.contains_key(&tk) {
            // Parallel branches merging into a shared valve (e.g. `P-101A/B -> FCV-101`).
            merge_groups
                .entry((base_equipment_tag(&fk), tk.clone()))
                .or_default()
                .push(li);
        }
    }
    split_groups.retain(|_, v| v.len() >= 2);
    merge_groups.retain(|_, v| v.len() >= 2);

    let mut line_split_x: BTreeMap<usize, (f64, f64)> = BTreeMap::new(); // li -> (x_split, src_y)
    let mut line_merge_x: BTreeMap<usize, (f64, f64)> = BTreeMap::new(); // li -> (x_merge, dst_y)
    let mut junctions: Vec<(f64, f64)> = Vec::new();

    for ((src_key, _), indices) in &split_groups {
        let Some(&si) = equip_idx.get(src_key) else {
            continue;
        };
        let src = &placed_equip[si];
        let src_p = src.kind.ports(src.cx, src.cy);
        let mut min_tx = f64::INFINITY;
        for &li in indices {
            let tk = tag_key(&spec.lines[li].to);
            if let Some(&ti) = equip_idx.get(&tk) {
                let tp = placed_equip[ti].kind.ports(placed_equip[ti].cx, placed_equip[ti].cy);
                if tp.left.0 < min_tx {
                    min_tx = tp.left.0;
                }
            }
        }
        if min_tx.is_finite() && min_tx > src_p.right.0 + 16.0 {
            let x_split = src_p.right.0 + (min_tx - src_p.right.0) * 0.42;
            for &li in indices {
                line_split_x.insert(li, (x_split, src_p.right.1));
            }
            junctions.push((x_split, src_p.right.1));
        }
    }

    for ((_, dst_key), indices) in &merge_groups {
        let dst_left = if let Some(&di) = equip_idx.get(dst_key) {
            let dst = &placed_equip[di];
            Some(dst.kind.ports(dst.cx, dst.cy).left)
        } else {
            valve_pos
                .get(dst_key)
                .map(|&(vx, vy)| (vx - VALVE_HALF_LEN, vy))
        };
        let Some((dst_lx, dst_ly)) = dst_left else {
            continue;
        };
        let mut max_sx = f64::NEG_INFINITY;
        for &li in indices {
            let fk = tag_key(&spec.lines[li].from);
            if let Some(&si) = equip_idx.get(&fk) {
                let sp = placed_equip[si].kind.ports(placed_equip[si].cx, placed_equip[si].cy);
                if sp.right.0 > max_sx {
                    max_sx = sp.right.0;
                }
            }
        }
        if max_sx.is_finite() && dst_lx > max_sx + 16.0 {
            let merge_frac = if equip_idx.contains_key(dst_key) {
                0.70
            } else {
                0.78
            };
            let x_merge = max_sx + (dst_lx - max_sx) * merge_frac;
            for &li in indices {
                line_merge_x.insert(li, (x_merge, dst_ly));
            }
            junctions.push((x_merge, dst_ly));
        }
    }

    // 4. Route non-signal (process & utility) lines orthogonally.
    let mut routed_lines: Vec<RoutedLine> = Vec::new();
    let mut line_idx_map: BTreeMap<String, usize> = BTreeMap::new();
    let mut split_tee_counts: BTreeMap<(i64, i64), usize> = BTreeMap::new();

    let raw_center = |key: &str| -> Option<(f64, f64)> {
        equip_idx
            .get(key)
            .map(|&i| (placed_equip[i].cx, placed_equip[i].cy))
            .or_else(|| valve_pos.get(key).copied())
            .or_else(|| ext_pos.get(key).copied())
            .or_else(|| inst_pos_hint.get(key).copied())
    };

    let valve_edge_toward = |(vx, vy): (f64, f64), peer: Option<(f64, f64)>| -> (f64, f64) {
        if let Some((px, py)) = peer {
            let dx = px - vx;
            let dy = py - vy;
            if dx.abs() >= dy.abs() {
                let sgn = if dx >= 0.0 { 1.0 } else { -1.0 };
                (vx + sgn * VALVE_HALF_LEN, vy)
            } else {
                let sgn = if dy >= 0.0 { 1.0 } else { -1.0 };
                (vx, vy + sgn * VALVE_HALF_H)
            }
        } else {
            (vx, vy)
        }
    };

    for (li, line) in spec.lines.iter().enumerate() {
        let (cls, _) = LineClass::parse(&line.line_class, line.signal.as_deref());
        if cls.is_signal() {
            continue;
        }
        let fk = tag_key(&line.from);
        let tk = tag_key(&line.to);
        let from_center = raw_center(&fk);
        let to_center = raw_center(&tk);

        let start_opt = equip_idx
            .get(&fk)
            .map(|&i| {
                let pe = &placed_equip[i];
                let p = pe.kind.ports(pe.cx, pe.cy);
                let upper_to = tk.replace('-', "_");
                if upper_to == "VENT" || upper_to == "FLARE" || upper_to == "ATM" {
                    p.top
                } else if upper_to == "DRAIN"
                    || (cls == LineClass::Utility && !equip_idx.contains_key(&tk))
                {
                    p.bottom
                } else if let Some((px, py)) = to_center {
                    if px < pe.cx - 8.0 {
                        p.left
                    } else if px > pe.cx + 8.0 {
                        p.right
                    } else if py >= pe.cy {
                        p.top
                    } else {
                        p.bottom
                    }
                } else {
                    p.right
                }
            })
            .or_else(|| valve_pos.get(&fk).map(|&vp| valve_edge_toward(vp, to_center)))
            .or_else(|| ext_pos.get(&fk).copied())
            .or_else(|| {
                inst_pos_hint
                    .get(&fk)
                    .map(|&(ix, iy)| (ix, iy - INST_BUBBLE_RADIUS))
            });

        let end_opt = equip_idx
            .get(&tk)
            .map(|&i| {
                let pe = &placed_equip[i];
                let p = pe.kind.ports(pe.cx, pe.cy);
                if cls == LineClass::Utility && !equip_idx.contains_key(&fk) {
                    p.top
                } else if let Some((px, py)) = from_center {
                    if px > pe.cx + 8.0 {
                        p.right
                    } else if px < pe.cx - 8.0 {
                        p.left
                    } else if py >= pe.cy {
                        p.top
                    } else {
                        p.bottom
                    }
                } else {
                    p.left
                }
            })
            .or_else(|| valve_pos.get(&tk).map(|&vp| valve_edge_toward(vp, from_center)))
            .or_else(|| ext_pos.get(&tk).copied())
            .or_else(|| {
                inst_pos_hint
                    .get(&tk)
                    .map(|&(ix, iy)| (ix, iy - INST_BUBBLE_RADIUS))
            });

        let (Some(start), Some(end)) = (start_opt, end_opt) else {
            continue;
        };

        let target_is_inst = inst_pos_hint.contains_key(&tk) && !equip_idx.contains_key(&tk) && !valve_pos.contains_key(&tk);
        let (pts, valve_seg) = if let Some(&(x_split, src_y)) = line_split_x.get(&li) {
            let pts = vec![
                (start.0, src_y),
                (x_split, src_y),
                (x_split, end.1),
                end,
            ];
            (pts, Some((2, 3)))
        } else if let Some(&(x_merge, dst_y)) = line_merge_x.get(&li) {
            let pts = vec![
                start,
                (x_merge, start.1),
                (x_merge, dst_y),
                (end.0, dst_y),
            ];
            (pts, Some((0, 1)))
        } else if cls == LineClass::Utility && !equip_idx.contains_key(&fk) {
            // Utility stub entering top of equipment (e.g. CW-IN -> E-101).
            let pts = vec![start, (end.0, start.1), end];
            (pts, Some((1, 2)))
        } else if (start.1 - end.1).abs() < 0.8 || (start.0 - end.0).abs() < 0.8 {
            (vec![start, end], Some((0, 1)))
        } else if target_is_inst {
            // Clean L-bend when a spec chains a line directly to an instrument bubble.
            (vec![start, (end.0, start.1), end], Some((0, 1)))
        } else if end.0 > start.0 + 10.0 {
            let xm = (start.0 + end.0) * 0.5;
            let key = ((xm * 2.0).round() as i64, (start.1 * 2.0).round() as i64);
            *split_tee_counts.entry(key).or_default() += 1;
            let key_end = ((xm * 2.0).round() as i64, (end.1 * 2.0).round() as i64);
            *split_tee_counts.entry(key_end).or_default() += 1;
            (
                vec![start, (xm, start.1), (xm, end.1), end],
                Some((0, 1)),
            )
        } else {
            // Back-route (recycle/bypass) cleanly below the drawing row.
            let y_loop = (y_min - 8.0).max(fy1 + 42.0).min(start.1.min(end.1) - 24.0);
            let pts = vec![
                start,
                (start.0 + 12.0, start.1),
                (start.0 + 12.0, y_loop),
                (end.0 - 12.0, y_loop),
                (end.0 - 12.0, end.1),
                end,
            ];
            (pts, Some((2, 3)))
        };

        let r_idx = routed_lines.len();
        let lkey = tag_key(&line.tag);
        line_idx_map.entry(lkey).or_insert(r_idx);
        routed_lines.push(RoutedLine {
            index: li,
            tag: line.tag.trim().to_string(),
            from_key: fk,
            to_key: tk,
            class: cls,
            pts,
            valve_seg,
        });
    }

    for ((kx, ky), count) in split_tee_counts {
        if count >= 2 {
            junctions.push(((kx as f64) * 0.5, (ky as f64) * 0.5));
        }
    }

    // 5. Place inline and PSV valves along their host pipe segments.
    let mut valves_on_line: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let mut psv_on_line: BTreeMap<usize, Vec<usize>> = BTreeMap::new();

    let mut placed_valves: Vec<PlacedValve> = Vec::with_capacity(spec.valves.len());
    for (vi, v) in spec.valves.iter().enumerate() {
        let (kind, _) = ValveKind::parse(&v.kind);
        let mut host_ridx: Option<usize> = v
            .line_tag
            .as_deref()
            .map(tag_key)
            .and_then(|k| line_idx_map.get(&k).copied());

        if host_ridx.is_none()
            && let (Some(f), Some(t)) = (v.from.as_deref(), v.to.as_deref())
        {
            let fk = tag_key(f);
            let tk = tag_key(t);
            host_ridx = routed_lines
                .iter()
                .position(|rl| rl.from_key == fk && rl.to_key == tk);
        }

        let explicit = has_explicit_xy(v.x, v.y);
        let (cx, cy) = if explicit {
            (v.x.unwrap_or(0.0), v.y.unwrap_or(0.0))
        } else if let Some(&pt) = valve_pos.get(&tag_key(&v.tag)) {
            pt
        } else {
            (x_min + (vi as f64) * 20.0, y_mid)
        };

        if !explicit
            && !valve_pos.contains_key(&tag_key(&v.tag))
            && let Some(ri) = host_ridx
        {
            if kind == ValveKind::Psv {
                psv_on_line.entry(ri).or_default().push(vi);
            } else {
                valves_on_line.entry(ri).or_default().push(vi);
            }
        }

        placed_valves.push(PlacedValve {
            tag: v.tag.trim().to_string(),
            key: tag_key(&v.tag),
            kind,
            cx,
            cy,
            rot_deg: 0.0,
            spur_tap: None,
        });
    }

    for (ri, vis) in &valves_on_line {
        let Some(rl) = routed_lines.get(*ri) else {
            continue;
        };
        let (p1, p2) = host_segment(rl);
        let dx = p2.0 - p1.0;
        let dy = p2.1 - p1.1;
        let rot = if dx.abs() >= dy.abs() { 0.0 } else { 90.0 };
        let count = vis.len();
        for (k, &vi) in vis.iter().enumerate() {
            let t = if count == 1 {
                0.5
            } else {
                0.24 + 0.52 * ((k as f64) / ((count - 1) as f64))
            };
            if let Some(pv) = placed_valves.get_mut(vi) {
                pv.cx = p1.0 + dx * t;
                pv.cy = p1.1 + dy * t;
                pv.rot_deg = rot;
            }
        }
    }

    for (ri, vis) in &psv_on_line {
        let Some(rl) = routed_lines.get(*ri) else {
            continue;
        };
        let (p1, p2) = host_segment(rl);
        let dx = p2.0 - p1.0;
        let dy = p2.1 - p1.1;
        let count = vis.len();
        for (k, &vi) in vis.iter().enumerate() {
            let t = if count == 1 {
                0.76
            } else {
                0.60 + 0.25 * ((k as f64) / ((count - 1).max(1) as f64))
            };
            let tx = p1.0 + dx * t;
            let ty = p1.1 + dy * t;
            if let Some(pv) = placed_valves.get_mut(vi) {
                pv.cx = tx;
                pv.cy = ty + 11.0;
                pv.rot_deg = 0.0;
                pv.spur_tap = Some((tx, ty));
                junctions.push((tx, ty));
            }
        }
    }

    let mut valve_idx: BTreeMap<String, usize> = BTreeMap::new();
    for (i, pv) in placed_valves.iter().enumerate() {
        valve_idx.insert(pv.key.clone(), i);
    }

    // 6. Place ISA-5.1 instrument bubbles 22..28 mm above/below attachments with de-overlap.
    let mut placed_insts: Vec<PlacedInst> = Vec::with_capacity(spec.instruments.len());
    // Track how many instruments sit on the same line so we spread them out gently.
    let mut line_inst_count: BTreeMap<usize, usize> = BTreeMap::new();
    for ins in &spec.instruments {
        if let Some(att) = ins.attached_to.as_deref().map(tag_key)
            && let Some(&ri) = line_idx_map.get(&att)
        {
            *line_inst_count.entry(ri).or_default() += 1;
        }
    }
    let mut line_inst_seen: BTreeMap<usize, usize> = BTreeMap::new();

    let mut valve_has_controller: BTreeSet<String> = BTreeSet::new();
    for ins in &spec.instruments {
        if let Some(tv) = ins
            .target_valve
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            valve_has_controller.insert(tag_key(tv));
        }
    }

    for ins in &spec.instruments {
        let (func, loop_id) = ins.bubble_labels();
        let (mounting, _) = InstMounting::parse(&ins.mounting);
        let explicit = has_explicit_xy(ins.x, ins.y);
        let target_valve_key = ins
            .target_valve
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(tag_key);

        let mut tap: Option<(f64, f64)> = None;
        let (mut cx, mut cy) = if explicit {
            (ins.x.unwrap_or(0.0), ins.y.unwrap_or(0.0))
        } else {
            (x_min + 20.0, y_mid + INST_OFFSET_Y)
        };

        if let Some(att_raw) = ins.attached_to.as_deref().filter(|s| !s.trim().is_empty()) {
            let att = tag_key(att_raw);
            if let Some(&ri) = line_idx_map.get(&att) {
                let rl = &routed_lines[ri];
                let (p1, p2) = host_segment(rl);
                let total = line_inst_count.get(&ri).copied().unwrap_or(1);
                let seen = line_inst_seen.entry(ri).or_insert(0);
                let k = *seen;
                *seen += 1;
                let mut t = if total == 1 {
                    0.32
                } else {
                    0.22 + 0.56 * ((k as f64) / ((total - 1).max(1) as f64))
                };
                let mut tx = p1.0 + (p2.0 - p1.0) * t;
                let mut ty = p1.1 + (p2.1 - p1.1) * t;
                if (p2.0 - p1.0).abs() > 24.0 && !explicit {
                    for pv in &placed_valves {
                        if (pv.cy - ty).abs() < 8.0 && (pv.cx - tx).abs() < 9.0 {
                            t = if t <= 0.5 { 0.25 } else { 0.78 };
                            tx = p1.0 + (p2.0 - p1.0) * t;
                            ty = p1.1 + (p2.1 - p1.1) * t;
                        }
                    }
                }
                tap = Some((tx, ty));
                if !explicit {
                    cx = tx;
                    cy = ty + INST_OFFSET_Y;
                }
            } else if let Some(&ei) = equip_idx.get(&att) {
                let pe = &placed_equip[ei];
                let (hw, hh) = pe.kind.half_extents();
                let (tx, ty) = if !explicit || cy >= pe.cy + hh * 0.5 {
                    (pe.cx, pe.cy + hh)
                } else if cy <= pe.cy - hh * 0.5 {
                    (pe.cx, pe.cy - hh)
                } else if cx >= pe.cx {
                    (pe.cx + hw, pe.cy)
                } else {
                    (pe.cx - hw, pe.cy)
                };
                tap = Some((tx, ty));
                if !explicit {
                    cx = pe.cx;
                    cy = pe.cy + hh + 22.0;
                }
            } else if let Some(&vi) = valve_idx.get(&att) {
                let pv = &placed_valves[vi];
                let y_off = if pv.kind == ValveKind::Control {
                    CONTROL_STEM_H + CONTROL_DOME_R
                } else {
                    VALVE_HALF_H
                };
                tap = Some((pv.cx, pv.cy + y_off));
                if !explicit {
                    // Shift transmitter slightly left when a controller targets the same valve
                    // so the controller signal drops cleanly onto the dome without crossing.
                    cx = if valve_has_controller.contains(&att) {
                        pv.cx - 12.0
                    } else {
                        pv.cx
                    };
                    cy = pv.cy + INST_OFFSET_Y;
                }
            }
        }
        if !explicit && tap.is_none() {
            if let Some(ref tvk) = target_valve_key
                && let Some(&vi) = valve_idx.get(tvk)
            {
                let pv = &placed_valves[vi];
                // Place controller slightly right/above its target valve for clean L->R loops.
                cx = pv.cx + 12.0;
                cy = pv.cy + INST_OFFSET_Y + 2.0;
            } else {
                cx = (x_min + x_max) * 0.5;
                cy = y_max - 18.0;
            }
        }

        placed_insts.push(PlacedInst {
            tag: ins.tag.trim().to_string(),
            key: tag_key(&ins.tag),
            func,
            loop_id,
            mounting,
            cx,
            cy,
            tap,
        });
    }

    // Clamp auto-placed bubbles safely inside sheet frame & prevent equipment collisions.
    for (i, pi) in placed_insts.iter_mut().enumerate() {
        let explicit = spec
            .instruments
            .get(i)
            .is_some_and(|ins| has_explicit_xy(ins.x, ins.y));
        if explicit {
            continue;
        }
        let r = pi.mounting.outer_radius() + 3.0;
        pi.cx = pi.cx.clamp(fx1 + r, fx2 - r);
        pi.cy = pi.cy.clamp(fy1 + 44.0 + r, fy2 - r - 6.0);
        for pe in &placed_equip {
            let (hw, hh) = pe.kind.half_extents();
            if (pi.cx - pe.cx).abs() < hw + r + 2.0 && (pi.cy - pe.cy).abs() < hh + r + 2.0 {
                let above = pe.cy + hh + INST_OFFSET_Y - 3.0;
                let below = pe.cy - hh - INST_OFFSET_Y + 3.0;
                if above + r < fy2 - 4.0 {
                    pi.cy = above;
                } else if below - r > fy1 + 44.0 {
                    pi.cy = below;
                }
            }
        }
    }

    // Horizontal de-overlap pass across bubbles sharing a horizontal band (>= 19 mm spacing).
    deoverlap_instruments(&mut placed_insts, spec, fx1 + 10.0, fx2 - 10.0);

    let mut inst_idx: BTreeMap<String, usize> = BTreeMap::new();
    for (i, pi) in placed_insts.iter().enumerate() {
        inst_idx.insert(pi.key.clone(), i);
    }

    // 7. Route signal lines (electric / pneumatic) between instruments / valves.
    let mut explicit_sig_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    for (li, line) in spec.lines.iter().enumerate() {
        let (cls, _) = LineClass::parse(&line.line_class, line.signal.as_deref());
        if !cls.is_signal() {
            continue;
        }
        let fk = tag_key(&line.from);
        let tk = tag_key(&line.to);
        explicit_sig_pairs.insert((fk.clone(), tk.clone()));
        explicit_sig_pairs.insert((tk.clone(), fk.clone()));
        let src_pt = resolve_signal_endpoint(&fk, true, &placed_insts, &inst_idx, &placed_valves, &valve_idx, &placed_equip, &equip_idx);
        let dst_pt = resolve_signal_endpoint(&tk, false, &placed_insts, &inst_idx, &placed_valves, &valve_idx, &placed_equip, &equip_idx);
        let (Some(start), Some(end)) = (src_pt, dst_pt) else {
            continue;
        };

        let pts = if (start.1 - end.1).abs() < 1.5 || (start.0 - end.0).abs() < 1.5 {
            vec![start, end]
        } else {
            // Route horizontally from instrument out, then drop vertically onto valve dome top.
            if valve_idx.contains_key(&tk) {
                vec![start, (end.0, start.1), end]
            } else {
                let xm = (start.0 + end.0) * 0.5;
                vec![start, (xm, start.1), (xm, end.1), end]
            }
        };

        let r_idx = routed_lines.len();
        let lkey = tag_key(&line.tag);
        line_idx_map.entry(lkey).or_insert(r_idx);
        routed_lines.push(RoutedLine {
            index: li,
            tag: line.tag.trim().to_string(),
            from_key: fk,
            to_key: tk,
            class: cls,
            pts,
            valve_seg: None,
        });
    }

    // 7b. Synthesize dashed signal lines for every instrument with `target_valve`
    //     when no explicit signal line was declared in `spec.lines`.
    for ins in &spec.instruments {
        let Some(tv_raw) = ins.target_valve.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let fk = tag_key(&ins.tag);
        let tk = tag_key(tv_raw);
        if explicit_sig_pairs.contains(&(fk.clone(), tk.clone())) {
            continue;
        }
        let src_pt = resolve_signal_endpoint(&fk, true, &placed_insts, &inst_idx, &placed_valves, &valve_idx, &placed_equip, &equip_idx);
        let dst_pt = resolve_signal_endpoint(&tk, false, &placed_insts, &inst_idx, &placed_valves, &valve_idx, &placed_equip, &equip_idx);
        let (Some(start), Some(end)) = (src_pt, dst_pt) else {
            continue;
        };
        let pts = if (start.1 - end.1).abs() < 1.5 || (start.0 - end.0).abs() < 1.5 {
            vec![start, end]
        } else {
            vec![start, (end.0, start.1), end]
        };
        routed_lines.push(RoutedLine {
            index: usize::MAX,
            tag: format!("SIG-{fk}-{tk}"),
            from_key: fk,
            to_key: tk,
            class: LineClass::SignalElectric,
            pts,
            valve_seg: None,
        });
    }

    PidLayout {
        equip: placed_equip,
        equip_idx,
        ext_pos,
        lines: routed_lines,
        junctions,
        valves: placed_valves,
        instruments: placed_insts,
        inst_idx,
    }
}

fn filter_dag_edges(n: usize, edges: &[(usize, usize)], start_order: &[usize]) -> Vec<(usize, usize)> {
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &(u, v) in edges {
        if u < n && v < n && u != v {
            adj[u].push(v);
        }
    }
    // 0 = unvisited, 1 = on_stack, 2 = done
    let mut state = vec![0u8; n];
    let mut dag_edges = Vec::with_capacity(edges.len());
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for &root in start_order {
        if root >= n || state[root] != 0 {
            continue;
        }
        state[root] = 1;
        stack.push((root, 0));
        while let Some((u, next_i)) = stack.last_mut() {
            let u_val = *u;
            if let Some(&v) = adj[u_val].get(*next_i) {
                *next_i += 1;
                if state[v] == 1 {
                    continue;
                }
                dag_edges.push((u_val, v));
                if state[v] == 0 {
                    state[v] = 1;
                    stack.push((v, 0));
                }
            } else {
                state[u_val] = 2;
                stack.pop();
            }
        }
    }
    dag_edges
}

fn host_segment(rl: &RoutedLine) -> ((f64, f64), (f64, f64)) {
    if let Some((i, j)) = rl.valve_seg
        && let (Some(&a), Some(&b)) = (rl.pts.get(i), rl.pts.get(j))
    {
        return (a, b);
    }
    // Fallback to longest segment.
    let mut best = ((0.0, 0.0), (1.0, 0.0));
    let mut best_len = -1.0;
    for win in rl.pts.windows(2) {
        let len = ((win[1].0 - win[0].0).powi(2) + (win[1].1 - win[0].1).powi(2)).sqrt();
        if len > best_len {
            best_len = len;
            best = (win[0], win[1]);
        }
    }
    best
}

fn deoverlap_instruments(
    insts: &mut [PlacedInst],
    spec: &PidSpec,
    min_x: f64,
    max_x: f64,
) {
    let mut auto_indices: Vec<usize> = (0..insts.len())
        .filter(|&i| {
            !spec
                .instruments
                .get(i)
                .is_some_and(|ins| has_explicit_xy(ins.x, ins.y))
        })
        .collect();
    if auto_indices.len() < 2 {
        return;
    }

    // Multiple relaxation passes ensure tight clusters separate cleanly to >= INST_MIN_SPACING_X.
    for _ in 0..8 {
        auto_indices.sort_by(|&a, &b| insts[a].cx.total_cmp(&insts[b].cx));
        let mut changed = false;
        for pos_i in 0..auto_indices.len() {
            for pos_j in (pos_i + 1)..auto_indices.len() {
                let ia = auto_indices[pos_i];
                let ib = auto_indices[pos_j];
                let dy = (insts[ib].cy - insts[ia].cy).abs();
                if dy >= 15.0 {
                    continue;
                }
                let dx = insts[ib].cx - insts[ia].cx;
                if dx < INST_MIN_SPACING_X {
                    let push = (INST_MIN_SPACING_X - dx) * 0.5 + 0.2;
                    insts[ia].cx -= push;
                    insts[ib].cx += push;
                    changed = true;
                }
            }
        }
        for &idx in &auto_indices {
            insts[idx].cx = insts[idx].cx.clamp(min_x, max_x);
        }
        if !changed {
            break;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_signal_endpoint(
    key: &str,
    _is_source: bool,
    insts: &[PlacedInst],
    inst_idx: &BTreeMap<String, usize>,
    valves: &[PlacedValve],
    valve_idx: &BTreeMap<String, usize>,
    equip: &[PlacedEquip],
    equip_idx: &BTreeMap<String, usize>,
) -> Option<(f64, f64)> {
    if let Some(&ii) = inst_idx.get(key) {
        let pi = &insts[ii];
        return Some((pi.cx, pi.cy));
    }
    if let Some(&vi) = valve_idx.get(key) {
        let pv = &valves[vi];
        let y_top = if pv.kind == ValveKind::Control {
            pv.cy + CONTROL_STEM_H + CONTROL_DOME_R
        } else {
            pv.cy + VALVE_HALF_H
        };
        return Some((pv.cx, y_top));
    }
    if let Some(&ei) = equip_idx.get(key) {
        let pe = &equip[ei];
        return Some((pe.cx, pe.cy));
    }
    None
}

fn trim_segment_to_bubble(p_from: (f64, f64), p_to: (f64, f64), r: f64) -> (f64, f64) {
    let dx = p_to.0 - p_from.0;
    let dy = p_to.1 - p_from.1;
    let dist = (dx * dx + dy * dy).sqrt();
    if dist <= r + 1e-6 {
        return p_from;
    }
    (p_from.0 + (dx / dist) * r, p_from.1 + (dy / dist) * r)
}

// ---- DXF emission ----

/// Emits an `AC1015` ASCII DXF for `spec` and returns `(dxf_ascii, layer_names)`.
pub fn emit_pid_dxf(spec: &PidSpec) -> (String, Vec<String>) {
    let sheet = SheetSize::from_name(&spec.sheet);
    let mut doc = DxfDoc::new(sheet, PID_LAYERS);
    doc.set_dim_scale(2.5, 2.2, 0.8, 1.2);

    let meta = TitleBlockMeta {
        title: if spec.title.trim().is_empty() {
            "P&ID Diagram".to_string()
        } else {
            spec.title.trim().to_string()
        },
        drawing_no: if spec.drawing_no.trim().is_empty() {
            "PID-001".to_string()
        } else {
            spec.drawing_no.trim().to_string()
        },
        standard: if spec.standard.trim().is_empty() {
            default_standard()
        } else {
            spec.standard.trim().to_string()
        },
        scale: "NTS".to_string(),
        material_or_discipline: "Process / P&ID".to_string(),
        revision: if spec.revision.trim().is_empty() {
            "0".to_string()
        } else {
            spec.revision.trim().to_string()
        },
        author: spec.author.clone().unwrap_or_else(|| "Agent".to_string()),
        date: spec.date.clone().unwrap_or_else(|| "2026".to_string()),
    };
    doc.draw_iso_frame_and_titleblock(&meta);

    // Subtle sheet header label in top-left of inner frame.
    let (fx1, _, fx2, fy2) = doc.drawing_area();
    doc.text(
        "PID-TEXT",
        fx1 + 4.0,
        fy2 - 5.5,
        3.2,
        &format!("{}  |  {}", meta.drawing_no, meta.title),
        0,
        2,
    );
    doc.text(
        "PID-TEXT",
        fx2 - 4.0,
        fy2 - 5.5,
        2.0,
        &format!("STD: {}", meta.standard),
        2,
        2,
    );

    let layout = compute_layout(spec, sheet);

    // 1. Process & utility piping first (under valves/symbols).
    for rl in &layout.lines {
        if rl.class.is_signal() {
            continue;
        }
        let layer = if rl.class == LineClass::Process {
            "PID-PIPE-MAIN"
        } else {
            "PID-PIPE-MINOR"
        };
        if rl.class == LineClass::Utility {
            doc.polyline_lt(layer, "DASHDOT", &rl.pts, false);
        } else {
            doc.polyline(layer, &rl.pts, false);
        }

        // Flow arrowheads on every segment >= 10 mm.
        for win in rl.pts.windows(2) {
            let (x1, y1) = win[0];
            let (x2, y2) = win[1];
            let dx = x2 - x1;
            let dy = y2 - y1;
            let len = (dx * dx + dy * dy).sqrt();
            if len >= 10.0 {
                // Place arrowhead slightly off-center when inline valves sit at 0.5.
                let frac = if len >= 30.0 { 0.30 } else { 0.55 };
                let tip_x = x1 + dx * frac + (dx / len) * 1.4;
                let tip_y = y1 + dy * frac + (dy / len) * 1.4;
                doc.arrow_head(layer, tip_x, tip_y, dx, dy, 3.2, 1.8);
            }
        }

        // Line tag callout along host segment.
        if let Some(orig) = spec.lines.get(rl.index) {
            let (p1, p2) = host_segment(rl);
            let seg_len = ((p2.0 - p1.0).powi(2) + (p2.1 - p1.1).powi(2)).sqrt();
            if seg_len >= 18.0 && !rl.tag.is_empty() {
                let mut callout = rl.tag.clone();
                if let Some(sz) = orig.size.as_deref().filter(|s| !s.trim().is_empty())
                    && !has_size_prefix(&rl.tag, sz)
                {
                    callout = format!("{sz}-{callout}");
                }
                callout = truncate_chars(&callout, 20);
                let mx = (p1.0 + p2.0) * 0.5;
                let my = (p1.1 + p2.1) * 0.5;
                if (p2.0 - p1.0).abs() >= (p2.1 - p1.1).abs() {
                    doc.text("PID-TEXT", mx, my - 3.6, 1.65, &callout, 1, 2);
                } else {
                    doc.text_rot("PID-TEXT", mx - 2.8, my, 1.65, &callout, 90.0, 1, 2);
                }
            }
        }
    }

    // Junction dots at tees / manifolds / PSV spurs.
    for &(jx, jy) in &layout.junctions {
        doc.filled_dot("PID-PIPE-MAIN", jx, jy, 1.0);
    }

    // 2. External boundary stub arrows & labels.
    for (ext_key, &(ex, ey)) in &layout.ext_pos {
        let is_in = layout.lines.iter().any(|rl| rl.from_key == *ext_key);
        let label = layout
            .lines
            .iter()
            .find_map(|rl| {
                let orig = spec.lines.get(rl.index)?;
                if rl.from_key == *ext_key {
                    Some(orig.from.trim().to_string())
                } else if rl.to_key == *ext_key {
                    Some(orig.to.trim().to_string())
                } else {
                    None
                }
            })
            .unwrap_or_else(|| ext_key.clone());

        if is_utility_stub(&label) {
            doc.rect("PID-PIPE-MINOR", ex - 7.0, ey - 2.5, ex + 7.0, ey + 2.5);
            doc.text("PID-TEXT", ex, ey, 1.75, &truncate_chars(&label, 10), 1, 2);
        } else {
            // Classic ISA/ISO off-page arrow flag.
            let pts = if is_in {
                vec![
                    (ex - 14.0, ey - 3.2),
                    (ex - 3.0, ey - 3.2),
                    (ex, ey),
                    (ex - 3.0, ey + 3.2),
                    (ex - 14.0, ey + 3.2),
                ]
            } else {
                vec![
                    (ex, ey - 3.2),
                    (ex + 11.0, ey - 3.2),
                    (ex + 14.0, ey),
                    (ex + 11.0, ey + 3.2),
                    (ex, ey + 3.2),
                ]
            };
            doc.polyline("PID-PIPE-MAIN", &pts, true);
            let tx = if is_in { ex - 8.2 } else { ex + 6.2 };
            doc.text("PID-TEXT", tx, ey, 1.7, &truncate_chars(&label, 9), 1, 2);
        }
    }

    // 3. Equipment symbols + tag & description labels.
    for (i, pe) in layout.equip.iter().enumerate() {
        draw_equipment(&mut doc, pe.kind, pe.cx, pe.cy);
        let (_, hh) = pe.kind.half_extents();
        doc.text("PID-TEXT", pe.cx, pe.cy - hh - 3.6, 2.5, &pe.tag, 1, 2);
        if let Some(orig) = spec.equipment.get(i) {
            let nm = orig.display_name();
            if !nm.is_empty() {
                doc.text(
                    "PID-TEXT",
                    pe.cx,
                    pe.cy - hh - 6.8,
                    1.75,
                    &truncate_chars(nm, 28),
                    1,
                    2,
                );
            }
        }
    }

    // 4. Inline & PSV valves.
    for pv in &layout.valves {
        if let Some((tx, ty)) = pv.spur_tap {
            doc.line("PID-PIPE-MAIN", tx, ty, pv.cx, pv.cy - 3.0);
        }
        draw_valve(&mut doc, pv.kind, pv.cx, pv.cy, pv.rot_deg);
        let (lbl_x, lbl_y) = if pv.kind == ValveKind::Psv {
            (pv.cx + 7.5, pv.cy + 1.5)
        } else if (pv.rot_deg - 90.0).abs() < 1.0 {
            (pv.cx + 6.5, pv.cy)
        } else {
            (pv.cx, pv.cy - 5.8)
        };
        let h_align = if pv.kind == ValveKind::Psv || (pv.rot_deg - 90.0).abs() < 1.0 {
            0
        } else {
            1
        };
        doc.text("PID-TEXT", lbl_x, lbl_y, 1.85, &pv.tag, h_align, 2);
    }

    // 5. Signal lines (trimmed cleanly to bubble rims).
    for rl in &layout.lines {
        if !rl.class.is_signal() || rl.pts.len() < 2 {
            continue;
        }
        let mut pts = rl.pts.clone();
        if let Some(&ii) = layout.inst_idx.get(&rl.from_key) {
            let r = layout.instruments[ii].mounting.outer_radius();
            let p1 = pts[1];
            pts[0] = trim_segment_to_bubble(pts[0], p1, r);
        }
        let last = pts.len() - 1;
        if let Some(&ii) = layout.inst_idx.get(&rl.to_key) {
            let r = layout.instruments[ii].mounting.outer_radius();
            let prev = pts[last - 1];
            pts[last] = trim_segment_to_bubble(pts[last], prev, r);
        }

        let is_electric = rl.class == LineClass::SignalElectric;
        let lt = if is_electric { "DASHED" } else { "CONTINUOUS" };
        doc.polyline_lt("PID-SIGNAL", lt, &pts, false);

        // Draw slash ticks (single for electric, double for pneumatic) + subtle terminal arrow.
        for win in pts.windows(2) {
            let (x1, y1) = win[0];
            let (x2, y2) = win[1];
            let dx = x2 - x1;
            let dy = y2 - y1;
            let len = (dx * dx + dy * dy).sqrt();
            if len < 8.0 {
                continue;
            }
            let ux = dx / len;
            let uy = dy / len;
            let px = -uy;
            let py = ux;
            let n_ticks = ((len / 14.0).floor() as usize).clamp(1, 5);
            for t_i in 0..n_ticks {
                let frac = ((t_i + 1) as f64) / ((n_ticks + 1) as f64);
                let mx = x1 + dx * frac;
                let my = y1 + dy * frac;
                draw_signal_tick(&mut doc, mx, my, ux, uy, px, py, !is_electric);
            }
        }
        if let (Some(&prev), Some(&end)) = (pts.get(last.saturating_sub(1)), pts.get(last)) {
            doc.arrow_head("PID-SIGNAL", end.0, end.1, end.0 - prev.0, end.1 - prev.1, 2.4, 1.4);
        }
    }

    // 6. Instrument tap leaders + ISA-5.1 bubbles.
    for pi in &layout.instruments {
        if let Some((tx, ty)) = pi.tap {
            let r = pi.mounting.outer_radius();
            let edge = trim_segment_to_bubble((pi.cx, pi.cy), (tx, ty), r);
            doc.line("PID-INST", tx, ty, edge.0, edge.1);
            doc.filled_dot("PID-INST", tx, ty, 0.7);
        }
        draw_instrument_bubble(&mut doc, pi.mounting, pi.cx, pi.cy, &pi.func, &pi.loop_id);
    }

    // 7. Compact Legend strip above titleblock (A3/A2).
    if sheet != SheetSize::A4 {
        draw_pid_legend(&mut doc);
    }

    // 8. Equipment + Instrument/Valve Schedule Table (bottom-left, never overlapping titleblock).
    if spec.show_schedule {
        draw_pid_schedules(&mut doc, spec);
    }

    (doc.finish(), doc.layer_names())
}

fn has_size_prefix(tag: &str, sz: &str) -> bool {
    let t = tag.trim().to_ascii_uppercase();
    let s = sz.trim().to_ascii_uppercase();
    if s.is_empty() {
        return true;
    }
    t.starts_with(&format!("{s}-"))
        || t.starts_with(&format!("{s}\"-"))
        || t.starts_with(&format!("DN{s}-"))
        || t.starts_with(&format!("{s} "))
}

fn draw_signal_tick(
    doc: &mut DxfDoc,
    mx: f64,
    my: f64,
    ux: f64,
    uy: f64,
    px: f64,
    py: f64,
    double: bool,
) {
    let half = 1.6;
    if double {
        for off in [-0.9_f64, 0.9_f64] {
            let cx = mx + ux * off;
            let cy = my + uy * off;
            doc.line(
                "PID-SIGNAL",
                cx - px * half - ux * 0.7,
                cy - py * half - uy * 0.7,
                cx + px * half + ux * 0.7,
                cy + py * half + uy * 0.7,
            );
        }
    } else {
        doc.line(
            "PID-SIGNAL",
            mx - px * half - ux * 0.7,
            my - py * half - uy * 0.7,
            mx + px * half + ux * 0.7,
            my + py * half + uy * 0.7,
        );
    }
}

fn draw_equipment(doc: &mut DxfDoc, kind: EquipKind, cx: f64, cy: f64) {
    let l = "PID-EQUIP";
    match kind {
        EquipKind::Tank => {
            // Flat-bottom cylindrical storage tank with shallow dome roof & liquid level.
            let hw = 11.0;
            let y_bot = cy - 14.0;
            let y_top = cy + 12.0;
            doc.polyline(
                l,
                &[(cx - hw, y_top), (cx - hw, y_bot), (cx + hw, y_bot), (cx + hw, y_top)],
                false,
            );
            doc.arc(l, cx, y_top - 10.2, 15.0, 42.8, 137.2);
            doc.line(l, cx - hw, y_top, cx + hw, y_top);
            // Support base line.
            doc.line(l, cx - hw - 1.5, y_bot, cx + hw + 1.5, y_bot);
            // Subtle liquid level line.
            doc.line_lt(l, "DASHED", cx - hw + 1.5, cy + 1.5, cx + hw - 1.5, cy + 1.5);
        }
        EquipKind::VesselVertical => {
            let hw = 9.0;
            let y_bot = cy - 11.0;
            let y_top = cy + 11.0;
            doc.line(l, cx - hw, y_bot, cx - hw, y_top);
            doc.line(l, cx + hw, y_bot, cx + hw, y_top);
            doc.arc(l, cx, y_top, hw, 0.0, 180.0);
            doc.arc(l, cx, y_bot, hw, 180.0, 360.0);
            // Skirt legs.
            doc.line(l, cx - hw + 1.0, y_bot - 4.0, cx - hw + 1.0, y_bot - 9.0);
            doc.line(l, cx + hw - 1.0, y_bot - 4.0, cx + hw - 1.0, y_bot - 9.0);
        }
        EquipKind::VesselHorizontal => {
            let hl = 12.0;
            let r = 8.0;
            doc.line(l, cx - hl, cy + r, cx + hl, cy + r);
            doc.line(l, cx - hl, cy - r, cx + hl, cy - r);
            doc.arc(l, cx - hl, cy, r, 90.0, 270.0);
            doc.arc(l, cx + hl, cy, r, 270.0, 90.0);
            // Saddle supports.
            doc.line(l, cx - hl + 3.0, cy - r, cx - hl + 3.0, cy - r - 3.5);
            doc.line(l, cx + hl - 3.0, cy - r, cx + hl - 3.0, cy - r - 3.5);
            doc.line(l, cx - hl, cy - r - 3.5, cx - hl + 6.0, cy - r - 3.5);
            doc.line(l, cx + hl - 6.0, cy - r - 3.5, cx + hl, cy - r - 3.5);
        }
        EquipKind::Pump => {
            let r = 8.5;
            doc.circle(l, cx, cy, r);
            // Suction nozzle (left) and tangential top-right discharge nozzle.
            doc.line(l, cx - 11.5, cy, cx - r, cy);
            doc.line(l, cx, cy + r, cx + 11.5, cy + r);
            // Internal impeller triangle pointing toward discharge.
            doc.triangle(l, (cx - 4.5, cy - 4.0), (cx - 4.5, cy + 4.0), (cx + 5.5, cy), true);
            // Base support triangle.
            doc.triangle(l, (cx - 5.2, cy - r + 1.0), (cx + 5.2, cy - r + 1.0), (cx, cy - r - 3.5), false);
            doc.line(l, cx - 6.8, cy - 12.0, cx + 6.8, cy - 12.0);
            doc.line(l, cx - 4.2, cy - r + 0.5, cx - 6.2, cy - 12.0);
            doc.line(l, cx + 4.2, cy - r + 0.5, cx + 6.2, cy - 12.0);
        }
        EquipKind::Compressor => {
            let r = 9.5;
            doc.circle(l, cx, cy, r);
            doc.line(l, cx - 11.5, cy, cx - r, cy);
            doc.line(l, cx + r, cy, cx + 11.5, cy);
            // Converging rotor lines (ISO 10628 compressor symbol).
            doc.line(l, cx - 6.0, cy + 7.2, cx + 7.2, cy + 3.2);
            doc.line(l, cx - 6.0, cy - 7.2, cx + 7.2, cy - 3.2);
            doc.line(l, cx - 6.8, cy - 12.0, cx + 6.8, cy - 12.0);
            doc.line(l, cx - 4.0, cy - r + 0.8, cx - 6.0, cy - 12.0);
            doc.line(l, cx + 4.0, cy - r + 0.8, cx + 6.0, cy - 12.0);
        }
        EquipKind::HeatExchanger => {
            let r = 10.0;
            doc.circle(l, cx, cy, r);
            // Short process & utility nozzle stubs.
            doc.line(l, cx - 11.5, cy, cx - r, cy);
            doc.line(l, cx + r, cy, cx + 11.5, cy);
            doc.line(l, cx, cy + r, cx, cy + 11.5);
            doc.line(l, cx, cy - r, cx, cy - 11.5);
            // Crisp internal zig-zag coil (classic ISO 10628 HX symbol).
            doc.polyline(
                l,
                &[
                    (cx - r, cy),
                    (cx - 5.8, cy),
                    (cx - 3.2, cy + 5.2),
                    (cx, cy - 5.2),
                    (cx + 3.2, cy + 5.2),
                    (cx + 5.8, cy),
                    (cx + r, cy),
                ],
                false,
            );
        }
        EquipKind::Column => {
            let hw = 8.0;
            let y_bot = cy - 17.0;
            let y_top = cy + 17.0;
            doc.line(l, cx - hw, y_bot, cx - hw, y_top);
            doc.line(l, cx + hw, y_bot, cx + hw, y_top);
            doc.arc(l, cx, y_top, hw, 0.0, 180.0);
            doc.arc(l, cx, y_bot, hw, 180.0, 360.0);
            // Alternating tray lines inside column.
            for k in 0..5 {
                let ty = y_bot + 5.5 + (k as f64) * 5.6;
                if k % 2 == 0 {
                    doc.line(l, cx - hw + 0.3, ty, cx + hw - 3.2, ty);
                } else {
                    doc.line(l, cx - hw + 3.2, ty, cx + hw - 0.3, ty);
                }
            }
        }
        EquipKind::Filter => {
            let hw = 8.0;
            let y_bot = cy - 8.5;
            let y_top = cy + 11.0;
            doc.rect(l, cx - hw, y_bot, cx + hw, y_top);
            // Bottom cone hopper.
            doc.polyline(
                l,
                &[(cx - hw, y_bot), (cx, cy - 14.0), (cx + hw, y_bot)],
                false,
            );
            // Internal filter element diagonal dashed line.
            doc.line_lt(l, "DASHED", cx - hw + 1.0, y_top - 1.5, cx + hw - 1.0, y_bot + 1.5);
        }
        EquipKind::Reactor => {
            let hw = 10.0;
            let y_bot = cy - 10.0;
            let y_top = cy + 10.0;
            doc.line(l, cx - hw, y_bot, cx - hw, y_top);
            doc.line(l, cx + hw, y_bot, cx + hw, y_top);
            doc.arc(l, cx, y_top, hw, 0.0, 180.0);
            doc.arc(l, cx, y_bot, hw, 180.0, 360.0);
            // Agitator shaft + impeller blades + drive motor.
            doc.line(l, cx, cy + 18.0, cx, cy - 6.0);
            doc.line(l, cx - 5.5, cy - 3.5, cx + 5.5, cy - 7.5);
            doc.line(l, cx - 5.5, cy - 7.5, cx + 5.5, cy - 3.5);
            doc.rect(l, cx - 2.4, cy + 18.0, cx + 2.4, cy + 21.5);
        }
        EquipKind::Mixer => {
            let r = 8.5;
            doc.circle(l, cx, cy, r);
            doc.line(l, cx - 10.0, cy, cx - r, cy);
            doc.line(l, cx + r, cy, cx + 10.0, cy);
            doc.line(l, cx, cy + 14.0, cx, cy - 5.0);
            doc.triangle(l, (cx - 4.8, cy - 2.0), (cx - 4.8, cy + 2.0), (cx, cy), true);
            doc.triangle(l, (cx + 4.8, cy - 2.0), (cx + 4.8, cy + 2.0), (cx, cy), true);
            doc.rect(l, cx - 2.2, cy + 11.2, cx + 2.2, cy + 14.2);
        }
    }
}

fn rot_pt(cx: f64, cy: f64, lx: f64, ly: f64, rot_rad: f64) -> (f64, f64) {
    let c = rot_rad.cos();
    let s = rot_rad.sin();
    (cx + lx * c - ly * s, cy + lx * s + ly * c)
}

fn draw_valve(doc: &mut DxfDoc, kind: ValveKind, cx: f64, cy: f64, rot_deg: f64) {
    let l = "PID-VALVE";
    let rad = rot_deg * PI / 180.0;
    let rp = |lx: f64, ly: f64| rot_pt(cx, cy, lx, ly, rad);
    let hl = VALVE_HALF_LEN;
    let hh = VALVE_HALF_H;

    let draw_bowtie = |d: &mut DxfDoc| {
        d.triangle(l, rp(-hl, -hh), rp(-hl, hh), rp(0.0, 0.0), true);
        d.triangle(l, rp(hl, -hh), rp(hl, hh), rp(0.0, 0.0), true);
    };

    match kind {
        ValveKind::Gate => {
            draw_bowtie(doc);
        }
        ValveKind::Globe => {
            draw_bowtie(doc);
            doc.filled_dot(l, cx, cy, 1.35);
        }
        ValveKind::Ball => {
            draw_bowtie(doc);
            doc.circle(l, cx, cy, 1.9);
        }
        ValveKind::Butterfly => {
            doc.line(l, rp(-hl, -hh).0, rp(-hl, -hh).1, rp(-hl, hh).0, rp(-hl, hh).1);
            doc.line(l, rp(hl, -hh).0, rp(hl, -hh).1, rp(hl, hh).0, rp(hl, hh).1);
            doc.line(l, rp(-hl, -hh).0, rp(-hl, -hh).1, rp(hl, hh).0, rp(hl, hh).1);
            doc.circle(l, cx, cy, 1.15);
        }
        ValveKind::Check => {
            doc.triangle(l, rp(-hl, -hh), rp(-hl, hh), rp(hl * 0.75, 0.0), true);
            let b1 = rp(hl * 0.85, -hh);
            let b2 = rp(hl * 0.85, hh);
            doc.line(l, b1.0, b1.1, b2.0, b2.1);
        }
        ValveKind::Control => {
            draw_bowtie(doc);
            // Stem + pneumatic diaphragm actuator dome always pointing upward.
            doc.line(l, cx, cy, cx, cy + CONTROL_STEM_H);
            doc.arc(l, cx, cy + CONTROL_STEM_H, CONTROL_DOME_R, 0.0, 180.0);
            doc.line(
                l,
                cx - CONTROL_DOME_R,
                cy + CONTROL_STEM_H,
                cx + CONTROL_DOME_R,
                cy + CONTROL_STEM_H,
            );
        }
        ValveKind::Psv => {
            // Right-angle spring relief valve: inlet from bottom, discharge right.
            doc.triangle(l, (cx - 2.6, cy - 3.6), (cx + 2.6, cy - 3.6), (cx, cy), true);
            doc.triangle(l, (cx + 3.8, cy - 2.6), (cx + 3.8, cy + 2.6), (cx, cy), true);
            // Spring zig-zag above vertex.
            doc.polyline(
                l,
                &[
                    (cx, cy),
                    (cx, cy + 2.0),
                    (cx - 1.7, cy + 2.9),
                    (cx + 1.7, cy + 4.1),
                    (cx - 1.7, cy + 5.3),
                    (cx + 1.7, cy + 6.5),
                    (cx, cy + 7.4),
                    (cx, cy + 8.8),
                ],
                false,
            );
            doc.line(l, cx - 2.4, cy + 8.8, cx + 2.4, cy + 8.8);
            // Discharge vent stub arrow.
            doc.line(l, cx + 3.8, cy, cx + 8.5, cy);
            doc.arrow_head(l, cx + 8.5, cy, 1.0, 0.0, 2.4, 1.3);
        }
        ValveKind::ThreeWay => {
            draw_bowtie(doc);
            doc.triangle(l, rp(-hh, -hl), rp(hh, -hl), rp(0.0, 0.0), true);
        }
    }
}

fn draw_instrument_bubble(
    doc: &mut DxfDoc,
    mounting: InstMounting,
    cx: f64,
    cy: f64,
    func: &str,
    loop_id: &str,
) {
    let l = "PID-INST";
    let r = INST_BUBBLE_RADIUS;
    doc.circle(l, cx, cy, r);

    match mounting {
        InstMounting::Field => {}
        InstMounting::LocalPanel => {
            doc.line(l, cx - r, cy, cx + r, cy);
        }
        InstMounting::Dcs => {
            doc.rect(l, cx - r, cy - r, cx + r, cy + r);
            doc.line(l, cx - r, cy, cx + r, cy);
        }
        InstMounting::Sis => {
            let dr = r * 1.28;
            doc.diamond(l, cx, cy, dr, dr);
            doc.line(l, cx - r, cy, cx + r, cy);
        }
    }

    if !func.is_empty() {
        doc.text("PID-TEXT", cx, cy + 2.25, 2.25, &truncate_chars(func, 5), 1, 2);
    }
    if !loop_id.is_empty() {
        doc.text(
            "PID-TEXT",
            cx,
            cy - 2.25,
            2.15,
            &truncate_chars(loop_id, 6),
            1,
            2,
        );
    }
}

fn draw_pid_legend(doc: &mut DxfDoc) {
    let (tx1, _, tx2, ty2) = doc.titleblock_rect();
    let y1 = ty2 + 3.0;
    let y2 = y1 + 17.5;
    doc.rect("PID-TABLE", tx1, y1, tx2, y2);
    doc.text("PID-TEXT", tx1 + 3.0, y2 - 3.0, 1.8, "LINE LEGEND (ISA-5.1)", 0, 2);

    let col2 = tx1 + (tx2 - tx1) * 0.50;
    let items = [
        (tx1 + 3.0, y2 - 7.5, "PID-PIPE-MAIN", "CONTINUOUS", false, "Process Pipe"),
        (col2 + 2.0, y2 - 7.5, "PID-PIPE-MINOR", "DASHDOT", false, "Utility Pipe"),
        (tx1 + 3.0, y2 - 12.8, "PID-SIGNAL", "DASHED", true, "Electric 4-20mA"),
        (col2 + 2.0, y2 - 12.8, "PID-SIGNAL", "CONTINUOUS", true, "Pneumatic 3-15psi"),
    ];
    for (idx, &(sx, sy, layer, lt, is_sig, label)) in items.iter().enumerate() {
        doc.line_lt(layer, lt, sx, sy, sx + 15.0, sy);
        if is_sig {
            draw_signal_tick(doc, sx + 7.5, sy, 1.0, 0.0, 0.0, 1.0, idx == 3);
        } else {
            doc.arrow_head(layer, sx + 10.5, sy, 1.0, 0.0, 2.2, 1.2);
        }
        doc.text("PID-TEXT", sx + 18.0, sy, 1.65, label, 0, 2);
    }
}

fn draw_pid_schedules(doc: &mut DxfDoc, spec: &PidSpec) {
    let (fx1, fy1, _, _) = doc.drawing_area();
    let (tb_x1, _, _, _) = doc.titleblock_rect();
    let avail_w = (tb_x1 - 6.0) - (fx1 + 4.0);
    if avail_w < 80.0 {
        return;
    }

    let x_left = fx1 + 4.0;
    let y_bottom_anchor = fy1 + 4.0;
    let max_top = (105.0_f64 - 12.0).max(y_bottom_anchor + 36.0);
    let max_rows = 12usize;

    if avail_w >= 210.0 {
        // Side-by-side Equipment + Instrument/Valve tables (A3 / A2).
        let eq_cols = [22.0, 26.0, 62.0];
        let mut eq_rows: Vec<Vec<String>> = spec
            .equipment
            .iter()
            .take(max_rows)
            .map(|eq| {
                let (k, _) = EquipKind::parse(&eq.kind);
                vec![
                    eq.tag.trim().to_string(),
                    k.short_label().to_string(),
                    truncate_chars(eq.display_name(), 30),
                ]
            })
            .collect();
        if spec.equipment.len() > max_rows {
            eq_rows.push(vec![
                "...".to_string(),
                "".to_string(),
                format!("+{} more", spec.equipment.len() - max_rows),
            ]);
        }

        let mut iv_rows: Vec<Vec<String>> = Vec::new();
        for v in &spec.valves {
            let (vk, _) = ValveKind::parse(&v.kind);
            iv_rows.push(vec![
                v.tag.trim().to_string(),
                vk.short_label().to_string(),
                v.line_tag.as_deref().unwrap_or("-").trim().to_string(),
                "Inline".to_string(),
            ]);
        }
        for ins in &spec.instruments {
            let (m, _) = InstMounting::parse(&ins.mounting);
            let (func, loop_id) = ins.bubble_labels();
            iv_rows.push(vec![
                ins.tag.trim().to_string(),
                truncate_chars(&func, 10),
                if loop_id.is_empty() {
                    "-".to_string()
                } else {
                    loop_id
                },
                m.short_label().to_string(),
            ]);
        }
        let total_iv = iv_rows.len();
        if total_iv > max_rows {
            iv_rows.truncate(max_rows);
            iv_rows.push(vec![
                "...".to_string(),
                "".to_string(),
                "".to_string(),
                format!("+{} more", total_iv - max_rows),
            ]);
        }

        let row_h = 4.4_f64;
        let eq_h = (eq_rows.len() as f64 + 2.15) * row_h;
        let iv_h = (iv_rows.len() as f64 + 2.15) * row_h;
        let max_h = eq_h.max(iv_h).min(max_top - y_bottom_anchor);
        let eff_row_h = (row_h * ((max_top - y_bottom_anchor) / eq_h.max(iv_h).max(1.0)))
            .clamp(3.2, row_h);
        let y_top = y_bottom_anchor + max_h;

        if !eq_rows.is_empty() {
            doc.draw_schedule_table(
                "PID-TABLE",
                "PID-TEXT",
                x_left,
                y_top,
                &eq_cols,
                eff_row_h,
                "EQUIPMENT SCHEDULE",
                &["TAG", "TYPE", "DESCRIPTION"],
                &eq_rows,
            );
        }

        let iv_x = x_left + eq_cols.iter().sum::<f64>() + 6.0;
        let iv_cols = [22.0, 22.0, 38.0, 28.0];
        if !iv_rows.is_empty() {
            doc.draw_schedule_table(
                "PID-TABLE",
                "PID-TEXT",
                iv_x,
                y_top,
                &iv_cols,
                eff_row_h,
                "VALVE & INSTRUMENT SCHEDULE",
                &["TAG", "TYPE", "LINE / LOOP", "MOUNT"],
                &iv_rows,
            );
        }
    } else {
        // Compact single combined table for A4.
        let mut rows: Vec<Vec<String>> = Vec::new();
        for eq in &spec.equipment {
            let (k, _) = EquipKind::parse(&eq.kind);
            rows.push(vec![
                eq.tag.trim().to_string(),
                "EQUIP".to_string(),
                k.short_label().to_string(),
                truncate_chars(eq.display_name(), 18),
            ]);
        }
        for v in &spec.valves {
            let (vk, _) = ValveKind::parse(&v.kind);
            rows.push(vec![
                v.tag.trim().to_string(),
                "VALVE".to_string(),
                vk.short_label().to_string(),
                truncate_chars(v.line_tag.as_deref().unwrap_or("-"), 16),
            ]);
        }
        for ins in &spec.instruments {
            let (m, _) = InstMounting::parse(&ins.mounting);
            rows.push(vec![
                ins.tag.trim().to_string(),
                "INST".to_string(),
                m.short_label().to_string(),
                truncate_chars(&ins.loop_id, 12),
            ]);
        }
        let max_a4 = 8usize;
        if rows.len() > max_a4 {
            let extra = rows.len() - max_a4;
            rows.truncate(max_a4);
            rows.push(vec!["...".to_string(), "".to_string(), "".to_string(), format!("+{extra}")]);
        }
        if !rows.is_empty() {
            let cols = [24.0, 20.0, 26.0, 52.0];
            let row_h = 3.8;
            let y_top = (y_bottom_anchor + (rows.len() as f64 + 2.15) * row_h)
                .min(max_top);
            doc.draw_schedule_table(
                "PID-TABLE",
                "PID-TEXT",
                x_left,
                y_top,
                &cols,
                row_h,
                "EQUIPMENT / VALVE / INSTRUMENT LIST",
                &["TAG", "CAT.", "TYPE", "DETAIL"],
                &rows,
            );
        }
    }
}

// ---- Built-in sample ----

/// Returns a canonical sample P&ID: tank feeding parallel pumps `P-101A`/`P-101B`,
/// heat exchanger `E-101`, control valve `FCV-101`, relief `PSV-101`, and `FIC-101` loop.
pub fn sample_pump_loop_pid() -> PidSpec {
    PidSpec {
        schema_version: 1,
        title: "Feed Pump & Heat Exchanger Loop".to_string(),
        drawing_no: "PID-101".to_string(),
        sheet: "A3".to_string(),
        standard: "ISA-5.1 / ISO 10628".to_string(),
        revision: "0".to_string(),
        author: Some("Enterprise AI".to_string()),
        date: Some("2026".to_string()),
        equipment: vec![
            PidEquipment {
                tag: "T-101".to_string(),
                kind: "tank".to_string(),
                name: Some("Feed Tank".to_string()),
                label: None,
                spec: None,
                x: None,
                y: None,
            },
            PidEquipment {
                tag: "P-101A".to_string(),
                kind: "pump".to_string(),
                name: Some("Feed Pump A".to_string()),
                label: None,
                spec: None,
                x: None,
                y: None,
            },
            PidEquipment {
                tag: "P-101B".to_string(),
                kind: "pump".to_string(),
                name: Some("Feed Pump B (Standby)".to_string()),
                label: None,
                spec: None,
                x: None,
                y: None,
            },
            PidEquipment {
                tag: "E-101".to_string(),
                kind: "heat_exchanger".to_string(),
                name: Some("Cooler / HX".to_string()),
                label: None,
                spec: None,
                x: None,
                y: None,
            },
        ],
        valves: vec![
            PidValve {
                tag: "HV-101A".to_string(),
                kind: "gate".to_string(),
                line_tag: Some("100-P-101-A1".to_string()),
                from: None,
                to: None,
                size: Some("DN100".to_string()),
                label: None,
                x: None,
                y: None,
            },
            PidValve {
                tag: "CV-101A".to_string(),
                kind: "check".to_string(),
                line_tag: Some("100-P-102-A1".to_string()),
                from: None,
                to: None,
                size: Some("DN100".to_string()),
                label: None,
                x: None,
                y: None,
            },
            PidValve {
                tag: "FCV-101".to_string(),
                kind: "control".to_string(),
                line_tag: Some("100-P-103-A1".to_string()),
                from: None,
                to: None,
                size: Some("DN100".to_string()),
                label: None,
                x: None,
                y: None,
            },
            PidValve {
                tag: "PSV-101".to_string(),
                kind: "psv".to_string(),
                line_tag: Some("100-P-102-A1".to_string()),
                from: None,
                to: None,
                size: Some("DN50".to_string()),
                label: None,
                x: None,
                y: None,
            },
        ],
        instruments: vec![
            PidInstrument {
                tag: "FT-101".to_string(),
                function: "FT".to_string(),
                loop_id: "101".to_string(),
                mounting: "field".to_string(),
                attached_to: Some("100-P-103-A1".to_string()),
                target_valve: None,
                name: Some("Flow Transmitter".to_string()),
                x: None,
                y: None,
            },
            PidInstrument {
                tag: "FIC-101".to_string(),
                function: "FIC".to_string(),
                loop_id: "101".to_string(),
                mounting: "dcs".to_string(),
                attached_to: None,
                target_valve: Some("FCV-101".to_string()),
                name: Some("Flow Controller".to_string()),
                x: None,
                y: None,
            },
            PidInstrument {
                tag: "PI-101".to_string(),
                function: "PI".to_string(),
                loop_id: "101".to_string(),
                mounting: "field".to_string(),
                attached_to: Some("100-P-102-A1".to_string()),
                target_valve: None,
                name: Some("Pressure Indicator".to_string()),
                x: None,
                y: None,
            },
        ],
        lines: vec![
            PidLine {
                tag: "100-P-101-A1".to_string(),
                from: "T-101".to_string(),
                to: "P-101A".to_string(),
                line_class: "process".to_string(),
                size: Some("DN100".to_string()),
                spec: Some("CS150".to_string()),
                signal: None,
                label: None,
            },
            PidLine {
                tag: "100-P-101B-A1".to_string(),
                from: "T-101".to_string(),
                to: "P-101B".to_string(),
                line_class: "process".to_string(),
                size: Some("DN100".to_string()),
                spec: Some("CS150".to_string()),
                signal: None,
                label: None,
            },
            PidLine {
                tag: "100-P-102-A1".to_string(),
                from: "P-101A".to_string(),
                to: "E-101".to_string(),
                line_class: "process".to_string(),
                size: Some("DN100".to_string()),
                spec: Some("CS150".to_string()),
                signal: None,
                label: None,
            },
            PidLine {
                tag: "100-P-102B-A1".to_string(),
                from: "P-101B".to_string(),
                to: "E-101".to_string(),
                line_class: "process".to_string(),
                size: Some("DN100".to_string()),
                spec: Some("CS150".to_string()),
                signal: None,
                label: None,
            },
            PidLine {
                tag: "100-P-103-A1".to_string(),
                from: "E-101".to_string(),
                to: "OUT-101".to_string(),
                line_class: "process".to_string(),
                size: Some("DN100".to_string()),
                spec: Some("CS150".to_string()),
                signal: None,
                label: None,
            },
            PidLine {
                tag: "50-CW-101-A1".to_string(),
                from: "CW-IN".to_string(),
                to: "E-101".to_string(),
                line_class: "utility".to_string(),
                size: Some("DN50".to_string()),
                spec: Some("CW".to_string()),
                signal: None,
                label: None,
            },
            PidLine {
                tag: "SIG-101-E".to_string(),
                from: "FT-101".to_string(),
                to: "FIC-101".to_string(),
                line_class: "signal_electric".to_string(),
                size: None,
                spec: None,
                signal: Some("4-20mA".to_string()),
                label: None,
            },
            PidLine {
                tag: "SIG-101-P".to_string(),
                from: "FIC-101".to_string(),
                to: "FCV-101".to_string(),
                line_class: "signal_pneumatic".to_string(),
                size: None,
                spec: None,
                signal: Some("3-15psi".to_string()),
                label: None,
            },
        ],
        show_schedule: true,
    }
}

// ---- Tool spec & executor ----

fn load_pid_spec_from_args(
    workspace: Option<&Path>,
    args: &Value,
) -> std::result::Result<PidSpec, String> {
    if let Some(obj) = args.get("spec").or_else(|| args.get("manifest"))
        && obj.is_object()
    {
        return serde_json::from_value(obj.clone())
            .map_err(|e| format!("failed to parse `spec` as PidSpec v1: {e}"));
    }

    if let Some(raw_path) = args
        .get("spec_path")
        .or_else(|| args.get("manifest_path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let resolved = crate::floorplan_spec::resolve_output_path(workspace, raw_path)?;
        let content = std::fs::read_to_string(&resolved)
            .map_err(|e| format!("failed to read `{}`: {e}", resolved.display()))?;
        return serde_json::from_str(&content)
            .map_err(|e| format!("failed to parse `{}` as PidSpec v1: {e}", resolved.display()));
    }

    // Also allow passing the PidSpec object directly as top-level args.
    if args.get("equipment").is_some() || args.get("lines").is_some() {
        return serde_json::from_value(args.clone())
            .map_err(|e| format!("failed to parse top-level args as PidSpec v1: {e}"));
    }

    Err("missing `spec` (object) or `spec_path` (path to PidSpec v1 JSON)".to_string())
}

/// Tool specification for `doc__pid_to_dxf`.
pub fn pid_to_dxf_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "doc__pid_to_dxf".to_string(),
        description: "Deterministic pure-Rust ISA-5.1 / ISO 10628 P&ID 2D DXF generator. Validates a canonical `PidSpec` v1 JSON (`equipment[]`, `valves[]`, `instruments[]`, `lines[]`), performs topological left-to-right auto-layout (vertical parallel standby pumps with manifold tees, inline valves, de-overlapped ISA-5.1 instrument bubbles), emits standardized ASCII DXF (`PID-EQUIP`, `PID-PIPE-MAIN`, `PID-PIPE-MINOR`, `PID-VALVE`, `PID-INST`, `PID-SIGNAL`, `PID-TEXT`, `PID-TABLE`) with schedule tables and ISO title block, saves `pid_spec.json`, and optionally exports `.png`/`.svg`/`.pdf`/`.dwg` via headless `cadcraft-cli`.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "spec": {
                    "type": "object",
                    "description": "Canonical `PidSpec` v1 object (`schema_version: 1`, `title`, `drawing_no`, `sheet`, `equipment[]`, `valves[]`, `instruments[]`, `lines[]`, `show_schedule`). Omit `x`/`y` to enable smart auto-layout."
                },
                "manifest": {
                    "type": "object",
                    "description": "Alias for `spec`."
                },
                "spec_path": {
                    "type": "string",
                    "description": "Alternative path to a `pid_spec.json` file inside workspace."
                },
                "output_path": {
                    "type": "string",
                    "description": "Target `.dxf` file path inside workspace (default: `pid.dxf`)."
                },
                "export_formats": {
                    "type": "array",
                    "items": { "type": "string", "enum": ["png", "svg", "pdf", "dwg"] },
                    "description": "Additional formats exported beside `.dxf` via headless `cadcraft-cli` (default: [\"png\", \"svg\"])."
                },
                "render_exports": {
                    "type": "boolean",
                    "description": "Set false to emit DXF + `pid_spec.json` only without invoking `cadcraft-cli` (default: true)."
                }
            }
        }),
    }
}

/// Executes `doc__pid_to_dxf`, writing `.dxf`, `pid_spec.json`, and optional
/// exported renders, returning a structured JSON summary.
pub fn execute_pid_to_dxf_tool(
    workspace: Option<&Path>,
    args: &Value,
) -> std::result::Result<String, String> {
    let spec = load_pid_spec_from_args(workspace, args)?;
    let summary = validate_pid_spec(&spec).map_err(|errs| {
        format!(
            "PidSpec validation failed ({} error(s)):\n- {}",
            errs.len(),
            errs.join("\n- ")
        )
    })?;

    let dxf_path = resolve_eng_output_path(workspace, args, "pid.dxf")?;
    if let Some(parent) = dxf_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory `{}`: {e}", parent.display()))?;
    }

    let (dxf_text, layers) = emit_pid_dxf(&spec);
    std::fs::write(&dxf_path, dxf_text.as_bytes())
        .map_err(|e| format!("failed to write DXF `{}`: {e}", dxf_path.display()))?;

    let spec_path = dxf_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("pid_spec.json");
    let spec_json = serde_json::to_string_pretty(&spec)
        .map_err(|e| format!("failed to serialize pid_spec.json: {e}"))?;
    std::fs::write(&spec_path, spec_json.as_bytes())
        .map_err(|e| format!("failed to write `{}`: {e}", spec_path.display()))?;

    let render_exports = args
        .get("render_exports")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let requested_formats =
        parse_export_formats(args, &["png", "svg", "pdf", "dwg"], &["png", "svg"]);

    let mut warnings = summary.warnings.clone();
    let exported_files = if render_exports && !requested_formats.is_empty() {
        let (files, exp_warns) = export_dxf_formats(workspace, &dxf_path, &requested_formats);
        warnings.extend(exp_warns);
        files
    } else {
        Vec::new()
    };

    let dxf_bytes = std::fs::metadata(&dxf_path).map(|m| m.len()).unwrap_or(0);
    serde_json::to_string(&json!({
        "status": "ok",
        "dxf_path": dxf_path.to_string_lossy(),
        "dxf_bytes": dxf_bytes,
        "spec_path": spec_path.to_string_lossy(),
        "sheet": spec.sheet,
        "exported_files": exported_files,
        "layers": layers,
        "validation": {
            "equipment_count": summary.equipment_count,
            "valve_count": summary.valve_count,
            "instrument_count": summary.instrument_count,
            "line_count": summary.line_count,
            "external_nodes": summary.external_nodes,
        },
        "warnings": warnings,
    }))
    .map_err(|e| format!("failed to serialize pid result: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_pump_loop_validates_cleanly() {
        let spec = sample_pump_loop_pid();
        let summary = validate_pid_spec(&spec).expect("sample should validate");
        assert_eq!(summary.equipment_count, 4);
        assert_eq!(summary.valve_count, 4);
        assert_eq!(summary.instrument_count, 3);
        assert_eq!(summary.line_count, 8);
        assert!(summary.external_nodes.contains(&"OUT-101".to_string()));
        assert!(summary.external_nodes.contains(&"CW-IN".to_string()));
    }

    #[test]
    fn validation_catches_empty_duplicates_and_bad_refs() {
        let empty = PidSpec {
            schema_version: 1,
            title: "Empty".to_string(),
            drawing_no: "PID-000".to_string(),
            sheet: "A3".to_string(),
            standard: "ISA-5.1".to_string(),
            revision: "0".to_string(),
            author: None,
            date: None,
            equipment: vec![],
            valves: vec![],
            instruments: vec![],
            lines: vec![],
            show_schedule: true,
        };
        assert!(validate_pid_spec(&empty).is_err());

        let mut dup = sample_pump_loop_pid();
        dup.valves.push(PidValve {
            tag: "T-101".to_string(),
            kind: "gate".to_string(),
            line_tag: None,
            from: None,
            to: None,
            size: None,
            label: None,
            x: None,
            y: None,
        });
        dup.lines.push(PidLine {
            tag: "BAD-LINE".to_string(),
            from: "T-101".to_string(),
            to: "NO_SUCH_NODE".to_string(),
            line_class: "process".to_string(),
            size: None,
            spec: None,
            signal: None,
            label: None,
        });
        let errs = validate_pid_spec(&dup).expect_err("should fail validation");
        assert!(errs.iter().any(|e| e.contains("duplicate tag")));
        assert!(errs.iter().any(|e| e.contains("NO_SUCH_NODE")));
    }

    #[test]
    fn validation_accepts_all_named_external_stubs() {
        let mut spec = sample_pump_loop_pid();
        for stub in [
            "INLET",
            "OUTLET",
            "VENT",
            "DRAIN",
            "PROCESS_IN",
            "PROCESS_OUT",
            "FEED",
            "PRODUCT",
            "CW_IN",
            "CW_OUT",
            "SUPPLY",
            "DISCHARGE",
            "EXT_CUSTOM",
            "IN_01",
            "OUT_02",
        ] {
            spec.lines.push(PidLine {
                tag: format!("L-{stub}"),
                from: stub.to_string(),
                to: "T-101".to_string(),
                line_class: "utility".to_string(),
                size: None,
                spec: None,
                signal: None,
                label: None,
            });
        }
        assert!(validate_pid_spec(&spec).is_ok());
    }

    #[test]
    fn alias_deserialization_works_generously() {
        let raw = json!({
            "version": 1,
            "name": "Alias Test",
            "drawing_number": "PID-999",
            "paper_size": "A2",
            "rev": "A",
            "equipments": [
                { "id": "V-201", "type": "vessel_horizontal", "description": "Flash Drum" },
                { "id": "P-201", "type": "pump", "label": "Transfer Pump" }
            ],
            "valves": [
                { "id": "XV-201", "type": "ball", "on_line": "L-201" }
            ],
            "instrumentation": [
                { "id": "PT-201", "func": "PT", "loop_no": "201", "mount": "local_panel", "host": "L-201" }
            ],
            "pipes": [
                { "id": "L-201", "source": "V-201", "target": "P-201", "service": "process", "dn": "DN80" },
                { "id": "L-202", "source": "P-201", "target": "OUTLET", "service": "process" }
            ],
            "include_schedule": false
        });
        let spec: PidSpec = serde_json::from_value(raw).expect("alias parse should succeed");
        assert_eq!(spec.schema_version, 1);
        assert_eq!(spec.title, "Alias Test");
        assert_eq!(spec.drawing_no, "PID-999");
        assert_eq!(spec.sheet, "A2");
        assert_eq!(spec.revision, "A");
        assert!(!spec.show_schedule);
        assert_eq!(spec.equipment.len(), 2);
        assert_eq!(spec.valves[0].line_tag.as_deref(), Some("L-201"));
        assert_eq!(spec.instruments[0].attached_to.as_deref(), Some("L-201"));
        assert!(validate_pid_spec(&spec).is_ok());
    }

    #[test]
    fn auto_layout_stacks_parallel_pumps_and_deoverlaps_bubbles() {
        let mut spec = sample_pump_loop_pid();
        // Add extra closely attached instruments on the same pipe to verify de-overlap.
        for (i, func) in ["TT", "AT", "DT"].iter().enumerate() {
            spec.instruments.push(PidInstrument {
                tag: format!("{func}-10{i}"),
                function: (*func).to_string(),
                loop_id: format!("10{i}"),
                mounting: "field".to_string(),
                attached_to: Some("100-P-103-A1".to_string()),
                target_valve: None,
                name: None,
                x: None,
                y: None,
            });
        }
        let layout = compute_layout(&spec, SheetSize::A3);

        let pa = &layout.equip[layout.equip_idx["P-101A"]];
        let pb = &layout.equip[layout.equip_idx["P-101B"]];
        assert!(
            (pa.cx - pb.cx).abs() < 1e-3,
            "parallel standby pumps should align vertically in same stage"
        );
        assert!(
            (pa.cy - pb.cy).abs() >= 42.0,
            "parallel standby pumps must have >= 42 mm vertical clearance, got {}",
            (pa.cy - pb.cy).abs()
        );
        assert!(!layout.junctions.is_empty(), "manifold tees should record junction dots");

        // All instrument bubbles in same horizontal band must have >= 18 mm spacing.
        for i in 0..layout.instruments.len() {
            for j in (i + 1)..layout.instruments.len() {
                let a = &layout.instruments[i];
                let b = &layout.instruments[j];
                if (a.cy - b.cy).abs() < 15.0 {
                    let dist_x = (a.cx - b.cx).abs();
                    assert!(
                        dist_x >= 18.0,
                        "bubbles {} and {} too close: {dist_x:.2} mm",
                        a.tag,
                        b.tag
                    );
                }
            }
        }
    }

    #[test]
    fn emit_dxf_contains_required_layers_symbols_tags_and_schedule() {
        let mut spec = sample_pump_loop_pid();
        // Exercise remaining equipment/valve/instrument kinds too.
        spec.equipment.push(PidEquipment {
            tag: "K-101".to_string(),
            kind: "compressor".to_string(),
            name: Some("Comp".to_string()),
            label: None,
            spec: None,
            x: None,
            y: None,
        });
        spec.equipment.push(PidEquipment {
            tag: "C-101".to_string(),
            kind: "column".to_string(),
            name: Some("Column".to_string()),
            label: None,
            spec: None,
            x: None,
            y: None,
        });
        spec.equipment.push(PidEquipment {
            tag: "F-101".to_string(),
            kind: "filter".to_string(),
            name: Some("Filter".to_string()),
            label: None,
            spec: None,
            x: None,
            y: None,
        });
        spec.equipment.push(PidEquipment {
            tag: "R-101".to_string(),
            kind: "reactor".to_string(),
            name: Some("Reactor".to_string()),
            label: None,
            spec: None,
            x: None,
            y: None,
        });
        spec.equipment.push(PidEquipment {
            tag: "M-101".to_string(),
            kind: "mixer".to_string(),
            name: Some("Mixer".to_string()),
            label: None,
            spec: None,
            x: None,
            y: None,
        });
        spec.valves.push(PidValve {
            tag: "GLV-1".to_string(),
            kind: "globe".to_string(),
            line_tag: Some("100-P-101B-A1".to_string()),
            from: None,
            to: None,
            size: None,
            label: None,
            x: None,
            y: None,
        });
        spec.valves.push(PidValve {
            tag: "BFV-1".to_string(),
            kind: "butterfly".to_string(),
            line_tag: Some("100-P-102B-A1".to_string()),
            from: None,
            to: None,
            size: None,
            label: None,
            x: None,
            y: None,
        });
        spec.valves.push(PidValve {
            tag: "TWV-1".to_string(),
            kind: "three_way".to_string(),
            line_tag: Some("100-P-103-A1".to_string()),
            from: None,
            to: None,
            size: None,
            label: None,
            x: None,
            y: None,
        });
        spec.instruments.push(PidInstrument {
            tag: "PSHH-101".to_string(),
            function: "PSHH".to_string(),
            loop_id: "101".to_string(),
            mounting: "sis".to_string(),
            attached_to: Some("K-101".to_string()),
            target_valve: None,
            name: None,
            x: None,
            y: None,
        });

        let (dxf, layers) = emit_pid_dxf(&spec);
        for req_layer in [
            "PID-EQUIP",
            "PID-PIPE-MAIN",
            "PID-PIPE-MINOR",
            "PID-VALVE",
            "PID-INST",
            "PID-SIGNAL",
            "PID-TEXT",
            "PID-TABLE",
        ] {
            assert!(
                layers.iter().any(|l| l == req_layer),
                "missing layer {req_layer}"
            );
            assert!(dxf.contains(req_layer), "DXF missing layer entry {req_layer}");
        }
        for marker in [
            "AC1015",
            "EOF",
            "P-101A",
            "P-101B",
            "FCV-101",
            "PSV-101",
            "FIC",
            "EQUIPMENT SCHEDULE",
            "VALVE & INSTRUMENT SCHEDULE",
        ] {
            assert!(dxf.contains(marker), "DXF missing marker `{marker}`");
        }
    }

    #[test]
    fn execute_tool_writes_dxf_and_spec_without_rendering() {
        let dir = std::env::temp_dir().join(format!(
            "pid_dxf_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");

        let spec = sample_pump_loop_pid();
        let args = json!({
            "spec": spec,
            "output_path": "test_pid.dxf",
            "render_exports": false
        });
        let tool = pid_to_dxf_tool_spec();
        assert_eq!(tool.name, "doc__pid_to_dxf");

        let out_str = execute_pid_to_dxf_tool(Some(&dir), &args).expect("tool should succeed");
        let parsed: Value = serde_json::from_str(&out_str).expect("valid JSON output");
        assert_eq!(parsed["status"], "ok");
        assert!(dir.join("test_pid.dxf").is_file());
        assert!(dir.join("pid_spec.json").is_file());
        assert!(parsed["dxf_bytes"].as_u64().unwrap_or(0) > 1000);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn smoke_pid_spec_repro_routes_valve_chained_pipes_signals_and_clean_bubble_labels() {
        let raw = json!({
            "schema_version": 1,
            "title": "HỆ THỐNG BƠM CẤP NƯỚC",
            "drawing_no": "PID-101",
            "sheet": "A3",
            "standard": "ISA-5.1 / ISO 10628",
            "revision": "0",
            "equipment": [
                { "tag": "T-101", "kind": "tank", "name": "Bồn chứa nước", "x": 42.0, "y": 150.0 },
                { "tag": "P-101A", "kind": "pump", "name": "Bơm ly tâm A", "x": 152.0, "y": 200.0 },
                { "tag": "P-101B", "kind": "pump", "name": "Bơm ly tâm B", "x": 152.0, "y": 100.0 },
                { "tag": "E-101", "kind": "heat_exchanger", "name": "Bộ trao đổi nhiệt", "x": 278.0, "y": 150.0 }
            ],
            "valves": [
                { "tag": "HV-101A", "kind": "gate", "line_tag": "100-P-101-A1", "x": 105.0, "y": 200.0 },
                { "tag": "HV-101B", "kind": "gate", "line_tag": "100-P-101-B1", "x": 105.0, "y": 100.0 },
                { "tag": "CV-101A", "kind": "check", "line_tag": "100-P-102-A1", "x": 198.0, "y": 200.0 },
                { "tag": "CV-101B", "kind": "check", "line_tag": "100-P-102-B1", "x": 198.0, "y": 100.0 },
                { "tag": "FCV-101", "kind": "control", "line_tag": "100-P-103-A1", "x": 340.0, "y": 150.0 }
            ],
            "instruments": [
                { "tag": "FIC-101", "function": "FIC", "loop_id": "FIC-101", "mounting": "dcs", "target_valve": "FCV-101", "x": 340.0, "y": 218.0 },
                { "tag": "PI-101", "function": "PI", "loop_id": "PI-101", "mounting": "field", "attached_to": "E-101", "x": 305.0, "y": 190.0 }
            ],
            "lines": [
                { "tag": "100-P-101-A1", "from": "T-101", "to": "HV-101A", "line_class": "process", "size": "100" },
                { "tag": "100-P-101-A2", "from": "HV-101A", "to": "P-101A", "line_class": "process", "size": "100" },
                { "tag": "100-P-102-A1", "from": "P-101A", "to": "CV-101A", "line_class": "process", "size": "100" },
                { "tag": "100-P-102-A2", "from": "CV-101A", "to": "E-101", "line_class": "process", "size": "100" },
                { "tag": "100-P-101-B1", "from": "T-101", "to": "HV-101B", "line_class": "process", "size": "100" },
                { "tag": "100-P-101-B2", "from": "HV-101B", "to": "P-101B", "line_class": "process", "size": "100" },
                { "tag": "100-P-102-B1", "from": "P-101B", "to": "CV-101B", "line_class": "process", "size": "100" },
                { "tag": "100-P-102-B2", "from": "CV-101B", "to": "E-101", "line_class": "process", "size": "100" },
                { "tag": "100-P-103-A1", "from": "E-101", "to": "FCV-101", "line_class": "process", "size": "100" },
                { "tag": "100-P-103-A2", "from": "FCV-101", "to": "PI-101", "line_class": "process", "size": "100" }
            ],
            "show_schedule": true
        });
        let spec: PidSpec = serde_json::from_value(raw).expect("parse smoke spec");
        assert!(validate_pid_spec(&spec).is_ok());

        let (dxf, _layers) = emit_pid_dxf(&spec);
        let main_polylines = dxf.matches("LWPOLYLINE\n  8\nPID-PIPE-MAIN\n").count();
        assert!(
            main_polylines >= 8,
            "expected >= 8 PID-PIPE-MAIN polylines for valve-chained lines, got {main_polylines}"
        );
        assert!(
            dxf.contains("LWPOLYLINE\n  8\nPID-SIGNAL\n"),
            "expected synthesized PID-SIGNAL dashed line for FIC-101 -> FCV-101"
        );
        assert!(
            dxf.contains("LINE\n  8\nPID-INST\n"),
            "expected impulse leader line on PID-INST for PI-101 -> E-101"
        );
        assert!(dxf.contains("101"), "expected stripped loop id 101 in DXF");
        assert!(
            !dxf.contains("FIC-.."),
            "bubble label must not truncate FIC-101 as FIC-.."
        );
        assert!(
            !dxf.contains("PI-.."),
            "bubble label must not truncate PI-101 as PI-.."
        );
    }

    #[test]
    fn recycle_loop_lays_out_left_to_right_and_normalizes_verbose_instrument_functions() {
        let raw = json!({
            "schema_version": 1,
            "title": "Recycle Pump Loop",
            "drawing_no": "PID-101",
            "sheet": "A3",
            "standard": "ISA-5.1 / ISO 10628",
            "revision": "0",
            "equipment": [
                { "tag": "T-101", "kind": "tank", "name": "Feed Tank" },
                { "tag": "P-101A", "kind": "pump", "name": "Pump A" },
                { "tag": "P-101B", "kind": "pump", "name": "Pump B" },
                { "tag": "E-101", "kind": "heat_exchanger", "name": "HX" }
            ],
            "valves": [
                { "tag": "GV-101A", "kind": "gate", "line_tag": "100-W-101-A1" },
                { "tag": "GV-101B", "kind": "gate", "line_tag": "100-W-101-B1" },
                { "tag": "CV-101A", "kind": "check", "line_tag": "100-W-102-A1" },
                { "tag": "CV-101B", "kind": "check", "line_tag": "100-W-102-B1" },
                { "tag": "FCV-101", "kind": "control", "line_tag": "100-W-103-A1" }
            ],
            "instruments": [
                { "tag": "FIC-101", "function": "flow_controller", "loop_id": "101", "mounting": "dcs", "attached_to": "100-W-103-A1", "target_valve": "FCV-101" },
                { "tag": "PI-101", "function": "pressure_indicator", "loop_id": "101", "mounting": "field", "attached_to": "100-W-102-A1" }
            ],
            "lines": [
                { "tag": "100-W-101-A1", "from": "T-101", "to": "P-101A", "line_class": "process", "size": "150" },
                { "tag": "100-W-101-B1", "from": "T-101", "to": "P-101B", "line_class": "process", "size": "150" },
                { "tag": "100-W-102-A1", "from": "P-101A", "to": "E-101", "line_class": "process", "size": "100" },
                { "tag": "100-W-102-B1", "from": "P-101B", "to": "E-101", "line_class": "process", "size": "100" },
                { "tag": "100-W-103-A1", "from": "E-101", "to": "T-101", "line_class": "process", "size": "100" }
            ],
            "show_schedule": true
        });
        let spec: PidSpec = serde_json::from_value(raw).expect("parse recycle spec");
        assert!(validate_pid_spec(&spec).is_ok());

        let layout = compute_layout(&spec, SheetSize::A3);
        let t101 = &layout.equip[layout.equip_idx["T-101"]];
        let pa = &layout.equip[layout.equip_idx["P-101A"]];
        let pb = &layout.equip[layout.equip_idx["P-101B"]];
        let e101 = &layout.equip[layout.equip_idx["E-101"]];

        assert!(
            t101.cx + 30.0 < pa.cx,
            "expected T-101 left of P-101A: T-101.cx={}, P-101A.cx={}",
            t101.cx,
            pa.cx
        );
        assert!(
            pa.cx + 30.0 < e101.cx,
            "expected P-101A left of E-101: P-101A.cx={}, E-101.cx={}",
            pa.cx,
            e101.cx
        );
        assert!(
            (pa.cy - pb.cy).abs() >= 40.0,
            "expected parallel pumps stacked >= 40mm apart, got {}",
            (pa.cy - pb.cy).abs()
        );

        let (dxf, _layers) = emit_pid_dxf(&spec);
        assert!(dxf.contains("FIC"), "expected normalized FIC code in DXF");
        assert!(dxf.contains("PI"), "expected normalized PI code in DXF");
        assert!(!dxf.contains("FLO.."), "must not emit truncated FLO..");
        assert!(!dxf.contains("PRE.."), "must not emit truncated PRE..");
        assert!(
            !dxf.contains("FLOW_CONTROLLER"),
            "must not emit raw FLOW_CONTROLLER in DXF/schedule"
        );
    }

    #[test]
    fn merge_through_valve_separates_parallel_branches_and_cleans_labels() {
        let raw = json!({
            "schema_version": 1,
            "title": "HỆ THỐNG BƠM CẤP NƯỚC",
            "drawing_no": "PID-101",
            "sheet": "A3",
            "standard": "ISA-5.1 / ISO 10628",
            "revision": "0",
            "equipment": [
                { "tag": "T-101", "kind": "tank", "name": "Bồn chứa nước cấp" },
                { "tag": "P-101A", "kind": "pump", "name": "Bơm ly tâm A (chạy)" },
                { "tag": "P-101B", "kind": "pump", "name": "Bơm ly tâm B (dự phòng)" },
                { "tag": "E-101", "kind": "heat_exchanger", "name": "Bộ trao đổi nhiệt" }
            ],
            "valves": [
                { "tag": "HV-101A", "kind": "gate", "line_tag": "100-P-102-A1" },
                { "tag": "CV-101A", "kind": "check", "line_tag": "100-P-102-A1" },
                { "tag": "HV-101B", "kind": "gate", "line_tag": "100-P-104-A1" },
                { "tag": "CV-101B", "kind": "check", "line_tag": "100-P-104-A1" },
                { "tag": "FCV-101", "kind": "control" }
            ],
            "instruments": [
                { "tag": "FIC-101", "function": "FIC", "loop_id": "FIC-101", "mounting": "dcs", "target_valve": "FCV-101" },
                { "tag": "FT-101", "function": "FT", "loop_id": "FIC-101", "mounting": "field", "attached_to": "FCV-101" },
                { "tag": "PI-101", "function": "PI", "loop_id": "PI-101", "mounting": "field", "attached_to": "E-101" }
            ],
            "lines": [
                { "tag": "100-P-101-A1", "from": "T-101", "to": "P-101A", "line_class": "process", "size": "100" },
                { "tag": "100-P-103-A1", "from": "T-101", "to": "P-101B", "line_class": "process", "size": "100" },
                { "tag": "100-P-102-A1", "from": "P-101A", "to": "FCV-101", "line_class": "process", "size": "100" },
                { "tag": "100-P-104-A1", "from": "P-101B", "to": "FCV-101", "line_class": "process", "size": "100" },
                { "tag": "100-P-105-A1", "from": "FCV-101", "to": "E-101", "line_class": "process", "size": "100" },
                { "tag": "FIC-101-S", "from": "FT-101", "to": "FIC-101", "line_class": "signal_electric" },
                { "tag": "FIC-101-O", "from": "FIC-101", "to": "FCV-101", "line_class": "signal_pneumatic" }
            ],
            "show_schedule": true
        });
        let spec: PidSpec = serde_json::from_value(raw).expect("parse smoke spec");
        assert!(validate_pid_spec(&spec).is_ok());

        let layout = compute_layout(&spec, SheetSize::A3);
        let t101 = &layout.equip[layout.equip_idx["T-101"]];
        let pa = &layout.equip[layout.equip_idx["P-101A"]];
        let e101 = &layout.equip[layout.equip_idx["E-101"]];
        assert!(
            t101.cx + 30.0 < pa.cx,
            "T-101 must be left of P-101A: {} vs {}",
            t101.cx,
            pa.cx
        );
        assert!(
            pa.cx + 30.0 < e101.cx,
            "P-101A must be left of E-101: {} vs {}",
            pa.cx,
            e101.cx
        );

        let hv_a = layout.valves.iter().find(|v| v.tag == "HV-101A").expect("HV-101A");
        let hv_b = layout.valves.iter().find(|v| v.tag == "HV-101B").expect("HV-101B");
        let cv_a = layout.valves.iter().find(|v| v.tag == "CV-101A").expect("CV-101A");
        assert!(
            (hv_a.cy - hv_b.cy).abs() >= 30.0,
            "HV-101A/B must be vertically separated >= 30mm: {} vs {}",
            hv_a.cy,
            hv_b.cy
        );
        assert!(
            (hv_a.cx - cv_a.cx).abs() >= 12.0,
            "HV-101A and CV-101A must be spaced >= 12mm horizontally: {} vs {}",
            hv_a.cx,
            cv_a.cx
        );

        let pi = layout.instruments.iter().find(|i| i.tag == "PI-101").expect("PI-101");
        assert!(
            (pi.cx - e101.cx).abs() < 15.0 && pi.cy > e101.cy + 15.0,
            "PI-101 should sit cleanly above E-101: PI=({}, {}), E=({}, {})",
            pi.cx,
            pi.cy,
            e101.cx,
            e101.cy
        );

        let (dxf, _layers) = emit_pid_dxf(&spec);
        assert!(!dxf.contains("100-100-"), "must not double-prefix line size 100-100-");
        assert!(!dxf.contains("FIC-.."), "must strip FIC- prefix on FT-101 loop_id");
        assert!(
            dxf.contains("Bơm ly tâm B (dự phòng)"),
            "must preserve full Vietnamese pump description"
        );
    }
}
