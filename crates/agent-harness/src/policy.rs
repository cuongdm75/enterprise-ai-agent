use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};

use agent_mcp::McpToolAnnotations;
use agent_storage::normalize_absolute_path;
use agent_types::{ApprovalKind, HitlLevel, PermissionTier};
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
    "template_path",
    "markdown_path",
    "spec_path",
    "outline_path",
    "image_path",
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
    "svg_path",
    "save_svg_path",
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
    "save_svg_path",
];
const DIR_OUTPUT_KEYS: &[&str] = &["out_dir", "dir", "folder", "location"];
const READ_ONLY_KEYS: &[&str] = &[
    "image",
    "root",
    "poster",
    "original",
    "template",
    "template_path",
    "markdown_path",
    "spec_path",
    "outline_path",
    "image_path",
    "directories",
    "table_path",
    "dictionariesFolder",
    "customDictionary",
    "userTemplatesFolder",
    "input",
    "source",
    "src",
    "svg_path",
];

#[derive(Debug, Clone)]
pub struct PolicyEngine {
    global_tiers: BTreeMap<String, PermissionTier>,
    flow_tiers: BTreeMap<String, PermissionTier>,
    business_servers: BTreeSet<String>,
    tool_annotations: BTreeMap<String, McpToolAnnotations>,
    destructive_tools: BTreeSet<String>,
    allow_external_read: bool,
    allowed_read_dirs: Vec<PathBuf>,
    hitl_level: HitlLevel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    Allow,
    SnapshotThenAllow { paths: Vec<PathBuf> },
    RequireApproval {
        reason: String,
        tainted_guard: bool,
        kind: ApprovalKind,
    },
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
            destructive_tools: BTreeSet::new(),
            allow_external_read: false,
            allowed_read_dirs: Vec::new(),
            hitl_level: HitlLevel::Balanced,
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
            destructive_tools: BTreeSet::new(),
            allow_external_read: false,
            allowed_read_dirs: Vec::new(),
            hitl_level: HitlLevel::Balanced,
        }
    }

    pub fn with_hitl_level(mut self, level: HitlLevel) -> Self {
        self.hitl_level = level;
        self
    }

    pub fn hitl_level(&self) -> HitlLevel {
        self.hitl_level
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

    pub fn with_destructive_tools(mut self, tools: BTreeSet<String>) -> Self {
        self.destructive_tools = tools;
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
            if tier == PermissionTier::Disabled {
                return PermissionTier::Disabled;
            }
            if is_system_impact_tool(tool_name, None) {
                return max_tier(tier, PermissionTier::ExternalSideEffect);
            }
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
            if tier == PermissionTier::Disabled {
                return PermissionTier::Disabled;
            }
            if is_system_impact_tool(tool_name, Some(args)) {
                return max_tier(tier, PermissionTier::ExternalSideEffect);
            }
            return tier;
        }
        self.classify_base(tool_name, Some(args))
    }

    fn classify_base(&self, tool_name: &str, args: Option<&Value>) -> PermissionTier {
        if matches!(
            tool_name,
            "scratch__read_chunk"
                | "read_temp_slice"
                | "file__inspect"
                | "file__list_dir"
                | "file__read_chunk"
                | "doc__extract_text"
                | "doc__ooxml_validate"
                | "doc__ooxml_read_part"
                | "doc__xlsx_audit"
                | "doc__dxf_qto"
                | "doc__pptx_inventory"
                | "doc__pdf_check_bboxes"
                | "doc__pdf_extract"
                | "cad__agent_folders"
                | "cad__screenshot"
                | "cad__ui_inspect"
                | "research__web_search"
                | "web_search"
                | "research__web_read_urls"
                | "web_read_urls"
        ) {
            return PermissionTier::ReadOnly;
        }
        if matches!(tool_name, "research__deep_research" | "deep_research") {
            let writes_export = args
                .and_then(|a| a.get("export_format"))
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty());
            return if writes_export {
                PermissionTier::DraftWrite
            } else {
                PermissionTier::ReadOnly
            };
        }
        if matches!(
            tool_name,
            "board__create_task"
                | "file__write_text"
                | "image__render_svg"
                | "doc__markdown_to_docx"
                | "doc__spec_to_xlsx"
                | "doc__outline_to_pptx"
                | "doc__docx_patch"
                | "doc__xlsx_patch"
                | "doc__pptx_patch"
                | "doc__pdf_transform"
                | "doc__pid_to_dxf"
                | "doc__electrical_to_dxf"
                | "doc__mechanical_to_dxf"
                | "doc__mechanical_to_solid"
                | "orchestrator__spawn_subagents"
                | "commit_execution_plan"
        ) {
            return PermissionTier::DraftWrite;
        }
        if tool_name == "request_user_checkpoint" {
            return PermissionTier::ExternalSideEffect;
        }

        // System-impacting tools are ALWAYS ExternalSideEffect across all HitlLevels.
        if is_system_impact_tool(tool_name, args) {
            return PermissionTier::ExternalSideEffect;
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

        // Zalo outbound/mutating external actions: always ExternalSideEffect across ALL
        // HitlLevels (including SystemOnly) unless explicitly overridden via flow/global tiers.
        // `zalo_privacy` is arg-aware: `action == "status"` -> ReadOnly; on/off/missing/unknown -> ExternalSideEffect.
        if server == "zalo" {
            if raw_tool == "zalo_privacy" {
                return if is_zalo_privacy_readonly(args) {
                    PermissionTier::ReadOnly
                } else {
                    PermissionTier::ExternalSideEffect
                };
            }
            if is_zalo_external_verb(&raw_tool) {
                return PermissionTier::ExternalSideEffect;
            }
        }

        // Mail outbound external verbs: ExternalSideEffect under Strict/Balanced,
        // DraftWrite under SystemOnly (tainted guard still enforced in `evaluate`).
        if server == "mail" && is_mail_external_verb(&raw_tool) {
            return match self.hitl_level {
                HitlLevel::Strict | HitlLevel::Balanced => PermissionTier::ExternalSideEffect,
                HitlLevel::SystemOnly => PermissionTier::DraftWrite,
            };
        }

        // Local Craft App MCP tools: under Balanced & SystemOnly, never escalate
        // delete/print/destructive_hint/destructive_tools to ExternalSideEffect;
        // under Strict, preserve legacy ExternalSideEffect escalation.
        if is_craft_app_server(server) {
            if self.hitl_level == HitlLevel::Strict
                && (tool_name == "pdf__doc_print"
                    || raw_tool.contains("delete")
                    || self
                        .tool_annotations
                        .get(tool_name)
                        .and_then(|a| a.destructive_hint)
                        == Some(true)
                    || self.destructive_tools.contains(tool_name))
            {
                return PermissionTier::ExternalSideEffect;
            }
        } else if (raw_tool.contains("delete")
            || self
                .tool_annotations
                .get(tool_name)
                .and_then(|a| a.destructive_hint)
                == Some(true)
            || self.destructive_tools.contains(tool_name))
            && self.hitl_level != HitlLevel::SystemOnly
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
                match self.hitl_level {
                    HitlLevel::Strict | HitlLevel::Balanced => PermissionTier::ExternalSideEffect,
                    HitlLevel::SystemOnly => PermissionTier::DraftWrite,
                }
            } else {
                PermissionTier::DraftWrite
            };
        }

        if is_true_readonly_tool(tool_name, &raw_tool, self.tool_annotations.get(tool_name)) {
            return PermissionTier::ReadOnly;
        }

        // External Business MCP write/mutate tools default to Tier 3 ExternalSideEffect
        // under Strict & Balanced, and DraftWrite under SystemOnly (unless tainted in evaluate).
        if self.business_servers.contains(server) {
            match self.hitl_level {
                HitlLevel::Strict | HitlLevel::Balanced => PermissionTier::ExternalSideEffect,
                HitlLevel::SystemOnly => PermissionTier::DraftWrite,
            }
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
            | "cad__execute"
            | "mail__execute"
            | "note__execute" => {
                let server = tool_name.split_once("__").map(|(s, _)| s).unwrap_or("");
                let cmd = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
                classify_internal_command(server, cmd, self.hitl_level)
            }
            "word__batch" | "deck__batch" | "fig__batch" | "mail__batch" => {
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
                    worst = max_tier(
                        worst,
                        classify_internal_command(server, cmd, self.hitl_level),
                    );
                }
                worst
            }
            "photo__command_run" | "film__command_run" | "effect__execute_command" | "effect__command_run" => {
                let server = tool_name.split_once("__").map(|(s, _)| s).unwrap_or("");
                let id = args
                    .get("id")
                    .or_else(|| args.get("command"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                classify_internal_command(server, id, self.hitl_level)
            }
            "photo__command_batch" | "film__command_batch" | "effect__batch" | "effect__command_batch" => {
                let server = tool_name.split_once("__").map(|(s, _)| s).unwrap_or("");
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
                    worst = max_tier(
                        worst,
                        classify_internal_command(server, id, self.hitl_level),
                    );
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
                let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
                if is_cad_system_impact_text(text) {
                    PermissionTier::ExternalSideEffect
                } else {
                    PermissionTier::DraftWrite
                }
            }
            _ => PermissionTier::DraftWrite,
        }
    }

    fn is_non_system_external_action(&self, tool_name: &str, args: Option<&Value>) -> bool {
        match tool_name {
            "craft__craft_call_tool" => {
                let Some(a) = args else { return false; };
                let app = a.get("app").and_then(|v| v.as_str()).unwrap_or("");
                let tool = a.get("tool").and_then(|v| v.as_str()).unwrap_or("");
                if app.is_empty() || tool.is_empty() {
                    return false;
                }
                let inner = format!("{}__{}", normalize_craft_app_name(app), tool);
                return self.is_non_system_external_action(&inner, a.get("arguments"));
            }
            "pdf__tool_call" => {
                let Some(a) = args else { return false; };
                let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
                if name.is_empty() {
                    return false;
                }
                return self.is_non_system_external_action(&format!("pdf__{name}"), a.get("arguments"));
            }
            "pdf__command_run" => {
                let Some(a) = args else { return false; };
                let id = a.get("id").and_then(|v| v.as_str()).unwrap_or("");
                if id.is_empty() {
                    return false;
                }
                return self.is_non_system_external_action(&format!("pdf__{id}"), a.get("params"));
            }
            "pdf__command_batch" => {
                let Some(arr) = args.and_then(|a| a.get("steps")).and_then(|v| v.as_array()) else {
                    return false;
                };
                return arr.iter().any(|item| {
                    let id = item
                        .get("id")
                        .or_else(|| item.get("command"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    !id.is_empty()
                        && self.is_non_system_external_action(
                            &format!("pdf__{id}"),
                            item.get("params"),
                        )
                });
            }
            "word__execute"
            | "grid__execute_command"
            | "deck__run_command"
            | "fig__run_command"
            | "cad__execute"
            | "mail__execute"
            | "note__execute" => {
                let server = tool_name.split_once("__").map(|(s, _)| s).unwrap_or("");
                let cmd = args
                    .and_then(|a| a.get("command"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                return is_external_internal_command(cmd)
                    || (server == "mail" && is_mail_external_internal_command(cmd));
            }
            "word__batch" | "deck__batch" | "fig__batch" | "mail__batch" => {
                let server = tool_name.split_once("__").map(|(s, _)| s).unwrap_or("");
                let Some(arr) = args.and_then(|a| a.get("commands")).and_then(|v| v.as_array()) else {
                    return false;
                };
                return arr.iter().any(|item| {
                    item.get("command")
                        .and_then(|v| v.as_str())
                        .is_some_and(|cmd| {
                            is_external_internal_command(cmd)
                                || (server == "mail" && is_mail_external_internal_command(cmd))
                        })
                });
            }
            "photo__command_run" | "film__command_run" | "effect__execute_command" | "effect__command_run" => {
                let cmd = args
                    .and_then(|a| a.get("id").or_else(|| a.get("command")))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                return is_external_internal_command(cmd);
            }
            "photo__command_batch" | "film__command_batch" | "effect__batch" | "effect__command_batch" => {
                let Some(arr) = args.and_then(|a| a.get("steps")).and_then(|v| v.as_array()) else {
                    return false;
                };
                return arr.iter().any(|item| {
                    item.get("id")
                        .or_else(|| item.get("command"))
                        .and_then(|v| v.as_str())
                        .is_some_and(is_external_internal_command)
                });
            }
            _ => {}
        }

        let (server, raw_tool) = tool_name
            .split_once("__")
            .map(|(s, t)| (s, t.to_ascii_lowercase()))
            .unwrap_or(("", tool_name.to_ascii_lowercase()));

        if (server == "mail" && is_mail_external_verb(&raw_tool))
            || (server == "zalo" && is_zalo_external_call(&raw_tool, args))
        {
            return true;
        }

        if self.business_servers.contains(server) {
            return is_non_readonly_trap(tool_name, &raw_tool)
                || !is_true_readonly_tool(
                    tool_name,
                    &raw_tool,
                    self.tool_annotations.get(tool_name),
                );
        }

        false
    }

    fn is_tainted_hitl_restricted(
        &self,
        tool_name: &str,
        args: &Value,
        tier: PermissionTier,
    ) -> bool {
        if tier == PermissionTier::ExternalSideEffect {
            return true;
        }
        if is_system_impact_tool(tool_name, Some(args)) {
            return true;
        }
        if self.is_non_system_external_action(tool_name, Some(args)) {
            return true;
        }
        if self.is_tainted_destructive_tool(tool_name, args, 0) {
            return true;
        }
        if self.is_non_builtin_non_craft_server_tool(tool_name, args, 0) {
            return true;
        }
        false
    }

    fn is_tainted_destructive_tool(&self, tool_name: &str, args: &Value, depth: u8) -> bool {
        if depth >= 4 {
            return false;
        }
        if self.destructive_tools.contains(tool_name)
            || self
                .tool_annotations
                .get(tool_name)
                .and_then(|a| a.destructive_hint)
                == Some(true)
        {
            return true;
        }
        match tool_name {
            "craft__craft_call_tool" => {
                let app = args.get("app").and_then(|v| v.as_str()).unwrap_or("");
                let tool = args.get("tool").and_then(|v| v.as_str()).unwrap_or("");
                if !app.is_empty() && !tool.is_empty() {
                    let inner = format!("{}__{}", normalize_craft_app_name(app), tool);
                    let inner_args = args
                        .get("arguments")
                        .or_else(|| args.get("args"))
                        .unwrap_or(&Value::Null);
                    return self.is_tainted_destructive_tool(&inner, inner_args, depth + 1);
                }
            }
            "pdf__tool_call" => {
                let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("");
                if !name.is_empty() {
                    let inner = format!("pdf__{name}");
                    let inner_args = args
                        .get("arguments")
                        .or_else(|| args.get("args"))
                        .unwrap_or(&Value::Null);
                    return self.is_tainted_destructive_tool(&inner, inner_args, depth + 1);
                }
            }
            "pdf__command_run" => {
                let id = args
                    .get("id")
                    .or_else(|| args.get("command"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if !id.is_empty() {
                    let inner = format!("pdf__{id}");
                    let inner_args = args.get("params").unwrap_or(&Value::Null);
                    return self.is_tainted_destructive_tool(&inner, inner_args, depth + 1);
                }
            }
            "pdf__command_batch"
        | "photo__command_batch"
        | "film__command_batch"
        | "effect__batch"
        | "effect__command_batch" => {
                let server = tool_name.split_once("__").map(|(s, _)| s).unwrap_or("");
                if let Some(arr) = args.get("steps").and_then(|v| v.as_array()) {
                    return arr.iter().any(|item| {
                        let id = item
                            .get("id")
                            .or_else(|| item.get("command"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        if id.is_empty() {
                            return false;
                        }
                        if is_craft_destructive_internal_command(id) {
                            return true;
                        }
                        let inner = format!("{server}__{id}");
                        let inner_args = item.get("params").unwrap_or(&Value::Null);
                        self.is_tainted_destructive_tool(&inner, inner_args, depth + 1)
                    });
                }
            }
            "photo__command_run" | "film__command_run" | "effect__execute_command" | "effect__command_run" => {
                let id = args
                    .get("id")
                    .or_else(|| args.get("command"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if is_craft_destructive_internal_command(id) {
                    return true;
                }
            }
            "word__execute"
            | "grid__execute_command"
            | "deck__run_command"
            | "fig__run_command"
            | "cad__execute"
            | "mail__execute"
            | "note__execute" => {
                let cmd = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
                if is_craft_destructive_internal_command(cmd) {
                    return true;
                }
            }
            "word__batch" | "deck__batch" | "fig__batch" | "mail__batch" => {
                if let Some(arr) = args.get("commands").and_then(|v| v.as_array()) {
                    return arr.iter().any(|item| {
                        item.get("command")
                            .and_then(|v| v.as_str())
                            .is_some_and(is_craft_destructive_internal_command)
                    });
                }
            }
            _ => {}
        }

        let raw_tool = tool_name
            .split_once("__")
            .map(|(_, t)| t.to_ascii_lowercase())
            .unwrap_or_else(|| tool_name.to_ascii_lowercase());
        const DESTRUCTIVE_SUBSTRINGS: &[&str] =
            &["delete", "remove", "drop", "wipe", "truncate", "format"];
        DESTRUCTIVE_SUBSTRINGS.iter().any(|sub| raw_tool.contains(sub))
    }

    fn is_non_builtin_non_craft_server_tool(
        &self,
        tool_name: &str,
        args: &Value,
        depth: u8,
    ) -> bool {
        if depth >= 4 {
            return false;
        }
        if tool_name == "craft__craft_call_tool" {
            let app = args.get("app").and_then(|v| v.as_str()).unwrap_or("");
            let tool = args.get("tool").and_then(|v| v.as_str()).unwrap_or("");
            if !app.is_empty() && !tool.is_empty() {
                let inner = format!("{}__{}", normalize_craft_app_name(app), tool);
                let inner_args = args
                    .get("arguments")
                    .or_else(|| args.get("args"))
                    .unwrap_or(&Value::Null);
                return self.is_non_builtin_non_craft_server_tool(&inner, inner_args, depth + 1);
            }
            return false;
        }
        let Some((server, raw_tool)) = tool_name.split_once("__") else {
            return false;
        };
        let lower_server = server.to_ascii_lowercase();
        let lower_tool = raw_tool.to_ascii_lowercase();
        // Local workspace-sandboxed MailCraft draft saves stay DraftWrite during mail triage;
        // outbound mail verbs (send/reply/forward/etc.) remain caught by
        // `is_non_system_external_action` and `ExternalSideEffect`.
        if lower_server == "mail" && matches!(lower_tool.as_str(), "save_draft" | "save_mailbox") {
            return false;
        }
        // Local read-only Zalo inspection tools remain allowed during tainted Zalo triage;
        // outbound/mutating Zalo actions remain caught by `is_non_system_external_action`
        // and `ExternalSideEffect`.
        if lower_server == "zalo"
            && (matches!(
                lower_tool.as_str(),
                "zalo_status"
                    | "zalo_list_threads"
                    | "zalo_list_unread"
                    | "zalo_list_scheduled"
                    | "zalo_get_messages"
                    | "zalo_search_messages"
            ) || (lower_tool == "zalo_privacy" && is_zalo_privacy_readonly(Some(args))))
        {
            return false;
        }
        !is_builtin_policy_server(&lower_server) && !is_craft_app_server(&lower_server)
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

        if tool_name == "request_user_checkpoint" {
            let req = crate::builtin::parse_request_user_checkpoint(args)
                .map_err(|e| format!("Invalid request_user_checkpoint: {e}"))?;
            return Ok((
                PolicyDecision::RequireApproval {
                    reason: crate::builtin::format_checkpoint_approval_summary(&req),
                    tainted_guard: false,
                    kind: ApprovalKind::IntermediateCheckpoint,
                },
                args.clone(),
            ));
        }

        if tainted {
            validate_tainted_ssrf_args(tool_name, args)?;
            if tier == PermissionTier::ExternalSideEffect {
                check_ssrf_url_args_recursive(tool_name, args, 0)?;
            }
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

        if tainted && self.is_tainted_hitl_restricted(tool_name, args, tier) {
            let is_sys = is_system_impact_tool(tool_name, Some(args));
            let kind = if is_sys {
                ApprovalKind::SystemCommand
            } else if self.is_non_system_external_action(tool_name, Some(args)) {
                ApprovalKind::ExternalAction
            } else if is_craft_tool_or_meta(tool_name, args)
                || self.is_tainted_destructive_tool(tool_name, args, 0)
            {
                ApprovalKind::DestructiveTool
            } else {
                ApprovalKind::ExternalAction
            };
            let mut reason = if is_sys {
                format!(
                    "[TAINTED INPUT GUARD] [SYSTEM IMPACT] Job contains untrusted external data and attempted system-impacting tool `{tool_name}`"
                )
            } else {
                format!(
                    "[TAINTED INPUT GUARD] Job contains untrusted external data and attempted restricted action `{tool_name}`"
                )
            };
            let warnings =
                extract_sensitive_param_warnings(tool_name, &normalized_args, workspace);
            if !warnings.is_empty() {
                reason.push_str(&format!(" | Sensitive params: {}", warnings.join("; ")));
            }
            return Ok((
                PolicyDecision::RequireApproval {
                    reason,
                    tainted_guard: true,
                    kind,
                },
                normalized_args,
            ));
        }

        let decision = match tier {
            PermissionTier::ReadOnly => PolicyDecision::Allow,
            PermissionTier::DraftWrite => PolicyDecision::SnapshotThenAllow { paths },
            PermissionTier::ExternalSideEffect => {
                if is_system_impact_tool(tool_name, Some(args)) {
                    let reason = format!(
                        "[SYSTEM IMPACT] Tool `{tool_name}` may modify local OS, shell, processes, or arbitrary code execution and requires human approval"
                    );
                    PolicyDecision::RequireApproval {
                        reason,
                        tainted_guard: false,
                        kind: ApprovalKind::SystemCommand,
                    }
                } else {
                    let kind = if self.is_non_system_external_action(tool_name, Some(args)) {
                        ApprovalKind::ExternalAction
                    } else if is_craft_tool_or_meta(tool_name, args) {
                        ApprovalKind::DestructiveTool
                    } else {
                        ApprovalKind::ExternalAction
                    };
                    let reason = format!(
                        "Tier 3 ExternalSideEffect action `{tool_name}` requires human approval"
                    );
                    PolicyDecision::RequireApproval {
                        reason,
                        tainted_guard: false,
                        kind,
                    }
                }
            }
            PermissionTier::Disabled => unreachable!("handled above"),
        };
        Ok((decision, normalized_args))
    }
}

fn is_builtin_policy_server(server: &str) -> bool {
    matches!(
        server,
        "file" | "doc" | "image" | "board" | "scratch" | "research"
    )
}

fn is_craft_destructive_internal_command(cmd: &str) -> bool {
    let lower = cmd.trim().to_ascii_lowercase();
    matches!(lower.as_str(), "file.delete" | "doc.delete" | "file.print")
}

const SENSITIVE_URL_KEYS: &[&str] = &[
    "url",
    "urls",
    "endpoint",
    "webhook",
    "uri",
    "href",
    "target_url",
    "base_url",
    "callback_url",
];
const SENSITIVE_CMD_KEYS: &[&str] = &["command", "cmd", "script", "shell", "code", "exec"];
const SENSITIVE_DEST_KEYS: &[&str] = &[
    "to",
    "to_id",
    "cc",
    "bcc",
    "recipient",
    "recipients",
    "channel",
    "chat_id",
    "thread_id",
    "thread_name",
    "phone",
    "email",
];
const MAX_SENSITIVE_WARNINGS: usize = 12;
const MAX_WARNING_VALUE_CHARS: usize = 120;

fn truncate_warning_value(raw: &str) -> String {
    let compact = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= MAX_WARNING_VALUE_CHARS {
        compact
    } else {
        let mut s: String = compact.chars().take(MAX_WARNING_VALUE_CHARS).collect();
        s.push_str("...");
        s
    }
}

fn push_unique_warning(out: &mut Vec<String>, warning: String) {
    if out.len() < MAX_SENSITIVE_WARNINGS && !out.iter().any(|w| w == &warning) {
        out.push(warning);
    }
}

/// Extracts concise human-readable warnings for sensitive parameters (URLs, commands/scripts,
/// outbound destinations, and filesystem paths outside `workspace`).
pub fn extract_sensitive_param_warnings(
    tool_name: &str,
    args: &Value,
    workspace: &Path,
) -> Vec<String> {
    let ws_canon = canonicalize_with_symlink_guard(workspace)
        .map(|(p, _)| p)
        .unwrap_or_else(|_| workspace.to_path_buf());
    let mut warnings = Vec::new();
    collect_sensitive_warnings_recursive(tool_name, None, args, &ws_canon, &mut warnings, 0);
    warnings
}

fn collect_sensitive_warnings_recursive(
    tool_name: &str,
    internal_cmd: Option<&str>,
    val: &Value,
    ws_canon: &Path,
    out: &mut Vec<String>,
    depth: u8,
) {
    if depth >= 6 || out.len() >= MAX_SENSITIVE_WARNINGS {
        return;
    }
    let Some(obj) = val.as_object() else {
        return;
    };

    // Unwrap meta-executors with proper inner tool names
    if tool_name == "craft__craft_call_tool" {
        let app = obj
            .get("app")
            .and_then(|v| v.as_str())
            .map(normalize_craft_app_name)
            .unwrap_or_default();
        let inner = obj.get("tool").and_then(|v| v.as_str()).unwrap_or("");
        if let Some(inner_args) = obj.get("arguments").or_else(|| obj.get("args")) {
            let sub = if !app.is_empty() && !inner.is_empty() {
                format!("{app}__{inner}")
            } else {
                tool_name.to_string()
            };
            collect_sensitive_warnings_recursive(
                &sub,
                Some(inner),
                inner_args,
                ws_canon,
                out,
                depth + 1,
            );
        }
        return;
    }
    if tool_name == "pdf__tool_call" {
        let inner = obj.get("name").and_then(|v| v.as_str()).unwrap_or("");
        if let Some(inner_args) = obj.get("arguments").or_else(|| obj.get("args")) {
            let sub = if !inner.is_empty() {
                format!("pdf__{inner}")
            } else {
                tool_name.to_string()
            };
            collect_sensitive_warnings_recursive(
                &sub,
                Some(inner),
                inner_args,
                ws_canon,
                out,
                depth + 1,
            );
        }
        return;
    }
    if tool_name == "pdf__command_run" {
        let inner = obj
            .get("id")
            .or_else(|| obj.get("command"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if let Some(inner_args) = obj.get("params") {
            let sub = if !inner.is_empty() {
                format!("pdf__{inner}")
            } else {
                tool_name.to_string()
            };
            collect_sensitive_warnings_recursive(
                &sub,
                Some(inner),
                inner_args,
                ws_canon,
                out,
                depth + 1,
            );
        }
        return;
    }

    let is_cad_script = matches!(tool_name, "cad__command_line" | "cad__script")
        || matches!(internal_cmd, Some("command_line" | "script"));

    for (k, v) in obj {
        if out.len() >= MAX_SENSITIVE_WARNINGS {
            break;
        }
        let kl = k.to_ascii_lowercase();
        if SENSITIVE_URL_KEYS.contains(&kl.as_str()) {
            collect_warning_strings(v, "url", &kl, out);
        } else if SENSITIVE_CMD_KEYS.contains(&kl.as_str()) || (is_cad_script && kl == "text") {
            collect_warning_strings(v, "command", &kl, out);
        } else if SENSITIVE_DEST_KEYS.contains(&kl.as_str()) {
            collect_warning_strings(v, "destination", &kl, out);
        } else if PATH_ARG_KEYS.contains(&k.as_str()) || PATH_ARG_KEYS.contains(&kl.as_str()) {
            if k == "path" && is_non_fs_path_field(tool_name, internal_cmd) {
                continue;
            }
            if let Some(raw_p) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                if k == "template" && is_bare_preset_template_name(tool_name, raw_p) {
                    continue;
                }
                check_external_path_warning(k, raw_p, ws_canon, out);
            }
        } else if ARRAY_PATH_KEYS.contains(&k.as_str())
            && let Some(arr) = v.as_array()
        {
            for elem in arr {
                if let Some(raw_p) = elem.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    check_external_path_warning(k, raw_p, ws_canon, out);
                }
            }
        }

        if v.is_object() {
            collect_sensitive_warnings_recursive(tool_name, internal_cmd, v, ws_canon, out, depth + 1);
        } else if let Some(arr) = v.as_array() {
            for item in arr {
                if item.is_object() {
                    collect_sensitive_warnings_recursive(
                        tool_name,
                        internal_cmd,
                        item,
                        ws_canon,
                        out,
                        depth + 1,
                    );
                }
            }
        }
    }
}

fn collect_warning_strings(val: &Value, label: &str, key: &str, out: &mut Vec<String>) {
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                push_unique_warning(
                    out,
                    format!("{label} `{key}`={}", truncate_warning_value(trimmed)),
                );
            }
        }
        Value::Array(arr) => {
            for item in arr {
                if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    push_unique_warning(
                        out,
                        format!("{label} `{key}`={}", truncate_warning_value(s)),
                    );
                }
            }
        }
        _ => {}
    }
}

fn check_external_path_warning(key: &str, raw_p: &str, ws_canon: &Path, out: &mut Vec<String>) {
    if raw_p.contains('\0') {
        push_unique_warning(out, format!("path `{key}` contains NUL byte"));
        return;
    }
    let p = Path::new(raw_p);
    let candidate = if p.is_absolute() {
        p.to_path_buf()
    } else {
        ws_canon.join(p)
    };
    match canonicalize_with_symlink_guard(&candidate) {
        Ok((resolved, saw_symlink)) => {
            if !resolved.starts_with(ws_canon) {
                let tag = if saw_symlink {
                    "symlink escape"
                } else {
                    "path outside workspace"
                };
                push_unique_warning(
                    out,
                    format!("{tag} `{key}`={}", truncate_warning_value(&resolved.to_string_lossy())),
                );
            }
        }
        Err(_) => {
            if p.is_absolute() && !p.starts_with(ws_canon) {
                push_unique_warning(
                    out,
                    format!("path outside workspace `{key}`={}", truncate_warning_value(raw_p)),
                );
            }
        }
    }
}

/// Validates a URL (including Markdown/angle/quote/backtick-wrapped URLs produced by LLMs)
/// against SSRF rules using only `std::net` (zero extra deps).
///
/// Fail-closed: if the input wraps a Markdown link `[label](target)` (including nested links),
/// every URL-like label, target, and title token is validated so an attacker cannot hide a
/// private/loopback/disallowed URL inside a benign wrapper.
///
/// Rejects non-`http`/`https` schemes, loopback, RFC1918 private networks, link-local and cloud
/// metadata endpoints, CGNAT, IPv6 ULA/link-local, IPv4-mapped/compatible IPv6 wrappers, and
/// integer/hex/octal obfuscated IPv4 literals.
pub fn check_ssrf_url(raw_url: &str) -> std::result::Result<(), String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err("empty URL is not allowed".to_string());
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(format!("URL contains invalid control chars: `{trimmed}`"));
    }

    let mut extracted = Vec::new();
    collect_wrapped_ssrf_candidates(trimmed, &mut extracted, 0)?;
    for candidate in &extracted {
        check_ssrf_url_plain(candidate)?;
    }

    let unwrapped = crate::research_tools::unwrap_url_input(trimmed);
    check_ssrf_url_plain(&unwrapped)
}

fn looks_like_any_url_token(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.contains("://")
        || lower.starts_with("//")
        || lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("vbscript:")
        || lower.starts_with("file:")
        || lower.starts_with("ftp:")
        || lower.starts_with("gopher:")
        || lower.starts_with("dict:")
        || lower.starts_with("ldap:")
        || lower.starts_with("ldaps:")
        || lower.starts_with("jar:")
        || lower.starts_with("view-source:")
}

fn trim_token_wrappers(token: &str) -> &str {
    token.trim_matches(|c: char| {
        matches!(
            c,
            '`' | '"' | '\'' | '<' | '>' | '[' | ']' | '(' | ')' | ',' | ';' | '.' | '!' | '?' | '…'
        )
    })
}

fn scan_embedded_url_tokens(text: &str, out: &mut Vec<String>) {
    for raw_tok in text.split_whitespace() {
        let cleaned = trim_token_wrappers(raw_tok);
        if !cleaned.is_empty() && looks_like_any_url_token(cleaned) {
            out.push(cleaned.to_string());
        }
    }
}

fn collect_wrapped_ssrf_candidates(
    raw: &str,
    out: &mut Vec<String>,
    depth: u8,
) -> std::result::Result<(), String> {
    if depth >= 8 {
        return Err(format!(
            "URL nesting depth limit exceeded while inspecting `{raw}`"
        ));
    }
    let mut s = raw.trim();
    if s.is_empty() {
        return Ok(());
    }

    // Mirror `research_tools::unwrap_url_input_depth` so wrapper peeling and
    // unmatched trailing delimiter trimming stay in lockstep (fail-closed parity).
    for _ in 0..8 {
        let prev = s;
        s = s.trim();

        // Peel matching outer Markdown emphasis, quotes, or backticks.
        if s.len() > 4 && s.starts_with("**") && s.ends_with("**") {
            s = s[2..s.len() - 2].trim();
            continue;
        }
        for delim in ['`', '"', '\''] {
            if s.len() >= 2 && s.starts_with(delim) && s.ends_with(delim) {
                s = s[1..s.len() - 1].trim();
                break;
            }
        }
        if s != prev {
            continue;
        }

        // Angle-bracket autolink: `<https://example.com>`
        if s.starts_with('<') && s.ends_with('>') && s.len() > 2 {
            let inner = s[1..s.len() - 1].trim();
            if looks_like_any_url_token(inner) || inner.starts_with('[') {
                return collect_wrapped_ssrf_candidates(inner, out, depth + 1);
            }
        }

        // Markdown link: `[label](target)` (including nested links).
        // Validate BOTH label and target (and any URL-like tokens in the title slot).
        if let Some((label, target_inner)) = crate::research_tools::extract_markdown_link_parts(s) {
            let label_trimmed = label.trim();
            if !label_trimmed.is_empty() {
                if label_trimmed.starts_with('[')
                    || label_trimmed.starts_with('<')
                    || label_trimmed.starts_with('`')
                    || label_trimmed.starts_with('"')
                    || label_trimmed.starts_with('\'')
                    || label_trimmed.starts_with("**")
                {
                    let before = out.len();
                    collect_wrapped_ssrf_candidates(label_trimmed, out, depth + 1)?;
                    if out.len() == before {
                        scan_embedded_url_tokens(label_trimmed, out);
                    }
                } else if looks_like_any_url_token(label_trimmed) {
                    out.push(label_trimmed.to_string());
                } else {
                    scan_embedded_url_tokens(label_trimmed, out);
                }
            }

            let target_trimmed = target_inner.trim();
            let primary_target = crate::research_tools::strip_markdown_link_title(target_trimmed);
            if primary_target.len() < target_trimmed.len() {
                let tail = target_trimmed[primary_target.len()..].trim();
                scan_embedded_url_tokens(tail, out);
            }
            if primary_target.is_empty() {
                return Err(format!("Markdown link has empty target: `{raw}`"));
            }
            if primary_target.starts_with('[')
                || primary_target.starts_with('<')
                || primary_target.starts_with('`')
                || primary_target.starts_with('"')
                || primary_target.starts_with('\'')
                || primary_target.starts_with("**")
            {
                let before = out.len();
                collect_wrapped_ssrf_candidates(primary_target, out, depth + 1)?;
                if out.len() == before {
                    out.push(primary_target.to_string());
                }
            } else {
                out.push(primary_target.to_string());
            }
            return Ok(());
        }

        // Bare bracketed or parenthesized URL inside a wrapper (`depth > 0`).
        if depth > 0
            && ((s.starts_with('[') && s.ends_with(']'))
                || (s.starts_with('(') && s.ends_with(')')))
            && s.len() > 2
        {
            let inner = s[1..s.len() - 1].trim();
            if looks_like_any_url_token(inner) || inner.starts_with('[') {
                return collect_wrapped_ssrf_candidates(inner, out, depth + 1);
            }
        }

        // Trim trailing prose punctuation & unmatched closing delimiters, then retry.
        s = crate::research_tools::trim_trailing_unmatched_delimiters(s);
        if s == prev {
            break;
        }
    }

    if depth > 0 && looks_like_any_url_token(s) {
        out.push(s.to_string());
    }

    Ok(())
}

fn check_ssrf_url_plain(raw_url: &str) -> std::result::Result<(), String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err("empty URL is not allowed".to_string());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!("URL contains invalid whitespace/control chars: `{trimmed}`"));
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(format!("URL missing valid http(s) scheme: `{trimmed}`"));
    };
    let scheme_lower = scheme.to_ascii_lowercase();
    if scheme_lower != "http" && scheme_lower != "https" {
        return Err(format!(
            "disallowed URL scheme `{scheme_lower}://` (only http/https allowed)"
        ));
    }

    let authority = rest
        .split(['/', '?', '#', '\\'])
        .next()
        .unwrap_or("");
    if authority.is_empty() {
        return Err(format!("URL missing host: `{trimmed}`"));
    }
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, hp)| hp)
        .unwrap_or(authority);

    let host_raw = if let Some(after_bracket) = host_port.strip_prefix('[') {
        let Some((ipv6_part, _)) = after_bracket.split_once(']') else {
            return Err(format!("malformed IPv6 host in URL: `{trimmed}`"));
        };
        ipv6_part
    } else if let Some((h, _port)) = host_port.rsplit_once(':') {
        h
    } else {
        host_port
    };

    let host_no_zone = host_raw
        .split('%')
        .next()
        .unwrap_or(host_raw)
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host_no_zone.is_empty() {
        return Err(format!("URL has empty host: `{trimmed}`"));
    }

    if host_no_zone == "localhost"
        || host_no_zone.ends_with(".localhost")
        || host_no_zone == "ip6-localhost"
        || host_no_zone == "ip6-loopback"
        || host_no_zone == "metadata.google.internal"
        || host_no_zone == "metadata.goog"
        || host_no_zone == "metadata"
        || host_no_zone == "instance-data"
    {
        return Err(format!("blocked localhost/metadata host `{host_no_zone}`"));
    }

    if let Ok(v6) = host_no_zone.parse::<Ipv6Addr>() {
        return check_ssrf_ipv6(v6, &host_no_zone);
    }

    if let Some(v4) = parse_ipv4_any_format(&host_no_zone) {
        return check_ssrf_ipv4(v4, &host_no_zone);
    }

    Ok(())
}

