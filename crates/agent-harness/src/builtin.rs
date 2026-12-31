use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

use agent_storage::{Storage, normalize_absolute_path};
use agent_types::{TaskRecord, ToolSpec};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

const DEFAULT_SCRATCH_CHUNK_BYTES: usize = 8192;
const MAX_SCRATCH_CHUNK_BYTES: usize = 16384;
const DEFAULT_FILE_CHUNK_BYTES: usize = 8192;
const INSPECT_MAX_SCAN_BYTES: usize = 1024 * 1024;
const MAX_SINGLE_LINE_BYTES: usize = 4096;
const DEFAULT_READ_LINES: usize = 100;
const MAX_READ_LINES: usize = 400;
const DEFAULT_LIST_DIR_ENTRIES: usize = 200;
const MAX_LIST_DIR_ENTRIES: usize = 500;
const MAX_WRITE_TEXT_BYTES: usize = 4 * 1024 * 1024;

pub fn scratch_tool_specs() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "scratch__read_chunk".to_string(),
        description: "Read a chunk (by byte offset or 1-based line range) of an offloaded payload file inside this job's scratch directory.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path (or filename) of the offloaded scratch file for this job"
                },
                "offset": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Byte offset to start reading from (default: 0)"
                },
                "max_bytes": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 16384,
                    "description": "Maximum bytes to return per chunk (default: 8192, max: 16384)"
                },
                "start_line": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Optional 1-based line number to read in line-range mode"
                },
                "max_lines": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 400,
                    "description": "Maximum lines to return in line-range mode (default: 100, max: 400)"
                }
            },
            "required": ["path"]
        }),
    }]
}

pub fn read_temp_slice_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "read_temp_slice".to_string(),
        description: "Read a slice (by byte offset/start + max_bytes/length or 1-based line range) of an offloaded scratch payload file for this job.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path (or filename) of the offloaded scratch file for this job"
                },
                "offset": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Byte offset to start reading from (default: 0)"
                },
                "start": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Alias for `offset`"
                },
                "max_bytes": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 16384,
                    "description": "Maximum bytes to return per slice (default: 8192, max: 16384)"
                },
                "length": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 16384,
                    "description": "Alias for `max_bytes`"
                },
                "start_line": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Optional 1-based line number to read in line-range mode"
                },
                "max_lines": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 400,
                    "description": "Maximum lines to return in line-range mode (default: 100, max: 400)"
                }
            },
            "required": ["path"]
        }),
    }
}

pub fn plan_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "commit_execution_plan".to_string(),
        description: "Commit a structured execution plan for the current task into task checkpoints.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "task_summary": {
                    "type": "string",
                    "description": "Concise summary of the task goal and execution strategy"
                },
                "steps": {
                    "type": "array",
                    "items": { "type": "string" },
                    "minItems": 1,
                    "description": "Ordered list of concrete steps to complete the task"
                },
                "target_domains": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional target application domains (e.g., word, excel, autocad, pdf)"
                }
            },
            "required": ["task_summary", "steps"]
        }),
    }
}

pub fn parse_commit_execution_plan(
    args: &Value,
) -> std::result::Result<agent_storage::ExecutionPlan, String> {
    let task_summary = args
        .get("task_summary")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing or empty `task_summary` argument".to_string())?
        .to_string();

    let raw_steps = args
        .get("steps")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "missing `steps` array argument".to_string())?;
    let mut steps = Vec::with_capacity(raw_steps.len());
    for (idx, item) in raw_steps.iter().enumerate() {
        let s = item
            .as_str()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| format!("step at index {idx} must be a non-empty string"))?;
        steps.push(s.to_string());
    }
    if steps.is_empty() {
        return Err("`steps` array must contain at least one step".to_string());
    }

    let target_domains = match args.get("target_domains") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => {
            let mut domains = Vec::with_capacity(arr.len());
            for (idx, item) in arr.iter().enumerate() {
                let d = item
                    .as_str()
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .ok_or_else(|| {
                        format!("target_domains[{idx}] must be a non-empty string")
                    })?;
                domains.push(d.to_string());
            }
            domains
        }
        Some(_) => return Err("`target_domains` must be an array of strings".to_string()),
    };

    Ok(agent_storage::ExecutionPlan {
        task_summary,
        steps,
        target_domains,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserCheckpointRequest {
    pub summary: String,
    pub intermediate_results: Vec<String>,
    pub question: Option<String>,
    pub next_step: Option<String>,
}

pub fn request_user_checkpoint_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "request_user_checkpoint".to_string(),
        description: "Pause for human review ONLY after concrete intermediate results or artifacts have been produced toward the goal (for example, a draft file, outline, extracted dataset, or first pass). Never call this before doing real work, and never use it to ask permission before calling Craft App MCP tools.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "summary": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Concise summary of the concrete intermediate work completed so far"
                },
                "intermediate_results": {
                    "type": "array",
                    "items": { "type": "string", "minLength": 1 },
                    "minItems": 1,
                    "description": "Non-empty list of concrete intermediate outputs, artifacts, or findings already produced"
                },
                "question": {
                    "type": "string",
                    "description": "Optional specific question or decision for the user to review"
                },
                "next_step": {
                    "type": "string",
                    "description": "Optional planned next step after user confirmation"
                }
            },
            "required": ["summary", "intermediate_results"]
        }),
    }
}

pub fn orchestrator_spawn_subagents_tool_spec() -> ToolSpec {
    crate::parallel_dag::orchestrator_spawn_subagents_tool_spec()
}

pub const ASK_USER_CLARIFICATION_TOOL: &str = "ask_user_clarification";
pub const MAX_CLARIFICATION_ROUNDS_PER_JOB: i64 = 2;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClarificationRequest {
    pub domain: String,
    pub reason: String,
    pub can_proceed_with_defaults: bool,
    pub questions: Vec<agent_types::ClarificationQuestion>,
}

pub fn ask_user_clarification_tool_spec() -> ToolSpec {
    ToolSpec {
        name: ASK_USER_CLARIFICATION_TOOL.to_string(),
        description: "Ask the user 1-5 structured clarifying questions BEFORE generating an ambiguous deliverable (e.g. missing dimensions, floor count, room list, audience, target file, output format). Every `required: true` question MUST include a safe `default` when `can_proceed_with_defaults` is true. Anti-nag cap: max 2 rounds per job; if user says \"bạn tự chọn hợp lý\" or defaults apply, proceed immediately and disclose assumptions. Do NOT use for security/destructive approvals or post-work review.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "domain": { "type": "string", "minLength": 1 },
                "reason": { "type": "string", "minLength": 1 },
                "can_proceed_with_defaults": { "type": "boolean" },
                "questions": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 5,
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "string", "minLength": 1 },
                            "prompt": { "type": "string", "minLength": 1 },
                            "input_type": {
                                "type": "string",
                                "enum": ["select", "multi_select", "text", "number", "boolean", "file_path"]
                            },
                            "required": { "type": "boolean" },
                            "default": {},
                            "unit": { "type": "string" },
                            "options": {
                                "type": "array",
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "value": { "type": "string" },
                                        "label": { "type": "string" }
                                    },
                                    "required": ["value", "label"]
                                }
                            },
                            "validation": {
                                "type": "object",
                                "properties": {
                                    "min": { "type": "number" },
                                    "max": { "type": "number" },
                                    "pattern": { "type": "string" }
                                }
                            }
                        },
                        "required": ["id", "prompt", "input_type", "required"]
                    }
                }
            },
            "required": ["domain", "reason", "questions"]
        }),
    }
}

pub fn parse_ask_user_clarification(
    args: &Value,
) -> std::result::Result<ClarificationRequest, String> {
    let domain = args
        .get("domain")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("general")
        .to_string();
    let reason = args
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing or empty `reason`".to_string())?
        .to_string();
    let can_proceed_with_defaults = args
        .get("can_proceed_with_defaults")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let raw_qs = args
        .get("questions")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing `questions` array".to_string())?;
    if raw_qs.is_empty() || raw_qs.len() > 5 {
        return Err(format!(
            "`questions` must contain between 1 and 5 items (got {})",
            raw_qs.len()
        ));
    }

    let mut questions = Vec::with_capacity(raw_qs.len());
    let mut seen_ids = std::collections::BTreeSet::new();
    for (idx, item) in raw_qs.iter().enumerate() {
        let q: agent_types::ClarificationQuestion = serde_json::from_value(item.clone())
            .map_err(|e| format!("questions[{idx}] invalid schema: {e}"))?;
        let qid = q.id.trim();
        if qid.is_empty() {
            return Err(format!("questions[{idx}].id must not be empty"));
        }
        if !seen_ids.insert(qid.to_string()) {
            return Err(format!("duplicate question id `{qid}`"));
        }
        if q.prompt.trim().is_empty() {
            return Err(format!("questions[{idx}].prompt must not be empty"));
        }
        if matches!(
            q.input_type,
            agent_types::ClarificationInputType::Select
                | agent_types::ClarificationInputType::MultiSelect
        ) && q.options.is_empty()
        {
            return Err(format!(
                "questions[{idx}] (`{qid}`) with select/multi_select requires non-empty `options`"
            ));
        }
        if can_proceed_with_defaults
            && q.required
            && q.default.as_ref().is_none_or(Value::is_null)
        {
            return Err(format!(
                "questions[{idx}] (`{qid}`) is required=true and must provide a non-null `default` when can_proceed_with_defaults=true"
            ));
        }
        questions.push(q);
    }

    Ok(ClarificationRequest {
        domain,
        reason,
        can_proceed_with_defaults,
        questions,
    })
}

pub fn clarification_question_signature(questions: &[agent_types::ClarificationQuestion]) -> String {
    let mut ids: Vec<String> = questions
        .iter()
        .map(|q| q.id.trim().to_ascii_lowercase())
        .collect();
    ids.sort();
    ids.join(",")
}

