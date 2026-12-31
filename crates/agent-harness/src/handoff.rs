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

pub const STATE_ARTIFACT_FILENAME: &str = "state_artifact.json";
const MAX_STATE_SAVED_FILES: usize = 24;
const MAX_STATE_CHECKLIST_ITEMS: usize = 24;
const MAX_PDF_SCAN_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SavedFileMetrics {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paragraphs: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tables: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheets: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slides: Option<usize>,
}

impl SavedFileMetrics {
    pub fn is_empty(&self) -> bool {
        self.paragraphs.is_none()
            && self.tables.is_none()
            && self.pages.is_none()
            && self.sheets.is_none()
            && self.slides.is_none()
    }

    pub fn format_inline(&self) -> String {
        let mut parts = Vec::new();
        if let Some(p) = self.paragraphs {
            parts.push(format!("paragraphs={p}"));
        }
        if let Some(t) = self.tables {
            parts.push(format!("tables={t}"));
        }
        if let Some(pg) = self.pages {
            parts.push(format!("pages={pg}"));
        }
        if let Some(sh) = self.sheets {
            parts.push(format!("sheets={sh}"));
        }
        if let Some(sl) = self.slides {
            parts.push(format!("slides={sl}"));
        }
        parts.join(", ")
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SavedFileState {
    pub path: String,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics: Option<SavedFileMetrics>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StateChecklist {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub completed: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<String>,
}

/// Externalized execution state persisted to `<scratch_dir>/<job_id>/state_artifact.json`
/// and embedded into `<context_handoff>` and `<compacted_context>` summaries so saved
/// deliverables, unsaved handles, and checklist progress survive compaction and restart.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExternalizedStateArtifact {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub saved_files: Vec<SavedFileState>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unsaved_dirty_handles: Vec<String>,
    #[serde(default)]
    pub checklist: StateChecklist,
}

impl ExternalizedStateArtifact {
    pub fn is_empty(&self) -> bool {
        self.saved_files.is_empty()
            && self.unsaved_dirty_handles.is_empty()
            && self.checklist.completed.is_empty()
            && self.checklist.pending.is_empty()
    }

    pub fn save_to_scratch(
        &self,
        scratch_dir: &Path,
        job_id: &str,
    ) -> std::io::Result<std::path::PathBuf> {
        let dir = scratch_dir.join(job_id);
        fs::create_dir_all(&dir)?;
        let out_path = dir.join(STATE_ARTIFACT_FILENAME);
        let json_text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        fs::write(&out_path, json_text)?;
        Ok(out_path)
    }

    pub fn load_from_scratch(scratch_dir: &Path, job_id: &str) -> Option<Self> {
        let path = scratch_dir.join(job_id).join(STATE_ARTIFACT_FILENAME);
        let raw = fs::read_to_string(path).ok()?;
        serde_json::from_str::<Self>(&raw).ok()
    }

    pub fn to_prompt_summary(&self) -> String {
        let mut out = String::from("<externalized_state>\n");
        if self.saved_files.is_empty() {
            out.push_str("Saved Files: none yet\n");
        } else {
            out.push_str("Saved Files:\n");
            for f in &self.saved_files {
                let metrics_inline = f
                    .metrics
                    .as_ref()
                    .filter(|m| !m.is_empty())
                    .map(|m| format!(", {}", m.format_inline()))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "- {} ({} bytes{metrics_inline})\n",
                    f.path, f.size_bytes
                ));
            }
        }
        if !self.unsaved_dirty_handles.is_empty() {
            out.push_str(&format!(
                "Unsaved Dirty Handles (SAVE IMMEDIATELY): {}\n",
                self.unsaved_dirty_handles.join(", ")
            ));
        }
        if !self.checklist.completed.is_empty() {
            out.push_str("Checklist Completed:\n");
            for item in &self.checklist.completed {
                out.push_str(&format!("- [x] {item}\n"));
            }
        }
        if !self.checklist.pending.is_empty() {
            out.push_str("Checklist Pending:\n");
            for item in &self.checklist.pending {
                out.push_str(&format!("- [ ] {item}\n"));
            }
        }
        out.push_str("</externalized_state>");
        out
    }
}

/// Inspects a file on disk for byte size and optional lightweight format metrics
/// (`.docx` paragraphs/tables, `.xlsx` sheets, `.pptx` slides, `.pdf` pages).
pub fn inspect_saved_file_state(path: &Path) -> Option<SavedFileState> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let size_bytes = meta.len();
    let metrics = if size_bytes > 0 {
        extract_lightweight_file_metrics(path, size_bytes)
    } else {
        None
    };
    Some(SavedFileState {
        path: path.to_string_lossy().to_string(),
        size_bytes,
        metrics,
    })
}

