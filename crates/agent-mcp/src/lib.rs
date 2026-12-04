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
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, oneshot};

pub const DEFAULT_MAX_ACTIVE_TOOLS: usize = 40;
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
    #[error("MCP request timed out after {0:?}")]
    Timeout(Duration),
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpToolInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, rename = "inputSchema")]
    pub input_schema: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpCallResult {
    pub text: String,
    pub structured: Option<Value>,
    pub is_error: bool,
}

#[async_trait]
pub trait McpTransport: Send + Sync {
    async fn list_tools(&self) -> Result<Vec<McpToolInfo>>;
    async fn call_tool(&self, name: &str, arguments: Value) -> Result<McpCallResult>;
    async fn is_alive(&self) -> bool;
    async fn shutdown(&self) -> Result<()>;
}

type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>;

pub struct StdioMcpClient {
    server_name: String,
    stdin: Arc<Mutex<ChildStdin>>,
    pending: PendingMap,
    next_id: AtomicU64,
    alive: Arc<AtomicBool>,
    child: Arc<Mutex<Child>>,
}

impl StdioMcpClient {
    pub async fn spawn(server_name: &str, cfg: &McpServerConfig) -> Result<Self> {
        let mut cmd = Command::new(&cfg.command);
        cmd.args(&cfg.args)
            .envs(&cfg.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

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
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                tracing::debug!(server = %err_server, "mcp stderr: {}", line);
            }
        });

        // Read newline-delimited JSON-RPC responses from stdout.
        let out_pending = Arc::clone(&pending);
        let out_alive = Arc::clone(&alive);
        let out_server = server_name.to_string();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = reader.next_line().await {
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

        let client = Self {
            server_name: server_name.to_string(),
            stdin: Arc::new(Mutex::new(stdin)),
            pending,
            next_id: AtomicU64::new(1),
            alive,
            child: Arc::new(Mutex::new(child)),
        };

        client.initialize().await?;
        Ok(client)
    }

    async fn initialize(&self) -> Result<()> {
        let _ = self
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

        self.notify("notifications/initialized", json!({})).await?;
        Ok(())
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
                self.pending.lock().await.remove(&id);
                self.alive.store(false, Ordering::SeqCst);
                return Err(McpError::TransportClosed);
            }
        }

        rx.await.map_err(|_| McpError::TransportClosed)?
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

        let is_error = res
            .get("isError")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let structured = res.get("structuredContent").cloned();

        let mut text_parts = Vec::new();
        if let Some(arr) = res.get("content").and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                    text_parts.push(t.to_string());
                }
            }
        }
        let text = if text_parts.is_empty() {
            structured
                .as_ref()
                .map(|s| serde_json::to_string(s).unwrap_or_default())
                .unwrap_or_default()
        } else {
            text_parts.join("\n")
        };

        Ok(McpCallResult {
            text,
            structured,
            is_error,
        })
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
}

pub struct McpSupervisor {
    configs: BTreeMap<String, McpServerConfig>,
    clients: Mutex<HashMap<String, ManagedClient>>,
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
            call_timeout,
            max_active_tools: max_active_tools.min(DEFAULT_MAX_ACTIVE_TOOLS),
            secret_resolver,
        }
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
        {
            let mut guard = self.clients.lock().await;
            if let Some(existing) = guard.get_mut(server) {
                if existing.transport.is_alive().await {
                    existing.last_used = Instant::now();
                    return Ok(Arc::clone(&existing.transport));
                }
                guard.remove(server);
            }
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
            McpTransportKind::Stdio => Arc::new(StdioMcpClient::spawn(server, &cfg).await?),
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
            },
        );
        Ok(spawned)
    }

    pub async fn discover_server_tools(&self, server: &str) -> Result<Vec<McpToolInfo>> {
        self.drop_client(server).await;
        let client = self.get_or_spawn(server).await?;
        let tools = tokio::time::timeout(self.call_timeout, client.list_tools())
            .await
            .map_err(|_| McpError::Timeout(self.call_timeout))??;
        Ok(tools)
    }

    async fn drop_client(&self, server: &str) {
        let removed = self.clients.lock().await.remove(server);
        if let Some(c) = removed {
            let _ = c.transport.shutdown().await;
        }
    }

    pub async fn list_all_tools(&self, servers: &[String]) -> Result<Vec<ToolSpec>> {
        let mut specs = Vec::new();
        for server in servers {
            let client = self.get_or_spawn(server).await?;
            let tools = tokio::time::timeout(self.call_timeout, client.list_tools())
                .await
                .map_err(|_| McpError::Timeout(self.call_timeout))??;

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

    pub async fn list_active_tools(&self, servers: &[String]) -> Result<Vec<ToolSpec>> {
        let mut specs = Vec::new();
        for server in servers {
            let client = self.get_or_spawn(server).await?;
            let tools = tokio::time::timeout(self.call_timeout, client.list_tools())
                .await
                .map_err(|_| McpError::Timeout(self.call_timeout))??;

            for t in tools {
                if specs.len() >= self.max_active_tools {
                    tracing::warn!(
                        cap = self.max_active_tools,
                        "reached MAX_ACTIVE_TOOLS cap, truncating additional tools"
                    );
                    return Ok(specs);
                }
                specs.push(ToolSpec {
                    name: format!("{server}__{}", t.name),
                    description: t.description,
                    input_schema: t.input_schema,
                });
            }
        }
        Ok(specs)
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

            let res =
                tokio::time::timeout(timeout, client.call_tool(raw_tool, arguments.clone())).await;

            match res {
                Ok(Ok(call_res)) => {
                    if let Some(entry) = self.clients.lock().await.get_mut(server) {
                        entry.last_used = Instant::now();
                    }
                    return Ok(call_res);
                }
                Ok(Err(McpError::TransportClosed)) | Err(_) => {
                    let err = match res {
                        Err(_) => McpError::Timeout(timeout),
                        Ok(Err(e)) => e,
                        _ => McpError::TransportClosed,
                    };
                    tracing::warn!(
                        server = %server,
                        tool = %raw_tool,
                        attempt,
                        error = %err,
                        "MCP server failed/crashed; restarting"
                    );
                    self.drop_client(server).await;
                    last_err = Some(err);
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
