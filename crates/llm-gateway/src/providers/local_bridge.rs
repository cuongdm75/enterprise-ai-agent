use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use agent_llm::{ChatRequest, LlmProvider, StreamChunkCallback, build_ollama_payload_with_options};
use agent_types::ToolCall;
use async_trait::async_trait;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::embedding::{DEFAULT_EMBEDDING_BATCH_SIZE, estimate_prompt_tokens, l2_normalize};
use crate::normalize::{
    MAX_REQUEST_PAYLOAD_BYTES, NdjsonParser, check_payload_size_bytes, extract_inline_tool_calls,
    is_local_url, normalize_tool_arguments,
};
use crate::providers::openai::{
    build_openai_embeddings_payload, build_openai_payload_with_options,
    consume_openai_stream_response, parse_openai_embeddings_response, parse_openai_response,
    supports_stream_options,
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

#[derive(Clone)]
pub enum LocalBridgeProtocol {
    OllamaNative,
    OpenAiCompatible,
    WrappedProvider(Arc<dyn LlmProvider>),
}

impl fmt::Debug for LocalBridgeProtocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OllamaNative => f.write_str("OllamaNative"),
            Self::OpenAiCompatible => f.write_str("OpenAiCompatible"),
            Self::WrappedProvider(p) => f
                .debug_tuple("WrappedProvider")
                .field(&p.model_name())
                .finish(),
        }
    }
}

pub struct LocalBridgeProvider {
    id: String,
    kind: ProviderKind,
    client: &'static reqwest::Client,
    timeout: Duration,
    ollama_chat_url: String,
    openai_chat_url: String,
    ollama_embed_url: String,
    openai_embed_url: String,
    supports_stream_options: bool,
    model: String,
    max_output_tokens: Option<u64>,
    base_headers: HeaderMap,
    requires_api_key: bool,
    retry: RetryPolicy,
    protocol: LocalBridgeProtocol,
}

