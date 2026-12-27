//! System 1 Pre-MCP Command & Schema Guard (0-token, deterministic, zero-IO).
//!
//! Intercepts known hallucinated tools, forbidden arguments, invalid subcommands,
//! wrong file-type targets, and malformed formula payloads *before* schema lookup
//! or Craft MCP / CLI dispatch. Every rejection returns a concise, structured
//! [`CommandGuardViolation`] with at most 3 fuzzily matched suggestions and an
//! explicit no-blind-retry directive so the LLM self-corrects in a single turn.

use serde_json::Value;

/// Maximum number of suggestions ever returned in a [`CommandGuardViolation`].
pub const MAX_SUGGESTIONS: usize = 3;

/// Invalid Unicode smart punctuation disallowed inside Excel/GridCraft formulas
/// starting with `=` unless `parse: false` is explicitly specified.
const INVALID_FORMULA_UNICODE: &[char] = &[
    '\u{2013}', // – EN DASH
    '\u{2014}', // — EM DASH
    '\u{2019}', // ’ RIGHT SINGLE QUOTATION MARK
    '\u{2018}', // ‘ LEFT SINGLE QUOTATION MARK
    '\u{201C}', // “ LEFT DOUBLE QUOTATION MARK
    '\u{201D}', // ” RIGHT DOUBLE QUOTATION MARK
];

const WORD_FAKE_COMMANDS: &[&str] = &[
    "file.saveDocument",
    "word.saveDocument",
    "view.header",
    "header.set",
    "footer.set",
];

const WORD_VALID_COMMANDS: &[&str] = &[
    "word__save_document",
    "word__new_document",
    "word__open_document",
    "insert.header",
    "insert.createHeader",
    "insert.closeHeader",
    "insert.footer",
    "insert.createFooter",
    "insert.closeFooter",
    "insert.pageNumber",
    "caret.docEnd",
    "text.newParagraph",
];

const GRID_FAKE_COMMANDS: &[&str] = &["sheet.insert", "workbook.new", "sheet.list"];

const GRID_VALID_COMMANDS: &[&str] = &[
    "home.insertSheet",
    "grid__new_workbook",
    "sheet.activate",
    "sheet.rename",
    "home.deleteSheet",
];

const DECK_FAKE_COMMANDS: &[&str] = &[
    "app.info",
    "command.list",
    "batch",
    "file.inspect",
    "slide.render",
];

const DECK_VALID_COMMANDS: &[&str] = &[
    "deck__inspect_document",
    "deck__list_commands",
    "deck__render_slide",
    "deck__batch",
    "deck__new_presentation",
    "deck__open_presentation",
    "deck__save_presentation",
    "deck__add_shape",
    "deck__set_text",
    "deck__insert_table",
];

const PHOTO_NONEXISTENT_TOOLS: &[&str] = &["photo__list_commands", "photo__execute"];

const PHOTO_VALID_TOOLS: &[&str] = &[
    "photo__command_list",
    "photo__command_run",
    "photo__command_batch",
];

const FILM_NONEXISTENT_TOOLS: &[&str] = &[
    "film__add_subtitles",
    "film__generate_storyboard",
    "film__probe_media",
    "film__list_commands",
    "film__execute",
];

const FILM_VALID_TOOLS: &[&str] = &[
    "film__command_run",
    "film__command_list",
    "film__project_inspect",
    "film__sequence_inspect",
    "film__media_import",
];

const EFFECT_NONEXISTENT_TOOLS: &[&str] = &[
    "effect__execute",
    "effect__describe",
    "effect__apply_effect",
    "effect__export",
    "effect__render",
];

const EFFECT_VALID_TOOLS: &[&str] = &[
    "effect__execute_command",
    "effect__describe_command",
    "effect__add_effect",
    "effect__render_frame",
    "effect__batch",
];

const PDF_EXTRACT_ALTERNATIVES: &[&str] = &[
    "pdf__doc_open",
    "pdf__text_extract",
    "ocr_recognize",
    "doc_export_dxf",
];

const PDF_PAGE_RENDER_ALTERNATIVES: &[&str] = &["doc", "page", "doc_export_images"];

/// Outcome of running [`PreMcpCommandGuard::check`] on a tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandGuardOutcome {
    /// No deterministic rule blocked this call.
    Allowed,
    /// Call was blocked pre-MCP; emit [`CommandGuardViolation::to_error_message`].
    Blocked(CommandGuardViolation),
}

impl CommandGuardOutcome {
    /// Returns `true` when the call is permitted to proceed.
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allowed)
    }

    /// Returns `true` when the call was blocked pre-MCP.
    pub fn is_blocked(&self) -> bool {
        matches!(self, Self::Blocked(_))
    }
}

/// Structured details explaining why a tool call was blocked by [`PreMcpCommandGuard`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandGuardViolation {
    /// Namespaced tool name that triggered the guard.
    pub tool_name: String,
    /// Stable rule identifier (e.g. `grid.write_range_sheet_key`).
    pub rule_id: String,
    /// Concise explanation of what violated the rule.
    pub reason: String,
    /// At most 3 closest valid command, tool, or argument suggestions.
    pub suggestions: Vec<String>,
    /// When `true`, callers must not blindly retry the identical call.
    pub no_blind_retry: bool,
}

impl CommandGuardViolation {
    fn new(
        tool_name: &str,
        rule_id: &str,
        reason: String,
        mut suggestions: Vec<String>,
    ) -> Self {
        suggestions.truncate(MAX_SUGGESTIONS);
        Self {
            tool_name: tool_name.to_string(),
            rule_id: rule_id.to_string(),
            reason,
            suggestions,
            no_blind_retry: true,
        }
    }

    /// Formats a concise, structured error message suitable as tool output so
    /// the LLM fixes the offending call instead of retrying blindly.
    pub fn to_error_message(&self) -> String {
        let mut lines = vec![format!(
            "Pre-MCP command guard blocked `{}` [{}]: {}",
            self.tool_name, self.rule_id, self.reason
        )];
        if !self.suggestions.is_empty() {
            let shown: Vec<&str> = self
                .suggestions
                .iter()
                .take(MAX_SUGGESTIONS)
                .map(String::as_str)
                .collect();
            lines.push(format!("Closest valid options: {}", shown.join(", ")));
        }
        if self.no_blind_retry {
            lines.push(
                "Do NOT blindly retry the same call; fix the tool name or arguments before calling again."
                    .to_string(),
            );
        }
        lines.join("\n")
    }
}

