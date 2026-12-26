//! Deliverable QA Gate & Deterministic Builder-First Routing (`docx`, `xlsx`, `pptx`).
//!
//! Ensures:
//! 1. Any job or swarm step that promised a `.docx`, `.xlsx`, or `.pptx` deliverable
//!    (via user creation prompt, flow `expected_output`, swarm `expected_outputs`, or
//!    assistant affirmative save claim) CANNOT complete unless a non-empty matching
//!    file exists inside `<workspace>` AND passes full format QA (`verify_files`:
//!    OOXML validation, body completeness, placeholder detection, `doc__xlsx_audit`,
//!    and `doc__pptx_inventory`).
//! 2. Document-creation intents route first to the deterministic Rust OOXML builders
//!    (`doc__markdown_to_docx`, `doc__spec_to_xlsx`, `doc__outline_to_pptx`) plus
//!    their paired format auditors (`doc__ooxml_validate`, `doc__xlsx_audit`,
//!    `doc__pptx_inventory`, `doc__extract_text`), protecting them from eviction under
//!    the dynamic tool budget cap (`dynamic_tool_limit`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use agent_storage::normalize_absolute_path;
use agent_types::{FlowDefinition, ToolSpec};

use crate::builtin;
use crate::skills::fold_vietnamese_ascii;
use crate::verifier::{VerificationIssue, verify_files};

const OFFICE_EXTENSIONS: &[&str] = &["docx", "xlsx", "pptx", "pdf", "dxf", "dwg", "svg"];

/// Summary of promised Office deliverables for a single-agent job or swarm step.
#[derive(Debug, Clone, Default)]
pub struct PromisedOfficeDeliverables {
    /// Required Office extensions (`docx`, `xlsx`, `pptx`) promised by prompt or flow/task.
    pub required_extensions: BTreeSet<String>,
    /// Explicit expected filenames/paths (e.g. `BaoCao.docx`, `outputs/forecast.xlsx`).
    pub expected_files: Vec<String>,
    /// Filenames affirmatively claimed as created/saved in the assistant's reply.
    pub claimed_files: Vec<String>,
}

impl PromisedOfficeDeliverables {
    pub fn is_empty(&self) -> bool {
        self.required_extensions.is_empty()
            && self.expected_files.is_empty()
            && self.claimed_files.is_empty()
    }

    /// Candidate filenames suitable for save-early / autosave path resolution.
    pub fn candidate_filenames(&self) -> Vec<String> {
        let mut out = self.expected_files.clone();
        for c in &self.claimed_files {
            if !out.iter().any(|e| e.eq_ignore_ascii_case(c)) {
                out.push(c.clone());
            }
        }
        out
    }
}

/// Returns the deterministic builder tool name and QA auditor for `ext`
/// (`docx` | `xlsx` | `pptx` | `pdf` | `dxf` | `dwg`).
pub fn builder_and_auditor_for_ext(ext: &str) -> (&'static str, &'static str) {
    match ext {
        "docx" => ("doc__markdown_to_docx", "doc__ooxml_validate"),
        "xlsx" => ("doc__spec_to_xlsx", "doc__xlsx_audit"),
        "pptx" => ("doc__outline_to_pptx", "doc__pptx_inventory"),
        "pdf" | "dxf" | "dwg" => ("doc__pdf_transform", "file__inspect"),
        "svg" => ("image__render_svg", "file__inspect"),
        _ => ("file__write_text", "file__inspect"),
    }
}

/// Recommends the preferred deterministic builder tool string for `deliverable_missing_nudge`
/// based on the user prompt and active tools.
pub fn preferred_deliverable_tool_hint(prompt: &str, tools: &[ToolSpec]) -> Option<String> {
    let exts = detect_prompt_created_office_extensions(prompt, None);
    if exts.is_empty() {
        return None;
    }
    let has_tool = |name: &str| tools.iter().any(|t| t.name == name);
    let mut parts = Vec::new();
    for ext in &exts {
        match ext.as_str() {
            "docx" => {
                if has_tool("doc__markdown_to_docx") {
                    parts.push("`doc__markdown_to_docx` / `doc__docx_patch` (deterministic `.docx` builder/patcher)");
                } else if tools.iter().any(|t| t.name.starts_with("word__")) {
                    parts.push("`word__new_document` -> `word__save_document`");
                } else if has_tool("file__write_text") {
                    parts.push("`file__write_text` (with `.docx` path)");
                }
            }
            "xlsx" => {
                if has_tool("doc__spec_to_xlsx") {
                    parts.push("`doc__spec_to_xlsx` / `doc__xlsx_patch` (deterministic `.xlsx` builder/patcher)");
                } else if tools.iter().any(|t| t.name.starts_with("grid__")) {
                    parts.push("`grid__new_workbook` -> `grid__write_range` -> `grid__save_workbook`");
                }
            }
            "pptx" => {
                if has_tool("doc__outline_to_pptx") {
                    parts.push("`doc__outline_to_pptx` / `doc__pptx_patch` (deterministic `.pptx` builder/patcher)");
                } else if tools.iter().any(|t| t.name.starts_with("deck__")) {
                    parts.push("`deck__new_presentation` -> `deck__add_slide` -> `deck__save_presentation`");
                }
            }
            "pdf" | "dxf" | "dwg" => {
                if has_tool("doc__pdf_transform") {
                    parts.push("`doc__pdf_transform` (atomic `.pdf`/`.dxf`/`.dwg` pipeline)");
                } else if tools.iter().any(|t| t.name.starts_with("pdf__")) {
                    parts.push("`pdf__doc_open` -> `pdf__doc_save`");
                }
            }
            _ => {}
        }
    }
    (!parts.is_empty()).then(|| parts.join(" / "))
}

