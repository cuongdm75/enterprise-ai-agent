//! Schema & Subcommand Hallucination Prevention for Craft MCP tools.
//!
//! Enriches preflight JSON Schema validation errors and runtime MCP tool/subcommand errors
//! with the exact accepted argument schema, null-argument / trap warnings, valid sibling
//! `<server>__*` tool names, and exact verified subcommand IDs + parameter signatures from
//! [`mcp_router::SubtoolIndex`] (with a zero-IO fallback to `bundled_craft_subtools`).

use std::sync::OnceLock;

use agent_types::ToolSpec;
use mcp_router::{
    AppDomain, SubtoolIndex, SubtoolKind, SubtoolSearchOptions, ToolRegistry, ValidationFeedback,
};
use serde_json::Value;

static BUNDLED_SUBTOOLS: OnceLock<Option<SubtoolIndex>> = OnceLock::new();
static BUNDLED_TOOLS: OnceLock<Option<ToolRegistry>> = OnceLock::new();

fn effective_subtool_index(explicit: Option<&SubtoolIndex>) -> Option<&SubtoolIndex> {
    if let Some(idx) = explicit.filter(|i| !i.is_empty()) {
        return Some(idx);
    }
    BUNDLED_SUBTOOLS
        .get_or_init(|| mcp_router::bundled_craft_subtools().ok())
        .as_ref()
}

fn effective_tool_registry(explicit: Option<&ToolRegistry>) -> Option<&ToolRegistry> {
    if let Some(reg) = explicit.filter(|r| !r.is_empty()) {
        return Some(reg);
    }
    BUNDLED_TOOLS
        .get_or_init(|| {
            let embedder = mcp_router::default_embedder();
            ToolRegistry::bundled_craft_registry(embedder.as_ref()).ok()
        })
        .as_ref()
}

/// Enriches a [`ValidationFeedback`] preflight failure with exact required/optional parameter
/// types/enums, Craft argument-trap diagnostics (`null` optional keys, `sheet` on
/// `grid__write_range`, `command` vs `id` on `photo__command_run`), and valid subcommand IDs.
pub fn format_enriched_preflight_error(
    tool_name: &str,
    args: &Value,
    fb: &ValidationFeedback,
    schema: &Value,
    subtool_index: Option<&SubtoolIndex>,
) -> String {
    let mut out = fb.to_error_message();

    for trap in detect_craft_arg_traps(tool_name, args, schema) {
        out.push_str("\n- Fix: ");
        out.push_str(&trap);
    }

    if let Some(schema_summary) = format_exact_schema_signature(tool_name, schema) {
        out.push('\n');
        out.push_str(&schema_summary);
    }

    if is_craft_command_runner(tool_name)
        && let Some((server, _)) = tool_name.split_once("__")
        && let Some(sub_block) = lookup_valid_subcommands(
            server,
            &extract_attempted_subcommand_query(args, ""),
            effective_subtool_index(subtool_index),
        )
    {
        out.push('\n');
        out.push_str(&sub_block);
    }

    out
}

