use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use agent_mcp::McpToolAnnotations;
use agent_storage::normalize_absolute_path;
use agent_types::PermissionTier;
use serde_json::Value;

pub const PATH_ARG_KEYS: &[&str] = &[
    "path",
    "output",
    "file",
    "table_path",
    "out",
    "out_dir",
    "dir",
    "folder",
    "location",
    "image",
    "root",
    "poster",
    "original",
    "template",
    "dictionariesFolder",
    "customDictionary",
    "userTemplatesFolder",
    "input",
    "source",
    "src",
    "dest",
    "destination",
    "target",
    "filename",
    "file_path",
    "filepath",
    "output_path",
    "out_path",
    "save_path",
    "pdf_path",
    "csv_path",
    "doc_path",
];

const ARRAY_PATH_KEYS: &[&str] = &["paths", "directories", "files"];
const OUTPUT_ONLY_KEYS: &[&str] = &[
    "output",
    "out",
    "out_dir",
    "dir",
    "folder",
    "location",
    "dest",
    "destination",
    "target",
    "output_path",
    "out_path",
    "save_path",
];
const DIR_OUTPUT_KEYS: &[&str] = &["out_dir", "dir", "folder", "location"];
const READ_ONLY_KEYS: &[&str] = &[
    "image",
    "root",
    "poster",
    "original",
    "template",
    "directories",
    "table_path",
    "dictionariesFolder",
    "customDictionary",
    "userTemplatesFolder",
    "input",
    "source",
    "src",
];

#[derive(Debug, Clone)]
pub struct PolicyEngine {
    global_tiers: BTreeMap<String, PermissionTier>,
    flow_tiers: BTreeMap<String, PermissionTier>,
    business_servers: BTreeSet<String>,
    tool_annotations: BTreeMap<String, McpToolAnnotations>,
    allow_external_read: bool,
    allowed_read_dirs: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    Allow,
    SnapshotThenAllow { paths: Vec<PathBuf> },
    RequireApproval { reason: String, tainted_guard: bool },
    Denied { reason: String },
}

impl PolicyEngine {
    pub fn new(
        global_tiers: BTreeMap<String, PermissionTier>,
        flow_tiers: BTreeMap<String, PermissionTier>,
    ) -> Self {
        Self {
            global_tiers,
            flow_tiers,
            business_servers: BTreeSet::new(),
            tool_annotations: BTreeMap::new(),
            allow_external_read: false,
            allowed_read_dirs: Vec::new(),
        }
    }

    pub fn with_business_servers(
        global_tiers: BTreeMap<String, PermissionTier>,
        flow_tiers: BTreeMap<String, PermissionTier>,
        business_servers: BTreeSet<String>,
    ) -> Self {
        Self {
            global_tiers,
            flow_tiers,
            business_servers,
            tool_annotations: BTreeMap::new(),
            allow_external_read: false,
            allowed_read_dirs: Vec::new(),
        }
    }

    pub fn with_read_policy(
        mut self,
        allow_external_read: bool,
        allowed_read_dirs: Vec<PathBuf>,
    ) -> Self {
        self.allow_external_read = allow_external_read;
        self.allowed_read_dirs = allowed_read_dirs
            .into_iter()
            .map(|p| normalize_absolute_path(&p).unwrap_or(p))
            .collect();
        self
    }

    pub fn with_tool_annotations(
        mut self,
        annotations: BTreeMap<String, McpToolAnnotations>,
    ) -> Self {
        self.tool_annotations = annotations;
        self
    }

    fn override_tier(&self, tool_name: &str) -> Option<PermissionTier> {
        if let Some(tier) = self.flow_tiers.get(tool_name) {
            return Some(*tier);
        }
        if let Some(tier) = self.global_tiers.get(tool_name) {
            return Some(*tier);
        }
        for (pattern, tier) in self.flow_tiers.iter().chain(self.global_tiers.iter()) {
            if let Some(suffix) = pattern.strip_prefix('*')
                && tool_name.ends_with(suffix)
            {
                return Some(*tier);
            }
        }
        None
    }

    pub fn classify(&self, tool_name: &str) -> PermissionTier {
        if let Some(tier) = self.override_tier(tool_name) {
            return tier;
        }
        self.classify_base(tool_name, None)
    }

    pub fn classify_with_args(&self, tool_name: &str, args: &Value) -> PermissionTier {
        if is_meta_executor(tool_name) {
            let inner = self.classify_meta_executor(tool_name, args);
            if let Some(ov) = self.override_tier(tool_name) {
                return if ov == PermissionTier::Disabled {
                    PermissionTier::Disabled
                } else {
                    max_tier(ov, inner)
                };
            }
            return inner;
        }
        if let Some(tier) = self.override_tier(tool_name) {
            return tier;
        }
        self.classify_base(tool_name, Some(args))
    }

    fn classify_base(&self, tool_name: &str, args: Option<&Value>) -> PermissionTier {
        if matches!(
            tool_name,
            "scratch__read_chunk" | "file__inspect" | "file__read_chunk"
        ) {
            return PermissionTier::ReadOnly;
        }
        if tool_name == "board__create_task" {
            return PermissionTier::DraftWrite;
        }

        let (server, raw_tool) = tool_name
            .split_once("__")
            .map(|(s, t)| (s, t.to_ascii_lowercase()))
            .unwrap_or(("", tool_name.to_ascii_lowercase()));

        // Meta-executors: inspect inner commands/tools when args are supplied;
        // fail safe as DraftWrite when args are absent.
        if is_meta_executor(tool_name) {
            return match args {
                Some(a) => self.classify_meta_executor(tool_name, a),
                None => PermissionTier::DraftWrite,
            };
        }

        // Explicit Tier 3 ExternalSideEffect tools
        if (server == "mail" && is_mail_external_verb(&raw_tool))
            || tool_name == "pdf__doc_print"
            || raw_tool.contains("delete")
            || matches!(
                tool_name,
                "pdf__js_run" | "pdf__js_event" | "pdf__link_run_javascript"
            )
        {
            return PermissionTier::ExternalSideEffect;
        }

        // Conditional tools: cad__render writes to disk only when `path` is provided
        if tool_name == "cad__render" {
            return match args {
                Some(a) if has_non_empty_str(a, "path") => PermissionTier::DraftWrite,
                Some(_) => PermissionTier::ReadOnly,
                None => PermissionTier::DraftWrite,
            };
        }

        // Explicit non-ReadOnly traps (even if MCP annotations claim readOnlyHint=true or verb looks benign)
        if is_non_readonly_trap(tool_name, &raw_tool) {
            return if self.business_servers.contains(server) {
                PermissionTier::ExternalSideEffect
            } else {
                PermissionTier::DraftWrite
            };
        }

        if is_true_readonly_tool(tool_name, &raw_tool, self.tool_annotations.get(tool_name)) {
            return PermissionTier::ReadOnly;
        }

        // External Business MCP write/mutate tools default to Tier 3 ExternalSideEffect.
        if self.business_servers.contains(server) {
            PermissionTier::ExternalSideEffect
        } else {
            PermissionTier::DraftWrite
        }
    }

