//! Phase 2: CLI & MCP Introspection Engine for all 11 Craft applications.
//!
//! Probes CLI catalogs (`tools` JSON Schema for `pdf`, `commands --json` for
//! `word`/`grid`/`cad`/`fig`/`mail`/`photo`/`film`/`craft-anything`, plain-text
//! `commands` + exit-1-tolerant `--help` for `deck`/`note`), classifies
//! [`BatchTransport`], [`ExecutionMode`], and [`ActionGroup`], persists results
//! into SQLite (`installed_apps`, `command_index`, `mcp_tools`), and selectively
//! invalidates changed domains in `routing_cache.bin`.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use agent_mcp::McpToolInfo;
use agent_storage::{
    CommandIndexEntry, InstalledApp, InstalledAppStatus, McpToolEntry, Storage,
};
use agent_types::DataPaths;
use anyhow::{Context, Result};
use chrono::Utc;
use mcp_router::{ActionGroup, ExecutionMode, domain_scope_for_server};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::app_discovery::{
    compute_binary_version_hash, craft_app_descriptor, invalidate_routing_cache_for_apps,
};

const INTROSPECTION_CMD_TIMEOUT: Duration = Duration::from_secs(10);

/// Batch execution transport supported by a Craft CLI binary (per 11-app audit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchTransport {
    /// Reads batch script from stdin (`word`: `run --script -`, `film`: `run -`).
    Stdin,
    /// Requires a temp script file (`grid`: `.jsonl`, `deck`: `.txt`, `pdf`: `.json`, `cad`: `.scr`, `fig`: `.jsonl`).
    TempFile,
    /// Persistent stdio JSONL daemon (`photo`: `serve` + `batch`).
    Serve,
    /// Repeatable `--cmd` flags on a single invocation (`mail`).
    MultiCmd,
    /// No native batch transport (`note`, `craft-anything`).
    None,
}

impl BatchTransport {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Stdin => "stdin",
            Self::TempFile => "temp_file",
            Self::Serve => "serve",
            Self::MultiCmd => "multi_cmd",
            Self::None => "none",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "stdin" => Self::Stdin,
            "temp_file" | "temp-file" | "tempfile" => Self::TempFile,
            "serve" | "stdio_daemon" => Self::Serve,
            "multi_cmd" | "multi-cmd" | "multicmd" => Self::MultiCmd,
            _ => Self::None,
        }
    }
}

/// Normalized CLI command descriptor parsed from a Craft CLI binary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct IntrospectedCliCommand {
    pub command_name: String,
    pub summary: String,
    pub action_group: ActionGroup,
    pub execution_mode: ExecutionMode,
    pub read_only: bool,
    pub schema_json: Option<String>,
    pub batch_schema_json: Option<String>,
}

/// Report returned by [`IntrospectionEngine::introspect_app`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppIntrospectionReport {
    pub app_name: String,
    pub domain_scope: String,
    pub batch_transport: BatchTransport,
    pub cli_commands_indexed: usize,
    pub mcp_tools_indexed: usize,
    pub invalidated_cache_entries: usize,
}

/// Summary returned when introspecting multiple apps in a sync pass.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntrospectionSyncReport {
    pub apps_indexed: Vec<AppIntrospectionReport>,
    pub failed_apps: Vec<(String, String)>,
    pub total_cli_commands: usize,
    pub total_mcp_tools: usize,
    pub total_invalidated_cache_entries: usize,
}

/// Classifies the canonical [`BatchTransport`] for a Craft app based on the live CLI audits.
pub fn classify_batch_transport(app_name: &str) -> BatchTransport {
    match app_name.trim().to_ascii_lowercase().as_str() {
        "word" | "film" | "effect" => BatchTransport::Stdin,
        "grid" | "deck" | "pdf" | "cad" | "fig" => BatchTransport::TempFile,
        "photo" => BatchTransport::Serve,
        "mail" => BatchTransport::MultiCmd,
        "note" | "craft-anything" => BatchTransport::None,
        _ => BatchTransport::None,
    }
}

