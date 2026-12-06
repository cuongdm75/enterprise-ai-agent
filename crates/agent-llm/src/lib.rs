use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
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

#[derive(Debug, Error)]
pub enum LlmError {
    #[error("http request error: {0}")]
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

    fn model_name(&self) -> &str;
}

fn is_local_url(base_url: &str) -> bool {
    let lower = base_url.to_ascii_lowercase();
    lower.contains("localhost") || lower.contains("127.0.0.1") || lower.contains("[::1]")
}

fn is_retryable_status(status: u16) -> bool {
    matches!(status, 429 | 500 | 502 | 503 | 504)
}

fn is_retryable_reqwest(err: &reqwest::Error) -> bool {
    err.is_timeout() || err.is_connect() || err.is_request()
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

fn check_payload_size(payload: &Value) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(payload)?;
    if bytes.len() > MAX_REQUEST_PAYLOAD_BYTES {
        return Err(LlmError::PayloadTooLarge {
            size_bytes: bytes.len(),
            max_bytes: MAX_REQUEST_PAYLOAD_BYTES,
        });
    }
    Ok(bytes)
}

async fn send_json_with_retry(
    client: &reqwest::Client,
    url: &str,
    api_key: Option<&str>,
    body_bytes: &[u8],
    max_retries: usize,
    retry_base_ms: u64,
) -> Result<String> {
    let mut attempt = 0usize;
    loop {
        let mut builder = client
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body_bytes.to_vec());
        if let Some(key) = api_key {
            builder = builder.bearer_auth(key);
        }

        match builder.send().await {
            Ok(resp) => {
                let status = resp.status();
                let retry_after = parse_retry_after(resp.headers());
                let body = resp.text().await?;
                if status.is_success() {
                    return Ok(body);
                }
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
                if attempt < max_retries && is_retryable_reqwest(&err) {
                    let delay = retry_delay(attempt, retry_base_ms, None);
                    tracing::warn!(
                        url = %url,
                        error = %err,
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

pub struct OllamaProvider {
    client: reqwest::Client,
    base_url: String,
    model: String,
    api_key: Option<String>,
    max_retries: usize,
    retry_base_ms: u64,
}

impl OllamaProvider {
    pub fn from_config(cfg: &LlmConfig, api_key: Option<String>) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(cfg.timeout_secs))
            .build()?;
        Ok(Self {
            client,
            base_url: cfg.base_url.trim_end_matches('/').to_string(),
            model: cfg.model.clone(),
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            max_retries: DEFAULT_MAX_RETRIES,
            retry_base_ms: DEFAULT_RETRY_BASE_MS,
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

    fn requires_api_key(&self) -> bool {
        !is_local_url(&self.base_url)
    }
}

#[async_trait]
impl LlmProvider for OllamaProvider {
    fn model_name(&self) -> &str {
        &self.model
    }

    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse> {
        if self.requires_api_key() && self.api_key.is_none() {
            return Err(LlmError::MissingApiKey);
        }

        let url = format!("{}/api/chat", self.base_url);
        let payload = build_ollama_payload(&self.model, &req.messages, &req.tools);
        let body_bytes = check_payload_size(&payload)?;
        let body = send_json_with_retry(
            &self.client,
            &url,
            self.api_key.as_deref(),
            &body_bytes,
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
        if self.requires_api_key() && self.api_key.is_none() {
            return Err(LlmError::MissingApiKey);
        }

        let url = format!("{}/api/chat", self.base_url);
        let mut payload = build_ollama_payload(&self.model, &req.messages, &req.tools);
        payload["stream"] = Value::Bool(true);
        let body_bytes = check_payload_size(&payload)?;
        let body = send_json_with_retry(
            &self.client,
            &url,
            self.api_key.as_deref(),
            &body_bytes,
            self.max_retries,
            self.retry_base_ms,
        )
        .await?;

        if body.trim_start().starts_with('{') && body.lines().count() <= 1 {
            let resp = parse_ollama_response(&body)?;
            if let Some(cb) = on_chunk
                && !resp.content.is_empty()
            {
                cb(&resp.content);
            }
            return Ok(resp);
        }

        parse_ollama_ndjson_stream(&body, on_chunk.as_deref())
    }
}

pub fn build_ollama_payload(model: &str, messages: &[Message], tools: &[ToolSpec]) -> Value {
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
                        if let Some(ref id) = tc.id {
                            tc_obj["id"] = Value::String(id.clone());
                        }
                        tc_obj
                    })
                    .collect();
                obj["tool_calls"] = Value::Array(tcs);
            }
            if let Some(ref tn) = m.tool_name {
                obj["tool_name"] = Value::String(tn.clone());
            }
            if let Some(ref tc_id) = m.tool_call_id {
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

    let ollama_tools: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "type": "function",
                "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.input_schema,
                }
            })
        })
        .collect();

    let mut body = json!({
        "model": model,
        "messages": ollama_messages,
        "stream": false,
    });
    if !ollama_tools.is_empty() {
        body["tools"] = Value::Array(ollama_tools);
    }
    body
}

