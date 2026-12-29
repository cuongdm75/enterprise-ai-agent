use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use agent_types::{AgentRule, SkillDocument, SwarmAgentNode, SwarmAgentStatus, SwarmPlan, SwarmRun};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::context;
use crate::doc_tools;
use crate::skills::fold_vietnamese_ascii;
use crate::swarm::extract_json_object;
use crate::verifier::{MAX_TEXT_VERIFY_BYTES, VerificationIssue, read_bounded_utf8};

const PRIMARY_EXCERPT_CHARS: usize = 2400;
const SECONDARY_EXCERPT_CHARS: usize = 900;
const MAX_INSPECTED_FILES: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvaluationStatus {
    #[default]
    Evaluated,
    ParseFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScoreBand {
    /// 90-100: All explicit requirements & deliverables verified on disk with substantive, accurate content.
    Exemplary,
    /// 75-89: All required deliverables exist & cover core requirements; only minor polish/formatting gaps.
    Good,
    /// 60-74: Core deliverable exists with real content, but material requirement gaps or defects remain.
    Partial,
    /// 35-59: Missing required deliverable, template-only/placeholder shell, or major unverified claims.
    Poor,
    /// 0-34: Execution failed, zero usable deliverables, or unparseable/unknown evaluation.
    Failed,
}

impl ScoreBand {
    pub fn from_score(score: i64, parse_failed: bool) -> Self {
        if parse_failed {
            return Self::Failed;
        }
        match score {
            90..=100 => Self::Exemplary,
            75..=89 => Self::Good,
            60..=74 => Self::Partial,
            35..=59 => Self::Poor,
            _ => Self::Failed,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Exemplary => "exemplary",
            Self::Good => "good",
            Self::Partial => "partial",
            Self::Poor => "poor",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReworkDirective {
    pub agent_key: String,
    pub feedback: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequirementCheck {
    pub requirement: String,
    pub met: bool,
    #[serde(default)]
    pub evidence: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvaluationOutcome {
    pub approved: bool,
    pub score: i64,
    pub summary: String,
    #[serde(default)]
    pub findings: Vec<String>,
    #[serde(default)]
    pub rework_targets: Vec<ReworkDirective>,
    #[serde(default)]
    pub requirement_checks: Vec<RequirementCheck>,
    #[serde(default)]
    pub quoted_evidence: Vec<String>,
    #[serde(default)]
    pub applied_caps: Vec<String>,
    #[serde(default)]
    pub score_band: Option<ScoreBand>,
    #[serde(default)]
    pub status: EvaluationStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PriorEvalRound {
    pub round: i64,
    pub score: i64,
    pub approved: bool,
    #[serde(default)]
    pub findings: Vec<String>,
    #[serde(default)]
    pub applied_caps: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RequirementKind {
    DeliverableExtension {
        extension: String,
    },
    ExpectedFile {
        filename: String,
        extension: String,
        from_user_prompt: bool,
    },
    ProseObjective {
        agent_key: String,
        text: String,
    },
    ContentTopic {
        label: String,
        keywords: Vec<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptRequirement {
    pub id: String,
    pub kind: RequirementKind,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactInspection {
    pub path: String,
    pub display_name: String,
    pub extension: String,
    pub exists: bool,
    pub size_bytes: u64,
    pub claimed_by_workers: Vec<String>,
    pub ooxml_valid: Option<bool>,
    pub ooxml_errors: Vec<String>,
    pub text_char_count: usize,
    pub substantive_word_count: usize,
    pub total_lines: usize,
    pub heading_lines: usize,
    pub body_lines: usize,
    pub placeholder_body_lines: usize,
    pub placeholder_hits: Vec<String>,
    pub literal_escaped_newline_count: usize,
    pub is_empty: bool,
    pub is_template_only: bool,
    pub template_reason: Option<String>,
    pub topic_matches: Vec<(String, bool)>,
    pub content_excerpt: String,
    #[serde(default)]
    pub docx_body_paragraphs: Option<usize>,
    #[serde(default)]
    pub docx_body_tables: Option<usize>,
    #[serde(default)]
    pub docx_body_chars: Option<usize>,
    #[serde(default)]
    pub docx_table_cell_issues: Vec<String>,
    #[serde(default)]
    pub xlsx_audit_errors: usize,
    #[serde(default)]
    pub xlsx_empty_sheets: usize,
    #[serde(default)]
    pub xlsx_total_sheets: usize,
    #[serde(default)]
    pub xlsx_populated_cells: Option<usize>,
    #[serde(default)]
    pub xlsx_total_formulas: usize,
    #[serde(default)]
    pub xlsx_dynamic_formulas: usize,
    #[serde(default)]
    pub xlsx_uncached_formulas: usize,
    #[serde(default)]
    pub xlsx_formula_samples: Vec<String>,
    #[serde(default)]
    pub xlsx_formula_error_codes: Vec<String>,
    #[serde(default)]
    pub xlsx_numbers_as_text: usize,
    #[serde(default)]
    pub xlsx_audit_issues: Vec<String>,
    #[serde(default)]
    pub pptx_slide_count: Option<usize>,
    #[serde(default)]
    pub pptx_empty_slides: usize,
    #[serde(default)]
    pub pptx_overflow_risks: usize,
    #[serde(default)]
    pub pptx_manual_bullets: usize,
    #[serde(default)]
    pub pptx_bullet_only_deck: bool,
    #[serde(default)]
    pub pptx_rendered_png_count: usize,
    #[serde(default)]
    pub pptx_rendered_pngs: Vec<String>,
    #[serde(default)]
    pub pptx_qa_issues: Vec<String>,
    #[serde(default)]
    pub pdf_page_count: Option<usize>,
    #[serde(default)]
    pub pdf_valid: Option<bool>,
    #[serde(default)]
    pub dxf_layer_count: Option<usize>,
    #[serde(default)]
    pub dxf_entity_count: Option<usize>,
    #[serde(default)]
    pub dxf_valid: Option<bool>,
    #[serde(default)]
    pub dwg_version: Option<String>,
    #[serde(default)]
    pub dwg_valid: Option<bool>,
    #[serde(default)]
    pub svg_valid: Option<bool>,
    #[serde(default)]
    pub svg_element_count: Option<usize>,
    #[serde(default)]
    pub svg_has_viewbox: bool,
    #[serde(default)]
    pub md_empty_sections: Vec<String>,
    #[serde(default)]
    pub md_structure_issues: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnverifiedClaim {
    pub agent_key: String,
    pub claim: String,
    pub evidence: String,
    pub severe: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvaluationEvidencePacket {
    pub requirements: Vec<PromptRequirement>,
    pub artifacts: Vec<ArtifactInspection>,
    pub missing_deliverables: Vec<String>,
    pub template_only_deliverables: Vec<String>,
    pub stale_downstream_deliverables: Vec<String>,
    pub raw_markdown_pptx_issues: Vec<String>,
    pub unverified_claims: Vec<UnverifiedClaim>,
    pub verify_issue_lines: Vec<String>,
    pub topic_coverage_total: usize,
    pub topic_coverage_met: usize,
    pub missing_topics: Vec<String>,
    pub failed_workers: Vec<String>,
    pub all_workers_failed_or_skipped: bool,
    pub deterministic_score_cap: Option<i64>,
}

impl EvaluationEvidencePacket {
    /// Returns `true` when the 0-token Pre-Eval Evidence Gate found any hard-reject defect
    /// (missing deliverable, empty/stub artifact, Excel formula error, placeholder leak,
    /// corrupt OOXML/PDF/DWG/DXF/SVG, or failed worker).
    pub fn has_hard_reject_defect(&self) -> bool {
        !self.hard_reject_reasons().is_empty()
    }

    /// Lists all deterministic hard-reject defects discovered before invoking the LLM Evaluator.
    pub fn hard_reject_reasons(&self) -> Vec<String> {
        let mut reasons = Vec::new();
        if self.all_workers_failed_or_skipped {
            reasons.push("all_workers_failed_or_skipped".to_string());
        } else if !self.failed_workers.is_empty() {
            reasons.push(format!("failed_workers({})", self.failed_workers.len()));
        }
        for m in &self.missing_deliverables {
            reasons.push(format!("missing_deliverable: {m}"));
        }
        for t in &self.template_only_deliverables {
            reasons.push(format!("template_only_or_empty: {t}"));
        }
        for v in &self.verify_issue_lines {
            reasons.push(format!("verify_error: {v}"));
        }
        for a in &self.artifacts {
            if a.exists && a.is_empty {
                let msg = format!("empty_artifact: {}", a.display_name);
                if !reasons.contains(&msg) {
                    reasons.push(msg);
                }
            }
            if a.ooxml_valid == Some(false) {
                reasons.push(format!(
                    "ooxml_invalid: {} ({})",
                    a.display_name,
                    a.ooxml_errors.join("; ")
                ));
            }
            if !a.docx_table_cell_issues.is_empty() {
                reasons.push(format!(
                    "docx_table_cell_leak: {} ({})",
                    a.display_name,
                    a.docx_table_cell_issues.join("; ")
                ));
            }
            if a.xlsx_audit_errors > 0 {
                reasons.push(format!(
                    "xlsx_formula_error: {} ({})",
                    a.display_name,
                    a.xlsx_formula_error_codes.join(", ")
                ));
            }
            if !a.placeholder_hits.is_empty()
                && matches!(
                    a.extension.as_str(),
                    "docx" | "docm" | "xlsx" | "xlsm" | "pptx" | "pptm" | "svg" | "md" | "txt"
                )
            {
                reasons.push(format!(
                    "placeholder_leak: {} ({})",
                    a.display_name,
                    a.placeholder_hits.join(", ")
                ));
            }
            if matches!(a.extension.as_str(), "md" | "txt") {
                if !a.md_empty_sections.is_empty() {
                    reasons.push(format!(
                        "md_empty_sections: {} ({})",
                        a.display_name,
                        a.md_empty_sections.join(", ")
                    ));
                }
                if !a.md_structure_issues.is_empty() {
                    reasons.push(format!(
                        "md_structure_issues: {} ({})",
                        a.display_name,
                        a.md_structure_issues.join("; ")
                    ));
                }
                if a.literal_escaped_newline_count >= 2 {
                    reasons.push(format!(
                        "literal_newline_leak: {} ({} occurrences)",
                        a.display_name, a.literal_escaped_newline_count
                    ));
                }
            }
            if a.pdf_valid == Some(false) || a.pdf_page_count == Some(0) {
                reasons.push(format!("pdf_invalid_or_empty: {}", a.display_name));
            }
            if a.dxf_valid == Some(false) {
                reasons.push(format!("dxf_invalid: {}", a.display_name));
            }
            if a.dwg_valid == Some(false) {
                reasons.push(format!("dwg_invalid: {}", a.display_name));
            }
            if a.svg_valid == Some(false) || a.svg_element_count == Some(0) {
                reasons.push(format!("svg_invalid_or_empty: {}", a.display_name));
            }
        }
        reasons
    }

    /// Exports the deterministic 0-token disk evidence snapshot as compact JSON.
    pub fn to_snapshot_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({}))
    }
}

/// Convenience 0-token Pre-Eval Evidence Gate runner that deterministically runs `verify_files`
/// across all workspace/worker files before assembling the [`EvaluationEvidencePacket`].
pub fn run_pre_eval_evidence_gate(
    user_prompt: &str,
    workspace: &str,
    input_path: Option<&str>,
    plan: &SwarmPlan,
    workers: &[SwarmAgentNode],
) -> EvaluationEvidencePacket {
    let ws_root = Path::new(workspace);
    let input_canon = input_path.and_then(|p| fs::canonicalize(p).ok());
    let input_basename_lower = input_path
        .and_then(|p| Path::new(p).file_name())
        .and_then(|n| n.to_str())
        .map(|s| s.to_ascii_lowercase());
    let mut paths: Vec<String> = Vec::new();
    for w in workers {
        for art in &w.artifacts {
            let resolved = resolve_artifact_path(ws_root, art)
                .to_string_lossy()
                .to_string();
            if !paths.contains(&resolved) {
                paths.push(resolved);
            }
        }
    }
    for ws_file in collect_deliverable_workspace_files(
        ws_root,
        input_canon.as_deref(),
        input_basename_lower.as_deref(),
    ) {
        let s = ws_file.to_string_lossy().to_string();
        if !paths.contains(&s) {
            paths.push(s);
        }
    }
    let verify_issues = crate::verifier::verify_files(&paths);
    inspect_workspace_evidence(user_prompt, workspace, input_path, plan, workers, &verify_issues)
}

/// Extracts explicit deliverable file requirements and topical content requirements
/// directly from the user's original prompt plus planner `expected_outputs`.
pub fn extract_prompt_requirements(
    user_prompt: &str,
    input_path: Option<&str>,
    plan: &SwarmPlan,
) -> Vec<PromptRequirement> {
    let folded = fold_vietnamese_ascii(user_prompt);
    let mut reqs: Vec<PromptRequirement> = Vec::new();
    let mut seen_exts: BTreeSet<String> = BTreeSet::new();
    let mut seen_files: BTreeSet<String> = BTreeSet::new();

    let input_basename_lower = input_path
        .and_then(|p| Path::new(p).file_name())
        .and_then(|n| n.to_str())
        .map(|s| s.to_ascii_lowercase());

    let mut push_ext = |ext: &str, desc: String| {
        let norm = ext.trim_start_matches('.').to_ascii_lowercase();
        if !norm.is_empty() && seen_exts.insert(norm.clone()) {
            let id = format!("REQ-{}", reqs.len() + 1);
            reqs.push(PromptRequirement {
                id,
                kind: RequirementKind::DeliverableExtension { extension: norm },
                description: desc,
            });
        }
    };

    // 1. Detect explicit output file formats from the user's original request.
    if mentions_output_format(
        &folded,
        &[
            ".docx",
            "file docx",
            "bao cao docx",
            "dinh dang docx",
            "xuat docx",
            "file word",
            "bao cao word",
            "dinh dang word",
            "van ban word",
            "tai lieu word",
            "word document",
            "word report",
            "xuat word",
            "mo ta word",
            "trong bao cao word",
            "bang mot file word",
            "la file docx",
            "ra file docx",
            "ra file bao cao docx",
        ],
        &["docx"],
    ) {
        push_ext(
            "docx",
            "Deliver a non-empty, valid Word report (.docx) with substantive content covering the user request."
                .to_string(),
        );
    }

    if mentions_output_format(
        &folded,
        &[
            ".xlsx",
            "file xlsx",
            "bang xlsx",
            "file excel",
            "bang tinh excel",
            "du toan excel",
            "xuat excel",
            "vao 1 bang xlsx",
            "vao mot file xlsx",
            "spreadsheet",
            "workbook",
        ],
        &["xlsx"],
    ) {
        push_ext(
            "xlsx",
            "Deliver a non-empty, valid Excel spreadsheet (.xlsx) with populated data/formulas."
                .to_string(),
        );
    }

    if mentions_output_format(
        &folded,
        &[
            ".pptx",
            "file pptx",
            "powerpoint",
            "thuyet trinh",
            "thanh mot slide",
            "mot slide",
            "slide deck",
            "presentation",
            "bai trinh chieu",
        ],
        &["pptx"],
    ) {
        push_ext(
            "pptx",
            "Deliver a non-empty, valid PowerPoint deck (.pptx) whose slide text fulfills the request."
                .to_string(),
        );
    }

    if mentions_output_format(
        &folded,
        &[
            "thanh cac ban ve dwg",
            "thanh ban ve dwg",
            "thanh cac file dwg",
            "thanh cac file .dwg",
            "thanh file dwg",
            "thanh file .dwg",
            "xuat dwg",
            "export dwg",
            "to dwg",
            "to .dwg",
            "dwg files",
            "file .dwg de su dung lai",
            "ban ve dwg tren cadcraft",
        ],
        &[],
    ) {
        push_ext(
            "dwg",
            "Deliver valid CAD drawing file(s) (.dwg) recreated/converted in the workspace."
                .to_string(),
        );
    }

    if mentions_output_format(
        &folded,
        &[
            "xuat pdf",
            "xuat ra pdf",
            "xuat file pdf",
            "xuat ra file pdf",
            "tao file pdf",
            "luu pdf",
            "export pdf",
            "save as pdf",
            "output pdf",
            "generate pdf",
            "bao cao pdf",
        ],
        &[],
    ) {
        push_ext(
            "pdf",
            "Deliver a non-empty, valid PDF document (.pdf) covering the user request.".to_string(),
        );
    }

    if mentions_output_format(
        &folded,
        &[
            "save qto csv",
            "save csv",
            "export csv",
            "xuat csv",
            "xuat file csv",
            "tao file csv",
            "file csv",
        ],
        &[],
    ) {
        push_ext(
            "csv",
            "Deliver a non-empty CSV data file (.csv) with populated rows.".to_string(),
        );
    }

    if mentions_output_format(
        &folded,
        &["xuat svg", "export svg", "file svg", "tao svg", "save svg"],
        &[],
    ) {
        push_ext(
            "svg",
            "Deliver a non-empty, valid SVG vector file (.svg).".to_string(),
        );
    }

    // 2. Explicit expected output filenames from planner tasks (excluding input files and prose-only descriptions).
    for task in &plan.tasks {
        for raw in &task.expected_outputs {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || matches!(trimmed, "..." | "…" | "none" | "None" | "N/A")
            {
                continue;
            }
            let extracted_files = extract_expected_file_tokens(trimmed);
            if extracted_files.is_empty() {
                // Prose requirement (e.g. "Bảng Markdown dữ liệu thị trường..." or "Kết luận QA trong phản hồi cuối"):
                // keep as a semantic checklist requirement for the judge, NEVER as a missing disk filename.
                let id = format!("REQ-{}", reqs.len() + 1);
                reqs.push(PromptRequirement {
                    id,
                    kind: RequirementKind::ProseObjective {
                        agent_key: task.agent_key.clone(),
                        text: trimmed.to_string(),
                    },
                    description: format!(
                        "Expected output from `{}`: {trimmed}",
                        task.agent_key
                    ),
                });
                continue;
            }
            for file_tok in extracted_files {
                let lower = file_tok.to_ascii_lowercase();
                if lower.starts_with("inputs/") || lower.starts_with("inputs\\") {
                    continue;
                }
                let base = Path::new(&file_tok)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&file_tok)
                    .to_string();
                let base_lower = base.to_ascii_lowercase();
                if input_basename_lower
                    .as_deref()
                    .is_some_and(|ib| ib == base_lower)
                {
                    continue;
                }
                let ext = Path::new(&base)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_default();
                if seen_files.insert(base_lower) {
                    let from_user_prompt = folded.contains(&base.to_ascii_lowercase());
                    let id = format!("REQ-{}", reqs.len() + 1);
                    reqs.push(PromptRequirement {
                        id,
                        kind: RequirementKind::ExpectedFile {
                            filename: file_tok.clone(),
                            extension: ext,
                            from_user_prompt,
                        },
                        description: format!(
                            "Expected deliverable `{file_tok}` (assigned to `{}`) exists on disk and is non-empty.",
                            task.agent_key
                        ),
                    });
                }
            }
        }
    }

    // 3. Explicit topical / analytical content requirements from the user's original prompt.
    let topic_specs: &[(&str, &[&str], &[&str])] = &[
        (
            "SWOT analysis",
            &["swot"],
            &[
                "swot",
                "strength",
                "weakness",
                "opportunit",
                "threat",
                "diem manh",
                "diem yeu",
                "co hoi",
                "thach thuc",
            ],
        ),
        (
            "Recommendations & rationale",
            &[
                "khuyen nghi",
                "de xuat",
                "ly do khuyen nghi",
                "recommend",
                "investment advice",
            ],
            &[
                "khuyen nghi",
                "de xuat",
                "recommend",
                "phan bo",
                "chien luoc",
                "allocation",
                "ly do",
                "luan cu",
            ],
        ),
        (
            "Oil price data/analysis",
            &["gia dau", "dau tho", "dau mo", "crude oil", "oil price"],
            &["brent", "wti", "dau tho", "gia dau", "oil", "usd/thung", "usd/bbl"],
        ),
        (
            "Gold price data/analysis",
            &["gia vang", "gold price", "vang"],
            &["vang", "gold", "xau", "sjc", "usd/oz"],
        ),
        (
            "USD / FX rate data/analysis",
            &["gia usd", "ty gia", "usd/vnd", "usd"],
            &["usd", "dxy", "ty gia", "vnd", "dong bac xanh"],
        ),
        (
            "Fed interest rate data/analysis",
            &["lai suat fed", "lai suat cua fed", "fed rate", "fed"],
            &["fed", "fomc", "lai suat", "diem co ban", "bps"],
        ),
        (
            "Bitcoin data/analysis",
            &["bitcoin", "btc"],
            &["bitcoin", "btc"],
        ),
        (
            "Vietnam stock market analysis",
            &["chung khoan", "vn-index", "vnindex", "ttck"],
            &["vn-index", "vnindex", "chung khoan", "hose", "hnx", "co phieu", "ttck"],
        ),
        (
            "Macroeconomic factors",
            &["vi mo", "kinh te viet nam", "macro"],
            &["vi mo", "cpi", "gdp", "lam phat", "lai suat", "ty gia", "kinh te", "macro"],
        ),
        (
            "Market trend analysis",
            &["xu the", "xu huong", "market trend"],
            &["xu the", "xu huong", "trend", "tang truong", "dieu chinh", "tich luy", "kich ban"],
        ),
        (
            "Price/market forecast",
            &["du bao", "forecast"],
            &["du bao", "forecast", "kich ban", "trien vong", "ngan han"],
        ),
        (
            "Equipment inventory / BOQ",
            &["thong ke thiet bi", "boc tach", "boq", "du toan", "bao gia"],
            &["thiet bi", "so luong", "hang muc", "don gia", "thanh tien", "tong cong", "boq"],
        ),
        (
            "Vietnamese 7-syllable 8-line poem (thất ngôn bát cú)",
            &["that ngon bat cu", "niem luat"],
            &["xuan", "tet", "dao", "niem", "luat", "bat cu"],
        ),
    ];

    for (label, triggers, content_keywords) in topic_specs {
        if triggers.iter().any(|t| contains_phrase(&folded, t)) {
            let id = format!("REQ-{}", reqs.len() + 1);
            reqs.push(PromptRequirement {
                id,
                kind: RequirementKind::ContentTopic {
                    label: (*label).to_string(),
                    keywords: content_keywords.iter().map(|s| (*s).to_string()).collect(),
                },
                description: format!("Substantive content in deliverable covers: {label}."),
            });
        }
    }

    reqs
}

const KNOWN_DELIVERABLE_EXTENSIONS: &[&str] = &[
    "docx", "docm", "xlsx", "xlsm", "pptx", "pptm", "pdf", "dwg", "dxf", "csv", "tsv", "md",
    "txt", "json", "yaml", "yml", "toml", "xml", "svg", "html", "htm", "png", "jpg", "jpeg",
    "srt", "zip",
];

/// Extracts concrete file/path tokens from a planner `expected_outputs` entry.
/// - Clean filenames/paths/globs (e.g. `report.docx`, `outputs/qto.xlsx`, `dwg_outputs/*.dwg`) are returned as-is.
/// - Filenames embedded inside prose (e.g. `Bao_cao_phan_tich_dau_tu_SWOT.docx trong workspace (đã lưu và kiểm tra)`)
///   have their `name.ext` token extracted.
/// - Pure prose descriptions without file tokens (e.g. `Bảng Markdown dữ liệu thị trường...`,
///   `Kết luận QA trong phản hồi cuối`) return an empty `Vec` so they are evaluated semantically
///   rather than falsely failing a disk-filename check.
fn extract_expected_file_tokens(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if !trimmed.chars().any(char::is_whitespace) {
        return clean_file_token(trimmed).into_iter().collect();
    }
    let mut out = Vec::new();
    for piece in trimmed.split_whitespace() {
        if let Some(tok) = clean_file_token(piece)
            && !out.iter().any(|x: &String| x.eq_ignore_ascii_case(&tok))
        {
            out.push(tok);
        }
    }
    out
}

fn clean_file_token(piece: &str) -> Option<String> {
    let cleaned = piece.trim_matches(|c: char| {
        matches!(
            c,
            '`' | '"' | '\'' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | ':' | '!' | '?'
        )
    });
    let cleaned = cleaned.trim_end_matches('.');
    if cleaned.is_empty() {
        return None;
    }
    let lower = cleaned.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("www.") {
        return None;
    }
    let dot = cleaned.rfind('.')?;
    if dot == 0 || dot + 1 >= cleaned.len() {
        return None;
    }
    let ext = cleaned[dot + 1..].to_ascii_lowercase();
    if !KNOWN_DELIVERABLE_EXTENSIONS.contains(&ext.as_str()) {
        return None;
    }
    let stem = &cleaned[..dot];
    if stem.is_empty() || stem.ends_with('/') || stem.ends_with('\\') {
        return None;
    }
    Some(cleaned.to_string())
}

fn mentions_output_format(
    folded_prompt: &str,
    explicit_phrases: &[&str],
    standalone_tokens: &[&str],
) -> bool {
    if explicit_phrases
        .iter()
        .any(|p| contains_phrase(folded_prompt, p))
    {
        return true;
    }
    for tok in standalone_tokens {
        if contains_word(folded_prompt, tok) && !is_only_input_reference(folded_prompt, tok) {
            return true;
        }
    }
    false
}

fn is_only_input_reference(folded_prompt: &str, ext_tok: &str) -> bool {
    let input_cues = [
        "doc file",
        "mo file",
        "tu file",
        "read file",
        "from file",
        "input file",
        "tep nguon",
    ];
    let output_cues = [
        "xuat",
        "soan",
        "tao",
        "viet",
        "lap",
        "ve lai",
        "chuyen thanh",
        "minh hoa",
        "bao cao",
        "export",
        "create",
        "generate",
        "write",
        "save",
        "output",
        "deliver",
    ];
    let has_input = input_cues.iter().any(|c| folded_prompt.contains(c));
    let has_output = output_cues.iter().any(|c| folded_prompt.contains(c));
    if !has_input {
        return false;
    }
    // Check if the token appears right after an input cue without also appearing near output cues.
    if let Some(pos) = folded_prompt.find(ext_tok) {
        let before = &folded_prompt[..pos];
        let after = &folded_prompt[pos..];
        let near_input = input_cues.iter().any(|c| before.ends_with(c) || before.contains(c));
        let ext_repeated_later = after[ext_tok.len()..].contains(ext_tok);
        if near_input && !ext_repeated_later && !has_output {
            return true;
        }
    }
    false
}

fn contains_phrase(haystack: &str, needle: &str) -> bool {
    if needle.contains(' ') || needle.starts_with('.') {
        haystack.contains(needle)
    } else {
        contains_word(haystack, needle)
    }
}

fn contains_word(haystack: &str, word: &str) -> bool {
    let mut start = 0;
    while let Some(idx) = haystack[start..].find(word) {
        let abs = start + idx;
        let end = abs + word.len();
        let prev_ok = abs == 0
            || !haystack[..abs]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric());
        let next_ok = end == haystack.len()
            || !haystack[end..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric());
        if prev_ok && next_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

/// Deterministically inspects workspace files, worker-claimed artifacts, OOXML validity,
/// extracted text content, template/placeholder density, requirement coverage, and unverified claims.
pub fn inspect_workspace_evidence(
    user_prompt: &str,
    workspace: &str,
    input_path: Option<&str>,
    plan: &SwarmPlan,
    workers: &[SwarmAgentNode],
    verify_issues: &[VerificationIssue],
) -> EvaluationEvidencePacket {
    let requirements = extract_prompt_requirements(user_prompt, input_path, plan);
    let ws_root = Path::new(workspace);
    let input_canon = input_path.and_then(|p| fs::canonicalize(p).ok());
    let input_basename_lower = input_path
        .and_then(|p| Path::new(p).file_name())
        .and_then(|n| n.to_str())
        .map(|s| s.to_ascii_lowercase());

    // Collect candidate deliverable files from workspace (excluding `.tool_images` and `inputs`)
    // plus any path explicitly claimed in `worker.artifacts`.
    let mut candidate_paths: Vec<PathBuf> = Vec::new();
    let mut seen_keys: BTreeSet<String> = BTreeSet::new();
    let mut claimed_by: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for w in workers {
        for art in &w.artifacts {
            let p = resolve_artifact_path(ws_root, art);
            let key = normalize_path_key(&p);
            claimed_by
                .entry(key.clone())
                .or_default()
                .push(w.agent_key.clone());
            if seen_keys.insert(key) {
                candidate_paths.push(p);
            }
        }
    }

    for ws_file in collect_deliverable_workspace_files(ws_root, input_canon.as_deref(), input_basename_lower.as_deref()) {
        let key = normalize_path_key(&ws_file);
        if seen_keys.insert(key) {
            candidate_paths.push(ws_file);
        }
    }

    // Prioritize primary deliverable extensions (docx/xlsx/pptx/dwg/dxf/pdf/svg/csv) first when capping count.
    candidate_paths.sort_by_key(|p| {
        let ext = path_ext_lower(p);
        let priority = match ext.as_str() {
            "docx" | "xlsx" | "pptx" | "dwg" | "dxf" | "pdf" => 0,
            "csv" | "svg" | "html" => 1,
            "md" | "txt" | "json" => 2,
            _ => 3,
        };
        (priority, p.to_string_lossy().to_string())
    });
    candidate_paths.truncate(MAX_INSPECTED_FILES);

    let topics: Vec<(String, Vec<String>)> = requirements
        .iter()
        .filter_map(|r| match &r.kind {
            RequirementKind::ContentTopic { label, keywords } => {
                Some((label.clone(), keywords.clone()))
            }
            _ => None,
        })
        .collect();

    let mut artifacts: Vec<ArtifactInspection> = Vec::new();
    for (idx, path) in candidate_paths.iter().enumerate() {
        let key = normalize_path_key(path);
        let claimers = claimed_by.remove(&key).unwrap_or_default();
        let excerpt_budget = if idx < 3 {
            PRIMARY_EXCERPT_CHARS
        } else {
            SECONDARY_EXCERPT_CHARS
        };
        artifacts.push(inspect_single_artifact(
            ws_root,
            path,
            claimers,
            &topics,
            excerpt_budget,
        ));
    }

    // Check required deliverables (extensions + explicit expected files).
    let mut missing_deliverables: Vec<String> = Vec::new();
    let mut required_deliverable_count = 0usize;
    let mut satisfied_deliverable_count = 0usize;
    let mut required_extensions: BTreeSet<String> = BTreeSet::new();

    for req in &requirements {
        match &req.kind {
            RequirementKind::DeliverableExtension { extension } => {
                required_deliverable_count += 1;
                required_extensions.insert(extension.clone());
                let found = artifacts
                    .iter()
                    .any(|a| a.exists && a.size_bytes > 0 && a.extension == *extension);
                if found {
                    satisfied_deliverable_count += 1;
                } else {
                    missing_deliverables.push(format!(
                        "{}: Missing required `.{}` deliverable file on disk",
                        req.id, extension
                    ));
                }
            }
            RequirementKind::ExpectedFile {
                filename,
                extension,
                from_user_prompt,
            } => {
                required_deliverable_count += 1;
                if !extension.is_empty() {
                    required_extensions.insert(extension.clone());
                }
                let expected_base = Path::new(filename)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(filename)
                    .to_ascii_lowercase();
                let exact_match = artifacts.iter().any(|a| {
                    a.exists
                        && a.size_bytes > 0
                        && Path::new(&a.display_name)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.eq_ignore_ascii_case(&expected_base))
                });
                let ext_match = !*from_user_prompt
                    && !extension.is_empty()
                    && artifacts
                        .iter()
                        .any(|a| a.exists && a.size_bytes > 0 && a.extension == *extension);
                if exact_match || ext_match {
                    satisfied_deliverable_count += 1;
                } else {
                    missing_deliverables.push(format!(
                        "{}: Missing expected deliverable `{}` on disk",
                        req.id, filename
                    ));
                }
            }
            RequirementKind::ProseObjective { .. } | RequirementKind::ContentTopic { .. } => {}
        }
    }

    // Check stale downstream deliverables: when an upstream dependency finished AFTER
    // a downstream worker owning deliverable artifacts (falling back to attempt comparison
    // only when timestamps are unavailable).
    let mut stale_downstream_deliverables: Vec<String> = Vec::new();
    for w in workers {
        if w.depends_on.is_empty() || w.artifacts.is_empty() {
            continue;
        }
        for dep_key in &w.depends_on {
            if let Some(upstream) = workers.iter().find(|u| u.agent_key == *dep_key)
                && is_downstream_worker_stale(upstream, w)
            {
                let art_names: Vec<String> = w
                    .artifacts
                    .iter()
                    .map(|a| {
                        Path::new(a)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or(a.as_str())
                            .to_string()
                    })
                    .collect();
                stale_downstream_deliverables.push(format!(
                    "Downstream worker `{}` (attempt {}) was not re-run after upstream `{}` was reworked (attempt {}); deliverable(s) [{}] may still reflect rejected pre-rework input",
                    w.agent_key,
                    w.attempt,
                    upstream.agent_key,
                    upstream.attempt,
                    art_names.join(", ")
                ));
            }
        }
    }

    // Check raw Markdown `- ` bullet prefixes dominating `.pptx` slide text (DeckCraft formatting defect).
    let mut raw_markdown_pptx_issues: Vec<String> = Vec::new();
    for art in &artifacts {
        if art.exists && !art.is_empty && matches!(art.extension.as_str(), "pptx" | "pptm") {
            let mut body_count = 0usize;
            let mut dash_bullet_count = 0usize;
            for line in art.content_excerpt.lines() {
                let t = line.trim();
                if t.is_empty() || t.starts_with("## Slide ") {
                    continue;
                }
                body_count += 1;
                if t.starts_with("- ") || t.starts_with("* ") {
                    dash_bullet_count += 1;
                }
            }
            if body_count >= 4 && dash_bullet_count * 2 >= body_count {
                raw_markdown_pptx_issues.push(format!(
                    "`{}` contains raw Markdown bullet prefixes (`- ` / `* `) on {dash_bullet_count}/{body_count} slide lines",
                    art.display_name
                ));
            }
        }
    }

    // Check template-only, empty-body, or structurally invalid deliverables.
    let mut template_only_deliverables: Vec<String> = Vec::new();
    for art in &artifacts {
        if !art.exists {
            continue;
        }
        let is_primary_kind = required_extensions.contains(&art.extension)
            || matches!(
                art.extension.as_str(),
                "docx" | "pptx" | "xlsx" | "pdf" | "dwg" | "dxf" | "svg"
            )
            || (required_extensions.is_empty()
                && matches!(art.extension.as_str(), "md" | "txt" | "html"));
        if is_primary_kind && (art.is_empty || art.is_template_only) {
            let reason = art
                .template_reason
                .clone()
                .unwrap_or_else(|| "file is empty or template-only".to_string());
            template_only_deliverables.push(format!("`{}`: {}", art.display_name, reason));
        }
    }

    // Topic coverage across primary deliverables (prefer required deliverable extensions if present,
    // otherwise all non-template deliverables).
    let primary_for_topics: Vec<&ArtifactInspection> = {
        let by_req_ext: Vec<&ArtifactInspection> = artifacts
            .iter()
            .filter(|a| a.exists && !a.is_empty && required_extensions.contains(&a.extension))
            .collect();
        if !by_req_ext.is_empty() {
            by_req_ext
        } else {
            artifacts.iter().filter(|a| a.exists && !a.is_empty).collect()
        }
    };

    let topic_coverage_total = topics.len();
    let mut topic_coverage_met = 0usize;
    let mut missing_topics: Vec<String> = Vec::new();
    for (label, _) in &topics {
        let covered = primary_for_topics.iter().any(|a| {
            !a.is_template_only
                && a.topic_matches
                    .iter()
                    .any(|(t, matched)| t == label && *matched)
        });
        if covered {
            topic_coverage_met += 1;
        } else {
            missing_topics.push(label.clone());
        }
    }

    let mut verify_issue_lines: Vec<String> = verify_issues
        .iter()
        .map(|i| format!("{}: {}", i.file_path, i.message))
        .collect();
    // Always run deterministic 0-token `verify_files` over inspected existing artifacts so callers
    // invoking `inspect_workspace_evidence(..., &[])` directly still enforce fail-closed QA.
    let existing_paths: Vec<String> = artifacts
        .iter()
        .filter(|a| a.exists)
        .map(|a| a.path.clone())
        .collect();
    for issue in crate::verifier::verify_files(&existing_paths) {
        let line = format!("{}: {}", issue.file_path, issue.message);
        if !verify_issue_lines.contains(&line) {
            verify_issue_lines.push(line);
        }
    }

    let failed_workers: Vec<String> = workers
        .iter()
        .filter(|w| w.status == SwarmAgentStatus::Failed)
        .map(|w| {
            format!(
                "{} ({})",
                w.agent_key,
                w.error.as_deref().unwrap_or("execution failed")
            )
        })
        .collect();

    let all_workers_failed_or_skipped = !workers.is_empty()
        && workers.iter().all(|w| {
            matches!(
                w.status,
                SwarmAgentStatus::Failed | SwarmAgentStatus::Skipped
            )
        });

    let unverified_claims = detect_unverified_claims(
        workers,
        &artifacts,
        &required_extensions,
        &verify_issue_lines,
    );

    // Pre-compute deterministic ceiling for visibility in the evaluator prompt.
    let mut cap: Option<i64> = None;
    let mut apply_cap = |v: i64| {
        cap = Some(match cap {
            Some(cur) => cur.min(v),
            None => v,
        });
    };

    if all_workers_failed_or_skipped {
        apply_cap(25);
    } else if !failed_workers.is_empty() {
        apply_cap(50);
    }
    if !missing_deliverables.is_empty() {
        if required_deliverable_count > 0 && satisfied_deliverable_count == 0 {
            apply_cap(35);
        } else {
            apply_cap(50);
        }
    }
    if !template_only_deliverables.is_empty() {
        let any_totally_empty = artifacts
            .iter()
            .any(|a| a.exists && a.is_empty && required_extensions.contains(&a.extension));
        apply_cap(if any_totally_empty { 35 } else { 45 });
    }
    if !verify_issue_lines.is_empty()
        || artifacts.iter().any(|a| a.ooxml_valid == Some(false))
    {
        apply_cap(50);
    }
    if !stale_downstream_deliverables.is_empty() {
        apply_cap(55);
    }
    if topic_coverage_total >= 2 && !primary_for_topics.is_empty() {
        if topic_coverage_met == 0 {
            apply_cap(45);
        } else if topic_coverage_met * 2 < topic_coverage_total {
            apply_cap(60);
        }
    }
    for art in &artifacts {
        if !art.exists {
            continue;
        }
        let is_primary_office = (required_extensions.contains(&art.extension)
            || required_extensions.is_empty())
            && matches!(
                art.extension.as_str(),
                "docx" | "docm" | "xlsx" | "xlsm" | "pptx" | "pptm"
            );
        if is_primary_office && art.substantive_word_count == 0 {
            apply_cap(35);
        } else if is_primary_office
            && matches!(art.extension.as_str(), "docx" | "docm" | "pptx" | "pptm")
            && art.substantive_word_count < 18
            && (topic_coverage_total >= 1 || requirements.len() >= 2)
        {
            apply_cap(55);
        } else if is_primary_office
            && matches!(art.extension.as_str(), "docx" | "docm")
            && art.substantive_word_count < 40
            && topic_coverage_total >= 3
        {
            apply_cap(68);
        }
        if matches!(art.extension.as_str(), "xlsx" | "xlsm") && art.xlsx_audit_errors > 0 {
            apply_cap(45);
        }
        if !art.docx_table_cell_issues.is_empty() {
            apply_cap(50);
        }
        if !art.placeholder_hits.is_empty()
            && matches!(
                art.extension.as_str(),
                "docx" | "docm" | "xlsx" | "xlsm" | "pptx" | "pptm" | "svg" | "md" | "txt"
            )
        {
            apply_cap(45);
        }
        if matches!(art.extension.as_str(), "md" | "txt") {
            if !art.md_empty_sections.is_empty() {
                apply_cap(68);
            }
            if !art.md_structure_issues.is_empty() {
                apply_cap(72);
            }
            if art.literal_escaped_newline_count >= 2 {
                apply_cap(70);
            }
        }
        if art.pdf_valid == Some(false)
            || art.pdf_page_count == Some(0)
            || art.dxf_valid == Some(false)
            || art.dwg_valid == Some(false)
            || art.svg_valid == Some(false)
            || art.svg_element_count == Some(0)
        {
            apply_cap(35);
        }
        if matches!(art.extension.as_str(), "pptx" | "pptm") {
            if art.pptx_empty_slides > 0 {
                apply_cap(58);
            }
            if art.pptx_overflow_risks > 0
                || art.pptx_manual_bullets >= 3
                || (art.pptx_bullet_only_deck && art.pptx_slide_count.unwrap_or(0) >= 4)
            {
                apply_cap(72);
            }
        }
    }

    EvaluationEvidencePacket {
        requirements,
        artifacts,
        missing_deliverables,
        template_only_deliverables,
        stale_downstream_deliverables,
        raw_markdown_pptx_issues,
        unverified_claims,
        verify_issue_lines,
        topic_coverage_total,
        topic_coverage_met,
        missing_topics,
        failed_workers,
        all_workers_failed_or_skipped,
        deterministic_score_cap: cap,
    }
}

fn resolve_artifact_path(ws_root: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        ws_root.join(p)
    }
}

fn normalize_path_key(p: &Path) -> String {
    fs::canonicalize(p)
        .unwrap_or_else(|_| p.to_path_buf())
        .to_string_lossy()
        .to_ascii_lowercase()
}

fn path_ext_lower(p: &Path) -> String {
    p.extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default()
}

fn collect_deliverable_workspace_files(
    ws_root: &Path,
    input_canon: Option<&Path>,
    input_basename_lower: Option<&str>,
) -> Vec<PathBuf> {
    fn walk(
        root: &Path,
        dir: &Path,
        input_canon: Option<&Path>,
        input_basename_lower: Option<&str>,
        out: &mut Vec<PathBuf>,
    ) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            let name_lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if p.is_dir() {
                if matches!(name_lower.as_str(), ".tool_images" | "inputs" | ".git") {
                    continue;
                }
                walk(root, &p, input_canon, input_basename_lower, out);
            } else if p.is_file() {
                if let Some(ic) = input_canon
                    && fs::canonicalize(&p).ok().as_deref() == Some(ic)
                {
                    continue;
                }
                if dir != root
                    && let Some(rel) = p.strip_prefix(root).ok()
                    && rel.to_string_lossy().to_ascii_lowercase().starts_with("inputs")
                {
                    continue;
                }
                if let Some(ib) = input_basename_lower
                    && name_lower == ib
                    && dir == root
                {
                    // Skip if an unmodified exact-name input copy sits at root and matches input_canon above;
                    // if different file than input_canon, keep it.
                }
                out.push(p);
            }
        }
    }

    let mut out = Vec::new();
    if ws_root.is_dir() {
        walk(ws_root, ws_root, input_canon, input_basename_lower, &mut out);
    }
    out.sort();
    out
}

fn inspect_single_artifact(
    ws_root: &Path,
    path: &Path,
    claimed_by_workers: Vec<String>,
    topics: &[(String, Vec<String>)],
    excerpt_budget: usize,
) -> ArtifactInspection {
    let display_name = path
        .strip_prefix(ws_root)
        .map(|rel| rel.to_string_lossy().to_string())
        .unwrap_or_else(|_| path.to_string_lossy().to_string());
    let ext = path_ext_lower(path);
    let meta = fs::metadata(path).ok();
    let exists = meta.as_ref().is_some_and(|m| m.is_file());
    let size_bytes = meta.as_ref().map(|m| m.len()).unwrap_or(0);

    if !exists || size_bytes == 0 {
        let pdf_valid = if ext == "pdf" { Some(false) } else { None };
        let dxf_valid = if ext == "dxf" { Some(false) } else { None };
        let dwg_valid = if ext == "dwg" { Some(false) } else { None };
        let svg_valid = if ext == "svg" { Some(false) } else { None };
        let svg_element_count = if ext == "svg" { Some(0) } else { None };
        return ArtifactInspection {
            path: path.to_string_lossy().to_string(),
            display_name,
            extension: ext,
            exists,
            size_bytes,
            claimed_by_workers,
            ooxml_valid: None,
            ooxml_errors: Vec::new(),
            text_char_count: 0,
            substantive_word_count: 0,
            total_lines: 0,
            heading_lines: 0,
            body_lines: 0,
            placeholder_body_lines: 0,
            placeholder_hits: Vec::new(),
            literal_escaped_newline_count: 0,
            is_empty: true,
            is_template_only: false,
            template_reason: Some(if !exists {
                "File does not exist on disk".to_string()
            } else {
                "File is empty (0 bytes)".to_string()
            }),
            topic_matches: topics.iter().map(|(l, _)| (l.clone(), false)).collect(),
            content_excerpt: String::new(),
            docx_body_paragraphs: None,
            docx_body_tables: None,
            docx_body_chars: None,
            docx_table_cell_issues: Vec::new(),
            xlsx_audit_errors: 0,
            xlsx_empty_sheets: 0,
            xlsx_total_sheets: 0,
            xlsx_populated_cells: None,
            xlsx_total_formulas: 0,
            xlsx_dynamic_formulas: 0,
            xlsx_uncached_formulas: 0,
            xlsx_formula_samples: Vec::new(),
            xlsx_formula_error_codes: Vec::new(),
            xlsx_numbers_as_text: 0,
            xlsx_audit_issues: Vec::new(),
            pptx_slide_count: None,
            pptx_empty_slides: 0,
            pptx_overflow_risks: 0,
            pptx_manual_bullets: 0,
            pptx_bullet_only_deck: false,
            pptx_rendered_png_count: 0,
            pptx_rendered_pngs: Vec::new(),
            pptx_qa_issues: Vec::new(),
            pdf_page_count: None,
            pdf_valid,
            dxf_layer_count: None,
            dxf_entity_count: None,
            dxf_valid,
            dwg_version: None,
            dwg_valid,
            svg_valid,
            svg_element_count,
            svg_has_viewbox: false,
            md_empty_sections: Vec::new(),
            md_structure_issues: Vec::new(),
        };
    }

    let mut ooxml_valid: Option<bool> = None;
    let mut ooxml_errors: Vec<String> = Vec::new();
    let mut extracted_text: Option<String> = None;
    let mut docx_body_paragraphs: Option<usize> = None;
    let mut docx_body_tables: Option<usize> = None;
    let mut docx_body_chars: Option<usize> = None;
    let mut docx_table_cell_issues: Vec<String> = Vec::new();
    let mut xlsx_audit_errors = 0usize;
    let mut xlsx_empty_sheets = 0usize;
    let mut xlsx_total_sheets = 0usize;
    let mut xlsx_populated_cells: Option<usize> = None;
    let mut xlsx_total_formulas = 0usize;
    let mut xlsx_dynamic_formulas = 0usize;
    let mut xlsx_uncached_formulas = 0usize;
    let mut xlsx_formula_samples: Vec<String> = Vec::new();
    let mut xlsx_formula_error_codes: Vec<String> = Vec::new();
    let mut xlsx_numbers_as_text = 0usize;
    let mut xlsx_unresolved_placeholders = 0usize;
    let mut xlsx_audit_issues: Vec<String> = Vec::new();
    let mut pptx_slide_count: Option<usize> = None;
    let mut pptx_empty_slides = 0usize;
    let mut pptx_overflow_risks = 0usize;
    let mut pptx_manual_bullets = 0usize;
    let mut pptx_bullet_only_deck = false;
    let mut pptx_rendered_pngs: Vec<String> = Vec::new();
    let mut pptx_unresolved_placeholders = 0usize;
    let mut pptx_qa_issues: Vec<String> = Vec::new();
    let mut pdf_page_count: Option<usize> = None;
    let mut pdf_valid: Option<bool> = None;
    let mut dxf_layer_count: Option<usize> = None;
    let mut dxf_entity_count: Option<usize> = None;
    let mut dxf_valid: Option<bool> = None;
    let mut dwg_version: Option<String> = None;
    let mut dwg_valid: Option<bool> = None;
    let mut svg_valid: Option<bool> = None;
    let mut svg_element_count: Option<usize> = None;
    let mut svg_has_viewbox = false;

    match ext.as_str() {
        "docx" | "docm" | "dotx" | "dotm" => {
            if is_zip_file(path) {
                let (valid, errs, body_stats) = run_ooxml_validate_with_stats(path);
                ooxml_valid = Some(valid);
                ooxml_errors = errs;
                docx_body_paragraphs = body_stats.0;
                docx_body_tables = body_stats.1;
                docx_body_chars = body_stats.2;
                docx_table_cell_issues = extract_docx_table_cell_issues_from_zip(path);
                match doc_tools::extract_docx_plain_text(path) {
                    Ok(txt) => extracted_text = Some(txt),
                    Err(e) => {
                        ooxml_valid = Some(false);
                        ooxml_errors.push(e);
                    }
                }
            } else if let Ok(Some(txt)) = read_bounded_utf8(path, MAX_TEXT_VERIFY_BYTES) {
                extracted_text = Some(txt);
                ooxml_valid = Some(false);
                ooxml_errors.push(
                    "File `.docx` is plain text/Markdown instead of a valid OOXML ZIP archive (`PK\\x03\\x04`)"
                        .to_string(),
                );
            } else {
                ooxml_valid = Some(false);
                ooxml_errors.push("Invalid binary `.docx` header (not a ZIP/OOXML file)".to_string());
            }
        }
        "xlsx" | "xlsm" => {
            if is_zip_file(path) {
                let (valid, errs) = run_ooxml_validate(path);
                ooxml_valid = Some(valid);
                ooxml_errors = errs;
                let xaudit = run_xlsx_audit_for_eval(path);
                xlsx_audit_errors = xaudit.total_errors;
                xlsx_empty_sheets = xaudit.empty_sheets;
                xlsx_total_sheets = xaudit.total_sheets;
                xlsx_populated_cells = xaudit.populated_cells;
                xlsx_total_formulas = xaudit.total_formulas;
                xlsx_dynamic_formulas = xaudit.dynamic_formulas;
                xlsx_uncached_formulas = xaudit.uncached_formulas;
                xlsx_formula_samples = xaudit.formula_samples;
                xlsx_formula_error_codes = xaudit.error_codes;
                xlsx_numbers_as_text = xaudit.numbers_as_text;
                xlsx_unresolved_placeholders = xaudit.unresolved_placeholders;
                xlsx_audit_issues = xaudit.issues;
                match doc_tools::extract_xlsx_plain_text(path) {
                    Ok(txt) => extracted_text = Some(txt),
                    Err(e) => {
                        ooxml_valid = Some(false);
                        ooxml_errors.push(e);
                    }
                }
            } else if let Ok(Some(txt)) = read_bounded_utf8(path, MAX_TEXT_VERIFY_BYTES) {
                extracted_text = Some(txt);
            }
        }
        "pptx" | "pptm" => {
            if is_zip_file(path) {
                let (valid, errs) = run_ooxml_validate(path);
                ooxml_valid = Some(valid);
                ooxml_errors = errs;
                let pinv = run_pptx_inventory_for_eval(path);
                pptx_slide_count = pinv.slide_count;
                pptx_empty_slides = pinv.empty_slides;
                pptx_overflow_risks = pinv.overflow_risks;
                pptx_manual_bullets = pinv.manual_bullets;
                pptx_bullet_only_deck = pinv.bullet_only_deck;
                pptx_unresolved_placeholders = pinv.unresolved_placeholders;
                pptx_qa_issues = pinv.issues;
                pptx_rendered_pngs = find_pptx_rendered_pngs(path);
                match doc_tools::extract_pptx_plain_text(path) {
                    Ok(txt) => extracted_text = Some(txt),
                    Err(e) => {
                        ooxml_valid = Some(false);
                        ooxml_errors.push(e);
                    }
                }
            } else if let Ok(Some(txt)) = read_bounded_utf8(path, MAX_TEXT_VERIFY_BYTES) {
                extracted_text = Some(txt);
            }
        }
        "pdf" => {
            if let Ok(bytes) = read_bounded_bytes(path, MAX_TEXT_VERIFY_BYTES) {
                let head = &bytes[..bytes.len().min(1024)];
                let tail_start = bytes.len().saturating_sub(2048);
                let tail = &bytes[tail_start..];
                let has_header = head.windows(5).any(|w| w == b"%PDF-");
                let has_eof = tail.windows(5).any(|w| w == b"%%EOF");
                pdf_page_count = crate::verifier::count_pdf_pages(&bytes);
                pdf_valid = Some(has_header && has_eof && pdf_page_count != Some(0));
            } else {
                pdf_valid = Some(false);
            }
        }
        "dxf" => {
            if let Ok(Some(txt)) = read_bounded_utf8(path, MAX_TEXT_VERIFY_BYTES) {
                let upper = txt.to_ascii_uppercase();
                let ok = upper.contains("SECTION") || upper.contains("EOF");
                let (layers, entities) = crate::verifier::inspect_dxf_counts(&txt);
                dxf_layer_count = Some(layers);
                dxf_entity_count = Some(entities);
                dxf_valid = Some(ok);
                extracted_text = Some(txt);
            } else {
                dxf_valid = Some(false);
            }
        }
        "dwg" => {
            if let Ok(head) = read_bounded_bytes(path, 6) {
                if head.len() >= 4 && head.starts_with(b"AC10") {
                    dwg_valid = Some(true);
                    dwg_version = Some(String::from_utf8_lossy(&head).to_string());
                } else {
                    dwg_valid = Some(false);
                }
            } else {
                dwg_valid = Some(false);
            }
        }
        "svg" => {
            if let Ok(Some(txt)) = read_bounded_utf8(path, MAX_TEXT_VERIFY_BYTES) {
                let lower = txt.to_ascii_lowercase();
                let elem_count = crate::verifier::count_svg_elements(&txt);
                let has_open = lower.contains("<svg");
                let has_close = lower.contains("</svg>")
                    || lower
                        .find("<svg")
                        .and_then(|s| lower[s..].find('>').map(|e| lower[s..s + e].trim_end().ends_with('/')))
                        .unwrap_or(false);
                svg_has_viewbox = lower.contains("viewbox=");
                svg_element_count = Some(elem_count);
                svg_valid = Some(has_open && has_close && elem_count > 0);
                extracted_text = Some(txt);
            } else {
                svg_valid = Some(false);
                svg_element_count = Some(0);
            }
        }
        "md" | "txt" | "csv" | "tsv" | "json" | "html" | "htm" | "xml" | "srt" => {
            if let Ok(Some(txt)) = read_bounded_utf8(path, MAX_TEXT_VERIFY_BYTES) {
                extracted_text = Some(txt);
            }
        }
        _ => {}
    }

    let is_text_inspectable = matches!(
        ext.as_str(),
        "docx"
            | "docm"
            | "xlsx"
            | "xlsm"
            | "pptx"
            | "pptm"
            | "md"
            | "txt"
            | "csv"
            | "tsv"
            | "json"
            | "html"
            | "htm"
            | "xml"
            | "svg"
            | "srt"
    );

    let text = extracted_text.unwrap_or_default();
    let text_char_count = text.trim().chars().count();
    let mut is_empty = size_bytes == 0 || (is_text_inspectable && text_char_count == 0);

    let analysis = analyze_document_content(&ext, &text, topics);
    let content_excerpt = if text.trim().is_empty() {
        String::new()
    } else {
        context::truncate_for_prompt(text.trim(), excerpt_budget)
    };

    let mut is_template_only = if is_empty && is_text_inspectable {
        true
    } else {
        analysis.is_template_only
    };
    let mut template_reason = if is_empty && is_text_inspectable {
        Some(format!(
            "Extracted text is empty (0 characters) despite file size {} bytes",
            size_bytes
        ))
    } else {
        analysis.template_reason
    };

    if ext == "pdf" && (pdf_valid == Some(false) || pdf_page_count == Some(0)) {
        is_empty = true;
        is_template_only = true;
        template_reason = Some(if pdf_page_count == Some(0) {
            "PDF contains 0 pages (`/Count 0`)".to_string()
        } else {
            "PDF is malformed (missing `%PDF-` header or `%%EOF` trailer)".to_string()
        });
    } else if ext == "dxf" && dxf_valid == Some(false) {
        is_empty = true;
        is_template_only = true;
        template_reason = Some("DXF is malformed (missing `SECTION`/`EOF` markers)".to_string());
    } else if ext == "dwg" && dwg_valid == Some(false) {
        is_empty = true;
        is_template_only = true;
        template_reason = Some("DWG is malformed (missing `AC10xx` AutoCAD header)".to_string());
    } else if ext == "svg" && (svg_valid == Some(false) || svg_element_count == Some(0)) {
        is_empty = true;
        is_template_only = true;
        template_reason = Some(if svg_element_count == Some(0) {
            "SVG contains 0 drawable elements".to_string()
        } else {
            "SVG is malformed (missing `<svg>`/`</svg>` tags)".to_string()
        });
    }

    if matches!(ext.as_str(), "xlsx" | "xlsm") && !is_template_only {
        if xlsx_total_sheets > 0
            && (xlsx_populated_cells == Some(0) || xlsx_empty_sheets >= xlsx_total_sheets)
        {
            is_template_only = true;
            template_reason = Some(format!(
                "Workbook has 0 populated data cells across {} worksheet(s)",
                xlsx_total_sheets
            ));
        } else if xlsx_unresolved_placeholders > 0 && analysis.substantive_word_count < 60 {
            is_template_only = true;
            template_reason = Some(format!(
                "Workbook contains {} unresolved placeholder cell(s) with only {} substantive words",
                xlsx_unresolved_placeholders, analysis.substantive_word_count
            ));
        }
    }
    if matches!(ext.as_str(), "pptx" | "pptm") && !is_template_only {
        if pptx_slide_count == Some(0) {
            is_template_only = true;
            template_reason = Some("Presentation has 0 slides".to_string());
        } else if pptx_unresolved_placeholders > 0 && analysis.substantive_word_count < 90 {
            is_template_only = true;
            template_reason = Some(format!(
                "Presentation contains {} unresolved placeholder shape(s) with only {} substantive words",
                pptx_unresolved_placeholders, analysis.substantive_word_count
            ));
        }
    }

    ArtifactInspection {
        path: path.to_string_lossy().to_string(),
        display_name,
        extension: ext,
        exists,
        size_bytes,
        claimed_by_workers,
        ooxml_valid,
        ooxml_errors,
        text_char_count,
        substantive_word_count: analysis.substantive_word_count,
        total_lines: analysis.total_lines,
        heading_lines: analysis.heading_lines,
        body_lines: analysis.body_lines,
        placeholder_body_lines: analysis.placeholder_body_lines,
        placeholder_hits: analysis.placeholder_hits,
        literal_escaped_newline_count: analysis.literal_escaped_newline_count,
        is_empty,
        is_template_only,
        template_reason,
        topic_matches: analysis.topic_matches,
        content_excerpt,
        docx_body_paragraphs,
        docx_body_tables,
        docx_body_chars,
        docx_table_cell_issues,
        xlsx_audit_errors,
        xlsx_empty_sheets,
        xlsx_total_sheets,
        xlsx_populated_cells,
        xlsx_total_formulas,
        xlsx_dynamic_formulas,
        xlsx_uncached_formulas,
        xlsx_formula_samples,
        xlsx_formula_error_codes,
        xlsx_numbers_as_text,
        xlsx_audit_issues,
        pptx_slide_count,
        pptx_empty_slides,
        pptx_overflow_risks,
        pptx_manual_bullets,
        pptx_bullet_only_deck,
        pptx_rendered_png_count: pptx_rendered_pngs.len(),
        pptx_rendered_pngs,
        pptx_qa_issues,
        pdf_page_count,
        pdf_valid,
        dxf_layer_count,
        dxf_entity_count,
        dxf_valid,
        dwg_version,
        dwg_valid,
        svg_valid,
        svg_element_count,
        svg_has_viewbox,
        md_empty_sections: analysis.md_empty_sections,
        md_structure_issues: analysis.md_structure_issues,
    }
}

fn read_bounded_bytes(path: &Path, max_bytes: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let file = fs::File::open(path)?;
    let mut buf = Vec::new();
    file.take(max_bytes).read_to_end(&mut buf)?;
    Ok(buf)
}

fn extract_docx_table_cell_issues_from_zip(path: &Path) -> Vec<String> {
    use std::io::Read;
    let Ok(file) = fs::File::open(path) else {
        return Vec::new();
    };
    let Ok(mut archive) = zip::ZipArchive::new(file) else {
        return Vec::new();
    };
    let Ok(mut entry) = archive.by_name("word/document.xml") else {
        return Vec::new();
    };
    if entry.size() > MAX_TEXT_VERIFY_BYTES {
        return Vec::new();
    }
    let mut xml = String::new();
    if entry
        .by_ref()
        .take(MAX_TEXT_VERIFY_BYTES)
        .read_to_string(&mut xml)
        .is_err()
    {
        return Vec::new();
    }
    let Some(body_start) = xml.find("<w:body") else {
        return Vec::new();
    };
    let Some(open_rel) = xml[body_start..].find('>') else {
        return Vec::new();
    };
    let body_open_end = body_start + open_rel + 1;
    let body_end = xml.rfind("</w:body>").unwrap_or(xml.len());
    if body_open_end > body_end {
        return Vec::new();
    }
    crate::verifier::detect_docx_table_cell_issues(&xml[body_open_end..body_end])
}

fn find_pptx_rendered_pngs(pptx_path: &Path) -> Vec<String> {
    let Some(parent) = pptx_path.parent() else {
        return Vec::new();
    };
    let stem = pptx_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut found = Vec::new();
    let candidate_dirs = [
        parent.join(".previews"),
        parent.join(format!("{stem}_slides")),
        parent.to_path_buf(),
    ];
    for (dir_idx, dir) in candidate_dirs.iter().enumerate() {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            if !p
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("png"))
            {
                continue;
            }
            let name_lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let matches_deck = if dir_idx == 1 {
                true
            } else if !stem.is_empty() && name_lower.starts_with(&stem) {
                true
            } else {
                dir_idx == 0 && (name_lower.contains("slide") || name_lower.contains(&stem))
            };
            if !matches_deck {
                continue;
            }
            if let Ok(head) = read_bounded_bytes(&p, 8)
                && head == *b"\x89PNG\r\n\x1a\n"
            {
                let label = p
                    .strip_prefix(parent)
                    .map(|rel| rel.to_string_lossy().to_string())
                    .unwrap_or_else(|_| entry.file_name().to_string_lossy().to_string());
                if !found.contains(&label) {
                    found.push(label);
                }
            }
        }
    }
    found.sort();
    found
}

fn is_zip_file(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).is_ok() && &magic == b"PK\x03\x04"
}

fn run_ooxml_validate(path: &Path) -> (bool, Vec<String>) {
    let (valid, errs, _) = run_ooxml_validate_with_stats(path);
    (valid, errs)
}

fn run_ooxml_validate_with_stats(
    path: &Path,
) -> (bool, Vec<String>, (Option<usize>, Option<usize>, Option<usize>)) {
    match doc_tools::ooxml_validate(path, true) {
        Ok(json_str) => match serde_json::from_str::<Value>(&json_str) {
            Ok(v) => {
                let valid = v.get("valid").and_then(|b| b.as_bool()).unwrap_or(false);
                let errs = v
                    .get("errors")
                    .and_then(|a| a.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|item| item.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let stats = v.get("stats").and_then(|s| s.as_object());
                let body_p = stats
                    .and_then(|s| s.get("bodyParagraphs"))
                    .and_then(|n| n.as_u64())
                    .map(|n| n as usize);
                let body_tbl = stats
                    .and_then(|s| s.get("bodyTables"))
                    .and_then(|n| n.as_u64())
                    .map(|n| n as usize);
                let body_chars = stats
                    .and_then(|s| s.get("bodyChars"))
                    .and_then(|n| n.as_u64())
                    .map(|n| n as usize);
                (valid, errs, (body_p, body_tbl, body_chars))
            }
            Err(e) => (
                false,
                vec![format!("Failed to parse OOXML validation output: {e}")],
                (None, None, None),
            ),
        },
        Err(e) => (false, vec![e], (None, None, None)),
    }
}

#[derive(Default)]
struct XlsxEvalAudit {
    total_errors: usize,
    total_sheets: usize,
    empty_sheets: usize,
    populated_cells: Option<usize>,
    total_formulas: usize,
    dynamic_formulas: usize,
    uncached_formulas: usize,
    formula_samples: Vec<String>,
    error_codes: Vec<String>,
    numbers_as_text: usize,
    unresolved_placeholders: usize,
    issues: Vec<String>,
}

fn run_xlsx_audit_for_eval(path: &Path) -> XlsxEvalAudit {
    let args = json!({ "path": path.to_string_lossy().to_string() });
    let Ok(json_str) = doc_tools::execute_doc_tool("doc__xlsx_audit", &args, 512 * 1024) else {
        return XlsxEvalAudit::default();
    };
    let Ok(v) = serde_json::from_str::<Value>(&json_str) else {
        return XlsxEvalAudit::default();
    };
    let sheets_arr = v.get("sheets").and_then(|s| s.as_array());
    let mut out = XlsxEvalAudit {
        total_errors: v.get("totalErrors").and_then(|n| n.as_u64()).unwrap_or(0) as usize,
        populated_cells: v
            .get("populatedCells")
            .and_then(|n| n.as_u64())
            .map(|n| n as usize),
        total_formulas: v.get("totalFormulas").and_then(|n| n.as_u64()).unwrap_or(0) as usize,
        dynamic_formulas: v
            .get("dynamicFormulas")
            .and_then(|n| n.as_u64())
            .unwrap_or(0) as usize,
        uncached_formulas: v
            .get("uncachedFormulas")
            .and_then(|n| n.as_u64())
            .unwrap_or(0) as usize,
        formula_samples: v
            .get("formulaSamples")
            .and_then(|a| a.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .take(6)
                    .collect()
            })
            .unwrap_or_default(),
        numbers_as_text: v
            .get("numbersStoredAsText")
            .and_then(|n| n.as_u64())
            .unwrap_or(0) as usize,
        unresolved_placeholders: v
            .get("unresolvedPlaceholders")
            .and_then(|n| n.as_u64())
            .unwrap_or(0) as usize,
        total_sheets: v
            .get("totalSheets")
            .and_then(|n| n.as_u64())
            .map(|n| n as usize)
            .or_else(|| sheets_arr.map(Vec::len))
            .unwrap_or(0),
        empty_sheets: v
            .get("emptySheets")
            .and_then(|n| n.as_u64())
            .map(|n| n as usize)
            .unwrap_or_else(|| {
                sheets_arr
                    .map(|arr| {
                        arr.iter()
                            .filter(|s| {
                                s.get("empty").and_then(|b| b.as_bool()) == Some(true)
                                    || s.get("populatedCells")
                                        .or_else(|| s.get("nonEmptyCells"))
                                        .and_then(|c| c.as_u64())
                                        == Some(0)
                            })
                            .count()
                    })
                    .unwrap_or(0)
            }),
        error_codes: Vec::new(),
        issues: Vec::new(),
    };

    if let Some(err_map) = v.get("errorSummary").and_then(|m| m.as_object()) {
        for (code, info) in err_map {
            if !out.error_codes.contains(code) {
                out.error_codes.push(code.clone());
            }
            let cells: Vec<&str> = info
                .get("cells")
                .and_then(|c| c.as_array())
                .map(|arr| arr.iter().filter_map(|x| x.as_str()).take(4).collect())
                .unwrap_or_default();
            if cells.is_empty() {
                out.issues.push(code.clone());
            } else {
                out.issues.push(format!("{code} at {}", cells.join(", ")));
            }
        }
    }

    if let Some(arr) = sheets_arr {
        for sh in arr {
            let sname = sh.get("sheet").and_then(|s| s.as_str()).unwrap_or("Sheet");
            if let Some(errs) = sh.get("errors").and_then(|e| e.as_array()) {
                for err in errs.iter().take(6) {
                    let cell = err.get("cell").and_then(|c| c.as_str()).unwrap_or("?");
                    let val = err.get("value").and_then(|c| c.as_str()).unwrap_or("ERROR");
                    out.issues.push(format!("{sname}!{cell}={val}"));
                }
            }
        }
    }
    if let Some(samples) = v.get("placeholderSamples").and_then(|a| a.as_array()) {
        for s in samples.iter().filter_map(|x| x.as_str()).take(4) {
            out.issues.push(format!("placeholder `{s}`"));
        }
    }
    out
}

#[derive(Default)]
struct PptxEvalInventory {
    slide_count: Option<usize>,
    empty_slides: usize,
    overflow_risks: usize,
    manual_bullets: usize,
    bullet_only_deck: bool,
    unresolved_placeholders: usize,
    issues: Vec<String>,
}

fn run_pptx_inventory_for_eval(path: &Path) -> PptxEvalInventory {
    let args = json!({ "path": path.to_string_lossy().to_string() });
    let Ok(json_str) = doc_tools::execute_doc_tool("doc__pptx_inventory", &args, 512 * 1024) else {
        return PptxEvalInventory::default();
    };
    let Ok(v) = serde_json::from_str::<Value>(&json_str) else {
        return PptxEvalInventory::default();
    };
    parse_pptx_inventory_json(&v)
}

fn parse_pptx_inventory_json(v: &Value) -> PptxEvalInventory {
    let mut out = PptxEvalInventory {
        slide_count: v
            .get("slideCount")
            .and_then(|n| n.as_u64())
            .map(|n| n as usize),
        ..Default::default()
    };

    if let Some(qa) = v.get("qa").and_then(|q| q.as_object()) {
        out.empty_slides = qa
            .get("emptySlideCount")
            .and_then(|n| n.as_u64())
            .unwrap_or(0) as usize;
        out.overflow_risks = qa
            .get("overflowRiskCount")
            .and_then(|n| n.as_u64())
            .unwrap_or(0) as usize;
        out.manual_bullets = qa
            .get("manualBulletPrefixCount")
            .and_then(|n| n.as_u64())
            .unwrap_or(0) as usize;
        out.bullet_only_deck = qa
            .get("isBulletOnlyDeck")
            .and_then(|b| b.as_bool())
            .unwrap_or(false);
        out.unresolved_placeholders = qa
            .get("unresolvedPlaceholderCount")
            .and_then(|n| n.as_u64())
            .unwrap_or(0) as usize;
        if let Some(issues) = qa.get("issues").and_then(|i| i.as_array()) {
            for item in issues.iter().take(6) {
                if let Some(s) = item.as_str() {
                    out.issues.push(s.to_string());
                } else if let Some(msg) = item.get("message").and_then(|m| m.as_str()) {
                    out.issues.push(msg.to_string());
                }
            }
        }
    } else if let Some(slides) = v.get("slides").and_then(|s| s.as_array()) {
        for (idx, slide) in slides.iter().enumerate() {
            let has_text = slide
                .get("shapes")
                .and_then(|sh| sh.as_array())
                .is_some_and(|shapes| {
                    shapes.iter().any(|shape| {
                        shape
                            .get("paragraphs")
                            .and_then(|p| p.as_array())
                            .is_some_and(|paras| {
                                paras.iter().any(|p| {
                                    p.get("text")
                                        .and_then(|t| t.as_str())
                                        .or_else(|| p.as_str())
                                        .is_some_and(|t| !t.trim().is_empty())
                                })
                            })
                    })
                });
            if !has_text {
                out.empty_slides += 1;
                out.issues.push(format!("Slide {} has no readable text", idx + 1));
            }
        }
    }
    out
}

struct ContentAnalysis {
    substantive_word_count: usize,
    total_lines: usize,
    heading_lines: usize,
    body_lines: usize,
    placeholder_body_lines: usize,
    placeholder_hits: Vec<String>,
    literal_escaped_newline_count: usize,
    is_template_only: bool,
    template_reason: Option<String>,
    topic_matches: Vec<(String, bool)>,
    md_empty_sections: Vec<String>,
    md_structure_issues: Vec<String>,
}

fn analyze_document_content(
    ext: &str,
    text: &str,
    topics: &[(String, Vec<String>)],
) -> ContentAnalysis {
    let mut total_lines = 0usize;
    let mut heading_lines = 0usize;
    let mut body_lines = 0usize;
    let mut placeholder_body_lines = 0usize;
    let mut strict_placeholder_count = 0usize;
    let mut nodata_hits = 0usize;
    let mut substantive_word_count = 0usize;
    let mut placeholder_hits: Vec<String> = Vec::new();
    let mut substantive_text_buf = String::new();
    let mut in_fence = false;

    let literal_escaped_newline_count = if matches!(ext, "docx" | "pptx" | "md" | "txt") {
        text.matches("\\n").count()
    } else {
        0
    };
    let (md_empty_sections, md_structure_issues) = if matches!(ext, "md" | "txt") {
        inspect_markdown_or_text_structure(text)
    } else {
        (Vec::new(), Vec::new())
    };

    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        total_lines += 1;

        if is_table_separator_line(trimmed) {
            continue;
        }

        if is_heading_line(trimmed) {
            heading_lines += 1;
            continue;
        }

        body_lines += 1;
        let folded_line = fold_vietnamese_ascii(trimmed);
        let line_strict_hits = find_strict_placeholders(trimmed, &folded_line, in_fence);
        let line_nodata_hits = find_nodata_markers(&folded_line);

        let is_placeholder_line = !line_strict_hits.is_empty()
            || !line_nodata_hits.is_empty()
            || is_blank_table_row(trimmed);

        if is_placeholder_line {
            placeholder_body_lines += 1;
            strict_placeholder_count += line_strict_hits.len();
            nodata_hits += line_nodata_hits.len();
            for h in line_strict_hits.into_iter().chain(line_nodata_hits) {
                if placeholder_hits.len() < 12 && !placeholder_hits.contains(&h) {
                    placeholder_hits.push(h);
                }
            }
        }

        // Count substantive words from lines that are not dominated by placeholder/no-data stubs.
        if !is_placeholder_line {
            substantive_word_count += count_real_words(trimmed);
            substantive_text_buf.push_str(&folded_line);
            substantive_text_buf.push('\n');
        } else {
            // If a single long paragraph has mixed real prose + one placeholder, only count
            // non-placeholder clauses when it's clearly multi-sentence prose (> 150 chars and no no-data flood).
            let nodata_density = count_nodata_occurrences(&folded_line);
            if trimmed.chars().count() > 160 && nodata_density == 0 && !is_blank_table_row(trimmed)
            {
                substantive_word_count += count_real_words(trimmed);
                substantive_text_buf.push_str(&folded_line);
                substantive_text_buf.push('\n');
            }
        }
    }

    let topic_matches: Vec<(String, bool)> = topics
        .iter()
        .map(|(label, keywords)| {
            let matched = keywords
                .iter()
                .any(|kw| contains_phrase(&substantive_text_buf, kw));
            (label.clone(), matched)
        })
        .collect();

    let (is_template_only, template_reason) = match ext {
        "docx" | "docm" | "pptx" | "pptm" => {
            if total_lines == 0 {
                (true, Some("Document has 0 readable text lines".to_string()))
            } else if body_lines == 0 {
                (
                    true,
                    Some(format!(
                        "Heading-only template skeleton ({heading_lines} heading lines, 0 body lines)"
                    )),
                )
            } else if placeholder_body_lines > 0
                && (placeholder_body_lines * 2 >= body_lines || substantive_word_count < 45)
            {
                let markers = if placeholder_hits.is_empty() {
                    "empty/stub body".to_string()
                } else {
                    placeholder_hits.join(", ")
                };
                let nl_note = if literal_escaped_newline_count > 0 {
                    format!(", {literal_escaped_newline_count} literal `\\n` escapes")
                } else {
                    String::new()
                };
                (
                    true,
                    Some(format!(
                        "Template/placeholder shell: {placeholder_body_lines}/{body_lines} body lines contain unresolved placeholders or no-data stubs ({markers}); only {substantive_word_count} substantive words{nl_note}"
                    )),
                )
            } else if strict_placeholder_count >= 2 && substantive_word_count < 120 {
                (
                    true,
                    Some(format!(
                        "Unfinished template: {strict_placeholder_count} unresolved placeholders ({}) with only {substantive_word_count} substantive words",
                        placeholder_hits.join(", ")
                    )),
                )
            } else if strict_placeholder_count >= 1 && substantive_word_count < 60 {
                (
                    true,
                    Some(format!(
                        "Thin template output: unresolved placeholder ({}) with only {substantive_word_count} substantive words",
                        placeholder_hits.join(", ")
                    )),
                )
            } else if nodata_hits >= 3 && substantive_word_count < 90 {
                (
                    true,
                    Some(format!(
                        "No-data stub document: repeated missing-data placeholders ({}) with only {substantive_word_count} substantive words",
                        placeholder_hits.join(", ")
                    )),
                )
            } else {
                (false, None)
            }
        }
        "md" | "txt" | "html" | "htm" => {
            if total_lines == 0 {
                (true, Some("Document has 0 readable text lines".to_string()))
            } else if body_lines == 0 && heading_lines > 0 {
                (
                    true,
                    Some(format!(
                        "Heading-only skeleton ({heading_lines} heading lines, 0 body lines)"
                    )),
                )
            } else if body_lines > 0
                && placeholder_body_lines > 0
                && (placeholder_body_lines * 2 >= body_lines || substantive_word_count < 45)
            {
                (
                    true,
                    Some(format!(
                        "Template/placeholder text: {placeholder_body_lines}/{body_lines} body lines contain unresolved placeholders ({}); only {substantive_word_count} substantive words",
                        placeholder_hits.join(", ")
                    )),
                )
            } else if strict_placeholder_count >= 2 && substantive_word_count < 120 {
                (
                    true,
                    Some(format!(
                        "Unfinished draft: {strict_placeholder_count} unresolved placeholders ({}) with only {substantive_word_count} substantive words",
                        placeholder_hits.join(", ")
                    )),
                )
            } else if strict_placeholder_count >= 1 && substantive_word_count < 60 {
                (
                    true,
                    Some(format!(
                        "Thin draft with unresolved placeholder ({}) and only {substantive_word_count} substantive words",
                        placeholder_hits.join(", ")
                    )),
                )
            } else if nodata_hits >= 3 && substantive_word_count < 90 {
                (
                    true,
                    Some(format!(
                        "No-data stub text: repeated missing-data placeholders ({}) with only {substantive_word_count} substantive words",
                        placeholder_hits.join(", ")
                    )),
                )
            } else {
                (false, None)
            }
        }
        "xlsx" | "xlsm" => {
            if total_lines == 0 {
                (true, Some("Workbook has 0 readable cell lines".to_string()))
            } else if placeholder_body_lines > 0
                && (placeholder_body_lines * 2 >= body_lines.max(1)
                    || (strict_placeholder_count + nodata_hits >= 2 && substantive_word_count < 40))
            {
                (
                    true,
                    Some(format!(
                        "Template/stub spreadsheet: {placeholder_body_lines}/{body_lines} cell lines contain placeholders or no-data markers ({})",
                        placeholder_hits.join(", ")
                    )),
                )
            } else {
                (false, None)
            }
        }
        _ => (false, None),
    };

    ContentAnalysis {
        substantive_word_count,
        total_lines,
        heading_lines,
        body_lines,
        placeholder_body_lines,
        placeholder_hits,
        literal_escaped_newline_count,
        is_template_only,
        template_reason,
        topic_matches,
        md_empty_sections,
        md_structure_issues,
    }
}

/// Deterministically checks `.md`/`.txt` deliverables for:
/// 1. Empty/stub Markdown sections (`## Heading` with zero body lines before next heading/EOF,
///    ignoring parent headings immediately followed by sub-headings).
/// 2. Broken Markdown structure: unclosed fenced code blocks, malformed ATX headings missing a
///    space after `##+`, and table header/separator column-count mismatches.
fn inspect_markdown_or_text_structure(text: &str) -> (Vec<String>, Vec<String>) {
    let mut empty_sections: Vec<String> = Vec::new();
    let mut structure_issues: Vec<String> = Vec::new();
    let mut in_fence = false;
    let mut open_fence_line: Option<usize> = None;

    // Tracks `(level, title, has_body_or_child)` for active heading stack.
    let mut active_heading: Option<(usize, String, bool)> = None;
    let mut prev_table_header_cols: Option<(usize, usize)> = None;

    let flush_heading = |h: Option<(usize, String, bool)>, empties: &mut Vec<String>| {
        if let Some((level, title, has_content)) = h
            && level >= 2
            && !has_content
            && empties.len() < 12
        {
            empties.push(format!("`{}`", title));
        }
    };

    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();

        if trimmed.starts_with("```") {
            if !in_fence {
                in_fence = true;
                open_fence_line = Some(line_no);
            } else {
                in_fence = false;
                open_fence_line = None;
            }
            if let Some(ref mut h) = active_heading {
                h.2 = true;
            }
            prev_table_header_cols = None;
            continue;
        }
        if in_fence {
            continue;
        }

        if trimmed.is_empty() {
            prev_table_header_cols = None;
            continue;
        }

        // Check broken ATX heading syntax (`##Heading` missing space after hashes).
        let hash_count = trimmed.bytes().take_while(|&b| b == b'#').count();
        if (2..=6).contains(&hash_count) {
            let after_hashes = &trimmed[hash_count..];
            if let Some(first_ch) = after_hashes.chars().next() {
                if !first_ch.is_whitespace() && first_ch != '#' && first_ch.is_alphanumeric() {
                    if structure_issues.len() < 12 {
                        structure_issues.push(format!(
                            "Line {line_no}: malformed Markdown heading missing space after `#`: `{}`",
                            trimmed.chars().take(60).collect::<String>()
                        ));
                    }
                    // Still treat it as a heading transition for empty-section tracking.
                    flush_heading(active_heading.take(), &mut empty_sections);
                    active_heading = Some((hash_count, trimmed.to_string(), false));
                    prev_table_header_cols = None;
                    continue;
                }
            }
        }

        // Valid ATX heading (`# ...` .. `###### ...`).
        if (1..=6).contains(&hash_count)
            && trimmed
                .as_bytes()
                .get(hash_count)
                .is_some_and(|b| b.is_ascii_whitespace())
        {
            let title = trimmed[hash_count..].trim().to_string();
            if title.is_empty() {
                if structure_issues.len() < 12 {
                    structure_issues.push(format!(
                        "Line {line_no}: empty Markdown heading with no title (`{trimmed}`)"
                    ));
                }
            } else {
                // If previous heading is a higher-level parent immediately followed by a sub-heading,
                // mark parent as having content (it contains child sections).
                if let Some((prev_level, _, ref mut has_content)) = active_heading {
                    if hash_count > prev_level {
                        *has_content = true;
                    }
                }
                flush_heading(active_heading.take(), &mut empty_sections);
                active_heading = Some((hash_count, title, false));
            }
            prev_table_header_cols = None;
            continue;
        }

        // Markdown table separator column mismatch check.
        if trimmed.starts_with('|') && trimmed.ends_with('|') {
            let cols = trimmed
                .trim_matches('|')
                .split('|')
                .count();
            if is_table_separator_line(trimmed) {
                if let Some((hdr_line, hdr_cols)) = prev_table_header_cols.take()
                    && cols != hdr_cols
                    && structure_issues.len() < 12
                {
                    structure_issues.push(format!(
                        "Line {line_no}: Markdown table separator has {cols} columns vs header at line {hdr_line} with {hdr_cols} columns"
                    ));
                }
            } else {
                prev_table_header_cols = Some((line_no, cols));
            }
        } else {
            prev_table_header_cols = None;
        }

        if let Some(ref mut h) = active_heading {
            h.2 = true;
        }
    }

    flush_heading(active_heading.take(), &mut empty_sections);

    if in_fence {
        structure_issues.push(format!(
            "Unclosed Markdown fenced code block opened at line {}",
            open_fence_line.unwrap_or(1)
        ));
    }

    (empty_sections, structure_issues)
}

fn is_table_separator_line(line: &str) -> bool {
    if !line.starts_with('|') {
        return false;
    }
    let inner = line.trim_matches('|').trim();
    !inner.is_empty()
        && inner
            .chars()
            .all(|c| matches!(c, '-' | ':' | '|' | ' ' | '\t'))
}

fn is_blank_table_row(line: &str) -> bool {
    if !line.starts_with('|') || !line.ends_with('|') {
        return false;
    }
    let cells: Vec<&str> = line
        .trim_matches('|')
        .split('|')
        .map(str::trim)
        .collect();
    !cells.is_empty()
        && cells.iter().all(|c| {
            c.is_empty()
                || matches!(
                    c.to_ascii_lowercase().as_str(),
                    "-" | "--" | "---" | "—" | "..." | "tbd" | "todo" | "n/a"
                )
        })
}

fn is_heading_line(line: &str) -> bool {
    if line.starts_with('#') {
        return true;
    }
    let words = count_real_words(line);
    if words == 0 || words > 14 {
        return false;
    }
    // Numbered section headings like "1. Tóm tắt điều hành", "II. BỐI CẢNH", "7. PHỤ LỤC NGUỒN THAM CHIẾU"
    let starts_numbered = {
        let mut chars = line.chars().peekable();
        let mut saw_prefix = false;
        while let Some(&c) = chars.peek() {
            if c.is_ascii_digit() || matches!(c, 'I' | 'V' | 'X') {
                saw_prefix = true;
                chars.next();
            } else {
                break;
            }
        }
        saw_prefix && matches!(chars.next(), Some('.') | Some(')')) && chars.next() == Some(' ')
    };
    if starts_numbered && !line.contains(": ") && !line.contains("\\n") {
        return true;
    }
    // Pure short uppercase title line without punctuation/values
    let alpha: Vec<char> = line.chars().filter(|c| c.is_alphabetic()).collect();
    if alpha.len() >= 6 && alpha.iter().all(|c| c.is_uppercase()) && !line.contains(':') {
        return true;
    }
    false
}

fn is_downstream_worker_stale(upstream: &SwarmAgentNode, downstream: &SwarmAgentNode) -> bool {
    match (upstream.finished_at, downstream.finished_at) {
        (Some(up_fin), Some(down_fin)) => up_fin > down_fin,
        (Some(_), None) => true,
        _ => upstream.attempt > downstream.attempt,
    }
}

fn find_strict_placeholders(raw_line: &str, _folded_line: &str, in_fence: bool) -> Vec<String> {
    if in_fence {
        return Vec::new();
    }
    let mut hits = Vec::new();
    // Ignore inline-code spans (`...`) so syntax examples like `` `[Tên nguồn](https://...)` ``
    // or `` `DD/MM/YYYY` `` are never falsely flagged as unresolved placeholders.
    let no_inline = strip_inline_code(raw_line);
    let lower_no_inline = no_inline.to_ascii_lowercase();
    let folded_no_inline = fold_vietnamese_ascii(&no_inline);

    let direct_markers = [
        ("[todo]", "[TODO]"),
        ("[tbd]", "[TBD]"),
        ("[placeholder]", "[PLACEHOLDER]"),
        ("[truncated]", "[truncated]"),
        ("lorem ipsum", "lorem ipsum"),
        ("tieu de bai", "Tiêu đề bài"),
        ("ten tai lieu", "Tên tài liệu"),
        ("insert data here", "insert data here"),
        ("insert analysis here", "insert analysis here"),
        ("click to edit", "Click to edit"),
        ("click to add title", "Click to add title"),
        ("[gia]", "[Giá]"),
        ("[so lieu]", "[Số liệu]"),
    ];
    for (needle, label) in direct_markers {
        if folded_no_inline.contains(needle) || lower_no_inline.contains(needle) {
            hits.push(label.to_string());
        }
    }

    // Bracketed fill-in prompts like `[Điền ...]`, `[Nhập ...]`, `[Insert ...]`, `[Tên ...]`
    let bracket_prefixes = ["[dien ", "[nhap ", "[insert ", "[ten ", "[fill "];
    for pref in bracket_prefixes {
        if folded_no_inline.contains(pref) {
            hits.push(format!("{pref}...]"));
        }
    }

    // Double curly braces `{{...}}` outside inline backticks
    if no_inline.contains("{{") {
        hits.push("{{...}}".to_string());
    }
    // Double angle-bracket placeholders `<<...>>` (e.g., `<<Giá WTI Tháng 9>>`)
    if let Some(start) = no_inline.find("<<")
        && let Some(end_rel) = no_inline[start + 2..].find(">>")
        && end_rel > 0
        && end_rel <= 64
    {
        hits.push(no_inline[start..start + 2 + end_rel + 2].to_string());
    }

    // Unfilled date format templates `DD/MM/YYYY` or `MM/DD/YYYY` when NOT used as a
    // parenthesized table column label like `(DD/MM/YYYY)`.
    for date_pat in ["dd/mm/yyyy", "mm/dd/yyyy"] {
        if let Some(pos) = folded_no_inline.find(date_pat) {
            let wrapped_in_parens = pos > 0
                && folded_no_inline.as_bytes().get(pos - 1) == Some(&b'(')
                && folded_no_inline.as_bytes().get(pos + date_pat.len()) == Some(&b')');
            if !wrapped_in_parens {
                hits.push(date_pat.to_ascii_uppercase());
            }
        }
    }

    hits
}

fn find_nodata_markers(folded_line: &str) -> Vec<String> {
    let mut hits = Vec::new();
    let markers = [
        ("chua co du lieu", "chưa có dữ liệu"),
        ("khong co du lieu", "không có dữ liệu"),
        ("can cap nhat du lieu", "cần cập nhật dữ liệu"),
        ("du lieu chua duoc cap nhat", "dữ liệu chưa được cập nhật"),
        ("du lieu mau", "Dữ liệu mẫu"),
        ("vui long cap nhat gia thuc te", "vui lòng cập nhật giá thực tế"),
        ("no data available", "no data available"),
        ("data not available", "data not available"),
        ("to be filled", "to be filled"),
        ("to be determined", "to be determined"),
        ("pending data", "pending data"),
    ];
    for (needle, label) in markers {
        if folded_line.contains(needle) {
            hits.push(label.to_string());
        }
    }
    hits
}

fn count_nodata_occurrences(folded_line: &str) -> usize {
    let markers = [
        "chua co du lieu",
        "khong co du lieu",
        "can cap nhat du lieu",
        "du lieu mau",
        "vui long cap nhat gia thuc te",
        "no data available",
        "data not available",
        "to be filled",
        "to be determined",
    ];
    markers.iter().map(|m| folded_line.matches(m).count()).sum()
}

fn strip_inline_code(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_code = false;
    for ch in line.chars() {
        if ch == '`' {
            in_code = !in_code;
        } else if !in_code {
            out.push(ch);
        }
    }
    out
}

fn count_real_words(line: &str) -> usize {
    line.split_whitespace()
        .filter(|tok| {
            let cleaned = tok.trim_matches(|c: char| !c.is_alphanumeric());
            !cleaned.is_empty()
        })
        .count()
}

fn detect_unverified_claims(
    workers: &[SwarmAgentNode],
    artifacts: &[ArtifactInspection],
    required_extensions: &BTreeSet<String>,
    verify_issue_lines: &[String],
) -> Vec<UnverifiedClaim> {
    let mut claims = Vec::new();

    // 1. Worker listed an artifact in `worker.artifacts` that does not exist or is 0 bytes on disk.
    for art in artifacts {
        if (!art.exists || art.size_bytes == 0) && !art.claimed_by_workers.is_empty() {
            for agent_key in &art.claimed_by_workers {
                claims.push(UnverifiedClaim {
                    agent_key: agent_key.clone(),
                    claim: format!("Listed artifact `{}`", art.display_name),
                    evidence: if !art.exists {
                        format!("File `{}` does not exist on disk", art.display_name)
                    } else {
                        format!("File `{}` is 0 bytes on disk", art.display_name)
                    },
                    severe: true,
                });
            }
        }
    }

    for w in workers {
        let Some(summary) = w.output_summary.as_deref() else {
            continue;
        };
        let folded = fold_vietnamese_ascii(summary);

        // Skip workers that honestly admitted failure/incompleteness in their summary.
        let admits_incomplete = [
            "chua hoan tat",
            "khong co file",
            "khong the tao",
            "khong the mo",
            "khong tim thay",
            "failed to",
            "unable to",
            "cannot ",
            "could not",
            "did not create",
            "chua duoc dap ung",
        ]
        .iter()
        .any(|m| folded.contains(m));

        let claims_success = [
            "da duoc tao va luu thanh cong",
            "da luu thanh cong",
            "da tao va luu",
            "saved successfully",
            "created successfully",
            "validated without errors",
            "ooxml_validate",
            "hoan tat nhiem vu",
            "dat chuan",
        ]
        .iter()
        .any(|m| folded.contains(m));

        // 2. Worker affirmatively claims deliverable creation/validation, yet its own artifact
        // is template-only, empty, or structurally invalid.
        if claims_success && !admits_incomplete {
            for art in artifacts.iter().filter(|a| {
                a.claimed_by_workers.contains(&w.agent_key)
                    && (required_extensions.contains(&a.extension)
                        || matches!(a.extension.as_str(), "docx" | "xlsx" | "pptx"))
            }) {
                if art.is_empty || art.is_template_only || art.ooxml_valid == Some(false) {
                    let detail = art
                        .template_reason
                        .clone()
                        .or_else(|| art.ooxml_errors.first().cloned())
                        .unwrap_or_else(|| "deliverable failed content/OOXML inspection".to_string());
                    claims.push(UnverifiedClaim {
                        agent_key: w.agent_key.clone(),
                        claim: format!(
                            "Worker `{}` claimed deliverable `{}` was created/validated successfully",
                            w.agent_key, art.display_name
                        ),
                        evidence: format!("Disk inspection contradicts claim: {detail}"),
                        severe: true,
                    });
                }
            }
        }

        // 3. Worker summary mentions saving/creating an explicit deliverable filename that is not on disk.
        if !admits_incomplete {
            for claimed_file in extract_claimed_deliverable_filenames(summary) {
                let exists_on_disk = artifacts.iter().any(|a| {
                    a.exists
                        && a.size_bytes > 0
                        && Path::new(&a.display_name)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.eq_ignore_ascii_case(&claimed_file))
                });
                if !exists_on_disk {
                    claims.push(UnverifiedClaim {
                        agent_key: w.agent_key.clone(),
                        claim: format!(
                            "Worker `{}` summary claims file `{claimed_file}` was created/saved",
                            w.agent_key
                        ),
                        evidence: format!("No non-empty `{claimed_file}` exists in workspace"),
                        severe: true,
                    });
                }
            }
        }

        // 4. Worker claims validation passed while deterministic verify_files flagged issues.
        if (folded.contains("validated") || folded.contains("khong co loi"))
            && !admits_incomplete
            && !verify_issue_lines.is_empty()
            && !w.artifacts.is_empty()
            && w.artifacts.iter().any(|a| {
                verify_issue_lines
                    .iter()
                    .any(|vi| vi.contains(a.as_str()))
            })
        {
            claims.push(UnverifiedClaim {
                agent_key: w.agent_key.clone(),
                claim: format!(
                    "Worker `{}` claimed output passed validation without errors",
                    w.agent_key
                ),
                evidence: format!(
                    "Deterministic verification reported: {}",
                    verify_issue_lines.join("; ")
                ),
                severe: false,
            });
        }
    }

    claims
}

fn extract_claimed_deliverable_filenames(summary: &str) -> Vec<String> {
    let mut out = Vec::new();
    let save_cues = [
        "da tao",
        "da luu",
        "da xuat",
        "saved ",
        "created ",
        "generated ",
        "wrote ",
        "exported ",
    ];
    let neg_cues = [
        "khong ",
        "chua ",
        "thieu ",
        "missing",
        "not found",
        "cannot ",
        "could not",
        "failed ",
    ];
    let exts = [".docx", ".xlsx", ".pptx", ".dwg", ".pdf", ".csv"];

    for line in summary.lines() {
        let folded = fold_vietnamese_ascii(line);
        if !save_cues.iter().any(|c| folded.contains(c)) {
            continue;
        }
        if neg_cues.iter().any(|n| folded.contains(n)) {
            continue;
        }
        for raw_tok in line.split_whitespace() {
            let cleaned = raw_tok.trim_matches(|c: char| {
                matches!(
                    c,
                    '`' | '"' | '\'' | '*' | '(' | ')' | '[' | ']' | ',' | ';' | ':' | '.'
                )
            });
            let lower = cleaned.to_ascii_lowercase();
            if exts.iter().any(|e| lower.ends_with(e)) && cleaned.len() > 5 {
                let base = Path::new(cleaned)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(cleaned)
                    .to_string();
                if !base.is_empty()
                    && !base.contains('*')
                    && !out.iter().any(|x: &String| x.eq_ignore_ascii_case(&base))
                {
                    out.push(base);
                }
            }
        }
    }
    out
}

/// Builds the calibrated, rubric-anchored system and user prompts for the Evaluator LLM,
/// injecting extracted requirements, deterministic artifact inspections, actual file excerpts,
/// unverified-claim alerts, and calibrated score bands.
#[allow(clippy::too_many_arguments)]
pub fn build_evaluator_prompts(
    run: &SwarmRun,
    plan: &SwarmPlan,
    active_skills: &[SkillDocument],
    workers: &[SwarmAgentNode],
    evidence: &EvaluationEvidencePacket,
    ecosystem: &str,
    playbooks: &str,
    server_instrs: &[(String, String)],
    user_rules: &[AgentRule],
    used_servers: &[String],
) -> (String, String) {
    build_evaluator_prompts_with_history(
        run,
        plan,
        active_skills,
        workers,
        evidence,
        ecosystem,
        playbooks,
        server_instrs,
        user_rules,
        used_servers,
        &[],
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_evaluator_prompts_with_history(
    run: &SwarmRun,
    plan: &SwarmPlan,
    active_skills: &[SkillDocument],
    workers: &[SwarmAgentNode],
    evidence: &EvaluationEvidencePacket,
    ecosystem: &str,
    playbooks: &str,
    server_instrs: &[(String, String)],
    user_rules: &[AgentRule],
    used_servers: &[String],
    prior_rounds: &[PriorEvalRound],
) -> (String, String) {
    let valid_agent_keys: Vec<&str> = workers.iter().map(|w| w.agent_key.as_str()).collect();
    let valid_keys_display = if valid_agent_keys.is_empty() {
        "none".to_string()
    } else {
        valid_agent_keys.join(", ")
    };
    let example_key = valid_agent_keys.first().copied().unwrap_or("worker-1");

    let mut sys = format!(
        "You are the Swarm Quality Evaluator. Your job is to grade strictly against the user's ORIGINAL request using ONLY verified workspace/file evidence — NEVER trust worker self-claims without corroborating file content.\n\n\
        ## Rubric & Non-Negotiable Rules\n\
        1. **Anchor to Original User Request & Strict Defect Detection**: Check EVERY explicit requirement and deliverable from the user's original prompt (`Extracted Explicit Requirements Checklist`). Inspect EVERY file type (`.docx`, `.xlsx`, `.pptx`, `.pdf`, `.dxf`, `.dwg`, `.svg`, `.md`, `.txt`). Verify for each: (a) file exists on disk, (b) non-empty & valid structure (no broken Markdown headings/unclosed fences/mismatched tables, no corrupt OOXML/formula errors), (c) actual extracted content covers the requirement (NO template skeleton, placeholder shell, repeated 'chưa có dữ liệu công bố', `DD/MM/YYYY`, `<<...>>`, `[TODO]`, literal `\\n` escapes, empty/stub sections, or stale pre-rework content).\n\
        2. **Hard Caps (enforced deterministically in code too)**:\n\
           - Any missing required deliverable (file missing or 0 bytes): `approved: false`, `score <= 50` (all required deliverables missing => `score <= 35`).\n\
           - Template-only / empty-body / placeholder-shell deliverable (including `.md`/`.txt`/`.docx`/`.xlsx`/`.pptx`/`.svg` with placeholder leaks): `approved: false`, `score <= 45`.\n\
           - Any unmet requirement (`requirementChecks` with `met: false`): `approved: false`, `score <= 72` (<= 55 when half or more are unmet).\n\
           - Empty/stub Markdown sections (`md_empty_sections`): `approved: false`, `score <= 68`; broken Markdown structure (`md_structure_issues`): `approved: false`, `score <= 72`.\n\
           - Any failed worker or deterministic verification/OOXML error: `approved: false`, `score <= 50`.\n\
           - Unverified claim (worker claims file saved/validated/complete when disk evidence contradicts it): penalize `-15` per claim and reject if deliverable is missing/broken/template-only.\n\
        3. **Calibrated Score Bands**:\n\
           - `95-100 (exemplary/ship-ready)`: ZERO findings, ALL requirement checks `met: true`, every deliverable verified on disk with zero placeholders/structure defects/empty sections and direct quoted evidence. Stop reworking only at >= 95 with zero findings.\n\
           - `90-94 (exemplary, minor polish remaining)`: Strong work, but still needs concrete `[CHỈNH SỬA]` directives to close remaining polish items and reach 100/100.\n\
           - `75-89 (good)`: All required deliverables exist with substantive content covering core request; concrete minor defects/gaps remain — issue `[CHỈNH SỬA]` / `[CẬP NHẬT]` directives to reach 100/100.\n\
           - `60-74 (partial)`: Main deliverable exists with real content, but material requirement gaps or formatting defects remain (`approved: false`, request rework).\n\
           - `35-59 (poor)`: Missing required deliverable, template-only/placeholder shell, severe defects, or major unverified claims (`approved: false`).\n\
           - `0-34 (failed)`: Execution failed, zero usable deliverables, or output misses the user's goal (`approved: false`).\n\
        4. **Mandatory Evidence Quoting**: Populate `requirementChecks` and `quotedEvidence` with exact file names, byte/word counts, and verbatim snippets from `Deterministic Deliverable & Content Evidence`. High scores without quoted evidence will be penalized.\n\
        5. **Mandatory Actionable Rework Directives whenever `score < 95` OR `!findings.is_empty()` OR any `requirementCheck` has `met: false`**:\n\
           - ALWAYS populate `reworkTargets` with exact per-agent instructions targeting the responsible subagent(s).\n\
           - Prefix every `feedback` with one explicit action label: `[LÀM LẠI]` (missing/empty/corrupt/template-only/failed), `[CẬP NHẬT]` (stale downstream file or missing required topics/requirements), or `[CHỈNH SỬA]` (placeholders, broken structure, literal `\\n`, empty sections, polish to reach 100/100).\n\
           - Name the exact file(s), exact defect(s), and exact acceptance criteria required to reach 100/100.\n\
           - When `Prior Evaluation Rounds` are listed, verify whether EVERY prior defect was genuinely fixed; call out any repeated or unresolved defect explicitly so workers never repeat mistakes.\n\
        6. Valid subagent `agentKey` values in this swarm: [{valid_keys_display}]. ONLY use exact `agentKey` values from this list in `reworkTargets` — NEVER invent new agent keys.\n\n\
        Respond ONLY with valid JSON matching:\n\
        {{\n\
          \"approved\": true/false,\n\
          \"score\": 0-100,\n\
          \"summary\": \"concise evidence-backed evaluation\",\n\
          \"findings\": [\"concrete finding quoting file/content evidence\"],\n\
          \"requirementChecks\": [{{\"requirement\": \"REQ-1 ...\", \"met\": true/false, \"evidence\": \"file.docx (12608B, 850 words): '...quoted excerpt...'\"}}],\n\
          \"quotedEvidence\": [\"file.docx (12608B): '...exact quote from content...'\"],\n\
          \"reworkTargets\": [{{\"agentKey\": \"{example_key}\", \"feedback\": \"[CHỈNH SỬA] file.md: <exact defect> -> Mục tiêu đạt 100/100: <exact criteria>\"}}]\n\
        }}\n\n\
        ## ArtCraft / Craft Ecosystem\n{ecosystem}\n\n\
        ## App Playbooks\n{playbooks}"
    );
    if !server_instrs.is_empty() {
        sys.push_str("\n\n<server_instructions>\n");
        for (srv, instr) in server_instrs {
            sys.push_str(&format!("- `{srv}`: {instr}\n"));
        }
        sys.push_str("</server_instructions>");
    }
    crate::refresh_user_rules_block(&mut sys, user_rules, used_servers);
    crate::refresh_active_skills_block(&mut sys, active_skills);

    let selected_skill_names: Vec<&str> = active_skills.iter().map(|s| s.id.as_str()).collect();
    let req_lines: Vec<String> = evidence
        .requirements
        .iter()
        .map(|r| format!("- [{}] {}", r.id, r.description))
        .collect();

    let mut artifact_blocks: Vec<String> = Vec::new();
    for a in &evidence.artifacts {
        let mut block = format!(
            "- File: `{}` | exists={} | size={}B | ext=.{} | text_chars={} | substantive_words={} | lines={} (headings={}, body={}, placeholder_body={})",
            a.display_name,
            a.exists,
            a.size_bytes,
            a.extension,
            a.text_char_count,
            a.substantive_word_count,
            a.total_lines,
            a.heading_lines,
            a.body_lines,
            a.placeholder_body_lines,
        );
        if let Some(valid) = a.ooxml_valid {
            block.push_str(&format!(" | ooxml_valid={valid}"));
        }
        if !a.ooxml_errors.is_empty() {
            block.push_str(&format!("\n  ooxml_errors: {}", a.ooxml_errors.join("; ")));
        }
        if a.is_template_only || a.is_empty {
            block.push_str(&format!(
                "\n  TEMPLATE/EMPTY WARNING: {}",
                a.template_reason.as_deref().unwrap_or("template-only or empty")
            ));
        }
        if !a.placeholder_hits.is_empty() {
            block.push_str(&format!(
                "\n  placeholder_hits: {}",
                a.placeholder_hits.join(", ")
            ));
        }
        if a.literal_escaped_newline_count > 0 {
            block.push_str(&format!(
                "\n  literal_escaped_newlines: {} occurrences of literal `\\n`",
                a.literal_escaped_newline_count
            ));
        }
        if matches!(a.extension.as_str(), "docx" | "docm")
            && (a.docx_body_paragraphs.is_some() || a.docx_body_tables.is_some() || a.docx_body_chars.is_some())
        {
            block.push_str(&format!(
                "\n  docx_stats: bodyParagraphs={:?} | bodyTables={:?} | bodyChars={:?}",
                a.docx_body_paragraphs, a.docx_body_tables, a.docx_body_chars
            ));
        }
        if !a.docx_table_cell_issues.is_empty() {
            block.push_str(&format!(
                "\n  docx_table_cell_issues: {}",
                a.docx_table_cell_issues.join("; ")
            ));
        }
        if matches!(a.extension.as_str(), "xlsx" | "xlsm") && a.xlsx_total_sheets > 0 {
            block.push_str(&format!(
                "\n  xlsx_audit: sheets={} (empty={}) | errors={} | populated_cells={:?} | formulas={} (dynamic={}, uncached={}) | numbers_as_text={}",
                a.xlsx_total_sheets,
                a.xlsx_empty_sheets,
                a.xlsx_audit_errors,
                a.xlsx_populated_cells,
                a.xlsx_total_formulas,
                a.xlsx_dynamic_formulas,
                a.xlsx_uncached_formulas,
                a.xlsx_numbers_as_text
            ));
            if !a.xlsx_audit_issues.is_empty() {
                block.push_str(&format!(
                    "\n  xlsx_audit_issues: {}",
                    a.xlsx_audit_issues.join("; ")
                ));
            }
        }
        if matches!(a.extension.as_str(), "pptx" | "pptm") && a.pptx_slide_count.is_some() {
            block.push_str(&format!(
                "\n  pptx_inventory: slides={} | empty_slides={} | overflow_risks={} | manual_bullets={} | bullet_only={} | rendered_pngs={}",
                a.pptx_slide_count.unwrap_or(0),
                a.pptx_empty_slides,
                a.pptx_overflow_risks,
                a.pptx_manual_bullets,
                a.pptx_bullet_only_deck,
                a.pptx_rendered_png_count
            ));
            if !a.pptx_qa_issues.is_empty() {
                block.push_str(&format!(
                    "\n  pptx_qa_issues: {}",
                    a.pptx_qa_issues.join("; ")
                ));
            }
        }
        if a.extension == "pdf" {
            block.push_str(&format!(
                "\n  pdf_stats: valid={:?} | pages={:?}",
                a.pdf_valid, a.pdf_page_count
            ));
        } else if a.extension == "dxf" {
            block.push_str(&format!(
                "\n  dxf_stats: valid={:?} | layers={:?} | entities={:?}",
                a.dxf_valid, a.dxf_layer_count, a.dxf_entity_count
            ));
        } else if a.extension == "dwg" {
            block.push_str(&format!(
                "\n  dwg_stats: valid={:?} | version={:?}",
                a.dwg_valid, a.dwg_version
            ));
        } else if a.extension == "svg" {
            block.push_str(&format!(
                "\n  svg_stats: valid={:?} | elements={:?} | has_viewbox={}",
                a.svg_valid, a.svg_element_count, a.svg_has_viewbox
            ));
        }
        if matches!(a.extension.as_str(), "md" | "txt") {
            if !a.md_empty_sections.is_empty() {
                block.push_str(&format!(
                    "\n  md_empty_sections: {}",
                    a.md_empty_sections.join(", ")
                ));
            }
            if !a.md_structure_issues.is_empty() {
                block.push_str(&format!(
                    "\n  md_structure_issues: {}",
                    a.md_structure_issues.join("; ")
                ));
            }
        }
        if !a.topic_matches.is_empty() {
            let cov: Vec<String> = a
                .topic_matches
                .iter()
                .map(|(t, ok)| format!("{t}={}", if *ok { "FOUND" } else { "MISSING" }))
                .collect();
            block.push_str(&format!("\n  topic_coverage: {}", cov.join(", ")));
        }
        if !a.content_excerpt.is_empty() {
            block.push_str(&format!(
                "\n  <<<EXTRACTED CONTENT EXCERPT>>>\n  {}\n  <<<END EXCERPT>>>",
                a.content_excerpt.replace('\n', "\n  ")
            ));
        }
        artifact_blocks.push(block);
    }

    let mut pre_audit_alerts: Vec<String> = Vec::new();
    for m in &evidence.missing_deliverables {
        pre_audit_alerts.push(format!("[MISSING DELIVERABLE] {m}"));
    }
    for t in &evidence.template_only_deliverables {
        pre_audit_alerts.push(format!("[TEMPLATE-ONLY/EMPTY DELIVERABLE] {t}"));
    }
    for s in &evidence.stale_downstream_deliverables {
        pre_audit_alerts.push(format!("[STALE DOWNSTREAM DELIVERABLE] {s}"));
    }
    for p in &evidence.raw_markdown_pptx_issues {
        pre_audit_alerts.push(format!("[PPTX MARKDOWN FORMATTING] {p}"));
    }
    for c in &evidence.unverified_claims {
        pre_audit_alerts.push(format!(
            "[UNVERIFIED CLAIM by `{}`] {} — Evidence: {}",
            c.agent_key, c.claim, c.evidence
        ));
    }
    if evidence.topic_coverage_total > 0 && !evidence.missing_topics.is_empty() {
        pre_audit_alerts.push(format!(
            "[TOPIC COVERAGE] {}/{} explicit prompt topics covered in deliverable text; missing: {}",
            evidence.topic_coverage_met,
            evidence.topic_coverage_total,
            evidence.missing_topics.join(", ")
        ));
    }
    if let Some(cap) = evidence.deterministic_score_cap {
        pre_audit_alerts.push(format!(
            "[HARD CAP CEILING] Deterministic evidence caps maximum score at {cap}/100 (approved=false)."
        ));
    }

    let worker_report: Vec<Value> = workers
        .iter()
        .map(|w| {
            let capped_summary = w
                .output_summary
                .as_deref()
                .map(|s| context::truncate_for_prompt(s, 1200));
            json!({
                "agentKey": w.agent_key,
                "name": w.name,
                "status": w.status.as_str(),
                "attempt": w.attempt,
                "outputSummary": capped_summary,
                "artifacts": w.artifacts,
                "error": w.error,
            })
        })
        .collect();
    let worker_report_json =
        serde_json::to_string_pretty(&worker_report).unwrap_or_else(|_| "[]".to_string());

    let prior_rounds_block = if prior_rounds.is_empty() {
        "None (initial evaluation round)".to_string()
    } else {
        prior_rounds
            .iter()
            .map(|pr| {
                let findings_str = if pr.findings.is_empty() {
                    "none".to_string()
                } else {
                    pr.findings
                        .iter()
                        .take(8)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(" | ")
                };
                let caps_str = if pr.applied_caps.is_empty() {
                    "none".to_string()
                } else {
                    pr.applied_caps.join(", ")
                };
                format!(
                    "- Round {}: score={}/100, approved={}, caps=[{}], findings=[{}]",
                    pr.round, pr.score, pr.approved, caps_str, findings_str
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let user_msg = format!(
        "Original User Request:\n{}\n\nPlan Goal: {}\nRework Round: {}/{}\nActive Skill IDs: {}\n\n\
        Prior Evaluation Rounds (verify fixes — do not let workers repeat defects):\n{}\n\n\
        Extracted Explicit Requirements Checklist:\n{}\n\n\
        Deterministic Pre-Audit Warnings:\n{}\n\n\
        Deterministic File Verification Issues:\n{}\n\n\
        Deterministic Deliverable & Content Evidence:\n{}\n\n\
        Worker Outputs (UNTRUSTED self-reports — verify against file evidence above):\n{}",
        run.user_prompt,
        plan.goal,
        run.rework_round,
        run.max_rework_rounds,
        if selected_skill_names.is_empty() {
            "None".to_string()
        } else {
            selected_skill_names.join(", ")
        },
        prior_rounds_block,
        if req_lines.is_empty() {
            "- [REQ-1] Fulfill the user's original prompt accurately and completely.".to_string()
        } else {
            req_lines.join("\n")
        },
        if pre_audit_alerts.is_empty() {
            "None".to_string()
        } else {
            pre_audit_alerts.join("\n")
        },
        if evidence.verify_issue_lines.is_empty() {
            "None".to_string()
        } else {
            evidence.verify_issue_lines.join("\n")
        },
        if artifact_blocks.is_empty() {
            "None (no deliverable files found in workspace)".to_string()
        } else {
            artifact_blocks.join("\n\n")
        },
        worker_report_json,
    );

    (sys, user_msg)
}

/// Strictly parses an Evaluator LLM response into `EvaluationOutcome`.
/// Returns `None` if no valid JSON object is present or required fields (`approved`, `score`, `summary`)
/// are missing or invalid. Never synthesizes a default/fallback passing score.
pub fn parse_evaluation_response(raw_content: &str) -> Option<EvaluationOutcome> {
    let json_str = extract_json_object(raw_content)?;
    let val: Value = serde_json::from_str(json_str).ok()?;
    let obj = val.as_object()?;
    if !obj.get("approved").is_some_and(|v| v.is_boolean()) {
        return None;
    }
    if !obj.get("score").is_some_and(|v| v.is_i64() || v.is_u64()) {
        return None;
    }
    if !obj.get("summary").is_some_and(|v| v.is_string()) {
        return None;
    }
    let mut outcome: EvaluationOutcome = serde_json::from_value(val).ok()?;
    outcome.score = outcome.score.clamp(0, 100);
    outcome.status = EvaluationStatus::Evaluated;
    Some(outcome)
}

/// Builds a fail-closed outcome when the Evaluator LLM response fails to parse.
/// Never defaults to a passing or high score (e.g., 85 or 92): marks evaluation as failed/unknown.
pub fn build_parse_failure_outcome(
    evidence: &EvaluationEvidencePacket,
    workers: &[SwarmAgentNode],
) -> EvaluationOutcome {
    let mut findings = vec![
        "Evaluator LLM output could not be parsed as valid EvaluationOutcome JSON; treated as failed/unknown (no fallback high score applied)."
            .to_string(),
    ];
    findings.extend(evidence.missing_deliverables.iter().cloned());
    findings.extend(
        evidence
            .template_only_deliverables
            .iter()
            .map(|t| format!("Template-only/empty deliverable: {t}")),
    );
    findings.extend(evidence.stale_downstream_deliverables.iter().cloned());
    findings.extend(evidence.verify_issue_lines.iter().cloned());
    for fw in &evidence.failed_workers {
        findings.push(format!("Worker failed: {fw}"));
    }

    let rework_targets = if !evidence.missing_deliverables.is_empty()
        || !evidence.template_only_deliverables.is_empty()
        || !evidence.stale_downstream_deliverables.is_empty()
        || !evidence.verify_issue_lines.is_empty()
        || !evidence.failed_workers.is_empty()
    {
        build_deterministic_rework_targets(evidence, workers)
    } else {
        Vec::new()
    };

    EvaluationOutcome {
        approved: false,
        score: 0,
        summary: "Đánh giá không thành công: phản hồi từ Evaluator LLM không phải JSON hợp lệ (không áp dụng điểm mặc định — coi là chưa đạt/không xác định)."
            .to_string(),
        findings,
        rework_targets,
        requirement_checks: build_deterministic_requirement_checks(evidence),
        quoted_evidence: build_deterministic_evidence_quotes(evidence),
        applied_caps: vec![
            "parse_failed: evaluator response invalid JSON -> treated as fail/unknown (score unknown, approved=false)"
                .to_string(),
        ],
        score_band: Some(ScoreBand::Failed),
        status: EvaluationStatus::ParseFailed,
    }
}

/// Enforces hard caps, unverified-claim penalties, template-only rejections, evidence quoting
/// discipline, and calibrated score bands deterministically on top of the Judge LLM's output.
pub fn enforce_rubric_and_caps(
    mut outcome: EvaluationOutcome,
    evidence: &EvaluationEvidencePacket,
    workers: &[SwarmAgentNode],
) -> EvaluationOutcome {
    outcome.score = outcome.score.clamp(0, 100);
    outcome.status = EvaluationStatus::Evaluated;

    let mut effective_score = outcome.score;
    let mut effective_approved = outcome.approved;
    let mut caps: Vec<String> = outcome.applied_caps.clone();

    let push_finding = |findings: &mut Vec<String>, msg: String| {
        if !findings.contains(&msg) {
            findings.push(msg);
        }
    };

    // 1. Failed / all-skipped workers hard cap
    if evidence.all_workers_failed_or_skipped {
        effective_score = effective_score.min(25);
        effective_approved = false;
        caps.push("all_workers_failed_or_skipped: capped score <= 25".to_string());
        for fw in &evidence.failed_workers {
            push_finding(&mut outcome.findings, format!("Worker failed: {fw}"));
        }
    } else if !evidence.failed_workers.is_empty() {
        effective_score = effective_score.min(50);
        effective_approved = false;
        caps.push("worker_failed: capped score <= 50".to_string());
        for fw in &evidence.failed_workers {
            push_finding(&mut outcome.findings, format!("Worker failed: {fw}"));
        }
    }

    // 2. Missing required deliverables hard cap (<= 50, or <= 35 when ALL deliverables missing)
    if !evidence.missing_deliverables.is_empty() {
        let total_file_reqs = evidence
            .requirements
            .iter()
            .filter(|r| {
                matches!(
                    r.kind,
                    RequirementKind::DeliverableExtension { .. }
                        | RequirementKind::ExpectedFile { .. }
                )
            })
            .count();
        let cap = if total_file_reqs > 0 && evidence.missing_deliverables.len() >= total_file_reqs {
            35
        } else {
            50
        };
        effective_score = effective_score.min(cap);
        effective_approved = false;
        caps.push(format!("missing_deliverable: capped score <= {cap}"));
        for m in &evidence.missing_deliverables {
            push_finding(&mut outcome.findings, m.clone());
        }
    }

    // 3. Template-only / empty-body deliverable hard cap (<= 45, or <= 35 if completely empty)
    if !evidence.template_only_deliverables.is_empty() {
        let any_empty = evidence.artifacts.iter().any(|a| a.exists && a.is_empty);
        let cap = if any_empty { 35 } else { 45 };
        effective_score = effective_score.min(cap);
        effective_approved = false;
        caps.push(format!("template_only_deliverable: capped score <= {cap}"));
        for t in &evidence.template_only_deliverables {
            push_finding(
                &mut outcome.findings,
                format!("Template-only/empty deliverable detected: {t}"),
            );
        }
    }

    // 4. Deterministic file verification / OOXML structural errors hard cap (<= 50)
    let ooxml_error_lines: Vec<String> = evidence
        .artifacts
        .iter()
        .filter(|a| a.ooxml_valid == Some(false))
        .map(|a| {
            format!(
                "`{}` failed OOXML validation: {}",
                a.display_name,
                a.ooxml_errors.join("; ")
            )
        })
        .collect();
    if !evidence.verify_issue_lines.is_empty() || !ooxml_error_lines.is_empty() {
        effective_score = effective_score.min(50);
        effective_approved = false;
        caps.push("verification_error: capped score <= 50".to_string());
        for issue in evidence
            .verify_issue_lines
            .iter()
            .chain(ooxml_error_lines.iter())
        {
            push_finding(&mut outcome.findings, issue.clone());
        }
    }

    // 4b. Stale downstream deliverable after upstream rework hard cap (<= 55)
    if !evidence.stale_downstream_deliverables.is_empty() {
        effective_score = effective_score.min(55);
        effective_approved = false;
        caps.push("stale_downstream_deliverable: capped score <= 55".to_string());
        for stale in &evidence.stale_downstream_deliverables {
            push_finding(&mut outcome.findings, stale.clone());
        }
    }

    // 4c. Raw Markdown bullet formatting in PPTX slides (-10 penalty)
    if !evidence.raw_markdown_pptx_issues.is_empty() {
        effective_score = (effective_score - 10).max(0);
        caps.push("pptx_raw_markdown_bullets: -10 penalty".to_string());
        for issue in &evidence.raw_markdown_pptx_issues {
            push_finding(&mut outcome.findings, issue.clone());
        }
    }

    // 4d. Extracted-text volume & format-audit caps (`.docx`, `.xlsx`, `.pptx`)
    let required_exts: BTreeSet<String> = evidence
        .requirements
        .iter()
        .filter_map(|r| match &r.kind {
            RequirementKind::DeliverableExtension { extension } => Some(extension.clone()),
            RequirementKind::ExpectedFile { extension, .. } if !extension.is_empty() => {
                Some(extension.clone())
            }
            _ => None,
        })
        .collect();
    for art in &evidence.artifacts {
        if !art.exists {
            continue;
        }
        if !art.docx_table_cell_issues.is_empty() {
            effective_score = effective_score.min(50);
            effective_approved = false;
            caps.push("docx_table_cell_leak: capped score <= 50".to_string());
            for issue in &art.docx_table_cell_issues {
                push_finding(&mut outcome.findings, issue.clone());
            }
        }
        if !art.placeholder_hits.is_empty()
            && matches!(
                art.extension.as_str(),
                "docx" | "docm" | "xlsx" | "xlsm" | "pptx" | "pptm" | "svg" | "md" | "txt"
            )
        {
            effective_score = effective_score.min(45);
            effective_approved = false;
            caps.push("placeholder_leak: capped score <= 45".to_string());
            push_finding(
                &mut outcome.findings,
                format!(
                    "`{}` contains unresolved placeholder leak(s): {}",
                    art.display_name,
                    art.placeholder_hits.join(", ")
                ),
            );
        }
        if matches!(art.extension.as_str(), "md" | "txt") {
            if !art.md_empty_sections.is_empty() {
                effective_score = effective_score.min(68);
                effective_approved = false;
                caps.push("md_empty_sections: capped score <= 68".to_string());
                push_finding(
                    &mut outcome.findings,
                    format!(
                        "`{}` contains empty/stub section(s): {}",
                        art.display_name,
                        art.md_empty_sections.join(", ")
                    ),
                );
            }
            if !art.md_structure_issues.is_empty() {
                effective_score = effective_score.min(72);
                effective_approved = false;
                caps.push("md_structure_issues: capped score <= 72".to_string());
                for issue in &art.md_structure_issues {
                    push_finding(
                        &mut outcome.findings,
                        format!("`{}` Markdown structure defect: {issue}", art.display_name),
                    );
                }
            }
        }
        if (art.extension == "pdf" && (art.pdf_valid == Some(false) || art.pdf_page_count == Some(0)))
            || (art.extension == "dxf" && art.dxf_valid == Some(false))
            || (art.extension == "dwg" && art.dwg_valid == Some(false))
            || (art.extension == "svg"
                && (art.svg_valid == Some(false) || art.svg_element_count == Some(0)))
        {
            effective_score = effective_score.min(35);
            effective_approved = false;
            caps.push("invalid_or_empty_media_artifact: capped score <= 35".to_string());
            push_finding(
                &mut outcome.findings,
                format!(
                    "`{}` failed deterministic 0-token validation: {}",
                    art.display_name,
                    art.template_reason
                        .as_deref()
                        .unwrap_or("empty or malformed file")
                ),
            );
        }
        let is_primary_office = (required_exts.contains(&art.extension) || required_exts.is_empty())
            && matches!(
                art.extension.as_str(),
                "docx" | "docm" | "xlsx" | "xlsm" | "pptx" | "pptm"
            );
        if is_primary_office && art.substantive_word_count == 0 {
            effective_score = effective_score.min(35);
            effective_approved = false;
            caps.push("zero_extracted_text_evidence: capped score <= 35".to_string());
            push_finding(
                &mut outcome.findings,
                format!(
                    "`{}` contains 0 substantive extracted words on disk.",
                    art.display_name
                ),
            );
        } else if is_primary_office
            && matches!(art.extension.as_str(), "docx" | "docm" | "pptx" | "pptm")
            && art.substantive_word_count < 18
            && (evidence.topic_coverage_total >= 1 || evidence.requirements.len() >= 2)
        {
            effective_score = effective_score.min(55);
            effective_approved = false;
            caps.push("thin_extracted_text_evidence: capped score <= 55".to_string());
            push_finding(
                &mut outcome.findings,
                format!(
                    "`{}` is severely under-developed ({} substantive words extracted).",
                    art.display_name, art.substantive_word_count
                ),
            );
        } else if is_primary_office
            && matches!(art.extension.as_str(), "docx" | "docm")
            && art.substantive_word_count < 40
            && evidence.topic_coverage_total >= 3
        {
            effective_score = effective_score.min(68);
            effective_approved = false;
            caps.push("insufficient_report_depth: capped score <= 68".to_string());
            push_finding(
                &mut outcome.findings,
                format!(
                    "`{}` has insufficient analytical depth ({} substantive words across {} requested topics).",
                    art.display_name, art.substantive_word_count, evidence.topic_coverage_total
                ),
            );
        }

        if matches!(art.extension.as_str(), "xlsx" | "xlsm") {
            if art.xlsx_audit_errors > 0 {
                effective_score = effective_score.min(45);
                effective_approved = false;
                caps.push("xlsx_formula_or_cell_errors: capped score <= 45".to_string());
                push_finding(
                    &mut outcome.findings,
                    format!(
                        "`{}` failed `doc__xlsx_audit` with {} formula/cell error(s) ({})",
                        art.display_name,
                        art.xlsx_audit_errors,
                        art.xlsx_audit_issues.join(", ")
                    ),
                );
            }
            if art.xlsx_total_sheets > 0
                && art.xlsx_empty_sheets > 0
                && art.xlsx_empty_sheets < art.xlsx_total_sheets
            {
                effective_score = (effective_score - 8).clamp(0, 78);
                caps.push("xlsx_empty_worksheets: -8 penalty, capped <= 78".to_string());
                push_finding(
                    &mut outcome.findings,
                    format!(
                        "`{}` has {}/{} empty worksheet(s)",
                        art.display_name, art.xlsx_empty_sheets, art.xlsx_total_sheets
                    ),
                );
            }
            if art.xlsx_numbers_as_text >= 3 {
                effective_score = (effective_score - 8).clamp(0, 80);
                caps.push("xlsx_numbers_stored_as_text: -8 penalty, capped <= 80".to_string());
                push_finding(
                    &mut outcome.findings,
                    format!(
                        "`{}` stores {} numeric values as text strings",
                        art.display_name, art.xlsx_numbers_as_text
                    ),
                );
            }
        }

        if matches!(art.extension.as_str(), "pptx" | "pptm") {
            if art.pptx_empty_slides > 0 {
                effective_score = effective_score.min(58);
                effective_approved = false;
                caps.push("pptx_empty_slides: capped score <= 58".to_string());
                push_finding(
                    &mut outcome.findings,
                    format!(
                        "`{}` contains {} empty slide(s) with no readable text",
                        art.display_name, art.pptx_empty_slides
                    ),
                );
            }
            if art.pptx_overflow_risks > 0
                || art.pptx_manual_bullets >= 3
                || (art.pptx_bullet_only_deck && art.pptx_slide_count.unwrap_or(0) >= 4)
            {
                effective_score = effective_score.min(72);
                effective_approved = false;
                caps.push("pptx_qa_layout_defects: capped score <= 72".to_string());
                push_finding(
                    &mut outcome.findings,
                    format!(
                        "`{}` flagged `doc__pptx_inventory` layout/QA defects (overflow_risks={}, manual_bullets={}, bullet_only={})",
                        art.display_name,
                        art.pptx_overflow_risks,
                        art.pptx_manual_bullets,
                        art.pptx_bullet_only_deck
                    ),
                );
            }
        }
    }

    // 5. Substantive content coverage cap against explicit user prompt topics
    if evidence.topic_coverage_total >= 2 && !evidence.artifacts.is_empty() {
        if evidence.topic_coverage_met == 0 {
            effective_score = effective_score.min(45);
            effective_approved = false;
            caps.push("zero_requirement_coverage: capped score <= 45".to_string());
            push_finding(
                &mut outcome.findings,
                format!(
                    "Deliverable substantive content covers 0/{} explicit user prompt requirements ({}).",
                    evidence.topic_coverage_total,
                    evidence.missing_topics.join(", ")
                ),
            );
        } else if evidence.topic_coverage_met * 2 < evidence.topic_coverage_total {
            effective_score = effective_score.min(60);
            effective_approved = false;
            caps.push("partial_requirement_coverage: capped score <= 60".to_string());
            push_finding(
                &mut outcome.findings,
                format!(
                    "Deliverable covers only {}/{} explicit user prompt requirements; missing: {}.",
                    evidence.topic_coverage_met,
                    evidence.topic_coverage_total,
                    evidence.missing_topics.join(", ")
                ),
            );
        }
    }

    // 6. Literal `\n` formatting corruption in non-template deliverables (`.docx`, `.pptx`, `.md`, `.txt`)
    let corrupted_newline_docs: Vec<String> = evidence
        .artifacts
        .iter()
        .filter(|a| {
            a.exists
                && !a.is_template_only
                && matches!(a.extension.as_str(), "docx" | "pptx" | "md" | "txt")
                && a.literal_escaped_newline_count >= 2
        })
        .map(|a| {
            format!(
                "`{}` contains {} literal `\\n` escape sequences in document text",
                a.display_name, a.literal_escaped_newline_count
            )
        })
        .collect();
    if !corrupted_newline_docs.is_empty() {
        effective_score = (effective_score - 15).clamp(0, 70);
        effective_approved = false;
        caps.push("literal_newline_corruption: -15 penalty, capped <= 70".to_string());
        for d in corrupted_newline_docs {
            push_finding(&mut outcome.findings, d);
        }
    }

    // 7. Unverified claims penalty (-15 per claim, up to -35; severe claims force rejection)
    if !evidence.unverified_claims.is_empty() {
        let penalty = ((evidence.unverified_claims.len() as i64) * 15).min(35);
        effective_score = (effective_score - penalty).max(0);
        let any_severe = evidence.unverified_claims.iter().any(|c| c.severe);
        if any_severe {
            effective_approved = false;
        }
        caps.push(format!(
            "unverified_claim: -{penalty} penalty ({} claim(s))",
            evidence.unverified_claims.len()
        ));
        for claim in &evidence.unverified_claims {
            push_finding(
                &mut outcome.findings,
                format!(
                    "Unverified claim by `{}`: {} ({})",
                    claim.agent_key, claim.claim, claim.evidence
                ),
            );
        }
    }

    // 8. Require quoted concrete evidence for high scores (>= 80) when deliverable artifacts exist.
    let judge_quoted_evidence = has_quoted_evidence(&outcome, evidence);
    if !evidence.artifacts.is_empty() && effective_score >= 80 && !judge_quoted_evidence {
        effective_score = (effective_score - 15).min(75);
        caps.push("missing_quoted_evidence: capped score <= 75".to_string());
        push_finding(
            &mut outcome.findings,
            "Evaluator did not quote concrete file/content evidence from workspace artifacts; score capped at 75."
                .to_string(),
        );
    }

    // 8b. Unmet requirement checks hard cap & rejection.
    let had_pre_unmet = {
        let unmet_checks: Vec<&RequirementCheck> = outcome
            .requirement_checks
            .iter()
            .filter(|rc| !rc.met)
            .collect();
        if !unmet_checks.is_empty() {
            let total_checks = outcome.requirement_checks.len();
            let cap = if unmet_checks.len() * 2 >= total_checks {
                55
            } else {
                72
            };
            effective_score = effective_score.min(cap);
            effective_approved = false;
            caps.push(format!(
                "unmet_requirement_checks: {}/{} unmet -> capped score <= {cap}",
                unmet_checks.len(),
                total_checks
            ));
            for rc in &unmet_checks {
                let ev_note = if rc.evidence.trim().is_empty() {
                    "missing corroborating evidence".to_string()
                } else {
                    rc.evidence.clone()
                };
                push_finding(
                    &mut outcome.findings,
                    format!("Unmet requirement `{}`: {ev_note}", rc.requirement),
                );
            }
            true
        } else {
            false
        }
    };

    // 9. Calibrated score band consistency: never approve a score below 65.
    if effective_score < 65 {
        effective_approved = false;
    }

    // 10. If deterministic caps forced rejection, update summary if judge originally praised it.
    if !effective_approved && outcome.approved && !caps.is_empty() {
        outcome.summary = format!(
            "Không đạt chuẩn nghiệm thu sau kiểm chứng bằng chứng (điểm điều chỉnh {}/100 từ {}/100): {}.",
            effective_score,
            outcome.score,
            caps.join("; ")
        );
    }

    // Always enrich requirement_checks and quoted_evidence with deterministic evidence if judge omitted them.
    if outcome.requirement_checks.is_empty() {
        outcome.requirement_checks = build_deterministic_requirement_checks(evidence);
    }
    if outcome.quoted_evidence.is_empty() {
        outcome.quoted_evidence = build_deterministic_evidence_quotes(evidence);
    }

    // Re-check unmet requirements if deterministic checks were just populated.
    let post_unmet = outcome
        .requirement_checks
        .iter()
        .filter(|rc| !rc.met)
        .count();
    if post_unmet > 0 && !had_pre_unmet {
        let cap = if post_unmet * 2 >= outcome.requirement_checks.len() {
            55
        } else {
            72
        };
        effective_score = effective_score.min(cap);
        effective_approved = false;
        caps.push(format!(
            "unmet_requirement_checks: {}/{} unmet -> capped score <= {cap}",
            post_unmet,
            outcome.requirement_checks.len()
        ));
    }

    // Whenever score < 95 OR findings exist OR any requirement is unmet OR rejected,
    // ALWAYS produce concrete per-agent rework directives if the LLM omitted them.
    let has_unmet_req = outcome.requirement_checks.iter().any(|rc| !rc.met);
    let needs_directives =
        !effective_approved || effective_score < 95 || !outcome.findings.is_empty() || has_unmet_req;
    if needs_directives && outcome.rework_targets.is_empty() {
        outcome.rework_targets = build_deterministic_rework_targets_for_outcome(
            evidence,
            workers,
            effective_score,
            &outcome.findings,
            &outcome.requirement_checks,
        );
    }

    outcome.score = effective_score;
    outcome.approved = effective_approved;
    outcome.applied_caps = caps;
    outcome.score_band = Some(ScoreBand::from_score(effective_score, false));
    outcome
}

fn has_quoted_evidence(outcome: &EvaluationOutcome, evidence: &EvaluationEvidencePacket) -> bool {
    let combined_extracted: String = evidence
        .artifacts
        .iter()
        .filter(|a| a.exists && !a.content_excerpt.trim().is_empty())
        .map(|a| a.content_excerpt.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let has_verifiable_text = evidence
        .artifacts
        .iter()
        .any(|a| a.exists && a.substantive_word_count >= 12 && !a.content_excerpt.trim().is_empty());

    let candidate_quotes: Vec<&str> = outcome
        .quoted_evidence
        .iter()
        .map(String::as_str)
        .chain(outcome.requirement_checks.iter().map(|rc| rc.evidence.as_str()))
        .filter(|q| q.trim().len() >= 12)
        .collect();

    if has_verifiable_text {
        // When extracted artifact text exists, at least one quoted evidence string must
        // corroborate against the actual extracted artifact text (never pass uncorroborated/invented quotes).
        return candidate_quotes
            .iter()
            .any(|q| quote_corroborates_extracted_text(q, &combined_extracted));
    }

    if !candidate_quotes.is_empty() {
        return true;
    }

    // Fallback for binary-only deliverables without extractable text (e.g. `.dwg`, `.png`):
    // check if findings or summary explicitly cite an inspected artifact filename.
    let combined = format!(
        "{}\n{}",
        outcome.summary,
        outcome.findings.join("\n")
    )
    .to_ascii_lowercase();
    evidence.artifacts.iter().any(|a| {
        let base = Path::new(&a.display_name)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&a.display_name)
            .to_ascii_lowercase();
        !base.is_empty() && combined.contains(&base)
    })
}

fn quote_corroborates_extracted_text(quote_entry: &str, extracted_text: &str) -> bool {
    let folded_corpus = normalize_ws(&fold_vietnamese_ascii(extracted_text));
    if folded_corpus.is_empty() {
        return false;
    }

    // Prefer inner quoted span `'...'` or `"..."` if present, otherwise text after `:`
    let payload = extract_inner_quote_span(quote_entry).unwrap_or_else(|| {
        quote_entry
            .split_once(':')
            .map(|(_, rhs)| rhs.trim())
            .unwrap_or(quote_entry.trim())
    });
    let folded_payload = normalize_ws(&fold_vietnamese_ascii(payload));
    if folded_payload.len() >= 12 && folded_corpus.contains(&folded_payload) {
        return true;
    }

    let tokens: Vec<&str> = folded_payload
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| t.len() >= 3 && !matches!(*t, "docx" | "xlsx" | "pptx" | "file" | "words" | "bytes"))
        .collect();
    if tokens.len() < 2 {
        return false;
    }
    let matched = tokens
        .iter()
        .filter(|tok| folded_corpus.contains(**tok))
        .count();
    matched >= 2 && matched * 2 >= tokens.len()
}

fn extract_inner_quote_span(s: &str) -> Option<&str> {
    for quote_ch in ['\'', '"', '“'] {
        let close_ch = if quote_ch == '“' { '”' } else { quote_ch };
        if let Some(start) = s.find(quote_ch) {
            let rest = &s[start + quote_ch.len_utf8()..];
            if let Some(end) = rest.rfind(close_ch) {
                let inner = rest[..end].trim();
                if inner.len() >= 10 {
                    return Some(inner);
                }
            }
        }
    }
    None
}

fn normalize_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn build_deterministic_requirement_checks(
    evidence: &EvaluationEvidencePacket,
) -> Vec<RequirementCheck> {
    let mut checks = Vec::new();
    for req in &evidence.requirements {
        match &req.kind {
            RequirementKind::DeliverableExtension { extension } => {
                let matching: Vec<&ArtifactInspection> = evidence
                    .artifacts
                    .iter()
                    .filter(|a| a.exists && a.size_bytes > 0 && a.extension == *extension)
                    .collect();
                if let Some(best) = matching.first() {
                    let met = !best.is_empty
                        && !best.is_template_only
                        && best.ooxml_valid != Some(false);
                    let ev = if let Some(ref reason) = best.template_reason {
                        format!(
                            "`{}` ({}B, {} substantive words) — {}",
                            best.display_name, best.size_bytes, best.substantive_word_count, reason
                        )
                    } else {
                        format!(
                            "`{}` ({}B, {} chars, {} substantive words, ooxml_valid={:?})",
                            best.display_name,
                            best.size_bytes,
                            best.text_char_count,
                            best.substantive_word_count,
                            best.ooxml_valid
                        )
                    };
                    checks.push(RequirementCheck {
                        requirement: format!("[{}] {}", req.id, req.description),
                        met,
                        evidence: ev,
                    });
                } else {
                    checks.push(RequirementCheck {
                        requirement: format!("[{}] {}", req.id, req.description),
                        met: false,
                        evidence: format!("No non-empty `.{extension}` file found in workspace."),
                    });
                }
            }
            RequirementKind::ExpectedFile {
                filename,
                extension,
                from_user_prompt,
            } => {
                let expected_base = Path::new(filename)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(filename)
                    .to_ascii_lowercase();
                let found = evidence.artifacts.iter().find(|a| {
                    a.exists
                        && a.size_bytes > 0
                        && (Path::new(&a.display_name)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.eq_ignore_ascii_case(&expected_base))
                            || (!*from_user_prompt
                                && !extension.is_empty()
                                && a.extension == *extension))
                });
                match found {
                    Some(a) => checks.push(RequirementCheck {
                        requirement: format!("[{}] {}", req.id, req.description),
                        met: !a.is_empty && !a.is_template_only && a.ooxml_valid != Some(false),
                        evidence: format!(
                            "`{}` ({}B, {} substantive words{})",
                            a.display_name,
                            a.size_bytes,
                            a.substantive_word_count,
                            a.template_reason
                                .as_deref()
                                .map(|r| format!("; {r}"))
                                .unwrap_or_default()
                        ),
                    }),
                    None => checks.push(RequirementCheck {
                        requirement: format!("[{}] {}", req.id, req.description),
                        met: false,
                        evidence: format!("Expected file `{filename}` missing on disk."),
                    }),
                }
            }
            RequirementKind::ProseObjective { agent_key, text } => {
                checks.push(RequirementCheck {
                    requirement: format!("[{}] {}", req.id, req.description),
                    met: true,
                    evidence: format!(
                        "Semantic/response deliverable for `{agent_key}` ({text}); evaluated against content & worker summary rather than disk filename."
                    ),
                });
            }
            RequirementKind::ContentTopic { label, .. } => {
                let met = !evidence.missing_topics.contains(label);
                checks.push(RequirementCheck {
                    requirement: format!("[{}] {}", req.id, req.description),
                    met,
                    evidence: if met {
                        format!("Covered in substantive deliverable text for topic `{label}`.")
                    } else {
                        format!(
                            "Not found in substantive (non-placeholder) deliverable text for topic `{label}`."
                        )
                    },
                });
            }
        }
    }
    checks
}

fn build_deterministic_evidence_quotes(evidence: &EvaluationEvidencePacket) -> Vec<String> {
    let mut quotes = Vec::new();
    for a in evidence.artifacts.iter().take(5) {
        if !a.exists {
            quotes.push(format!("`{}`: MISSING on disk", a.display_name));
            continue;
        }
        let snippet = if a.content_excerpt.is_empty() {
            "(binary or empty text)".to_string()
        } else {
            let one_line: String = a
                .content_excerpt
                .chars()
                .take(180)
                .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
                .collect();
            format!("\"{one_line}\"")
        };
        quotes.push(format!(
            "`{}` ({}B, {} substantive words, template_only={}): {}",
            a.display_name, a.size_bytes, a.substantive_word_count, a.is_template_only, snippet
        ));
    }
    quotes
}

fn build_deterministic_rework_targets(
    evidence: &EvaluationEvidencePacket,
    workers: &[SwarmAgentNode],
) -> Vec<ReworkDirective> {
    build_deterministic_rework_targets_for_outcome(evidence, workers, 0, &[], &[])
}

/// Deterministically synthesizes concrete per-agent `ReworkDirective`s with explicit Vietnamese
/// action labels (`[LÀM LẠI]`, `[CẬP NHẬT]`, `[CHỈNH SỬA]`), exact file/defect details, and
/// acceptance criteria to reach 100/100.
pub fn build_deterministic_rework_targets_for_outcome(
    evidence: &EvaluationEvidencePacket,
    workers: &[SwarmAgentNode],
    score: i64,
    findings: &[String],
    requirement_checks: &[RequirementCheck],
) -> Vec<ReworkDirective> {
    let mut targets: Vec<ReworkDirective> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();

    let unmet_reqs: Vec<String> = requirement_checks
        .iter()
        .filter(|rc| !rc.met)
        .map(|rc| {
            if rc.evidence.trim().is_empty() {
                rc.requirement.clone()
            } else {
                format!("{} ({})", rc.requirement, rc.evidence)
            }
        })
        .collect();

    let mut rebuild_reasons: Vec<String> = Vec::new();
    rebuild_reasons.extend(evidence.missing_deliverables.iter().cloned());
    rebuild_reasons.extend(
        evidence
            .template_only_deliverables
            .iter()
            .map(|t| format!("Tệp rỗng/khung mẫu cần viết lại nội dung thực tế: {t}")),
    );
    rebuild_reasons.extend(evidence.verify_issue_lines.iter().cloned());

    let mut update_reasons: Vec<String> = Vec::new();
    update_reasons.extend(evidence.stale_downstream_deliverables.iter().cloned());
    if !evidence.missing_topics.is_empty() {
        update_reasons.push(format!(
            "Bổ sung các chủ đề yêu cầu còn thiếu: {}",
            evidence.missing_topics.join(", ")
        ));
    }
    if !unmet_reqs.is_empty() {
        update_reasons.push(format!(
            "Hoàn thành các yêu cầu chưa đạt ({}): {}",
            unmet_reqs.len(),
            unmet_reqs.join("; ")
        ));
    }

    let mut edit_reasons: Vec<String> = Vec::new();
    for art in &evidence.artifacts {
        if !art.exists {
            continue;
        }
        if !art.placeholder_hits.is_empty() {
            edit_reasons.push(format!(
                "Tệp `{}` còn placeholder chưa điền: {}",
                art.display_name,
                art.placeholder_hits.join(", ")
            ));
        }
        if !art.md_empty_sections.is_empty() {
            edit_reasons.push(format!(
                "Tệp `{}` có mục trống/stub cần viết nội dung: {}",
                art.display_name,
                art.md_empty_sections.join(", ")
            ));
        }
        if !art.md_structure_issues.is_empty() {
            edit_reasons.push(format!(
                "Tệp `{}` có lỗi cấu trúc Markdown: {}",
                art.display_name,
                art.md_structure_issues.join("; ")
            ));
        }
        if art.literal_escaped_newline_count >= 2 {
            edit_reasons.push(format!(
                "Tệp `{}` bị lộ {} ký tự `\\n` nguyên văn",
                art.display_name, art.literal_escaped_newline_count
            ));
        }
    }
    for f in findings {
        if !edit_reasons.contains(f)
            && !rebuild_reasons.contains(f)
            && !update_reasons.contains(f)
        {
            edit_reasons.push(f.clone());
        }
    }

    let target_criteria =
        "Mục tiêu đạt 100/100: khắc phục toàn bộ lỗi nêu trên, đảm bảo 0 placeholder, 0 mục trống, cấu trúc hợp lệ, đáp ứng 100% yêu cầu người dùng và kiểm chứng tệp thực tế trên đĩa trước khi bàn giao.";

    let format_directive = |label: &str, details: &[String], fallback: &str| -> String {
        let body = if details.is_empty() {
            fallback.to_string()
        } else {
            details.join("; ")
        };
        format!("{label} {body}. {target_criteria}")
    };

    // 1. Target any failed workers -> [LÀM LẠI].
    let mut failed_details = rebuild_reasons.clone();
    if failed_details.is_empty() {
        failed_details.extend(edit_reasons.iter().cloned());
    }
    for w in workers.iter().filter(|w| w.status == SwarmAgentStatus::Failed) {
        if seen.insert(w.agent_key.clone()) {
            let err_note = w.error.as_deref().unwrap_or("thực thi thất bại");
            let mut per_worker = vec![format!("Worker `{}` lỗi: {err_note}", w.agent_key)];
            per_worker.extend(failed_details.iter().cloned());
            targets.push(ReworkDirective {
                agent_key: w.agent_key.clone(),
                feedback: format_directive(
                    "[LÀM LẠI]",
                    &per_worker,
                    "Thực thi lại nhiệm vụ và tạo đầy đủ tệp đầu ra hợp lệ",
                ),
            });
        }
    }

    // 1b. Target stale downstream workers whose upstream dependency was reworked -> [CẬP NHẬT].
    for w in workers {
        if w.depends_on.is_empty() || w.artifacts.is_empty() {
            continue;
        }
        let is_stale = w.depends_on.iter().any(|dep| {
            workers
                .iter()
                .any(|u| u.agent_key == *dep && is_downstream_worker_stale(u, w))
        });
        if is_stale && seen.insert(w.agent_key.clone()) {
            let mut details = vec![format!(
                "Tệp đầu ra ({}) đã cũ so với dữ liệu mới từ tuyến trước",
                w.artifacts.join(", ")
            )];
            details.extend(update_reasons.iter().cloned());
            targets.push(ReworkDirective {
                agent_key: w.agent_key.clone(),
                feedback: format_directive(
                    "[CẬP NHẬT]",
                    &details,
                    "Đồng bộ lại toàn bộ tệp đầu ra dựa trên kết quả mới nhất từ tuyến trước",
                ),
            });
        }
    }

    // 2. Target workers owning defective artifacts with exact per-file action labels.
    for art in &evidence.artifacts {
        let needs_rebuild = !art.exists
            || art.is_empty
            || art.is_template_only
            || art.ooxml_valid == Some(false)
            || art.pdf_valid == Some(false)
            || art.dxf_valid == Some(false)
            || art.dwg_valid == Some(false)
            || art.svg_valid == Some(false);
        let needs_edit = !art.placeholder_hits.is_empty()
            || !art.md_empty_sections.is_empty()
            || !art.md_structure_issues.is_empty()
            || art.literal_escaped_newline_count >= 2
            || !art.docx_table_cell_issues.is_empty()
            || art.xlsx_audit_errors > 0
            || art.pptx_empty_slides > 0
            || art.pptx_overflow_risks > 0;

        if !(needs_rebuild || needs_edit) || art.claimed_by_workers.is_empty() {
            continue;
        }

        let (label, mut file_details) = if needs_rebuild {
            let reason = art
                .template_reason
                .clone()
                .or_else(|| art.ooxml_errors.first().cloned())
                .unwrap_or_else(|| "thiếu file, rỗng, khung mẫu hoặc lỗi cấu trúc nghiêm trọng".to_string());
            (
                "[LÀM LẠI]",
                vec![format!("Tệp `{}`: {reason}", art.display_name)],
            )
        } else {
            let mut ds = Vec::new();
            if !art.placeholder_hits.is_empty() {
                ds.push(format!(
                    "Tệp `{}` còn placeholder: {}",
                    art.display_name,
                    art.placeholder_hits.join(", ")
                ));
            }
            if !art.md_empty_sections.is_empty() {
                ds.push(format!(
                    "Tệp `{}` có mục trống/stub: {}",
                    art.display_name,
                    art.md_empty_sections.join(", ")
                ));
            }
            if !art.md_structure_issues.is_empty() {
                ds.push(format!(
                    "Tệp `{}` lỗi cấu trúc Markdown: {}",
                    art.display_name,
                    art.md_structure_issues.join("; ")
                ));
            }
            if art.literal_escaped_newline_count >= 2 {
                ds.push(format!(
                    "Tệp `{}` lộ {} ký tự `\\n` nguyên văn",
                    art.display_name, art.literal_escaped_newline_count
                ));
            }
            if !art.docx_table_cell_issues.is_empty() {
                ds.push(format!(
                    "Tệp `{}` lỗi bảng DOCX: {}",
                    art.display_name,
                    art.docx_table_cell_issues.join("; ")
                ));
            }
            if art.xlsx_audit_errors > 0 {
                ds.push(format!(
                    "Tệp `{}` có {} lỗi công thức Excel: {}",
                    art.display_name,
                    art.xlsx_audit_errors,
                    art.xlsx_formula_error_codes.join(", ")
                ));
            }
            if art.pptx_empty_slides > 0 || art.pptx_overflow_risks > 0 {
                ds.push(format!(
                    "Tệp `{}` lỗi slide PPTX (trống={}, tràn={})",
                    art.display_name, art.pptx_empty_slides, art.pptx_overflow_risks
                ));
            }
            ("[CHỈNH SỬA]", ds)
        };
        if !update_reasons.is_empty() {
            file_details.extend(update_reasons.iter().cloned());
        }
        for key in &art.claimed_by_workers {
            if seen.insert(key.clone()) {
                targets.push(ReworkDirective {
                    agent_key: key.clone(),
                    feedback: format_directive(
                        label,
                        &file_details,
                        "Khắc phục toàn bộ lỗi của tệp đầu ra",
                    ),
                });
            }
        }
    }

    // 3. Fallback to the last non-skipped worker (typically the report/deliverable writer).
    if targets.is_empty()
        && let Some(w) = workers
            .iter()
            .rev()
            .find(|w| w.status != SwarmAgentStatus::Skipped)
            .or_else(|| workers.last())
    {
        let (label, details) = if !rebuild_reasons.is_empty() {
            ("[LÀM LẠI]", rebuild_reasons)
        } else if !update_reasons.is_empty() {
            let mut d = update_reasons;
            d.extend(edit_reasons);
            ("[CẬP NHẬT]", d)
        } else {
            let mut d = edit_reasons;
            if d.is_empty() {
                d.push(format!(
                    "Điểm hiện tại {score}/100 (< 95): rà soát lại độ đầy đủ, số liệu, dẫn chứng và trình bày để đạt chuẩn tuyệt đối"
                ));
            }
            ("[CHỈNH SỬA]", d)
        };
        targets.push(ReworkDirective {
            agent_key: w.agent_key.clone(),
            feedback: format_directive(
                label,
                &details,
                "Hoàn thiện tệp đầu ra và kiểm tra lại toàn bộ yêu cầu người dùng",
            ),
        });
    }

    targets
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_types::{SwarmAgentRole, SwarmPlanTask};
    use std::io::Write;
    use tempfile::TempDir;
    use zip::CompressionMethod;
    use zip::write::SimpleFileOptions;

    fn make_docx(path: &Path, paragraphs: &[&str]) {
        let file = fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        zip.start_file("[Content_Types].xml", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
</Types>"#,
        )
        .unwrap();

        zip.start_file("_rels/.rels", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#,
        )
        .unwrap();

        let mut body_xml = String::from(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        );
        for p in paragraphs {
            let escaped = p
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            body_xml.push_str(&format!("<w:p><w:r><w:t>{escaped}</w:t></w:r></w:p>"));
        }
        body_xml.push_str("</w:body></w:document>");

        zip.start_file("word/document.xml", opts).unwrap();
        zip.write_all(body_xml.as_bytes()).unwrap();
        zip.finish().unwrap();
    }

    fn make_worker(
        key: &str,
        status: SwarmAgentStatus,
        summary: &str,
        artifacts: Vec<String>,
    ) -> SwarmAgentNode {
        SwarmAgentNode {
            id: format!("sw:{key}"),
            swarm_id: "sw-test".to_string(),
            agent_key: key.to_string(),
            name: key.to_string(),
            role: SwarmAgentRole::Subagent,
            status,
            model: None,
            assigned_skills: Vec::new(),
            servers: Vec::new(),
            depends_on: Vec::new(),
            objective: "Test worker".to_string(),
            attempt: 1,
            output_summary: Some(summary.to_string()),
            artifacts,
            error: if status == SwarmAgentStatus::Failed {
                Some("worker execution failed".to_string())
            } else {
                None
            },
            token_in: 100,
            token_out: 50,
            started_at: None,
            finished_at: None,
        }
    }

    fn make_plan(expected_outputs: Vec<String>) -> SwarmPlan {
        SwarmPlan {
            goal: "Produce requested report".to_string(),
            analysis: "Single writer".to_string(),
            selected_skills: Vec::new(),
            tasks: vec![SwarmPlanTask {
                agent_key: "report-writer".to_string(),
                name: "Report Writer".to_string(),
                objective: "Write docx report".to_string(),
                assigned_skills: Vec::new(),
                servers: vec!["word".to_string()],
                depends_on: Vec::new(),
                expected_outputs,
                model: None,
                write_scope: Vec::new(),
                concurrency_hint: None,
            }],
        }
    }

    #[test]
    fn template_only_docx_is_hard_capped_even_if_llm_gives_92() {
        let tmp = TempDir::new().unwrap();
        let docx_path = tmp.path().join("Bao_cao_phan_tich_TTCK_Viet_Nam_tuan.docx");
        // Mirrors the exact real-world Swarm 733174e3 template-only DOCX that previously scored 92/100!
        make_docx(
            &docx_path,
            &[
                "1. Tóm tắt điều hành",
                "chưa có dữ liệu công bố",
                "2. Diễn biến thị trường trong tuần",
                "3. Các thay đổi vĩ mô và tác động",
                "- Lãi suất: chưa có dữ liệu công bố\\n- Tỷ giá: cao hơn niêm yết, vẫn thấp hơn đầu năm\\n- CPI: chưa có dữ liệu công bố\\n- Tín dụng: chưa có dữ liệu công bố\\n- Chính sách: chưa có dữ liệu công bố",
                "4. Nhận diện xu thế thị trường và nhóm ngành",
                "chưa có dữ liệu công bố",
                "5. Rủi ro và kịch bản",
                "chưa có dữ liệu công bố",
                "6. KHUYẾN NGHỊ",
                "- Khuyến nghị: chưa có dữ liệu công bố (liên kết với các luận cứ vĩ mô trên)",
                "7. PHỤ LỤC NGUỒN THAM CHIẾU",
                "- Nguồn 1: Tiêu đề bài – ngày đăng DD/MM/YYYY\\n- Nguồn 2: Tiêu đề bài – ngày đăng DD/MM/YYYY",
            ],
        );

        let prompt = "tìm kiếm các bài báo phân tích thị trường chứng khoán Việt nam tuần vừa rồi, phân tích các thay đổi vĩ mô và xu thế thị trường. Soạn báo cáo là file docx, có đưa ra các lý do khuyến nghị.";
        let plan = make_plan(vec!["Bao_cao_phan_tich_TTCK_Viet_Nam_tuan.docx".to_string()]);
        let workers = vec![make_worker(
            "report-writer",
            SwarmAgentStatus::Completed,
            "Báo cáo đã được tạo và lưu thành công. Đã chạy doc__ooxml_validate không có lỗi.",
            vec![docx_path.to_string_lossy().to_string()],
        )];

        let evidence = inspect_workspace_evidence(
            prompt,
            &tmp.path().to_string_lossy(),
            None,
            &plan,
            &workers,
            &[],
        );

        assert!(
            !evidence.template_only_deliverables.is_empty(),
            "expected template-only docx to be detected, got artifacts: {:?}",
            evidence.artifacts
        );
        assert!(
            !evidence.unverified_claims.is_empty(),
            "expected unverified claim when worker claimed success on template-only docx"
        );

        // Simulate an inflated LLM judge scoring 92/100
        let inflated_llm = EvaluationOutcome {
            approved: true,
            score: 92,
            summary: "Formatted docx report generated and validated without errors.".to_string(),
            findings: Vec::new(),
            rework_targets: Vec::new(),
            requirement_checks: Vec::new(),
            quoted_evidence: Vec::new(),
            applied_caps: Vec::new(),
            score_band: None,
            status: EvaluationStatus::Evaluated,
        };

        let enforced = enforce_rubric_and_caps(inflated_llm, &evidence, &workers);
        assert!(!enforced.approved, "template-only docx must never be approved");
        assert!(
            enforced.score <= 45,
            "template-only docx must be capped <= 45, got {}",
            enforced.score
        );
        assert!(matches!(
            enforced.score_band,
            Some(ScoreBand::Poor | ScoreBand::Failed)
        ));
        assert!(
            enforced
                .applied_caps
                .iter()
                .any(|c| c.contains("template_only_deliverable"))
        );
        assert!(!enforced.rework_targets.is_empty());
    }

    #[test]
    fn good_substantive_docx_scores_high_with_quoted_evidence() {
        let tmp = TempDir::new().unwrap();
        let docx_path = tmp.path().join("Bao_cao_phan_tich_TTCK_Viet_Nam_tuan.docx");
        make_docx(
            &docx_path,
            &[
                "BÁO CÁO PHÂN TÍCH THỊ TRƯỜNG CHỨNG KHOÁN VIỆT NAM",
                "Ngày phát hành: 21/12/2026 | Đơn vị: Phòng Phân tích Đầu tư",
                "1. TÓM TẮT ĐIỀU HÀNH",
                "Trong tuần giao dịch 15/12-21/12/2026, chỉ số VN-Index tăng 1,85% lên 1.285,4 điểm với thanh khoản bình quân trên sàn HOSE đạt 18.400 tỷ đồng/phiên. Dòng tiền khối ngoại quay lại mua ròng 1.120 tỷ đồng tập trung vào nhóm ngân hàng và công nghệ.",
                "2. PHÂN TÍCH CÁC THAY ĐỔI VĨ MÔ",
                "Ngân hàng Nhà nước duy trì mặt bằng lãi suất điều hành ổn định; tỷ giá USD/VND tại Vietcombank ổn định quanh 25.380 đồng sau khi chỉ số DXY hạ nhiệt về 104,2. Chỉ số CPI tháng 11 tăng 2,77% so với cùng kỳ, nằm vững trong mục tiêu kiểm soát lạm phát dưới 4,0% của Quốc hội, tạo dư địa mở rộng tín dụng cuối năm đạt 13,8%.",
                "3. XU THẾ THỊ TRƯỜNG VÀ NHÓM NGÀNH DẪN DẮT",
                "Xu thế thị trường ngắn hạn chuyển sang tích lũy hướng lên vùng kháng cự 1.300 điểm. Nhóm ngân hàng (VCB, ACB, MBB) hưởng lợi từ tăng trưởng tín dụng quý 4, trong khi nhóm bán lẻ và xuất khẩu hồi phục nhờ đơn hàng cải thiện.",
                "4. KHUYẾN NGHỊ ĐẦU TƯ VÀ LÝ DO",
                "Khuyến nghị nâng tỷ trọng cổ phiếu lên 70% danh mục (30% tiền mặt phòng thủ), ưu tiên giải ngân từng phần vào nhóm ngân hàng định giá P/B hấp dẫn (1,3x) và cổ phiếu khu công nghiệp có dòng tiền FDI bền vững. Lý do khuyến nghị dựa trên lợi nhuận quý 4 dự phóng tăng 16% và áp lực tỷ giá giảm nhiệt.",
                "5. NGUỒN THAM CHIẾU",
                "Nguồn: Sở Giao dịch Chứng khoán TP.HCM (HOSE, 21/12/2026), Tổng cục Thống kê (GSO, 12/2026), CafeF và Vietstock tuần 15-21/12/2026.",
            ],
        );

        let prompt = "tìm kiếm các bài báo phân tích thị trường chứng khoán Việt nam tuần vừa rồi, phân tích các thay đổi vĩ mô và xu thế thị trường. Soạn báo cáo là file docx, có đưa ra các lý do khuyến nghị.";
        let plan = make_plan(vec!["Bao_cao_phan_tich_TTCK_Viet_Nam_tuan.docx".to_string()]);
        let workers = vec![make_worker(
            "report-writer",
            SwarmAgentStatus::Completed,
            "Báo cáo đã được tạo và lưu thành công tại Bao_cao_phan_tich_TTCK_Viet_Nam_tuan.docx.",
            vec![docx_path.to_string_lossy().to_string()],
        )];

        let evidence = inspect_workspace_evidence(
            prompt,
            &tmp.path().to_string_lossy(),
            None,
            &plan,
            &workers,
            &[],
        );

        assert!(evidence.missing_deliverables.is_empty());
        assert!(
            evidence.template_only_deliverables.is_empty(),
            "good docx must not be flagged template-only: {:?}",
            evidence.template_only_deliverables
        );
        assert!(
            evidence.unverified_claims.is_empty(),
            "good docx must not trigger unverified claims: {:?}",
            evidence.unverified_claims
        );
        assert_eq!(evidence.topic_coverage_met, evidence.topic_coverage_total);

        let good_llm = EvaluationOutcome {
            approved: true,
            score: 91,
            summary: "Bao_cao_phan_tich_TTCK_Viet_Nam_tuan.docx covers VN-Index, macro CPI/USD/VND, market trend, and investment recommendations with sources.".to_string(),
            findings: vec![
                "Bao_cao_phan_tich_TTCK_Viet_Nam_tuan.docx validated cleanly with concrete VN-Index (1.285,4) and macro CPI (2,77%) data.".to_string(),
            ],
            rework_targets: Vec::new(),
            requirement_checks: vec![RequirementCheck {
                requirement: "REQ-1 Word report (.docx)".to_string(),
                met: true,
                evidence: "Bao_cao_phan_tich_TTCK_Viet_Nam_tuan.docx: 'VN-Index tăng 1,85% lên 1.285,4 điểm'".to_string(),
            }],
            quoted_evidence: vec![
                "Bao_cao_phan_tich_TTCK_Viet_Nam_tuan.docx: 'Khuyến nghị nâng tỷ trọng cổ phiếu lên 70% danh mục'".to_string(),
            ],
            applied_caps: Vec::new(),
            score_band: None,
            status: EvaluationStatus::Evaluated,
        };

        let enforced = enforce_rubric_and_caps(good_llm, &evidence, &workers);
        assert!(enforced.approved);
        assert_eq!(enforced.score, 91);
        assert_eq!(enforced.score_band, Some(ScoreBand::Exemplary));
        assert!(enforced.applied_caps.is_empty());
    }

    #[test]
    fn missing_deliverable_caps_score_at_or_below_50() {
        let tmp = TempDir::new().unwrap();
        let md_path = tmp.path().join("plan.md");
        fs::write(
            &md_path,
            "# CAD Rebuild Plan\n\nPDF pages are raster; created a control board task instead.",
        )
        .unwrap();

        let prompt = "Đọc file pdf, vẽ lại thành các bản vẽ dwg trên cadcraft để sử dụng lại";
        let plan = make_plan(vec!["output.dwg".to_string()]);
        let workers = vec![make_worker(
            "cad-rebuilder",
            SwarmAgentStatus::Completed,
            "Đã lập kế hoạch vẽ lại DWG.",
            vec![md_path.to_string_lossy().to_string()],
        )];

        let evidence = inspect_workspace_evidence(
            prompt,
            &tmp.path().to_string_lossy(),
            None,
            &plan,
            &workers,
            &[],
        );

        assert!(!evidence.missing_deliverables.is_empty());
        // Must NOT treat input `.pdf` as required output!
        assert!(
            !evidence
                .missing_deliverables
                .iter()
                .any(|m| m.contains(".pdf")),
            "input pdf must not be required as output: {:?}",
            evidence.missing_deliverables
        );

        let inflated_llm = EvaluationOutcome {
            approved: true,
            score: 95,
            summary: "All workers completed successfully.".to_string(),
            findings: Vec::new(),
            rework_targets: Vec::new(),
            requirement_checks: Vec::new(),
            quoted_evidence: Vec::new(),
            applied_caps: Vec::new(),
            score_band: None,
            status: EvaluationStatus::Evaluated,
        };

        let enforced = enforce_rubric_and_caps(inflated_llm, &evidence, &workers);
        assert!(!enforced.approved);
        assert!(
            enforced.score <= 50,
            "missing deliverable must cap score <= 50, got {}",
            enforced.score
        );
    }

    #[test]
    fn parse_failure_never_defaults_to_high_score() {
        assert!(parse_evaluation_response("Here is my review: looks great, 92/100!").is_none());
        assert!(parse_evaluation_response(r#"{"approved": true, "summary": "missing score"}"#).is_none());

        let tmp = TempDir::new().unwrap();
        let plan = make_plan(Vec::new());
        let workers = vec![make_worker(
            "analyst",
            SwarmAgentStatus::Completed,
            "Done",
            Vec::new(),
        )];
        let evidence = inspect_workspace_evidence(
            "Summarize notes",
            &tmp.path().to_string_lossy(),
            None,
            &plan,
            &workers,
            &[],
        );

        let outcome = build_parse_failure_outcome(&evidence, &workers);
        assert!(!outcome.approved);
        assert_eq!(outcome.score, 0);
        assert_eq!(outcome.status, EvaluationStatus::ParseFailed);
        assert_eq!(outcome.score_band, Some(ScoreBand::Failed));
    }

    #[test]
    fn date_format_in_parenthesized_column_header_is_not_false_positive() {
        let tmp = TempDir::new().unwrap();
        let docx_path = tmp.path().join("good_table_header.docx");
        make_docx(
            &docx_path,
            &[
                "BÁO CÁO PHÂN TÍCH THỊ TRƯỜNG",
                "1. DỮ LIỆU THỊ TRƯỜNG",
                "| Chỉ số | Giá trị | Nguồn | Ngày ghi nhận (DD/MM/YYYY) |",
                "| Brent Crude | 87.82 USD/thùng | Yahoo Finance | 18/12/2026 |",
                "| Gold Spot | 3.650,82 USD/oz | Yahoo Finance | 18/12/2026 |",
                "2. PHÂN TÍCH VĨ MÔ VÀ KHUYẾN NGHỊ",
                "FOMC ngày 09/12/2026 tăng lãi suất lên 4,00-4,25%, chỉ số DXY duy trì ở mức 106,28 gây áp lực ngắn hạn lên vàng và hàng hóa. Khuyến nghị phân bổ 40% trái phiếu ngắn hạn, 30% cổ phiếu phòng thủ, 20% vàng và 10% tiền mặt nhằm cân bằng rủi ro vĩ mô.",
            ],
        );

        let evidence = inspect_workspace_evidence(
            "Phân tích giá dầu, giá vàng, lãi suất FED và đưa ra khuyến nghị trong báo cáo Word",
            &tmp.path().to_string_lossy(),
            None,
            &make_plan(vec!["good_table_header.docx".to_string()]),
            &[],
            &[],
        );

        assert!(
            evidence.template_only_deliverables.is_empty(),
            "parenthesized (DD/MM/YYYY) header must not false-positive: {:?}",
            evidence.template_only_deliverables
        );
    }

    #[test]
    fn high_score_without_quoted_evidence_is_capped() {
        let tmp = TempDir::new().unwrap();
        let report_path = tmp.path().join("summary.md");
        fs::write(
            &report_path,
            "# Summary\n\nThis report provides a detailed analysis of Q4 revenue growth across all three business units with verified figures totaling 42.5 million USD.",
        )
        .unwrap();

        let plan = make_plan(vec!["summary.md".to_string()]);
        let workers = vec![make_worker(
            "report-writer",
            SwarmAgentStatus::Completed,
            "Wrote summary.md",
            vec![report_path.to_string_lossy().to_string()],
        )];
        let evidence = inspect_workspace_evidence(
            "Write Q4 summary",
            &tmp.path().to_string_lossy(),
            None,
            &plan,
            &workers,
            &[],
        );

        let lazy_llm = EvaluationOutcome {
            approved: true,
            score: 92,
            summary: "Looks good and complete.".to_string(),
            findings: Vec::new(),
            rework_targets: Vec::new(),
            requirement_checks: Vec::new(),
            quoted_evidence: Vec::new(),
            applied_caps: Vec::new(),
            score_band: None,
            status: EvaluationStatus::Evaluated,
        };

        let enforced = enforce_rubric_and_caps(lazy_llm, &evidence, &workers);
        assert!(
            enforced.score <= 75,
            "unquoted high score must be capped <= 75, got {}",
            enforced.score
        );
        assert!(
            enforced
                .applied_caps
                .iter()
                .any(|c| c.contains("missing_quoted_evidence"))
        );
    }

    #[test]
    fn prose_and_embedded_filename_expected_outputs_do_not_false_fail_good_swarm() {
        // Regression test using exact real planner strings from Swarms 97989300 and aeefb439.
        let tmp = TempDir::new().unwrap();
        let docx_path = tmp.path().join("Bao_cao_phan_tich_dau_tu_SWOT.docx");
        make_docx(
            &docx_path,
            &[
                "BÁO CÁO PHÂN TÍCH THỊ TRƯỜNG VÀ KHUYẾN NGHỊ ĐẦU TƯ",
                "1. TÓM TẮT ĐIỀU HÀNH",
                "FOMC tăng lãi suất điều hành lên 4,00-4,25%. Giá dầu Brent đạt 87,82 USD/thùng, giá vàng spot XAU đạt 3.650,82 USD/oz, chỉ số USD DXY ở mức 106,28 và Bitcoin giao dịch tại 45.455 USD.",
                "2. PHÂN TÍCH SWOT",
                "Điểm mạnh (Strengths): Dòng tiền trú ẩn hỗ trợ vàng và trái phiếu ngắn hạn. Điểm yếu (Weaknesses): Lãi suất FED cao tạo áp lực lên tài sản rủi ro như Bitcoin. Cơ hội (Opportunities): Tích lũy cổ phiếu phòng thủ định giá hấp dẫn. Thách thức (Threats): Biến động giá dầu thô Brent-WTI và tỷ giá USD.",
                "3. KHUYẾN NGHỊ PHÂN BỔ TÀI SẢN",
                "Khuyến nghị phân bổ danh mục cân bằng: 40% trái phiếu ngắn hạn, 25% cổ phiếu phòng thủ, 20% vàng, 10% tiền mặt USD, 5% Bitcoin (tổng 100%).",
            ],
        );

        let plan = SwarmPlan {
            goal: "Thu thập giá dầu, vàng, USD, bitcoin, lãi suất FED; phân tích SWOT và lập báo cáo Word".to_string(),
            analysis: "2-stage swarm".to_string(),
            selected_skills: Vec::new(),
            tasks: vec![
                SwarmPlanTask {
                    agent_key: "market-researcher".to_string(),
                    name: "Market Researcher".to_string(),
                    objective: "Collect market data".to_string(),
                    assigned_skills: Vec::new(),
                    servers: Vec::new(),
                    depends_on: Vec::new(),
                    expected_outputs: vec![
                        "Bảng Markdown dữ liệu thị trường có cột Nguồn (URL) và Ngày ghi nhận".to_string(),
                        "Danh sách nhận định driver vĩ mô then chốt kèm dẫn nguồn".to_string(),
                    ],
                    model: None,
                    write_scope: Vec::new(),
                    concurrency_hint: None,
                },
                SwarmPlanTask {
                    agent_key: "report-writer".to_string(),
                    name: "Report Writer".to_string(),
                    objective: "Write SWOT Word report".to_string(),
                    assigned_skills: Vec::new(),
                    servers: vec!["word".to_string()],
                    depends_on: vec!["market-researcher".to_string()],
                    expected_outputs: vec![
                        "Bao_cao_phan_tich_dau_tu_SWOT.docx trong workspace (đã lưu và kiểm tra)".to_string(),
                        "Tóm tắt 3–5 khuyến nghị đầu tư cốt lõi kèm tỷ trọng phân bổ".to_string(),
                        "Kết luận QA trong phản hồi cuối".to_string(),
                    ],
                    model: None,
                    write_scope: Vec::new(),
                    concurrency_hint: None,
                },
            ],
        };

        let mut researcher = make_worker(
            "market-researcher",
            SwarmAgentStatus::Completed,
            "Đã thu thập bảng dữ liệu thị trường và driver vĩ mô.",
            Vec::new(),
        );
        researcher.attempt = 2;
        let mut writer = make_worker(
            "report-writer",
            SwarmAgentStatus::Completed,
            "Đã lưu Bao_cao_phan_tich_dau_tu_SWOT.docx trong workspace.",
            vec![docx_path.to_string_lossy().to_string()],
        );
        writer.depends_on = vec!["market-researcher".to_string()];
        writer.attempt = 2;
        let workers = vec![researcher, writer];

        let prompt = "Thu thập giá dầu, vàng, USD, bitcoin và lãi suất FED; thực hiện phân tích SWOT và đưa ra khuyến nghị đầu tư trong báo cáo Word";
        let evidence = inspect_workspace_evidence(
            prompt,
            &tmp.path().to_string_lossy(),
            None,
            &plan,
            &workers,
            &[],
        );

        assert!(
            evidence.missing_deliverables.is_empty(),
            "prose expected_outputs must NOT cause false missing deliverables: {:?}",
            evidence.missing_deliverables
        );
        assert!(
            evidence.requirements.iter().any(|r| matches!(
                &r.kind,
                RequirementKind::ExpectedFile { filename, .. } if filename == "Bao_cao_phan_tich_dau_tu_SWOT.docx"
            )),
            "embedded filename must be extracted from prose expected_output"
        );
        assert!(
            evidence.requirements.iter().any(|r| matches!(
                &r.kind,
                RequirementKind::ProseObjective { text, .. } if text.contains("Kết luận QA trong phản hồi cuối")
            ))
        );

        let good_llm = EvaluationOutcome {
            approved: true,
            score: 88,
            summary: "Bao_cao_phan_tich_dau_tu_SWOT.docx covers all 5 assets, SWOT, and allocations cleanly.".to_string(),
            findings: Vec::new(),
            rework_targets: Vec::new(),
            requirement_checks: vec![RequirementCheck {
                requirement: "REQ-1 Word report".to_string(),
                met: true,
                evidence: "Bao_cao_phan_tich_dau_tu_SWOT.docx: 'Brent đạt 87,82 USD/thùng, XAU 3.650,82 USD/oz'".to_string(),
            }],
            quoted_evidence: vec![
                "Bao_cao_phan_tich_dau_tu_SWOT.docx: 'Khuyến nghị phân bổ danh mục cân bằng: 40% trái phiếu ngắn hạn'".to_string(),
            ],
            applied_caps: Vec::new(),
            score_band: None,
            status: EvaluationStatus::Evaluated,
        };
        let enforced = enforce_rubric_and_caps(good_llm, &evidence, &workers);
        assert!(enforced.approved, "good swarm must be approved, caps={:?}", enforced.applied_caps);
        assert_eq!(enforced.score, 88);
    }

    fn make_pptx(path: &Path, slides: &[&[&str]]) {
        let file = fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        zip.start_file("[Content_Types].xml", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
</Types>"#,
        )
        .unwrap();

        let mut sld_ids = String::new();
        for (i, _) in slides.iter().enumerate() {
            sld_ids.push_str(&format!(r#"<p:sldId id="{}" r:id="rId{}"/>"#, 256 + i, i + 1));
        }
        zip.start_file("ppt/presentation.xml", opts).unwrap();
        zip.write_all(
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst>{sld_ids}</p:sldIdLst></p:presentation>"#
            )
            .as_bytes(),
        )
        .unwrap();

        for (i, lines) in slides.iter().enumerate() {
            let mut body = String::from(
                r#"<?xml version="1.0" encoding="UTF-8"?><p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:txBody>"#,
            );
            for line in *lines {
                let escaped = line
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;");
                body.push_str(&format!("<a:p><a:r><a:t>{escaped}</a:t></a:r></a:p>"));
            }
            body.push_str("</p:txBody></p:sp></p:spTree></p:cSld></p:sld>");
            zip.start_file(format!("ppt/slides/slide{}.xml", i + 1), opts)
                .unwrap();
            zip.write_all(body.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn stale_downstream_pptx_after_upstream_rework_is_caught_and_capped() {
        // Mirrors real Swarm 73c1f2d5: `poet` reworked (attempt 2), but dependent `deckmaker` stayed at attempt 1
        // leaving `lunar_new_year_2027.pptx` with stale pre-rework poem and raw `- ` bullets.
        let tmp = TempDir::new().unwrap();
        let pptx_path = tmp.path().join("lunar_new_year_2027.pptx");
        make_pptx(
            &pptx_path,
            &[
                &[
                    "Chúc Mừng Năm Mới 2027",
                    "- Xuân sang, năm mới rực rỡ",
                    "- Cùng nhau đón Tết âm lịch 2027",
                ],
                &[
                    "Thơ Tết 2027",
                    "- Năm mới xuân sang rực rỡ Đông",
                    "- Đào hồng thắm khoe sắc đỏ Đào",
                    "- Cổng hoa nở tươi mát Đông đầy",
                    "- Mừng xuân 2027 tràn đầy Hương tươi",
                ],
            ],
        );

        let plan = SwarmPlan {
            goal: "Compose poem and build Lunar New Year 2027 slide deck".to_string(),
            analysis: "poet -> deckmaker".to_string(),
            selected_skills: Vec::new(),
            tasks: vec![
                SwarmPlanTask {
                    agent_key: "poet".to_string(),
                    name: "Poet".to_string(),
                    objective: "Write thất ngôn bát cú poem".to_string(),
                    assigned_skills: Vec::new(),
                    servers: Vec::new(),
                    depends_on: Vec::new(),
                    expected_outputs: vec!["poem.md".to_string()],
                    model: None,
                    write_scope: Vec::new(),
                    concurrency_hint: None,
                },
                SwarmPlanTask {
                    agent_key: "deckmaker".to_string(),
                    name: "Deckmaker".to_string(),
                    objective: "Build PPTX slide deck".to_string(),
                    assigned_skills: Vec::new(),
                    servers: vec!["deck".to_string()],
                    depends_on: vec!["poet".to_string()],
                    expected_outputs: vec!["lunar_new_year_2027.pptx".to_string()],
                    model: None,
                    write_scope: Vec::new(),
                    concurrency_hint: None,
                },
            ],
        };

        let poem_path = tmp.path().join("poem.md");
        fs::write(&poem_path, "# Thơ Tết 2027\n\nXuân về rạng rỡ khắp muôn nơi\n").unwrap();

        let mut poet = make_worker(
            "poet",
            SwarmAgentStatus::Completed,
            "Reworked poem in attempt 2",
            vec![poem_path.to_string_lossy().to_string()],
        );
        poet.attempt = 2;

        let mut deckmaker = make_worker(
            "deckmaker",
            SwarmAgentStatus::Completed,
            "Built lunar_new_year_2027.pptx in attempt 1",
            vec![pptx_path.to_string_lossy().to_string()],
        );
        deckmaker.depends_on = vec!["poet".to_string()];
        deckmaker.attempt = 1;

        let workers = vec![poet, deckmaker];
        let evidence = inspect_workspace_evidence(
            "hãy làm một bài thơ thất ngôn bát cú đúng niêm luật rồi trình bày thành một slide thật đẹp để chúc mừng tết âm lịch năm 2027",
            &tmp.path().to_string_lossy(),
            None,
            &plan,
            &workers,
            &[],
        );

        assert!(!evidence.stale_downstream_deliverables.is_empty());
        assert!(!evidence.raw_markdown_pptx_issues.is_empty());

        let inflated_llm = EvaluationOutcome {
            approved: true,
            score: 92,
            summary: "Both agents completed and lunar_new_year_2027.pptx exists.".to_string(),
            findings: Vec::new(),
            rework_targets: Vec::new(),
            requirement_checks: Vec::new(),
            quoted_evidence: vec!["lunar_new_year_2027.pptx (23938B)".to_string()],
            applied_caps: Vec::new(),
            score_band: None,
            status: EvaluationStatus::Evaluated,
        };
        let enforced = enforce_rubric_and_caps(inflated_llm, &evidence, &workers);
        assert!(!enforced.approved);
        assert!(
            enforced.score <= 55,
            "stale downstream pptx must be capped <= 55, got {}",
            enforced.score
        );
        assert!(
            enforced
                .rework_targets
                .iter()
                .any(|t| t.agent_key == "deckmaker"),
            "stale downstream deckmaker must be targeted for rework: {:?}",
            enforced.rework_targets
        );
    }

    fn make_xlsx_with_cells(path: &Path, cells: &[(&str, &str, &str)]) {
        let file = fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        zip.start_file("[Content_Types].xml", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/></Types>"#,
        )
        .unwrap();
        zip.start_file("xl/workbook.xml", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheets><sheet name="Forecast" sheetId="1" r:id="rId1" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"/></sheets></workbook>"#,
        )
        .unwrap();
        zip.start_file("xl/_rels/workbook.xml.rels", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#,
        )
        .unwrap();

        let mut sheet_xml = String::from(
            r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1">"#,
        );
        for (cell_ref, cell_type, val) in cells {
            if *cell_type == "inlineStr" {
                sheet_xml.push_str(&format!(
                    r#"<c r="{cell_ref}" t="inlineStr"><is><t>{val}</t></is></c>"#
                ));
            } else if *cell_type == "e" {
                sheet_xml.push_str(&format!(
                    r#"<c r="{cell_ref}" t="e"><f>A1/0</f><v>{val}</v></c>"#
                ));
            } else {
                sheet_xml.push_str(&format!(r#"<c r="{cell_ref}"><v>{val}</v></c>"#));
            }
        }
        sheet_xml.push_str("</row></sheetData></worksheet>");
        zip.start_file("xl/worksheets/sheet1.xml", opts).unwrap();
        zip.write_all(sheet_xml.as_bytes()).unwrap();
        zip.finish().unwrap();
    }

    #[test]
    fn fabricated_quote_and_xlsx_or_pptx_audit_defects_cap_evaluator_scores() {
        let tmp = TempDir::new().unwrap();

        // 1. Fabricated quote that does NOT match extracted text must cap high score <= 75.
        let docx_path = tmp.path().join("report.docx");
        make_docx(
            &docx_path,
            &[
                "BÁO CÁO DOANH THU QUÝ 4",
                "Doanh thu thuần mảng phần mềm doanh nghiệp đạt 128 tỷ đồng, tăng 19% so với cùng kỳ năm trước nhờ nhóm khách hàng ngân hàng thương mại.",
                "Biên lợi nhuận gộp duy trì ở mức 64% và chi phí vận hành giảm 4% nhờ tự động hóa quy trình triển khai.",
            ],
        );
        let plan = make_plan(vec!["report.docx".to_string()]);
        let workers = vec![make_worker(
            "report-writer",
            SwarmAgentStatus::Completed,
            "Saved report.docx",
            vec![docx_path.to_string_lossy().to_string()],
        )];
        let evidence = inspect_workspace_evidence(
            "Soạn báo cáo doanh thu quý 4 ra file report.docx",
            &tmp.path().to_string_lossy(),
            None,
            &plan,
            &workers,
            &[],
        );
        let hallucinated_quote_llm = EvaluationOutcome {
            approved: true,
            score: 94,
            summary: "report.docx is thorough.".to_string(),
            findings: Vec::new(),
            rework_targets: Vec::new(),
            requirement_checks: Vec::new(),
            quoted_evidence: vec![
                "report.docx: 'Mars colony division grew 999% with zero churn in 2035'".to_string(),
            ],
            applied_caps: Vec::new(),
            score_band: None,
            status: EvaluationStatus::Evaluated,
        };
        let enforced_fake_quote =
            enforce_rubric_and_caps(hallucinated_quote_llm, &evidence, &workers);
        assert!(
            enforced_fake_quote.score <= 75,
            "hallucinated quote uncorroborated by extracted text must cap score <= 75, got {}",
            enforced_fake_quote.score
        );
        assert!(
            enforced_fake_quote
                .applied_caps
                .iter()
                .any(|c| c.contains("missing_quoted_evidence"))
        );

        // 2. `.xlsx` with formula error `#DIV/0!` is caught via `doc__xlsx_audit` and capped <= 45.
        let tmp_xlsx = TempDir::new().unwrap();
        let xlsx_path = tmp_xlsx.path().join("budget.xlsx");
        make_xlsx_with_cells(
            &xlsx_path,
            &[
                ("A1", "inlineStr", "Doanh thu Q4"),
                ("B1", "n", "1250000"),
                ("C1", "e", "#DIV/0!"),
            ],
        );
        let xlsx_plan = make_plan(vec!["budget.xlsx".to_string()]);
        let xlsx_workers = vec![make_worker(
            "report-writer",
            SwarmAgentStatus::Completed,
            "Created budget.xlsx",
            vec![xlsx_path.to_string_lossy().to_string()],
        )];
        let xlsx_ev = inspect_workspace_evidence(
            "Lập bảng tính Excel budget.xlsx",
            &tmp_xlsx.path().to_string_lossy(),
            None,
            &xlsx_plan,
            &xlsx_workers,
            &[],
        );
        let inflated_xlsx = EvaluationOutcome {
            approved: true,
            score: 90,
            summary: "budget.xlsx complete".to_string(),
            findings: Vec::new(),
            rework_targets: Vec::new(),
            requirement_checks: Vec::new(),
            quoted_evidence: vec!["budget.xlsx: 'Doanh thu Q4 1250000'".to_string()],
            applied_caps: Vec::new(),
            score_band: None,
            status: EvaluationStatus::Evaluated,
        };
        let enforced_xlsx = enforce_rubric_and_caps(inflated_xlsx, &xlsx_ev, &xlsx_workers);
        assert!(!enforced_xlsx.approved);
        assert!(
            enforced_xlsx.score <= 45,
            "xlsx with #DIV/0! must be capped <= 45, got {}",
            enforced_xlsx.score
        );

        // 3. `.pptx` with an empty slide is caught via `doc__pptx_inventory` and capped <= 58.
        let tmp_pptx = TempDir::new().unwrap();
        let pptx_path = tmp_pptx.path().join("pitch.pptx");
        make_pptx(
            &pptx_path,
            &[
                &[
                    "Chiến lược tăng trưởng 2027",
                    "Tăng tốc chuyển đổi số và tối ưu biên lợi nhuận trên toàn hệ thống bán lẻ toàn quốc.",
                ],
                &[],
            ],
        );
        let pptx_plan = make_plan(vec!["pitch.pptx".to_string()]);
        let pptx_workers = vec![make_worker(
            "report-writer",
            SwarmAgentStatus::Completed,
            "Created pitch.pptx",
            vec![pptx_path.to_string_lossy().to_string()],
        )];
        let pptx_ev = inspect_workspace_evidence(
            "Thiết kế bài thuyết trình PowerPoint pitch.pptx",
            &tmp_pptx.path().to_string_lossy(),
            None,
            &pptx_plan,
            &pptx_workers,
            &[],
        );
        let inflated_pptx = EvaluationOutcome {
            approved: true,
            score: 89,
            summary: "pitch.pptx looks great".to_string(),
            findings: Vec::new(),
            rework_targets: Vec::new(),
            requirement_checks: Vec::new(),
            quoted_evidence: vec![
                "pitch.pptx: 'Tăng tốc chuyển đổi số và tối ưu biên lợi nhuận'".to_string(),
            ],
            applied_caps: Vec::new(),
            score_band: None,
            status: EvaluationStatus::Evaluated,
        };
        let enforced_pptx = enforce_rubric_and_caps(inflated_pptx, &pptx_ev, &pptx_workers);
        assert!(!enforced_pptx.approved);
        assert!(
            enforced_pptx.score <= 58,
            "pptx with empty slide must be capped <= 58, got {}",
            enforced_pptx.score
        );
    }

    #[test]
    fn valid_non_empty_pptx_deck_has_zero_empty_slides_with_and_without_qa_block() {
        let tmp = TempDir::new().unwrap();
        let pptx_path = tmp.path().join("strategy_2027.pptx");
        make_pptx(
            &pptx_path,
            &[
                &[
                    "Chiến lược Kinh doanh Năm 2027",
                    "Tăng trưởng doanh thu hợp nhất 22% và mở rộng thị phần mảng giải pháp đám mây doanh nghiệp.",
                ],
                &[
                    "Động lực Tăng trưởng Cốt lõi",
                    "Tối ưu biên lợi nhuận gộp lên 66% thông qua tự động hóa triển khai và giảm chi phí hạ tầng.",
                ],
                &[
                    "Kế hoạch Phân bổ Nguồn lực",
                    "Tập trung 55% ngân sách R&D cho nền tảng AI doanh nghiệp và 45% cho mở rộng kênh đối tác.",
                ],
            ],
        );

        let plan = make_plan(vec!["strategy_2027.pptx".to_string()]);
        let workers = vec![make_worker(
            "deck-writer",
            SwarmAgentStatus::Completed,
            "Đã tạo và lưu strategy_2027.pptx thành công.",
            vec![pptx_path.to_string_lossy().to_string()],
        )];
        let ev = inspect_workspace_evidence(
            "Thiết kế bài thuyết trình PowerPoint strategy_2027.pptx",
            &tmp.path().to_string_lossy(),
            None,
            &plan,
            &workers,
            &[],
        );

        let pptx_art = ev
            .artifacts
            .iter()
            .find(|a| a.extension == "pptx")
            .expect("inspected pptx artifact");
        assert_eq!(pptx_art.pptx_slide_count, Some(3));
        assert_eq!(
            pptx_art.pptx_empty_slides, 0,
            "non-empty doc__pptx_inventory paragraph objects must NOT be miscounted as empty slides"
        );
        assert!(ev.template_only_deliverables.is_empty());

        let good_llm = EvaluationOutcome {
            approved: true,
            score: 90,
            summary: "strategy_2027.pptx covers 2027 strategy across 3 populated slides.".to_string(),
            findings: Vec::new(),
            rework_targets: Vec::new(),
            requirement_checks: Vec::new(),
            quoted_evidence: vec![
                "strategy_2027.pptx: 'Tăng trưởng doanh thu hợp nhất 22% và mở rộng thị phần'".to_string(),
            ],
            applied_caps: Vec::new(),
            score_band: None,
            status: EvaluationStatus::Evaluated,
        };
        let enforced = enforce_rubric_and_caps(good_llm, &ev, &workers);
        assert!(enforced.approved, "valid pptx must be approved, caps={:?}", enforced.applied_caps);
        assert_eq!(enforced.score, 90);
        assert!(enforced.applied_caps.is_empty());

        // Explicitly verify `parse_pptx_inventory_json` on BOTH without-`qa` (object paragraphs)
        // and with-`qa` inventory payloads.
        let without_qa = json!({
            "slideCount": 2,
            "slides": [
                {
                    "index": 1,
                    "shapes": [{
                        "paragraphs": [{ "text": "Slide 1 Title", "fontSizePt": 28.0, "bullet": false }]
                    }]
                },
                {
                    "index": 2,
                    "shapes": [{
                        "paragraphs": [{ "text": "Key bullet item", "fontSizePt": 18.0, "bullet": true }]
                    }]
                }
            ]
        });
        let inv_no_qa = parse_pptx_inventory_json(&without_qa);
        assert_eq!(inv_no_qa.slide_count, Some(2));
        assert_eq!(inv_no_qa.empty_slides, 0);

        let with_qa = json!({
            "slideCount": 2,
            "qa": {
                "status": "ok",
                "emptySlideCount": 0,
                "overflowRiskCount": 0,
                "manualBulletPrefixCount": 0,
                "isBulletOnlyDeck": false,
                "unresolvedPlaceholderCount": 0,
                "issues": []
            }
        });
        let inv_with_qa = parse_pptx_inventory_json(&with_qa);
        assert_eq!(inv_with_qa.slide_count, Some(2));
        assert_eq!(inv_with_qa.empty_slides, 0);
    }

    #[test]
    fn stale_downstream_uses_finished_at_so_reworked_downstream_catches_up() {
        let now = chrono::Utc::now();
        let mut upstream = make_worker("researcher", SwarmAgentStatus::Completed, "done", vec![]);
        upstream.attempt = 3;
        upstream.finished_at = Some(now - chrono::Duration::seconds(30));

        let mut downstream = make_worker("reporter", SwarmAgentStatus::Completed, "done", vec!["report.docx".into()]);
        downstream.depends_on = vec!["researcher".into()];
        downstream.attempt = 2;
        // Downstream ran AFTER upstream finished, even though its attempt count is lower (2 < 3).
        downstream.finished_at = Some(now);
        assert!(
            !is_downstream_worker_stale(&upstream, &downstream),
            "downstream that finished after upstream must NOT be flagged stale"
        );

        // If upstream is later reworked again (finishing after downstream), it IS stale.
        upstream.attempt = 4;
        upstream.finished_at = Some(now + chrono::Duration::seconds(15));
        assert!(
            is_downstream_worker_stale(&upstream, &downstream),
            "downstream that finished before upstream's latest rework must be flagged stale"
        );
    }

    #[test]
    fn inline_code_bracket_syntax_examples_are_not_flagged_as_placeholders() {
        let line = "- **Kiểm định cú pháp Markdown:** chuẩn hóa liên kết theo đúng định dạng `[Tên nguồn](https://...)` và ngày `DD/MM/YYYY`.";
        let folded = fold_vietnamese_ascii(line);
        let hits = find_strict_placeholders(line, &folded, false);
        assert!(
            hits.is_empty(),
            "inline-code syntax examples must not trigger placeholder hits, got {hits:?}"
        );

        // Outside backticks, real unfilled placeholders must still be caught.
        let bad_line = "- Nguồn tham chiếu: [Tên nguồn] cập nhật ngày DD/MM/YYYY";
        let bad_folded = fold_vietnamese_ascii(bad_line);
        let bad_hits = find_strict_placeholders(bad_line, &bad_folded, false);
        assert!(
            bad_hits.iter().any(|h| h.contains("[ten")),
            "real bracket placeholder outside backticks must be flagged, got {bad_hits:?}"
        );
        assert!(
            bad_hits.iter().any(|h| h == "DD/MM/YYYY"),
            "real DD/MM/YYYY outside backticks must be flagged, got {bad_hits:?}"
        );
    }
}