/// Classifies the preferred [`ExecutionMode`] for a CLI command given the app and transport.
pub fn classify_command_execution_mode(
    app_name: &str,
    command_name: &str,
    summary: &str,
    transport: BatchTransport,
) -> ExecutionMode {
    let app = app_name.trim().to_ascii_lowercase();
    let cmd = command_name.trim().to_ascii_lowercase();
    let desc = summary.trim().to_ascii_lowercase();

    // MailCraft HITL safety rule: send/delete/account mutations MUST go through MCP stateful.
    if app == "mail"
        && (cmd.contains("send")
            || cmd.contains("delete")
            || cmd.contains("remove_account")
            || cmd.contains("account"))
    {
        return ExecutionMode::McpStateful;
    }

    // GUI / interactive selection / bridge commands belong to MCP stateful.
    if cmd.starts_with("ui_")
        || cmd.contains("select_")
        || cmd.contains("pointer")
        || cmd.contains("bridge")
        || cmd.contains("wait_for_changes")
        || cmd.contains("list_windows")
        || cmd.contains("core_person_ask")
    {
        return ExecutionMode::McpStateful;
    }

    // Explicit batch / script runners.
    if matches!(cmd.as_str(), "run" | "batch" | "serve")
        || cmd.contains("batch")
        || desc.contains("batch")
    {
        return match transport {
            BatchTransport::None => ExecutionMode::CliDirect,
            _ => ExecutionMode::CliBatch,
        };
    }

    // One-shot stateless commands: info/inspect/convert/render/validate/split/merge/export.
    if matches!(
        cmd.as_str(),
        "info"
            | "inspect"
            | "text"
            | "cat"
            | "eval"
            | "check"
            | "validate"
            | "convert"
            | "render"
            | "export"
            | "export-dxf"
            | "vectors"
            | "combine"
            | "merge"
            | "split"
            | "extract"
            | "audit"
            | "probe"
            | "diff"
            | "tree"
            | "search"
            | "folders"
            | "list"
            | "show"
            | "triage"
            | "report"
    ) {
        return ExecutionMode::CliDirect;
    }

    // Default: NoteCraft prefers MCP for multi-step page edits; others prefer CliBatch if supported.
    if app == "note" {
        return ExecutionMode::McpStateful;
    }

    match transport {
        BatchTransport::Stdin | BatchTransport::TempFile | BatchTransport::Serve => {
            ExecutionMode::CliBatch
        }
        BatchTransport::MultiCmd => ExecutionMode::Hybrid,
        BatchTransport::None => ExecutionMode::CliDirect,
    }
}

/// Classifies the preferred [`ExecutionMode`] for an MCP tool.
pub fn classify_mcp_tool_execution_mode(
    app_name: &str,
    tool_name: &str,
    read_only: bool,
) -> ExecutionMode {
    let app = app_name.trim().to_ascii_lowercase();
    let name = tool_name.trim().to_ascii_lowercase();
    if app == "mail" && (name.contains("send") || name.contains("delete") || name.contains("account"))
    {
        return ExecutionMode::McpStateful;
    }
    if name.starts_with("ui_")
        || name.contains("select")
        || name.contains("undo")
        || name.contains("redo")
        || name.contains("preview")
    {
        return ExecutionMode::McpStateful;
    }
    if read_only {
        return ExecutionMode::Hybrid;
    }
    ExecutionMode::McpStateful
}

/// Introspects Craft CLI binaries and MCP tool catalogs, persists metadata to SQLite,
/// and selectively invalidates affected domains in `routing_cache.bin`.
pub struct IntrospectionEngine {
    paths: DataPaths,
    storage: Storage,
}

impl IntrospectionEngine {
    pub fn new(paths: DataPaths, storage: Storage) -> Self {
        Self { paths, storage }
    }