/// Selects high-priority deterministic `doc__*` builders and QA auditors matching the active
/// Craft servers or user document-creation intent so they are injected ahead of low-priority
/// workspace builtins and never starved by `dynamic_tool_limit`.
pub fn priority_doc_tools_for_intent(
    query: &str,
    servers: &[String],
    mcp_servers: &[String],
) -> Vec<ToolSpec> {
    let folded = fold_vietnamese_ascii(query);
    let has_srv = |target: &str| {
        servers.iter().any(|s| s.trim().eq_ignore_ascii_case(target))
            || mcp_servers
                .iter()
                .any(|s| s.trim().eq_ignore_ascii_case(target))
    };

    let wants_docx = has_srv("word")
        || [
            ".docx",
            "file word",
            "bao cao word",
            "van ban word",
            "tai lieu word",
            "word report",
            "word document",
            "xuat word",
            "xuat docx",
            "to trinh",
            "bien ban",
            "hop dong",
        ]
        .iter()
        .any(|kw| folded.contains(kw));

    let wants_xlsx = has_srv("grid")
        || [
            ".xlsx",
            "file excel",
            "bang tinh",
            "bang excel",
            "du toan excel",
            "xuat excel",
            "xuat xlsx",
            "spreadsheet",
            "workbook",
        ]
        .iter()
        .any(|kw| folded.contains(kw));

    let wants_pptx = has_srv("deck")
        || [
            ".pptx",
            "powerpoint",
            "slide deck",
            "thuyet trinh",
            "bai trinh chieu",
            "presentation",
            "xuat pptx",
            "tao slide",
        ]
        .iter()
        .any(|kw| folded.contains(kw));

    let wants_pdf = has_srv("pdf")
        || [
            ".pdf",
            "file pdf",
            "xuat pdf",
            "tach pdf",
            "gop pdf",
            "ocr pdf",
            ".dxf",
            ".dwg",
            "pdf sang dwg",
            "pdf to dwg",
        ]
        .iter()
        .any(|kw| folded.contains(kw));

    if !wants_docx && !wants_xlsx && !wants_pptx && !wants_pdf {
        return Vec::new();
    }

    // Gather all registered `doc__*` specs (Tier-1 builders + Tier-2 patchers/PDF fast-path + auditors).
    let mut catalog = builtin::all_doc_tool_specs();
    for spec in builtin::doc_tool_specs_for_servers(&[
        "word".to_string(),
        "grid".to_string(),
        "deck".to_string(),
        "pdf".to_string(),
    ]) {
        if !catalog.iter().any(|s| s.name == spec.name) {
            catalog.push(spec);
        }
    }

    let mut wanted_names: Vec<&'static str> = Vec::new();
    let mut push_name = |n: &'static str| {
        if !wanted_names.contains(&n) {
            wanted_names.push(n);
        }
    };

    // Tier-1 builders & Tier-2 atomic patchers/pipelines first, then paired format QA auditors, then text extractor.
    if wants_docx {
        push_name("doc__markdown_to_docx");
        push_name("doc__docx_patch");
        push_name("doc__ooxml_validate");
    }
    if wants_xlsx {
        push_name("doc__spec_to_xlsx");
        push_name("doc__xlsx_patch");
        push_name("doc__xlsx_audit");
    }
    if wants_pptx {
        push_name("doc__outline_to_pptx");
        push_name("doc__pptx_patch");
        push_name("doc__pptx_inventory");
    }
    if wants_pdf {
        push_name("doc__pdf_extract");
        push_name("doc__pdf_transform");
        push_name("doc__pdf_check_bboxes");
    }
    push_name("doc__extract_text");

    let mut out = Vec::new();
    for name in wanted_names {
        if let Some(spec) = catalog.iter().find(|s| s.name == name) {
            out.push(spec.clone());
        }
    }
    out
}

