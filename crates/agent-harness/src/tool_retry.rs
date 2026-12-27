//! Pillar 1: Wrong-Tool Detection, Targeted Retry/Re-route & Ephemeral Nudge Builder.
//!
//! Classifies preflight and post-call tool failures (including attempts to call hidden Tier-3
//! raw Craft MCP tools at Turn 1, hallucinated tool names/servers, wrong-domain/file-type
//! mismatches, JSON Schema / Craft arg traps, invalid subcommands, and semantically empty
//! results), enforces per-turn and per-job retry budgets, computes sibling/atomic tool unlocks
//! for [`mcp_router::StickyToolTracker`], and formats compact `<tool_correction_retry>` nudges.

use std::collections::HashMap;

use agent_types::ToolSpec;
use mcp_router::{
    HybridRetriever, PreflightValidator, StickyToolTracker, SubtoolIndex, ToolExposureTier,
    ToolRegistry, ValidationOutcome,
};
use serde_json::Value;

use crate::schema_assist;

/// Default maximum consecutive preflight rewinds permitted in a single turn.
pub const DEFAULT_MAX_PREFLIGHT_REWINDS_PER_TURN: u8 = 2;

/// Default maximum targeted reroutes permitted for a single tool within a job.
pub const DEFAULT_MAX_REROUTES_PER_TOOL_PER_JOB: u8 = 2;

/// Categorized wrong-tool signal detected either preflight or post-call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WrongToolKind {
    /// Model attempted a raw Tier-3 Craft MCP tool (`word__*`, `grid__*`, `deck__*`, `pdf__*`)
    /// that is hidden by default at Turn 1 before calling `unlock_raw_craft_tools`.
    Tier3HiddenRedirect,
    /// Model called a nonexistent tool name or unknown MCP server.
    UnknownToolOrServer,
    /// Model called a tool for a disallowed server, direct-text mode, or mismatched file type.
    DisallowedDomainOrMode,
    /// Arguments violated JSON Schema or hit known Craft arg traps (`null`, `sheet`, `keepGoing`, etc.).
    SchemaOrArgTrap,
    /// Model passed an invalid/top-level command inside a Craft command runner (`word__batch`, etc.).
    InvalidSubcommand,
    /// Runtime MCP/CLI error indicating bad tool name, unknown command, stale `doc` handle, or bad params.
    RuntimeToolOrParamError,
    /// Tool returned `is_error = false` but output is semantically empty or wrong-tool (e.g. scanned PDF).
    SemanticEmptyOrWrongTool,
}

/// Action recommended by the wrong-tool classifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolCallVerdict {
    /// Tool call is valid / productive; proceed normally.
    Proceed,
    /// Rewind the bad assistant turn (when zero side effects occurred) and retry with targeted guidance.
    RetryRewind {
        kind: WrongToolKind,
        reason: String,
        suggested_tools: Vec<String>,
        pin_unminified: Vec<String>,
    },
    /// Keep execution history (e.g. post-mutation or post-call semantic signal) and append corrective hint.
    ContinueWithHint {
        kind: WrongToolKind,
        hint: String,
        suggested_tools: Vec<String>,
    },
}

/// Per-turn and per-job cap preventing infinite rewind/reroute loops.
#[derive(Debug, Clone)]
pub struct ToolRetryBudget {
    pub max_preflight_rewinds_per_turn: u8,
    pub max_reroutes_per_tool_per_job: u8,
    turn_preflight_rewinds: u8,
    job_tool_reroutes: HashMap<String, u8>,
}

impl Default for ToolRetryBudget {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolRetryBudget {
    /// Creates a [`ToolRetryBudget`] with default caps (`2` preflight rewinds/turn, `2` reroutes/tool/job).
    pub fn new() -> Self {
        Self {
            max_preflight_rewinds_per_turn: DEFAULT_MAX_PREFLIGHT_REWINDS_PER_TURN,
            max_reroutes_per_tool_per_job: DEFAULT_MAX_REROUTES_PER_TOOL_PER_JOB,
            turn_preflight_rewinds: 0,
            job_tool_reroutes: HashMap::new(),
        }
    }

    /// Creates a [`ToolRetryBudget`] with explicit caps.
    pub fn with_caps(max_preflight_rewinds_per_turn: u8, max_reroutes_per_tool_per_job: u8) -> Self {
        Self {
            max_preflight_rewinds_per_turn,
            max_reroutes_per_tool_per_job,
            turn_preflight_rewinds: 0,
            job_tool_reroutes: HashMap::new(),
        }
    }

    /// Resets the per-turn rewind counter at the start of a new turn.
    pub fn begin_new_turn(&mut self) {
        self.turn_preflight_rewinds = 0;
    }

    /// Returns `true` if another preflight rewind is permitted for `tool_name` in this turn & job.
    pub fn can_rewind(&self, tool_name: &str) -> bool {
        let tool_used = self
            .job_tool_reroutes
            .get(tool_name)
            .copied()
            .unwrap_or(0);
        self.turn_preflight_rewinds < self.max_preflight_rewinds_per_turn
            && tool_used < self.max_reroutes_per_tool_per_job
    }

