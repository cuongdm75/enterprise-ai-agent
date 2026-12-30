use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use agent_llm::ChatRequest;
use agent_types::{Message, MessageRole, ToolCall, ToolSpec};
use async_trait::async_trait;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::embedding::{DEFAULT_EMBEDDING_BATCH_SIZE, l2_normalize};
use crate::normalize::{
    MAX_REQUEST_PAYLOAD_BYTES, SseParser, check_payload_size_bytes, compact_json_schema,
    detect_image_media_type, extract_inline_tool_calls, is_local_url, normalize_tool_arguments,
    uses_max_completion_tokens,
};
use crate::providers::{
    DEFAULT_EMBED_CONCURRENCY, GatewayBackend, apply_extra_headers, embed_chunks_concurrently,
    emit_normalized_fallback_events, resolve_effective_max_output_tokens, resolve_effective_model,
    send_request_with_retry, shared_http_client_for_url, streaming_request_timeout,
};
use crate::types::{
    EmbeddingRequest, EmbeddingResponse, GatewayError, GatewayProviderConfig,
    GatewayRequestOptions, GatewayResult, NormalizedChatResponse, ProviderKind, ResponseFormat,
    RetryPolicy, StreamEvent, StreamEventCallback, UsageStats,
};

pub struct OpenAiGatewayProvider {
    id: String,
    kind: ProviderKind,
    client: &'static reqwest::Client,
    timeout: Duration,
    chat_url: String,
    embeddings_url: String,
    supports_stream_options: bool,
    model: String,
    max_output_tokens: Option<u64>,
    base_headers: HeaderMap,
    requires_api_key: bool,
    retry: RetryPolicy,
}

impl OpenAiGatewayProvider {
    pub fn from_config(cfg: GatewayProviderConfig, retry: RetryPolicy) -> GatewayResult<Self> {
        let base_url = cfg.base_url.trim().trim_end_matches('/').to_string();
        if base_url.is_empty() {
            return Err(GatewayError::InvalidConfig(format!(
                "provider `{}` has empty base_url",
                cfg.id
            )));
        }
        let model = cfg.model.trim().to_string();
        if model.is_empty() {
            return Err(GatewayError::InvalidConfig(format!(
                "provider `{}` has empty model",
                cfg.id
            )));
        }
        let api_key = cfg.api_key.filter(|k| !k.trim().is_empty());
        let requires_api_key = !is_local_url(&base_url) && api_key.is_none();
        let mut base_headers = HeaderMap::new();
        base_headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Some(ref key) = api_key {
            let val = HeaderValue::from_str(&format!("Bearer {}", key.trim())).map_err(|e| {
                GatewayError::InvalidConfig(format!(
                    "invalid api_key header for provider `{}`: {e}",
                    cfg.id
                ))
            })?;
            base_headers.insert(AUTHORIZATION, val);
        }
        apply_extra_headers(&mut base_headers, &cfg.extra_headers)?;

        let (chat_url, embeddings_url) = if base_url.ends_with("/v1") {
            (
                format!("{base_url}/chat/completions"),
                format!("{base_url}/embeddings"),
            )
        } else {
            (
                format!("{base_url}/v1/chat/completions"),
                format!("{base_url}/v1/embeddings"),
            )
        };
        let supports_stream_opts = supports_stream_options(&base_url);
        let client = shared_http_client_for_url(&base_url);
        Ok(Self {
            id: cfg.id,
            kind: cfg.kind,
            client,
            timeout: Duration::from_secs(cfg.timeout_secs.max(1)),
            chat_url,
            embeddings_url,
            supports_stream_options: supports_stream_opts,
            model,
            max_output_tokens: cfg.max_output_tokens.filter(|&n| n > 0),
            base_headers,
            requires_api_key,
            retry,
        })
    }

    pub fn embeddings_endpoint_url(&self) -> String {
        self.embeddings_url.clone()
    }

    fn headers(&self) -> GatewayResult<&HeaderMap> {
        if self.requires_api_key {
            return Err(GatewayError::MissingApiKey {
                provider: self.id.clone(),
            });
        }
        Ok(&self.base_headers)
    }
}