fn extract_lightweight_file_metrics(path: &Path, size_bytes: u64) -> Option<SavedFileMetrics> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())?;
    match ext.as_str() {
        "docx" => {
            let file = fs::File::open(path).ok()?;
            let mut archive = zip::ZipArchive::new(file).ok()?;
            let mut doc_xml = String::new();
            use std::io::Read;
            archive
                .by_name("word/document.xml")
                .ok()?
                .read_to_string(&mut doc_xml)
                .ok()?;
            let paragraphs = count_xml_open_tags(&doc_xml, "w:p");
            let tables = count_xml_open_tags(&doc_xml, "w:tbl");
            Some(SavedFileMetrics {
                paragraphs: Some(paragraphs),
                tables: Some(tables),
                ..Default::default()
            })
        }
        "xlsx" => {
            let file = fs::File::open(path).ok()?;
            let archive = zip::ZipArchive::new(file).ok()?;
            let sheets = archive
                .file_names()
                .filter(|name| {
                    name.starts_with("xl/worksheets/sheet") && name.ends_with(".xml")
                })
                .count();
            Some(SavedFileMetrics {
                sheets: Some(sheets),
                ..Default::default()
            })
        }
        "pptx" => {
            let file = fs::File::open(path).ok()?;
            let archive = zip::ZipArchive::new(file).ok()?;
            let slides = archive
                .file_names()
                .filter(|name| name.starts_with("ppt/slides/slide") && name.ends_with(".xml"))
                .count();
            Some(SavedFileMetrics {
                slides: Some(slides),
                ..Default::default()
            })
        }
        "pdf" if size_bytes <= MAX_PDF_SCAN_BYTES => {
            let bytes = fs::read(path).ok()?;
            let text = String::from_utf8_lossy(&bytes);
            let pages_obj = count_pdf_type_token(&text, "/Type /Pages")
                + count_pdf_type_token(&text, "/Type/Pages");
            let page_obj = count_pdf_type_token(&text, "/Type /Page")
                + count_pdf_type_token(&text, "/Type/Page");
            let pages = page_obj.saturating_sub(pages_obj);
            if pages > 0 {
                Some(SavedFileMetrics {
                    pages: Some(pages),
                    ..Default::default()
                })
            } else {
                None
            }
        }
        _ => None,
    }
}

fn count_xml_open_tags(xml: &str, tag: &str) -> usize {
    let needle = format!("<{tag}");
    let mut count = 0usize;
    let mut rest = xml;
    while let Some(pos) = rest.find(&needle) {
        let after = &rest[pos + needle.len()..];
        let next = after.chars().next();
        if matches!(next, Some('>') | Some(' ') | Some('/') | Some('\n') | Some('\r') | Some('\t')) {
            count += 1;
        }
        rest = after;
    }
    count
}

fn count_pdf_type_token(text: &str, token: &str) -> usize {
    let mut count = 0usize;
    let mut rest = text;
    while let Some(pos) = rest.find(token) {
        let after = &rest[pos + token.len()..];
        let next = after.chars().next();
        if !matches!(next, Some('a'..='z') | Some('A'..='Z') | Some('0'..='9')) {
            count += 1;
        }
        rest = after;
    }
    count
}

