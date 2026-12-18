use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use agent_llm::ChatRequest;
use agent_types::{Message, MessageRole, ToolCall, ToolSpec};
use async_trait::async_trait;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::normalize::{
    MAX_REQUEST_PAYLOAD_BYTES, SseParser, check_payload_size_bytes, compact_json_schema,
    detect_image_media_type, extract_inline_tool_calls, is_local_url, normalize_tool_arguments,
};
use crate::providers::{
    GatewayBackend, apply_extra_headers, emit_normalized_fallback_events,
    resolve_effective_max_output_tokens, resolve_effective_model, send_request_with_retry,
    shared_http_client_for_url, streaming_request_timeout,
};
use crate::types::{
    GatewayError, GatewayProviderConfig, GatewayRequestOptions, GatewayResult,
    NormalizedChatResponse, ProviderKind, RetryPolicy, StreamEvent, StreamEventCallback, UsageStats,
};

const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
const ANTHROPIC_VERSION: &str = "2023-06-01";

#[derive(Debug, Clone)]
pub struct AnthropicProvider {
    client: &'static reqwest::Client,
    timeout: Duration,
    id: String,
    base_url: String,
    model: String,
    max_output_tokens: Option<u64>,
    base_headers: HeaderMap,
    requires_api_key: bool,
    retry: RetryPolicy,
}

impl AnthropicProvider {
    pub fn from_config(cfg: GatewayProviderConfig, retry: RetryPolicy) -> GatewayResult<Self> {
        let trimmed_base = cfg.base_url.trim().trim_end_matches('/');
        let base_url = if trimmed_base.is_empty() {
            DEFAULT_ANTHROPIC_BASE_URL.to_string()
        } else {
            trimmed_base.to_string()
        };
        let api_key = cfg
            .api_key
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty());
        let requires_api_key = !is_local_url(&base_url) && api_key.is_none();

        let mut base_headers = HeaderMap::new();
        base_headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        base_headers.insert(
            HeaderName::from_static("anthropic-version"),
            HeaderValue::from_static(ANTHROPIC_VERSION),
        );
        if let Some(key) = &api_key {
            let val = HeaderValue::from_str(key).map_err(|e| {
                GatewayError::InvalidConfig(format!("invalid anthropic api_key header: {e}"))
            })?;
            base_headers.insert(HeaderName::from_static("x-api-key"), val);
        }
        apply_extra_headers(&mut base_headers, &cfg.extra_headers)?;

        let client = shared_http_client_for_url(&base_url);
        Ok(Self {
            client,
            timeout: Duration::from_secs(cfg.timeout_secs.max(1)),
            id: cfg.id,
            base_url,
            model: cfg.model,
            max_output_tokens: cfg.max_output_tokens.filter(|&n| n > 0),
            base_headers,
            requires_api_key,
            retry,
        })
    }

    pub fn endpoint_url(&self) -> String {
        if self.base_url.ends_with("/v1") {
            format!("{}/messages", self.base_url)
        } else {
            format!("{}/v1/messages", self.base_url)
        }
    }

    fn build_headers(&self) -> GatewayResult<HeaderMap> {
        if self.requires_api_key {
            return Err(GatewayError::MissingApiKey {
                provider: self.id.clone(),
            });
        }
        Ok(self.base_headers.clone())
    }
}