/// Enriches an MCP execution or protocol error (`tool not found`, `unknown command`,
/// `unknown argument`, `missing field`, `bad parameters`) with exact schema signatures,
/// valid `<server>__*` tool names, and verified subcommand lists so the LLM never guesses.
pub fn format_enriched_mcp_error(
    tool_name: &str,
    args: &Value,
    raw_error: &str,
    schema: Option<&Value>,
    active_tools: &[ToolSpec],
    tool_registry: Option<&ToolRegistry>,
    subtool_index: Option<&SubtoolIndex>,
) -> String {
    let mut out = mcp_router::format_mcp_execution_error(tool_name, raw_error, schema);
    let lower = raw_error.to_ascii_lowercase();
    let server = tool_name
        .split_once("__")
        .map(|(s, _)| s.trim().to_ascii_lowercase())
        .unwrap_or_default();

    // 1. Unknown MCP server (`craft__craft_list_apps`) or tool not found (`photo__list_commands`, `photo__execute`).
    let is_tool_missing = lower.contains("tool not found")
        || lower.contains("unknown tool")
        || lower.contains("method not found")
        || lower.contains("unknown mcp server")
        || lower.contains("no such tool");
    if is_tool_missing && !server.is_empty() {
        let valid_tools = collect_valid_server_tools(&server, active_tools, tool_registry);
        if !valid_tools.is_empty() {
            out.push_str(&format!(
                "\nValid `{server}__*` tools (DO NOT guess tool names): {}",
                valid_tools.join(", ")
            ));
        } else if server == "craft" {
            let active_names: Vec<&str> = active_tools
                .iter()
                .map(|t| t.name.as_str())
                .take(14)
                .collect();
            if !active_names.is_empty() {
                out.push_str(&format!(
                    "\nServer `craft` is not active. Call one of the active tools directly: {}",
                    active_names.join(", ")
                ));
            }
        }
    }

    // 2. Argument / schema mismatch at runtime (`unknown argument`, `missing field`, `bad parameters`, `invalid parameters`).
    let is_arg_error = lower.contains("unknown argument")
        || lower.contains("unexpected argument")
        || lower.contains("unexpected property")
        || lower.contains("missing field")
        || lower.contains("bad parameters")
        || lower.contains("invalid parameters")
        || lower.contains("invalid argument")
        || lower.contains("is required")
        || lower.contains("expected ");
    if is_arg_error {
        if let Some(s) = schema {
            for trap in detect_craft_arg_traps(tool_name, args, s) {
                out.push_str("\n- Fix: ");
                out.push_str(&trap);
            }
            if let Some(sig) = format_exact_schema_signature(tool_name, s) {
                out.push('\n');
                out.push_str(&sig);
            }
        } else {
            for trap in detect_craft_arg_traps(tool_name, args, &Value::Null) {
                out.push_str("\n- Fix: ");
                out.push_str(&trap);
            }
        }
    }

    // 3. Subcommand hallucinations (`unknown command`, `command not found`, `unsupported command`,
    //    or runtime parameter error inside a Craft command runner).
    let is_subcommand_error = lower.contains("unknown command")
        || lower.contains("command not found")
        || lower.contains("unsupported command")
        || lower.contains("invalid command")
        || lower.contains("no such command")
        || (is_craft_command_runner(tool_name) && (is_arg_error || lower.contains("not found")));
    if is_subcommand_error && !server.is_empty() {
        for cmd in extract_attempted_subcommands(args) {
            if let Some(redirect) = detect_toplevel_tool_in_subcommand(&server, &cmd) {
                out.push_str("\n- Fix: ");
                out.push_str(&redirect);
            }
        }
        let query = extract_attempted_subcommand_query(args, raw_error);
        if let Some(sub_block) =
            lookup_valid_subcommands(&server, &query, effective_subtool_index(subtool_index))
        {
            out.push('\n');
            out.push_str(&sub_block);
        }
    }

    out
}

fn is_craft_command_runner(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "word__execute"
            | "word__batch"
            | "grid__execute_command"
            | "deck__run_command"
            | "deck__batch"
            | "photo__command_run"
            | "photo__command_batch"
            | "film__command_run"
            | "film__command_batch"
            | "pdf__tool_call"
            | "pdf__command_run"
            | "pdf__command_batch"
            | "fig__run_command"
            | "fig__batch"
            | "cad__execute"
            | "note__execute"
            | "mail__execute"
            | "mail__batch"
    )
}

fn detect_craft_arg_traps(tool_name: &str, args: &Value, schema: &Value) -> Vec<String> {
    let mut fixes = Vec::new();
    let Some(obj) = args.as_object() else {
        return fixes;
    };

    // Null-value optional properties (`template: null`, `doc: null`).
    let mut null_keys = Vec::new();
    let props_opt = schema.get("properties").and_then(Value::as_object);
    for (k, v) in obj {
        if v.is_null() {
            let allows_null = props_opt
                .and_then(|p| p.get(k))
                .is_some_and(schema_allows_null);
            if !allows_null {
                null_keys.push(k.as_str());
            }
        }
    }
    if !null_keys.is_empty() {
        fixes.push(format!(
            "Do NOT pass `null` for optional parameter(s) [{}] — omit the key entirely when unused (or pass a concrete integer handle for `doc`).",
            null_keys.join(", ")
        ));
    }

    // Unknown top-level keys passed by the model.
    if let Some(props) = props_opt {
        let unknown: Vec<&str> = obj
            .keys()
            .filter(|k| !props.contains_key(*k))
            .map(String::as_str)
            .collect();
        if !unknown.is_empty() {
            if tool_name == "grid__write_range" && unknown.contains(&"sheet") {
                fixes.push(
                    "`grid__write_range` does NOT accept `sheet`; embed the worksheet name inside `range` as `\"'Sheet Name'!A1:D10\"` (or use `doc__spec_to_xlsx` to build workbooks in one step)."
                        .to_string(),
                );
            } else if matches!(tool_name, "photo__command_run" | "film__command_run")
                && (unknown.contains(&"command") || unknown.contains(&"cmd"))
            {
                fixes.push(format!(
                    "`{tool_name}` requires `{{\"id\": \"<command.id>\", \"params\": {{...}}}}` — NEVER `command` or `cmd`."
                ));
            } else {
                let valid_keys: Vec<&str> = props.keys().map(String::as_str).collect();
                fixes.push(format!(
                    "Remove unsupported argument key(s) [{}]; `{tool_name}` only accepts [{}].",
                    unknown.join(", "),
                    valid_keys.join(", ")
                ));
            }
        }
    } else if tool_name == "grid__write_range" && obj.contains_key("sheet") {
        fixes.push(
            "`grid__write_range` does NOT accept `sheet`; embed the worksheet name inside `range` as `\"'Sheet Name'!A1:D10\"`."
                .to_string(),
        );
    } else if matches!(tool_name, "photo__command_run" | "film__command_run")
        && (obj.contains_key("command") || obj.contains_key("cmd"))
    {
        fixes.push(format!(
            "`{tool_name}` requires `{{\"id\": \"<command.id>\", \"params\": {{...}}}}` — NEVER `command` or `cmd`."
        ));
    }

    // Nested 3D arrays in `grid__write_range.values`.
    if tool_name == "grid__write_range"
        && let Some(rows) = obj.get("values").and_then(Value::as_array)
        && rows.iter().any(|r| {
            r.as_array()
                .is_some_and(|cells| cells.iter().any(|c| c.is_array() || c.is_object()))
        })
    {
        fixes.push(
            "`grid__write_range.values` must be a flat 2D array of scalar primitives (`string | number | boolean | null`), never nested arrays or objects."
                .to_string(),
        );
    }

    fixes
}