    /// Introspects a single Craft app (optional CLI binary + optional MCP tools list),
    /// persists `installed_apps`, `command_index`, and `mcp_tools`, and selectively
    /// invalidates ONLY that app/domain in `routing_cache.bin`.
    pub async fn introspect_app(
        &self,
        app_name: &str,
        cli_binary: Option<&Path>,
        mcp_endpoint: Option<&str>,
        mcp_tools: &[McpToolInfo],
    ) -> Result<AppIntrospectionReport> {
        let normalized_app = app_name.trim().to_ascii_lowercase();
        let domain_scope = domain_scope_for_server(&normalized_app)
            .or_else(|| craft_app_descriptor(&normalized_app).map(|d| d.domain_scope))
            .unwrap_or("app.custom")
            .to_string();
        let batch_transport = classify_batch_transport(&normalized_app);

        let version_hash = match cli_binary {
            Some(bin) if bin.is_file() => compute_binary_version_hash(bin, true)
                .await
                .unwrap_or_default(),
            _ => String::new(),
        };

        let existing = self
            .storage
            .get_installed_app(&normalized_app)
            .context("failed to read existing installed_app before introspection")?;
        let mut app_row = existing.unwrap_or_else(|| {
            InstalledApp::new(normalized_app.clone(), domain_scope.clone(), version_hash.clone())
        });
        app_row.domain = domain_scope.clone();
        if let Some(bin) = cli_binary {
            app_row.cli_path = Some(bin.to_string_lossy().to_string());
        }
        if let Some(ep) = mcp_endpoint {
            app_row.mcp_endpoint = Some(ep.to_string());
        }
        if !version_hash.is_empty() {
            app_row.version_hash = version_hash;
        }
        app_row.batch_transport = batch_transport.as_str().to_string();
        app_row.last_indexed_at = Some(Utc::now());
        app_row.status = InstalledAppStatus::Active;

        self.storage
            .upsert_installed_app(&app_row)
            .with_context(|| format!("failed to upsert installed_app `{normalized_app}`"))?;

        // 1. CLI introspection (if binary exists on disk).
        let cli_commands = match cli_binary {
            Some(bin) if bin.is_file() => {
                probe_cli_catalog(&normalized_app, bin, batch_transport).await
            }
            _ => Vec::new(),
        };

        let now = Utc::now();
        let cli_entries: Vec<CommandIndexEntry> = cli_commands
            .iter()
            .map(|c| CommandIndexEntry {
                id: format!("{}::{}", normalized_app, c.command_name),
                app_name: normalized_app.clone(),
                domain_scope: domain_scope.clone(),
                action_group: c.action_group.canonical_name().to_string(),
                command_name: c.command_name.clone(),
                execution_mode: c.execution_mode.canonical_name().to_string(),
                summary: c.summary.clone(),
                schema_json: c.schema_json.clone(),
                batch_schema_json: c.batch_schema_json.clone(),
                updated_at: now,
            })
            .collect();

        let cli_commands_indexed = if !cli_entries.is_empty() || cli_binary.is_some() {
            self.storage
                .replace_app_commands(&normalized_app, &cli_entries)
                .with_context(|| format!("failed to replace command_index for `{normalized_app}`"))?
        } else {
            0
        };

        // 2. MCP tool catalog persistence.
        let mcp_entries: Vec<McpToolEntry> = mcp_tools
            .iter()
            .map(|tool| {
                let read_only = tool
                    .annotations
                    .as_ref()
                    .and_then(|a| a.read_only_hint)
                    .unwrap_or(false);
                let action_group = ActionGroup::infer(&tool.name, &tool.description);
                let exec_mode = classify_mcp_tool_execution_mode(
                    &normalized_app,
                    &tool.name,
                    read_only,
                );
                let full_name = format!("{normalized_app}__{}", tool.name);
                let schema_json = serde_json::to_string(&tool.input_schema).ok();
                McpToolEntry {
                    full_name,
                    app_name: normalized_app.clone(),
                    tool_name: tool.name.clone(),
                    domain_scope: domain_scope.clone(),
                    action_group: action_group.canonical_name().to_string(),
                    execution_mode: exec_mode.canonical_name().to_string(),
                    read_only,
                    schema_json,
                    updated_at: now,
                }
            })
            .collect();

        let mcp_tools_indexed = if !mcp_entries.is_empty() {
            self.storage
                .replace_app_mcp_tools(&normalized_app, &mcp_entries)
                .with_context(|| format!("failed to replace mcp_tools for `{normalized_app}`"))?
        } else {
            0
        };

        // 3. Selective routing_cache.bin invalidation for ONLY this app/domain.
        let invalidated_cache_entries = invalidate_routing_cache_for_apps(
            &self.paths.routing_cache_path(),
            &[(normalized_app.clone(), domain_scope.clone())],
        );

        Ok(AppIntrospectionReport {
            app_name: normalized_app,
            domain_scope,
            batch_transport,
            cli_commands_indexed,
            mcp_tools_indexed,
            invalidated_cache_entries,
        })
    }
}