/// Detects Vietnamese / English user phrases delegating choices to safe defaults.
pub fn is_delegate_to_agent_defaults(text: &str) -> bool {
    let lower = text.trim().to_lowercase();
    if lower.is_empty() {
        return false;
    }
    const PHRASES: &[&str] = &[
        "bạn tự chọn",
        "ban tu chon",
        "tự chọn hợp lý",
        "tu chon hop ly",
        "tự quyết",
        "tu quyet",
        "tùy bạn",
        "tuy ban",
        "tuỳ bạn",
        "dùng mặc định",
        "dung mac dinh",
        "mặc định",
        "mac dinh",
        "ok luôn",
        "ok luon",
        "làm luôn",
        "lam luon",
        "use defaults",
        "use default",
        "auto defaults",
        "you decide",
        "up to you",
        "default",
    ];
    if PHRASES.iter().any(|p| lower.contains(p)) {
        return true;
    }
    matches!(lower.as_str(), "auto" | "skip" | "ok")
}

/// Merges provided answers with safe defaults. Returns `(answers_object, used_defaults)`.
pub fn resolve_clarification_answers(
    questions: &[agent_types::ClarificationQuestion],
    provided: Option<&Value>,
    use_defaults: bool,
    free_text: Option<&str>,
) -> (Value, bool) {
    let delegated = use_defaults || free_text.is_some_and(is_delegate_to_agent_defaults);
    let provided_obj = provided.and_then(Value::as_object);
    let mut out = serde_json::Map::new();
    let mut filled_default = false;

    for q in questions {
        if let Some(val) = provided_obj.and_then(|m| m.get(&q.id))
            && !val.is_null()
        {
            out.insert(q.id.clone(), val.clone());
        } else if let Some(def) = q.default.as_ref().filter(|v| !v.is_null()) {
            out.insert(q.id.clone(), def.clone());
            filled_default = true;
        }
    }
    if let Some(ft) = free_text.map(str::trim).filter(|s| !s.is_empty()) {
        out.insert("_free_text".to_string(), Value::String(ft.to_string()));
    }
    (Value::Object(out), delegated || filled_default)
}

pub fn format_clarification_resolved_xml(
    round_no: i64,
    used_defaults: bool,
    answers: &Value,
) -> String {
    let body = serde_json::to_string_pretty(answers).unwrap_or_else(|_| answers.to_string());
    format!(
        "<clarification_resolved round=\"{round_no}\" used_defaults=\"{used_defaults}\">\n{body}\n</clarification_resolved>\nProceed directly with the task using these confirmed answers (and disclose any defaults used)."
    )
}

pub fn parse_request_user_checkpoint(
    args: &Value,
) -> std::result::Result<UserCheckpointRequest, String> {
    let summary = args
        .get("summary")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing or empty `summary` argument".to_string())?
        .to_string();

    let raw_results = args
        .get("intermediate_results")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "missing `intermediate_results` array argument".to_string())?;
    let mut intermediate_results = Vec::with_capacity(raw_results.len());
    for (idx, item) in raw_results.iter().enumerate() {
        let entry = item
            .as_str()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| {
                format!("intermediate_results[{idx}] must be a non-empty string")
            })?;
        intermediate_results.push(entry.to_string());
    }
    if intermediate_results.is_empty() {
        return Err(
            "`intermediate_results` array must contain at least one non-empty item".to_string(),
        );
    }

    let parse_optional_str = |key: &str| -> std::result::Result<Option<String>, String> {
        match args.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(trimmed.to_string()))
                }
            }
            Some(_) => Err(format!("`{key}` must be a string")),
        }
    };

    let question = parse_optional_str("question")?;
    let next_step = parse_optional_str("next_step")?;

    Ok(UserCheckpointRequest {
        summary,
        intermediate_results,
        question,
        next_step,
    })
}

pub fn format_checkpoint_approval_summary(req: &UserCheckpointRequest) -> String {
    let mut out = format!("[INTERMEDIATE CHECKPOINT] {}", req.summary);
    if !req.intermediate_results.is_empty() {
        out.push_str("\nIntermediate results:");
        for item in &req.intermediate_results {
            out.push_str(&format!("\n- {item}"));
        }
    }
    if let Some(ref q) = req.question {
        out.push_str(&format!("\nQuestion: {q}"));
    }
    if let Some(ref next) = req.next_step {
        out.push_str(&format!("\nNext step: {next}"));
    }
    out
}

pub fn format_checkpoint_approved_result(
    req: &UserCheckpointRequest,
    reviewer_note: Option<&str>,
) -> String {
    let note = reviewer_note.map(str::trim).filter(|s| !s.is_empty());
    json!({
        "status": "approved",
        "summary": req.summary,
        "intermediate_results": req.intermediate_results,
        "reviewer_note": note,
        "instruction": "User confirmed the intermediate checkpoint. Continue toward the final goal and apply any reviewer_note guidance.",
    })
    .to_string()
}

pub fn execute_scratch_tool(
    scratch_dir: &Path,
    job_id: &str,
    tool_name: &str,
    args: &Value,
) -> std::result::Result<String, String> {
    match tool_name {
        "scratch__read_chunk" | "read_temp_slice" => {
            let raw_path = args
                .get("path")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "missing `path` argument".to_string())?;

            let job_scratch_raw = scratch_dir.join(job_id);
            fs::create_dir_all(&job_scratch_raw)
                .map_err(|e| format!("failed to access scratch dir: {e}"))?;
            let job_scratch = normalize_absolute_path(&job_scratch_raw)
                .map_err(|e| format!("failed to canonicalize scratch dir: {e}"))?;

            let candidate = Path::new(raw_path);
            let resolved = if candidate.is_absolute() {
                normalize_absolute_path(candidate)
            } else {
                normalize_absolute_path(&job_scratch.join(candidate))
            }
            .map_err(|e| format!("invalid scratch path `{raw_path}`: {e}"))?;

            if !resolved.starts_with(&job_scratch) {
                return Err(format!(
                    "sandbox violation: scratch path `{raw_path}` resolves outside `{}`",
                    job_scratch.display()
                ));
            }
            if !resolved.exists() || !resolved.is_file() {
                return Err(format!("scratch file not found: `{}`", resolved.display()));
            }

            read_file_chunk_streaming(
                &resolved,
                args,
                DEFAULT_SCRATCH_CHUNK_BYTES,
                MAX_SCRATCH_CHUNK_BYTES,
            )
        }
        other => Err(format!("unknown builtin scratch tool `{other}`")),
    }
}

pub fn file_tool_specs(max_chunk_bytes: usize) -> Vec<ToolSpec> {
    let cap = max_chunk_bytes.max(1024);
    vec![
        ToolSpec {
            name: "file__inspect".to_string(),
            description: "Inspect a file (size, binary/text status, line count, 600-char preview) or list directory entries if `path` is a directory.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Path to the file or directory to inspect"
                    },
                    "extension": {
                        "type": "string",
                        "description": "Optional extension filter when `path` is a directory"
                    },
                    "max_entries": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_LIST_DIR_ENTRIES,
                        "description": "Max directory entries to return when `path` is a directory (default: 200, max: 500)"
                    }
                },
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "file__list_dir".to_string(),
            description: "List sorted directory entries with file kinds, sizes, and extensions.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Directory path to list"
                    },
                    "extension": {
                        "type": "string",
                        "description": "Optional file extension filter (e.g. 'dwg', 'csv')"
                    },
                    "max_entries": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_LIST_DIR_ENTRIES,
                        "description": "Maximum entries to return (default: 200, max: 500)"
                    }
                },
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "file__read_chunk".to_string(),
            description: "Stream-read a chunk of a file by byte offset (UTF-8 safe) or 1-based line range.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Path to the file to read"
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Byte offset to start reading from (default: 0)"
                    },
                    "max_bytes": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": cap,
                        "description": format!("Maximum bytes to return per chunk (default: {}, max: {})", DEFAULT_FILE_CHUNK_BYTES.min(cap), cap)
                    },
                    "start_line": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Optional 1-based line number to read in line-range mode"
                    },
                    "max_lines": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_READ_LINES,
                        "description": "Maximum lines to return in line-range mode (default: 100, max: 400)"
                    }
                },
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "file__write_text".to_string(),
            description: "Write or append UTF-8 text (.txt, .md, .html, .svg, .csv, .json, .yaml, .xml, .srt) to a file inside the job workspace. When target path ends with `.docx` (append=false), Markdown content is automatically converted into a valid OOXML `.docx` archive. Other binary formats (.xlsx, .pptx, .pdf, images) are rejected — use the matching Craft MCP tool or `image__render_svg`.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Target file path (relative to workspace or absolute inside workspace)"
                    },
                    "content": {
                        "type": "string",
                        "description": "UTF-8 text content to write (max 4 MiB)"
                    },
                    "append": {
                        "type": "boolean",
                        "description": "Append instead of overwriting (default: false)"
                    }
                },
                "required": ["path", "content"]
            }),
        },
    ]
}

pub fn execute_file_tool(
    tool_name: &str,
    args: &Value,
    max_chunk_bytes: usize,
) -> std::result::Result<String, String> {
    execute_file_tool_with_workspace(None, tool_name, args, max_chunk_bytes)
}