#[async_trait]
impl GatewayBackend for OpenAiGatewayProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> ProviderKind {
        self.kind
    }

    fn model_name(&self) -> &str {
        &self.model
    }

    fn is_configured(&self) -> bool {
        !self.requires_api_key
    }

    fn effective_max_output_tokens(&self) -> Option<u64> {
        Some(
            self.max_output_tokens
                .unwrap_or_else(|| agent_llm::effective_max_output_tokens(&self.model) as u64),
        )
    }

    async fn chat_normalized(
        &self,
        req: ChatRequest,
        opts: &GatewayRequestOptions,
    ) -> GatewayResult<NormalizedChatResponse> {
        let headers = self.headers()?;
        let model = resolve_effective_model(&self.model, opts);
        let max_tokens = Some(resolve_effective_max_output_tokens(
            self.max_output_tokens,
            opts,
            model,
        ));
        let payload = build_openai_payload_with_options(
            model,
            &req.messages,
            &req.tools,
            max_tokens,
            opts.temperature,
            false,
            opts.response_format.as_ref(),
        );
        let body_bytes = check_payload_size_bytes(&payload, MAX_REQUEST_PAYLOAD_BYTES)?;
        let resp = send_request_with_retry(
            self.client,
            &self.id,
            &self.chat_url,
            headers,
            &body_bytes,
            Some(self.timeout),
            &self.retry,
        )
        .await?;
        let raw_body = resp.text().await?;
        parse_openai_response(&raw_body, model)
    }

    async fn chat_stream_normalized(
        &self,
        req: ChatRequest,
        opts: &GatewayRequestOptions,
        on_event: Option<StreamEventCallback>,
    ) -> GatewayResult<NormalizedChatResponse> {
        let headers = self.headers()?;
        let model = resolve_effective_model(&self.model, opts);
        let max_tokens = Some(resolve_effective_max_output_tokens(
            self.max_output_tokens,
            opts,
            model,
        ));
        let mut payload = build_openai_payload_with_options(
            model,
            &req.messages,
            &req.tools,
            max_tokens,
            opts.temperature,
            true,
            opts.response_format.as_ref(),
        );
        let sent_stream_options = self.supports_stream_options;
        if !sent_stream_options
            && let Some(obj) = payload.as_object_mut()
        {
            obj.remove("stream_options");
        }
        let body_bytes = check_payload_size_bytes(&payload, MAX_REQUEST_PAYLOAD_BYTES)?;
        let stream_timeout = streaming_request_timeout(self.timeout);
        let resp = match send_request_with_retry(
            self.client,
            &self.id,
            &self.chat_url,
            headers,
            &body_bytes,
            stream_timeout,
            &self.retry,
        )
        .await
        {
            Ok(r) => r,
            Err(GatewayError::Api {
                status: 400,
                ref body,
                ..
            }) if sent_stream_options
                && body.to_ascii_lowercase().contains("stream_options") =>
            {
                if let Some(obj) = payload.as_object_mut() {
                    obj.remove("stream_options");
                }
                let retry_bytes = check_payload_size_bytes(&payload, MAX_REQUEST_PAYLOAD_BYTES)?;
                send_request_with_retry(
                    self.client,
                    &self.id,
                    &self.chat_url,
                    headers,
                    &retry_bytes,
                    stream_timeout,
                    &self.retry,
                )
                .await?
            }
            Err(err) => return Err(err),
        };
        consume_openai_stream_response(resp, model, on_event).await
    }

    async fn embed_batch(&self, req: EmbeddingRequest) -> GatewayResult<EmbeddingResponse> {
        let model = if req.model.trim().is_empty() {
            self.model.as_str()
        } else {
            req.model.trim()
        };
        if req.inputs.is_empty() {
            return Ok(EmbeddingResponse {
                embeddings: Vec::new(),
                dim: req.dimensions.unwrap_or(0),
                model: model.to_string(),
                usage: UsageStats::default(),
            });
        }

        let headers = Arc::new(self.headers()?.clone());
        let url: Arc<str> = Arc::from(self.embeddings_url.as_str());
        let provider_id: Arc<str> = Arc::from(self.id.as_str());
        let model_owned: Arc<str> = Arc::from(model);
        let client = self.client;
        let timeout = self.timeout;
        let retry = self.retry;
        let dimensions = req.dimensions;

        embed_chunks_concurrently(
            &req.inputs,
            DEFAULT_EMBEDDING_BATCH_SIZE,
            DEFAULT_EMBED_CONCURRENCY,
            model,
            dimensions.unwrap_or(0),
            move |chunk| {
                let headers = Arc::clone(&headers);
                let url = Arc::clone(&url);
                let provider_id = Arc::clone(&provider_id);
                let model_owned = Arc::clone(&model_owned);
                async move {
                    let payload = build_openai_embeddings_payload(&model_owned, &chunk, dimensions);
                    let body_bytes = check_payload_size_bytes(&payload, MAX_REQUEST_PAYLOAD_BYTES)?;
                    let resp = send_request_with_retry(
                        client,
                        &provider_id,
                        &url,
                        &headers,
                        &body_bytes,
                        Some(timeout),
                        &retry,
                    )
                    .await?;
                    let raw_body = resp.text().await?;
                    parse_openai_embeddings_response(&raw_body, &model_owned, chunk.len())
                }
            },
        )
        .await
    }
}

