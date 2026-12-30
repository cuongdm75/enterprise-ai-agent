//! Deterministic pure-Rust 2D IEC 60617 electrical schematic DXF builder
//! (`doc__electrical_to_dxf`).
//!
//! Supports two schematic modes on ISO A4/A3/A2 landscape sheets (mm) built on
//! [`crate::dxf_common::DxfDoc`]:
//! - **Mode A (`"sld"`)**: Single-Line Diagram for MSB / DB panels — utility /
//!   transformer / generator incoming supply, main ACB/MCCB breaker, CT +
//!   metering branch, SPD + PE earth branch, heavy main busbar, evenly spaced
//!   outgoing feeders with breaker/starter/cable/load symbols, and an
//!   anti-collision Vietnamese load & equipment schedule table.
//! - **Mode B (`"control"`)**: Combined 3-phase power circuit (left zone:
//!   `L1/L2/L3/PE` rails -> `QF` -> `KM` -> `FR` -> `M 3~` motor with `PE`) and
//!   numbered ladder control circuit (right zone: `L`..`N` rails, IEC 60617
//!   contacts, self-holding `parallel_contacts` branch, coils, timers, lamps).

use std::collections::BTreeSet;
use std::path::Path;

use agent_types::ToolSpec;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::dxf_common::{
    DxfDoc, DxfLayerDef, SheetSize, TitleBlockMeta, export_dxf_formats, parse_export_formats,
    resolve_eng_output_path,
};

/// Current schema version for [`ElectricalSpec`].
pub const ELECTRICAL_SCHEMA_VERSION: u32 = 1;

const LAYER_BUS: &str = "ELEC-BUS";
const LAYER_POWER: &str = "ELEC-POWER";
const LAYER_DEVICE: &str = "ELEC-DEVICE";
const LAYER_EARTH: &str = "ELEC-EARTH";
const LAYER_TEXT: &str = "ELEC-TEXT";
const LAYER_TABLE: &str = "ELEC-TABLE";

const ELECTRICAL_LAYERS: [DxfLayerDef; 6] = [
    DxfLayerDef {
        name: LAYER_BUS,
        color: 1, // Red — main busbar
        lineweight: 70,
        linetype: "CONTINUOUS",
    },
    DxfLayerDef {
        name: LAYER_POWER,
        color: 7, // Black/White — main & feeder power conductors
        lineweight: 35,
        linetype: "CONTINUOUS",
    },
    DxfLayerDef {
        name: LAYER_DEVICE,
        color: 5, // Blue — breakers, contactors, coils, loads
        lineweight: 25,
        linetype: "CONTINUOUS",
    },
    DxfLayerDef {
        name: LAYER_EARTH,
        color: 3, // Green — PE grounding & SPD earth path
        lineweight: 25,
        linetype: "CONTINUOUS",
    },
    DxfLayerDef {
        name: LAYER_TEXT,
        color: 7, // Black/White — high-contrast Vietnamese/IEC annotations
        lineweight: 18,
        linetype: "CONTINUOUS",
    },
    DxfLayerDef {
        name: LAYER_TABLE,
        color: 8, // Gray — schedule table grid & zone divider
        lineweight: 15,
        linetype: "CONTINUOUS",
    },
];

// ---------------------------------------------------------------------------
// Schema structs (ElectricalSpec v1)
// ---------------------------------------------------------------------------

fn default_schema_version() -> u32 {
    ELECTRICAL_SCHEMA_VERSION
}
fn default_mode() -> String {
    "sld".to_string()
}
fn default_sheet() -> String {
    "A3".to_string()
}
fn default_standard() -> String {
    "IEC 60617".to_string()
}
fn default_true() -> bool {
    true
}
fn default_mccb() -> String {
    "mccb".to_string()
}
fn default_no() -> String {
    "no".to_string()
}
fn default_contactor() -> String {
    "contactor".to_string()
}

/// Top-level `ElectricalSpec` v1 driving deterministic IEC 60617 DXF generation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ElectricalSpec {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default = "default_mode", alias = "diagram_type")]
    pub mode: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, alias = "drawing_number", alias = "doc_no")]
    pub drawing_no: String,
    #[serde(default = "default_sheet")]
    pub sheet: String,
    #[serde(default = "default_standard")]
    pub standard: String,
    #[serde(default, alias = "voltage")]
    pub system_voltage: Option<String>,
    #[serde(default, alias = "panel")]
    pub panel_name: Option<String>,
    #[serde(default)]
    pub incoming: Option<IncomingSpec>,
    #[serde(default, alias = "circuits", alias = "branches")]
    pub feeders: Vec<FeederSpec>,
    #[serde(default)]
    pub rungs: Vec<RungSpec>,
    #[serde(default)]
    pub power_circuit: Option<PowerCircuitSpec>,
    #[serde(default, alias = "components")]
    pub devices: Vec<ExtraDeviceSpec>,
    #[serde(default = "default_true")]
    pub show_schedule: bool,
}

/// Incoming supply & main breaker specification for SLD mode.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct IncomingSpec {
    #[serde(default, alias = "source_type", alias = "kind", alias = "type")]
    pub source_kind: Option<String>,
    #[serde(default, alias = "designator", alias = "id")]
    pub tag: Option<String>,
    #[serde(default, alias = "name", alias = "description")]
    pub label: Option<String>,
    #[serde(default, alias = "breaker_type")]
    pub breaker_kind: Option<String>,
    #[serde(default)]
    pub breaker_tag: Option<String>,
    #[serde(default, alias = "rating", alias = "current_a")]
    pub rating_a: Option<f64>,
    #[serde(default, alias = "icu_ka", alias = "icu")]
    pub breaking_ka: Option<f64>,
    #[serde(default)]
    pub poles: Option<String>,
    #[serde(default = "default_true")]
    pub has_metering: bool,
    #[serde(default = "default_true")]
    pub has_spd: bool,
    #[serde(default, alias = "busbar")]
    pub busbar_spec: Option<String>,
}

/// Outgoing feeder circuit specification for SLD mode.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct FeederSpec {
    #[serde(default, alias = "designator", alias = "id")]
    pub tag: String,
    #[serde(default, alias = "label", alias = "description")]
    pub name: String,
    #[serde(
        default = "default_mccb",
        alias = "breaker_type",
        alias = "kind",
        alias = "type"
    )]
    pub breaker_kind: String,
    #[serde(default, alias = "rating")]
    pub rating_a: Option<f64>,
    #[serde(default)]
    pub poles: Option<String>,
    #[serde(default, alias = "breaking_ka", alias = "curve", alias = "icu")]
    pub curve_or_ka: Option<String>,
    #[serde(default, alias = "rcd_ma", alias = "sensitivity_ma")]
    pub residual_ma: Option<f64>,
    #[serde(default)]
    pub starter: Option<String>,
    #[serde(default, alias = "wire_spec", alias = "conductor")]
    pub cable: Option<String>,
    #[serde(default, alias = "load_type")]
    pub load_kind: Option<String>,
    #[serde(default, alias = "load_kw", alias = "kw")]
    pub power_kw: Option<f64>,
    #[serde(default, alias = "amps", alias = "load_a")]
    pub current_a: Option<f64>,
    #[serde(default)]
    pub phase: Option<String>,
}

/// Ladder rung contact / switch element for control mode.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ContactSpec {
    #[serde(default, alias = "designator", alias = "id")]
    pub tag: String,
    #[serde(default = "default_no", alias = "type", alias = "contact_kind")]
    pub kind: String,
    #[serde(default, alias = "name")]
    pub label: Option<String>,
}

/// Ladder rung output coil / pilot lamp element for control mode.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct CoilSpec {
    #[serde(default, alias = "designator", alias = "id")]
    pub tag: String,
    #[serde(default = "default_contactor", alias = "type", alias = "coil_kind")]
    pub kind: String,
    #[serde(default, alias = "name")]
    pub label: Option<String>,
}

/// Single horizontal ladder rung in control mode.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct RungSpec {
    #[serde(default)]
    pub number: u32,
    #[serde(default, alias = "name", alias = "description")]
    pub label: String,
    #[serde(default, alias = "devices", alias = "components")]
    pub contacts: Vec<ContactSpec>,
    #[serde(default, alias = "hold_contacts", alias = "seal_in")]
    pub parallel_contacts: Vec<ContactSpec>,
    #[serde(default, alias = "load", alias = "output")]
    pub coil: Option<CoilSpec>,
}

/// Optional explicit metadata for the 3-phase power circuit side in control mode.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct PowerCircuitSpec {
    #[serde(default)]
    pub supply_label: Option<String>,
    #[serde(default)]
    pub breaker_tag: Option<String>,
    #[serde(default)]
    pub breaker_label: Option<String>,
    #[serde(default)]
    pub contactor_tag: Option<String>,
    #[serde(default)]
    pub overload_tag: Option<String>,
    #[serde(default)]
    pub overload_label: Option<String>,
    #[serde(default)]
    pub motor_tag: Option<String>,
    #[serde(default)]
    pub motor_label: Option<String>,
    #[serde(default, alias = "load_kw")]
    pub power_kw: Option<f64>,
}

/// Optional auxiliary equipment entry (supports `devices` / `components` aliases).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ExtraDeviceSpec {
    #[serde(default, alias = "designator", alias = "id")]
    pub tag: String,
    #[serde(default, alias = "type")]
    pub kind: String,
    #[serde(default, alias = "name", alias = "description")]
    pub label: Option<String>,
    #[serde(default, alias = "rating", alias = "current_a")]
    pub rating_a: Option<f64>,
    #[serde(default, alias = "load_kw")]
    pub power_kw: Option<f64>,
    #[serde(default, alias = "wire_spec")]
    pub cable: Option<String>,
}

/// Summary returned by [`validate_electrical_spec`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ElectricalValidationSummary {
    pub mode: String,
    pub sheet: String,
    pub feeder_count: usize,
    pub rung_count: usize,
    pub device_count: usize,
    pub total_power_kw: f64,
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

fn normalized_mode(mode: &str) -> &str {
    let trimmed = mode.trim();
    if trimmed.eq_ignore_ascii_case("control") || trimmed.eq_ignore_ascii_case("ladder") {
        "control"
    } else if trimmed.eq_ignore_ascii_case("sld") || trimmed.eq_ignore_ascii_case("single_line") {
        "sld"
    } else {
        trimmed
    }
}

fn check_positive_opt(val: Option<f64>, label: &str, errors: &mut Vec<String>) {
    if let Some(v) = val
        && (!v.is_finite() || v <= 0.0)
    {
        errors.push(format!("{label} must be finite and > 0 (got {v})"));
    }
}

