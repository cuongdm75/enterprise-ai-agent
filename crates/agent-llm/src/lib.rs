use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent_types::{LlmConfig, Message, MessageRole, ToolCall, ToolSpec};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

const MAX_REQUEST_PAYLOAD_BYTES: usize = 8 * 1024 * 1024;
const DEFAULT_MAX_RETRIES: usize = 2;
const DEFAULT_RETRY_BASE_MS: u64 = 400;
const MAX_RETRY_DELAY_MS: u64 = 5_000;
pub const DEFAULT_MAX_OUTPUT_TOKENS: u64 = 16_384;
pub const REASONING_MAX_OUTPUT_TOKENS: u64 = 32_768;

pub fn is_reasoning_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    lower.contains("deepseek-v4.1")
        || lower.contains("deepseek-r1")
        || lower.starts_with("qwen3")
        || lower.contains("/qwen3")
        || lower.contains("qwq")
        || lower.starts_with("o1")
        || lower.contains("/o1")
        || lower.starts_with("o3")
        || lower.contains("/o3")
        || lower.starts_with("o4")
        || lower.contains("/o4")
        || lower.contains("gpt-oss")
        || lower.contains("gemini-2.5")
        || lower.contains("glm-4.5")
        || lower.contains("glm-5")
        || lower.contains("kimi-k2")
        || lower.contains("minimax")
        || lower == "r1"
        || lower.starts_with("r1:")
        || lower.starts_with("r1-")
        || lower.contains("-r1")
        || lower.contains("/r1")
        || lower.contains(":r1")
}

pub fn default_max_output_tokens_for_model(model: &str) -> u64 {
    if is_reasoning_model(model) {
        REASONING_MAX_OUTPUT_TOKENS
    } else {
        DEFAULT_MAX_OUTPUT_TOKENS
    }
}

pub fn effective_max_output_tokens(model: &str) -> usize {
    default_max_output_tokens_for_model(model) as usize
}

pub fn resolve_max_output_tokens_for_model(model: &str) -> Option<u64> {
    match std::env::var("EAA_MAX_OUTPUT_TOKENS") {
        Ok(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("none")
                || trimmed.eq_ignore_ascii_case("unlimited")
            {
                return None;
            }
            match trimmed.parse::<u64>() {
                Ok(0) => None,
                Ok(n) => Some(n),
                Err(_) => Some(default_max_output_tokens_for_model(model)),
            }
        }
        Err(_) => Some(default_max_output_tokens_for_model(model)),
    }
}

pub fn is_thinking_saturated(resp: &ChatResponse, max_output_tokens: Option<u64>) -> bool {
    is_thinking_saturated_with_reason(resp, max_output_tokens, None)
}

pub fn is_thinking_saturated_with_reason(
    resp: &ChatResponse,
    max_output_tokens: Option<u64>,
    finish_reason: Option<&str>,
) -> bool {
    if !resp.tool_calls.is_empty() || !resp.content.trim().is_empty() {
        return false;
    }
    if finish_reason.is_some_and(|r| {
        let lower = r.trim().to_ascii_lowercase();
        lower == "length" || lower == "max_tokens" || lower == "max_output_tokens"
    }) {
        return true;
    }
    let tokens = resp.usage.completion_tokens;
    if tokens >= 4096 && tokens.is_power_of_two() {
        return true;
    }
    let Some(cap) = max_output_tokens.filter(|&n| n > 0) else {
        return false;
    };
    tokens >= cap
}

fn uses_max_completion_tokens(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let tail = lower.rsplit('/').next().unwrap_or(lower.as_str());
    tail.starts_with("o1")
        || tail.starts_with("o3")
        || tail.starts_with("o4")
        || tail.starts_with("gpt-5")
}

#[derive(Debug, Error)]
pub enum LlmError {
    #[error("http request error: {}", format_reqwest_error(.0))]
    Http(#[from] reqwest::Error),
    #[error("api error ({status}): {body}")]
    Api { status: u16, body: String },
    #[error("json parse error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("missing API key for Ollama Cloud (set OLLAMA_API_KEY)")]
    MissingApiKey,
    #[error("missing API key for provider `{0}`")]
    MissingProviderApiKey(String),
    #[error("request payload too large ({size_bytes} bytes > {max_bytes} bytes)")]
    PayloadTooLarge { size_bytes: usize, max_bytes: usize },
    #[error("scripted provider exhausted all responses")]
    ScriptExhausted,
}

pub type Result<T> = std::result::Result<T, LlmError>;
pub type StreamChunkCallback = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
}

#[derive(Debug, Clone, Default)]
pub struct TokenUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

#[derive(Debug, Clone)]
pub struct ChatResponse {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: TokenUsage,
}

#[async_trait]
pub trait LlmProvider: Send + Sync {
    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse>;

    async fn chat_with_meta(&self, req: ChatRequest) -> Result<(ChatResponse, Option<String>)> {
        Ok((self.chat(req).await?, None))
    }

    async fn chat_stream(
        &self,
        req: ChatRequest,
        on_chunk: Option<StreamChunkCallback>,
    ) -> Result<ChatResponse> {
        let resp = self.chat(req).await?;
        if let Some(cb) = on_chunk
            && !resp.content.is_empty()
        {
            cb(&resp.content);
        }
        Ok(resp)
    }

    async fn chat_stream_with_meta(
        &self,
        req: ChatRequest,
        on_chunk: Option<StreamChunkCallback>,
    ) -> Result<(ChatResponse, Option<String>)> {
        Ok((self.chat_stream(req, on_chunk).await?, None))
    }

    fn model_name(&self) -> &str;

    fn max_output_tokens(&self) -> Option<u64> {
        resolve_max_output_tokens_for_model(self.model_name())
    }
}

fn is_local_url(base_url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(base_url.trim()) else {
        return false;
    };
    match parsed.host_str() {
        Some(host) => {
            let h = host.to_ascii_lowercase();
            h == "localhost"
                || h == "127.0.0.1"
                || h == "::1"
                || h == "[::1]"
                || h.ends_with(".localhost")
        }
        None => false,
    }
}

static REMOTE_HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
static REMOTE_HTTP_CLIENT_V4: OnceLock<reqwest::Client> = OnceLock::new();
static LOCAL_HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

pub const DEFAULT_HTTP_CONNECT_TIMEOUT_SECS: u64 = 5;
pub const DEFAULT_HTTP_READ_TIMEOUT_SECS: u64 = 45;

/// Formats a `reqwest::Error` including its source error chain and failure class
/// so callers see actionable root causes (DNS failure, connection reset, connect timeout,
/// TLS error) instead of only `error sending request for url (...)`.
pub fn format_reqwest_error(err: &reqwest::Error) -> String {
    use std::error::Error as _;

    let base = err.to_string();
    let mut details = Vec::new();
    let mut cur = err.source();
    let mut depth = 0usize;
    while let Some(src) = cur
        && depth < 6
    {
        let msg = src.to_string();
        let trimmed = msg.trim();
        if !trimmed.is_empty() && trimmed != base && !details.iter().any(|d: &String| d == trimmed)
        {
            details.push(trimmed.to_string());
        }
        cur = src.source();
        depth += 1;
    }

    let kind = if err.is_connect() {
        if err.is_timeout() {
            Some("connect timeout")
        } else {
            Some("connect error")
        }
    } else if err.is_timeout() {
        Some("timeout")
    } else if err.is_body() || err.is_decode() {
        Some("response body error")
    } else {
        None
    };

    match (kind, details.is_empty()) {
        (Some(k), false) => format!("{base} [{k}: {}]", details.join(" -> ")),
        (Some(k), true) => format!("{base} [{k}]"),
        (None, false) => format!("{base} [{}]", details.join(" -> ")),
        (None, true) => base,
    }
}

/// Returns `true` when a failed remote request should be retried once over IPv4
/// (protects against broken IPv6/NAT64 routes on dual-stack hosts such as Windows
/// mobile hotspots where IPv6 stalls/resets while IPv4 connects immediately).
pub fn should_retry_with_ipv4(err: &reqwest::Error, url: &str) -> bool {
    !is_local_url(url) && (err.is_connect() || err.is_request())
}

fn build_pooled_http_client(is_local: bool, ipv4_only: bool) -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .pool_idle_timeout(Duration::from_secs(90))
        .pool_max_idle_per_host(16)
        .tcp_keepalive(Duration::from_secs(30))
        .tcp_nodelay(true)
        .http2_keep_alive_interval(Duration::from_secs(30))
        .http2_keep_alive_while_idle(true)
        .connect_timeout(Duration::from_secs(DEFAULT_HTTP_CONNECT_TIMEOUT_SECS))
        .read_timeout(Duration::from_secs(DEFAULT_HTTP_READ_TIMEOUT_SECS));
    if is_local {
        builder = builder.no_proxy();
    }
    if ipv4_only {
        builder = builder.local_address(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED));
    }
    builder.build().unwrap_or_else(|err| {
        tracing::warn!(error = %err, is_local, ipv4_only, "failed to build pooled reqwest client; falling back to default");
        reqwest::Client::new()
    })
}

/// Returns a process-wide pooled `reqwest::Client` with keep-alive, HTTP/2 ALPN,
/// and `.no_proxy()` for local endpoints. Callers set per-request `.timeout(...)`.
pub fn shared_http_client(is_local: bool) -> &'static reqwest::Client {
    if is_local {
        LOCAL_HTTP_CLIENT.get_or_init(|| build_pooled_http_client(true, false))
    } else {
        REMOTE_HTTP_CLIENT.get_or_init(|| build_pooled_http_client(false, false))
    }
}

/// Returns a process-wide pooled IPv4-only `reqwest::Client` for remote endpoints,
/// used as an immediate fallback when dual-stack/IPv6 connections fail or time out.
pub fn shared_http_client_ipv4() -> &'static reqwest::Client {
    REMOTE_HTTP_CLIENT_V4.get_or_init(|| build_pooled_http_client(false, true))
}

/// Returns the shared pooled `reqwest::Client` appropriate for `base_url`.
pub fn shared_http_client_for_url(base_url: &str) -> &'static reqwest::Client {
    shared_http_client(is_local_url(base_url))
}

fn is_retryable_status(status: u16) -> bool {
    matches!(status, 429 | 500 | 502 | 503 | 504)
}

fn is_retryable_reqwest(err: &reqwest::Error, request_timeout: Duration) -> bool {
    // Do not retry long full-request timeouts (e.g., 120s), which would multiply into minutes.
    err.is_connect()
        || err.is_request()
        || (err.is_timeout() && request_timeout <= Duration::from_secs(10))
}

fn retry_delay(attempt: usize, base_ms: u64, retry_after_secs: Option<u64>) -> Duration {
    if let Some(secs) = retry_after_secs {
        let ms = secs.saturating_mul(1000).clamp(50, MAX_RETRY_DELAY_MS);
        return Duration::from_millis(ms);
    }
    let exp = base_ms.saturating_mul(1u64 << attempt.min(6));
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::from(d.subsec_nanos()))
        .unwrap_or(0);
    let jitter = if base_ms == 0 {
        0
    } else {
        nanos % (base_ms / 2 + 1)
    };
    Duration::from_millis((exp + jitter).min(MAX_RETRY_DELAY_MS))
}

fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
}

fn check_payload_size(payload: &Value) -> Result<bytes::Bytes> {
    let bytes = serde_json::to_vec(payload)?;
    if bytes.len() > MAX_REQUEST_PAYLOAD_BYTES {
        return Err(LlmError::PayloadTooLarge {
            size_bytes: bytes.len(),
            max_bytes: MAX_REQUEST_PAYLOAD_BYTES,
        });
    }
    Ok(bytes::Bytes::from(bytes))
}

async fn send_response_with_retry(
    client: &reqwest::Client,
    url: &str,
    api_key: Option<&str>,
    body_bytes: &bytes::Bytes,
    timeout: Option<Duration>,
    max_retries: usize,
    retry_base_ms: u64,
) -> Result<reqwest::Response> {
    let retry_timeout_ref = timeout.unwrap_or(Duration::from_secs(DEFAULT_HTTP_READ_TIMEOUT_SECS));
    let mut active_client = client;
    let mut tried_ipv4 = false;
    let mut attempt = 0usize;
    loop {
        let mut builder = active_client
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body_bytes.clone());
        if let Some(t) = timeout {
            builder = builder.timeout(t);
        }
        if let Some(key) = api_key {
            builder = builder.bearer_auth(key);
        }

        match builder.send().await {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    return Ok(resp);
                }
                let retry_after = parse_retry_after(resp.headers());
                let body = resp.text().await.unwrap_or_default();
                let code = status.as_u16();
                if attempt < max_retries && is_retryable_status(code) {
                    let delay = retry_delay(attempt, retry_base_ms, retry_after);
                    tracing::warn!(
                        url = %url,
                        status = code,
                        attempt = attempt + 1,
                        delay_ms = delay.as_millis() as u64,
                        "retrying transient LLM API error"
                    );
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                    continue;
                }
                return Err(LlmError::Api { status: code, body });
            }
            Err(err) => {
                if !tried_ipv4 && should_retry_with_ipv4(&err, url) {
                    tracing::warn!(
                        url = %url,
                        error = %format_reqwest_error(&err),
                        "retrying remote LLM request over IPv4 after dual-stack transport error"
                    );
                    active_client = shared_http_client_ipv4();
                    tried_ipv4 = true;
                    continue;
                }
                if attempt < max_retries && is_retryable_reqwest(&err, retry_timeout_ref) {
                    let delay = retry_delay(attempt, retry_base_ms, None);
                    tracing::warn!(
                        url = %url,
                        error = %format_reqwest_error(&err),
                        attempt = attempt + 1,
                        delay_ms = delay.as_millis() as u64,
                        "retrying transient LLM transport error"
                    );
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                    continue;
                }
                return Err(LlmError::Http(err));
            }
        }
    }
}