/// Extracts promised `.docx` / `.xlsx` / `.pptx` deliverables for a single-agent job.
pub fn extract_job_promised_office_deliverables(
    user_prompt: &str,
    input_path: Option<&str>,
    flow: Option<&FlowDefinition>,
    assistant_reply: &str,
    enforce_prompt_intent: bool,
) -> PromisedOfficeDeliverables {
    let mut out = PromisedOfficeDeliverables::default();

    if let Some(f) = flow {
        for step in &f.steps {
            if let Some(ref exp) = step.expected_output {
                register_expected_office_token(exp, &mut out);
            }
        }
    }

    if enforce_prompt_intent {
        for ext in detect_prompt_created_office_extensions(user_prompt, input_path) {
            out.required_extensions.insert(ext);
        }
        for explicit_file in extract_prompt_output_office_filenames(user_prompt, input_path) {
            if !out
                .expected_files
                .iter()
                .any(|e| e.eq_ignore_ascii_case(&explicit_file))
            {
                out.expected_files.push(explicit_file);
            }
        }
    }

    for claimed in extract_claimed_office_filenames(assistant_reply) {
        if !out
            .claimed_files
            .iter()
            .any(|c| c.eq_ignore_ascii_case(&claimed))
        {
            out.claimed_files.push(claimed);
        }
    }

    out
}

/// Evaluates the Deliverable Gate for a single-agent [`crate::Harness::run_job`] turn before
/// allowing transition to `JobStatus::Completed`.
///
/// Returns non-empty [`VerificationIssue`]s whenever a promised or claimed `.docx`/`.xlsx`/`.pptx`
/// file does not exist as a newly created/modified deliverable in `workspace` or fails format QA.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_job_deliverable_gate(
    workspace: &Path,
    initial_workspace_files: &BTreeMap<PathBuf, (u64, Option<SystemTime>)>,
    touched_files: &[String],
    user_prompt: &str,
    input_path: Option<&str>,
    flow: Option<&FlowDefinition>,
    assistant_reply: &str,
    enforce_prompt_intent: bool,
) -> Vec<VerificationIssue> {
    let promised = extract_job_promised_office_deliverables(
        user_prompt,
        input_path,
        flow,
        assistant_reply,
        enforce_prompt_intent,
    );
    if promised.is_empty() {
        return Vec::new();
    }

    let candidate_files = collect_changed_workspace_office_files(
        workspace,
        initial_workspace_files,
        touched_files,
        input_path,
    );
    validate_promised_against_files(workspace, &promised, &candidate_files)
}

/// Extracts promised `.docx` / `.xlsx` / `.pptx` deliverables for a Swarm subagent step.
pub fn extract_swarm_step_promised_office_deliverables(
    expected_outputs: &[String],
    assistant_reply: &str,
) -> PromisedOfficeDeliverables {
    let mut promised = PromisedOfficeDeliverables::default();
    for exp in expected_outputs {
        register_expected_office_token(exp, &mut promised);
    }
    for claimed in extract_claimed_office_filenames(assistant_reply) {
        if !promised
            .claimed_files
            .iter()
            .any(|c| c.eq_ignore_ascii_case(&claimed))
        {
            promised.claimed_files.push(claimed);
        }
    }
    promised
}