/// Stateless, 0-token, deterministic Pre-MCP command and schema guard.
#[derive(Debug, Default, Clone, Copy)]
pub struct PreMcpCommandGuard;

impl PreMcpCommandGuard {
    /// Checks `tool_name` and `arguments` against deterministic domain rules.
    ///
    /// Never performs I/O, allocates minimal memory, and never panics.
    pub fn check(tool_name: &str, arguments: &Value) -> CommandGuardOutcome {
        let trimmed = tool_name.trim();
        let lower = trimmed.to_ascii_lowercase();

        let violation = if lower.starts_with("word__") {
            check_word(trimmed, &lower, arguments)
        } else if lower.starts_with("grid__") {
            check_grid(trimmed, &lower, arguments)
        } else if lower.starts_with("deck__") {
            check_deck(trimmed, &lower, arguments)
        } else if lower.starts_with("pdf__") {
            check_pdf(trimmed, &lower, arguments)
        } else if lower.starts_with("photo__") {
            check_photo(trimmed, &lower, arguments)
        } else if lower.starts_with("film__") {
            check_film(trimmed, &lower, arguments)
        } else if lower.starts_with("effect__") {
            check_effect(trimmed, &lower, arguments)
        } else {
            None
        };

        match violation {
            Some(v) => CommandGuardOutcome::Blocked(v),
            None => CommandGuardOutcome::Allowed,
        }
    }
}

fn check_word(tool_name: &str, lower_tool: &str, args: &Value) -> Option<CommandGuardViolation> {
    if let Some(flag) = find_keep_going(args) {
        return Some(CommandGuardViolation::new(
            tool_name,
            "word.forbidden_keep_going",
            format!("Argument `{flag}` is unsupported and causes CLI batch option failures."),
            vec![
                "omit `keepGoing` / `--keepGoing`".to_string(),
                "word__batch".to_string(),
                "word__execute".to_string(),
            ],
        ));
    }

    if let Some(null_key) = find_null_key(args, &["template", "doc"]) {
        let (rule_id, suggestion) = if null_key == "template" {
            (
                "word.null_template",
                "omit `template` or pass a valid string path",
            )
        } else {
            (
                "word.null_doc",
                "omit `doc` or pass an integer document ID",
            )
        };
        return Some(CommandGuardViolation::new(
            tool_name,
            rule_id,
            format!("`{null_key}: null` is invalid; WordCraft rejects null `{null_key}` values."),
            vec![
                suggestion.to_string(),
                "word__new_document".to_string(),
                "word__open_document".to_string(),
            ],
        ));
    }

    if matches!(lower_tool, "word__execute" | "word__batch") {
        for cmd in extract_command_ids(args, matches!(lower_tool, "word__batch")) {
            if let Some(canonical) = match_case_insensitive(cmd, WORD_FAKE_COMMANDS) {
                let suggestions = suggest_closest(canonical, WORD_VALID_COMMANDS, MAX_SUGGESTIONS);
                return Some(CommandGuardViolation::new(
                    tool_name,
                    "word.fake_command",
                    format!("Command `{cmd}` is not a valid WordCraft subcommand."),
                    suggestions,
                ));
            }
        }
    }

    None
}

fn check_grid(tool_name: &str, lower_tool: &str, args: &Value) -> Option<CommandGuardViolation> {
    if has_zero_doc(args) {
        return Some(CommandGuardViolation::new(
            tool_name,
            "grid.invalid_doc_zero",
            "`doc: 0` is invalid; GridCraft has no open workbook with ID 0.".to_string(),
            vec![
                "omit `doc` to target active workbook".to_string(),
                "pass integer ID returned by `grid__new_workbook`".to_string(),
                "grid__open_workbook".to_string(),
            ],
        ));
    }

    if lower_tool == "grid__write_range" {
        if args.as_object().is_some_and(|m| m.contains_key("sheet")) {
            return Some(CommandGuardViolation::new(
                tool_name,
                "grid.write_range_sheet_key",
                "Unsupported argument `sheet` on `grid__write_range`; qualify the sheet name inside `range` instead.".to_string(),
                vec![
                    "range: \"'Sheet1'!A1:D10\"".to_string(),
                    "remove `sheet` key".to_string(),
                    "sheet.activate".to_string(),
                ],
            ));
        }

        if let Some(values) = args.get("values").and_then(Value::as_array) {
            let parse_disabled = args.get("parse").and_then(Value::as_bool) == Some(false);
            for (row_idx, row) in values.iter().enumerate() {
                let Some(cells) = row.as_array() else {
                    continue;
                };
                for (col_idx, cell) in cells.iter().enumerate() {
                    if cell.is_array() {
                        return Some(CommandGuardViolation::new(
                            tool_name,
                            "grid.values_nested_array",
                            format!(
                                "Nested array (depth > 2) at `values[{row_idx}][{col_idx}]`; `values` must be a 2D array of scalars."
                            ),
                            vec![
                                "flatten cell to string/number/boolean/null".to_string(),
                                "values: [[\"A\", 1], [\"B\", 2]]".to_string(),
                            ],
                        ));
                    }
                    if !parse_disabled
                        && let Some(text) = cell.as_str()
                        && text.starts_with('=')
                        && let Some(bad_ch) = text
                            .chars()
                            .find(|c| INVALID_FORMULA_UNICODE.contains(c))
                    {
                        return Some(CommandGuardViolation::new(
                            tool_name,
                            "grid.formula_unicode_punctuation",
                            format!(
                                "Formula string at `values[{row_idx}][{col_idx}]` contains invalid Unicode punctuation `{bad_ch}` (U+{:04X}).",
                                bad_ch as u32
                            ),
                            vec![
                                "replace smart punctuation with ASCII (`-`, `'`, `\"`)".to_string(),
                                "set `parse: false` for literal text".to_string(),
                            ],
                        ));
                    }
                }
            }
        }
    }

    if matches!(lower_tool, "grid__execute_command" | "grid__batch") {
        for cmd in extract_command_ids(args, matches!(lower_tool, "grid__batch")) {
            if cmd.eq_ignore_ascii_case("doc__xlsx_audit") {
                return Some(CommandGuardViolation::new(
                    tool_name,
                    "grid.nested_native_tool",
                    "`doc__xlsx_audit` is a top-level native tool and cannot be invoked inside `grid__execute_command` or `grid__batch`.".to_string(),
                    vec![
                        "doc__xlsx_audit".to_string(),
                        "call `doc__xlsx_audit` directly with `{ \"path\": ... }`".to_string(),
                    ],
                ));
            }
            if let Some(canonical) = match_case_insensitive(cmd, GRID_FAKE_COMMANDS) {
                let suggestions = suggest_closest(canonical, GRID_VALID_COMMANDS, MAX_SUGGESTIONS);
                return Some(CommandGuardViolation::new(
                    tool_name,
                    "grid.fake_command",
                    format!("Command `{cmd}` is not a valid GridCraft subcommand."),
                    suggestions,
                ));
            }
        }
    }

    None
}