async fn stream_response_lines(
    mut resp: reqwest::Response,
    mut on_line: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    let mut line_buf = Vec::<u8>::new();
    while let Some(chunk) = resp.chunk().await? {
        line_buf.extend_from_slice(&chunk);
        let mut consumed = 0usize;
        while let Some(rel_nl) = line_buf[consumed..].iter().position(|&b| b == b'\n') {
            let line_end = consumed + rel_nl;
            let raw = line_buf[consumed..line_end]
                .strip_suffix(b"\r")
                .unwrap_or(&line_buf[consumed..line_end]);
            let line = String::from_utf8_lossy(raw);
            on_line(&line)?;
            consumed = line_end + 1;
        }
        if consumed > 0 {
            if consumed == line_buf.len() {
                line_buf.clear();
            } else {
                line_buf.drain(..consumed);
            }
        }
    }
    if !line_buf.is_empty() {
        let raw = line_buf.strip_suffix(b"\r").unwrap_or(&line_buf);
        let line = String::from_utf8_lossy(raw);
        on_line(&line)?;
    }
    Ok(())
}

async fn send_json_with_retry(
    client: &reqwest::Client,
    url: &str,
    api_key: Option<&str>,
    body_bytes: &bytes::Bytes,
    timeout: Duration,
    max_retries: usize,
    retry_base_ms: u64,
) -> Result<String> {
    let resp = send_response_with_retry(
        client,
        url,
        api_key,
        body_bytes,
        Some(timeout),
        max_retries,
        retry_base_ms,
    )
    .await?;
    Ok(resp.text().await?)
}

pub struct OllamaProvider {
    client: &'static reqwest::Client,
    timeout: Duration,
    chat_url: String,
    is_local: bool,
    model: String,
    api_key: Option<String>,
    max_retries: usize,
    retry_base_ms: u64,
    max_output_tokens: Option<u64>,
}

impl OllamaProvider {
    pub fn from_config(cfg: &LlmConfig, api_key: Option<String>) -> Result<Self> {
        let base_url = cfg.base_url.trim_end_matches('/');
        let is_local = is_local_url(base_url);
        let chat_url = format!("{base_url}/api/chat");
        let client = shared_http_client(is_local);
        Ok(Self {
            client,
            timeout: Duration::from_secs(cfg.timeout_secs.max(1)),
            chat_url,
            is_local,
            model: cfg.model.clone(),
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            max_retries: DEFAULT_MAX_RETRIES,
            retry_base_ms: DEFAULT_RETRY_BASE_MS,
            max_output_tokens: resolve_max_output_tokens_for_model(&cfg.model),
        })
    }

    pub fn from_env(cfg: &LlmConfig) -> Result<Self> {
        let key = std::env::var("OLLAMA_API_KEY")
            .ok()
            .filter(|s| !s.is_empty());
        Self::from_config(cfg, key)
    }

    pub fn with_retry_policy(mut self, max_retries: usize, retry_base_ms: u64) -> Self {
        self.max_retries = max_retries;
        self.retry_base_ms = retry_base_ms;
        self
    }

    pub fn with_max_output_tokens(mut self, max_output_tokens: Option<u64>) -> Self {
        self.max_output_tokens = max_output_tokens.filter(|&n| n > 0);
        self
    }

    fn requires_api_key(&self) -> bool {
        !self.is_local
    }
}

#[async_trait]
impl LlmProvider for OllamaProvider {
    fn model_name(&self) -> &str {
        &self.model
    }

    fn max_output_tokens(&self) -> Option<u64> {
        self.max_output_tokens
    }

    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse> {
        if self.requires_api_key() && self.api_key.is_none() {
            return Err(LlmError::MissingApiKey);
        }

        let payload = build_ollama_payload_with_options(
            &self.model,
            &req.messages,
            &req.tools,
            self.max_output_tokens,
        );
        let body_bytes = check_payload_size(&payload)?;
        let body = send_json_with_retry(
            self.client,
            &self.chat_url,
            self.api_key.as_deref(),
            &body_bytes,
            self.timeout,
            self.max_retries,
            self.retry_base_ms,
        )
        .await?;

        parse_ollama_response(&body)
    }

    async fn chat_stream(
        &self,
        req: ChatRequest,
        on_chunk: Option<StreamChunkCallback>,
    ) -> Result<ChatResponse> {
        let (resp, _) = self.chat_stream_with_meta(req, on_chunk).await?;
        Ok(resp)
    }

    async fn chat_stream_with_meta(
        &self,
        req: ChatRequest,
        on_chunk: Option<StreamChunkCallback>,
    ) -> Result<(ChatResponse, Option<String>)> {
        if self.requires_api_key() && self.api_key.is_none() {
            return Err(LlmError::MissingApiKey);
        }

        let mut payload = build_ollama_payload_with_options(
            &self.model,
            &req.messages,
            &req.tools,
            self.max_output_tokens,
        );
        payload["stream"] = Value::Bool(true);
        let body_bytes = check_payload_size(&payload)?;
        let resp = send_response_with_retry(
            self.client,
            &self.chat_url,
            self.api_key.as_deref(),
            &body_bytes,
            None,
            self.max_retries,
            self.retry_base_ms,
        )
        .await?;

        let is_single_json = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.to_ascii_lowercase().contains("application/json"));

        if is_single_json {
            let body = resp.text().await?;
            let parsed = parse_ollama_response(&body)?;
            if let Some(cb) = on_chunk
                && !parsed.content.is_empty()
            {
                cb(&parsed.content);
            }
            return Ok((parsed, None));
        }

        let mut acc = OllamaStreamAccumulator::default();
        stream_response_lines(resp, |line| acc.process_line(line, on_chunk.as_deref())).await?;

        Ok(acc.finalize())
    }
}

fn compact_json_schema(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if v.is_null() {
                    continue;
                }
                if matches!(
                    k.as_str(),
                    "$schema" | "$id" | "$comment" | "examples" | "title"
                ) {
                    continue;
                }
                if k == "description"
                    && v.as_str().is_some_and(|s| s.trim().is_empty())
                {
                    continue;
                }
                if k == "required"
                    && v.as_array().is_some_and(|arr| arr.is_empty())
                {
                    continue;
                }
                out.insert(k.clone(), compact_json_schema(v));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(compact_json_schema).collect()),
        other => other.clone(),
    }
}

fn build_compact_tool_definitions(tools: &[ToolSpec]) -> Vec<Value> {
    tools
        .iter()
        .map(|t| {
            let mut fn_obj = serde_json::Map::new();
            fn_obj.insert("name".to_string(), Value::String(t.name.clone()));
            let desc = t.description.trim();
            if !desc.is_empty() {
                fn_obj.insert("description".to_string(), Value::String(desc.to_string()));
            }
            if !t.input_schema.is_null() {
                fn_obj.insert(
                    "parameters".to_string(),
                    compact_json_schema(&t.input_schema),
                );
            }
            json!({
                "type": "function",
                "function": Value::Object(fn_obj),
            })
        })
        .collect()
}

pub fn build_ollama_payload(model: &str, messages: &[Message], tools: &[ToolSpec]) -> Value {
    build_ollama_payload_with_options(
        model,
        messages,
        tools,
        resolve_max_output_tokens_for_model(model),
    )
}

pub fn build_ollama_payload_with_options(
    model: &str,
    messages: &[Message],
    tools: &[ToolSpec],
    max_output_tokens: Option<u64>,
) -> Value {
    let ollama_messages: Vec<Value> = messages
        .iter()
        .map(|m| {
            let role = match m.role {
                MessageRole::System => "system",
                MessageRole::User => "user",
                MessageRole::Assistant => "assistant",
                MessageRole::Tool => "tool",
            };
            let mut obj = json!({
                "role": role,
                "content": m.content,
            });
            if !m.tool_calls.is_empty() {
                let tcs: Vec<Value> = m
                    .tool_calls
                    .iter()
                    .map(|tc| {
                        let mut tc_obj = json!({
                            "function": {
                                "name": tc.name,
                                "arguments": tc.arguments,
                            }
                        });
                        if let Some(ref id) = tc.id
                            && !id.is_empty()
                        {
                            tc_obj["id"] = Value::String(id.clone());
                        }
                        tc_obj
                    })
                    .collect();
                obj["tool_calls"] = Value::Array(tcs);
            }
            if let Some(ref tn) = m.tool_name
                && !tn.is_empty()
            {
                obj["tool_name"] = Value::String(tn.clone());
            }
            if let Some(ref tc_id) = m.tool_call_id
                && !tc_id.is_empty()
            {
                obj["tool_call_id"] = Value::String(tc_id.clone());
            }
            if !m.images.is_empty() {
                obj["images"] = Value::Array(
                    m.images
                        .iter()
                        .map(|img| Value::String(img.clone()))
                        .collect(),
                );
            }
            obj
        })
        .collect();

    let ollama_tools = build_compact_tool_definitions(tools);

    let mut body = json!({
        "model": model,
        "messages": ollama_messages,
        "stream": false,
    });
    if !ollama_tools.is_empty() {
        body["tools"] = Value::Array(ollama_tools);
    }
    if let Some(num_predict) = max_output_tokens.filter(|&n| n > 0) {
        body["options"] = json!({ "num_predict": num_predict });
    }
    body
}

#[derive(Debug, Deserialize)]
struct OllamaRawResponse {
    #[serde(default)]
    message: OllamaRawMessage,
    #[serde(default)]
    done_reason: Option<String>,
    #[serde(default)]
    prompt_eval_count: Option<u64>,
    #[serde(default)]
    eval_count: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
struct OllamaRawMessage {
    #[serde(default)]
    content: String,
    #[serde(default)]
    thinking: String,
    #[serde(default)]
    reasoning: String,
    #[serde(default)]
    reasoning_content: String,
    #[serde(default)]
    tool_calls: Vec<OllamaRawToolCall>,
}

#[derive(Debug, Deserialize)]
struct OllamaRawToolCall {
    #[serde(default)]
    id: Option<String>,
    function: OllamaRawFunction,
}

#[derive(Debug, Deserialize)]
struct OllamaRawFunction {
    name: String,
    #[serde(default)]
    arguments: Value,
}

fn strip_code_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(after_open) = trimmed.strip_prefix("```") {
        let after_lang = match after_open.find('\n') {
            Some(idx) => &after_open[idx + 1..],
            None => after_open,
        };
        if let Some(before_close) = after_lang.strip_suffix("```") {
            return before_close.trim();
        }
    }
    trimmed
}

fn strip_trailing_commas(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_str = false;
    let mut escape = false;
    for (byte_idx, c) in input.char_indices() {
        if in_str {
            out.push(c);
            if escape {
                escape = false;
            } else if c == '\\' {
                escape = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        if c == '"' {
            in_str = true;
            out.push(c);
            continue;
        }
        if c == ',' {
            let rest = input[byte_idx + 1..].trim_start();
            if matches!(rest.as_bytes().first(), Some(b'}' | b']')) {
                continue;
            }
        }
        out.push(c);
    }
    out
}

fn normalize_tool_arguments(raw: Value) -> Value {
    match raw {
        Value::Null => json!({}),
        Value::Object(_) => raw,
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return json!({});
            }
            let cleaned = strip_code_fences(trimmed);
            if let Ok(parsed) = serde_json::from_str::<Value>(cleaned) {
                return match parsed {
                    Value::Null => json!({}),
                    Value::Object(_) => parsed,
                    other => json!({ "_value": other }),
                };
            }
            let repaired = strip_trailing_commas(cleaned);
            if let Ok(parsed) = serde_json::from_str::<Value>(&repaired) {
                return match parsed {
                    Value::Null => json!({}),
                    Value::Object(_) => parsed,
                    other => json!({ "_value": other }),
                };
            }
            json!({ "_raw_arguments": s })
        }
        other => json!({ "_value": other }),
    }
}