pub fn execute_file_tool_with_workspace(
    workspace: Option<&Path>,
    tool_name: &str,
    args: &Value,
    max_chunk_bytes: usize,
) -> std::result::Result<String, String> {
    let raw_path = args
        .get("path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing `path` argument".to_string())?;
    if raw_path.contains('\0') {
        return Err(format!(
            "sandbox violation: path `{raw_path}` contains forbidden NUL byte"
        ));
    }

    let resolve_read_path = |raw: &str| -> std::result::Result<PathBuf, String> {
        let p = Path::new(raw);
        if let Some(ws) = workspace
            && !p.is_absolute()
        {
            let (ws_canon, _) = crate::policy::canonicalize_with_symlink_guard(ws)
                .map_err(|e| format!("failed to canonicalize workspace `{}`: {e}", ws.display()))?;
            let (resolved, saw_symlink) =
                crate::policy::canonicalize_with_symlink_guard(&ws_canon.join(p))
                    .map_err(|e| format!("invalid path `{raw}`: {e}"))?;
            if !resolved.starts_with(&ws_canon) {
                let kind = if saw_symlink {
                    "symlink escape"
                } else {
                    "path traversal"
                };
                return Err(format!(
                    "sandbox violation: {kind} `{raw}` resolves to `{}` outside workspace `{}`",
                    resolved.display(),
                    ws_canon.display()
                ));
            }
            return Ok(resolved);
        }
        Ok(p.to_path_buf())
    };

    match tool_name {
        "file__inspect" => {
            let path = resolve_read_path(raw_path)?;
            if !path.exists() {
                return Err(format!("path not found: `{}`", path.display()));
            }
            if path.is_dir() {
                return inspect_directory_entries(&path, args);
            }
            if !path.is_file() {
                return Err(format!("file not found: `{}`", path.display()));
            }
            inspect_file_streaming(&path, max_chunk_bytes.max(1024))
        }
        "file__list_dir" => {
            let path = resolve_read_path(raw_path)?;
            if !path.exists() {
                return Err(format!("path not found: `{}`", path.display()));
            }
            if !path.is_dir() {
                return Err(format!(
                    "not a directory: `{}` (use `file__inspect` or `file__read_chunk` for files)",
                    path.display()
                ));
            }
            inspect_directory_entries(&path, args)
        }
        "file__read_chunk" => {
            let path = resolve_read_path(raw_path)?;
            if !path.exists() {
                return Err(format!("path not found: `{}`", path.display()));
            }
            if path.is_dir() {
                return Err(format!(
                    "`{}` is a directory; use `file__list_dir` or `file__inspect` to list directory entries",
                    path.display()
                ));
            }
            if !path.is_file() {
                return Err(format!("file not found: `{}`", path.display()));
            }
            let cap = max_chunk_bytes.max(1024);
            read_file_chunk_streaming(&path, args, DEFAULT_FILE_CHUNK_BYTES.min(cap), cap)
        }
        "file__write_text" => execute_write_text(workspace, raw_path, args),
        other => Err(format!("unknown builtin file tool `{other}`")),
    }
}

/// Executes a builtin file tool while strictly jailing ALL paths (both relative and absolute)
/// inside `workspace` (or `allowed_read_dirs` for read-only operations), rejecting NUL bytes,
/// `..` traversal, and live or dangling symlink escapes.
pub fn execute_file_tool_jailed(
    workspace: &Path,
    allowed_read_dirs: &[PathBuf],
    tool_name: &str,
    args: &Value,
    max_chunk_bytes: usize,
) -> std::result::Result<String, String> {
    let raw_path = args
        .get("path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing `path` argument".to_string())?;
    if raw_path.contains('\0') {
        return Err(format!(
            "sandbox violation: path `{raw_path}` contains forbidden NUL byte"
        ));
    }

    if tool_name == "file__write_text" {
        return execute_write_text(Some(workspace), raw_path, args);
    }

    let (ws_canon, _) = crate::policy::canonicalize_with_symlink_guard(workspace)
        .map_err(|e| format!("failed to canonicalize workspace `{}`: {e}", workspace.display()))?;
    let allowed_canon: Vec<PathBuf> = allowed_read_dirs
        .iter()
        .filter_map(|d| crate::policy::canonicalize_with_symlink_guard(d).ok().map(|(p, _)| p))
        .collect();

    let p = Path::new(raw_path);
    let candidate = if p.is_absolute() {
        p.to_path_buf()
    } else {
        ws_canon.join(p)
    };
    let (resolved, saw_symlink) = crate::policy::canonicalize_with_symlink_guard(&candidate)
        .map_err(|e| format!("invalid path `{raw_path}`: {e}"))?;
    let in_ws = resolved.starts_with(&ws_canon);
    let in_allowed = allowed_canon.iter().any(|dir| resolved.starts_with(dir));
    if !in_ws && !in_allowed {
        let kind = if saw_symlink {
            "symlink escape"
        } else {
            "path outside jail"
        };
        return Err(format!(
            "sandbox violation: {kind} `{raw_path}` resolves to `{}` outside workspace `{}`",
            resolved.display(),
            ws_canon.display()
        ));
    }

    let mut jailed_args = args.clone();
    if let Some(obj) = jailed_args.as_object_mut() {
        obj.insert(
            "path".to_string(),
            Value::String(resolved.to_string_lossy().to_string()),
        );
    }
    execute_file_tool_with_workspace(Some(&ws_canon), tool_name, &jailed_args, max_chunk_bytes)
}

pub fn doc_tool_specs_for_servers(active_servers: &[String]) -> Vec<ToolSpec> {
    crate::doc_tools::doc_tool_specs_for_servers(active_servers)
}

pub fn doc_extract_text_tool_spec() -> ToolSpec {
    crate::doc_tools::doc_extract_text_tool_spec()
}

pub fn doc_markdown_to_docx_tool_spec() -> ToolSpec {
    crate::doc_tools::doc_markdown_to_docx_tool_spec()
}

pub fn doc_spec_to_xlsx_tool_spec() -> ToolSpec {
    crate::doc_tools::doc_spec_to_xlsx_tool_spec()
}

pub fn doc_outline_to_pptx_tool_spec() -> ToolSpec {
    crate::doc_tools::doc_outline_to_pptx_tool_spec()
}

pub fn doc_floorplan_to_dxf_tool_spec() -> ToolSpec {
    crate::floorplan_dxf::floorplan_to_dxf_tool_spec()
}

pub fn doc_floorplan_to_solid_tool_spec() -> ToolSpec {
    crate::floorplan_solid::floorplan_to_solid_tool_spec()
}

pub fn doc_pid_to_dxf_tool_spec() -> ToolSpec {
    crate::pid_dxf::pid_to_dxf_tool_spec()
}

pub fn doc_electrical_to_dxf_tool_spec() -> ToolSpec {
    crate::electrical_dxf::electrical_to_dxf_tool_spec()
}

pub fn doc_mechanical_to_dxf_tool_spec() -> ToolSpec {
    crate::mechanical_dxf::mechanical_to_dxf_tool_spec()
}

pub fn doc_mechanical_to_solid_tool_spec() -> ToolSpec {
    crate::mechanical_solid::mechanical_to_solid_tool_spec()
}

pub fn all_doc_tool_specs() -> Vec<ToolSpec> {
    crate::doc_tools::all_doc_tool_specs()
}

pub fn execute_doc_tool(
    tool_name: &str,
    args: &Value,
    max_bytes: usize,
) -> std::result::Result<String, String> {
    crate::doc_tools::execute_doc_tool(tool_name, args, max_bytes)
}

pub fn execute_doc_tool_with_workspace(
    workspace: Option<&Path>,
    tool_name: &str,
    args: &Value,
    max_bytes: usize,
) -> std::result::Result<String, String> {
    crate::doc_tools::execute_doc_tool_with_workspace(workspace, tool_name, args, max_bytes)
}

pub fn image_tool_specs() -> Vec<ToolSpec> {
    crate::image_tools::image_tool_specs()
}

pub fn execute_image_tool(
    workspace: Option<&Path>,
    tool_name: &str,
    args: &Value,
) -> std::result::Result<String, String> {
    crate::image_tools::execute_image_tool(workspace, tool_name, args)
}

pub fn research_tool_specs() -> Vec<ToolSpec> {
    crate::research_tools::research_tool_specs()
}

fn inspect_directory_entries(
    path: &Path,
    args: &Value,
) -> std::result::Result<String, String> {
    let ext_filter = args
        .get("extension")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let max_entries = args
        .get("max_entries")
        .and_then(|v| v.as_u64())
        .map(|n| (n as usize).clamp(1, MAX_LIST_DIR_ENTRIES))
        .unwrap_or(DEFAULT_LIST_DIR_ENTRIES);

    let read_dir = fs::read_dir(path)
        .map_err(|e| format!("failed to list directory `{}`: {e}", path.display()))?;

    let mut entries = Vec::new();
    for item in read_dir {
        let entry =
            item.map_err(|e| format!("failed to read directory entry in `{}`: {e}", path.display()))?;
        let entry_path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let meta = fs::metadata(&entry_path)
            .ok()
            .or_else(|| entry.metadata().ok());
        let is_dir = meta.as_ref().is_some_and(|m| m.is_dir()) || entry_path.is_dir();
        let kind = if is_dir { "dir" } else { "file" };
        let size_bytes = if is_dir {
            0
        } else {
            meta.as_ref().map(|m| m.len()).unwrap_or(0)
        };
        let extension = if is_dir {
            None
        } else {
            entry_path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .filter(|e| !e.is_empty())
        };

        if let Some(ref wanted_ext) = ext_filter
            && (is_dir || extension.as_deref() != Some(wanted_ext.as_str()))
        {
            continue;
        }

        entries.push((
            !is_dir,
            name.to_ascii_lowercase(),
            name,
            entry_path.to_string_lossy().to_string(),
            kind,
            size_bytes,
            extension,
        ));
    }

    entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));

    let total_entries = entries.len();
    let truncated = total_entries > max_entries;
    let json_entries: Vec<Value> = entries
        .into_iter()
        .take(max_entries)
        .map(|(_, _, name, entry_path, kind, size_bytes, extension)| {
            json!({
                "name": name,
                "path": entry_path,
                "kind": kind,
                "size_bytes": size_bytes,
                "extension": extension,
            })
        })
        .collect();
    let returned_entries = json_entries.len();

    Ok(json!({
        "path": path.to_string_lossy(),
        "is_directory": true,
        "total_entries": total_entries,
        "returned_entries": returned_entries,
        "truncated": truncated,
        "entries": json_entries,
    })
    .to_string())
}