/// Evaluates the Deliverable Gate for a Swarm subagent step (`SwarmAgentNode`) before allowing
/// transition to `SwarmAgentStatus::Completed`.
pub fn evaluate_swarm_step_deliverable_gate(
    workspace: &Path,
    worker_artifacts: &[String],
    expected_outputs: &[String],
    assistant_reply: &str,
) -> Vec<VerificationIssue> {
    let promised =
        extract_swarm_step_promised_office_deliverables(expected_outputs, assistant_reply);

    // Also include any `.docx`/`.xlsx`/`.pptx` explicitly written in `worker_artifacts` so corrupt/stub
    // Office artifacts written by a swarm worker cannot bypass format QA even when `expected_outputs` was empty.
    let mut candidate_files: Vec<PathBuf> = Vec::new();
    let ws_canon = normalize_absolute_path(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let inputs_dir = ws_canon.join("inputs");

    for art in worker_artifacts {
        let p = resolve_in_ws(workspace, art);
        let norm = normalize_absolute_path(&p).unwrap_or(p);
        if norm.starts_with(&inputs_dir) {
            continue;
        }
        if is_office_path(&norm) && !candidate_files.contains(&norm) {
            candidate_files.push(norm);
        }
    }
    for ws_office in walk_workspace_office_files(workspace, None) {
        if !candidate_files.contains(&ws_office) {
            candidate_files.push(ws_office);
        }
    }

    let mut issues = if promised.is_empty() {
        Vec::new()
    } else {
        validate_promised_against_files(workspace, &promised, &candidate_files)
    };

    // Run format QA on every Office artifact explicitly written inside workspace (excluding `inputs/`).
    let explicit_office_artifacts: Vec<String> = worker_artifacts
        .iter()
        .filter_map(|a| resolve_deliverable_in_ws(workspace, a))
        .filter(|p| p.is_file() && is_office_path(p))
        .map(|p| p.to_string_lossy().to_string())
        .collect();
    for qa_issue in verify_files(&explicit_office_artifacts) {
        if !issues
            .iter()
            .any(|existing| existing.file_path == qa_issue.file_path && existing.message == qa_issue.message)
        {
            issues.push(qa_issue);
        }
    }

    issues
}

fn validate_promised_against_files(
    workspace: &Path,
    promised: &PromisedOfficeDeliverables,
    candidate_files: &[PathBuf],
) -> Vec<VerificationIssue> {
    let mut issues = Vec::new();
    let mut files_to_qa: Vec<String> = Vec::new();

    // 1. Check explicit expected filenames.
    for exp in &promised.expected_files {
        let exp_base = Path::new(exp)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(exp.as_str());
        let ext = office_ext_of(Path::new(exp)).unwrap_or_default();
        let (builder, auditor) = builder_and_auditor_for_ext(&ext);

        let matched = resolve_deliverable_in_ws(workspace, exp)
            .filter(|direct| direct.is_file() && fs::metadata(direct).is_ok_and(|m| m.len() > 0))
            .or_else(|| {
                candidate_files
                    .iter()
                    .find(|p| {
                        p.is_file()
                            && fs::metadata(p).is_ok_and(|m| m.len() > 0)
                            && p.file_name()
                                .and_then(|n| n.to_str())
                                .is_some_and(|n| n.eq_ignore_ascii_case(exp_base))
                    })
                    .cloned()
            });

        match matched {
            Some(path) => {
                let s = path.to_string_lossy().to_string();
                if !files_to_qa.contains(&s) {
                    files_to_qa.push(s);
                }
            }
            None => {
                issues.push(VerificationIssue {
                    file_path: workspace.join(exp).to_string_lossy().to_string(),
                    message: format!(
                        "Deliverable Gate blocked completion: promised `.{ext}` file `{exp}` does not exist on disk (or is 0 bytes). Create it now using `{builder}` and verify with `{auditor}`."
                    ),
                });
            }
        }
    }

    // 2. Check files affirmatively claimed as created/saved by the assistant.
    for claimed in &promised.claimed_files {
        let claimed_base = Path::new(claimed)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(claimed.as_str());
        if promised.expected_files.iter().any(|e| {
            Path::new(e)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(e.as_str())
                .eq_ignore_ascii_case(claimed_base)
        }) {
            continue;
        }
        let ext = office_ext_of(Path::new(claimed)).unwrap_or_default();
        let (builder, auditor) = builder_and_auditor_for_ext(&ext);
        let matched = resolve_deliverable_in_ws(workspace, claimed)
            .filter(|direct| direct.is_file() && fs::metadata(direct).is_ok_and(|m| m.len() > 0))
            .or_else(|| {
                candidate_files
                    .iter()
                    .find(|p| {
                        p.is_file()
                            && fs::metadata(p).is_ok_and(|m| m.len() > 0)
                            && p.file_name()
                                .and_then(|n| n.to_str())
                                .is_some_and(|n| n.eq_ignore_ascii_case(claimed_base))
                    })
                    .cloned()
            });
        match matched {
            Some(path) => {
                let s = path.to_string_lossy().to_string();
                if !files_to_qa.contains(&s) {
                    files_to_qa.push(s);
                }
            }
            None => {
                issues.push(VerificationIssue {
                    file_path: workspace.join(claimed).to_string_lossy().to_string(),
                    message: format!(
                        "Deliverable Gate blocked fake completion: response claimed `{claimed}` was saved, but no non-empty `{claimed}` exists in `{}`. Call `{builder}` and verify with `{auditor}`.",
                        workspace.display()
                    ),
                });
            }
        }
    }

    // 3. Check required Office format extensions (`docx`, `xlsx`, `pptx`).
    for ext in &promised.required_extensions {
        let matching: Vec<&PathBuf> = candidate_files
            .iter()
            .filter(|p| {
                p.is_file()
                    && fs::metadata(p).is_ok_and(|m| m.len() > 0)
                    && office_ext_of(p).as_deref() == Some(ext.as_str())
            })
            .collect();
        if matching.is_empty() {
            let already_flagged = issues.iter().any(|i| {
                Path::new(&i.file_path)
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case(ext))
            });
            if !already_flagged {
                let (builder, auditor) = builder_and_auditor_for_ext(ext);
                issues.push(VerificationIssue {
                    file_path: workspace
                        .join(format!("deliverable.{ext}"))
                        .to_string_lossy()
                        .to_string(),
                    message: format!(
                        "Deliverable Gate blocked completion: task requires a `.{ext}` deliverable, but no `.{ext}` file was created in `{}`. Build it using `{builder}` and verify with `{auditor}`.",
                        workspace.display()
                    ),
                });
            }
        } else {
            for p in matching {
                let s = p.to_string_lossy().to_string();
                if !files_to_qa.contains(&s) {
                    files_to_qa.push(s);
                }
            }
        }
    }

    // 4. Run full format QA (`verify_files`: OOXML structure, body completeness, placeholder detection,
    //    `doc__xlsx_audit`, and `doc__pptx_inventory`) on every matched Office deliverable.
    for qa_issue in verify_files(&files_to_qa) {
        if !issues
            .iter()
            .any(|existing| existing.file_path == qa_issue.file_path && existing.message == qa_issue.message)
        {
            issues.push(qa_issue);
        }
    }

    issues
}