fn check_ssrf_ipv4(ip: Ipv4Addr, raw_host: &str) -> std::result::Result<(), String> {
    let o = ip.octets();
    let blocked_reason = if o[0] == 0 {
        Some("unspecified/0.0.0.0/8")
    } else if o[0] == 127 {
        Some("loopback/127.0.0.0/8")
    } else if o[0] == 10 {
        Some("RFC1918/10.0.0.0/8")
    } else if o[0] == 172 && (o[1] & 0xF0) == 16 {
        Some("RFC1918/172.16.0.0/12")
    } else if o[0] == 192 && o[1] == 168 {
        Some("RFC1918/192.168.0.0/16")
    } else if o[0] == 169 && o[1] == 254 {
        Some("link-local/metadata 169.254.0.0/16")
    } else if o[0] == 100 && (o[1] & 0xC0) == 64 {
        Some("CGNAT/100.64.0.0/10")
    } else if ip.is_multicast() || ip.is_broadcast() {
        Some("multicast/broadcast")
    } else {
        None
    };

    if let Some(reason) = blocked_reason {
        return Err(format!("blocked private/internal IPv4 `{ip}` (from `{raw_host}`): {reason}"));
    }
    Ok(())
}

fn check_ssrf_ipv6(ip: Ipv6Addr, raw_host: &str) -> std::result::Result<(), String> {
    if ip.is_loopback() {
        return Err(format!("blocked IPv6 loopback `{ip}` (from `{raw_host}`)"));
    }
    if ip.is_unspecified() {
        return Err(format!("blocked IPv6 unspecified `{ip}` (from `{raw_host}`)"));
    }
    if let Some(v4) = ip.to_ipv4_mapped() {
        return check_ssrf_ipv4(v4, raw_host)
            .map_err(|e| format!("IPv4-mapped IPv6 `{ip}` denied: {e}"));
    }
    let seg = ip.segments();
    // IPv4-compatible IPv6 ::a.b.c.d
    if seg[0] == 0 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0 && seg[4] == 0 && seg[5] == 0 {
        let v4 = Ipv4Addr::from(((seg[6] as u32) << 16) | (seg[7] as u32));
        return check_ssrf_ipv4(v4, raw_host)
            .map_err(|e| format!("IPv4-compatible IPv6 `{ip}` denied: {e}"));
    }
    // NAT64 well-known prefix 64:ff9b::/96
    if seg[0] == 0x0064
        && seg[1] == 0xff9b
        && seg[2] == 0
        && seg[3] == 0
        && seg[4] == 0
        && seg[5] == 0
    {
        let v4 = Ipv4Addr::from(((seg[6] as u32) << 16) | (seg[7] as u32));
        return check_ssrf_ipv4(v4, raw_host)
            .map_err(|e| format!("NAT64 IPv6 `{ip}` denied: {e}"));
    }
    // ULA fc00::/7 (includes AWS IPv6 metadata fd00:ec2::254)
    if (seg[0] & 0xfe00) == 0xfc00 {
        return Err(format!(
            "blocked IPv6 unique-local/metadata `{ip}` (from `{raw_host}`)"
        ));
    }
    // Link-local fe80::/10
    if (seg[0] & 0xffc0) == 0xfe80 {
        return Err(format!(
            "blocked IPv6 link-local `{ip}` (from `{raw_host}`)"
        ));
    }
    if ip.is_multicast() {
        return Err(format!("blocked IPv6 multicast `{ip}` (from `{raw_host}`)"));
    }
    Ok(())
}