/// Builds an [`ExternalizedStateArtifact`] from disk-inspected saved files, dirty handles,
/// promised deliverables, and completed actions (merging any prior artifact).
pub fn build_externalized_state_artifact(
    workspace: Option<&Path>,
    artifact_paths: &[String],
    promised_files: &[String],
    unsaved_dirty_handles: &[String],
    completed_actions: &[String],
    existing: Option<&ExternalizedStateArtifact>,
) -> ExternalizedStateArtifact {
    let mut saved_files: Vec<SavedFileState> = Vec::new();
    let mut seen_paths: Vec<String> = Vec::new();

    let mut add_path = |raw: &str| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        let candidate = {
            let p = Path::new(trimmed);
            if p.is_absolute() {
                p.to_path_buf()
            } else if let Some(ws) = workspace {
                ws.join(p)
            } else {
                p.to_path_buf()
            }
        };
        if let Some(state) = inspect_saved_file_state(&candidate) {
            let key = state.path.to_ascii_lowercase();
            if !seen_paths.iter().any(|s| s == &key) {
                seen_paths.push(key);
                if saved_files.len() < MAX_STATE_SAVED_FILES {
                    saved_files.push(state);
                }
            }
        }
    };

    if let Some(prev) = existing {
        for f in &prev.saved_files {
            add_path(&f.path);
        }
    }
    for p in artifact_paths {
        add_path(p);
    }
    for p in promised_files {
        add_path(p);
    }

    let mut dirty = Vec::new();
    for h in unsaved_dirty_handles {
        push_unique_bounded(&mut dirty, h.clone(), MAX_HANDLES);
    }

    let mut completed = Vec::new();
    for f in &saved_files {
        if f.size_bytes > 0 {
            let label = Path::new(&f.path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(f.path.as_str());
            push_unique_bounded(
                &mut completed,
                format!("Saved `{label}` ({} bytes)", f.size_bytes),
                MAX_STATE_CHECKLIST_ITEMS,
            );
        }
    }
    for act in completed_actions {
        push_unique_bounded(&mut completed, act.clone(), MAX_STATE_CHECKLIST_ITEMS);
    }

    let mut pending = Vec::new();
    for p in promised_files {
        let trimmed = p.trim();
        if trimmed.is_empty() {
            continue;
        }
        let candidate = {
            let path = Path::new(trimmed);
            if path.is_absolute() {
                path.to_path_buf()
            } else if let Some(ws) = workspace {
                ws.join(path)
            } else {
                path.to_path_buf()
            }
        };
        let is_nonempty = fs::metadata(&candidate).is_ok_and(|m| m.is_file() && m.len() > 0);
        if !is_nonempty {
            let note = if fs::metadata(&candidate).is_ok_and(|m| m.is_file() && m.len() == 0) {
                format!("Save non-empty `{trimmed}` (currently 0 bytes on disk)")
            } else {
                format!("Create and save `{trimmed}`")
            };
            push_unique_bounded(&mut pending, note, MAX_STATE_CHECKLIST_ITEMS);
        }
    }
    for h in &dirty {
        push_unique_bounded(
            &mut pending,
            format!("Flush unsaved handle: {h}"),
            MAX_STATE_CHECKLIST_ITEMS,
        );
    }

    ExternalizedStateArtifact {
        saved_files,
        unsaved_dirty_handles: dirty,
        checklist: StateChecklist { completed, pending },
    }
}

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub externalized_state: Option<ExternalizedStateArtifact>,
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

        if let Some(ref state) = self.externalized_state
            && !state.is_empty()
        {
            out.push_str(&state.to_prompt_summary());
            out.push('\n');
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
    perform_context_handoff_with_state(
        scratch_dir,
        job_id,
        handoff_no,
        turn_step,
        keep_recent_messages,
        snapshot_paths,
        current_epochs,
        None,
        &[],
        &[],
        messages,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn perform_context_handoff_with_state(
    scratch_dir: &Path,
    job_id: &str,
    handoff_no: usize,
    turn_step: usize,
    keep_recent_messages: usize,
    snapshot_paths: &[String],
    current_epochs: &BTreeMap<String, u64>,
    workspace: Option<&Path>,
    promised_files: &[String],
    unsaved_dirty_handles: &[String],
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
        workspace,
        promised_files,
        unsaved_dirty_handles,
        messages,
        scratch_dir,
        job_id,
    );
    if let Some(ref state) = checkpoint.externalized_state {
        let _ = state.save_to_scratch(scratch_dir, job_id);
    }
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

#[allow(clippy::too_many_arguments)]
fn build_checkpoint(
    handoff_no: usize,
    turn_step: usize,
    snapshot_paths: &[String],
    current_epochs: &BTreeMap<String, u64>,
    workspace: Option<&Path>,
    promised_files: &[String],
    unsaved_dirty_handles: &[String],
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

    let existing_state = prev_checkpoint
        .as_ref()
        .and_then(|p| p.externalized_state.clone())
        .or_else(|| ExternalizedStateArtifact::load_from_scratch(scratch_dir, job_id));
    let state_artifact = build_externalized_state_artifact(
        workspace,
        &artifacts,
        promised_files,
        unsaved_dirty_handles,
        &completed,
        existing_state.as_ref(),
    );
    let externalized_state = if state_artifact.is_empty() {
        None
    } else {
        Some(state_artifact)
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
        externalized_state,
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

/// Formats a [`agent_types::SessionHandoffPacket`] into a bounded `<session_handoff>`
/// XML block suitable for cross-session / inter-wave prompt injection.
///
/// Verified artifact paths are prioritized so they are retained before lower-priority
/// sections (summary, completed/pending subtasks, unresolved findings) are truncated.
pub fn format_session_handoff_prompt(
    packet: &agent_types::SessionHandoffPacket,
    max_chars: usize,
) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let open_tag = "<session_handoff>\n";
    let close_tag = "\n</session_handoff>";
    if max_chars <= open_tag.len() + close_tag.len() {
        return "<session_handoff></session_handoff>"
            .chars()
            .take(max_chars)
            .collect();
    }
    let body_budget = max_chars - open_tag.len() - close_tag.len();

    let mut header = format!(
        "Session Turn: {} | Round: {}",
        packet.session_turn, packet.round
    );
    if let Some(wave) = packet.wave_index {
        header.push_str(&format!(" | Wave: {wave}"));
    }
    if let Some(score) = packet.evaluation_score {
        header.push_str(&format!(" | Score: {score}/100"));
    }
    if !packet.swarm_id.trim().is_empty() {
        header.push_str(&format!(" | Swarm: {}", packet.swarm_id.trim()));
    }

    let mut sections_priority: Vec<String> = Vec::new();
    sections_priority.push(header);

    if !packet.verified_artifacts.is_empty() {
        let mut arts = String::from("Verified Artifacts:");
        for art in &packet.verified_artifacts {
            let trimmed = art.trim();
            if !trimmed.is_empty() {
                arts.push_str(&format!("\n- {trimmed}"));
            }
        }
        sections_priority.push(arts);
    }

    if !packet.goal.trim().is_empty() {
        sections_priority.push(format!(
            "Goal: {}",
            one_line_preview(packet.goal.trim(), 260)
        ));
    }

    let mut secondary_sections: Vec<String> = Vec::new();
    if !packet.unresolved_findings.is_empty() {
        let mut f_sec = String::from("Unresolved Findings:");
        for f in &packet.unresolved_findings {
            let trimmed = f.trim();
            if !trimmed.is_empty() {
                f_sec.push_str(&format!("\n- {}", one_line_preview(trimmed, 200)));
            }
        }
        secondary_sections.push(f_sec);
    }
    if !packet.pending_subtasks.is_empty() {
        secondary_sections.push(format!(
            "Pending Subtasks: {}",
            packet.pending_subtasks.join(", ")
        ));
    }
    if !packet.completed_subtasks.is_empty() {
        secondary_sections.push(format!(
            "Completed Subtasks: {}",
            packet.completed_subtasks.join(", ")
        ));
    }
    if !packet.summary.trim().is_empty() {
        secondary_sections.push(format!(
            "Summary: {}",
            one_line_preview(packet.summary.trim(), 500)
        ));
    }

    let mut body = sections_priority.join("\n");
    if body.chars().count() > body_budget {
        body = crate::context::truncate_for_prompt(&body, body_budget);
    } else {
        for sec in secondary_sections {
            let used = body.chars().count();
            if used + 1 >= body_budget {
                break;
            }
            let remaining = body_budget - used - 1;
            if sec.chars().count() <= remaining {
                body.push('\n');
                body.push_str(&sec);
            } else if remaining >= 28 {
                body.push('\n');
                body.push_str(&crate::context::truncate_for_prompt(&sec, remaining));
                break;
            }
        }
    }

    format!("{open_tag}{body}{close_tag}")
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

    fn write_minimal_zip(path: &Path, entries: &[(&str, &str)]) {
        use std::io::Write;
        let file = fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        for (name, body) in entries {
            zip.start_file(*name, opts).unwrap();
            zip.write_all(body.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn externalized_state_artifact_inspects_office_metrics_persists_and_embeds_in_handoff() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        let scratch = tmp.path().join("scratch");
        fs::create_dir_all(&ws).unwrap();

        let docx_path = ws.join("report.docx");
        write_minimal_zip(
            &docx_path,
            &[(
                "word/document.xml",
                "<w:document><w:body><w:p><w:r><w:t>Hello</w:t></w:r></w:p><w:p><w:r><w:t>World</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p/></w:tc></w:tr></w:tbl></w:body></w:document>",
            )],
        );
        let xlsx_path = ws.join("data.xlsx");
        write_minimal_zip(
            &xlsx_path,
            &[
                ("xl/worksheets/sheet1.xml", "<worksheet/>"),
                ("xl/worksheets/sheet2.xml", "<worksheet/>"),
            ],
        );
        let pptx_path = ws.join("deck.pptx");
        write_minimal_zip(
            &pptx_path,
            &[
                ("ppt/slides/slide1.xml", "<p:sld/>"),
                ("ppt/slides/slide2.xml", "<p:sld/>"),
                ("ppt/slides/slide3.xml", "<p:sld/>"),
            ],
        );
        let empty_docx = ws.join("empty.docx");
        fs::write(&empty_docx, b"").unwrap();

        let docx_meta = inspect_saved_file_state(&docx_path).unwrap();
        assert_eq!(docx_meta.metrics.as_ref().and_then(|m| m.paragraphs), Some(3));
        assert_eq!(docx_meta.metrics.as_ref().and_then(|m| m.tables), Some(1));

        let xlsx_meta = inspect_saved_file_state(&xlsx_path).unwrap();
        assert_eq!(xlsx_meta.metrics.as_ref().and_then(|m| m.sheets), Some(2));

        let pptx_meta = inspect_saved_file_state(&pptx_path).unwrap();
        assert_eq!(pptx_meta.metrics.as_ref().and_then(|m| m.slides), Some(3));

        let mut messages = vec![
            Message::system("Sys"),
            Message::user("Generate report.docx, data.xlsx, deck.pptx, and empty.docx"),
            Message::assistant("Drafting", vec![]),
            Message::assistant("Working", vec![]),
            Message::assistant("Saving", vec![]),
            Message::assistant("Checking", vec![]),
        ];

        let (cp, _) = perform_context_handoff_with_state(
            &scratch,
            "job_state",
            1,
            6,
            2,
            &[
                docx_path.to_string_lossy().to_string(),
                xlsx_path.to_string_lossy().to_string(),
                pptx_path.to_string_lossy().to_string(),
            ],
            &BTreeMap::new(),
            Some(&ws),
            &["report.docx".into(), "empty.docx".into()],
            &["word doc: 2".into()],
            &mut messages,
        )
        .unwrap()
        .expect("expected handoff");

        let state_path = scratch.join("job_state").join(STATE_ARTIFACT_FILENAME);
        assert!(state_path.exists(), "state_artifact.json must be persisted");

        let loaded = ExternalizedStateArtifact::load_from_scratch(&scratch, "job_state")
            .expect("load state_artifact.json");
        assert_eq!(loaded.saved_files.len(), 4);
        assert!(loaded.unsaved_dirty_handles.iter().any(|h| h == "word doc: 2"));
        assert!(
            loaded
                .checklist
                .pending
                .iter()
                .any(|p| p.contains("empty.docx") && p.contains("0 bytes"))
        );
        assert!(
            loaded
                .checklist
                .completed
                .iter()
                .any(|c| c.contains("report.docx"))
        );

        let prompt = cp.to_prompt_message("handoff_1.json");
        assert!(prompt.contains("<externalized_state>"));
        assert!(prompt.contains("paragraphs=3"));
        assert!(prompt.contains("sheets=2"));
        assert!(prompt.contains("slides=3"));
        assert!(prompt.contains("word doc: 2"));
        assert!(prompt.contains("empty.docx"));
    }

    #[test]
    fn format_session_handoff_prompt_bounds_output_and_prioritizes_verified_artifacts() {
        let packet = agent_types::SessionHandoffPacket {
            job_id: "job-1".into(),
            swarm_id: "swarm-prev".into(),
            session_turn: 2,
            round: 1,
            wave_index: Some(0),
            goal: "Synthesize Q4 financial variance report with audited spreadsheets".into(),
            completed_subtasks: vec!["analyst".into(), "auditor".into()],
            pending_subtasks: vec!["publisher".into()],
            verified_artifacts: vec![
                "D:\\ws\\q4_variance.xlsx".into(),
                "D:\\ws\\audit_notes.md".into(),
            ],
            unresolved_findings: vec!["Need executive summary chart".repeat(10)],
            evaluation_score: Some(88),
            summary: "Very long prior summary ".repeat(80),
        };

        let out = format_session_handoff_prompt(&packet, 420);
        assert!(out.starts_with("<session_handoff>\n"));
        assert!(out.ends_with("\n</session_handoff>"));
        assert!(out.chars().count() <= 420, "len={}", out.chars().count());
        assert!(out.contains("Session Turn: 2"));
        assert!(out.contains("Round: 1"));
        assert!(out.contains("Wave: 0"));
        assert!(out.contains("Score: 88/100"));
        assert!(out.contains("D:\\ws\\q4_variance.xlsx"));
        assert!(out.contains("D:\\ws\\audit_notes.md"));
        assert_eq!(format_session_handoff_prompt(&packet, 0), "");
    }
}