fn extract_inline_tool_calls(content: &str) -> (String, Vec<ToolCall>) {
    const OPEN: &str = "<tool_call>";
    const CLOSE: &str = "</tool_call>";
    if !content.contains(OPEN) {
        return (content.to_string(), Vec::new());
    }
    let mut cleaned = String::with_capacity(content.len());
    let mut extracted = Vec::new();
    let mut cursor = 0usize;
    let mut idx = 0usize;

    while let Some(rel_start) = content[cursor..].find(OPEN) {
        let start = cursor + rel_start;
        cleaned.push_str(&content[cursor..start]);
        let inner_start = start + OPEN.len();
        let Some(rel_end) = content[inner_start..].find(CLOSE) else {
            cleaned.push_str(&content[start..]);
            cursor = content.len();
            break;
        };
        let inner = strip_code_fences(content[inner_start..inner_start + rel_end].trim());
        let parsed_opt = serde_json::from_str::<Value>(inner)
            .or_else(|_| {
                let repaired = strip_trailing_commas(inner);
                serde_json::from_str::<Value>(&repaired)
            })
            .ok();
        if let Some(v) = parsed_opt {
            let fn_obj = v.get("function").unwrap_or(&v);
            if let Some(name) = fn_obj.get("name").and_then(|n| n.as_str()) {
                let args = fn_obj
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let id = v
                    .get("id")
                    .and_then(|x| x.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("inline_tc_{idx}"));
                idx += 1;
                extracted.push(ToolCall {
                    id: Some(id),
                    name: name.to_string(),
                    arguments: normalize_tool_arguments(args),
                });
            }
        }
        cursor = inner_start + rel_end + CLOSE.len();
    }
    if cursor < content.len() {
        cleaned.push_str(&content[cursor..]);
    }
    (cleaned.trim().to_string(), extracted)
}

pub fn recover_tool_calls_from_reasoning(
    tool_calls: &mut Vec<ToolCall>,
    content: &str,
    primary_reasoning: &str,
    secondary_reasoning: &str,
) {
    if !tool_calls.is_empty() || !content.trim().is_empty() {
        return;
    }
    for reasoning in [primary_reasoning, secondary_reasoning] {
        if reasoning.trim().is_empty() {
            continue;
        }
        let (_, recovered) = extract_inline_tool_calls(reasoning);
        if !recovered.is_empty() {
            *tool_calls = recovered;
            return;
        }
    }
}

pub fn parse_ollama_response(raw_json: &str) -> Result<ChatResponse> {
    let parsed: OllamaRawResponse = serde_json::from_str(raw_json)?;
    let mut tool_calls = Vec::with_capacity(parsed.message.tool_calls.len());

    for tc in parsed.message.tool_calls {
        tool_calls.push(ToolCall {
            id: tc.id,
            name: tc.function.name,
            arguments: normalize_tool_arguments(tc.function.arguments),
        });
    }

    let mut content = parsed.message.content;
    if tool_calls.is_empty() {
        let (stripped, inline_tcs) = extract_inline_tool_calls(&content);
        if !inline_tcs.is_empty() {
            content = stripped;
            tool_calls = inline_tcs;
        }
    }
    recover_tool_calls_from_reasoning(
        &mut tool_calls,
        &content,
        &parsed.message.thinking,
        &parsed.message.reasoning,
    );

    Ok(ChatResponse {
        content,
        tool_calls,
        usage: TokenUsage {
            prompt_tokens: parsed.prompt_eval_count.unwrap_or(0),
            completion_tokens: parsed.eval_count.unwrap_or(0),
        },
    })
}

#[derive(Default)]
struct OllamaStreamAccumulator {
    full_content: String,
    full_thinking: String,
    full_reasoning: String,
    tool_calls: Vec<ToolCall>,
    prompt_tokens: u64,
    completion_tokens: u64,
    finish_reason: Option<String>,
}

impl OllamaStreamAccumulator {
    fn process_line(
        &mut self,
        line: &str,
        on_chunk: Option<&(dyn Fn(&str) + Send + Sync)>,
    ) -> Result<()> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let chunk: OllamaRawResponse = serde_json::from_str(trimmed)?;
        if !chunk.message.content.is_empty() {
            if let Some(cb) = on_chunk {
                cb(&chunk.message.content);
            }
            self.full_content.push_str(&chunk.message.content);
        }
        if !chunk.message.thinking.is_empty() {
            self.full_thinking.push_str(&chunk.message.thinking);
        }
        if !chunk.message.reasoning.is_empty() {
            self.full_reasoning.push_str(&chunk.message.reasoning);
        }
        if !chunk.message.reasoning_content.is_empty() {
            self.full_reasoning.push_str(&chunk.message.reasoning_content);
        }
        for tc in chunk.message.tool_calls {
            self.tool_calls.push(ToolCall {
                id: tc.id,
                name: tc.function.name,
                arguments: normalize_tool_arguments(tc.function.arguments),
            });
        }
        if let Some(reason) = chunk.done_reason
            && !reason.is_empty()
        {
            self.finish_reason = Some(reason);
        }
        if let Some(pt) = chunk.prompt_eval_count {
            self.prompt_tokens = pt;
        }
        if let Some(ct) = chunk.eval_count {
            self.completion_tokens = ct;
        }
        Ok(())
    }

    fn finalize(mut self) -> (ChatResponse, Option<String>) {
        if self.tool_calls.is_empty() {
            let (stripped, inline_tcs) = extract_inline_tool_calls(&self.full_content);
            if !inline_tcs.is_empty() {
                self.full_content = stripped;
                self.tool_calls = inline_tcs;
            }
        }
        recover_tool_calls_from_reasoning(
            &mut self.tool_calls,
            &self.full_content,
            &self.full_thinking,
            &self.full_reasoning,
        );

        (
            ChatResponse {
                content: self.full_content,
                tool_calls: self.tool_calls,
                usage: TokenUsage {
                    prompt_tokens: self.prompt_tokens,
                    completion_tokens: self.completion_tokens,
                },
            },
            self.finish_reason,
        )
    }
}

#[cfg(test)]
fn parse_ollama_ndjson_stream(
    ndjson: &str,
    on_chunk: Option<&(dyn Fn(&str) + Send + Sync)>,
) -> Result<ChatResponse> {
    let mut acc = OllamaStreamAccumulator::default();
    for line in ndjson.lines() {
        acc.process_line(line, on_chunk)?;
    }
    Ok(acc.finalize().0)
}

#[derive(Debug, Deserialize)]
struct OpenAiStreamChunk {
    #[serde(default)]
    choices: Vec<OpenAiStreamChoice>,
    #[serde(default)]
    usage: Option<OpenAiRawUsage>,
}

#[derive(Debug, Deserialize)]
struct OpenAiStreamChoice {
    #[serde(default)]
    delta: Option<OpenAiStreamDelta>,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OpenAiStreamDelta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default)]
    tool_calls: Vec<OpenAiStreamToolCallDelta>,
}

#[derive(Debug, Deserialize)]
struct OpenAiStreamToolCallDelta {
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<OpenAiStreamFunctionDelta>,
}

#[derive(Debug, Deserialize)]
struct OpenAiStreamFunctionDelta {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Default)]
struct OpenAiStreamToolCallAcc {
    id: Option<String>,
    name: String,
    arguments_buf: String,
}

#[derive(Default)]
struct OpenAiStreamAccumulator {
    content: String,
    thinking: String,
    reasoning: String,
    tool_calls: BTreeMap<usize, OpenAiStreamToolCallAcc>,
    prompt_tokens: u64,
    completion_tokens: u64,
    finish_reason: Option<String>,
    data_lines: Vec<String>,
}

impl OpenAiStreamAccumulator {
    fn process_sse_line(
        &mut self,
        line: &str,
        on_chunk: Option<&(dyn Fn(&str) + Send + Sync)>,
    ) -> Result<()> {
        if line.is_empty() {
            return self.flush_event(on_chunk);
        }
        if line.starts_with(':') {
            return Ok(());
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        if field == "data" {
            self.data_lines.push(value.to_string());
        }
        Ok(())
    }

    fn flush_event(
        &mut self,
        on_chunk: Option<&(dyn Fn(&str) + Send + Sync)>,
    ) -> Result<()> {
        if self.data_lines.is_empty() {
            return Ok(());
        }
        let data = if self.data_lines.len() == 1 {
            self.data_lines.pop().unwrap_or_default()
        } else {
            let joined = self.data_lines.join("\n");
            self.data_lines.clear();
            joined
        };
        let trimmed = data.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return Ok(());
        }

        let chunk: OpenAiStreamChunk = serde_json::from_str(trimmed)?;
        if let Some(choice) = chunk.choices.into_iter().next() {
            if let Some(reason) = choice.finish_reason
                && !reason.is_empty()
            {
                self.finish_reason = Some(reason);
            }
            if let Some(delta) = choice.delta {
                if let Some(text) = delta.content
                    && !text.is_empty()
                {
                    if let Some(cb) = on_chunk {
                        cb(&text);
                    }
                    self.content.push_str(&text);
                }
                if let Some(rc) = delta.reasoning_content
                    && !rc.is_empty()
                {
                    self.thinking.push_str(&rc);
                }
                if let Some(t) = delta.thinking
                    && !t.is_empty()
                {
                    self.thinking.push_str(&t);
                }
                if let Some(r) = delta.reasoning
                    && !r.is_empty()
                {
                    self.reasoning.push_str(&r);
                }
                for tc in delta.tool_calls {
                    let index = match tc.index {
                        Some(idx) => idx,
                        None => {
                            if let Some(ref incoming_id) = tc.id
                                && !incoming_id.is_empty()
                            {
                                self.tool_calls
                                    .iter()
                                    .find_map(|(&k, acc)| {
                                        (acc.id.as_deref() == Some(incoming_id.as_str()))
                                            .then_some(k)
                                    })
                                    .unwrap_or_else(|| {
                                        self.tool_calls.keys().next_back().map_or(0, |&k| k + 1)
                                    })
                            } else {
                                self.tool_calls.keys().next_back().copied().unwrap_or(0)
                            }
                        }
                    };
                    let entry = self.tool_calls.entry(index).or_default();
                    if let Some(id) = tc.id
                        && !id.is_empty()
                    {
                        entry.id = Some(id);
                    }
                    if let Some(fn_delta) = tc.function {
                        if let Some(name) = fn_delta.name
                            && !name.is_empty()
                        {
                            entry.name.push_str(&name);
                        }
                        if let Some(args) = fn_delta.arguments
                            && !args.is_empty()
                        {
                            entry.arguments_buf.push_str(&args);
                        }
                    }
                }
            }
        }
        if let Some(u) = chunk.usage {
            if let Some(pt) = u.prompt_tokens {
                self.prompt_tokens = pt;
            }
            if let Some(ct) = u.completion_tokens {
                self.completion_tokens = ct;
            }
        }
        Ok(())
    }

    fn finalize(
        mut self,
        on_chunk: Option<&(dyn Fn(&str) + Send + Sync)>,
    ) -> Result<(ChatResponse, Option<String>)> {
        self.flush_event(on_chunk)?;
        let mut tool_calls: Vec<ToolCall> = self
            .tool_calls
            .into_values()
            .filter(|acc| !acc.name.is_empty())
            .map(|acc| ToolCall {
                id: acc.id,
                name: acc.name,
                arguments: normalize_tool_arguments(Value::String(acc.arguments_buf)),
            })
            .collect();
        let mut content = self.content;
        if tool_calls.is_empty() {
            let (stripped, inline_tcs) = extract_inline_tool_calls(&content);
            if !inline_tcs.is_empty() {
                content = stripped;
                tool_calls = inline_tcs;
            }
        }
        recover_tool_calls_from_reasoning(
            &mut tool_calls,
            &content,
            &self.thinking,
            &self.reasoning,
        );
        Ok((
            ChatResponse {
                content,
                tool_calls,
                usage: TokenUsage {
                    prompt_tokens: self.prompt_tokens,
                    completion_tokens: self.completion_tokens,
                },
            },
            self.finish_reason,
        ))
    }
}

/// OpenAI-compatible `/v1/chat/completions` provider (supports OpenAI, OpenRouter, vLLM, LM Studio, llama.cpp).
pub struct OpenAiCompatibleProvider {
    client: &'static reqwest::Client,
    timeout: Duration,
    chat_url: String,
    is_local: bool,
    model: String,
    api_key: Option<String>,
    provider_label: String,
    max_retries: usize,
    retry_base_ms: u64,
    max_output_tokens: Option<u64>,
}

impl OpenAiCompatibleProvider {
    pub fn from_config(cfg: &LlmConfig, api_key: Option<String>) -> Result<Self> {
        let base_url = cfg.base_url.trim_end_matches('/');
        let is_local = is_local_url(base_url);
        let chat_url = if base_url.ends_with("/v1") {
            format!("{base_url}/chat/completions")
        } else {
            format!("{base_url}/v1/chat/completions")
        };
        let client = shared_http_client(is_local);
        Ok(Self {
            client,
            timeout: Duration::from_secs(cfg.timeout_secs.max(1)),
            chat_url,
            is_local,
            model: cfg.model.clone(),
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            provider_label: cfg.provider.clone(),
            max_retries: DEFAULT_MAX_RETRIES,
            retry_base_ms: DEFAULT_RETRY_BASE_MS,
            max_output_tokens: resolve_max_output_tokens_for_model(&cfg.model),
        })
    }

    pub fn with_retry_policy(mut self, max_retries: usize, retry_base_ms: u64) -> Self {
        self.max_retries = max_retries;
        self.retry_base_ms = retry_base_ms;
        self
    }

    pub fn with_max_output_tokens(mut self, max_output_tokens: Option<u64>) -> Self {
        self.max_output_tokens = max_output_tokens.filter(|&n| n > 0);
        self
    }
}

#[async_trait]
impl LlmProvider for OpenAiCompatibleProvider {
    fn model_name(&self) -> &str {
        &self.model
    }