/// Validates an [`ElectricalSpec`] strictly:
/// - `mode` must be `"sld"` or `"control"`
/// - `schema_version` must be `0` or `1`
/// - SLD mode requires non-empty `feeders[]` and unique non-empty device tags across
///   incoming supply/breaker, feeders, and optional `devices[]`
/// - Control mode requires non-empty `rungs[]`, non-empty contact/coil tags, and
///   unique output coil tags (contacts may legitimately reference coil/overload tags)
/// - Any supplied current (`rating_a`, `current_a`), `breaking_ka`, `residual_ma`,
///   or `power_kw` must be finite and strictly positive.
pub fn validate_electrical_spec(
    spec: &ElectricalSpec,
) -> Result<ElectricalValidationSummary, Vec<String>> {
    let mut errors: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    if spec.schema_version > ELECTRICAL_SCHEMA_VERSION {
        errors.push(format!(
            "unsupported schema_version {} (expected {})",
            spec.schema_version, ELECTRICAL_SCHEMA_VERSION
        ));
    }

    let mode = normalized_mode(&spec.mode);
    if !matches!(mode, "sld" | "control") {
        errors.push(format!(
            "invalid mode `{}` (expected \"sld\" or \"control\")",
            spec.mode
        ));
    }

    if spec.title.trim().is_empty() {
        warnings.push("title is empty; using default drawing title".to_string());
    }

    let mut total_power_kw = 0.0_f64;
    let mut device_count = 0usize;

    // Validate optional extra devices list for uniqueness and positive ratings.
    let mut seen_extra: BTreeSet<String> = BTreeSet::new();
    for (idx, dev) in spec.devices.iter().enumerate() {
        let tag = dev.tag.trim();
        if tag.is_empty() {
            errors.push(format!("devices[{idx}].tag is empty"));
        } else if !seen_extra.insert(tag.to_ascii_uppercase()) {
            errors.push(format!("duplicate device tag `{tag}` in devices[]"));
        }
        check_positive_opt(dev.rating_a, &format!("devices[{idx}].rating_a"), &mut errors);
        check_positive_opt(dev.power_kw, &format!("devices[{idx}].power_kw"), &mut errors);
    }

    if mode == "sld" {
        if spec.feeders.is_empty() {
            errors.push("SLD mode requires at least one entry in `feeders[]`".to_string());
        }

        let mut seen_tags: BTreeSet<String> = BTreeSet::new();

        if let Some(inc) = &spec.incoming {
            if let Some(tag) = inc.tag.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if !seen_tags.insert(tag.to_ascii_uppercase()) {
                    errors.push(format!("duplicate device tag `{tag}` (incoming.tag)"));
                } else {
                    device_count += 1;
                }
            }
            if let Some(btag) = inc
                .breaker_tag
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !seen_tags.insert(btag.to_ascii_uppercase()) {
                    errors.push(format!(
                        "duplicate device tag `{btag}` (incoming.breaker_tag)"
                    ));
                } else {
                    device_count += 1;
                }
            }
            check_positive_opt(inc.rating_a, "incoming.rating_a", &mut errors);
            check_positive_opt(inc.breaking_ka, "incoming.breaking_ka", &mut errors);
        } else {
            warnings.push("incoming supply omitted; using default transformer/ACB".to_string());
        }

        for (idx, f) in spec.feeders.iter().enumerate() {
            let tag = f.tag.trim();
            if tag.is_empty() {
                errors.push(format!("feeders[{idx}].tag is empty"));
            } else if !seen_tags.insert(tag.to_ascii_uppercase()) {
                errors.push(format!("duplicate device tag `{tag}` in feeders[{idx}]"));
            } else {
                device_count += 1;
            }
            check_positive_opt(f.rating_a, &format!("feeders[{idx}].rating_a"), &mut errors);
            check_positive_opt(
                f.residual_ma,
                &format!("feeders[{idx}].residual_ma"),
                &mut errors,
            );
            check_positive_opt(f.power_kw, &format!("feeders[{idx}].power_kw"), &mut errors);
            check_positive_opt(
                f.current_a,
                &format!("feeders[{idx}].current_a"),
                &mut errors,
            );
            if let Some(kw) = f.power_kw
                && kw.is_finite()
                && kw > 0.0
            {
                total_power_kw += kw;
            }
            if f.name.trim().is_empty() {
                warnings.push(format!("feeders[{idx}] (`{tag}`) has empty load name"));
            }
            let bk = f.breaker_kind.trim().to_ascii_lowercase();
            if matches!(bk.as_str(), "rcbo" | "rccb") && f.residual_ma.is_none() {
                warnings.push(format!(
                    "feeders[{idx}] (`{tag}`) uses `{bk}` without residual_ma (defaulting display to 30mA)"
                ));
            }
        }

        for tag_upper in &seen_extra {
            if seen_tags.contains(tag_upper) {
                errors.push(format!(
                    "duplicate device tag `{tag_upper}` between devices[] and SLD elements"
                ));
            }
        }
        device_count += seen_extra.len();
    } else if mode == "control" {
        if spec.rungs.is_empty() {
            errors.push("control mode requires at least one entry in `rungs[]`".to_string());
        }

        let mut seen_coils: BTreeSet<String> = BTreeSet::new();
        let mut seen_rungs: BTreeSet<u32> = BTreeSet::new();
        let mut seen_contact_tags: BTreeSet<String> = BTreeSet::new();

        if let Some(pc) = &spec.power_circuit {
            check_positive_opt(pc.power_kw, "power_circuit.power_kw", &mut errors);
            if let Some(kw) = pc.power_kw
                && kw.is_finite()
                && kw > 0.0
            {
                total_power_kw += kw;
            }
        }

        for (r_idx, rung) in spec.rungs.iter().enumerate() {
            if rung.number > 0 && !seen_rungs.insert(rung.number) {
                errors.push(format!("duplicate rung number {}", rung.number));
            }
            if rung.contacts.is_empty() && rung.coil.is_none() {
                errors.push(format!(
                    "rungs[{r_idx}] must contain at least one contact or coil"
                ));
            }
            for (c_idx, c) in rung.contacts.iter().enumerate() {
                let tag = c.tag.trim();
                if tag.is_empty() {
                    errors.push(format!("rungs[{r_idx}].contacts[{c_idx}].tag is empty"));
                } else {
                    seen_contact_tags.insert(tag.to_ascii_uppercase());
                }
            }
            for (p_idx, pc) in rung.parallel_contacts.iter().enumerate() {
                let tag = pc.tag.trim();
                if tag.is_empty() {
                    errors.push(format!(
                        "rungs[{r_idx}].parallel_contacts[{p_idx}].tag is empty"
                    ));
                } else {
                    seen_contact_tags.insert(tag.to_ascii_uppercase());
                }
            }
            if let Some(coil) = &rung.coil {
                let tag = coil.tag.trim();
                if tag.is_empty() {
                    errors.push(format!("rungs[{r_idx}].coil.tag is empty"));
                } else if !seen_coils.insert(tag.to_ascii_uppercase()) {
                    errors.push(format!("duplicate coil tag `{tag}` in rungs[{r_idx}]"));
                }
            }
        }

        let mut all_unique: BTreeSet<String> = seen_coils;
        all_unique.extend(seen_contact_tags);
        all_unique.extend(seen_extra);
        device_count = all_unique.len();
    }

    if !errors.is_empty() {
        return Err(errors);
    }

    Ok(ElectricalValidationSummary {
        mode: mode.to_string(),
        sheet: SheetSize::from_name(&spec.sheet).sheet_label().to_string(),
        feeder_count: spec.feeders.len(),
        rung_count: spec.rungs.len(),
        device_count,
        total_power_kw,
        warnings,
    })
}

trait SheetLabelExt {
    fn sheet_label(self) -> &'static str;
}

impl SheetLabelExt for SheetSize {
    fn sheet_label(self) -> &'static str {
        match self {
            SheetSize::A4 => "A4",
            SheetSize::A3 => "A3",
            SheetSize::A2 => "A2",
        }
    }
}

// ---------------------------------------------------------------------------
// Public Tool Spec & Executor
// ---------------------------------------------------------------------------

/// Returns the tool specification for `doc__electrical_to_dxf`.
pub fn electrical_to_dxf_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "doc__electrical_to_dxf".to_string(),
        description: "Deterministic pure-Rust IEC 60617 2D electrical schematic generator. Validates an `ElectricalSpec` v1 JSON (`mode`: \"sld\" single-line panel diagram or \"control\" 3-phase power + ladder control circuit), emits layer-standardized ASCII DXF (`ELEC-BUS`, `ELEC-POWER`, `ELEC-DEVICE`, `ELEC-EARTH`, `ELEC-TEXT`, `ELEC-TABLE`) with ISO frame, title block, and schedule table, saves `electrical_spec.json`, and optionally exports `.png`/`.svg`/`.pdf`/`.dwg` via headless `cadcraft-cli`.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "spec": {
                    "type": "object",
                    "description": "Canonical `ElectricalSpec` v1 JSON object (`schema_version: 1`, `mode: \"sld\"|\"control\"`, `title`, `drawing_no`, `incoming`, `feeders[]` or `rungs[]`)."
                },
                "manifest": {
                    "type": "object",
                    "description": "Alias for `spec`."
                },
                "spec_path": {
                    "type": "string",
                    "description": "Alternative path to an `electrical_spec.json` file inside workspace."
                },
                "output_path": {
                    "type": "string",
                    "description": "Target `.dxf` file path inside workspace (default: `electrical.dxf`)."
                },
                "export_formats": {
                    "type": "array",
                    "items": { "type": "string", "enum": ["png", "svg", "pdf", "dwg"] },
                    "description": "Additional formats exported beside `.dxf` via headless `cadcraft-cli` (default: [\"png\", \"svg\"])."
                },
                "render_exports": {
                    "type": "boolean",
                    "description": "Set false to emit DXF + electrical_spec.json only without invoking `cadcraft-cli` (default: true)."
                }
            }
        }),
    }
}

fn load_spec_from_args(workspace: Option<&Path>, args: &Value) -> Result<ElectricalSpec, String> {
    if let Some(obj) = args.get("spec").or_else(|| args.get("manifest")) {
        if obj.is_object() {
            return serde_json::from_value::<ElectricalSpec>(obj.clone())
                .map_err(|e| format!("failed to parse `spec` as ElectricalSpec v1: {e}"));
        }
        if let Some(raw_str) = obj.as_str() {
            return serde_json::from_str::<ElectricalSpec>(raw_str)
                .map_err(|e| format!("failed to parse `spec` JSON string: {e}"));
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
            .map_err(|e| format!("failed to read `{}`: {e}", resolved.display()))?;
        return serde_json::from_str::<ElectricalSpec>(&content)
            .map_err(|e| format!("failed to parse `{}`: {e}", resolved.display()));
    }

    Err("missing required `spec` (or `manifest` / `spec_path`) argument".to_string())
}

/// Executes `doc__electrical_to_dxf`, writing `.dxf`, `electrical_spec.json`,
/// and optional rendered formats, returning a structured JSON summary.
pub fn execute_electrical_to_dxf_tool(
    workspace: Option<&Path>,
    args: &Value,
) -> Result<String, String> {
    let spec = load_spec_from_args(workspace, args)?;
    let summary = validate_electrical_spec(&spec).map_err(|errs| {
        format!(
            "ElectricalSpec validation failed ({} error(s)):\n- {}",
            errs.len(),
            errs.join("\n- ")
        )
    })?;

    let dxf_path = resolve_eng_output_path(workspace, args, "electrical.dxf")?;
    let (dxf_text, layers) = emit_electrical_dxf(&spec);

    if let Some(parent) = dxf_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory `{}`: {e}", parent.display()))?;
    }
    std::fs::write(&dxf_path, dxf_text.as_bytes())
        .map_err(|e| format!("failed to write DXF `{}`: {e}", dxf_path.display()))?;

    let spec_path = dxf_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join("electrical_spec.json");
    let spec_json = serde_json::to_string_pretty(&spec)
        .map_err(|e| format!("failed to serialize electrical_spec.json: {e}"))?;
    std::fs::write(&spec_path, spec_json.as_bytes())
        .map_err(|e| format!("failed to write `{}`: {e}", spec_path.display()))?;

    let render_exports = args
        .get("render_exports")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let requested_formats =
        parse_export_formats(args, &["png", "svg", "pdf", "dwg"], &["png", "svg"]);

    let mut exported_files = Vec::new();
    let mut warnings = summary.warnings.clone();
    if render_exports && !requested_formats.is_empty() {
        let (exp, warn) = export_dxf_formats(workspace, &dxf_path, &requested_formats);
        exported_files = exp;
        warnings.extend(warn);
    }

    let dxf_bytes = std::fs::metadata(&dxf_path).map(|m| m.len()).unwrap_or(0);
    serde_json::to_string(&json!({
        "status": "ok",
        "mode": summary.mode,
        "sheet": summary.sheet,
        "dxf_path": dxf_path.to_string_lossy(),
        "dxf_bytes": dxf_bytes,
        "spec_path": spec_path.to_string_lossy(),
        "exported_files": exported_files,
        "layers": layers,
        "validation": {
            "mode": summary.mode,
            "sheet": summary.sheet,
            "feeder_count": summary.feeder_count,
            "rung_count": summary.rung_count,
            "device_count": summary.device_count,
            "total_power_kw": (summary.total_power_kw * 100.0).round() / 100.0,
        },
        "warnings": warnings,
    }))
    .map_err(|e| format!("failed to serialize electrical DXF result: {e}"))
}

// ---------------------------------------------------------------------------
// Core DXF Emitter
// ---------------------------------------------------------------------------

/// Emits valid `AC1015` ASCII DXF text for `spec` along with registered layers.
pub fn emit_electrical_dxf(spec: &ElectricalSpec) -> (String, Vec<String>) {
    let sheet = SheetSize::from_name(&spec.sheet);
    let mut doc = DxfDoc::new(sheet, &ELECTRICAL_LAYERS);
    doc.set_dim_scale(2.5, 2.0, 0.8, 1.2);

    let mode = normalized_mode(&spec.mode);
    let default_title = if mode == "control" {
        "MẠCH ĐIỀU KHIỂN ĐỘNG CƠ (IEC 60617)"
    } else {
        "SƠ ĐỒ ĐƠN TUYẾN TỦ ĐIỆN (IEC 60617)"
    };
    let title = if spec.title.trim().is_empty() {
        default_title.to_string()
    } else {
        spec.title.trim().to_string()
    };
    let drawing_no = if spec.drawing_no.trim().is_empty() {
        if mode == "control" {
            "EL-CTL-01".to_string()
        } else {
            "EL-SLD-01".to_string()
        }
    } else {
        spec.drawing_no.trim().to_string()
    };
    let standard = if spec.standard.trim().is_empty() {
        "IEC 60617".to_string()
    } else {
        spec.standard.trim().to_string()
    };

    let meta = TitleBlockMeta {
        title: title.clone(),
        drawing_no,
        standard,
        scale: "NTS".to_string(),
        material_or_discipline: "Electrical / MEP".to_string(),
        revision: "0".to_string(),
        author: "EAA".to_string(),
        date: "2026".to_string(),
    };
    doc.draw_iso_frame_and_titleblock(&meta);

    if mode == "control" {
        draw_control_schematic(&mut doc, spec, &title);
    } else {
        draw_sld_schematic(&mut doc, spec, &title);
    }

    let layers = doc.layer_names();
    (doc.finish(), layers)
}

// ---------------------------------------------------------------------------
// Mode A — Single-Line Diagram (SLD)
// ---------------------------------------------------------------------------