fn check_deck(tool_name: &str, lower_tool: &str, args: &Value) -> Option<CommandGuardViolation> {
    if let Some(flag) = find_keep_going(args) {
        return Some(CommandGuardViolation::new(
            tool_name,
            "deck.forbidden_keep_going",
            format!("Argument `{flag}` is unsupported and causes CLI batch option failures."),
            vec![
                "omit `keepGoing` / `--keepGoing`".to_string(),
                "deck__batch".to_string(),
                "deck__run_command".to_string(),
            ],
        ));
    }

    if matches!(lower_tool, "deck__run_command" | "deck__batch") {
        for cmd in extract_command_ids(args, matches!(lower_tool, "deck__batch")) {
            if let Some(canonical) = match_case_insensitive(cmd, DECK_FAKE_COMMANDS) {
                let suggestions = suggest_closest(canonical, DECK_VALID_COMMANDS, MAX_SUGGESTIONS);
                return Some(CommandGuardViolation::new(
                    tool_name,
                    "deck.fake_command",
                    format!("Command `{cmd}` is UI-only or nonexistent in DeckCraft."),
                    suggestions,
                ));
            }
        }
    }

    None
}

fn check_pdf(tool_name: &str, lower_tool: &str, args: &Value) -> Option<CommandGuardViolation> {
    if lower_tool == "pdf__extract_tables" {
        for key in ["path", "file", "input_path"] {
            if let Some(p) = args.get(key).and_then(Value::as_str)
                && p.trim().to_ascii_lowercase().ends_with(".pdf")
            {
                let suggestions =
                    suggest_closest("pdf__text_extract", PDF_EXTRACT_ALTERNATIVES, MAX_SUGGESTIONS);
                return Some(CommandGuardViolation::new(
                    tool_name,
                    "pdf.extract_tables_binary_pdf",
                    format!(
                        "`pdf__extract_tables` is a UTF-8 mock fixture tool and cannot read binary PDF `{}`.",
                        p.trim()
                    ),
                    suggestions,
                ));
            }
        }
    }

    let (target_tool, nested_args): (String, Option<&Value>) = if lower_tool == "pdf__tool_call" {
        let sub = args
            .get("name")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let inner = args
            .get("arguments")
            .or_else(|| args.get("args"))
            .or_else(|| args.get("params"));
        (sub, inner)
    } else {
        (lower_tool.to_string(), Some(args))
    };

    let check_target = |sub_matches: bool| -> bool { sub_matches };

    if check_target(matches!(
        target_tool.as_str(),
        "pdf__text_extract" | "text_extract"
    )) && (has_format_plain(nested_args) || (lower_tool == "pdf__tool_call" && has_format_plain(Some(args))))
    {
        return Some(CommandGuardViolation::new(
            tool_name,
            "pdf.text_extract_invalid_format",
            "`format: \"plain\"` is invalid for `text_extract`; use `\"text\"` or `\"html\"`."
                .to_string(),
            vec![
                "format: \"text\"".to_string(),
                "format: \"html\"".to_string(),
                "ocr_recognize".to_string(),
            ],
        ));
    }

    if check_target(matches!(
        target_tool.as_str(),
        "pdf__doc_info" | "doc_info"
    )) && (has_key(nested_args, "include_pages")
        || (lower_tool == "pdf__tool_call" && has_key(Some(args), "include_pages")))
    {
        return Some(CommandGuardViolation::new(
            tool_name,
            "pdf.doc_info_include_pages",
            "Unsupported argument `include_pages` on `doc_info`.".to_string(),
            vec![
                "omit `include_pages`".to_string(),
                "pass `{ \"doc\": <id> }`".to_string(),
                "pdf__doc_open".to_string(),
            ],
        ));
    }

    if check_target(matches!(
        target_tool.as_str(),
        "pdf__page_render" | "page_render"
    )) && (has_key(nested_args, "path")
        || (lower_tool == "pdf__tool_call" && has_key(Some(args), "path")))
    {
        let suggestions = suggest_closest("doc_export_images", PDF_PAGE_RENDER_ALTERNATIVES, MAX_SUGGESTIONS);
        return Some(CommandGuardViolation::new(
            tool_name,
            "pdf.page_render_path_key",
            "Unsupported argument `path` on `page_render`; pass `doc` + `page` or use `doc_export_images`."
                .to_string(),
            suggestions,
        ));
    }

    None
}

fn check_photo(tool_name: &str, lower_tool: &str, args: &Value) -> Option<CommandGuardViolation> {
    if let Some(canonical) = match_case_insensitive(lower_tool, PHOTO_NONEXISTENT_TOOLS) {
        let suggestions = suggest_closest(canonical, PHOTO_VALID_TOOLS, MAX_SUGGESTIONS);
        return Some(CommandGuardViolation::new(
            tool_name,
            "photo.nonexistent_tool",
            format!("Tool `{tool_name}` does not exist in PhotoCraft MCP."),
            suggestions,
        ));
    }

    if lower_tool == "photo__command_run"
        && let Some(obj) = args.as_object()
    {
        let bad_key = if obj.contains_key("command") {
            Some("command")
        } else if obj.contains_key("cmd") {
            Some("cmd")
        } else {
            None
        };
        if let Some(key) = bad_key {
            return Some(CommandGuardViolation::new(
                tool_name,
                "photo.command_run_wrong_key",
                format!(
                    "Unsupported argument `{key}` on `photo__command_run`; use `id` (and optional `params`)."
                ),
                vec![
                    "id".to_string(),
                    "params".to_string(),
                    "photo__command_list".to_string(),
                ],
            ));
        }
    }

    None
}