fn schema_allows_null(prop_schema: &Value) -> bool {
    if prop_schema.get("type").and_then(Value::as_str) == Some("null") {
        return true;
    }
    if let Some(arr) = prop_schema.get("type").and_then(Value::as_array)
        && arr.iter().any(|t| t.as_str() == Some("null"))
    {
        return true;
    }
    for kw in ["anyOf", "oneOf"] {
        if let Some(arr) = prop_schema.get(kw).and_then(Value::as_array)
            && arr.iter().any(schema_allows_null)
        {
            return true;
        }
    }
    false
}

/// Formats a compact, exact JSON argument schema summary (`required` + `optional` with types & enums).
pub fn format_exact_schema_signature(tool_name: &str, schema: &Value) -> Option<String> {
    let props = schema.get("properties")?.as_object()?;
    if props.is_empty() {
        return Some(format!(
            "Exact schema for `{tool_name}`: `{}` (takes an empty JSON object `{{}}`).",
            "{}"
        ));
    }
    let req_set: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let mut req_parts = Vec::new();
    let mut opt_parts = Vec::new();
    let mut keys: Vec<&String> = props.keys().collect();
    keys.sort();
    for key in keys {
        let prop = &props[key];
        let ty = describe_schema_type(prop);
        if req_set.contains(&key.as_str()) {
            req_parts.push(format!("{key}: {ty}"));
        } else {
            opt_parts.push(format!("{key}?: {ty}"));
        }
    }

    let mut summary = format!("Exact `{tool_name}` argument schema: {{ ");
    let mut all = req_parts;
    all.extend(opt_parts);
    summary.push_str(&all.join(", "));
    summary.push_str(" }");
    Some(summary)
}

fn describe_schema_type(prop: &Value) -> String {
    if let Some(enums) = prop.get("enum").and_then(Value::as_array) {
        let vals: Vec<String> = enums.iter().take(8).map(Value::to_string).collect();
        return vals.join(" | ");
    }
    if let Some(ty_str) = prop.get("type").and_then(Value::as_str) {
        if ty_str == "array"
            && let Some(items) = prop.get("items")
        {
            return format!("array<{}>", describe_schema_type(items));
        }
        return ty_str.to_string();
    }
    if let Some(arr) = prop.get("type").and_then(Value::as_array) {
        let types: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
        if !types.is_empty() {
            return types.join(" | ");
        }
    }
    for kw in ["oneOf", "anyOf"] {
        if let Some(arr) = prop.get(kw).and_then(Value::as_array) {
            let variants: Vec<String> = arr.iter().take(4).map(describe_schema_type).collect();
            if !variants.is_empty() {
                return variants.join(" | ");
            }
        }
    }
    "any".to_string()
}