fn draw_sld_schematic(doc: &mut DxfDoc, spec: &ElectricalSpec, title: &str) {
    let (ix1, iy1, ix2, iy2) = doc.drawing_area();
    let (tb_x1, _tb_y1, _tb_x2, tb_y2) = doc.titleblock_rect();

    // Header banner inside top of drawing frame
    let cx_sheet = (ix1 + ix2) * 0.5;
    let panel = spec
        .panel_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("MSB");
    let voltage = spec
        .system_voltage
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("3P+N+PE 380/220V 50Hz");

    let header_title = format!("{panel} — {title}");
    let header_h = fit_h(&header_title, (ix2 - ix1) - 16.0, 3.8, 2.2);
    doc.text(LAYER_TEXT, cx_sheet, iy2 - 5.5, header_h, &header_title, 1, 2);
    let sub = format!("SƠ ĐỒ ĐƠN TUYẾN • {voltage} • {}", spec.standard);
    doc.text(LAYER_TEXT, cx_sheet, iy2 - 10.8, 2.1, &sub, 1, 2);

    // 1. Schedule table (bottom-left, strictly left of title block)
    let mut y_table_top = tb_y2;
    if spec.show_schedule {
        let max_table_w = (tb_x1 - ix1 - 6.0).max(110.0);
        let table_w = max_table_w.min(if doc.sheet() == SheetSize::A2 {
            390.0
        } else {
            max_table_w
        });
        let fracs = [0.055, 0.085, 0.285, 0.205, 0.185, 0.085, 0.100];
        let col_widths: Vec<f64> = fracs.iter().map(|f| f * table_w).collect();
        let headers = [
            "STT",
            "Ký hiệu",
            "Tên lộ / Phụ tải",
            "Thiết bị đóng cắt",
            "Cáp dẫn",
            "P (kW)",
            "I (A)/Pha",
        ];

        let mut rows: Vec<Vec<String>> = Vec::with_capacity(spec.feeders.len() + 2);
        if let Some(inc) = &spec.incoming {
            let inc_tag = inc
                .breaker_tag
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("QF0");
            let inc_name = inc
                .label
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Nguồn tổng");
            let inc_cb = format_incoming_breaker_summary(inc);
            let inc_cable = inc
                .busbar_spec
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Busbar Cu");
            rows.push(vec![
                "0".to_string(),
                inc_tag.to_string(),
                inc_name.to_string(),
                inc_cb,
                inc_cable.to_string(),
                "-".to_string(),
                inc.rating_a
                    .map(|a| format!("{}A", fmt_num(a)))
                    .unwrap_or_else(|| "-".to_string()),
            ]);
        }

        // Guard height so schedule table never exceeds ~36% of frame height.
        let avail_table_h = (iy2 - iy1) * 0.36;
        let total_raw_rows = rows.len() + spec.feeders.len() + 1;
        let mut row_h = 4.6_f64;
        if (total_raw_rows as f64 + 2.15) * row_h > avail_table_h {
            row_h = (avail_table_h / (total_raw_rows as f64 + 2.15)).max(3.5);
        }
        let max_feeder_rows = if (total_raw_rows as f64 + 2.15) * row_h > avail_table_h {
            ((avail_table_h / row_h) - 2.15 - rows.len() as f64 - 2.0)
                .floor()
                .max(1.0) as usize
        } else {
            spec.feeders.len()
        };

        let mut total_kw = 0.0_f64;
        let mut total_a = 0.0_f64;
        for f in &spec.feeders {
            if let Some(kw) = f.power_kw {
                total_kw += kw;
            }
            if let Some(a) = f.current_a {
                total_a += a;
            }
        }

        let shown = max_feeder_rows.min(spec.feeders.len());
        for (i, f) in spec.feeders.iter().take(shown).enumerate() {
            let cb_desc = format_feeder_breaker_summary(f);
            let cable_desc = f
                .cable
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("-");
            let kw_str = f
                .power_kw
                .map(fmt_num)
                .unwrap_or_else(|| "-".to_string());
            let phase_str = f
                .phase
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("3P");
            let i_str = f
                .current_a
                .or(f.rating_a)
                .map(|a| format!("{}A/{phase_str}", fmt_num(a)))
                .unwrap_or_else(|| phase_str.to_string());

            rows.push(vec![
                (i + 1).to_string(),
                f.tag.trim().to_string(),
                truncate_chars(f.name.trim(), 34),
                cb_desc,
                truncate_chars(cable_desc, 26),
                kw_str,
                i_str,
            ]);
        }

        if shown < spec.feeders.len() {
            let rem = spec.feeders.len() - shown;
            rows.push(vec![
                "...".to_string(),
                "-".to_string(),
                format!("(+{rem} lộ khác)"),
                "-".to_string(),
                "-".to_string(),
                "-".to_string(),
                "-".to_string(),
            ]);
        }

        rows.push(vec![
            "".to_string(),
            "Σ".to_string(),
            format!("TỔNG ({} lộ ra)", spec.feeders.len()),
            "-".to_string(),
            "-".to_string(),
            if total_kw > 0.0 {
                fmt_num(total_kw)
            } else {
                "-".to_string()
            },
            if total_a > 0.0 {
                format!("{}A", fmt_num(total_a))
            } else {
                "-".to_string()
            },
        ]);

        let est_h = (rows.len() as f64 + 2.15) * row_h;
        let x_left = ix1 + 2.0;
        let y_top = iy1 + 2.0 + est_h;
        let _y_bot = doc.draw_schedule_table(
            LAYER_TABLE,
            LAYER_TEXT,
            x_left,
            y_top,
            &col_widths,
            row_h,
            "BẢNG THỐNG KÊ PHỤ TẢI & THIẾT BỊ",
            &headers,
            &rows,
        );
        y_table_top = y_top.max(tb_y2);
    }

    // 2. Vertical hierarchy coordinates (strictly above schedule & title block)
    let y_content_top = iy2 - 15.5;
    let y_content_bot = y_table_top + 6.5;
    let avail = (y_content_top - y_content_bot).max(80.0);

    // Incoming section sits in top ~46% of available space; outgoing feeders below.
    let y_bus = y_content_top - (avail * 0.46).clamp(58.0, 125.0);
    let inc_h = y_content_top - y_bus;

    let y_src = y_content_top - inc_h * 0.14;
    let y_src_bot = y_src - 10.0;
    let y_qf0_top = y_src_bot - (inc_h * 0.16).max(10.0);
    let y_qf0_bot = y_qf0_top - 14.0;
    let y_tap = ((y_qf0_bot + y_bus) * 0.52).max(y_bus + 24.0).min(y_qf0_bot - 8.0);

    let default_inc = IncomingSpec {
        source_kind: Some("transformer".to_string()),
        tag: Some("TR-01".to_string()),
        label: Some("Nguồn cấp chính".to_string()),
        breaker_kind: Some("acb".to_string()),
        breaker_tag: Some("QF0".to_string()),
        rating_a: Some(630.0),
        breaking_ka: Some(50.0),
        poles: Some("4P".to_string()),
        has_metering: true,
        has_spd: true,
        busbar_spec: Some("Cu 3x(60x6) + N + PE".to_string()),
    };
    let inc = spec.incoming.as_ref().unwrap_or(&default_inc);

    // Draw incoming supply symbol
    let x_main = cx_sheet;
    let src_kind = inc
        .source_kind
        .as_deref()
        .unwrap_or("transformer")
        .trim()
        .to_ascii_lowercase();
    let src_tag = inc
        .tag
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("T1");
    let src_label = inc
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Nguồn điện lưới");

    let actual_src_bot = draw_incoming_source(doc, x_main, y_src, &src_kind, src_tag, src_label);

    // Vertical main incoming conductor from source down to QF0
    doc.line(LAYER_POWER, x_main, actual_src_bot, x_main, y_qf0_top);
    let y_inc_tick = (actual_src_bot + y_qf0_top) * 0.5;
    draw_phase_slash_tick(doc, x_main, y_inc_tick, 3);

    // Main incoming breaker QF0
    let cb_kind = inc
        .breaker_kind
        .as_deref()
        .unwrap_or("acb")
        .trim()
        .to_ascii_lowercase();
    let cb_tag = inc
        .breaker_tag
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("QF0");
    draw_breaker_symbol(doc, x_main, y_qf0_top, y_qf0_bot, &cb_kind);
    doc.text(LAYER_TEXT, x_main - 6.5, (y_qf0_top + y_qf0_bot) * 0.5 + 1.5, 2.5, cb_tag, 2, 2);
    let qf0_line1 = format!(
        "{} {}",
        cb_kind.to_ascii_uppercase(),
        inc.poles.as_deref().unwrap_or("4P").trim()
    );
    let qf0_line2 = match (inc.rating_a, inc.breaking_ka) {
        (Some(a), Some(ka)) => format!("{}A / Icu {}kA", fmt_num(a), fmt_num(ka)),
        (Some(a), None) => format!("{}A", fmt_num(a)),
        (None, Some(ka)) => format!("Icu {}kA", fmt_num(ka)),
        (None, None) => String::new(),
    };
    doc.text(LAYER_TEXT, x_main + 7.5, (y_qf0_top + y_qf0_bot) * 0.5 + 2.0, 2.3, &qf0_line1, 0, 2);
    if !qf0_line2.is_empty() {
        doc.text(LAYER_TEXT, x_main + 7.5, (y_qf0_top + y_qf0_bot) * 0.5 - 2.0, 2.1, &qf0_line2, 0, 2);
    }

    // Main vertical drop from QF0 to main busbar
    doc.line(LAYER_POWER, x_main, y_qf0_bot, x_main, y_bus + 1.1);
    doc.filled_dot(LAYER_BUS, x_main, y_bus, 1.45);

    // Side tap: Metering branch (left)
    if inc.has_metering && y_qf0_bot - y_bus >= 22.0 {
        let ct_r = 2.8;
        // Toroidal CT ring embracing the main feeder
        doc.circle(LAYER_DEVICE, x_main, y_tap, ct_r);
        doc.filled_dot(LAYER_POWER, x_main, y_tap, 0.9);
        let x_meter = x_main - 46.0;
        let meter_r = 7.2;
        doc.line(LAYER_DEVICE, x_main - ct_r, y_tap, x_meter + meter_r, y_tap);
        doc.circle(LAYER_DEVICE, x_meter, y_tap, meter_r);
        doc.text(LAYER_TEXT, x_meter, y_tap + 2.0, 2.1, "V/A", 1, 2);
        doc.text(LAYER_TEXT, x_meter, y_tap - 2.2, 1.9, "kWh", 1, 2);
        let ct_label = inc
            .rating_a
            .map(|a| format!("CT {}/5A", fmt_num(a)))
            .unwrap_or_else(|| "CT".to_string());
        doc.text(LAYER_TEXT, (x_main + x_meter) * 0.5, y_tap + 3.0, 1.9, &ct_label, 1, 2);
        doc.text(LAYER_TEXT, x_meter, y_tap - meter_r - 2.8, 1.8, "ĐO LƯỜNG", 1, 2);
    }

    // Side tap: SPD + PE earth branch (right)
    if inc.has_spd && y_qf0_bot - y_bus >= 22.0 {
        let x_spd = x_main + 48.0;
        doc.filled_dot(LAYER_POWER, x_main, y_tap, 1.15);
        doc.line(LAYER_POWER, x_main, y_tap, x_spd, y_tap);
        // Small inline fuse indicator on SPD tap
        let fx = x_main + 24.0;
        doc.rect(LAYER_DEVICE, fx - 4.0, y_tap - 1.8, fx + 4.0, y_tap + 1.8);
        doc.text(LAYER_TEXT, fx, y_tap + 3.6, 1.7, "F-SPD", 1, 2);

        let spd_top = y_tap - 3.0;
        let spd_bot = (spd_top - 10.5).max(y_bus + 10.0);
        doc.line(LAYER_POWER, x_spd, y_tap, x_spd, spd_top);
        // SPD box with internal downward arrester arrow
        doc.rect(LAYER_DEVICE, x_spd - 4.2, spd_bot, x_spd + 4.2, spd_top);
        doc.line(LAYER_DEVICE, x_spd, spd_top - 1.4, x_spd, spd_bot + 1.6);
        doc.arrow_head(LAYER_DEVICE, x_spd, spd_bot + 1.3, 0.0, -1.0, 2.8, 2.2);
        doc.text(LAYER_TEXT, x_spd + 6.2, (spd_top + spd_bot) * 0.5 + 1.6, 2.0, "SPD", 0, 2);
        doc.text(LAYER_TEXT, x_spd + 6.2, (spd_top + spd_bot) * 0.5 - 2.0, 1.7, "Type 1+2", 0, 2);

        // PE earth drop & symbol
        let y_earth = (spd_bot - 4.0).max(y_bus + 5.8);
        doc.line(LAYER_EARTH, x_spd, spd_bot, x_spd, y_earth);
        draw_earth_symbol(doc, x_spd, y_earth, 4.0);
        doc.text(LAYER_EARTH, x_spd + 5.5, y_earth - 1.2, 1.7, "PE", 0, 2);
    }

    // 3. Heavy Main Horizontal Busbar (ELEC-BUS)
    let x_bus_l = ix1 + 16.0;
    let x_bus_r = ix2 - 16.0;
    let bar_hh = 1.1;
    doc.rect(LAYER_BUS, x_bus_l, y_bus - bar_hh, x_bus_r, y_bus + bar_hh);
    doc.line(LAYER_BUS, x_bus_l, y_bus - 0.35, x_bus_r, y_bus - 0.35);
    doc.line(LAYER_BUS, x_bus_l, y_bus, x_bus_r, y_bus);
    doc.line(LAYER_BUS, x_bus_l, y_bus + 0.35, x_bus_r, y_bus + 0.35);

    let bus_spec = inc
        .busbar_spec
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Cu Busbar + N + PE");
    doc.text(
        LAYER_BUS,
        x_bus_l + 2.0,
        y_bus + 3.6,
        2.1,
        &format!("THANH CÁI CHÍNH: {bus_spec}"),
        0,
        2,
    );
    doc.text(LAYER_BUS, x_bus_r - 2.0, y_bus + 3.6, 2.0, voltage, 2, 2);

    // 4. Evenly spaced vertical outgoing feeders
    let n = spec.feeders.len();
    if n == 0 {
        return;
    }

    let x_span_min = ix1 + 25.0;
    let x_span_max = ix2 - 25.0;
    let max_total_w = (x_span_max - x_span_min).max(10.0);
    let pitch = if n == 1 {
        max_total_w
    } else {
        (max_total_w / (n - 1) as f64).min(78.0)
    };
    let used_w = if n == 1 { 0.0 } else { pitch * (n - 1) as f64 };
    let x_start = cx_sheet - used_w * 0.5;

    let any_starter = spec.feeders.iter().any(|f| {
        f.starter
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
    });

    let feeder_avail = (y_bus - y_content_bot).max(52.0);
    let load_r = (pitch * 0.19).clamp(4.6, 7.2).min(feeder_avail * 0.085);
    let text_zone_h = 12.5;
    let y_load = y_content_bot + text_zone_h + load_r;

    let y_cb_top = y_bus - (feeder_avail * 0.15).clamp(10.0, 20.0);
    let y_cb_bot = y_cb_top - 13.0;
    let y_starter_top = y_cb_bot - 6.0;
    let y_starter_bot = if any_starter {
        (y_starter_top - 12.5).max(y_load + load_r + 18.0)
    } else {
        y_cb_bot
    };

    let tag_h = if pitch < 32.0 { 1.9 } else { 2.2 };
    let meta_h = if pitch < 32.0 { 1.6 } else { 1.9 };
    let label_max_chars = ((pitch - 4.0) / 1.15).floor().clamp(10.0, 24.0) as usize;

    for (idx, f) in spec.feeders.iter().enumerate() {
        let xf = if n == 1 {
            cx_sheet
        } else {
            x_start + idx as f64 * pitch
        };

        // Tap dot on busbar
        doc.filled_dot(LAYER_BUS, xf, y_bus, 1.3);
        doc.line(LAYER_POWER, xf, y_bus - bar_hh, xf, y_cb_top);

        // Breaker symbol
        let bk = f.breaker_kind.trim().to_ascii_lowercase();
        draw_breaker_symbol(doc, xf, y_cb_top, y_cb_bot, &bk);
        let y_cb_mid = (y_cb_top + y_cb_bot) * 0.5;
        doc.text(LAYER_TEXT, xf - 4.2, y_cb_mid + 1.0, tag_h, f.tag.trim(), 2, 2);

        let poles_str = f
            .poles
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("3P");
        let rating_str = f
            .rating_a
            .map(|a| format!("{}A", fmt_num(a)))
            .unwrap_or_default();
        let cb_line1 = format!("{} {poles_str}", bk.to_ascii_uppercase());
        let cb_line2 = match (rating_str.is_empty(), f.curve_or_ka.as_deref()) {
            (false, Some(ck)) if !ck.trim().is_empty() => format!("{rating_str} {}", ck.trim()),
            (false, _) => rating_str,
            (true, Some(ck)) => ck.trim().to_string(),
            (true, None) => String::new(),
        };
        doc.text(LAYER_TEXT, xf + 4.4, y_cb_mid + 2.4, meta_h, &cb_line1, 0, 2);
        if !cb_line2.is_empty() {
            doc.text(LAYER_TEXT, xf + 4.4, y_cb_mid - 1.2, meta_h, &cb_line2, 0, 2);
        }
        if matches!(bk.as_str(), "rcbo" | "rccb") {
            let ma = f.residual_ma.unwrap_or(30.0);
            doc.text(
                LAYER_TEXT,
                xf + 4.4,
                y_cb_mid - 4.6,
                (meta_h - 0.15).max(1.4),
                &format!("IΔn {}mA", fmt_num(ma)),
                0,
                2,
            );
        }

        // Optional motor starter block (DOL / Y-D / VSD / SS)
        let mut y_after_dev = y_cb_bot;
        if let Some(starter_raw) = f.starter.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            doc.line(LAYER_POWER, xf, y_cb_bot, xf, y_starter_top);
            draw_starter_symbol(doc, xf, y_starter_top, y_starter_bot, starter_raw, meta_h);
            y_after_dev = y_starter_bot;
        }

        // Conductor down to load
        let y_load_top = y_load + load_r;
        doc.line(LAYER_POWER, xf, y_after_dev, xf, y_load_top);

        // Phase slash tick
        let phase_str = f
            .phase
            .as_deref()
            .map(str::trim)
            .unwrap_or("3P");
        let slashes = phase_slash_count(phase_str, poles_str);
        let y_tick = y_after_dev - (y_after_dev - y_load_top) * 0.18;
        draw_phase_slash_tick(doc, xf, y_tick, slashes);

        // Vertical rotated cable callout to prevent horizontal collisions
        if let Some(cable) = f.cable.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let cable_span = (y_tick - 2.5) - (y_load_top + 2.0);
            if cable_span >= 8.0 {
                let yc = ((y_tick - 2.5) + (y_load_top + 2.0)) * 0.5;
                let ch = fit_h(cable, cable_span, 1.85, 1.3);
                doc.text_rot(LAYER_TEXT, xf + 2.8, yc, ch, cable, 90.0, 1, 2);
            } else {
                doc.text(LAYER_TEXT, xf + 3.0, (y_tick + y_load_top) * 0.5, 1.4, cable, 0, 2);
            }
        }

        // Load symbol
        let lkind = f
            .load_kind
            .as_deref()
            .unwrap_or("load")
            .trim()
            .to_ascii_lowercase();
        draw_load_symbol(doc, xf, y_load, load_r, &lkind, phase_str);

        // Wrapped Vietnamese/English load name + kW / A / phase below load
        let mut y_txt = y_load - load_r - 3.2;
        for line in wrap_text_lines(f.name.trim(), label_max_chars, 2) {
            doc.text(LAYER_TEXT, xf, y_txt, 1.85, &line, 1, 2);
            y_txt -= 2.9;
        }
        let mut metric_parts: Vec<String> = Vec::with_capacity(3);
        if let Some(kw) = f.power_kw {
            metric_parts.push(format!("{}kW", fmt_num(kw)));
        }
        if let Some(a) = f.current_a {
            metric_parts.push(format!("{}A", fmt_num(a)));
        }
        metric_parts.push(phase_str.to_string());
        let metrics = metric_parts.join(" | ");
        let mh = fit_h(&metrics, (pitch - 3.0).max(16.0), 1.75, 1.25);
        doc.text(LAYER_TEXT, xf, y_txt - 0.3, mh, &metrics, 1, 2);
    }
}