pub fn build_openai_embeddings_payload(
    model: &str,
    inputs: &[String],
    dimensions: Option<usize>,
) -> Value {
    let mut payload = json!({
        "model": model,
        "input": inputs,
        "encoding_format": "float",
    });
    if let Some(dim) = dimensions.filter(|&d| d > 0)
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("dimensions".to_string(), json!(dim));
    }
    payload
}

#[derive(Debug, Deserialize)]
struct OpenAiEmbeddingsResponseRaw {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    data: Vec<OpenAiEmbeddingItemRaw>,
    #[serde(default)]
    usage: Option<OpenAiEmbeddingUsageRaw>,
}

#[derive(Debug, Deserialize)]
struct OpenAiEmbeddingItemRaw {
    #[serde(default)]
    index: usize,
    embedding: Vec<f32>,
}

#[derive(Debug, Deserialize)]
struct OpenAiEmbeddingUsageRaw {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    total_tokens: u64,
}

pub fn parse_openai_embeddings_response(
    raw: &str,
    fallback_model: &str,
    expected_count: usize,
) -> GatewayResult<EmbeddingResponse> {
    let parsed: OpenAiEmbeddingsResponseRaw = serde_json::from_str(raw)?;
    if parsed.data.len() != expected_count {
        return Err(GatewayError::InvalidConfig(format!(
            "embedding response count mismatch: expected {expected_count}, got {}",
            parsed.data.len()
        )));
    }

    let mut items = parsed.data;
    items.sort_by_key(|item| item.index);

    let mut embeddings = Vec::with_capacity(items.len());
    let mut dim = 0usize;
    for mut item in items {
        if dim == 0 {
            dim = item.embedding.len();
        } else if item.embedding.len() != dim {
            return Err(GatewayError::InvalidConfig(format!(
                "inconsistent embedding dimensions in batch: expected {dim}, got {}",
                item.embedding.len()
            )));
        }
        l2_normalize(&mut item.embedding);
        embeddings.push(item.embedding);
    }

    let prompt_tokens = parsed
        .usage
        .as_ref()
        .map(|u| {
            if u.prompt_tokens > 0 {
                u.prompt_tokens
            } else {
                u.total_tokens
            }
        })
        .unwrap_or(0);

    let model = parsed
        .model
        .filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| fallback_model.to_string());

    Ok(EmbeddingResponse {
        embeddings,
        dim,
        model,
        usage: UsageStats {
            prompt_tokens,
            completion_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        },
    })
}

pub(crate) async fn consume_openai_stream_response(
    mut resp: reqwest::Response,
    fallback_model: &str,
    on_event: Option<StreamEventCallback>,
) -> GatewayResult<NormalizedChatResponse> {
    let is_plain_json = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| {
            let lower = ct.to_ascii_lowercase();
            lower.contains("application/json") && !lower.contains("text/event-stream")
        });

    if is_plain_json {
        let raw = resp.text().await?;
        let normalized = parse_openai_response(&raw, fallback_model)?;
        emit_normalized_fallback_events(&normalized, on_event.as_ref());
        return Ok(normalized);
    }

    let mut parser = SseParser::new();
    let mut state = OpenAiStreamState::new(fallback_model);

    while let Some(chunk) = resp.chunk().await? {
        parser.push_bytes_with(&chunk, |event| {
            state.process_sse_data(&event.data, on_event.as_ref())
        })?;
    }
    parser.finish_with(|event| state.process_sse_data(&event.data, on_event.as_ref()))?;

    Ok(state.finalize(on_event.as_ref()))
}

pub(crate) fn supports_stream_options(base_url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(base_url.trim()) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let h = host.to_ascii_lowercase();
    matches!(
        h.as_str(),
        "api.openai.com"
            | "openrouter.ai"
            | "api.deepseek.com"
            | "api.groq.com"
            | "api.together.xyz"
            | "api.fireworks.ai"
            | "api.x.ai"
            | "api.mistral.ai"
            | "api.perplexity.ai"
            | "generativelanguage.googleapis.com"
            | "localhost"
            | "127.0.0.1"
            | "::1"
            | "[::1]"
    ) || h.ends_with(".openai.com")
}

const STATIC_DYNAMIC_BOUNDARY_MARKERS: &[&str] = &[
    "\n<knowledge>\n",
    "<knowledge>",
    "\n<externalized_state>\n",
    "<externalized_state>",
    "\n<context_handoff>\n",
    "<context_handoff>",
    "\n<compacted_context>\n",
    "<compacted_context>",
    "\n<scratchpad>\n",
    "<scratchpad>",
    "\n<relevant_subtools>",
    "<relevant_subtools>",
    "\n\n[Runtime Model Identity]",
    "[Runtime Model Identity]",
    "\n[Turn Context]",
    "[Turn Context]",
    "\n\n[Save-Early",
];

