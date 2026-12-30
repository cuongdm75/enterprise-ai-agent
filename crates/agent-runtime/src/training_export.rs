//! Offline JSONL training-trace exporter with strict QA filtering and deterministic PII/secret anonymization.
//!
//! Reads existing `Storage` tables (`jobs`, `job_steps`, `swarm_runs`, `swarm_messages`) without
//! introducing any new SQLite tables or indexes and without requiring Ollama or network access.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use agent_harness::skills::fold_vietnamese_ascii;
use agent_storage::Storage;
use agent_types::{Step, SwarmMessageKind};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

const DEFAULT_MIN_SCORE: u32 = 75;

const FAILED_STEP_STATUSES: &[&str] = &[
    "failed",
    "rejected",
    "sandbox_denied",
    "validation_error",
    "command_guard_blocked",
    "tool_error",
    "mcp_error",
    "policy_denied",
    "error",
];

const ENV_SECRET_KEYS: &[&str] = &[
    "OLLAMA_API_KEY",
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "GEMINI_API_KEY",
    "API_KEY",
];

const REDACTED_SECRET: &str = "<REDACTED_SECRET>";
const REDACTED_USER_PATH: &str = "<USER_PATH>";

fn default_min_score() -> u32 {
    DEFAULT_MIN_SCORE
}

fn default_true() -> bool {
    true
}

/// Options controlling [`export_training_data_from_storage`] and `AgentRuntime::export_training_data`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrainingExportOptions {
    pub output_path: PathBuf,
    #[serde(default = "default_min_score")]
    pub min_score: u32,
    #[serde(default = "default_true")]
    pub include_jobs: bool,
    #[serde(default = "default_true")]
    pub include_swarms: bool,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub dry_run: bool,
}

impl Default for TrainingExportOptions {
    fn default() -> Self {
        Self {
            output_path: PathBuf::from("training_data.jsonl"),
            min_score: DEFAULT_MIN_SCORE,
            include_jobs: true,
            include_swarms: true,
            limit: None,
            dry_run: false,
        }
    }
}

/// Summary report returned after exporting (or dry-running) training data.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TrainingExportReport {
    pub exported_records: usize,
    pub skipped_failed_qa: usize,
    pub skipped_placeholder_leak: usize,
    pub skipped_no_tool_calls: usize,
    pub redactions_applied: usize,
    pub output_path: String,
    pub dry_run: bool,
}

/// Metadata attached to every exported JSONL training trace.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TrainingRecordMetadata {
    pub source: String,
    pub record_id: String,
    pub effective_model: Option<String>,
    pub evaluation_score: Option<i64>,
    pub tool_calls_count: usize,
}

/// Single JSONL line emitted for fine-tuning / evaluation datasets.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrainingRecord {
    pub messages: Vec<Value>,
    pub tools: Vec<Value>,
    pub metadata: TrainingRecordMetadata,
}

/// Deterministic per-record anonymizer for secrets, PII, internal IPs, and personal paths.
#[derive(Debug, Default, Clone)]
pub struct Anonymizer {
    emails: HashMap<String, String>,
    phones: HashMap<String, String>,
    internal_ips: HashMap<String, String>,
    redactions_applied: usize,
}

impl Anonymizer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn redactions_applied(&self) -> usize {
        self.redactions_applied
    }

    /// Anonymize a string in place using deterministic per-record placeholders.
    pub fn redact_text(&mut self, input: &str) -> String {
        let mut current = redact_secrets(input, &mut self.redactions_applied);
        current = redact_personal_paths(&current, &mut self.redactions_applied);
        current = self.redact_emails(&current);
        current = self.redact_internal_ips(&current);
        current = self.redact_phones(&current);
        current
    }

    /// Recursively anonymize every string value inside a JSON value.
    pub fn redact_value(&mut self, value: &Value) -> Value {
        match value {
            Value::String(s) => Value::String(self.redact_text(s)),
            Value::Array(items) => Value::Array(items.iter().map(|v| self.redact_value(v)).collect()),
            Value::Object(map) => {
                let mut out = serde_json::Map::with_capacity(map.len());
                for (k, v) in map {
                    out.insert(k.clone(), self.redact_value(v));
                }
                Value::Object(out)
            }
            other => other.clone(),
        }
    }

    fn placeholder_for_email(&mut self, raw: &str) -> String {
        let key = raw.to_ascii_lowercase();
        if let Some(existing) = self.emails.get(&key) {
            return existing.clone();
        }
        let next_idx = self.emails.len() + 1;
        let label = format!("<EMAIL_{next_idx}>");
        self.emails.insert(key, label.clone());
        label
    }

    fn placeholder_for_phone(&mut self, raw: &str) -> String {
        let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
        if let Some(existing) = self.phones.get(&digits) {
            return existing.clone();
        }
        let next_idx = self.phones.len() + 1;
        let label = format!("<PHONE_{next_idx}>");
        self.phones.insert(digits, label.clone());
        label
    }

    fn placeholder_for_ip(&mut self, raw: &str) -> String {
        if let Some(existing) = self.internal_ips.get(raw) {
            return existing.clone();
        }
        let next_idx = self.internal_ips.len() + 1;
        let label = format!("<INTERNAL_IP_{next_idx}>");
        self.internal_ips.insert(raw.to_string(), label.clone());
        label
    }

    fn redact_emails(&mut self, input: &str) -> String {
        let bytes = input.as_bytes();
        let len = bytes.len();
        let mut out = String::with_capacity(len);
        let mut i = 0;

        while i < len {
            if let Some(end) = match_email_at(bytes, i) {
                let matched = &input[i..end];
                let placeholder = self.placeholder_for_email(matched);
                out.push_str(&placeholder);
                self.redactions_applied += 1;
                i = end;
            } else if let Some(ch) = input[i..].chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            } else {
                break;
            }
        }
        out
    }

    fn redact_internal_ips(&mut self, input: &str) -> String {
        let bytes = input.as_bytes();
        let len = bytes.len();
        let mut out = String::with_capacity(len);
        let mut i = 0;

        while i < len {
            if let Some(end) = match_internal_ipv4_at(bytes, i) {
                let matched = &input[i..end];
                let placeholder = self.placeholder_for_ip(matched);
                out.push_str(&placeholder);
                self.redactions_applied += 1;
                i = end;
            } else if let Some(ch) = input[i..].chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            } else {
                break;
            }
        }
        out
    }

    fn redact_phones(&mut self, input: &str) -> String {
        let bytes = input.as_bytes();
        let len = bytes.len();
        let mut out = String::with_capacity(len);
        let mut i = 0;

        while i < len {
            if let Some(end) = match_phone_at(bytes, i) {
                let matched = &input[i..end];
                let placeholder = self.placeholder_for_phone(matched);
                out.push_str(&placeholder);
                self.redactions_applied += 1;
                i = end;
            } else if let Some(ch) = input[i..].chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            } else {
                break;
            }
        }
        out
    }
}