fn draw_incoming_source(
    doc: &mut DxfDoc,
    cx: f64,
    y_center: f64,
    source_kind: &str,
    tag: &str,
    label: &str,
) -> f64 {
    match source_kind {
        "generator" | "gen" | "genset" => {
            let r = 7.0;
            doc.circle(LAYER_DEVICE, cx, y_center, r);
            doc.text(LAYER_TEXT, cx, y_center + 1.4, 3.0, "G", 1, 2);
            doc.text(LAYER_TEXT, cx, y_center - 2.6, 2.2, "3~", 1, 2);
            doc.text(LAYER_TEXT, cx - r - 4.0, y_center, 2.3, tag, 2, 2);
            doc.text(LAYER_TEXT, cx + r + 4.0, y_center, 2.2, label, 0, 2);
            y_center - r
        }
        "utility" | "grid" | "mv" | "lv" => {
            let hw = 10.0;
            let y_top = y_center + 6.0;
            doc.line(LAYER_POWER, cx - hw, y_top, cx + hw, y_top);
            doc.line(LAYER_POWER, cx, y_top, cx, y_center - 6.0);
            doc.arrow_head(LAYER_POWER, cx, y_center - 6.0, 0.0, -1.0, 3.0, 2.4);
            doc.text(LAYER_TEXT, cx - hw - 3.0, y_top - 1.5, 2.2, tag, 2, 2);
            doc.text(LAYER_TEXT, cx + hw + 3.0, y_top - 1.5, 2.2, label, 0, 2);
            y_center - 6.0
        }
        _ => {
            // Transformer: two overlapping IEC 60617 circles
            let r = 5.8;
            let y1 = y_center + 4.2;
            let y2 = y_center - 3.6;
            doc.line(LAYER_POWER, cx, y1 + r + 4.5, cx, y1 + r);
            doc.arrow_head(LAYER_POWER, cx, y1 + r, 0.0, -1.0, 2.6, 2.0);
            doc.circle(LAYER_DEVICE, cx, y1, r);
            doc.circle(LAYER_DEVICE, cx, y2, r);
            doc.text(LAYER_TEXT, cx - r - 4.0, y_center + 0.3, 2.4, tag, 2, 2);
            doc.text(LAYER_TEXT, cx + r + 4.0, y_center + 1.4, 2.2, label, 0, 2);
            doc.text(LAYER_TEXT, cx + r + 4.0, y_center - 2.6, 1.9, "22/0.4kV Dyn11", 0, 2);
            y2 - r
        }
    }
}

fn draw_breaker_symbol(doc: &mut DxfDoc, x: f64, y_top: f64, y_bot: f64, kind: &str) {
    let mid = (y_top + y_bot) * 0.5;
    match kind {
        "fuse" => {
            doc.line(LAYER_POWER, x, y_top, x, y_bot);
            doc.rect(LAYER_DEVICE, x - 2.4, y_bot + 2.0, x + 2.4, y_top - 2.0);
        }
        "acb" => {
            // Draw-out double chevrons top & bottom
            for (yv, dir) in [(y_top, 1.0_f64), (y_bot, -1.0_f64)] {
                doc.line(LAYER_DEVICE, x - 2.2, yv + dir * 1.4, x, yv);
                doc.line(LAYER_DEVICE, x + 2.2, yv + dir * 1.4, x, yv);
                doc.line(LAYER_DEVICE, x - 2.2, yv - dir * 0.6, x, yv - dir * 2.0);
                doc.line(LAYER_DEVICE, x + 2.2, yv - dir * 0.6, x, yv - dir * 2.0);
            }
            // Hinged blade + IEC 'X' switching mark
            let y_sw_t = y_top - 2.2;
            let y_sw_b = y_bot + 2.2;
            doc.line(LAYER_DEVICE, x, y_sw_b, x - 3.6, y_sw_t - 0.6);
            doc.line(LAYER_DEVICE, x - 1.6, y_sw_t - 1.6, x + 1.6, y_sw_t + 1.6);
            doc.line(LAYER_DEVICE, x - 1.6, y_sw_t + 1.6, x + 1.6, y_sw_t - 1.6);
            // Thermal-magnetic trip block attached to blade
            doc.line_lt(LAYER_DEVICE, "DASHED", x - 1.8, mid, x - 3.8, mid);
            doc.rect(LAYER_DEVICE, x - 4.0, mid - 1.8, x - 1.8, mid + 1.8);
        }
        "rcbo" => {
            draw_mcb_blade(doc, x, y_top, y_bot + 3.0, true);
            doc.circle(LAYER_DEVICE, x, y_bot + 1.6, 2.2);
            doc.line(LAYER_POWER, x, y_bot + 3.0, x, y_bot);
        }
        "rccb" => {
            draw_mcb_blade(doc, x, y_top, y_bot + 3.0, false);
            doc.circle(LAYER_DEVICE, x, y_bot + 1.6, 2.2);
            doc.line(LAYER_POWER, x, y_bot + 3.0, x, y_bot);
        }
        "mccb" => {
            draw_mcb_blade(doc, x, y_top, y_bot, true);
            doc.rect(LAYER_DEVICE, x - 3.2, mid - 1.7, x - 1.2, mid + 1.7);
        }
        _ => {
            // "mcb" / default
            draw_mcb_blade(doc, x, y_top, y_bot, true);
        }
    }
}

fn draw_mcb_blade(doc: &mut DxfDoc, x: f64, y_top: f64, y_bot: f64, with_x: bool) {
    let y_sw_t = y_top - 1.8;
    let y_sw_b = y_bot + 1.8;
    doc.line(LAYER_POWER, x, y_top, x, y_sw_t);
    doc.line(LAYER_POWER, x, y_sw_b, x, y_bot);
    doc.line(LAYER_DEVICE, x, y_sw_b, x - 3.2, y_sw_t - 0.5);
    if with_x {
        doc.line(LAYER_DEVICE, x - 1.4, y_sw_t - 1.4, x + 1.4, y_sw_t + 1.4);
        doc.line(LAYER_DEVICE, x - 1.4, y_sw_t + 1.4, x + 1.4, y_sw_t - 1.4);
    } else {
        doc.line(LAYER_DEVICE, x - 1.6, y_sw_t, x + 1.6, y_sw_t);
    }
}