fn check_film(tool_name: &str, lower_tool: &str, args: &Value) -> Option<CommandGuardViolation> {
    if let Some(canonical) = match_case_insensitive(lower_tool, FILM_NONEXISTENT_TOOLS) {
        let suggestions = match canonical {
            "film__add_subtitles" => vec![
                "film__command_run (captions.import / captions.add)".to_string(),
                "film__command_run (captions.export)".to_string(),
                "film__command_list".to_string(),
            ],
            "film__generate_storyboard" | "film__probe_media" => vec![
                "film__project_inspect".to_string(),
                "film__sequence_inspect".to_string(),
                "film__command_run (mediaBrowser.probe)".to_string(),
            ],
            _ => suggest_closest(canonical, FILM_VALID_TOOLS, MAX_SUGGESTIONS),
        };
        return Some(CommandGuardViolation::new(
            tool_name,
            "film.nonexistent_tool",
            format!("Tool `{tool_name}` does not exist in live FilmCraft MCP (0.21.1)."),
            suggestions,
        ));
    }

    if lower_tool == "film__command_run"
        && let Some(obj) = args.as_object()
    {
        let bad_key = if obj.contains_key("command") {
            Some("command")
        } else if obj.contains_key("cmd") {
            Some("cmd")
        } else {
            None
        };
        if let Some(key) = bad_key {
            return Some(CommandGuardViolation::new(
                tool_name,
                "film.command_run_wrong_key",
                format!(
                    "Unsupported argument `{key}` on `film__command_run`; use `id` (and optional `params`)."
                ),
                vec![
                    "id".to_string(),
                    "params".to_string(),
                    "film__command_list".to_string(),
                ],
            ));
        }
    }

    if matches!(lower_tool, "film__command_run" | "film__command_batch") {
        let steps: Vec<(String, Option<&Value>)> = if lower_tool == "film__command_batch" {
            args.get("steps")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|step| {
                            let id = step.get("id").and_then(Value::as_str)?.trim().to_string();
                            Some((id, step.get("params")))
                        })
                        .collect()
                })
                .unwrap_or_default()
        } else {
            args.get("id")
                .and_then(Value::as_str)
                .map(|id| vec![(id.trim().to_string(), args.get("params"))])
                .unwrap_or_default()
        };

        for (cmd_id, params_opt) in steps {
            let cmd_lower = cmd_id.to_ascii_lowercase();
            let Some(params) = params_opt.and_then(Value::as_object) else {
                continue;
            };

            if matches!(cmd_lower.as_str(), "effects.apply" | "effects.setparam")
                && params
                    .get("effect")
                    .and_then(Value::as_str)
                    .is_some_and(|e| e.trim().eq_ignore_ascii_case("color_grading"))
            {
                return Some(CommandGuardViolation::new(
                    tool_name,
                    "film.invalid_effect_color_grading",
                    "Effect ID `color_grading` does not exist in FilmCraft; use `lumetri` instead."
                        .to_string(),
                    vec![
                        "effect: \"lumetri\"".to_string(),
                        "lumetri.applyPreset".to_string(),
                        "effects.list".to_string(),
                    ],
                ));
            }

            if cmd_lower.starts_with("graphics.template")
                && params.values().any(|v| {
                    v.as_str()
                        .is_some_and(|s| s.trim().to_ascii_lowercase().ends_with(".mogrt"))
                })
            {
                return Some(CommandGuardViolation::new(
                    tool_name,
                    "film.unsupported_mogrt_template",
                    "Adobe `.mogrt` templates are rejected by FilmCraft; only `.fcgt` templates are supported."
                        .to_string(),
                    vec![
                        "use `.fcgt` template file".to_string(),
                        "builtin:lower-third-slab".to_string(),
                        "graphics.newText".to_string(),
                    ],
                ));
            }

            if matches!(
                cmd_lower.as_str(),
                "effects.setinterpolation" | "effects.deletekeyframe"
            ) && !params.contains_key("mediaTime")
                && (params.contains_key("seconds") || params.contains_key("time"))
            {
                return Some(CommandGuardViolation::new(
                    tool_name,
                    "film.keyframe_requires_media_time_ticks",
                    format!(
                        "`{cmd_id}` requires `mediaTime` in ticks (254016000000 ticks = 1 second), not `seconds`/`time`."
                    ),
                    vec![
                        "mediaTime: <seconds * 254016000000>".to_string(),
                        "film__sequence_inspect".to_string(),
                        "effects.setParam".to_string(),
                    ],
                ));
            }
        }
    }

    None
}

