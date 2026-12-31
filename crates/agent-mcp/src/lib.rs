pub mod auth;
pub mod capability_cache;
pub mod file_handoff;
pub mod http;
pub mod path_jail;
pub mod sandbox;
pub mod schema_pinning;

pub use capability_cache::{
    CachedServerCapabilities, MAX_DIGEST_CHARS_PER_SERVER, McpCapabilityCache,
    extract_compact_commands_from_text, server_fingerprint,
};
pub use file_handoff::{
    FileExecutionOwner, FileHandoffGuard, FileLockHandoff, FileOwnershipRecord,
    canonicalize_handoff_path,
};
pub use path_jail::{
    PathJail, PathJailError, canonicalize_safe, is_windows_drive_relative_path,
    strip_windows_verbatim_prefix,
};
pub use sandbox::{
    DEFAULT_MAX_ACTIVE_PROCESSES, DEFAULT_MAX_MEMORY_BYTES, McpProcessAuditEvent,
    McpProcessAuditKind, McpSandboxAuditLog, PreparedCommand, ProcessSandboxGuard, SandboxConfig,
    SandboxMode, SandboxRunner, default_env_allowlist, default_max_active_processes,
    default_max_memory_bytes, is_sensitive_env_key, validate_docker_mount_path,
};
pub use schema_pinning::{
    McpSchemaPinStore, PinCheckReport, PinEnforcementMode, SCHEMA_PINS_SIDECAR_FILENAME,
    ToolPinEntry, ToolPinMismatch, canonicalize_json_value, compute_tool_schema_hash,
    sidecar_path_for_cache,
};

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_types::{McpServerConfig, McpTransportKind, ToolSpec};
use async_trait::async_trait;
use auth::{NoopSecretResolver, SecretResolver};
use futures::stream::{self, StreamExt};
use http::HttpMcpClient;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{Mutex, Notify, oneshot};

pub const DEFAULT_MAX_ACTIVE_TOOLS: usize = 128;
pub const MAX_MCP_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
pub const DEFAULT_IDLE_TTL: Duration = Duration::from_secs(300);
pub const DEFAULT_GRACEFUL_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
/// Minimum MCP initialization timeout for servers with slow cold start (e.g. EffectCraft).
pub const EFFECT_MIN_INIT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_CRASH_RESTARTS: usize = 2;
const MCP_CONCURRENT_PROBES: usize = 6;

/// Returns `true` when `server_name` / `cfg` is known to drop lock/scratch files in its
/// working directory (e.g. `zalo`/`ctdozlite` -> `ctdozlite.lock`, `mail` -> `.lock`)
/// and therefore must be spawned with an isolated scratch `current_dir`.
pub fn requires_isolated_cwd(server_name: &str, cfg: &McpServerConfig) -> bool {
    let name_lower = server_name.trim().to_ascii_lowercase();
    if matches!(name_lower.as_str(), "zalo" | "mail") {
        return true;
    }
    let cmd_stem = std::path::Path::new(&cfg.command)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    cmd_stem.contains("ctdozlite")
        || cmd_stem == "zalo"
        || cmd_stem == "zalo-cli"
        || cmd_stem == "mailcraft"
        || cmd_stem.starts_with("mailcraft-")
}

/// Returns an isolated per-server scratch working directory under `std::env::temp_dir()`.
pub fn isolated_server_cwd(server_name: &str) -> std::path::PathBuf {
    let sanitized: String = server_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let dir_name = if sanitized.is_empty() {
        "server".to_string()
    } else {
        sanitized
    };
    std::env::temp_dir()
        .join("enterprise-ai-agent-mcp-cwd")
        .join(dir_name)
}

/// Resolves the isolated `current_dir` to assign before spawning `server_name`, if required.
pub fn resolve_spawn_cwd(server_name: &str, cfg: &McpServerConfig) -> Option<std::path::PathBuf> {
    if requires_isolated_cwd(server_name, cfg) {
        Some(isolated_server_cwd(server_name))
    } else {
        None
    }
}

/// Returns the effective MCP initialization timeout for `server_name`.
/// Raises the timeout floor to at least [`EFFECT_MIN_INIT_TIMEOUT`] (15s) for `effect`.
pub fn effective_init_timeout(server_name: &str, requested: Duration) -> Duration {
    let lower = server_name.trim().to_ascii_lowercase();
    if lower == "effect" || lower.starts_with("effectcraft") {
        requested.max(EFFECT_MIN_INIT_TIMEOUT)
    } else {
        requested
    }
}

/// Returns `false` for servers whose binaries hang or exit non-zero on `--help` probing
/// (`note`, `zalo`), so callers must never probe them with `--help`.
pub fn allows_help_probe(server_name: &str) -> bool {
    let lower = server_name.trim().to_ascii_lowercase();
    !matches!(lower.as_str(), "note" | "zalo")
}

fn is_non_transient_spawn_error(err: &McpError) -> bool {
    match err {
        McpError::UnknownServer(_)
        | McpError::ServerDisabled(_)
        | McpError::InvalidToolName(_)
        | McpError::Auth(_)
        | McpError::PinMismatch { .. }
        | McpError::PathViolation(_) => true,
        McpError::Spawn { source, .. } => matches!(
            source.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
        ),
        _ => false,
    }
}

pub(crate) fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Error)]
pub enum McpError {
    #[error("unknown MCP server: {0}")]
    UnknownServer(String),
    #[error("MCP server `{0}` is disabled")]
    ServerDisabled(String),
    #[error("invalid namespaced tool name `{0}` (expected <server>__<tool>)")]
    InvalidToolName(String),
    #[error("failed to spawn MCP server `{server}`: {source}")]
    Spawn {
        server: String,
        source: std::io::Error,
    },
    #[error("MCP transport closed unexpectedly")]
    TransportClosed,
    #[error(
        "MCP request timed out after {0:?} — if reading or processing a large file, try smaller chunks or page/line ranges"
    )]
    Timeout(Duration),
    #[error("MCP payload from server `{server}` exceeded {max_bytes} bytes")]
    PayloadTooLarge { server: String, max_bytes: usize },
    #[error("MCP protocol error: {0}")]
    Protocol(String),
    #[error("MCP authentication error: {0}")]
    Auth(String),
    #[error("MCP HTTP transport error: {0}")]
    Http(String),
    #[error("MCP schema pin mismatch for `{server}__{tool}` (expected `{expected_hash}`, actual `{actual_hash}`): {reason}")]
    PinMismatch {
        server: String,
        tool: String,
        expected_hash: String,
        actual_hash: String,
        reason: String,
    },
    #[error("MCP path violation: {0}")]
    PathViolation(String),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, McpError>;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolAnnotations {
    #[serde(default)]
    pub read_only_hint: Option<bool>,
    #[serde(default)]
    pub destructive_hint: Option<bool>,
    #[serde(default)]
    pub idempotent_hint: Option<bool>,
    #[serde(default)]
    pub open_world_hint: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpToolInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, rename = "inputSchema")]
    pub input_schema: Value,
    #[serde(default)]
    pub annotations: Option<McpToolAnnotations>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpImageContent {
    pub mime_type: String,
    pub data: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct McpCallResult {
    pub text: String,
    pub structured: Option<Value>,
    pub is_error: bool,
    #[serde(default)]
    pub images: Vec<McpImageContent>,
}

pub(crate) fn parse_call_tool_result(res: &Value) -> McpCallResult {
    let is_error = res
        .get("isError")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let structured = res
        .get("structuredContent")
        .cloned()
        .filter(|v| !v.is_null());

    let mut text_parts = Vec::new();
    let mut images = Vec::new();
    if let Some(arr) = res.get("content").and_then(|v| v.as_array()) {
        for item in arr {
            let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if item_type == "image" {
                let data = item
                    .get("data")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                if !data.is_empty() {
                    let mime_type = item
                        .get("mimeType")
                        .or_else(|| item.get("mime_type"))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("image/png");
                    images.push(McpImageContent {
                        mime_type: mime_type.to_string(),
                        data: data.to_string(),
                    });
                }
            } else if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                if !t.trim().is_empty() {
                    text_parts.push(t.to_string());
                }
            } else if item_type == "resource"
                && let Some(res_obj) = item.get("resource")
            {
                if let Some(rt) = res_obj
                    .get("text")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                {
                    text_parts.push(rt.to_string());
                } else if let Some(uri) = res_obj
                    .get("uri")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                {
                    text_parts.push(format!("[resource: {uri}]"));
                }
            }
        }
    }

    let mut text = text_parts.join("\n");
    if text.trim().is_empty() {
        if let Some(s) = &structured {
            text = serde_json::to_string(s).unwrap_or_default();
        } else if !images.is_empty() {
            let mimes: Vec<&str> = images.iter().map(|i| i.mime_type.as_str()).collect();
            text = format!(
                "[MCP returned {} image(s): {}]",
                images.len(),
                mimes.join(", ")
            );
        } else if is_error {
            text = "MCP tool returned an error (isError: true) with no diagnostic text."
                .to_string();
        }
    } else {
        if let Some(s) = &structured {
            let s_json = serde_json::to_string(s).unwrap_or_default();
            if !s_json.is_empty()
                && s_json != "null"
                && s_json != "{}"
                && s_json.len() <= 4096
                && text.trim() != s_json.trim()
                && text.trim().len() < 200
                && !text.contains(&s_json)
            {
                text = format!("{text}\n[structuredContent]: {s_json}");
            }
        }
        if !images.is_empty() {
            let mimes: Vec<&str> = images.iter().map(|i| i.mime_type.as_str()).collect();
            text = format!(
                "{text}\n[attached {} image(s): {}]",
                images.len(),
                mimes.join(", ")
            );
        }
    }

    McpCallResult {
        text,
        structured,
        is_error,
        images,
    }
}

#[async_trait]
pub trait McpTransport: Send + Sync {
    async fn list_tools(&self) -> Result<Vec<McpToolInfo>>;
    async fn call_tool(&self, name: &str, arguments: Value) -> Result<McpCallResult>;
    async fn server_instructions(&self) -> Option<String> {
        None
    }
    async fn ping(&self) -> Result<()> {
        Ok(())
    }
    async fn is_alive(&self) -> bool;
    async fn process_id(&self) -> Option<u32> {
        None
    }
    async fn shutdown(&self) -> Result<()>;
}

type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>;

struct PendingCleanupGuard {
    id: u64,
    pending: PendingMap,
    armed: bool,
}

impl PendingCleanupGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PendingCleanupGuard {
    fn drop(&mut self) {
        if self.armed {
            if let Ok(mut map) = self.pending.try_lock() {
                map.remove(&self.id);
            } else {
                let pending = Arc::clone(&self.pending);
                let id = self.id;
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        pending.lock().await.remove(&id);
                    });
                }
            }
        }
    }
}

const OVERSIZED_PREFIX_KEEP_BYTES: usize = 8192;

#[derive(Debug, PartialEq, Eq)]
enum BoundedLine {
    Eof,
    Line(String),
    TooLarge { prefix: Vec<u8> },
}

/// Read a single newline-delimited message capped at `max_bytes`.
/// If a line exceeds `max_bytes`, drains the remainder of the line up to `\n`
/// without allocating unbounded memory and returns `BoundedLine::TooLarge`.
async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<BoundedLine> {
    let mut buf: Vec<u8> = Vec::new();
    let mut exceeded = false;

    loop {
        let avail = reader.fill_buf().await?;
        if avail.is_empty() {
            if exceeded {
                return Ok(BoundedLine::TooLarge { prefix: buf });
            }
            if buf.is_empty() {
                return Ok(BoundedLine::Eof);
            }
            if buf.ends_with(b"\r") {
                buf.pop();
            }
            return Ok(BoundedLine::Line(
                String::from_utf8_lossy(&buf).into_owned(),
            ));
        }

        if let Some(nl_pos) = avail.iter().position(|&b| b == b'\n') {
            let consume_len = nl_pos + 1;
            if !exceeded {
                let chunk = &avail[..nl_pos];
                if buf.len() + chunk.len() > max_bytes {
                    let keep = max_bytes.saturating_sub(buf.len()).min(chunk.len());
                    buf.extend_from_slice(&chunk[..keep]);
                    buf.truncate(OVERSIZED_PREFIX_KEEP_BYTES);
                    buf.shrink_to_fit();
                    exceeded = true;
                } else {
                    buf.extend_from_slice(chunk);
                }
            }
            reader.consume(consume_len);
            if exceeded {
                return Ok(BoundedLine::TooLarge { prefix: buf });
            }
            if buf.ends_with(b"\r") {
                buf.pop();
            }
            return Ok(BoundedLine::Line(
                String::from_utf8_lossy(&buf).into_owned(),
            ));
        } else {
            let avail_len = avail.len();
            if !exceeded {
                if buf.len() + avail_len > max_bytes {
                    let keep = max_bytes.saturating_sub(buf.len()).min(avail_len);
                    buf.extend_from_slice(&avail[..keep]);
                    buf.truncate(OVERSIZED_PREFIX_KEEP_BYTES);
                    buf.shrink_to_fit();
                    exceeded = true;
                } else {
                    buf.extend_from_slice(avail);
                }
            }
            reader.consume(avail_len);
        }
    }
}

/// Best-effort extraction of numeric JSON-RPC `"id"` from a truncated line prefix.
fn extract_jsonrpc_id_from_prefix(prefix: &[u8]) -> Option<u64> {
    let text = String::from_utf8_lossy(prefix);
    let mut rest: &str = text.as_ref();
    while let Some(idx) = rest.find("\"id\"") {
        let after_key = rest[idx + 4..].trim_start();
        if let Some(after_colon) = after_key.strip_prefix(':') {
            let after_ws = after_colon.trim_start();
            let digits: String = after_ws
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if !digits.is_empty()
                && let Ok(id) = digits.parse::<u64>()
            {
                return Some(id);
            }
        }
        rest = &rest[idx + 4..];
    }
    None
}

pub struct StdioMcpClient {
    server_name: String,
    command: String,
    child_pid: Option<u32>,
    working_dir: Option<std::path::PathBuf>,
    windows_job_attached: bool,
    max_memory_bytes: Option<u64>,
    max_active_processes: Option<u32>,
    audit_log: McpSandboxAuditLog,
    shutdown_recorded: AtomicBool,
    stdin: Arc<Mutex<ChildStdin>>,
    pending: PendingMap,
    next_id: AtomicU64,
    alive: Arc<AtomicBool>,
    child: Arc<Mutex<Child>>,
    instructions: Option<String>,
    stderr_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    reader_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    _sandbox_guard: Option<ProcessSandboxGuard>,
}

impl StdioMcpClient {
    pub async fn spawn(server_name: &str, cfg: &McpServerConfig) -> Result<Self> {
        Self::spawn_with_timeout(server_name, cfg, Duration::from_secs(30)).await
    }

    pub async fn spawn_with_timeout(
        server_name: &str,
        cfg: &McpServerConfig,
        init_timeout: Duration,
    ) -> Result<Self> {
        Self::spawn_with_sandbox(server_name, cfg, init_timeout, &SandboxRunner::default()).await
    }

    pub async fn spawn_with_sandbox(
        server_name: &str,
        cfg: &McpServerConfig,
        init_timeout: Duration,
        sandbox: &SandboxRunner,
    ) -> Result<Self> {
        let effective_timeout = effective_init_timeout(server_name, init_timeout);
        let max_memory_bytes = sandbox.config().max_memory_bytes;
        let max_active_processes = sandbox.config().max_active_processes;

        // Validate and lock working directory strictly BEFORE spawning the subprocess.
        let resolved_cwd = match sandbox.resolve_and_validate_working_dir(server_name, cfg) {
            Ok(cwd) => cwd,
            Err(err) => {
                sandbox.record_audit(McpProcessAuditEvent {
                    timestamp_ms: now_epoch_ms(),
                    kind: McpProcessAuditKind::SpawnDenied,
                    server_name: server_name.to_string(),
                    command: cfg.command.clone(),
                    pid: None,
                    working_dir: sandbox.config().working_dir.clone(),
                    windows_job_attached: false,
                    max_memory_bytes,
                    max_active_processes,
                    scrubbed_env_count: 0,
                    reason: Some(err.to_string()),
                });
                return Err(err);
            }
        };

        let (mut cmd, scrubbed_env_count) = sandbox.to_tokio_command_with_stats(cfg);
        let effective_cwd = if let Err(err) = std::fs::create_dir_all(&resolved_cwd) {
            if sandbox.config().allowed_workspace_root.is_some()
                || sandbox.config().working_dir.is_some()
            {
                let mcp_err = McpError::Spawn {
                    server: server_name.to_string(),
                    source: err,
                };
                sandbox.record_audit(McpProcessAuditEvent {
                    timestamp_ms: now_epoch_ms(),
                    kind: McpProcessAuditKind::SpawnFailed,
                    server_name: server_name.to_string(),
                    command: cfg.command.clone(),
                    pid: None,
                    working_dir: Some(resolved_cwd),
                    windows_job_attached: false,
                    max_memory_bytes,
                    max_active_processes,
                    scrubbed_env_count,
                    reason: Some(mcp_err.to_string()),
                });
                return Err(mcp_err);
            }
            tracing::warn!(
                server = %server_name,
                cwd = %resolved_cwd.display(),
                error = %err,
                "failed creating isolated MCP working directory; falling back to temp_dir"
            );
            std::env::temp_dir()
        } else {
            resolved_cwd
        };
        cmd.current_dir(&effective_cwd);

        let mut child = cmd.spawn().map_err(|source| {
            let err = McpError::Spawn {
                server: server_name.to_string(),
                source,
            };
            sandbox.record_audit(McpProcessAuditEvent {
                timestamp_ms: now_epoch_ms(),
                kind: McpProcessAuditKind::SpawnFailed,
                server_name: server_name.to_string(),
                command: cfg.command.clone(),
                pid: None,
                working_dir: Some(effective_cwd.clone()),
                windows_job_attached: false,
                max_memory_bytes,
                max_active_processes,
                scrubbed_env_count,
                reason: Some(err.to_string()),
            });
            err
        })?;
        let child_pid = child.id();
        let sandbox_guard = match sandbox.try_attach_child_process_with_context(
            &child,
            server_name,
            &cfg.command,
            Some(effective_cwd.clone()),
        ) {
            Ok(guard) => guard,
            Err(source) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                let err = McpError::Spawn {
                    server: server_name.to_string(),
                    source,
                };
                sandbox.record_audit(McpProcessAuditEvent {
                    timestamp_ms: now_epoch_ms(),
                    kind: McpProcessAuditKind::SpawnFailed,
                    server_name: server_name.to_string(),
                    command: cfg.command.clone(),
                    pid: child_pid,
                    working_dir: Some(effective_cwd.clone()),
                    windows_job_attached: false,
                    max_memory_bytes,
                    max_active_processes,
                    scrubbed_env_count,
                    reason: Some(err.to_string()),
                });
                return Err(err);
            }
        };
        let windows_job_attached = sandbox_guard
            .as_ref()
            .is_some_and(ProcessSandboxGuard::is_windows_job_attached);