fn execute_write_text(
    workspace: Option<&Path>,
    raw_path: &str,
    args: &Value,
) -> std::result::Result<String, String> {
    let ws = workspace
        .ok_or_else(|| "file__write_text requires an active workspace directory".to_string())?;
    if raw_path.contains('\0') {
        return Err(format!(
            "sandbox violation: path `{raw_path}` contains forbidden NUL byte"
        ));
    }
    let content = args
        .get("content")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "missing `content` string argument".to_string())?;
    if content.len() > MAX_WRITE_TEXT_BYTES {
        return Err(format!(
            "content exceeds maximum allowed size of {} bytes (got {} bytes)",
            MAX_WRITE_TEXT_BYTES,
            content.len()
        ));
    }
    let append = args.get("append").and_then(|v| v.as_bool()).unwrap_or(false);

    fs::create_dir_all(ws)
        .map_err(|e| format!("failed to access workspace `{}`: {e}", ws.display()))?;
    let (ws_canon, _) = crate::policy::canonicalize_with_symlink_guard(ws)
        .map_err(|e| format!("failed to canonicalize workspace `{}`: {e}", ws.display()))?;

    let candidate = Path::new(raw_path);
    let has_parent_dir = candidate
        .components()
        .any(|c| matches!(c, Component::ParentDir));
    let raw_target = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        ws_canon.join(candidate)
    };
    let (resolved, saw_symlink) = crate::policy::canonicalize_with_symlink_guard(&raw_target)
        .map_err(|e| format!("invalid workspace file path `{raw_path}`: {e}"))?;

    if !resolved.starts_with(&ws_canon) {
        if saw_symlink {
            return Err(format!(
                "sandbox violation: symlink escape `{raw_path}` resolves to `{}` outside workspace `{}`",
                resolved.display(),
                ws_canon.display()
            ));
        }
        return Err(format!(
            "sandbox violation: path `{raw_path}` resolves to `{}` outside workspace `{}`",
            resolved.display(),
            ws_canon.display()
        ));
    }
    if has_parent_dir && !resolved.starts_with(&ws_canon) {
        return Err(format!(
            "sandbox violation: `..` traversal outside workspace `{}` is not permitted",
            ws_canon.display()
        ));
    }
    if resolved == ws_canon || resolved.is_dir() {
        return Err(format!(
            "target path `{}` must be a file inside workspace, not a directory",
            resolved.display()
        ));
    }

    if let Some(parent) = resolved.parent() {
        let (parent_norm, parent_symlink) = crate::policy::canonicalize_with_symlink_guard(parent)
            .map_err(|e| format!("invalid parent directory for `{}`: {e}", resolved.display()))?;
        if !parent_norm.starts_with(&ws_canon) {
            let kind = if parent_symlink {
                "symlink escape"
            } else {
                "parent directory escape"
            };
            return Err(format!(
                "sandbox violation: {kind} `{}` escapes workspace `{}`",
                parent_norm.display(),
                ws_canon.display()
            ));
        }
        fs::create_dir_all(&parent_norm).map_err(|e| {
            format!(
                "failed to create parent directory `{}`: {e}",
                parent_norm.display()
            )
        })?;
        let (post_parent, post_symlink) =
            crate::policy::canonicalize_with_symlink_guard(&parent_norm)
                .map_err(|e| format!("failed to verify parent directory: {e}"))?;
        if !post_parent.starts_with(&ws_canon) {
            let kind = if post_symlink {
                "symlink escape"
            } else {
                "parent directory escape"
            };
            return Err(format!(
                "sandbox violation: {kind} `{}` resolves outside workspace `{}`",
                post_parent.display(),
                ws_canon.display()
            ));
        }
    }

    let ext = resolved
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "docx" {
        if append {
            return Err(
                "file__write_text cannot append raw text to a binary `.docx` file; overwrite with full Markdown content or use `doc__markdown_to_docx` / WordCraft MCP"
                    .to_string(),
            );
        }
        let mut opts = crate::md_to_docx::MarkdownToDocxOptions::default();
        if let Some(stem) = resolved.file_stem().and_then(|s| s.to_str()) {
            let cleaned = stem.replace(['_', '-'], " ").trim().to_string();
            if !cleaned.is_empty() {
                opts.title = Some(cleaned);
            }
        }
        let report = crate::md_to_docx::convert_markdown_to_docx(content, &resolved, &opts)?;
        return Ok(json!({
            "ok": true,
            "path": resolved.to_string_lossy(),
            "bytes_written": report.bytes_written,
            "appended": false,
            "auto_converted_from_markdown": true,
            "headings": report.headings,
            "paragraphs": report.paragraphs,
            "list_items": report.list_items,
            "tables": report.tables,
        })
        .to_string());
    }

    if matches!(
        ext.as_str(),
        "doc"
            | "xlsx"
            | "xlsm"
            | "xlsb"
            | "xls"
            | "pptx"
            | "ppt"
            | "pdf"
            | "odt"
            | "ods"
            | "odp"
            | "zip"
            | "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "gif"
            | "bmp"
    ) {
        return Err(format!(
            "file__write_text cannot write raw text to binary `.{ext}` file `{}`; write `.md`/`.csv`/`.svg` instead or use the matching Craft MCP / `image__render_svg` tool",
            resolved.display()
        ));
    }

    if append {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&resolved)
            .map_err(|e| format!("failed to open `{}` for append: {e}", resolved.display()))?;
        file.write_all(content.as_bytes())
            .map_err(|e| format!("failed to append `{}`: {e}", resolved.display()))?;
    } else {
        fs::write(&resolved, content.as_bytes())
            .map_err(|e| format!("failed to write `{}`: {e}", resolved.display()))?;
    }

    Ok(json!({
        "ok": true,
        "path": resolved.to_string_lossy(),
        "bytes_written": content.len(),
        "appended": append,
    })
    .to_string())
}

