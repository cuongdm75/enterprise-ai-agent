//! Tracks open stateful Craft MCP document handles (`word`, `grid`, `deck`, `pdf`, `cad`,
//! `vector`, `solid`) and guarantees save-early reminders, destructive-reset checkpoints
//! (`cad__new_drawing`), plus automatic checkpoint saves/closes before context compaction,
//! context handoff, step/turn exhaustion, or final verification.

use std::path::{Path, PathBuf};

use agent_storage::normalize_absolute_path;
use serde_json::{Value, json};

/// Metadata for a live open Craft document/workbook/presentation handle.
#[derive(Debug, Clone)]
pub struct OpenCraftHandle {
    pub server: String,
    pub handle: Value,
    pub backing_path: Option<PathBuf>,
    pub dirty: bool,
    pub mutations_since_save: usize,
    pub saved_at_least_once: bool,
    pub save_early_reminded: bool,
}

/// Planned MCP save invocation for an unsaved dirty Craft document.
#[derive(Debug, Clone)]
pub struct CraftAutosavePlan {
    pub server: String,
    pub save_tool: String,
    pub args: Value,
    pub target_path: PathBuf,
}

/// Planned MCP close invocation for an open stateful Craft document handle (e.g. `pdf__doc_close`).
#[derive(Debug, Clone)]
pub struct CraftClosePlan {
    pub server: String,
    pub close_tool: String,
    pub args: Value,
}

/// Per-job / per-worker tracker for stateful Craft MCP document sessions
/// (`word`, `grid`, `deck`, `pdf`, `cad`, `vector`, `solid`).
#[derive(Debug, Clone, Default)]
pub struct CraftSessionTracker {
    handles: Vec<OpenCraftHandle>,
    cad_has_unsaved_entities: bool,
    cad_reset_count: u32,
}