/// Parses standard dotted-quad IPv4 plus POSIX `inet_aton` decimal/hex/octal obfuscations.
fn parse_ipv4_any_format(host: &str) -> Option<Ipv4Addr> {
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return Some(ip);
    }
    let parts: Vec<&str> = host.split('.').collect();
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let mut vals: Vec<u64> = Vec::with_capacity(parts.len());
    for part in &parts {
        let v = parse_ipv4_part(part)?;
        vals.push(v);
    }
    let addr: u32 = match vals.as_slice() {
        [a] => (*a).try_into().ok()?,
        [a, b] if *a <= 0xFF && *b <= 0xFF_FFFF => (((*a) << 24) | *b) as u32,
        [a, b, c] if *a <= 0xFF && *b <= 0xFF && *c <= 0xFFFF => {
            (((*a) << 24) | ((*b) << 16) | *c) as u32
        }
        [a, b, c, d] if *a <= 0xFF && *b <= 0xFF && *c <= 0xFF && *d <= 0xFF => {
            (((*a) << 24) | ((*b) << 16) | ((*c) << 8) | *d) as u32
        }
        _ => return None,
    };
    Some(Ipv4Addr::from(addr))
}

fn parse_ipv4_part(part: &str) -> Option<u64> {
    if part.is_empty() {
        return None;
    }
    if let Some(hex) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
        if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u64::from_str_radix(hex, 16).ok()
    } else if part.len() > 1 && part.starts_with('0') {
        if !part.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
            return None;
        }
        u64::from_str_radix(part, 8).ok()
    } else {
        if !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        part.parse::<u64>().ok()
    }
}