fn inspect_file_streaming(
    path: &Path,
    recommended_chunk_bytes: usize,
) -> std::result::Result<String, String> {
    let meta = fs::metadata(path)
        .map_err(|e| format!("failed to stat file `{}`: {e}", path.display()))?;
    let size_bytes = meta.len();

    let file = File::open(path)
        .map_err(|e| format!("failed to open file `{}`: {e}", path.display()))?;
    let mut buf = Vec::with_capacity((size_bytes as usize).min(INSPECT_MAX_SCAN_BYTES));
    file.take(INSPECT_MAX_SCAN_BYTES as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("failed to scan file `{}`: {e}", path.display()))?;

    let has_utf16_le_bom = buf.starts_with(&[0xFF, 0xFE]);
    let has_utf16_be_bom = buf.starts_with(&[0xFE, 0xFF]);
    let decoded_utf16 = if has_utf16_le_bom && buf.len() >= 2 {
        let units: Vec<u16> = buf[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        String::from_utf16(&units).ok()
    } else if has_utf16_be_bom && buf.len() >= 2 {
        let units: Vec<u16> = buf[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_be_bytes(c))
            .collect();
        String::from_utf16(&units).ok()
    } else {
        None
    };

    let has_nul = buf.contains(&0);
    let valid_text: Option<&str> = if let Some(ref s) = decoded_utf16 {
        Some(s.as_str())
    } else if has_nul {
        None
    } else {
        match std::str::from_utf8(&buf) {
            Ok(s) => Some(s),
            Err(e) if e.error_len().is_none() => std::str::from_utf8(&buf[..e.valid_up_to()]).ok(),
            Err(_) => None,
        }
    };

    let is_binary = valid_text.is_none();
    let lines_exact = (buf.len() as u64) >= size_bytes;
    let (scanned_lines, estimated_total_lines, preview) = match valid_text {
        Some(text) => {
            let scanned = text.lines().count();
            let est = if lines_exact {
                scanned as u64
            } else if !buf.is_empty() {
                ((scanned as f64 / buf.len() as f64) * size_bytes as f64)
                    .round()
                    .max(scanned as f64) as u64
            } else {
                0
            };
            let prev: String = text.chars().take(600).collect();
            (scanned, est, prev)
        }
        None => {
            let hex: Vec<String> = buf.iter().take(32).map(|b| format!("{b:02x}")).collect();
            (
                0usize,
                0u64,
                format!("[Binary file ({size_bytes} bytes); head hex: {}]", hex.join(" ")),
            )
        }
    };

    Ok(json!({
        "path": path.to_string_lossy(),
        "size_bytes": size_bytes,
        "is_binary": is_binary,
        "scanned_bytes": buf.len(),
        "scanned_lines": scanned_lines,
        "lines_exact": lines_exact,
        "estimated_total_lines": estimated_total_lines,
        "recommended_chunk_bytes": recommended_chunk_bytes,
        "preview": preview,
    })
    .to_string())
}

fn read_file_chunk_streaming(
    path: &Path,
    args: &Value,
    default_bytes: usize,
    max_bytes_cap: usize,
) -> std::result::Result<String, String> {
    let meta = fs::metadata(path)
        .map_err(|e| format!("failed to stat file `{}`: {e}", path.display()))?;
    let total_bytes = meta.len();

    if let Some(start_line_raw) = args.get("start_line").and_then(|v| v.as_u64()) {
        let start_line = start_line_raw.max(1) as usize;
        let max_lines = args
            .get("max_lines")
            .and_then(|v| v.as_u64())
            .map(|n| (n as usize).clamp(1, MAX_READ_LINES))
            .unwrap_or(DEFAULT_READ_LINES);
        return read_lines_streaming(path, total_bytes, start_line, max_lines);
    }

    let req_offset = args
        .get("offset")
        .or_else(|| args.get("start"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let max_bytes = args
        .get("max_bytes")
        .or_else(|| args.get("length"))
        .and_then(|v| v.as_u64())
        .map(|n| (n as usize).clamp(1, max_bytes_cap))
        .unwrap_or_else(|| default_bytes.clamp(1, max_bytes_cap));

    let start = req_offset.min(total_bytes);
    let remaining = total_bytes.saturating_sub(start) as usize;
    let to_read = remaining.min(max_bytes.max(4));

    let mut file = File::open(path)
        .map_err(|e| format!("failed to open file `{}`: {e}", path.display()))?;
    file.seek(SeekFrom::Start(start))
        .map_err(|e| format!("failed to seek file `{}`: {e}", path.display()))?;

    let mut buf = Vec::with_capacity(to_read);
    file.take(to_read as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("failed to read file `{}`: {e}", path.display()))?;

    let (actual_start, actual_end, content) = decode_utf8_chunk(start, &buf, max_bytes);
    let total_chunks = if total_bytes == 0 {
        1
    } else {
        (total_bytes as usize).div_ceil(max_bytes).max(1)
    };
    let chunk_index = if total_bytes == 0 {
        1
    } else {
        ((actual_start as usize) / max_bytes) + 1
    };
    let progress_pct = if total_bytes == 0 {
        100.0
    } else {
        ((actual_end as f64 / total_bytes as f64) * 1000.0).round() / 10.0
    };

    Ok(json!({
        "path": path.to_string_lossy(),
        "offset": actual_start,
        "next_offset": actual_end,
        "total_bytes": total_bytes,
        "eof": actual_end >= total_bytes,
        "chunk_index": chunk_index,
        "total_chunks": total_chunks,
        "progress_pct": progress_pct,
        "content": content,
    })
    .to_string())
}

fn decode_utf8_chunk(start: u64, buf: &[u8], max_bytes: usize) -> (u64, u64, String) {
    if buf.is_empty() {
        return (start, start, String::new());
    }

    let mut lead_skip = 0usize;
    if start > 0 {
        while lead_skip < buf.len().min(3) && (buf[lead_skip] & 0b1100_0000) == 0b1000_0000 {
            lead_skip += 1;
        }
    }

    let slice_full = &buf[lead_skip..];
    let capped_len = slice_full.len().min(max_bytes);
    let candidate = &slice_full[..capped_len];
    let actual_start = start + lead_skip as u64;

    match std::str::from_utf8(candidate) {
        Ok(s) => (actual_start, actual_start + candidate.len() as u64, s.to_string()),
        Err(e) if e.error_len().is_none() => {
            if e.valid_up_to() > 0 {
                let valid = &candidate[..e.valid_up_to()];
                let text = std::str::from_utf8(valid).unwrap_or_default().to_string();
                (actual_start, actual_start + valid.len() as u64, text)
            } else {
                // First char is wider than max_bytes (e.g. max_bytes < 4); advance by one char.
                match std::str::from_utf8(slice_full) {
                    Ok(full) => {
                        let first = full.chars().next().map(char::len_utf8).unwrap_or(1);
                        let valid = &slice_full[..first];
                        (
                            actual_start,
                            actual_start + first as u64,
                            std::str::from_utf8(valid).unwrap_or_default().to_string(),
                        )
                    }
                    Err(e2) if e2.valid_up_to() > 0 => {
                        let first = std::str::from_utf8(&slice_full[..e2.valid_up_to()])
                            .ok()
                            .and_then(|s| s.chars().next().map(char::len_utf8))
                            .unwrap_or(1);
                        let valid = &slice_full[..first];
                        (
                            actual_start,
                            actual_start + first as u64,
                            std::str::from_utf8(valid).unwrap_or_default().to_string(),
                        )
                    }
                    Err(_) => (
                        actual_start,
                        actual_start + candidate.len() as u64,
                        String::from_utf8_lossy(candidate).to_string(),
                    ),
                }
            }
        }
        Err(_) => (
            actual_start,
            actual_start + candidate.len() as u64,
            String::from_utf8_lossy(candidate).to_string(),
        ),
    }
}

fn read_lines_streaming(
    path: &Path,
    total_bytes: u64,
    start_line: usize,
    max_lines: usize,
) -> std::result::Result<String, String> {
    let file = File::open(path)
        .map_err(|e| format!("failed to open file `{}`: {e}", path.display()))?;
    let mut reader = BufReader::new(file);

    let mut current_line = 0usize;
    let mut bytes_cursor = 0u64;
    let mut start_offset = None;
    let mut end_offset = 0u64;
    let mut actual_end_line = start_line.saturating_sub(1);
    let mut collected = String::new();
    let target_end_line = start_line.saturating_add(max_lines).saturating_sub(1);

    loop {
        let (consumed, line_text, saw_eof) = read_bounded_line(&mut reader, MAX_SINGLE_LINE_BYTES)
            .map_err(|e| format!("failed to read file `{}`: {e}", path.display()))?;
        if consumed == 0 && saw_eof {
            break;
        }
        current_line += 1;
        if current_line == start_line {
            start_offset = Some(bytes_cursor);
        }
        bytes_cursor += consumed as u64;

        if current_line >= start_line && current_line <= target_end_line {
            collected.push_str(&line_text);
            actual_end_line = current_line;
            end_offset = bytes_cursor;
            if current_line == target_end_line {
                break;
            }
        }
        if saw_eof {
            break;
        }
    }

    let has_more = !reader
        .fill_buf()
        .map_err(|e| format!("failed to probe EOF `{}`: {e}", path.display()))?
        .is_empty();
    let eof = !has_more;

    let actual_start_offset = start_offset.unwrap_or(total_bytes);
    let actual_end_offset = if start_offset.is_some() {
        end_offset
    } else {
        total_bytes
    };

    let chunk_index = ((start_line - 1) / max_lines) + 1;
    let total_chunks = if eof {
        chunk_index
    } else if actual_end_offset > 0 {
        let avg_chunk_bytes = (actual_end_offset as f64 / chunk_index as f64).max(1.0);
        (total_bytes as f64 / avg_chunk_bytes)
            .ceil()
            .max(chunk_index as f64) as usize
    } else {
        1
    };
    let progress_pct = if total_bytes == 0 {
        100.0
    } else {
        ((actual_end_offset as f64 / total_bytes as f64) * 1000.0).round() / 10.0
    };

    Ok(json!({
        "path": path.to_string_lossy(),
        "mode": "lines",
        "start_line": start_line,
        "end_line": actual_end_line,
        "next_line": actual_end_line + 1,
        "max_lines": max_lines,
        "offset": actual_start_offset,
        "next_offset": actual_end_offset,
        "total_bytes": total_bytes,
        "eof": eof,
        "chunk_index": chunk_index,
        "total_chunks": total_chunks,
        "progress_pct": progress_pct,
        "content": collected,
    })
    .to_string())
}

fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    max_line_bytes: usize,
) -> std::io::Result<(usize, String, bool)> {
    let mut line_buf = Vec::new();
    let mut total_consumed = 0usize;
    let mut hit_newline = false;
    let mut hit_eof = false;

    loop {
        let avail = reader.fill_buf()?;
        if avail.is_empty() {
            hit_eof = true;
            break;
        }
        if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            let room = max_line_bytes.saturating_sub(line_buf.len());
            if room > 0 {
                line_buf.extend_from_slice(&avail[..take.min(room)]);
            }
            reader.consume(take);
            total_consumed += take;
            hit_newline = true;
            break;
        } else {
            let avail_len = avail.len();
            let room = max_line_bytes.saturating_sub(line_buf.len());
            if room > 0 {
                line_buf.extend_from_slice(&avail[..avail_len.min(room)]);
            }
            reader.consume(avail_len);
            total_consumed += avail_len;
        }
    }

    let truncated = total_consumed > max_line_bytes;
    let valid_end = match std::str::from_utf8(&line_buf) {
        Ok(_) => line_buf.len(),
        Err(e) if e.error_len().is_none() => e.valid_up_to(),
        Err(_) => line_buf.len(),
    };
    let mut text = String::from_utf8_lossy(&line_buf[..valid_end]).to_string();
    if truncated {
        if hit_newline {
            text.push_str("... [line truncated at 4096 bytes]\n");
        } else {
            text.push_str("... [line truncated at 4096 bytes]");
        }
    }

    Ok((total_consumed, text, hit_eof))
}

pub fn board_tool_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "board__create_task".to_string(),
            description:
                "Create a proposed task card on the Control Board for human review and assignment."
                    .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "title": {
                        "type": "string",
                        "description": "Short task title"
                    },
                    "assignee": {
                        "type": "string",
                        "description": "Suggested person or department responsible"
                    },
                    "priority": {
                        "type": "string",
                        "enum": ["low", "normal", "high", "urgent"],
                        "description": "Task priority level"
                    },
                    "due": {
                        "type": "string",
                        "description": "Optional deadline in YYYY-MM-DD or RFC3339 format"
                    },
                    "summary": {
                        "type": "string",
                        "description": "Concise summary of the task and SOP basis"
                    },
                    "attachments": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Related file names or paths"
                    }
                },
                "required": ["title", "assignee", "summary"]
            }),
        },
        ToolSpec {
            name: "board__post_update".to_string(),
            description:
                "Post a structured handoff, checkpoint, or progress update to the multi-layer Swarm Agent Board."
                    .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "kind": {
                        "type": "string",
                        "enum": ["handoff", "checkpoint", "progress"],
                        "description": "Board message kind"
                    },
                    "layer": {
                        "type": "string",
                        "enum": ["orchestrator", "wave", "worker", "evaluator"],
                        "description": "Execution layer posting the update"
                    },
                    "summary": {
                        "type": "string",
                        "description": "Concise update summary"
                    },
                    "subtask_key": {
                        "type": "string",
                        "description": "Optional subagent/subtask key"
                    },
                    "artifacts": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional verified artifact paths"
                    },
                    "next_action": {
                        "type": "string",
                        "description": "Optional next action or handoff target"
                    }
                },
                "required": ["kind", "layer", "summary"]
            }),
        },
    ]
}

