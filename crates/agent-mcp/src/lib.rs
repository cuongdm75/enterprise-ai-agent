pub mod auth;
pub mod http;

use std::collections::{BTreeMap, HashMap};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use agent_types::{McpServerConfig, McpTransportKind, ToolSpec};
use async_trait::async_trait;
use auth::{NoopSecretResolver, SecretResolver};
use http::HttpMcpClient;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, oneshot};

pub const DEFAULT_MAX_ACTIVE_TOOLS: usize = 128;
pub const MAX_MCP_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_CRASH_RESTARTS: usize = 2;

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

#[derive(Debug, Clone, Serialize, Deserialize)]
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
    async fn is_alive(&self) -> bool;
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
    stdin: Arc<Mutex<ChildStdin>>,
    pending: PendingMap,
    next_id: AtomicU64,
    alive: Arc<AtomicBool>,
    child: Arc<Mutex<Child>>,
    instructions: Option<String>,
    stderr_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    reader_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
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
        let mut cmd = Command::new(&cfg.command);
        cmd.args(&cfg.args)
            .envs(&cfg.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd.spawn().map_err(|source| McpError::Spawn {
            server: server_name.to_string(),
            source,
        })?;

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
                        let msg = err
                            .get("message")
                            .and_then(|m| m.as_str())
                            .unwrap_or("unknown json-rpc error")
                            .to_string();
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
            stdin: Arc::new(Mutex::new(stdin)),
            pending,
            next_id: AtomicU64::new(1),
            alive,
            child: Arc::new(Mutex::new(child)),
            instructions: None,
            stderr_task: Mutex::new(Some(stderr_handle)),
            reader_task: Mutex::new(Some(reader_handle)),
        };

        match tokio::time::timeout(init_timeout, client.initialize()).await {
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
                Err(McpError::Timeout(init_timeout))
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
        tracing::debug!(server = %self.server_name, "mcp server shut down");
        Ok(())
    }
}

struct ManagedClient {
    transport: Arc<dyn McpTransport>,
    last_used: Instant,
    tools_cache: Option<Vec<McpToolInfo>>,
}

