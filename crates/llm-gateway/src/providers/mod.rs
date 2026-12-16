pub mod anthropic;
pub mod gemini;
pub mod local_bridge;
pub mod openai;

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent_llm::ChatRequest;
use async_trait::async_trait;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, RETRY_AFTER};

use crate::types::{
    EmbeddingRequest, EmbeddingResponse, GatewayError, GatewayRequestOptions, GatewayResult,
    NormalizedChatResponse, ProviderKind, RetryPolicy, StreamEvent, StreamEventCallback,
};

pub use anthropic::AnthropicProvider;
pub use gemini::GeminiProvider;
pub use local_bridge::{LocalBridgeProtocol, LocalBridgeProvider};
pub use openai::OpenAiGatewayProvider;

#[async_trait]
pub trait GatewayBackend: Send + Sync {
    fn id(&self) -> &str;
    fn kind(&self) -> ProviderKind;
    fn model_name(&self) -> &str;

    fn effective_max_output_tokens(&self) -> Option<u64> {
        Some(agent_llm::effective_max_output_tokens(self.model_name()) as u64)
    }

    async fn chat_normalized(
        &self,
        req: ChatRequest,
        opts: &GatewayRequestOptions,
    ) -> GatewayResult<NormalizedChatResponse>;

    async fn chat_stream_normalized(
        &self,
        req: ChatRequest,
        opts: &GatewayRequestOptions,
        on_event: Option<StreamEventCallback>,
    ) -> GatewayResult<NormalizedChatResponse>;

    async fn embed_batch(&self, _req: EmbeddingRequest) -> GatewayResult<EmbeddingResponse> {
        Err(GatewayError::UnsupportedOperation {
            provider: self.id().to_string(),
            operation: "embed_batch".to_string(),
        })
    }
}

pub(crate) fn build_http_client(timeout_secs: u64) -> GatewayResult<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs.max(1)))
        .build()
        .map_err(GatewayError::from)
}

pub(crate) fn apply_extra_headers(
    headers: &mut HeaderMap,
    extra: &BTreeMap<String, String>,
) -> GatewayResult<()> {
    for (name, value) in extra {
        let header_name = HeaderName::from_bytes(name.trim().as_bytes()).map_err(|e| {
            GatewayError::InvalidConfig(format!("invalid header name `{name}`: {e}"))
        })?;
        let header_value = HeaderValue::from_str(value).map_err(|e| {
            GatewayError::InvalidConfig(format!("invalid header value for `{name}`: {e}"))
        })?;
        headers.insert(header_name, header_value);
    }
    Ok(())
}

pub(crate) fn resolve_effective_model<'a>(
    configured_model: &'a str,
    opts: &'a GatewayRequestOptions,
) -> &'a str {
    opts.model_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(configured_model)
}

pub(crate) fn resolve_max_output_tokens(
    configured: Option<u64>,
    opts: &GatewayRequestOptions,
) -> Option<u64> {
    opts.max_output_tokens
        .or(configured)
        .filter(|&n| n > 0)
}

pub(crate) fn resolve_effective_max_output_tokens(
    configured: Option<u64>,
    opts: &GatewayRequestOptions,
    model: &str,
) -> u64 {
    resolve_max_output_tokens(configured, opts)
        .unwrap_or_else(|| agent_llm::effective_max_output_tokens(model) as u64)
}

pub(crate) fn emit_normalized_fallback_events(
    resp: &NormalizedChatResponse,
    on_event: Option<&StreamEventCallback>,
) {
    let Some(cb) = on_event else {
        return;
    };
    if !resp.content.is_empty() {
        cb(StreamEvent::TextDelta(resp.content.clone()));
    }
    for (index, tc) in resp.tool_calls.iter().enumerate() {
        cb(StreamEvent::ToolCallDelta {
            index,
            id: tc.id.clone(),
            name: Some(tc.name.clone()),
            arguments_delta: tc.arguments.to_string(),
        });
    }
    cb(StreamEvent::Usage(resp.usage));
    cb(StreamEvent::Done {
        finish_reason: resp.finish_reason.clone(),
    });
}

fn is_retryable_status(status: u16) -> bool {
    matches!(status, 429 | 500 | 502 | 503 | 504)
}

fn is_retryable_reqwest(err: &reqwest::Error) -> bool {
    err.is_timeout() || err.is_connect() || err.is_request()
}

fn parse_retry_after(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
}

fn retry_delay(attempt: usize, retry: &RetryPolicy, retry_after_secs: Option<u64>) -> Duration {
    let max_ms = retry.max_delay_ms.max(50);
    if let Some(secs) = retry_after_secs {
        let ms = secs.saturating_mul(1000).clamp(50, max_ms);
        return Duration::from_millis(ms);
    }
    let exp = retry
        .base_delay_ms
        .saturating_mul(1u64 << attempt.min(6));
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::from(d.subsec_nanos()))
        .unwrap_or(0);
    let jitter = if retry.base_delay_ms == 0 {
        0
    } else {
        nanos % (retry.base_delay_ms / 2 + 1)
    };
    Duration::from_millis((exp + jitter).min(max_ms))
}

pub(crate) async fn send_request_with_retry(
    client: &reqwest::Client,
    provider_id: &str,
    url: &str,
    headers: &HeaderMap,
    body_bytes: &[u8],
    retry: &RetryPolicy,
) -> GatewayResult<reqwest::Response> {
    let mut attempt = 0usize;
    loop {
        let mut req_headers = headers.clone();
        if !req_headers.contains_key(CONTENT_TYPE) {
            req_headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        }

        let builder = client
            .post(url)
            .headers(req_headers)
            .body(body_bytes.to_vec());

        match builder.send().await {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    return Ok(resp);
                }
                let code = status.as_u16();
                let retry_after = parse_retry_after(resp.headers());
                let body = resp.text().await.unwrap_or_default();
                if attempt < retry.max_retries && is_retryable_status(code) {
                    let delay = retry_delay(attempt, retry, retry_after);
                    tracing::warn!(
                        provider = %provider_id,
                        url = %url,
                        status = code,
                        attempt = attempt + 1,
                        delay_ms = delay.as_millis() as u64,
                        "retrying transient gateway API error"
                    );
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                    continue;
                }
                return Err(GatewayError::Api {
                    provider: provider_id.to_string(),
                    status: code,
                    body,
                });
            }
            Err(err) => {
                if attempt < retry.max_retries && is_retryable_reqwest(&err) {
                    let delay = retry_delay(attempt, retry, None);
                    tracing::warn!(
                        provider = %provider_id,
                        url = %url,
                        error = %err,
                        attempt = attempt + 1,
                        delay_ms = delay.as_millis() as u64,
                        "retrying transient gateway transport error"
                    );
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                    continue;
                }
                return Err(GatewayError::Http(err));
            }
        }
    }
}