pub fn execute_board_update_tool(
    storage: &Storage,
    swarm_id: &str,
    from_agent: &str,
    round: i64,
    wave_index: Option<usize>,
    args: &Value,
) -> std::result::Result<String, String> {
    let kind_str = args
        .get("kind")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing `kind` argument".to_string())?;
    let msg_kind = match kind_str {
        "handoff" => agent_types::SwarmMessageKind::Handoff,
        "checkpoint" => agent_types::SwarmMessageKind::Checkpoint,
        "progress" => agent_types::SwarmMessageKind::Progress,
        other => {
            return Err(format!(
                "invalid `kind` `{other}` (expected handoff, checkpoint, or progress)"
            ));
        }
    };

    let layer_str = args
        .get("layer")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing `layer` argument".to_string())?;
    let layer = match layer_str {
        "orchestrator" => agent_types::SwarmBoardLayer::Orchestrator,
        "wave" => agent_types::SwarmBoardLayer::Wave,
        "worker" => agent_types::SwarmBoardLayer::Worker,
        "evaluator" => agent_types::SwarmBoardLayer::Evaluator,
        other => {
            return Err(format!(
                "invalid `layer` `{other}` (expected orchestrator, wave, worker, or evaluator)"
            ));
        }
    };

    let summary = args
        .get("summary")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing `summary` argument".to_string())?;

    let subtask_key = args
        .get("subtask_key")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let artifacts: Vec<String> = match args.get("artifacts") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|x| x.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
            .collect(),
        Some(_) => return Err("`artifacts` must be an array of strings".to_string()),
    };

    let next_action = args
        .get("next_action")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let board_meta = agent_types::SwarmBoardMeta {
        layer: Some(layer),
        round: Some(round),
        wave_index,
        subtask_key,
        artifact_count: Some(artifacts.len()),
        ..Default::default()
    };

    let mut meta_val = serde_json::to_value(&board_meta)
        .map_err(|e| format!("failed to serialize board metadata: {e}"))?;
    if let Some(obj) = meta_val.as_object_mut() {
        obj.insert("artifacts".to_string(), json!(artifacts));
        if let Some(ref na) = next_action {
            obj.insert("next_action".to_string(), json!(na));
        }
    }

    let to_agent = if layer == agent_types::SwarmBoardLayer::Worker {
        "orchestrator"
    } else {
        "all"
    };

    let msg = storage
        .append_swarm_message(swarm_id, from_agent, to_agent, msg_kind, summary, Some(&meta_val))
        .map_err(|e| format!("failed to append board update: {e}"))?;

    Ok(json!({
        "message_id": msg.id,
        "kind": msg_kind.as_str(),
        "layer": layer.as_str(),
    })
    .to_string())
}

pub fn execute_board_tool(
    storage: &Storage,
    job_id: &str,
    tool_name: &str,
    args: &Value,
) -> std::result::Result<String, String> {
    match tool_name {
        "board__create_task" => {
            let title = args
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "missing `title` argument".to_string())?;
            let assignee = args
                .get("assignee")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "missing `assignee` argument".to_string())?;
            let raw_summary = args
                .get("summary")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "missing `summary` argument".to_string())?;
            let priority = args
                .get("priority")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or_else(|| Some("normal".to_string()));

            let due_raw = args.get("due").and_then(|v| v.as_str()).map(str::trim);
            let due_at = due_raw.and_then(parse_due_lenient);
            let summary = match (due_raw, due_at) {
                (Some(raw), None) if !raw.is_empty() => format!("{raw_summary} (Hạn: {raw})"),
                _ => raw_summary.to_string(),
            };

            let attachments: Vec<String> = args
                .get("attachments")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();

            let task_id = Uuid::new_v4().to_string();
            let rec = TaskRecord {
                id: task_id.clone(),
                job_id: job_id.to_string(),
                assignee: assignee.to_string(),
                title: title.to_string(),
                attachment_paths_json: serde_json::to_string(&attachments)
                    .unwrap_or_else(|_| "[]".to_string()),
                status: "proposed".to_string(),
                due_at,
                priority,
                summary: Some(summary),
                created_at: Utc::now(),
            };

            storage
                .insert_task(&rec)
                .map_err(|e| format!("failed to persist board task: {e}"))?;

            Ok(json!({
                "task_id": task_id,
                "status": "proposed",
                "assignee": assignee
            })
            .to_string())
        }
        other => Err(format!("unknown builtin board tool `{other}`")),
    }
}

