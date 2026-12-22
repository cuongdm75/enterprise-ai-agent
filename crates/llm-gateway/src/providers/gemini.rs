use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use agent_llm::ChatRequest;
use agent_types::{Message, MessageRole, ToolCall, ToolSpec};
use async_trait::async_trait;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::embedding::{DEFAULT_EMBEDDING_BATCH_SIZE, estimate_prompt_tokens, l2_normalize};
use crate::normalize::{
    DEFAULT_MAX_OUTPUT_TOKENS, MAX_REQUEST_PAYLOAD_BYTES, SseParser, check_payload_size_bytes,
    detect_image_media_type, extract_inline_tool_calls, is_local_url, normalize_tool_arguments,
};
use crate::providers::{
    DEFAULT_EMBED_CONCURRENCY, GatewayBackend, apply_extra_headers, embed_chunks_concurrently,
    emit_normalized_fallback_events, resolve_effective_max_output_tokens, resolve_effective_model,
    send_request_with_retry, shared_http_client_for_url, streaming_request_timeout,
};
use crate::types::{
    EmbeddingRequest, EmbeddingResponse, GatewayError, GatewayProviderConfig,
    GatewayRequestOptions, GatewayResult, NormalizedChatResponse, ProviderKind, RetryPolicy,
    StreamEvent, StreamEventCallback, UsageStats,
};

const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com";