#[async_trait]
impl GatewayBackend for AnthropicProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::Anthropic
    }

    fn model_name(&self) -> &str {
        &self.model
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
        let headers = self.build_headers()?;
        let effective_model = resolve_effective_model(&self.model, opts);
        let max_tokens = Some(resolve_effective_max_output_tokens(
            self.max_output_tokens,
            opts,
            effective_model,
        ));
        let payload = build_anthropic_payload(
            effective_model,
            &req.messages,
            &req.tools,
            max_tokens,
            opts.temperature,
            false,
        );
        let body_bytes = check_payload_size_bytes(&payload, MAX_REQUEST_PAYLOAD_BYTES)?;
        let url = self.endpoint_url();
        let resp = send_request_with_retry(
            self.client,
            &self.id,
            &url,
            &headers,
            &body_bytes,
            Some(self.timeout),
            &self.retry,
        )
        .await?;
        let raw_json = resp.text().await?;
        parse_anthropic_response(&raw_json, effective_model)
    }

    async fn chat_stream_normalized(
        &self,
        req: ChatRequest,
        opts: &GatewayRequestOptions,
        on_event: Option<StreamEventCallback>,
    ) -> GatewayResult<NormalizedChatResponse> {
        let headers = self.build_headers()?;
        let effective_model = resolve_effective_model(&self.model, opts);
        let max_tokens = Some(resolve_effective_max_output_tokens(
            self.max_output_tokens,
            opts,
            effective_model,
        ));
        let payload = build_anthropic_payload(
            effective_model,
            &req.messages,
            &req.tools,
            max_tokens,
            opts.temperature,
            true,
        );
        let body_bytes = check_payload_size_bytes(&payload, MAX_REQUEST_PAYLOAD_BYTES)?;
        let url = self.endpoint_url();
        let mut resp = send_request_with_retry(
            self.client,
            &self.id,
            &url,
            &headers,
            &body_bytes,
            streaming_request_timeout(self.timeout),
            &self.retry,
        )
        .await?;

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
            let normalized = parse_anthropic_response(&raw, effective_model)?;
            emit_normalized_fallback_events(&normalized, on_event.as_ref());
            return Ok(normalized);
        }

        let mut parser = SseParser::new();
        let mut acc = AnthropicStreamAccumulator::new(effective_model);

        while let Some(chunk) = resp.chunk().await? {
            for ev in parser.push_bytes(&chunk) {
                acc.process_event(&self.id, ev.event.as_deref(), &ev.data, on_event.as_ref())?;
            }
        }
        for ev in parser.finish() {
            acc.process_event(&self.id, ev.event.as_deref(), &ev.data, on_event.as_ref())?;
        }

        Ok(acc.finalize(on_event.as_ref()))
    }
}

fn push_anthropic_role_blocks(
    out: &mut Vec<Value>,
    role: &str,
    mut blocks: Vec<Value>,
) {
    if blocks.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.get("role").and_then(|r| r.as_str()) == Some(role)
        && let Some(existing) = last.get_mut("content").and_then(|c| c.as_array_mut())
    {
        existing.append(&mut blocks);
        return;
    }
    out.push(json!({
        "role": role,
        "content": blocks,
    }));
}