fn check_effect(tool_name: &str, lower_tool: &str, args: &Value) -> Option<CommandGuardViolation> {
    if let Some(canonical) = match_case_insensitive(lower_tool, EFFECT_NONEXISTENT_TOOLS) {
        let suggestions = suggest_closest(canonical, EFFECT_VALID_TOOLS, MAX_SUGGESTIONS);
        return Some(CommandGuardViolation::new(
            tool_name,
            "effect.nonexistent_tool",
            format!("Tool `{tool_name}` does not exist in EffectCraft MCP (0.27.0)."),
            suggestions,
        ));
    }

    if lower_tool == "effect__command_run"
        && let Some(obj) = args.as_object()
    {
        let bad_key = if obj.contains_key("command") {
            Some("command")
        } else if obj.contains_key("cmd") {
            Some("cmd")
        } else {
            None
        };
        if let Some(key) = bad_key {
            return Some(CommandGuardViolation::new(
                tool_name,
                "effect.command_run_wrong_key",
                format!(
                    "Unsupported argument `{key}` on `effect__command_run`; use `id` (and optional `params`)."
                ),
                vec![
                    "id".to_string(),
                    "params".to_string(),
                    "effect__execute_command".to_string(),
                ],
            ));
        }
    }

    if lower_tool == "effect__command_batch"
        && let Some(steps) = args.get("steps").and_then(Value::as_array)
    {
        for (idx, step) in steps.iter().enumerate() {
            if let Some(obj) = step.as_object()
                && obj.contains_key("command")
                && !obj.contains_key("id")
            {
                return Some(CommandGuardViolation::new(
                    tool_name,
                    "effect.command_batch_wrong_step_key",
                    format!(
                        "Step {idx} in `effect__command_batch` uses `command`; schema forbids extra keys and requires `id`."
                    ),
                    vec![
                        "use `id` inside `effect__command_batch` steps".to_string(),
                        "or call `effect__batch` (accepts `command` + atomic undo)".to_string(),
                    ],
                ));
            }
        }
    }

    if lower_tool == "effect__batch"
        && let Some(steps) = args.get("steps").and_then(Value::as_array)
    {
        for (idx, step) in steps.iter().enumerate() {
            if let Some(obj) = step.as_object()
                && obj.contains_key("id")
                && !obj.contains_key("command")
            {
                return Some(CommandGuardViolation::new(
                    tool_name,
                    "effect.batch_wrong_step_key",
                    format!(
                        "Step {idx} in `effect__batch` uses `id`; `effect__batch` requires `command`."
                    ),
                    vec![
                        "use `command` inside `effect__batch` steps".to_string(),
                        "or call `effect__command_batch` (accepts `id`)".to_string(),
                    ],
                ));
            }
        }
    }

    if matches!(
        lower_tool,
        "effect__set_property" | "effect__add_keyframe"
    ) && let Some(tb) = args.get("timeBase").and_then(Value::as_str)
        && !matches!(tb, "layer" | "comp")
    {
        return Some(CommandGuardViolation::new(
            tool_name,
            "effect.invalid_time_base",
            format!(
                "Invalid `timeBase: \"{tb}\"` on `{tool_name}`; must be `\"layer\"` (layer-local default) or `\"comp\"` (composition seconds)."
            ),
            vec![
                "timeBase: \"comp\"".to_string(),
                "timeBase: \"layer\"".to_string(),
            ],
        ));
    }

    if matches!(lower_tool, "effect__execute_command" | "effect__batch") {
        let steps: Vec<(String, Option<&Value>)> = if lower_tool == "effect__batch" {
            args.get("steps")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|step| {
                            let cmd = step
                                .get("command")
                                .and_then(Value::as_str)?
                                .trim()
                                .to_string();
                            Some((cmd, step.get("params")))
                        })
                        .collect()
                })
                .unwrap_or_default()
        } else {
            args.get("command")
                .or_else(|| args.get("id"))
                .and_then(Value::as_str)
                .map(|cmd| vec![(cmd.trim().to_string(), args.get("params"))])
                .unwrap_or_default()
        };

        for (cmd_id, params_opt) in steps {
            let cmd_lower = cmd_id.to_ascii_lowercase();
            let Some(params) = params_opt.and_then(Value::as_object) else {
                continue;
            };
            if matches!(cmd_lower.as_str(), "prop.set" | "prop.addkey")
                && let Some(tb) = params.get("timeBase").and_then(Value::as_str)
                && !matches!(tb, "layer" | "comp")
            {
                return Some(CommandGuardViolation::new(
                    tool_name,
                    "effect.invalid_time_base",
                    format!(
                        "Invalid `timeBase: \"{tb}\"` in `{cmd_id}`; must be `\"layer\"` (default) or `\"comp\"` (composition seconds)."
                    ),
                    vec![
                        "timeBase: \"comp\"".to_string(),
                        "timeBase: \"layer\"".to_string(),
                    ],
                ));
            }
        }
    }

    None
}

fn has_key(val: Option<&Value>, key: &str) -> bool {
    val.and_then(Value::as_object)
        .is_some_and(|m| m.contains_key(key))
}

fn has_format_plain(val: Option<&Value>) -> bool {
    val.and_then(Value::as_object)
        .and_then(|m| m.get("format"))
        .and_then(Value::as_str)
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("plain"))
}

fn match_case_insensitive<'a>(needle: &str, list: &[&'a str]) -> Option<&'a str> {
    let trimmed = needle.trim();
    list.iter()
        .copied()
        .find(|candidate| candidate.eq_ignore_ascii_case(trimmed))
}

fn find_keep_going(value: &Value) -> Option<&'static str> {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                let norm = k.trim_start_matches('-');
                if norm.eq_ignore_ascii_case("keepgoing") {
                    return Some(if k.starts_with('-') {
                        "--keepGoing"
                    } else {
                        "keepGoing"
                    });
                }
                if let Some(hit) = find_keep_going(v) {
                    return Some(hit);
                }
            }
            None
        }
        Value::Array(items) => {
            for item in items {
                if let Some(hit) = find_keep_going(item) {
                    return Some(hit);
                }
            }
            None
        }
        Value::String(s) => {
            for raw_tok in s.split_whitespace() {
                let tok = raw_tok
                    .split('=')
                    .next()
                    .unwrap_or(raw_tok)
                    .trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';'));
                if tok.starts_with("--")
                    && tok.trim_start_matches('-').eq_ignore_ascii_case("keepgoing")
                {
                    return Some("--keepGoing");
                }
            }
            if s.trim().eq_ignore_ascii_case("keepgoing") {
                return Some("keepGoing");
            }
            None
        }
        _ => None,
    }
}

fn find_null_key<'a>(args: &Value, keys: &[&'a str]) -> Option<&'a str> {
    let map = args.as_object()?;
    for key in keys {
        if map.get(*key).is_some_and(Value::is_null) {
            return Some(key);
        }
    }
    if let Some(params) = map.get("params")
        && let Some(hit) = find_null_key(params, keys)
    {
        return Some(hit);
    }
    if let Some(commands) = map.get("commands").and_then(Value::as_array) {
        for item in commands {
            if let Some(hit) = find_null_key(item, keys) {
                return Some(hit);
            }
        }
    }
    None
}

fn is_json_zero(value: &Value) -> bool {
    value.as_i64() == Some(0) || value.as_u64() == Some(0) || value.as_f64() == Some(0.0)
}

fn has_zero_doc(args: &Value) -> bool {
    let Some(map) = args.as_object() else {
        return false;
    };
    if map.get("doc").is_some_and(is_json_zero) {
        return true;
    }
    if let Some(params) = map.get("params")
        && has_zero_doc(params)
    {
        return true;
    }
    if let Some(commands) = map.get("commands").and_then(Value::as_array) {
        for item in commands {
            if has_zero_doc(item) {
                return true;
            }
        }
    }
    false
}

fn extract_command_ids(args: &Value, include_batch: bool) -> Vec<&str> {
    let mut out = Vec::new();
    let Some(map) = args.as_object() else {
        return out;
    };
    for key in ["command", "id"] {
        if let Some(s) = map.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                out.push(trimmed);
            }
        }
    }
    if include_batch
        && let Some(commands) = map.get("commands").and_then(Value::as_array)
    {
        for item in commands {
            if let Some(obj) = item.as_object() {
                for key in ["command", "id"] {
                    if let Some(s) = obj.get(key).and_then(Value::as_str) {
                        let trimmed = s.trim();
                        if !trimmed.is_empty() {
                            out.push(trimmed);
                        }
                    }
                }
            }
        }
    }
    out
}