#[derive(Debug, Clone)]
pub struct GeminiProvider {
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

impl GeminiProvider {
    pub fn from_config(cfg: GatewayProviderConfig, retry: RetryPolicy) -> GatewayResult<Self> {
        let trimmed_base = cfg.base_url.trim().trim_end_matches('/');
        let base_url = if trimmed_base.is_empty() {
            DEFAULT_GEMINI_BASE_URL.to_string()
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
        if let Some(key) = &api_key {
            let val = HeaderValue::from_str(key).map_err(|e| {
                GatewayError::InvalidConfig(format!("invalid gemini api_key header: {e}"))
            })?;
            base_headers.insert(HeaderName::from_static("x-goog-api-key"), val);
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

    pub fn endpoint_url(&self, model: &str, stream: bool) -> String {
        let clean_model = model.trim().strip_prefix("models/").unwrap_or(model.trim());
        let action = if stream {
            "streamGenerateContent?alt=sse"
        } else {
            "generateContent"
        };
        if self.base_url.ends_with("/v1beta") || self.base_url.ends_with("/v1") {
            format!("{}/models/{clean_model}:{action}", self.base_url)
        } else {
            format!("{}/v1beta/models/{clean_model}:{action}", self.base_url)
        }
    }

    pub fn batch_embed_endpoint_url(&self, model: &str) -> String {
        let clean_model = model.trim().strip_prefix("models/").unwrap_or(model.trim());
        if self.base_url.ends_with("/v1beta") || self.base_url.ends_with("/v1") {
            format!("{}/models/{clean_model}:batchEmbedContents", self.base_url)
        } else {
            format!(
                "{}/v1beta/models/{clean_model}:batchEmbedContents",
                self.base_url
            )
        }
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
impl GatewayBackend for GeminiProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::Gemini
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
        let effective_model = resolve_effective_model(&self.model, opts);
        let max_tokens = Some(resolve_effective_max_output_tokens(
            self.max_output_tokens,
            opts,
            effective_model,
        ));
        let payload =
            build_gemini_payload(&req.messages, &req.tools, max_tokens, opts.temperature);
        let body_bytes = check_payload_size_bytes(&payload, MAX_REQUEST_PAYLOAD_BYTES)?;
        let url = self.endpoint_url(effective_model, false);
        let resp = send_request_with_retry(
            self.client,
            &self.id,
            &url,
            headers,
            &body_bytes,
            Some(self.timeout),
            &self.retry,
        )
        .await?;
        let raw_json = resp.text().await?;
        parse_gemini_response(&raw_json, effective_model)
    }

    async fn chat_stream_normalized(
        &self,
        req: ChatRequest,
        opts: &GatewayRequestOptions,
        on_event: Option<StreamEventCallback>,
    ) -> GatewayResult<NormalizedChatResponse> {
        let headers = self.headers()?;
        let effective_model = resolve_effective_model(&self.model, opts);
        let max_tokens = Some(resolve_effective_max_output_tokens(
            self.max_output_tokens,
            opts,
            effective_model,
        ));
        let payload =
            build_gemini_payload(&req.messages, &req.tools, max_tokens, opts.temperature);
        let body_bytes = check_payload_size_bytes(&payload, MAX_REQUEST_PAYLOAD_BYTES)?;
        let url = self.endpoint_url(effective_model, true);
        let mut resp = send_request_with_retry(
            self.client,
            &self.id,
            &url,
            headers,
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
            let normalized = parse_gemini_response(&raw, effective_model)?;
            emit_normalized_fallback_events(&normalized, on_event.as_ref());
            return Ok(normalized);
        }

        let mut parser = SseParser::new();
        let mut acc = GeminiStreamAccumulator::new(effective_model);

        while let Some(chunk) = resp.chunk().await? {
            parser.push_bytes_with(&chunk, |ev| {
                acc.process_event(&ev.data, on_event.as_ref())
            })?;
        }
        parser.finish_with(|ev| acc.process_event(&ev.data, on_event.as_ref()))?;

        Ok(acc.finalize(on_event.as_ref()))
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
        let url: Arc<str> = Arc::from(self.batch_embed_endpoint_url(model));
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
                    let payload = build_gemini_batch_embed_payload(&model_owned, &chunk, dimensions);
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
                    parse_gemini_batch_embed_response(&raw_body, &model_owned, &chunk)
                }
            },
        )
        .await
    }
}

pub fn build_gemini_batch_embed_payload(
    model: &str,
    inputs: &[String],
    dimensions: Option<usize>,
) -> Value {
    let clean_model = model.trim().strip_prefix("models/").unwrap_or(model.trim());
    let model_resource = format!("models/{clean_model}");
    let requests: Vec<Value> = inputs
        .iter()
        .map(|text| {
            let mut item = json!({
                "model": model_resource,
                "content": {
                    "parts": [{ "text": text }]
                }
            });
            if let Some(dim) = dimensions.filter(|&d| d > 0)
                && let Some(obj) = item.as_object_mut()
            {
                obj.insert("outputDimensionality".to_string(), json!(dim));
            }
            item
        })
        .collect();
    json!({ "requests": requests })
}

#[derive(Debug, Deserialize)]
struct GeminiBatchEmbedResponseRaw {
    #[serde(default)]
    embeddings: Vec<GeminiEmbeddingValuesRaw>,
    #[serde(default, rename = "usageMetadata")]
    usage_metadata: Option<GeminiEmbedUsageRaw>,
}

#[derive(Debug, Deserialize)]
struct GeminiEmbeddingValuesRaw {
    values: Vec<f32>,
}

#[derive(Debug, Deserialize)]
struct GeminiEmbedUsageRaw {
    #[serde(default, rename = "promptTokenCount")]
    prompt_token_count: u64,
    #[serde(default, rename = "totalTokenCount")]
    total_token_count: u64,
}

pub fn parse_gemini_batch_embed_response(
    raw: &str,
    model: &str,
    inputs: &[String],
) -> GatewayResult<EmbeddingResponse> {
    let parsed: GeminiBatchEmbedResponseRaw = serde_json::from_str(raw)?;
    if parsed.embeddings.len() != inputs.len() {
        return Err(GatewayError::InvalidConfig(format!(
            "gemini embedding response count mismatch: expected {}, got {}",
            inputs.len(),
            parsed.embeddings.len()
        )));
    }

    let mut embeddings = Vec::with_capacity(parsed.embeddings.len());
    let mut dim = 0usize;
    for mut item in parsed.embeddings {
        if dim == 0 {
            dim = item.values.len();
        } else if item.values.len() != dim {
            return Err(GatewayError::InvalidConfig(format!(
                "inconsistent gemini embedding dimensions: expected {dim}, got {}",
                item.values.len()
            )));
        }
        l2_normalize(&mut item.values);
        embeddings.push(item.values);
    }

    let prompt_tokens = parsed
        .usage_metadata
        .as_ref()
        .map(|u| {
            if u.prompt_token_count > 0 {
                u.prompt_token_count
            } else {
                u.total_token_count
            }
        })
        .filter(|&t| t > 0)
        .unwrap_or_else(|| estimate_prompt_tokens(inputs));

    Ok(EmbeddingResponse {
        embeddings,
        dim,
        model: model.to_string(),
        usage: UsageStats {
            prompt_tokens,
            completion_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        },
    })
}

const MAX_THOUGHT_SIGNATURES: usize = 512;

#[derive(Default)]
struct ThoughtSignatureCache {
    map: HashMap<String, String>,
    order: VecDeque<String>,
}

static THOUGHT_SIGNATURE_CACHE: OnceLock<RwLock<ThoughtSignatureCache>> = OnceLock::new();

fn thought_sig_cache() -> &'static RwLock<ThoughtSignatureCache> {
    THOUGHT_SIGNATURE_CACHE.get_or_init(|| RwLock::new(ThoughtSignatureCache::default()))
}

fn record_thought_signature(call_id: &str, fn_name: &str, signature: &str) {
    let sig = signature.trim();
    if sig.is_empty() {
        return;
    }
    let key = format!("{call_id}\x1f{fn_name}");
    if let Ok(mut guard) = thought_sig_cache().write() {
        if let Some(existing) = guard.map.get_mut(&key) {
            existing.clear();
            existing.push_str(sig);
            return;
        }
        if guard.order.len() >= MAX_THOUGHT_SIGNATURES
            && let Some(oldest) = guard.order.pop_front()
        {
            guard.map.remove(&oldest);
        }
        guard.order.push_back(key.clone());
        guard.map.insert(key, sig.to_string());
    }
}