    fn classify_meta_executor(&self, tool_name: &str, args: &Value) -> PermissionTier {
        match tool_name {
            "word__execute"
            | "grid__execute_command"
            | "deck__run_command"
            | "fig__run_command"
            | "cad__execute" => {
                let server = tool_name.split_once("__").map(|(s, _)| s).unwrap_or("");
                let cmd = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
                classify_internal_command(server, cmd)
            }
            "word__batch" | "deck__batch" | "fig__batch" => {
                let server = tool_name.split_once("__").map(|(s, _)| s).unwrap_or("");
                let Some(arr) = args.get("commands").and_then(|v| v.as_array()) else {
                    return PermissionTier::DraftWrite;
                };
                if arr.is_empty() {
                    return PermissionTier::DraftWrite;
                }
                let mut worst = PermissionTier::ReadOnly;
                for item in arr {
                    let cmd = item.get("command").and_then(|v| v.as_str()).unwrap_or("");
                    worst = max_tier(worst, classify_internal_command(server, cmd));
                }
                worst
            }
            "pdf__command_run" => {
                let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
                if id.is_empty() {
                    return PermissionTier::DraftWrite;
                }
                let inner_name = format!("pdf__{id}");
                let inner_args = args.get("params").unwrap_or(&Value::Null);
                self.classify_with_args(&inner_name, inner_args)
            }
            "pdf__command_batch" => {
                let Some(arr) = args.get("steps").and_then(|v| v.as_array()) else {
                    return PermissionTier::DraftWrite;
                };
                if arr.is_empty() {
                    return PermissionTier::DraftWrite;
                }
                let mut worst = PermissionTier::ReadOnly;
                for item in arr {
                    let id = item
                        .get("id")
                        .or_else(|| item.get("command"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if id.is_empty() {
                        worst = max_tier(worst, PermissionTier::DraftWrite);
                        continue;
                    }
                    let inner_name = format!("pdf__{id}");
                    let inner_args = item.get("params").unwrap_or(&Value::Null);
                    worst = max_tier(worst, self.classify_with_args(&inner_name, inner_args));
                }
                worst
            }
            "pdf__tool_call" => {
                let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("");
                if name.is_empty() {
                    return PermissionTier::DraftWrite;
                }
                let inner_name = format!("pdf__{name}");
                let inner_args = args.get("arguments").unwrap_or(&Value::Null);
                self.classify_with_args(&inner_name, inner_args)
            }
            "craft__craft_call_tool" => {
                let app = args.get("app").and_then(|v| v.as_str()).unwrap_or("");
                let tool = args.get("tool").and_then(|v| v.as_str()).unwrap_or("");
                if app.is_empty() || tool.is_empty() {
                    return PermissionTier::DraftWrite;
                }
                let norm_app = normalize_craft_app_name(app);
                let inner_name = format!("{norm_app}__{tool}");
                let inner_args = args.get("arguments").unwrap_or(&Value::Null);
                self.classify_with_args(&inner_name, inner_args)
            }
            "cad__command_line" | "cad__script" => {
                let text = args
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if text
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
                    .any(|tok| matches!(tok, "appload" | "-appload"))
                {
                    PermissionTier::ExternalSideEffect
                } else {
                    PermissionTier::DraftWrite
                }
            }
            _ => PermissionTier::DraftWrite,
        }
    }

    pub fn evaluate(
        &self,
        tool_name: &str,
        args: &Value,
        workspace: &Path,
        allowed_input: Option<&Path>,
        tainted: bool,
    ) -> std::result::Result<(PolicyDecision, Value), String> {
        let tier = self.classify_with_args(tool_name, args);
        if tier == PermissionTier::Disabled {
            return Ok((
                PolicyDecision::Denied {
                    reason: format!("Tool `{tool_name}` is Disabled by Policy Engine"),
                },
                args.clone(),
            ));
        }

        let (paths, normalized_args) = extract_and_validate_paths_for_tool(
            tool_name,
            args,
            workspace,
            allowed_input,
            tier,
            self.allow_external_read,
            &self.allowed_read_dirs,
        )?;

        let decision = match tier {
            PermissionTier::ReadOnly => PolicyDecision::Allow,
            PermissionTier::DraftWrite => PolicyDecision::SnapshotThenAllow { paths },
            PermissionTier::ExternalSideEffect => {
                let reason = if tainted {
                    format!(
                        "TAINTED INPUT GUARD: Job contains untrusted external data and attempted Tier 3 action `{tool_name}`"
                    )
                } else {
                    format!(
                        "Tier 3 ExternalSideEffect action `{tool_name}` requires human approval"
                    )
                };
                PolicyDecision::RequireApproval {
                    reason,
                    tainted_guard: tainted,
                }
            }
            PermissionTier::Disabled => unreachable!("handled above"),
        };
        Ok((decision, normalized_args))
    }
}

fn max_tier(a: PermissionTier, b: PermissionTier) -> PermissionTier {
    let rank = |t: PermissionTier| match t {
        PermissionTier::ReadOnly => 0,
        PermissionTier::DraftWrite => 1,
        PermissionTier::ExternalSideEffect => 2,
        PermissionTier::Disabled => 3,
    };
    if rank(a) >= rank(b) { a } else { b }
}

fn normalize_craft_app_name(app: &str) -> String {
    let lower = app.trim().to_ascii_lowercase();
    let base = lower.strip_suffix("-cli").unwrap_or(&lower);
    match base {
        "wordcraft" | "word" => "word",
        "gridcraft" | "grid" => "grid",
        "deckcraft" | "deck" => "deck",
        "pdfcraft" | "pdf" => "pdf",
        "cadcraft" | "cad" => "cad",
        "figcraft" | "fig" => "fig",
        "mailcraft" | "mail" => "mail",
        "notecraft" | "note" => "note",
        "solidcraft" | "solid" => "solid",
        "photocraft" | "photo" => "photo",
        "vectorcraft" | "vector" => "vector",
        "filmcraft" | "film" => "film",
        other => other,
    }
    .to_string()
}

fn is_meta_executor(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "word__execute"
            | "word__batch"
            | "grid__execute_command"
            | "deck__run_command"
            | "deck__batch"
            | "fig__run_command"
            | "fig__batch"
            | "cad__execute"
            | "cad__command_line"
            | "cad__script"
            | "pdf__command_run"
            | "pdf__command_batch"
            | "pdf__tool_call"
            | "craft__craft_call_tool"
    )
}

fn classify_internal_command(server: &str, cmd: &str) -> PermissionTier {
    let lower = cmd.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return PermissionTier::DraftWrite;
    }
    if lower == "file.print"
        || lower == "file.delete"
        || lower == "doc.delete"
        || lower == "appload"
        || lower == "-appload"
        || lower.starts_with("zotero.")
        || lower.starts_with("plugin.install")
        || lower.starts_with("plugin.publish")
        || lower.starts_with("collab.")
    {
        return PermissionTier::ExternalSideEffect;
    }
    if (server == "fig"
        && matches!(
            lower.as_str(),
            "design.audit" | "design.rules" | "design.assert" | "comment.list"
        ))
        || lower.starts_with("view.")
        || lower.starts_with("inspect.")
        || lower.starts_with("query.")
        || lower.starts_with("list.")
        || lower.starts_with("get.")
        || matches!(lower.as_str(), "doc.info" | "doc.list" | "sheet.list" | "range.get")
    {
        return PermissionTier::ReadOnly;
    }
    PermissionTier::DraftWrite
}