    /// Records a rewind for `tool_name`. Returns `true` if within budget, `false` if budget exhausted.
    pub fn record_rewind(&mut self, tool_name: &str) -> bool {
        if !self.can_rewind(tool_name) {
            return false;
        }
        self.turn_preflight_rewinds = self.turn_preflight_rewinds.saturating_add(1);
        let entry = self
            .job_tool_reroutes
            .entry(tool_name.to_string())
            .or_insert(0);
        *entry = entry.saturating_add(1);
        true
    }

    /// Number of preflight rewinds used so far in the current turn.
    pub fn turn_rewinds_used(&self) -> u8 {
        self.turn_preflight_rewinds
    }

    /// Number of targeted reroutes used for `tool_name` in the current job.
    pub fn tool_reroutes_used(&self, tool_name: &str) -> u8 {
        self.job_tool_reroutes
            .get(tool_name)
            .copied()
            .unwrap_or(0)
    }
}

/// Returns the default atomic Tier-1/Tier-2 replacement tool(s) for a hidden Tier-3 Craft server.
pub fn recommended_atomic_tools_for_server(server: &str) -> Vec<String> {
    match server.trim().to_ascii_lowercase().as_str() {
        "word" => vec![
            "doc__markdown_to_docx".to_string(),
            "doc__extract_text".to_string(),
            "doc__ooxml_validate".to_string(),
        ],
        "grid" => vec![
            "doc__spec_to_xlsx".to_string(),
            "doc__xlsx_audit".to_string(),
            "doc__extract_text".to_string(),
        ],
        "deck" => vec![
            "doc__outline_to_pptx".to_string(),
            "doc__pptx_inventory".to_string(),
            "doc__extract_text".to_string(),
        ],
        "pdf" => vec![
            "doc__pdf_check_bboxes".to_string(),
            mcp_router::META_TOOL_UNLOCK_RAW.to_string(),
        ],
        _ => Vec::new(),
    }
}

/// Classifies a tool call *before* execution to catch hidden Tier-3 calls, unknown tools/servers,
/// disallowed domains/file-types, schema/arg traps, and hallucinated subcommands.
#[allow(clippy::too_many_arguments)]
pub fn classify_preflight_call(
    tool_name: &str,
    args: &Value,
    active_tools: &[ToolSpec],
    effective_mcp_servers: &[String],
    is_direct_text: bool,
    tool_schema: Option<&Value>,
    preflight: &PreflightValidator,
    registry: Option<&ToolRegistry>,
    sticky: Option<&StickyToolTracker>,
    subtool_index: Option<&SubtoolIndex>,
) -> ToolCallVerdict {
    // 1. Direct-text mode guard (no active tools loaded).
    if is_direct_text && active_tools.is_empty() {
        return ToolCallVerdict::RetryRewind {
            kind: WrongToolKind::DisallowedDomainOrMode,
            reason: format!(
                "Tool `{tool_name}` is unavailable in direct-text mode. Respond directly in plain text without calling tools."
            ),
            suggested_tools: Vec::new(),
            pin_unminified: Vec::new(),
        };
    }

    // 2. Builtin wrong-file-type guard (`file__read_chunk` on `.docx`/`.pdf`, `doc__extract_text` on `.pdf`).
    if let Some((redirect_msg, suggested)) =
        schema_assist::detect_builtin_file_type_mismatch(tool_name, args)
    {
        return ToolCallVerdict::RetryRewind {
            kind: WrongToolKind::DisallowedDomainOrMode,
            reason: redirect_msg,
            suggested_tools: vec![suggested.to_string()],
            pin_unminified: Vec::new(),
        };
    }

    // 3. Mock-only `pdf__extract_tables` guard.
    if tool_name == "pdf__extract_tables" {
        return ToolCallVerdict::RetryRewind {
            kind: WrongToolKind::DisallowedDomainOrMode,
            reason: "`pdf__extract_tables` is a mock-only UTF-8 fixture tool and fails on real binary `.pdf` files. Use `unlock_raw_craft_tools` for `pdf` then `pdf__doc_open` + `pdf__text_extract` (or `ocr_recognize` for scanned PDFs).".to_string(),
            suggested_tools: vec![mcp_router::META_TOOL_UNLOCK_RAW.to_string()],
            pin_unminified: Vec::new(),
        };
    }

    let is_builtin = crate::is_builtin_tool(tool_name);
    let is_meta = mcp_router::is_meta_tool(tool_name);

    // 4. Tier-3 hidden EscapeHatch redirect (e.g. raw `word__*`/`grid__*`/`deck__*`/`pdf__*` at Turn 1).
    if !is_builtin
        && !is_meta
        && let Some(reg) = registry
        && let Some(entry) = reg.get_entry(tool_name)
        && entry.exposure_tier == ToolExposureTier::EscapeHatch
    {
        let unlocked = sticky.is_some_and(|st| {
            st.is_escape_hatch_unlocked(&entry.server_id) || st.is_active(&entry.full_name)
        });
        let in_active_turn = active_tools.iter().any(|t| t.name == tool_name);
        if !unlocked && !in_active_turn {
            let suggested = recommended_atomic_tools_for_server(&entry.server_id);
            let primary = suggested
                .first()
                .map(String::as_str)
                .unwrap_or("doc__extract_text");
            return ToolCallVerdict::RetryRewind {
                kind: WrongToolKind::Tier3HiddenRedirect,
                reason: format!(
                    "Raw Craft tool `{tool_name}` is hidden by default at Turn 1. Use atomic tool `{primary}` instead (stateless, single-step, zero handle/caret traps). Only call `unlock_raw_craft_tools {{\"domain\": \"{}\", \"reason\": \"...\"}}` if atomic tools cannot perform a required low-level edit.",
                    entry.server_id
                ),
                suggested_tools: suggested,
                pin_unminified: Vec::new(),
            };
        }
    }

    // 5. Disallowed server check for namespaced MCP tools.
    if !is_builtin
        && !is_meta
        && let Some((srv, _)) = tool_name.split_once("__")
        && !effective_mcp_servers.is_empty()
        && !effective_mcp_servers
            .iter()
            .any(|s| s.eq_ignore_ascii_case(srv))
    {
        let active_names: Vec<String> = active_tools
            .iter()
            .map(|t| t.name.clone())
            .take(8)
            .collect();
        return ToolCallVerdict::RetryRewind {
            kind: WrongToolKind::DisallowedDomainOrMode,
            reason: format!(
                "MCP server `{srv}` for `{tool_name}` is not active in this turn (active servers: [{}]). Use an active tool or call `activate_app_domain` / `search_available_tools`.",
                effective_mcp_servers.join(", ")
            ),
            suggested_tools: active_names,
            pin_unminified: Vec::new(),
        };
    }

    // 6. Unknown tool or server check (tool not builtin, not meta, not active, not in registry).
    let known_in_active = active_tools.iter().any(|t| t.name == tool_name);
    let known_in_registry = registry.is_some_and(|r| r.index_of(tool_name).is_some());
    if !is_builtin && !is_meta && !known_in_active && !known_in_registry {
        if let Some((canonical, hint)) = canonical_remap_for_hallucinated_tool(tool_name) {
            return ToolCallVerdict::RetryRewind {
                kind: WrongToolKind::UnknownToolOrServer,
                reason: format!("Tool `{tool_name}` does not exist. {hint}"),
                suggested_tools: vec![canonical.to_string()],
                pin_unminified: vec![canonical.to_string()],
            };
        }
        let server = tool_name
            .split_once("__")
            .map(|(s, _)| s)
            .unwrap_or("");
        let valid_siblings = if !server.is_empty() {
            schema_assist::collect_valid_server_tools(server, active_tools, registry)
        } else {
            Vec::new()
        };
        // If `server` is an explicitly allowed/configured MCP server (e.g., a custom business
        // MCP server like `jira` or `erp`) that has not been indexed into `ToolRegistry` or
        // loaded into `active_tools` yet (`valid_siblings.is_empty()`), allow lazy dispatch
        // instead of falsely rejecting its tools as unknown.
        if !server.is_empty()
            && valid_siblings.is_empty()
            && effective_mcp_servers
                .iter()
                .any(|s| s.eq_ignore_ascii_case(server))
        {
            return ToolCallVerdict::Proceed;
        }
        let reason = if !valid_siblings.is_empty() {
            format!(
                "Tool `{tool_name}` does not exist. Valid `{server}__*` tools: {}",
                valid_siblings.join(", ")
            )
        } else {
            format!(
                "Tool `{tool_name}` does not exist. Call `search_available_tools` or use one of your active tools."
            )
        };
        return ToolCallVerdict::RetryRewind {
            kind: WrongToolKind::UnknownToolOrServer,
            reason,
            suggested_tools: valid_siblings,
            pin_unminified: Vec::new(),
        };
    }

    // 7. JSON Schema preflight validation + Craft argument traps.
    if let Some(schema) = tool_schema {
        if let Ok(ValidationOutcome::Invalid(fb)) = preflight.validate(tool_name, schema, args) {
            let reason = schema_assist::format_enriched_preflight_error(
                tool_name,
                args,
                &fb,
                schema,
                subtool_index,
            );
            return ToolCallVerdict::RetryRewind {
                kind: WrongToolKind::SchemaOrArgTrap,
                reason,
                suggested_tools: vec![tool_name.to_string()],
                pin_unminified: vec![tool_name.to_string()],
            };
        }
        let traps = schema_assist::detect_craft_arg_traps(tool_name, args, schema);
        if !traps.is_empty() {
            let mut reason = format!(
                "Argument trap detected for `{tool_name}`:\n- {}",
                traps.join("\n- ")
            );
            if let Some(sig) = schema_assist::format_exact_schema_signature(tool_name, schema) {
                reason.push('\n');
                reason.push_str(&sig);
            }
            return ToolCallVerdict::RetryRewind {
                kind: WrongToolKind::SchemaOrArgTrap,
                reason,
                suggested_tools: vec![tool_name.to_string()],
                pin_unminified: vec![tool_name.to_string()],
            };
        }
    } else {
        let traps = schema_assist::detect_craft_arg_traps(tool_name, args, &Value::Null);
        if !traps.is_empty() {
            return ToolCallVerdict::RetryRewind {
                kind: WrongToolKind::SchemaOrArgTrap,
                reason: format!(
                    "Argument trap detected for `{tool_name}`:\n- {}",
                    traps.join("\n- ")
                ),
                suggested_tools: vec![tool_name.to_string()],
                pin_unminified: vec![tool_name.to_string()],
            };
        }
    }

    // 8. Craft command-runner invalid/top-level subcommand trap (`file.saveDocument`, `doc__xlsx_audit`, etc.).
    if schema_assist::is_craft_command_runner(tool_name)
        && let Some((server, _)) = tool_name.split_once("__")
    {
        let mut redirects = Vec::new();
        let mut suggested = Vec::new();
        for cmd in schema_assist::extract_attempted_subcommands(args) {
            if let Some(msg) = schema_assist::detect_toplevel_tool_in_subcommand(server, &cmd) {
                redirects.push(msg);
                if cmd.contains("__") {
                    suggested.push(cmd);
                } else if let Some(top) = infer_toplevel_from_fake_subcommand(server, &cmd) {
                    suggested.push(top.to_string());
                }
            }
        }
        if !redirects.is_empty() {
            let mut reason = format!(
                "Invalid subcommand passed to `{tool_name}`:\n- {}",
                redirects.join("\n- ")
            );
            let q = schema_assist::extract_attempted_subcommand_query(args, "");
            if let Some(subs) = schema_assist::lookup_valid_subcommands(server, &q, subtool_index) {
                reason.push('\n');
                reason.push_str(&subs);
            }
            return ToolCallVerdict::RetryRewind {
                kind: WrongToolKind::InvalidSubcommand,
                reason,
                suggested_tools: suggested,
                pin_unminified: Vec::new(),
            };
        }
    }

    ToolCallVerdict::Proceed
}

/// Classifies a completed tool call result to detect runtime tool/param errors and
/// semantically empty or wrong-tool outputs (`is_error == false` traps).
pub fn classify_post_call_result(
    tool_name: &str,
    args: &Value,
    result_text: &str,
    is_error: bool,
) -> ToolCallVerdict {
    if is_error {
        let lower = result_text.to_ascii_lowercase();
        let is_tool_or_param = lower.contains("tool not found")
            || lower.contains("unknown tool")
            || lower.contains("unknown mcp server")
            || lower.contains("unknown command")
            || lower.contains("command not found")
            || lower.contains("unknown argument")
            || lower.contains("unexpected property")
            || lower.contains("bad parameters")
            || lower.contains("invalid parameters")
            || lower.contains("missing field")
            || lower.contains("no open document")
            || lower.contains("no open workbook")
            || lower.contains("unknown option --keepgoing")
            || lower.contains("unknown option --doc")
            || lower.contains("valid utf-8");
        if is_tool_or_param {
            let mut suggested = Vec::new();
            if lower.contains("no open document") {
                suggested.push("pdf__doc_open".to_string());
            } else if lower.contains("no open workbook") {
                suggested.push("grid__open_workbook".to_string());
            }
            let extra_hint = craft_runtime_recovery_hint(tool_name, &lower);
            let hint = match extra_hint {
                Some(extra) => format!(
                    "Tool `{tool_name}` failed with a tool/parameter/handle error. {extra}"
                ),
                None => format!(
                    "Tool `{tool_name}` failed with a tool/parameter/handle error; adjust tool or arguments based on the schema hint before continuing."
                ),
            };
            return ToolCallVerdict::ContinueWithHint {
                kind: WrongToolKind::RuntimeToolOrParamError,
                hint,
                suggested_tools: suggested,
            };
        }
        return ToolCallVerdict::Proceed;
    }

    // Semantic / empty result checks on `is_error == false`:
    // 1. `pdf__text_extract` returning near-empty text on a scanned PDF -> suggest 1x `ocr_recognize`.
    if tool_name == "pdf__text_extract" {
        let non_ws_chars = result_text.chars().filter(|c| !c.is_whitespace()).count();
        let looks_empty_json = result_text.trim().starts_with('{')
            && (result_text.contains("\"text\":\"\"") || result_text.contains("\"text\": \"\""));
        if non_ws_chars < 40 || looks_empty_json {
            return ToolCallVerdict::ContinueWithHint {
                kind: WrongToolKind::SemanticEmptyOrWrongTool,
                hint: "`pdf__text_extract` returned little or no text (likely a scanned/image PDF). Do NOT loop `pdf__render_preview` page-by-page — run `pdf__tool_call {\"name\": \"ocr_recognize\", \"arguments\": {\"doc\": <id>, \"output_mode\": \"searchable\", \"skip_text_pages\": false}}` ONCE, then call `pdf__text_extract {\"doc\": <id>, \"format\": \"text\"}`.".to_string(),
                suggested_tools: vec!["pdf__tool_call".to_string()],
            };
        }
    }

    // 2. `*_tool_search` returning 0 hits (e.g. searching `"dwg"` in `pdf__tool_search`).
    if tool_name.ends_with("__tool_search") {
        let trimmed = result_text.trim();
        let zero_hits = trimmed == "[]"
            || trimmed.contains("\"count\":0")
            || trimmed.contains("\"count\": 0")
            || trimmed.contains("\"tools\":[]")
            || trimmed.contains("\"tools\": []")
            || trimmed.contains("\"matches\":[]")
            || trimmed.contains("\"matches\": []");
        if zero_hits {
            let query_lower = args
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            let hint = if tool_name == "pdf__tool_search" && query_lower.contains("dwg") {
                "PdfCraft does NOT export `.dwg` directly. Use the 2-step pipeline: `pdf__tool_call {\"name\": \"doc_export_dxf\", ...}` then `cad__open` + `cad__save` as `.dwg`.".to_string()
            } else {
                format!(
                    "`{tool_name}` returned 0 matches for `{query_lower}`. Do not repeat the same search; broaden keywords or switch to a cross-domain workflow."
                )
            };
            return ToolCallVerdict::ContinueWithHint {
                kind: WrongToolKind::SemanticEmptyOrWrongTool,
                hint,
                suggested_tools: if query_lower.contains("dwg") {
                    vec!["pdf__tool_call".to_string(), "cad__open".to_string()]
                } else {
                    Vec::new()
                },
            };
        }
    }

    // 3. `file__read_chunk` accidentally reading binary ZIP/OOXML (`PK\x03\x04`) or PDF (`%PDF-`).
    if tool_name == "file__read_chunk" {
        if result_text.starts_with("PK\u{3}\u{4}") || result_text.contains("word/document.xml") {
            return ToolCallVerdict::ContinueWithHint {
                kind: WrongToolKind::SemanticEmptyOrWrongTool,
                hint: "`file__read_chunk` returned binary OOXML ZIP bytes. Use `doc__extract_text` instead.".to_string(),
                suggested_tools: vec!["doc__extract_text".to_string()],
            };
        }
        if result_text.starts_with("%PDF-") {
            return ToolCallVerdict::ContinueWithHint {
                kind: WrongToolKind::SemanticEmptyOrWrongTool,
                hint: "`file__read_chunk` returned raw binary PDF bytes. Use `pdf__doc_open` + `pdf__text_extract` (or `ocr_recognize`) instead.".to_string(),
                suggested_tools: vec!["pdf__doc_open".to_string()],
            };
        }
    }

    ToolCallVerdict::Proceed
}

/// Computes top valid sibling or alternate tool names to unlock in [`StickyToolTracker`]
/// so the LLM has their exact schemas on the retry turn.
pub fn compute_reroute_unlocks(
    kind: WrongToolKind,
    tool_name: &str,
    args: &Value,
    active_tools: &[ToolSpec],
    retriever: Option<&HybridRetriever>,
) -> Vec<String> {
    let mut unlocks: Vec<String> = Vec::new();
    let push_unique = |list: &mut Vec<String>, name: String| {
        if !name.trim().is_empty() && !list.contains(&name) {
            list.push(name);
        }
    };

    match kind {
        WrongToolKind::Tier3HiddenRedirect => {
            if let Some((srv, _)) = tool_name.split_once("__") {
                for t in recommended_atomic_tools_for_server(srv) {
                    push_unique(&mut unlocks, t);
                }
            }
        }
        WrongToolKind::UnknownToolOrServer => {
            if let Some((srv, raw)) = tool_name.split_once("__") {
                if let Some(ret) = retriever {
                    let query = raw.replace('_', " ");
                    if let Ok(hits) = ret.search_in_servers(&query, &[srv.to_string()], 3) {
                        for h in hits {
                            push_unique(&mut unlocks, h.full_name);
                        }
                    }
                }
                if unlocks.is_empty() {
                    for sib in schema_assist::collect_valid_server_tools(
                        srv,
                        active_tools,
                        retriever.map(HybridRetriever::registry),
                    )
                    .into_iter()
                    .take(3)
                    {
                        push_unique(&mut unlocks, sib);
                    }
                }
            }
        }
        WrongToolKind::DisallowedDomainOrMode => {
            if let Some((_, suggested)) =
                schema_assist::detect_builtin_file_type_mismatch(tool_name, args)
            {
                push_unique(&mut unlocks, suggested.to_string());
            }
        }
        WrongToolKind::SchemaOrArgTrap => {
            push_unique(&mut unlocks, tool_name.to_string());
        }
        WrongToolKind::InvalidSubcommand => {
            if let Some((srv, _)) = tool_name.split_once("__") {
                for cmd in schema_assist::extract_attempted_subcommands(args) {
                    if cmd.contains("__") {
                        push_unique(&mut unlocks, cmd);
                    } else if let Some(top) = infer_toplevel_from_fake_subcommand(srv, &cmd) {
                        push_unique(&mut unlocks, top.to_string());
                    }
                }
            }
        }
        WrongToolKind::RuntimeToolOrParamError | WrongToolKind::SemanticEmptyOrWrongTool => {}
    }

    unlocks
}

/// Formats a compact, ephemeral `<tool_correction_retry>` user message for rewound retries.
pub fn build_retry_nudge(
    tool_name: &str,
    kind: WrongToolKind,
    reason: &str,
    suggested_tools: &[String],
) -> String {
    let kind_label = match kind {
        WrongToolKind::Tier3HiddenRedirect => "tier3_hidden_redirect",
        WrongToolKind::UnknownToolOrServer => "unknown_tool_or_server",
        WrongToolKind::DisallowedDomainOrMode => "disallowed_domain_or_mode",
        WrongToolKind::SchemaOrArgTrap => "schema_or_arg_trap",
        WrongToolKind::InvalidSubcommand => "invalid_subcommand",
        WrongToolKind::RuntimeToolOrParamError => "runtime_tool_or_param_error",
        WrongToolKind::SemanticEmptyOrWrongTool => "semantic_empty_or_wrong_tool",
    };

    let mut out = format!(
        "<tool_correction_retry kind=\"{kind_label}\" tool=\"{tool_name}\">\n{reason}"
    );
    if !suggested_tools.is_empty() {
        out.push_str(&format!(
            "\nRecommended tool(s): {}",
            suggested_tools.join(", ")
        ));
    }
    out.push_str("\nRe-emit a corrected tool call (or respond directly if no tool is needed) without repeating the invalid call.\n</tool_correction_retry>");
    out
}

fn canonical_remap_for_hallucinated_tool(tool_name: &str) -> Option<(&'static str, &'static str)> {
    match tool_name {
        "film__list_commands" => Some((
            "film__command_list",
            "Use `film__command_list` to inspect FilmCraft commands.",
        )),
        "film__execute" => Some((
            "film__command_run",
            "Use `film__command_run {\"id\": \"<command.id>\", \"params\": {...}}` to run FilmCraft commands.",
        )),
        "film__add_subtitles" => Some((
            "film__command_run",
            "Use `film__command_run` with `captions.newTrack`, `captions.add`, or `captions.import` / `captions.export` (`.srt`).",
        )),
        "film__generate_storyboard" => Some((
            "film__project_inspect",
            "Use `film__project_inspect` / `film__sequence_inspect` to inspect the project (or write storyboard text via `file__write_text`).",
        )),
        "film__probe_media" => Some((
            "film__project_inspect",
            "Use `film__project_inspect` (or `film__media_import` + `film__command_run` `file.mediaPropertiesFile`) instead of `film__probe_media`.",
        )),
        "effect__execute" => Some((
            "effect__execute_command",
            "Use `effect__execute_command {\"command\": \"<id>\", \"params\": {...}}` (or `effect__batch` for atomic multi-step undo).",
        )),
        "effect__describe" => Some((
            "effect__describe_command",
            "Use `effect__describe_command {\"command\": \"<id>\"}` to inspect an EffectCraft command schema.",
        )),
        "effect__apply_effect" => Some((
            "effect__add_effect",
            "Use `effect__add_effect {\"layer\": ..., \"effect\": ..., \"values\": {...}}`.",
        )),
        "effect__export" | "effect__render" => Some((
            "effect__execute_command",
            "Use `effect__execute_command` with `renderQueue.add` / `renderQueue.setOutputModule` / `renderQueue.render` (or `effect__render_frame` for a PNG preview).",
        )),
        _ => None,
    }
}

fn craft_runtime_recovery_hint(tool_name: &str, lower_err: &str) -> Option<&'static str> {
    if tool_name.starts_with("film__") {
        if lower_err.contains("color_grading") {
            return Some("Color grading effect id is `lumetri` (NOT `color_grading`). Apply it with `effects.apply` before `effects.setParam`.");
        }
        if lower_err.contains("mogrt") {
            return Some("Adobe `.mogrt` files are refused; `graphics.template.install` accepts `.fcgt` templates only.");
        }
        if lower_err.contains("offline") {
            return Some("Pass `--allow-offline` when running `filmcraft-cli export`/`render` with offline media.");
        }
        if lower_err.contains("mediatime") || lower_err.contains("media time") {
            return Some("`effects.setInterpolation` and `effects.deleteKeyframe` require `mediaTime` in ticks (`254016000000` ticks/sec).");
        }
    }
    if tool_name.starts_with("effect__") {
        if lower_err.contains("--compact") {
            return Some("`effectcraft-cli mcp` does not support `--compact` (exit 2). Remove `--compact` from `mcp_args`.");
        }
        if lower_err.contains("script.run") && lower_err.contains("confined") {
            return Some("`script.run` is disabled while automation roots are set. Use structured tools (`effect__execute_command`, `effect__batch`, `effect__set_property`, `effect__add_keyframe`, `effect__add_effect`).");
        }
        if lower_err.contains("timebase") {
            return Some("`prop.set` and `prop.addKey` default to `timeBase: \"layer\"` while `prop.get` and `render_frame` use comp seconds — pass `\"timeBase\": \"comp\"`.");
        }
    }
    None
}