/// Returns `true` for apps whose CLI `--help` probe must be skipped (`note` exits 1,
/// `zalo` hangs and drops `ctdozlite.lock` in cwd).
pub(crate) fn should_skip_help_probe(app_name: &str) -> bool {
    matches!(app_name.trim().to_ascii_lowercase().as_str(), "note" | "zalo")
}

/// Probes a Craft CLI binary according to the 11-app audit rules.
async fn probe_cli_catalog(
    app_name: &str,
    binary_path: &Path,
    transport: BatchTransport,
) -> Vec<IntrospectedCliCommand> {
    let mut commands = Vec::new();
    match app_name {
        "zalo" => {
            // Zalo Lite is MCP-only; CLI probes hang or drop `ctdozlite.lock` in cwd.
            return commands;
        }
        "pdf" => {
            if let Some(out) = run_cli_probe(app_name, binary_path, &["tools"], false).await {
                commands = parse_pdf_tools_json(app_name, &out, transport);
            }
        }
        "word" | "grid" | "fig" | "mail" | "photo" | "film" | "effect" | "craft-anything" => {
            if let Some(out) =
                run_cli_probe(app_name, binary_path, &["commands", "--json"], false).await
            {
                commands = parse_commands_json(app_name, &out, transport);
            }
        }
        "cad" => {
            if let Some(out) = run_cli_probe(app_name, binary_path, &["commands"], false).await {
                commands = parse_commands_json(app_name, &out, transport);
            }
        }
        "deck" => {
            if let Some(out) = run_cli_probe(app_name, binary_path, &["commands"], false).await {
                commands = parse_plain_text_commands(app_name, &out, transport);
            }
        }
        "note" => {
            // NoteCraft `commands` is tolerated at exit 1; never probe `--help` (exits 1).
            if let Some(out) = run_cli_probe(app_name, binary_path, &["commands"], true).await {
                commands = parse_plain_text_commands(app_name, &out, transport);
            }
        }
        _ => {
            if let Some(out) =
                run_cli_probe(app_name, binary_path, &["commands", "--json"], false).await
            {
                commands = parse_commands_json(app_name, &out, transport);
            }
        }
    }

    // Fallback to `--help` subcommand extraction if primary catalog probe returned empty,
    // except for `note` and `zalo` which must never be probed with `--help`.
    if commands.is_empty() && !should_skip_help_probe(app_name) {
        if let Some(help_out) = run_cli_probe(app_name, binary_path, &["--help"], false).await {
            commands = parse_help_subcommands(app_name, &help_out, transport);
        }
    }

    commands
}