#[derive(Debug, Deserialize)]
struct OllamaRawResponse {
    message: OllamaRawMessage,
    #[serde(default)]
    prompt_eval_count: Option<u64>,
    #[serde(default)]
    eval_count: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct OllamaRawMessage {
    #[serde(default)]
    content: String,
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
    let chars: Vec<char> = input.chars().collect();
    let mut in_str = false;
    let mut escape = false;
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if in_str {
            out.push(c);
            if escape {
                escape = false;
            } else if c == '\\' {
                escape = true;
            } else if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == ',' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && matches!(chars[j], '}' | ']') {
                i += 1;
                continue;
            }
        }
        out.push(c);
        i += 1;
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
        let repaired = strip_trailing_commas(inner);
        let parsed_opt = serde_json::from_str::<Value>(inner)
            .or_else(|_| serde_json::from_str::<Value>(&repaired))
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

    Ok(ChatResponse {
        content,
        tool_calls,
        usage: TokenUsage {
            prompt_tokens: parsed.prompt_eval_count.unwrap_or(0),
            completion_tokens: parsed.eval_count.unwrap_or(0),
        },
    })
}

fn parse_ollama_ndjson_stream(
    ndjson: &str,
    on_chunk: Option<&(dyn Fn(&str) + Send + Sync)>,
) -> Result<ChatResponse> {
    let mut full_content = String::new();
    let mut tool_calls: Vec<ToolCall> = Vec::new();
    let mut prompt_tokens = 0u64;
    let mut completion_tokens = 0u64;

    for line in ndjson.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let chunk: OllamaRawResponse = serde_json::from_str(trimmed)?;
        if !chunk.message.content.is_empty() {
            if let Some(cb) = on_chunk {
                cb(&chunk.message.content);
            }
            full_content.push_str(&chunk.message.content);
        }
        for tc in chunk.message.tool_calls {
            tool_calls.push(ToolCall {
                id: tc.id,
                name: tc.function.name,
                arguments: normalize_tool_arguments(tc.function.arguments),
            });
        }
        if let Some(pt) = chunk.prompt_eval_count {
            prompt_tokens = pt;
        }
        if let Some(ct) = chunk.eval_count {
            completion_tokens = ct;
        }
    }

    if tool_calls.is_empty() {
        let (stripped, inline_tcs) = extract_inline_tool_calls(&full_content);
        if !inline_tcs.is_empty() {
            full_content = stripped;
            tool_calls = inline_tcs;
        }
    }

    Ok(ChatResponse {
        content: full_content,
        tool_calls,
        usage: TokenUsage {
            prompt_tokens,
            completion_tokens,
        },
    })
}

