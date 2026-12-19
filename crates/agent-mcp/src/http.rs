use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use agent_types::{McpServerConfig, McpTransportKind};
use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::{Mutex, oneshot};

use crate::auth::{SecretResolver, apply_auth_headers};
use crate::{
    MAX_MCP_MESSAGE_BYTES, McpCallResult, McpError, McpToolInfo, McpTransport, Result,
    parse_call_tool_result,
};

type HttpPendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>;

struct HttpPendingGuard {
    id: u64,
    pending: HttpPendingMap,
    armed: bool,
}

impl HttpPendingGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for HttpPendingGuard {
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

fn shared_http_client() -> Result<&'static reqwest::Client> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client);
    }
    let built = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| McpError::Http(format!("failed to build HTTP client: {e}")))?;
    Ok(CLIENT.get_or_init(|| built))
}

fn shared_sse_client() -> Result<&'static reqwest::Client> {
    static SSE_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    if let Some(client) = SSE_CLIENT.get() {
        return Ok(client);
    }
    let built = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| McpError::Http(format!("failed to build SSE HTTP client: {e}")))?;
    Ok(SSE_CLIENT.get_or_init(|| built))
}

pub struct HttpMcpClient {
    server_name: String,
    cfg: McpServerConfig,
    post_url: Mutex<String>,
    session_id: Mutex<Option<String>>,
    client: reqwest::Client,
    timeout: Duration,
    secret_resolver: Arc<dyn SecretResolver>,
    next_id: AtomicU64,
    alive: Arc<AtomicBool>,
    sse_stream_open: Arc<AtomicBool>,
    instructions: Option<String>,
    pending: HttpPendingMap,
    sse_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl HttpMcpClient {
    pub async fn connect(
        server_name: &str,
        cfg: &McpServerConfig,
        secret_resolver: Arc<dyn SecretResolver>,
        timeout: Duration,
    ) -> Result<Self> {
        let base_url = cfg
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                McpError::Protocol(format!("MCP server `{server_name}` missing HTTP/SSE url"))
            })?
            .to_string();

        let client = shared_http_client()?.clone();

        let pending: HttpPendingMap = Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));
        let sse_stream_open = Arc::new(AtomicBool::new(false));
        let mut sse_handle: Option<tokio::task::JoinHandle<()>> = None;
        let post_url = if cfg.transport == McpTransportKind::Sse {
            let (resolved, handle) = start_sse_listener(
                server_name,
                &base_url,
                cfg,
                secret_resolver.as_ref(),
                Arc::clone(&pending),
                Arc::clone(&alive),
                Arc::clone(&sse_stream_open),
            )
            .await?;
            sse_handle = handle;
            resolved
        } else {
            base_url
        };

        let mut instance = Self {
            server_name: server_name.to_string(),
            cfg: cfg.clone(),
            post_url: Mutex::new(post_url),
            session_id: Mutex::new(None),
            client,
            timeout,
            secret_resolver,
            next_id: AtomicU64::new(1),
            alive,
            sse_stream_open,
            instructions: None,
            pending,
            sse_task: Mutex::new(sse_handle),
        };

        match instance.initialize().await {
            Ok(instr) => {
                instance.instructions = instr;
                Ok(instance)
            }
            Err(err) => {
                let _ = instance.shutdown().await;
                Err(err)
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
                        "version": "0.3.0"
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
        let url = self.post_url.lock().await.clone();
        let body = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });

        let mut builder = self
            .client
            .post(&url)
            .timeout(self.timeout)
            .header("Accept", "application/json, text/event-stream")
            .json(&body);

        if let Some(sid) = self.session_id.lock().await.clone() {
            builder = builder.header("Mcp-Session-Id", sid);
        }
        builder = apply_auth_headers(builder, &self.cfg, self.secret_resolver.as_ref());

        let resp = builder
            .send()
            .await
            .map_err(|e| McpError::Http(format!("HTTP MCP notify failed: {e}")))?;
        let status = resp.status();
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(McpError::Auth(format!(
                "MCP server `{}` rejected credentials ({status})",
                self.server_name
            )));
        }
        if !status.is_success() {
            let txt = resp.text().await.unwrap_or_default();
            return Err(McpError::Http(format!(
                "MCP notify failed ({status}): {txt}"
            )));
        }
        Ok(())
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err(McpError::TransportClosed);
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        let mut guard = HttpPendingGuard {
            id,
            pending: Arc::clone(&self.pending),
            armed: true,
        };

        let url = self.post_url.lock().await.clone();
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });

        let mut builder = self
            .client
            .post(&url)
            .timeout(self.timeout)
            .header("Accept", "application/json, text/event-stream")
            .json(&body);

        if let Some(sid) = self.session_id.lock().await.clone() {
            builder = builder.header("Mcp-Session-Id", sid);
        }
        builder = apply_auth_headers(builder, &self.cfg, self.secret_resolver.as_ref());

        let resp = builder
            .send()
            .await
            .map_err(|e| McpError::Http(format!("HTTP MCP request `{method}` failed: {e}")))?;

        let status = resp.status();
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(McpError::Auth(format!(
                "MCP server `{}` authentication failed ({status})",
                self.server_name
            )));
        }

        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            *self.session_id.lock().await = Some(sid.to_string());
        }

        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();

        let text = resp
            .text()
            .await
            .map_err(|e| McpError::Http(format!("failed reading HTTP MCP response: {e}")))?;

        if !status.is_success() {
            return Err(McpError::Http(format!(
                "MCP `{method}` HTTP {status}: {text}"
            )));
        }

        // Standard MCP HTTP+SSE servers return 202 Accepted (empty body) and deliver
        // the JSON-RPC response on the persistent GET SSE stream.
        if (status.as_u16() == 202 || text.trim().is_empty())
            && self.cfg.transport == McpTransportKind::Sse
        {
            if !self.sse_stream_open.load(Ordering::SeqCst) {
                self.alive.store(false, Ordering::SeqCst);
                return Err(McpError::TransportClosed);
            }
            let val = rx.await.map_err(|_| McpError::TransportClosed)??;
            guard.disarm();
            return Ok(val);
        }

        guard.disarm();
        self.pending.lock().await.remove(&id);

        let rpc_val = if content_type.contains("text/event-stream")
            || text.trim_start().starts_with("data:")
            || text.trim_start().starts_with("event:")
        {
            parse_sse_json_rpc(&text, id)?
        } else {
            serde_json::from_str::<Value>(&text)?
        };

        if let Some(err) = rpc_val.get("error") {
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
            return Err(McpError::Protocol(msg));
        }

        Ok(rpc_val.get("result").cloned().unwrap_or(Value::Null))
    }
}