impl CraftSessionTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn has_dirty_handles(&self) -> bool {
        self.handles.iter().any(|h| h.dirty)
    }

    pub fn open_handles(&self) -> &[OpenCraftHandle] {
        &self.handles
    }

    pub fn cad_has_unsaved_entities(&self) -> bool {
        self.cad_has_unsaved_entities
    }

    pub fn cad_reset_count(&self) -> u32 {
        self.cad_reset_count
    }

    /// Returns `true` when `cad`/`vector`/`solid` has been touched in this job.
    pub fn has_design_activity(&self) -> bool {
        self.handles
            .iter()
            .any(|h| matches!(h.server.as_str(), "cad" | "vector" | "solid"))
    }

    /// Returns `true` when a `cad__new_drawing` call would wipe unsaved CAD entities without
    /// explicit `confirm_discard: true`.
    pub fn needs_cad_pre_reset_checkpoint(&self, tool_name: &str, args: &Value) -> bool {
        if !tool_name.eq_ignore_ascii_case("cad__new_drawing") {
            return false;
        }
        if !self.cad_has_unsaved_entities {
            return false;
        }
        args.get("confirm_discard")
            .and_then(Value::as_bool)
            != Some(true)
    }

    /// Returns the next deterministic pre-reset checkpoint DXF path under `<workspace>/_checkpoints/`.
    pub fn next_cad_pre_reset_path(&self, workspace: &Path) -> PathBuf {
        workspace
            .join("_checkpoints")
            .join(format!("pre_reset_{}.dxf", self.cad_reset_count + 1))
    }

    /// Records that a pre-reset checkpoint save was attempted/completed and clears the dirty flag.
    pub fn record_cad_pre_reset_checkpoint(&mut self) {
        self.cad_reset_count = self.cad_reset_count.saturating_add(1);
        self.cad_has_unsaved_entities = false;
    }

    /// Updates tracked Craft document handles after a successful tool call.
    pub fn record_tool_success(
        &mut self,
        tool_name: &str,
        args: &Value,
        result_text: &str,
        is_read_only: bool,
        workspace: &Path,
    ) {
        let Some((raw_srv, raw_tool)) = tool_name.split_once("__") else {
            return;
        };
        let srv = raw_srv.trim().to_ascii_lowercase();
        if !matches!(
            srv.as_str(),
            "word" | "grid" | "deck" | "pdf" | "cad" | "vector" | "solid"
        ) {
            return;
        }
        let tool = raw_tool.trim().to_ascii_lowercase();

        if is_craft_close_call(&tool, args) {
            if let Some(h) = extract_handle_from_args(args) {
                self.handles
                    .retain(|entry| !(entry.server == srv && handles_match(&entry.handle, &h)));
            } else if let Some(pos) = self.handles.iter().rposition(|entry| entry.server == srv) {
                self.handles.remove(pos);
            }
            return;
        }

        if is_craft_open_or_new_call(&tool, args) {
            let parsed_handle = extract_handle_from_result(result_text)
                .or_else(|| extract_handle_from_args(args))
                .unwrap_or(Value::Null);
            let opened_path = extract_path_from_args(args)
                .and_then(|raw| resolve_writable_workspace_path(workspace, &raw));

            if srv == "cad" && tool == "new_drawing" {
                self.cad_has_unsaved_entities = false;
            }

            if let Some(existing) = self
                .handles
                .iter_mut()
                .find(|e| e.server == srv && handles_match(&e.handle, &parsed_handle))
            {
                if opened_path.is_some() {
                    existing.backing_path = opened_path;
                    existing.saved_at_least_once = true;
                }
                existing.dirty = false;
                existing.mutations_since_save = 0;
                existing.save_early_reminded = false;
            } else {
                let has_writable_backing = opened_path.is_some();
                self.handles.push(OpenCraftHandle {
                    server: srv,
                    handle: parsed_handle,
                    backing_path: opened_path,
                    dirty: false,
                    mutations_since_save: 0,
                    saved_at_least_once: has_writable_backing,
                    save_early_reminded: false,
                });
            }
            return;
        }

        if is_craft_save_call(&tool, args) {
            if srv == "cad" {
                self.cad_has_unsaved_entities = false;
            }
            let saved_path = extract_path_from_args(args)
                .or_else(|| extract_path_from_result(result_text))
                .and_then(|raw| resolve_writable_workspace_path(workspace, &raw));
            let target_handle = extract_handle_from_args(args);
            let entry_opt = if let Some(ref h) = target_handle {
                self.handles
                    .iter_mut()
                    .rfind(|e| e.server == srv && handles_match(&e.handle, h))
            } else {
                self.handles.iter_mut().rfind(|e| e.server == srv)
            };
            if let Some(entry) = entry_opt {
                if saved_path.is_some() {
                    entry.backing_path = saved_path;
                }
                entry.dirty = false;
                entry.mutations_since_save = 0;
                entry.saved_at_least_once = true;
            } else if let Some(path) = saved_path {
                self.handles.push(OpenCraftHandle {
                    server: srv,
                    handle: target_handle.unwrap_or_else(|| json!(1)),
                    backing_path: Some(path),
                    dirty: false,
                    mutations_since_save: 0,
                    saved_at_least_once: true,
                    save_early_reminded: false,
                });
            }
            return;
        }

        if is_read_only || is_craft_readonly_inspection(&srv, &tool, args) {
            return;
        }

        // Mutating call on `word` / `grid` / `deck` / `pdf` / `cad` / `vector` / `solid`.
        if srv == "cad" {
            self.cad_has_unsaved_entities = true;
        }
        let target_handle = extract_handle_from_args(args);
        let entry_opt = if let Some(ref h) = target_handle {
            self.handles
                .iter_mut()
                .rfind(|e| e.server == srv && handles_match(&e.handle, h))
        } else {
            self.handles.iter_mut().rfind(|e| e.server == srv)
        };
        if let Some(entry) = entry_opt {
            entry.dirty = true;
            entry.mutations_since_save += 1;
        } else if let Some(h) = target_handle {
            self.handles.push(OpenCraftHandle {
                server: srv,
                handle: h,
                backing_path: None,
                dirty: true,
                mutations_since_save: 1,
                saved_at_least_once: false,
                save_early_reminded: false,
            });
        } else if matches!(srv.as_str(), "cad" | "vector" | "solid") {
            // CADCraft / VectorCraft / SolidCraft often operate on a single implicit active
            // document without requiring an explicit `new_drawing` / `doc` handle first.
            self.handles.push(OpenCraftHandle {
                server: srv,
                handle: Value::Null,
                backing_path: None,
                dirty: true,
                mutations_since_save: 1,
                saved_at_least_once: false,
                save_early_reminded: false,
            });
        }
    }

    /// Emits a one-time save-early reminder once an open Craft document accumulates >= 3
    /// mutations without having been checkpoint-saved to disk yet.
    pub fn take_save_early_reminder(
        &mut self,
        workspace: &Path,
        promised_files: &[String],
    ) -> Option<String> {
        let promised: Vec<String> = promised_files.to_vec();
        for idx in 0..self.handles.len() {
            if self.handles[idx].dirty
                && !self.handles[idx].saved_at_least_once
                && !self.handles[idx].save_early_reminded
                && self.handles[idx].mutations_since_save >= 3
            {
                self.handles[idx].save_early_reminded = true;
                let server = self.handles[idx].server.clone();
                let mutations = self.handles[idx].mutations_since_save;
                let save_tool = save_tool_for_server(&server);
                let suggested = self.resolve_checkpoint_path(&self.handles[idx], workspace, &promised);
                return Some(format!(
                    "[Save-Early Guarantee] You have made {} in-memory edits on `{}` without saving to disk yet. Call `{}` with `{{\"path\": \"{}\"}}` promptly so progress is never lost on context compaction or step limits.",
                    mutations,
                    server,
                    save_tool,
                    suggested.display()
                ));
            }
        }
        None
    }

    /// Plans deterministic save calls for every dirty open Craft handle so they can be
    /// flushed to `<workspace>` prior to context compaction, handoff, verification, or step cap.
    pub fn plan_autosave_calls(
        &self,
        workspace: &Path,
        promised_files: &[String],
    ) -> Vec<CraftAutosavePlan> {
        let mut plans = Vec::new();
        for entry in &self.handles {
            if !entry.dirty {
                continue;
            }
            let target_path = self.resolve_checkpoint_path(entry, workspace, promised_files);
            let save_tool = save_tool_for_server(&entry.server).to_string();
            let path_str = target_path.to_string_lossy().to_string();
            let args = if entry.server == "solid" {
                json!({
                    "command": "file.save",
                    "params": { "path": path_str }
                })
            } else if matches!(entry.server.as_str(), "deck" | "cad" | "vector")
                || entry.handle.is_null()
            {
                json!({ "path": path_str })
            } else {
                json!({ "doc": entry.handle, "path": path_str })
            };
            plans.push(CraftAutosavePlan {
                server: entry.server.clone(),
                save_tool,
                args,
                target_path,
            });
        }
        plans
    }

    /// Returns the most recently tracked non-null active document handle for `server`, if any.
    pub fn active_handle(&self, server: &str) -> Option<&Value> {
        let srv = server.trim().to_ascii_lowercase();
        self.handles
            .iter()
            .rev()
            .find(|e| e.server == srv && !e.handle.is_null())
            .map(|e| &e.handle)
    }

    /// Resolves and injects the tracked active `doc` handle into `args` when omitted, `null`, or `0`
    /// for stateful `word`/`grid`/`deck`/`pdf` operations so callers do not leak or guess doc IDs.
    /// Returns `true` if `args` was updated with a tracked handle.
    pub fn resolve_or_inject_doc_handle(&self, tool_name: &str, args: &mut Value) -> bool {
        let Some((raw_srv, raw_tool)) = tool_name.split_once("__") else {
            return false;
        };
        let srv = raw_srv.trim().to_ascii_lowercase();
        if !matches!(srv.as_str(), "word" | "grid" | "deck" | "pdf") {
            return false;
        }
        let tool = raw_tool.trim().to_ascii_lowercase();
        if is_craft_open_or_new_call(&tool, args)
            || tool.starts_with("list_")
            || tool == "tool_search"
            || tool == "command_list"
        {
            return false;
        }
        let Some(handle) = self.active_handle(&srv).cloned() else {
            return false;
        };
        let Some(obj) = args.as_object_mut() else {
            return false;
        };
        let needs_inject = match obj.get("doc") {
            None | Some(Value::Null) => true,
            Some(Value::Number(n)) => n.as_i64() == Some(0),
            Some(Value::String(s)) => s.trim().is_empty(),
            _ => false,
        };
        if needs_inject {
            obj.insert("doc".to_string(), handle);
            return true;
        }
        false
    }

    /// Plans deterministic close calls for open handles (optionally filtered to a single server
    /// such as `Some("pdf")`) so open file locks are released cleanly at turn/job end.
    pub fn plan_autoclose_calls(&self, server_filter: Option<&str>) -> Vec<CraftClosePlan> {
        let mut plans = Vec::new();
        for entry in &self.handles {
            if let Some(filter) = server_filter
                && !entry.server.eq_ignore_ascii_case(filter)
            {
                continue;
            }
            let close_tool = close_tool_for_server(&entry.server);
            if close_tool == "noop" {
                continue;
            }
            let close_tool = close_tool.to_string();
            let args = if entry.server == "deck" || entry.handle.is_null() {
                json!({})
            } else {
                json!({ "doc": entry.handle })
            };
            plans.push(CraftClosePlan {
                server: entry.server.clone(),
                close_tool,
                args,
            });
        }
        plans
    }

    /// Marks a handle clean and records its persisted `target_path` once an autosave succeeds.
    pub fn mark_autosaved(&mut self, server: &str, handle: Option<&Value>, target_path: PathBuf) {
        let entry_opt = if let Some(h) = handle {
            self.handles
                .iter_mut()
                .rfind(|e| e.server == server && handles_match(&e.handle, h))
        } else {
            self.handles.iter_mut().rfind(|e| e.server == server)
        };
        if let Some(entry) = entry_opt {
            entry.backing_path = Some(target_path);
            entry.dirty = false;
            entry.mutations_since_save = 0;
            entry.saved_at_least_once = true;
        }
    }

    fn resolve_checkpoint_path(
        &self,
        entry: &OpenCraftHandle,
        workspace: &Path,
        promised_files: &[String],
    ) -> PathBuf {
        if let Some(ref existing) = entry.backing_path {
            return existing.clone();
        }
        let expected_ext = default_extension_for_server(&entry.server);
        for cand in promised_files {
            let trimmed = cand.trim();
            if trimmed.is_empty() {
                continue;
            }
            let ext = Path::new(trimmed)
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if ext == expected_ext
                && let Some(resolved) = resolve_writable_workspace_path(workspace, trimmed)
            {
                return resolved;
            }
        }
        let fallback_name = match entry.server.as_str() {
            "word" => "draft_document.docx",
            "grid" => "draft_workbook.xlsx",
            "deck" => "draft_presentation.pptx",
            "pdf" => "draft_document.pdf",
            "cad" => "draft_drawing.dxf",
            "vector" => "draft_drawing.svg",
            "solid" => "draft_model.sc",
            _ => "draft_output.bin",
        };
        workspace.join(fallback_name)
    }
}