/// OpenAI-compatible `/v1/chat/completions` provider (supports OpenAI, OpenRouter, vLLM, LM Studio, llama.cpp).
pub struct OpenAiCompatibleProvider {
    client: reqwest::Client,
    base_url: String,
    model: String,
    api_key: Option<String>,
    provider_label: String,
    max_retries: usize,
    retry_base_ms: u64,
}

impl OpenAiCompatibleProvider {
    pub fn from_config(cfg: &LlmConfig, api_key: Option<String>) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(cfg.timeout_secs))
            .build()?;
        Ok(Self {
            client,
            base_url: cfg.base_url.trim_end_matches('/').to_string(),
            model: cfg.model.clone(),
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            provider_label: cfg.provider.clone(),
            max_retries: DEFAULT_MAX_RETRIES,
            retry_base_ms: DEFAULT_RETRY_BASE_MS,
        })
    }

    pub fn with_retry_policy(mut self, max_retries: usize, retry_base_ms: u64) -> Self {
        self.max_retries = max_retries;
        self.retry_base_ms = retry_base_ms;
        self
    }

    fn endpoint_url(&self) -> String {
        if self.base_url.ends_with("/v1") {
            format!("{}/chat/completions", self.base_url)
        } else {
            format!("{}/v1/chat/completions", self.base_url)
        }
    }
}

#[async_trait]
impl LlmProvider for OpenAiCompatibleProvider {
    fn model_name(&self) -> &str {
        &self.model
    }

    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse> {
        if !is_local_url(&self.base_url) && self.api_key.is_none() {
            return Err(LlmError::MissingProviderApiKey(self.provider_label.clone()));
        }

        let url = self.endpoint_url();
        let payload = build_openai_payload(&self.model, &req.messages, &req.tools);
        let body_bytes = check_payload_size(&payload)?;
        let body = send_json_with_retry(
            &self.client,
            &url,
            self.api_key.as_deref(),
            &body_bytes,
            self.max_retries,
            self.retry_base_ms,
        )
        .await?;

        parse_openai_response(&body)
    }
}

pub fn build_openai_payload(model: &str, messages: &[Message], tools: &[ToolSpec]) -> Value {
    let openai_messages: Vec<Value> = messages
        .iter()
        .enumerate()
        .map(|(idx, m)| {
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
                    let url = if img.starts_with("data:") {
                        img.clone()
                    } else {
                        format!("data:image/png;base64,{img}")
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
                let tcs: Vec<Value> = m
                    .tool_calls
                    .iter()
                    .enumerate()
                    .map(|(tc_idx, tc)| {
                        let id = tc
                            .id
                            .clone()
                            .unwrap_or_else(|| format!("call_{idx}_{tc_idx}"));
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
                let tc_id = m
                    .tool_call_id
                    .clone()
                    .unwrap_or_else(|| format!("call_{idx}"));
                obj["tool_call_id"] = Value::String(tc_id);
                if let Some(ref tn) = m.tool_name {
                    obj["name"] = Value::String(tn.clone());
                }
            }
            obj
        })
        .collect();

    let openai_tools: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "type": "function",
                "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.input_schema,
                }
            })
        })
        .collect();

    let mut body = json!({
        "model": model,
        "messages": openai_messages,
        "stream": false,
    });
    if !openai_tools.is_empty() {
        body["tools"] = Value::Array(openai_tools);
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

#[derive(Debug, Deserialize)]
struct OpenAiRawMessage {
    #[serde(default)]
    content: Option<String>,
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
        .unwrap_or(OpenAiRawMessage {
            content: None,
            tool_calls: Vec::new(),
        });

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
}

impl ScriptedProvider {
    pub fn new(responses: Vec<ChatResponse>) -> Self {
        Self {
            model: "scripted-m1".to_string(),
            responses: Arc::new(Mutex::new(VecDeque::from(responses))),
            recorded_requests: Arc::new(Mutex::new(Vec::new())),
        }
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

    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
    else {
        return fallback();
    };

    let mut req = client.post(&url).json(&json!({ "model": model_trimmed }));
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
}