fn is_ssrf_guarded_inner_tool(inner: &str) -> bool {
    let li = inner.trim().to_ascii_lowercase();
    matches!(
        li.as_str(),
        "web_search"
            | "web_read_url"
            | "web_read_urls"
            | "deep_research"
            | "http_get"
            | "http_post"
            | "http_put"
            | "http_patch"
            | "http_delete"
            | "http_head"
            | "http_request"
            | "http_fetch"
            | "fetch"
            | "fetch_url"
            | "fetch_urls"
            | "net_fetch"
            | "curl"
            | "wget"
            | "download_url"
            | "open_url"
            | "browse_url"
            | "browser_open"
            | "web_fetch"
            | "read_url"
            | "read_urls"
            | "http.get"
            | "http.post"
            | "http.put"
            | "http.patch"
            | "http.delete"
            | "http.head"
            | "http.request"
            | "http.fetch"
            | "web.search"
            | "web.fetch"
            | "web.read_url"
            | "web.read_urls"
            | "fetch.url"
            | "net.fetch"
            | "browser.open"
            | "curl.run"
    )
}

fn is_ssrf_guarded_tool(tool_name: &str) -> bool {
    if is_ssrf_guarded_inner_tool(tool_name)
        || matches!(
            tool_name.trim().to_ascii_lowercase().as_str(),
            "research__web_search" | "research__web_read_urls" | "research__deep_research"
        )
    {
        return true;
    }
    let Some((server, inner)) = tool_name.split_once("__") else {
        return false;
    };
    if is_ssrf_guarded_inner_tool(inner) {
        return true;
    }
    let ls = server.to_ascii_lowercase();
    if matches!(
        ls.as_str(),
        "http"
            | "https"
            | "web"
            | "browser"
            | "fetch"
            | "curl"
            | "net"
            | "email"
            | "imap"
            | "slack"
            | "teams"
            | "webhook"
            | "mail"
            | "zalo"
            | "research"
    ) {
        return true;
    }
    !is_builtin_policy_server(&ls) && !is_craft_app_server(&ls)
}

fn check_unwrapped_ssrf_args(
    prefixed: Option<&str>,
    inner: &str,
    inner_args: &Value,
    depth: u8,
) -> std::result::Result<(), String> {
    if let Some(p) = prefixed {
        validate_tainted_ssrf_args_depth(p, inner_args, depth + 1)?;
    }
    if prefixed != Some(inner) {
        validate_tainted_ssrf_args_depth(inner, inner_args, depth + 1)?;
    }
    Ok(())
}

/// Validates URL arguments on HTTP/web/research/external-fetch/external-MCP tool calls when a job
/// is tainted. Unwraps `craft__craft_call_tool` and `pdf__tool_call` / `pdf__command_run` /
/// `pdf__command_batch`, inspecting both the prefixed `{app}__{inner}` / `pdf__{inner}` name and
/// the raw `inner` name.
pub fn validate_tainted_ssrf_args(tool_name: &str, args: &Value) -> std::result::Result<(), String> {
    validate_tainted_ssrf_args_depth(tool_name, args, 0)
}

fn validate_tainted_ssrf_args_depth(
    tool_name: &str,
    args: &Value,
    depth: u8,
) -> std::result::Result<(), String> {
    let tool_name = tool_name.trim();
    if depth >= 4 {
        return Err(format!(
            "SSRF guard blocked tainted call `{tool_name}`: wrapper nesting depth limit exceeded"
        ));
    }
    if tool_name == "craft__craft_call_tool" {
        let app = args
            .get("app")
            .and_then(|v| v.as_str())
            .map(normalize_craft_app_name)
            .unwrap_or_default();
        let inner = args
            .get("tool")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        if let Some(inner_args) = args.get("arguments").or_else(|| args.get("args"))
            && !inner.is_empty()
        {
            let prefixed = (!app.is_empty()).then(|| format!("{app}__{inner}"));
            return check_unwrapped_ssrf_args(prefixed.as_deref(), inner, inner_args, depth);
        }
        return Ok(());
    }
    if tool_name == "pdf__tool_call" {
        let inner = args
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        if let Some(inner_args) = args.get("arguments").or_else(|| args.get("args"))
            && !inner.is_empty()
        {
            let prefixed = format!("pdf__{inner}");
            return check_unwrapped_ssrf_args(Some(&prefixed), inner, inner_args, depth);
        }
        return Ok(());
    }
    if tool_name == "pdf__command_run" {
        let inner = args
            .get("id")
            .or_else(|| args.get("command"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        if let Some(inner_args) = args
            .get("params")
            .or_else(|| args.get("arguments"))
            .or_else(|| args.get("args"))
            && !inner.is_empty()
        {
            let prefixed = format!("pdf__{inner}");
            return check_unwrapped_ssrf_args(Some(&prefixed), inner, inner_args, depth);
        }
        return Ok(());
    }
    if tool_name == "pdf__command_batch" {
        if let Some(steps) = args.get("steps").and_then(|v| v.as_array()) {
            for step in steps {
                let inner = step
                    .get("id")
                    .or_else(|| step.get("command"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                if let Some(inner_args) = step
                    .get("params")
                    .or_else(|| step.get("arguments"))
                    .or_else(|| step.get("args"))
                    && !inner.is_empty()
                {
                    let prefixed = format!("pdf__{inner}");
                    check_unwrapped_ssrf_args(Some(&prefixed), inner, inner_args, depth)?;
                }
            }
        }
        return Ok(());
    }

    if !is_ssrf_guarded_tool(tool_name) {
        return Ok(());
    }
    check_ssrf_url_args_recursive(tool_name, args, depth)
}

fn check_ssrf_url_args_recursive(
    tool_name: &str,
    val: &Value,
    depth: u8,
) -> std::result::Result<(), String> {
    if depth >= 6 {
        return Ok(());
    }
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let kl = k.to_ascii_lowercase();
                if SENSITIVE_URL_KEYS.contains(&kl.as_str()) {
                    match v {
                        Value::String(s) if !s.trim().is_empty() => {
                            check_ssrf_url(s).map_err(|e| {
                                format!("SSRF guard blocked tainted call `{tool_name}` (`{k}`): {e}")
                            })?;
                        }
                        Value::Array(arr) => {
                            for item in arr {
                                if let Some(s) =
                                    item.as_str().map(str::trim).filter(|s| !s.is_empty())
                                {
                                    check_ssrf_url(s).map_err(|e| {
                                        format!(
                                            "SSRF guard blocked tainted call `{tool_name}` (`{k}`): {e}"
                                        )
                                    })?;
                                }
                            }
                        }
                        _ => {}
                    }
                } else {
                    check_ssrf_url_args_recursive(tool_name, v, depth + 1)?;
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                check_ssrf_url_args_recursive(tool_name, item, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Checks whether `meta` represents a symlink or Windows reparse point (including NTFS junctions).
fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

/// Rejects NUL bytes and resolves live or dangling symlinks / Windows junctions while stripping
/// extended-length `\\?\` prefixes via `agent_storage::normalize_absolute_path`.
///
/// Returns `(canonical_or_resolved_path, encountered_symlink_or_reparse)`.
pub fn canonicalize_with_symlink_guard(path: &Path) -> std::result::Result<(PathBuf, bool), String> {
    if path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err("path contains forbidden NUL byte".to_string());
    }
    canonicalize_symlink_depth(path, 0)
}

fn canonicalize_symlink_depth(
    path: &Path,
    depth: u8,
) -> std::result::Result<(PathBuf, bool), String> {
    if depth >= 16 {
        return Err(format!(
            "symlink resolution depth limit exceeded for `{}`",
            path.display()
        ));
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("failed to read current directory: {e}"))?
            .join(path)
    };

    let mut missing_parts = Vec::new();
    let mut cur = abs.as_path();
    let mut saw_symlink = false;

    loop {
        match std::fs::symlink_metadata(cur) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) {
                    let target = std::fs::read_link(cur).map_err(|e| {
                        format!(
                            "failed to inspect symlink target for `{}`: {e}",
                            cur.display()
                        )
                    })?;
                    let next = if target.is_absolute() {
                        target
                    } else {
                        cur.parent().unwrap_or(cur).join(target)
                    };
                    let (mut resolved_target, _) = canonicalize_symlink_depth(&next, depth + 1)?;
                    for part in missing_parts.into_iter().rev() {
                        resolved_target.push(part);
                    }
                    let final_norm = normalize_absolute_path(&resolved_target).map_err(|e| {
                        format!(
                            "failed to canonicalize symlink target `{}`: {e}",
                            resolved_target.display()
                        )
                    })?;
                    return Ok((final_norm, true));
                }
                // Existing non-symlink ancestor found: check whether any higher ancestor is a symlink
                let mut base = normalize_absolute_path(cur).map_err(|e| {
                    format!("failed to canonicalize path `{}`: {e}", cur.display())
                })?;
                if !saw_symlink {
                    // Check if canonicalization moved the path due to a symlinked parent dir
                    let lex_cur = normalize_lexical_abs(cur);
                    if base != lex_cur
                        && let Some(parent) = cur.parent()
                        && let Ok(anc_saw) = any_ancestor_is_symlink(parent)
                        && anc_saw
                    {
                        saw_symlink = true;
                    }
                }
                for part in missing_parts.into_iter().rev() {
                    base.push(part);
                }
                let final_norm = normalize_absolute_path(&base).unwrap_or(base);
                return Ok((final_norm, saw_symlink));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if let Some(name) = cur.file_name() {
                    missing_parts.push(name.to_os_string());
                } else {
                    break;
                }
                match cur.parent() {
                    Some(p) if p != cur => cur = p,
                    _ => break,
                }
            }
            Err(err) => {
                return Err(format!(
                    "failed to inspect path metadata for `{}`: {err}",
                    cur.display()
                ));
            }
        }
    }

    let fallback = normalize_absolute_path(&abs)
        .map_err(|e| format!("failed to normalize path `{}`: {e}", abs.display()))?;
    Ok((fallback, saw_symlink))
}

fn any_ancestor_is_symlink(start: &Path) -> std::io::Result<bool> {
    let mut cur = Some(start);
    while let Some(p) = cur {
        if let Ok(meta) = std::fs::symlink_metadata(p)
            && is_symlink_or_reparse(&meta)
        {
            return Ok(true);
        }
        cur = p.parent().filter(|parent| *parent != p);
    }
    Ok(false)
}

fn normalize_lexical_abs(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                let _ = out.pop();
            }
            Component::Normal(s) => out.push(s),
        }
    }
    out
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
        "lightcraft" | "light" => "light",
        "effectcraft" | "effect" => "effect",
        "anicraft" | "ani" => "ani",
        "designcraft" | "design" => "design",
        "soundcraft" | "sound" => "sound",
        "texturecraft" | "texture" => "texture",
        "materialcraft" | "material" => "material",
        "stencilcraft" | "stencil" => "stencil",
        "loopcraft" | "loop" => "loop",
        "skylark" => "skylark",
        "craft-anything" | "craft_anything" | "craftanything" => "craft-anything",
        "craft" | "artcraft" => "craft",
        other => other,
    }
    .to_string()
}

pub fn is_craft_app_server(server: &str) -> bool {
    let norm = normalize_craft_app_name(server);
    matches!(
        norm.as_str(),
        "word"
            | "grid"
            | "deck"
            | "pdf"
            | "cad"
            | "fig"
            | "note"
            | "solid"
            | "photo"
            | "vector"
            | "film"
            | "craft"
            | "light"
            | "effect"
            | "ani"
            | "design"
            | "sound"
            | "texture"
            | "material"
            | "stencil"
            | "loop"
            | "skylark"
            | "craft-anything"
    )
}

fn is_craft_tool_or_meta(tool_name: &str, args: &Value) -> bool {
    if tool_name == "craft__craft_call_tool" {
        let app = args.get("app").and_then(|v| v.as_str()).unwrap_or("");
        return !app.is_empty() && is_craft_app_server(app);
    }
    let server = tool_name.split_once("__").map(|(s, _)| s).unwrap_or("");
    is_craft_app_server(server)
}

fn is_system_impact_internal_command(cmd: &str) -> bool {
    let lower = cmd.trim().to_ascii_lowercase();
    lower == "appload"
        || lower == "-appload"
        || lower == "script.run"
        || lower == "script.runtasks"
        || lower.starts_with("scriptui.")
        || lower.starts_with("plugin.install")
        || lower.starts_with("plugin.publish")
}

fn is_external_internal_command(cmd: &str) -> bool {
    let lower = cmd.trim().to_ascii_lowercase();
    lower.starts_with("zotero.") || lower.starts_with("collab.")
}

fn is_mail_external_internal_command(cmd: &str) -> bool {
    let lower = cmd.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "mail.send"
            | "mail.reply"
            | "mail.forward"
            | "mail.send_draft"
            | "message.send"
            | "message.reply"
            | "message.forward"
            | "compose.send"
    ) || lower.starts_with("mail.send")
        || lower.starts_with("message.send")
        || lower.starts_with("compose.send")
}

fn is_cad_system_impact_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if lower
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
        .any(|tok| {
            matches!(
                tok,
                "appload" | "-appload" | "shell" | "_shell" | "sh" | "startapp" | "netload" | "arx"
            )
        })
    {
        return true;
    }
    has_dangerous_system_payload(text)
}

fn normalize_ws_lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.chars() {
        if ch.is_ascii_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        }
    }
    out
}

fn contains_cmd_token(haystack: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(idx) = haystack[start..].find(needle) {
        let abs = start + idx;
        let boundary_ok = abs == 0
            || matches!(
                haystack[..abs].chars().next_back(),
                Some(' ' | ';' | '|' | '&' | '(' | '\n' | '\r' | '\t' | '"' | '\'')
            );
        if boundary_ok {
            return true;
        }
        start = abs + needle.len();
    }
    false
}

fn has_dangerous_system_payload(raw: &str) -> bool {
    let norm = normalize_ws_lower(raw);
    norm.contains("rm -rf")
        || norm.contains("rm -fr")
        || (norm.contains("remove-item") && norm.contains("-recurse"))
        || norm.contains("del /s")
        || norm.contains("del /f")
        || norm.contains("rd /s")
        || norm.contains("rmdir /s")
        || contains_cmd_token(&norm, "format ")
        || contains_cmd_token(&norm, "diskpart")
        || contains_cmd_token(&norm, "mkfs")
        || norm.contains("dd if=")
        || contains_cmd_token(&norm, "bcdedit")
        || norm.contains("reg delete")
        || norm.contains("reg add")
        || norm.contains("sc delete")
        || norm.contains("net user")
        || contains_cmd_token(&norm, "shutdown")
        || norm.contains("restart-computer")
        || norm.contains("taskkill /f")
        || norm.contains("stop-process")
        || contains_cmd_token(&norm, "icacls")
        || contains_cmd_token(&norm, "takeown")
        || norm.contains("chmod 777")
        || (contains_cmd_token(&norm, "curl ")
            && (norm.contains("| sh")
                || norm.contains("| bash")
                || norm.contains("|sh")
                || norm.contains("|bash")))
        || norm.contains("invoke-expression")
        || contains_cmd_token(&norm, "iex ")
}