pub fn save_tool_for_server(server: &str) -> &'static str {
    match server {
        "word" => "word__save_document",
        "grid" => "grid__save_workbook",
        "deck" => "deck__save_presentation",
        "pdf" => "pdf__doc_save",
        "cad" => "cad__save",
        "vector" => "vector__save_file",
        "solid" => "solid__call_command",
        _ => "file__write_text",
    }
}

pub fn close_tool_for_server(server: &str) -> &'static str {
    match server {
        "word" => "word__close_document",
        "grid" => "grid__close_workbook",
        "deck" => "deck__close_presentation",
        "pdf" => "pdf__doc_close",
        _ => "noop",
    }
}

pub fn default_extension_for_server(server: &str) -> &'static str {
    match server {
        "word" => "docx",
        "grid" => "xlsx",
        "deck" => "pptx",
        "pdf" => "pdf",
        "cad" => "dxf",
        "vector" => "svg",
        "solid" => "sc",
        _ => "dat",
    }
}

fn handles_match(a: &Value, b: &Value) -> bool {
    if a == b {
        return true;
    }
    match (value_to_handle_str(a), value_to_handle_str(b)) {
        (Some(sa), Some(sb)) => sa == sb,
        _ => false,
    }
}

fn value_to_handle_str(v: &Value) -> Option<String> {
    match v {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        _ => None,
    }
}