fn extract_static_prompt_prefix(system_content: &str) -> &str {
    let earliest = STATIC_DYNAMIC_BOUNDARY_MARKERS
        .iter()
        .filter_map(|marker| system_content.find(marker))
        .min();
    let slice = match earliest {
        Some(idx) => &system_content[..idx],
        None => system_content,
    };
    slice.trim_end()
}

fn compute_openai_prompt_cache_key(
    model: &str,
    messages: &[Message],
    tools: &[ToolSpec],
) -> Option<String> {
    let has_system = messages.iter().any(|m| {
        m.role == MessageRole::System && !extract_static_prompt_prefix(&m.content).is_empty()
    });
    if !has_system && tools.is_empty() {
        return None;
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(model.trim().as_bytes());
    hasher.update(b"\x1f");
    for m in messages {
        if m.role == MessageRole::System {
            let static_prefix = extract_static_prompt_prefix(&m.content);
            if !static_prefix.is_empty() {
                hasher.update(static_prefix.as_bytes());
                hasher.update(b"\x1e");
            }
        }
    }
    hasher.update(b"\x1d");
    for t in tools {
        hasher.update(t.name.as_bytes());
        hasher.update(b"\x1e");
        hasher.update(t.description.as_bytes());
        hasher.update(b"\x1e");
        if !t.input_schema.is_null() {
            let _ = serde_json::to_writer(&mut hasher, &t.input_schema);
        }
        hasher.update(b"\x1f");
    }
    let hex = hasher.finalize().to_hex();
    Some(format!("eaa-{}", &hex.as_str()[..24]))
}

pub fn build_openai_payload(
    model: &str,
    messages: &[Message],
    tools: &[ToolSpec],
    max_output_tokens: Option<u64>,
    temperature: Option<f32>,
    stream: bool,
) -> Value {
    build_openai_payload_with_options(
        model,
        messages,
        tools,
        max_output_tokens,
        temperature,
        stream,
        None,
    )
}

pub fn build_openai_payload_with_options(
    model: &str,
    messages: &[Message],
    tools: &[ToolSpec],
    max_output_tokens: Option<u64>,
    temperature: Option<f32>,
    stream: bool,
    response_format: Option<&ResponseFormat>,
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
                    let (mime, b64) = detect_image_media_type(trimmed);
                    format!("data:{mime};base64,{b64}")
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

    let openai_tools: Vec<Value> = tools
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
        .collect();

    let mut body = json!({
        "model": model,
        "messages": openai_messages,
        "stream": stream,
    });
    if stream {
        body["stream_options"] = json!({ "include_usage": true });
    }
    if !openai_tools.is_empty() {
        body["tools"] = Value::Array(openai_tools);
    }
    let is_reasoning_cap = uses_max_completion_tokens(model);
    if let Some(max_tokens) = max_output_tokens.filter(|&n| n > 0) {
        if is_reasoning_cap {
            body["max_completion_tokens"] = json!(max_tokens);
        } else {
            body["max_tokens"] = json!(max_tokens);
        }
    }
    if let Some(temp) = temperature
        && !is_reasoning_cap
    {
        body["temperature"] = json!(temp);
    }
    if let Some(cache_key) = compute_openai_prompt_cache_key(model, messages, tools) {
        body["prompt_cache_key"] = Value::String(cache_key);
    }
    if let Some(format) = response_format {
        body["response_format"] = format.to_openai_value();
    }
    body
}

#[derive(Debug, Deserialize)]
struct OpenAiRawResponse {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    choices: Vec<OpenAiRawChoice>,
    #[serde(default)]
    usage: Option<OpenAiRawUsage>,
}

#[derive(Debug, Deserialize)]
struct OpenAiRawChoice {
    message: OpenAiRawMessage,
    #[serde(default)]
    finish_reason: Option<String>,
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
    thinking: Option<String>,
    #[serde(default)]
    tool_calls: Vec<OpenAiRawToolCall>,
}

#[derive(Debug, Deserialize)]
struct OpenAiRawToolCall {
    #[serde(default)]
    id: Option<String>,
    function: OpenAiRawFunction,
}

#[derive(Debug, Deserialize)]
struct OpenAiRawFunction {
    name: String,
    #[serde(default)]
    arguments: Value,
}

#[derive(Debug, Deserialize, Default)]
struct OpenAiRawUsage {
    #[serde(default)]
    prompt_tokens: Option<u64>,
    #[serde(default)]
    completion_tokens: Option<u64>,
    #[serde(default)]
    prompt_tokens_details: Option<OpenAiPromptTokensDetails>,
}

#[derive(Debug, Deserialize, Default)]
struct OpenAiPromptTokensDetails {
    #[serde(default)]
    cached_tokens: Option<u64>,
}

impl OpenAiRawUsage {
    fn to_stats(&self) -> UsageStats {
        UsageStats {
            prompt_tokens: self.prompt_tokens.unwrap_or(0),
            completion_tokens: self.completion_tokens.unwrap_or(0),
            cache_read_tokens: self
                .prompt_tokens_details
                .as_ref()
                .and_then(|d| d.cached_tokens)
                .unwrap_or(0),
            cache_write_tokens: 0,
        }
    }
}

pub fn parse_openai_response(
    raw_json: &str,
    fallback_model: &str,
) -> GatewayResult<NormalizedChatResponse> {
    let parsed: OpenAiRawResponse = serde_json::from_str(raw_json)?;
    let model = parsed
        .model
        .filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| fallback_model.to_string());

    let choice = parsed.choices.into_iter().next();
    let (msg, finish_reason) = match choice {
        Some(c) => (c.message, c.finish_reason),
        None => (OpenAiRawMessage::default(), None),
    };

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
    let mut primary_reasoning = msg.reasoning_content.unwrap_or_default();
    if let Some(t) = msg.thinking
        && !t.is_empty()
    {
        if !primary_reasoning.is_empty() {
            primary_reasoning.push('\n');
        }
        primary_reasoning.push_str(&t);
    }
    let secondary_reasoning = msg.reasoning.unwrap_or_default();
    agent_llm::recover_tool_calls_from_reasoning(
        &mut tool_calls,
        &content,
        &primary_reasoning,
        &secondary_reasoning,
    );

    let usage = parsed.usage.unwrap_or_default().to_stats();

    Ok(NormalizedChatResponse {
        content,
        tool_calls,
        usage,
        finish_reason,
        model,
    })
}