fn lookup_thought_signature(call_id: Option<&str>, fn_name: &str) -> Option<String> {
    let id = call_id.map(str::trim).filter(|s| !s.is_empty())?;
    let guard = thought_sig_cache().read().ok()?;
    if guard.map.is_empty() {
        return None;
    }
    let key = format!("{id}\x1f{fn_name}");
    guard.map.get(&key).cloned()
}

fn guess_image_mime_from_url(url: &str) -> &'static str {
    let path = url
        .split('?')
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    if path.ends_with(".jpg") || path.ends_with(".jpeg") {
        "image/jpeg"
    } else if path.ends_with(".webp") {
        "image/webp"
    } else if path.ends_with(".gif") {
        "image/gif"
    } else {
        "image/png"
    }
}

pub fn sanitize_gemini_schema(value: &Value) -> Value {
    let mut defs: HashMap<&str, &Value> = HashMap::new();
    if let Value::Object(map) = value {
        for def_key in ["$defs", "definitions"] {
            if let Some(Value::Object(def_map)) = map.get(def_key) {
                for (name, schema) in def_map {
                    if !schema.is_null() {
                        defs.insert(name.as_str(), schema);
                    }
                }
            }
        }
    }
    strip_gemini_rejected_keys(value, &defs, 0)
}