fn resolve_writable_workspace_path(workspace: &Path, raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let ws_canon = normalize_absolute_path(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let candidate = Path::new(trimmed);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        ws_canon.join(candidate)
    };
    let norm = normalize_absolute_path(&joined).unwrap_or(joined);
    if !norm.starts_with(&ws_canon) {
        return None;
    }
    // Never treat read-only staged inputs (`<workspace>/inputs/...`) as writable autosave targets.
    let inputs_dir = ws_canon.join("inputs");
    if norm.starts_with(&inputs_dir) {
        return None;
    }
    Some(norm)
}

fn extract_subcommand(args: &Value) -> Option<&str> {
    args.get("command")
        .or_else(|| args.get("id"))
        .or_else(|| args.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn is_craft_open_or_new_call(raw_tool: &str, args: &Value) -> bool {
    if matches!(
        raw_tool,
        "new_document"
            | "open_document"
            | "new_workbook"
            | "open_workbook"
            | "new_presentation"
            | "open_presentation"
            | "doc_new"
            | "doc_open"
            | "new_drawing"
            | "open"
            | "open_file"
    ) {
        return true;
    }
    if matches!(raw_tool, "execute" | "execute_command" | "run_command" | "call_command")
        && let Some(cmd) = extract_subcommand(args)
    {
        let lc = cmd.to_ascii_lowercase();
        return matches!(lc.as_str(), "file.new" | "file.open" | "file.newfromtemplate" | "new");
    }
    false
}

fn is_craft_save_call(raw_tool: &str, args: &Value) -> bool {
    if matches!(
        raw_tool,
        "save_document"
            | "save_workbook"
            | "save_presentation"
            | "doc_save"
            | "save"
            | "save_file"
            | "export"
    ) || raw_tool.starts_with("save_")
    {
        return true;
    }
    if matches!(raw_tool, "execute" | "execute_command" | "run_command" | "call_command")
        && let Some(cmd) = extract_subcommand(args)
    {
        let lc = cmd.to_ascii_lowercase();
        return matches!(
            lc.as_str(),
            "file.save" | "file.saveas" | "file.export" | "save" | "saveas" | "export" | "drawing.export"
        );
    }
    if raw_tool == "batch"
        && let Some(arr) = args.get("commands").and_then(Value::as_array)
    {
        return arr.iter().any(|item| {
            item.get("command")
                .and_then(Value::as_str)
                .is_some_and(|c| {
                    let lc = c.trim().to_ascii_lowercase();
                    matches!(
                        lc.as_str(),
                        "file.save" | "file.saveas" | "file.export" | "drawing.export"
                    )
                })
        });
    }
    false
}

fn is_craft_close_call(raw_tool: &str, args: &Value) -> bool {
    if matches!(
        raw_tool,
        "close_document" | "close_workbook" | "close_presentation" | "doc_close" | "close"
    ) {
        return true;
    }
    if matches!(raw_tool, "execute" | "execute_command" | "run_command")
        && let Some(cmd) = extract_subcommand(args)
    {
        let lc = cmd.to_ascii_lowercase();
        return matches!(lc.as_str(), "file.close" | "file.closedocument");
    }
    false
}

fn is_craft_readonly_inspection(server: &str, raw_tool: &str, args: &Value) -> bool {
    if raw_tool.starts_with("inspect")
        || raw_tool.starts_with("list_")
        || raw_tool.starts_with("read_")
        || raw_tool.starts_with("get_")
        || raw_tool.starts_with("render_")
        || raw_tool.starts_with("text_")
        || raw_tool.starts_with("find_")
        || matches!(
            raw_tool,
            "evaluate_formula"
                | "doc_info"
                | "doc_inspect"
                | "page_render"
                | "tool_search"
                | "command_list"
                | "query_entities"
                | "render"
                | "screenshot"
                | "agent_folders"
                | "cancel"
                | "measure"
                | "body_topology"
                | "skill_reference"
                | "pending"
        )
    {
        return true;
    }
    if server == "cad"
        && raw_tool == "execute"
        && let Some(cmd) = extract_subcommand(args)
    {
        let lc = cmd.to_ascii_lowercase();
        return matches!(
            lc.as_str(),
            "getvar" | "countlist" | "counttable" | "list" | "dist" | "area" | "zoom" | "measuregeom"
        );
    }
    if matches!(raw_tool, "execute" | "execute_command" | "run_command" | "call_command")
        && let Some(cmd) = extract_subcommand(args)
    {
        let lc = cmd.to_ascii_lowercase();
        return lc.ends_with(".inspect")
            || lc.ends_with(".info")
            || lc.ends_with(".list")
            || lc.starts_with("view.")
            || lc.starts_with("inspect.");
    }
    false
}

fn extract_handle_from_args(args: &Value) -> Option<Value> {
    let obj = args.as_object()?;
    for key in [
        "doc",
        "docId",
        "doc_id",
        "document",
        "workbook",
        "workbookId",
        "presentation",
        "presentationId",
    ] {
        if let Some(val) = obj.get(key)
            && matches!(val, Value::Number(_) | Value::String(_))
            && value_to_handle_str(val).is_some()
        {
            return Some(val.clone());
        }
    }
    if let Some(params) = obj.get("params") {
        return extract_handle_from_args(params);
    }
    None
}

fn extract_handle_from_result(result_text: &str) -> Option<Value> {
    let trimmed = result_text.trim();
    let parsed = serde_json::from_str::<Value>(trimmed).ok().or_else(|| {
        let start = trimmed.find('{')?;
        let end = trimmed.rfind('}')?;
        (end > start)
            .then(|| serde_json::from_str::<Value>(&trimmed[start..=end]).ok())
            .flatten()
    })?;
    let obj = parsed.as_object()?;
    for key in [
        "doc",
        "docId",
        "doc_id",
        "document",
        "documentId",
        "workbook",
        "workbookId",
        "workbook_id",
        "presentation",
        "presentationId",
        "presentation_id",
        "id",
    ] {
        if let Some(val) = obj.get(key)
            && matches!(val, Value::Number(_) | Value::String(_))
            && value_to_handle_str(val).is_some()
        {
            return Some(val.clone());
        }
    }
    None
}

fn extract_path_from_args(args: &Value) -> Option<String> {
    let obj = args.as_object()?;
    for key in [
        "path",
        "output_path",
        "output",
        "out_path",
        "save_path",
        "file_path",
        "file",
    ] {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            let t = s.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    if let Some(params) = obj.get("params") {
        return extract_path_from_args(params);
    }
    if let Some(arr) = obj.get("commands").and_then(Value::as_array) {
        for item in arr.iter().rev() {
            if let Some(p) = item.get("params").and_then(extract_path_from_args) {
                return Some(p);
            }
        }
    }
    None
}

fn extract_path_from_result(result_text: &str) -> Option<String> {
    let trimmed = result_text.trim();
    let parsed = serde_json::from_str::<Value>(trimmed).ok()?;
    let obj = parsed.as_object()?;
    for key in ["path", "output_path", "saved_path", "file"] {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            let t = s.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn tracks_dirty_handles_emits_save_early_and_plans_compaction_autosave() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path();
        let mut tracker = CraftSessionTracker::new();

        tracker.record_tool_success(
            "word__new_document",
            &json!({}),
            r#"{"doc": 2, "ok": true}"#,
            false,
            ws,
        );
        assert!(
            !tracker.has_dirty_handles(),
            "untouched new_document buffer should not be marked dirty before edits"
        );

        for i in 0..3 {
            tracker.record_tool_success(
                "word__type_text",
                &json!({ "doc": 2, "text": format!("Paragraph {i}") }),
                r#"{"ok": true}"#,
                false,
                ws,
            );
        }
        assert!(tracker.has_dirty_handles());

        let promised = vec!["Market_Analysis_Vietnam.docx".to_string()];
        let reminder = tracker
            .take_save_early_reminder(ws, &promised)
            .expect("should emit save-early reminder after 3 unsaved mutations");
        assert!(reminder.contains("word__save_document"));
        assert!(reminder.contains("Market_Analysis_Vietnam.docx"));
        // Only fires once per handle
        assert!(tracker.take_save_early_reminder(ws, &promised).is_none());

        let plans = tracker.plan_autosave_calls(ws, &promised);
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].save_tool, "word__save_document");
        assert_eq!(plans[0].args["doc"], json!(2));
        assert!(
            plans[0]
                .target_path
                .to_string_lossy()
                .ends_with("Market_Analysis_Vietnam.docx")
        );

        tracker.mark_autosaved("word", Some(&json!(2)), plans[0].target_path.clone());
        assert!(!tracker.has_dirty_handles());

        // Subsequent rework edit marks the existing backing path dirty again (`fa9da519` scenario)
        tracker.record_tool_success(
            "word__batch",
            &json!({
                "doc": 2,
                "commands": [{ "command": "insert.header", "params": { "text": "Vietnam Macro" } }]
            }),
            r#"{"ok": true}"#,
            false,
            ws,
        );
        assert!(tracker.has_dirty_handles());
        let rework_plans = tracker.plan_autosave_calls(ws, &[]);
        assert_eq!(rework_plans.len(), 1);
        assert!(
            rework_plans[0]
                .target_path
                .to_string_lossy()
                .ends_with("Market_Analysis_Vietnam.docx")
        );
    }

    #[test]
    fn never_overwrites_staged_inputs_dir_on_autosave() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path();
        let inputs = ws.join("inputs");
        std::fs::create_dir_all(&inputs).unwrap();
        let staged = inputs.join("source.xlsx");
        std::fs::write(&staged, b"PK").unwrap();

        let mut tracker = CraftSessionTracker::new();
        tracker.record_tool_success(
            "grid__open_workbook",
            &json!({ "path": staged.to_string_lossy() }),
            r#"{"workbookId": 1}"#,
            false,
            ws,
        );
        assert!(!tracker.has_dirty_handles());

        tracker.record_tool_success(
            "grid__set_cell",
            &json!({ "doc": 1, "cell": "B2", "value": 42 }),
            r#"{"ok": true}"#,
            false,
            ws,
        );
        let plans = tracker.plan_autosave_calls(ws, &[]);
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].save_tool, "grid__save_workbook");
        assert!(!plans[0].target_path.starts_with(&inputs));
        assert!(
            plans[0]
                .target_path
                .to_string_lossy()
                .ends_with("draft_workbook.xlsx")
        );
    }

    #[test]
    fn tracks_pdf_handles_injects_active_doc_and_plans_autoclose() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path();
        let mut tracker = CraftSessionTracker::new();

        tracker.record_tool_success(
            "pdf__doc_open",
            &json!({ "path": "contract.pdf" }),
            r#"{"doc": 3, "pages": 5}"#,
            true,
            ws,
        );
        assert_eq!(tracker.active_handle("pdf"), Some(&json!(3)));
        assert!(!tracker.has_dirty_handles());

        // Read-only PDF ops keep handle clean
        tracker.record_tool_success(
            "pdf__text_extract",
            &json!({ "doc": 3, "format": "text" }),
            r#"{"text": "Contract text"}"#,
            true,
            ws,
        );
        assert!(!tracker.has_dirty_handles());

        // Auto-inject active doc handle when omitted, null, or 0
        let mut args_omitted = json!({ "format": "text" });
        assert!(tracker.resolve_or_inject_doc_handle("pdf__text_extract", &mut args_omitted));
        assert_eq!(args_omitted["doc"], json!(3));

        let mut args_zero = json!({ "doc": 0 });
        assert!(tracker.resolve_or_inject_doc_handle("pdf__doc_info", &mut args_zero));
        assert_eq!(args_zero["doc"], json!(3));

        // Mutating PDF call marks dirty and plans pdf__doc_save + pdf__doc_close
        tracker.record_tool_success(
            "pdf__tool_call",
            &json!({ "name": "form_fill", "arguments": { "doc": 3 } }),
            r#"{"ok": true}"#,
            false,
            ws,
        );
        assert!(tracker.has_dirty_handles());
        let save_plans = tracker.plan_autosave_calls(ws, &["filled.pdf".to_string()]);
        assert_eq!(save_plans.len(), 1);
        assert_eq!(save_plans[0].save_tool, "pdf__doc_save");
        assert_eq!(save_plans[0].args["doc"], json!(3));

        let close_plans = tracker.plan_autoclose_calls(Some("pdf"));
        assert_eq!(close_plans.len(), 1);
        assert_eq!(close_plans[0].close_tool, "pdf__doc_close");
        assert_eq!(close_plans[0].args["doc"], json!(3));
    }

    #[test]
    fn tracks_cad_vector_solid_dirty_state_and_pre_reset_guard() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path();
        let mut tracker = CraftSessionTracker::new();

        // CAD: fresh drawing is clean and does not trigger pre-reset checkpoint.
        tracker.record_tool_success("cad__new_drawing", &json!({}), r#"{"ok": true}"#, false, ws);
        assert!(!tracker.has_dirty_handles());
        assert!(!tracker.needs_cad_pre_reset_checkpoint("cad__new_drawing", &json!({})));
        assert!(tracker.has_design_activity());

        // CAD: read-only getvar keeps drawing clean.
        tracker.record_tool_success(
            "cad__execute",
            &json!({ "command": "getvar", "params": { "name": "INSUNITS" } }),
            r#"{"value": 4}"#,
            false,
            ws,
        );
        assert!(!tracker.cad_has_unsaved_entities());

        // CAD: drawing entity marks dirty + triggers pre-reset guard.
        tracker.record_tool_success(
            "cad__execute",
            &json!({ "command": "rectang", "params": { "p1": [0, 0], "p2": [8000, 24000] } }),
            r#"{"handle": "100"}"#,
            false,
            ws,
        );
        assert!(tracker.has_dirty_handles());
        assert!(tracker.cad_has_unsaved_entities());
        assert!(tracker.needs_cad_pre_reset_checkpoint("cad__new_drawing", &json!({})));
        assert!(!tracker.needs_cad_pre_reset_checkpoint(
            "cad__new_drawing",
            &json!({ "confirm_discard": true })
        ));
        let cp1 = tracker.next_cad_pre_reset_path(ws);
        assert!(cp1.to_string_lossy().ends_with(r"pre_reset_1.dxf"));
        tracker.record_cad_pre_reset_checkpoint();
        assert_eq!(tracker.cad_reset_count(), 1);
        assert!(!tracker.cad_has_unsaved_entities());
        let cp2 = tracker.next_cad_pre_reset_path(ws);
        assert!(cp2.to_string_lossy().ends_with(r"pre_reset_2.dxf"));

        // CAD autosave plans cad__save with {path}, no autoclose noop.
        let cad_plans = tracker.plan_autosave_calls(ws, &["house.dxf".to_string()]);
        assert_eq!(cad_plans.len(), 1);
        assert_eq!(cad_plans[0].save_tool, "cad__save");
        assert!(cad_plans[0].args.get("doc").is_none());
        assert!(tracker.plan_autoclose_calls(Some("cad")).is_empty());

        // CAD save clears dirty flag.
        tracker.record_tool_success(
            "cad__save",
            &json!({ "path": "house.dxf" }),
            r#"{"ok": true}"#,
            false,
            ws,
        );
        assert!(!tracker.has_dirty_handles());

        // Solid: implicit run_script marks dirty and plans solid__call_command file.save.
        tracker.record_tool_success(
            "solid__run_script",
            &json!({ "source": "solid.box({length: 10, width: 10, height: 10})" }),
            r#"{"value": {}}"#,
            false,
            ws,
        );
        let solid_plans = tracker.plan_autosave_calls(ws, &[]);
        assert_eq!(solid_plans.len(), 1);
        assert_eq!(solid_plans[0].save_tool, "solid__call_command");
        assert_eq!(solid_plans[0].args["command"], json!("file.save"));
        assert!(
            solid_plans[0].args["params"]["path"]
                .as_str()
                .unwrap()
                .ends_with("draft_model.sc")
        );

        // Vector: implicit draw_shape marks dirty and plans vector__save_file.
        tracker.record_tool_success(
            "vector__draw_shape",
            &json!({ "shape": "rectangle", "x": 0, "y": 0, "width": 100, "height": 100 }),
            r#"{"id": 2}"#,
            false,
            ws,
        );
        let all_plans = tracker.plan_autosave_calls(ws, &[]);
        assert!(all_plans.iter().any(|p| p.save_tool == "vector__save_file"));
    }
}