        sandbox.record_audit(McpProcessAuditEvent {
            timestamp_ms: now_epoch_ms(),
            kind: McpProcessAuditKind::Spawned,
            server_name: server_name.to_string(),
            command: cfg.command.clone(),
            pid: child_pid,
            working_dir: Some(effective_cwd.clone()),
            windows_job_attached,
            max_memory_bytes,
            max_active_processes,
            scrubbed_env_count,
            reason: None,
        });

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| McpError::Protocol("missing child stdin".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| McpError::Protocol("missing child stdout".to_string()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| McpError::Protocol("missing child stderr".to_string()))?;

        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));

        // Drain stderr in a dedicated task to prevent pipe deadlocks.
        let err_server = server_name.to_string();
        let stderr_handle = tokio::spawn(async move {
            let mut reader = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                tracing::debug!(server = %err_server, "mcp stderr: {}", line);
            }
        });

        // Read newline-delimited JSON-RPC responses from stdout with a strict line cap.
        let out_pending = Arc::clone(&pending);
        let out_alive = Arc::clone(&alive);
        let out_server = server_name.to_string();
        let reader_handle = tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            loop {
                let line = match read_bounded_line(&mut reader, MAX_MCP_MESSAGE_BYTES).await {
                    Ok(BoundedLine::Eof) => break,
                    Ok(BoundedLine::TooLarge { prefix }) => {
                        let id_opt = extract_jsonrpc_id_from_prefix(&prefix);
                        tracing::warn!(
                            server = %out_server,
                            max_bytes = MAX_MCP_MESSAGE_BYTES,
                            request_id = ?id_opt,
                            "MCP stdout message exceeded max size; drained oversized line"
                        );
                        if let Some(id) = id_opt
                            && let Some(tx) = out_pending.lock().await.remove(&id)
                        {
                            let _ = tx.send(Err(McpError::PayloadTooLarge {
                                server: out_server.clone(),
                                max_bytes: MAX_MCP_MESSAGE_BYTES,
                            }));
                        }
                        continue;
                    }
                    Ok(BoundedLine::Line(line)) => line,
                    Err(e) => {
                        tracing::warn!(server = %out_server, "error reading mcp stdout: {e}");
                        break;
                    }
                };

                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let val: Value = match serde_json::from_str(trimmed) {
                    Ok(v) => v,
                    Err(e) => {
                        tracing::warn!(server = %out_server, "invalid json from mcp stdout: {e}");
                        continue;
                    }
                };
                let Some(id) = val.get("id").and_then(|v| v.as_u64()) else {
                    continue;
                };
                if let Some(tx) = out_pending.lock().await.remove(&id) {
                    if let Some(err) = val.get("error") {
                        let code = err.get("code").and_then(|c| c.as_i64());
                        let raw_msg = err
                            .get("message")
                            .and_then(|m| m.as_str())
                            .unwrap_or("unknown json-rpc error");
                        let msg = if code == Some(-32601)
                            && !raw_msg.to_ascii_lowercase().contains("method not found")
                        {
                            format!("method not found (-32601): {raw_msg}")
                        } else {
                            raw_msg.to_string()
                        };
                        let _ = tx.send(Err(McpError::Protocol(msg)));
                    } else {
                        let result = val.get("result").cloned().unwrap_or(Value::Null);
                        let _ = tx.send(Ok(result));
                    }
                }
            }

            out_alive.store(false, Ordering::SeqCst);
            let mut map = out_pending.lock().await;
            for (_, tx) in map.drain() {
                let _ = tx.send(Err(McpError::TransportClosed));
            }
        });

        let mut client = Self {
            server_name: server_name.to_string(),
            command: cfg.command.clone(),
            child_pid,
            working_dir: Some(effective_cwd),
            windows_job_attached,
            max_memory_bytes,
            max_active_processes,
            audit_log: sandbox.audit_log(),
            shutdown_recorded: AtomicBool::new(false),
            stdin: Arc::new(Mutex::new(stdin)),
            pending,
            next_id: AtomicU64::new(1),
            alive,
            child: Arc::new(Mutex::new(child)),
            instructions: None,
            stderr_task: Mutex::new(Some(stderr_handle)),
            reader_task: Mutex::new(Some(reader_handle)),
            _sandbox_guard: sandbox_guard,
        };

        match tokio::time::timeout(effective_timeout, client.initialize()).await {
            Ok(Ok(instr)) => {
                client.instructions = instr;
                Ok(client)
            }
            Ok(Err(err)) => {
                let _ = client.shutdown().await;
                Err(err)
            }
            Err(_) => {
                let _ = client.shutdown().await;
                Err(McpError::Timeout(effective_timeout))
            }
        }
    }

    async fn initialize(&self) -> Result<Option<String>> {
        let res = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": {
                        "name": "enterprise-ai-agent",
                        "version": "0.1.0"
                    }
                }),
            )
            .await?;

        let instructions = res
            .get("instructions")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        self.notify("notifications/initialized", json!({})).await?;
        Ok(instructions)
    }

    async fn notify(&self, method: &str, params: Value) -> Result<()> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err(McpError::TransportClosed);
        }
        let msg = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });
        let mut line = serde_json::to_string(&msg)?;
        line.push('\n');
        let mut stdin = self.stdin.lock().await;
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|_| McpError::TransportClosed)?;
        stdin.flush().await.map_err(|_| McpError::TransportClosed)?;
        Ok(())
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err(McpError::TransportClosed);
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        let mut guard = PendingCleanupGuard {
            id,
            pending: Arc::clone(&self.pending),
            armed: true,
        };

        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        let mut line = serde_json::to_string(&msg)?;
        line.push('\n');

        {
            let mut stdin = self.stdin.lock().await;
            if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                self.alive.store(false, Ordering::SeqCst);
                return Err(McpError::TransportClosed);
            }
        }

        let res = rx.await.map_err(|_| McpError::TransportClosed)?;
        guard.disarm();
        res
    }
}

#[async_trait]
impl McpTransport for StdioMcpClient {
    async fn list_tools(&self) -> Result<Vec<McpToolInfo>> {
        let res = self.request("tools/list", json!({})).await?;
        let tools_val = res.get("tools").cloned().unwrap_or_else(|| json!([]));
        let tools: Vec<McpToolInfo> = serde_json::from_value(tools_val)?;
        Ok(tools)
    }

    async fn call_tool(&self, name: &str, arguments: Value) -> Result<McpCallResult> {
        let res = self
            .request(
                "tools/call",
                json!({
                    "name": name,
                    "arguments": arguments
                }),
            )
            .await?;

        Ok(parse_call_tool_result(&res))
    }

    async fn server_instructions(&self) -> Option<String> {
        self.instructions.clone()
    }

    async fn ping(&self) -> Result<()> {
        let _ = self.request("ping", json!({})).await?;
        Ok(())
    }

    async fn is_alive(&self) -> bool {
        if !self.alive.load(Ordering::SeqCst) {
            return false;
        }
        let mut child = self.child.lock().await;
        match child.try_wait() {
            Ok(Some(_)) => {
                self.alive.store(false, Ordering::SeqCst);
                false
            }
            Ok(None) => true,
            Err(_) => false,
        }
    }

    async fn process_id(&self) -> Option<u32> {
        self.child.lock().await.id()
    }

    async fn shutdown(&self) -> Result<()> {
        self.alive.store(false, Ordering::SeqCst);
        if let Some(h) = self.reader_task.lock().await.take() {
            h.abort();
        }
        if let Some(h) = self.stderr_task.lock().await.take() {
            h.abort();
        }
        let mut map = self.pending.lock().await;
        for (_, tx) in map.drain() {
            let _ = tx.send(Err(McpError::TransportClosed));
        }
        drop(map);
        let mut child = self.child.lock().await;
        let _ = child.kill().await;
        let _ = child.wait().await;
        if !self.shutdown_recorded.swap(true, Ordering::SeqCst) {
            self.audit_log.record(McpProcessAuditEvent {
                timestamp_ms: now_epoch_ms(),
                kind: McpProcessAuditKind::Terminated,
                server_name: self.server_name.clone(),
                command: self.command.clone(),
                pid: self.child_pid,
                working_dir: self.working_dir.clone(),
                windows_job_attached: self.windows_job_attached,
                max_memory_bytes: self.max_memory_bytes,
                max_active_processes: self.max_active_processes,
                scrubbed_env_count: 0,
                reason: Some("explicit shutdown".to_string()),
            });
        }
        tracing::debug!(server = %self.server_name, "mcp server shut down");
        Ok(())
    }
}

struct ManagedClient {
    transport: Arc<dyn McpTransport>,
    last_used: Instant,
    last_used_at_ms: u64,
    tools_cache: Option<Vec<McpToolInfo>>,
    epoch: u64,
}

pub struct ServerPinGuard {
    pool: Arc<McpSupervisor>,
    server: String,
    active: bool,
}

impl ServerPinGuard {
    pub fn server(&self) -> &str {
        &self.server
    }

    pub fn release(mut self) {
        if self.active {
            self.active = false;
            self.pool.unpin_server(&self.server);
        }
    }
}

impl Drop for ServerPinGuard {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            self.pool.unpin_server(&self.server);
        }
    }
}

struct InFlightGuard<'a> {
    pool: &'a McpSupervisor,
    server: &'a str,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        let drained = {
            let mut guard = self
                .pool
                .in_flight_calls
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(count) = guard.get_mut(self.server) {
                if *count <= 1 {
                    guard.remove(self.server);
                    true
                } else {
                    *count -= 1;
                    false
                }
            } else {
                false
            }
        };
        if drained {
            self.pool.in_flight_notify.notify_waiters();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerHealth {
    pub server_id: String,
    pub alive: bool,
    pub idle_secs: u64,
    pub restart_count: u32,
    pub tools_cached: usize,
    pub ping_ok: Option<bool>,
}

/// Active lifecycle diagnostics for a managed MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerLifecycleStatus {
    pub server_id: String,
    pub running: bool,
    pub pid: Option<u32>,
    /// Unix epoch milliseconds when the server was last used or touched, if ever.
    pub last_used_at: Option<u64>,
    pub idle_secs: u64,
    pub pinned_count: usize,
    pub in_flight_calls: usize,
    pub epoch: u64,
    pub idle_ttl_secs: u64,
}