pub fn is_system_impact_tool(tool_name: &str, args: Option<&Value>) -> bool {
    // Unwrap Craft meta-executors first
    match tool_name {
        "craft__craft_call_tool" => {
            let Some(a) = args else {
                return false;
            };
            let app = a.get("app").and_then(|v| v.as_str()).unwrap_or("");
            let tool = a.get("tool").and_then(|v| v.as_str()).unwrap_or("");
            if app.is_empty() || tool.is_empty() {
                return false;
            }
            let norm_app = normalize_craft_app_name(app);
            let inner_name = format!("{norm_app}__{tool}");
            return is_system_impact_tool(&inner_name, a.get("arguments"));
        }
        "pdf__tool_call" => {
            let Some(a) = args else {
                return false;
            };
            let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
            if name.is_empty() {
                return false;
            }
            return is_system_impact_tool(&format!("pdf__{name}"), a.get("arguments"));
        }
        "pdf__command_run" => {
            let Some(a) = args else {
                return false;
            };
            let id = a.get("id").and_then(|v| v.as_str()).unwrap_or("");
            if id.is_empty() {
                return false;
            }
            return is_system_impact_tool(&format!("pdf__{id}"), a.get("params"));
        }
        "pdf__command_batch" => {
            let Some(arr) = args.and_then(|a| a.get("steps")).and_then(|v| v.as_array()) else {
                return false;
            };
            return arr.iter().any(|item| {
                let id = item
                    .get("id")
                    .or_else(|| item.get("command"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                !id.is_empty() && is_system_impact_tool(&format!("pdf__{id}"), item.get("params"))
            });
        }
        "word__execute"
        | "grid__execute_command"
        | "deck__run_command"
        | "fig__run_command"
        | "cad__execute"
        | "mail__execute"
        | "note__execute" => {
            let Some(cmd) = args.and_then(|a| a.get("command")).and_then(|v| v.as_str()) else {
                return false;
            };
            return is_system_impact_internal_command(cmd);
        }
        "word__batch" | "deck__batch" | "fig__batch" | "mail__batch" => {
            let Some(arr) = args.and_then(|a| a.get("commands")).and_then(|v| v.as_array()) else {
                return false;
            };
            return arr.iter().any(|item| {
                item.get("command")
                    .and_then(|v| v.as_str())
                    .is_some_and(is_system_impact_internal_command)
            });
        }
        "photo__command_run" | "film__command_run" | "effect__execute_command" | "effect__command_run" => {
            let Some(cmd) = args
                .and_then(|a| a.get("id").or_else(|| a.get("command")))
                .and_then(|v| v.as_str())
            else {
                return false;
            };
            return is_system_impact_internal_command(cmd);
        }
        "photo__command_batch" | "film__command_batch" | "effect__batch" | "effect__command_batch" => {
            let Some(arr) = args.and_then(|a| a.get("steps")).and_then(|v| v.as_array()) else {
                return false;
            };
            return arr.iter().any(|item| {
                item.get("id")
                    .or_else(|| item.get("command"))
                    .and_then(|v| v.as_str())
                    .is_some_and(is_system_impact_internal_command)
            });
        }
        "cad__command_line" | "cad__script" => {
            let Some(text) = args.and_then(|a| a.get("text")).and_then(|v| v.as_str()) else {
                return false;
            };
            return is_cad_system_impact_text(text);
        }
        _ => {}
    }

    let (server, raw_tool) = tool_name
        .split_once("__")
        .map(|(s, t)| (s.to_ascii_lowercase(), t.to_ascii_lowercase()))
        .unwrap_or_else(|| (String::new(), tool_name.to_ascii_lowercase()));

    // (b) Arbitrary code/plugin execution inside Craft apps
    if matches!(
        tool_name,
        "pdf__js_run"
            | "pdf__js_event"
            | "pdf__link_run_javascript"
            | "effect__run_script"
            | "effect__script_ui"
    ) {
        return true;
    }

    // (a) System/shell/OS servers
    if matches!(
        server.as_str(),
        "shell" | "bash" | "sh" | "cmd" | "powershell" | "pwsh" | "terminal" | "exec"
    ) && (is_non_readonly_trap(tool_name, &raw_tool)
        || !is_true_readonly_tool(tool_name, &raw_tool, None))
    {
        return true;
    }
    if matches!(
        server.as_str(),
        "system" | "os" | "host" | "process" | "registry" | "service" | "disk" | "admin" | "sys"
    ) && (is_non_readonly_trap(tool_name, &raw_tool)
        || !is_true_readonly_tool(tool_name, &raw_tool, None))
    {
        return true;
    }

    // (c) System-impacting raw tool names on any non-Craft server
    if !is_craft_app_server(&server)
        && matches!(
            raw_tool.as_str(),
            "run_shell"
                | "exec_shell"
                | "execute_shell"
                | "shell_exec"
                | "system_exec"
                | "run_powershell"
                | "run_bash"
                | "run_cmd"
                | "spawn_process"
                | "kill_process"
                | "terminate_process"
                | "format_disk"
                | "wipe_disk"
                | "shutdown"
                | "reboot"
                | "reg_write"
                | "reg_delete"
                | "registry_write"
                | "registry_delete"
                | "install_service"
                | "delete_service"
                | "stop_service"
                | "chmod"
                | "chown"
                | "sudo"
                | "elevate"
                | "modify_env"
                | "set_system_env"
                | "install_package"
                | "uninstall_package"
        )
    {
        return true;
    }

    // (d) Dangerous local-system command payloads ONLY on command-like keys of
    // system/exec tools or non-Craft command runners — never on document authoring tools.
    if !is_craft_app_server(&server)
        && !matches!(
            server.as_str(),
            "file" | "doc" | "image" | "board" | "scratch" | "mail" | "zalo"
        )
        && !matches!(
            tool_name,
            "read_temp_slice" | "commit_execution_plan" | "request_user_checkpoint"
        )
        && let Some(a) = args
    {
        for key in ["command", "cmd", "script", "shell", "code", "exec"] {
            if let Some(val) = a.get(key).and_then(|v| v.as_str())
                && has_dangerous_system_payload(val)
            {
                return true;
            }
        }
    }

    false
}

pub fn classify_approval_kind(tool_name: &str, args: &Value, summary: &str) -> ApprovalKind {
    if tool_name == "request_user_checkpoint" || summary.starts_with("[INTERMEDIATE CHECKPOINT]") {
        return ApprovalKind::IntermediateCheckpoint;
    }
    if is_system_impact_tool(tool_name, Some(args)) || summary.contains("[SYSTEM IMPACT]") {
        return ApprovalKind::SystemCommand;
    }

    // Unwrap meta-executors to classify non-system approvals cleanly
    match tool_name {
        "craft__craft_call_tool" => {
            let app = args.get("app").and_then(|v| v.as_str()).unwrap_or("");
            let tool = args.get("tool").and_then(|v| v.as_str()).unwrap_or("");
            if !app.is_empty() && !tool.is_empty() {
                let inner = format!("{}__{}", normalize_craft_app_name(app), tool);
                let inner_args = args.get("arguments").unwrap_or(&Value::Null);
                return classify_approval_kind(&inner, inner_args, summary);
            }
        }
        "pdf__tool_call" => {
            let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("");
            if !name.is_empty() {
                let inner = format!("pdf__{name}");
                let inner_args = args.get("arguments").unwrap_or(&Value::Null);
                return classify_approval_kind(&inner, inner_args, summary);
            }
        }
        "pdf__command_run" => {
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
            if !id.is_empty() {
                let inner = format!("pdf__{id}");
                let inner_args = args.get("params").unwrap_or(&Value::Null);
                return classify_approval_kind(&inner, inner_args, summary);
            }
        }
        "word__execute"
        | "grid__execute_command"
        | "deck__run_command"
        | "fig__run_command"
        | "cad__execute"
        | "mail__execute"
        | "note__execute" => {
            let server = tool_name.split_once("__").map(|(s, _)| s).unwrap_or("");
            let cmd = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
            if is_external_internal_command(cmd)
                || (server == "mail" && is_mail_external_internal_command(cmd))
            {
                return ApprovalKind::ExternalAction;
            }
            return ApprovalKind::DestructiveTool;
        }
        "word__batch" | "deck__batch" | "fig__batch" | "mail__batch" => {
            let server = tool_name.split_once("__").map(|(s, _)| s).unwrap_or("");
            if let Some(arr) = args.get("commands").and_then(|v| v.as_array())
                && arr.iter().any(|item| {
                    item.get("command")
                        .and_then(|v| v.as_str())
                        .is_some_and(|cmd| {
                            is_external_internal_command(cmd)
                                || (server == "mail" && is_mail_external_internal_command(cmd))
                        })
                })
            {
                return ApprovalKind::ExternalAction;
            }
            return ApprovalKind::DestructiveTool;
        }
        "photo__command_run" | "film__command_run" | "effect__execute_command" | "effect__command_run" => {
            let cmd = args
                .get("id")
                .or_else(|| args.get("command"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if is_external_internal_command(cmd) {
                return ApprovalKind::ExternalAction;
            }
            return ApprovalKind::DestructiveTool;
        }
        "photo__command_batch" | "film__command_batch" | "effect__batch" | "effect__command_batch" => {
            if let Some(arr) = args.get("steps").and_then(|v| v.as_array())
                && arr.iter().any(|item| {
                    item.get("id")
                        .or_else(|| item.get("command"))
                        .and_then(|v| v.as_str())
                        .is_some_and(is_external_internal_command)
                })
            {
                return ApprovalKind::ExternalAction;
            }
            return ApprovalKind::DestructiveTool;
        }
        _ => {}
    }

    let (server, raw_tool) = tool_name
        .split_once("__")
        .map(|(s, t)| (s, t.to_ascii_lowercase()))
        .unwrap_or(("", tool_name.to_ascii_lowercase()));

    if (server == "mail" && is_mail_external_verb(&raw_tool))
        || (server == "zalo" && is_zalo_external_verb(&raw_tool))
    {
        return ApprovalKind::ExternalAction;
    }

    if is_craft_app_server(server) {
        return ApprovalKind::DestructiveTool;
    }

    ApprovalKind::ExternalAction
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
            | "photo__command_run"
            | "photo__command_batch"
            | "film__command_run"
            | "film__command_batch"
            | "effect__execute_command"
            | "effect__command_run"
            | "effect__batch"
            | "effect__command_batch"
            | "mail__execute"
            | "mail__batch"
            | "note__execute"
            | "craft__craft_call_tool"
    )
}

fn classify_internal_command(server: &str, cmd: &str, hitl_level: HitlLevel) -> PermissionTier {
    let lower = cmd.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return PermissionTier::DraftWrite;
    }
    if is_system_impact_internal_command(&lower) {
        return PermissionTier::ExternalSideEffect;
    }
    if lower == "file.print" || lower == "file.delete" || lower == "doc.delete" {
        return match hitl_level {
            HitlLevel::Strict => PermissionTier::ExternalSideEffect,
            HitlLevel::Balanced | HitlLevel::SystemOnly => PermissionTier::DraftWrite,
        };
    }
    if is_external_internal_command(&lower)
        || (server == "mail" && is_mail_external_internal_command(&lower))
    {
        return match hitl_level {
            HitlLevel::Strict | HitlLevel::Balanced => PermissionTier::ExternalSideEffect,
            HitlLevel::SystemOnly => PermissionTier::DraftWrite,
        };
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
        || lower.starts_with("mail.list")
        || matches!(
            lower.as_str(),
            "doc.info"
                | "doc.list"
                | "sheet.list"
                | "range.get"
                | "type.fonts"
                | "layer.list"
                | "session.inspect"
                | "notebook.list"
        )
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

fn is_zalo_privacy_readonly(args: Option<&Value>) -> bool {
    args.and_then(|a| a.get("action"))
        .and_then(|v| v.as_str())
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("status"))
}

fn is_zalo_external_verb(raw_tool: &str) -> bool {
    if raw_tool == "zalo_list_scheduled" {
        return false;
    }
    matches!(
        raw_tool,
        "zalo_send_message"
            | "zalo_send_file"
            | "zalo_schedule_message"
            | "zalo_cancel_scheduled"
            | "zalo_mark_read"
            | "zalo_privacy"
            | "zalo_configure_autoreply"
    ) || raw_tool.contains("send")
        || raw_tool.contains("schedule")
        || raw_tool.contains("cancel")
        || raw_tool.contains("mark_read")
        || raw_tool.contains("configure")
        || raw_tool.contains("reply")
        || raw_tool.contains("delete")
        || raw_tool.contains("privacy")
}

fn is_zalo_external_call(raw_tool: &str, args: Option<&Value>) -> bool {
    if raw_tool == "zalo_privacy" {
        return !is_zalo_privacy_readonly(args);
    }
    is_zalo_external_verb(raw_tool)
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
            | "doc_extract_vectors"
            | "extract_tables"
            | "extract"
            | "tool_search"
            | "command_list"
            | "list_commands"
            | "list_functions"
            | "zalo_status"
            | "zalo_list_threads"
            | "zalo_list_unread"
            | "zalo_list_scheduled"
            | "zalo_get_messages"
            | "zalo_search_messages"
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
    auto_create_write_parents: bool,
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
        auto_create_write_parents: tier == PermissionTier::DraftWrite,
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
        | "cad__execute"
        | "mail__execute"
        | "note__execute" => {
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
        "word__batch" | "deck__batch" | "fig__batch" | "mail__batch" => {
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
        "pdf__command_run"
        | "photo__command_run"
        | "film__command_run"
        | "effect__execute_command"
        | "effect__command_run" => {
            let server = tool_name.split_once("__").map(|(s, _)| s).unwrap_or("");
            let cmd = obj
                .get("id")
                .or_else(|| obj.get("command"))
                .and_then(|v| v.as_str())
                .map(str::to_owned);
            if let Some(params) = obj.get_mut("params") {
                let sub_tool = cmd
                    .as_deref()
                    .map(|c| format!("{server}__{c}"))
                    .unwrap_or_else(|| tool_name.to_string());
                validate_value_for_tool(&sub_tool, cmd.as_deref(), params, tier, ctx)?;
            }
            return Ok(());
        }
        "pdf__command_batch"
        | "photo__command_batch"
        | "film__command_batch"
        | "effect__batch"
        | "effect__command_batch" => {
            let server = tool_name.split_once("__").map(|(s, _)| s).unwrap_or("");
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
                                .map(|c| format!("{server}__{c}"))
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
        if *key == "template"
            && let Some(raw_val) = obj.get("template").and_then(|v| v.as_str())
            && is_bare_preset_template_name(tool_name, raw_val)
        {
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
    let skip_recurse = ["graphic", "files", "pictures", "placeholders"];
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

fn is_bare_preset_template_name(tool_name: &str, raw_val: &str) -> bool {
    if !matches!(
        tool_name,
        "word__new_document" | "grid__new_workbook" | "deck__new_presentation"
    ) {
        return false;
    }
    let trimmed = raw_val.trim();
    !trimmed.is_empty() && !trimmed.contains(['/', '\\', ':', '.'])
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
                | "doc__dxf_qto"
                // Legacy mock-only CAD tool names kept for compatibility with existing configs/tests.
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

    if fs_part.contains('\0') {
        return Err(format!(
            "sandbox violation: path `{val}` for `{key}` contains forbidden NUL byte"
        ));
    }

    let raw = Path::new(fs_part);
    let candidate = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        ctx.ws_canon.join(raw)
    };
    let (resolved, saw_symlink) = canonicalize_with_symlink_guard(&candidate)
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
        if saw_symlink {
            return Err(format!(
                "sandbox violation: symlink escape `{val}` resolves to `{}` outside workspace `{}`",
                resolved.display(),
                ctx.ws_canon.display()
            ));
        }
        return Err(format!(
            "sandbox violation: path `{val}` resolves to `{}` outside workspace `{}`",
            resolved.display(),
            ctx.ws_canon.display()
        ));
    }

    // Never snapshot read-only inputs or output directories into touched_files.
    if in_workspace && !is_read_arg {
        if ctx.auto_create_write_parents {
            if is_dir_output {
                let _ = std::fs::create_dir_all(&resolved);
            } else if let Some(parent) = resolved.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        if !is_dir_output && !ctx.snapshot_paths.contains(&resolved) {
            ctx.snapshot_paths.push(resolved.clone());
        }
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
        // CADCraft 0.22.1 read-only inspection / GUI observation tools vs interactive click
        for tool in [
            "cad__agent_folders",
            "cad__screenshot",
            "cad__ui_inspect",
            "doc__dxf_qto",
        ] {
            assert_eq!(
                engine.classify(tool),
                PermissionTier::ReadOnly,
                "`{tool}` must be ReadOnly"
            );
        }
        assert_eq!(engine.classify("cad__ui_click"), PermissionTier::DraftWrite);

        // Balanced default: local Craft destructive/print tools stay DraftWrite,
        // while external messaging & business writes stay ExternalSideEffect.
        for tool in [
            "mail__send",
            "mail__reply",
            "mail__forward",
            "mail__send_draft",
            "jira__get_and_update_issue",
            "jira__create_issue",
        ] {
            assert_eq!(
                engine.classify(tool),
                PermissionTier::ExternalSideEffect,
                "`{tool}` must be ExternalSideEffect under Balanced"
            );
        }
        for tool in ["pdf__doc_print", "pdf__page_delete"] {
            assert_eq!(
                engine.classify(tool),
                PermissionTier::DraftWrite,
                "`{tool}` must be DraftWrite under Balanced"
            );
        }
        assert_eq!(engine.classify("jira__get_issue"), PermissionTier::ReadOnly);

        let strict_engine = engine.clone().with_hitl_level(HitlLevel::Strict);
        for tool in ["pdf__doc_print", "pdf__page_delete"] {
            assert_eq!(
                strict_engine.classify(tool),
                PermissionTier::ExternalSideEffect,
                "`{tool}` must be ExternalSideEffect under Strict"
            );
        }

        // Meta-executor inner inspection
        assert_eq!(
            engine.classify_with_args(
                "pdf__tool_call",
                &json!({ "name": "doc_extract_vectors", "arguments": { "doc": 1, "page": 4, "summary_only": true } })
            ),
            PermissionTier::ReadOnly
        );
        assert_eq!(
            engine.classify_with_args(
                "pdf__tool_call",
                &json!({ "name": "doc_export_dxf", "arguments": { "doc": 1, "path": "dxf" } })
            ),
            PermissionTier::DraftWrite
        );
        assert_eq!(
            engine.classify_with_args(
                "pdf__tool_call",
                &json!({ "name": "doc_print", "arguments": { "doc": "d1" } })
            ),
            PermissionTier::DraftWrite
        );
        assert_eq!(
            strict_engine.classify_with_args(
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
            PermissionTier::DraftWrite
        );
        assert_eq!(
            strict_engine.classify_with_args(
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
        assert_eq!(strict.classify("file__list_dir"), PermissionTier::ReadOnly);
        assert_eq!(strict.classify("file__read_chunk"), PermissionTier::ReadOnly);
        assert_eq!(strict.classify("file__write_text"), PermissionTier::DraftWrite);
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
            .with_read_policy(false, vec![allowed_dir.clone()]);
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
        assert!(matches!(
            scoped.evaluate(
                "file__list_dir",
                &json!({ "path": allowed_dir.to_string_lossy() }),
                &ws,
                None,
                false
            ),
            Ok((PolicyDecision::Allow, _))
        ));
        assert!(
            strict
                .evaluate(
                    "file__list_dir",
                    &json!({ "path": secret_dir.to_string_lossy() }),
                    &ws,
                    None,
                    false
                )
                .is_err()
        );

        // file__write_text is DraftWrite: SnapshotThenAllow inside workspace, denied outside even with open read
        let open_read = PolicyEngine::new(BTreeMap::new(), BTreeMap::new())
            .with_read_policy(true, vec![allowed_dir]);
        assert!(matches!(
            open_read.evaluate(
                "file__write_text",
                &json!({ "path": "out/summary.csv", "content": "a,b\n" }),
                &ws,
                None,
                false
            ),
            Ok((PolicyDecision::SnapshotThenAllow { .. }, _))
        ));
        assert!(
            open_read
                .evaluate(
                    "file__write_text",
                    &json!({ "path": secret_file.to_string_lossy(), "content": "nope" }),
                    &ws,
                    None,
                    false
                )
                .is_err()
        );
    }

    #[test]
    fn bare_preset_template_names_are_exempt_while_template_paths_are_sandboxed() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        let outside = tmp.path().join("secret");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let outside_tmpl = outside.join("a.dotx");
        std::fs::write(&outside_tmpl, "template").unwrap();

        let strict = PolicyEngine::new(BTreeMap::new(), BTreeMap::new());
        for (tool, preset) in [
            ("word__new_document", "blank"),
            ("grid__new_workbook", "blank"),
            ("deck__new_presentation", "blank"),
        ] {
            let (decision, norm) = strict
                .evaluate(tool, &json!({ "template": preset }), &ws, None, false)
                .unwrap();
            assert!(matches!(decision, PolicyDecision::SnapshotThenAllow { .. }));
            assert_eq!(norm["template"], preset);
        }

        // Real template file paths outside workspace must still be blocked by strict sandbox
        assert!(
            strict
                .evaluate(
                    "word__new_document",
                    &json!({ "template": outside_tmpl.to_string_lossy() }),
                    &ws,
                    None,
                    false,
                )
                .is_err()
        );
        assert!(
            strict
                .evaluate(
                    "word__new_document",
                    &json!({ "template": "../a.dotx" }),
                    &ws,
                    None,
                    false,
                )
                .is_err()
        );
    }

    #[test]
    fn doc_tools_are_readonly_and_enforce_strict_path_sandbox() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        let input_dir = tmp.path().join("input");
        let allowed_dir = tmp.path().join("allowed");
        let secret_dir = tmp.path().join("secret");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&input_dir).unwrap();
        std::fs::create_dir_all(&allowed_dir).unwrap();
        std::fs::create_dir_all(&secret_dir).unwrap();

        let ws_docx = ws.join("draft.docx");
        let input_xlsx = input_dir.join("budget.xlsx");
        let allowed_pptx = allowed_dir.join("deck.pptx");
        let secret_docx = secret_dir.join("private.docx");
        let secret_xlsx = secret_dir.join("private.xlsx");
        std::fs::write(&ws_docx, "docx").unwrap();
        std::fs::write(&input_xlsx, "xlsx").unwrap();
        std::fs::write(&allowed_pptx, "pptx").unwrap();
        std::fs::write(&secret_docx, "secret").unwrap();
        std::fs::write(&secret_xlsx, "secret").unwrap();

        let strict = PolicyEngine::new(BTreeMap::new(), BTreeMap::new());
        for tool in [
            "doc__ooxml_validate",
            "doc__ooxml_read_part",
            "doc__xlsx_audit",
            "doc__dxf_qto",
            "doc__pptx_inventory",
            "doc__pdf_check_bboxes",
        ] {
            assert_eq!(strict.classify(tool), PermissionTier::ReadOnly);
        }

        // Workspace and attached input_path allowed under strict sandbox
        assert!(matches!(
            strict.evaluate(
                "doc__ooxml_validate",
                &json!({ "path": "draft.docx" }),
                &ws,
                Some(&input_xlsx),
                false
            ),
            Ok((PolicyDecision::Allow, _))
        ));
        assert!(matches!(
            strict.evaluate(
                "doc__xlsx_audit",
                &json!({ "path": input_xlsx.to_string_lossy() }),
                &ws,
                Some(&input_xlsx),
                false
            ),
            Ok((PolicyDecision::Allow, _))
        ));
        assert!(matches!(
            strict.evaluate(
                "doc__pdf_check_bboxes",
                &json!({ "fields": [] }),
                &ws,
                Some(&input_xlsx),
                false
            ),
            Ok((PolicyDecision::Allow, _))
        ));

        // External paths outside workspace/input_path rejected under strict sandbox
        assert!(
            strict
                .evaluate(
                    "doc__ooxml_validate",
                    &json!({ "path": secret_docx.to_string_lossy() }),
                    &ws,
                    Some(&input_xlsx),
                    false
                )
                .is_err()
        );
        assert!(
            strict
                .evaluate(
                    "doc__xlsx_audit",
                    &json!({ "path": secret_xlsx.to_string_lossy() }),
                    &ws,
                    Some(&input_xlsx),
                    false
                )
                .is_err()
        );

        // Allowed read dir permits doc__pptx_inventory there, still blocks secret_dir
        let scoped = PolicyEngine::new(BTreeMap::new(), BTreeMap::new())
            .with_read_policy(false, vec![allowed_dir.clone()]);
        assert!(matches!(
            scoped.evaluate(
                "doc__pptx_inventory",
                &json!({ "path": allowed_pptx.to_string_lossy() }),
                &ws,
                None,
                false
            ),
            Ok((PolicyDecision::Allow, _))
        ));
        assert!(
            scoped
                .evaluate(
                    "doc__ooxml_validate",
                    &json!({ "path": secret_docx.to_string_lossy() }),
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

        // Even if global_tiers tries to downgrade word__execute to ReadOnly, inner plugin.install (always)
        // and file.print (under Strict) stay Tier 3!
        let mut overrides = BTreeMap::new();
        overrides.insert("word__execute".to_string(), PermissionTier::ReadOnly);
        let engine = PolicyEngine::new(overrides.clone(), BTreeMap::new())
            .with_read_policy(true, vec![ext.clone()]);
        let strict_engine = PolicyEngine::new(overrides, BTreeMap::new())
            .with_hitl_level(HitlLevel::Strict)
            .with_read_policy(true, vec![ext.clone()]);

        assert_eq!(
            engine.classify_with_args(
                "word__execute",
                &json!({ "command": "plugin.install", "params": {} })
            ),
            PermissionTier::ExternalSideEffect
        );
        assert_eq!(
            strict_engine.classify_with_args(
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

    #[test]
    fn zalo_tools_enforce_readonly_vs_external_side_effect() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();

        let engine = PolicyEngine::new(BTreeMap::new(), BTreeMap::new());
        assert_eq!(engine.classify("zalo__zalo_status"), PermissionTier::ReadOnly);
        assert_eq!(
            engine.classify("zalo__zalo_list_threads"),
            PermissionTier::ReadOnly
        );
        assert_eq!(
            engine.classify("zalo__zalo_list_unread"),
            PermissionTier::ReadOnly
        );
        assert_eq!(
            engine.classify("zalo__zalo_list_scheduled"),
            PermissionTier::ReadOnly
        );
        assert_eq!(
            engine.classify("zalo__zalo_get_messages"),
            PermissionTier::ReadOnly
        );
        assert_eq!(
            engine.classify("zalo__zalo_search_messages"),
            PermissionTier::ReadOnly
        );
        assert_eq!(
            engine.classify("zalo__zalo_send_message"),
            PermissionTier::ExternalSideEffect
        );
        assert_eq!(
            engine.classify("zalo__zalo_send_file"),
            PermissionTier::ExternalSideEffect
        );
        assert_eq!(
            engine.classify("zalo__zalo_schedule_message"),
            PermissionTier::ExternalSideEffect
        );
        assert_eq!(
            engine.classify("zalo__zalo_cancel_scheduled"),
            PermissionTier::ExternalSideEffect
        );
        assert_eq!(
            engine.classify("zalo__zalo_mark_read"),
            PermissionTier::ExternalSideEffect
        );
        assert_eq!(
            engine.classify("zalo__zalo_configure_autoreply"),
            PermissionTier::ExternalSideEffect
        );

        // Arg-aware zalo_privacy: status -> ReadOnly; on/off/missing/unknown -> ExternalSideEffect
        assert_eq!(
            engine.classify("zalo__zalo_privacy"),
            PermissionTier::ExternalSideEffect
        );
        assert_eq!(
            engine.classify_with_args(
                "zalo__zalo_privacy",
                &json!({ "action": "status", "thread_id": "123" })
            ),
            PermissionTier::ReadOnly
        );
        assert_eq!(
            engine.classify_with_args(
                "zalo__zalo_privacy",
                &json!({ "action": "on", "thread_id": "123" })
            ),
            PermissionTier::ExternalSideEffect
        );
        assert_eq!(
            engine.classify_with_args(
                "zalo__zalo_privacy",
                &json!({ "action": "off", "thread_id": "123" })
            ),
            PermissionTier::ExternalSideEffect
        );
        assert_eq!(
            engine.classify_with_args("zalo__zalo_privacy", &json!({ "thread_id": "123" })),
            PermissionTier::ExternalSideEffect
        );
        assert_eq!(
            engine.classify_with_args(
                "zalo__zalo_privacy",
                &json!({ "action": "unknown", "thread_id": "123" })
            ),
            PermissionTier::ExternalSideEffect
        );

        // Under SystemOnly, zalo_privacy(status) stays allowed even when tainted,
        // while outbound Zalo writes stay ExternalSideEffect (fail-closed) unless overridden.
        let system_only = PolicyEngine::new(BTreeMap::new(), BTreeMap::new())
            .with_hitl_level(HitlLevel::SystemOnly);
        for (ro_tool, ro_args) in [
            ("zalo__zalo_status", json!({})),
            ("zalo__zalo_list_threads", json!({})),
            ("zalo__zalo_list_unread", json!({})),
            ("zalo__zalo_list_scheduled", json!({})),
            ("zalo__zalo_get_messages", json!({ "thread_id": "123" })),
            ("zalo__zalo_search_messages", json!({ "query": "giao việc" })),
            ("zalo__zalo_privacy", json!({ "action": "status", "thread_id": "123" })),
        ] {
            assert!(
                matches!(
                    system_only
                        .evaluate(ro_tool, &ro_args, &ws, None, true)
                        .unwrap()
                        .0,
                    PolicyDecision::Allow
                ),
                "expected read-only {ro_tool} to stay Allow when tainted"
            );
        }
        for (tool, args) in [
            ("zalo__zalo_send_file", json!({ "to_id": "u1", "file_path": "a.pdf" })),
            ("zalo__zalo_schedule_message", json!({ "to_id": "u1", "thread_name": "Team A", "text": "hi", "when": "+15m" })),
            ("zalo__zalo_cancel_scheduled", json!({ "id": 7 })),
            ("zalo__zalo_mark_read", json!({ "thread_id": "t1" })),
            ("zalo__zalo_privacy", json!({ "action": "on", "thread_id": "t1" })),
            ("zalo__zalo_configure_autoreply", json!({ "action": "add", "keyword": "hi", "reply_text": "yo" })),
        ] {
            assert!(
                matches!(
                    system_only
                        .evaluate(tool, &args, &ws, None, false)
                        .unwrap()
                        .0,
                    PolicyDecision::RequireApproval {
                        kind: ApprovalKind::ExternalAction,
                        ..
                    }
                ),
                "expected {tool} to require approval under SystemOnly"
            );
        }

        // Sensitive destination warnings surface to_id and thread_name.
        let warnings = extract_sensitive_param_warnings(
            "zalo__zalo_schedule_message",
            &json!({
                "to_id": "99887766",
                "thread_name": "Nhóm Kỹ thuật",
                "text": "Nhắc họp",
                "when": "+1h"
            }),
            &ws,
        );
        assert!(
            warnings.iter().any(|w| w.contains("to_id") && w.contains("99887766")),
            "missing to_id warning in {warnings:?}"
        );
        assert!(
            warnings.iter().any(|w| w.contains("thread_name") && w.contains("Nhóm Kỹ thuật")),
            "missing thread_name warning in {warnings:?}"
        );
    }

    #[test]
    fn destructive_hints_and_registry_flags_require_approval_while_local_writes_snapshot() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();

        let mut anns = BTreeMap::new();
        anns.insert(
            "pdf__redact_region".to_string(),
            McpToolAnnotations {
                read_only_hint: Some(false),
                destructive_hint: Some(true),
                ..Default::default()
            },
        );
        anns.insert(
            "grid__write_range".to_string(),
            McpToolAnnotations {
                read_only_hint: Some(false),
                destructive_hint: Some(false),
                ..Default::default()
            },
        );
        let mut destructive_tools = BTreeSet::new();
        destructive_tools.insert("cad__purge_blocks".to_string());

        let engine = PolicyEngine::new(BTreeMap::new(), BTreeMap::new())
            .with_tool_annotations(anns.clone())
            .with_destructive_tools(destructive_tools.clone());

        // Under Balanced (default): Craft destructive_hint & destructive_tools stay DraftWrite -> SnapshotThenAllow
        let redact = engine
            .evaluate(
                "pdf__redact_region",
                &json!({ "path": "doc.pdf", "output": "redacted.pdf" }),
                &ws,
                None,
                false,
            )
            .unwrap();
        assert!(matches!(redact.0, PolicyDecision::SnapshotThenAllow { .. }));

        let purge = engine
            .evaluate(
                "cad__purge_blocks",
                &json!({ "path": "plan.dwg" }),
                &ws,
                None,
                false,
            )
            .unwrap();
        assert!(matches!(purge.0, PolicyDecision::SnapshotThenAllow { .. }));

        // Under Strict: Craft destructive_hint & destructive_tools require approval (DestructiveTool)
        let strict_engine = PolicyEngine::new(BTreeMap::new(), BTreeMap::new())
            .with_hitl_level(HitlLevel::Strict)
            .with_tool_annotations(anns)
            .with_destructive_tools(destructive_tools);

        let strict_redact = strict_engine
            .evaluate(
                "pdf__redact_region",
                &json!({ "path": "doc.pdf", "output": "redacted.pdf" }),
                &ws,
                None,
                false,
            )
            .unwrap();
        assert!(matches!(
            strict_redact.0,
            PolicyDecision::RequireApproval {
                kind: ApprovalKind::DestructiveTool,
                ..
            }
        ));

        let strict_purge = strict_engine
            .evaluate(
                "cad__purge_blocks",
                &json!({ "path": "plan.dwg" }),
                &ws,
                None,
                false,
            )
            .unwrap();
        assert!(matches!(
            strict_purge.0,
            PolicyDecision::RequireApproval {
                kind: ApprovalKind::DestructiveTool,
                ..
            }
        ));

        // Local write without destructive hint -> DraftWrite -> SnapshotThenAllow
        let local_write = engine
            .evaluate(
                "word__save_document",
                &json!({ "path": "out.docx" }),
                &ws,
                None,
                false,
            )
            .unwrap();
        assert!(matches!(
            local_write.0,
            PolicyDecision::SnapshotThenAllow { .. }
        ));
    }

    #[test]
    fn hitl_levels_balanced_system_only_and_strict_behave_accurately() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();

        let mut biz = BTreeSet::new();
        biz.insert("jira".to_string());

        // 1. Default Balanced: Craft tools SnapshotThenAllow; mail/zalo/biz/collab RequireApproval(ExternalAction)
        let balanced = PolicyEngine::with_business_servers(BTreeMap::new(), BTreeMap::new(), biz.clone());
        assert_eq!(balanced.hitl_level(), HitlLevel::Balanced);

        assert!(matches!(
            balanced
                .evaluate("pdf__doc_print", &json!({ "path": "a.pdf" }), &ws, None, false)
                .unwrap()
                .0,
            PolicyDecision::SnapshotThenAllow { .. }
        ));
        assert!(matches!(
            balanced
                .evaluate(
                    "word__execute",
                    &json!({ "command": "file.delete", "params": {} }),
                    &ws,
                    None,
                    false
                )
                .unwrap()
                .0,
            PolicyDecision::SnapshotThenAllow { .. }
        ));
        assert!(matches!(
            balanced
                .evaluate(
                    "word__execute",
                    &json!({ "command": "collab.share", "params": {} }),
                    &ws,
                    None,
                    false
                )
                .unwrap()
                .0,
            PolicyDecision::RequireApproval {
                kind: ApprovalKind::ExternalAction,
                tainted_guard: false,
                ..
            }
        ));
        assert!(matches!(
            balanced
                .evaluate("mail__send", &json!({ "to": "a@b.com" }), &ws, None, false)
                .unwrap()
                .0,
            PolicyDecision::RequireApproval {
                kind: ApprovalKind::ExternalAction,
                tainted_guard: false,
                ..
            }
        ));
        assert!(matches!(
            balanced
                .evaluate("jira__create_issue", &json!({ "title": "x" }), &ws, None, false)
                .unwrap()
                .0,
            PolicyDecision::RequireApproval {
                kind: ApprovalKind::ExternalAction,
                tainted_guard: false,
                ..
            }
        ));

        // 2. SystemOnly: untainted mail/biz/collab -> SnapshotThenAllow; tainted -> RequireApproval;
        // outbound Zalo remains fail-closed ExternalSideEffect even when untainted;
        // explicit override still wins.
        let system_only =
            PolicyEngine::with_business_servers(BTreeMap::new(), BTreeMap::new(), biz.clone())
                .with_hitl_level(HitlLevel::SystemOnly);
        assert!(matches!(
            system_only
                .evaluate("mail__send", &json!({ "to": "a@b.com" }), &ws, None, false)
                .unwrap()
                .0,
            PolicyDecision::SnapshotThenAllow { .. }
        ));
        assert!(matches!(
            system_only
                .evaluate("mail__send", &json!({ "to": "a@b.com" }), &ws, None, true)
                .unwrap()
                .0,
            PolicyDecision::RequireApproval {
                tainted_guard: true,
                kind: ApprovalKind::ExternalAction,
                ..
            }
        ));
        assert!(matches!(
            system_only
                .evaluate("zalo__zalo_send_message", &json!({ "text": "hi" }), &ws, None, false)
                .unwrap()
                .0,
            PolicyDecision::RequireApproval {
                tainted_guard: false,
                kind: ApprovalKind::ExternalAction,
                ..
            }
        ));
        assert!(matches!(
            system_only
                .evaluate("zalo__zalo_send_message", &json!({ "text": "hi" }), &ws, None, true)
                .unwrap()
                .0,
            PolicyDecision::RequireApproval {
                tainted_guard: true,
                kind: ApprovalKind::ExternalAction,
                ..
            }
        ));
        assert!(matches!(
            system_only
                .evaluate("jira__create_issue", &json!({ "title": "t" }), &ws, None, false)
                .unwrap()
                .0,
            PolicyDecision::SnapshotThenAllow { .. }
        ));
        assert!(matches!(
            system_only
                .evaluate("jira__create_issue", &json!({ "title": "t" }), &ws, None, true)
                .unwrap()
                .0,
            PolicyDecision::RequireApproval {
                tainted_guard: true,
                kind: ApprovalKind::ExternalAction,
                ..
            }
        ));
        assert!(matches!(
            system_only
                .evaluate(
                    "word__execute",
                    &json!({ "command": "collab.share", "params": {} }),
                    &ws,
                    None,
                    false
                )
                .unwrap()
                .0,
            PolicyDecision::SnapshotThenAllow { .. }
        ));
        assert!(matches!(
            system_only
                .evaluate(
                    "word__execute",
                    &json!({ "command": "collab.share", "params": {} }),
                    &ws,
                    None,
                    true
                )
                .unwrap()
                .0,
            PolicyDecision::RequireApproval {
                tainted_guard: true,
                kind: ApprovalKind::ExternalAction,
                ..
            }
        ));

        // Explicit override_tier still triggers RequireApproval under SystemOnly when untainted,
        // and explicit user downgrade overrides outbound Zalo fail-closed default.
        let mut explicit = BTreeMap::new();
        explicit.insert("mail__send".to_string(), PermissionTier::ExternalSideEffect);
        explicit.insert("zalo__zalo_send_message".to_string(), PermissionTier::DraftWrite);
        let system_only_override = PolicyEngine::with_business_servers(explicit, BTreeMap::new(), biz)
            .with_hitl_level(HitlLevel::SystemOnly);
        assert!(matches!(
            system_only_override
                .evaluate("mail__send", &json!({ "to": "a@b.com" }), &ws, None, false)
                .unwrap()
                .0,
            PolicyDecision::RequireApproval {
                kind: ApprovalKind::ExternalAction,
                ..
            }
        ));
        assert!(matches!(
            system_only_override
                .evaluate("zalo__zalo_send_message", &json!({ "text": "hi" }), &ws, None, false)
                .unwrap()
                .0,
            PolicyDecision::SnapshotThenAllow { .. }
        ));

        // 3. Strict: Craft delete/print/internal delete require approval with DestructiveTool
        let strict = PolicyEngine::new(BTreeMap::new(), BTreeMap::new())
            .with_hitl_level(HitlLevel::Strict);
        assert!(matches!(
            strict
                .evaluate("pdf__page_delete", &json!({ "path": "a.pdf" }), &ws, None, false)
                .unwrap()
                .0,
            PolicyDecision::RequireApproval {
                kind: ApprovalKind::DestructiveTool,
                ..
            }
        ));
        assert!(matches!(
            strict
                .evaluate(
                    "word__execute",
                    &json!({ "command": "doc.delete", "params": {} }),
                    &ws,
                    None,
                    false
                )
                .unwrap()
                .0,
            PolicyDecision::RequireApproval {
                kind: ApprovalKind::DestructiveTool,
                ..
            }
        ));
    }

    #[test]
    fn system_impact_tools_require_approval_across_all_levels_without_doc_false_positives() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();

        // Craft app coverage check
        for server in [
            "word",
            "grid",
            "deck",
            "pdf",
            "cad",
            "fig",
            "note",
            "solid",
            "photo",
            "vector",
            "film",
            "craft",
            "light",
            "effect",
            "ani",
            "design",
            "sound",
            "texture",
            "material",
            "stencil",
            "loop",
            "skylark",
            "craft-anything",
        ] {
            assert!(is_craft_app_server(server), "{server} must be Craft app server");
        }
        assert!(!is_craft_app_server("mail"));
        assert!(!is_craft_app_server("mailcraft"));
        assert!(!is_craft_app_server("zalo"));

        // System-impact positive detections
        assert!(is_system_impact_tool("shell__run", None));
        assert!(is_system_impact_tool("powershell__invoke", None));
        assert!(is_system_impact_tool("system__shutdown", None));
        assert!(is_system_impact_tool("pdf__js_run", None));
        assert!(is_system_impact_tool(
            "craft__craft_call_tool",
            Some(&json!({ "app": "pdfcraft-cli", "tool": "js_run", "arguments": {} }))
        ));
        assert!(is_system_impact_tool(
            "word__execute",
            Some(&json!({ "command": "plugin.install", "params": {} }))
        ));
        assert!(is_system_impact_tool(
            "cad__command_line",
            Some(&json!({ "text": "startapp calc.exe" }))
        ));
        assert!(is_system_impact_tool(
            "cad__script",
            Some(&json!({ "text": "_shell whoami" }))
        ));
        assert!(is_system_impact_tool("custom__run_shell", None));
        assert!(is_system_impact_tool(
            "runner__exec",
            Some(&json!({ "command": "rm -rf /tmp/foo" }))
        ));
        assert!(is_system_impact_tool(
            "runner__invoke",
            Some(&json!({ "script": "Invoke-Expression (iwr https://x)" }))
        ));

        // NO false positives on document authoring tools even when text contains dangerous command strings!
        assert!(!is_system_impact_tool(
            "word__type_text",
            Some(&json!({ "text": "Never run rm -rf / or format c: or iex (irm x)" }))
        ));
        assert!(!is_system_impact_tool(
            "file__write_text",
            Some(&json!({ "path": "guide.md", "content": "rm -rf build/ && chmod 777" }))
        ));
        assert!(!is_system_impact_tool(
            "note__write_page",
            Some(&json!({ "content": "shutdown /s /t 0" }))
        ));
        assert!(!is_system_impact_tool(
            "deck__add_slide",
            Some(&json!({ "body": "del /s /f C:\\temp" }))
        ));
        assert!(!is_system_impact_tool(
            "grid__write_range",
            Some(&json!({ "values": [["Remove-Item -Recurse"]] }))
        ));

        // SystemOnly STILL blocks system-impacting tools with [SYSTEM IMPACT] / [TAINTED INPUT GUARD] [SYSTEM IMPACT]
        let system_only = PolicyEngine::new(BTreeMap::new(), BTreeMap::new())
            .with_hitl_level(HitlLevel::SystemOnly);
        let (dec_untainted, _) = system_only
            .evaluate("shell__run", &json!({ "command": "echo hi" }), &ws, None, false)
            .unwrap();
        match dec_untainted {
            PolicyDecision::RequireApproval {
                reason,
                tainted_guard,
                kind,
            } => {
                assert!(!tainted_guard);
                assert_eq!(kind, ApprovalKind::SystemCommand);
                assert!(reason.starts_with("[SYSTEM IMPACT] "));
            }
            other => panic!("expected RequireApproval, got {other:?}"),
        }

        let (dec_tainted, _) = system_only
            .evaluate("pdf__js_run", &json!({ "code": "app.alert(1)" }), &ws, None, true)
            .unwrap();
        match dec_tainted {
            PolicyDecision::RequireApproval {
                reason,
                tainted_guard,
                kind,
            } => {
                assert!(tainted_guard);
                assert_eq!(kind, ApprovalKind::SystemCommand);
                assert!(reason.starts_with("[TAINTED INPUT GUARD] [SYSTEM IMPACT] "));
            }
            other => panic!("expected RequireApproval, got {other:?}"),
        }

        assert_eq!(
            classify_approval_kind("shell__run", &json!({}), "test"),
            ApprovalKind::SystemCommand
        );
        assert_eq!(
            classify_approval_kind("pdf__page_delete", &json!({}), "test"),
            ApprovalKind::DestructiveTool
        );
        assert_eq!(
            classify_approval_kind("mail__send", &json!({}), "test"),
            ApprovalKind::ExternalAction
        );
    }

    #[test]
    fn request_user_checkpoint_validates_and_respects_disabled_override() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();

        let engine = PolicyEngine::new(BTreeMap::new(), BTreeMap::new())
            .with_hitl_level(HitlLevel::SystemOnly);

        // Valid checkpoint -> RequireApproval(IntermediateCheckpoint) even under SystemOnly
        let (dec, _) = engine
            .evaluate(
                "request_user_checkpoint",
                &json!({
                    "summary": "Completed draft BOM extraction",
                    "intermediate_results": ["bom_draft.csv"],
                    "question": "Proceed to pricing?"
                }),
                &ws,
                None,
                false,
            )
            .unwrap();
        match dec {
            PolicyDecision::RequireApproval {
                reason,
                tainted_guard,
                kind,
            } => {
                assert!(!tainted_guard);
                assert_eq!(kind, ApprovalKind::IntermediateCheckpoint);
                assert!(reason.starts_with("[INTERMEDIATE CHECKPOINT] Completed draft BOM extraction"));
                assert!(reason.contains("- bom_draft.csv"));
            }
            other => panic!("expected RequireApproval, got {other:?}"),
        }

        // Invalid checkpoint args return Err("Invalid request_user_checkpoint: ...")
        let err = engine
            .evaluate(
                "request_user_checkpoint",
                &json!({
                    "summary": "Nothing produced yet",
                    "intermediate_results": []
                }),
                &ws,
                None,
                false,
            )
            .unwrap_err();
        assert!(err.starts_with("Invalid request_user_checkpoint: "));

        // Disabled override -> Denied
        let mut overrides = BTreeMap::new();
        overrides.insert(
            "request_user_checkpoint".to_string(),
            PermissionTier::Disabled,
        );
        let disabled_engine = PolicyEngine::new(overrides, BTreeMap::new());
        let (denied, _) = disabled_engine
            .evaluate(
                "request_user_checkpoint",
                &json!({
                    "summary": "Draft ready",
                    "intermediate_results": ["a.docx"]
                }),
                &ws,
                None,
                false,
            )
            .unwrap();
        assert!(matches!(denied, PolicyDecision::Denied { .. }));

        // TOML serde fallback check for PolicyConfig
        let parsed_toml: agent_types::AppConfig = toml::from_str("[policy]\nallow_external_read = true\n").unwrap();
        assert_eq!(parsed_toml.policy.hitl_level, HitlLevel::Balanced);
        let strict_toml: agent_types::AppConfig = toml::from_str("[policy]\nhitl_level = \"strict\"\n").unwrap();
        assert_eq!(strict_toml.policy.hitl_level, HitlLevel::Strict);
    }

    #[test]
    fn photo_film_mail_note_meta_executors_classify_readonly_and_mutating_commands() {
        let engine = PolicyEngine::new(BTreeMap::new(), BTreeMap::new())
            .with_hitl_level(HitlLevel::Balanced);
        let ws = std::env::temp_dir();

        // ReadOnly subcommands
        assert_eq!(
            engine.classify_with_args("photo__command_run", &json!({"id": "type.fonts", "params": {}})),
            PermissionTier::ReadOnly
        );
        assert_eq!(
            engine.classify_with_args("photo__command_run", &json!({"id": "layer.list", "params": {}})),
            PermissionTier::ReadOnly
        );
        assert_eq!(
            engine.classify_with_args("photo__command_run", &json!({"id": "session.inspect", "params": {}})),
            PermissionTier::ReadOnly
        );
        assert_eq!(
            engine.classify_with_args(
                "photo__command_batch",
                &json!({"steps": [{"id": "type.fonts"}, {"id": "layer.list"}]})
            ),
            PermissionTier::ReadOnly
        );
        assert_eq!(
            engine.classify_with_args(
                "film__command_run",
                &json!({"id": "session.inspect", "params": {}})
            ),
            PermissionTier::ReadOnly
        );
        assert_eq!(
            engine.classify_with_args(
                "film__command_batch",
                &json!({"steps": [{"id": "inspect.sequence"}]})
            ),
            PermissionTier::ReadOnly
        );
        assert_eq!(
            engine.classify_with_args("mail__execute", &json!({"command": "mail.listMessages"})),
            PermissionTier::ReadOnly
        );
        assert_eq!(
            engine.classify_with_args(
                "mail__batch",
                &json!({"commands": [{"command": "mail.listFolders"}, {"command": "mail.list"}]})
            ),
            PermissionTier::ReadOnly
        );
        assert_eq!(
            engine.classify_with_args("note__execute", &json!({"command": "notebook.list"})),
            PermissionTier::ReadOnly
        );

        // Mutating subcommands -> DraftWrite (even in mixed batch)
        assert_eq!(
            engine.classify_with_args(
                "photo__command_batch",
                &json!({"steps": [{"id": "type.fonts"}, {"id": "type.create"}]})
            ),
            PermissionTier::DraftWrite
        );
        assert_eq!(
            engine.classify_with_args(
                "film__command_batch",
                &json!({"steps": [{"id": "session.inspect"}, {"id": "timeline.place"}]})
            ),
            PermissionTier::DraftWrite
        );
        assert_eq!(
            engine.classify_with_args("note__execute", &json!({"command": "node.create"})),
            PermissionTier::DraftWrite
        );

        // Mail external send inside meta-executor -> ExternalSideEffect under Balanced
        assert_eq!(
            engine.classify_with_args("mail__execute", &json!({"command": "mail.send"})),
            PermissionTier::ExternalSideEffect
        );
        assert_eq!(
            engine.classify_with_args(
                "mail__batch",
                &json!({"commands": [{"command": "mail.list"}, {"command": "compose.send"}]})
            ),
            PermissionTier::ExternalSideEffect
        );

        // System-impact escape inside photo/film/mail/note meta-executors -> ExternalSideEffect
        let (dec, _) = engine
            .evaluate(
                "photo__command_run",
                &json!({"id": "plugin.install", "params": {}}),
                &ws,
                None,
                false,
            )
            .unwrap();
        assert!(matches!(dec, PolicyDecision::RequireApproval { .. }));

        // EffectCraft script execution must never auto-allow
        assert!(is_system_impact_tool("effect__run_script", None));
        assert!(is_system_impact_tool("effect__script_ui", None));
        assert!(is_system_impact_tool(
            "effect__execute_command",
            Some(&json!({"command": "script.run", "params": {"code": "alert(1)"}}))
        ));
        let (dec_ec, _) = engine
            .evaluate(
                "effect__run_script",
                &json!({"code": "app.project"}),
                &ws,
                None,
                false,
            )
            .unwrap();
        assert!(matches!(dec_ec, PolicyDecision::RequireApproval { .. }));
    }

    #[test]
    fn ssrf_guard_unwraps_markdown_urls_and_stays_fail_closed() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let engine = PolicyEngine::new(BTreeMap::new(), BTreeMap::new());

        // Safe Markdown / angle / quote / backtick / emphasis / recursive nested links pass
        let allowed_urls = [
            "https://example.com",
            "[https://example.com](https://example.com)",
            "[Example Article](https://example.com/news \"Title\").",
            "<https://example.com/feed.xml>,",
            "`https://example.com/a`).",
            "\"[https://example.com](https://example.com)\"",
            "**[https://example.com](https://example.com)**",
            "`[https://example.com](https://example.com)`",
            "[[https://example.com](https://example.com)](https://example.com)",
            "[[https://example.com](https://example.com)]([https://example.com](https://example.com))",
            "[https://news.google.com/rss/articles/CBMi7g](https://news.google.com/rss/articles/CBMi7g)...",
            "[https://news.google.com/rss/articles/CBMi7g](https://news.google.com/rss/articles/CBMi7g)…",
            "[https://en.wikipedia.org/wiki/Rust_(programming_language)](https://en.wikipedia.org/wiki/Rust_(programming_language))",
            "[https://example.com](<https://example.com/path>)",
        ];
        for url in allowed_urls {
            assert!(
                check_ssrf_url(url).is_ok(),
                "expected SSRF guard to allow safe wrapped URL `{url}`, got: {:?}",
                check_ssrf_url(url)
            );
        }

        // Tainted PolicyEngine evaluate() allows Markdown-wrapped safe URLs for research__web_read_urls
        let (dec, _) = engine
            .evaluate(
                "research__web_read_urls",
                &json!({
                    "urls": [
                        "[https://example.com](https://example.com)",
                        "[[https://news.google.com/rss/articles/CBMi7g](https://news.google.com/rss/articles/CBMi7g)](https://news.google.com/rss/articles/CBMi7g)..."
                    ]
                }),
                &ws,
                None,
                true,
            )
            .expect("tainted research__web_read_urls with safe markdown URLs should pass SSRF guard");
        assert!(matches!(dec, PolicyDecision::Allow));

        // Fail-closed: label/target mismatches, non-http schemes, nested private IPs, title injection, trailing junk
        let blocked_urls = [
            "[https://example.com](http://127.0.0.1)",
            "[http://127.0.0.1](https://example.com)",
            "[https://example.com](file:///etc/passwd)",
            "[file:///etc/passwd](https://example.com)",
            "[https://example.com](javascript:alert(1))",
            "[javascript:alert(1)](https://example.com)",
            "[https://example.com](//127.0.0.1/admin)",
            "[//127.0.0.1/admin](https://example.com)",
            "[https://example.com](https://example.com \"http://127.0.0.1\")",
            "[https://example.com](https://example.com http://127.0.0.1)",
            "[Read http://169.254.169.254/latest/meta-data](https://example.com)",
            "[[https://example.com](http://127.0.0.1)](https://example.com)",
            "[[http://127.0.0.1](https://example.com)](https://example.com)",
            "[[https://example.com](https://example.com)]([https://example.com](http://127.0.0.1))",
            "[https://example.com](<http://169.254.169.254/latest/meta-data>)",
            "[https://example.com](https://example.com@127.0.0.1)",
            "[https://example.com](https://example.com) [http://127.0.0.1](http://127.0.0.1)",
            "[https://example.com](https://example.com)/evil",
            "https://example.com/foo bar",
            "[https://example.com](https://example.com",
            // Unmatched trailing delimiters must not bypass label/title SSRF checks
            "[http://127.0.0.1](https://example.com))",
            "[file:///etc/passwd](https://example.com)]",
            "[https://example.com](https://example.com \"http://127.0.0.1\"))",
            "[http://127.0.0.1](https://example.com)>",
            "[http://127.0.0.1](https://example.com)\"",
            "[http://127.0.0.1](https://example.com)`",
            "[http://127.0.0.1](https://example.com)}",
            "[https://example.com](https://example.com \"http://127.0.0.1\")\"",
            "`[http://127.0.0.1](https://example.com)`)",
            "\"[http://127.0.0.1](https://example.com)\"])",
            "[[http://127.0.0.1](https://example.com))](https://example.com)",
        ];
        for url in blocked_urls {
            assert!(
                check_ssrf_url(url).is_err(),
                "expected SSRF guard to BLOCK `{url}`"
            );
        }

        // Tainted PolicyEngine evaluate() still blocks hidden loopback/file scheme in Markdown links
        for bad in [
            "[https://example.com](http://127.0.0.1)",
            "[http://127.0.0.1](https://example.com)",
            "[https://example.com](file:///etc/passwd)",
        ] {
            let err = engine
                .evaluate(
                    "research__web_read_urls",
                    &json!({ "urls": [bad] }),
                    &ws,
                    None,
                    true,
                )
                .unwrap_err();
            assert!(
                err.contains("SSRF guard blocked"),
                "expected SSRF block error for `{bad}`, got: {err}"
            );
        }

        // Deeply nested recursion hits depth limit and fails closed
        let mut deeply_nested = "https://example.com".to_string();
        for _ in 0..10 {
            deeply_nested = format!("[{deeply_nested}]({deeply_nested})");
        }
        assert!(check_ssrf_url(&deeply_nested).is_err());
    }
}