fn parse_due_lenient(raw: &str) -> Option<DateTime<Utc>> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(d) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        return d
            .and_hms_opt(17, 0, 0)
            .map(|ndt| DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_types::{Job, JobStatus};
    use tempfile::TempDir;

    #[test]
    fn board_create_task_persists_proposed_task() {
        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("state.db"), &tmp.path().join("snaps")).unwrap();
        let now = Utc::now();
        storage
            .create_job(&Job {
                id: "j-board".to_string(),
                title: "Mail".to_string(),
                source: "mail".to_string(),
                flow_id: Some("mail-triage".to_string()),
                workspace: tmp.path().to_string_lossy().to_string(),
                input_path: None,
                status: JobStatus::Executing,
                tainted: true,
                messages_json: "[]".to_string(),
                active_servers_json: "[]".to_string(),
                step_count: 0,
                verify_attempts: 0,
                token_in: 0,
                token_out: 0,
                cost_usd: 0.0,
                last_error: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        let out = execute_board_tool(
            &storage,
            "j-board",
            "board__create_task",
            &json!({
                "title": "Báo giá ABC",
                "assignee": "Phòng Kinh doanh",
                "priority": "high",
                "due": "2026-12-15",
                "summary": "Khách hỏi báo giá",
                "attachments": ["rfq.pdf"]
            }),
        )
        .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["status"], "proposed");

        let tasks = storage.list_tasks("j-board").unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].assignee, "Phòng Kinh doanh");
        assert!(tasks[0].due_at.is_some());
    }

    #[test]
    fn board_post_update_validates_and_persists_layered_message() {
        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("state.db"), &tmp.path().join("snaps")).unwrap();
        let now = Utc::now();
        storage
            .create_job(&Job {
                id: "j-upd".to_string(),
                title: "Swarm".to_string(),
                source: "swarm".to_string(),
                flow_id: None,
                workspace: tmp.path().to_string_lossy().to_string(),
                input_path: None,
                status: JobStatus::Executing,
                tainted: false,
                messages_json: "[]".to_string(),
                active_servers_json: "[]".to_string(),
                step_count: 0,
                verify_attempts: 0,
                token_in: 0,
                token_out: 0,
                cost_usd: 0.0,
                last_error: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        storage
            .create_swarm_run(&agent_types::SwarmRun {
                id: "sw-upd".to_string(),
                job_id: "j-upd".to_string(),
                user_prompt: "Test".to_string(),
                goal: "Test".to_string(),
                status: agent_types::SwarmStatus::Executing,
                plan: None,
                selected_skills: Vec::new(),
                rework_round: 0,
                max_rework_rounds: 2,
                evaluation_score: None,
                evaluation_summary: None,
                final_output: None,
                token_in: 0,
                token_out: 0,
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        let specs = board_tool_specs();
        assert!(specs.iter().any(|s| s.name == "board__post_update"));

        let res_str = execute_board_update_tool(
            &storage,
            "sw-upd",
            "analyst",
            1,
            Some(0),
            &json!({
                "kind": "handoff",
                "layer": "worker",
                "summary": "Extracted table metrics",
                "subtask_key": "analyst",
                "artifacts": ["D:\\ws\\metrics.csv"],
                "next_action": "publisher"
            }),
        )
        .unwrap();
        let res: Value = serde_json::from_str(&res_str).unwrap();
        assert!(res["message_id"].is_i64());
        assert_eq!(res["kind"], "handoff");
        assert_eq!(res["layer"], "worker");

        let msgs = storage.list_swarm_messages("sw-upd").unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].kind, agent_types::SwarmMessageKind::Handoff);
        assert_eq!(msgs[0].to_agent, "orchestrator");
        let meta = msgs[0].metadata.as_ref().unwrap();
        assert_eq!(meta["layer"], "worker");
        assert_eq!(meta["round"], 1);
        assert_eq!(meta["waveIndex"], 0);
        assert_eq!(meta["subtaskKey"], "analyst");
        assert_eq!(meta["artifactCount"], 1);
        assert_eq!(meta["artifacts"], json!(["D:\\ws\\metrics.csv"]));
        assert_eq!(meta["next_action"], "publisher");

        // Reject invalid kind/layer/empty summary
        assert!(
            execute_board_update_tool(
                &storage,
                "sw-upd",
                "analyst",
                0,
                None,
                &json!({ "kind": "invalid", "layer": "worker", "summary": "x" }),
            )
            .is_err()
        );
        assert!(
            execute_board_update_tool(
                &storage,
                "sw-upd",
                "analyst",
                0,
                None,
                &json!({ "kind": "progress", "layer": "session", "summary": "x" }),
            )
            .is_err()
        );
        assert!(
            execute_board_update_tool(
                &storage,
                "sw-upd",
                "analyst",
                0,
                None,
                &json!({ "kind": "checkpoint", "layer": "wave", "summary": "   " }),
            )
            .is_err()
        );
    }

    #[test]
    fn scratch_read_chunk_paginates_utf8_and_blocks_traversal() {
        let tmp = TempDir::new().unwrap();
        let scratch_root = tmp.path().join("scratch");
        let job_dir = scratch_root.join("job-1");
        fs::create_dir_all(&job_dir).unwrap();
        let target = job_dir.join("step_3.json");
        fs::write(&target, "Xin chào thế giới! 0123456789ABCDEF").unwrap();

        let outside = tmp.path().join("secret.txt");
        fs::write(&outside, "top-secret").unwrap();

        // First chunk using relative filename
        let c1 = execute_scratch_tool(
            &scratch_root,
            "job-1",
            "scratch__read_chunk",
            &json!({ "path": "step_3.json", "offset": 0, "max_bytes": 16 }),
        )
        .unwrap();
        let v1: Value = serde_json::from_str(&c1).unwrap();
        assert_eq!(v1["eof"], false);
        let next = v1["next_offset"].as_u64().unwrap();

        // Second chunk using absolute path
        let c2 = execute_scratch_tool(
            &scratch_root,
            "job-1",
            "scratch__read_chunk",
            &json!({ "path": target.to_string_lossy(), "offset": next, "max_bytes": 1024 }),
        )
        .unwrap();
        let v2: Value = serde_json::from_str(&c2).unwrap();
        assert_eq!(v2["eof"], true);
        let combined = format!(
            "{}{}",
            v1["content"].as_str().unwrap(),
            v2["content"].as_str().unwrap()
        );
        assert_eq!(combined, "Xin chào thế giới! 0123456789ABCDEF");

        // Reject traversal & external paths
        assert!(
            execute_scratch_tool(
                &scratch_root,
                "job-1",
                "scratch__read_chunk",
                &json!({ "path": "../secret.txt" }),
            )
            .is_err()
        );
        assert!(
            execute_scratch_tool(
                &scratch_root,
                "job-1",
                "scratch__read_chunk",
                &json!({ "path": outside.to_string_lossy() }),
            )
            .is_err()
        );
    }

    #[test]
    fn scratch_read_chunk_supports_line_range_and_progress_metadata() {
        let tmp = TempDir::new().unwrap();
        let scratch_root = tmp.path().join("scratch");
        let job_dir = scratch_root.join("job-lines");
        fs::create_dir_all(&job_dir).unwrap();
        let content: String = (1..=10).map(|i| format!("Dòng số {i}\n")).collect();
        fs::write(job_dir.join("out.txt"), &content).unwrap();

        let r1 = execute_scratch_tool(
            &scratch_root,
            "job-lines",
            "scratch__read_chunk",
            &json!({ "path": "out.txt", "start_line": 1, "max_lines": 4 }),
        )
        .unwrap();
        let v1: Value = serde_json::from_str(&r1).unwrap();
        assert_eq!(v1["start_line"], 1);
        assert_eq!(v1["end_line"], 4);
        assert_eq!(v1["next_line"], 5);
        assert_eq!(v1["eof"], false);
        assert_eq!(v1["chunk_index"], 1);
        assert!(v1["total_chunks"].as_u64().unwrap() >= 2);
        assert!(v1["progress_pct"].as_f64().unwrap() > 0.0);
        assert!(v1["content"].as_str().unwrap().contains("Dòng số 4"));

        let r2 = execute_scratch_tool(
            &scratch_root,
            "job-lines",
            "scratch__read_chunk",
            &json!({ "path": "out.txt", "start_line": 5, "max_lines": 10 }),
        )
        .unwrap();
        let v2: Value = serde_json::from_str(&r2).unwrap();
        assert_eq!(v2["eof"], true);
        assert_eq!(v2["progress_pct"], 100.0);
        assert!(v2["content"].as_str().unwrap().contains("Dòng số 10"));
    }

    #[test]
    fn file_inspect_and_read_chunk_handle_utf8_binary_and_long_lines() {
        let tmp = TempDir::new().unwrap();
        let text_file = tmp.path().join("doc.txt");
        let mut text = String::new();
        for i in 1..=25 {
            text.push_str(&format!("Line {i}: Xin chào Việt Nam — dữ liệu mẫu\n"));
        }
        fs::write(&text_file, &text).unwrap();

        let specs = file_tool_specs(16384);
        assert_eq!(specs.len(), 4);
        assert!(specs.iter().any(|s| s.name == "file__inspect"));
        assert!(specs.iter().any(|s| s.name == "file__list_dir"));
        assert!(specs.iter().any(|s| s.name == "file__read_chunk"));
        assert!(specs.iter().any(|s| s.name == "file__write_text"));

        let insp = execute_file_tool(
            "file__inspect",
            &json!({ "path": text_file.to_string_lossy() }),
            16384,
        )
        .unwrap();
        let iv: Value = serde_json::from_str(&insp).unwrap();
        assert_eq!(iv["is_binary"], false);
        assert_eq!(iv["scanned_lines"], 25);
        assert_eq!(iv["lines_exact"], true);
        assert!(iv["preview"].as_str().unwrap().contains("Xin chào Việt Nam"));

        // Binary detection
        let bin_file = tmp.path().join("blob.bin");
        fs::write(&bin_file, b"\x00\x01\x02\xFF\xFE").unwrap();
        let bin_insp = execute_file_tool(
            "file__inspect",
            &json!({ "path": bin_file.to_string_lossy() }),
            16384,
        )
        .unwrap();
        let bv: Value = serde_json::from_str(&bin_insp).unwrap();
        assert_eq!(bv["is_binary"], true);

        // Byte-offset UTF-8 safe roundtrip
        let mut rebuilt = String::new();
        let mut offset = 0u64;
        loop {
            let res = execute_file_tool(
                "file__read_chunk",
                &json!({ "path": text_file.to_string_lossy(), "offset": offset, "max_bytes": 64 }),
                16384,
            )
            .unwrap();
            let v: Value = serde_json::from_str(&res).unwrap();
            rebuilt.push_str(v["content"].as_str().unwrap());
            offset = v["next_offset"].as_u64().unwrap();
            if v["eof"].as_bool().unwrap() {
                break;
            }
        }
        assert_eq!(rebuilt, text);

        // Long single line capped at 4096 bytes in line mode
        let long_line_file = tmp.path().join("huge_line.txt");
        let huge = format!("{}\nsecond line\n", "A".repeat(9000));
        fs::write(&long_line_file, huge).unwrap();
        let lr = execute_file_tool(
            "file__read_chunk",
            &json!({ "path": long_line_file.to_string_lossy(), "start_line": 1, "max_lines": 2 }),
            16384,
        )
        .unwrap();
        let lv: Value = serde_json::from_str(&lr).unwrap();
        let content_str = lv["content"].as_str().unwrap();
        assert!(content_str.contains("line truncated at 4096 bytes"));
        assert!(content_str.contains("second line"));
    }

    #[test]
    fn read_temp_slice_supports_aliases_and_commit_execution_plan_parses_cleanly() {
        let tmp = TempDir::new().unwrap();
        let scratch_root = tmp.path().join("scratch");
        let job_dir = scratch_root.join("job-alias");
        fs::create_dir_all(&job_dir).unwrap();
        fs::write(job_dir.join("step_1.txt"), "0123456789ABCDEF").unwrap();

        let out = execute_scratch_tool(
            &scratch_root,
            "job-alias",
            "read_temp_slice",
            &json!({ "path": "step_1.txt", "start": 4, "length": 6 }),
        )
        .unwrap();
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["offset"], 4);
        assert_eq!(parsed["next_offset"], 10);
        assert_eq!(parsed["content"], "456789");

        // Traversal blocked for read_temp_slice too
        assert!(
            execute_scratch_tool(
                &scratch_root,
                "job-alias",
                "read_temp_slice",
                &json!({ "path": "../outside.txt" }),
            )
            .is_err()
        );

        let spec = plan_tool_spec();
        assert_eq!(spec.name, "commit_execution_plan");
        assert_eq!(spec.input_schema["type"], "object");
        assert_eq!(spec.input_schema["required"], json!(["task_summary", "steps"]));
        assert!(spec.input_schema["properties"]["task_summary"].is_object());
        assert!(spec.input_schema["properties"]["steps"].is_object());
        assert!(spec.input_schema["properties"]["target_domains"].is_object());

        let plan = parse_commit_execution_plan(&json!({
            "task_summary": "Audit PDF and update workbook",
            "steps": ["Extract PDF table", "Update Excel totals"],
            "target_domains": ["pdf", "excel"]
        }))
        .unwrap();
        assert_eq!(plan.task_summary, "Audit PDF and update workbook");
        assert_eq!(plan.steps.len(), 2);
        assert_eq!(plan.target_domains, vec!["pdf", "excel"]);

        let plan_no_domains = parse_commit_execution_plan(&json!({
            "task_summary": "Quick summary",
            "steps": ["Read input"]
        }))
        .unwrap();
        assert!(plan_no_domains.target_domains.is_empty());

        assert!(parse_commit_execution_plan(&json!({ "task_summary": "", "steps": ["a"] })).is_err());
        assert!(parse_commit_execution_plan(&json!({ "task_summary": "ok", "steps": [] })).is_err());
    }

    #[test]
    fn file_inspect_dir_and_list_dir_filter_and_sort_entries() {
        let tmp = TempDir::new().unwrap();
        let sub = tmp.path().join("drawings");
        fs::create_dir_all(&sub).unwrap();
        fs::write(tmp.path().join("plan_b.dwg"), b"DWG123").unwrap();
        fs::write(tmp.path().join("plan_a.DWG"), b"DWG1").unwrap();
        fs::write(tmp.path().join("notes.md"), "hello").unwrap();

        // file__inspect on directory delegates cleanly to directory listing
        let insp = execute_file_tool(
            "file__inspect",
            &json!({ "path": tmp.path().to_string_lossy() }),
            16384,
        )
        .unwrap();
        let iv: Value = serde_json::from_str(&insp).unwrap();
        assert_eq!(iv["is_directory"], true);
        assert_eq!(iv["total_entries"], 4);
        assert_eq!(iv["returned_entries"], 4);
        assert_eq!(iv["truncated"], false);
        let entries = iv["entries"].as_array().unwrap();
        assert_eq!(entries[0]["name"], "drawings");
        assert_eq!(entries[0]["kind"], "dir");
        assert_eq!(entries[1]["name"], "notes.md");

        // file__list_dir with extension filter (case-insensitive)
        let filtered = execute_file_tool(
            "file__list_dir",
            &json!({ "path": tmp.path().to_string_lossy(), "extension": ".dwg" }),
            16384,
        )
        .unwrap();
        let fv: Value = serde_json::from_str(&filtered).unwrap();
        assert_eq!(fv["total_entries"], 2);
        assert_eq!(fv["entries"][0]["name"], "plan_a.DWG");
        assert_eq!(fv["entries"][0]["extension"], "dwg");
        assert_eq!(fv["entries"][1]["name"], "plan_b.dwg");

        // file__read_chunk on directory returns helpful guidance
        let chunk_err = execute_file_tool(
            "file__read_chunk",
            &json!({ "path": tmp.path().to_string_lossy() }),
            16384,
        )
        .unwrap_err();
        assert!(chunk_err.contains("file__list_dir"));

        // Non-existent path returns clear error
        let missing_err = execute_file_tool(
            "file__list_dir",
            &json!({ "path": tmp.path().join("missing_dir").to_string_lossy() }),
            16384,
        )
        .unwrap_err();
        assert!(missing_err.contains("path not found"));
    }

    #[test]
    fn file_write_text_writes_appends_and_enforces_workspace_sandbox() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&outside).unwrap();

        // Relative path creates nested parent dir inside workspace
        let w1 = execute_file_tool_with_workspace(
            Some(&ws),
            "file__write_text",
            &json!({
                "path": "reports/qto_summary.csv",
                "content": "item,qty\nBeam,4\n"
            }),
            16384,
        )
        .unwrap();
        let v1: Value = serde_json::from_str(&w1).unwrap();
        assert_eq!(v1["ok"], true);
        assert_eq!(v1["appended"], false);
        assert_eq!(
            fs::read_to_string(ws.join("reports").join("qto_summary.csv")).unwrap(),
            "item,qty\nBeam,4\n"
        );

        // Absolute path inside workspace + append mode
        let abs_target = ws.join("reports").join("qto_summary.csv");
        let w2 = execute_file_tool_with_workspace(
            Some(&ws),
            "file__write_text",
            &json!({
                "path": abs_target.to_string_lossy(),
                "content": "Column,8\n",
                "append": true
            }),
            16384,
        )
        .unwrap();
        let v2: Value = serde_json::from_str(&w2).unwrap();
        assert_eq!(v2["ok"], true);
        assert_eq!(v2["appended"], true);
        assert_eq!(
            fs::read_to_string(&abs_target).unwrap(),
            "item,qty\nBeam,4\nColumn,8\n"
        );

        // Reject traversal & absolute escape outside workspace
        assert!(
            execute_file_tool_with_workspace(
                Some(&ws),
                "file__write_text",
                &json!({ "path": "../escape.txt", "content": "nope" }),
                16384,
            )
            .is_err()
        );
        assert!(
            execute_file_tool_with_workspace(
                Some(&ws),
                "file__write_text",
                &json!({ "path": outside.join("escape.txt").to_string_lossy(), "content": "nope" }),
                16384,
            )
            .is_err()
        );
        // Reject when workspace is None
        assert!(
            execute_file_tool(
                "file__write_text",
                &json!({ "path": "x.txt", "content": "nope" }),
                16384,
            )
            .is_err()
        );
    }

    #[test]
    fn file_write_text_auto_converts_docx_and_rejects_other_binary_exts() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();

        let md = "# Báo cáo kinh tế\n\nNội dung phân tích mẫu.\n\n| Chỉ tiêu | Giá trị |\n| --- | --- |\n| GDP | 6.5% |\n";
        let res_str = execute_file_tool_with_workspace(
            Some(&ws),
            "file__write_text",
            &json!({ "path": "Bao_cao.docx", "content": md }),
            16384,
        )
        .unwrap();
        let res: Value = serde_json::from_str(&res_str).unwrap();
        assert_eq!(res["ok"], true);
        assert_eq!(res["auto_converted_from_markdown"], true);
        assert_eq!(res["appended"], false);

        let docx_path = ws.join("Bao_cao.docx");
        let bytes = fs::read(&docx_path).unwrap();
        assert!(
            bytes.starts_with(b"PK\x03\x04"),
            "auto-converted .docx must be a valid ZIP/OOXML container"
        );
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(&bytes)).unwrap();
        assert!(archive.by_name("[Content_Types].xml").is_ok());
        let mut doc_xml = String::new();
        archive
            .by_name("word/document.xml")
            .unwrap()
            .read_to_string(&mut doc_xml)
            .unwrap();
        assert!(doc_xml.contains("Báo cáo kinh tế"));
        assert!(doc_xml.contains("GDP"));

        // Append to .docx must be rejected
        assert!(
            execute_file_tool_with_workspace(
                Some(&ws),
                "file__write_text",
                &json!({ "path": "Bao_cao.docx", "content": "more", "append": true }),
                16384,
            )
            .is_err()
        );

        // Other binary formats must be rejected without creating corrupt files
        for bad in ["sheet.xlsx", "slides.pptx", "doc.pdf", "chart.png"] {
            assert!(
                execute_file_tool_with_workspace(
                    Some(&ws),
                    "file__write_text",
                    &json!({ "path": bad, "content": "raw text" }),
                    16384,
                )
                .is_err(),
                "expected error for binary extension {bad}"
            );
            assert!(!ws.join(bad).exists(), "{bad} must not be created");
        }
    }

    #[test]
    fn request_user_checkpoint_spec_parsing_and_formatting() {
        let spec = request_user_checkpoint_tool_spec();
        assert_eq!(spec.name, "request_user_checkpoint");
        assert!(spec.description.contains("ONLY after concrete intermediate results"));
        assert!(spec.description.contains("Craft App MCP"));
        assert_eq!(
            spec.input_schema["required"],
            json!(["summary", "intermediate_results"])
        );
        assert_eq!(spec.input_schema["properties"]["intermediate_results"]["minItems"], 1);

        // Valid full request
        let parsed = parse_request_user_checkpoint(&json!({
            "summary": "  Drafted Q3 financial summary workbook  ",
            "intermediate_results": ["  draft_q3.xlsx  ", "summary_notes.md"],
            "question": "  Should we include APAC breakdown in sheet 2? ",
            "next_step": "Generate final executive deck"
        }))
        .unwrap();
        assert_eq!(parsed.summary, "Drafted Q3 financial summary workbook");
        assert_eq!(
            parsed.intermediate_results,
            vec!["draft_q3.xlsx", "summary_notes.md"]
        );
        assert_eq!(
            parsed.question.as_deref(),
            Some("Should we include APAC breakdown in sheet 2?")
        );
        assert_eq!(
            parsed.next_step.as_deref(),
            Some("Generate final executive deck")
        );

        let summary = format_checkpoint_approval_summary(&parsed);
        assert!(summary.starts_with("[INTERMEDIATE CHECKPOINT] Drafted Q3 financial summary workbook"));
        assert!(summary.contains("\n- draft_q3.xlsx\n- summary_notes.md"));
        assert!(summary.contains("Question: Should we include APAC breakdown in sheet 2?"));
        assert!(summary.contains("Next step: Generate final executive deck"));

        // Formatting approved result with and without reviewer_note
        let approved_with_note: Value = serde_json::from_str(&format_checkpoint_approved_result(
            &parsed,
            Some("  Include APAC on sheet 2  "),
        ))
        .unwrap();
        assert_eq!(approved_with_note["status"], "approved");
        assert_eq!(
            approved_with_note["summary"],
            "Drafted Q3 financial summary workbook"
        );
        assert_eq!(
            approved_with_note["intermediate_results"],
            json!(["draft_q3.xlsx", "summary_notes.md"])
        );
        assert_eq!(
            approved_with_note["reviewer_note"],
            "Include APAC on sheet 2"
        );
        assert_eq!(
            approved_with_note["instruction"],
            "User confirmed the intermediate checkpoint. Continue toward the final goal and apply any reviewer_note guidance."
        );

        let approved_without_note: Value =
            serde_json::from_str(&format_checkpoint_approved_result(&parsed, None)).unwrap();
        assert_eq!(approved_without_note["status"], "approved");
        assert!(approved_without_note["reviewer_note"].is_null());

        let approved_blank_note: Value =
            serde_json::from_str(&format_checkpoint_approved_result(&parsed, Some("   "))).unwrap();
        assert!(approved_blank_note["reviewer_note"].is_null());

        // Reject missing/empty summary or missing/empty/blank intermediate_results
        assert!(
            parse_request_user_checkpoint(&json!({
                "intermediate_results": ["a.docx"]
            }))
            .is_err()
        );
        assert!(
            parse_request_user_checkpoint(&json!({
                "summary": "   ",
                "intermediate_results": ["a.docx"]
            }))
            .is_err()
        );
        assert!(
            parse_request_user_checkpoint(&json!({
                "summary": "Done step 1"
            }))
            .is_err()
        );
        assert!(
            parse_request_user_checkpoint(&json!({
                "summary": "Done step 1",
                "intermediate_results": []
            }))
            .is_err()
        );
        assert!(
            parse_request_user_checkpoint(&json!({
                "summary": "Done step 1",
                "intermediate_results": ["a.docx", "   "]
            }))
            .is_err()
        );
    }
}