fn collect_changed_workspace_office_files(
    workspace: &Path,
    initial_workspace_files: &BTreeMap<PathBuf, (u64, Option<SystemTime>)>,
    touched_files: &[String],
    input_path: Option<&str>,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let ws_canon = normalize_absolute_path(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let inputs_dir = ws_canon.join("inputs");
    let input_canon = input_path.and_then(|p| normalize_absolute_path(Path::new(p)).ok());

    for raw in touched_files {
        let p = Path::new(raw);
        let norm = normalize_absolute_path(p).unwrap_or_else(|_| p.to_path_buf());
        if norm.starts_with(&inputs_dir)
            || input_canon.as_ref().is_some_and(|ic| ic == &norm)
        {
            continue;
        }
        if is_office_path(&norm) && norm.is_file() && !out.contains(&norm) {
            out.push(norm);
        }
    }

    for p in walk_workspace_office_files(workspace, input_canon.as_deref()) {
        let unchanged = initial_workspace_files
            .get(&p)
            .or_else(|| {
                // Also check non-canonicalized initial key if any
                initial_workspace_files
                    .iter()
                    .find(|(k, _)| normalize_absolute_path(k).ok().as_ref() == Some(&p))
                    .map(|(_, v)| v)
            })
            .is_some_and(|&(len0, mtime0)| {
                fs::metadata(&p)
                    .ok()
                    .is_some_and(|m| m.len() == len0 && m.modified().ok() == mtime0)
            });
        if !unchanged && !out.contains(&p) {
            out.push(p);
        }
    }

    out
}

fn walk_workspace_office_files(workspace: &Path, input_canon: Option<&Path>) -> Vec<PathBuf> {
    fn rec(dir: &Path, input_canon: Option<&Path>, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            let name_lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if p.is_dir() {
                if matches!(
                    name_lower.as_str(),
                    "inputs" | ".previews" | ".tool_images" | ".git"
                ) {
                    continue;
                }
                rec(&p, input_canon, out);
            } else if p.is_file() && is_office_path(&p) {
                let norm = normalize_absolute_path(&p).unwrap_or(p);
                if input_canon.is_some_and(|ic| ic == norm) {
                    continue;
                }
                if !out.contains(&norm) {
                    out.push(norm);
                }
            }
        }
    }

    let mut out = Vec::new();
    if workspace.is_dir() {
        rec(workspace, input_canon, &mut out);
    }
    out
}

fn resolve_in_ws(workspace: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw.trim());
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        workspace.join(p)
    }
}

/// Resolves `raw` only if it stays strictly inside `workspace` and outside `workspace/inputs/*`.
fn resolve_deliverable_in_ws(workspace: &Path, raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let raw_path = Path::new(trimmed);
    if raw_path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return None;
    }
    let ws_canon = normalize_absolute_path(workspace).ok()?;
    let inputs_dir = ws_canon.join("inputs");
    let candidate = resolve_in_ws(&ws_canon, trimmed);
    let norm = normalize_absolute_path(&candidate).ok()?;
    if !norm.starts_with(&ws_canon) || norm.starts_with(&inputs_dir) {
        return None;
    }
    Some(norm)
}

fn office_ext_of(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    OFFICE_EXTENSIONS
        .contains(&ext.as_str())
        .then_some(ext)
}

fn is_office_path(path: &Path) -> bool {
    office_ext_of(path).is_some()
}

fn register_expected_office_token(raw: &str, out: &mut PromisedOfficeDeliverables) {
    for piece in raw.split_whitespace() {
        let cleaned = piece
            .trim_matches(|c: char| {
                matches!(
                    c,
                    '`' | '"' | '\'' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | ':'
                )
            })
            .trim_end_matches('.');
        if cleaned.is_empty()
            || cleaned.starts_with("inputs/")
            || cleaned.starts_with("inputs\\")
        {
            continue;
        }
        if let Some(ext) = office_ext_of(Path::new(cleaned)) {
            out.required_extensions.insert(ext);
            if !cleaned.contains('*')
                && !out
                    .expected_files
                    .iter()
                    .any(|e| e.eq_ignore_ascii_case(cleaned))
            {
                out.expected_files.push(cleaned.to_string());
            }
        }
    }
}