pub fn build_anthropic_payload(
    model: &str,
    messages: &[Message],
    tools: &[ToolSpec],
    max_output_tokens: Option<u64>,
    temperature: Option<f32>,
    stream: bool,
) -> Value {
    let mut system_parts: Vec<&str> = Vec::new();
    let mut anthropic_messages: Vec<Value> = Vec::new();
    let mut pending_tool_calls: VecDeque<(String, String)> = VecDeque::new();

    for (msg_idx, m) in messages.iter().enumerate() {
        match m.role {
            MessageRole::System => {
                if !m.content.trim().is_empty() {
                    system_parts.push(m.content.as_str());
                }
            }
            MessageRole::User => {
                let mut blocks = Vec::with_capacity(m.images.len() + 1);
                if !m.content.is_empty() {
                    blocks.push(json!({
                        "type": "text",
                        "text": m.content,
                    }));
                }
                for img in &m.images {
                    let trimmed = img.trim();
                    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                        blocks.push(json!({
                            "type": "image",
                            "source": {
                                "type": "url",
                                "url": trimmed,
                            }
                        }));
                    } else {
                        let (media_type, data) = detect_image_media_type(trimmed);
                        blocks.push(json!({
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": media_type,
                                "data": data,
                            }
                        }));
                    }
                }
                // Anthropic rejects empty text blocks with 400; omit empty user turns.
                push_anthropic_role_blocks(&mut anthropic_messages, "user", blocks);
            }
            MessageRole::Assistant => {
                let mut blocks = Vec::with_capacity(m.tool_calls.len() + 1);
                if !m.content.is_empty() {
                    blocks.push(json!({
                        "type": "text",
                        "text": m.content,
                    }));
                }
                if !m.tool_calls.is_empty() {
                    pending_tool_calls.clear();
                }
                for (tc_idx, tc) in m.tool_calls.iter().enumerate() {
                    let id = tc
                        .id
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| format!("toolu_{msg_idx}_{tc_idx}"));
                    pending_tool_calls.push_back((id.clone(), tc.name.clone()));
                    let input = normalize_tool_arguments(tc.arguments.clone());
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": id,
                        "name": tc.name,
                        "input": input,
                    }));
                }
                // Anthropic rejects empty text blocks with 400; omit empty assistant turns.
                push_anthropic_role_blocks(&mut anthropic_messages, "assistant", blocks);
            }
            MessageRole::Tool => {
                let explicit_id = m
                    .tool_call_id
                    .clone()
                    .filter(|s| !s.trim().is_empty());
                let tool_use_id = if let Some(id) = explicit_id {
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
                        .unwrap_or_else(|| format!("toolu_{msg_idx}"))
                } else if let Some((pid, _)) = pending_tool_calls.pop_front() {
                    pid
                } else {
                    m.tool_name
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| format!("toolu_{msg_idx}"))
                };
                let block = json!({
                    "type": "tool_result",
                    "tool_use_id": tool_use_id,
                    "content": m.content,
                });
                push_anthropic_role_blocks(&mut anthropic_messages, "user", vec![block]);
            }
        }
    }

    // Attach a rolling prompt-cache breakpoint on the second-to-last message turn
    // (the stable prefix right before the latest turn).
    if anthropic_messages.len() >= 2 {
        let bp_idx = anthropic_messages.len() - 2;
        if let Some(content_arr) = anthropic_messages[bp_idx]
            .get_mut("content")
            .and_then(|c| c.as_array_mut())
            && let Some(last_block) = content_arr.last_mut().and_then(|b| b.as_object_mut())
        {
            last_block.insert(
                "cache_control".to_string(),
                json!({ "type": "ephemeral" }),
            );
        }
    }

    let max_tokens = max_output_tokens
        .filter(|&n| n > 0)
        .unwrap_or_else(|| agent_llm::effective_max_output_tokens(model) as u64);

    let mut body = json!({
        "model": model,
        "max_tokens": max_tokens,
        "messages": anthropic_messages,
    });

    if !system_parts.is_empty() {
        body["system"] = json!([{
            "type": "text",
            "text": system_parts.join("\n\n"),
            "cache_control": { "type": "ephemeral" },
        }]);
    }

    if !tools.is_empty() {
        let mut anthropic_tools: Vec<Value> = tools
            .iter()
            .map(|t| {
                let schema = if t.input_schema.is_object() {
                    let mut compacted = compact_json_schema(&t.input_schema);
                    if let Some(obj) = compacted.as_object_mut()
                        && !obj.contains_key("type")
                    {
                        obj.insert("type".to_string(), Value::String("object".to_string()));
                    }
                    compacted
                } else {
                    json!({ "type": "object", "properties": {} })
                };
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": schema,
                })
            })
            .collect();
        if let Some(last_tool) = anthropic_tools.last_mut().and_then(|t| t.as_object_mut()) {
            last_tool.insert(
                "cache_control".to_string(),
                json!({ "type": "ephemeral" }),
            );
        }
        body["tools"] = Value::Array(anthropic_tools);
    }

    if let Some(temp) = temperature {
        body["temperature"] = json!(temp);
    }

    if stream {
        body["stream"] = Value::Bool(true);
    }

    body
}

#[derive(Debug, Deserialize)]
struct AnthropicRawResponse {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    content: Vec<AnthropicRawBlock>,
    #[serde(default)]
    stop_reason: Option<String>,
    #[serde(default)]
    usage: Option<AnthropicRawUsage>,
}

#[derive(Debug, Deserialize)]
struct AnthropicRawBlock {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    input: Option<Value>,
}

#[derive(Debug, Deserialize, Default)]
struct AnthropicRawUsage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    cache_read_input_tokens: u64,
    #[serde(default)]
    cache_creation_input_tokens: u64,
}