fn infer_toplevel_from_fake_subcommand(server: &str, cmd: &str) -> Option<&'static str> {
    match (server, cmd.trim().to_ascii_lowercase().as_str()) {
        ("word", "file.savedocument" | "word.savedocument" | "savedocument") => {
            Some("word__save_document")
        }
        ("grid", "workbook.new") => Some("grid__new_workbook"),
        ("grid", "sheet.list") => Some("grid__inspect_workbook"),
        ("grid", "commands.list" | "help.listcommands") => Some("grid__list_commands"),
        ("deck", "command.list") => Some("deck__list_commands"),
        ("deck", "batch") => Some("deck__batch"),
        ("deck", "file.inspect") => Some("deck__inspect_document"),
        ("deck", "slide.render") => Some("deck__render_slide"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mcp_router::{ToolRegistry, default_embedder};
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn retry_budget_enforces_turn_and_job_caps() {
        let mut budget = ToolRetryBudget::new();
        assert_eq!(budget.max_preflight_rewinds_per_turn, 2);
        assert_eq!(budget.max_reroutes_per_tool_per_job, 2);

        assert!(budget.record_rewind("word__batch"));
        assert!(budget.record_rewind("word__batch"));
        // 3rd rewind in same turn blocked (turn cap = 2, tool cap = 2)
        assert!(!budget.can_rewind("word__batch"));
        assert!(!budget.record_rewind("word__batch"));

        // New turn resets turn cap, but job-wide cap for `word__batch` remains exhausted.
        budget.begin_new_turn();
        assert!(!budget.can_rewind("word__batch"));
        // Another tool can still rewind in the new turn.
        assert!(budget.can_rewind("grid__write_range"));
        assert!(budget.record_rewind("grid__write_range"));
    }

    #[test]
    fn preflight_redirects_hidden_tier3_tool_to_atomic_builder() {
        let embedder = default_embedder();
        let registry = ToolRegistry::bundled_craft_registry(embedder.as_ref()).unwrap();
        let sticky = StickyToolTracker::new(5);
        let preflight = PreflightValidator::new();

        let verdict = classify_preflight_call(
            "word__batch",
            &json!({ "commands": [] }),
            &[],
            &["word".to_string()],
            false,
            None,
            &preflight,
            Some(&registry),
            Some(&sticky),
            None,
        );

        match verdict {
            ToolCallVerdict::RetryRewind {
                kind,
                reason,
                suggested_tools,
                ..
            } => {
                assert_eq!(kind, WrongToolKind::Tier3HiddenRedirect);
                assert!(reason.contains("doc__markdown_to_docx"));
                assert!(reason.contains("unlock_raw_craft_tools"));
                assert!(suggested_tools.contains(&"doc__markdown_to_docx".to_string()));
            }
            other => panic!("expected Tier3HiddenRedirect, got {other:?}"),
        }
    }

    #[test]
    fn preflight_catches_unknown_tool_and_computes_sibling_unlocks() {
        let embedder = default_embedder();
        let registry = Arc::new(ToolRegistry::bundled_craft_registry(embedder.as_ref()).unwrap());
        let retriever = HybridRetriever::new(Arc::clone(&registry), embedder);
        let preflight = PreflightValidator::new();

        let verdict = classify_preflight_call(
            "photo__list_commands",
            &json!({}),
            &[],
            &["photo".to_string()],
            false,
            None,
            &preflight,
            Some(&registry),
            None,
            None,
        );
        assert!(matches!(
            verdict,
            ToolCallVerdict::RetryRewind {
                kind: WrongToolKind::UnknownToolOrServer,
                ..
            }
        ));

        let unlocks = compute_reroute_unlocks(
            WrongToolKind::UnknownToolOrServer,
            "photo__list_commands",
            &json!({}),
            &[],
            Some(&retriever),
        );
        assert!(
            unlocks.iter().any(|u| u == "photo__command_list"),
            "expected photo__command_list in unlocks, got {unlocks:?}"
        );
    }

    #[test]
    fn preflight_catches_wrong_file_type_and_fake_subcommands() {
        let preflight = PreflightValidator::new();

        let v1 = classify_preflight_call(
            "file__read_chunk",
            &json!({ "path": "report.docx" }),
            &[],
            &["word".to_string()],
            false,
            None,
            &preflight,
            None,
            None,
            None,
        );
        assert!(matches!(
            v1,
            ToolCallVerdict::RetryRewind {
                kind: WrongToolKind::DisallowedDomainOrMode,
                ..
            }
        ));

        let v2 = classify_preflight_call(
            "word__batch",
            &json!({ "doc": 1, "commands": [{ "command": "file.saveDocument" }] }),
            &[ToolSpec {
                name: "word__batch".to_string(),
                description: String::new(),
                input_schema: json!({"type": "object"}),
            }],
            &["word".to_string()],
            false,
            None,
            &preflight,
            None,
            None,
            None,
        );
        match v2 {
            ToolCallVerdict::RetryRewind {
                kind,
                suggested_tools,
                ..
            } => {
                assert_eq!(kind, WrongToolKind::InvalidSubcommand);
                assert!(suggested_tools.contains(&"word__save_document".to_string()));
            }
            other => panic!("expected InvalidSubcommand, got {other:?}"),
        }
    }

    #[test]
    fn post_call_detects_scanned_pdf_empty_extract_and_dwg_search_miss() {
        let v_pdf = classify_post_call_result(
            "pdf__text_extract",
            &json!({ "doc": 1, "format": "text" }),
            "{\"text\": \"\"}",
            false,
        );
        match v_pdf {
            ToolCallVerdict::ContinueWithHint { kind, hint, .. } => {
                assert_eq!(kind, WrongToolKind::SemanticEmptyOrWrongTool);
                assert!(hint.contains("ocr_recognize"));
            }
            other => panic!("expected SemanticEmptyOrWrongTool, got {other:?}"),
        }

        let v_dwg = classify_post_call_result(
            "pdf__tool_search",
            &json!({ "query": "dwg" }),
            "{\"tools\": []}",
            false,
        );
        match v_dwg {
            ToolCallVerdict::ContinueWithHint {
                kind,
                hint,
                suggested_tools,
            } => {
                assert_eq!(kind, WrongToolKind::SemanticEmptyOrWrongTool);
                assert!(hint.contains("doc_export_dxf"));
                assert!(suggested_tools.contains(&"cad__open".to_string()));
            }
            other => panic!("expected SemanticEmptyOrWrongTool, got {other:?}"),
        }
    }

    #[test]
    fn build_retry_nudge_formats_structured_ephemeral_tag() {
        let nudge = build_retry_nudge(
            "word__batch",
            WrongToolKind::Tier3HiddenRedirect,
            "Use doc__markdown_to_docx instead.",
            &["doc__markdown_to_docx".to_string()],
        );
        assert!(nudge.starts_with("<tool_correction_retry kind=\"tier3_hidden_redirect\""));
        assert!(nudge.contains("Recommended tool(s): doc__markdown_to_docx"));
        assert!(nudge.ends_with("</tool_correction_retry>"));
    }

    #[test]
    fn preflight_remaps_hallucinated_film_and_effect_tools_and_post_call_hints() {
        let preflight = PreflightValidator::new();
        for (fake, expected) in [
            ("film__list_commands", "film__command_list"),
            ("film__execute", "film__command_run"),
            ("film__add_subtitles", "film__command_run"),
            ("film__generate_storyboard", "film__project_inspect"),
            ("film__probe_media", "film__project_inspect"),
            ("effect__execute", "effect__execute_command"),
            ("effect__describe", "effect__describe_command"),
            ("effect__apply_effect", "effect__add_effect"),
            ("effect__export", "effect__execute_command"),
            ("effect__render", "effect__execute_command"),
        ] {
            let srv = fake.split_once("__").unwrap().0;
            let verdict = classify_preflight_call(
                fake,
                &json!({}),
                &[],
                &[srv.to_string()],
                false,
                None,
                &preflight,
                None,
                None,
                None,
            );
            match verdict {
                ToolCallVerdict::RetryRewind {
                    kind,
                    suggested_tools,
                    ..
                } => {
                    assert_eq!(kind, WrongToolKind::UnknownToolOrServer, "for {fake}");
                    assert_eq!(suggested_tools, vec![expected.to_string()], "for {fake}");
                }
                other => panic!("expected RetryRewind for {fake}, got {other:?}"),
            }
        }

        let v_lumetri = classify_post_call_result(
            "film__command_run",
            &json!({"id": "effects.apply", "params": {"effect": "color_grading"}}),
            "unknown command or effect: color_grading",
            true,
        );
        match v_lumetri {
            ToolCallVerdict::ContinueWithHint { hint, .. } => assert!(hint.contains("lumetri")),
            other => panic!("expected lumetri hint, got {other:?}"),
        }

        let v_sandbox = classify_post_call_result(
            "effect__run_script",
            &json!({"code": "1+1"}),
            "invalid parameters: `script.run` is not available while file access is confined",
            true,
        );
        match v_sandbox {
            ToolCallVerdict::ContinueWithHint { hint, .. } => {
                assert!(hint.contains("effect__execute_command"))
            }
            other => panic!("expected sandbox hint, got {other:?}"),
        }
    }
}
