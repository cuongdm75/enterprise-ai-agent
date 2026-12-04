use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use agent_types::{McpServerConfig, McpTransportKind};
use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::auth::{SecretResolver, apply_auth_headers};
use crate::{McpCallResult, McpError, McpToolInfo, McpTransport, Result};

pub struct HttpMcpClient {
    server_name: String,
    cfg: McpServerConfig,
    post_url: Mutex<String>,
    session_id: Mutex<Option<String>>,
    client: reqwest::Client,
    secret_resolver: Arc<dyn SecretResolver>,
    next_id: AtomicU64,
    alive: AtomicBool,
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

        let client = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .map_err(|e| McpError::Http(format!("failed to build HTTP client: {e}")))?;

        let post_url = if cfg.transport == McpTransportKind::Sse {
            resolve_sse_post_url(&client, &base_url, cfg, secret_resolver.as_ref()).await
        } else {
            base_url
        };

        let instance = Self {
            server_name: server_name.to_string(),
            cfg: cfg.clone(),
            post_url: Mutex::new(post_url),
            session_id: Mutex::new(None),
            client,
            secret_resolver,
            next_id: AtomicU64::new(1),
            alive: AtomicBool::new(true),
        };

        instance.initialize().await?;
        Ok(instance)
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
                        "version": "0.3.0"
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
        let url = self.post_url.lock().await.clone();
        let body = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });

        let mut builder = self
            .client
            .post(&url)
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

        let rpc_val = if content_type.contains("text/event-stream")
            || text.trim_start().starts_with("data:")
            || text.trim_start().starts_with("event:")
        {
            parse_sse_json_rpc(&text, id)?
        } else {
            serde_json::from_str::<Value>(&text)?
        };

        if let Some(err) = rpc_val.get("error") {
            let msg = err
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("unknown json-rpc error")
                .to_string();
            return Err(McpError::Protocol(msg));
        }

        Ok(rpc_val.get("result").cloned().unwrap_or(Value::Null))
    }
}

async fn resolve_sse_post_url(
    client: &reqwest::Client,
    base_url: &str,
    cfg: &McpServerConfig,
    resolver: &dyn SecretResolver,
) -> String {
    let mut builder = client.get(base_url).header("Accept", "text/event-stream");
    builder = apply_auth_headers(builder, cfg, resolver);
    let Ok(Ok(mut resp)) = tokio::time::timeout(Duration::from_secs(3), builder.send()).await
    else {
        return base_url.to_string();
    };
    if !resp.status().is_success() {
        return base_url.to_string();
    }

    let mut buffer = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_millis(500), resp.chunk()).await
        else {
            break;
        };
        buffer.push_str(&String::from_utf8_lossy(&chunk));
        if let Some(endpoint) = extract_sse_endpoint(&buffer, base_url) {
            return endpoint;
        }
    }
    base_url.to_string()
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
        self.alive.load(Ordering::SeqCst)
    }

    async fn shutdown(&self) -> Result<()> {
        self.alive.store(false, Ordering::SeqCst);
        Ok(())
    }
}