pub fn parse_anthropic_response(
    raw_json: &str,
    fallback_model: &str,
) -> GatewayResult<NormalizedChatResponse> {
    let parsed: AnthropicRawResponse = serde_json::from_str(raw_json)?;
    let mut text_parts = Vec::new();
    let mut tool_calls = Vec::new();

    for (idx, block) in parsed.content.into_iter().enumerate() {
        match block.kind.as_str() {
            "text" => {
                if let Some(t) = block.text {
                    text_parts.push(t);
                }
            }
            "tool_use" => {
                if let Some(name) = block.name.filter(|s| !s.trim().is_empty()) {
                    let id = block
                        .id
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| format!("toolu_{idx}"));
                    let arguments = normalize_tool_arguments(block.input.unwrap_or_else(|| json!({})));
                    tool_calls.push(ToolCall {
                        id: Some(id),
                        name,
                        arguments,
                    });
                }
            }
            _ => {}
        }
    }

    let raw_text = text_parts.concat();
    let content = if tool_calls.is_empty() {
        let (cleaned, extracted) = extract_inline_tool_calls(&raw_text);
        tool_calls = extracted;
        cleaned
    } else {
        raw_text
    };

    let usage = parsed
        .usage
        .map(|u| UsageStats {
            prompt_tokens: u.input_tokens,
            completion_tokens: u.output_tokens,
            cache_read_tokens: u.cache_read_input_tokens,
            cache_write_tokens: u.cache_creation_input_tokens,
        })
        .unwrap_or_default();

    let model = parsed
        .model
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| fallback_model.to_string());

    Ok(NormalizedChatResponse {
        content,
        tool_calls,
        usage,
        finish_reason: parsed.stop_reason,
        model,
    })
}

enum AnthropicStreamBlock {
    Text,
    ToolUse {
        id: Option<String>,
        name: String,
        input_json: String,
        initial_input: Option<Value>,
    },
}

struct AnthropicStreamAccumulator {
    model: String,
    content: String,
    usage: UsageStats,
    finish_reason: Option<String>,
    blocks: BTreeMap<usize, AnthropicStreamBlock>,
    usage_emitted: bool,
    done_emitted: bool,
}

impl AnthropicStreamAccumulator {
    fn new(fallback_model: &str) -> Self {
        Self {
            model: fallback_model.to_string(),
            content: String::new(),
            usage: UsageStats::default(),
            finish_reason: None,
            blocks: BTreeMap::new(),
            usage_emitted: false,
            done_emitted: false,
        }
    }

    fn process_event(
        &mut self,
        provider_id: &str,
        event_name: Option<&str>,
        raw_data: &str,
        on_event: Option<&StreamEventCallback>,
    ) -> GatewayResult<()> {
        let trimmed = raw_data.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return Ok(());
        }

        let v: Value = serde_json::from_str(trimmed)?;
        let kind = event_name
            .filter(|s| !s.is_empty())
            .or_else(|| v.get("type").and_then(|t| t.as_str()))
            .unwrap_or("");