    fn max_output_tokens(&self) -> Option<u64> {
        self.max_output_tokens
    }

    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse> {
        if !self.is_local && self.api_key.is_none() {
            return Err(LlmError::MissingProviderApiKey(self.provider_label.clone()));
        }

        let payload = build_openai_payload_with_options(
            &self.model,
            &req.messages,
            &req.tools,
            self.max_output_tokens,
        );
        let body_bytes = check_payload_size(&payload)?;
        let body = send_json_with_retry(
            self.client,
            &self.chat_url,
            self.api_key.as_deref(),
            &body_bytes,
            self.timeout,
            self.max_retries,
            self.retry_base_ms,
        )
        .await?;

        parse_openai_response(&body)
    }

    async fn chat_stream(
        &self,
        req: ChatRequest,
        on_chunk: Option<StreamChunkCallback>,
    ) -> Result<ChatResponse> {
        let (resp, _) = self.chat_stream_with_meta(req, on_chunk).await?;
        Ok(resp)
    }

    async fn chat_stream_with_meta(
        &self,
        req: ChatRequest,
        on_chunk: Option<StreamChunkCallback>,
    ) -> Result<(ChatResponse, Option<String>)> {
        if !self.is_local && self.api_key.is_none() {
            return Err(LlmError::MissingProviderApiKey(self.provider_label.clone()));
        }

        let mut payload = build_openai_payload_with_options(
            &self.model,
            &req.messages,
            &req.tools,
            self.max_output_tokens,
        );
        payload["stream"] = Value::Bool(true);
        payload["stream_options"] = json!({ "include_usage": true });
        let body_bytes = check_payload_size(&payload)?;
        let resp = send_response_with_retry(
            self.client,
            &self.chat_url,
            self.api_key.as_deref(),
            &body_bytes,
            None,
            self.max_retries,
            self.retry_base_ms,
        )
        .await?;

        let is_plain_json = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| {
                let lower = ct.to_ascii_lowercase();
                lower.contains("application/json") && !lower.contains("text/event-stream")
            });

        if is_plain_json {
            let body = resp.text().await?;
            let parsed = parse_openai_response(&body)?;
            if let Some(cb) = on_chunk
                && !parsed.content.is_empty()
            {
                cb(&parsed.content);
            }
            return Ok((parsed, None));
        }

        let mut acc = OpenAiStreamAccumulator::default();
        stream_response_lines(resp, |line| acc.process_sse_line(line, on_chunk.as_deref())).await?;

        acc.finalize(on_chunk.as_deref())
    }
}

pub fn build_openai_payload(model: &str, messages: &[Message], tools: &[ToolSpec]) -> Value {
    build_openai_payload_with_options(
        model,
        messages,
        tools,
        resolve_max_output_tokens_for_model(model),
    )
}

pub fn build_openai_payload_with_options(
    model: &str,
    messages: &[Message],
    tools: &[ToolSpec],
    max_output_tokens: Option<u64>,
) -> Value {
    let mut pending_tool_calls: VecDeque<(String, String)> = VecDeque::new();
    let mut openai_messages: Vec<Value> = Vec::with_capacity(messages.len());

    for (idx, m) in messages.iter().enumerate() {
        let role = match m.role {
            MessageRole::System => "system",
            MessageRole::User => "user",
            MessageRole::Assistant => "assistant",
            MessageRole::Tool => "tool",
        };
        let content_val = if m.images.is_empty() {
            Value::String(m.content.clone())
        } else {
            let mut parts = Vec::with_capacity(m.images.len() + 1);
            if !m.content.is_empty() {
                parts.push(json!({ "type": "text", "text": m.content }));
            }
            for img in &m.images {
                let trimmed = img.trim();
                let url = if trimmed.starts_with("data:")
                    || trimmed.starts_with("http://")
                    || trimmed.starts_with("https://")
                {
                    trimmed.to_string()
                } else {
                    let mime = if trimmed.starts_with("/9j/") {
                        "image/jpeg"
                    } else if trimmed.starts_with("iVBOR") {
                        "image/png"
                    } else if trimmed.starts_with("R0lGOD") {
                        "image/gif"
                    } else if trimmed.starts_with("UklGR") {
                        "image/webp"
                    } else {
                        "image/png"
                    };
                    format!("data:{mime};base64,{trimmed}")
                };
                parts.push(json!({ "type": "image_url", "image_url": { "url": url } }));
            }
            Value::Array(parts)
        };

        let mut obj = json!({
            "role": role,
            "content": content_val,
        });
        if !m.tool_calls.is_empty() {
            pending_tool_calls.clear();
            let tcs: Vec<Value> = m
                .tool_calls
                .iter()
                .enumerate()
                .map(|(tc_idx, tc)| {
                    let id = tc
                        .id
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| format!("call_{idx}_{tc_idx}"));
                    pending_tool_calls.push_back((id.clone(), tc.name.clone()));
                    let args_str = match &tc.arguments {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    json!({
                        "id": id,
                        "type": "function",
                        "function": {
                            "name": tc.name,
                            "arguments": args_str,
                        }
                    })
                })
                .collect();
            obj["tool_calls"] = Value::Array(tcs);
        }
        if m.role == MessageRole::Tool {
            let explicit_id = m
                .tool_call_id
                .clone()
                .filter(|s| !s.trim().is_empty());
            let tc_id = if let Some(id) = explicit_id {
                if let Some(pos) = pending_tool_calls.iter().position(|(pid, _)| pid == &id) {
                    let _ = pending_tool_calls.remove(pos);
                }
                id
            } else if let Some(ref tn) = m.tool_name
                && !tn.trim().is_empty()
                && let Some(pos) = pending_tool_calls
                    .iter()
                    .position(|(_, pname)| pname == tn)
            {
                pending_tool_calls
                    .remove(pos)
                    .map(|(pid, _)| pid)
                    .unwrap_or_else(|| format!("call_{idx}"))
            } else if let Some((pid, _)) = pending_tool_calls.pop_front() {
                pid
            } else {
                format!("call_{idx}")
            };
            obj["tool_call_id"] = Value::String(tc_id);
            if let Some(ref tn) = m.tool_name
                && !tn.is_empty()
            {
                obj["name"] = Value::String(tn.clone());
            }
        }
        openai_messages.push(obj);
    }

    let openai_tools = build_compact_tool_definitions(tools);

    let mut body = json!({
        "model": model,
        "messages": openai_messages,
        "stream": false,
    });
    if !openai_tools.is_empty() {
        body["tools"] = Value::Array(openai_tools);
    }
    if let Some(max_tokens) = max_output_tokens.filter(|&n| n > 0) {
        if uses_max_completion_tokens(model) {
            body["max_completion_tokens"] = json!(max_tokens);
        } else {
            body["max_tokens"] = json!(max_tokens);
        }
    }
    body
}

#[derive(Debug, Deserialize)]
struct OpenAiRawResponse {
    #[serde(default)]
    choices: Vec<OpenAiRawChoice>,
    #[serde(default)]
    usage: Option<OpenAiRawUsage>,
}

#[derive(Debug, Deserialize)]
struct OpenAiRawChoice {
    message: OpenAiRawMessage,
}

#[derive(Debug, Default, Deserialize)]
struct OpenAiRawMessage {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default)]
    tool_calls: Vec<OllamaRawToolCall>,
}

#[derive(Debug, Deserialize)]
struct OpenAiRawUsage {
    #[serde(default)]
    prompt_tokens: Option<u64>,
    #[serde(default)]
    completion_tokens: Option<u64>,
}

pub fn parse_openai_response(raw_json: &str) -> Result<ChatResponse> {
    let parsed: OpenAiRawResponse = serde_json::from_str(raw_json)?;
    let msg = parsed
        .choices
        .into_iter()
        .next()
        .map(|c| c.message)
        .unwrap_or_default();

    let mut tool_calls = Vec::with_capacity(msg.tool_calls.len());
    for tc in msg.tool_calls {
        tool_calls.push(ToolCall {
            id: tc.id,
            name: tc.function.name,
            arguments: normalize_tool_arguments(tc.function.arguments),
        });
    }

    let mut content = msg.content.unwrap_or_default();
    if tool_calls.is_empty() {
        let (stripped, inline_tcs) = extract_inline_tool_calls(&content);
        if !inline_tcs.is_empty() {
            content = stripped;
            tool_calls = inline_tcs;
        }
    }
    let reasoning_content = msg.reasoning_content.unwrap_or_default();
    let reasoning = msg.reasoning.unwrap_or_default();
    recover_tool_calls_from_reasoning(
        &mut tool_calls,
        &content,
        &reasoning_content,
        &reasoning,
    );

    let usage = parsed.usage.unwrap_or(OpenAiRawUsage {
        prompt_tokens: None,
        completion_tokens: None,
    });

    Ok(ChatResponse {
        content,
        tool_calls,
        usage: TokenUsage {
            prompt_tokens: usage.prompt_tokens.unwrap_or(0),
            completion_tokens: usage.completion_tokens.unwrap_or(0),
        },
    })
}

/// Deterministic provider for tests and offline verification.
#[derive(Clone)]
pub struct ScriptedProvider {
    model: String,
    responses: Arc<Mutex<VecDeque<ChatResponse>>>,
    recorded_requests: Arc<Mutex<Vec<ChatRequest>>>,
    max_output_tokens: Option<u64>,
}

impl ScriptedProvider {
    pub fn new(responses: Vec<ChatResponse>) -> Self {
        Self {
            model: "scripted-m1".to_string(),
            responses: Arc::new(Mutex::new(VecDeque::from(responses))),
            recorded_requests: Arc::new(Mutex::new(Vec::new())),
            max_output_tokens: Some(DEFAULT_MAX_OUTPUT_TOKENS),
        }
    }

    pub fn with_max_output_tokens(mut self, max_output_tokens: Option<u64>) -> Self {
        self.max_output_tokens = max_output_tokens.filter(|&n| n > 0);
        self
    }

    pub fn recorded_requests(&self) -> Vec<ChatRequest> {
        self.recorded_requests
            .lock()
            .expect("scripted requests mutex poisoned")
            .clone()
    }
}

#[async_trait]
impl LlmProvider for ScriptedProvider {
    fn model_name(&self) -> &str {
        &self.model
    }

    fn max_output_tokens(&self) -> Option<u64> {
        self.max_output_tokens
    }

    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse> {
        self.recorded_requests
            .lock()
            .expect("scripted requests mutex poisoned")
            .push(req);
        let mut q = self
            .responses
            .lock()
            .expect("scripted responses mutex poisoned");
        q.pop_front().ok_or(LlmError::ScriptExhausted)
    }
}

/// Build deterministic scripted responses for Flow 1 (`pdf -> grid -> word`) inside `workspace` for `input_file`.
pub fn scripted_pdf_grid_word_responses(input_file: &str, workspace: &str) -> Vec<ChatResponse> {
    let ws = std::path::Path::new(workspace);
    let csv_out = ws.join("quote_summary.csv").to_string_lossy().to_string();
    let md_out = ws.join("quote_report.md").to_string_lossy().to_string();

    let parsed_rows: Vec<Value> = std::fs::read_to_string(input_file)
        .ok()
        .map(|content| {
            content
                .lines()
                .filter_map(|line| {
                    let t = line.trim();
                    if t.is_empty()
                        || t.starts_with('#')
                        || t.eq_ignore_ascii_case("item,qty,price")
                    {
                        return None;
                    }
                    let parts: Vec<&str> = t.split(',').map(|s| s.trim()).collect();
                    if parts.len() == 3
                        && let (Ok(qty), Ok(price)) =
                            (parts[1].parse::<f64>(), parts[2].parse::<f64>())
                    {
                        Some(json!({
                            "item": parts[0],
                            "qty": qty,
                            "price": price,
                        }))
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    let rows = if parsed_rows.is_empty() {
        vec![
            json!({ "item": "Server License", "qty": 2, "price": 1500.0 }),
            json!({ "item": "Setup Service", "qty": 1, "price": 800.0 }),
            json!({ "item": "Annual Support", "qty": 3, "price": 300.0 }),
        ]
    } else {
        parsed_rows
    };
    let row_count = rows.len();

    vec![
        ChatResponse {
            content: "Step 1: Extracting table rows from PDF input.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("call_1".to_string()),
                name: "pdf__extract_tables".to_string(),
                arguments: json!({ "path": input_file }),
            }],
            usage: TokenUsage {
                prompt_tokens: 120,
                completion_tokens: 35,
            },
        },
        ChatResponse {
            content: "Step 2: Writing calculated spreadsheet via GridCraft.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("call_2".to_string()),
                name: "grid__write_sheet".to_string(),
                arguments: json!({
                    "output": csv_out,
                    "rows": rows,
                }),
            }],
            usage: TokenUsage {
                prompt_tokens: 180,
                completion_tokens: 55,
            },
        },
        ChatResponse {
            content: "Step 3: Generating executive WordCraft report.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("call_3".to_string()),
                name: "word__write_report".to_string(),
                arguments: json!({
                    "output": md_out,
                    "title": "Bao cao Du toan & Bao gia",
                    "summary": format!("Da tong hop day du {row_count} hang muc tu tai lieu PDF dau vao va tinh toan bang GridCraft."),
                    "table_path": csv_out
                }),
            }],
            usage: TokenUsage {
                prompt_tokens: 220,
                completion_tokens: 60,
            },
        },
        ChatResponse {
            content:
                "Hoan thanh luong PDF -> Grid -> Word. Da tao quote_summary.csv va quote_report.md."
                    .to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage {
                prompt_tokens: 250,
                completion_tokens: 30,
            },
        },
    ]
}