fn collect_valid_server_tools(
    server: &str,
    active_tools: &[ToolSpec],
    tool_registry: Option<&ToolRegistry>,
) -> Vec<String> {
    let prefix = format!("{server}__");
    let mut names: Vec<String> = active_tools
        .iter()
        .filter(|t| t.name.starts_with(&prefix))
        .map(|t| t.name.clone())
        .collect();

    if let Some(reg) = effective_tool_registry(tool_registry) {
        for entry in &reg.entries {
            if entry.server_id.eq_ignore_ascii_case(server) && !names.contains(&entry.full_name) {
                names.push(entry.full_name.clone());
            }
        }
    }

    names.sort();
    names.truncate(20);
    names
}

fn detect_toplevel_tool_in_subcommand(server: &str, cmd: &str) -> Option<String> {
    let trimmed = cmd.trim();
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.contains("__") {
        return Some(format!(
            "`{trimmed}` is a top-level EAA tool, NOT a `{server}` subcommand — invoke `{trimmed}` directly as its own tool call."
        ));
    }
    match (server, lower.as_str()) {
        ("word", "file.savedocument" | "word.savedocument" | "savedocument") => Some(
            "To save a Word document, call the top-level tool `word__save_document` with `{\"doc\": <int>, \"path\": \"<workspace>/file.docx\"}` (or create directly via `doc__markdown_to_docx`)."
                .to_string(),
        ),
        ("word", "header.set" | "view.header") => Some(
            "WordCraft has no `header.set` / `view.header`; use `insert.header` (`{\"text\": \"...\"}`) or `insert.createHeader` + `insert.closeHeader` (or pass `header_text` to `doc__markdown_to_docx`)."
                .to_string(),
        ),
        ("word", "footer.set" | "view.footer") => Some(
            "WordCraft has no `footer.set` / `view.footer`; use `insert.footer` / `insert.pageNumber` (or `footer_page_numbers: true` in `doc__markdown_to_docx`)."
                .to_string(),
        ),
        ("grid", "sheet.insert" | "insert.sheet") => Some(
            "GridCraft uses `home.insertSheet` (not `sheet.insert`), `sheet.rename`, `sheet.activate`, and `home.deleteSheet` — or build multi-sheet `.xlsx` directly via `doc__spec_to_xlsx`."
                .to_string(),
        ),
        ("grid", "workbook.new") => Some(
            "Call top-level `grid__new_workbook` (or `doc__spec_to_xlsx` for deterministic `.xlsx` creation) instead of `workbook.new`."
                .to_string(),
        ),
        ("grid", "sheet.list" | "commands.list" | "help.listcommands") => Some(
            "Call top-level `grid__inspect_workbook` to list sheets or `grid__list_commands` to list commands."
                .to_string(),
        ),
        ("deck", "command.list" | "app.info" | "batch") => Some(
            "Use top-level `deck__list_commands` / `deck__batch` / `deck__inspect_document` (or build `.pptx` directly via `doc__outline_to_pptx`)."
                .to_string(),
        ),
        ("deck", "file.inspect") => Some(
            "Use `deck__inspect_document` (after opening/creating a deck) or `doc__pptx_inventory` on a saved `.pptx`."
                .to_string(),
        ),
        ("deck", "slide.render") => Some(
            "Use top-level `deck__render_slide` (`{\"presentation\": <id>, \"slide\": <index>, \"path\": \"...\"}`) instead of `slide.render`."
                .to_string(),
        ),
        _ => None,
    }
}

fn extract_attempted_subcommands(args: &Value) -> Vec<String> {
    let mut cmds = Vec::new();
    let Some(obj) = args.as_object() else {
        return cmds;
    };
    for key in ["command", "id", "name", "cmd"] {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            let t = s.trim();
            if !t.is_empty() && !cmds.iter().any(|x| x == t) {
                cmds.push(t.to_string());
            }
        }
    }
    for arr_key in ["commands", "steps"] {
        if let Some(arr) = obj.get(arr_key).and_then(Value::as_array) {
            for item in arr {
                for key in ["command", "id", "name"] {
                    if let Some(s) = item.get(key).and_then(Value::as_str) {
                        let t = s.trim();
                        if !t.is_empty() && !cmds.iter().any(|x| x == t) {
                            cmds.push(t.to_string());
                        }
                    }
                }
            }
        }
    }
    cmds
}

fn extract_attempted_subcommand_query(args: &Value, raw_error: &str) -> String {
    let mut tokens = Vec::new();
    for cmd in extract_attempted_subcommands(args) {
        for part in cmd.split(['.', '_', '-', ' ']) {
            let p = part.trim();
            if p.len() >= 2 && !tokens.iter().any(|x| x == p) {
                tokens.push(p.to_string());
            }
        }
    }
    if tokens.is_empty() && !raw_error.trim().is_empty() {
        tokens.push(raw_error.trim().chars().take(80).collect());
    }
    tokens.join(" ")
}