fn is_mail_external_verb(raw_tool: &str) -> bool {
    matches!(raw_tool, "send" | "reply" | "forward" | "send_draft")
        || raw_tool.starts_with("send_")
        || raw_tool.starts_with("reply_")
        || raw_tool.starts_with("forward_")
}

fn is_non_readonly_trap(tool_name: &str, raw_tool: &str) -> bool {
    if matches!(
        tool_name,
        "fig__export"
            | "grid__screenshot"
            | "pdf__measure_export"
            | "pdf__doc_compare_report"
            | "pdf__doc_compare_mark"
            | "pdf__page_extract"
            | "pdf__doc_revisions"
            | "pdf__doc_open_revision"
            | "deck__call_app"
    ) {
        return true;
    }

    // `*__open*` tools mutate session state (and read disk), never pure ReadOnly
    if raw_tool == "open" || raw_tool.starts_with("open_") || raw_tool.ends_with("_open") {
        return true;
    }

    // Any compound mutating verb (e.g. jira__get_and_update_issue, erp__validate_and_post)
    let mutating_tokens = [
        "save", "export", "write", "create", "update", "post", "edit", "set", "add", "insert",
        "remove", "delete", "apply", "fix", "convert", "reduce", "optimize", "split", "combine",
        "flatten", "redact", "sign", "import", "sync", "report", "mark", "send", "reply",
        "forward", "print", "cut", "crop", "resize", "adjust", "recolor", "outline", "undo",
        "redo", "select", "pointer", "click", "key", "type", "cancel", "close", "protect",
        "unprotect", "run", "execute", "batch",
    ];
    raw_tool
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| mutating_tokens.contains(&tok))
}

fn is_true_readonly_tool(
    tool_name: &str,
    raw_tool: &str,
    annotations: Option<&McpToolAnnotations>,
) -> bool {
    let exact_ro = matches!(
        raw_tool,
        "parity"
            | "printers"
            | "render_preview"
            | "render_page"
            | "render_slide"
            | "design_context"
            | "component_mappings"
            | "compare_design"
            | "screenshot"
            | "ui_inspect"
            | "inspect_ui"
            | "wait_for_changes"
            | "evaluate_formula"
            | "check_interference"
            | "mass_properties"
            | "ocr_status"
            | "ocr_words"
            | "print_readiness"
            | "print_color_profiles"
            | "printer_options"
            | "printer_papers"
            | "form_fields"
            | "form_actions"
            | "js_document_scripts"
            | "pdfa_verify"
            | "image_hit"
            | "page_images"
            | "text_word_count"
            | "text_extract"
            | "text_find"
            | "text_styles"
            | "text_lines"
            | "text_font_files"
            | "text_fonts"
            | "text_paragraphs"
            | "text_edit_layout"
            | "model_render"
            | "accessibility_review_load"
            | "accessibility_figures"
            | "accessibility_tags"
            | "accessibility_tag_content"
            | "accessibility_check"
            | "accessibility_find_untagged"
            | "accessibility_autotag_preview"
            | "doc_list"
            | "doc_info"
            | "doc_inspect"
            | "doc_hidden_info"
            | "doc_audit_redactions"
            | "doc_audit_space"
            | "doc_backdrops"
            | "doc_compare"
            | "extract_tables"
            | "extract"
            | "tool_search"
            | "command_list"
            | "list_commands"
            | "list_functions"
    );
    if exact_ro {
        return true;
    }

    let ro_prefixes = [
        "read_",
        "list_",
        "get_",
        "search_",
        "find_",
        "query_",
        "describe_",
        "fetch_",
        "inspect_",
        "check_",
        "probe_",
        "validate_",
        "analyze_",
        "compare_",
        "evaluate_",
        "craft_list_",
        "craft_find_",
        "craft_describe_",
    ];
    let exact_short = matches!(
        raw_tool,
        "read" | "list" | "get" | "search" | "find" | "query" | "inspect" | "probe" | "check"
    );
    if exact_short || ro_prefixes.iter().any(|p| raw_tool.starts_with(p)) {
        return true;
    }

    // Secondary fallback to MCP annotations if not a known trap/mutating tool
    if let Some(ann) = annotations
        && ann.read_only_hint == Some(true)
        && ann.destructive_hint != Some(true)
        && tool_name != "fig__export"
        && tool_name != "grid__screenshot"
    {
        return true;
    }

    false
}

fn has_non_empty_str(args: &Value, key: &str) -> bool {
    args.get(key)
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty())
}

pub fn extract_and_validate_paths(
    args: &Value,
    workspace: &Path,
    allowed_input: Option<&Path>,
    tier: PermissionTier,
) -> std::result::Result<(Vec<PathBuf>, Value), String> {
    extract_and_validate_paths_with_policy(args, workspace, allowed_input, tier, false, &[])
}

pub fn extract_and_validate_paths_with_policy(
    args: &Value,
    workspace: &Path,
    allowed_input: Option<&Path>,
    tier: PermissionTier,
    allow_external_read: bool,
    allowed_read_dirs: &[PathBuf],
) -> std::result::Result<(Vec<PathBuf>, Value), String> {
    extract_and_validate_paths_for_tool(
        "",
        args,
        workspace,
        allowed_input,
        tier,
        allow_external_read,
        allowed_read_dirs,
    )
}

struct ValidationCtx<'a> {
    ws_canon: &'a Path,
    input_canon: Option<&'a Path>,
    dirs_canon: &'a [PathBuf],
    allow_external_read: bool,
    snapshot_paths: Vec<PathBuf>,
}

pub fn extract_and_validate_paths_for_tool(
    tool_name: &str,
    args: &Value,
    workspace: &Path,
    allowed_input: Option<&Path>,
    tier: PermissionTier,
    allow_external_read: bool,
    allowed_read_dirs: &[PathBuf],
) -> std::result::Result<(Vec<PathBuf>, Value), String> {
    let ws_canon = normalize_absolute_path(workspace)
        .map_err(|e| format!("failed to canonicalize workspace: {e}"))?;
    let input_canon = allowed_input
        .map(normalize_absolute_path)
        .transpose()
        .map_err(|e| format!("failed to canonicalize input path: {e}"))?;
    let dirs_canon: Vec<PathBuf> = allowed_read_dirs
        .iter()
        .map(|d| normalize_absolute_path(d).unwrap_or_else(|_| d.clone()))
        .collect();

    let mut ctx = ValidationCtx {
        ws_canon: &ws_canon,
        input_canon: input_canon.as_deref(),
        dirs_canon: &dirs_canon,
        allow_external_read,
        snapshot_paths: Vec::new(),
    };

    let mut normalized = args.clone();
    validate_value_for_tool(tool_name, None, &mut normalized, tier, &mut ctx)?;
    Ok((ctx.snapshot_paths, normalized))
}