pub struct McpSupervisor {
    configs: BTreeMap<String, McpServerConfig>,
    clients: Mutex<HashMap<String, ManagedClient>>,
    spawn_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    call_timeout: Duration,
    max_active_tools: usize,
    secret_resolver: Arc<dyn SecretResolver>,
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
            call_timeout,
            max_active_tools: max_active_tools.min(DEFAULT_MAX_ACTIVE_TOOLS),
            secret_resolver,
        }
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

    pub fn business_server_names(&self) -> Vec<String> {
        self.configs
            .iter()
            .filter(|(_, c)| c.is_business)
            .map(|(k, _)| k.clone())
            .collect()
    }

    async fn get_or_spawn(&self, server: &str) -> Result<Arc<dyn McpTransport>> {
        // Fast path: check existing live client first
        {
            let mut guard = self.clients.lock().await;
            if let Some(existing) = guard.get_mut(server)
                && existing.transport.is_alive().await
            {
                existing.last_used = Instant::now();
                return Ok(Arc::clone(&existing.transport));
            }
        }

        // Serialize concurrent spawns for the same server so we never leak duplicate child processes.
        let spawn_lock = self.server_spawn_lock(server).await;
        let _spawn_guard = spawn_lock.lock().await;

        let dead_client = {
            let mut guard = self.clients.lock().await;
            if let Some(existing) = guard.get_mut(server) {
                if existing.transport.is_alive().await {
                    existing.last_used = Instant::now();
                    return Ok(Arc::clone(&existing.transport));
                }
                guard.remove(server)
            } else {
                None
            }
        };
        if let Some(dead) = dead_client {
            let _ = dead.transport.shutdown().await;
        }

        let cfg = self
            .configs
            .get(server)
            .ok_or_else(|| McpError::UnknownServer(server.to_string()))?
            .clone();

        if !cfg.enabled {
            return Err(McpError::ServerDisabled(server.to_string()));
        }

        let spawned: Arc<dyn McpTransport> = match cfg.transport {
            McpTransportKind::Stdio => {
                let timeout = cfg
                    .call_timeout_secs
                    .map(Duration::from_secs)
                    .unwrap_or(self.call_timeout);
                Arc::new(StdioMcpClient::spawn_with_timeout(server, &cfg, timeout).await?)
            }
            McpTransportKind::StreamableHttp | McpTransportKind::Sse => Arc::new(
                HttpMcpClient::connect(
                    server,
                    &cfg,
                    Arc::clone(&self.secret_resolver),
                    self.call_timeout,
                )
                .await?,
            ),
        };

        let mut guard = self.clients.lock().await;
        guard.insert(
            server.to_string(),
            ManagedClient {
                transport: Arc::clone(&spawned),
                last_used: Instant::now(),
                tools_cache: None,
            },
        );
        Ok(spawned)
    }

    async fn list_tools_cached(&self, server: &str) -> Result<Vec<McpToolInfo>> {
        let client = self.get_or_spawn(server).await?;
        {
            let mut guard = self.clients.lock().await;
            if let Some(entry) = guard.get_mut(server)
                && let Some(cached) = &entry.tools_cache
            {
                entry.last_used = Instant::now();
                return Ok(cached.clone());
            }
        }
        let tools = tokio::time::timeout(self.call_timeout, client.list_tools())
            .await
            .map_err(|_| McpError::Timeout(self.call_timeout))??;
        if let Some(entry) = self.clients.lock().await.get_mut(server) {
            entry.tools_cache = Some(tools.clone());
            entry.last_used = Instant::now();
        }
        Ok(tools)
    }

    pub async fn discover_server_tools(&self, server: &str) -> Result<Vec<McpToolInfo>> {
        self.drop_client(server).await;
        self.list_tools_cached(server).await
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
        let mut out = BTreeMap::new();
        for server in servers {
            let cached = {
                let guard = self.clients.lock().await;
                guard.get(server).and_then(|c| c.tools_cache.clone())
            };
            let tools = match cached {
                Some(t) => t,
                None => match self.list_tools_cached(server).await {
                    Ok(t) => t,
                    Err(e) => {
                        tracing::debug!(server = %server, "failed fetching tool annotations: {e}");
                        continue;
                    }
                },
            };
            for t in tools {
                if let Some(ann) = t.annotations {
                    out.insert(format!("{server}__{}", t.name), ann);
                }
            }
        }
        out
    }

    pub async fn server_instructions(&self, servers: &[String]) -> Vec<(String, String)> {
        let transports: Vec<(String, Arc<dyn McpTransport>)> = {
            let guard = self.clients.lock().await;
            servers
                .iter()
                .filter_map(|s| guard.get(s).map(|c| (s.clone(), Arc::clone(&c.transport))))
                .collect()
        };
        let mut out = Vec::new();
        for (name, tr) in transports {
            if let Some(instr) = tr.server_instructions().await {
                out.push((name, instr));
            }
        }
        out
    }

    pub async fn list_all_tools(&self, servers: &[String]) -> Result<Vec<ToolSpec>> {
        let mut specs = Vec::new();
        for server in servers {
            let tools = self.list_tools_cached(server).await?;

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
        let mut specs = Vec::new();
        let mut unavailable = Vec::new();
        for server in servers {
            match self.list_tools_cached(server).await {
                Ok(tools) => {
                    for t in tools {
                        specs.push(ToolSpec {
                            name: format!("{server}__{}", t.name),
                            description: t.description,
                            input_schema: t.input_schema,
                        });
                    }
                }
                Err(e) => unavailable.push((server.clone(), e.to_string())),
            }
        }
        (specs, unavailable)
    }

    pub async fn list_active_tools(&self, servers: &[String]) -> Result<Vec<ToolSpec>> {
        let mut queues: Vec<std::collections::VecDeque<ToolSpec>> =
            Vec::with_capacity(servers.len());
        let mut total = 0usize;
        for server in servers {
            let tools = self.list_tools_cached(server).await?;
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
        let ann = {
            let guard = self.clients.lock().await;
            guard
                .get(server)
                .and_then(|c| c.tools_cache.as_ref())
                .and_then(|list| list.iter().find(|t| t.name == raw_tool))
                .and_then(|t| t.annotations.clone())
        };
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
    }

    pub async fn call_tool(&self, namespaced: &str, arguments: Value) -> Result<McpCallResult> {
        let (server, raw_tool) = namespaced
            .split_once("__")
            .ok_or_else(|| McpError::InvalidToolName(namespaced.to_string()))?;

        let timeout = self
            .configs
            .get(server)
            .and_then(|c| c.call_timeout_secs)
            .map(Duration::from_secs)
            .unwrap_or(self.call_timeout);

        let mut last_err: Option<McpError> = None;
        for attempt in 0..=MAX_CRASH_RESTARTS {
            let client = match self.get_or_spawn(server).await {
                Ok(c) => c,
                Err(e) => {
                    last_err = Some(e);
                    continue;
                }
            };

            let safe_retry = self.tool_is_safe_to_retry(server, raw_tool).await;
            let res =
                tokio::time::timeout(timeout, client.call_tool(raw_tool, arguments.clone())).await;

            match res {
                Ok(Ok(call_res)) => {
                    if let Some(entry) = self.clients.lock().await.get_mut(server) {
                        entry.last_used = Instant::now();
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
                    tracing::warn!(
                        server = %server,
                        tool = %raw_tool,
                        attempt,
                        safe_retry,
                        "MCP server transport closed during tool call"
                    );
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

    pub async fn shutdown_idle(&self, max_idle: Duration) -> usize {
        let now = Instant::now();
        let mut to_remove = Vec::new();
        {
            let guard = self.clients.lock().await;
            for (name, c) in guard.iter() {
                if now.duration_since(c.last_used) >= max_idle {
                    to_remove.push(name.clone());
                }
            }
        }
        let count = to_remove.len();
        for name in to_remove {
            self.drop_client(&name).await;
        }
        count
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

    pub async fn shutdown_all(&self) {
        let names: Vec<String> = self.clients.lock().await.keys().cloned().collect();
        for name in names {
            self.drop_client(&name).await;
        }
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
}