        match kind {
            "message_start" => {
                if let Some(msg) = v.get("message") {
                    if let Some(m) = msg.get("model").and_then(|x| x.as_str())
                        && !m.trim().is_empty()
                    {
                        self.model = m.to_string();
                    }
                    if let Some(u) = msg.get("usage") {
                        self.merge_usage(u);
                    }
                }
            }
            "content_block_start" => {
                let index = v.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as usize;
                if let Some(cb) = v.get("content_block") {
                    let cb_type = cb.get("type").and_then(|t| t.as_str()).unwrap_or("");
                    match cb_type {
                        "text" => {
                            self.blocks.insert(index, AnthropicStreamBlock::Text);
                            if let Some(t) = cb.get("text").and_then(|x| x.as_str())
                                && !t.is_empty()
                            {
                                self.content.push_str(t);
                                if let Some(callback) = on_event {
                                    callback(StreamEvent::TextDelta(t.to_string()));
                                }
                            }
                        }
                        "tool_use" => {
                            let id = cb
                                .get("id")
                                .and_then(|x| x.as_str())
                                .filter(|s| !s.trim().is_empty())
                                .map(str::to_string);
                            let name = cb
                                .get("name")
                                .and_then(|x| x.as_str())
                                .unwrap_or_default()
                                .to_string();
                            let initial_input = cb
                                .get("input")
                                .cloned()
                                .filter(|val| val.as_object().is_some_and(|m| !m.is_empty()));
                            self.blocks.insert(
                                index,
                                AnthropicStreamBlock::ToolUse {
                                    id: id.clone(),
                                    name: name.clone(),
                                    input_json: String::new(),
                                    initial_input,
                                },
                            );
                            if let Some(callback) = on_event {
                                callback(StreamEvent::ToolCallDelta {
                                    index,
                                    id,
                                    name: if name.is_empty() { None } else { Some(name) },
                                    arguments_delta: String::new(),
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            "content_block_delta" => {
                let index = v.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as usize;
                if let Some(delta) = v.get("delta") {
                    let delta_type = delta.get("type").and_then(|t| t.as_str()).unwrap_or("");
                    match delta_type {
                        "text_delta" => {
                            if let Some(t) = delta.get("text").and_then(|x| x.as_str())
                                && !t.is_empty()
                            {
                                self.content.push_str(t);
                                if let Some(callback) = on_event {
                                    callback(StreamEvent::TextDelta(t.to_string()));
                                }
                            }
                        }
                        "input_json_delta" => {
                            if let Some(partial) =
                                delta.get("partial_json").and_then(|x| x.as_str())
                            {
                                let block_id = match self.blocks.get_mut(&index) {
                                    Some(AnthropicStreamBlock::ToolUse {
                                        id, input_json, ..
                                    }) => {
                                        input_json.push_str(partial);
                                        id.clone()
                                    }
                                    _ => None,
                                };
                                if let Some(callback) = on_event {
                                    callback(StreamEvent::ToolCallDelta {
                                        index,
                                        id: block_id,
                                        name: None,
                                        arguments_delta: partial.to_string(),
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            "content_block_stop" => {}
            "message_delta" => {
                if let Some(delta) = v.get("delta")
                    && let Some(sr) = delta.get("stop_reason").and_then(|x| x.as_str())
                {
                    self.finish_reason = Some(sr.to_string());
                }
                if let Some(u) = v.get("usage") {
                    self.merge_usage(u);
                }
                if let Some(callback) = on_event {
                    callback(StreamEvent::Usage(self.usage));
                    self.usage_emitted = true;
                }
            }
            "message_stop" => {
                if let Some(callback) = on_event {
                    if !self.usage_emitted {
                        callback(StreamEvent::Usage(self.usage));
                        self.usage_emitted = true;
                    }
                    callback(StreamEvent::Done {
                        finish_reason: self.finish_reason.clone(),
                    });
                }
                self.done_emitted = true;
            }
            "error" => {
                let err_type = v
                    .get("error")
                    .and_then(|e| e.get("type"))
                    .and_then(|t| t.as_str())
                    .unwrap_or("");
                let status = match err_type {
                    "rate_limit_error" => 429,
                    "overloaded_error" => 529,
                    "authentication_error" => 401,
                    "permission_error" => 403,
                    "not_found_error" => 404,
                    "invalid_request_error" => 400,
                    _ => 500,
                };
                return Err(GatewayError::Api {
                    provider: provider_id.to_string(),
                    status,
                    body: trimmed.to_string(),
                });
            }
            _ => {}
        }

        Ok(())
    }

    fn merge_usage(&mut self, u: &Value) {
        if let Some(v) = u.get("input_tokens").and_then(|x| x.as_u64())
            && v > 0
        {
            self.usage.prompt_tokens = v;
        }
        if let Some(v) = u.get("output_tokens").and_then(|x| x.as_u64())
            && v > 0
        {
            self.usage.completion_tokens = v;
        }
        if let Some(v) = u.get("cache_read_input_tokens").and_then(|x| x.as_u64())
            && v > 0
        {
            self.usage.cache_read_tokens = v;
        }
        if let Some(v) = u
            .get("cache_creation_input_tokens")
            .and_then(|x| x.as_u64())
            && v > 0
        {
            self.usage.cache_write_tokens = v;
        }
    }

    fn finalize(self, on_event: Option<&StreamEventCallback>) -> NormalizedChatResponse {
        if let Some(callback) = on_event {
            if !self.usage_emitted {
                callback(StreamEvent::Usage(self.usage));
            }
            if !self.done_emitted {
                callback(StreamEvent::Done {
                    finish_reason: self.finish_reason.clone(),
                });
            }
        }

        let mut tool_calls = Vec::new();
        for (idx, block) in self.blocks {
            if let AnthropicStreamBlock::ToolUse {
                id,
                name,
                input_json,
                initial_input,
            } = block
                && !name.trim().is_empty()
            {
                let arguments = if !input_json.trim().is_empty() {
                    normalize_tool_arguments(Value::String(input_json))
                } else if let Some(init) = initial_input {
                    normalize_tool_arguments(init)
                } else {
                    json!({})
                };
                tool_calls.push(ToolCall {
                    id: id.or_else(|| Some(format!("toolu_{idx}"))),
                    name,
                    arguments,
                });
            }
        }

        let content = if tool_calls.is_empty() {
            let (cleaned, extracted) = extract_inline_tool_calls(&self.content);
            tool_calls = extracted;
            cleaned
        } else {
            self.content
        };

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

    #[test]
    fn builds_anthropic_payload_with_system_images_tools_and_merged_tool_results() {
        let messages = vec![
            Message::system("You are concise."),
            Message::system("Follow tool schemas."),
            Message::user_with_images(
                "Inspect this image",
                vec!["data:image/jpeg;base64,/9j/4AAQ".to_string()],
            ),
            Message::assistant(
                "Calling two tools",
                vec![
                    ToolCall {
                        id: Some("call_1".to_string()),
                        name: "read_file".to_string(),
                        arguments: json!({"path": "a.txt"}),
                    },
                    ToolCall {
                        id: Some("call_2".to_string()),
                        name: "list_dir".to_string(),
                        arguments: json!({"path": "."}),
                    },
                ],
            ),
            Message::tool_result("read_file", Some("call_1".to_string()), "hello"),
            Message::tool_result("list_dir", Some("call_2".to_string()), "a.txt"),
        ];

        let tools = vec![ToolSpec {
            name: "read_file".to_string(),
            description: "Read a file".to_string(),
            input_schema: json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "title": "ReadFileArgs",
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string", "examples": ["README.md"] }
                }
            }),
        }];

        let payload = build_anthropic_payload(
            "claude-sonnet-4",
            &messages,
            &tools,
            None,
            Some(0.2),
            false,
        );

        assert_eq!(payload["model"], "claude-sonnet-4");
        assert_eq!(payload["max_tokens"], 16_384);
        assert_eq!(
            payload["system"][0]["text"],
            "You are concise.\n\nFollow tool schemas."
        );
        assert_eq!(payload["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(payload["tools"][0]["cache_control"]["type"], "ephemeral");
        assert!((payload["temperature"].as_f64().unwrap() - 0.2).abs() < 1e-6);

        let msgs = payload["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[0]["content"][0]["type"], "text");
        assert_eq!(msgs[0]["content"][1]["type"], "image");
        assert_eq!(msgs[0]["content"][1]["source"]["type"], "base64");
        assert_eq!(msgs[0]["content"][1]["source"]["media_type"], "image/jpeg");
        assert_eq!(msgs[0]["content"][1]["source"]["data"], "/9j/4AAQ");

        assert_eq!(msgs[1]["role"], "assistant");
        assert_eq!(msgs[1]["content"][0]["type"], "text");
        assert_eq!(msgs[1]["content"][1]["type"], "tool_use");
        assert_eq!(msgs[1]["content"][1]["id"], "call_1");
        assert_eq!(msgs[1]["content"][2]["type"], "tool_use");
        assert_eq!(msgs[1]["content"][2]["id"], "call_2");

        // Consecutive tool results must be merged into a single user message.
        assert_eq!(msgs[2]["role"], "user");
        let merged = msgs[2]["content"].as_array().unwrap();
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0]["type"], "tool_result");
        assert_eq!(merged[0]["tool_use_id"], "call_1");
        assert_eq!(merged[0]["content"], "hello");
        assert_eq!(merged[1]["type"], "tool_result");
        assert_eq!(merged[1]["tool_use_id"], "call_2");
        assert_eq!(merged[1]["content"], "a.txt");

        let schema = &payload["tools"][0]["input_schema"];
        assert!(schema.get("$schema").is_none());
        assert!(schema.get("title").is_none());
        assert!(schema["properties"]["path"].get("examples").is_none());
    }

    #[test]
    fn parses_anthropic_response_with_tool_use_and_cache_usage() {
        let raw = r#"{
            "id": "msg_123",
            "model": "claude-sonnet-4-20250514",
            "stop_reason": "tool_use",
            "content": [
                { "type": "text", "text": "Let me check that." },
                {
                    "type": "tool_use",
                    "id": "toolu_01",
                    "name": "read_file",
                    "input": { "path": "Cargo.toml" }
                }
            ],
            "usage": {
                "input_tokens": 120,
                "output_tokens": 35,
                "cache_read_input_tokens": 40,
                "cache_creation_input_tokens": 10
            }
        }"#;

        let parsed = parse_anthropic_response(raw, "claude-sonnet-4").unwrap();
        assert_eq!(parsed.model, "claude-sonnet-4-20250514");
        assert_eq!(parsed.content, "Let me check that.");
        assert_eq!(parsed.finish_reason.as_deref(), Some("tool_use"));
        assert_eq!(parsed.tool_calls.len(), 1);
        assert_eq!(parsed.tool_calls[0].id.as_deref(), Some("toolu_01"));
        assert_eq!(parsed.tool_calls[0].name, "read_file");
        assert_eq!(parsed.tool_calls[0].arguments["path"], "Cargo.toml");
        assert_eq!(parsed.usage.prompt_tokens, 120);
        assert_eq!(parsed.usage.completion_tokens, 35);
        assert_eq!(parsed.usage.cache_read_tokens, 40);
        assert_eq!(parsed.usage.cache_write_tokens, 10);
    }

    #[test]
    fn parses_anthropic_sse_stream_with_text_and_tool_use() {
        let sse = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-sonnet-4\",\"usage\":{\"input_tokens\":50,\"cache_read_input_tokens\":12,\"cache_creation_input_tokens\":5,\"output_tokens\":0}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello \"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"world\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_99\",\"name\":\"run_cmd\",\"input\":{}}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"cmd\\\":\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"pwd\\\"}\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":22}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        );

        let events_log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log_clone = events_log.clone();
        let cb: StreamEventCallback = std::sync::Arc::new(move |ev| {
            log_clone.lock().unwrap().push(ev);
        });

        let mut parser = SseParser::new();
        let mut acc = AnthropicStreamAccumulator::new("fallback");
        for chunk in sse.as_bytes().chunks(17) {
            for ev in parser.push_bytes(chunk) {
                acc.process_event("anthropic", ev.event.as_deref(), &ev.data, Some(&cb))
                    .unwrap();
            }
        }
        for ev in parser.finish() {
            acc.process_event("anthropic", ev.event.as_deref(), &ev.data, Some(&cb))
                .unwrap();
        }
        let result = acc.finalize(Some(&cb));

        assert_eq!(result.content, "Hello world");
        assert_eq!(result.model, "claude-sonnet-4");
        assert_eq!(result.finish_reason.as_deref(), Some("tool_use"));
        assert_eq!(result.usage.prompt_tokens, 50);
        assert_eq!(result.usage.completion_tokens, 22);
        assert_eq!(result.usage.cache_read_tokens, 12);
        assert_eq!(result.usage.cache_write_tokens, 5);
        assert_eq!(result.tool_calls.len(), 1);
        assert_eq!(result.tool_calls[0].id.as_deref(), Some("toolu_99"));
        assert_eq!(result.tool_calls[0].name, "run_cmd");
        assert_eq!(result.tool_calls[0].arguments["cmd"], "pwd");

        let recorded = events_log.lock().unwrap();
        assert!(recorded.iter().any(|e| matches!(e, StreamEvent::TextDelta(t) if t == "Hello ")));
        assert!(recorded.iter().any(|e| matches!(
            e,
            StreamEvent::ToolCallDelta { index: 1, id: Some(id), name: Some(n), .. }
            if id == "toolu_99" && n == "run_cmd"
        )));
        assert!(recorded.iter().any(|e| matches!(e, StreamEvent::Usage(u) if u.completion_tokens == 22)));
        assert!(recorded.iter().any(|e| matches!(e, StreamEvent::Done { finish_reason: Some(r) } if r == "tool_use")));
    }

    #[test]
    fn endpoint_url_handles_v1_suffix() {
        let cfg1 = GatewayProviderConfig::new(
            "ant",
            ProviderKind::Anthropic,
            "https://api.anthropic.com",
            "claude-sonnet-4",
        );
        assert_eq!(
            AnthropicProvider::from_config(cfg1, RetryPolicy::default())
                .unwrap()
                .endpoint_url(),
            "https://api.anthropic.com/v1/messages"
        );

        let cfg2 = GatewayProviderConfig::new(
            "ant",
            ProviderKind::Anthropic,
            "http://127.0.0.1:8080/v1/",
            "claude-sonnet-4",
        );
        assert_eq!(
            AnthropicProvider::from_config(cfg2, RetryPolicy::default())
                .unwrap()
                .endpoint_url(),
            "http://127.0.0.1:8080/v1/messages"
        );
    }

    #[test]
    fn anthropic_payload_matches_synthesized_tool_use_ids_across_turns() {
        let msgs = vec![
            Message::user("Turn 1"),
            Message {
                role: MessageRole::Assistant,
                content: String::new(),
                tool_calls: vec![
                    ToolCall {
                        id: None,
                        name: "read_a".to_string(),
                        arguments: json!({"p": 1}),
                    },
                    ToolCall {
                        id: None,
                        name: "read_b".to_string(),
                        arguments: json!({"p": 2}),
                    },
                ],
                tool_name: None,
                tool_call_id: None,
                images: Vec::new(),
            },
            Message::tool_result("read_a", None, "res_a"),
            Message::tool_result("read_b", None, "res_b"),
            Message {
                role: MessageRole::Assistant,
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: None,
                    name: "read_a".to_string(),
                    arguments: json!({"p": 3}),
                }],
                tool_name: None,
                tool_call_id: None,
                images: Vec::new(),
            },
            Message::tool_result("read_a", None, "res_a_2"),
        ];

        let payload = build_anthropic_payload("claude-sonnet-4", &msgs, &[], None, None, false);
        let turn1_use_0 = payload["messages"][1]["content"][0]["id"].as_str().unwrap();
        let turn1_use_1 = payload["messages"][1]["content"][1]["id"].as_str().unwrap();
        let turn1_res_0 = payload["messages"][2]["content"][0]["tool_use_id"]
            .as_str()
            .unwrap();
        let turn1_res_1 = payload["messages"][2]["content"][1]["tool_use_id"]
            .as_str()
            .unwrap();
        let turn2_use_0 = payload["messages"][3]["content"][0]["id"].as_str().unwrap();
        let turn2_res_0 = payload["messages"][4]["content"][0]["tool_use_id"]
            .as_str()
            .unwrap();

        assert_eq!(turn1_res_0, turn1_use_0);
        assert_eq!(turn1_res_1, turn1_use_1);
        assert_eq!(turn2_res_0, turn2_use_0);
        assert_ne!(turn1_use_0, turn1_use_1);
        assert_ne!(turn1_use_0, turn2_use_0);
    }

    #[test]
    fn anthropic_handles_image_urls_null_schema_empty_turns_and_sse_error_mapping() {
        let msgs = vec![
            Message::system("Be helpful"),
            Message::user_with_images(
                "Look at this",
                vec!["https://example.com/photo.png".to_string()],
            ),
            Message::assistant("", vec![]),
            Message::user("Follow up"),
        ];
        let tools = vec![ToolSpec {
            name: "ping".into(),
            description: "Ping".into(),
            input_schema: Value::Null,
        }];
        let payload = build_anthropic_payload("claude-sonnet-4", &msgs, &tools, None, None, false);
        assert_eq!(payload["tools"][0]["input_schema"]["type"], "object");
        assert_eq!(payload["tools"][0]["cache_control"]["type"], "ephemeral");

        let serialized_msgs = payload["messages"].as_array().unwrap();
        // Empty assistant turn is omitted; consecutive user messages merge.
        assert_eq!(serialized_msgs[0]["content"][1]["source"]["type"], "url");
        assert_eq!(
            serialized_msgs[0]["content"][1]["source"]["url"],
            "https://example.com/photo.png"
        );

        // SSE error mapping and merge_usage guard against input_tokens: 0 overwrite.
        let mut acc = AnthropicStreamAccumulator::new("claude-sonnet-4");
        acc.process_event(
            "ant",
            Some("message_start"),
            r#"{"type":"message_start","message":{"model":"claude-sonnet-4","usage":{"input_tokens":150,"output_tokens":0}}}"#,
            None,
        )
        .unwrap();
        acc.process_event(
            "ant",
            Some("message_delta"),
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":0,"output_tokens":42}}"#,
            None,
        )
        .unwrap();
        let res = acc.finalize(None);
        assert_eq!(res.usage.prompt_tokens, 150);
        assert_eq!(res.usage.completion_tokens, 42);

        let mut err_acc = AnthropicStreamAccumulator::new("claude-sonnet-4");
        let err = err_acc
            .process_event(
                "ant",
                Some("error"),
                r#"{"type":"error","error":{"type":"rate_limit_error","message":"too fast"}}"#,
                None,
            )
            .unwrap_err();
        assert!(matches!(err, GatewayError::Api { status: 429, .. }));
    }
}