/// Anonymize a single text string using a fresh [`Anonymizer`].
pub fn anonymize_training_text(input: &str) -> (String, usize) {
    let mut anon = Anonymizer::new();
    let redacted = anon.redact_text(input);
    (redacted, anon.redactions_applied())
}

/// Recursively anonymize a JSON value using a fresh [`Anonymizer`].
pub fn anonymize_training_value(value: &Value) -> (Value, usize) {
    let mut anon = Anonymizer::new();
    let redacted = anon.redact_value(value);
    (redacted, anon.redactions_applied())
}

/// Detect unresolved template/placeholder leaks in text.
///
/// Matches:
/// - `[TBD]`, `[Giá]`, `[gia]` (case-insensitive / Vietnamese folded)
/// - non-empty `<<...>>` and `{{...}}`
/// - `DD/MM/YYYY` (case-insensitive)
/// - `"chưa có dữ liệu công bố"` (case-insensitive / Vietnamese folded)
/// - bare whole-word `TODO` or `TBD`
pub fn contains_placeholder_leak(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }

    let folded = fold_vietnamese_ascii(text);
    if folded.contains("[tbd]")
        || folded.contains("[gia]")
        || folded.contains("dd/mm/yyyy")
        || folded.contains("chua co du lieu cong bo")
    {
        return true;
    }

    if has_non_empty_delimited(text, "<<", ">>", &['<', '>', '\n', '\r'])
        || has_non_empty_delimited(text, "{{", "}}", &['{', '}', '\n', '\r'])
    {
        return true;
    }

    contains_whole_word_exact(text, "TODO") || contains_whole_word_exact(text, "TBD")
}

/// Export QA-filtered, anonymized JSONL training records directly from `Storage`.
pub fn export_training_data_from_storage(
    storage: &Storage,
    opts: TrainingExportOptions,
) -> Result<TrainingExportReport> {
    let mut report = TrainingExportReport {
        exported_records: 0,
        skipped_failed_qa: 0,
        skipped_placeholder_leak: 0,
        skipped_no_tool_calls: 0,
        redactions_applied: 0,
        output_path: opts.output_path.to_string_lossy().to_string(),
        dry_run: opts.dry_run,
    };

    let limit_reached = |count: usize| opts.limit.is_some_and(|max| count >= max);

    let swarm_job_ids: HashSet<String> = if opts.include_swarms {
        storage.list_swarm_job_ids()?
    } else {
        HashSet::new()
    };

    let mut records: Vec<TrainingRecord> = Vec::new();
    const EXPORT_PAGE_SIZE: usize = 32;

    if opts.include_jobs && !limit_reached(records.len()) {
        if opts.limit.is_none() {
            report.skipped_failed_qa +=
                storage.count_failed_or_incomplete_jobs(opts.include_swarms)?;
        }
        let mut offset = 0usize;
        loop {
            if limit_reached(records.len()) {
                break;
            }
            let page_limit = opts
                .limit
                .map(|max| max.saturating_sub(records.len()).clamp(1, EXPORT_PAGE_SIZE))
                .unwrap_or(EXPORT_PAGE_SIZE);
            let jobs = storage.list_completed_jobs_page(offset, page_limit)?;
            if jobs.is_empty() {
                break;
            }
            let fetched = jobs.len();
            offset += fetched;
            for job in jobs {
                if limit_reached(records.len()) {
                    break;
                }
                if opts.include_swarms && swarm_job_ids.contains(&job.id) {
                    continue;
                }

                let steps = storage.list_steps(&job.id)?;
                if has_failed_step(&steps) {
                    report.skipped_failed_qa += 1;
                    continue;
                }

                let mut messages = parse_messages_json(&job.messages_json);
                let tool_calls_count = count_tool_calls(&steps, &messages);
                if tool_calls_count < 1 {
                    report.skipped_no_tool_calls += 1;
                    continue;
                }

                if messages_have_placeholder_leak(&messages) || steps_have_placeholder_leak(&steps)
                {
                    report.skipped_placeholder_leak += 1;
                    continue;
                }

                ensure_tool_trace_in_messages(&mut messages, &steps);
                let tools = collect_tool_specs(&steps, &messages);
                let effective_model = extract_effective_model(storage, &job.id)?;

                let mut anon = Anonymizer::new();
                let redacted_messages: Vec<Value> =
                    messages.iter().map(|m| anon.redact_value(m)).collect();
                let redacted_tools: Vec<Value> =
                    tools.iter().map(|t| anon.redact_value(t)).collect();
                let metadata = TrainingRecordMetadata {
                    source: anon.redact_text("job"),
                    record_id: anon.redact_text(&job.id),
                    effective_model: effective_model.map(|m| anon.redact_text(&m)),
                    evaluation_score: None,
                    tool_calls_count,
                };
                report.redactions_applied += anon.redactions_applied();
                records.push(TrainingRecord {
                    messages: redacted_messages,
                    tools: redacted_tools,
                    metadata,
                });
            }
            if fetched < page_limit {
                break;
            }
        }
    }

    if opts.include_swarms && !limit_reached(records.len()) {
        let min_score = i64::from(opts.min_score);
        if opts.limit.is_none() {
            report.skipped_failed_qa += storage.count_failed_or_low_swarm_runs(min_score)?;
        }
        let mut offset = 0usize;
        loop {
            if limit_reached(records.len()) {
                break;
            }
            let page_limit = opts
                .limit
                .map(|max| max.saturating_sub(records.len()).clamp(1, EXPORT_PAGE_SIZE))
                .unwrap_or(EXPORT_PAGE_SIZE);
            let swarm_runs = storage.list_completed_swarm_runs_page(min_score, offset, page_limit)?;
            if swarm_runs.is_empty() {
                break;
            }
            let fetched = swarm_runs.len();
            offset += fetched;
            for run in swarm_runs {
                if limit_reached(records.len()) {
                    break;
                }

                let steps = storage.list_steps(&run.job_id)?;
                if has_failed_step(&steps) {
                    report.skipped_failed_qa += 1;
                    continue;
                }

                let linked_job = storage.get_job(&run.job_id).ok();
                let mut messages = linked_job
                    .as_ref()
                    .map(|j| parse_messages_json(&j.messages_json))
                    .unwrap_or_default();

                let tool_calls_count = count_tool_calls(&steps, &messages);
                if tool_calls_count < 1 {
                    report.skipped_no_tool_calls += 1;
                    continue;
                }

                let swarm_messages = storage.list_swarm_messages(&run.id)?;
                let leak_in_swarm = run
                    .final_output
                    .as_deref()
                    .is_some_and(contains_placeholder_leak)
                    || swarm_messages.iter().any(|sm| {
                        contains_placeholder_leak(&sm.content)
                            || sm.metadata.as_ref().is_some_and(value_has_placeholder_leak)
                    });
                if leak_in_swarm
                    || messages_have_placeholder_leak(&messages)
                    || steps_have_placeholder_leak(&steps)
                {
                    report.skipped_placeholder_leak += 1;
                    continue;
                }

                if messages.is_empty() {
                    if !run.user_prompt.trim().is_empty() {
                        messages.push(json!({
                            "role": "user",
                            "content": run.user_prompt,
                        }));
                    }
                    for sm in &swarm_messages {
                        if sm.content.trim().is_empty() {
                            continue;
                        }
                        let role = match sm.kind {
                            SwarmMessageKind::ToolCall => "tool",
                            _ => "assistant",
                        };
                        messages.push(json!({
                            "role": role,
                            "content": sm.content,
                        }));
                    }
                }

                ensure_tool_trace_in_messages(&mut messages, &steps);

                if let Some(final_out) = run.final_output.as_deref() {
                    let trimmed = final_out.trim();
                    if !trimmed.is_empty() {
                        let already_present = messages.iter().any(|m| {
                            m.get("content")
                                .and_then(Value::as_str)
                                .is_some_and(|c| c.trim() == trimmed)
                        });
                        if !already_present {
                            messages.push(json!({
                                "role": "assistant",
                                "content": final_out,
                            }));
                        }
                    }
                }

                let tools = collect_tool_specs(&steps, &messages);
                let effective_model = extract_effective_model(storage, &run.job_id)?;

                let mut anon = Anonymizer::new();
                let redacted_messages: Vec<Value> =
                    messages.iter().map(|m| anon.redact_value(m)).collect();
                let redacted_tools: Vec<Value> =
                    tools.iter().map(|t| anon.redact_value(t)).collect();
                let metadata = TrainingRecordMetadata {
                    source: anon.redact_text("swarm"),
                    record_id: anon.redact_text(&run.id),
                    effective_model: effective_model.map(|m| anon.redact_text(&m)),
                    evaluation_score: run.evaluation_score,
                    tool_calls_count,
                };
                report.redactions_applied += anon.redactions_applied();
                records.push(TrainingRecord {
                    messages: redacted_messages,
                    tools: redacted_tools,
                    metadata,
                });
            }
            if fetched < page_limit {
                break;
            }
        }
    }

    report.exported_records = records.len();

    if !opts.dry_run {
        write_jsonl_atomic(&opts.output_path, &records)?;
    }

    Ok(report)
}