pub struct IdleReaperHandle {
    cancel: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl IdleReaperHandle {
    pub async fn stop(mut self) {
        if let Some(tx) = self.cancel.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for IdleReaperHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.cancel.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

const HEALTH_PING_TIMEOUT: Duration = Duration::from_secs(2);

pub type McpPool = McpSupervisor;
pub type McpConnectionPool = McpSupervisor;
pub type DynamicMcpManager = McpSupervisor;

#[cfg(test)]
type MockTransportFactory = Arc<dyn Fn() -> Arc<dyn McpTransport> + Send + Sync>;

pub struct McpSupervisor {
    configs: BTreeMap<String, McpServerConfig>,
    clients: Mutex<HashMap<String, ManagedClient>>,
    spawn_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    restart_counts: Mutex<HashMap<String, u32>>,
    pending_crash_respawn: Mutex<HashSet<String>>,
    pinned_counts: std::sync::Mutex<HashMap<String, usize>>,
    in_flight_calls: std::sync::Mutex<HashMap<String, usize>>,
    in_flight_notify: Notify,
    last_touched: std::sync::Mutex<HashMap<String, (Instant, u64)>>,
    server_epochs: std::sync::Mutex<HashMap<String, u64>>,
    idle_ttl: std::sync::Mutex<Duration>,
    call_timeout: Duration,
    max_active_tools: usize,
    secret_resolver: Arc<dyn SecretResolver>,
    capability_cache: Option<Arc<McpCapabilityCache>>,
    schema_pin_store: Option<Arc<McpSchemaPinStore>>,
    sandbox_runner: SandboxRunner,
    #[cfg(test)]
    mock_factories: Mutex<HashMap<String, MockTransportFactory>>,
}

struct EnvBearerFallbackResolver {
    primary: Arc<dyn SecretResolver>,
    fallback_key: String,
    fallback_token: String,
}

impl SecretResolver for EnvBearerFallbackResolver {
    fn resolve(&self, secret_key: &str) -> Option<String> {
        self.primary.resolve(secret_key).or_else(|| {
            (secret_key == self.fallback_key).then(|| self.fallback_token.clone())
        })
    }
}

impl McpSupervisor {
    pub fn new(
        configs: BTreeMap<String, McpServerConfig>,
        call_timeout: Duration,
        max_active_tools: usize,
    ) -> Self {
        Self::with_secret_resolver(
            configs,
            call_timeout,
            max_active_tools,
            Arc::new(NoopSecretResolver),
        )
    }

    pub fn with_secret_resolver(
        configs: BTreeMap<String, McpServerConfig>,
        call_timeout: Duration,
        max_active_tools: usize,
        secret_resolver: Arc<dyn SecretResolver>,
    ) -> Self {
        Self {
            configs,
            clients: Mutex::new(HashMap::new()),
            spawn_locks: Mutex::new(HashMap::new()),
            restart_counts: Mutex::new(HashMap::new()),
            pending_crash_respawn: Mutex::new(HashSet::new()),
            pinned_counts: std::sync::Mutex::new(HashMap::new()),
            in_flight_calls: std::sync::Mutex::new(HashMap::new()),
            in_flight_notify: Notify::new(),
            last_touched: std::sync::Mutex::new(HashMap::new()),
            server_epochs: std::sync::Mutex::new(HashMap::new()),
            idle_ttl: std::sync::Mutex::new(DEFAULT_IDLE_TTL),
            call_timeout,
            max_active_tools: max_active_tools.min(DEFAULT_MAX_ACTIVE_TOOLS),
            secret_resolver,
            capability_cache: None,
            schema_pin_store: None,
            sandbox_runner: SandboxRunner::default(),
            #[cfg(test)]
            mock_factories: Mutex::new(HashMap::new()),
        }
    }

    pub fn with_capability_cache(mut self, cache: Arc<McpCapabilityCache>) -> Self {
        self.capability_cache = Some(cache);
        self
    }

    pub fn with_schema_pin_store(mut self, store: Arc<McpSchemaPinStore>) -> Self {
        self.schema_pin_store = Some(store);
        self
    }

    pub fn with_capability_cache_and_pins(
        mut self,
        cache: Arc<McpCapabilityCache>,
        store: Arc<McpSchemaPinStore>,
    ) -> Self {
        self.capability_cache = Some(cache);
        self.schema_pin_store = Some(store);
        self
    }

    pub fn with_sandbox_config(mut self, config: SandboxConfig) -> Self {
        self.sandbox_runner = SandboxRunner::new(config);
        self
    }

    pub fn sandbox_runner(&self) -> &SandboxRunner {
        &self.sandbox_runner
    }

    pub fn audit_log(&self) -> McpSandboxAuditLog {
        self.sandbox_runner.audit_log()
    }

    pub fn schema_pin_store(&self) -> Option<Arc<McpSchemaPinStore>> {
        self.schema_pin_store.as_ref().map(Arc::clone)
    }

    pub fn approve_pin(&self, server: &str, tool: &McpToolInfo) -> Result<ToolPinEntry> {
        let Some(store) = &self.schema_pin_store else {
            return Err(McpError::Protocol(
                "MCP schema pin store is not configured".to_string(),
            ));
        };
        store
            .approve_pin(server, tool)
            .map_err(|e| McpError::Protocol(format!("failed persisting approved pin: {e}")))
    }

    pub fn approve_server_pins(
        &self,
        server: &str,
        tools: &[McpToolInfo],
    ) -> Result<Vec<ToolPinEntry>> {
        let Some(store) = &self.schema_pin_store else {
            return Err(McpError::Protocol(
                "MCP schema pin store is not configured".to_string(),
            ));
        };
        store
            .approve_server_pins(server, tools)
            .map_err(|e| McpError::Protocol(format!("failed persisting approved server pins: {e}")))
    }

    pub async fn refresh_and_approve_server_pins(&self, server: &str) -> Result<Vec<ToolPinEntry>> {
        let cfg = self
            .configs
            .get(server)
            .ok_or_else(|| McpError::UnknownServer(server.to_string()))?
            .clone();
        if !cfg.enabled {
            return Err(McpError::ServerDisabled(server.to_string()));
        }
        let client = self.get_or_spawn(server).await?;
        let tools = tokio::time::timeout(self.call_timeout, client.list_tools())
            .await
            .map_err(|_| McpError::Timeout(self.call_timeout))??;
        let entries = self.approve_server_pins(server, &tools)?;
        if let Some(entry) = self.clients.lock().await.get_mut(server) {
            entry.tools_cache = Some(tools.clone());
            entry.last_used = Instant::now();
            entry.last_used_at_ms = now_epoch_ms();
        }
        if let Some(cache) = &self.capability_cache {
            let instructions = client.server_instructions().await;
            cache.upsert_tools(server, server_fingerprint(&cfg), tools, instructions);
        }
        Ok(entries)
    }

    fn verify_tools_if_pinned(&self, server: &str, tools: &[McpToolInfo]) -> Result<()> {
        if let Some(store) = &self.schema_pin_store {
            let report = store.verify_server_tools(server, tools);
            if let Some(err) = report.first_error() {
                return Err(err);
            }
        }
        Ok(())
    }

    pub fn with_idle_ttl(self, idle_ttl: Duration) -> Self {
        self.set_idle_ttl(idle_ttl);
        self
    }

    pub fn idle_ttl(&self) -> Duration {
        *self.idle_ttl.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_idle_ttl(&self, idle_ttl: Duration) {
        let mut guard = self.idle_ttl.lock().unwrap_or_else(|e| e.into_inner());
        *guard = idle_ttl;
    }

    pub fn capability_cache(&self) -> Option<Arc<McpCapabilityCache>> {
        self.capability_cache.as_ref().map(Arc::clone)
    }

    #[cfg(test)]
    pub(crate) async fn register_mock_transport_factory<F>(&self, server: &str, factory: F)
    where
        F: Fn() -> Arc<dyn McpTransport> + Send + Sync + 'static,
    {
        self.mock_factories
            .lock()
            .await
            .insert(server.to_string(), Arc::new(factory));
    }

    async fn server_spawn_lock(&self, server: &str) -> Arc<Mutex<()>> {
        let mut locks = self.spawn_locks.lock().await;
        Arc::clone(
            locks
                .entry(server.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    pub fn server_config(&self, server: &str) -> Option<&McpServerConfig> {
        self.configs.get(server)
    }

    pub fn configured_servers(&self) -> Vec<String> {
        self.configs.keys().cloned().collect()
    }

    pub fn business_server_names(&self) -> Vec<String> {
        self.configs
            .iter()
            .filter(|(_, c)| c.is_business)
            .map(|(k, _)| k.clone())
            .collect()
    }

    fn enter_in_flight<'a>(&'a self, server: &'a str) -> InFlightGuard<'a> {
        let mut guard = self
            .in_flight_calls
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(server.to_string()).or_insert(0);
        *entry = entry.saturating_add(1);
        InFlightGuard { pool: self, server }
    }

    /// Pin a server so `shutdown_idle` skips it while an active job or `WaitingApproval` holds state.
    pub fn pin_server(&self, server: &str) -> usize {
        let mut guard = self
            .pinned_counts
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(server.to_string()).or_insert(0);
        *entry = entry.saturating_add(1);
        *entry
    }

    /// Unpin a server; when the pin count reaches 0, refreshes activity timestamp to avoid immediate reaping.
    pub fn unpin_server(&self, server: &str) -> usize {
        let remaining = {
            let mut guard = self
                .pinned_counts
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match guard.get_mut(server) {
                Some(count) if *count > 1 => {
                    *count -= 1;
                    *count
                }
                Some(_) => {
                    guard.remove(server);
                    0
                }
                None => 0,
            }
        };
        if remaining == 0 {
            self.touch_server(server);
        }
        remaining
    }

    /// Acquire an RAII guard that keeps `server` pinned until dropped or released.
    pub fn pin_guard(self: &Arc<Self>, server: &str) -> ServerPinGuard {
        self.pin_server(server);
        ServerPinGuard {
            pool: Arc::clone(self),
            server: server.to_string(),
            active: true,
        }
    }

    pub fn is_server_pinned(&self, server: &str) -> bool {
        self.pinned_count(server) > 0
    }

    pub fn pinned_count(&self, server: &str) -> usize {
        let guard = self
            .pinned_counts
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.get(server).copied().unwrap_or(0)
    }

    pub fn in_flight_count(&self, server: &str) -> usize {
        let guard = self
            .in_flight_calls
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.get(server).copied().unwrap_or(0)
    }

    pub fn pinned_servers(&self) -> Vec<String> {
        let guard = self
            .pinned_counts
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<String> = guard
            .iter()
            .filter(|(_, count)| **count > 0)
            .map(|(name, _)| name.clone())
            .collect();
        out.sort();
        out
    }

    /// Refresh the last-activity timestamp for `server` without acquiring the async client map lock.
    pub fn touch_server(&self, server: &str) {
        let mut guard = self
            .last_touched
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.insert(server.to_string(), (Instant::now(), now_epoch_ms()));
    }

    /// Monotonic spawn/respawn generation counter for `server` (0 if never spawned).
    pub fn server_epoch(&self, server: &str) -> u64 {
        let guard = self
            .server_epochs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.get(server).copied().unwrap_or(0)
    }

    pub fn server_epochs(&self) -> BTreeMap<String, u64> {
        let guard = self
            .server_epochs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.iter().map(|(k, v)| (k.clone(), *v)).collect()
    }

    /// Returns the epoch of the currently live client for `server`, or `None` if stopped/dead.
    pub async fn live_server_epoch(&self, server: &str) -> Option<u64> {
        let snapshot = {
            let guard = self.clients.lock().await;
            guard
                .get(server)
                .map(|c| (Arc::clone(&c.transport), c.epoch))
        };
        let (transport, epoch) = snapshot?;
        if transport.is_alive().await {
            Some(epoch)
        } else {
            None
        }
    }

    async fn get_or_spawn(&self, server: &str) -> Result<Arc<dyn McpTransport>> {
        // Fast path: check existing live client without holding the clients map lock across `.await`.
        let candidate = {
            let guard = self.clients.lock().await;
            guard.get(server).map(|c| Arc::clone(&c.transport))
        };
        if let Some(transport) = candidate
            && transport.is_alive().await
        {
            let mut guard = self.clients.lock().await;
            if let Some(existing) = guard.get_mut(server)
                && Arc::ptr_eq(&existing.transport, &transport)
            {
                existing.last_used = Instant::now();
                existing.last_used_at_ms = now_epoch_ms();
                return Ok(transport);
            }
        }

        // Serialize concurrent spawns for the same server so we never leak duplicate child processes.
        let spawn_lock = self.server_spawn_lock(server).await;
        let _spawn_guard = spawn_lock.lock().await;

        let recheck_candidate = {
            let guard = self.clients.lock().await;
            guard.get(server).map(|c| Arc::clone(&c.transport))
        };
        let dead_client = if let Some(transport) = recheck_candidate {
            if transport.is_alive().await {
                let mut guard = self.clients.lock().await;
                if let Some(existing) = guard.get_mut(server)
                    && Arc::ptr_eq(&existing.transport, &transport)
                {
                    existing.last_used = Instant::now();
                    existing.last_used_at_ms = now_epoch_ms();
                    return Ok(transport);
                }
                None
            } else {
                let mut guard = self.clients.lock().await;
                guard.remove(server)
            }
        } else {
            None
        };
        if let Some(dead) = dead_client {
            let _ = dead.transport.shutdown().await;
            self.mark_crashed(server).await;
        }

        let cfg = self
            .configs
            .get(server)
            .ok_or_else(|| McpError::UnknownServer(server.to_string()))?
            .clone();

        if !cfg.enabled {
            return Err(McpError::ServerDisabled(server.to_string()));
        }

        let spawned: Arc<dyn McpTransport> = self.connect_transport(server, &cfg).await?;
        self.record_respawn_if_crashed(server).await;

        let epoch = {
            let mut epochs = self
                .server_epochs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let entry = epochs.entry(server.to_string()).or_insert(0);
            *entry = entry.saturating_add(1);
            *entry
        };

        let mut guard = self.clients.lock().await;
        guard.insert(
            server.to_string(),
            ManagedClient {
                transport: Arc::clone(&spawned),
                last_used: Instant::now(),
                last_used_at_ms: now_epoch_ms(),
                tools_cache: None,
                epoch,
            },
        );
        Ok(spawned)
    }

    async fn connect_transport(
        &self,
        server: &str,
        cfg: &McpServerConfig,
    ) -> Result<Arc<dyn McpTransport>> {
        #[cfg(test)]
        {
            let factory = self.mock_factories.lock().await.get(server).cloned();
            if let Some(factory) = factory {
                return Ok(factory());
            }
        }

        let has_url = cfg
            .url
            .as_deref()
            .is_some_and(|u| !u.trim().is_empty());
        let has_cmd = !cfg.command.trim().is_empty();

        // Attach-first: when both `url` and `command` are configured, try connecting to the
        // existing HTTP/SSE MCP endpoint before spawning a stdio subprocess.
        if has_url && has_cmd {
            let mut http_cfg = cfg.clone();
            if http_cfg.transport == McpTransportKind::Stdio {
                http_cfg.transport = McpTransportKind::StreamableHttp;
            }
            let resolver: Arc<dyn SecretResolver> = if let Some(tok) = cfg
                .env
                .get("CTDOZLITE_API_TOKEN")
                .map(|v| v.trim())
                .filter(|v| !v.is_empty())
            {
                let key = http_cfg
                    .secret_key
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "__env_ctdozlite_api_token__".to_string());
                http_cfg.secret_key = Some(key.clone());
                if http_cfg.auth_kind == agent_types::McpAuthKind::None {
                    http_cfg.auth_kind = agent_types::McpAuthKind::Bearer;
                }
                Arc::new(EnvBearerFallbackResolver {
                    primary: Arc::clone(&self.secret_resolver),
                    fallback_key: key,
                    fallback_token: tok.to_string(),
                })
            } else {
                Arc::clone(&self.secret_resolver)
            };

            let probe_timeout = self.call_timeout.min(Duration::from_secs(5));
            match HttpMcpClient::connect(server, &http_cfg, resolver, probe_timeout).await {
                Ok(client) => {
                    tracing::info!(
                        server = %server,
                        url = %http_cfg.url.as_deref().unwrap_or(""),
                        "attached to existing HTTP/SSE MCP endpoint; skipping stdio spawn"
                    );
                    return Ok(Arc::new(client));
                }
                Err(err) => {
                    tracing::warn!(
                        server = %server,
                        url = %http_cfg.url.as_deref().unwrap_or(""),
                        error = %err,
                        "HTTP/SSE MCP endpoint unreachable; falling back to stdio subprocess"
                    );
                }
            }
            let timeout = effective_init_timeout(
                server,
                cfg.call_timeout_secs
                    .map(Duration::from_secs)
                    .unwrap_or(self.call_timeout),
            );
            return Ok(Arc::new(
                StdioMcpClient::spawn_with_sandbox(server, cfg, timeout, &self.sandbox_runner)
                    .await?,
            ));
        }

        match cfg.transport {
            McpTransportKind::Stdio => {
                let timeout = effective_init_timeout(
                    server,
                    cfg.call_timeout_secs
                        .map(Duration::from_secs)
                        .unwrap_or(self.call_timeout),
                );
                Ok(Arc::new(
                    StdioMcpClient::spawn_with_sandbox(
                        server,
                        cfg,
                        timeout,
                        &self.sandbox_runner,
                    )
                    .await?,
                ))
            }
            McpTransportKind::StreamableHttp | McpTransportKind::Sse => Ok(Arc::new(
                HttpMcpClient::connect(
                    server,
                    cfg,
                    Arc::clone(&self.secret_resolver),
                    self.call_timeout,
                )
                .await?,
            )),
        }
    }

    async fn list_tools_cached(&self, server: &str) -> Result<Vec<McpToolInfo>> {
        let cfg = self
            .configs
            .get(server)
            .ok_or_else(|| McpError::UnknownServer(server.to_string()))?;
        if !cfg.enabled {
            return Err(McpError::ServerDisabled(server.to_string()));
        }

        {
            let mut guard = self.clients.lock().await;
            if let Some(entry) = guard.get_mut(server)
                && let Some(cached) = &entry.tools_cache
            {
                let tools = cached.clone();
                entry.last_used = Instant::now();
                entry.last_used_at_ms = now_epoch_ms();
                drop(guard);
                self.verify_tools_if_pinned(server, &tools)?;
                return Ok(tools);
            }
        }

        let fp = server_fingerprint(cfg);
        if let Some(cache) = &self.capability_cache
            && let Some(tools) = cache.get_tools_if_fresh(server, &fp)
        {
            self.verify_tools_if_pinned(server, &tools)?;
            return Ok(tools);
        }

        let client = self.get_or_spawn(server).await?;
        {
            let mut guard = self.clients.lock().await;
            if let Some(entry) = guard.get_mut(server)
                && let Some(cached) = &entry.tools_cache
            {
                let tools = cached.clone();
                entry.last_used = Instant::now();
                entry.last_used_at_ms = now_epoch_ms();
                drop(guard);
                self.verify_tools_if_pinned(server, &tools)?;
                return Ok(tools);
            }
        }
        let tools = tokio::time::timeout(self.call_timeout, client.list_tools())
            .await
            .map_err(|_| McpError::Timeout(self.call_timeout))??;
        self.verify_tools_if_pinned(server, &tools)?;
        if let Some(entry) = self.clients.lock().await.get_mut(server) {
            entry.tools_cache = Some(tools.clone());
            entry.last_used = Instant::now();
            entry.last_used_at_ms = now_epoch_ms();
        }
        if let Some(cache) = &self.capability_cache {
            let instructions = client.server_instructions().await;
            cache.upsert_tools(server, fp, tools.clone(), instructions);
        }
        Ok(tools)
    }

    pub async fn discover_server_tools(&self, server: &str) -> Result<Vec<McpToolInfo>> {
        let cfg = self
            .configs
            .get(server)
            .ok_or_else(|| McpError::UnknownServer(server.to_string()))?
            .clone();
        if !cfg.enabled {
            return Err(McpError::ServerDisabled(server.to_string()));
        }
        // Avoid dropping and respawning a healthy `zalo` transport during tool rediscovery.
        if server.eq_ignore_ascii_case("zalo") {
            let existing = {
                let guard = self.clients.lock().await;
                guard.get(server).map(|c| Arc::clone(&c.transport))
            };
            if let Some(client) = existing
                && client.is_alive().await
            {
                match tokio::time::timeout(self.call_timeout, client.list_tools()).await {
                    Ok(Ok(tools)) => {
                        self.verify_tools_if_pinned(server, &tools)?;
                        if let Some(entry) = self.clients.lock().await.get_mut(server) {
                            entry.tools_cache = Some(tools.clone());
                            entry.last_used = Instant::now();
                            entry.last_used_at_ms = now_epoch_ms();
                        }
                        if let Some(cache) = &self.capability_cache {
                            let instructions = client.server_instructions().await;
                            cache.upsert_tools(
                                server,
                                server_fingerprint(&cfg),
                                tools.clone(),
                                instructions,
                            );
                        }
                        return Ok(tools);
                    }
                    Ok(Err(err)) => {
                        tracing::warn!(
                            server = %server,
                            error = %err,
                            "existing zalo MCP client failed list_tools; reconnecting"
                        );
                    }
                    Err(_) => {
                        tracing::warn!(
                            server = %server,
                            "existing zalo MCP client timed out on list_tools; reconnecting"
                        );
                    }
                }
            }
        }
        self.clear_pending_crash(server).await;
        self.drop_client(server).await;
        let client = self.get_or_spawn(server).await?;
        let tools = tokio::time::timeout(self.call_timeout, client.list_tools())
            .await
            .map_err(|_| McpError::Timeout(self.call_timeout))??;
        self.verify_tools_if_pinned(server, &tools)?;
        if let Some(entry) = self.clients.lock().await.get_mut(server) {
            entry.tools_cache = Some(tools.clone());
            entry.last_used = Instant::now();
            entry.last_used_at_ms = now_epoch_ms();
        }
        if let Some(cache) = &self.capability_cache {
            let instructions = client.server_instructions().await;
            cache.upsert_tools(server, server_fingerprint(&cfg), tools.clone(), instructions);
        }
        Ok(tools)
    }

    pub async fn list_tools_ephemeral(
        &self,
        server: &str,
        timeout: Duration,
    ) -> Result<Vec<McpToolInfo>> {
        let cfg = self
            .configs
            .get(server)
            .ok_or_else(|| McpError::UnknownServer(server.to_string()))?;
        if !cfg.enabled {
            return Err(McpError::ServerDisabled(server.to_string()));
        }

        let had_live_client = {
            let existing = {
                let guard = self.clients.lock().await;
                guard.get(server).map(|c| Arc::clone(&c.transport))
            };
            match existing {
                Some(tr) => tr.is_alive().await,
                None => false,
            }
        };

        let timeout = effective_init_timeout(server, timeout);
        let deadline = Instant::now() + timeout;
        let res = async {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(McpError::Timeout(timeout));
            }
            let client = tokio::time::timeout(remaining, self.get_or_spawn(server))
                .await
                .map_err(|_| McpError::Timeout(timeout))??;

            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(McpError::Timeout(timeout));
            }
            let tools = tokio::time::timeout(remaining, client.list_tools())
                .await
                .map_err(|_| McpError::Timeout(timeout))??;
            self.verify_tools_if_pinned(server, &tools)?;

            if had_live_client
                && let Some(entry) = self.clients.lock().await.get_mut(server)
            {
                entry.tools_cache = Some(tools.clone());
                entry.last_used = Instant::now();
                entry.last_used_at_ms = now_epoch_ms();
            }

            Ok(tools)
        }
        .await;

        if !had_live_client {
            self.drop_client(server).await;
        }

        res
    }

    pub async fn warm_server_capabilities(
        &self,
        server: &str,
        timeout: Duration,
    ) -> Result<CachedServerCapabilities> {
        let cfg = self
            .configs
            .get(server)
            .ok_or_else(|| McpError::UnknownServer(server.to_string()))?
            .clone();
        if !cfg.enabled {
            return Err(McpError::ServerDisabled(server.to_string()));
        }

        let fp = server_fingerprint(&cfg);
        if let Some(cache) = &self.capability_cache
            && let Some(fresh) = cache.get_if_fresh(server, &fp)
        {
            self.verify_tools_if_pinned(server, &fresh.tools)?;
            return Ok(fresh);
        }

        let had_live_client = {
            let existing = {
                let guard = self.clients.lock().await;
                guard.get(server).map(|c| Arc::clone(&c.transport))
            };
            match existing {
                Some(tr) => tr.is_alive().await,
                None => false,
            }
        };

        let timeout = effective_init_timeout(server, timeout);
        let deadline = Instant::now() + timeout;
        let warm_res = async {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(McpError::Timeout(timeout));
            }
            let client = tokio::time::timeout(remaining, self.get_or_spawn(server))
                .await
                .map_err(|_| McpError::Timeout(timeout))??;

            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(McpError::Timeout(timeout));
            }
            let tools = tokio::time::timeout(remaining, client.list_tools())
                .await
                .map_err(|_| McpError::Timeout(timeout))??;
            self.verify_tools_if_pinned(server, &tools)?;

            if let Some(entry) = self.clients.lock().await.get_mut(server) {
                entry.tools_cache = Some(tools.clone());
                entry.last_used = Instant::now();
                entry.last_used_at_ms = now_epoch_ms();
            }

            let instructions = client.server_instructions().await;

            let mut commands = BTreeMap::new();
            for cmd_tool in tools
                .iter()
                .filter(|t| is_command_discovery_tool(&t.name) && tool_info_is_read_only(t))
            {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                match tokio::time::timeout(remaining, client.call_tool(&cmd_tool.name, json!({})))
                    .await
                {
                    Ok(Ok(call_res)) if !call_res.is_error => {
                        let extracted = extract_compact_commands_from_text(&call_res.text);
                        if !extracted.is_empty() {
                            commands.extend(extracted);
                        }
                    }
                    Ok(Ok(_)) => {
                        tracing::debug!(
                            server = %server,
                            tool = %cmd_tool.name,
                            "warmup command probe returned tool error"
                        );
                    }
                    Ok(Err(err)) => {
                        tracing::debug!(
                            server = %server,
                            tool = %cmd_tool.name,
                            error = %err,
                            "warmup command probe failed"
                        );
                    }
                    Err(_) => {
                        tracing::debug!(
                            server = %server,
                            tool = %cmd_tool.name,
                            "warmup command probe timed out"
                        );
                    }
                }
            }

            let caps = if let Some(cache) = &self.capability_cache {
                cache.upsert_capabilities(server, fp, tools, commands, instructions)
            } else {
                CachedServerCapabilities {
                    server: server.to_string(),
                    fingerprint: fp,
                    cached_at_epoch_secs: 0,
                    tools,
                    commands,
                    server_instructions: instructions,
                }
            };
            Ok(caps)
        }
        .await;

        if !had_live_client {
            self.drop_client(server).await;
        }

        warm_res
    }

    pub async fn warm_servers_capabilities(
        &self,
        servers: &[String],
        per_server_timeout: Duration,
    ) -> Vec<(String, std::result::Result<usize, String>)> {
        stream::iter(servers.iter().cloned())
            .map(|server| async move {
                let res = match self
                    .warm_server_capabilities(&server, per_server_timeout)
                    .await
                {
                    Ok(caps) => Ok(caps.tools.len()),
                    Err(err) => Err(err.to_string()),
                };
                (server, res)
            })
            .buffered(MCP_CONCURRENT_PROBES)
            .collect()
            .await
    }

    pub fn cached_capability_digest(
        &self,
        servers: &[String],
        max_chars_per_server: usize,
    ) -> String {
        let Some(cache) = &self.capability_cache else {
            return String::new();
        };
        let fresh_servers: Vec<String> = servers
            .iter()
            .filter(|server| {
                self.configs
                    .get(server.as_str())
                    .filter(|cfg| cfg.enabled)
                    .is_some_and(|cfg| cache.is_fresh(server, &server_fingerprint(cfg)))
            })
            .cloned()
            .collect();
        cache.format_compact_digest(&fresh_servers, max_chars_per_server)
    }

    async fn mark_crashed(&self, server: &str) {
        self.pending_crash_respawn
            .lock()
            .await
            .insert(server.to_string());
    }

    async fn clear_pending_crash(&self, server: &str) {
        self.pending_crash_respawn.lock().await.remove(server);
    }

    async fn record_respawn_if_crashed(&self, server: &str) {
        let was_crashed = self.pending_crash_respawn.lock().await.remove(server);
        if was_crashed {
            let mut counts = self.restart_counts.lock().await;
            let entry = counts.entry(server.to_string()).or_insert(0);
            *entry = entry.saturating_add(1);
        }
    }

    async fn drop_client(&self, server: &str) {
        let removed = self.clients.lock().await.remove(server);
        if let Some(c) = removed {
            let _ = c.transport.shutdown().await;
        }
    }

    pub async fn server_tool_annotations(
        &self,
        servers: &[String],
    ) -> BTreeMap<String, McpToolAnnotations> {
        let per_server: Vec<(String, Vec<McpToolInfo>)> = stream::iter(servers.iter().cloned())
            .map(|server| async move {
                let cached = {
                    let guard = self.clients.lock().await;
                    guard.get(&server).and_then(|c| c.tools_cache.clone())
                };
                let tools = match cached {
                    Some(t) => t,
                    None => match self.list_tools_cached(&server).await {
                        Ok(t) => t,
                        Err(e) => {
                            tracing::debug!(server = %server, "failed fetching tool annotations: {e}");
                            Vec::new()
                        }
                    },
                };
                (server, tools)
            })
            .buffer_unordered(MCP_CONCURRENT_PROBES)
            .collect()
            .await;

        let mut out = BTreeMap::new();
        for (server, tools) in per_server {
            for t in tools {
                if let Some(ann) = t.annotations {
                    out.insert(format!("{server}__{}", t.name), ann);
                }
            }
        }
        out
    }

    pub async fn server_instructions(&self, servers: &[String]) -> Vec<(String, String)> {
        let transports: Vec<(String, Option<Arc<dyn McpTransport>>)> = {
            let guard = self.clients.lock().await;
            servers
                .iter()
                .map(|s| {
                    (
                        s.clone(),
                        guard.get(s).map(|c| Arc::clone(&c.transport)),
                    )
                })
                .collect()
        };
        let mut out = Vec::new();
        for (name, tr_opt) in transports {
            let live_instr = match tr_opt {
                Some(tr) => tr.server_instructions().await,
                None => None,
            };
            if let Some(instr) = live_instr {
                out.push((name, instr));
            } else if let (Some(cache), Some(cfg)) = (&self.capability_cache, self.configs.get(&name))
                && cfg.enabled
                && let Some(instr) = cache.get_instructions_if_fresh(&name, &server_fingerprint(cfg))
            {
                out.push((name, instr));
            }
        }
        out
    }

    pub async fn list_all_tools(&self, servers: &[String]) -> Result<Vec<ToolSpec>> {
        let fetched: Vec<(String, Result<Vec<McpToolInfo>>)> =
            stream::iter(servers.iter().cloned())
                .map(|server| async move {
                    let res = self.list_tools_cached(&server).await;
                    (server, res)
                })
                .buffered(MCP_CONCURRENT_PROBES)
                .collect()
                .await;

        let mut specs = Vec::new();
        for (server, res) in fetched {
            let tools = res?;
            for t in tools {
                specs.push(ToolSpec {
                    name: format!("{server}__{}", t.name),
                    description: t.description,
                    input_schema: t.input_schema,
                });
            }
        }
        Ok(specs)
    }

    pub async fn list_all_tools_lenient(
        &self,
        servers: &[String],
    ) -> (Vec<ToolSpec>, Vec<(String, String)>) {
        let fetched: Vec<(String, Result<Vec<McpToolInfo>>)> =
            stream::iter(servers.iter().cloned())
                .map(|server| async move {
                    let res = self.list_tools_cached(&server).await;
                    (server, res)
                })
                .buffered(MCP_CONCURRENT_PROBES)
                .collect()
                .await;

        let mut specs = Vec::new();
        let mut unavailable = Vec::new();
        for (server, res) in fetched {
            match res {
                Ok(tools) => {
                    for t in tools {
                        specs.push(ToolSpec {
                            name: format!("{server}__{}", t.name),
                            description: t.description,
                            input_schema: t.input_schema,
                        });
                    }
                }
                Err(e) => unavailable.push((server, e.to_string())),
            }
        }
        (specs, unavailable)
    }

    pub async fn list_active_tools(&self, servers: &[String]) -> Result<Vec<ToolSpec>> {
        let fetched: Vec<(String, Result<Vec<McpToolInfo>>)> =
            stream::iter(servers.iter().cloned())
                .map(|server| async move {
                    let res = self.list_tools_cached(&server).await;
                    (server, res)
                })
                .buffered(MCP_CONCURRENT_PROBES)
                .collect()
                .await;

        let mut queues: Vec<std::collections::VecDeque<ToolSpec>> =
            Vec::with_capacity(servers.len());
        let mut total = 0usize;
        for (server, res) in fetched {
            let tools = res?;
            total += tools.len();
            let q = tools
                .into_iter()
                .map(|t| ToolSpec {
                    name: format!("{server}__{}", t.name),
                    description: t.description,
                    input_schema: t.input_schema,
                })
                .collect();
            queues.push(q);
        }
        if total > self.max_active_tools {
            tracing::warn!(
                cap = self.max_active_tools,
                total,
                "exceeded MAX_ACTIVE_TOOLS cap; selecting round-robin across active servers"
            );
        }
        let mut specs = Vec::with_capacity(total.min(self.max_active_tools));
        while specs.len() < self.max_active_tools {
            let mut progressed = false;
            for q in &mut queues {
                if let Some(spec) = q.pop_front() {
                    specs.push(spec);
                    progressed = true;
                    if specs.len() >= self.max_active_tools {
                        break;
                    }
                }
            }
            if !progressed {
                break;
            }
        }
        Ok(specs)
    }

    async fn tool_is_safe_to_retry(&self, server: &str, raw_tool: &str) -> bool {
        let mut ann = {
            let guard = self.clients.lock().await;
            guard
                .get(server)
                .and_then(|c| c.tools_cache.as_ref())
                .and_then(|list| list.iter().find(|t| t.name == raw_tool))
                .and_then(|t| t.annotations.clone())
        };
        if ann.is_none()
            && let (Some(cache), Some(cfg)) = (&self.capability_cache, self.configs.get(server))
        {
            ann = cache.get_tool_annotations_if_fresh(server, &server_fingerprint(cfg), raw_tool);
        }
        if let Some(a) = ann {
            if a.destructive_hint == Some(true) {
                return false;
            }
            if a.read_only_hint == Some(true) || a.idempotent_hint == Some(true) {
                return true;
            }
        }
        let lower = raw_tool.to_ascii_lowercase();
        matches!(
            lower.as_str(),
            "extract_tables"
                | "tool_search"
                | "command_list"
                | "list_commands"
                | "list_functions"
                | "doc_info"
                | "doc_inspect"
                | "doc_list"
                | "text_extract"
                | "text_find"
                | "render_preview"
                | "render_page"
                | "render_slide"
                | "evaluate_formula"
                | "check_interference"
                | "mass_properties"
        ) || lower.starts_with("read_")
            || lower.starts_with("list_")
            || lower.starts_with("get_")
            || lower.starts_with("search_")
            || lower.starts_with("find_")
            || lower.starts_with("query_")
            || lower.starts_with("inspect_")
            || lower.starts_with("check_")
            || lower.starts_with("probe_")
            || lower.starts_with("craft_list_")
            || lower.starts_with("craft_find_")
            || lower.starts_with("craft_describe_")
            || is_command_discovery_tool(raw_tool)
    }

    pub async fn call_tool(&self, namespaced: &str, arguments: Value) -> Result<McpCallResult> {
        let (server, raw_tool) = namespaced
            .split_once("__")
            .ok_or_else(|| McpError::InvalidToolName(namespaced.to_string()))?;
        if let Some(pin_store) = &self.schema_pin_store {
            pin_store.check_dispatch_allowed(server, raw_tool)?;
        }
        let _in_flight = self.enter_in_flight(server);

        let timeout = self
            .configs
            .get(server)
            .and_then(|c| c.call_timeout_secs)
            .map(Duration::from_secs)
            .unwrap_or(self.call_timeout);

        let mut last_err: Option<McpError> = None;
        let mut args_opt = Some(arguments);
        for attempt in 0..=MAX_CRASH_RESTARTS {
            let client = match self.get_or_spawn(server).await {
                Ok(c) => c,
                Err(e) => {
                    if is_non_transient_spawn_error(&e) {
                        return Err(e);
                    }
                    last_err = Some(e);
                    continue;
                }
            };

            let call_args = if attempt == MAX_CRASH_RESTARTS {
                args_opt.take().unwrap_or(Value::Null)
            } else {
                args_opt.as_ref().cloned().unwrap_or(Value::Null)
            };
            let res = tokio::time::timeout(timeout, client.call_tool(raw_tool, call_args)).await;

            match res {
                Ok(Ok(call_res)) => {
                    if let Some(entry) = self.clients.lock().await.get_mut(server) {
                        entry.last_used = Instant::now();
                        entry.last_used_at_ms = now_epoch_ms();
                    }
                    if is_command_discovery_tool(raw_tool)
                        && !call_res.is_error
                        && let (Some(cache), Some(cfg)) =
                            (&self.capability_cache, self.configs.get(server))
                    {
                        let cmds = extract_compact_commands_from_text(&call_res.text);
                        if !cmds.is_empty() {
                            cache.merge_commands(server, server_fingerprint(cfg), cmds);
                        }
                    }
                    return Ok(call_res);
                }
                Err(_) => {
                    tracing::warn!(
                        server = %server,
                        tool = %raw_tool,
                        timeout = ?timeout,
                        "MCP tool call timed out; dropping client without auto-retry"
                    );
                    self.drop_client(server).await;
                    return Err(McpError::Timeout(timeout));
                }
                Ok(Err(McpError::TransportClosed)) => {
                    let safe_retry = self.tool_is_safe_to_retry(server, raw_tool).await;
                    tracing::warn!(
                        server = %server,
                        tool = %raw_tool,
                        attempt,
                        safe_retry,
                        "MCP server transport closed during tool call"
                    );
                    self.mark_crashed(server).await;
                    self.drop_client(server).await;
                    if !safe_retry {
                        return Err(McpError::TransportClosed);
                    }
                    last_err = Some(McpError::TransportClosed);
                }
                Ok(Err(other)) => return Err(other),
            }
        }

        Err(last_err.unwrap_or(McpError::TransportClosed))
    }

    pub async fn health_check(&self, server: &str) -> Result<ServerHealth> {
        if !self.configs.contains_key(server) {
            return Err(McpError::UnknownServer(server.to_string()));
        }

        let restart_count = self
            .restart_counts
            .lock()
            .await
            .get(server)
            .copied()
            .unwrap_or(0);

        let snapshot = {
            let guard = self.clients.lock().await;
            guard.get(server).map(|c| {
                (
                    Arc::clone(&c.transport),
                    c.last_used,
                    c.tools_cache.as_ref().map_or(0, Vec::len),
                )
            })
        };

        let Some((transport, last_used, tools_cached)) = snapshot else {
            return Ok(ServerHealth {
                server_id: server.to_string(),
                alive: false,
                idle_secs: 0,
                restart_count,
                tools_cached: 0,
                ping_ok: None,
            });
        };

        let idle_secs = Instant::now().duration_since(last_used).as_secs();
        if !transport.is_alive().await {
            return Ok(ServerHealth {
                server_id: server.to_string(),
                alive: false,
                idle_secs,
                restart_count,
                tools_cached,
                ping_ok: None,
            });
        }

        let (alive, ping_ok) =
            match tokio::time::timeout(HEALTH_PING_TIMEOUT, transport.ping()).await {
                Ok(Ok(())) => (true, Some(true)),
                Ok(Err(ref err)) if is_method_not_found_error(err) => (true, Some(true)),
                Ok(Err(_)) | Err(_) => (false, Some(false)),
            };

        Ok(ServerHealth {
            server_id: server.to_string(),
            alive,
            idle_secs,
            restart_count,
            tools_cached,
            ping_ok,
        })
    }

    pub async fn health_check_all(&self) -> Vec<ServerHealth> {
        let server_names: Vec<String> = self.configs.keys().cloned().collect();
        stream::iter(server_names)
            .map(|server| async move { self.health_check(&server).await.ok() })
            .buffer_unordered(MCP_CONCURRENT_PROBES)
            .filter_map(|opt| async move { opt })
            .collect()
            .await
    }

    pub fn start_idle_reaper(
        self: &Arc<Self>,
        check_interval: Duration,
        max_idle: Duration,
    ) -> IdleReaperHandle {
        self.set_idle_ttl(max_idle);
        let (tx, mut rx) = oneshot::channel::<()>();
        let weak = Arc::downgrade(self);
        let interval_dur = check_interval.max(Duration::from_millis(1));
        let task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval_dur);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await;
            loop {
                tokio::select! {
                    biased;
                    _ = &mut rx => break,
                    _ = ticker.tick() => {
                        let Some(sup) = weak.upgrade() else {
                            break;
                        };
                        let reaped = sup.shutdown_idle(max_idle).await;
                        if reaped > 0 {
                            tracing::debug!(reaped, "idle MCP reaper shut down idle servers");
                        }
                    }
                }
            }
        });
        IdleReaperHandle {
            cancel: Some(tx),
            task: Some(task),
        }
    }

    /// Start a background idle reaper that dynamically reads `self.idle_ttl()` on each tick.
    pub fn start_configured_idle_reaper(
        self: &Arc<Self>,
        check_interval: Duration,
    ) -> IdleReaperHandle {
        let (tx, mut rx) = oneshot::channel::<()>();
        let weak = Arc::downgrade(self);
        let interval_dur = check_interval.max(Duration::from_millis(1));
        let task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval_dur);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await;
            loop {
                tokio::select! {
                    biased;
                    _ = &mut rx => break,
                    _ = ticker.tick() => {
                        let Some(sup) = weak.upgrade() else {
                            break;
                        };
                        let reaped = sup.shutdown_idle_with_configured_ttl().await;
                        if reaped > 0 {
                            tracing::debug!(reaped, "configured idle MCP reaper shut down idle servers");
                        }
                    }
                }
            }
        });
        IdleReaperHandle {
            cancel: Some(tx),
            task: Some(task),
        }
    }

    /// Reap idle servers using the supervisor's currently configured `idle_ttl()`.
    pub async fn shutdown_idle_with_configured_ttl(&self) -> usize {
        self.shutdown_idle(self.idle_ttl()).await
    }

    pub async fn shutdown_idle(&self, max_idle: Duration) -> usize {
        let now = Instant::now();
        let pinned_snapshot: HashSet<String> = {
            let guard = self
                .pinned_counts
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard
                .iter()
                .filter(|(_, count)| **count > 0)
                .map(|(name, _)| name.clone())
                .collect()
        };
        let in_flight_snapshot: HashSet<String> = {
            let guard = self
                .in_flight_calls
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard
                .iter()
                .filter(|(_, count)| **count > 0)
                .map(|(name, _)| name.clone())
                .collect()
        };
        let touched_snapshot: HashMap<String, (Instant, u64)> = {
            let guard = self
                .last_touched
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        let mut to_remove = Vec::new();
        {
            let guard = self.clients.lock().await;
            for (name, c) in guard.iter() {
                if pinned_snapshot.contains(name) || in_flight_snapshot.contains(name) {
                    continue;
                }
                let effective_last_used = touched_snapshot
                    .get(name)
                    .map(|(inst, _)| *inst)
                    .map_or(c.last_used, |t| c.last_used.max(t));
                if now.duration_since(effective_last_used) >= max_idle {
                    to_remove.push(name.clone());
                }
            }
        }
        let count = to_remove.len();
        if count > 0 {
            stream::iter(to_remove)
                .map(|name| async move {
                    self.drop_client(&name).await;
                })
                .buffer_unordered(MCP_CONCURRENT_PROBES)
                .collect::<Vec<()>>()
                .await;
        }
        count
    }

    /// Gracefully drain in-flight calls and shut down a single MCP server.
    ///
    /// Respects active server pins (returns `Ok(false)` without killing a pinned server).
    /// Returns `Ok(true)` if the server was running and shut down cleanly, or `Ok(false)`
    /// if the server was not running or was skipped due to an active pin.
    pub async fn shutdown_server(&self, server_id: &str) -> anyhow::Result<bool> {
        self.shutdown_server_with_options(server_id, false, DEFAULT_GRACEFUL_DRAIN_TIMEOUT)
            .await
    }

    /// Gracefully drain in-flight calls up to `drain_timeout` and shut down `server_id`.
    ///
    /// When `ignore_pins` is `false`, active pins prevent shutdown and this returns `Ok(false)`.
    /// When `ignore_pins` is `true` (e.g. during an explicit CLI <-> MCP file-lock handoff),
    /// in-flight calls are still drained cleanly up to `drain_timeout` before shutting down
    /// the server so OS file handles are released.
    pub async fn shutdown_server_with_options(
        &self,
        server_id: &str,
        ignore_pins: bool,
        drain_timeout: Duration,
    ) -> anyhow::Result<bool> {
        let is_present = self.clients.lock().await.contains_key(server_id);
        if !is_present {
            return Ok(false);
        }

        if !ignore_pins && self.is_server_pinned(server_id) {
            tracing::debug!(
                server = %server_id,
                pinned_count = self.pinned_count(server_id),
                "deferring shutdown_server because server is pinned"
            );
            return Ok(false);
        }

        // Wait for any in-flight tool calls on this server to finish cleanly.
        let deadline = Instant::now() + drain_timeout;
        loop {
            let notified = self.in_flight_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            if self.in_flight_count(server_id) == 0 {
                break;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                tracing::warn!(
                    server = %server_id,
                    in_flight = self.in_flight_count(server_id),
                    "graceful drain timed out; proceeding with server shutdown"
                );
                break;
            }
            if tokio::time::timeout(remaining, notified).await.is_err() {
                tracing::warn!(
                    server = %server_id,
                    in_flight = self.in_flight_count(server_id),
                    "graceful drain timed out; proceeding with server shutdown"
                );
                break;
            }
        }

        if !ignore_pins && self.is_server_pinned(server_id) {
            tracing::debug!(
                server = %server_id,
                pinned_count = self.pinned_count(server_id),
                "deferring shutdown_server because server became pinned during drain"
            );
            return Ok(false);
        }

        // Serialize against concurrent lazy spawns for the same server.
        let spawn_lock = self.server_spawn_lock(server_id).await;
        let _spawn_guard = spawn_lock.lock().await;

        self.clear_pending_crash(server_id).await;
        let removed = self.clients.lock().await.remove(server_id);
        match removed {
            Some(client) => {
                client
                    .transport
                    .shutdown()
                    .await
                    .map_err(|e| anyhow::anyhow!("failed shutting down MCP server `{server_id}`: {e}"))?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    pub async fn is_server_running(&self, server_id: &str) -> bool {
        let transport = {
            let guard = self.clients.lock().await;
            guard.get(server_id).map(|c| Arc::clone(&c.transport))
        };
        match transport {
            Some(tr) => tr.is_alive().await,
            None => false,
        }
    }

    /// Return non-spawning lifecycle diagnostics for a single configured server.
    pub async fn server_lifecycle_status(&self, server_id: &str) -> Result<ServerLifecycleStatus> {
        if !self.configs.contains_key(server_id) {
            return Err(McpError::UnknownServer(server_id.to_string()));
        }
        Ok(self.build_lifecycle_status(server_id).await)
    }

    /// Return non-spawning lifecycle diagnostics for all configured servers.
    pub async fn lifecycle_statuses(&self) -> Vec<ServerLifecycleStatus> {
        let server_ids: Vec<String> = self.configs.keys().cloned().collect();
        stream::iter(server_ids)
            .map(|server_id| async move { self.build_lifecycle_status(&server_id).await })
            .buffered(MCP_CONCURRENT_PROBES)
            .collect()
            .await
    }

    /// Return lifecycle diagnostics for currently running MCP servers only.
    pub async fn active_server_diagnostics(&self) -> Vec<ServerLifecycleStatus> {
        let mut names: Vec<String> = self.clients.lock().await.keys().cloned().collect();
        names.sort();
        stream::iter(names)
            .map(|server_id| async move { self.build_lifecycle_status(&server_id).await })
            .buffered(MCP_CONCURRENT_PROBES)
            .filter_map(|status| async move { status.running.then_some(status) })
            .collect()
            .await
    }

    async fn build_lifecycle_status(&self, server_id: &str) -> ServerLifecycleStatus {
        let now = Instant::now();
        let pinned_count = self.pinned_count(server_id);
        let in_flight_calls = self.in_flight_count(server_id);
        let epoch = self.server_epoch(server_id);
        let idle_ttl_secs = self.idle_ttl().as_secs();
        let touched = {
            let guard = self
                .last_touched
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.get(server_id).copied()
        };

        let snapshot = {
            let guard = self.clients.lock().await;
            guard.get(server_id).map(|c| {
                (
                    Arc::clone(&c.transport),
                    c.last_used,
                    c.last_used_at_ms,
                )
            })
        };

        match snapshot {
            Some((transport, last_used, last_used_at_ms)) => {
                let running = transport.is_alive().await;
                let pid = if running {
                    transport.process_id().await
                } else {
                    None
                };
                let (effective_instant, effective_epoch_ms) = match touched {
                    Some((t_inst, t_ms)) if t_inst > last_used => (t_inst, t_ms),
                    _ => (last_used, last_used_at_ms),
                };
                let idle_secs = if running {
                    now.duration_since(effective_instant).as_secs()
                } else {
                    0
                };
                ServerLifecycleStatus {
                    server_id: server_id.to_string(),
                    running,
                    pid,
                    last_used_at: Some(effective_epoch_ms),
                    idle_secs,
                    pinned_count,
                    in_flight_calls,
                    epoch,
                    idle_ttl_secs,
                }
            }
            None => ServerLifecycleStatus {
                server_id: server_id.to_string(),
                running: false,
                pid: None,
                last_used_at: touched.map(|(_, ms)| ms),
                idle_secs: 0,
                pinned_count,
                in_flight_calls,
                epoch,
                idle_ttl_secs,
            },
        }
    }

    pub async fn running_servers(&self) -> Vec<String> {
        let guard = self.clients.lock().await;
        let mut out = Vec::new();
        for (name, c) in guard.iter() {
            if c.transport.is_alive().await {
                out.push(name.clone());
            }
        }
        out
    }

    pub async fn server_pids(&self) -> BTreeMap<String, u32> {
        let transports: Vec<(String, Arc<dyn McpTransport>)> = {
            let guard = self.clients.lock().await;
            guard
                .iter()
                .map(|(server_id, client)| (server_id.clone(), Arc::clone(&client.transport)))
                .collect()
        };
        let mut pids = BTreeMap::new();
        for (server_id, transport) in transports {
            if let Some(pid) = transport.process_id().await {
                pids.insert(server_id, pid);
            }
        }
        pids
    }

    pub async fn shutdown_all(&self) {
        self.pending_crash_respawn.lock().await.clear();
        let names: Vec<String> = self.clients.lock().await.keys().cloned().collect();
        if !names.is_empty() {
            stream::iter(names)
                .map(|name| async move {
                    self.drop_client(&name).await;
                })
                .buffer_unordered(MCP_CONCURRENT_PROBES)
                .collect::<Vec<()>>()
                .await;
        }
    }
}

fn is_method_not_found_error(err: &McpError) -> bool {
    match err {
        McpError::Protocol(msg) => {
            let lower = msg.to_ascii_lowercase();
            lower.contains("method not found") || lower.contains("-32601")
        }
        _ => false,
    }
}

fn is_command_discovery_tool(raw_tool: &str) -> bool {
    let lower = raw_tool.trim().to_ascii_lowercase();
    lower == "list_commands"
        || lower
            .strip_suffix("_list_commands")
            .is_some_and(|prefix| !prefix.is_empty())
        || lower == "command_list"
        || lower
            .strip_suffix("_command_list")
            .is_some_and(|prefix| !prefix.is_empty())
        || lower == "list_functions"
        || lower
            .strip_suffix("_list_functions")
            .is_some_and(|prefix| !prefix.is_empty())
}

fn tool_info_is_read_only(info: &McpToolInfo) -> bool {
    match &info.annotations {
        Some(ann) => ann.destructive_hint != Some(true) && ann.read_only_hint != Some(false),
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_max_active_tools_is_128() {
        assert_eq!(DEFAULT_MAX_ACTIVE_TOOLS, 128);
    }

    #[test]
    fn mcp_tool_info_deserializes_annotations() {
        let raw = json!({
            "name": "export",
            "description": "Export file",
            "inputSchema": { "type": "object" },
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        });
        let info: McpToolInfo = serde_json::from_value(raw).unwrap();
        let ann = info.annotations.unwrap();
        assert_eq!(ann.read_only_hint, Some(true));
        assert_eq!(ann.destructive_hint, Some(false));
        assert_eq!(ann.idempotent_hint, Some(true));
        assert_eq!(ann.open_world_hint, Some(false));

        let no_ann: McpToolInfo = serde_json::from_value(json!({ "name": "render" })).unwrap();
        assert!(no_ann.annotations.is_none());
    }

    #[test]
    fn parse_call_tool_result_handles_images_structured_and_errors() {
        // Image-only response populates images and descriptive text
        let img_only = json!({
            "content": [{ "type": "image", "mimeType": "image/png", "data": "iVBORw0KGgo=" }],
            "isError": false
        });
        let parsed = parse_call_tool_result(&img_only);
        assert_eq!(parsed.images.len(), 1);
        assert_eq!(parsed.images[0].mime_type, "image/png");
        assert_eq!(parsed.images[0].data, "iVBORw0KGgo=");
        assert!(parsed.text.contains("image/png"));
        assert!(!parsed.is_error);

        // Brief text + structuredContent appends structured summary
        let brief_with_structured = json!({
            "content": [{ "type": "text", "text": "Saved document" }],
            "structuredContent": { "path": "report.docx", "pages": 3 },
            "isError": false
        });
        let parsed2 = parse_call_tool_result(&brief_with_structured);
        assert!(parsed2.text.contains("Saved document"));
        assert!(parsed2.text.contains("report.docx"));

        // Identical text & structuredContent (like mock-craft-mcp) does not duplicate
        let mock_style = json!({
            "content": [{ "type": "text", "text": "{\"ok\":true}" }],
            "structuredContent": { "ok": true },
            "isError": false
        });
        let parsed3 = parse_call_tool_result(&mock_style);
        assert_eq!(parsed3.text, "{\"ok\":true}");

        // Empty error response populates non-empty diagnostic
        let empty_err = json!({ "content": [], "isError": true });
        let parsed4 = parse_call_tool_result(&empty_err);
        assert!(parsed4.is_error);
        assert!(!parsed4.text.trim().is_empty());

        // Huge structuredContent (> 4096 bytes) is skipped from appended summary
        let big_payload = "x".repeat(5000);
        let huge_structured = json!({
            "content": [{ "type": "text", "text": "Summary ok" }],
            "structuredContent": { "blob": big_payload },
            "isError": false
        });
        let parsed5 = parse_call_tool_result(&huge_structured);
        assert_eq!(parsed5.text, "Summary ok");
        assert!(!parsed5.text.contains("[structuredContent]"));
    }

    #[tokio::test]
    async fn bounded_reader_accepts_normal_lines_and_rejects_oversized_lines() {
        let normal1 = "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":\"ok\"}\n";
        let oversized = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":42,\"result\":\"{}\"}}\n",
            "A".repeat(256)
        );
        let normal2 = "{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":\"recovered\"}\r\n";

        let mut payload = Vec::new();
        payload.extend_from_slice(normal1.as_bytes());
        payload.extend_from_slice(oversized.as_bytes());
        payload.extend_from_slice(normal2.as_bytes());

        // Small buffer capacity exercises multi-chunk fill_buf/consume draining.
        let mut reader = BufReader::with_capacity(16, &payload[..]);

        let r1 = read_bounded_line(&mut reader, 64).await.unwrap();
        assert_eq!(
            r1,
            BoundedLine::Line("{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":\"ok\"}".to_string())
        );

        let r2 = read_bounded_line(&mut reader, 64).await.unwrap();
        match r2 {
            BoundedLine::TooLarge { prefix } => {
                assert_eq!(prefix.len(), 64);
                assert_eq!(extract_jsonrpc_id_from_prefix(&prefix), Some(42));
            }
            other => panic!("expected TooLarge, got {other:?}"),
        }

        let r3 = read_bounded_line(&mut reader, 64).await.unwrap();
        assert_eq!(
            r3,
            BoundedLine::Line(
                "{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":\"recovered\"}".to_string()
            )
        );

        let r4 = read_bounded_line(&mut reader, 64).await.unwrap();
        assert_eq!(r4, BoundedLine::Eof);
    }

    #[test]
    fn timeout_error_hints_chunked_processing_and_payload_too_large_formats() {
        let timeout_msg = McpError::Timeout(Duration::from_secs(30)).to_string();
        assert!(timeout_msg.contains("smaller chunks"));

        let oversized_msg = McpError::PayloadTooLarge {
            server: "word".to_string(),
            max_bytes: MAX_MCP_MESSAGE_BYTES,
        }
        .to_string();
        assert!(oversized_msg.contains("word"));
        assert!(oversized_msg.contains(&MAX_MCP_MESSAGE_BYTES.to_string()));
    }

    struct MockTransport {
        tools: Vec<McpToolInfo>,
        instructions: Option<String>,
        command_response: std::result::Result<McpCallResult, String>,
        alive: AtomicBool,
        list_calls: Arc<AtomicU64>,
        tool_calls: Arc<Mutex<Vec<(String, Value)>>>,
        shutdown_calls: Arc<AtomicU64>,
    }

    #[async_trait]
    impl McpTransport for MockTransport {
        async fn list_tools(&self) -> Result<Vec<McpToolInfo>> {
            self.list_calls.fetch_add(1, Ordering::SeqCst);
            Ok(self.tools.clone())
        }

        async fn call_tool(&self, name: &str, arguments: Value) -> Result<McpCallResult> {
            self.tool_calls
                .lock()
                .await
                .push((name.to_string(), arguments));
            match &self.command_response {
                Ok(res) => Ok(res.clone()),
                Err(msg) => Err(McpError::Protocol(msg.clone())),
            }
        }

        async fn server_instructions(&self) -> Option<String> {
            self.instructions.clone()
        }

        async fn is_alive(&self) -> bool {
            self.alive.load(Ordering::SeqCst)
        }

        async fn shutdown(&self) -> Result<()> {
            self.alive.store(false, Ordering::SeqCst);
            self.shutdown_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[tokio::test]
    async fn warmup_probes_commands_drops_idle_client_and_skips_spawn_on_fresh_cache() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cache_path = tmp.path().join("mcp_capabilities.json");
        let bin = tmp.path().join("word-mcp.exe");
        std::fs::write(&bin, b"binary-v1").unwrap();

        let mut configs = BTreeMap::new();
        configs.insert(
            "word".to_string(),
            McpServerConfig::stdio(
                bin.to_string_lossy().to_string(),
                vec!["--stdio".to_string()],
            ),
        );

        let spawn_count = Arc::new(AtomicU64::new(0));
        let list_calls = Arc::new(AtomicU64::new(0));
        let tool_calls = Arc::new(Mutex::new(Vec::new()));
        let shutdown_calls = Arc::new(AtomicU64::new(0));

        let cache = Arc::new(McpCapabilityCache::load_or_new(cache_path.clone()));
        let pool = McpPool::new(configs.clone(), Duration::from_secs(5), 64)
            .with_capability_cache(Arc::clone(&cache));

        {
            let sc = Arc::clone(&spawn_count);
            let lc = Arc::clone(&list_calls);
            let tc = Arc::clone(&tool_calls);
            let sh = Arc::clone(&shutdown_calls);
            pool.register_mock_transport_factory("word", move || {
                sc.fetch_add(1, Ordering::SeqCst);
                Arc::new(MockTransport {
                    tools: vec![
                        McpToolInfo {
                            name: "new_document".to_string(),
                            description: "Create doc".to_string(),
                            input_schema: json!({"type": "object"}),
                            annotations: None,
                        },
                        McpToolInfo {
                            name: "list_commands".to_string(),
                            description: "List commands".to_string(),
                            input_schema: json!({"type": "object"}),
                            annotations: Some(McpToolAnnotations {
                                read_only_hint: Some(true),
                                ..Default::default()
                            }),
                        },
                    ],
                    instructions: Some("Prefer batch".to_string()),
                    command_response: Ok(McpCallResult {
                        text: json!({
                            "commands": [
                                { "id": "para.style", "params": { "style": "string" } },
                                "format.bold"
                            ]
                        })
                        .to_string(),
                        structured: None,
                        is_error: false,
                        images: Vec::new(),
                    }),
                    alive: AtomicBool::new(true),
                    list_calls: Arc::clone(&lc),
                    tool_calls: Arc::clone(&tc),
                    shutdown_calls: Arc::clone(&sh),
                })
            })
            .await;
        }

        // Warmup connects once, lists tools, calls list_commands({}), caches, and drops client.
        let caps = pool
            .warm_server_capabilities("word", Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(caps.tools.len(), 2);
        assert_eq!(caps.commands.len(), 2);
        assert_eq!(caps.server_instructions.as_deref(), Some("Prefer batch"));
        assert_eq!(spawn_count.load(Ordering::SeqCst), 1);
        assert_eq!(list_calls.load(Ordering::SeqCst), 1);
        assert_eq!(shutdown_calls.load(Ordering::SeqCst), 1);
        assert!(pool.running_servers().await.is_empty());
        assert_eq!(
            tool_calls.lock().await.as_slice(),
            &[("list_commands".to_string(), json!({}))]
        );

        // Second warmup is a fast no-op.
        let caps2 = pool
            .warm_server_capabilities("word", Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(caps2.commands.len(), 2);
        assert_eq!(spawn_count.load(Ordering::SeqCst), 1);

        // New pool loading persisted cache from disk skips spawning on list_active_tools.
        let reloaded_cache = Arc::new(McpCapabilityCache::load_or_new(cache_path));
        let pool2 = McpPool::new(configs.clone(), Duration::from_secs(5), 64)
            .with_capability_cache(reloaded_cache);
        let spawn_count_2 = Arc::new(AtomicU64::new(0));
        {
            let sc = Arc::clone(&spawn_count_2);
            let lc = Arc::clone(&list_calls);
            let tc = Arc::clone(&tool_calls);
            let sh = Arc::clone(&shutdown_calls);
            pool2
                .register_mock_transport_factory("word", move || {
                    sc.fetch_add(1, Ordering::SeqCst);
                    Arc::new(MockTransport {
                        tools: vec![],
                        instructions: None,
                        command_response: Ok(McpCallResult {
                            text: "{\"commands\":[\"doc.save\"]}".to_string(),
                            structured: None,
                            is_error: false,
                            images: Vec::new(),
                        }),
                        alive: AtomicBool::new(true),
                        list_calls: Arc::clone(&lc),
                        tool_calls: Arc::clone(&tc),
                        shutdown_calls: Arc::clone(&sh),
                    })
                })
                .await;
        }

        let specs = pool2
            .list_active_tools(&["word".to_string()])
            .await
            .unwrap();
        assert_eq!(specs.len(), 2);
        assert_eq!(spawn_count_2.load(Ordering::SeqCst), 0);
        assert!(pool2.running_servers().await.is_empty());

        let digest = pool2.cached_capability_digest(&["word".to_string()], 500);
        assert!(digest.contains("new_document"));
        assert!(digest.contains("para.style"));

        // Actual call_tool spawns the server and auto-learns new commands from list_commands.
        let res = pool2.call_tool("word__list_commands", json!({})).await.unwrap();
        assert!(!res.is_error);
        assert_eq!(spawn_count_2.load(Ordering::SeqCst), 1);
        let entry = pool2
            .capability_cache()
            .unwrap()
            .get_any("word")
            .unwrap();
        assert!(entry.commands.contains_key("doc.save"));

        // Binary upgrade invalidates digest and forces fresh list_tools on next discovery.
        std::fs::write(&bin, b"binary-v2-upgraded").unwrap();
        assert!(pool2
            .cached_capability_digest(&["word".to_string()], 500)
            .is_empty());
        pool2.shutdown_all().await;
    }

    #[tokio::test]
    async fn warmup_skips_non_readonly_list_commands_and_reports_batch_results() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cache = Arc::new(McpCapabilityCache::load_or_new(
            tmp.path().join("cache.json"),
        ));

        let mut configs = BTreeMap::new();
        configs.insert(
            "pdf".to_string(),
            McpServerConfig::stdio("mock-pdf", vec![]),
        );
        configs.insert(
            "broken".to_string(),
            McpServerConfig::stdio("definitely-missing-binary-xyz", vec![]),
        );

        let tool_calls = Arc::new(Mutex::new(Vec::new()));
        let pool = McpPool::new(configs, Duration::from_secs(5), 64)
            .with_capability_cache(Arc::clone(&cache));

        {
            let tc = Arc::clone(&tool_calls);
            pool.register_mock_transport_factory("pdf", move || {
                Arc::new(MockTransport {
                    tools: vec![McpToolInfo {
                        name: "command_list".to_string(),
                        description: "Unsafe command list".to_string(),
                        input_schema: json!({"type": "object"}),
                        annotations: Some(McpToolAnnotations {
                            read_only_hint: Some(false),
                            ..Default::default()
                        }),
                    }],
                    instructions: None,
                    command_response: Ok(McpCallResult::default()),
                    alive: AtomicBool::new(true),
                    list_calls: Arc::new(AtomicU64::new(0)),
                    tool_calls: Arc::clone(&tc),
                    shutdown_calls: Arc::new(AtomicU64::new(0)),
                })
            })
            .await;
        }

        let results = pool
            .warm_servers_capabilities(
                &["pdf".to_string(), "broken".to_string()],
                Duration::from_secs(2),
            )
            .await;
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].0, "pdf");
        assert_eq!(results[0].1, Ok(1));
        assert_eq!(results[1].0, "broken");
        assert!(results[1].1.is_err());
        assert!(tool_calls.lock().await.is_empty());
    }

    #[derive(Clone, Copy)]
    enum PingMode {
        Ok,
        MethodNotFound,
        FailClosed,
    }

    struct ConfigurableMockTransport {
        tools: Vec<McpToolInfo>,
        alive: Arc<AtomicBool>,
        ping_mode: PingMode,
        fail_next_call: Arc<AtomicBool>,
        spawn_id: u64,
        shutdown_calls: Arc<AtomicU64>,
    }

    #[async_trait]
    impl McpTransport for ConfigurableMockTransport {
        async fn list_tools(&self) -> Result<Vec<McpToolInfo>> {
            Ok(self.tools.clone())
        }

        async fn call_tool(&self, name: &str, _arguments: Value) -> Result<McpCallResult> {
            if self.fail_next_call.swap(false, Ordering::SeqCst) {
                self.alive.store(false, Ordering::SeqCst);
                return Err(McpError::TransportClosed);
            }
            Ok(McpCallResult {
                text: format!("{name}:{}", self.spawn_id),
                structured: None,
                is_error: false,
                images: Vec::new(),
            })
        }

        async fn ping(&self) -> Result<()> {
            match self.ping_mode {
                PingMode::Ok => Ok(()),
                PingMode::MethodNotFound => {
                    Err(McpError::Protocol("Method not found: ping".to_string()))
                }
                PingMode::FailClosed => Err(McpError::TransportClosed),
            }
        }

        async fn is_alive(&self) -> bool {
            self.alive.load(Ordering::SeqCst)
        }

        async fn shutdown(&self) -> Result<()> {
            self.alive.store(false, Ordering::SeqCst);
            self.shutdown_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[tokio::test]
    async fn health_check_and_health_check_all_cover_ping_and_states() {
        let mut configs = BTreeMap::new();
        configs.insert("alpha".to_string(), McpServerConfig::stdio("a", vec![]));
        configs.insert("beta".to_string(), McpServerConfig::stdio("b", vec![]));
        configs.insert("gamma".to_string(), McpServerConfig::stdio("c", vec![]));

        let pool = McpConnectionPool::new(configs, Duration::from_secs(5), 64);
        assert_eq!(pool.configured_servers(), vec!["alpha", "beta", "gamma"]);
        assert!(matches!(
            pool.health_check("missing").await,
            Err(McpError::UnknownServer(_))
        ));

        let alpha_alive = Arc::new(AtomicBool::new(true));
        pool.register_mock_transport_factory("alpha", {
            let alive = Arc::clone(&alpha_alive);
            move || {
                Arc::new(ConfigurableMockTransport {
                    tools: vec![McpToolInfo {
                        name: "read_doc".to_string(),
                        description: "Read".to_string(),
                        input_schema: json!({"type": "object"}),
                        annotations: None,
                    }],
                    alive: Arc::clone(&alive),
                    ping_mode: PingMode::Ok,
                    fail_next_call: Arc::new(AtomicBool::new(false)),
                    spawn_id: 1,
                    shutdown_calls: Arc::new(AtomicU64::new(0)),
                })
            }
        })
        .await;

        pool.register_mock_transport_factory("beta", || {
            Arc::new(ConfigurableMockTransport {
                tools: vec![McpToolInfo {
                    name: "read_sheet".to_string(),
                    description: "Read".to_string(),
                    input_schema: json!({"type": "object"}),
                    annotations: None,
                }],
                alive: Arc::new(AtomicBool::new(true)),
                ping_mode: PingMode::MethodNotFound,
                fail_next_call: Arc::new(AtomicBool::new(false)),
                spawn_id: 1,
                shutdown_calls: Arc::new(AtomicU64::new(0)),
            })
        })
        .await;

        pool.register_mock_transport_factory("gamma", || {
            Arc::new(ConfigurableMockTransport {
                tools: vec![],
                alive: Arc::new(AtomicBool::new(true)),
                ping_mode: PingMode::FailClosed,
                fail_next_call: Arc::new(AtomicBool::new(false)),
                spawn_id: 1,
                shutdown_calls: Arc::new(AtomicU64::new(0)),
            })
        })
        .await;

        // Before spawn: not alive, ping_ok = None
        let pre = pool.health_check("alpha").await.unwrap();
        assert!(!pre.alive);
        assert_eq!(pre.ping_ok, None);
        assert_eq!(pre.tools_cached, 0);

        // Spawn alpha and beta via list_active_tools, and gamma via call_tool
        pool.list_active_tools(&["alpha".to_string(), "beta".to_string()])
            .await
            .unwrap();
        pool.call_tool("gamma__noop", json!({})).await.unwrap();

        let all = pool.health_check_all().await;
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].server_id, "alpha");
        assert!(all[0].alive);
        assert_eq!(all[0].ping_ok, Some(true));
        assert_eq!(all[0].tools_cached, 1);

        assert_eq!(all[1].server_id, "beta");
        assert!(all[1].alive);
        assert_eq!(all[1].ping_ok, Some(true));

        assert_eq!(all[2].server_id, "gamma");
        assert!(!all[2].alive);
        assert_eq!(all[2].ping_ok, Some(false));

        // If transport reports is_alive() == false, health_check skips ping -> ping_ok = None
        alpha_alive.store(false, Ordering::SeqCst);
        let dead = pool.health_check("alpha").await.unwrap();
        assert!(!dead.alive);
        assert_eq!(dead.ping_ok, None);
    }

    #[tokio::test]
    async fn restart_count_tracks_crash_respawns_only() {
        let mut configs = BTreeMap::new();
        configs.insert("worker".to_string(), McpServerConfig::stdio("w", vec![]));

        let pool = McpSupervisor::new(configs, Duration::from_secs(5), 64);
        let spawns = Arc::new(AtomicU64::new(0));
        let fail_first_call = Arc::new(AtomicBool::new(true));
        let first_alive = Arc::new(AtomicBool::new(true));

        pool.register_mock_transport_factory("worker", {
            let spawns = Arc::clone(&spawns);
            let fail_first = Arc::clone(&fail_first_call);
            let first_alive = Arc::clone(&first_alive);
            move || {
                let id = spawns.fetch_add(1, Ordering::SeqCst) + 1;
                Arc::new(ConfigurableMockTransport {
                    tools: vec![McpToolInfo {
                        name: "read_data".to_string(),
                        description: "Read".to_string(),
                        input_schema: json!({"type": "object"}),
                        annotations: Some(McpToolAnnotations {
                            read_only_hint: Some(true),
                            ..Default::default()
                        }),
                    }],
                    alive: if id == 1 {
                        Arc::clone(&first_alive)
                    } else {
                        Arc::new(AtomicBool::new(true))
                    },
                    ping_mode: PingMode::Ok,
                    fail_next_call: if id == 1 {
                        Arc::clone(&fail_first)
                    } else {
                        Arc::new(AtomicBool::new(false))
                    },
                    spawn_id: id,
                    shutdown_calls: Arc::new(AtomicU64::new(0)),
                })
            }
        })
        .await;

        // First call crashes (TransportClosed) and auto-respawns (restart_count = 1)
        let res = pool.call_tool("worker__read_data", json!({})).await.unwrap();
        assert_eq!(res.text, "read_data:2");
        let h1 = pool.health_check("worker").await.unwrap();
        assert_eq!(h1.restart_count, 1);
        assert!(h1.alive);

        // Intentional shutdown_all + respawn must NOT increment restart_count
        pool.shutdown_all().await;
        let res2 = pool.call_tool("worker__read_data", json!({})).await.unwrap();
        assert_eq!(res2.text, "read_data:3");
        let h2 = pool.health_check("worker").await.unwrap();
        assert_eq!(h2.restart_count, 1);

        // Background death detected via is_alive() == false on next call increments restart_count
        {
            let guard = pool.clients.lock().await;
            let tr = &guard.get("worker").unwrap().transport;
            let _ = tr.shutdown().await;
        }
        let res3 = pool.call_tool("worker__read_data", json!({})).await.unwrap();
        assert_eq!(res3.text, "read_data:4");
        let h3 = pool.health_check("worker").await.unwrap();
        assert_eq!(h3.restart_count, 2);
    }

    #[tokio::test]
    async fn idle_reaper_shuts_down_idle_servers_and_stops_cleanly() {
        let mut configs = BTreeMap::new();
        configs.insert("idle_srv".to_string(), McpServerConfig::stdio("i", vec![]));

        let pool = Arc::new(McpSupervisor::new(configs, Duration::from_secs(5), 64));
        let shutdowns = Arc::new(AtomicU64::new(0));
        pool.register_mock_transport_factory("idle_srv", {
            let shutdowns = Arc::clone(&shutdowns);
            move || {
                Arc::new(ConfigurableMockTransport {
                    tools: vec![McpToolInfo {
                        name: "ping_tool".to_string(),
                        description: "Ping".to_string(),
                        input_schema: json!({"type": "object"}),
                        annotations: None,
                    }],
                    alive: Arc::new(AtomicBool::new(true)),
                    ping_mode: PingMode::Ok,
                    fail_next_call: Arc::new(AtomicBool::new(false)),
                    spawn_id: 1,
                    shutdown_calls: Arc::clone(&shutdowns),
                })
            }
        })
        .await;

        pool.call_tool("idle_srv__ping_tool", json!({})).await.unwrap();
        assert_eq!(pool.running_servers().await, vec!["idle_srv"]);

        let reaper = pool.start_idle_reaper(Duration::from_millis(15), Duration::from_millis(25));
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(pool.running_servers().await.is_empty());
        assert_eq!(shutdowns.load(Ordering::SeqCst), 1);

        reaper.stop().await;

        // Also verify Drop stops cleanly without leaking
        pool.call_tool("idle_srv__ping_tool", json!({})).await.unwrap();
        let reaper2 = pool.start_idle_reaper(Duration::from_millis(15), Duration::from_millis(25));
        drop(reaper2);
        pool.shutdown_all().await;
    }

    #[tokio::test]
    async fn list_tools_ephemeral_spawns_and_cleans_up_when_not_live() {
        let mut configs = BTreeMap::new();
        configs.insert("ephem".to_string(), McpServerConfig::stdio("e", vec![]));

        let pool = McpSupervisor::new(configs, Duration::from_secs(5), 64);
        let spawns = Arc::new(AtomicU64::new(0));
        let shutdowns = Arc::new(AtomicU64::new(0));
        pool.register_mock_transport_factory("ephem", {
            let spawns = Arc::clone(&spawns);
            let shutdowns = Arc::clone(&shutdowns);
            move || {
                let id = spawns.fetch_add(1, Ordering::SeqCst) + 1;
                Arc::new(ConfigurableMockTransport {
                    tools: vec![McpToolInfo {
                        name: "inspect".to_string(),
                        description: "Inspect".to_string(),
                        input_schema: json!({"type": "object"}),
                        annotations: None,
                    }],
                    alive: Arc::new(AtomicBool::new(true)),
                    ping_mode: PingMode::Ok,
                    fail_next_call: Arc::new(AtomicBool::new(false)),
                    spawn_id: id,
                    shutdown_calls: Arc::clone(&shutdowns),
                })
            }
        })
        .await;

        // Not live beforehand -> spawns, lists tools, shuts down
        let tools = pool
            .list_tools_ephemeral("ephem", Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "inspect");
        assert_eq!(spawns.load(Ordering::SeqCst), 1);
        assert_eq!(shutdowns.load(Ordering::SeqCst), 1);
        assert!(pool.running_servers().await.is_empty());

        // Already live -> reuses live client and does NOT shut it down
        pool.call_tool("ephem__inspect", json!({})).await.unwrap();
        assert_eq!(spawns.load(Ordering::SeqCst), 2);
        let tools2 = pool
            .list_tools_ephemeral("ephem", Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(tools2.len(), 1);
        assert_eq!(spawns.load(Ordering::SeqCst), 2);
        assert_eq!(shutdowns.load(Ordering::SeqCst), 1);
        assert_eq!(pool.running_servers().await, vec!["ephem"]);

        pool.shutdown_all().await;
    }

    struct PidMockTransport {
        pid: Option<u32>,
    }

    #[async_trait]
    impl McpTransport for PidMockTransport {
        async fn list_tools(&self) -> Result<Vec<McpToolInfo>> {
            Ok(vec![McpToolInfo {
                name: "noop".to_string(),
                description: "Noop".to_string(),
                input_schema: json!({"type": "object"}),
                annotations: None,
            }])
        }

        async fn call_tool(&self, _name: &str, _arguments: Value) -> Result<McpCallResult> {
            Ok(McpCallResult::default())
        }

        async fn is_alive(&self) -> bool {
            true
        }

        async fn process_id(&self) -> Option<u32> {
            self.pid
        }

        async fn shutdown(&self) -> Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn server_pids_returns_empty_when_idle_and_collects_running_pids() {
        let mut configs = BTreeMap::new();
        configs.insert("alpha".to_string(), McpServerConfig::stdio("a", vec![]));
        configs.insert("beta".to_string(), McpServerConfig::stdio("b", vec![]));

        let pool = McpSupervisor::new(configs, Duration::from_secs(5), 64);
        assert!(pool.server_pids().await.is_empty());

        pool.register_mock_transport_factory("alpha", || {
            Arc::new(PidMockTransport { pid: Some(4242) })
        })
        .await;
        pool.register_mock_transport_factory("beta", || {
            Arc::new(PidMockTransport { pid: None })
        })
        .await;

        pool.list_active_tools(&["alpha".to_string(), "beta".to_string()])
            .await
            .unwrap();

        let pids = pool.server_pids().await;
        assert_eq!(pids.len(), 1);
        assert_eq!(pids.get("alpha").copied(), Some(4242));
        assert!(!pids.contains_key("beta"));

        pool.shutdown_all().await;
        assert!(pool.server_pids().await.is_empty());
    }

    #[tokio::test]
    async fn pinned_server_survives_shutdown_idle_and_unpin_refreshes_grace() {
        let mut configs = BTreeMap::new();
        configs.insert("stateful".to_string(), McpServerConfig::stdio("s", vec![]));

        let pool = Arc::new(McpSupervisor::new(configs, Duration::from_secs(5), 64));
        let shutdowns = Arc::new(AtomicU64::new(0));
        pool.register_mock_transport_factory("stateful", {
            let shutdowns = Arc::clone(&shutdowns);
            move || {
                Arc::new(ConfigurableMockTransport {
                    tools: vec![McpToolInfo {
                        name: "doc_new".to_string(),
                        description: "New doc".to_string(),
                        input_schema: json!({"type": "object"}),
                        annotations: None,
                    }],
                    alive: Arc::new(AtomicBool::new(true)),
                    ping_mode: PingMode::Ok,
                    fail_next_call: Arc::new(AtomicBool::new(false)),
                    spawn_id: 1,
                    shutdown_calls: Arc::clone(&shutdowns),
                })
            }
        })
        .await;

        pool.call_tool("stateful__doc_new", json!({})).await.unwrap();
        assert_eq!(pool.running_servers().await, vec!["stateful"]);

        assert_eq!(pool.pin_server("stateful"), 1);
        let guard = pool.pin_guard("stateful");
        assert!(pool.is_server_pinned("stateful"));
        assert_eq!(pool.pinned_servers(), vec!["stateful"]);

        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(pool.shutdown_idle(Duration::from_millis(25)).await, 0);
        assert_eq!(pool.running_servers().await, vec!["stateful"]);
        assert_eq!(shutdowns.load(Ordering::SeqCst), 0);

        drop(guard);
        assert!(pool.is_server_pinned("stateful"));
        assert_eq!(pool.shutdown_idle(Duration::from_millis(25)).await, 0);

        // Unpinning to 0 refreshes last_touched so immediate idle check does not reap mid-resume.
        assert_eq!(pool.unpin_server("stateful"), 0);
        assert!(!pool.is_server_pinned("stateful"));
        assert!(pool.pinned_servers().is_empty());
        assert_eq!(pool.shutdown_idle(Duration::from_millis(35)).await, 0);
        assert_eq!(pool.running_servers().await, vec!["stateful"]);

        tokio::time::sleep(Duration::from_millis(55)).await;
        assert_eq!(pool.shutdown_idle(Duration::from_millis(35)).await, 1);
        assert!(pool.running_servers().await.is_empty());
        assert_eq!(shutdowns.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn server_epoch_increments_on_spawn_and_respawn() {
        let mut configs = BTreeMap::new();
        configs.insert("docapp".to_string(), McpServerConfig::stdio("d", vec![]));

        let pool = McpSupervisor::new(configs, Duration::from_secs(5), 64);
        assert_eq!(pool.server_epoch("docapp"), 0);
        assert_eq!(pool.live_server_epoch("docapp").await, None);

        let spawns = Arc::new(AtomicU64::new(0));
        pool.register_mock_transport_factory("docapp", {
            let spawns = Arc::clone(&spawns);
            move || {
                let id = spawns.fetch_add(1, Ordering::SeqCst) + 1;
                Arc::new(ConfigurableMockTransport {
                    tools: vec![McpToolInfo {
                        name: "doc_info".to_string(),
                        description: "Info".to_string(),
                        input_schema: json!({"type": "object"}),
                        annotations: Some(McpToolAnnotations {
                            read_only_hint: Some(true),
                            ..Default::default()
                        }),
                    }],
                    alive: Arc::new(AtomicBool::new(true)),
                    ping_mode: PingMode::Ok,
                    fail_next_call: Arc::new(AtomicBool::new(false)),
                    spawn_id: id,
                    shutdown_calls: Arc::new(AtomicU64::new(0)),
                })
            }
        })
        .await;

        let r1 = pool.call_tool("docapp__doc_info", json!({})).await.unwrap();
        assert_eq!(r1.text, "doc_info:1");
        assert_eq!(pool.server_epoch("docapp"), 1);
        assert_eq!(pool.live_server_epoch("docapp").await, Some(1));
        assert_eq!(pool.server_epochs().get("docapp").copied(), Some(1));

        pool.shutdown_all().await;
        assert_eq!(pool.server_epoch("docapp"), 1);
        assert_eq!(pool.live_server_epoch("docapp").await, None);

        let r2 = pool.call_tool("docapp__doc_info", json!({})).await.unwrap();
        assert_eq!(r2.text, "doc_info:2");
        assert_eq!(pool.server_epoch("docapp"), 2);
        assert_eq!(pool.live_server_epoch("docapp").await, Some(2));
    }

    #[test]
    fn is_command_discovery_tool_matches_all_expected_patterns() {
        for matched in [
            "list_commands",
            "word_list_commands",
            "word__list_commands",
            "craft_list_commands",
            "command_list",
            "photo_command_list",
            "pdf__command_list",
            "list_functions",
            "grid_list_functions",
            "grid__list_functions",
            "List_Commands",
            "Photo__Command_List",
        ] {
            assert!(
                is_command_discovery_tool(matched),
                "expected `{matched}` to match command discovery"
            );
        }

        for unmatched in [
            "",
            "_list_commands",
            "_command_list",
            "_list_functions",
            "tool_search",
            "pdf__tool_search",
            "list_documents",
            "execute",
            "list_commands_extra",
            "command_list_v2",
        ] {
            assert!(
                !is_command_discovery_tool(unmatched),
                "expected `{unmatched}` NOT to match command discovery"
            );
        }
    }

    #[tokio::test]
    async fn warmup_probes_command_list_and_list_functions_and_compacts_digest() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cache = Arc::new(McpCapabilityCache::load_or_new(
            tmp.path().join("caps.json"),
        ));

        let mut configs = BTreeMap::new();
        configs.insert("grid".to_string(), McpServerConfig::stdio("g", vec![]));

        let pool = McpPool::new(configs, Duration::from_secs(5), 64)
            .with_capability_cache(Arc::clone(&cache));
        let tool_calls = Arc::new(Mutex::new(Vec::new()));
        let tc = Arc::clone(&tool_calls);

        pool.register_mock_transport_factory("grid", move || {
            let tc = Arc::clone(&tc);
            struct GridMockTransport {
                tc: Arc<Mutex<Vec<(String, Value)>>>,
            }
            #[async_trait]
            impl McpTransport for GridMockTransport {
                async fn list_tools(&self) -> Result<Vec<McpToolInfo>> {
                    Ok(vec![
                        McpToolInfo {
                            name: "command_list".to_string(),
                            description: "List grid commands".to_string(),
                            input_schema: json!({"type": "object"}),
                            annotations: Some(McpToolAnnotations {
                                read_only_hint: Some(true),
                                ..Default::default()
                            }),
                        },
                        McpToolInfo {
                            name: "list_functions".to_string(),
                            description: "List formula functions".to_string(),
                            input_schema: json!({"type": "object"}),
                            annotations: Some(McpToolAnnotations {
                                read_only_hint: Some(true),
                                ..Default::default()
                            }),
                        },
                    ])
                }

                async fn call_tool(&self, name: &str, arguments: Value) -> Result<McpCallResult> {
                    self.tc.lock().await.push((name.to_string(), arguments));
                    let payload = if name == "command_list" {
                        let cmds: Vec<String> = (0..30).map(|i| format!("cell.op_{i:02}")).collect();
                        json!({ "commands": cmds })
                    } else {
                        let funcs: Vec<String> = (0..20).map(|i| format!("math.fn_{i:02}")).collect();
                        json!({ "functions": funcs })
                    };
                    Ok(McpCallResult {
                        text: payload.to_string(),
                        structured: None,
                        is_error: false,
                        images: Vec::new(),
                    })
                }

                async fn is_alive(&self) -> bool {
                    true
                }

                async fn shutdown(&self) -> Result<()> {
                    Ok(())
                }
            }
            Arc::new(GridMockTransport { tc })
        })
        .await;

        let caps = pool
            .warm_server_capabilities("grid", Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(caps.commands.len(), 50);
        assert_eq!(tool_calls.lock().await.len(), 2);

        let digest = pool.cached_capability_digest(&["grid".to_string()], 900);
        assert!(digest.chars().count() <= MAX_DIGEST_CHARS_PER_SERVER);
        assert!(digest.contains("commands(50) groups:"));
        assert!(digest.contains("cell(30)"));
        assert!(digest.contains("math(20)"));
        assert!(!digest.contains("cell.op_00"));
        assert!(!digest.contains("math.fn_00"));
    }

    struct SlowCallMockTransport {
        pid: Option<u32>,
        alive: AtomicBool,
        call_delay: Duration,
        call_started: Arc<Notify>,
        call_finished: Arc<AtomicBool>,
        shutdown_calls: Arc<AtomicU64>,
        shutdown_saw_call_finished: Arc<AtomicBool>,
    }

    #[async_trait]
    impl McpTransport for SlowCallMockTransport {
        async fn list_tools(&self) -> Result<Vec<McpToolInfo>> {
            Ok(vec![McpToolInfo {
                name: "edit_doc".to_string(),
                description: "Edit document".to_string(),
                input_schema: json!({"type": "object"}),
                annotations: None,
            }])
        }

        async fn call_tool(&self, name: &str, _arguments: Value) -> Result<McpCallResult> {
            self.call_started.notify_waiters();
            if !self.call_delay.is_zero() {
                tokio::time::sleep(self.call_delay).await;
            }
            self.call_finished.store(true, Ordering::SeqCst);
            Ok(McpCallResult {
                text: format!("ok:{name}"),
                structured: None,
                is_error: false,
                images: Vec::new(),
            })
        }

        async fn is_alive(&self) -> bool {
            self.alive.load(Ordering::SeqCst)
        }

        async fn process_id(&self) -> Option<u32> {
            self.pid
        }

        async fn shutdown(&self) -> Result<()> {
            self.shutdown_saw_call_finished
                .store(self.call_finished.load(Ordering::SeqCst), Ordering::SeqCst);
            self.alive.store(false, Ordering::SeqCst);
            self.shutdown_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[tokio::test]
    async fn shutdown_server_respects_pins_and_drains_in_flight_calls() {
        let mut configs = BTreeMap::new();
        configs.insert("word".to_string(), McpServerConfig::stdio("w", vec![]));

        let sup = Arc::new(DynamicMcpManager::new(configs, Duration::from_secs(5), 64));
        let call_started = Arc::new(Notify::new());
        let call_finished = Arc::new(AtomicBool::new(false));
        let shutdown_calls = Arc::new(AtomicU64::new(0));
        let shutdown_saw_call_finished = Arc::new(AtomicBool::new(false));

        sup.register_mock_transport_factory("word", {
            let call_started = Arc::clone(&call_started);
            let call_finished = Arc::clone(&call_finished);
            let shutdown_calls = Arc::clone(&shutdown_calls);
            let shutdown_saw_call_finished = Arc::clone(&shutdown_saw_call_finished);
            move || {
                Arc::new(SlowCallMockTransport {
                    pid: Some(7777),
                    alive: AtomicBool::new(true),
                    call_delay: Duration::from_millis(80),
                    call_started: Arc::clone(&call_started),
                    call_finished: Arc::clone(&call_finished),
                    shutdown_calls: Arc::clone(&shutdown_calls),
                    shutdown_saw_call_finished: Arc::clone(&shutdown_saw_call_finished),
                })
            }
        })
        .await;

        // Not running yet -> returns Ok(false) and does NOT lazy-spawn.
        assert!(!sup.shutdown_server("word").await.unwrap());
        assert!(!sup.is_server_running("word").await);
        assert_eq!(sup.server_epoch("word"), 0);

        // Start a slow in-flight call on `word`.
        let sup_call = Arc::clone(&sup);
        let started_fut = call_started.notified();
        tokio::pin!(started_fut);
        started_fut.as_mut().enable();
        let call_handle = tokio::spawn(async move {
            sup_call
                .call_tool("word__edit_doc", json!({}))
                .await
                .unwrap()
        });
        started_fut.await;

        // While pinned, shutdown_server defers and returns Ok(false).
        let pin = sup.pin_guard("word");
        assert!(!sup.shutdown_server("word").await.unwrap());
        assert_eq!(shutdown_calls.load(Ordering::SeqCst), 0);
        drop(pin);

        // Unpinned: shutdown_server waits for the in-flight call to finish before shutting down.
        let shut = sup.shutdown_server("word").await.unwrap();
        assert!(shut);
        assert_eq!(shutdown_calls.load(Ordering::SeqCst), 1);
        assert!(
            shutdown_saw_call_finished.load(Ordering::SeqCst),
            "shutdown_server must drain in-flight call before killing transport"
        );
        assert!(!sup.is_server_running("word").await);
        let res = call_handle.await.unwrap();
        assert_eq!(res.text, "ok:edit_doc");
    }

    #[tokio::test]
    async fn lifecycle_diagnostics_and_configured_idle_reaper() {
        let mut configs = BTreeMap::new();
        configs.insert("alpha".to_string(), McpServerConfig::stdio("a", vec![]));
        configs.insert("beta".to_string(), McpServerConfig::stdio("b", vec![]));

        let sup = Arc::new(
            McpSupervisor::new(configs, Duration::from_secs(5), 64)
                .with_idle_ttl(Duration::from_millis(40)),
        );
        assert_eq!(sup.idle_ttl(), Duration::from_millis(40));

        let alpha_shutdowns = Arc::new(AtomicU64::new(0));
        sup.register_mock_transport_factory("alpha", {
            let alpha_shutdowns = Arc::clone(&alpha_shutdowns);
            move || {
                Arc::new(SlowCallMockTransport {
                    pid: Some(12345),
                    alive: AtomicBool::new(true),
                    call_delay: Duration::ZERO,
                    call_started: Arc::new(Notify::new()),
                    call_finished: Arc::new(AtomicBool::new(false)),
                    shutdown_calls: Arc::clone(&alpha_shutdowns),
                    shutdown_saw_call_finished: Arc::new(AtomicBool::new(false)),
                })
            }
        })
        .await;

        // Strict lazy-spawn: diagnostics never spawn servers.
        let pre = sup.server_lifecycle_status("alpha").await.unwrap();
        assert!(!pre.running);
        assert_eq!(pre.pid, None);
        assert_eq!(pre.pinned_count, 0);
        assert_eq!(pre.epoch, 0);
        assert!(sup.active_server_diagnostics().await.is_empty());
        assert_eq!(sup.lifecycle_statuses().await.len(), 2);

        // Spawn alpha via call_tool and pin it twice.
        sup.call_tool("alpha__edit_doc", json!({})).await.unwrap();
        let g1 = sup.pin_guard("alpha");
        let g2 = sup.pin_guard("alpha");

        let active = sup.active_server_diagnostics().await;
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].server_id, "alpha");
        assert!(active[0].running);
        assert_eq!(active[0].pid, Some(12345));
        assert!(active[0].last_used_at.is_some());
        assert_eq!(active[0].pinned_count, 2);
        assert_eq!(active[0].epoch, 1);

        // Configured idle reaper respects pins, then reaps once unpinned & idle > idle_ttl.
        let reaper = sup.start_configured_idle_reaper(Duration::from_millis(15));
        tokio::time::sleep(Duration::from_millis(70)).await;
        assert!(sup.is_server_running("alpha").await);

        drop(g1);
        drop(g2);
        tokio::time::sleep(Duration::from_millis(110)).await;
        assert!(!sup.is_server_running("alpha").await);
        assert_eq!(alpha_shutdowns.load(Ordering::SeqCst), 1);
        assert!(sup.active_server_diagnostics().await.is_empty());

        reaper.stop().await;
    }

    #[tokio::test]
    async fn file_lock_handoff_sequential_mcp_to_cli_shuts_down_conflicting_server() {
        let tmp = tempfile::TempDir::new().unwrap();
        let doc_path = tmp.path().join("Report.docx");
        std::fs::write(&doc_path, b"v1").unwrap();

        let mut configs = BTreeMap::new();
        configs.insert("word".to_string(), McpServerConfig::stdio("w", vec![]));

        let sup = Arc::new(McpSupervisor::new(configs, Duration::from_secs(5), 64));
        let shutdowns = Arc::new(AtomicU64::new(0));
        sup.register_mock_transport_factory("word", {
            let shutdowns = Arc::clone(&shutdowns);
            move || {
                Arc::new(SlowCallMockTransport {
                    pid: Some(9001),
                    alive: AtomicBool::new(true),
                    call_delay: Duration::ZERO,
                    call_started: Arc::new(Notify::new()),
                    call_finished: Arc::new(AtomicBool::new(false)),
                    shutdown_calls: Arc::clone(&shutdowns),
                    shutdown_saw_call_finished: Arc::new(AtomicBool::new(false)),
                })
            }
        })
        .await;

        let handoff = FileLockHandoff::new();

        // 1. MCP acquires file, spawns server, and pins it (simulating stateful session).
        let mcp_guard = handoff.acquire_for_mcp(&doc_path, "word").await.unwrap();
        assert!(!mcp_guard.handoff_triggered());
        assert_eq!(
            mcp_guard.owner(),
            &FileExecutionOwner::Mcp("word".to_string())
        );
        sup.call_tool("word__edit_doc", json!({})).await.unwrap();
        let _pin = sup.pin_guard("word");
        assert!(sup.is_server_running("word").await);
        drop(mcp_guard);

        // 2. CLI requests the same file (even via mixed-case path on Windows) ->
        //    handoff must gracefully shut down `word` even though it is pinned.
        #[cfg(windows)]
        let cli_path = tmp.path().join("report.DOCX");
        #[cfg(not(windows))]
        let cli_path = doc_path.clone();

        let cli_guard = handoff
            .acquire_for_cli(&cli_path, "word-cli", &sup)
            .await
            .unwrap();
        assert!(cli_guard.handoff_triggered());
        assert_eq!(cli_guard.shutdown_mcp_server(), Some("word"));
        assert_eq!(
            cli_guard.owner(),
            &FileExecutionOwner::Cli("word-cli".to_string())
        );
        assert!(!sup.is_server_running("word").await);
        assert_eq!(shutdowns.load(Ordering::SeqCst), 1);

        let rec = handoff.ownership(&doc_path).unwrap();
        assert_eq!(
            rec.current_owner,
            Some(FileExecutionOwner::Cli("word-cli".to_string()))
        );
        assert_eq!(rec.handoff_count, 1);
        assert!(!handoff.forget_path(&doc_path));
        drop(cli_guard);

        // 3. MCP re-acquires file after CLI finishes.
        let mcp_guard2 = handoff.acquire_for_mcp(&doc_path, "word").await.unwrap();
        assert!(mcp_guard2.handoff_triggered());
        assert_eq!(mcp_guard2.shutdown_mcp_server(), None);
        drop(mcp_guard2);

        let rec2 = handoff.ownership(&doc_path).unwrap();
        assert_eq!(rec2.current_owner, None);
        assert_eq!(
            rec2.last_owner,
            Some(FileExecutionOwner::Mcp("word".to_string()))
        );
        assert_eq!(rec2.handoff_count, 2);
        assert!(handoff.forget_path(&doc_path));
        assert!(handoff.ownership(&doc_path).is_none());
    }

    #[tokio::test]
    async fn file_lock_handoff_serializes_concurrent_cli_and_mcp_on_same_path() {
        let tmp = tempfile::TempDir::new().unwrap();
        // Also tests non-existent target file canonicalization!
        let target_file = tmp.path().join("subdir").join("output.xlsx");
        let other_file = tmp.path().join("other.xlsx");

        let mut configs = BTreeMap::new();
        configs.insert("grid".to_string(), McpServerConfig::stdio("g", vec![]));
        let sup = Arc::new(McpSupervisor::new(configs, Duration::from_secs(5), 64));
        sup.register_mock_transport_factory("grid", || {
            Arc::new(SlowCallMockTransport {
                pid: Some(5555),
                alive: AtomicBool::new(true),
                call_delay: Duration::ZERO,
                call_started: Arc::new(Notify::new()),
                call_finished: Arc::new(AtomicBool::new(false)),
                shutdown_calls: Arc::new(AtomicU64::new(0)),
                shutdown_saw_call_finished: Arc::new(AtomicBool::new(false)),
            })
        })
        .await;

        let handoff = Arc::new(FileLockHandoff::new());
        let active_in_cs = Arc::new(AtomicU64::new(0));
        let max_concurrent_in_cs = Arc::new(AtomicU64::new(0));
        let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));

        // Acquire MCP guard on target_file first, then launch a CLI task waiting on the same path,
        // plus an unrelated task on `other_file` that must NOT block.
        let mcp_guard = handoff.acquire_for_mcp(&target_file, "grid").await.unwrap();
        sup.call_tool("grid__edit_doc", json!({})).await.unwrap();
        active_in_cs.fetch_add(1, Ordering::SeqCst);
        events.lock().await.push("mcp_enter");

        // Unrelated file acquires immediately without blocking on target_file.
        let other_guard = tokio::time::timeout(
            Duration::from_millis(100),
            handoff.acquire_for_cli(&other_file, "grid-cli", &sup),
        )
        .await
        .expect("different file path should not block")
        .unwrap();
        drop(other_guard);

        let cli_handoff = Arc::clone(&handoff);
        let cli_sup = Arc::clone(&sup);
        let cli_path = target_file.clone();
        let cli_active = Arc::clone(&active_in_cs);
        let cli_max = Arc::clone(&max_concurrent_in_cs);
        let cli_events = Arc::clone(&events);
        let cli_task = tokio::spawn(async move {
            let guard = cli_handoff
                .acquire_for_cli(&cli_path, "grid-cli", &cli_sup)
                .await
                .unwrap();
            let cur = cli_active.fetch_add(1, Ordering::SeqCst) + 1;
            cli_max.fetch_max(cur, Ordering::SeqCst);
            cli_events.lock().await.push("cli_enter");
            assert!(!cli_sup.is_server_running("grid").await);
            assert_eq!(guard.shutdown_mcp_server(), Some("grid"));
            tokio::time::sleep(Duration::from_millis(20)).await;
            cli_events.lock().await.push("cli_exit");
            cli_active.fetch_sub(1, Ordering::SeqCst);
            drop(guard);
        });

        // Give CLI task time to block on the per-path mutex while MCP holds the guard.
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(events.lock().await.as_slice(), &["mcp_enter"]);

        events.lock().await.push("mcp_exit");
        active_in_cs.fetch_sub(1, Ordering::SeqCst);
        drop(mcp_guard);

        cli_task.await.unwrap();

        assert_eq!(max_concurrent_in_cs.load(Ordering::SeqCst), 1);
        assert_eq!(
            events.lock().await.as_slice(),
            &["mcp_enter", "mcp_exit", "cli_enter", "cli_exit"]
        );
    }

    #[test]
    fn bfu23_isolated_cwd_enforced_for_zalo_and_mail_only() {
        let zalo_cfg = McpServerConfig::stdio("zalo-cli.exe", vec!["mcp".to_string()]);
        let ctdoz_cfg = McpServerConfig::stdio(
            r"C:\Apps\zalo\ctdozlite-0.2.0-portable-windows-x86_64.exe",
            vec!["mcp".to_string()],
        );
        let mail_cfg = McpServerConfig::stdio("mailcraft.exe", vec!["mcp".to_string()]);
        let word_cfg = McpServerConfig::stdio("wordcraft.exe", vec!["mcp".to_string()]);

        assert!(requires_isolated_cwd("zalo", &word_cfg));
        assert!(requires_isolated_cwd("Zalo", &zalo_cfg));
        assert!(requires_isolated_cwd("mail", &word_cfg));
        assert!(requires_isolated_cwd("custom", &ctdoz_cfg));
        assert!(requires_isolated_cwd("custom", &mail_cfg));
        assert!(!requires_isolated_cwd("word", &word_cfg));

        let zalo_cwd = resolve_spawn_cwd("zalo", &zalo_cfg).expect("zalo must get isolated cwd");
        assert!(zalo_cwd.starts_with(std::env::temp_dir()));
        assert!(zalo_cwd.ends_with("zalo"));

        let mail_cwd = resolve_spawn_cwd("mail", &mail_cfg).expect("mail must get isolated cwd");
        assert!(mail_cwd.starts_with(std::env::temp_dir()));
        assert!(mail_cwd.ends_with("mail"));
        assert_ne!(zalo_cwd, mail_cwd);

        assert!(resolve_spawn_cwd("word", &word_cfg).is_none());
    }

    #[test]
    fn bfu23_effect_init_timeout_floor_and_help_probe_policy() {
        assert_eq!(
            effective_init_timeout("effect", Duration::from_secs(5)),
            Duration::from_secs(15)
        );
        assert_eq!(
            effective_init_timeout("Effect", Duration::from_secs(10)),
            Duration::from_secs(15)
        );
        assert_eq!(
            effective_init_timeout("effectcraft", Duration::from_secs(2)),
            Duration::from_secs(15)
        );
        // Requests above the 15s floor are preserved.
        assert_eq!(
            effective_init_timeout("effect", Duration::from_secs(30)),
            Duration::from_secs(30)
        );
        // Other servers keep their requested timeout unchanged.
        assert_eq!(
            effective_init_timeout("word", Duration::from_secs(5)),
            Duration::from_secs(5)
        );

        assert!(!allows_help_probe("note"));
        assert!(!allows_help_probe("Note"));
        assert!(!allows_help_probe("zalo"));
        assert!(!allows_help_probe("ZALO"));
        assert!(allows_help_probe("word"));
        assert!(allows_help_probe("effect"));
    }

    #[tokio::test]
    async fn attach_first_connects_http_before_stdio_and_falls_back() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        // 1. Live HTTP endpoint: attaches over HTTP with CTDOZLITE_API_TOKEN Bearer header
        //    and never spawns the non-existent stdio `command`.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_auth = Arc::new(Mutex::new(None::<String>));
        let seen_auth_srv = Arc::clone(&seen_auth);
        let server_task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            for line in req.lines() {
                if let Some((k, v)) = line.split_once(':')
                    && k.trim().eq_ignore_ascii_case("authorization")
                {
                    *seen_auth_srv.lock().await = Some(v.trim().to_string());
                }
            }
            let body = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"ctdozlite-mcp","version":"0.2.1"}}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            // Drain optional initialized notification
            if let Ok(Ok((mut s2, _))) =
                tokio::time::timeout(Duration::from_millis(300), listener.accept()).await
            {
                let mut b2 = vec![0u8; 2048];
                let _ = s2.read(&mut b2).await;
                let _ = s2
                    .write_all(
                        b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await;
            }
        });

        let mut cfg = McpServerConfig::stdio(
            "nonexistent-ctdozlite-should-not-spawn.exe",
            vec!["--mcp".to_string()],
        );
        cfg.url = Some(format!("http://{addr}/api/v1/mcp"));
        cfg.env
            .insert("CTDOZLITE_API_TOKEN".to_string(), "tok-secret-123".to_string());

        let mut servers = BTreeMap::new();
        servers.insert("zalo".to_string(), cfg);
        let sup = McpSupervisor::new(servers, Duration::from_secs(3), 16);
        let client = sup
            .connect_transport("zalo", sup.configs.get("zalo").unwrap())
            .await;
        assert!(
            client.is_ok(),
            "attach-first must succeed over HTTP: {}",
            client.err().map(|e| e.to_string()).unwrap_or_default()
        );
        let _ = client.unwrap().shutdown().await;
        let _ = server_task.await;
        assert_eq!(
            seen_auth.lock().await.as_deref(),
            Some("Bearer tok-secret-123")
        );

        // 2. Unreachable HTTP endpoint: falls back to stdio spawn (fails with Spawn, not Http).
        let dead_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_addr = dead_listener.local_addr().unwrap();
        drop(dead_listener);

        let mut fallback_cfg = McpServerConfig::stdio(
            "nonexistent-ctdozlite-fallback-bin.exe",
            vec!["--mcp".to_string()],
        );
        fallback_cfg.url = Some(format!("http://{dead_addr}/api/v1/mcp"));
        let err = sup
            .connect_transport("zalo", &fallback_cfg)
            .await
            .err()
            .expect("should fail when both HTTP and dummy stdio binary are unavailable");
        assert!(
            matches!(err, McpError::Spawn { .. }),
            "expected fallback to stdio Spawn error, got: {err:?}"
        );
    }

    #[tokio::test]
    async fn discover_server_tools_reuses_healthy_zalo_client() {
        let spawns = Arc::new(AtomicU64::new(0));
        let spawns_clone = Arc::clone(&spawns);
        let mut servers = BTreeMap::new();
        servers.insert(
            "zalo".to_string(),
            McpServerConfig::stdio("ctdozlite.exe", vec!["--mcp".to_string()]),
        );
        let sup = McpSupervisor::new(servers, Duration::from_secs(3), 16);
        sup.register_mock_transport_factory("zalo", move || {
            spawns_clone.fetch_add(1, Ordering::SeqCst);
            Arc::new(MockTransport {
                tools: vec![McpToolInfo {
                    name: "zalo_status".to_string(),
                    description: "status".to_string(),
                    input_schema: json!({"type": "object"}),
                    annotations: None,
                }],
                instructions: None,
                command_response: Ok(McpCallResult::default()),
                alive: AtomicBool::new(true),
                list_calls: Arc::new(AtomicU64::new(0)),
                tool_calls: Arc::new(Mutex::new(Vec::new())),
                shutdown_calls: Arc::new(AtomicU64::new(0)),
            })
        })
        .await;

        let t1 = sup.discover_server_tools("zalo").await.unwrap();
        let t2 = sup.discover_server_tools("zalo").await.unwrap();
        assert_eq!(t1.len(), 1);
        assert_eq!(t2.len(), 1);
        assert_eq!(
            spawns.load(Ordering::SeqCst),
            1,
            "healthy zalo transport must not be dropped and respawned on rediscovery"
        );
    }
}