fn lookup_valid_subcommands(
    server: &str,
    query: &str,
    subtool_index: Option<&SubtoolIndex>,
) -> Option<String> {
    let idx = subtool_index?;
    let domain = AppDomain::from_server_id(server);
    let search_q = if query.trim().is_empty() {
        server
    } else {
        query.trim()
    };
    let mut hits = idx.search(
        search_q,
        &SubtoolSearchOptions {
            top_k: 12,
            domain,
            domains: domain.into_iter().collect(),
            subdomain: None,
            servers: vec![server.to_string()],
            strict_domain_filter: domain.is_some(),
            include_destructive: true,
        },
    );
    if hits.is_empty() && !query.trim().is_empty() {
        hits = idx.search(
            server,
            &SubtoolSearchOptions {
                top_k: 12,
                domain,
                domains: domain.into_iter().collect(),
                subdomain: None,
                servers: vec![server.to_string()],
                strict_domain_filter: domain.is_some(),
                include_destructive: true,
            },
        );
    }
    if hits.is_empty() {
        return None;
    }

    let mut lines = Vec::with_capacity(hits.len());
    for h in hits
        .into_iter()
        .filter(|h| h.kind != SubtoolKind::Function)
        .take(12)
    {
        let sig = h.params_compact.trim();
        if sig.is_empty() {
            lines.push(format!("`{}`", h.subtool_id));
        } else {
            let clean_sig: String = sig.split_whitespace().collect::<Vec<_>>().join(" ");
            let clipped: String = clean_sig.chars().take(96).collect();
            lines.push(format!("`{}` ({clipped})", h.subtool_id));
        }
    }
    if lines.is_empty() {
        return None;
    }
    Some(format!(
        "Valid `{server}` subcommands matching your intent (use ONLY exact IDs): {}",
        lines.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mcp_router::{PreflightValidator, ValidationOutcome};
    use serde_json::json;

    #[test]
    fn preflight_error_injects_exact_schema_null_trap_and_grid_sheet_fix() {
        let validator = PreflightValidator::new();
        let write_range_schema = json!({
            "type": "object",
            "properties": {
                "doc": { "type": "integer" },
                "range": { "type": "string" },
                "values": {
                    "type": "array",
                    "items": { "type": "array" }
                },
                "parse": { "type": "boolean" }
            },
            "required": ["range", "values"],
            "additionalProperties": false
        });
        let bad_args = json!({
            "doc": null,
            "sheet": "Summary",
            "range": "A1:B2",
            "values": [[["nested"]]]
        });
        let ValidationOutcome::Invalid(fb) = validator
            .validate("grid__write_range", &write_range_schema, &bad_args)
            .unwrap()
        else {
            panic!("expected invalid outcome");
        };

        let msg = format_enriched_preflight_error(
            "grid__write_range",
            &bad_args,
            &fb,
            &write_range_schema,
            None,
        );
        assert!(msg.contains("Do NOT pass `null` for optional parameter(s) [doc]"));
        assert!(msg.contains("`grid__write_range` does NOT accept `sheet`"));
        assert!(msg.contains("flat 2D array of scalar primitives"));
        assert!(msg.contains("Exact `grid__write_range` argument schema:"));
        assert!(msg.contains("range: string"));
    }

    #[test]
    fn mcp_execution_error_injects_valid_subcommands_and_sibling_tools() {
        // 1. Unknown subcommand on WordCraft (`header.set`) -> injects real `insert.header` subcommands
        let msg = format_enriched_mcp_error(
            "word__execute",
            &json!({ "doc": 1, "command": "header.set", "params": { "text": "Report" } }),
            "unknown command: header.set",
            None,
            &[],
            None,
            None,
        );
        assert!(msg.contains("insert.header"));
        assert!(msg.contains("Valid `word` subcommands"));

        // 2. Hallucinated tool `photo__list_commands` -> lists real `photo__*` tools
        let active = vec![
            ToolSpec {
                name: "photo__command_list".into(),
                description: String::new(),
                input_schema: json!({"type": "object"}),
            },
            ToolSpec {
                name: "photo__command_run".into(),
                description: String::new(),
                input_schema: json!({"type": "object"}),
            },
        ];
        let missing_msg = format_enriched_mcp_error(
            "photo__list_commands",
            &json!({}),
            "MCP protocol error: tool not found",
            None,
            &active,
            None,
            None,
        );
        assert!(missing_msg.contains("photo__command_list"));
        assert!(missing_msg.contains("photo__command_run"));
    }
}