/// Detects `.docx`, `.xlsx`, `.pptx` formats that the user explicitly asked to CREATE/SAVE/EXPORT
/// (never triggering on read/summarize/inspect requests or prompts with no creation verb).
pub fn detect_prompt_created_office_extensions(
    user_prompt: &str,
    input_path: Option<&str>,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if !crate::prompt_requires_file_or_image_output(user_prompt) {
        let folded_check = fold_vietnamese_ascii(user_prompt);
        let has_office_create_phrase = [
            "soan bao cao la file docx",
            "xuat ra file bao cao docx",
            "xuat file docx",
            "tao file docx",
            "xuat file word",
            "tao file word",
            "tao file xlsx",
            "xuat file xlsx",
            "xuat file excel",
            "tao file excel",
            "tao file pptx",
            "xuat file pptx",
            "xuat file powerpoint",
            "tao file powerpoint",
            "xuat file pdf",
            "tao file pdf",
            "xuat file dxf",
            "xuat file dwg",
            "chuyen sang dwg",
            "pdf sang dwg",
        ]
        .iter()
        .any(|p| folded_check.contains(p));
        if !has_office_create_phrase {
            return out;
        }
    }

    let folded = fold_vietnamese_ascii(user_prompt);
    let input_ext = input_path
        .and_then(|p| Path::new(p).extension())
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());

    // Read-only guard: if the prompt is purely reading/summarizing an attached file without
    // explicit export/create/write cues for that format, do not treat the input format as an output.
    // Only strong, explicit file-output cues are enforced (e.g. `.docx`, `file docx`, `xuat word`);
    // generic phrases like "báo cáo Word" stay advisory (routing only) to avoid false blocking.
    let is_docx_output = [
        ".docx",
        "file docx",
        "bao cao docx",
        "xuat docx",
        "ra file docx",
        "la file docx",
        "file word",
        "xuat word",
    ]
    .iter()
    .any(|kw| folded.contains(kw))
        && !(input_ext.as_deref() == Some("docx") && !has_explicit_export_cue(&folded, "docx", "word"));

    let is_xlsx_output = [
        ".xlsx",
        "file xlsx",
        "bang xlsx",
        "xuat xlsx",
        "file excel",
        "xuat excel",
    ]
    .iter()
    .any(|kw| folded.contains(kw))
        && !(input_ext.as_deref() == Some("xlsx") && !has_explicit_export_cue(&folded, "xlsx", "excel"));

    let is_pptx_output = [
        ".pptx",
        "file pptx",
        "xuat pptx",
        "file powerpoint",
        "xuat powerpoint",
    ]
    .iter()
    .any(|kw| folded.contains(kw))
        && !(input_ext.as_deref() == Some("pptx") && !has_explicit_export_cue(&folded, "pptx", "powerpoint"));

    let is_pdf_output = [
        "file pdf",
        "xuat pdf",
        "tao pdf",
        "gop pdf",
        "tach pdf",
        "save pdf",
        "export pdf",
        "create pdf",
    ]
    .iter()
    .any(|kw| folded.contains(kw))
        && !(input_ext.as_deref() == Some("pdf") && !has_explicit_export_cue(&folded, "pdf", "pdf"));

    let is_dxf_output = [".dxf", "file dxf", "xuat dxf", "export dxf"]
        .iter()
        .any(|kw| folded.contains(kw))
        && !(input_ext.as_deref() == Some("dxf") && !has_explicit_export_cue(&folded, "dxf", "dxf"));

    let input_is_dwg = input_ext.as_deref() == Some("dwg")
        || input_path.is_some_and(|p| p.to_ascii_lowercase().contains(".dwg"));
    let is_dwg_output = [".dwg", "file dwg", "xuat dwg", "export dwg", "sang dwg", "to dwg"]
        .iter()
        .any(|kw| folded.contains(kw))
        && !(input_is_dwg && !has_explicit_export_cue(&folded, "dwg", "dwg"));

    let is_svg_output = ["file svg", "xuat svg", "tao svg", "save svg", "export svg"]
        .iter()
        .any(|kw| folded.contains(kw))
        && !(input_ext.as_deref() == Some("svg") && !has_explicit_export_cue(&folded, "svg", "svg"));

    if is_docx_output {
        out.insert("docx".to_string());
    }
    if is_xlsx_output {
        out.insert("xlsx".to_string());
    }
    if is_pptx_output {
        out.insert("pptx".to_string());
    }
    if is_pdf_output {
        out.insert("pdf".to_string());
    }
    if is_dxf_output {
        out.insert("dxf".to_string());
    }
    if is_dwg_output {
        out.insert("dwg".to_string());
    }
    if is_svg_output {
        out.insert("svg".to_string());
    }
    out
}

fn has_explicit_export_cue(folded: &str, ext: &str, app_word: &str) -> bool {
    [
        format!("tao {ext}"),
        format!("tao file {ext}"),
        format!("luu {ext}"),
        format!("xuat {ext}"),
        format!("ghi {ext}"),
        format!("save {ext}"),
        format!("create {ext}"),
        format!("export {ext}"),
        format!("bao cao {app_word}"),
        format!("xuat {app_word}"),
        format!("tao file {app_word}"),
    ]
    .iter()
    .any(|p| folded.contains(p.as_str()))
        || extract_prompt_output_office_filenames(folded, None)
            .iter()
            .any(|f| f.to_ascii_lowercase().ends_with(&format!(".{ext}")))
}