/// Returns at most `max_results.min(MAX_SUGGESTIONS)` closest candidates using
/// a deterministic blend of normalized Levenshtein similarity and token overlap.
fn suggest_closest(query: &str, candidates: &[&str], max_results: usize) -> Vec<String> {
    let cap = max_results.min(MAX_SUGGESTIONS);
    if cap == 0 || candidates.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(f64, &str)> = candidates
        .iter()
        .copied()
        .map(|cand| {
            let lev = normalized_levenshtein(query, cand);
            let tok = token_overlap_score(query, cand);
            let score = 0.55 * lev + 0.45 * tok;
            (score, cand)
        })
        .collect();
    scored.sort_by(|(sa, ca), (sb, cb)| {
        sb.partial_cmp(sa)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| ca.cmp(cb))
    });
    scored
        .into_iter()
        .take(cap)
        .map(|(_, c)| c.to_string())
        .collect()
}

fn normalized_levenshtein(a: &str, b: &str) -> f64 {
    let ac: Vec<char> = a.to_ascii_lowercase().chars().collect();
    let bc: Vec<char> = b.to_ascii_lowercase().chars().collect();
    let max_len = ac.len().max(bc.len());
    if max_len == 0 {
        return 1.0;
    }
    let mut prev: Vec<usize> = (0..=bc.len()).collect();
    let mut curr: Vec<usize> = vec![0; bc.len() + 1];
    for (i, ch_a) in ac.iter().enumerate() {
        if let Some(first) = curr.first_mut() {
            *first = i + 1;
        }
        for (j, ch_b) in bc.iter().enumerate() {
            let cost = usize::from(ch_a != ch_b);
            let del = prev.get(j + 1).copied().unwrap_or(max_len) + 1;
            let ins = curr.get(j).copied().unwrap_or(max_len) + 1;
            let sub = prev.get(j).copied().unwrap_or(max_len) + cost;
            if let Some(slot) = curr.get_mut(j + 1) {
                *slot = del.min(ins).min(sub);
            }
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    let dist = prev.get(bc.len()).copied().unwrap_or(max_len);
    1.0 - (dist as f64 / max_len as f64)
}

fn split_tokens(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut prev_lower = false;

    for ch in input.chars() {
        if !ch.is_ascii_alphanumeric() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            prev_lower = false;
            continue;
        }
        if ch.is_ascii_uppercase() && prev_lower && !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
        current.push(ch.to_ascii_lowercase());
        prev_lower = ch.is_ascii_lowercase() || ch.is_ascii_digit();
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens.sort();
    tokens.dedup();
    tokens
}

fn token_overlap_score(a: &str, b: &str) -> f64 {
    let ta = split_tokens(a);
    let tb = split_tokens(b);
    if ta.is_empty() || tb.is_empty() {
        return 0.0;
    }
    let overlap = ta.iter().filter(|t| tb.contains(t)).count();
    let union = ta.len() + tb.len() - overlap;
    if union == 0 {
        0.0
    } else {
        overlap as f64 / union as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn assert_blocked(tool: &str, args: Value, expected_rule: &str) -> CommandGuardViolation {
        match PreMcpCommandGuard::check(tool, &args) {
            CommandGuardOutcome::Allowed => {
                panic!("expected `{tool}` with args {args} to be blocked by `{expected_rule}`")
            }
            CommandGuardOutcome::Blocked(v) => {
                assert_eq!(v.tool_name, tool);
                assert_eq!(v.rule_id, expected_rule);
                assert!(v.no_blind_retry);
                assert!(
                    v.suggestions.len() <= MAX_SUGGESTIONS,
                    "expected <= 3 suggestions, got {:?}",
                    v.suggestions
                );
                let msg = v.to_error_message();
                assert!(msg.contains("Pre-MCP command guard blocked"));
                assert!(msg.contains(expected_rule));
                assert!(msg.contains("Do NOT blindly retry"));
                v
            }
        }
    }

    fn assert_allowed(tool: &str, args: Value) {
        let outcome = PreMcpCommandGuard::check(tool, &args);
        assert!(
            outcome.is_allowed(),
            "expected `{tool}` with args {args} to be allowed, got {outcome:?}"
        );
    }

    // --- WordCraft ---

    #[test]
    fn word_blocks_null_template_and_doc() {
        assert_blocked(
            "word__new_document",
            json!({ "template": null }),
            "word.null_template",
        );
        assert_blocked(
            "word__batch",
            json!({ "doc": null, "commands": [] }),
            "word.null_doc",
        );
        assert_blocked(
            "word__execute",
            json!({ "command": "text.newParagraph", "params": { "doc": null } }),
            "word.null_doc",
        );
    }

    #[test]
    fn word_blocks_keep_going_key_and_cli_arg() {
        assert_blocked(
            "word__batch",
            json!({ "doc": 1, "keepGoing": true, "commands": [] }),
            "word.forbidden_keep_going",
        );
        assert_blocked(
            "word__batch",
            json!({ "doc": 1, "--keepGoing": true, "commands": [] }),
            "word.forbidden_keep_going",
        );
        assert_blocked(
            "word__execute",
            json!({ "command": "batch", "args": ["--keepGoing"] }),
            "word.forbidden_keep_going",
        );
        assert_blocked(
            "word__execute",
            json!({ "command": "batch", "flags": "run --keepGoing=true" }),
            "word.forbidden_keep_going",
        );
        // Normal English prose with space must not false-positive.
        assert_allowed(
            "word__type_text",
            json!({ "doc": 1, "text": "Please keep going with the report." }),
        );
    }

    #[test]
    fn word_blocks_fake_commands_and_suggests_real_ones() {
        for cmd in [
            "file.saveDocument",
            "word.saveDocument",
            "view.header",
            "header.set",
            "footer.set",
        ] {
            let v1 = assert_blocked(
                "word__execute",
                json!({ "doc": 1, "command": cmd }),
                "word.fake_command",
            );
            assert!(!v1.suggestions.is_empty());

            assert_blocked(
                "word__batch",
                json!({ "doc": 1, "commands": [{ "id": cmd, "params": {} }] }),
                "word.fake_command",
            );
        }
        let v_save = assert_blocked(
            "word__batch",
            json!({ "doc": 1, "commands": [{ "command": "file.saveDocument" }] }),
            "word.fake_command",
        );
        assert!(v_save.suggestions.iter().any(|s| s == "word__save_document"));

        let v_hdr = assert_blocked(
            "word__execute",
            json!({ "doc": 1, "command": "header.set" }),
            "word.fake_command",
        );
        assert!(v_hdr.suggestions.iter().any(|s| s.contains("header") || s.contains("Header")));

        let v_ftr = assert_blocked(
            "word__execute",
            json!({ "doc": 1, "command": "footer.set" }),
            "word.fake_command",
        );
        assert!(v_ftr.suggestions.iter().any(|s| s.contains("footer") || s.contains("Footer")));
    }

    #[test]
    fn word_allows_valid_calls() {
        assert_allowed("word__new_document", json!({}));
        assert_allowed("word__new_document", json!({ "template": "report.dotx" }));
        assert_allowed(
            "word__batch",
            json!({
                "doc": 1,
                "commands": [
                    { "command": "caret.docEnd", "params": {} },
                    { "command": "text.newParagraph", "params": {} },
                    { "command": "insert.header", "params": {} }
                ]
            }),
        );
    }

    // --- GridCraft ---

    #[test]
    fn grid_blocks_sheet_key_doc_zero_and_nested_native_tool() {
        let v_sheet = assert_blocked(
            "grid__write_range",
            json!({ "sheet": "Summary", "range": "A1:B2", "values": [["a", 1]] }),
            "grid.write_range_sheet_key",
        );
        assert!(v_sheet.suggestions.iter().any(|s| s.contains("'Sheet1'!A1:D10")));

        assert_blocked(
            "grid__write_range",
            json!({ "doc": 0, "range": "A1:A1", "values": [[1]] }),
            "grid.invalid_doc_zero",
        );
        assert_blocked(
            "grid__execute_command",
            json!({ "doc": 0, "command": "home.insertSheet" }),
            "grid.invalid_doc_zero",
        );
        assert_blocked(
            "grid__batch",
            json!({ "commands": [{ "command": "sheet.activate", "params": { "doc": 0 } }] }),
            "grid.invalid_doc_zero",
        );

        let v_nested = assert_blocked(
            "grid__execute_command",
            json!({ "doc": 1, "command": "doc__xlsx_audit" }),
            "grid.nested_native_tool",
        );
        assert!(v_nested.suggestions.iter().any(|s| s == "doc__xlsx_audit"));

        assert_blocked(
            "grid__batch",
            json!({ "doc": 1, "commands": [{ "command": "doc__xlsx_audit" }] }),
            "grid.nested_native_tool",
        );
    }

    #[test]
    fn grid_blocks_fake_commands_and_bad_values() {
        let v_ins = assert_blocked(
            "grid__execute_command",
            json!({ "doc": 1, "command": "sheet.insert" }),
            "grid.fake_command",
        );
        assert!(v_ins.suggestions.iter().any(|s| s == "home.insertSheet"));

        let v_wb = assert_blocked(
            "grid__execute_command",
            json!({ "command": "workbook.new" }),
            "grid.fake_command",
        );
        assert!(v_wb.suggestions.iter().any(|s| s == "grid__new_workbook"));

        assert_blocked(
            "grid__batch",
            json!({ "doc": 1, "commands": [{ "id": "sheet.list" }] }),
            "grid.fake_command",
        );

        assert_blocked(
            "grid__write_range",
            json!({ "range": "Sheet1!A1:B1", "values": [["ok", ["nested"]]] }),
            "grid.values_nested_array",
        );
        // Nested array must still be blocked even when parse: false.
        assert_blocked(
            "grid__write_range",
            json!({ "range": "Sheet1!A1:B1", "parse": false, "values": [["ok", ["nested"]]] }),
            "grid.values_nested_array",
        );

        for ch in ['\u{2013}', '\u{2014}', '\u{2019}', '\u{2018}', '\u{201C}', '\u{201D}'] {
            assert_blocked(
                "grid__write_range",
                json!({ "range": "Sheet1!A1:A1", "values": [[format!("=A1 {ch} B1")]] }),
                "grid.formula_unicode_punctuation",
            );
            assert_allowed(
                "grid__write_range",
                json!({
                    "range": "Sheet1!A1:A1",
                    "parse": false,
                    "values": [[format!("=note {ch} text")]]
                }),
            );
        }
    }

    #[test]
    fn grid_allows_valid_calls() {
        assert_allowed(
            "grid__write_range",
            json!({
                "doc": 1,
                "range": "'Sheet 1'!A1:B2",
                "values": [["Label", "Value"], ["Total", "=SUM(B2:B10)"]]
            }),
        );
        assert_allowed(
            "grid__execute_command",
            json!({ "doc": 1, "command": "home.insertSheet", "params": { "name": "Data" } }),
        );
    }

    // --- DeckCraft ---

    #[test]
    fn deck_blocks_fake_commands_and_keep_going() {
        for cmd in [
            "app.info",
            "command.list",
            "batch",
            "file.inspect",
            "slide.render",
        ] {
            let v = assert_blocked(
                "deck__run_command",
                json!({ "command": cmd }),
                "deck.fake_command",
            );
            assert!(!v.suggestions.is_empty());

            assert_blocked(
                "deck__batch",
                json!({ "commands": [{ "id": cmd }] }),
                "deck.fake_command",
            );
        }

        assert_blocked(
            "deck__batch",
            json!({ "keepGoing": true, "commands": [] }),
            "deck.forbidden_keep_going",
        );
        assert_blocked(
            "deck__run_command",
            json!({ "command": "deck.open", "args": ["--keepGoing"] }),
            "deck.forbidden_keep_going",
        );
    }

    #[test]
    fn deck_allows_valid_calls() {
        assert_allowed(
            "deck__run_command",
            json!({ "command": "document.inspect", "params": {} }),
        );
        assert_allowed(
            "deck__batch",
            json!({ "commands": [{ "command": "slide.add", "params": {} }] }),
        );
    }

    // --- PdfCraft ---

    #[test]
    fn pdf_blocks_extract_tables_on_pdf_and_bad_args() {
        for key in ["path", "file", "input_path"] {
            assert_blocked(
                "pdf__extract_tables",
                json!({ key: "C:/docs/REPORT.PDF" }),
                "pdf.extract_tables_binary_pdf",
            );
        }
        // Non-.pdf fixture path remains allowed.
        assert_allowed(
            "pdf__extract_tables",
            json!({ "path": "ws/missing.pdf.txt" }),
        );

        assert_blocked(
            "pdf__text_extract",
            json!({ "doc": 1, "format": "plain" }),
            "pdf.text_extract_invalid_format",
        );
        assert_blocked(
            "pdf__tool_call",
            json!({ "name": "text_extract", "arguments": { "doc": 1, "format": "PLAIN" } }),
            "pdf.text_extract_invalid_format",
        );

        assert_blocked(
            "pdf__doc_info",
            json!({ "doc": 1, "include_pages": true }),
            "pdf.doc_info_include_pages",
        );
        assert_blocked(
            "pdf__tool_call",
            json!({ "name": "doc_info", "arguments": { "doc": 1, "include_pages": false } }),
            "pdf.doc_info_include_pages",
        );

        assert_blocked(
            "pdf__page_render",
            json!({ "doc": 1, "page": 1, "path": "out.png" }),
            "pdf.page_render_path_key",
        );
        assert_blocked(
            "pdf__tool_call",
            json!({ "name": "page_render", "arguments": { "doc": 1, "path": "out.png" } }),
            "pdf.page_render_path_key",
        );
    }

    #[test]
    fn pdf_allows_valid_calls() {
        assert_allowed("pdf__text_extract", json!({ "doc": 1, "format": "text" }));
        assert_allowed("pdf__text_extract", json!({ "doc": 1, "format": "html" }));
        assert_allowed(
            "pdf__tool_call",
            json!({ "name": "text_extract", "arguments": { "doc": 1, "format": "text" } }),
        );
        assert_allowed("pdf__doc_info", json!({ "doc": 1 }));
        assert_allowed(
            "pdf__page_render",
            json!({ "doc": 1, "page": 1, "dpi": 150 }),
        );
    }

    // --- PhotoCraft ---

    #[test]
    fn photo_blocks_nonexistent_tools_and_wrong_keys() {
        let v_list = assert_blocked(
            "photo__list_commands",
            json!({}),
            "photo.nonexistent_tool",
        );
        assert!(v_list.suggestions.iter().any(|s| s == "photo__command_list"));

        let v_exec = assert_blocked(
            "photo__execute",
            json!({ "id": "layer.new" }),
            "photo.nonexistent_tool",
        );
        assert!(v_exec.suggestions.iter().any(|s| s == "photo__command_run"));

        assert_blocked(
            "photo__command_run",
            json!({ "command": "layer.new" }),
            "photo.command_run_wrong_key",
        );
        assert_blocked(
            "photo__command_run",
            json!({ "cmd": "layer.new" }),
            "photo.command_run_wrong_key",
        );
    }

    #[test]
    fn photo_allows_valid_calls() {
        assert_allowed("photo__command_list", json!({}));
        assert_allowed(
            "photo__command_run",
            json!({ "id": "document.info", "params": {} }),
        );
    }

    #[test]
    fn film_blocks_hallucinated_tools_wrong_keys_and_live_traps() {
        assert_blocked(
            "film__add_subtitles",
            json!({ "srt_path": "subs.srt" }),
            "film.nonexistent_tool",
        );
        assert_blocked(
            "film__generate_storyboard",
            json!({}),
            "film.nonexistent_tool",
        );
        assert_blocked("film__probe_media", json!({}), "film.nonexistent_tool");
        assert_blocked("film__list_commands", json!({}), "film.nonexistent_tool");
        assert_blocked("film__execute", json!({}), "film.nonexistent_tool");
        assert_blocked(
            "film__command_run",
            json!({ "command": "timeline.razor" }),
            "film.command_run_wrong_key",
        );
        assert_blocked(
            "film__command_run",
            json!({ "id": "effects.apply", "params": { "effect": "color_grading" } }),
            "film.invalid_effect_color_grading",
        );
        assert_blocked(
            "film__command_run",
            json!({ "id": "graphics.template.install", "params": { "path": "title.mogrt" } }),
            "film.unsupported_mogrt_template",
        );
        assert_blocked(
            "film__command_run",
            json!({ "id": "effects.setInterpolation", "params": { "seconds": 1.5 } }),
            "film.keyframe_requires_media_time_ticks",
        );
        assert_allowed(
            "film__command_run",
            json!({ "id": "effects.apply", "params": { "effect": "lumetri" } }),
        );
        assert_allowed(
            "film__command_run",
            json!({ "id": "effects.setInterpolation", "params": { "mediaTime": 254016000000u64 } }),
        );
    }

    #[test]
    fn effect_blocks_hallucinated_tools_wrong_keys_and_invalid_time_base() {
        assert_blocked("effect__execute", json!({}), "effect.nonexistent_tool");
        assert_blocked("effect__describe", json!({}), "effect.nonexistent_tool");
        assert_blocked("effect__apply_effect", json!({}), "effect.nonexistent_tool");
        assert_blocked(
            "effect__command_run",
            json!({ "command": "comp.new" }),
            "effect.command_run_wrong_key",
        );
        assert_blocked(
            "effect__command_batch",
            json!({ "steps": [{ "command": "comp.new" }] }),
            "effect.command_batch_wrong_step_key",
        );
        assert_blocked(
            "effect__batch",
            json!({ "steps": [{ "id": "comp.new" }] }),
            "effect.batch_wrong_step_key",
        );
        assert_blocked(
            "effect__set_property",
            json!({ "layer": 1, "path": "transform/opacity", "time": 1.0, "timeBase": "frame" }),
            "effect.invalid_time_base",
        );
        assert_allowed(
            "effect__execute_command",
            json!({ "command": "comp.new", "params": { "name": "Intro" } }),
        );
        assert_allowed(
            "effect__set_property",
            json!({ "layer": 1, "path": "transform/opacity", "time": 1.0, "timeBase": "comp" }),
        );
        assert_allowed(
            "effect__batch",
            json!({ "steps": [{ "command": "comp.new", "params": { "name": "Main" } }] }),
        );
    }

    #[test]
    fn unrelated_tools_pass_through_and_suggestions_are_capped() {
        assert_allowed("file__read_chunk", json!({ "path": "notes.md" }));
        assert_allowed("doc__xlsx_audit", json!({ "path": "report.xlsx" }));
        assert_eq!(
            suggest_closest("a", &["a", "b", "c", "d", "e"], 10).len(),
            MAX_SUGGESTIONS
        );
    }
}