async fn run_cli_probe(
    app_name: &str,
    binary_path: &Path,
    args: &[&str],
    accept_exit_one: bool,
) -> Option<String> {
    let mut cmd = tokio::process::Command::new(binary_path);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    if crate::cli_executor::requires_isolated_cwd(app_name) {
        let isolated = std::env::temp_dir()
            .join("eaa-cli-probe")
            .join(app_name.trim().to_ascii_lowercase());
        let _ = std::fs::create_dir_all(&isolated);
        cmd.current_dir(&isolated);
    }
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let output = tokio::time::timeout(INTROSPECTION_CMD_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;

    let code = output.status.code().unwrap_or(-1);
    let ok_status = output.status.success() || (accept_exit_one && code == 1);
    if !ok_status {
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    if !stdout.trim().is_empty() {
        return Some(stdout);
    }
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    if !stderr.trim().is_empty() {
        return Some(stderr);
    }
    None
}

/// Parses `pdfcraft-cli tools` JSON output (`[{name/command, description, input_schema, read_only}, ...]`).
pub fn parse_pdf_tools_json(
    app_name: &str,
    raw: &str,
    transport: BatchTransport,
) -> Vec<IntrospectedCliCommand> {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let items = if let Some(arr) = val.as_array() {
        arr.as_slice()
    } else if let Some(arr) = val.get("tools").and_then(Value::as_array) {
        arr.as_slice()
    } else {
        return Vec::new();
    };

    let mut out = Vec::with_capacity(items.len());
    let mut seen = BTreeSet::new();
    for item in items {
        let name = item
            .get("command")
            .or_else(|| item.get("name"))
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if name.is_empty() || !seen.insert(name.to_string()) {
            continue;
        }
        let summary = item
            .get("description")
            .or_else(|| item.get("summary"))
            .or_else(|| item.get("label"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let read_only = item
            .get("read_only")
            .or_else(|| item.get("readOnly"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let schema_json = item
            .get("input_schema")
            .or_else(|| item.get("inputSchema"))
            .or_else(|| item.get("params"))
            .and_then(|s| serde_json::to_string(s).ok());
        let action_group = ActionGroup::infer(name, &summary);
        let execution_mode = if read_only {
            ExecutionMode::CliDirect
        } else {
            classify_command_execution_mode(app_name, name, &summary, transport)
        };
        out.push(IntrospectedCliCommand {
            command_name: name.to_string(),
            summary,
            action_group,
            execution_mode,
            read_only,
            schema_json,
            batch_schema_json: None,
        });
    }
    out
}

/// Parses `commands --json` output from `word`, `grid`, `cad`, `fig`, `mail`, `photo`, `film`, `craft-anything`.
pub fn parse_commands_json(
    app_name: &str,
    raw: &str,
    transport: BatchTransport,
) -> Vec<IntrospectedCliCommand> {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let items = if let Some(arr) = val.as_array() {
        arr.as_slice()
    } else if let Some(arr) = val
        .get("commands")
        .or_else(|| val.get("tools"))
        .and_then(Value::as_array)
    {
        arr.as_slice()
    } else {
        return Vec::new();
    };

    let mut out = Vec::with_capacity(items.len());
    let mut seen = BTreeSet::new();
    for item in items {
        let name = item
            .get("id")
            .or_else(|| item.get("command"))
            .or_else(|| item.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if name.is_empty() || !seen.insert(name.to_string()) {
            continue;
        }
        let summary = item
            .get("label")
            .or_else(|| item.get("description"))
            .or_else(|| item.get("summary"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let read_only = item
            .get("mutates")
            .and_then(Value::as_bool)
            .map(|m| !m)
            .or_else(|| item.get("read_only").and_then(Value::as_bool))
            .unwrap_or(false);
        let schema_json = item
            .get("params")
            .or_else(|| item.get("input_schema"))
            .and_then(|p| serde_json::to_string(p).ok());
        let action_group = ActionGroup::infer(name, &summary);
        let execution_mode = classify_command_execution_mode(app_name, name, &summary, transport);

        out.push(IntrospectedCliCommand {
            command_name: name.to_string(),
            summary,
            action_group,
            execution_mode,
            read_only,
            schema_json,
            batch_schema_json: None,
        });
    }
    out
}

/// Parses plain-text `commands` listings (used by `deckcraft-cli` and `notecraft-cli`).
pub fn parse_plain_text_commands(
    app_name: &str,
    raw: &str,
    transport: BatchTransport,
) -> Vec<IntrospectedCliCommand> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('#')
            || trimmed.starts_with("Usage:")
            || trimmed.starts_with("USAGE:")
            || trimmed.starts_with("Commands:")
            || trimmed.starts_with("Available")
            || trimmed.starts_with("---")
        {
            continue;
        }
        let mut parts = trimmed.splitn(2, |c: char| c.is_whitespace() || c == ':' || c == '\t');
        let Some(cmd_raw) = parts.next() else {
            continue;
        };
        let cmd = cmd_raw.trim_matches(|c: char| c == '-' || c == '*' || c == '`' || c == ':');
        if cmd.is_empty()
            || cmd.len() > 80
            || !cmd
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
        {
            continue;
        }
        if !seen.insert(cmd.to_string()) {
            continue;
        }
        let summary = parts
            .next()
            .unwrap_or("")
            .trim()
            .trim_start_matches('-')
            .trim()
            .to_string();
        let action_group = ActionGroup::infer(cmd, &summary);
        let execution_mode = classify_command_execution_mode(app_name, cmd, &summary, transport);
        out.push(IntrospectedCliCommand {
            command_name: cmd.to_string(),
            summary,
            action_group,
            execution_mode,
            read_only: action_group == ActionGroup::Inspect,
            schema_json: None,
            batch_schema_json: None,
        });
    }
    out
}

/// Extracts subcommands from `--help` text (also accepts `notecraft-cli --help` exit-1 output).
pub fn parse_help_subcommands(
    app_name: &str,
    raw: &str,
    transport: BatchTransport,
) -> Vec<IntrospectedCliCommand> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut in_commands_section = false;

    for line in raw.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("commands:") || lower.starts_with("subcommands:") {
            in_commands_section = true;
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        if in_commands_section
            && (lower.starts_with("options:")
                || lower.starts_with("flags:")
                || lower.starts_with("examples:")
                || lower.starts_with("environment:"))
        {
            in_commands_section = false;
            continue;
        }
        if !in_commands_section && !line.starts_with("  ") {
            continue;
        }
        if trimmed.starts_with('-') {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let Some(cmd) = parts.next() else {
            continue;
        };
        if cmd.is_empty()
            || !cmd
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            continue;
        }
        if !seen.insert(cmd.to_string()) {
            continue;
        }
        let summary = parts.next().unwrap_or("").trim().to_string();
        let action_group = ActionGroup::infer(cmd, &summary);
        let execution_mode = classify_command_execution_mode(app_name, cmd, &summary, transport);
        out.push(IntrospectedCliCommand {
            command_name: cmd.to_string(),
            summary,
            action_group,
            execution_mode,
            read_only: action_group == ActionGroup::Inspect,
            schema_json: None,
            batch_schema_json: None,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use mcp_router::{AppDomain, SemanticRoutingCache};
    use serde_json::json;

    #[test]
    fn classifies_all_11_app_batch_transports() {
        assert_eq!(classify_batch_transport("word"), BatchTransport::Stdin);
        assert_eq!(classify_batch_transport("film"), BatchTransport::Stdin);
        assert_eq!(classify_batch_transport("grid"), BatchTransport::TempFile);
        assert_eq!(classify_batch_transport("deck"), BatchTransport::TempFile);
        assert_eq!(classify_batch_transport("pdf"), BatchTransport::TempFile);
        assert_eq!(classify_batch_transport("cad"), BatchTransport::TempFile);
        assert_eq!(classify_batch_transport("fig"), BatchTransport::TempFile);
        assert_eq!(classify_batch_transport("photo"), BatchTransport::Serve);
        assert_eq!(classify_batch_transport("mail"), BatchTransport::MultiCmd);
        assert_eq!(classify_batch_transport("note"), BatchTransport::None);
        assert_eq!(classify_batch_transport("film"), BatchTransport::Stdin);
        assert_eq!(classify_batch_transport("effect"), BatchTransport::Stdin);
        assert_eq!(
            classify_batch_transport("craft-anything"),
            BatchTransport::None
        );
    }

    #[test]
    fn parses_pdf_tools_json_and_commands_json_and_plain_text() {
        let pdf_raw = json!([
            {
                "command": "merge",
                "description": "Combine multiple PDF files",
                "read_only": false,
                "input_schema": { "type": "object", "required": ["inputs", "output"] }
            },
            {
                "command": "info",
                "description": "Inspect PDF metadata",
                "read_only": true
            }
        ])
        .to_string();
        let pdf_cmds = parse_pdf_tools_json("pdf", &pdf_raw, BatchTransport::TempFile);
        assert_eq!(pdf_cmds.len(), 2);
        assert_eq!(pdf_cmds[0].command_name, "merge");
        assert!(pdf_cmds[0].schema_json.is_some());
        assert_eq!(pdf_cmds[1].execution_mode, ExecutionMode::CliDirect);

        let word_raw = json!([
            { "id": "text.insert", "label": "Insert text at cursor", "mutates": true },
            { "id": "file.export_pdf", "label": "Export document to PDF", "mutates": false }
        ])
        .to_string();
        let word_cmds = parse_commands_json("word", &word_raw, BatchTransport::Stdin);
        assert_eq!(word_cmds.len(), 2);
        assert_eq!(word_cmds[0].execution_mode, ExecutionMode::CliBatch);
        assert!(word_cmds[1].read_only);

        let deck_raw = "Commands:\n  slide.add    Add a new slide\n  export.pdf   Export deck to PDF\n";
        let deck_cmds = parse_plain_text_commands("deck", deck_raw, BatchTransport::TempFile);
        assert_eq!(deck_cmds.len(), 2);
        assert_eq!(deck_cmds[0].command_name, "slide.add");
        assert_eq!(deck_cmds[1].action_group, ActionGroup::ConvertExport);

        let note_help = "Usage: notecraft-cli <command>\n\nCommands:\n  tree     Show page tree\n  search   Search notes\n\nOptions:\n  --help   Show help\n";
        let note_cmds = parse_help_subcommands("note", note_help, BatchTransport::None);
        assert_eq!(note_cmds.len(), 2);
        assert_eq!(note_cmds[0].command_name, "tree");
    }

    #[tokio::test]
    async fn introspect_app_persists_mcp_tools_and_selectively_invalidates_cache() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = DataPaths::from_root(dir.path().to_path_buf());
        paths.ensure_dirs().expect("dirs");
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).expect("storage");

        let mut cache = SemanticRoutingCache::new();
        cache.record(
            vec![1.0, 0.0],
            Some(AppDomain::Word),
            vec!["word__inspect".to_string()],
        );
        cache.record(
            vec![0.0, 1.0],
            Some(AppDomain::Excel),
            vec!["grid__cat".to_string()],
        );
        cache
            .save_bincode(&paths.routing_cache_path())
            .expect("save cache");

        let engine = IntrospectionEngine::new(paths.clone(), storage.clone());
        let tools = vec![McpToolInfo {
            name: "inspect".to_string(),
            description: "Inspect document structure".to_string(),
            input_schema: json!({"type": "object"}),
            annotations: None,
        }];

        let report = engine
            .introspect_app("word", None, Some("stdio://wordcraft-cli"), &tools)
            .await
            .expect("introspect");
        assert_eq!(report.app_name, "word");
        assert_eq!(report.domain_scope, "office.document");
        assert_eq!(report.batch_transport, BatchTransport::Stdin);
        assert_eq!(report.mcp_tools_indexed, 1);
        assert_eq!(report.invalidated_cache_entries, 1);

        // Verify SQLite persistence.
        let stored_app = storage
            .get_installed_app("word")
            .expect("get app")
            .expect("exists");
        assert_eq!(stored_app.batch_transport, "stdin");
        let stored_tools = storage
            .list_app_mcp_tools(Some("word"))
            .expect("list mcp tools");
        assert_eq!(stored_tools.len(), 1);

        // Verify grid cache entry remained untouched.
        let reloaded =
            SemanticRoutingCache::load_bincode(&paths.routing_cache_path()).expect("reload cache");
        assert_eq!(reloaded.len(), 1);
    }

    #[tokio::test]
    async fn skips_help_probe_for_note_and_zalo() {
        assert!(should_skip_help_probe("note"));
        assert!(should_skip_help_probe("ZALO"));
        assert!(!should_skip_help_probe("word"));
        assert!(!should_skip_help_probe("deck"));

        // Probing `zalo` must return empty immediately without spawning any binary.
        let nonexistent = Path::new("nonexistent-zalo-binary");
        let cmds = probe_cli_catalog("zalo", nonexistent, BatchTransport::None).await;
        assert!(cmds.is_empty());
    }
}