fn extract_prompt_output_office_filenames(
    user_prompt: &str,
    input_path: Option<&str>,
) -> Vec<String> {
    if !crate::prompt_requires_file_or_image_output(user_prompt) {
        return Vec::new();
    }
    let input_base = input_path
        .and_then(|p| Path::new(p).file_name())
        .and_then(|n| n.to_str())
        .map(|s| s.to_ascii_lowercase());

    // Strip any `[Tệp đính kèm ...]` attachment annotation suffix injected by chat UI.
    let main_prompt = user_prompt
        .split("[Tệp đính kèm")
        .next()
        .unwrap_or(user_prompt);

    let mut out = Vec::new();
    for raw_tok in main_prompt.split_whitespace() {
        let cleaned = raw_tok
            .trim_matches(|c: char| {
                matches!(
                    c,
                    '`' | '"' | '\'' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | ':' | '!' | '?'
                )
            })
            .trim_end_matches('.');
        if cleaned.len() <= 4 || cleaned.contains("://") || cleaned.contains('\\') {
            continue;
        }
        if office_ext_of(Path::new(cleaned)).is_some() {
            let base = Path::new(cleaned)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(cleaned);
            if input_base
                .as_deref()
                .is_some_and(|ib| ib.eq_ignore_ascii_case(base))
            {
                continue;
            }
            if !out.iter().any(|x: &String| x.eq_ignore_ascii_case(base)) {
                out.push(base.to_string());
            }
        }
    }
    out
}

