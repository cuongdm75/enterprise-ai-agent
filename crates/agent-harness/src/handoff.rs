use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use agent_types::{Message, MessageRole, ToolCall};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const MAX_GOAL_CHARS: usize = 600;
const MAX_ACTIONS: usize = 32;
const MAX_HANDLES: usize = 12;
const MAX_ARTIFACTS: usize = 12;
const MAX_FAILED: usize = 8;
const MAX_FINDINGS: usize = 28;
const MAX_FINDING_CHARS: usize = 280;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HandleRecord {
    pub server: String,
    pub key: String,
    pub handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backing_path: Option<String>,
    #[serde(default)]
    pub server_epoch: u64,
}

impl HandleRecord {
    pub fn display_string(&self) -> String {
        match self.backing_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(path) => format!("{} {}: {} (file: {})", self.server, self.key, self.handle, path),
            None => format!("{} {}: {}", self.server, self.key, self.handle),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HandoffCheckpoint {
    pub handoff_no: usize,
    pub turn_step_at_handoff: usize,
    pub original_goal: String,
    pub completed_actions: Vec<String>,
    pub active_handles: Vec<String>,
    #[serde(default)]
    pub handle_records: Vec<HandleRecord>,
    #[serde(default)]
    pub invalidated_handles: Vec<String>,
    #[serde(default)]
    pub server_epochs: BTreeMap<String, u64>,
    pub artifacts_written: Vec<String>,
    pub failed_approaches: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_findings: Vec<String>,
    pub remaining_guidance: String,
}

impl HandoffCheckpoint {
    /// Invalidates any numeric handles whose owning MCP server has stopped (`0`) or respawned
    /// (epoch mismatch against `current_epochs`), preserving backing file paths in
    /// `invalidated_handles` so the model reopens from disk instead of reusing dead IDs.
    pub fn invalidate_stale_handles(&mut self, current_epochs: &BTreeMap<String, u64>) -> Vec<String> {
        if current_epochs.is_empty() {
            return Vec::new();
        }

        let mut invalidated_now = Vec::new();
        let mut stale_prefixes: Vec<String> = Vec::new();
        let mut kept_records = Vec::with_capacity(self.handle_records.len());

        for rec in self.handle_records.drain(..) {
            let is_stale = current_epochs
                .get(&rec.server)
                .is_some_and(|&live_epoch| live_epoch != rec.server_epoch);
            if is_stale {
                stale_prefixes.push(format!("{} {}: {}", rec.server, rec.key, rec.handle));
                let note = match rec
                    .backing_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(path) => format!(
                        "{} {}: {} (stale after server respawn; reopen from file: {})",
                        rec.server, rec.key, rec.handle, path
                    ),
                    None => format!(
                        "{} {}: {} (stale after server respawn; recreate or reopen document)",
                        rec.server, rec.key, rec.handle
                    ),
                };
                push_unique_bounded(&mut self.invalidated_handles, note.clone(), MAX_HANDLES);
                invalidated_now.push(note);
            } else {
                kept_records.push(rec);
            }
        }
        self.handle_records = kept_records;

        if !stale_prefixes.is_empty() {
            self.active_handles
                .retain(|h| !stale_prefixes.iter().any(|p| h == p || h.starts_with(&format!("{p} "))));
        }
        for rec in &self.handle_records {
            let rendered = rec.display_string();
            let base = format!("{} {}: {}", rec.server, rec.key, rec.handle);
            self.active_handles
                .retain(|h| h != &base && !h.starts_with(&format!("{base} (")));
            push_unique_bounded(&mut self.active_handles, rendered, MAX_HANDLES);
        }
        for (srv, ep) in current_epochs {
            self.server_epochs.insert(srv.clone(), *ep);
        }

        invalidated_now
    }

    pub fn to_prompt_message(&self, checkpoint_rel_path: &str) -> String {
        let mut out = format!(
            "<context_handoff>\n\
             Handoff #{} (turn_step: {}, checkpoint: `{}`)\n\
             Original Goal: {}\n",
            self.handoff_no, self.turn_step_at_handoff, checkpoint_rel_path, self.original_goal
        );

        if self.active_handles.is_empty() {
            out.push_str("Active Handles: none\n");
        } else {
            out.push_str(&format!(
                "Active Handles: {}\n",
                self.active_handles.join(", ")
            ));
        }

        if !self.invalidated_handles.is_empty() {
            out.push_str(&format!(
                "Invalidated Stale Handles (DO NOT reuse numeric IDs; reopen from file path): {}\n",
                self.invalidated_handles.join(", ")
            ));
        }

        if self.artifacts_written.is_empty() {
            out.push_str("Artifacts Written: none yet\n");
        } else {
            out.push_str(&format!(
                "Artifacts Written: {}\n",
                self.artifacts_written.join(", ")
            ));
        }

        if !self.completed_actions.is_empty() {
            out.push_str("Completed Actions:\n");
            for act in &self.completed_actions {
                out.push_str(&format!("- {act}\n"));
            }
        }

        if !self.key_findings.is_empty() {
            out.push_str(
                "Key Findings Already Extracted (DO NOT re-read or re-render these pages/sources):\n",
            );
            for finding in &self.key_findings {
                out.push_str(&format!("- {finding}\n"));
            }
        }

        if !self.failed_approaches.is_empty() {
            out.push_str("Failed Approaches (do not repeat):\n");
            for fail in &self.failed_approaches {
                out.push_str(&format!("- {fail}\n"));
            }
        }

        out.push_str(&format!(
            "Remaining Guidance: {}\n\
             </context_handoff>",
            self.remaining_guidance
        ));
        out
    }
}

/// Builds a structured `HandoffCheckpoint` from the current `messages` (preserving any earlier
/// `<context_handoff>` state) and snapshot paths, writes `<scratch_dir>/<job_id>/handoff_<n>.json`,
/// and rebuilds `messages` to `[System, <context_handoff>, trailing K messages]` without splitting
/// `Assistant(tool_calls)` from their `Tool` results.
///
/// Returns `Ok(None)` if there are not enough non-system messages prior to the protected tail
/// to make a handoff worthwhile.
pub fn perform_context_handoff(
    scratch_dir: &Path,
    job_id: &str,
    handoff_no: usize,
    turn_step: usize,
    keep_recent_messages: usize,
    snapshot_paths: &[String],
    messages: &mut Vec<Message>,
) -> std::io::Result<Option<(HandoffCheckpoint, String)>> {
    perform_context_handoff_with_epochs(
        scratch_dir,
        job_id,
        handoff_no,
        turn_step,
        keep_recent_messages,
        snapshot_paths,
        &BTreeMap::new(),
        messages,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn perform_context_handoff_with_epochs(
    scratch_dir: &Path,
    job_id: &str,
    handoff_no: usize,
    turn_step: usize,
    keep_recent_messages: usize,
    snapshot_paths: &[String],
    current_epochs: &BTreeMap<String, u64>,
    messages: &mut Vec<Message>,
) -> std::io::Result<Option<(HandoffCheckpoint, String)>> {
    let sys_end = usize::from(messages.first().is_some_and(|m| m.role == MessageRole::System));
    let keep_recent = keep_recent_messages.clamp(2, 4);
    let mut tail_start = messages.len().saturating_sub(keep_recent).max(sys_end);

    while tail_start > sys_end
        && tail_start < messages.len()
        && messages[tail_start].role == MessageRole::Tool
    {
        tail_start -= 1;
    }
    if tail_start > sys_end
        && tail_start < messages.len()
        && messages[tail_start - 1].role == MessageRole::Assistant
        && !messages[tail_start - 1].tool_calls.is_empty()
    {
        tail_start -= 1;
    }
    while tail_start > sys_end
        && tail_start < messages.len()
        && messages[tail_start].role == MessageRole::Tool
    {
        tail_start -= 1;
    }

    // Must actually evict at least 2 messages (or 1 non-handoff message) to avoid churning.
    let evicted = &messages[sys_end..tail_start];
    if evicted.is_empty()
        || (evicted.len() == 1 && evicted[0].content.trim_start().starts_with("<context_handoff>"))
    {
        return Ok(None);
    }

    let checkpoint = build_checkpoint(
        handoff_no,
        turn_step,
        snapshot_paths,
        current_epochs,
        messages,
        scratch_dir,
        job_id,
    );
    let rel_name = format!("handoff_{handoff_no}.json");
    let dir = scratch_dir.join(job_id);
    fs::create_dir_all(&dir)?;
    let out_path = dir.join(&rel_name);
    let json_text = serde_json::to_string_pretty(&checkpoint)
        .map_err(std::io::Error::other)?;
    fs::write(&out_path, json_text)?;

    let handoff_msg = Message::user(checkpoint.to_prompt_message(&rel_name));
    let tail: Vec<Message> = messages[tail_start..].to_vec();
    let mut rebuilt = Vec::with_capacity(sys_end + 1 + tail.len());
    if sys_end == 1 {
        rebuilt.push(messages[0].clone());
    }
    rebuilt.push(handoff_msg);
    rebuilt.extend(tail);
    *messages = rebuilt;

    Ok(Some((checkpoint, out_path.to_string_lossy().to_string())))
}

fn build_checkpoint(
    handoff_no: usize,
    turn_step: usize,
    snapshot_paths: &[String],
    current_epochs: &BTreeMap<String, u64>,
    messages: &[Message],
    scratch_dir: &Path,
    job_id: &str,
) -> HandoffCheckpoint {
    let mut prev_checkpoint = if handoff_no > 1 {
        let prev_path = scratch_dir
            .join(job_id)
            .join(format!("handoff_{}.json", handoff_no - 1));
        fs::read_to_string(prev_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<HandoffCheckpoint>(&raw).ok())
    } else {
        None
    };

    if let Some(ref mut prev) = prev_checkpoint {
        prev.invalidate_stale_handles(current_epochs);
    }

    let original_goal = extract_original_goal(messages, prev_checkpoint.as_ref());

    let mut handles: Vec<String> = prev_checkpoint
        .as_ref()
        .map(|p| p.active_handles.clone())
        .unwrap_or_default();
    let mut handle_records: Vec<HandleRecord> = prev_checkpoint
        .as_ref()
        .map(|p| p.handle_records.clone())
        .unwrap_or_default();
    let invalidated_handles: Vec<String> = prev_checkpoint
        .as_ref()
        .map(|p| p.invalidated_handles.clone())
        .unwrap_or_default();
    let mut completed: Vec<String> = prev_checkpoint
        .as_ref()
        .map(|p| p.completed_actions.clone())
        .unwrap_or_default();
    let mut artifacts: Vec<String> = prev_checkpoint
        .as_ref()
        .map(|p| p.artifacts_written.clone())
        .unwrap_or_default();
    let mut failed: Vec<String> = prev_checkpoint
        .as_ref()
        .map(|p| p.failed_approaches.clone())
        .unwrap_or_default();
    let mut key_findings: Vec<String> = prev_checkpoint
        .as_ref()
        .map(|p| p.key_findings.clone())
        .unwrap_or_default();

    for path in snapshot_paths {
        if Path::new(path).exists() {
            push_unique_bounded(&mut artifacts, path.clone(), MAX_ARTIFACTS);
        }
    }

    // Index tool_call_id -> ToolCall across Assistant messages
    let mut calls_by_id: std::collections::HashMap<String, ToolCall> =
        std::collections::HashMap::new();
    for m in messages {
        if m.role == MessageRole::Assistant {
            for tc in &m.tool_calls {
                extract_handles_from_args(
                    &tc.name,
                    &tc.arguments,
                    current_epochs,
                    &mut handle_records,
                    &mut handles,
                );
                if let Some(ref id) = tc.id {
                    calls_by_id.insert(id.clone(), tc.clone());
                }
            }
        }
    }

    for m in messages {
        if m.role != MessageRole::Tool {
            continue;
        }
        let tool_name = m.tool_name.as_deref().unwrap_or("unknown");
        let args = m
            .tool_call_id
            .as_deref()
            .and_then(|id| calls_by_id.get(id))
            .map(|tc| &tc.arguments);

        let is_err = is_tool_error_text(&m.content);
        if is_err {
            let arg_hint = args.map(compact_args_preview).unwrap_or_default();
            let err_line = one_line_preview(&m.content, 120);
            let entry = if arg_hint.is_empty() {
                format!("{tool_name}: {err_line}")
            } else {
                format!("{tool_name}({arg_hint}): {err_line}")
            };
            push_unique_bounded(&mut failed, entry, MAX_FAILED);
            continue;
        }

        let arg_path = args.and_then(extract_any_path);
        extract_handles_from_result(
            tool_name,
            &m.content,
            arg_path.as_deref(),
            current_epochs,
            &mut handle_records,
            &mut handles,
        );
        if let Some(args_val) = args {
            if is_close_tool(tool_name) {
                remove_closed_handle(&mut handle_records, &mut handles, tool_name, args_val);
            }
            if is_write_or_save_tool(tool_name, args_val)
                && let Some(path) = extract_output_path(args_val)
            {
                associate_backing_path(
                    server_of(tool_name),
                    args_val,
                    &path,
                    &mut handle_records,
                    &mut handles,
                );
                push_unique_bounded(&mut artifacts, path.clone(), MAX_ARTIFACTS);
            }
            let action = format_completed_action(tool_name, args_val, &m.content);
            push_unique_bounded(&mut completed, action, MAX_ACTIONS);
            if let Some(finding) = extract_key_finding(tool_name, args_val, &m.content) {
                push_unique_bounded(&mut key_findings, finding, MAX_FINDINGS);
            }
        }
    }

    if completed.len() > MAX_ACTIONS {
        let drop_n = completed.len() - MAX_ACTIONS;
        completed.drain(0..drop_n);
    }

    let remaining_guidance = if !artifacts.is_empty() {
        format!(
            "Artifact(s) saved so far: {}. Verify completeness if needed and conclude with the exact saved path(s).",
            artifacts.join(", ")
        )
    } else if !crate::prompt_requires_file_or_image_output(&original_goal) {
        "This is a read/analysis/summary request (no output file required). Do NOT re-read or re-render pages already listed in Completed Actions or Key Findings. Synthesize the extracted findings and answer the user directly."
            .to_string()
    } else {
        "No output file has been saved yet. Use the active handle(s) above (or create/populate the deliverable directly without repeating failed calls or listing commands again) and save/export the final file inside the workspace."
            .to_string()
    };

    HandoffCheckpoint {
        handoff_no,
        turn_step_at_handoff: turn_step,
        original_goal,
        completed_actions: completed,
        active_handles: handles,
        handle_records,
        invalidated_handles,
        server_epochs: current_epochs.clone(),
        artifacts_written: artifacts,
        failed_approaches: failed,
        key_findings,
        remaining_guidance,
    }
}

fn extract_original_goal(messages: &[Message], prev: Option<&HandoffCheckpoint>) -> String {
    let mut real_users: Vec<&str> = messages
        .iter()
        .filter(|m| {
            m.role == MessageRole::User && !is_synthetic_message_content(&m.content)
        })
        .map(|m| m.content.trim())
        .filter(|s| !s.is_empty())
        .collect();

    if let Some(prev_cp) = prev {
        if let Some(latest) = real_users.pop()
            && !prev_cp.original_goal.contains(latest)
        {
            let combined = format!(
                "{} | Latest turn: {}",
                prev_cp.original_goal,
                one_line_preview(latest, 260)
            );
            return one_line_preview(&combined, MAX_GOAL_CHARS);
        }
        return prev_cp.original_goal.clone();
    }

    if real_users.is_empty() {
        return "Complete the active workspace task.".to_string();
    }
    let first = one_line_preview(real_users[0], 360);
    if real_users.len() > 1 {
        let last = one_line_preview(real_users[real_users.len() - 1], 220);
        if last != first {
            return one_line_preview(&format!("{first} | Latest turn: {last}"), MAX_GOAL_CHARS);
        }
    }
    first
}

fn is_synthetic_message_content(content: &str) -> bool {
    let trimmed = content.trim_start();
    trimmed.starts_with("<compacted_context>")
        || trimmed.starts_with("<context_handoff>")
        || trimmed.starts_with("Verification failed with the following issues:")
}

fn push_unique_bounded(vec: &mut Vec<String>, item: String, max_len: usize) {
    let t = item.trim().to_string();
    if t.is_empty() {
        return;
    }
    if !vec.iter().any(|existing| existing == &t) {
        if vec.len() >= max_len {
            vec.remove(0);
        }
        vec.push(t);
    }
}

fn one_line_preview(text: &str, max_chars: usize) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() <= max_chars {
        joined
    } else {
        let head: String = joined.chars().take(max_chars.saturating_sub(3)).collect();
        format!("{head}...")
    }
}

fn compact_args_preview(args: &Value) -> String {
    let raw = args.to_string();
    if raw == "{}" || raw == "null" {
        String::new()
    } else {
        one_line_preview(&raw, 90)
    }
}

fn server_of(tool_name: &str) -> &str {
    tool_name
        .split_once("__")
        .map(|(s, _)| s)
        .unwrap_or("tool")
}

fn raw_of(tool_name: &str) -> &str {
    tool_name
        .split_once("__")
        .map(|(_, r)| r)
        .unwrap_or(tool_name)
}

fn render_handle_value(val: &Value) -> Option<String> {
    match val {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        _ => None,
    }
}

fn upsert_handle_record(
    records: &mut Vec<HandleRecord>,
    handles: &mut Vec<String>,
    server: &str,
    key: &str,
    handle_val: &str,
    backing_path: Option<&str>,
    server_epoch: u64,
) {
    let base = format!("{server} {key}: {handle_val}");
    let cleaned_path = backing_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    if let Some(existing) = records
        .iter_mut()
        .find(|r| r.server == server && r.handle == handle_val)
    {
        if existing.backing_path.is_none() && cleaned_path.is_some() {
            existing.backing_path = cleaned_path;
        }
        if server_epoch > 0 {
            existing.server_epoch = server_epoch;
        }
        let rendered = existing.display_string();
        let existing_base = format!("{} {}: {}", existing.server, existing.key, existing.handle);
        handles.retain(|h| h != &existing_base && !h.starts_with(&format!("{existing_base} (")));
        push_unique_bounded(handles, rendered, MAX_HANDLES);
        return;
    }

    let rec = HandleRecord {
        server: server.to_string(),
        key: key.to_string(),
        handle: handle_val.to_string(),
        backing_path: cleaned_path,
        server_epoch,
    };
    let rendered = rec.display_string();
    if records.len() >= MAX_HANDLES {
        records.remove(0);
    }
    records.push(rec);
    handles.retain(|h| h != &base && !h.starts_with(&format!("{base} (")));
    push_unique_bounded(handles, rendered, MAX_HANDLES);
}

fn extract_any_path(val: &Value) -> Option<String> {
    let obj = val.as_object()?;
    for key in ["path", "file_path", "out_path", "output", "target", "file", "filename"] {
        if let Some(s) = obj.get(key).and_then(|v| v.as_str()) {
            let t = s.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    if let Some(params) = obj.get("params") {
        return extract_any_path(params);
    }
    None
}

fn associate_backing_path(
    server: &str,
    args: &Value,
    path: &str,
    records: &mut [HandleRecord],
    handles: &mut Vec<String>,
) {
    let explicit_handle = args.as_object().and_then(|obj| {
        ["doc", "document", "workbook", "presentation", "drawing", "id"]
            .iter()
            .find_map(|k| obj.get(*k).and_then(render_handle_value))
    });

    let target = if let Some(ref h) = explicit_handle {
        records
            .iter_mut()
            .rfind(|r| r.server == server && &r.handle == h)
    } else {
        records.iter_mut().rfind(|r| r.server == server)
    };

    if let Some(rec) = target {
        rec.backing_path = Some(path.trim().to_string());
        let base = format!("{} {}: {}", rec.server, rec.key, rec.handle);
        let rendered = rec.display_string();
        handles.retain(|h| h != &base && !h.starts_with(&format!("{base} (")));
        push_unique_bounded(handles, rendered, MAX_HANDLES);
    }
}

fn extract_handles_from_args(
    tool_name: &str,
    args: &Value,
    current_epochs: &BTreeMap<String, u64>,
    records: &mut Vec<HandleRecord>,
    handles: &mut Vec<String>,
) {
    let srv = server_of(tool_name);
    let Some(obj) = args.as_object() else {
        return;
    };
    let backing_path = extract_any_path(args);
    let epoch = current_epochs.get(srv).copied().unwrap_or(0);
    for key in ["doc", "document", "workbook", "presentation", "drawing"] {
        if let Some(val) = obj.get(key)
            && let Some(rendered) = render_handle_value(val)
        {
            upsert_handle_record(
                records,
                handles,
                srv,
                key,
                &rendered,
                backing_path.as_deref(),
                epoch,
            );
        }
    }
}

fn extract_handles_from_result(
    tool_name: &str,
    content: &str,
    arg_path: Option<&str>,
    current_epochs: &BTreeMap<String, u64>,
    records: &mut Vec<HandleRecord>,
    handles: &mut Vec<String>,
) {
    let srv = server_of(tool_name);
    let raw = raw_of(tool_name).to_ascii_lowercase();
    let is_handle_tool = raw.contains("new_")
        || raw.contains("open")
        || raw.contains("list_documents")
        || raw.contains("inspect")
        || raw.contains("doc_");

    if let Ok(val) = serde_json::from_str::<Value>(content.trim()) {
        extract_handles_from_json(srv, is_handle_tool, &val, arg_path, current_epochs, records, handles);
        return;
    }
    // Try extracting embedded JSON object inside wrapper text
    if let (Some(start), Some(end)) = (content.find('{'), content.rfind('}'))
        && end > start
        && let Ok(val) = serde_json::from_str::<Value>(&content[start..=end])
    {
        extract_handles_from_json(srv, is_handle_tool, &val, arg_path, current_epochs, records, handles);
    }
}

fn extract_handles_from_json(
    srv: &str,
    is_handle_tool: bool,
    val: &Value,
    arg_path: Option<&str>,
    current_epochs: &BTreeMap<String, u64>,
    records: &mut Vec<HandleRecord>,
    handles: &mut Vec<String>,
) {
    let epoch = current_epochs.get(srv).copied().unwrap_or(0);
    match val {
        Value::Object(obj) => {
            let obj_path = extract_any_path(val).or_else(|| arg_path.map(String::from));
            for key in [
                "doc",
                "docId",
                "doc_id",
                "document",
                "documentId",
                "document_id",
                "workbook",
                "workbookId",
                "workbook_id",
                "presentation",
                "presentationId",
                "presentation_id",
                "drawing",
                "drawingId",
                "drawing_id",
            ] {
                if let Some(v) = obj.get(key)
                    && let Some(rendered) = render_handle_value(v)
                {
                    upsert_handle_record(
                        records,
                        handles,
                        srv,
                        "doc",
                        &rendered,
                        obj_path.as_deref(),
                        epoch,
                    );
                }
            }
            if is_handle_tool
                && let Some(v) = obj.get("id")
                && let Some(rendered) = render_handle_value(v)
            {
                upsert_handle_record(
                    records,
                    handles,
                    srv,
                    "id",
                    &rendered,
                    obj_path.as_deref(),
                    epoch,
                );
            }
            if let Some(Value::Array(docs)) = obj.get("documents") {
                for item in docs {
                    extract_handles_from_json(
                        srv,
                        true,
                        item,
                        arg_path,
                        current_epochs,
                        records,
                        handles,
                    );
                }
            }
        }
        Value::Array(arr) if is_handle_tool => {
            for item in arr.iter().take(6) {
                extract_handles_from_json(
                    srv,
                    true,
                    item,
                    arg_path,
                    current_epochs,
                    records,
                    handles,
                );
            }
        }
        _ => {}
    }
}

fn is_close_tool(tool_name: &str) -> bool {
    let raw = raw_of(tool_name).to_ascii_lowercase();
    raw == "doc_close" || raw == "close_document" || raw == "close_workbook" || raw == "close"
}

fn remove_closed_handle(
    records: &mut Vec<HandleRecord>,
    handles: &mut Vec<String>,
    tool_name: &str,
    args: &Value,
) {
    let srv = server_of(tool_name);
    if let Some(obj) = args.as_object() {
        for key in ["doc", "document", "id"] {
            if let Some(v) = obj.get(key) {
                let id_str = match v {
                    Value::Number(n) => n.to_string(),
                    Value::String(s) => s.trim().to_string(),
                    _ => continue,
                };
                records.retain(|r| !(r.server == srv && r.handle == id_str));
                handles.retain(|h| {
                    !(h.starts_with(srv)
                        && (h.ends_with(&format!(": {id_str}"))
                            || h.contains(&format!(": {id_str} ("))))
                });
            }
        }
    }
}

fn is_write_or_save_tool(tool_name: &str, args: &Value) -> bool {
    let raw = raw_of(tool_name).to_ascii_lowercase();
    if raw.contains("save")
        || raw.contains("export")
        || raw == "write_file"
        || raw == "write_text"
        || raw == "write"
        || raw == "render_svg"
        || raw == "markdown_to_docx"
        || raw == "spec_to_xlsx"
        || raw == "outline_to_pptx"
        || raw.starts_with("create_doc")
        || raw.starts_with("create_xlsx")
        || raw.starts_with("create_pptx")
    {
        return true;
    }
    if matches!(raw.as_str(), "execute" | "execute_command" | "run_command" | "tool_call")
        && let Some(cmd) = args
            .get("command")
            .or_else(|| args.get("name"))
            .and_then(|v| v.as_str())
    {
        let c = cmd.to_ascii_lowercase();
        return c.contains("save") || c.contains("export");
    }
    false
}

fn extract_output_path(args: &Value) -> Option<String> {
    let obj = args.as_object()?;
    for key in [
        "output_path",
        "path",
        "output",
        "out_path",
        "save_path",
        "file_path",
        "target",
    ] {
        if let Some(s) = obj.get(key).and_then(|v| v.as_str()) {
            let t = s.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    if let Some(params) = obj.get("params") {
        return extract_output_path(params);
    }
    None
}

fn is_tool_error_text(content: &str) -> bool {
    let trimmed = content.trim_start();
    trimmed.starts_with("ERROR:")
        || trimmed.starts_with("MCP call failed:")
        || trimmed.contains("\"isError\":true")
        || trimmed.contains("\"isError\": true")
}

fn extract_page_hint(args: &Value) -> Option<String> {
    let obj = args.as_object()?;
    if let Some(page) = obj.get("page") {
        if let Some(n) = page.as_i64() {
            return Some(format!("page={n}"));
        }
        if let Some(s) = page.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            return Some(format!("page={s}"));
        }
    }
    if let Some(pages) = obj.get("pages") {
        if let Some(s) = pages.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            return Some(format!("pages={s}"));
        }
        if let Some(arr) = pages.as_array()
            && !arr.is_empty()
        {
            let joined = arr
                .iter()
                .take(8)
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join(",");
            return Some(format!("pages=[{joined}]"));
        }
    }
    if let Some(sub) = obj.get("arguments").or_else(|| obj.get("params")) {
        return extract_page_hint(sub);
    }
    None
}

fn format_completed_action(tool_name: &str, args: &Value, result_content: &str) -> String {
    if let Some(p) = extract_output_path(args) {
        return format!("{tool_name}({p})");
    }
    if let Some(cmd) = args.get("command").and_then(|v| v.as_str()) {
        return format!("{tool_name}[{cmd}]");
    }
    let raw = raw_of(tool_name);
    if raw == "tool_call"
        && let Some(sub_name) = args.get("name").and_then(|v| v.as_str())
    {
        if let Some(page_hint) = extract_page_hint(args) {
            return format!("{tool_name}[{sub_name}]({page_hint})");
        }
        return format!("{tool_name}[{sub_name}]");
    }
    if let Some(page_hint) = extract_page_hint(args) {
        return format!("{tool_name}({page_hint})");
    }
    if (raw.contains("search") || raw.contains("find"))
        && let Some(q) = args
            .get("name")
            .or_else(|| args.get("query"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        return format!("{tool_name}({})", one_line_preview(q, 40));
    }
    if raw.contains("new_document")
        && let Ok(v) = serde_json::from_str::<Value>(result_content.trim())
        && let Some(doc) = v.get("doc").or_else(|| v.get("id"))
    {
        return format!("{tool_name} -> doc:{doc}");
    }
    tool_name.to_string()
}

fn extract_key_finding(tool_name: &str, args: &Value, result_content: &str) -> Option<String> {
    let trimmed = result_content.trim();
    if trimmed.is_empty() || trimmed.starts_with("[Cached from step ") {
        return None;
    }

    let label = format_completed_action(tool_name, args, result_content);

    // 1. Vision analysis returned from rendered pages/images (e.g. pdf__render_preview).
    if let Some(vis_idx) = trimmed.find("[Vision Analysis")
        && let Some(colon_rel) = trimmed[vis_idx..].find("]:")
    {
        let body = trimmed[vis_idx + colon_rel + 2..].trim();
        if !body.is_empty() {
            return Some(format!(
                "{label}: {}",
                one_line_preview(body, MAX_FINDING_CHARS)
            ));
        }
    }

    // 2. Document / PDF text extraction or metadata reads.
    let raw = raw_of(tool_name);
    let sub_name = if raw == "tool_call" {
        args.get("name").and_then(|v| v.as_str()).unwrap_or("")
    } else {
        raw
    };
    let is_doc_read = matches!(
        sub_name,
        "text_extract" | "doc_info" | "doc_inspect" | "ocr_recognize" | "extract_text" | "read_chunk"
    );
    if !is_doc_read {
        return None;
    }

    if sub_name == "text_extract"
        && let Ok(val) = serde_json::from_str::<Value>(trimmed)
        && let Some(pages) = val.get("pages").and_then(|p| p.as_array())
        && !pages.is_empty()
    {
        let all_empty = pages.iter().all(|p| {
            p.get("text")
                .and_then(|t| t.as_str())
                .map(|s| s.trim().is_empty())
                .unwrap_or(true)
        });
        if all_empty {
            return Some(format!(
                "{label}: all {} pages have empty text (scanned/image PDF — use ocr_recognize or pdf__render_preview; DO NOT re-run text_extract)",
                pages.len()
            ));
        }
    }

    Some(format!(
        "{label}: {}",
        one_line_preview(trimmed, MAX_FINDING_CHARS)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn context_handoff_captures_handles_artifacts_failures_and_preserves_tool_pairing() {
        let tmp = TempDir::new().unwrap();
        let out_file = tmp.path().join("poem.docx");
        fs::write(&out_file, b"docx").unwrap();
        let out_str = out_file.to_string_lossy().to_string();

        let mut messages = vec![
            Message::system("System Prompt"),
            Message::user("Write a formatted luc bat poem and save to poem.docx"),
            Message::assistant(
                "",
                vec![ToolCall {
                    id: Some("c1".into()),
                    name: "word__new_document".into(),
                    arguments: json!({}),
                }],
            ),
            Message::tool_result(
                "word__new_document",
                Some("c1".into()),
                r#"{"doc":2,"ok":true}"#,
            ),
            Message::assistant(
                "",
                vec![ToolCall {
                    id: Some("c2".into()),
                    name: "word__execute".into(),
                    arguments: json!({"command": "bad.cmd", "doc": 2}),
                }],
            ),
            Message::tool_result(
                "word__execute",
                Some("c2".into()),
                "ERROR: Unknown command bad.cmd",
            ),
            Message::assistant(
                "",
                vec![ToolCall {
                    id: Some("c3".into()),
                    name: "word__save_document".into(),
                    arguments: json!({"doc": 2, "path": out_str}),
                }],
            ),
            Message::tool_result(
                "word__save_document",
                Some("c3".into()),
                r#"{"ok":true}"#,
            ),
            // Trailing pair (keep_recent=2 would land on Tool(c4) unless backed up to Assistant(c4))
            Message::assistant(
                "",
                vec![ToolCall {
                    id: Some("c4".into()),
                    name: "word__inspect_document".into(),
                    arguments: json!({"doc": 2}),
                }],
            ),
            Message::tool_result(
                "word__inspect_document",
                Some("c4".into()),
                r#"{"blocks":[{"len":42}]}"#,
            ),
        ];

        let res = perform_context_handoff(
            tmp.path(),
            "job_h1",
            1,
            4,
            2,
            std::slice::from_ref(&out_str),
            &mut messages,
        )
        .unwrap()
        .expect("expected handoff to run");

        let (cp, json_path) = res;
        assert!(Path::new(&json_path).exists());
        assert_eq!(cp.handoff_no, 1);
        assert_eq!(cp.turn_step_at_handoff, 4);
        assert!(cp.active_handles.iter().any(|h| h.contains("doc: 2")));
        assert!(cp.artifacts_written.iter().any(|a| a == &out_str));
        assert!(cp.failed_approaches.iter().any(|f| f.contains("bad.cmd")));

        // Rebuilt layout: [System, <context_handoff>, Assistant(c4), Tool(c4)]
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0].role, MessageRole::System);
        assert_eq!(messages[1].role, MessageRole::User);
        assert!(messages[1].content.contains("<context_handoff>"));
        assert!(messages[1].content.contains("doc: 2"));
        assert!(messages[1].content.contains("</context_handoff>"));
        assert_eq!(messages[2].role, MessageRole::Assistant);
        assert_eq!(messages[2].tool_calls[0].id.as_deref(), Some("c4"));
        assert_eq!(messages[3].role, MessageRole::Tool);
    }

    #[test]
    fn handoff_records_backing_file_paths_and_invalidates_stale_handles_on_respawn() {
        let tmp = TempDir::new().unwrap();
        let out_file = tmp.path().join("report.docx");
        fs::write(&out_file, b"docx").unwrap();
        let out_str = out_file.to_string_lossy().to_string();

        let mut messages = vec![
            Message::system("System Prompt"),
            Message::user("Open report.docx, edit it, and export"),
            Message::assistant(
                "",
                vec![ToolCall {
                    id: Some("c1".into()),
                    name: "word__open_document".into(),
                    arguments: json!({"path": out_str}),
                }],
            ),
            Message::tool_result(
                "word__open_document",
                Some("c1".into()),
                r#"{"doc":2,"ok":true}"#,
            ),
            Message::assistant(
                "",
                vec![ToolCall {
                    id: Some("c2".into()),
                    name: "word__inspect_document".into(),
                    arguments: json!({"doc": 2}),
                }],
            ),
            Message::tool_result(
                "word__inspect_document",
                Some("c2".into()),
                r#"{"blocks":[{"len":10}]}"#,
            ),
        ];

        let mut epochs = BTreeMap::new();
        epochs.insert("word".to_string(), 1u64);

        let (mut cp, _) = perform_context_handoff_with_epochs(
            tmp.path(),
            "job_epoch",
            1,
            2,
            2,
            &[],
            &epochs,
            &mut messages,
        )
        .unwrap()
        .expect("expected handoff");

        assert!(
            cp.active_handles
                .iter()
                .any(|h| h.contains("doc: 2") && h.contains(&out_str)),
            "expected backing file path alongside numeric handle, got {:?}",
            cp.active_handles
        );
        assert_eq!(cp.handle_records.len(), 1);
        assert_eq!(cp.handle_records[0].server_epoch, 1);
        assert_eq!(
            cp.handle_records[0].backing_path.as_deref(),
            Some(out_str.as_str())
        );

        // Same epoch -> handle stays valid
        assert!(cp.invalidate_stale_handles(&epochs).is_empty());
        assert_eq!(cp.active_handles.len(), 1);

        // Server respawns (epoch 1 -> 2) -> stale numeric handle invalidated with reopen guidance
        epochs.insert("word".to_string(), 2u64);
        let invalidated = cp.invalidate_stale_handles(&epochs);
        assert_eq!(invalidated.len(), 1);
        assert!(invalidated[0].contains("word doc: 2"));
        assert!(invalidated[0].contains(&out_str));
        assert!(cp.active_handles.is_empty());
        assert!(cp.handle_records.is_empty());
        let prompt = cp.to_prompt_message("handoff_1.json");
        assert!(prompt.contains("Invalidated Stale Handles"));
        assert!(prompt.contains(&out_str));
    }

    #[test]
    fn context_handoff_preserves_pdf_vision_findings_page_numbers_and_read_only_guidance() {
        let tmp = TempDir::new().unwrap();
        let mut messages = vec![
            Message::system("System Prompt"),
            Message::user(
                "đọc file \"D:\\docs\\CVD 1548.pdf\" tóm tắt nội dung cần thực hiện.",
            ),
            Message::assistant(
                "",
                vec![ToolCall {
                    id: Some("c1".into()),
                    name: "pdf__doc_open".into(),
                    arguments: json!({"path": "D:\\docs\\CVD 1548.pdf"}),
                }],
            ),
            Message::tool_result(
                "pdf__doc_open",
                Some("c1".into()),
                r#"{"doc":1,"pages":27,"name":"CVD 1548.pdf"}"#,
            ),
            Message::assistant(
                "",
                vec![ToolCall {
                    id: Some("c2".into()),
                    name: "pdf__tool_call".into(),
                    arguments: json!({"name": "text_extract", "arguments": {"doc": 1, "format": "text"}}),
                }],
            ),
            Message::tool_result(
                "pdf__tool_call",
                Some("c2".into()),
                r#"{"pages":[{"page":1,"text":""},{"page":2,"text":""}]}"#,
            ),
            Message::assistant(
                "",
                vec![ToolCall {
                    id: Some("c3".into()),
                    name: "pdf__render_preview".into(),
                    arguments: json!({"doc": 1, "page": 1}),
                }],
            ),
            Message::tool_result(
                "pdf__render_preview",
                Some("c3".into()),
                "[MCP returned 1 image(s): image/png]\n[Saved image(s) to workspace: p1.png]\n\n[Vision Analysis (gemma4:31b)]:\nCông văn số 1548 yêu cầu báo cáo trước ngày 20/12.",
            ),
            Message::assistant(
                "",
                vec![ToolCall {
                    id: Some("c4".into()),
                    name: "pdf__render_preview".into(),
                    arguments: json!({"doc": 1, "page": 2}),
                }],
            ),
            Message::tool_result(
                "pdf__render_preview",
                Some("c4".into()),
                "[MCP returned 1 image(s): image/png]\n\n[Vision Analysis (gemma4:31b)]:\nPhụ lục 1: Danh mục kiểm tra an toàn.",
            ),
        ];

        let (cp, _) = perform_context_handoff(
            tmp.path(),
            "job_pdf_scan",
            1,
            14,
            2,
            &[],
            &mut messages,
        )
        .unwrap()
        .expect("expected handoff");

        assert!(
            cp.completed_actions
                .iter()
                .any(|a| a == "pdf__tool_call[text_extract]"),
            "expected subtool name in completed_actions, got {:?}",
            cp.completed_actions
        );
        assert!(
            cp.completed_actions
                .iter()
                .any(|a| a == "pdf__render_preview(page=1)"),
            "expected page number in completed_actions, got {:?}",
            cp.completed_actions
        );
        assert!(
            cp.key_findings
                .iter()
                .any(|f| f.contains("scanned/image PDF") && f.contains("DO NOT re-run text_extract")),
            "expected scanned PDF finding, got {:?}",
            cp.key_findings
        );
        assert!(
            cp.key_findings
                .iter()
                .any(|f| f.contains("page=1") && f.contains("Công văn số 1548")),
            "expected Vision analysis finding for page 1, got {:?}",
            cp.key_findings
        );
        assert!(
            cp.remaining_guidance.contains("read/analysis/summary"),
            "expected read-only guidance, got: {}",
            cp.remaining_guidance
        );
        let prompt = cp.to_prompt_message("handoff_1.json");
        assert!(prompt.contains("Key Findings Already Extracted"));
        assert!(prompt.contains("Công văn số 1548"));
    }
}