fn has_failed_step(steps: &[Step]) -> bool {
    steps.iter().any(|s| {
        let status = s.status.trim().to_ascii_lowercase();
        FAILED_STEP_STATUSES.contains(&status.as_str())
    })
}

fn parse_messages_json(raw: &str) -> Vec<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    serde_json::from_str::<Vec<Value>>(trimmed).unwrap_or_default()
}

fn count_tool_calls(steps: &[Step], messages: &[Value]) -> usize {
    let step_ok_calls = steps
        .iter()
        .filter(|s| s.tool_name.is_some() && s.status.trim().eq_ignore_ascii_case("ok"))
        .count();

    let msg_calls: usize = messages
        .iter()
        .filter(|m| {
            m.get("role")
                .and_then(Value::as_str)
                .is_some_and(|r| r.eq_ignore_ascii_case("assistant"))
        })
        .filter_map(|m| m.get("tool_calls").and_then(Value::as_array))
        .map(Vec::len)
        .sum();

    step_ok_calls.max(msg_calls)
}

fn messages_has_tool_trace(messages: &[Value]) -> bool {
    messages.iter().any(|m| {
        let has_calls = m
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|arr| !arr.is_empty());
        let is_tool_role = m
            .get("role")
            .and_then(Value::as_str)
            .is_some_and(|r| r.eq_ignore_ascii_case("tool"));
        has_calls || is_tool_role
    })
}

fn ensure_tool_trace_in_messages(messages: &mut Vec<Value>, steps: &[Step]) {
    if messages_has_tool_trace(messages) {
        return;
    }

    let mut trace_msgs = Vec::new();
    for step in steps {
        let Some(tool_name) = step.tool_name.as_deref() else {
            continue;
        };
        if !step.status.trim().eq_ignore_ascii_case("ok") {
            continue;
        }
        let call_id = format!("call_{}", step.id);
        let args_val = step
            .args_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .or_else(|| step.args_json.as_ref().map(|s| Value::String(s.clone())))
            .unwrap_or_else(|| json!({}));

        trace_msgs.push(json!({
            "role": "assistant",
            "content": "",
            "tool_calls": [{
                "id": call_id,
                "name": tool_name,
                "arguments": args_val,
            }],
        }));

        if let Some(result_ref) = step.result_ref.as_deref() {
            trace_msgs.push(json!({
                "role": "tool",
                "tool_call_id": call_id,
                "tool_name": tool_name,
                "content": result_ref,
            }));
        }
    }

    if trace_msgs.is_empty() {
        return;
    }

    let insert_pos = messages
        .iter()
        .rposition(|m| {
            m.get("role")
                .and_then(Value::as_str)
                .is_some_and(|r| r.eq_ignore_ascii_case("assistant"))
        })
        .unwrap_or(messages.len());

    messages.splice(insert_pos..insert_pos, trace_msgs);
}

fn collect_tool_specs(steps: &[Step], messages: &[Value]) -> Vec<Value> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut names: Vec<String> = Vec::new();

    for step in steps {
        if let Some(name) = step.tool_name.as_deref() {
            let trimmed = name.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                names.push(trimmed.to_string());
            }
        }
    }

    for msg in messages {
        if let Some(calls) = msg.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let maybe_name = call
                    .get("name")
                    .and_then(Value::as_str)
                    .or_else(|| call.get("function").and_then(|f| f.get("name")).and_then(Value::as_str));
                if let Some(name) = maybe_name {
                    let trimmed = name.trim();
                    if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                        names.push(trimmed.to_string());
                    }
                }
            }
        }
    }

    names
        .into_iter()
        .map(|name| {
            json!({
                "type": "function",
                "function": {
                    "name": name,
                }
            })
        })
        .collect()
}

fn extract_effective_model(storage: &Storage, job_id: &str) -> Result<Option<String>> {
    let attributions = storage.list_step_attributions(job_id)?;
    for (_step_id, attr) in attributions.into_iter().rev() {
        if let Some(model) = attr.effective_model {
            let trimmed = model.trim();
            if !trimmed.is_empty() {
                return Ok(Some(trimmed.to_string()));
            }
        }
    }
    Ok(None)
}

fn messages_have_placeholder_leak(messages: &[Value]) -> bool {
    messages.iter().any(value_has_placeholder_leak)
}

fn steps_have_placeholder_leak(steps: &[Step]) -> bool {
    steps.iter().any(|s| {
        s.args_json
            .as_deref()
            .is_some_and(contains_placeholder_leak)
            || s.result_ref
                .as_deref()
                .is_some_and(contains_placeholder_leak)
    })
}

fn value_has_placeholder_leak(value: &Value) -> bool {
    match value {
        Value::String(s) => contains_placeholder_leak(s),
        Value::Array(items) => items.iter().any(value_has_placeholder_leak),
        Value::Object(map) => map.values().any(value_has_placeholder_leak),
        _ => false,
    }
}

