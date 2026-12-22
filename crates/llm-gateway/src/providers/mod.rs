pub mod anthropic;
pub mod gemini;
pub mod local_bridge;
pub mod openai;

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent_llm::ChatRequest;
use async_trait::async_trait;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, RETRY_AFTER};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::types::{
    EmbeddingRequest, EmbeddingResponse, GatewayError, GatewayRequestOptions, GatewayResult,
    NormalizedChatResponse, ProviderKind, RetryPolicy, StreamEvent, StreamEventCallback,
    UsageStats,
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

    /// Returns `false` when the backend is statically known to lack required configuration
    /// (such as a missing API key for a remote endpoint), allowing the router to skip it
    /// gracefully when configured fallback routes exist.
    fn is_configured(&self) -> bool {
        true
    }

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

pub(crate) const DEFAULT_EMBED_CONCURRENCY: usize = 4;

tokio::task_local! {
    static HAS_HEALTHY_FALLBACK: bool;
}

pub(crate) async fn scope_healthy_fallback<F: Future>(has_more: bool, fut: F) -> F::Output {
    HAS_HEALTHY_FALLBACK.scope(has_more, fut).await
}

pub(crate) fn has_healthy_fallback() -> bool {
    HAS_HEALTHY_FALLBACK.try_with(|v| *v).unwrap_or(false)
}

pub(crate) fn shared_http_client_for_url(base_url: &str) -> &'static reqwest::Client {
    agent_llm::shared_http_client_for_url(base_url)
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

fn is_retryable_reqwest(err: &reqwest::Error, timeout: Duration) -> bool {
    err.is_connect()
        || err.is_request()
        || (err.is_timeout() && timeout <= Duration::from_secs(10))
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

pub(crate) fn streaming_request_timeout(configured: Duration) -> Option<Duration> {
    // Allow short explicit test timeouts (< read_timeout) to still enforce a total cap,
    // while removing the total cap for normal streaming calls so long reasoning/32k-token
    // streams rely on reqwest::Client's 45s per-chunk read_timeout instead.
    if configured < Duration::from_secs(agent_llm::DEFAULT_HTTP_READ_TIMEOUT_SECS) {
        Some(configured)
    } else {
        None
    }
}

pub(crate) async fn send_request_with_retry(
    client: &reqwest::Client,
    provider_id: &str,
    url: &str,
    headers: &HeaderMap,
    body_bytes: &bytes::Bytes,
    timeout: Option<Duration>,
    retry: &RetryPolicy,
) -> GatewayResult<reqwest::Response> {
    let fast_failover = has_healthy_fallback();
    let retry_timeout_ref =
        timeout.unwrap_or(Duration::from_secs(agent_llm::DEFAULT_HTTP_READ_TIMEOUT_SECS));
    let mut active_client = client;
    let mut tried_ipv4 = false;
    let mut attempt = 0usize;
    loop {
        let mut req_headers = headers.clone();
        if !req_headers.contains_key(CONTENT_TYPE) {
            req_headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        }

        let mut builder = active_client
            .post(url)
            .headers(req_headers)
            .body(body_bytes.clone());
        if let Some(t) = timeout {
            builder = builder.timeout(t);
        }

        match builder.send().await {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    return Ok(resp);
                }
                let code = status.as_u16();
                let retry_after = parse_retry_after(resp.headers());
                let body = resp.text().await.unwrap_or_default();
                if !fast_failover && attempt < retry.max_retries && is_retryable_status(code) {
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
                if fast_failover && is_retryable_status(code) {
                    tracing::warn!(
                        provider = %provider_id,
                        url = %url,
                        status = code,
                        "fast-failing over to healthy fallback route"
                    );
                }
                return Err(GatewayError::Api {
                    provider: provider_id.to_string(),
                    status: code,
                    body,
                });
            }
            Err(err) => {
                // Retry remote connect/reset errors once over IPv4 without backoff to bypass
                // broken dual-stack/NAT64 IPv6 paths (e.g., Windows hotspots -> ollama.com).
                // When another healthy route exists, only attempt IPv4 immediately on non-timeout
                // errors so failovers stay fast.
                if !tried_ipv4
                    && agent_llm::should_retry_with_ipv4(&err, url)
                    && (!fast_failover || !err.is_timeout())
                {
                    tracing::warn!(
                        provider = %provider_id,
                        url = %url,
                        error = %agent_llm::format_reqwest_error(&err),
                        "retrying remote gateway request over IPv4 after dual-stack transport error"
                    );
                    active_client = agent_llm::shared_http_client_ipv4();
                    tried_ipv4 = true;
                    continue;
                }
                if !fast_failover
                    && attempt < retry.max_retries
                    && is_retryable_reqwest(&err, retry_timeout_ref)
                {
                    let delay = retry_delay(attempt, retry, None);
                    tracing::warn!(
                        provider = %provider_id,
                        url = %url,
                        error = %agent_llm::format_reqwest_error(&err),
                        attempt = attempt + 1,
                        delay_ms = delay.as_millis() as u64,
                        "retrying transient gateway transport error"
                    );
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                    continue;
                }
                if fast_failover && (err.is_timeout() || err.is_connect() || err.is_request()) {
                    tracing::warn!(
                        provider = %provider_id,
                        url = %url,
                        error = %agent_llm::format_reqwest_error(&err),
                        "fast-failing over transport/timeout error to healthy fallback route"
                    );
                }
                return Err(GatewayError::Http(err));
            }
        }
    }
}

pub(crate) async fn embed_chunks_concurrently<F, Fut>(
    inputs: &[String],
    chunk_size: usize,
    concurrency: usize,
    fallback_model: &str,
    default_dim: usize,
    make_fut: F,
) -> GatewayResult<EmbeddingResponse>
where
    F: Fn(Vec<String>) -> Fut + Send + Sync,
    Fut: Future<Output = GatewayResult<EmbeddingResponse>> + Send + 'static,
{
    let chunks: Vec<Vec<String>> = inputs
        .chunks(chunk_size.max(1))
        .map(|c| c.to_vec())
        .collect();
    if chunks.len() <= 1 {
        return match chunks.into_iter().next() {
            Some(single) => make_fut(single).await,
            None => Ok(EmbeddingResponse {
                embeddings: Vec::new(),
                dim: default_dim,
                model: fallback_model.to_string(),
                usage: UsageStats::default(),
            }),
        };
    }

    let sem = Arc::new(Semaphore::new(concurrency.max(1)));
    let mut join_set = JoinSet::new();
    for (idx, chunk) in chunks.into_iter().enumerate() {
        let sem_ref = Arc::clone(&sem);
        let fut = make_fut(chunk);
        join_set.spawn(async move {
            let _permit = sem_ref.acquire_owned().await.map_err(|_| {
                GatewayError::InvalidConfig("embedding semaphore closed".to_string())
            })?;
            let res = fut.await?;
            Ok::<(usize, EmbeddingResponse), GatewayError>((idx, res))
        });
    }

    let mut ordered: Vec<(usize, EmbeddingResponse)> = Vec::new();
    while let Some(joined) = join_set.join_next().await {
        match joined {
            Ok(Ok(pair)) => ordered.push(pair),
            Ok(Err(err)) => {
                join_set.abort_all();
                return Err(err);
            }
            Err(join_err) => {
                join_set.abort_all();
                return Err(GatewayError::InvalidConfig(format!(
                    "embedding batch worker failed: {join_err}"
                )));
            }
        }
    }

    ordered.sort_by_key(|(idx, _)| *idx);

    let mut all_embeddings = Vec::with_capacity(inputs.len());
    let mut total_usage = UsageStats::default();
    let mut resolved_model = fallback_model.to_string();
    let mut resolved_dim = default_dim;

    for (_, parsed) in ordered {
        if resolved_dim == 0 {
            resolved_dim = parsed.dim;
        }
        if !parsed.model.is_empty() {
            resolved_model = parsed.model;
        }
        total_usage.prompt_tokens = total_usage
            .prompt_tokens
            .saturating_add(parsed.usage.prompt_tokens);
        total_usage.completion_tokens = total_usage
            .completion_tokens
            .saturating_add(parsed.usage.completion_tokens);
        all_embeddings.extend(parsed.embeddings);
    }

    Ok(EmbeddingResponse {
        embeddings: all_embeddings,
        dim: resolved_dim,
        model: resolved_model,
        usage: total_usage,
    })
}