#[derive(Debug, Deserialize)]
struct OpenAiStreamChunk {
    #[serde(default)]
    model: Option<String>,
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
struct ToolCallAccumulator {
    id: Option<String>,
    name: String,
    arguments_buf: String,
}

struct OpenAiStreamState {
    model: String,
    content: String,
    thinking: String,
    reasoning: String,
    tool_calls: BTreeMap<usize, ToolCallAccumulator>,
    usage: UsageStats,
    finish_reason: Option<String>,
    done_emitted: bool,
}

impl OpenAiStreamState {
    fn new(fallback_model: &str) -> Self {
        Self {
            model: fallback_model.to_string(),
            content: String::new(),
            thinking: String::new(),
            reasoning: String::new(),
            tool_calls: BTreeMap::new(),
            usage: UsageStats::default(),
            finish_reason: None,
            done_emitted: false,
        }
    }

    fn process_sse_data(
        &mut self,
        data: &str,
        on_event: Option<&StreamEventCallback>,
    ) -> GatewayResult<()> {
        let trimmed = data.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        if trimmed == "[DONE]" {
            self.emit_done_once(on_event);
            return Ok(());
        }

        let chunk: OpenAiStreamChunk = serde_json::from_str(trimmed)?;
        if let Some(m) = chunk.model
            && !m.trim().is_empty()
        {
            self.model = m;
        }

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
                    self.content.push_str(&text);
                    if let Some(cb) = on_event {
                        cb(StreamEvent::TextDelta(text));
                    }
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
                    if let Some(ref id) = tc.id
                        && !id.is_empty()
                    {
                        entry.id = Some(id.clone());
                    }
                    let mut name_delta = None;
                    let mut args_delta = String::new();
                    if let Some(fn_delta) = tc.function {
                        if let Some(name) = fn_delta.name
                            && !name.is_empty()
                        {
                            entry.name.push_str(&name);
                            name_delta = Some(name);
                        }
                        if let Some(args) = fn_delta.arguments
                            && !args.is_empty()
                        {
                            entry.arguments_buf.push_str(&args);
                            args_delta = args;
                        }
                    }
                    if let Some(cb) = on_event {
                        cb(StreamEvent::ToolCallDelta {
                            index,
                            id: tc.id,
                            name: name_delta,
                            arguments_delta: args_delta,
                        });
                    }
                }
            }
        }

        if let Some(raw_usage) = chunk.usage {
            let stats = raw_usage.to_stats();
            self.usage = stats;
            if let Some(cb) = on_event {
                cb(StreamEvent::Usage(stats));
            }
        }

        Ok(())
    }

    fn emit_done_once(&mut self, on_event: Option<&StreamEventCallback>) {
        if !self.done_emitted {
            self.done_emitted = true;
            if let Some(cb) = on_event {
                cb(StreamEvent::Done {
                    finish_reason: self.finish_reason.clone(),
                });
            }
        }
    }

    fn finalize(mut self, on_event: Option<&StreamEventCallback>) -> NormalizedChatResponse {
        self.emit_done_once(on_event);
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
        agent_llm::recover_tool_calls_from_reasoning(
            &mut tool_calls,
            &content,
            &self.thinking,
            &self.reasoning,
        );

        NormalizedChatResponse {
            content,
            tool_calls,
            usage: self.usage,
            finish_reason: self.finish_reason,
            model: self.model,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn builds_openai_payload_with_multimodal_tools_and_completion_tokens() {
        let msgs = vec![
            Message::system("You are helpful"),
            Message::user_with_images("Check image", vec!["iVBORw0KGgo".to_string()]),
        ];
        let tools = vec![agent_types::ToolSpec {
            name: "grid__read".to_string(),
            description: "Read sheet".to_string(),
            input_schema: json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "type": "object",
                "properties": { "range": { "type": "string" } }
            }),
        }];

        let payload = build_openai_payload("o3-mini", &msgs, &tools, Some(2048), Some(0.2), true);
        assert_eq!(payload["max_completion_tokens"], 2048);
        assert!(payload.get("max_tokens").is_none());
        assert!(
            payload.get("temperature").is_none(),
            "reasoning models must omit temperature"
        );
        assert!(
            payload["prompt_cache_key"]
                .as_str()
                .is_some_and(|k| k.starts_with("eaa-")),
            "deterministic prompt_cache_key must be present"
        );
        assert_eq!(payload["stream"], true);
        assert_eq!(payload["stream_options"]["include_usage"], true);
        assert_eq!(
            payload["messages"][1]["content"][1]["image_url"]["url"],
            "data:image/png;base64,iVBORw0KGgo"
        );
        assert!(payload["tools"][0]["function"]["parameters"].get("$schema").is_none());
    }

    #[test]
    fn openai_stream_handles_omitted_tool_call_index_and_stream_options_compat() {
        assert!(supports_stream_options("https://api.openai.com/v1"));
        assert!(supports_stream_options("https://openrouter.ai/api/v1"));
        assert!(!supports_stream_options("https://internal-vllm.corp.local/v1"));

        let mut state = OpenAiStreamState::new("gpt-4o");
        state
            .process_sse_data(
                r#"{"choices":[{"delta":{"tool_calls":[{"id":"call_a","function":{"name":"tool_a","arguments":"{\"x\":1}"}}]}}]}"#,
                None,
            )
            .unwrap();
        state
            .process_sse_data(
                r#"{"choices":[{"delta":{"tool_calls":[{"id":"call_b","function":{"name":"tool_b","arguments":"{\"y\":2}"}}]},"finish_reason":"tool_calls"}]}"#,
                None,
            )
            .unwrap();
        let res = state.finalize(None);
        assert_eq!(res.tool_calls.len(), 2);
        assert_eq!(res.tool_calls[0].name, "tool_a");
        assert_eq!(res.tool_calls[1].name, "tool_b");
    }

    #[tokio::test]
    async fn streams_split_sse_chunks_with_tool_calls_and_usage() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await;

            let sse = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: text/event-stream\r\n",
                "Transfer-Encoding: chunked\r\n\r\n"
            );
            sock.write_all(sse.as_bytes()).await.unwrap();

            let chunks = [
                "data: {\"model\":\"gpt-4o-mini\",\"choices\":[{\"delta\":{\"content\":\"Hi \"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"grid__read\",\"arguments\":\"{\\\"range\\\":\"}}]}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"A1\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":25,\"prompt_tokens_details\":{\"cached_tokens\":40}}}\n\n",
                "data: [DONE]\n\n",
            ];
            for ch in chunks {
                let frame = format!("{:X}\r\n{}\r\n", ch.len(), ch);
                sock.write_all(frame.as_bytes()).await.unwrap();
            }
            sock.write_all(b"0\r\n\r\n").await.unwrap();
        });

        let mut cfg = GatewayProviderConfig::new(
            "openai-test",
            ProviderKind::OpenAiCompatible,
            format!("http://{addr}"),
            "gpt-4o-mini",
        );
        cfg.api_key = Some("sk-test".to_string());
        let provider = OpenAiGatewayProvider::from_config(cfg, RetryPolicy::default()).unwrap();

        let events: Arc<Mutex<Vec<StreamEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_cb = Arc::clone(&events);
        let cb: StreamEventCallback = Arc::new(move |ev| {
            events_cb.lock().unwrap().push(ev);
        });

        let resp = provider
            .chat_stream_normalized(
                ChatRequest {
                    messages: vec![Message::user("hi")],
                    tools: Vec::new(),
                },
                &GatewayRequestOptions::default(),
                Some(cb),
            )
            .await
            .unwrap();

        server.await.unwrap();
        assert_eq!(resp.content, "Hi ");
        assert_eq!(resp.tool_calls.len(), 1);
        assert_eq!(resp.tool_calls[0].name, "grid__read");
        assert_eq!(resp.tool_calls[0].arguments, json!({"range": "A1"}));
        assert_eq!(resp.usage.prompt_tokens, 100);
        assert_eq!(resp.usage.completion_tokens, 25);
        assert_eq!(resp.usage.cache_read_tokens, 40);
        assert_eq!(resp.finish_reason.as_deref(), Some("tool_calls"));

        let recorded = events.lock().unwrap();
        assert!(recorded.iter().any(|e| matches!(e, StreamEvent::TextDelta(s) if s == "Hi ")));
        assert!(recorded.iter().any(|e| matches!(e, StreamEvent::Done { .. })));
    }

    #[test]
    fn openai_payload_matches_synthesized_tool_call_ids_and_recovers_reasoning_calls() {
        let msgs = vec![
            Message::user("Inspect workspace"),
            Message {
                role: MessageRole::Assistant,
                content: String::new(),
                tool_calls: vec![
                    ToolCall {
                        id: None,
                        name: "tool_a".to_string(),
                        arguments: json!({}),
                    },
                    ToolCall {
                        id: None,
                        name: "tool_b".to_string(),
                        arguments: json!({}),
                    },
                ],
                tool_name: None,
                tool_call_id: None,
                images: Vec::new(),
            },
            Message::tool_result("tool_a", None, "ok_a"),
            Message::tool_result("tool_b", None, "ok_b"),
        ];

        let payload = build_openai_payload("gpt-4o", &msgs, &[], None, None, false);
        assert_eq!(
            payload["messages"][2]["tool_call_id"],
            payload["messages"][1]["tool_calls"][0]["id"]
        );
        assert_eq!(
            payload["messages"][3]["tool_call_id"],
            payload["messages"][1]["tool_calls"][1]["id"]
        );

        let non_stream_raw = r#"{
            "model": "deepseek-r1",
            "choices": [{
                "message": {
                    "content": "",
                    "reasoning_content": "Calling tool now <tool_call>{\"name\":\"photo__doc_new\",\"arguments\":{\"width\":1920}}</tool_call>"
                },
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 20, "completion_tokens": 10}
        }"#;
        let parsed = parse_openai_response(non_stream_raw, "deepseek-r1").unwrap();
        assert_eq!(parsed.tool_calls.len(), 1);
        assert_eq!(parsed.tool_calls[0].name, "photo__doc_new");
        assert_eq!(parsed.tool_calls[0].arguments["width"], 1920);

        let mut stream_state = OpenAiStreamState::new("deepseek-r1");
        stream_state
            .process_sse_data(
                r#"{"choices":[{"delta":{"reasoning_content":"Think... <tool_call>{\"name\":\"file__list_dir\","}}]}"#,
                None,
            )
            .unwrap();
        stream_state
            .process_sse_data(
                r#"{"choices":[{"delta":{"reasoning_content":"\"arguments\":{\"path\":\".\"}}</tool_call>"},"finish_reason":"stop"}]}"#,
                None,
            )
            .unwrap();
        let streamed = stream_state.finalize(None);
        assert_eq!(streamed.tool_calls.len(), 1);
        assert_eq!(streamed.tool_calls[0].name, "file__list_dir");
        assert_eq!(streamed.tool_calls[0].arguments["path"], ".");
    }

    #[test]
    fn builds_and_parses_openai_embeddings_payload_and_response() {
        let inputs = vec!["hello world".to_string(), "xin chào".to_string()];
        let payload = build_openai_embeddings_payload("text-embedding-3-small", &inputs, Some(384));
        assert_eq!(payload["model"], "text-embedding-3-small");
        assert_eq!(payload["input"], json!(["hello world", "xin chào"]));
        assert_eq!(payload["encoding_format"], "float");
        assert_eq!(payload["dimensions"], 384);

        let payload_no_dim =
            build_openai_embeddings_payload("text-embedding-3-small", &inputs, None);
        assert!(payload_no_dim.get("dimensions").is_none());

        // Out-of-order indices should be sorted and L2-normalized
        let raw = r#"{
            "object": "list",
            "model": "text-embedding-3-small",
            "data": [
                {"object": "embedding", "index": 1, "embedding": [0.0, 3.0, 4.0]},
                {"object": "embedding", "index": 0, "embedding": [3.0, 4.0, 0.0]}
            ],
            "usage": {"prompt_tokens": 12, "total_tokens": 12}
        }"#;
        let parsed =
            parse_openai_embeddings_response(raw, "text-embedding-3-small", 2).unwrap();
        assert_eq!(parsed.dim, 3);
        assert_eq!(parsed.model, "text-embedding-3-small");
        assert_eq!(parsed.usage.prompt_tokens, 12);
        assert_eq!(parsed.embeddings.len(), 2);
        assert!((parsed.embeddings[0][0] - 0.6).abs() < 1e-5);
        assert!((parsed.embeddings[0][1] - 0.8).abs() < 1e-5);
        assert!((parsed.embeddings[1][1] - 0.6).abs() < 1e-5);
        assert!((parsed.embeddings[1][2] - 0.8).abs() < 1e-5);

        let cfg = GatewayProviderConfig::new(
            "oa",
            ProviderKind::OpenAiCompatible,
            "https://api.openai.com",
            "text-embedding-3-small",
        );
        let provider = OpenAiGatewayProvider::from_config(cfg, RetryPolicy::default()).unwrap();
        assert_eq!(
            provider.embeddings_endpoint_url(),
            "https://api.openai.com/v1/embeddings"
        );
    }

    #[tokio::test]
    async fn embed_batch_runs_multiple_chunks_concurrently_preserving_order() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));

        let srv_in_flight = Arc::clone(&in_flight);
        let srv_max = Arc::clone(&max_in_flight);
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let in_flight = Arc::clone(&srv_in_flight);
                let max_in_flight = Arc::clone(&srv_max);
                tokio::spawn(async move {
                    let cur = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    max_in_flight.fetch_max(cur, Ordering::SeqCst);

                    let mut buf = vec![0u8; 16384];
                    let n = sock.read(&mut buf).await.unwrap();
                    let req_str = String::from_utf8_lossy(&buf[..n]);
                    let body_str = req_str.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
                    let req_json: Value = serde_json::from_str(body_str).unwrap();
                    let inputs = req_json["input"].as_array().unwrap();
                    let items: Vec<Value> = inputs
                        .iter()
                        .enumerate()
                        .map(|(i, v)| {
                            let idx_val: f32 = v.as_str().unwrap().parse().unwrap();
                            json!({
                                "object": "embedding",
                                "index": i,
                                "embedding": [idx_val + 1.0, 0.0]
                            })
                        })
                        .collect();
                    // Delay chunk 0 slightly to exercise out-of-order completion.
                    if inputs[0].as_str() == Some("0") {
                        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                    }
                    let resp_body = json!({
                        "model": "text-embedding-3-small",
                        "data": items,
                        "usage": { "prompt_tokens": inputs.len() as u64, "total_tokens": inputs.len() as u64 }
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        resp_body.len(),
                        resp_body
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });

        let mut cfg = GatewayProviderConfig::new(
            "oa-embed",
            ProviderKind::OpenAiCompatible,
            format!("http://{addr}"),
            "text-embedding-3-small",
        );
        cfg.api_key = Some("sk-test".to_string());
        let provider = OpenAiGatewayProvider::from_config(cfg, RetryPolicy::default()).unwrap();

        let total = DEFAULT_EMBEDDING_BATCH_SIZE * 2 + 5;
        let inputs: Vec<String> = (0..total).map(|i| i.to_string()).collect();
        let resp = provider
            .embed_batch(EmbeddingRequest::new("text-embedding-3-small", inputs))
            .await
            .unwrap();
        server.await.unwrap();

        assert_eq!(resp.embeddings.len(), total);
        assert_eq!(resp.usage.prompt_tokens, total as u64);
        assert!(max_in_flight.load(Ordering::SeqCst) >= 2);
        for (i, emb) in resp.embeddings.iter().enumerate() {
            assert!((emb[0] - 1.0).abs() < 1e-5, "idx {i} normalized={emb:?}");
        }
    }

    #[test]
    fn openai_prompt_cache_key_ignores_dynamic_system_suffixes() {
        let base_sys = "You are Enterprise AI Agent.\n<active_tools>\n- `word__save`\n</active_tools>";
        let k_base = compute_openai_prompt_cache_key(
            "gpt-4o",
            &[Message::system(base_sys)],
            &[],
        )
        .expect("cache key");
        let k_kb = compute_openai_prompt_cache_key(
            "gpt-4o",
            &[Message::system(format!(
                "{base_sys}\n<knowledge>\nDynamic chunk 123\n</knowledge>"
            ))],
            &[],
        )
        .expect("cache key");
        let k_state = compute_openai_prompt_cache_key(
            "gpt-4o",
            &[Message::system(format!(
                "{base_sys}\n<externalized_state>\nSaved: a.docx\n</externalized_state>\n\n[Runtime Model Identity] gpt-4o"
            ))],
            &[],
        )
        .expect("cache key");
        let k_changed = compute_openai_prompt_cache_key(
            "gpt-4o",
            &[Message::system("Different static prefix.")],
            &[],
        )
        .expect("cache key");

        assert_eq!(k_base, k_kb);
        assert_eq!(k_base, k_state);
        assert_ne!(k_base, k_changed);
    }
}