fn validate_value_for_tool(
    tool_name: &str,
    internal_cmd: Option<&str>,
    val: &mut Value,
    tier: PermissionTier,
    ctx: &mut ValidationCtx<'_>,
) -> std::result::Result<(), String> {
    let Some(obj) = val.as_object_mut() else {
        return Ok(());
    };

    // Handle meta-executors first so nested commands/arguments are normalized & validated.
    match tool_name {
        "word__execute"
        | "grid__execute_command"
        | "deck__run_command"
        | "fig__run_command"
        | "cad__execute" => {
            let cmd = obj
                .get("command")
                .and_then(|v| v.as_str())
                .map(str::to_owned);
            if let Some(params) = obj.get_mut("params") {
                let server = tool_name.split_once("__").map(|(s, _)| s).unwrap_or("");
                let sub_tool = cmd
                    .as_deref()
                    .map(|c| format!("{server}__{c}"))
                    .unwrap_or_else(|| tool_name.to_string());
                validate_value_for_tool(&sub_tool, cmd.as_deref(), params, tier, ctx)?;
            }
            return Ok(());
        }
        "word__batch" | "deck__batch" | "fig__batch" => {
            let server = tool_name.split_once("__").map(|(s, _)| s).unwrap_or("");
            if let Some(Value::Array(items)) = obj.get_mut("commands") {
                for item in items {
                    if let Some(item_obj) = item.as_object_mut() {
                        let cmd = item_obj
                            .get("command")
                            .and_then(|v| v.as_str())
                            .map(str::to_owned);
                        if let Some(params) = item_obj.get_mut("params") {
                            let sub_tool = cmd
                                .as_deref()
                                .map(|c| format!("{server}__{c}"))
                                .unwrap_or_else(|| tool_name.to_string());
                            validate_value_for_tool(&sub_tool, cmd.as_deref(), params, tier, ctx)?;
                        }
                    }
                }
            }
            return Ok(());
        }
        "pdf__command_run" => {
            let cmd = obj.get("id").and_then(|v| v.as_str()).map(str::to_owned);
            if let Some(params) = obj.get_mut("params") {
                let sub_tool = cmd
                    .as_deref()
                    .map(|c| format!("pdf__{c}"))
                    .unwrap_or_else(|| tool_name.to_string());
                validate_value_for_tool(&sub_tool, cmd.as_deref(), params, tier, ctx)?;
            }
            return Ok(());
        }
        "pdf__command_batch" => {
            if let Some(Value::Array(steps)) = obj.get_mut("steps") {
                for step in steps {
                    if let Some(step_obj) = step.as_object_mut() {
                        let cmd = step_obj
                            .get("id")
                            .or_else(|| step_obj.get("command"))
                            .and_then(|v| v.as_str())
                            .map(str::to_owned);
                        if let Some(params) = step_obj.get_mut("params") {
                            let sub_tool = cmd
                                .as_deref()
                                .map(|c| format!("pdf__{c}"))
                                .unwrap_or_else(|| tool_name.to_string());
                            validate_value_for_tool(&sub_tool, cmd.as_deref(), params, tier, ctx)?;
                        }
                    }
                }
            }
            return Ok(());
        }
        "pdf__tool_call" => {
            let inner = obj.get("name").and_then(|v| v.as_str()).map(str::to_owned);
            if let Some(arguments) = obj.get_mut("arguments") {
                let sub_tool = inner
                    .as_deref()
                    .map(|n| format!("pdf__{n}"))
                    .unwrap_or_else(|| tool_name.to_string());
                validate_value_for_tool(&sub_tool, inner.as_deref(), arguments, tier, ctx)?;
            }
            return Ok(());
        }
        "craft__craft_call_tool" => {
            let app = obj
                .get("app")
                .and_then(|v| v.as_str())
                .map(normalize_craft_app_name)
                .unwrap_or_default();
            let inner_tool = obj.get("tool").and_then(|v| v.as_str()).map(str::to_owned);
            if let Some(arguments) = obj.get_mut("arguments") {
                let sub_tool = match (app.is_empty(), inner_tool.as_deref()) {
                    (false, Some(t)) => format!("{app}__{t}"),
                    _ => tool_name.to_string(),
                };
                validate_value_for_tool(&sub_tool, inner_tool.as_deref(), arguments, tier, ctx)?;
            }
            return Ok(());
        }
        "cad__command_line" | "cad__script" => {
            if let Some(raw_text) = obj.get("text").and_then(|v| v.as_str()).map(str::to_owned) {
                let validated = validate_cad_script_paths(&raw_text, ctx)?;
                obj.insert("text".to_string(), Value::String(validated));
            }
            return Ok(());
        }
        _ => {}
    }

    let has_separate_output = OUTPUT_ONLY_KEYS
        .iter()
        .any(|k| obj.get(*k).and_then(|v| v.as_str()).is_some());
    let direction_val = obj
        .get("direction")
        .and_then(|v| v.as_str())
        .map(str::to_owned);

    // 1. Validate single string path keys
    for key in PATH_ARG_KEYS {
        // CRITICAL exemptions for non-filesystem `path` fields
        if *key == "path" && is_non_fs_path_field(tool_name, internal_cmd) {
            continue;
        }
        if let Some(raw_val) = obj.get(*key).and_then(|v| v.as_str()).map(str::to_owned) {
            if raw_val.trim().is_empty() {
                continue;
            }
            let is_read = is_key_read_arg(
                tool_name,
                internal_cmd,
                key,
                tier,
                has_separate_output,
                direction_val.as_deref(),
            );
            let is_dir_output = DIR_OUTPUT_KEYS.contains(key);
            let allow_fragment = is_doc_open_fragment_tool(tool_name, internal_cmd) && *key == "path";
            let norm = validate_and_normalize_single(
                key,
                &raw_val,
                is_read,
                is_dir_output,
                allow_fragment,
                ctx,
            )?;
            obj.insert((*key).to_string(), Value::String(norm));
        }
    }

    // 2. Validate array path keys (`paths[]`, `directories[]`, `files[]`)
    for key in ARRAY_PATH_KEYS {
        if let Some(Value::Array(arr)) = obj.get_mut(*key) {
            let is_read_array = *key == "directories"
                || (*key == "paths" && is_paths_array_read_only(tool_name, tier, has_separate_output));
            for elem in arr.iter_mut() {
                match elem {
                    Value::String(s) if !s.trim().is_empty() => {
                        let norm =
                            validate_and_normalize_single(key, s, is_read_array, false, false, ctx)?;
                        *s = norm;
                    }
                    Value::Object(item_obj) if *key == "files" => {
                        if let Some(inp) =
                            item_obj.get("input").and_then(|v| v.as_str()).map(str::to_owned)
                        {
                            let norm = validate_and_normalize_single(
                                "files[].input",
                                &inp,
                                true,
                                false,
                                false,
                                ctx,
                            )?;
                            item_obj.insert("input".to_string(), Value::String(norm));
                        }
                        if let Some(outp) = item_obj
                            .get("output")
                            .and_then(|v| v.as_str())
                            .map(str::to_owned)
                        {
                            let norm = validate_and_normalize_single(
                                "files[].output",
                                &outp,
                                false,
                                false,
                                false,
                                ctx,
                            )?;
                            item_obj.insert("output".to_string(), Value::String(norm));
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // 3. Validate `pictures[].path` (DeckCraft photo album commands)
    if let Some(Value::Array(pics)) = obj.get_mut("pictures") {
        for pic in pics {
            if let Some(pic_obj) = pic.as_object_mut()
                && let Some(p) = pic_obj.get("path").and_then(|v| v.as_str()).map(str::to_owned)
            {
                let norm =
                    validate_and_normalize_single("pictures[].path", &p, true, false, false, ctx)?;
                pic_obj.insert("path".to_string(), Value::String(norm));
            }
        }
    }

    // 4. Special nested/polymorphic fields:
    // - `pdf__sign_document.graphic.image`
    if let Some(Value::Object(graphic)) = obj.get_mut("graphic")
        && let Some(img) = graphic.get("image").and_then(|v| v.as_str()).map(str::to_owned)
    {
        let norm = validate_and_normalize_single("graphic.image", &img, true, false, false, ctx)?;
        graphic.insert("image".to_string(), Value::String(norm));
    }
    // - `pdf__sign_document.id` when it is a file path (not windows:/keychain:)
    if (tool_name == "pdf__sign_document" || internal_cmd == Some("sign_document"))
        && let Some(id_str) = obj.get("id").and_then(|v| v.as_str()).map(str::to_owned)
        && !id_str.starts_with("windows:")
        && !id_str.starts_with("keychain:")
        && !id_str.trim().is_empty()
    {
        let norm = validate_and_normalize_single("id", &id_str, true, false, false, ctx)?;
        obj.insert("id".to_string(), Value::String(norm));
    }
    // - `fig__open_file.variables` when passed as string file path
    if (tool_name == "fig__open_file" || internal_cmd == Some("open_file"))
        && let Some(vars) = obj.get("variables").and_then(|v| v.as_str()).map(str::to_owned)
        && !vars.trim().is_empty()
    {
        let norm = validate_and_normalize_single("variables", &vars, true, false, false, ctx)?;
        obj.insert("variables".to_string(), Value::String(norm));
    }

    // 5. Recursively validate any nested sub-objects or arrays of objects (e.g. inside meta-tools)
    let skip_recurse = ["graphic", "files", "pictures"];
    let nested_keys: Vec<String> = obj
        .iter()
        .filter(|(k, v)| {
            !skip_recurse.contains(&k.as_str()) && (v.is_object() || v.is_array())
        })
        .map(|(k, _)| k.clone())
        .collect();
    for nk in nested_keys {
        match obj.get_mut(&nk) {
            Some(Value::Object(_)) => {
                if let Some(child) = obj.get_mut(&nk) {
                    validate_value_for_tool(tool_name, internal_cmd, child, tier, ctx)?;
                }
            }
            Some(Value::Array(arr)) => {
                for item in arr.iter_mut() {
                    if item.is_object() {
                        validate_value_for_tool(tool_name, internal_cmd, item, tier, ctx)?;
                    }
                }
            }
            _ => {}
        }
    }

    Ok(())
}

fn validate_cad_script_paths(
    text: &str,
    ctx: &mut ValidationCtx<'_>,
) -> std::result::Result<String, String> {
    let mut out_lines = Vec::new();
    for line in text.lines() {
        let tokens = split_shell_tokens(line);
        let mut rebuilt = Vec::with_capacity(tokens.len());
        let mut prev_cmd: Option<String> = None;
        for (tok, quoted) in tokens {
            let lower = tok.to_ascii_lowercase();
            if looks_like_cad_path(&tok) {
                let is_read = prev_cmd.as_deref().is_some_and(|c| {
                    matches!(
                        c,
                        "open"
                            | "recover"
                            | "script"
                            | "xattach"
                            | "-xref"
                            | "import"
                            | "pdfimport"
                            | "attach"
                            | "imageattach"
                            | "appload"
                            | "-appload"
                            | "datalink"
                            | "insert"
                            | "-insert"
                            | "dxfin"
                    )
                });
                let norm = validate_and_normalize_single("text", &tok, is_read, false, false, ctx)?;
                if quoted || norm.contains(char::is_whitespace) {
                    rebuilt.push(format!("\"{norm}\""));
                } else {
                    rebuilt.push(norm);
                }
            } else {
                if !tok.is_empty() {
                    prev_cmd = Some(lower);
                }
                if quoted {
                    rebuilt.push(format!("\"{tok}\""));
                } else {
                    rebuilt.push(tok);
                }
            }
        }
        out_lines.push(rebuilt.join(" "));
    }
    Ok(out_lines.join("\n"))
}

fn split_shell_tokens(line: &str) -> Vec<(String, bool)> {
    let mut tokens = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        if c == '"' {
            chars.next();
            let mut buf = String::new();
            for ch in chars.by_ref() {
                if ch == '"' {
                    break;
                }
                buf.push(ch);
            }
            tokens.push((buf, true));
        } else {
            let mut buf = String::new();
            while let Some(&ch) = chars.peek() {
                if ch.is_whitespace() {
                    break;
                }
                buf.push(ch);
                chars.next();
            }
            tokens.push((buf, false));
        }
    }
    tokens
}

fn looks_like_cad_path(tok: &str) -> bool {
    let t = tok.trim();
    if t.is_empty() {
        return false;
    }
    let bytes = t.as_bytes();
    let has_drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    let has_sep = t.contains('/') || t.contains('\\') || t == ".." || t.starts_with("..");
    let lower = t.to_ascii_lowercase();
    let has_ext = [
        ".dwg", ".dxf", ".dwt", ".scr", ".lsp", ".fas", ".vlx", ".pdf", ".svg", ".png", ".jpg",
        ".jpeg", ".csv", ".txt", ".bak",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext));
    has_drive || has_sep || has_ext
}

fn is_non_fs_path_field(tool_name: &str, internal_cmd: Option<&str>) -> bool {
    if tool_name.starts_with("pdf__bookmark_")
        || internal_cmd.is_some_and(|c| c.starts_with("bookmark_"))
    {
        return true;
    }
    if tool_name == "fig__create_node" || internal_cmd == Some("create_node") {
        return true;
    }
    false
}

fn is_doc_open_fragment_tool(tool_name: &str, internal_cmd: Option<&str>) -> bool {
    tool_name == "pdf__doc_open" || internal_cmd == Some("doc_open")
}

fn split_pdf_fragment(raw: &str) -> (&str, &str) {
    if let Some(idx) = raw.find('#') {
        (&raw[..idx], &raw[idx..])
    } else {
        (raw, "")
    }
}

fn is_paths_array_read_only(
    tool_name: &str,
    tier: PermissionTier,
    has_separate_output: bool,
) -> bool {
    if tier == PermissionTier::ReadOnly || has_separate_output {
        return true;
    }
    matches!(
        tool_name,
        "pdf__doc_combine"
            | "pdf__doc_create_multiple"
            | "pdf__doc_batch"
            | "pdf__sign_trust"
            | "pdf__form_merge_data"
            | "pdf__action_run"
            | "pdf__ocr_recognize_files"
            | "pdf__doc_create"
    )
}

fn is_key_read_arg(
    tool_name: &str,
    internal_cmd: Option<&str>,
    key: &str,
    tier: PermissionTier,
    has_separate_output: bool,
    direction: Option<&str>,
) -> bool {
    if OUTPUT_ONLY_KEYS.contains(&key) {
        return false;
    }
    if READ_ONLY_KEYS.contains(&key) {
        return true;
    }
    if tier == PermissionTier::ReadOnly {
        return true;
    }
    if key == "file" {
        if let Some(cmd) = internal_cmd
            && matches!(cmd, "dataextraction.file" | "eattext.file")
        {
            return false;
        }
        return matches!(
            tool_name,
            "pdf__bookmark_import" | "pdf__doc_watermark" | "pdf__doc_background"
        ) || has_separate_output
            || internal_cmd.is_some_and(|c| {
                matches!(
                    c,
                    "aliasedit.file"
                        | "reinit.file"
                        | "hatch.patternFile"
                        | "hatch.patterns.file"
                        | "insert.file"
                        | "minsert.file"
                        | "linetype.file"
                        | "-linetype.file"
                )
            });
    }
    if key == "path" {
        if has_separate_output {
            return true;
        }
        let raw_tool = tool_name.split_once("__").map(|(_, t)| t).unwrap_or(tool_name);
        if raw_tool == "open" || raw_tool.starts_with("open_") || raw_tool.ends_with("_open") {
            return true;
        }
        if tool_name == "fig__sync_mappings" {
            return direction != Some("export");
        }
        if matches!(
            tool_name,
            "pdf__attachment_add"
                | "pdf__page_insert_file"
                | "pdf__page_replace"
                | "pdf__stamp_custom"
                | "pdf__model_add"
                | "pdf__form_set_image"
                | "pdf__doc_import_data"
                | "pdf__page_add_image"
                | "pdf__text_font_import"
                | "pdf__image_edit"
                | "pdf__doc_create"
                | "deck__insert_picture"
                | "word__insert_picture"
                | "fig__place_image"
                | "cad__read_drawing"
                | "cad__check_drawing_standards"
                | "pdf__render_preview"
                | "pdf__page_render"
        ) {
            return true;
        }
        if let Some(cmd) = internal_cmd {
            let lc = cmd.to_ascii_lowercase();
            if matches!(
                lc.as_str(),
                "file.open"
                    | "file.newfromtemplate"
                    | "insert.picture"
                    | "insert.image"
                    | "insert.textfromfile"
                    | "insert.object"
                    | "picture.change"
                    | "font.add"
                    | "mailings.recipients"
                    | "mailings.opendatasource"
                    | "tools.attachtemplate"
                    | "tools.updatestyles"
                    | "styles.organizer"
                    | "styles.copyfrom"
                    | "data.fromtextcsv"
                    | "data.getdata"
                    | "pagelayout.background"
                    | "file.adopt"
                    | "slide.reuselist"
                    | "slide.reuse"
                    | "insert.audio"
                    | "insert.video"
                    | "smartart.picture"
                    | "design.browsetheme"
                    | "transition.sound"
                    | "review.compare"
                    | "review.combine"
                    | "open"
                    | "recover"
                    | "drawingrecovery"
                    | "script"
                    | "xattach"
                    | "-xref"
                    | "blocklibrary"
                    | "blocklibraries"
                    | "blocklibimport"
                    | "compare"
                    | "import"
                    | "pdfimport"
                    | "attach"
                    | "imageattach"
                    | "datalink"
                    | "appload"
                    | "file.placeimage"
            ) {
                return true;
            }
        }
        return false;
    }
    false
}

fn validate_and_normalize_single(
    key: &str,
    val: &str,
    is_read_arg: bool,
    is_dir_output: bool,
    allow_fragment: bool,
    ctx: &mut ValidationCtx<'_>,
) -> std::result::Result<String, String> {
    let (fs_part, fragment) = if allow_fragment {
        split_pdf_fragment(val)
    } else {
        (val, "")
    };

    let raw = Path::new(fs_part);
    let resolved = if raw.is_absolute() {
        normalize_absolute_path(raw)
    } else {
        normalize_absolute_path(&ctx.ws_canon.join(raw))
    }
    .map_err(|e| format!("invalid path `{val}` for `{key}`: {e}"))?;

    let in_workspace = resolved.starts_with(ctx.ws_canon);
    let matches_input = ctx
        .input_canon
        .is_some_and(|inp| resolved == inp || (inp.is_dir() && resolved.starts_with(inp)));
    let in_allowed_read_dirs = if ctx.allow_external_read {
        ctx.dirs_canon.is_empty() || ctx.dirs_canon.iter().any(|dir| resolved.starts_with(dir))
    } else {
        ctx.dirs_canon.iter().any(|dir| resolved.starts_with(dir))
    };
    let is_allowed_readonly_external = is_read_arg && (matches_input || in_allowed_read_dirs);

    if !in_workspace && !is_allowed_readonly_external {
        return Err(format!(
            "sandbox violation: path `{val}` resolves to `{}` outside workspace `{}`",
            resolved.display(),
            ctx.ws_canon.display()
        ));
    }

    // Never snapshot read-only inputs or output directories into touched_files.
    if in_workspace && !is_read_arg && !is_dir_output && !ctx.snapshot_paths.contains(&resolved) {
        ctx.snapshot_paths.push(resolved.clone());
    }

    Ok(format!("{}{}", resolved.to_string_lossy(), fragment))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn external_read_policy_controls_reads_while_writes_stay_sandboxed() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        let allowed_dir = tmp.path().join("docs");
        let other_dir = tmp.path().join("secret");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&allowed_dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        let doc_file = allowed_dir.join("note.txt");
        let other_file = other_dir.join("other.txt");
        std::fs::write(&doc_file, "ok").unwrap();
        std::fs::write(&other_file, "secret").unwrap();

        let read_args = json!({ "path": doc_file.to_string_lossy() });
        let other_read_args = json!({ "path": other_file.to_string_lossy() });
        let write_args = json!({ "output": doc_file.to_string_lossy() });

        let strict = PolicyEngine::new(BTreeMap::new(), BTreeMap::new());
        assert!(
            strict
                .evaluate("word__read_doc", &read_args, &ws, None, false)
                .is_err()
        );

        let open_read =
            PolicyEngine::new(BTreeMap::new(), BTreeMap::new()).with_read_policy(true, vec![]);
        assert!(matches!(
            open_read.evaluate("word__read_doc", &other_read_args, &ws, None, false),
            Ok((PolicyDecision::Allow, _))
        ));
        assert!(
            open_read
                .evaluate("word__write_doc", &write_args, &ws, None, false)
                .is_err()
        );

        let scoped = PolicyEngine::new(BTreeMap::new(), BTreeMap::new())
            .with_read_policy(true, vec![allowed_dir]);
        assert!(matches!(
            scoped.evaluate("word__read_doc", &read_args, &ws, None, false),
            Ok((PolicyDecision::Allow, _))
        ));
        assert!(
            scoped
                .evaluate("word__read_doc", &other_read_args, &ws, None, false)
                .is_err()
        );
    }

    #[test]
    fn classify_fixes_traps_and_external_side_effects() {
        let mut biz = BTreeSet::new();
        biz.insert("jira".to_string());
        let mut anns = BTreeMap::new();
        anns.insert(
            "fig__export".to_string(),
            McpToolAnnotations {
                read_only_hint: Some(true),
                ..Default::default()
            },
        );
        anns.insert(
            "grid__screenshot".to_string(),
            McpToolAnnotations {
                read_only_hint: Some(true),
                ..Default::default()
            },
        );

        let engine = PolicyEngine::with_business_servers(BTreeMap::new(), BTreeMap::new(), biz)
            .with_tool_annotations(anns);

        // Non-ReadOnly traps
        for tool in [
            "fig__export",
            "grid__screenshot",
            "word__open_document",
            "grid__open_workbook",
            "deck__open_presentation",
            "pdf__doc_open",
            "cad__open",
            "fig__open_file",
            "pdf__measure_export",
            "pdf__doc_compare_report",
            "pdf__doc_compare_mark",
            "pdf__page_extract",
            "cad__render",
        ] {
            assert_ne!(
                engine.classify(tool),
                PermissionTier::ReadOnly,
                "`{tool}` must NOT be ReadOnly"
            );
        }

        // cad__render is ReadOnly only when path is omitted
        assert_eq!(
            engine.classify_with_args("cad__render", &json!({})),
            PermissionTier::ReadOnly
        );
        assert_eq!(
            engine.classify_with_args("cad__render", &json!({ "path": "out.png" })),
            PermissionTier::DraftWrite
        );

        // ExternalSideEffect checks
        for tool in [
            "mail__send",
            "mail__reply",
            "mail__forward",
            "mail__send_draft",
            "pdf__doc_print",
            "pdf__page_delete",
            "jira__get_and_update_issue",
            "jira__create_issue",
        ] {
            assert_eq!(
                engine.classify(tool),
                PermissionTier::ExternalSideEffect,
                "`{tool}` must be ExternalSideEffect"
            );
        }
        assert_eq!(engine.classify("jira__get_issue"), PermissionTier::ReadOnly);

        // Meta-executor inner inspection
        assert_eq!(
            engine.classify_with_args(
                "pdf__tool_call",
                &json!({ "name": "doc_print", "arguments": { "doc": "d1" } })
            ),
            PermissionTier::ExternalSideEffect
        );
        assert_eq!(
            engine.classify_with_args(
                "word__execute",
                &json!({ "command": "file.print", "params": {} })
            ),
            PermissionTier::ExternalSideEffect
        );
        assert_eq!(
            engine.classify_with_args(
                "craft__craft_call_tool",
                &json!({ "app": "mail", "tool": "send", "arguments": {} })
            ),
            PermissionTier::ExternalSideEffect
        );
    }

    #[test]
    fn validates_expanded_path_keys_nested_meta_and_exempts_non_fs_paths() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        let ext = tmp.path().join("ext");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&ext).unwrap();
        let in_pdf = ext.join("in.pdf");
        std::fs::write(&in_pdf, "%PDF-1.4\n%%EOF").unwrap();
        let ws_input = ws.join("ws_in.step");
        std::fs::write(&ws_input, "PART").unwrap();

        let engine = PolicyEngine::new(BTreeMap::new(), BTreeMap::new())
            .with_read_policy(true, vec![ext.clone()]);

        // 1. pdf__bookmark_rename `path: [2, 1]` must NOT be treated as fs path
        let bm = engine.evaluate(
            "pdf__bookmark_rename",
            &json!({ "doc": "d1", "path": [2, 1], "title": "Ch 2" }),
            &ws,
            None,
            false,
        );
        assert!(matches!(bm, Ok((PolicyDecision::SnapshotThenAllow { .. }, _))));

        // 2. fig__create_node `path: "M0 0 L100 0 Z"` (SVG geometry) must NOT be treated as fs path
        let svg_node = engine.evaluate(
            "fig__create_node",
            &json!({ "type": "vector", "path": "M0 0 L100 0 Z" }),
            &ws,
            None,
            false,
        );
        assert!(matches!(
            svg_node,
            Ok((PolicyDecision::SnapshotThenAllow { .. }, _))
        ));

        // 3. pdf__doc_open with `#page=12` fragment validates base path & preserves fragment
        let open_frag = engine
            .evaluate(
                "pdf__doc_open",
                &json!({ "path": format!("{}#page=12", in_pdf.display()) }),
                &ws,
                None,
                false,
            )
            .unwrap();
        assert!(
            open_frag.1["path"]
                .as_str()
                .unwrap()
                .ends_with("#page=12")
        );
        if let PolicyDecision::SnapshotThenAllow { paths } = open_frag.0 {
            assert!(paths.is_empty(), "open input must not be snapshotted");
        }

        // 4. cad__render with external `path` MUST fail even when allow_external_read=true
        let ext_png = ext.join("evil.png");
        assert!(
            engine
                .evaluate(
                    "cad__render",
                    &json!({ "path": ext_png.to_string_lossy() }),
                    &ws,
                    None,
                    false,
                )
                .is_err()
        );

        // 5. solid__export_bom with workspace input `path` and workspace `output` snapshots ONLY `output`
        let bom_eval = engine
            .evaluate(
                "solid__export_bom",
                &json!({ "path": ws_input.to_string_lossy(), "output": "bom.csv" }),
                &ws,
                None,
                false,
            )
            .unwrap();
        if let PolicyDecision::SnapshotThenAllow { paths } = bom_eval.0 {
            assert_eq!(paths.len(), 1);
            assert!(paths[0].ends_with("bom.csv"));
        } else {
            panic!("expected SnapshotThenAllow");
        }

        // 6. Nested meta-tool escape rejected (`word__execute`, `pdf__tool_call`, `craft__craft_call_tool`, `files[]`)
        assert!(
            engine
                .evaluate(
                    "word__execute",
                    &json!({ "command": "file.saveAs", "params": { "path": ext.join("x.docx").to_string_lossy() } }),
                    &ws,
                    None,
                    false,
                )
                .is_err()
        );
        assert!(
            engine
                .evaluate(
                    "pdf__tool_call",
                    &json!({ "name": "doc_split", "arguments": { "doc": "d1", "out_dir": ext.to_string_lossy() } }),
                    &ws,
                    None,
                    false,
                )
                .is_err()
        );
        assert!(
            engine
                .evaluate(
                    "pdf__doc_bates_multi",
                    &json!({
                        "files": [
                            { "input": in_pdf.to_string_lossy(), "output": "bates_out.pdf" }
                        ]
                    }),
                    &ws,
                    None,
                    false,
                )
                .is_ok()
        );
        assert!(
            engine
                .evaluate(
                    "pdf__doc_bates_multi",
                    &json!({
                        "files": [
                            { "input": in_pdf.to_string_lossy(), "output": ext.join("escape.pdf").to_string_lossy() }
                        ]
                    }),
                    &ws,
                    None,
                    false,
                )
                .is_err()
        );
    }

    #[test]
    fn file_and_scratch_tools_classified_readonly_and_file_tools_sandboxed() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        let input_dir = tmp.path().join("input");
        let allowed_dir = tmp.path().join("allowed");
        let secret_dir = tmp.path().join("secret");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&input_dir).unwrap();
        std::fs::create_dir_all(&allowed_dir).unwrap();
        std::fs::create_dir_all(&secret_dir).unwrap();

        let ws_file = ws.join("notes.txt");
        let input_file = input_dir.join("attached.csv");
        let allowed_file = allowed_dir.join("ref.md");
        let secret_file = secret_dir.join("private.txt");
        std::fs::write(&ws_file, "ws").unwrap();
        std::fs::write(&input_file, "in").unwrap();
        std::fs::write(&allowed_file, "ok").unwrap();
        std::fs::write(&secret_file, "no").unwrap();

        let strict = PolicyEngine::new(BTreeMap::new(), BTreeMap::new());
        assert_eq!(strict.classify("file__inspect"), PermissionTier::ReadOnly);
        assert_eq!(strict.classify("file__read_chunk"), PermissionTier::ReadOnly);
        assert_eq!(strict.classify("scratch__read_chunk"), PermissionTier::ReadOnly);

        // Workspace and attached input_path allowed under strict sandbox
        assert!(matches!(
            strict.evaluate(
                "file__inspect",
                &json!({ "path": "notes.txt" }),
                &ws,
                Some(&input_file),
                false
            ),
            Ok((PolicyDecision::Allow, _))
        ));
        assert!(matches!(
            strict.evaluate(
                "file__read_chunk",
                &json!({ "path": input_file.to_string_lossy(), "offset": 0 }),
                &ws,
                Some(&input_file),
                false
            ),
            Ok((PolicyDecision::Allow, _))
        ));

        // External file rejected under strict sandbox
        assert!(
            strict
                .evaluate(
                    "file__inspect",
                    &json!({ "path": secret_file.to_string_lossy() }),
                    &ws,
                    Some(&input_file),
                    false
                )
                .is_err()
        );
        assert!(
            strict
                .evaluate(
                    "file__read_chunk",
                    &json!({ "path": secret_file.to_string_lossy() }),
                    &ws,
                    Some(&input_file),
                    false
                )
                .is_err()
        );

        // Allowed read dir permits file__inspect & file__read_chunk there, still blocks secret_dir
        let scoped = PolicyEngine::new(BTreeMap::new(), BTreeMap::new())
            .with_read_policy(false, vec![allowed_dir]);
        assert!(matches!(
            scoped.evaluate(
                "file__read_chunk",
                &json!({ "path": allowed_file.to_string_lossy() }),
                &ws,
                None,
                false
            ),
            Ok((PolicyDecision::Allow, _))
        ));
        assert!(
            scoped
                .evaluate(
                    "file__inspect",
                    &json!({ "path": secret_file.to_string_lossy() }),
                    &ws,
                    None,
                    false
                )
                .is_err()
        );
    }

    #[test]
    fn meta_sandbox_cad_script_override_clamp_and_benign_office_tiers() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        let ext = tmp.path().join("ext");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&ext).unwrap();
        let ext_scr = ext.join("init.scr");
        std::fs::write(&ext_scr, "zoom e\n").unwrap();

        // Even if global_tiers tries to downgrade word__execute to ReadOnly, inner file.print stays Tier 3!
        let mut overrides = BTreeMap::new();
        overrides.insert("word__execute".to_string(), PermissionTier::ReadOnly);
        let engine = PolicyEngine::new(overrides, BTreeMap::new())
            .with_read_policy(true, vec![ext.clone()]);

        assert_eq!(
            engine.classify_with_args(
                "word__execute",
                &json!({ "command": "file.print", "params": {} })
            ),
            PermissionTier::ExternalSideEffect
        );

        // Benign local document deletes stay DraftWrite (no Tier-3 friction), and discovery tools are ReadOnly
        assert_eq!(
            engine.classify_with_args(
                "word__execute",
                &json!({ "command": "table.deleteRow", "params": {} })
            ),
            PermissionTier::DraftWrite
        );
        assert_eq!(
            engine.classify_with_args(
                "word__execute",
                &json!({ "command": "doc.info", "params": {} })
            ),
            PermissionTier::ReadOnly
        );
        assert_eq!(engine.classify("pdf__tool_search"), PermissionTier::ReadOnly);
        assert_eq!(engine.classify("pdf__command_list"), PermissionTier::ReadOnly);

        // Benign CAD coordinates pass without touching filesystem
        assert!(
            engine
                .evaluate(
                    "cad__command_line",
                    &json!({ "text": "line 0,0 10,0 10,5 c\ncircle @5,2.5 1" }),
                    &ws,
                    None,
                    false,
                )
                .is_ok()
        );

        // CAD command_line escape via saveas or script write is blocked
        assert!(
            engine
                .evaluate(
                    "cad__command_line",
                    &json!({ "text": format!("saveas {}", ext.join("pwn.dwg").display()) }),
                    &ws,
                    None,
                    false,
                )
                .is_err()
        );
        // CAD script reading from allowed_read_dirs is permitted
        assert!(
            engine
                .evaluate(
                    "cad__command_line",
                    &json!({ "text": format!("script \"{}\"", ext_scr.display()) }),
                    &ws,
                    None,
                    false,
                )
                .is_ok()
        );

        // Nested output_path / dest inside craft__craft_call_tool cannot escape workspace
        assert!(
            engine
                .evaluate(
                    "craft__craft_call_tool",
                    &json!({
                        "app": "wordcraft-cli",
                        "tool": "export_doc",
                        "arguments": { "options": { "dest": ext.join("leak.docx").to_string_lossy() } }
                    }),
                    &ws,
                    None,
                    false,
                )
                .is_err()
        );
    }
}