/// Extracts `.docx`, `.xlsx`, `.pptx` filenames that an assistant or swarm worker affirmatively
/// claimed it created, saved, wrote, or exported.
pub fn extract_claimed_office_filenames(reply: &str) -> Vec<String> {
    let mut out = Vec::new();
    let save_cues = [
        "da tao",
        "da luu",
        "da xuat",
        "da ghi",
        "hoan tat bao cao",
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
        "that bai",
        "loi ",
        "missing",
        "not found",
        "cannot ",
        "could not",
        "failed ",
        "unable to",
        "did not ",
    ];

    for line in reply.lines() {
        let folded = fold_vietnamese_ascii(line);
        if !save_cues.iter().any(|c| folded.contains(c)) {
            continue;
        }
        if neg_cues.iter().any(|n| folded.contains(n)) {
            continue;
        }
        for raw_tok in line.split_whitespace() {
            let cleaned = raw_tok
                .trim_matches(|c: char| {
                    matches!(
                        c,
                        '`' | '"' | '\'' | '*' | '(' | ')' | '[' | ']' | ',' | ';' | ':' | '!' | '?'
                    )
                })
                .trim_end_matches('.');
            if cleaned.len() <= 5 || cleaned.contains('*') {
                continue;
            }
            if office_ext_of(Path::new(cleaned)).is_some() {
                let base = Path::new(cleaned)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(cleaned)
                    .to_string();
                if !base.is_empty() && !out.iter().any(|x: &String| x.eq_ignore_ascii_case(&base)) {
                    out.push(base);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn write_raw_docx(path: &Path, paragraphs: &[&str]) {
        use std::io::Write;
        use zip::CompressionMethod;
        use zip::write::SimpleFileOptions;

        let file = fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zip.start_file("[Content_Types].xml", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#,
        )
        .unwrap();
        zip.start_file("_rels/.rels", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#,
        )
        .unwrap();
        let mut xml = String::from(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        );
        for p in paragraphs {
            let esc = p
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            xml.push_str(&format!("<w:p><w:r><w:t>{esc}</w:t></w:r></w:p>"));
        }
        xml.push_str("</w:body></w:document>");
        zip.start_file("word/document.xml", opts).unwrap();
        zip.write_all(xml.as_bytes()).unwrap();
        zip.finish().unwrap();
    }

    #[test]
    fn deliverable_gate_blocks_missing_and_placeholder_docx_and_allows_real_docx() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path();

        // 1. Missing promised `.docx` -> blocked!
        let missing_issues = evaluate_job_deliverable_gate(
            ws,
            &BTreeMap::new(),
            &[],
            "Soạn báo cáo phân tích vĩ mô và xuất file BaoCaoViMo.docx",
            None,
            None,
            "Tôi đã tạo và lưu BaoCaoViMo.docx thành công.",
            true,
        );
        assert!(
            !missing_issues.is_empty(),
            "fake completion without BaoCaoViMo.docx on disk must be blocked"
        );
        assert!(missing_issues[0].message.contains("doc__markdown_to_docx"));

        // 2. Stub `.docx` containing `"chưa có dữ liệu công bố"` -> blocked by format QA!
        let stub_path = ws.join("BaoCaoViMo.docx");
        write_raw_docx(
            &stub_path,
            &["Báo cáo vĩ mô", "1. Tóm tắt: chưa có dữ liệu công bố"],
        );
        let stub_issues = evaluate_job_deliverable_gate(
            ws,
            &BTreeMap::new(),
            &[stub_path.to_string_lossy().to_string()],
            "Soạn báo cáo phân tích vĩ mô và xuất file BaoCaoViMo.docx",
            None,
            None,
            "Đã lưu BaoCaoViMo.docx.",
            true,
        );
        assert!(
            !stub_issues.is_empty(),
            "stub .docx with 'chưa có dữ liệu công bố' must fail format QA"
        );

        // 3. Complete real `.docx` -> passes cleanly!
        crate::md_to_docx::convert_markdown_to_docx(
            "# Báo cáo vĩ mô Việt Nam Q4/2026\n\nTăng trưởng GDP quý 4 đạt 7,12%, CPI kiểm soát ở mức 2,85% và tỷ giá USD/VND ổn định quanh 25.380 đồng.\n",
            &stub_path,
            &Default::default(),
        )
        .unwrap();
        let ok_issues = evaluate_job_deliverable_gate(
            ws,
            &BTreeMap::new(),
            &[stub_path.to_string_lossy().to_string()],
            "Soạn báo cáo phân tích vĩ mô và xuất file BaoCaoViMo.docx",
            None,
            None,
            "Đã lưu BaoCaoViMo.docx.",
            true,
        );
        assert!(
            ok_issues.is_empty(),
            "valid complete .docx should pass deliverable gate, got: {ok_issues:?}"
        );
    }

    #[test]
    fn read_or_routing_only_prompts_do_not_false_positive_deliverable_gate() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path();

        let read_only = evaluate_job_deliverable_gate(
            ws,
            &BTreeMap::new(),
            &[],
            "Đọc và tóm tắt các tài liệu Office trong workspace",
            Some("bao_cao.docx"),
            None,
            "Đã tóm tắt xong cả 3 tài liệu.",
            true,
        );
        assert!(read_only.is_empty());

        let non_create = evaluate_job_deliverable_gate(
            ws,
            &BTreeMap::new(),
            &[],
            "Chèn bảng vào bao_cao.docx và tính hàm VLOOKUP trong bang_tinh.xlsx",
            None,
            None,
            "Completed multi-domain routing check.",
            true,
        );
        assert!(non_create.is_empty());

        // Paths outside workspace or inside `inputs/` must never satisfy a deliverable expectation.
        let outside_docx = tmp.path().join("outside_ws.docx");
        let child_ws = ws.join("sub_ws");
        fs::create_dir_all(child_ws.join("inputs")).unwrap();
        crate::md_to_docx::convert_markdown_to_docx(
            "# Outside\n\nReal body text outside workspace.\n",
            &outside_docx,
            &Default::default(),
        )
        .unwrap();
        let staged_input = child_ws.join("inputs").join("staged.docx");
        crate::md_to_docx::convert_markdown_to_docx(
            "# Staged Input\n\nReal body text inside inputs dir.\n",
            &staged_input,
            &Default::default(),
        )
        .unwrap();

        let escape_issues = evaluate_swarm_step_deliverable_gate(
            &child_ws,
            &[],
            &["../outside_ws.docx".to_string(), staged_input.to_string_lossy().to_string()],
            "Đã lưu ../outside_ws.docx.",
        );
        assert!(
            !escape_issues.is_empty(),
            "outside-workspace or inputs/ files must never satisfy deliverable gate"
        );
    }

    #[test]
    fn deliverable_gate_covers_pdf_dxf_dwg_and_prioritizes_tier2_doc_tools() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path();

        // Priority tools include Tier-1 + Tier-2 patchers and PDF fast-path
        let tools = priority_doc_tools_for_intent(
            "Update report.docx, model.xlsx, deck.pptx and convert drawing.pdf to out.dwg",
            &["word".into(), "grid".into(), "deck".into(), "pdf".into()],
            &[],
        );
        let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
        for expected in [
            "doc__markdown_to_docx",
            "doc__docx_patch",
            "doc__spec_to_xlsx",
            "doc__xlsx_patch",
            "doc__outline_to_pptx",
            "doc__pptx_patch",
            "doc__pdf_extract",
            "doc__pdf_transform",
        ] {
            assert!(
                names.contains(&expected),
                "expected `{expected}` in priority tools, got: {names:?}"
            );
        }

        // Missing `.dwg` deliverable is blocked by gate
        let missing = evaluate_swarm_step_deliverable_gate(
            ws,
            &[],
            &["floorplan.dwg".to_string()],
            "Đã xuất floorplan.dwg.",
        );
        assert!(!missing.is_empty(), "missing .dwg must block deliverable gate");

        // Valid `.dwg` satisfies gate
        let dwg = ws.join("floorplan.dwg");
        fs::write(&dwg, b"AC1032\x00\x00\x00\x00valid_cad_payload").unwrap();
        let ok = evaluate_swarm_step_deliverable_gate(
            ws,
            &[dwg.to_string_lossy().to_string()],
            &["floorplan.dwg".to_string()],
            "Đã xuất floorplan.dwg.",
        );
        assert!(ok.is_empty(), "valid .dwg should pass deliverable gate: {ok:?}");
    }
}