/// Build deterministic scripted responses for Flow 2 (`mail -> board task -> draft -> send approval`).
pub fn scripted_mail_triage_responses(message_json: &Value, workspace: &str) -> Vec<ChatResponse> {
    let from = message_json
        .get("from")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown@example.com");
    let subject = message_json
        .get("subject")
        .and_then(|v| v.as_str())
        .unwrap_or("Không có tiêu đề");
    let body = message_json
        .get("body")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let attachments: Vec<String> = message_json
        .get("attachments")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    let combined = format!("{subject} {body}").to_lowercase();
    let assignee = if combined.contains("báo giá")
        || combined.contains("bao gia")
        || combined.contains("quote")
    {
        "Phòng Kinh doanh – Nguyễn Văn An"
    } else if combined.contains("thanh toán")
        || combined.contains("thanh toan")
        || combined.contains("hóa đơn")
        || combined.contains("hoa don")
        || combined.contains("invoice")
    {
        "Phòng Kế toán – Trần Thị Bình"
    } else if combined.contains("lỗi")
        || combined.contains("loi")
        || combined.contains("sự cố")
        || combined.contains("su co")
        || combined.contains("kỹ thuật")
        || combined.contains("ky thuat")
    {
        "Phòng IT – Lê Minh Cường"
    } else {
        "Trưởng phòng Điều phối"
    };

    let priority = if combined.contains("gấp")
        || combined.contains("khẩn")
        || combined.contains("urgent")
        || combined.contains("cần trước")
    {
        "high"
    } else {
        "normal"
    };

    let due = if combined.contains("2026-12-15") || combined.contains("15/12") {
        Some("2026-12-15")
    } else {
        None
    };

    let draft_out = std::path::Path::new(workspace)
        .join("reply_draft.md")
        .to_string_lossy()
        .to_string();

    let mut task_args = json!({
        "title": format!("Xử lý email: {subject}"),
        "assignee": assignee,
        "priority": priority,
        "summary": format!("Email từ {from}. Nội dung chính: {}", body.chars().take(180).collect::<String>()),
        "attachments": attachments,
    });
    if let Some(d) = due
        && let Some(obj) = task_args.as_object_mut()
    {
        obj.insert("due".to_string(), json!(d));
    }

    let reply_subject = format!("Re: {subject}");
    let reply_body = format!(
        "Kính gửi {from},\n\nChúng tôi đã tiếp nhận yêu cầu \"{subject}\" và chuyển tới {assignee} xử lý theo quy trình.\n\nTrân trọng,\nEnterprise AI Agent"
    );

    vec![
        ChatResponse {
            content: "Bước 1: Tạo thẻ giao việc đề xuất trên Control Board theo Ma trận phân công."
                .to_string(),
            tool_calls: vec![ToolCall {
                id: Some("mail_tc_1".to_string()),
                name: "board__create_task".to_string(),
                arguments: task_args,
            }],
            usage: TokenUsage {
                prompt_tokens: 140,
                completion_tokens: 45,
            },
        },
        ChatResponse {
            content: "Bước 2: Soạn bản nháp email phản hồi trong workspace.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("mail_tc_2".to_string()),
                name: "mail__save_draft".to_string(),
                arguments: json!({
                    "output": draft_out,
                    "to": from,
                    "subject": reply_subject,
                    "body": reply_body,
                }),
            }],
            usage: TokenUsage {
                prompt_tokens: 180,
                completion_tokens: 45,
            },
        },
        ChatResponse {
            content: "Bước 3: Đề xuất gửi email phản hồi (chờ quản lý phê duyệt Tier 3)."
                .to_string(),
            tool_calls: vec![ToolCall {
                id: Some("mail_tc_3".to_string()),
                name: "mail__send".to_string(),
                arguments: json!({
                    "to": from,
                    "subject": reply_subject,
                    "body": reply_body,
                }),
            }],
            usage: TokenUsage {
                prompt_tokens: 210,
                completion_tokens: 40,
            },
        },
        ChatResponse {
            content: "Đã hoàn tất giao việc và gửi email phản hồi sau khi được phê duyệt."
                .to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage {
                prompt_tokens: 240,
                completion_tokens: 25,
            },
        },
    ]
}

pub fn scripted_resume_finish() -> Vec<ChatResponse> {
    vec![ChatResponse {
        content: "Đã hoàn tất tác vụ sau khi phê duyệt.".to_string(),
        tool_calls: Vec::new(),
        usage: TokenUsage {
            prompt_tokens: 50,
            completion_tokens: 15,
        },
    }]
}

pub fn scripted_chat_echo(text: &str) -> Vec<ChatResponse> {
    vec![ChatResponse {
        content: format!(
            "(Chế độ offline) Đã nhận yêu cầu: \"{text}\". Để thực thi bằng AI thật, hãy cấu hình Ollama Cloud / Local Ollama trong phần Cài đặt."
        ),
        tool_calls: Vec::new(),
        usage: TokenUsage {
            prompt_tokens: 30,
            completion_tokens: 30,
        },
    }]
}

/// Deterministic scripted responses for the demo Business MCP (`jira`) flow.
pub fn scripted_business_mcp_responses(prompt: &str) -> Vec<ChatResponse> {
    let summary = if prompt.trim().is_empty() {
        "Yêu cầu mới từ Business MCP Flow".to_string()
    } else {
        prompt
            .lines()
            .next()
            .unwrap_or("Yêu cầu mới")
            .chars()
            .take(80)
            .collect()
    };
    vec![
        ChatResponse {
            content: "Bước 1: Tra cứu các ticket hiện có trên Jira (Tier 1 ReadOnly).".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("biz_tc_1".to_string()),
                name: "jira__search_issues".to_string(),
                arguments: json!({ "query": "" }),
            }],
            usage: TokenUsage {
                prompt_tokens: 90,
                completion_tokens: 25,
            },
        },
        ChatResponse {
            content:
                "Bước 2: Đề xuất tạo ticket Jira mới (Tier 3 ExternalSideEffect - chờ phê duyệt)."
                    .to_string(),
            tool_calls: vec![ToolCall {
                id: Some("biz_tc_2".to_string()),
                name: "jira__create_issue".to_string(),
                arguments: json!({
                    "project": "PROJ",
                    "summary": summary,
                    "assignee": "Nguyễn Văn An",
                    "priority": "high"
                }),
            }],
            usage: TokenUsage {
                prompt_tokens: 130,
                completion_tokens: 35,
            },
        },
        ChatResponse {
            content: "Đã tạo ticket Jira thành công sau khi được quản lý phê duyệt.".to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage {
                prompt_tokens: 160,
                completion_tokens: 20,
            },
        },
    ]
}

/// Build deterministic scripted responses for Flow 3 (`cad-qto`: check standards -> extract quantities -> grid -> markup).
pub fn scripted_cad_qto_responses(input_file: &str, workspace: &str) -> Vec<ChatResponse> {
    let ws = std::path::Path::new(workspace);
    let csv_out = ws
        .join("khoi_luong_du_toan.csv")
        .to_string_lossy()
        .to_string();
    let md_out = ws.join("ban_ve_review.md").to_string_lossy().to_string();

    let price_for = |item: &str| -> f64 {
        match item {
            "DOOR_D900" => 2_500_000.0,
            "WINDOW_W1200" => 1_800_000.0,
            "COLUMN_C400" => 4_200_000.0,
            "WALL_A-WALL_m" => 850_000.0,
            _ => 0.0,
        }
    };

    let mut rows = Vec::new();
    let mut wall_mm = 0.0_f64;
    if let Ok(content) = std::fs::read_to_string(input_file) {
        for raw in content.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (kind, rest) = match line.split_once(char::is_whitespace) {
                Some((k, r)) => (k.trim(), r.trim()),
                None => (line, ""),
            };
            if kind.eq_ignore_ascii_case("BLOCK") {
                let (name, kv_part) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                let mut count = 0.0_f64;
                for tok in kv_part.split_whitespace() {
                    if let Some((k, v)) = tok.split_once('=')
                        && k.eq_ignore_ascii_case("count")
                    {
                        count = v.parse::<f64>().unwrap_or(0.0);
                    }
                }
                let item = name.trim();
                rows.push(json!({
                    "item": item,
                    "qty": count,
                    "price": price_for(item),
                }));
            } else if kind.eq_ignore_ascii_case("LINE") {
                let mut is_wall = false;
                let mut len = 0.0_f64;
                for tok in rest.split_whitespace() {
                    if let Some((k, v)) = tok.split_once('=') {
                        if k.eq_ignore_ascii_case("layer") && v == "A-WALL" {
                            is_wall = true;
                        } else if k.eq_ignore_ascii_case("length_mm") {
                            len = v.parse::<f64>().unwrap_or(0.0);
                        }
                    }
                }
                if is_wall {
                    wall_mm += len;
                }
            }
        }
    }
    if wall_mm > 0.0 {
        rows.push(json!({
            "item": "WALL_A-WALL_m",
            "qty": wall_mm / 1000.0,
            "price": price_for("WALL_A-WALL_m"),
        }));
    }
    if rows.is_empty() {
        rows.push(json!({
            "item": "DOOR_D900",
            "qty": 6.0,
            "price": price_for("DOOR_D900"),
        }));
    }

    vec![
        ChatResponse {
            content: "Bước 1: Kiểm tra tiêu chuẩn bản vẽ CAD.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("cad_tc_1".to_string()),
                name: "cad__check_drawing_standards".to_string(),
                arguments: json!({ "path": input_file }),
            }],
            usage: TokenUsage {
                prompt_tokens: 100,
                completion_tokens: 30,
            },
        },
        ChatResponse {
            content: "Bước 2: Bóc tách khối lượng từ bản vẽ CAD.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("cad_tc_2".to_string()),
                name: "cad__extract_quantities".to_string(),
                arguments: json!({ "path": input_file }),
            }],
            usage: TokenUsage {
                prompt_tokens: 140,
                completion_tokens: 30,
            },
        },
        ChatResponse {
            content: "Bước 3: Lập bảng tính khối lượng và đơn giá bằng GridCraft.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("cad_tc_3".to_string()),
                name: "grid__write_sheet".to_string(),
                arguments: json!({
                    "output": csv_out,
                    "rows": rows,
                }),
            }],
            usage: TokenUsage {
                prompt_tokens: 180,
                completion_tokens: 60,
            },
        },
        ChatResponse {
            content: "Bước 4: Xuất biên bản kiểm tra bản vẽ ra Markdown.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("cad_tc_4".to_string()),
                name: "cad__write_markup".to_string(),
                arguments: json!({
                    "path": input_file,
                    "output": md_out,
                }),
            }],
            usage: TokenUsage {
                prompt_tokens: 210,
                completion_tokens: 40,
            },
        },
        ChatResponse {
            content: "Hoàn thành kiểm tra bản vẽ và bóc tách khối lượng. Đã xuất khoi_luong_du_toan.csv và ban_ve_review.md.".to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage {
                prompt_tokens: 240,
                completion_tokens: 30,
            },
        },
    ]
}