async fn start_sse_listener(
    server_name: &str,
    base_url: &str,
    cfg: &McpServerConfig,
    resolver: &dyn SecretResolver,
    pending: HttpPendingMap,
    alive: Arc<AtomicBool>,
    sse_stream_open: Arc<AtomicBool>,
) -> Result<(String, Option<tokio::task::JoinHandle<()>>)> {
    // Reuse a shared client without an overall request timeout for the long-lived SSE stream.
    let sse_client = shared_sse_client()?;

    let mut builder = sse_client
        .get(base_url)
        .header("Accept", "text/event-stream");
    builder = apply_auth_headers(builder, cfg, resolver);
    let Ok(Ok(mut resp)) = tokio::time::timeout(Duration::from_secs(3), builder.send()).await
    else {
        return Ok((base_url.to_string(), None));
    };
    let status = resp.status();
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Err(McpError::Auth(format!(
            "MCP server `{server_name}` SSE authentication failed ({status})"
        )));
    }
    if !status.is_success() {
        return Ok((base_url.to_string(), None));
    }

    let mut buffer: Vec<u8> = Vec::new();
    let mut resolved_endpoint: Option<String> = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_millis(500), resp.chunk()).await
        else {
            break;
        };
        if buffer.len().saturating_add(chunk.len()) > MAX_MCP_MESSAGE_BYTES {
            return Err(McpError::PayloadTooLarge {
                server: server_name.to_string(),
                max_bytes: MAX_MCP_MESSAGE_BYTES,
            });
        }
        buffer.extend_from_slice(&chunk);
        // Only inspect complete newline-terminated lines so multi-byte UTF-8 is never split.
        if let Some(last_nl) = buffer.iter().rposition(|&b| b == b'\n') {
            let prefix = String::from_utf8_lossy(&buffer[..=last_nl]);
            if let Some(endpoint) = extract_sse_endpoint(&prefix, base_url) {
                resolved_endpoint = Some(endpoint);
                break;
            }
        }
    }

    let post_url = resolved_endpoint.unwrap_or_else(|| base_url.to_string());
    // If the GET response had a finite Content-Length (one-shot endpoint discovery, e.g.
    // stateless Streamable HTTP/SSE servers that return inline 200 responses on POST),
    // there is no persistent SSE stream to monitor.
    if resp.content_length().is_some() {
        return Ok((post_url, None));
    }

    let server_owned = server_name.to_string();
    sse_stream_open.store(true, Ordering::SeqCst);
    let handle = tokio::spawn(async move {
        let mut stream_buf = buffer;
        dispatch_complete_sse_events(&mut stream_buf, &pending).await;
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    if stream_buf.len().saturating_add(chunk.len()) > MAX_MCP_MESSAGE_BYTES {
                        tracing::warn!(
                            server = %server_owned,
                            max_bytes = MAX_MCP_MESSAGE_BYTES,
                            "HTTP/SSE MCP stream exceeded MAX_MCP_MESSAGE_BYTES; closing transport"
                        );
                        break;
                    }
                    stream_buf.extend_from_slice(&chunk);
                    dispatch_complete_sse_events(&mut stream_buf, &pending).await;
                }
                Ok(None) => {
                    tracing::debug!(
                        server = %server_owned,
                        "HTTP/SSE MCP stream ended (EOF)"
                    );
                    break;
                }
                Err(err) => {
                    tracing::warn!(
                        server = %server_owned,
                        "HTTP/SSE MCP stream read error: {err}"
                    );
                    break;
                }
            }
        }
        sse_stream_open.store(false, Ordering::SeqCst);
        alive.store(false, Ordering::SeqCst);
        let mut map = pending.lock().await;
        for (_, tx) in map.drain() {
            let _ = tx.send(Err(McpError::TransportClosed));
        }
    });

    Ok((post_url, Some(handle)))
}