fn write_jsonl_atomic(output_path: &Path, records: &[TrainingRecord]) -> Result<()> {
    let parent = match output_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent)
        .with_context(|| format!("failed to create output directory {}", parent.display()))?;

    let tmp_name = format!(
        ".{}.tmp-{}",
        output_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("training_data.jsonl"),
        Uuid::new_v4()
    );
    let tmp_path = parent.join(tmp_name);

    let write_res: Result<()> = (|| {
        let file = File::create(&tmp_path)
            .with_context(|| format!("failed to create temp file {}", tmp_path.display()))?;
        let mut writer = BufWriter::new(file);
        for rec in records {
            let line = serde_json::to_string(rec)
                .context("failed to serialize training record as JSON")?;
            writer.write_all(line.as_bytes())?;
            writer.write_all(b"\n")?;
        }
        writer.flush()?;
        writer.get_ref().sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(rename_err) = fs::rename(&tmp_path, output_path) {
        if output_path.exists() {
            fs::remove_file(output_path).with_context(|| {
                format!(
                    "failed to replace existing file {} after rename error: {rename_err}",
                    output_path.display()
                )
            })?;
            fs::rename(&tmp_path, output_path).with_context(|| {
                format!(
                    "failed to move temp file {} to {}",
                    tmp_path.display(),
                    output_path.display()
                )
            })?;
        } else {
            let _ = fs::remove_file(&tmp_path);
            return Err(rename_err).with_context(|| {
                format!(
                    "failed to move temp file {} to {}",
                    tmp_path.display(),
                    output_path.display()
                )
            });
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Placeholder scanning helpers
// ---------------------------------------------------------------------------

fn has_non_empty_delimited(text: &str, open: &str, close: &str, forbidden: &[char]) -> bool {
    let mut start = 0;
    while let Some(rel_open) = text[start..].find(open) {
        let open_pos = start + rel_open;
        let inner_start = open_pos + open.len();
        if let Some(rel_close) = text[inner_start..].find(close) {
            let inner = &text[inner_start..inner_start + rel_close];
            if !inner.trim().is_empty() && !inner.chars().any(|c| forbidden.contains(&c)) {
                return true;
            }
            start = inner_start + rel_close + close.len();
        } else {
            break;
        }
    }
    false
}

fn contains_whole_word_exact(text: &str, word: &str) -> bool {
    let bytes = text.as_bytes();
    let word_bytes = word.as_bytes();
    if word_bytes.is_empty() || bytes.len() < word_bytes.len() {
        return false;
    }

    let mut search_from = 0;
    while let Some(rel) = text[search_from..].find(word) {
        let idx = search_from + rel;
        let end = idx + word_bytes.len();
        let left_ok = idx == 0 || !is_word_byte(bytes[idx - 1]);
        let right_ok = end == bytes.len() || !is_word_byte(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        search_from = idx + 1;
    }
    false
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

// ---------------------------------------------------------------------------
// Pure-Rust deterministic redaction scanners
// ---------------------------------------------------------------------------

fn redact_secrets(input: &str, count: &mut usize) -> String {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;

    while i < len {
        // 1. Env var secret assignments: OLLAMA_API_KEY=<val>, API_KEY="<val>", etc.
        if let Some((prefix_end, val_end)) = match_env_secret_at(bytes, i) {
            let val = &input[prefix_end..val_end];
            if val == REDACTED_SECRET {
                out.push_str(&input[i..val_end]);
            } else {
                out.push_str(&input[i..prefix_end]);
                out.push_str(REDACTED_SECRET);
                *count += 1;
            }
            i = val_end;
            continue;
        }

        // 2. Bearer <token>
        if let Some((prefix_end, tok_end)) = match_bearer_at(bytes, i) {
            let tok = &input[prefix_end..tok_end];
            if tok == REDACTED_SECRET {
                out.push_str(&input[i..tok_end]);
            } else {
                out.push_str(&input[i..prefix_end]);
                out.push_str(REDACTED_SECRET);
                *count += 1;
            }
            i = tok_end;
            continue;
        }

        // 3. JWT (eyJ... . eyJ... . ...)
        if let Some(end) = match_jwt_at(bytes, i) {
            out.push_str(REDACTED_SECRET);
            *count += 1;
            i = end;
            continue;
        }

        // 4. Prefixed API keys (sk-, AIza, ghp_, gho_, ghs_, xoxb-, xoxp-)
        if let Some(end) = match_prefixed_key_at(bytes, i) {
            out.push_str(REDACTED_SECRET);
            *count += 1;
            i = end;
            continue;
        }

        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    out
}

fn match_env_secret_at(bytes: &[u8], i: usize) -> Option<(usize, usize)> {
    if i > 0 && is_word_byte(bytes[i - 1]) {
        return None;
    }

    let rest = &bytes[i..];
    for key in ENV_SECRET_KEYS {
        let kb = key.as_bytes();
        if rest.len() <= kb.len() {
            continue;
        }
        if !rest[..kb.len()].eq_ignore_ascii_case(kb) {
            continue;
        }
        let mut p = i + kb.len();
        while p < bytes.len() && (bytes[p] == b' ' || bytes[p] == b'\t') {
            p += 1;
        }
        if p >= bytes.len() || bytes[p] != b'=' {
            continue;
        }
        p += 1;
        while p < bytes.len() && (bytes[p] == b' ' || bytes[p] == b'\t') {
            p += 1;
        }
        if p >= bytes.len() {
            return None;
        }

        if bytes[p] == b'"' || bytes[p] == b'\'' {
            let quote = bytes[p];
            let val_start = p + 1;
            let mut val_end = val_start;
            while val_end < bytes.len() && bytes[val_end] != quote && bytes[val_end] != b'\n' && bytes[val_end] != b'\r' {
                val_end += 1;
            }
            if val_end > val_start {
                return Some((val_start, val_end));
            }
            return None;
        }

        let val_start = p;
        let mut val_end = val_start;
        while val_end < bytes.len() && !is_secret_delim(bytes[val_end]) {
            val_end += 1;
        }
        if val_end > val_start {
            return Some((val_start, val_end));
        }
        return None;
    }
    None
}

fn match_bearer_at(bytes: &[u8], i: usize) -> Option<(usize, usize)> {
    const PREFIX: &[u8] = b"bearer";
    if i > 0 && is_word_byte(bytes[i - 1]) {
        return None;
    }
    if bytes.len() < i + PREFIX.len() + 2 {
        return None;
    }
    if !bytes[i..i + PREFIX.len()].eq_ignore_ascii_case(PREFIX) {
        return None;
    }
    let mut p = i + PREFIX.len();
    if bytes[p] != b' ' && bytes[p] != b'\t' {
        return None;
    }
    while p < bytes.len() && (bytes[p] == b' ' || bytes[p] == b'\t') {
        p += 1;
    }
    let tok_start = p;
    let mut tok_end = tok_start;
    while tok_end < bytes.len() && !is_secret_delim(bytes[tok_end]) {
        tok_end += 1;
    }
    let tok = &bytes[tok_start..tok_end];
    if tok == REDACTED_SECRET.as_bytes() || tok.len() >= 4 {
        return Some((tok_start, tok_end));
    }
    None
}

fn match_jwt_at(bytes: &[u8], i: usize) -> Option<usize> {
    if i > 0 && is_word_byte(bytes[i - 1]) {
        return None;
    }
    if !bytes[i..].starts_with(b"eyJ") {
        return None;
    }
    let p1_start = i;
    let mut p1_end = p1_start;
    while p1_end < bytes.len() && is_b64url_byte(bytes[p1_end]) {
        p1_end += 1;
    }
    if p1_end - p1_start < 6 || p1_end >= bytes.len() || bytes[p1_end] != b'.' {
        return None;
    }

    let p2_start = p1_end + 1;
    if !bytes[p2_start..].starts_with(b"eyJ") {
        return None;
    }
    let mut p2_end = p2_start;
    while p2_end < bytes.len() && is_b64url_byte(bytes[p2_end]) {
        p2_end += 1;
    }
    if p2_end - p2_start < 6 || p2_end >= bytes.len() || bytes[p2_end] != b'.' {
        return None;
    }

    let p3_start = p2_end + 1;
    let mut p3_end = p3_start;
    while p3_end < bytes.len() && is_b64url_byte(bytes[p3_end]) {
        p3_end += 1;
    }
    if p3_end - p3_start < 4 {
        return None;
    }
    if p3_end < bytes.len() && is_b64url_byte(bytes[p3_end]) {
        return None;
    }
    Some(p3_end)
}

fn match_prefixed_key_at(bytes: &[u8], i: usize) -> Option<usize> {
    if i > 0 && (is_word_byte(bytes[i - 1]) || bytes[i - 1] == b'-') {
        return None;
    }
    let rest = &bytes[i..];

    let rules: &[(&[u8], usize, bool)] = &[
        (b"sk-", 16, true),
        (b"AIza", 20, true),
        (b"ghp_", 16, false),
        (b"gho_", 16, false),
        (b"ghs_", 16, false),
        (b"xoxb-", 16, true),
        (b"xoxp-", 16, true),
    ];

    for &(prefix, min_len, allow_hyphen) in rules {
        if rest.starts_with(prefix) {
            let mut end = i + prefix.len();
            while end < bytes.len() {
                let b = bytes[end];
                if b.is_ascii_alphanumeric() || b == b'_' || (allow_hyphen && b == b'-') {
                    end += 1;
                } else {
                    break;
                }
            }
            if end - i >= min_len {
                return Some(end);
            }
        }
    }
    None
}

fn is_secret_delim(b: u8) -> bool {
    b.is_ascii_whitespace()
        || matches!(
            b,
            b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}' | b'\\'
        )
}

fn is_b64url_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

fn redact_personal_paths(input: &str, count: &mut usize) -> String {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;

    while i < len {
        // Windows: [A-Za-z]:\Users\<user> or [A-Za-z]:/Users/<user>
        if let Some((end, trailing_sep)) = match_windows_user_path_at(bytes, i) {
            out.push_str(REDACTED_USER_PATH);
            if trailing_sep {
                out.push('/');
            }
            *count += 1;
            i = end;
            continue;
        }

        // Unix: /Users/<user> or /home/<user>
        if let Some((end, trailing_sep)) = match_unix_user_path_at(bytes, i) {
            out.push_str(REDACTED_USER_PATH);
            if trailing_sep {
                out.push('/');
            }
            *count += 1;
            i = end;
            continue;
        }

        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    out
}

fn match_windows_user_path_at(bytes: &[u8], i: usize) -> Option<(usize, bool)> {
    if i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
        return None;
    }
    let rest = &bytes[i..];
    if rest.len() < 10 {
        return None;
    }
    if !rest[0].is_ascii_alphabetic() || rest[1] != b':' {
        return None;
    }
    let sep = rest[2];
    if sep != b'\\' && sep != b'/' {
        return None;
    }
    // In JSON-escaped strings `\\Users\\<user>`, support both single and double backslash.
    let mut p = i + 2;
    let sep_len = if sep == b'\\' && p + 1 < bytes.len() && bytes[p + 1] == b'\\' {
        2
    } else {
        1
    };
    p += sep_len;
    if bytes.len() < p + 6 || !bytes[p..p + 5].eq_ignore_ascii_case(b"users") {
        return None;
    }
    p += 5;
    if p >= bytes.len() || (bytes[p] != b'\\' && bytes[p] != b'/') {
        return None;
    }
    if bytes[p] == b'\\' && p + 1 < bytes.len() && bytes[p + 1] == b'\\' {
        p += 2;
    } else {
        p += 1;
    }
    let user_start = p;
    while p < bytes.len() && !is_path_user_delim(bytes[p]) {
        p += 1;
    }
    if p == user_start {
        return None;
    }
    if p < bytes.len() && (bytes[p] == b'\\' || bytes[p] == b'/') {
        let trailing_len = if bytes[p] == b'\\' && p + 1 < bytes.len() && bytes[p + 1] == b'\\' {
            2
        } else {
            1
        };
        return Some((p + trailing_len, true));
    }
    Some((p, false))
}

fn match_unix_user_path_at(bytes: &[u8], i: usize) -> Option<(usize, bool)> {
    if i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_') {
        return None;
    }
    let rest = &bytes[i..];
    let prefix_len = if rest.starts_with(b"/Users/") {
        7
    } else if rest.starts_with(b"/home/") {
        6
    } else {
        return None;
    };
    let mut p = i + prefix_len;
    let user_start = p;
    while p < bytes.len() && !is_path_user_delim(bytes[p]) {
        p += 1;
    }
    if p == user_start {
        return None;
    }
    if p < bytes.len() && bytes[p] == b'/' {
        return Some((p + 1, true));
    }
    Some((p, false))
}

fn is_path_user_delim(b: u8) -> bool {
    b.is_ascii_whitespace()
        || matches!(
            b,
            b'/' | b'\\' | b'"' | b'\'' | b')' | b']' | b'}' | b',' | b';' | b'<' | b'>' | b':'
        )
}

fn match_email_at(bytes: &[u8], i: usize) -> Option<usize> {
    if i > 0 && is_email_local_byte(bytes[i - 1]) {
        return None;
    }
    if !is_email_local_byte(bytes[i]) {
        return None;
    }
    let mut p = i;
    while p < bytes.len() && is_email_local_byte(bytes[p]) {
        p += 1;
    }
    if p == i || p >= bytes.len() || bytes[p] != b'@' {
        return None;
    }
    if bytes[i] == b'.' || bytes[p - 1] == b'.' {
        return None;
    }
    let domain_start = p + 1;
    p = domain_start;
    while p < bytes.len() && (bytes[p].is_ascii_alphanumeric() || bytes[p] == b'.' || bytes[p] == b'-')
    {
        p += 1;
    }
    while p > domain_start && (bytes[p - 1] == b'.' || bytes[p - 1] == b'-') {
        p -= 1;
    }
    if p <= domain_start {
        return None;
    }
    let domain = &bytes[domain_start..p];
    if domain.first() == Some(&b'.') || domain.last() == Some(&b'.') {
        return None;
    }
    let last_dot = domain.iter().rposition(|&b| b == b'.')?;
    let tld = &domain[last_dot + 1..];
    if tld.len() < 2 || !tld.iter().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    if domain[..last_dot].is_empty() || domain.windows(2).any(|w| w == b"..") {
        return None;
    }
    Some(p)
}

fn is_email_local_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-')
}

fn match_internal_ipv4_at(bytes: &[u8], i: usize) -> Option<usize> {
    if i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'.') {
        return None;
    }
    if !bytes[i].is_ascii_digit() {
        return None;
    }

    let mut p = i;
    let mut octets = [0u8; 4];
    for (idx, slot) in octets.iter_mut().enumerate() {
        let start = p;
        while p < bytes.len() && bytes[p].is_ascii_digit() {
            p += 1;
        }
        let seg_len = p - start;
        if seg_len == 0 || seg_len > 3 {
            return None;
        }
        let seg = std::str::from_utf8(&bytes[start..p]).ok()?;
        let val: u8 = seg.parse().ok()?;
        *slot = val;
        if idx < 3 {
            if p >= bytes.len() || bytes[p] != b'.' {
                return None;
            }
            p += 1;
        }
    }

    if p < bytes.len() && (bytes[p].is_ascii_alphanumeric() || bytes[p] == b'.') {
        return None;
    }

    let is_private = octets[0] == 10
        || (octets[0] == 192 && octets[1] == 168)
        || (octets[0] == 172 && (16..=31).contains(&octets[1]))
        || octets[0] == 127;

    if is_private { Some(p) } else { None }
}

fn match_phone_at(bytes: &[u8], i: usize) -> Option<usize> {
    if i > 0 {
        let prev = bytes[i - 1];
        if prev.is_ascii_alphanumeric() || matches!(prev, b'_' | b'-' | b'.' | b'+' | b':') {
            return None;
        }
    }

    let first = bytes[i];
    let has_plus = first == b'+';
    let starts_paren = first == b'(';
    if !has_plus && !starts_paren && !first.is_ascii_digit() {
        return None;
    }

    if has_plus && (i + 1 >= bytes.len() || !bytes[i + 1].is_ascii_digit()) {
        return None;
    }

    if starts_paren {
        // Require area code shape like (555)...
        let mut q = i + 1;
        while q < bytes.len() && bytes[q].is_ascii_digit() {
            q += 1;
        }
        let area_len = q - (i + 1);
        if !(2..=4).contains(&area_len) || q >= bytes.len() || bytes[q] != b')' {
            return None;
        }
    }

    let mut p = i + usize::from(has_plus);
    let mut digits = 0usize;
    let mut has_sep = false;
    let mut paren_depth: i32 = 0;
    let mut last_was_sep = false;
    let mut last_good_end = i;

    while p < bytes.len() {
        let b = bytes[p];
        if b.is_ascii_digit() {
            digits += 1;
            p += 1;
            last_was_sep = false;
            last_good_end = p;
        } else if b == b'(' && paren_depth == 0 && digits == 0 {
            paren_depth += 1;
            has_sep = true;
            last_was_sep = true;
            p += 1;
        } else if b == b')' && paren_depth == 1 && !last_was_sep {
            paren_depth -= 1;
            has_sep = true;
            last_was_sep = false;
            p += 1;
            last_good_end = p;
        } else if matches!(b, b' ' | b'-' | b'.') {
            if last_was_sep {
                break;
            }
            if b == b' ' && p + 1 < bytes.len() && !bytes[p + 1].is_ascii_digit() && bytes[p + 1] != b'(' {
                break;
            }
            has_sep = true;
            last_was_sep = true;
            p += 1;
        } else {
            break;
        }
    }

    if paren_depth != 0 || !(9..=15).contains(&digits) || last_good_end <= i {
        return None;
    }

    if last_good_end < bytes.len() {
        let next = bytes[last_good_end];
        if next.is_ascii_alphanumeric() || matches!(next, b'_' | b':') {
            return None;
        }
        if matches!(next, b'.' | b'-')
            && last_good_end + 1 < bytes.len()
            && bytes[last_good_end + 1].is_ascii_alphanumeric()
        {
            return None;
        }
    }

    // Reject bare unseparated integers that are not VN-style leading-0 phone numbers
    // (avoids redacting epoch timestamps, IDs, or large counts).
    if !has_plus && !has_sep {
        let starts_zero = first == b'0';
        if !starts_zero || !(10..=11).contains(&digits) {
            return None;
        }
    }

    // Guard against ISO-like date/time fragments (e.g. `2026-12-26 09`).
    let slice = &bytes[i..last_good_end];
    if looks_like_date_prefix(slice) {
        return None;
    }

    Some(last_good_end)
}

fn looks_like_date_prefix(slice: &[u8]) -> bool {
    // Pattern: YYYY-MM-DD...
    slice.len() >= 10
        && slice[0..4].iter().all(|b| b.is_ascii_digit())
        && slice[4] == b'-'
        && slice[5..7].iter().all(|b| b.is_ascii_digit())
        && slice[7] == b'-'
        && slice[8..10].iter().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_types::{Job, JobStatus, SwarmRun, SwarmStatus};
    use chrono::Utc;
    use tempfile::TempDir;

    fn make_job(id: &str, status: JobStatus, last_error: Option<&str>, messages: Value) -> Job {
        let now = Utc::now();
        Job {
            id: id.to_string(),
            title: format!("Job {id}"),
            source: "cli".to_string(),
            flow_id: None,
            workspace: "ws".to_string(),
            input_path: None,
            status,
            tainted: false,
            messages_json: messages.to_string(),
            active_servers_json: "[]".to_string(),
            step_count: 1,
            verify_attempts: 0,
            token_in: 10,
            token_out: 20,
            cost_usd: 0.0,
            last_error: last_error.map(str::to_string),
            created_at: now,
            updated_at: now,
        }
    }

    fn make_step(
        id: &str,
        job_id: &str,
        step_no: i64,
        tool_name: Option<&str>,
        args_json: Option<&str>,
        result_ref: Option<&str>,
        status: &str,
    ) -> Step {
        Step {
            id: id.to_string(),
            job_id: job_id.to_string(),
            step_no,
            phase: "execute".to_string(),
            tool_name: tool_name.map(str::to_string),
            args_json: args_json.map(str::to_string),
            result_ref: result_ref.map(str::to_string),
            status: status.to_string(),
            latency_ms: 42,
            created_at: Utc::now(),
        }
    }

    fn make_swarm(
        id: &str,
        job_id: &str,
        status: SwarmStatus,
        score: Option<i64>,
        final_output: Option<&str>,
    ) -> SwarmRun {
        let now = Utc::now();
        SwarmRun {
            id: id.to_string(),
            job_id: job_id.to_string(),
            user_prompt: "Create quarterly report".to_string(),
            goal: "Quarterly report".to_string(),
            status,
            plan: None,
            selected_skills: Vec::new(),
            rework_round: 0,
            max_rework_rounds: 2,
            evaluation_score: score,
            evaluation_summary: Some("ok".to_string()),
            final_output: final_output.map(str::to_string),
            token_in: 10,
            token_out: 20,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn placeholder_leak_detects_all_required_patterns() {
        assert!(contains_placeholder_leak("Status: [TBD]"));
        assert!(contains_placeholder_leak("status [tbd]"));
        assert!(contains_placeholder_leak("Price is [Giá]"));
        assert!(contains_placeholder_leak("Price is [gia]"));
        assert!(contains_placeholder_leak("Hello <<CLIENT_NAME>>!"));
        assert!(contains_placeholder_leak("Value {{total_amount}} here"));
        assert!(contains_placeholder_leak("Date: DD/MM/YYYY"));
        assert!(contains_placeholder_leak("Note: chưa có dữ liệu công bố."));
        assert!(contains_placeholder_leak("CHƯA CÓ DỮ LIỆU CÔNG BỐ"));
        assert!(contains_placeholder_leak("chua co du lieu cong bo"));
        assert!(contains_placeholder_leak("TODO: fill this section"));
        assert!(contains_placeholder_leak("ETA TBD."));

        // Non-leaks
        assert!(!contains_placeholder_leak("Clean report completed on 26/12/2026."));
        assert!(!contains_placeholder_leak("Empty braces {} {{}} <<>> are ignored."));
        assert!(!contains_placeholder_leak("MY_TODO_ITEM is just an identifier."));
        assert!(!contains_placeholder_leak("Price is 1,500,000 VND."));
    }

    #[test]
    fn anonymizer_redacts_secrets_pii_ips_paths_deterministically() {
        let mut anon = Anonymizer::new();
        let sample = concat!(
            "Contact alice@example.com and Alice@example.com or bob@corp.vn. ",
            "Call +84 912 345 678, 0912-345-678, (555) 123-4567, 0912345678. ",
            "Auth: Bearer supersecrettoken123 OLLAMA_API_KEY=ol_secret_987 OPENAI_API_KEY=sk-1234567890abcdef ",
            "ANTHROPIC_API_KEY=ant_secret_1 GEMINI_API_KEY=AIzaSyDummyKey1234567890 ",
            "API_KEY=generic_key_42 ",
            "Tokens: sk-abcdef1234567890 AIzaSyTestKey1234567890 ghp_1234567890abcdef ",
            "gho_1234567890abcdef ghs_1234567890abcdef xoxb-1234567890abcd xoxp-1234567890abcd ",
            "JWT: eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTYifQ.signature_part_99 ",
            "IPs: 10.0.0.5 192.168.1.20 172.16.4.9 127.0.0.1 10.0.0.5 ",
            "Paths: C:\\Users\\cuong\\docs\\a.docx D:/Users/minh/b.xlsx /Users/alice/c.pdf /home/bob/d.txt ",
            "Keep ts=2026-12-26T09:19:55Z id=550e8400-e29b-41d4-a716-446655440000"
        );

        let out = anon.redact_text(sample);
        assert!(anon.redactions_applied() >= 20, "got {}", anon.redactions_applied());

        // Zero leaks
        for forbidden in [
            "alice@example.com",
            "Alice@example.com",
            "bob@corp.vn",
            "+84 912 345 678",
            "0912-345-678",
            "(555) 123-4567",
            "0912345678",
            "supersecrettoken123",
            "ol_secret_987",
            "sk-1234567890abcdef",
            "ant_secret_1",
            "AIzaSyDummyKey1234567890",
            "generic_key_42",
            "sk-abcdef1234567890",
            "AIzaSyTestKey1234567890",
            "ghp_1234567890abcdef",
            "gho_1234567890abcdef",
            "ghs_1234567890abcdef",
            "xoxb-1234567890abcd",
            "xoxp-1234567890abcd",
            "eyJhbGciOiJIUzI1NiJ9",
            "10.0.0.5",
            "192.168.1.20",
            "172.16.4.9",
            "127.0.0.1",
            "C:\\Users\\cuong",
            "D:/Users/minh",
            "/Users/alice",
            "/home/bob",
        ] {
            assert!(!out.contains(forbidden), "leaked `{forbidden}` in:\n{out}");
        }

        // Consistent per-record mapping
        assert_eq!(out.matches("<EMAIL_1>").count(), 2);
        assert!(out.contains("<EMAIL_2>"));
        assert!(out.contains("<INTERNAL_IP_1>"));
        assert_eq!(out.matches("<INTERNAL_IP_1>").count(), 2);
        assert!(out.contains("Bearer <REDACTED_SECRET>"));
        assert!(out.contains("OLLAMA_API_KEY=<REDACTED_SECRET>"));
        assert!(out.contains("<USER_PATH>/docs\\a.docx"));
        assert!(out.contains("<USER_PATH>/b.xlsx"));
        assert!(out.contains("<USER_PATH>/c.pdf"));
        assert!(out.contains("<USER_PATH>/d.txt"));

        // Preserves ISO timestamp and UUID
        assert!(out.contains("2026-12-26T09:19:55Z"));
        assert!(out.contains("550e8400-e29b-41d4-a716-446655440000"));
    }

    #[test]
    fn anonymize_training_value_redacts_nested_json() {
        let val = json!({
            "role": "tool",
            "args": {
                "recipient": "alice@example.com",
                "cc": ["alice@example.com", "bob@example.com"],
                "retries": 3
            }
        });
        let (out, count) = anonymize_training_value(&val);
        assert_eq!(count, 3);
        assert_eq!(out["args"]["recipient"], "<EMAIL_1>");
        assert_eq!(out["args"]["cc"][0], "<EMAIL_1>");
        assert_eq!(out["args"]["cc"][1], "<EMAIL_2>");
        assert_eq!(out["args"]["retries"], 3);
    }

    #[test]
    fn export_filters_qa_leaks_and_deduplicates_swarm_jobs() {
        let tmp = TempDir::new().expect("tempdir");
        let db_path = tmp.path().join("agent.db");
        let snaps_dir = tmp.path().join("snaps");
        let storage = Storage::open(&db_path, &snaps_dir).expect("open storage");

        // 1. Good standalone job
        let good_msgs = json!([
            {"role": "user", "content": "Email summary to alice@example.com"},
            {"role": "assistant", "content": "", "tool_calls": [{"id": "c1", "name": "mail.send", "arguments": {"to": "alice@example.com", "token": "sk-1234567890abcdef"}}]},
            {"role": "tool", "tool_call_id": "c1", "content": "sent"},
            {"role": "assistant", "content": "Done sending to alice@example.com"}
        ]);
        storage
            .create_job(&make_job("job-good", JobStatus::Completed, None, good_msgs))
            .expect("create good job");
        storage
            .insert_step_with_attribution(
                &make_step(
                    "st-1",
                    "job-good",
                    1,
                    Some("mail.send"),
                    Some(r#"{"to":"alice@example.com"}"#),
                    Some("ok"),
                    "ok",
                ),
                Some(&agent_storage::ModelAttribution {
                    effective_provider: Some("webllm".to_string()),
                    effective_model: Some("web-gemini-flash".to_string()),
                    requested_route: None,
                    fallback_reason: None,
                }),
            )
            .expect("insert good step");

        // 2. Jobs with blocked/failed step statuses
        for (idx, bad_status) in [
            "failed",
            "validation_error",
            "command_guard_blocked",
            "sandbox_denied",
        ]
        .iter()
        .enumerate()
        {
            let jid = format!("job-bad-{idx}");
            let msgs = json!([{"role": "user", "content": "run tool"}]);
            storage
                .create_job(&make_job(&jid, JobStatus::Completed, None, msgs))
                .expect("create bad job");
            storage
                .insert_step(&make_step(
                    &format!("st-bad-{idx}"),
                    &jid,
                    1,
                    Some("shell.exec"),
                    Some("{}"),
                    Some("denied"),
                    bad_status,
                ))
                .expect("insert bad step");
        }

        // 3. No tool calls job
        storage
            .create_job(&make_job(
                "job-no-tool",
                JobStatus::Completed,
                None,
                json!([{"role": "user", "content": "hi"}, {"role": "assistant", "content": "hello"}]),
            ))
            .expect("create no-tool job");

        // 4. Placeholder leak job
        for (idx, leaky_text) in [
            "[TBD]",
            "[Giá]",
            "<<COMPANY>>",
            "{{amount}}",
            "DD/MM/YYYY",
            "chưa có dữ liệu công bố",
            "TODO fix me",
        ]
        .iter()
        .enumerate()
        {
            let jid = format!("job-leak-{idx}");
            storage
                .create_job(&make_job(
                    &jid,
                    JobStatus::Completed,
                    None,
                    json!([{"role": "user", "content": "draft"}, {"role": "assistant", "content": leaky_text}]),
                ))
                .expect("create leak job");
            storage
                .insert_step(&make_step(
                    &format!("st-leak-{idx}"),
                    &jid,
                    1,
                    Some("doc.write"),
                    Some("{}"),
                    Some("written"),
                    "ok",
                ))
                .expect("insert leak step");
        }

        // 5. Good swarm (linked job must NOT be double-exported!)
        storage
            .create_job(&make_job(
                "job-swarm-good",
                JobStatus::Completed,
                None,
                json!([{"role": "user", "content": "Build Q4 report for /home/bob/q4.xlsx"}]),
            ))
            .expect("create swarm job");
        storage
            .insert_step(&make_step(
                "st-swarm-good",
                "job-swarm-good",
                1,
                Some("xlsx.build"),
                Some(r#"{"path":"/home/bob/q4.xlsx"}"#),
                Some("built"),
                "ok",
            ))
            .expect("insert swarm step");
        storage
            .create_swarm_run(&make_swarm(
                "swarm-good",
                "job-swarm-good",
                SwarmStatus::Completed,
                Some(88),
                Some("Report built successfully for /home/bob/q4.xlsx"),
            ))
            .expect("create good swarm");

        // 6. Low-score swarm
        storage
            .create_job(&make_job(
                "job-swarm-low",
                JobStatus::Completed,
                None,
                json!([{"role": "user", "content": "Build report"}]),
            ))
            .expect("create low swarm job");
        storage
            .insert_step(&make_step(
                "st-swarm-low",
                "job-swarm-low",
                1,
                Some("xlsx.build"),
                Some("{}"),
                Some("built"),
                "ok",
            ))
            .expect("insert low swarm step");
        storage
            .create_swarm_run(&make_swarm(
                "swarm-low",
                "job-swarm-low",
                SwarmStatus::Completed,
                Some(60),
                Some("Draft"),
            ))
            .expect("create low swarm");

        let out_path = tmp.path().join("exports").join("training.jsonl");

        // Dry run creates nothing
        let dry_report = export_training_data_from_storage(
            &storage,
            TrainingExportOptions {
                output_path: out_path.clone(),
                min_score: 75,
                include_jobs: true,
                include_swarms: true,
                limit: None,
                dry_run: true,
            },
        )
        .expect("dry run export");
        assert!(dry_report.dry_run);
        assert!(!out_path.exists());
        assert_eq!(dry_report.exported_records, 2);
        assert_eq!(dry_report.skipped_failed_qa, 5); // 4 bad jobs + 1 low swarm
        assert_eq!(dry_report.skipped_no_tool_calls, 1);
        assert_eq!(dry_report.skipped_placeholder_leak, 7);
        assert!(dry_report.redactions_applied > 0);

        // Actual export writes valid JSONL with 0 leaks
        let report = export_training_data_from_storage(
            &storage,
            TrainingExportOptions {
                output_path: out_path.clone(),
                min_score: 75,
                include_jobs: true,
                include_swarms: true,
                limit: None,
                dry_run: false,
            },
        )
        .expect("export");
        assert_eq!(report, TrainingExportReport { dry_run: false, ..dry_report });

        let raw = fs::read_to_string(&out_path).expect("read jsonl");
        let lines: Vec<&str> = raw.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(!raw.contains("alice@example.com"));
        assert!(!raw.contains("sk-1234567890abcdef"));
        assert!(!raw.contains("/home/bob"));

        let rec0: TrainingRecord = serde_json::from_str(lines[0]).expect("parse rec0");
        assert_eq!(rec0.metadata.source, "job");
        assert_eq!(rec0.metadata.record_id, "job-good");
        assert_eq!(rec0.metadata.effective_model.as_deref(), Some("web-gemini-flash"));
        assert_eq!(rec0.metadata.tool_calls_count, 1);

        let rec1: TrainingRecord = serde_json::from_str(lines[1]).expect("parse rec1");
        assert_eq!(rec1.metadata.source, "swarm");
        assert_eq!(rec1.metadata.record_id, "swarm-good");
        assert_eq!(rec1.metadata.evaluation_score, Some(88));
        assert_eq!(rec1.metadata.tool_calls_count, 1);

        // Verify limit=1
        let limited_path = tmp.path().join("limited.jsonl");
        let limited = export_training_data_from_storage(
            &storage,
            TrainingExportOptions {
                output_path: limited_path.clone(),
                limit: Some(1),
                ..Default::default()
            },
        )
        .expect("limited export");
        assert_eq!(limited.exported_records, 1);
        assert_eq!(
            fs::read_to_string(&limited_path)
                .expect("read limited")
                .lines()
                .count(),
            1
        );
    }
}