/// Build deterministic scripted responses for Flow 4 (`media-brief-review`).
pub fn scripted_media_brief_responses(input_file: &str, workspace: &str) -> Vec<ChatResponse> {
    let ws = std::path::Path::new(workspace);
    let b1080 = ws
        .join("banner_1080x1080.svg")
        .to_string_lossy()
        .to_string();
    let b1200 = ws.join("banner_1200x628.svg").to_string_lossy().to_string();
    let b1080v = ws
        .join("banner_1080x1920.svg")
        .to_string_lossy()
        .to_string();
    let srt_out = ws.join("teaser_15s.srt").to_string_lossy().to_string();
    let story_out = ws.join("storyboard.md").to_string_lossy().to_string();
    let deck_out = ws.join("review_deck.md").to_string_lossy().to_string();

    let mut headline = "Tet Sum Vay - Uu dai 30%".to_string();
    let mut subline = "Ap dung toan quoc den 15/02/2027".to_string();
    let mut client_email = "marketing@abc.example".to_string();
    let mut vo_parts = vec![
        "Tet nay, sum vay tron ven".to_string(),
        "Uu dai 30% cho moi don hang".to_string(),
        "Mua ngay tai ABC".to_string(),
    ];

    if let Ok(content) = std::fs::read_to_string(input_file) {
        for raw in content.lines() {
            let line = raw.trim();
            if let Some(v) = line.strip_prefix("Headline:") {
                let t = v.trim();
                if !t.is_empty() {
                    headline = t.to_string();
                }
            } else if let Some(v) = line.strip_prefix("Subline:") {
                let t = v.trim();
                if !t.is_empty() {
                    subline = t.to_string();
                }
            } else if let Some(v) = line.strip_prefix("ClientEmail:") {
                let t = v.trim();
                if !t.is_empty() {
                    client_email = t.to_string();
                }
            } else if let Some(v) = line.strip_prefix("VO:") {
                let parsed: Vec<String> = v
                    .split('|')
                    .map(|s| s.trim().chars().take(42).collect::<String>())
                    .filter(|s| !s.is_empty())
                    .collect();
                if !parsed.is_empty() {
                    vo_parts = parsed;
                }
            }
        }
    }

    let cue_text = |idx: usize, fallback: &str| -> String {
        vo_parts
            .get(idx)
            .map(String::as_str)
            .unwrap_or(fallback)
            .chars()
            .take(42)
            .collect()
    };
    let c0 = cue_text(0, "Tet nay, sum vay tron ven");
    let c1 = cue_text(1, "Uu dai 30% cho moi don hang");
    let c2 = cue_text(2, "Mua ngay tai ABC");

    vec![
        ChatResponse {
            content: "Bước 1: Tạo banner SVG 1080x1080 chuẩn màu thương hiệu (#C8102E / #FFD100)."
                .to_string(),
            tool_calls: vec![ToolCall {
                id: Some("med_tc_1".to_string()),
                name: "vector__create_banner".to_string(),
                arguments: json!({
                    "output": b1080,
                    "width": 1080,
                    "height": 1080,
                    "background": "#C8102E",
                    "accent": "#FFD100",
                    "headline": headline,
                    "subline": subline,
                }),
            }],
            usage: TokenUsage {
                prompt_tokens: 110,
                completion_tokens: 45,
            },
        },
        ChatResponse {
            content: "Bước 2: Resize banner sang kích thước 1200x628.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("med_tc_2".to_string()),
                name: "photo__resize_image".to_string(),
                arguments: json!({
                    "path": b1080,
                    "output": b1200,
                    "width": 1200,
                    "height": 628,
                }),
            }],
            usage: TokenUsage {
                prompt_tokens: 140,
                completion_tokens: 35,
            },
        },
        ChatResponse {
            content: "Bước 3: Resize banner sang kích thước 1080x1920.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("med_tc_3".to_string()),
                name: "photo__resize_image".to_string(),
                arguments: json!({
                    "path": b1080,
                    "output": b1080v,
                    "width": 1080,
                    "height": 1920,
                }),
            }],
            usage: TokenUsage {
                prompt_tokens: 160,
                completion_tokens: 35,
            },
        },
        ChatResponse {
            content: "Bước 4: Tạo file phụ đề teaser_15s.srt.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("med_tc_4".to_string()),
                name: "film__add_subtitles".to_string(),
                arguments: json!({
                    "output": srt_out,
                    "cues": [
                        { "start_s": 0.0, "end_s": 5.0, "text": c0 },
                        { "start_s": 5.0, "end_s": 10.0, "text": c1 },
                        { "start_s": 10.0, "end_s": 15.0, "text": c2 },
                    ],
                }),
            }],
            usage: TokenUsage {
                prompt_tokens: 185,
                completion_tokens: 55,
            },
        },
        ChatResponse {
            content: "Bước 5: Tạo storyboard.md cho video teaser.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("med_tc_5".to_string()),
                name: "film__generate_storyboard".to_string(),
                arguments: json!({
                    "output": story_out,
                    "title": headline,
                    "shots": [
                        { "shot": "S1", "duration_s": 5, "description": c0 },
                        { "shot": "S2", "duration_s": 5, "description": c1 },
                        { "shot": "S3", "duration_s": 5, "description": c2 },
                    ],
                }),
            }],
            usage: TokenUsage {
                prompt_tokens: 210,
                completion_tokens: 55,
            },
        },
        ChatResponse {
            content: "Bước 6: Tạo review_deck.md tổng hợp tài nguyên trình duyệt.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("med_tc_6".to_string()),
                name: "deck__create_deck".to_string(),
                arguments: json!({
                    "output": deck_out,
                    "title": format!("Trinh duyet chien dich: {headline}"),
                    "slides": [
                        {
                            "title": "Thong diep chinh",
                            "bullets": [headline, subline],
                        },
                        {
                            "title": "Tai nguyen da xuat",
                            "bullets": [
                                "Banner SVG: 1080x1080, 1200x628, 1080x1920",
                                "Video Teaser: teaser_15s.srt va storyboard.md",
                            ],
                        },
                    ],
                }),
            }],
            usage: TokenUsage {
                prompt_tokens: 240,
                completion_tokens: 60,
            },
        },
        ChatResponse {
            content: "Bước 7: Đề xuất gửi email bộ tài nguyên cho khách hàng (chờ duyệt Tier 3)."
                .to_string(),
            tool_calls: vec![ToolCall {
                id: Some("med_tc_7".to_string()),
                name: "mail__send".to_string(),
                arguments: json!({
                    "to": client_email,
                    "subject": format!("Trinh duyet tai nguyen thiet ke: {headline}"),
                    "body": format!("Kinh gui Quy khach,\n\nGui kem bo tai nguyen chien dich {headline} ({subline}): 3 banner SVG, phu de SRT, storyboard va deck trinh duyet.\n"),
                }),
            }],
            usage: TokenUsage {
                prompt_tokens: 270,
                completion_tokens: 50,
            },
        },
        ChatResponse {
            content: "Đã hoàn tất xử lý tài nguyên media và gửi email trình duyệt cho khách hàng."
                .to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage {
                prompt_tokens: 300,
                completion_tokens: 25,
            },
        },
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderPingResult {
    pub model: String,
    pub reply: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCapabilities {
    pub model: String,
    pub supports_vision: bool,
    pub supports_tools: bool,
    pub capabilities: Vec<String>,
    pub source: String,
}

pub fn infer_vision_support(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    if lower.contains("gpt-oss")
        || lower.contains("deepseek-r1")
        || lower.contains("llama3.2")
        || lower.contains("llama3.1")
        || (lower.contains("qwen2.5") && !lower.contains("vl"))
    {
        return false;
    }
    lower.contains("vl")
        || lower.contains("vision")
        || lower.contains("llava")
        || lower.contains("minicpm-v")
        || lower.contains("pixtral")
        || lower.contains("gemma4")
        || lower.contains("gemma3")
        || lower.contains("kimi-k3")
        || lower.contains("glm-5")
        || lower.contains("mistral-large-4")
        || lower.contains("deepseek-v4")
        || lower.contains("mimo-v2.6")
        || lower.contains("minimax-m3")
        || lower.contains("gpt-4o")
        || lower.contains("claude-3")
        || lower.contains("gemini")
}

pub fn is_image_unsupported_error(err: &LlmError) -> bool {
    match err {
        LlmError::Api {
            status: 400 | 422,
            body,
        } => {
            let lower = body.to_ascii_lowercase();
            lower.contains("does not support image")
                || lower.contains("image input")
                || lower.contains("not support image")
                || lower.contains("vision is not supported")
                || lower.contains("multimodal")
        }
        _ => false,
    }
}

pub fn is_context_length_status_and_body(status: u16, body: &str) -> bool {
    if !matches!(status, 400 | 413 | 422) {
        return false;
    }
    let lower = body.to_ascii_lowercase();
    [
        "prompt too long",
        "prompt is too long",
        "exceeded max context",
        "maximum context length",
        "context length exceeded",
        "context_length_exceeded",
        "exceeds the context",
        "exceeds the available context",
        "too many tokens",
        "token limit",
        "input is too long",
        "request too large",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

pub fn is_context_length_error(err: &LlmError) -> bool {
    match err {
        LlmError::PayloadTooLarge { .. } => true,
        LlmError::Api { status, body } => is_context_length_status_and_body(*status, body),
        _ => false,
    }
}

pub async fn probe_ollama_model_capabilities(
    base_url: &str,
    model: &str,
    api_key: Option<&str>,
) -> ModelCapabilities {
    let model_trimmed = model.trim().to_string();
    let base = base_url
        .trim()
        .trim_end_matches('/')
        .trim_end_matches("/api");
    let url = format!("{base}/api/show");

    let fallback = || ModelCapabilities {
        model: model_trimmed.clone(),
        supports_vision: infer_vision_support(&model_trimmed),
        supports_tools: true,
        capabilities: Vec::new(),
        source: "heuristic".to_string(),
    };

    if base.is_empty() || model_trimmed.is_empty() {
        return fallback();
    }

    let client = shared_http_client_for_url(base);
    let mut req = client
        .post(&url)
        .timeout(Duration::from_secs(8))
        .json(&json!({ "model": model_trimmed }));
    if let Some(key) = api_key.map(str::trim).filter(|k| !k.is_empty()) {
        req = req.bearer_auth(key);
    }

    let Ok(resp) = req.send().await else {
        return fallback();
    };
    if !resp.status().is_success() {
        return fallback();
    }
    let Ok(json) = resp.json::<Value>().await else {
        return fallback();
    };
    let caps: Vec<String> = json
        .get("capabilities")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    if caps.is_empty() {
        return fallback();
    }

    let supports_vision = caps.iter().any(|c| c.eq_ignore_ascii_case("vision"));
    let supports_tools = caps.iter().any(|c| c.eq_ignore_ascii_case("tools"));
    ModelCapabilities {
        model: model_trimmed,
        supports_vision,
        supports_tools,
        capabilities: caps,
        source: "ollama_api".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ollama_response_with_tool_calls() {
        let sample = r#"{
            "model": "gpt-oss:120b",
            "message": {
                "role": "assistant",
                "content": "Calling extract",
                "tool_calls": [
                    {
                        "id": "tc_1",
                        "function": {
                            "name": "pdf__extract_tables",
                            "arguments": {
                                "path": "quote.pdf"
                            }
                        }
                    }
                ]
            },
            "done": true,
            "prompt_eval_count": 42,
            "eval_count": 15
        }"#;

        let parsed = parse_ollama_response(sample).unwrap();
        assert_eq!(parsed.content, "Calling extract");
        assert_eq!(parsed.tool_calls.len(), 1);
        assert_eq!(parsed.tool_calls[0].name, "pdf__extract_tables");
        assert_eq!(parsed.tool_calls[0].arguments["path"], "quote.pdf");
        assert_eq!(parsed.usage.prompt_tokens, 42);
        assert_eq!(parsed.usage.completion_tokens, 15);
    }

    #[test]
    fn ollama_payload_preserves_tool_call_ids_and_deduplicates_images() {
        let mut tool_msg = Message::tool_result("word__save", Some("call_99".into()), "ok");
        tool_msg.images = vec!["img_b64".into()];
        let msgs = vec![
            Message::assistant(
                "",
                vec![ToolCall {
                    id: Some("call_99".into()),
                    name: "word__save".into(),
                    arguments: json!({ "path": "a.docx" }),
                }],
            ),
            tool_msg,
        ];
        let payload = build_ollama_payload("qwen3", &msgs, &[]);
        assert_eq!(payload["messages"][0]["tool_calls"][0]["id"], "call_99");
        assert_eq!(payload["messages"][1]["tool_call_id"], "call_99");
        assert_eq!(payload["messages"][1]["tool_name"], "word__save");
        assert_eq!(payload["messages"][1]["images"][0], "img_b64");
    }

    #[test]
    fn parses_malformed_string_args_null_args_and_inline_tool_calls() {
        let sample = r#"{
            "message": {
                "role": "assistant",
                "content": "",
                "tool_calls": [
                    {
                        "id": "tc_fenced",
                        "function": {
                            "name": "grid__write_range",
                            "arguments": "```json\n{\"sheet\": \"Sheet1\",}\n```"
                        }
                    },
                    {
                        "id": "tc_null",
                        "function": {
                            "name": "word__inspect_document",
                            "arguments": null
                        }
                    },
                    {
                        "id": "tc_bad",
                        "function": {
                            "name": "note__write",
                            "arguments": "not valid json"
                        }
                    }
                ]
            }
        }"#;
        let parsed = parse_ollama_response(sample).unwrap();
        assert_eq!(parsed.tool_calls[0].arguments, json!({"sheet": "Sheet1"}));
        assert_eq!(parsed.tool_calls[1].arguments, json!({}));
        assert_eq!(
            parsed.tool_calls[2].arguments,
            json!({"_raw_arguments": "not valid json"})
        );

        let inline_sample = r#"{
            "message": {
                "role": "assistant",
                "content": "Đang mở tài liệu.\n<tool_call>{\"name\": \"pdf__doc_open\", \"arguments\": {\"path\": \"a.pdf\",}}</tool_call>"
            },
            "prompt_eval_count": 10,
            "eval_count": 8
        }"#;
        let inline_parsed = parse_ollama_response(inline_sample).unwrap();
        assert_eq!(inline_parsed.content, "Đang mở tài liệu.");
        assert_eq!(inline_parsed.tool_calls.len(), 1);
        assert_eq!(inline_parsed.tool_calls[0].name, "pdf__doc_open");
        assert_eq!(inline_parsed.tool_calls[0].arguments["path"], "a.pdf");
    }

    #[test]
    fn openai_compatible_payload_and_response_roundtrip() {
        let msgs = vec![
            Message::system("Sys"),
            Message::user_with_images("Look", vec!["AAAA".to_string()]),
            Message::assistant(
                "",
                vec![ToolCall {
                    id: Some("call_abc".into()),
                    name: "grid__read".into(),
                    arguments: json!({"range": "A1:B2"}),
                }],
            ),
            Message::tool_result("grid__read", Some("call_abc".into()), "42"),
        ];
        let payload = build_openai_payload("gpt-4o-mini", &msgs, &[]);
        assert_eq!(payload["messages"][1]["content"][1]["type"], "image_url");
        assert_eq!(payload["messages"][2]["tool_calls"][0]["id"], "call_abc");
        assert_eq!(payload["messages"][3]["tool_call_id"], "call_abc");

        let raw = r#"{
            "choices": [{
                "message": {
                    "content": null,
                    "tool_calls": [{
                        "id": "call_xyz",
                        "type": "function",
                        "function": {
                            "name": "word__save_document",
                            "arguments": "{\"path\": \"out.docx\"}"
                        }
                    }]
                }
            }],
            "usage": { "prompt_tokens": 111, "completion_tokens": 22 }
        }"#;
        let parsed = parse_openai_response(raw).unwrap();
        assert_eq!(parsed.tool_calls.len(), 1);
        assert_eq!(parsed.tool_calls[0].id.as_deref(), Some("call_xyz"));
        assert_eq!(parsed.tool_calls[0].arguments["path"], "out.docx");
        assert_eq!(parsed.usage.prompt_tokens, 111);
        assert_eq!(parsed.usage.completion_tokens, 22);
    }

    #[tokio::test]
    async fn retries_transient_429_and_503_then_succeeds_and_streams() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            for attempt in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let resp = match attempt {
                    0 => "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 4\r\n\r\nbusy"
                        .to_string(),
                    1 => "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\n\r\ndown"
                        .to_string(),
                    _ => {
                        let body = r#"{"message":{"role":"assistant","content":"Xin chao"},"prompt_eval_count":15,"eval_count":4}"#;
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    }
                };
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let cfg = LlmConfig {
            provider: "openai_compatible".to_string(),
            base_url: format!("http://{addr}"),
            model: "local-test".to_string(),
            timeout_secs: 5,
            models: Vec::new(),
            fast_model: None,
        };
        let ollama = OllamaProvider::from_config(&cfg, None)
            .unwrap()
            .with_retry_policy(2, 10);
        let resp = ollama
            .chat(ChatRequest {
                messages: vec![Message::user("hi")],
                tools: Vec::new(),
            })
            .await
            .unwrap();
        assert_eq!(resp.content, "Xin chao");
        assert_eq!(resp.usage.prompt_tokens, 15);
        server.await.unwrap();

        // Also verify OpenAiCompatibleProvider fails fast on 400 without retrying
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let server2 = tokio::spawn(async move {
            let (mut sock, _) = listener2.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await;
            let resp = "HTTP/1.1 400 Bad Request\r\nContent-Length: 11\r\n\r\nbad request";
            sock.write_all(resp.as_bytes()).await.unwrap();
        });
        let cfg2 = LlmConfig {
            provider: "openai".to_string(),
            base_url: format!("http://{addr2}"),
            model: "gpt-4o-mini".to_string(),
            timeout_secs: 5,
            models: Vec::new(),
            fast_model: None,
        };
        let openai = OpenAiCompatibleProvider::from_config(&cfg2, Some("sk-test".into()))
            .unwrap()
            .with_retry_policy(2, 10);
        let err = openai
            .chat(ChatRequest {
                messages: vec![Message::user("hi")],
                tools: Vec::new(),
            })
            .await
            .unwrap_err();
        assert!(matches!(err, LlmError::Api { status: 400, .. }));
        server2.await.unwrap();

        // Verify payload size guard
        let huge = Message::user("x".repeat(MAX_REQUEST_PAYLOAD_BYTES + 1024));
        let err_big = openai
            .chat(ChatRequest {
                messages: vec![huge],
                tools: Vec::new(),
            })
            .await
            .unwrap_err();
        assert!(matches!(err_big, LlmError::PayloadTooLarge { .. }));
    }

    #[tokio::test]
    async fn ollama_cloud_live_smoke() {
        let Ok(key) = std::env::var("OLLAMA_API_KEY") else {
            eprintln!("skipped: OLLAMA_API_KEY not set");
            return;
        };
        if key.trim().is_empty() {
            eprintln!("skipped: OLLAMA_API_KEY is empty");
            return;
        }
        let cfg = LlmConfig::default();
        let provider = OllamaProvider::from_config(&cfg, Some(key)).unwrap();
        let resp = provider
            .chat(ChatRequest {
                messages: vec![Message::user("Reply with single word: OK")],
                tools: Vec::new(),
            })
            .await
            .expect("Ollama Cloud live ping should succeed when key is valid");
        assert!(!resp.content.is_empty());
    }

    #[test]
    fn vision_support_heuristic_and_error_classifier() {
        assert!(!infer_vision_support("gpt-oss:120b"));
        assert!(!infer_vision_support("llama3.2"));
        assert!(!infer_vision_support("qwen2.5:14b"));
        assert!(infer_vision_support("gemma4:31b"));
        assert!(infer_vision_support("qwen2.5vl:7b"));
        assert!(infer_vision_support("kimi-k3"));
        assert!(infer_vision_support("glm-5.4"));
        assert!(infer_vision_support("mistral-large-4"));
        assert!(infer_vision_support("deepseek-v4.1-flash"));

        let img_err = LlmError::Api {
            status: 400,
            body: r#"{"error":"this model does not support image input (ref: 123)"}"#.to_string(),
        };
        assert!(is_image_unsupported_error(&img_err));

        let other_err = LlmError::Api {
            status: 500,
            body: "internal error".to_string(),
        };
        assert!(!is_image_unsupported_error(&other_err));
    }

    #[test]
    fn context_length_error_classifier() {
        let ollama_err = LlmError::Api {
            status: 400,
            body: r#"{"error":"prompt too long; exceeded max context length by at least 1 tokens (ref: 79eb3d4b-0447-44be-bc5f-992648c69c5b)"}"#.to_string(),
        };
        assert!(is_context_length_error(&ollama_err));

        let openai_err = LlmError::Api {
            status: 400,
            body: r#"{"error":{"message":"This model's maximum context length is 32768 tokens.","code":"context_length_exceeded"}}"#.to_string(),
        };
        assert!(is_context_length_error(&openai_err));

        let anthropic_err = LlmError::Api {
            status: 400,
            body: r#"{"type":"error","error":{"message":"prompt is too long: 210000 tokens > 200000 maximum"}}"#.to_string(),
        };
        assert!(is_context_length_error(&anthropic_err));

        let payload_err = LlmError::PayloadTooLarge {
            size_bytes: 9_000_000,
            max_bytes: 8_000_000,
        };
        assert!(is_context_length_error(&payload_err));

        let bad_req = LlmError::Api {
            status: 400,
            body: r#"{"error":"invalid JSON schema in tool call"}"#.to_string(),
        };
        assert!(!is_context_length_error(&bad_req));

        let server_err = LlmError::Api {
            status: 500,
            body: "prompt too long".to_string(),
        };
        assert!(!is_context_length_error(&server_err));
    }

    #[test]
    fn payloads_cap_output_tokens_by_default_and_support_override() {
        let msgs = vec![Message::user("hello")];

        let ollama_standard = build_ollama_payload("llama3.2", &msgs, &[]);
        assert_eq!(
            ollama_standard["options"]["num_predict"],
            DEFAULT_MAX_OUTPUT_TOKENS
        );
        assert_eq!(DEFAULT_MAX_OUTPUT_TOKENS, 16_384);

        let ollama_reasoning = build_ollama_payload("deepseek-v4.1-flash", &msgs, &[]);
        assert_eq!(
            ollama_reasoning["options"]["num_predict"],
            REASONING_MAX_OUTPUT_TOKENS
        );
        assert_eq!(REASONING_MAX_OUTPUT_TOKENS, 32_768);

        let qwen3_reasoning = build_ollama_payload("qwen3:32b", &msgs, &[]);
        assert_eq!(
            qwen3_reasoning["options"]["num_predict"],
            REASONING_MAX_OUTPUT_TOKENS
        );

        let r1_reasoning = build_ollama_payload("deepseek-r1:14b", &msgs, &[]);
        assert_eq!(
            r1_reasoning["options"]["num_predict"],
            REASONING_MAX_OUTPUT_TOKENS
        );

        let ollama_unbounded =
            build_ollama_payload_with_options("deepseek-v4.1-flash", &msgs, &[], None);
        assert!(ollama_unbounded.get("options").is_none());

        let openai_default = build_openai_payload("gpt-4o-mini", &msgs, &[]);
        assert_eq!(openai_default["max_tokens"], DEFAULT_MAX_OUTPUT_TOKENS);
        assert!(openai_default.get("max_completion_tokens").is_none());

        let o3_payload = build_openai_payload_with_options("o3-mini", &msgs, &[], Some(4096));
        assert_eq!(o3_payload["max_completion_tokens"], 4096);
        assert!(o3_payload.get("max_tokens").is_none());
    }

    #[test]
    fn reasoning_model_and_thinking_saturation_detection() {
        assert!(is_reasoning_model("deepseek-v4.1-flash"));
        assert!(is_reasoning_model("deepseek-v4.1-671b"));
        assert!(is_reasoning_model("qwen3:32b"));
        assert!(is_reasoning_model("deepseek-r1:70b"));
        assert!(is_reasoning_model("r1"));
        assert!(is_reasoning_model("o3-mini"));
        assert!(!is_reasoning_model("gemma4:31b"));
        assert!(!is_reasoning_model("gpt-4o-mini"));
        assert!(!is_reasoning_model("llama3.2"));

        let reasoning_cfg = LlmConfig {
            provider: "ollama".to_string(),
            base_url: "http://127.0.0.1:11434".to_string(),
            model: "deepseek-v4.1-flash".to_string(),
            timeout_secs: 30,
            models: Vec::new(),
            fast_model: None,
        };
        let provider = OllamaProvider::from_config(&reasoning_cfg, None).unwrap();
        assert_eq!(provider.max_output_tokens(), Some(REASONING_MAX_OUTPUT_TOKENS));

        let empty_saturated = ChatResponse {
            content: "   ".to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage {
                prompt_tokens: 500,
                completion_tokens: REASONING_MAX_OUTPUT_TOKENS,
            },
        };
        assert!(is_thinking_saturated(
            &empty_saturated,
            provider.max_output_tokens()
        ));
        // Power-of-two >= 4096 completion tokens must still detect thinking saturation
        // even when max_output_tokens is None or Some(0).
        assert!(is_thinking_saturated(&empty_saturated, None));
        assert!(is_thinking_saturated(&empty_saturated, Some(0)));

        let empty_below_cap = ChatResponse {
            content: String::new(),
            tool_calls: Vec::new(),
            usage: TokenUsage {
                prompt_tokens: 500,
                completion_tokens: 120,
            },
        };
        assert!(!is_thinking_saturated(&empty_below_cap, None));
        assert!(!is_thinking_saturated(
            &empty_below_cap,
            provider.max_output_tokens()
        ));

        // Verify prefix-matched reasoning cap models and strict host-based local URL check.
        assert!(uses_max_completion_tokens("openai/o3-mini"));
        assert!(uses_max_completion_tokens("openai/gpt-5"));
        assert!(!is_local_url("https://evil.com/localhost"));
        assert!(!is_local_url("https://localhost.evil.com/v1"));
        assert!(is_local_url("http://localhost:11434"));
        assert!(is_local_url("http://127.0.0.1:8080/v1"));
        assert!(is_local_url("http://[::1]:8080/v1"));

        let non_empty_content = ChatResponse {
            content: "Final answer".to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage {
                prompt_tokens: 500,
                completion_tokens: REASONING_MAX_OUTPUT_TOKENS,
            },
        };
        assert!(!is_thinking_saturated(
            &non_empty_content,
            provider.max_output_tokens()
        ));

        let scripted = ScriptedProvider::new(Vec::new()).with_max_output_tokens(Some(4096));
        assert_eq!(scripted.max_output_tokens(), Some(4096));

        let empty_server_capped = ChatResponse {
            content: String::new(),
            tool_calls: Vec::new(),
            usage: TokenUsage {
                prompt_tokens: 500,
                completion_tokens: 8192,
            },
        };
        assert!(is_thinking_saturated_with_reason(
            &empty_server_capped,
            Some(16384),
            None
        ));

        let empty_finish_length = ChatResponse {
            content: String::new(),
            tool_calls: Vec::new(),
            usage: TokenUsage {
                prompt_tokens: 500,
                completion_tokens: 512,
            },
        };
        assert!(is_thinking_saturated_with_reason(
            &empty_finish_length,
            None,
            Some("length")
        ));
    }

    #[test]
    fn payloads_compact_tool_schemas_and_omit_empty_optional_fields() {
        let tools = vec![ToolSpec {
            name: "word__new_document".to_string(),
            description: "   ".to_string(),
            input_schema: json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "$id": "https://example.com/schema.json",
                "title": "NewDocumentArgs",
                "type": "object",
                "required": [],
                "properties": {
                    "template": {
                        "type": "string",
                        "description": "",
                        "default": null,
                        "examples": ["blank"]
                    }
                }
            }),
        }];

        let mut tool_msg = Message::tool_result("", Some("call_1".into()), "ok");
        tool_msg.tool_name = Some("".to_string());
        let msgs = vec![tool_msg];

        let ollama = build_ollama_payload("qwen3", &msgs, &tools);
        let fn_def = &ollama["tools"][0]["function"];
        assert!(fn_def.get("description").is_none());
        let params = &fn_def["parameters"];
        assert!(params.get("$schema").is_none());
        assert!(params.get("$id").is_none());
        assert!(params.get("title").is_none());
        assert!(params.get("required").is_none());
        assert!(params["properties"]["template"].get("description").is_none());
        assert!(params["properties"]["template"].get("default").is_none());
        assert!(params["properties"]["template"].get("examples").is_none());
        assert!(ollama["messages"][0].get("tool_name").is_none());

        let openai = build_openai_payload("gpt-4o-mini", &msgs, &tools);
        assert!(openai["tools"][0]["function"].get("description").is_none());
        assert!(openai["tools"][0]["function"]["parameters"].get("$schema").is_none());
        assert!(openai["messages"][0].get("name").is_none());
    }

    #[test]
    fn recovers_inline_tool_calls_from_thinking_and_reasoning_when_content_empty() {
        let ollama_with_thinking_tc = r#"{
            "message": {
                "role": "assistant",
                "content": "",
                "thinking": "Need to inspect directory.\n<tool_call>{\"name\": \"file__list_dir\", \"arguments\": {\"path\": \"D:/work\",}}</tool_call>"
            },
            "prompt_eval_count": 20,
            "eval_count": 12
        }"#;
        let parsed = parse_ollama_response(ollama_with_thinking_tc).unwrap();
        assert!(parsed.content.is_empty());
        assert_eq!(parsed.tool_calls.len(), 1);
        assert_eq!(parsed.tool_calls[0].name, "file__list_dir");
        assert_eq!(parsed.tool_calls[0].arguments, json!({"path": "D:/work"}));

        let ollama_plain_thinking = r#"{
            "message": {
                "role": "assistant",
                "content": "   ",
                "thinking": "I am just pondering without calling any tool."
            }
        }"#;
        let plain_parsed = parse_ollama_response(ollama_plain_thinking).unwrap();
        assert!(plain_parsed.content.trim().is_empty());
        assert!(plain_parsed.tool_calls.is_empty());

        let ndjson_with_thinking_tc = [
            r#"{"message":{"role":"assistant","content":"","thinking":"Checking...\n<tool_call>{\"name\":\"cad__find_text\","},"done":false}"#,
            r#"{"message":{"role":"assistant","content":"","thinking":"\"arguments\":{\"query\":\"bolt\"}}</tool_call>"},"done":true,"prompt_eval_count":30,"eval_count":15}"#,
        ]
        .join("\n");
        let streamed_chunks = std::sync::Mutex::new(Vec::<String>::new());
        let stream_parsed = parse_ollama_ndjson_stream(
            &ndjson_with_thinking_tc,
            Some(&|chunk| {
                streamed_chunks.lock().unwrap().push(chunk.to_string());
            }),
        )
        .unwrap();
        assert!(streamed_chunks.lock().unwrap().is_empty());
        assert!(stream_parsed.content.is_empty());
        assert_eq!(stream_parsed.tool_calls.len(), 1);
        assert_eq!(stream_parsed.tool_calls[0].name, "cad__find_text");
        assert_eq!(
            stream_parsed.tool_calls[0].arguments,
            json!({"query": "bolt"})
        );
        assert_eq!(stream_parsed.usage.prompt_tokens, 30);
        assert_eq!(stream_parsed.usage.completion_tokens, 15);

        let ndjson_plain_thinking =
            r#"{"message":{"role":"assistant","content":"","thinking":"Just thinking."},"done":true}"#;
        let stream_plain = parse_ollama_ndjson_stream(ndjson_plain_thinking, None).unwrap();
        assert!(stream_plain.content.is_empty());
        assert!(stream_plain.tool_calls.is_empty());

        let openai_with_reasoning_tc = r#"{
            "choices": [{
                "message": {
                    "content": "",
                    "reasoning_content": "Let me write the file.\n<tool_call>{\"name\": \"file__write_text\", \"arguments\": {\"path\": \"out.md\", \"content\": \"ok\"}}</tool_call>"
                }
            }],
            "usage": { "prompt_tokens": 50, "completion_tokens": 18 }
        }"#;
        let openai_parsed = parse_openai_response(openai_with_reasoning_tc).unwrap();
        assert!(openai_parsed.content.is_empty());
        assert_eq!(openai_parsed.tool_calls.len(), 1);
        assert_eq!(openai_parsed.tool_calls[0].name, "file__write_text");
        assert_eq!(openai_parsed.tool_calls[0].arguments["path"], "out.md");

        let openai_plain_reasoning = r#"{
            "choices": [{
                "message": {
                    "content": null,
                    "reasoning": "Plain reasoning only."
                }
            }]
        }"#;
        let openai_plain = parse_openai_response(openai_plain_reasoning).unwrap();
        assert!(openai_plain.content.is_empty());
        assert!(openai_plain.tool_calls.is_empty());
    }

    #[test]
    fn effective_max_output_tokens_covers_all_reasoning_and_standard_models() {
        let reasoning_models = [
            "deepseek-v4.1-flash",
            "deepseek-r1:70b",
            "qwq:32b",
            "qwen3:32b",
            "o1-mini",
            "o3-mini",
            "o4-mini",
            "openai/o3",
            "gpt-oss:120b",
            "gemini-2.5-pro",
            "gemini-2.5-flash",
            "glm-4.5",
            "glm-5.4",
            "kimi-k2-thinking",
            "minimax-m1",
        ];
        for m in reasoning_models {
            assert_eq!(
                effective_max_output_tokens(m),
                REASONING_MAX_OUTPUT_TOKENS as usize,
                "expected 32768 for reasoning model `{m}`"
            );
        }

        let standard_models = ["gpt-4o", "claude-sonnet-4", "gemma4:31b", "llama3.3:70b"];
        for m in standard_models {
            assert_eq!(
                effective_max_output_tokens(m),
                DEFAULT_MAX_OUTPUT_TOKENS as usize,
                "expected 16384 for standard model `{m}`"
            );
        }
    }

    #[test]
    fn openai_payload_matches_synthesized_tool_call_ids_without_off_by_one() {
        let msgs = vec![
            Message::user("Run two tools"),
            Message {
                role: MessageRole::Assistant,
                content: String::new(),
                tool_calls: vec![
                    ToolCall {
                        id: None,
                        name: "file__list_dir".to_string(),
                        arguments: json!({"path": "."}),
                    },
                    ToolCall {
                        id: None,
                        name: "file__inspect".to_string(),
                        arguments: json!({"path": "a.txt"}),
                    },
                ],
                tool_name: None,
                tool_call_id: None,
                images: Vec::new(),
            },
            Message::tool_result("file__list_dir", None, "[\"a.txt\"]"),
            Message::tool_result("file__inspect", None, "{\"size\": 10}"),
        ];

        let payload = build_openai_payload("gpt-4o", &msgs, &[]);
        let asst_id_0 = payload["messages"][1]["tool_calls"][0]["id"]
            .as_str()
            .unwrap();
        let asst_id_1 = payload["messages"][1]["tool_calls"][1]["id"]
            .as_str()
            .unwrap();
        let tool_id_0 = payload["messages"][2]["tool_call_id"].as_str().unwrap();
        let tool_id_1 = payload["messages"][3]["tool_call_id"].as_str().unwrap();

        assert_eq!(asst_id_0, "call_1_0");
        assert_eq!(asst_id_1, "call_1_1");
        assert_eq!(tool_id_0, asst_id_0);
        assert_eq!(tool_id_1, asst_id_1);
    }

    #[tokio::test]
    async fn ollama_and_openai_compatible_stream_chunks_incrementally() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        // 1) Ollama NDJSON incremental streaming: first chunk arrives before second is flushed
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx_continue, rx_continue) = tokio::sync::oneshot::channel::<()>();
        let (tx_first_chunk, rx_first_chunk) = tokio::sync::oneshot::channel::<()>();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await;
            let hdr = "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\n\r\n";
            sock.write_all(hdr.as_bytes()).await.unwrap();
            let line1 = "{\"message\":{\"role\":\"assistant\",\"content\":\"Hello \"},\"done\":false}\n";
            let f1 = format!("{:X}\r\n{}\r\n", line1.len(), line1);
            sock.write_all(f1.as_bytes()).await.unwrap();
            let _ = rx_continue.await;
            let line2 = "{\"message\":{\"role\":\"assistant\",\"content\":\"world\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":7,\"eval_count\":2}\n";
            let f2 = format!("{:X}\r\n{}\r\n0\r\n\r\n", line2.len(), line2);
            sock.write_all(f2.as_bytes()).await.unwrap();
        });

        let cfg = LlmConfig {
            provider: "ollama".to_string(),
            base_url: format!("http://{addr}"),
            model: "qwen3:8b".to_string(),
            timeout_secs: 5,
            models: Vec::new(),
            fast_model: None,
        };
        let ollama = OllamaProvider::from_config(&cfg, None).unwrap();
        let chunks = Arc::new(Mutex::new(Vec::<String>::new()));
        let chunks_cb = Arc::clone(&chunks);
        let first_tx = Arc::new(Mutex::new(Some(tx_first_chunk)));
        let cb: StreamChunkCallback = Arc::new(move |s| {
            chunks_cb.lock().unwrap().push(s.to_string());
            if let Some(tx) = first_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
        });

        let handle = tokio::spawn(async move {
            ollama
                .chat_stream_with_meta(
                    ChatRequest {
                        messages: vec![Message::user("hi")],
                        tools: Vec::new(),
                    },
                    Some(cb),
                )
                .await
        });

        tokio::time::timeout(Duration::from_secs(2), rx_first_chunk)
            .await
            .expect("first NDJSON chunk must arrive before stream closes")
            .unwrap();
        let _ = tx_continue.send(());

        let (resp, finish) = handle.await.unwrap().unwrap();
        server.await.unwrap();
        assert_eq!(resp.content, "Hello world");
        assert_eq!(finish.as_deref(), Some("stop"));
        assert_eq!(resp.usage.prompt_tokens, 7);
        assert_eq!(resp.usage.completion_tokens, 2);
        assert_eq!(*chunks.lock().unwrap(), vec!["Hello ", "world"]);

        // 2) OpenAiCompatibleProvider SSE incremental streaming with tool calls + usage
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let server2 = tokio::spawn(async move {
            let (mut sock, _) = listener2.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await;
            let hdr = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
            sock.write_all(hdr.as_bytes()).await.unwrap();
            let events = [
                "data: {\"choices\":[{\"delta\":{\"content\":\"Hi \"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_9\",\"function\":{\"name\":\"file__read\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"a.txt\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":8}}\n\n",
                "data: [DONE]\n\n",
            ];
            for ev in events {
                let frame = format!("{:X}\r\n{}\r\n", ev.len(), ev);
                sock.write_all(frame.as_bytes()).await.unwrap();
            }
            sock.write_all(b"0\r\n\r\n").await.unwrap();
        });

        let cfg2 = LlmConfig {
            provider: "openai".to_string(),
            base_url: format!("http://{addr2}"),
            model: "gpt-4o-mini".to_string(),
            timeout_secs: 5,
            models: Vec::new(),
            fast_model: None,
        };
        let openai = OpenAiCompatibleProvider::from_config(&cfg2, Some("sk-test".into())).unwrap();
        let oai_chunks = Arc::new(Mutex::new(Vec::<String>::new()));
        let oai_cb_ref = Arc::clone(&oai_chunks);
        let oai_cb: StreamChunkCallback = Arc::new(move |s| {
            oai_cb_ref.lock().unwrap().push(s.to_string());
        });
        let (oai_resp, oai_finish) = openai
            .chat_stream_with_meta(
                ChatRequest {
                    messages: vec![Message::user("hi")],
                    tools: Vec::new(),
                },
                Some(oai_cb),
            )
            .await
            .unwrap();
        server2.await.unwrap();
        assert_eq!(oai_resp.content, "Hi ");
        assert_eq!(oai_finish.as_deref(), Some("tool_calls"));
        assert_eq!(oai_resp.tool_calls.len(), 1);
        assert_eq!(oai_resp.tool_calls[0].id.as_deref(), Some("call_9"));
        assert_eq!(oai_resp.tool_calls[0].name, "file__read");
        assert_eq!(oai_resp.tool_calls[0].arguments["path"], "a.txt");
        assert_eq!(oai_resp.usage.prompt_tokens, 20);
        assert_eq!(oai_resp.usage.completion_tokens, 8);
        assert_eq!(*oai_chunks.lock().unwrap(), vec!["Hi "]);
    }

    #[tokio::test]
    async fn format_reqwest_error_exposes_root_cause_and_ipv4_retry_skips_localhost() {
        // Bind and immediately drop a local listener so the port refuses connections reliably.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);

        let local_url = format!("http://{addr}/api/chat");
        let err = shared_http_client(true)
            .post(&local_url)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .unwrap_err();
        let formatted = format_reqwest_error(&err);
        assert!(
            formatted.contains("connect error") || formatted.contains("connect timeout"),
            "expected connect error classification, got: {formatted}"
        );
        assert!(
            formatted.contains('[') && formatted.contains(']'),
            "expected root source chain in formatted error, got: {formatted}"
        );
        assert!(
            !should_retry_with_ipv4(&err, &local_url),
            "localhost errors must not trigger remote IPv4 fallback"
        );
        assert!(
            should_retry_with_ipv4(&err, "https://ollama.com/api/chat"),
            "remote connect errors should trigger IPv4 fallback"
        );
    }
}