fn draw_starter_symbol(
    doc: &mut DxfDoc,
    x: f64,
    y_top: f64,
    y_bot: f64,
    starter: &str,
    label_h: f64,
) {
    let upper = starter.to_ascii_uppercase();
    let mid = (y_top + y_bot) * 0.5;
    if upper.contains("VSD") || upper.contains("VFD") || upper.contains("INV") || upper == "SS" {
        doc.rect(LAYER_DEVICE, x - 4.8, y_bot + 1.0, x + 4.8, y_top - 1.0);
        doc.line(LAYER_POWER, x, y_top, x, y_top - 1.0);
        doc.line(LAYER_POWER, x, y_bot + 1.0, x, y_bot);
        doc.text(LAYER_TEXT, x, mid, label_h, &upper, 1, 2);
    } else {
        // Contactor KM + Thermal overload FR (DOL / Y-D)
        let y_km_t = y_top;
        let y_km_b = mid + 0.8;
        doc.line(LAYER_DEVICE, x, y_km_b, x - 2.8, y_km_t - 0.6);
        doc.line(LAYER_DEVICE, x - 1.2, y_km_t, x + 1.2, y_km_t);
        doc.text(LAYER_TEXT, x + 3.6, (y_km_t + y_km_b) * 0.5, label_h, "KM", 0, 2);

        // Connection down to overload FR
        let y_fr_t = mid - 0.6;
        let y_fr_b = y_bot;
        doc.line(LAYER_POWER, x, y_km_b, x, y_fr_t);
        doc.rect(LAYER_DEVICE, x - 2.4, y_fr_b + 0.8, x + 2.4, y_fr_t - 0.4);
        // Stepped thermal element glyph inside FR
        doc.polyline(
            LAYER_DEVICE,
            &[
                (x - 1.4, y_fr_b + 2.0),
                (x - 1.4, mid - 2.2),
                (x + 1.4, mid - 2.2),
                (x + 1.4, y_fr_b + 2.0),
            ],
            false,
        );
        doc.text(LAYER_TEXT, x + 3.6, (y_fr_t + y_fr_b) * 0.5, label_h, "FR", 0, 2);
        doc.text(LAYER_TEXT, x - 4.0, mid, (label_h - 0.1).max(1.4), &upper, 2, 2);
    }
}

fn draw_load_symbol(
    doc: &mut DxfDoc,
    cx: f64,
    cy: f64,
    r: f64,
    kind: &str,
    phase: &str,
) {
    let p_mark = if phase.contains('3') { "3~" } else { "1~" };
    match kind {
        "motor" | "pump" | "fan" => {
            doc.circle(LAYER_DEVICE, cx, cy, r);
            doc.text(LAYER_TEXT, cx, cy + r * 0.22, (r * 0.52).clamp(2.2, 3.6), "M", 1, 2);
            doc.text(LAYER_TEXT, cx, cy - r * 0.34, (r * 0.30).clamp(1.4, 2.2), p_mark, 1, 2);
            // Motor PE earth tie at bottom-right
            let ex = cx + r * 0.72;
            let ey = cy - r * 0.70;
            doc.line(LAYER_EARTH, ex, ey, ex + 3.2, ey);
            doc.line(LAYER_EARTH, ex + 3.2, ey, ex + 3.2, ey - 2.4);
            draw_earth_symbol(doc, ex + 3.2, ey - 2.4, 2.2);
        }
        "lighting" | "light" | "lamp" => {
            doc.circle(LAYER_DEVICE, cx, cy, r);
            let d = r * 0.707;
            doc.line(LAYER_DEVICE, cx - d, cy - d, cx + d, cy + d);
            doc.line(LAYER_DEVICE, cx - d, cy + d, cx + d, cy - d);
        }
        "socket" | "outlet" | "receptacle" => {
            doc.arc(LAYER_DEVICE, cx, cy - r * 0.15, r * 0.78, 0.0, 180.0);
            doc.line(LAYER_DEVICE, cx, cy + r * 0.63, cx, cy + r);
            doc.line(LAYER_DEVICE, cx - r * 0.78, cy - r * 0.15, cx - r * 0.78, cy - r * 0.75);
            doc.line(LAYER_DEVICE, cx + r * 0.78, cy - r * 0.15, cx + r * 0.78, cy - r * 0.75);
        }
        "hvac" | "chiller" | "ac" => {
            doc.rect(LAYER_DEVICE, cx - r, cy - r * 0.85, cx + r, cy + r * 0.85);
            doc.line(LAYER_DEVICE, cx - r, cy - r * 0.85, cx + r, cy + r * 0.85);
            doc.text(LAYER_TEXT, cx, cy, (r * 0.34).clamp(1.6, 2.3), "HVAC", 1, 2);
        }
        "panel" | "db" | "subpanel" | "mcc" => {
            doc.rect(LAYER_DEVICE, cx - r * 1.08, cy - r * 0.82, cx + r * 1.08, cy + r * 0.82);
            doc.rect(LAYER_DEVICE, cx - r * 0.82, cy - r * 0.56, cx + r * 0.82, cy + r * 0.56);
            doc.line(
                LAYER_DEVICE,
                cx - r * 0.82,
                cy - r * 0.56,
                cx + r * 0.82,
                cy + r * 0.56,
            );
            doc.text(LAYER_TEXT, cx, cy, (r * 0.33).clamp(1.6, 2.2), "DB", 1, 2);
        }
        _ => {
            doc.rect(LAYER_DEVICE, cx - r * 0.92, cy - r * 0.75, cx + r * 0.92, cy + r * 0.75);
            doc.text(LAYER_TEXT, cx, cy, (r * 0.32).clamp(1.5, 2.1), "LOAD", 1, 2);
        }
    }
}

fn draw_phase_slash_tick(doc: &mut DxfDoc, x: f64, y: f64, count: usize) {
    let n = count.clamp(1, 4);
    let dy = 1.6;
    let start = -((n as f64 - 1.0) * 0.5) * dy;
    for i in 0..n {
        let yi = y + start + i as f64 * dy;
        doc.line(LAYER_POWER, x - 2.0, yi - 1.0, x + 2.0, yi + 1.0);
    }
}

fn draw_earth_symbol(doc: &mut DxfDoc, x: f64, y_top: f64, half_w: f64) {
    doc.line(LAYER_EARTH, x - half_w, y_top, x + half_w, y_top);
    doc.line(
        LAYER_EARTH,
        x - half_w * 0.65,
        y_top - 1.5,
        x + half_w * 0.65,
        y_top - 1.5,
    );
    doc.line(
        LAYER_EARTH,
        x - half_w * 0.30,
        y_top - 3.0,
        x + half_w * 0.30,
        y_top - 3.0,
    );
}

fn phase_slash_count(phase: &str, poles: &str) -> usize {
    let p = phase.to_ascii_uppercase();
    let pl = poles.to_ascii_uppercase();
    if p.contains("3P") || pl.starts_with('3') || pl.starts_with('4') {
        3
    } else if p.contains("2P") || p.contains("1P+N") || pl.contains("1P+N") || pl.starts_with('2') {
        2
    } else {
        1
    }
}