impl LocalBridgeProvider {
    pub fn from_config(cfg: GatewayProviderConfig, retry: RetryPolicy) -> GatewayResult<Self> {
        let base_url = cfg.base_url.trim().trim_end_matches('/');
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
        let protocol = if cfg.kind == ProviderKind::Ollama {
            LocalBridgeProtocol::OllamaNative
        } else if base_url.ends_with("/v1") {
            LocalBridgeProtocol::OpenAiCompatible
        } else {
            LocalBridgeProtocol::OllamaNative
        };
        let api_key = cfg.api_key.filter(|k| !k.trim().is_empty());
        let requires_api_key = !is_local_url(base_url) && api_key.is_none();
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

        let (ollama_chat_url, ollama_embed_url) = if base_url.ends_with("/api") {
            (format!("{base_url}/chat"), format!("{base_url}/embed"))
        } else {
            (
                format!("{base_url}/api/chat"),
                format!("{base_url}/api/embed"),
            )
        };
        let (openai_chat_url, openai_embed_url) = if base_url.ends_with("/v1") {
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
        let supports_stream_opts = supports_stream_options(base_url);
        let client = shared_http_client_for_url(base_url);
        Ok(Self {
            id: cfg.id,
            kind: cfg.kind,
            client,
            timeout: Duration::from_secs(cfg.timeout_secs.max(1)),
            ollama_chat_url,
            openai_chat_url,
            ollama_embed_url,
            openai_embed_url,
            supports_stream_options: supports_stream_opts,
            model,
            max_output_tokens: cfg.max_output_tokens.filter(|&n| n > 0),
            base_headers,
            requires_api_key,
            retry,
            protocol,
        })
    }

    pub fn from_wrapped(id: impl Into<String>, provider: Arc<dyn LlmProvider>) -> Self {
        let model = provider.model_name().to_string();
        let mut base_headers = HeaderMap::new();
        base_headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        Self {
            id: id.into(),
            kind: ProviderKind::LocalBridge,
            client: shared_http_client_for_url("http://127.0.0.1:0"),
            timeout: Duration::from_secs(120),
            ollama_chat_url: "http://127.0.0.1:0/api/chat".to_string(),
            openai_chat_url: "http://127.0.0.1:0/v1/chat/completions".to_string(),
            ollama_embed_url: "http://127.0.0.1:0/api/embed".to_string(),
            openai_embed_url: "http://127.0.0.1:0/v1/embeddings".to_string(),
            supports_stream_options: true,
            model,
            max_output_tokens: None,
            base_headers,
            requires_api_key: false,
            retry: RetryPolicy::default(),
            protocol: LocalBridgeProtocol::WrappedProvider(provider),
        }
    }

    pub fn with_protocol(mut self, protocol: LocalBridgeProtocol) -> Self {
        self.protocol = protocol;
        self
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
impl GatewayBackend for LocalBridgeProvider {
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
        match &self.protocol {
            LocalBridgeProtocol::WrappedProvider(inner) => {
                self.max_output_tokens.or_else(|| inner.max_output_tokens())
            }
            LocalBridgeProtocol::OllamaNative | LocalBridgeProtocol::OpenAiCompatible => Some(
                self.max_output_tokens
                    .unwrap_or_else(|| agent_llm::effective_max_output_tokens(&self.model) as u64),
            ),
        }
    }

    async fn chat_normalized(
        &self,
        req: ChatRequest,
        opts: &GatewayRequestOptions,
    ) -> GatewayResult<NormalizedChatResponse> {
        let model = resolve_effective_model(&self.model, opts);
        let max_tokens = Some(resolve_effective_max_output_tokens(
            self.max_output_tokens,
            opts,
            model,
        ));

        match &self.protocol {
            LocalBridgeProtocol::WrappedProvider(inner) => {
                let (resp, finish_reason) = inner.chat_with_meta(req).await?;
                Ok(NormalizedChatResponse {
                    content: resp.content,
                    tool_calls: resp.tool_calls,
                    usage: UsageStats {
                        prompt_tokens: resp.usage.prompt_tokens,
                        completion_tokens: resp.usage.completion_tokens,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                    },
                    finish_reason: finish_reason.or_else(|| Some("stop".to_string())),
                    model: model.to_string(),
                })
            }
            LocalBridgeProtocol::OpenAiCompatible => {
                let headers = self.headers()?;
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
                    &self.openai_chat_url,
                    headers,
                    &body_bytes,
                    Some(self.timeout),
                    &self.retry,
                )
                .await?;
                let raw = resp.text().await?;
                parse_openai_response(&raw, model)
            }
            LocalBridgeProtocol::OllamaNative => {
                let headers = self.headers()?;
                let mut payload =
                    build_ollama_payload_with_options(model, &req.messages, &req.tools, max_tokens);
                apply_ollama_temperature(&mut payload, opts.temperature);
                apply_ollama_response_format(&mut payload, opts.response_format.as_ref());
                let body_bytes = check_payload_size_bytes(&payload, MAX_REQUEST_PAYLOAD_BYTES)?;
                let resp = send_request_with_retry(
                    self.client,
                    &self.id,
                    &self.ollama_chat_url,
                    headers,
                    &body_bytes,
                    Some(self.timeout),
                    &self.retry,
                )
                .await?;
                let raw = resp.text().await?;
                parse_ollama_normalized(&raw, model)
            }
        }
    }

    async fn chat_stream_normalized(
        &self,
        req: ChatRequest,
        opts: &GatewayRequestOptions,
        on_event: Option<StreamEventCallback>,
    ) -> GatewayResult<NormalizedChatResponse> {
        let model = resolve_effective_model(&self.model, opts);
        let max_tokens = Some(resolve_effective_max_output_tokens(
            self.max_output_tokens,
            opts,
            model,
        ));

        match &self.protocol {
            LocalBridgeProtocol::WrappedProvider(inner) => {
                let text_cb: Option<StreamChunkCallback> = on_event.as_ref().map(|cb| {
                    let cb = Arc::clone(cb);
                    Arc::new(move |chunk: &str| {
                        cb(StreamEvent::TextDelta(chunk.to_string()));
                    }) as StreamChunkCallback
                });
                let (resp, finish_reason) = inner.chat_stream_with_meta(req, text_cb).await?;
                let norm = NormalizedChatResponse {
                    content: resp.content,
                    tool_calls: resp.tool_calls,
                    usage: UsageStats {
                        prompt_tokens: resp.usage.prompt_tokens,
                        completion_tokens: resp.usage.completion_tokens,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                    },
                    finish_reason: finish_reason.or_else(|| Some("stop".to_string())),
                    model: model.to_string(),
                };
                if let Some(ref cb) = on_event {
                    for (index, tc) in norm.tool_calls.iter().enumerate() {
                        cb(StreamEvent::ToolCallDelta {
                            index,
                            id: tc.id.clone(),
                            name: Some(tc.name.clone()),
                            arguments_delta: tc.arguments.to_string(),
                        });
                    }
                    cb(StreamEvent::Usage(norm.usage));
                    cb(StreamEvent::Done {
                        finish_reason: norm.finish_reason.clone(),
                    });
                }
                Ok(norm)
            }
            LocalBridgeProtocol::OpenAiCompatible => {
                let headers = self.headers()?;
                let mut payload = build_openai_payload_with_options(
                    model,
                    &req.messages,
                    &req.tools,
                    max_tokens,
                    opts.temperature,
                    true,
                    opts.response_format.as_ref(),
                );
                if !self.supports_stream_options
                    && let Some(obj) = payload.as_object_mut()
                {
                    obj.remove("stream_options");
                }
                let body_bytes = check_payload_size_bytes(&payload, MAX_REQUEST_PAYLOAD_BYTES)?;
                let resp = send_request_with_retry(
                    self.client,
                    &self.id,
                    &self.openai_chat_url,
                    headers,
                    &body_bytes,
                    streaming_request_timeout(self.timeout),
                    &self.retry,
                )
                .await?;
                consume_openai_stream_response(resp, model, on_event).await
            }
            LocalBridgeProtocol::OllamaNative => {
                let headers = self.headers()?;
                let mut payload =
                    build_ollama_payload_with_options(model, &req.messages, &req.tools, max_tokens);
                payload["stream"] = Value::Bool(true);
                apply_ollama_temperature(&mut payload, opts.temperature);
                apply_ollama_response_format(&mut payload, opts.response_format.as_ref());
                let body_bytes = check_payload_size_bytes(&payload, MAX_REQUEST_PAYLOAD_BYTES)?;
                let mut resp = send_request_with_retry(
                    self.client,
                    &self.id,
                    &self.ollama_chat_url,
                    headers,
                    &body_bytes,
                    streaming_request_timeout(self.timeout),
                    &self.retry,
                )
                .await?;

                let is_single_json = resp
                    .headers()
                    .get(CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|ct| ct.to_ascii_lowercase().contains("application/json"));

                if is_single_json {
                    let raw = resp.text().await?;
                    let norm = parse_ollama_normalized(&raw, model)?;
                    emit_normalized_fallback_events(&norm, on_event.as_ref());
                    return Ok(norm);
                }

                let mut parser = NdjsonParser::new();
                let mut state = OllamaNdjsonState::new(model);

                while let Some(chunk) = resp.chunk().await? {
                    parser.push_bytes_with(&chunk, |line| {
                        state.process_line(line, on_event.as_ref())
                    })?;
                }
                parser.finish_with(|line| state.process_line(line, on_event.as_ref()))?;
                Ok(state.finalize(on_event.as_ref()))
            }
        }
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

        match &self.protocol {
            LocalBridgeProtocol::WrappedProvider(_) => Err(GatewayError::UnsupportedOperation {
                provider: self.id.clone(),
                operation: "embed_batch".to_string(),
            }),
            LocalBridgeProtocol::OpenAiCompatible | LocalBridgeProtocol::OllamaNative => {
                let is_openai = matches!(self.protocol, LocalBridgeProtocol::OpenAiCompatible);
                let headers = Arc::new(self.headers()?.clone());
                let url: Arc<str> = Arc::from(if is_openai {
                    self.openai_embed_url.as_str()
                } else {
                    self.ollama_embed_url.as_str()
                });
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
                            let payload = if is_openai {
                                build_openai_embeddings_payload(&model_owned, &chunk, dimensions)
                            } else {
                                json!({
                                    "model": model_owned.as_ref(),
                                    "input": chunk,
                                })
                            };
                            let body_bytes =
                                check_payload_size_bytes(&payload, MAX_REQUEST_PAYLOAD_BYTES)?;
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
                            let raw = resp.text().await?;
                            if is_openai {
                                parse_openai_embeddings_response(&raw, &model_owned, chunk.len())
                            } else {
                                parse_ollama_embed_response(&raw, &model_owned, &chunk)
                            }
                        }
                    },
                )
                .await
            }
        }
    }
}