fn strip_gemini_rejected_keys(
    value: &Value,
    defs: &HashMap<&str, &Value>,
    depth: usize,
) -> Value {
    match value {
        Value::Object(map) => {
            // Resolve local $ref against $defs / definitions when depth allows.
            if depth < 8
                && let Some(ref_str) = map.get("$ref").and_then(Value::as_str)
            {
                let def_name = ref_str
                    .strip_prefix("#/$defs/")
                    .or_else(|| ref_str.strip_prefix("#/definitions/"));
                if let Some(name) = def_name
                    && let Some(target) = defs.get(name)
                {
                    return strip_gemini_rejected_keys(target, defs, depth + 1);
                }
            }

            // Unwrap nullable anyOf / oneOf: [T, {"type": "null"}] -> T + nullable: true.
            for union_key in ["anyOf", "oneOf"] {
                if let Some(Value::Array(variants)) = map.get(union_key)
                    && variants.len() == 2
                {
                    let is_null_branch = |v: &Value| {
                        v.get("type").and_then(Value::as_str) == Some("null")
                    };
                    let non_null = if is_null_branch(&variants[0]) {
                        Some(&variants[1])
                    } else if is_null_branch(&variants[1]) {
                        Some(&variants[0])
                    } else {
                        None
                    };
                    if let Some(branch) = non_null {
                        let mut resolved = strip_gemini_rejected_keys(branch, defs, depth + 1);
                        if let Some(obj) = resolved.as_object_mut() {
                            obj.insert("nullable".to_string(), Value::Bool(true));
                            if let Some(desc) = map.get("description")
                                && !desc.is_null()
                                && !desc.as_str().is_some_and(|s| s.trim().is_empty())
                                && !obj.contains_key("description")
                            {
                                obj.insert("description".to_string(), desc.clone());
                            }
                        }
                        return resolved;
                    }
                }
            }

            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if v.is_null() {
                    continue;
                }
                if matches!(
                    k.as_str(),
                    "$schema"
                        | "$id"
                        | "$comment"
                        | "$defs"
                        | "definitions"
                        | "$ref"
                        | "examples"
                        | "title"
                        | "additionalProperties"
                        | "default"
                        | "patternProperties"
                        | "exclusiveMinimum"
                        | "exclusiveMaximum"
                        | "propertyNames"
                        | "unevaluatedProperties"
                        | "minProperties"
                        | "maxProperties"
                        | "dependentRequired"
                        | "dependentSchemas"
                        | "if"
                        | "then"
                        | "else"
                        | "not"
                        | "contentEncoding"
                        | "contentMediaType"
                        | "readOnly"
                        | "writeOnly"
                        | "deprecated"
                ) {
                    continue;
                }
                if k == "description" && v.as_str().is_some_and(|s| s.trim().is_empty()) {
                    continue;
                }
                if k == "required" && v.as_array().is_some_and(|arr| arr.is_empty()) {
                    continue;
                }
                if k == "const" {
                    if !map.contains_key("enum") {
                        out.insert("enum".to_string(), Value::Array(vec![v.clone()]));
                    }
                    continue;
                }
                if k == "type"
                    && let Value::Array(types) = v
                {
                    let mut nullable = false;
                    let mut primary: Option<&str> = None;
                    for t in types {
                        if let Some(s) = t.as_str() {
                            if s == "null" {
                                nullable = true;
                            } else if primary.is_none() {
                                primary = Some(s);
                            }
                        }
                    }
                    if let Some(p) = primary {
                        out.insert("type".to_string(), Value::String(p.to_string()));
                    }
                    if nullable {
                        out.insert("nullable".to_string(), Value::Bool(true));
                    }
                    continue;
                }
                if k == "properties"
                    && let Value::Object(props) = v
                {
                    let mut cleaned_props = serde_json::Map::with_capacity(props.len());
                    for (prop_name, prop_schema) in props {
                        cleaned_props.insert(
                            prop_name.clone(),
                            strip_gemini_rejected_keys(prop_schema, defs, depth + 1),
                        );
                    }
                    out.insert(k.clone(), Value::Object(cleaned_props));
                    continue;
                }
                out.insert(k.clone(), strip_gemini_rejected_keys(v, defs, depth + 1));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|item| strip_gemini_rejected_keys(item, defs, depth + 1))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn push_gemini_role_parts(out: &mut Vec<Value>, role: &str, mut parts: Vec<Value>) {
    if parts.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.get("role").and_then(|r| r.as_str()) == Some(role)
        && let Some(existing) = last.get_mut("parts").and_then(|p| p.as_array_mut())
    {
        existing.append(&mut parts);
        return;
    }
    out.push(json!({
        "role": role,
        "parts": parts,
    }));
}

pub fn build_gemini_payload(
    messages: &[Message],
    tools: &[ToolSpec],
    max_output_tokens: Option<u64>,
    temperature: Option<f32>,
) -> Value {
    let mut system_parts: Vec<&str> = Vec::new();
    let mut contents: Vec<Value> = Vec::new();
    let mut call_id_to_name: HashMap<String, String> = HashMap::new();

    for m in messages {
        match m.role {
            MessageRole::System => {
                if !m.content.trim().is_empty() {
                    system_parts.push(m.content.as_str());
                }
            }
            MessageRole::User => {
                let mut parts = Vec::with_capacity(m.images.len() + 1);
                if !m.content.is_empty() || m.images.is_empty() {
                    parts.push(json!({ "text": m.content }));
                }
                for img in &m.images {
                    let trimmed = img.trim();
                    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                        parts.push(json!({
                            "fileData": {
                                "mimeType": guess_image_mime_from_url(trimmed),
                                "fileUri": trimmed,
                            }
                        }));
                    } else {
                        let (mime_type, data) = detect_image_media_type(trimmed);
                        parts.push(json!({
                            "inlineData": {
                                "mimeType": mime_type,
                                "data": data,
                            }
                        }));
                    }
                }
                push_gemini_role_parts(&mut contents, "user", parts);
            }
            MessageRole::Assistant => {
                let mut parts = Vec::with_capacity(m.tool_calls.len() + 1);
                if !m.content.is_empty() {
                    parts.push(json!({ "text": m.content }));
                }
                for tc in &m.tool_calls {
                    if let Some(id) = tc.id.as_ref().filter(|s| !s.trim().is_empty()) {
                        call_id_to_name.insert(id.clone(), tc.name.clone());
                    }
                    let args = normalize_tool_arguments(tc.arguments.clone());
                    let mut part = json!({
                        "functionCall": {
                            "name": tc.name,
                            "args": args,
                        }
                    });
                    if let Some(sig) = lookup_thought_signature(tc.id.as_deref(), &tc.name) {
                        part["thoughtSignature"] = Value::String(sig);
                    }
                    parts.push(part);
                }
                if parts.is_empty() {
                    parts.push(json!({ "text": "" }));
                }
                push_gemini_role_parts(&mut contents, "model", parts);
            }
            MessageRole::Tool => {
                let fn_name = m
                    .tool_name
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| {
                        m.tool_call_id
                            .as_ref()
                            .and_then(|id| call_id_to_name.get(id).cloned())
                    })
                    .unwrap_or_else(|| "tool".to_string());
                let part = json!({
                    "functionResponse": {
                        "name": fn_name,
                        "response": {
                            "result": m.content,
                        }
                    }
                });
                push_gemini_role_parts(&mut contents, "user", vec![part]);
            }
        }
    }

    let max_out = max_output_tokens
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_MAX_OUTPUT_TOKENS);

    let mut generation_config = json!({
        "maxOutputTokens": max_out,
    });
    if let Some(temp) = temperature {
        generation_config["temperature"] = json!(temp);
    }

    let mut body = json!({
        "contents": contents,
        "generationConfig": generation_config,
    });

    if !system_parts.is_empty() {
        body["systemInstruction"] = json!({
            "parts": [{ "text": system_parts.join("\n\n") }]
        });
    }

    if !tools.is_empty() {
        let declarations: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": sanitize_gemini_schema(&t.input_schema),
                })
            })
            .collect();
        body["tools"] = json!([{ "functionDeclarations": declarations }]);
    }

    body
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiRawResponse {
    #[serde(default)]
    candidates: Vec<GeminiRawCandidate>,
    #[serde(default)]
    usage_metadata: Option<GeminiRawUsageMetadata>,
    #[serde(default)]
    model_version: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiRawCandidate {
    #[serde(default)]
    content: Option<GeminiRawContent>,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiRawContent {
    #[serde(default)]
    parts: Vec<GeminiRawPart>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiRawPart {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    thought: Option<bool>,
    #[serde(default)]
    thought_signature: Option<String>,
    #[serde(default)]
    function_call: Option<GeminiRawFunctionCall>,
}

#[derive(Debug, Deserialize)]
struct GeminiRawFunctionCall {
    name: String,
    #[serde(default)]
    args: Value,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct GeminiRawUsageMetadata {
    #[serde(default)]
    prompt_token_count: u64,
    #[serde(default)]
    candidates_token_count: u64,
    #[serde(default)]
    thoughts_token_count: u64,
    #[serde(default)]
    cached_content_token_count: u64,
}

impl From<GeminiRawUsageMetadata> for UsageStats {
    fn from(u: GeminiRawUsageMetadata) -> Self {
        Self {
            prompt_tokens: u.prompt_token_count,
            completion_tokens: u
                .candidates_token_count
                .saturating_add(u.thoughts_token_count),
            cache_read_tokens: u.cached_content_token_count,
            cache_write_tokens: 0,
        }
    }
}

pub fn parse_gemini_response(
    raw_json: &str,
    fallback_model: &str,
) -> GatewayResult<NormalizedChatResponse> {
    let parsed: GeminiRawResponse = serde_json::from_str(raw_json)?;
    let mut text_parts = Vec::new();
    let mut tool_calls = Vec::new();
    let mut finish_reason = None;
    let mut pending_thought_sig: Option<String> = None;

    if let Some(candidate) = parsed.candidates.into_iter().next() {
        finish_reason = candidate.finish_reason;
        if let Some(content) = candidate.content {
            for part in content.parts {
                let is_thought = part.thought.unwrap_or(false);
                if let Some(t) = part.text
                    && !is_thought
                {
                    text_parts.push(t);
                }
                if let Some(fc) = part.function_call
                    && !fc.name.trim().is_empty()
                {
                    let idx = tool_calls.len();
                    let id = format!("gemini_tc_{idx}");
                    if let Some(sig) = part
                        .thought_signature
                        .as_deref()
                        .or(pending_thought_sig.as_deref())
                    {
                        record_thought_signature(&id, &fc.name, sig);
                    }
                    pending_thought_sig = None;
                    tool_calls.push(ToolCall {
                        id: Some(id),
                        name: fc.name,
                        arguments: normalize_tool_arguments(fc.args),
                    });
                } else if let Some(sig) = part.thought_signature {
                    pending_thought_sig = Some(sig);
                }
            }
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
        .usage_metadata
        .map(UsageStats::from)
        .unwrap_or_default();

    let model = parsed
        .model_version
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| fallback_model.to_string());

    Ok(NormalizedChatResponse {
        content,
        tool_calls,
        usage,
        finish_reason,
        model,
    })
}

struct GeminiStreamAccumulator {
    model: String,
    content: String,
    tool_calls: Vec<ToolCall>,
    usage: UsageStats,
    finish_reason: Option<String>,
    saw_usage: bool,
    pending_thought_sig: Option<String>,
}

impl GeminiStreamAccumulator {
    fn new(fallback_model: &str) -> Self {
        Self {
            model: fallback_model.to_string(),
            content: String::new(),
            tool_calls: Vec::new(),
            usage: UsageStats::default(),
            finish_reason: None,
            saw_usage: false,
            pending_thought_sig: None,
        }
    }

    fn process_event(
        &mut self,
        raw_data: &str,
        on_event: Option<&StreamEventCallback>,
    ) -> GatewayResult<()> {
        let trimmed = raw_data.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return Ok(());
        }

        let parsed: GeminiRawResponse = serde_json::from_str(trimmed)?;
        if let Some(mv) = parsed.model_version.filter(|s| !s.trim().is_empty()) {
            self.model = mv;
        }
        if let Some(u) = parsed.usage_metadata {
            self.usage = UsageStats::from(u);
            self.saw_usage = true;
            if let Some(callback) = on_event {
                callback(StreamEvent::Usage(self.usage));
            }
        }

        if let Some(candidate) = parsed.candidates.into_iter().next() {
            if let Some(fr) = candidate.finish_reason {
                self.finish_reason = Some(fr);
            }
            if let Some(content) = candidate.content {
                for part in content.parts {
                    let is_thought = part.thought.unwrap_or(false);
                    if let Some(t) = part.text
                        && !is_thought
                        && !t.is_empty()
                    {
                        self.content.push_str(&t);
                        if let Some(callback) = on_event {
                            callback(StreamEvent::TextDelta(t));
                        }
                    }
                    if let Some(fc) = part.function_call
                        && !fc.name.trim().is_empty()
                    {
                        let idx = self.tool_calls.len();
                        let id = format!("gemini_tc_{idx}");
                        if let Some(sig) = part
                            .thought_signature
                            .as_deref()
                            .or(self.pending_thought_sig.as_deref())
                        {
                            record_thought_signature(&id, &fc.name, sig);
                        }
                        self.pending_thought_sig = None;
                        let args = normalize_tool_arguments(fc.args);
                        let args_delta = args.to_string();
                        if let Some(callback) = on_event {
                            callback(StreamEvent::ToolCallDelta {
                                index: idx,
                                id: Some(id.clone()),
                                name: Some(fc.name.clone()),
                                arguments_delta: args_delta,
                            });
                        }
                        self.tool_calls.push(ToolCall {
                            id: Some(id),
                            name: fc.name,
                            arguments: args,
                        });
                    } else if let Some(sig) = part.thought_signature {
                        self.pending_thought_sig = Some(sig);
                    }
                }
            }
        }

        Ok(())
    }

    fn finalize(mut self, on_event: Option<&StreamEventCallback>) -> NormalizedChatResponse {
        if let Some(callback) = on_event {
            if !self.saw_usage {
                callback(StreamEvent::Usage(self.usage));
            }
            callback(StreamEvent::Done {
                finish_reason: self.finish_reason.clone(),
            });
        }

        let content = if self.tool_calls.is_empty() {
            let (cleaned, extracted) = extract_inline_tool_calls(&self.content);
            self.tool_calls = extracted;
            cleaned
        } else {
            self.content
        };

        NormalizedChatResponse {
            content,
            tool_calls: self.tool_calls,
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
    fn builds_gemini_payload_with_system_inline_data_tools_and_function_response() {
        let messages = vec![
            Message::system("Be accurate."),
            Message::user_with_images(
                "Describe this",
                vec!["data:image/png;base64,iVBORw0KGgo".to_string()],
            ),
            Message::assistant(
                "",
                vec![ToolCall {
                    id: Some("tc_1".to_string()),
                    name: "read_file".to_string(),
                    arguments: json!({"path": "notes.md"}),
                }],
            ),
            Message::tool_result("read_file", Some("tc_1".to_string()), "file contents"),
        ];

        let tools = vec![ToolSpec {
            name: "read_file".to_string(),
            description: "Read a file".to_string(),
            input_schema: json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "$id": "https://example.com/schema",
                "$comment": "internal",
                "title": "ReadFile",
                "type": "object",
                "additionalProperties": false,
                "required": ["path"],
                "properties": {
                    "path": {
                        "type": "string",
                        "examples": ["a.txt"],
                        "additionalProperties": false
                    }
                }
            }),
        }];

        let payload = build_gemini_payload(&messages, &tools, Some(2048), Some(0.3));

        assert_eq!(
            payload["systemInstruction"]["parts"][0]["text"],
            "Be accurate."
        );
        assert_eq!(payload["generationConfig"]["maxOutputTokens"], 2048);
        assert!((payload["generationConfig"]["temperature"].as_f64().unwrap() - 0.3).abs() < 1e-6);

        let contents = payload["contents"].as_array().unwrap();
        assert_eq!(contents.len(), 3);
        assert_eq!(contents[0]["role"], "user");
        assert_eq!(contents[0]["parts"][0]["text"], "Describe this");
        assert_eq!(
            contents[0]["parts"][1]["inlineData"]["mimeType"],
            "image/png"
        );
        assert_eq!(
            contents[0]["parts"][1]["inlineData"]["data"],
            "iVBORw0KGgo"
        );

        assert_eq!(contents[1]["role"], "model");
        assert_eq!(
            contents[1]["parts"][0]["functionCall"]["name"],
            "read_file"
        );
        assert_eq!(
            contents[1]["parts"][0]["functionCall"]["args"]["path"],
            "notes.md"
        );

        assert_eq!(contents[2]["role"], "user");
        assert_eq!(
            contents[2]["parts"][0]["functionResponse"]["name"],
            "read_file"
        );
        assert_eq!(
            contents[2]["parts"][0]["functionResponse"]["response"]["result"],
            "file contents"
        );

        let params = &payload["tools"][0]["functionDeclarations"][0]["parameters"];
        assert!(params.get("$schema").is_none());
        assert!(params.get("$id").is_none());
        assert!(params.get("$comment").is_none());
        assert!(params.get("title").is_none());
        assert!(params.get("additionalProperties").is_none());
        assert!(params["properties"]["path"].get("examples").is_none());
        assert!(
            params["properties"]["path"]
                .get("additionalProperties")
                .is_none()
        );
    }

    #[test]
    fn parses_gemini_response_with_function_call_and_usage() {
        let raw = r#"{
            "modelVersion": "gemini-2.5-flash-001",
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [
                        { "text": "Checking file now." },
                        {
                            "functionCall": {
                                "name": "read_file",
                                "args": { "path": "Cargo.toml" }
                            }
                        }
                    ]
                },
                "finishReason": "STOP"
            }],
            "usageMetadata": {
                "promptTokenCount": 88,
                "candidatesTokenCount": 19,
                "cachedContentTokenCount": 7
            }
        }"#;

        let parsed = parse_gemini_response(raw, "gemini-2.5-flash").unwrap();
        assert_eq!(parsed.model, "gemini-2.5-flash-001");
        assert_eq!(parsed.content, "Checking file now.");
        assert_eq!(parsed.finish_reason.as_deref(), Some("STOP"));
        assert_eq!(parsed.tool_calls.len(), 1);
        assert_eq!(parsed.tool_calls[0].id.as_deref(), Some("gemini_tc_0"));
        assert_eq!(parsed.tool_calls[0].name, "read_file");
        assert_eq!(parsed.tool_calls[0].arguments["path"], "Cargo.toml");
        assert_eq!(parsed.usage.prompt_tokens, 88);
        assert_eq!(parsed.usage.completion_tokens, 19);
        assert_eq!(parsed.usage.cache_read_tokens, 7);
    }

    #[test]
    fn parses_gemini_sse_stream() {
        let sse = concat!(
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hi \"}]}}],\"usageMetadata\":{\"promptTokenCount\":12,\"candidatesTokenCount\":2}}\n\n",
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"there\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":12,\"candidatesTokenCount\":5}}\n\n",
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"get_time\",\"args\":{\"tz\":\"UTC\"}}}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":12,\"candidatesTokenCount\":14}}\n\n"
        );

        let events_log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log_clone = events_log.clone();
        let cb: StreamEventCallback = std::sync::Arc::new(move |ev| {
            log_clone.lock().unwrap().push(ev);
        });

        let mut parser = SseParser::new();
        let mut acc = GeminiStreamAccumulator::new("gemini-2.5-flash");
        for chunk in sse.as_bytes().chunks(23) {
            for ev in parser.push_bytes(chunk) {
                acc.process_event(&ev.data, Some(&cb)).unwrap();
            }
        }
        for ev in parser.finish() {
            acc.process_event(&ev.data, Some(&cb)).unwrap();
        }
        let result = acc.finalize(Some(&cb));

        assert_eq!(result.content, "Hi there");
        assert_eq!(result.finish_reason.as_deref(), Some("STOP"));
        assert_eq!(result.usage.prompt_tokens, 12);
        assert_eq!(result.usage.completion_tokens, 14);
        assert_eq!(result.tool_calls.len(), 1);
        assert_eq!(result.tool_calls[0].id.as_deref(), Some("gemini_tc_0"));
        assert_eq!(result.tool_calls[0].name, "get_time");
        assert_eq!(result.tool_calls[0].arguments["tz"], "UTC");

        let recorded = events_log.lock().unwrap();
        assert!(recorded.iter().any(|e| matches!(e, StreamEvent::TextDelta(t) if t == "Hi ")));
        assert!(recorded.iter().any(|e| matches!(
            e,
            StreamEvent::ToolCallDelta { index: 0, id: Some(id), name: Some(n), .. }
            if id == "gemini_tc_0" && n == "get_time"
        )));
        assert!(recorded.iter().any(|e| matches!(e, StreamEvent::Usage(u) if u.completion_tokens == 14)));
        assert!(recorded.iter().any(|e| matches!(e, StreamEvent::Done { finish_reason: Some(r) } if r == "STOP")));
    }

    #[test]
    fn endpoint_url_avoids_duplicate_version_prefix() {
        let cfg1 = GatewayProviderConfig::new(
            "gem",
            ProviderKind::Gemini,
            "https://generativelanguage.googleapis.com",
            "gemini-2.5-flash",
        );
        let p1 = GeminiProvider::from_config(cfg1, RetryPolicy::default()).unwrap();
        assert_eq!(
            p1.endpoint_url("gemini-2.5-flash", false),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent"
        );
        assert_eq!(
            p1.endpoint_url("gemini-2.5-flash", true),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
        );

        let cfg2 = GatewayProviderConfig::new(
            "gem",
            ProviderKind::Gemini,
            "http://127.0.0.1:9000/v1beta",
            "gemini-2.5-pro",
        );
        let p2 = GeminiProvider::from_config(cfg2, RetryPolicy::default()).unwrap();
        assert_eq!(
            p2.endpoint_url("gemini-2.5-pro", false),
            "http://127.0.0.1:9000/v1beta/models/gemini-2.5-pro:generateContent"
        );

        let cfg3 = GatewayProviderConfig::new(
            "gem",
            ProviderKind::Gemini,
            "http://127.0.0.1:9000/v1",
            "gemini-2.5-pro",
        );
        let p3 = GeminiProvider::from_config(cfg3, RetryPolicy::default()).unwrap();
        assert_eq!(
            p3.endpoint_url("gemini-2.5-pro", true),
            "http://127.0.0.1:9000/v1/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        );
        assert_eq!(
            p1.batch_embed_endpoint_url("text-embedding-004"),
            "https://generativelanguage.googleapis.com/v1beta/models/text-embedding-004:batchEmbedContents"
        );
    }

    #[test]
    fn builds_and_parses_gemini_batch_embed_payload_and_response() {
        let inputs = vec!["doc one".to_string(), "doc two".to_string()];
        let payload =
            build_gemini_batch_embed_payload("text-embedding-004", &inputs, Some(384));
        assert_eq!(payload["requests"].as_array().unwrap().len(), 2);
        assert_eq!(payload["requests"][0]["model"], "models/text-embedding-004");
        assert_eq!(payload["requests"][0]["outputDimensionality"], 384);
        assert_eq!(payload["requests"][1]["content"]["parts"][0]["text"], "doc two");

        let raw = r#"{
            "embeddings": [
                {"values": [3.0, 4.0]},
                {"values": [0.0, 5.0]}
            ]
        }"#;
        let parsed =
            parse_gemini_batch_embed_response(raw, "text-embedding-004", &inputs).unwrap();
        assert_eq!(parsed.dim, 2);
        assert_eq!(parsed.embeddings.len(), 2);
        assert!((parsed.embeddings[0][0] - 0.6).abs() < 1e-5);
        assert!((parsed.embeddings[0][1] - 0.8).abs() < 1e-5);
        assert!((parsed.embeddings[1][1] - 1.0).abs() < 1e-5);
        assert!(parsed.usage.prompt_tokens > 0);
    }

    #[test]
    fn gemini_filters_thoughts_preserves_signature_and_sanitizes_complex_schema() {
        let raw = r#"{
            "modelVersion": "gemini-2.5-pro",
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [
                        { "text": "Internal secret reasoning...", "thought": true },
                        { "text": "Calling tool now." },
                        {
                            "functionCall": { "name": "calc", "args": { "x": 42 } },
                            "thoughtSignature": "sig_abc_123"
                        }
                    ]
                },
                "finishReason": "STOP"
            }],
            "usageMetadata": {
                "promptTokenCount": 100,
                "candidatesTokenCount": 20,
                "thoughtsTokenCount": 300
            }
        }"#;
        let parsed = parse_gemini_response(raw, "gemini-2.5-pro").unwrap();
        assert_eq!(parsed.content, "Calling tool now.");
        assert_eq!(parsed.usage.completion_tokens, 320);
        assert_eq!(parsed.tool_calls.len(), 1);

        let msgs = vec![
            Message::user_with_images("Check", vec!["https://example.com/pic.jpg".into()]),
            Message::assistant(&parsed.content, parsed.tool_calls.clone()),
            Message::tool_result("calc", parsed.tool_calls[0].id.clone(), "84"),
        ];
        let payload = build_gemini_payload(&msgs, &[], None, None);
        assert_eq!(
            payload["contents"][0]["parts"][1]["fileData"]["fileUri"],
            "https://example.com/pic.jpg"
        );
        assert_eq!(
            payload["contents"][0]["parts"][1]["fileData"]["mimeType"],
            "image/jpeg"
        );
        assert_eq!(
            payload["contents"][1]["parts"][1]["thoughtSignature"],
            "sig_abc_123"
        );

        let complex = json!({
            "$defs": {
                "Tag": { "type": "string", "default": "v1" }
            },
            "type": "object",
            "properties": {
                "tag": { "$ref": "#/$defs/Tag" },
                "mode": { "const": "fast" },
                "limit": { "type": ["integer", "null"], "exclusiveMinimum": 0 }
            }
        });
        let sanitized = sanitize_gemini_schema(&complex);
        assert!(sanitized.get("$defs").is_none());
        assert_eq!(sanitized["properties"]["tag"]["type"], "string");
        assert!(sanitized["properties"]["tag"].get("default").is_none());
        assert_eq!(sanitized["properties"]["mode"]["enum"], json!(["fast"]));
        assert!(sanitized["properties"]["mode"].get("const").is_none());
        assert_eq!(sanitized["properties"]["limit"]["type"], "integer");
        assert_eq!(sanitized["properties"]["limit"]["nullable"], true);
        assert!(sanitized["properties"]["limit"].get("exclusiveMinimum").is_none());
    }
}