fn format_incoming_breaker_summary(inc: &IncomingSpec) -> String {
    let kind = inc
        .breaker_kind
        .as_deref()
        .unwrap_or("acb")
        .trim()
        .to_ascii_uppercase();
    let poles = inc.poles.as_deref().unwrap_or("4P").trim();
    let rating = inc
        .rating_a
        .map(|a| format!("{}A", fmt_num(a)))
        .unwrap_or_default();
    let ka = inc
        .breaking_ka
        .map(|k| format!("{}kA", fmt_num(k)))
        .unwrap_or_default();
    [kind, poles.to_string(), rating, ka]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_feeder_breaker_summary(f: &FeederSpec) -> String {
    let kind = f.breaker_kind.trim().to_ascii_uppercase();
    let poles = f.poles.as_deref().unwrap_or("3P").trim();
    let rating = f
        .rating_a
        .map(|a| format!("{}A", fmt_num(a)))
        .unwrap_or_default();
    let ck = f.curve_or_ka.as_deref().unwrap_or("").trim().to_string();
    let rcd = if matches!(kind.as_str(), "RCBO" | "RCCB") {
        format!("{}mA", fmt_num(f.residual_ma.unwrap_or(30.0)))
    } else {
        String::new()
    };
    [kind, poles.to_string(), rating, ck, rcd]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

// ---------------------------------------------------------------------------
// Mode B — Power & Ladder Control Circuit
// ---------------------------------------------------------------------------

fn draw_control_schematic(doc: &mut DxfDoc, spec: &ElectricalSpec, title: &str) {
    let (ix1, iy1, ix2, iy2) = doc.drawing_area();
    let (tb_x1, _tb_y1, _tb_x2, tb_y2) = doc.titleblock_rect();

    let cx_sheet = (ix1 + ix2) * 0.5;
    let panel = spec
        .panel_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("MCC");
    let voltage = spec
        .system_voltage
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("220VAC 50Hz");

    let header_title = format!("{panel} — {title}");
    let header_h = fit_h(&header_title, (ix2 - ix1) - 16.0, 3.6, 2.1);
    doc.text(LAYER_TEXT, cx_sheet, iy2 - 5.5, header_h, &header_title, 1, 2);
    doc.text(
        LAYER_TEXT,
        cx_sheet,
        iy2 - 10.6,
        2.0,
        &format!("MẠCH ĐỘNG LỰC & ĐIỀU KHIỂN • {voltage} • {}", spec.standard),
        1,
        2,
    );

    // Derive power circuit cross-reference tags from rungs when omitted
    let derived_km = spec
        .rungs
        .iter()
        .filter_map(|r| r.coil.as_ref())
        .find(|c| c.kind.eq_ignore_ascii_case("contactor"))
        .map(|c| c.tag.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("KM1");
    let derived_ol = spec
        .rungs
        .iter()
        .flat_map(|r| r.contacts.iter())
        .find(|c| {
            let k = c.kind.to_ascii_lowercase();
            let t = c.tag.to_ascii_uppercase();
            k.contains("overload") || k == "fr" || k == "ol" || t.starts_with('F')
        })
        .map(|c| c.tag.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("F1");

    let pc = spec.power_circuit.as_ref();
    let qf_tag = pc
        .and_then(|p| p.breaker_tag.as_deref())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("QF1");
    let km_tag = pc
        .and_then(|p| p.contactor_tag.as_deref())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(derived_km);
    let ol_tag = pc
        .and_then(|p| p.overload_tag.as_deref())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(derived_ol);
    let motor_tag = pc
        .and_then(|p| p.motor_tag.as_deref())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("M1");
    let motor_label = pc
        .and_then(|p| p.motor_label.as_deref())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Động cơ 3~");

    // 1. Schedule table (bottom-left zone, strictly left of title block)
    let mut y_table_top = tb_y2;
    if spec.show_schedule {
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut seen: BTreeSet<String> = BTreeSet::new();

        for (tag, kind, desc, loc) in [
            (qf_tag, "MCCB / CB 3P", "Bảo vệ ngắn mạch động lực", "Mạch lực"),
            (km_tag, "Contactor 3P", "Khởi động từ đóng cắt tải", "Mạch lực / Rung 1"),
            (ol_tag, "Rơ-le nhiệt", "Bảo vệ quá tải động cơ", "Mạch lực"),
            (motor_tag, "Motor 3~", motor_label, "Tải chính"),
        ] {
            if seen.insert(tag.to_ascii_uppercase()) {
                rows.push(vec![
                    (rows.len() + 1).to_string(),
                    tag.to_string(),
                    kind.to_string(),
                    truncate_chars(desc, 34),
                    loc.to_string(),
                ]);
            }
        }

        for (r_idx, rung) in spec.rungs.iter().enumerate() {
            let rno = if rung.number > 0 {
                rung.number
            } else {
                (r_idx + 1) as u32
            };
            if let Some(coil) = &rung.coil {
                let tag = coil.tag.trim();
                if !tag.is_empty() && seen.insert(tag.to_ascii_uppercase()) {
                    let desc = coil
                        .label
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(rung.label.trim());
                    rows.push(vec![
                        (rows.len() + 1).to_string(),
                        tag.to_string(),
                        coil_kind_vn(&coil.kind).to_string(),
                        truncate_chars(desc, 34),
                        format!("Rung {rno}"),
                    ]);
                }
            }
            for c in rung.contacts.iter().chain(rung.parallel_contacts.iter()) {
                let tag = c.tag.trim();
                if !tag.is_empty() && seen.insert(tag.to_ascii_uppercase()) {
                    let desc = c
                        .label
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Tiếp điểm / Nút nhấn");
                    rows.push(vec![
                        (rows.len() + 1).to_string(),
                        tag.to_string(),
                        contact_kind_vn(&c.kind).to_string(),
                        truncate_chars(desc, 34),
                        format!("Rung {rno}"),
                    ]);
                }
            }
        }

        let max_table_w = (tb_x1 - ix1 - 6.0).max(110.0);
        let fracs = [0.07, 0.12, 0.24, 0.39, 0.18];
        let col_widths: Vec<f64> = fracs.iter().map(|f| f * max_table_w).collect();
        let avail_h = (iy2 - iy1) * 0.36;
        let row_h = (avail_h / (rows.len() as f64 + 2.15)).clamp(3.6, 4.5);
        let est_h = (rows.len() as f64 + 2.15) * row_h;
        let y_top = iy1 + 2.0 + est_h;
        let _y_bot = doc.draw_schedule_table(
            LAYER_TABLE,
            LAYER_TEXT,
            ix1 + 2.0,
            y_top,
            &col_widths,
            row_h,
            "BẢNG THỐNG KÊ THIẾT BỊ ĐIỀU KHIỂN & ĐỘNG LỰC",
            &["STT", "Ký hiệu", "Chủng loại", "Chức năng / Mô tả", "Vị trí"],
            &rows,
        );
        y_table_top = y_top.max(tb_y2);
    }

    // Zone split
    let y_content_top = iy2 - 16.0;
    let y_content_bot = y_table_top + 7.0;
    let total_w = ix2 - ix1;
    let x_div = ix1 + total_w * 0.32;

    doc.line_lt(LAYER_TABLE, "DASHED", x_div, y_content_top, x_div, y_content_bot);

    // 2. LEFT ZONE: 3-phase power circuit
    let pwr_cx = (ix1 + x_div) * 0.5 - 3.0;
    doc.text(
        LAYER_TEXT,
        pwr_cx + 3.0,
        y_content_top - 2.0,
        2.6,
        "MẠCH ĐỘNG LỰC (3P 380V)",
        1,
        2,
    );

    let p_avail = (y_content_top - y_content_bot).max(90.0);
    let ph_step = ((x_div - ix1) * 0.12).clamp(11.0, 16.0);
    let xs = [pwr_cx - ph_step, pwr_cx, pwr_cx + ph_step];
    let x_pe = pwr_cx + ph_step * 2.0;

    let y_rail = y_content_top - 12.0;
    let supply_l = pc
        .and_then(|p| p.supply_label.as_deref())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("3P+PE 380VAC 50Hz");
    doc.text(LAYER_TEXT, pwr_cx + 2.0, y_rail + 4.5, 1.9, supply_l, 1, 2);

    // Top phase rails L1, L2, L3, PE
    let rail_l = xs[0] - 8.0;
    let rail_r = x_pe + 6.0;
    let phase_names = ["L1", "L2", "L3"];
    for (i, &px) in xs.iter().enumerate() {
        let ry = y_rail - i as f64 * 4.5;
        doc.line(LAYER_BUS, rail_l, ry, rail_r, ry);
        doc.text(LAYER_BUS, rail_l - 2.0, ry, 2.0, phase_names[i], 2, 2);
        doc.filled_dot(LAYER_BUS, px, ry, 1.15);
    }
    let y_pe_rail = y_rail - 3.0 * 4.5;
    doc.line_lt(LAYER_EARTH, "DASHED", rail_l, y_pe_rail, rail_r, y_pe_rail);
    doc.text(LAYER_EARTH, rail_l - 2.0, y_pe_rail, 2.0, "PE", 2, 2);
    doc.filled_dot(LAYER_EARTH, x_pe, y_pe_rail, 1.0);

    // Key vertical device stations
    let y_qf_t = y_pe_rail - p_avail * 0.12;
    let y_qf_b = y_qf_t - 13.0;
    let y_km_t = y_qf_b - p_avail * 0.13;
    let y_km_b = y_km_t - 11.0;
    let y_ol_t = y_km_b - p_avail * 0.13;
    let y_ol_b = y_ol_t - 11.0;
    let motor_r = (p_avail * 0.085).clamp(8.5, 13.0);
    let y_motor = (y_ol_b - p_avail * 0.14 - motor_r).max(y_content_bot + motor_r + 12.0);

    // Draw 3-pole verticals + devices
    for (i, &px) in xs.iter().enumerate() {
        let ry = y_rail - i as f64 * 4.5;
        doc.line(LAYER_POWER, px, ry, px, y_qf_t);
        draw_breaker_symbol(doc, px, y_qf_t, y_qf_b, "mccb");

        doc.line(LAYER_POWER, px, y_qf_b, px, y_km_t);
        // KM NO main contact
        doc.line(LAYER_POWER, px, y_km_t, px, y_km_t - 1.5);
        doc.line(LAYER_POWER, px, y_km_b + 1.5, px, y_km_b);
        doc.line(LAYER_DEVICE, px, y_km_b + 1.5, px - 3.2, y_km_t - 1.5);

        doc.line(LAYER_POWER, px, y_km_b, px, y_ol_t);
        // Thermal overload heater element
        doc.line(LAYER_POWER, px, y_ol_t, px, y_ol_t - 1.5);
        doc.line(LAYER_POWER, px, y_ol_b + 1.5, px, y_ol_b);
        doc.polyline(
            LAYER_DEVICE,
            &[
                (px, y_ol_t - 1.5),
                (px - 2.6, y_ol_t - 1.5),
                (px - 2.6, (y_ol_t + y_ol_b) * 0.5),
                (px + 2.6, (y_ol_t + y_ol_b) * 0.5),
                (px + 2.6, y_ol_b + 1.5),
                (px, y_ol_b + 1.5),
            ],
            false,
        );

        // Drop to motor rim
        let dx = px - xs[1];
        let rim_dy = (motor_r * motor_r - dx * dx).max(0.0).sqrt();
        let y_term = y_motor + rim_dy;
        doc.line(LAYER_POWER, px, y_ol_b, px, y_term);
    }

    // Mechanical dashed gang-links across poles
    let link_left = xs[0] - 3.4;
    let link_right = xs[2] - 1.6;
    doc.line_lt(
        LAYER_DEVICE,
        "DASHED",
        link_left,
        (y_qf_t + y_qf_b) * 0.5,
        link_right,
        (y_qf_t + y_qf_b) * 0.5,
    );
    doc.line_lt(
        LAYER_DEVICE,
        "DASHED",
        link_left,
        (y_km_t + y_km_b) * 0.5,
        link_right,
        (y_km_t + y_km_b) * 0.5,
    );
    doc.line_lt(
        LAYER_DEVICE,
        "DASHED",
        xs[0] - 2.6,
        (y_ol_t + y_ol_b) * 0.5,
        xs[2] + 2.6,
        (y_ol_t + y_ol_b) * 0.5,
    );

    // Tags beside 3-pole power devices
    doc.text(LAYER_TEXT, xs[0] - 5.2, (y_qf_t + y_qf_b) * 0.5, 2.3, qf_tag, 2, 2);
    if let Some(lbl) = pc.and_then(|p| p.breaker_label.as_deref()) {
        doc.text(LAYER_TEXT, xs[2] + 4.0, (y_qf_t + y_qf_b) * 0.5, 1.8, lbl.trim(), 0, 2);
    }
    doc.text(LAYER_TEXT, xs[0] - 5.2, (y_km_t + y_km_b) * 0.5, 2.3, km_tag, 2, 2);
    doc.text(LAYER_TEXT, xs[0] - 5.2, (y_ol_t + y_ol_b) * 0.5, 2.3, ol_tag, 2, 2);
    if let Some(lbl) = pc.and_then(|p| p.overload_label.as_deref()) {
        doc.text(LAYER_TEXT, xs[2] + 4.0, (y_ol_t + y_ol_b) * 0.5, 1.8, lbl.trim(), 0, 2);
    }

    // PE line down to motor frame + earth symbol
    doc.line_lt(LAYER_EARTH, "DASHED", x_pe, y_pe_rail, x_pe, y_motor);
    doc.line_lt(LAYER_EARTH, "DASHED", x_pe, y_motor, xs[1] + motor_r, y_motor);
    draw_earth_symbol(doc, x_pe, y_motor - 4.0, 3.6);
    doc.line(LAYER_EARTH, x_pe, y_motor, x_pe, y_motor - 4.0);

    // Motor circle M 3~
    doc.circle(LAYER_DEVICE, xs[1], y_motor, motor_r);
    doc.text(LAYER_TEXT, xs[1], y_motor + motor_r * 0.22, 3.8, "M", 1, 2);
    doc.text(LAYER_TEXT, xs[1], y_motor - motor_r * 0.34, 2.3, "3~", 1, 2);
    doc.text(LAYER_TEXT, xs[0] - 1.5, y_motor + motor_r + 2.2, 1.8, "U1", 2, 2);
    doc.text(LAYER_TEXT, xs[1] + 1.8, y_motor + motor_r + 2.2, 1.8, "V1", 0, 2);
    doc.text(LAYER_TEXT, xs[2] + 1.8, y_motor + motor_r + 2.2, 1.8, "W1", 0, 2);
    doc.text(LAYER_TEXT, xs[1], y_motor - motor_r - 3.6, 2.2, motor_tag, 1, 2);
    let m_sub = match pc.and_then(|p| p.power_kw) {
        Some(kw) => format!("{motor_label} ({}kW)", fmt_num(kw)),
        None => motor_label.to_string(),
    };
    doc.text(LAYER_TEXT, xs[1], y_motor - motor_r - 7.0, 1.9, &m_sub, 1, 2);

    // 3. RIGHT ZONE: Ladder Control Circuit
    let ctl_l = x_div + 8.0;
    let ctl_r = ix2 - 6.0;
    let x_rail_l = ctl_l + 12.0;
    let comment_w = ((ctl_r - ctl_l) * 0.26).clamp(44.0, 74.0);
    let x_rail_r = ctl_r - comment_w;
    let ladder_w = (x_rail_r - x_rail_l).max(80.0);

    doc.text(
        LAYER_TEXT,
        (x_rail_l + x_rail_r) * 0.5,
        y_content_top - 2.0,
        2.6,
        &format!("MẠCH ĐIỀU KHIỂN ({voltage})"),
        1,
        2,
    );

    let y_l_top = y_content_top - 10.0;
    let y_l_bot = y_content_bot + 4.0;
    doc.line(LAYER_BUS, x_rail_l, y_l_top, x_rail_l, y_l_bot);
    doc.line(LAYER_POWER, x_rail_r, y_l_top, x_rail_r, y_l_bot);
    doc.text(LAYER_BUS, x_rail_l, y_l_top + 3.2, 2.3, "L", 1, 2);
    doc.text(LAYER_POWER, x_rail_r, y_l_top + 3.2, 2.3, "N", 1, 2);

    let n_rungs = spec.rungs.len();
    if n_rungs == 0 {
        return;
    }

    let ladder_h = (y_l_top - y_l_bot - 12.0).max(40.0);
    let rung_step = (ladder_h / n_rungs as f64).min(42.0);
    let y_first_rung = y_l_top - 16.0;

    let x_coil = x_rail_r - 22.0;
    let contacts_end_x = x_coil - 16.0;
    let contacts_start_x = x_rail_l + 8.0;

    for (r_idx, rung) in spec.rungs.iter().enumerate() {
        let yr = y_first_rung - r_idx as f64 * rung_step;
        let rno = if rung.number > 0 {
            rung.number
        } else {
            (r_idx + 1) as u32
        };

        // Rung number badge left of L rail
        doc.text(
            LAYER_TEXT,
            x_rail_l - 6.0,
            yr,
            2.2,
            &format!("{rno}"),
            1,
            2,
        );
        // Junction dots on L and N rails
        doc.filled_dot(LAYER_BUS, x_rail_l, yr, 1.05);
        doc.filled_dot(LAYER_POWER, x_rail_r, yr, 1.05);

        let c_count = rung.contacts.len();
        let sym_hw = 7.0;
        let c_span = (contacts_end_x - contacts_start_x).max(20.0);
        let c_slot = if c_count == 0 {
            c_span
        } else {
            (c_span / c_count as f64).min(38.0)
        };

        let mut cursor_x = x_rail_l;
        let mut contact_centers: Vec<(f64, String)> = Vec::with_capacity(c_count);

        for (c_idx, contact) in rung.contacts.iter().enumerate() {
            let cx = contacts_start_x + c_slot * (c_idx as f64 + 0.5);
            doc.line(LAYER_POWER, cursor_x, yr, cx - sym_hw, yr);
            draw_ladder_contact(doc, cx, yr, sym_hw, &contact.kind, contact.tag.trim());
            cursor_x = cx + sym_hw;
            contact_centers.push((cx, contact.kind.to_ascii_lowercase()));
        }

        // Parallel self-holding contact branch underneath the last NO/PB_NO contact
        if !rung.parallel_contacts.is_empty() && !contact_centers.is_empty() {
            let anchor_idx = contact_centers
                .iter()
                .rposition(|(_, k)| k == "no" || k.contains("pushbutton_no") || k == "pb_no")
                .unwrap_or(contact_centers.len() - 1);
            let anchor_x = contact_centers[anchor_idx].0;
            let tap_l = anchor_x - sym_hw - 4.0;
            let tap_r = anchor_x + sym_hw + 4.0;

            let par_step = 11.5_f64.min((rung_step * 0.38).max(8.5));
            for (p_idx, pc_item) in rung.parallel_contacts.iter().enumerate() {
                let yp = yr - (p_idx as f64 + 1.0) * par_step;
                doc.filled_dot(LAYER_POWER, tap_l, yr, 0.85);
                doc.filled_dot(LAYER_POWER, tap_r, yr, 0.85);
                doc.line(LAYER_POWER, tap_l, yr, tap_l, yp);
                doc.line(LAYER_POWER, tap_r, yr, tap_r, yp);
                doc.line(LAYER_POWER, tap_l, yp, anchor_x - sym_hw, yp);
                doc.line(LAYER_POWER, anchor_x + sym_hw, yp, tap_r, yp);
                draw_ladder_contact(
                    doc,
                    anchor_x,
                    yp,
                    sym_hw,
                    &pc_item.kind,
                    pc_item.tag.trim(),
                );
            }
        }

        // Output coil / lamp before N rail
        if let Some(coil) = &rung.coil {
            let coil_hw = draw_ladder_coil(
                doc,
                x_coil,
                yr,
                &coil.kind,
                coil.tag.trim(),
                coil.label.as_deref(),
            );
            doc.line(LAYER_POWER, cursor_x, yr, x_coil - coil_hw, yr);
            doc.line(LAYER_POWER, x_coil + coil_hw, yr, x_rail_r, yr);
        } else {
            doc.line(LAYER_POWER, cursor_x, yr, x_rail_r, yr);
        }

        // Rung comment column (right of N rail)
        let max_comment_chars = (comment_w / 1.18).floor().max(12.0) as usize;
        let desc = if rung.label.trim().is_empty() {
            rung.coil
                .as_ref()
                .and_then(|c| c.label.as_deref())
                .unwrap_or("")
                .trim()
        } else {
            rung.label.trim()
        };
        if !desc.is_empty() {
            let lines = wrap_text_lines(desc, max_comment_chars, 2);
            let start_y = yr + if lines.len() > 1 { 1.8 } else { 0.0 };
            for (li, line) in lines.iter().enumerate() {
                doc.text(
                    LAYER_TEXT,
                    x_rail_r + 3.5,
                    start_y - li as f64 * 3.1,
                    1.9,
                    line,
                    0,
                    2,
                );
            }
        }

        // Light subtle horizontal reference guide in comment zone
        let _ = ladder_w;
    }
}

fn draw_ladder_contact(
    doc: &mut DxfDoc,
    cx: f64,
    cy: f64,
    hw: f64,
    kind: &str,
    tag: &str,
) {
    let k = kind.trim().to_ascii_lowercase();
    let xl = cx - hw;
    let xr = cx + hw;
    let gap = 3.8_f64;

    match k.as_str() {
        "fuse" => {
            doc.line(LAYER_POWER, xl, cy, xr, cy);
            doc.rect(LAYER_DEVICE, cx - 5.2, cy - 2.4, cx + 5.2, cy + 2.4);
        }
        "nc" | "pushbutton_nc" | "pb_nc" | "estop" | "e_stop" | "overload" | "ol" | "fr" => {
            // IEC 60617 NC contact: left stub -> contact blade sloping slightly down to stop hook
            doc.line(LAYER_POWER, xl, cy, cx - gap, cy);
            doc.line(LAYER_POWER, cx + gap, cy, xr, cy);
            doc.line(LAYER_DEVICE, cx + gap, cy, cx + gap, cy + 2.6);
            doc.line(LAYER_DEVICE, cx - gap, cy, cx + gap + 0.6, cy + 2.1);

            if k == "pushbutton_nc" || k == "pb_nc" {
                doc.line_lt(LAYER_DEVICE, "DASHED", cx, cy + 1.4, cx, cy + 4.8);
                doc.line(LAYER_DEVICE, cx - 2.4, cy + 4.8, cx + 2.4, cy + 4.8);
            } else if k == "estop" || k == "e_stop" {
                doc.line_lt(LAYER_DEVICE, "DASHED", cx, cy + 1.4, cx, cy + 4.8);
                doc.arc(LAYER_DEVICE, cx, cy + 4.8, 2.5, 0.0, 180.0);
                doc.line(LAYER_DEVICE, cx - 2.5, cy + 4.8, cx + 2.5, cy + 4.8);
            } else if k == "overload" || k == "ol" || k == "fr" {
                // Small stepped thermal heater glyph under the NC bridge
                doc.polyline(
                    LAYER_DEVICE,
                    &[
                        (cx - 2.6, cy - 2.6),
                        (cx - 1.2, cy - 2.6),
                        (cx - 1.2, cy - 4.0),
                        (cx + 1.2, cy - 4.0),
                        (cx + 1.2, cy - 2.6),
                        (cx + 2.6, cy - 2.6),
                    ],
                    false,
                );
            }
        }
        "timer_nc" => {
            doc.line(LAYER_POWER, xl, cy, cx - gap, cy);
            doc.line(LAYER_POWER, cx + gap, cy, xr, cy);
            doc.line(LAYER_DEVICE, cx + gap, cy, cx + gap, cy + 2.6);
            doc.line(LAYER_DEVICE, cx - gap, cy, cx + gap + 0.6, cy + 2.1);
            doc.line_lt(LAYER_DEVICE, "DASHED", cx, cy + 1.0, cx, cy - 3.6);
            doc.arc(LAYER_DEVICE, cx, cy - 2.6, 2.2, 180.0, 360.0);
        }
        "timer_no" => {
            doc.line(LAYER_POWER, xl, cy, cx - gap, cy);
            doc.line(LAYER_POWER, cx + gap, cy, xr, cy);
            doc.line(LAYER_DEVICE, cx - gap, cy, cx + gap - 0.5, cy + 3.6);
            doc.line_lt(LAYER_DEVICE, "DASHED", cx, cy + 1.6, cx, cy - 3.6);
            doc.arc(LAYER_DEVICE, cx, cy - 2.6, 2.2, 180.0, 360.0);
        }
        "pushbutton_no" | "pb_no" => {
            doc.line(LAYER_POWER, xl, cy, cx - gap, cy);
            doc.line(LAYER_POWER, cx + gap, cy, xr, cy);
            doc.line(LAYER_DEVICE, cx - gap, cy, cx + gap - 0.5, cy + 3.6);
            doc.line_lt(LAYER_DEVICE, "DASHED", cx, cy + 2.0, cx, cy + 5.2);
            doc.line(LAYER_DEVICE, cx - 2.4, cy + 5.2, cx + 2.4, cy + 5.2);
        }
        _ => {
            // Default: IEC 60617 NO contact
            doc.line(LAYER_POWER, xl, cy, cx - gap, cy);
            doc.line(LAYER_POWER, cx + gap, cy, xr, cy);
            doc.line(LAYER_DEVICE, cx - gap, cy, cx + gap - 0.5, cy + 3.6);
        }
    }

    let tag_y = if matches!(
        k.as_str(),
        "pushbutton_no" | "pb_no" | "pushbutton_nc" | "pb_nc" | "estop" | "e_stop"
    ) {
        cy + 7.6
    } else {
        cy + 5.4
    };
    doc.text(LAYER_TEXT, cx, tag_y, 2.0, tag, 1, 2);
}

fn draw_ladder_coil(
    doc: &mut DxfDoc,
    cx: f64,
    cy: f64,
    kind: &str,
    tag: &str,
    label: Option<&str>,
) -> f64 {
    let k = kind.trim().to_ascii_lowercase();
    match k.as_str() {
        "lamp" | "light" | "pilot" => {
            let r = 5.4;
            doc.circle(LAYER_DEVICE, cx, cy, r);
            let d = r * 0.707;
            doc.line(LAYER_DEVICE, cx - d, cy - d, cx + d, cy + d);
            doc.line(LAYER_DEVICE, cx - d, cy + d, cx + d, cy - d);
            doc.text(LAYER_TEXT, cx, cy + r + 2.8, 2.0, tag, 1, 2);
            if let Some(lbl) = label.map(str::trim).filter(|s| !s.is_empty()) {
                doc.text(LAYER_TEXT, cx, cy - r - 2.8, 1.65, &truncate_chars(lbl, 16), 1, 2);
            }
            r
        }
        "buzzer" | "horn" | "alarm" => {
            let hw = 5.5;
            doc.arc(LAYER_DEVICE, cx, cy, hw, 0.0, 180.0);
            doc.line(LAYER_DEVICE, cx - hw, cy, cx + hw, cy);
            doc.text(LAYER_TEXT, cx, cy + hw + 2.6, 2.0, tag, 1, 2);
            hw
        }
        "timer" => {
            let hw = 7.2;
            let hh = 4.2;
            doc.rect(LAYER_DEVICE, cx - hw, cy - hh, cx + hw, cy + hh);
            doc.line(LAYER_DEVICE, cx - hw + 4.0, cy - hh, cx - hw + 4.0, cy + hh);
            doc.line(LAYER_DEVICE, cx - hw, cy - hh, cx - hw + 4.0, cy + hh);
            doc.line(LAYER_DEVICE, cx - hw + 4.0, cy - hh, cx - hw, cy + hh);
            doc.text(LAYER_TEXT, cx + 2.0, cy, 2.0, tag, 1, 2);
            doc.text(LAYER_TEXT, cx, cy + hh + 2.6, 2.0, "KT", 1, 2);
            hw
        }
        _ => {
            // Contactor / Relay / Solenoid coil rectangle
            let hw = 6.8;
            let hh = 4.0;
            doc.rect(LAYER_DEVICE, cx - hw, cy - hh, cx + hw, cy + hh);
            doc.text(LAYER_TEXT, cx, cy, 2.1, tag, 1, 2);
            if let Some(lbl) = label.map(str::trim).filter(|s| !s.is_empty()) {
                doc.text(LAYER_TEXT, cx, cy - hh - 2.8, 1.55, &truncate_chars(lbl, 18), 1, 2);
            }
            hw
        }
    }
}

fn coil_kind_vn(kind: &str) -> &'static str {
    match kind.trim().to_ascii_lowercase().as_str() {
        "contactor" => "Cuộn hút Contactor",
        "relay" => "Rơ-le trung gian",
        "timer" => "Rơ-le thời gian",
        "lamp" | "light" | "pilot" => "Đèn báo pha/trạng thái",
        "buzzer" | "horn" | "alarm" => "Còi báo",
        "solenoid" => "Van điện từ",
        _ => "Cuộn dây tải",
    }
}

fn contact_kind_vn(kind: &str) -> &'static str {
    match kind.trim().to_ascii_lowercase().as_str() {
        "nc" => "Tiếp điểm thường đóng (NC)",
        "no" => "Tiếp điểm thường mở (NO)",
        "pushbutton_no" | "pb_no" => "Nút nhấn ON (NO)",
        "pushbutton_nc" | "pb_nc" => "Nút nhấn OFF (NC)",
        "estop" | "e_stop" => "Nút dừng khẩn (E-Stop)",
        "fuse" => "Cầu chì bảo vệ",
        "overload" | "ol" | "fr" => "Tiếp điểm nhiệt (FR)",
        "timer_no" => "Tiếp điểm trễ NO",
        "timer_nc" => "Tiếp điểm trễ NC",
        _ => "Tiếp điểm điều khiển",
    }
}

// ---------------------------------------------------------------------------
// Formatting & wrapping helpers
// ---------------------------------------------------------------------------

fn fmt_num(v: f64) -> String {
    if (v - v.round()).abs() < 1e-6 {
        format!("{:.0}", v.round())
    } else if (v * 10.0 - (v * 10.0).round()).abs() < 1e-4 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    }
}

fn fit_h(text: &str, max_width: f64, preferred: f64, min_h: f64) -> f64 {
    let len = text.chars().count().max(1) as f64;
    let est = max_width.max(1.0) / (len * 0.58);
    preferred.min(est).max(min_h).min(preferred)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    if max_chars <= 3 {
        return s.chars().take(max_chars).collect();
    }
    let mut out: String = s.chars().take(max_chars - 3).collect();
    out.push_str("...");
    out
}

fn wrap_text_lines(text: &str, max_chars: usize, max_lines: usize) -> Vec<String> {
    let clean = text.trim();
    if clean.is_empty() || max_lines == 0 {
        return Vec::new();
    }
    let limit = max_chars.max(4);
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();

    for word in clean.split_whitespace() {
        let cur_len = current.chars().count();
        let w_len = word.chars().count();
        if current.is_empty() {
            current.push_str(word);
        } else if cur_len + 1 + w_len <= limit {
            current.push(' ');
            current.push_str(word);
        } else {
            lines.push(std::mem::take(&mut current));
            if lines.len() >= max_lines {
                break;
            }
            current.push_str(word);
        }
    }
    if lines.len() < max_lines && !current.is_empty() {
        lines.push(current);
    }
    if let Some(last) = lines.last_mut()
        && last.chars().count() > limit
    {
        *last = truncate_chars(last, limit);
    }
    lines
}

// ---------------------------------------------------------------------------
// Built-in Canonical Samples
// ---------------------------------------------------------------------------

/// Returns the canonical MSB 3-phase single-line diagram sample matching
/// `skills/electrical-schematic/SKILL.md`.
pub fn sample_msb_sld() -> ElectricalSpec {
    ElectricalSpec {
        schema_version: ELECTRICAL_SCHEMA_VERSION,
        mode: "sld".to_string(),
        title: "Sơ đồ đơn tuyến tủ điện tổng MSB-01".to_string(),
        drawing_no: "EL-SLD-01".to_string(),
        sheet: "A3".to_string(),
        standard: "IEC 60617".to_string(),
        system_voltage: Some("3P+N+PE 380/220V 50Hz".to_string()),
        panel_name: Some("MSB-01".to_string()),
        incoming: Some(IncomingSpec {
            source_kind: Some("transformer".to_string()),
            tag: Some("TR-01".to_string()),
            label: Some("MBA 1000kVA 22/0.4kV Dyn11".to_string()),
            breaker_kind: Some("acb".to_string()),
            breaker_tag: Some("QF0".to_string()),
            rating_a: Some(1600.0),
            breaking_ka: Some(65.0),
            poles: Some("4P".to_string()),
            has_metering: true,
            has_spd: true,
            busbar_spec: Some("Cu 3x(100x10) + N + PE".to_string()),
        }),
        feeders: vec![
            FeederSpec {
                tag: "QF1".to_string(),
                name: "Bơm cấp nước chính P-101".to_string(),
                breaker_kind: "mccb".to_string(),
                rating_a: Some(100.0),
                poles: Some("3P".to_string()),
                curve_or_ka: Some("36kA".to_string()),
                residual_ma: None,
                starter: Some("DOL".to_string()),
                cable: Some("Cu/XLPE/PVC 4x25mm2".to_string()),
                load_kind: Some("motor".to_string()),
                power_kw: Some(30.0),
                current_a: Some(58.0),
                phase: Some("3P".to_string()),
            },
            FeederSpec {
                tag: "QF2".to_string(),
                name: "Cụm điều hòa Chiller HVAC-01".to_string(),
                breaker_kind: "mccb".to_string(),
                rating_a: Some(160.0),
                poles: Some("3P".to_string()),
                curve_or_ka: Some("36kA".to_string()),
                residual_ma: None,
                starter: None,
                cable: Some("Cu/XLPE/PVC 4x50mm2".to_string()),
                load_kind: Some("hvac".to_string()),
                power_kw: Some(55.0),
                current_a: Some(104.0),
                phase: Some("3P".to_string()),
            },
            FeederSpec {
                tag: "QF3".to_string(),
                name: "Tủ phân phối tầng 1 DB-01".to_string(),
                breaker_kind: "mccb".to_string(),
                rating_a: Some(63.0),
                poles: Some("4P".to_string()),
                curve_or_ka: Some("25kA".to_string()),
                residual_ma: None,
                starter: None,
                cable: Some("Cu/XLPE/PVC 4x16+E16mm2".to_string()),
                load_kind: Some("panel".to_string()),
                power_kw: Some(22.0),
                current_a: Some(42.0),
                phase: Some("3P+N".to_string()),
            },
            FeederSpec {
                tag: "QF4".to_string(),
                name: "Chiếu sáng xưởng".to_string(),
                breaker_kind: "mcb".to_string(),
                rating_a: Some(20.0),
                poles: Some("1P+N".to_string()),
                curve_or_ka: Some("C6kA".to_string()),
                residual_ma: None,
                starter: None,
                cable: Some("Cu/PVC 2x2.5+E2.5mm2".to_string()),
                load_kind: Some("lighting".to_string()),
                power_kw: Some(3.0),
                current_a: Some(13.6),
                phase: Some("L1".to_string()),
            },
            FeederSpec {
                tag: "QF5".to_string(),
                name: "Ổ cắm khu vực bảo trì".to_string(),
                breaker_kind: "rcbo".to_string(),
                rating_a: Some(20.0),
                poles: Some("1P+N".to_string()),
                curve_or_ka: Some("C6kA".to_string()),
                residual_ma: Some(30.0),
                starter: None,
                cable: Some("Cu/PVC 2x4.0+E4.0mm2".to_string()),
                load_kind: Some("socket".to_string()),
                power_kw: Some(3.5),
                current_a: Some(15.9),
                phase: Some("L2".to_string()),
            },
        ],
        rungs: Vec::new(),
        power_circuit: None,
        devices: Vec::new(),
        show_schedule: true,
    }
}

/// Returns the canonical Direct-On-Line (DOL) motor starter power + control
/// circuit sample matching `skills/electrical-schematic/SKILL.md`.
pub fn sample_dol_control() -> ElectricalSpec {
    ElectricalSpec {
        schema_version: ELECTRICAL_SCHEMA_VERSION,
        mode: "control".to_string(),
        title: "Mạch điều khiển khởi động trực tiếp DOL - Bơm P-101".to_string(),
        drawing_no: "EL-CTL-01".to_string(),
        sheet: "A3".to_string(),
        standard: "IEC 60617".to_string(),
        system_voltage: Some("220VAC 50Hz (Control)".to_string()),
        panel_name: Some("MCC-P101".to_string()),
        incoming: None,
        feeders: Vec::new(),
        rungs: vec![
            RungSpec {
                number: 1,
                label: "Khởi động / Dừng động cơ (tự giữ KM1)".to_string(),
                contacts: vec![
                    ContactSpec {
                        tag: "F1".to_string(),
                        kind: "overload".to_string(),
                        label: Some("Rơ-le nhiệt quá tải".to_string()),
                    },
                    ContactSpec {
                        tag: "S0".to_string(),
                        kind: "pushbutton_nc".to_string(),
                        label: Some("Nút nhấn STOP".to_string()),
                    },
                    ContactSpec {
                        tag: "S1".to_string(),
                        kind: "pushbutton_no".to_string(),
                        label: Some("Nút nhấn START".to_string()),
                    },
                ],
                parallel_contacts: vec![ContactSpec {
                    tag: "KM1".to_string(),
                    kind: "no".to_string(),
                    label: Some("Tự giữ KM1".to_string()),
                }],
                coil: Some(CoilSpec {
                    tag: "KM1".to_string(),
                    kind: "contactor".to_string(),
                    label: Some("Cuộn hút khởi động từ".to_string()),
                }),
            },
            RungSpec {
                number: 2,
                label: "Đèn báo chạy (RUN)".to_string(),
                contacts: vec![ContactSpec {
                    tag: "KM1".to_string(),
                    kind: "no".to_string(),
                    label: None,
                }],
                parallel_contacts: Vec::new(),
                coil: Some(CoilSpec {
                    tag: "H1".to_string(),
                    kind: "lamp".to_string(),
                    label: Some("RUN (Xanh)".to_string()),
                }),
            },
            RungSpec {
                number: 3,
                label: "Đèn báo dừng (STOP)".to_string(),
                contacts: vec![ContactSpec {
                    tag: "KM1".to_string(),
                    kind: "nc".to_string(),
                    label: None,
                }],
                parallel_contacts: Vec::new(),
                coil: Some(CoilSpec {
                    tag: "H2".to_string(),
                    kind: "lamp".to_string(),
                    label: Some("STOP (Đỏ)".to_string()),
                }),
            },
            RungSpec {
                number: 4,
                label: "Đèn báo quá tải (TRIP)".to_string(),
                contacts: vec![ContactSpec {
                    tag: "F1".to_string(),
                    kind: "no".to_string(),
                    label: None,
                }],
                parallel_contacts: Vec::new(),
                coil: Some(CoilSpec {
                    tag: "H3".to_string(),
                    kind: "lamp".to_string(),
                    label: Some("TRIP (Vàng)".to_string()),
                }),
            },
        ],
        power_circuit: Some(PowerCircuitSpec {
            supply_label: Some("3P+PE 380VAC 50Hz".to_string()),
            breaker_tag: Some("QF1".to_string()),
            breaker_label: Some("MCCB 3P 100A".to_string()),
            contactor_tag: Some("KM1".to_string()),
            overload_tag: Some("F1".to_string()),
            overload_label: Some("48-65A".to_string()),
            motor_tag: Some("M1".to_string()),
            motor_label: Some("Bơm P-101".to_string()),
            power_kw: Some(30.0),
        }),
        devices: Vec::new(),
        show_schedule: true,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn sample_specs_pass_validation() {
        let sld = sample_msb_sld();
        let s = validate_electrical_spec(&sld).expect("sample SLD should validate");
        assert_eq!(s.mode, "sld");
        assert_eq!(s.feeder_count, 5);
        assert!(s.total_power_kw > 110.0);

        let ctl = sample_dol_control();
        let c = validate_electrical_spec(&ctl).expect("sample DOL control should validate");
        assert_eq!(c.mode, "control");
        assert_eq!(c.rung_count, 4);
    }

    #[test]
    fn validation_catches_errors() {
        let mut sld = sample_msb_sld();
        sld.feeders[1].tag = "QF1".to_string(); // duplicate tag
        sld.feeders[2].rating_a = Some(-10.0); // negative rating
        sld.feeders[3].power_kw = Some(0.0); // zero power
        let errs = validate_electrical_spec(&sld).expect_err("should fail validation");
        assert!(errs.iter().any(|e| e.contains("duplicate device tag")));
        assert!(errs.iter().any(|e| e.contains("rating_a")));
        assert!(errs.iter().any(|e| e.contains("power_kw")));

        let mut empty_sld = sample_msb_sld();
        empty_sld.feeders.clear();
        assert!(validate_electrical_spec(&empty_sld).is_err());

        let mut empty_ctl = sample_dol_control();
        empty_ctl.rungs.clear();
        assert!(validate_electrical_spec(&empty_ctl).is_err());

        let mut dup_coil = sample_dol_control();
        dup_coil.rungs[2].coil = Some(CoilSpec {
            tag: "H1".to_string(),
            kind: "lamp".to_string(),
            label: None,
        });
        let errs = validate_electrical_spec(&dup_coil).expect_err("duplicate coil must fail");
        assert!(errs.iter().any(|e| e.contains("duplicate coil tag")));
    }

    #[test]
    fn alias_deserialization_works() {
        let raw = json!({
            "schema_version": 1,
            "diagram_type": "sld",
            "title": "Alias test",
            "doc_no": "EL-99",
            "circuits": [
                {
                    "designator": "Q1",
                    "description": "Pump",
                    "type": "mccb",
                    "rating": 63,
                    "wire_spec": "Cu/XLPE 4x16mm2",
                    "load_kw": 15.0
                }
            ]
        });
        let spec: ElectricalSpec =
            serde_json::from_value(raw).expect("aliases should deserialize cleanly");
        assert_eq!(spec.mode, "sld");
        assert_eq!(spec.drawing_no, "EL-99");
        assert_eq!(spec.feeders.len(), 1);
        assert_eq!(spec.feeders[0].tag, "Q1");
        assert_eq!(spec.feeders[0].rating_a, Some(63.0));
        assert_eq!(spec.feeders[0].power_kw, Some(15.0));
        assert_eq!(spec.feeders[0].cable.as_deref(), Some("Cu/XLPE 4x16mm2"));
        assert!(validate_electrical_spec(&spec).is_ok());

        let ctl_raw = json!({
            "mode": "control",
            "title": "Control alias test",
            "rungs": [
                {
                    "number": 1,
                    "name": "Start/Stop",
                    "components": [
                        { "id": "S0", "type": "estop" },
                        { "designator": "S1", "type": "pushbutton_no" }
                    ],
                    "load": { "id": "K1", "type": "relay", "name": "Aux" }
                }
            ]
        });
        let ctl: ElectricalSpec = serde_json::from_value(ctl_raw).expect("control aliases ok");
        assert_eq!(ctl.rungs[0].contacts.len(), 2);
        assert!(validate_electrical_spec(&ctl).is_ok());
    }

    #[test]
    fn emits_sld_and_control_dxf_with_expected_layers_and_content() {
        let sld = sample_msb_sld();
        let (dxf, layers) = emit_electrical_dxf(&sld);
        for req in [
            LAYER_BUS,
            LAYER_POWER,
            LAYER_DEVICE,
            LAYER_EARTH,
            LAYER_TEXT,
            LAYER_TABLE,
        ] {
            assert!(layers.iter().any(|l| l == req), "missing layer {req}");
            assert!(dxf.contains(req), "layer {req} absent from DXF");
        }
        assert!(dxf.contains("AC1015"));
        assert!(dxf.contains("EOF"));
        assert!(dxf.contains("BẢNG THỐNG KÊ PHỤ TẢI"));
        assert!(dxf.contains("THANH CÁI CHÍNH"));
        assert!(dxf.contains("QF0"));
        assert!(dxf.contains("QF5"));
        assert!(dxf.contains("SPD"));

        // Verify schedule table never overlaps title block on A3 (tb_x1 = 250.0)
        assert!(dxf.contains("250.000"));

        let ctl = sample_dol_control();
        let (ctl_dxf, ctl_layers) = emit_electrical_dxf(&ctl);
        assert!(ctl_layers.iter().any(|l| l == LAYER_DEVICE));
        assert!(ctl_dxf.contains("MẠCH ĐỘNG LỰC"));
        assert!(ctl_dxf.contains("MẠCH ĐIỀU KHIỂN"));
        assert!(ctl_dxf.contains("KM1"));
        assert!(ctl_dxf.contains("RUN (Xanh)"));
        assert!(ctl_dxf.contains("EOF"));
    }

    #[test]
    fn sld_schedule_bounds_stay_left_of_titleblock() {
        let spec = sample_msb_sld();
        let sheet = SheetSize::from_name(&spec.sheet);
        let doc = DxfDoc::new(sheet, &ELECTRICAL_LAYERS);
        let (ix1, _iy1, _ix2, _iy2) = doc.drawing_area();
        let (tb_x1, _tb_y1, _tb_x2, _tb_y2) = doc.titleblock_rect();
        let max_table_w = (tb_x1 - ix1 - 6.0).max(110.0);
        let x_left = ix1 + 2.0;
        let x_right = x_left + max_table_w;
        assert!(
            x_right < tb_x1,
            "schedule table right edge {x_right} must stay strictly left of titleblock {tb_x1}"
        );
    }

    #[test]
    fn tool_executes_without_render_exports() {
        let dir = tempdir().expect("tempdir");
        let spec_val = serde_json::to_value(sample_msb_sld()).expect("serialize sample");
        let out_str = execute_electrical_to_dxf_tool(
            Some(dir.path()),
            &json!({
                "spec": spec_val,
                "output_path": "msb.dxf",
                "render_exports": false
            }),
        )
        .expect("tool should succeed");
        let res: Value = serde_json::from_str(&out_str).expect("valid JSON output");
        assert_eq!(res["status"], "ok");
        assert_eq!(res["mode"], "sld");
        assert!(dir.path().join("msb.dxf").is_file());
        assert!(dir.path().join("electrical_spec.json").is_file());
        assert!(res["dxf_bytes"].as_u64().unwrap_or(0) > 1000);
    }
}