/// Find the earliest SSE event separator (`\n\n` or `\r\n\r\n`) in raw bytes.
/// Returns `(event_end_idx, next_event_start_idx)`.
fn find_sse_event_boundary(buf: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0usize;
    while i + 1 < buf.len() {
        if buf[i] == b'\n' && buf[i + 1] == b'\n' {
            return Some((i, i + 2));
        }
        if i + 3 < buf.len()
            && buf[i] == b'\r'
            && buf[i + 1] == b'\n'
            && buf[i + 2] == b'\r'
            && buf[i + 3] == b'\n'
        {
            return Some((i, i + 4));
        }
        i += 1;
    }
    None
}

async fn dispatch_complete_sse_events(buf: &mut Vec<u8>, pending: &HttpPendingMap) -> usize {
    let mut consumed = 0usize;
    let mut delivered = 0usize;
    while let Some((event_end, next_start)) = find_sse_event_boundary(&buf[consumed..]) {
        let raw_event = &buf[consumed..consumed + event_end];
        consumed += next_start;

        // Slicing at ASCII `\n\n` / `\r\n\r\n` never splits a multi-byte UTF-8 sequence.
        let event_block = String::from_utf8_lossy(raw_event);
        let mut data_lines = Vec::new();
        for line in event_block.lines() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if let Some(data) = line.strip_prefix("data:") {
                data_lines.push(data.trim());
            }
        }
        if data_lines.is_empty() {
            continue;
        }
        let payload = data_lines.join("\n");
        let Ok(val) = serde_json::from_str::<Value>(&payload) else {
            continue;
        };
        let Some(id) = val.get("id").and_then(|v| v.as_u64()) else {
            continue;
        };
        if let Some(tx) = pending.lock().await.remove(&id) {
            delivered += 1;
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
    if consumed > 0 {
        buf.drain(..consumed);
    }
    delivered
}

fn extract_sse_endpoint(raw: &str, base_url: &str) -> Option<String> {
    let mut current_event: Option<&str> = None;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            current_event = None;
            continue;
        }
        if let Some(ev) = trimmed.strip_prefix("event:") {
            current_event = Some(ev.trim());
        } else if let Some(data) = trimmed.strip_prefix("data:") {
            let data = data.trim();
            if current_event == Some("endpoint") && !data.is_empty() {
                if let Ok(base) = url::Url::parse(base_url)
                    && let Ok(joined) = base.join(data)
                {
                    return Some(joined.to_string());
                }
                return Some(data.to_string());
            }
        }
    }
    None
}

fn parse_sse_json_rpc(raw: &str, expected_id: u64) -> Result<Value> {
    let mut last_val: Option<Value> = None;
    let mut data_buf = Vec::new();

    for line in raw.lines().chain(std::iter::once("")) {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            if !data_buf.is_empty() {
                let joined = data_buf.join("\n");
                data_buf.clear();
                if let Ok(val) = serde_json::from_str::<Value>(&joined) {
                    if val.get("id").and_then(|v| v.as_u64()) == Some(expected_id) {
                        return Ok(val);
                    }
                    last_val = Some(val);
                }
            }
            continue;
        }
        if let Some(data) = trimmed.strip_prefix("data:") {
            data_buf.push(data.trim().to_string());
        }
    }

    last_val
        .ok_or_else(|| McpError::Protocol("SSE stream contained no JSON-RPC payload".to_string()))
}

#[async_trait]
impl McpTransport for HttpMcpClient {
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
        self.alive.load(Ordering::SeqCst)
    }

    async fn shutdown(&self) -> Result<()> {
        self.alive.store(false, Ordering::SeqCst);
        if let Some(handle) = self.sse_task.lock().await.take() {
            handle.abort();
        }
        let mut pending = self.pending.lock().await;
        for (_, tx) in pending.drain() {
            let _ = tx.send(Err(McpError::TransportClosed));
        }
        drop(pending);
        if let Some(sid) = self.session_id.lock().await.take() {
            let url = self.post_url.lock().await.clone();
            let mut builder = self
                .client
                .delete(&url)
                .header("Mcp-Session-Id", sid)
                .timeout(Duration::from_secs(2));
            builder = apply_auth_headers(builder, &self.cfg, self.secret_resolver.as_ref());
            let _ = builder.send().await;
        }
        Ok(())
    }
}