#[derive(Debug, Deserialize)]
struct OllamaEmbedResponseRaw {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    embeddings: Vec<Vec<f32>>,
    #[serde(default)]
    prompt_eval_count: Option<u64>,
}

fn parse_ollama_embed_response(
    raw: &str,
    fallback_model: &str,
    inputs: &[String],
) -> GatewayResult<EmbeddingResponse> {
    let parsed: OllamaEmbedResponseRaw = serde_json::from_str(raw)?;
    if parsed.embeddings.len() != inputs.len() {
        return Err(GatewayError::InvalidConfig(format!(
            "ollama embedding response count mismatch: expected {}, got {}",
            inputs.len(),
            parsed.embeddings.len()
        )));
    }
    let mut embeddings = Vec::with_capacity(parsed.embeddings.len());
    let mut dim = 0usize;
    for mut vec in parsed.embeddings {
        if dim == 0 {
            dim = vec.len();
        } else if vec.len() != dim {
            return Err(GatewayError::InvalidConfig(format!(
                "inconsistent ollama embedding dimensions: expected {dim}, got {}",
                vec.len()
            )));
        }
        l2_normalize(&mut vec);
        embeddings.push(vec);
    }
    let prompt_tokens = parsed
        .prompt_eval_count
        .filter(|&n| n > 0)
        .unwrap_or_else(|| estimate_prompt_tokens(inputs));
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

fn apply_ollama_temperature(payload: &mut Value, temperature: Option<f32>) {
    let Some(temp) = temperature else {
        return;
    };
    if let Some(opts) = payload.get_mut("options").and_then(|v| v.as_object_mut()) {
        opts.insert("temperature".to_string(), json!(temp));
    } else {
        payload["options"] = json!({ "temperature": temp });
    }
}

fn apply_ollama_response_format(payload: &mut Value, response_format: Option<&ResponseFormat>) {
    let Some(format) = response_format else {
        return;
    };
    payload["format"] = format.to_ollama_value();
}

#[derive(Debug, Deserialize)]
struct OllamaNdjsonChunk {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    message: OllamaNdjsonMessage,
    #[serde(default)]
    done: Option<bool>,
    #[serde(default)]
    done_reason: Option<String>,
    #[serde(default)]
    prompt_eval_count: Option<u64>,
    #[serde(default)]
    eval_count: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
struct OllamaNdjsonMessage {
    #[serde(default)]
    content: String,
    #[serde(default)]
    thinking: String,
    #[serde(default)]
    reasoning: String,
    #[serde(default)]
    reasoning_content: String,
    #[serde(default)]
    tool_calls: Vec<OllamaNdjsonToolCall>,
}

#[derive(Debug, Deserialize)]
struct OllamaNdjsonToolCall {
    #[serde(default)]
    id: Option<String>,
    function: OllamaNdjsonFunction,
}

#[derive(Debug, Deserialize)]
struct OllamaNdjsonFunction {
    name: String,
    #[serde(default)]
    arguments: Value,
}

fn parse_ollama_normalized(raw: &str, fallback_model: &str) -> GatewayResult<NormalizedChatResponse> {
    // Single-pass JSON parse instead of deserializing the response twice.
    let parsed: OllamaNdjsonChunk = serde_json::from_str(raw)?;
    let model = parsed
        .model
        .filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| fallback_model.to_string());
    let finish_reason = parsed.done_reason.filter(|s| !s.is_empty());

    let mut tool_calls: Vec<ToolCall> = parsed
        .message
        .tool_calls
        .into_iter()
        .map(|tc| ToolCall {
            id: tc.id,
            name: tc.function.name,
            arguments: normalize_tool_arguments(tc.function.arguments),
        })
        .collect();

    let mut content = parsed.message.content;
    if tool_calls.is_empty() {
        let (stripped, inline_tcs) = extract_inline_tool_calls(&content);
        if !inline_tcs.is_empty() {
            content = stripped;
            tool_calls = inline_tcs;
        }
    }

    let mut secondary_reasoning = parsed.message.reasoning;
    if !parsed.message.reasoning_content.is_empty() {
        if !secondary_reasoning.is_empty() {
            secondary_reasoning.push('\n');
        }
        secondary_reasoning.push_str(&parsed.message.reasoning_content);
    }
    agent_llm::recover_tool_calls_from_reasoning(
        &mut tool_calls,
        &content,
        &parsed.message.thinking,
        &secondary_reasoning,
    );

    Ok(NormalizedChatResponse {
        content,
        tool_calls,
        usage: UsageStats {
            prompt_tokens: parsed.prompt_eval_count.unwrap_or(0),
            completion_tokens: parsed.eval_count.unwrap_or(0),
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        },
        finish_reason,
        model,
    })
}

struct OllamaNdjsonState {
    model: String,
    content: String,
    thinking: String,
    reasoning: String,
    tool_calls: Vec<ToolCall>,
    usage: UsageStats,
    finish_reason: Option<String>,
    done_emitted: bool,
}

impl OllamaNdjsonState {
    fn new(fallback_model: &str) -> Self {
        Self {
            model: fallback_model.to_string(),
            content: String::new(),
            thinking: String::new(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            usage: UsageStats::default(),
            finish_reason: None,
            done_emitted: false,
        }
    }

    fn process_line(
        &mut self,
        line: &str,
        on_event: Option<&StreamEventCallback>,
    ) -> GatewayResult<()> {
        let chunk: OllamaNdjsonChunk = serde_json::from_str(line)?;
        if let Some(m) = chunk.model
            && !m.trim().is_empty()
        {
            self.model = m;
        }
        if !chunk.message.content.is_empty() {
            self.content.push_str(&chunk.message.content);
            if let Some(cb) = on_event {
                cb(StreamEvent::TextDelta(chunk.message.content));
            }
        }
        if !chunk.message.thinking.is_empty() {
            self.thinking.push_str(&chunk.message.thinking);
        }
        if !chunk.message.reasoning.is_empty() {
            self.reasoning.push_str(&chunk.message.reasoning);
        }
        if !chunk.message.reasoning_content.is_empty() {
            self.reasoning.push_str(&chunk.message.reasoning_content);
        }
        for tc in chunk.message.tool_calls {
            let index = self.tool_calls.len();
            let args = normalize_tool_arguments(tc.function.arguments);
            if let Some(cb) = on_event {
                cb(StreamEvent::ToolCallDelta {
                    index,
                    id: tc.id.clone(),
                    name: Some(tc.function.name.clone()),
                    arguments_delta: args.to_string(),
                });
            }
            self.tool_calls.push(ToolCall {
                id: tc.id,
                name: tc.function.name,
                arguments: args,
            });
        }
        if let Some(pt) = chunk.prompt_eval_count {
            self.usage.prompt_tokens = pt;
        }
        if let Some(ct) = chunk.eval_count {
            self.usage.completion_tokens = ct;
        }
        if let Some(reason) = chunk.done_reason
            && !reason.is_empty()
        {
            self.finish_reason = Some(reason);
        }
        if chunk.done == Some(true) {
            if let Some(cb) = on_event {
                cb(StreamEvent::Usage(self.usage));
                cb(StreamEvent::Done {
                    finish_reason: self.finish_reason.clone(),
                });
            }
            self.done_emitted = true;
        }
        Ok(())
    }

    fn finalize(mut self, on_event: Option<&StreamEventCallback>) -> NormalizedChatResponse {
        if !self.done_emitted {
            if let Some(cb) = on_event {
                cb(StreamEvent::Usage(self.usage));
                cb(StreamEvent::Done {
                    finish_reason: self.finish_reason.clone(),
                });
            }
            self.done_emitted = true;
        }
        let mut content = self.content;
        let mut tool_calls = self.tool_calls;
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
    use agent_llm::{ChatResponse, ScriptedProvider, TokenUsage};
    use agent_types::Message;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn local_bridge_wraps_scripted_provider_and_streams() {
        let scripted = Arc::new(ScriptedProvider::new(vec![ChatResponse {
            content: "local bridge ok".to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage {
                prompt_tokens: 10,
                completion_tokens: 4,
            },
        }]));
        let bridge = LocalBridgeProvider::from_wrapped("local-scripted", scripted);

        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag_cb = Arc::clone(&flag);
        let cb: StreamEventCallback = Arc::new(move |ev| {
            if let StreamEvent::TextDelta(t) = ev
                && t == "local bridge ok"
            {
                flag_cb.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        });

        let resp = bridge
            .chat_stream_normalized(
                ChatRequest {
                    messages: vec![Message::user("ping")],
                    tools: Vec::new(),
                },
                &GatewayRequestOptions::default(),
                Some(cb),
            )
            .await
            .unwrap();
        let saw_delta = flag.load(std::sync::atomic::Ordering::SeqCst);
        assert!(saw_delta);
        assert_eq!(resp.content, "local bridge ok");
        assert_eq!(resp.usage.prompt_tokens, 10);
    }

    #[tokio::test]
    async fn local_bridge_streams_ollama_ndjson_without_api_key() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await;

            let hdr = "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\n\r\n";
            sock.write_all(hdr.as_bytes()).await.unwrap();
            let lines = [
                "{\"model\":\"qwen3:8b\",\"message\":{\"role\":\"assistant\",\"content\":\"Xin \"},\"done\":false}\n",
                "{\"model\":\"qwen3:8b\",\"message\":{\"role\":\"assistant\",\"content\":\"chao\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":12,\"eval_count\":5}\n",
            ];
            for line in lines {
                let frame = format!("{:X}\r\n{}\r\n", line.len(), line);
                sock.write_all(frame.as_bytes()).await.unwrap();
            }
            sock.write_all(b"0\r\n\r\n").await.unwrap();
        });

        let cfg = GatewayProviderConfig::new(
            "local-ollama",
            ProviderKind::LocalBridge,
            format!("http://{addr}"),
            "qwen3:8b",
        );
        let provider = LocalBridgeProvider::from_config(cfg, RetryPolicy::default()).unwrap();
        let resp = provider
            .chat_stream_normalized(
                ChatRequest {
                    messages: vec![Message::user("hi")],
                    tools: Vec::new(),
                },
                &GatewayRequestOptions::default(),
                None,
            )
            .await
            .unwrap();

        server.await.unwrap();
        assert_eq!(resp.content, "Xin chao");
        assert_eq!(resp.usage.prompt_tokens, 12);
        assert_eq!(resp.usage.completion_tokens, 5);
    }

    #[tokio::test]
    async fn local_bridge_sends_reasoning_token_budget_and_recovers_thinking_tool_call() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured_body = Arc::new(std::sync::Mutex::new(String::new()));
        let captured_ref = Arc::clone(&captured_body);

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
            if let Some((_, body)) = req_text.split_once("\r\n\r\n") {
                *captured_ref.lock().unwrap() = body.to_string();
            }

            let hdr = "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\n\r\n";
            sock.write_all(hdr.as_bytes()).await.unwrap();
            let lines = [
                "{\"model\":\"deepseek-v4.1-flash\",\"message\":{\"role\":\"assistant\",\"content\":\"\",\"thinking\":\"Checking file... <tool_call>{\\\"name\\\":\\\"file__write_text\\\",\"},\"done\":false}\n",
                "{\"model\":\"deepseek-v4.1-flash\",\"message\":{\"role\":\"assistant\",\"content\":\"\",\"thinking\":\"\\\"arguments\\\":{\\\"path\\\":\\\"poem.txt\\\",\\\"content\\\":\\\"ok\\\"}}</tool_call>\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":42,\"eval_count\":18}\n",
            ];
            for line in lines {
                let frame = format!("{:X}\r\n{}\r\n", line.len(), line);
                sock.write_all(frame.as_bytes()).await.unwrap();
            }
            sock.write_all(b"0\r\n\r\n").await.unwrap();
        });

        let cfg = GatewayProviderConfig::new(
            "ollama-reasoning",
            ProviderKind::Ollama,
            format!("http://{addr}"),
            "deepseek-v4.1-flash",
        );
        let provider = LocalBridgeProvider::from_config(cfg, RetryPolicy::default()).unwrap();
        assert_eq!(provider.effective_max_output_tokens(), Some(32_768));

        let resp = provider
            .chat_stream_normalized(
                ChatRequest {
                    messages: vec![Message::user("write poem")],
                    tools: Vec::new(),
                },
                &GatewayRequestOptions::default(),
                None,
            )
            .await
            .unwrap();

        server.await.unwrap();

        let sent: Value = serde_json::from_str(&captured_body.lock().unwrap()).unwrap();
        assert_eq!(sent["options"]["num_predict"], 32_768);
        assert!(resp.content.is_empty());
        assert_eq!(resp.tool_calls.len(), 1);
        assert_eq!(resp.tool_calls[0].name, "file__write_text");
        assert_eq!(resp.tool_calls[0].arguments["path"], "poem.txt");
    }
}
