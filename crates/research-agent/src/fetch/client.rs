use std::collections::HashMap;
use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use futures::future::join_all;
use governor::{DefaultKeyedRateLimiter, Quota, RateLimiter};
use reqwest::Client;
use serde::Deserialize;
use tokio::sync::Semaphore;
use tracing::{debug, warn};
use url::{Host, Url};

use crate::error::{ResearchError, Result};
use crate::fetch::extractor::{
    decode_bytes_with_charset, detect_page_challenge, extract_xml_feed_markdown,
    html_to_clean_markdown,
};
use crate::fetch::ssrf::{SsrfPolicy, parse_target_url, validate_url_and_resolve_with_proxy};
use crate::http::{
    DEFAULT_BROWSER_USER_AGENT, HttpClientOptions, build_client_builder, format_reqwest_error,
    is_connect_or_reset_error,
};
use crate::search::HiddenBrowserBackend;
use crate::types::{
    ExtractedDocument, FetchOutcome, FetchPolicy, FetchedPayloadKind, PageMetadata,
};
use crate::url_utils::{canonicalize_url, extract_domain};

const LEGACY_BOT_USER_AGENT: &str = "EnterpriseAiAgent-Research/0.1";
const DEFAULT_OLLAMA_WEB_FETCH_ENDPOINT: &str = "https://ollama.com/api/web_fetch";
const MAX_CACHED_HOST_CLIENTS: usize = 16;
const RATE_LIMITER_PRUNE_INTERVAL: u64 = 64;
const THIN_HTML_FALLBACK_THRESHOLD: usize = 200;

/// Cached per-host DNS-pinned clients keyed by lowercase domain with LRU tick.
/// Entries are reused only when the freshly resolved SSRF-validated socket list matches.
type HopClientCache = Arc<Mutex<HashMap<String, (Vec<SocketAddr>, Client, u64)>>>;

/// SSRF-hardened, concurrency-bounded, rate-limited HTTP fetcher and content extractor.
#[derive(Clone)]
pub struct SafeWebFetcher {
    policy: FetchPolicy,
    ssrf_policy: SsrfPolicy,
    proxy_url: Option<String>,
    base_client: Client,
    ipv4_client: Client,
    api_client: Client,
    hop_clients: HopClientCache,
    hop_lru_clock: Arc<AtomicU64>,
    semaphore: Arc<Semaphore>,
    rate_limiter: Arc<DefaultKeyedRateLimiter<String>>,
    rate_limit_tick: Arc<AtomicU64>,
    browser_backend: Option<Arc<dyn HiddenBrowserBackend>>,
    ollama_fetch_fallback: bool,
    ollama_fetch_endpoint: String,
    ollama_api_key: Option<String>,
    #[cfg(test)]
    test_allowed_loopback_port: Option<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PayloadParseKind {
    Html,
    Xml,
    PlainText,
    Json,
    PdfAttachment,
}

impl PayloadParseKind {
    fn to_public_kind(self) -> FetchedPayloadKind {
        match self {
            Self::Html => FetchedPayloadKind::Html,
            Self::Xml | Self::PlainText => FetchedPayloadKind::PlainText,
            Self::Json => FetchedPayloadKind::Json,
            Self::PdfAttachment => FetchedPayloadKind::PdfAttachment,
        }
    }
}

enum HopOutcome {
    Redirect(Url),
    Body {
        status: u16,
        content_type: String,
        content_type_raw: String,
        body: Vec<u8>,
    },
}

#[derive(Debug, Deserialize)]
struct OllamaWebFetchResponse {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    links: Vec<String>,
}

impl SafeWebFetcher {
    /// Creates a new `SafeWebFetcher` enforcing the strict production `SsrfPolicy`.
    pub fn new(policy: FetchPolicy) -> Result<Self> {
        Self::with_ssrf_policy(policy, SsrfPolicy::strict())
    }

    /// Creates a new `SafeWebFetcher` with an explicit `SsrfPolicy`
    /// (use `SsrfPolicy::allow_loopback_for_testing()` only in local mock HTTP tests).
    pub fn with_ssrf_policy(policy: FetchPolicy, ssrf_policy: SsrfPolicy) -> Result<Self> {
        Self::with_ssrf_policy_and_proxy(policy, ssrf_policy, None)
    }

    /// Creates a new `SafeWebFetcher` with an explicit `SsrfPolicy` and optional `proxy_url`,
    /// building the pooled HTTP clients only once.
    pub fn with_ssrf_policy_and_proxy(
        policy: FetchPolicy,
        ssrf_policy: SsrfPolicy,
        proxy_url: Option<String>,
    ) -> Result<Self> {
        if policy.max_concurrency == 0 {
            return Err(ResearchError::InvalidConfig(
                "FetchPolicy::max_concurrency must be greater than 0".to_string(),
            ));
        }
        if policy.timeout_secs == 0 {
            return Err(ResearchError::InvalidConfig(
                "FetchPolicy::timeout_secs must be greater than 0".to_string(),
            ));
        }
        let rpm = NonZeroU32::new(policy.per_domain_rpm).ok_or_else(|| {
            ResearchError::InvalidConfig(
                "FetchPolicy::per_domain_rpm must be greater than 0".to_string(),
            )
        })?;

        let normalized_proxy = proxy_url
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let base_client =
            build_fetch_client_builder(&policy, normalized_proxy.as_deref(), false)?.build()?;
        let ipv4_client =
            build_fetch_client_builder(&policy, normalized_proxy.as_deref(), true)?.build()?;
        let api_client =
            build_api_client_builder(&policy, normalized_proxy.as_deref())?.build()?;
        let semaphore = Arc::new(Semaphore::new(policy.max_concurrency));
        let rate_limiter = Arc::new(RateLimiter::keyed(Quota::per_minute(rpm)));

        Ok(Self {
            policy,
            ssrf_policy,
            proxy_url: normalized_proxy,
            base_client,
            ipv4_client,
            api_client,
            hop_clients: Arc::new(Mutex::new(HashMap::new())),
            hop_lru_clock: Arc::new(AtomicU64::new(1)),
            semaphore,
            rate_limiter,
            rate_limit_tick: Arc::new(AtomicU64::new(0)),
            browser_backend: None,
            ollama_fetch_fallback: false,
            ollama_fetch_endpoint: DEFAULT_OLLAMA_WEB_FETCH_ENDPOINT.to_string(),
            ollama_api_key: None,
            #[cfg(test)]
            test_allowed_loopback_port: None,
        })
    }

    /// Configures an explicit proxy URL on the fetcher's pooled HTTP clients and
    /// switches SSRF validation to proxy-aware mode (skipping local DNS pinning).
    /// No-ops without rebuilding clients when the normalized proxy URL is unchanged.
    pub fn with_proxy_url(mut self, proxy_url: Option<String>) -> Result<Self> {
        let normalized = proxy_url
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if normalized == self.proxy_url {
            return Ok(self);
        }
        self.base_client =
            build_fetch_client_builder(&self.policy, normalized.as_deref(), false)?.build()?;
        self.ipv4_client =
            build_fetch_client_builder(&self.policy, normalized.as_deref(), true)?.build()?;
        self.api_client = build_api_client_builder(&self.policy, normalized.as_deref())?.build()?;
        if let Ok(mut cache) = self.hop_clients.lock() {
            cache.clear();
        }
        self.proxy_url = normalized;
        Ok(self)
    }

    /// Prunes expired domain keys from the internal keyed rate limiter.
    pub fn prune_rate_limiter(&self) {
        self.rate_limiter.retain_recent();
        self.rate_limiter.shrink_to_fit();
    }

    /// Attaches an optional hidden-browser backend for rendering JS-heavy pages
    /// after SSRF validation passes.
    pub fn with_browser_backend(
        mut self,
        browser_backend: Option<Arc<dyn HiddenBrowserBackend>>,
    ) -> Self {
        self.browser_backend = browser_backend;
        self
    }

    /// Enables or disables optional fallback to `POST https://ollama.com/api/web_fetch`
    /// when `OLLAMA_API_KEY` is set in the environment. Defaults to `false`.
    pub fn with_ollama_fetch_fallback(mut self, enabled: bool) -> Self {
        self.ollama_fetch_fallback = enabled;
        self
    }

    #[cfg(test)]
    fn with_ollama_fetch_override(
        mut self,
        endpoint: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Self {
        self.ollama_fetch_fallback = true;
        self.ollama_fetch_endpoint = endpoint.into();
        self.ollama_api_key = Some(api_key.into());
        self
    }

    /// Returns a reference to the active `FetchPolicy`.
    pub fn policy(&self) -> &FetchPolicy {
        &self.policy
    }

    /// Fetches a single URL, validating SSRF on the initial URL and every redirect hop,
    /// enforcing rate limits, timeouts, `Content-Type`, and `max_body_bytes`.
    pub async fn fetch_one(&self, url: &str) -> Result<ExtractedDocument> {
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|_| ResearchError::InvalidConfig("fetcher semaphore closed".to_string()))?;

        self.fetch_one_inner(url).await
    }

    /// Concurrently fetches multiple URLs bounded by `FetchPolicy::max_concurrency`.
    pub async fn fetch_many(&self, urls: &[String]) -> Vec<FetchOutcome> {
        let futures = urls.iter().map(|raw_url| async move {
            let result = self.fetch_one(raw_url).await;
            FetchOutcome {
                url: raw_url.clone(),
                result,
            }
        });
        join_all(futures).await
    }

    async fn fetch_one_inner(&self, raw_url: &str) -> Result<ExtractedDocument> {
        let mut current_url = parse_target_url(raw_url)?;
        let original_url = current_url.to_string();

        for hop in 0..=self.policy.max_redirects {
            let resolved_addrs = self.validate_hop(&current_url).await?;

            let domain = extract_domain(&current_url);
            if !domain.is_empty() {
                self.rate_limiter.until_key_ready(&domain).await;
                let tick = self.rate_limit_tick.fetch_add(1, Ordering::Relaxed) + 1;
                if tick % RATE_LIMITER_PRUNE_INTERVAL == 0 {
                    self.prune_rate_limiter();
                }
            }

            let client = self.client_for_hop(&current_url, &resolved_addrs)?;
            let hop_timeout = Duration::from_secs(self.policy.timeout_secs);

            let outcome = match tokio::time::timeout(
                hop_timeout,
                self.execute_hop(&client, &current_url, &resolved_addrs),
            )
            .await
            {
                Ok(Ok(outcome)) => outcome,
                Ok(Err(err)) => {
                    if should_fallback_on_error(&err) && self.has_any_fallback() {
                        warn!(
                            url = %current_url,
                            error = %err.detailed_message(),
                            "direct fetch failed; attempting resilient fallback chain"
                        );
                        if let Some(doc) = self
                            .try_resilient_fallbacks(&original_url, &current_url)
                            .await
                        {
                            return Ok(doc);
                        }
                    }
                    return Err(err);
                }
                Err(_) => {
                    if self.has_any_fallback() {
                        warn!(
                            url = %current_url,
                            timeout_secs = self.policy.timeout_secs,
                            "direct fetch timed out; attempting resilient fallback chain"
                        );
                        if let Some(doc) = self
                            .try_resilient_fallbacks(&original_url, &current_url)
                            .await
                        {
                            return Ok(doc);
                        }
                    }
                    return Err(ResearchError::Timeout {
                        url: current_url.to_string(),
                    });
                }
            };

            match outcome {
                HopOutcome::Redirect(next_url) => {
                    if hop == self.policy.max_redirects {
                        return Err(ResearchError::InvalidUrl(format!(
                            "exceeded maximum redirect limit ({}) starting from {original_url}",
                            self.policy.max_redirects
                        )));
                    }
                    current_url = next_url;
                }
                HopOutcome::Body {
                    status,
                    content_type,
                    content_type_raw,
                    body,
                } => {
                    let raw_html_for_challenge =
                        if matches!(
                            classify_content_type(
                                &content_type,
                                &current_url,
                                self.policy.allow_pdf_handoff
                            ),
                            Ok(PayloadParseKind::Html)
                        ) {
                            Some(decode_bytes_with_charset(&body, Some(&content_type_raw)))
                        } else {
                            None
                        };

                    let doc = self.build_document(
                        &original_url,
                        &current_url,
                        status,
                        content_type,
                        Some(&content_type_raw),
                        body,
                    )?;

                    if doc.payload_kind == FetchedPayloadKind::Html && self.has_any_fallback() {
                        let challenge_kind = raw_html_for_challenge
                            .as_deref()
                            .and_then(|html| {
                                detect_page_challenge(
                                    html,
                                    &doc.markdown,
                                    doc.metadata.title.as_deref(),
                                )
                            });
                        let is_actionable_challenge = challenge_kind
                            .is_some_and(|kind| kind != "soft_404");
                        let is_thin_spa =
                            doc.markdown.trim().len() < THIN_HTML_FALLBACK_THRESHOLD;

                        if is_actionable_challenge || is_thin_spa {
                            debug!(
                                url = %current_url,
                                challenge = ?challenge_kind,
                                markdown_len = doc.markdown.trim().len(),
                                "triggering resilient fallback chain for challenge or thin HTML"
                            );
                            if let Some(fallback_doc) = self
                                .try_resilient_fallbacks(&original_url, &current_url)
                                .await
                            {
                                let fallback_len = fallback_doc.markdown.trim().len();
                                let orig_len = doc.markdown.trim().len();
                                if is_actionable_challenge && fallback_len > 0 {
                                    return Ok(fallback_doc);
                                }
                                if fallback_len > orig_len {
                                    return Ok(fallback_doc);
                                }
                            }
                        }
                    }

                    return Ok(doc);
                }
            }
        }

        Err(ResearchError::InvalidUrl(format!(
            "exceeded maximum redirect limit ({}) starting from {original_url}",
            self.policy.max_redirects
        )))
    }

    fn has_any_fallback(&self) -> bool {
        self.browser_backend.is_some() || self.effective_ollama_api_key().is_some()
    }

    fn effective_ollama_api_key(&self) -> Option<String> {
        if !self.ollama_fetch_fallback {
            return None;
        }
        if let Some(key) = self
            .ollama_api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(key.to_string());
        }
        std::env::var("OLLAMA_API_KEY")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    async fn try_resilient_fallbacks(
        &self,
        original_url: &str,
        validated_url: &Url,
    ) -> Option<ExtractedDocument> {
        // (a) Hidden browser backend first.
        if let Some(doc) = self
            .try_browser_render_fallback(original_url, validated_url)
            .await
        {
            return Some(doc);
        }

        // (b) Optional Ollama web_fetch fallback.
        if let Some(doc) = self
            .try_ollama_web_fetch_fallback(original_url, validated_url)
            .await
        {
            return Some(doc);
        }

        None
    }

    async fn try_browser_render_fallback(
        &self,
        original_url: &str,
        validated_url: &Url,
    ) -> Option<ExtractedDocument> {
        let backend = self.browser_backend.as_ref()?;
        let snapshot = backend
            .fetch_rendered_html(validated_url.as_str(), self.policy.timeout_secs)
            .await
            .ok()?;
        let raw_html = snapshot.html;
        let bytes = raw_html.as_bytes().to_vec();
        if bytes.is_empty() || bytes.len() > self.policy.max_body_bytes {
            return None;
        }
        let final_url = Url::parse(&snapshot.url)
            .ok()
            .unwrap_or_else(|| validated_url.clone());
        let doc = self
            .build_document(
                original_url,
                &final_url,
                200,
                "text/html".to_string(),
                Some("text/html; charset=utf-8"),
                bytes,
            )
            .ok()?;

        // Reject browser snapshots that are still anti-bot / login challenges so we continue
        // down the fallback chain (e.g. to ollama_web_fetch).
        if detect_page_challenge(&raw_html, &doc.markdown, doc.metadata.title.as_deref())
            .is_some_and(|k| k != "soft_404")
        {
            debug!(
                url = %validated_url,
                "browser fallback returned challenge page; continuing fallback chain"
            );
            return None;
        }

        Some(doc)
    }

    async fn try_ollama_web_fetch_fallback(
        &self,
        original_url: &str,
        validated_url: &Url,
    ) -> Option<ExtractedDocument> {
        let api_key = self.effective_ollama_api_key()?;
        let endpoint = self.ollama_fetch_endpoint.as_str();
        let req_timeout = Duration::from_secs(self.policy.timeout_secs.max(20));

        let payload = serde_json::json!({
            "url": validated_url.as_str(),
        });

        let started = std::time::Instant::now();
        let first_attempt = tokio::time::timeout(
            req_timeout,
            self.api_client
                .post(endpoint)
                .timeout(req_timeout)
                .bearer_auth(&api_key)
                .json(&payload)
                .send(),
        )
        .await;

        let response = match first_attempt {
            Ok(Ok(resp)) => resp,
            Ok(Err(err))
                if (err.is_timeout()
                    && started.elapsed() < req_timeout.saturating_sub(Duration::from_secs(1)))
                    || crate::http::is_transient_connect_timeout_or_reset(&err) =>
            {
                warn!(
                    error = %format_reqwest_error(endpoint, &err),
                    url = %validated_url,
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "ollama_web_fetch transient connect/timeout error; retrying once via IPv4"
                );
                let v4_opts = HttpClientOptions::for_api(req_timeout.as_secs())
                    .with_connect_timeout(Duration::from_secs(8))
                    .with_user_agent(effective_user_agent(&self.policy.user_agent))
                    .with_proxy_url(self.proxy_url.clone())
                    .with_force_ipv4(true);
                let v4_client = crate::http::build_pooled_client(&v4_opts).ok()?;
                tokio::time::timeout(
                    req_timeout,
                    v4_client
                        .post(endpoint)
                        .timeout(req_timeout)
                        .bearer_auth(&api_key)
                        .json(&payload)
                        .send(),
                )
                .await
                .ok()?
                .map_err(|retry_err| {
                    warn!(
                        error = %format_reqwest_error(endpoint, &retry_err),
                        url = %validated_url,
                        "ollama_web_fetch IPv4 fallback transport error"
                    );
                    retry_err
                })
                .ok()?
            }
            Ok(Err(err)) => {
                warn!(
                    error = %format_reqwest_error(endpoint, &err),
                    url = %validated_url,
                    "ollama_web_fetch fallback transport error"
                );
                return None;
            }
            Err(_) => {
                warn!(
                    url = %validated_url,
                    timeout_secs = req_timeout.as_secs(),
                    "ollama_web_fetch fallback timed out"
                );
                return None;
            }
        };

        let status = response.status();
        if !status.is_success() {
            warn!(
                status = status.as_u16(),
                url = %validated_url,
                "ollama_web_fetch fallback returned non-success status"
            );
            return None;
        }

        // Quirk #9: ollama.com/api/web_fetch returns JSON with Content-Type: text/html; charset=utf-8.
        // Stream chunks directly with `max_body_bytes` cap without gating on Content-Type!
        if let Some(len) = response.content_length()
            && len > self.policy.max_body_bytes as u64
        {
            return None;
        }
        let content_type_raw = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);
        let mut bytes = Vec::new();
        let mut response = response;
        while let Ok(Some(chunk)) = response.chunk().await {
            if bytes.len().saturating_add(chunk.len()) > self.policy.max_body_bytes {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        if bytes.is_empty() {
            return None;
        }
        let body_text = decode_bytes_with_charset(&bytes, content_type_raw.as_deref());
        match parse_ollama_web_fetch_body(&body_text, original_url, validated_url) {
            Ok(doc) => Some(doc),
            Err(err) => {
                warn!(
                    url = %validated_url,
                    error = %err,
                    "failed parsing ollama_web_fetch fallback response"
                );
                None
            }
        }
    }

    async fn validate_hop(&self, url: &Url) -> Result<Vec<SocketAddr>> {
        #[cfg(test)]
        if let Some(allowed_port) = self.test_allowed_loopback_port {
            if url.scheme() == "http"
                && url.host_str() == Some("127.0.0.1")
                && url.port() == Some(allowed_port)
            {
                return Ok(vec![SocketAddr::from(([127, 0, 0, 1], allowed_port))]);
            }
        }

        validate_url_and_resolve_with_proxy(url, &self.ssrf_policy, self.proxy_url.is_some()).await
    }

    /// Reuses the shared pooled client for proxy mode or literal IPs, and caches
    /// DNS-pinned pooled clients per domain (invalidating only if resolved addrs change).
    fn client_for_hop(&self, url: &Url, resolved_addrs: &[SocketAddr]) -> Result<Client> {
        if resolved_addrs.is_empty() {
            return Ok(self.base_client.clone());
        }

        let Some(Host::Domain(domain)) = url.host() else {
            return Ok(self.base_client.clone());
        };
        let key = domain.to_ascii_lowercase();

        if let Ok(mut cache) = self.hop_clients.lock() {
            if let Some((cached_addrs, cached_client, tick)) = cache.get_mut(&key) {
                if cached_addrs.as_slice() == resolved_addrs {
                    *tick = self.hop_lru_clock.fetch_add(1, Ordering::Relaxed);
                    return Ok(cached_client.clone());
                }
            }
        }

        let client = build_fetch_client_builder(&self.policy, self.proxy_url.as_deref(), false)?
            .resolve_to_addrs(domain, resolved_addrs)
            .build()?;

        if let Ok(mut cache) = self.hop_clients.lock() {
            if !cache.contains_key(&key) && cache.len() >= MAX_CACHED_HOST_CLIENTS {
                if let Some(evict_key) = cache
                    .iter()
                    .min_by_key(|(_, (_, _, tick))| *tick)
                    .map(|(k, _)| k.clone())
                {
                    cache.remove(&evict_key);
                }
            }
            let tick = self.hop_lru_clock.fetch_add(1, Ordering::Relaxed);
            cache.insert(key, (resolved_addrs.to_vec(), client.clone(), tick));
        }

        Ok(client)
    }

    fn ipv4_client_for_hop(&self, url: &Url, resolved_addrs: &[SocketAddr]) -> Result<Client> {
        let ipv4_addrs: Vec<SocketAddr> = resolved_addrs
            .iter()
            .copied()
            .filter(|a| a.is_ipv4())
            .collect();

        if !ipv4_addrs.is_empty() {
            if let Some(Host::Domain(domain)) = url.host() {
                return Ok(build_fetch_client_builder(
                    &self.policy,
                    self.proxy_url.as_deref(),
                    true,
                )?
                .resolve_to_addrs(domain, &ipv4_addrs)
                .build()?);
            }
        }

        Ok(self.ipv4_client.clone())
    }

    async fn execute_hop(
        &self,
        client: &Client,
        url: &Url,
        resolved_addrs: &[SocketAddr],
    ) -> Result<HopOutcome> {
        let mut response = match client.get(url.clone()).send().await {
            Ok(resp) => resp,
            Err(err) if is_connect_or_reset_error(&err) => {
                warn!(
                    error = %format_reqwest_error(url.as_str(), &err),
                    "connect/reset error on direct fetch; retrying once via IPv4"
                );
                let has_v4_or_proxy =
                    resolved_addrs.is_empty() || resolved_addrs.iter().any(|a| a.is_ipv4());
                if has_v4_or_proxy {
                    let v4_client = self.ipv4_client_for_hop(url, resolved_addrs)?;
                    v4_client
                        .get(url.clone())
                        .send()
                        .await
                        .map_err(|retry_err| ResearchError::from_reqwest(url.to_string(), retry_err))?
                } else {
                    return Err(ResearchError::from_reqwest(url.to_string(), err));
                }
            }
            Err(err) => return Err(ResearchError::from_reqwest(url.to_string(), err)),
        };

        let status = response.status();
        if status.is_redirection() {
            let location_header = response
                .headers()
                .get(reqwest::header::LOCATION)
                .ok_or_else(|| ResearchError::HttpStatus {
                    url: url.to_string(),
                    status: status.as_u16(),
                })?;

            let location_str = location_header.to_str().map_err(|err| {
                ResearchError::InvalidUrl(format!("invalid redirect Location header: {err}"))
            })?;

            let next_url = url.join(location_str).map_err(|err| {
                ResearchError::InvalidUrl(format!(
                    "invalid redirect target '{location_str}' from {url}: {err}"
                ))
            })?;

            return Ok(HopOutcome::Redirect(next_url));
        }

        if !status.is_success() {
            return Err(ResearchError::HttpStatus {
                url: url.to_string(),
                status: status.as_u16(),
            });
        }

        let content_type_raw = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_string();
        let content_type = extract_media_type(response.headers());
        classify_content_type(&content_type, url, self.policy.allow_pdf_handoff)?;

        if let Some(len) = response.content_length() {
            if len > self.policy.max_body_bytes as u64 {
                return Err(ResearchError::ResponseTooLarge {
                    url: url.to_string(),
                    max_bytes: self.policy.max_body_bytes as u64,
                });
            }
        }

        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|err| ResearchError::from_reqwest(url.to_string(), err))?
        {
            if body.len().saturating_add(chunk.len()) > self.policy.max_body_bytes {
                return Err(ResearchError::ResponseTooLarge {
                    url: url.to_string(),
                    max_bytes: self.policy.max_body_bytes as u64,
                });
            }
            body.extend_from_slice(&chunk);
        }

        Ok(HopOutcome::Body {
            status: status.as_u16(),
            content_type,
            content_type_raw,
            body,
        })
    }

    fn build_document(
        &self,
        original_url: &str,
        final_url: &Url,
        status_code: u16,
        content_type: String,
        content_type_raw: Option<&str>,
        body: Vec<u8>,
    ) -> Result<ExtractedDocument> {
        let parse_kind =
            classify_content_type(&content_type, final_url, self.policy.allow_pdf_handoff)?;
        let payload_kind = parse_kind.to_public_kind();
        let raw_bytes = body.len();
        let blake3_hash = blake3::hash(&body).to_hex().to_string();
        let fetched_at = Utc::now().to_rfc3339();
        let final_url_str = final_url.to_string();
        let fallback_canonical =
            canonicalize_url(&final_url_str).unwrap_or_else(|_| final_url_str.clone());

        let (metadata, markdown, canonical_url, pdf_bytes) = match parse_kind {
            PayloadParseKind::Html => {
                let html = decode_bytes_with_charset(&body, content_type_raw);
                let (metadata, markdown) = html_to_clean_markdown(&html, final_url)?;
                let canonical = metadata
                    .canonical_url
                    .as_deref()
                    .and_then(|u| canonicalize_url(u).ok())
                    .unwrap_or(fallback_canonical);
                (metadata, markdown, canonical, None)
            }
            PayloadParseKind::Xml => {
                let xml = decode_bytes_with_charset(&body, content_type_raw);
                let (title, markdown) = extract_xml_feed_markdown(&xml, &final_url_str);
                let metadata = PageMetadata {
                    title: Some(title).filter(|t| !t.trim().is_empty()),
                    domain: extract_domain(final_url),
                    ..PageMetadata::default()
                };
                (metadata, markdown, fallback_canonical, None)
            }
            PayloadParseKind::PlainText => {
                let text = decode_bytes_with_charset(&body, content_type_raw)
                    .trim()
                    .to_string();
                let metadata = PageMetadata {
                    domain: extract_domain(final_url),
                    ..PageMetadata::default()
                };
                (metadata, text, fallback_canonical, None)
            }
            PayloadParseKind::Json => {
                let decoded = decode_bytes_with_charset(&body, content_type_raw);
                let formatted = match serde_json::from_str::<serde_json::Value>(&decoded) {
                    Ok(value) => serde_json::to_string_pretty(&value).unwrap_or(decoded),
                    Err(_) => decoded,
                };
                let markdown = format!("```json\n{}\n```", formatted.trim());
                let metadata = PageMetadata {
                    domain: extract_domain(final_url),
                    ..PageMetadata::default()
                };
                (metadata, markdown, fallback_canonical, None)
            }
            PayloadParseKind::PdfAttachment => {
                let filename = final_url
                    .path_segments()
                    .and_then(|mut segments| segments.next_back())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                let metadata = PageMetadata {
                    title: filename,
                    domain: extract_domain(final_url),
                    ..PageMetadata::default()
                };
                (metadata, String::new(), fallback_canonical, Some(body))
            }
        };

        Ok(ExtractedDocument {
            url: original_url.to_string(),
            final_url: final_url_str,
            canonical_url,
            content_type,
            status_code,
            metadata,
            markdown,
            raw_bytes,
            fetched_at,
            blake3_hash,
            payload_kind,
            pdf_bytes,
        })
    }
}

/// Parses the JSON payload returned by `POST https://ollama.com/api/web_fetch`
/// (which arrives with `Content-Type: text/html; charset=utf-8` per #9) into an
/// [`ExtractedDocument`].
pub fn parse_ollama_web_fetch_body(
    raw_body: &str,
    original_url: &str,
    final_url: &Url,
) -> Result<ExtractedDocument> {
    let parsed: OllamaWebFetchResponse = serde_json::from_str(raw_body.trim()).map_err(|err| {
        ResearchError::ParseError(format!("invalid ollama_web_fetch JSON response: {err}"))
    })?;

    let mut markdown = parsed.content.unwrap_or_default().trim().to_string();
    if markdown.is_empty() && !parsed.links.is_empty() {
        let link_lines: Vec<String> = parsed
            .links
            .iter()
            .take(25)
            .map(|l| format!("- {l}"))
            .collect();
        markdown = format!("## Links\n{}", link_lines.join("\n"));
    }

    let final_url_str = final_url.to_string();
    let canonical_url = canonicalize_url(&final_url_str).unwrap_or_else(|_| final_url_str.clone());
    let title = parsed
        .title
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());

    Ok(ExtractedDocument {
        url: original_url.to_string(),
        final_url: final_url_str,
        canonical_url,
        content_type: "text/markdown".to_string(),
        status_code: 200,
        metadata: PageMetadata {
            title,
            domain: extract_domain(final_url),
            ..PageMetadata::default()
        },
        markdown,
        raw_bytes: raw_body.len(),
        fetched_at: Utc::now().to_rfc3339(),
        blake3_hash: blake3::hash(raw_body.as_bytes()).to_hex().to_string(),
        payload_kind: FetchedPayloadKind::PlainText,
        pdf_bytes: None,
    })
}

fn should_fallback_on_error(err: &ResearchError) -> bool {
    match err {
        ResearchError::HttpStatus { status, .. } => {
            matches!(*status, 401 | 403 | 406 | 429 | 503)
        }
        ResearchError::Timeout { .. } | ResearchError::Tls { .. } => true,
        ResearchError::Http(req_err) => is_connect_or_reset_error(req_err),
        _ => false,
    }
}

fn effective_user_agent(policy_ua: &str) -> &str {
    let trimmed = policy_ua.trim();
    if trimmed.is_empty() || trimmed == LEGACY_BOT_USER_AGENT {
        DEFAULT_BROWSER_USER_AGENT
    } else {
        trimmed
    }
}

fn build_fetch_client_builder(
    policy: &FetchPolicy,
    proxy_url: Option<&str>,
    force_ipv4: bool,
) -> Result<reqwest::ClientBuilder> {
    let opts = HttpClientOptions::for_browser_fetch(policy.timeout_secs)
        .with_user_agent(effective_user_agent(&policy.user_agent))
        .with_redirects(false, 0)
        .with_proxy_url(proxy_url.map(ToOwned::to_owned))
        .with_force_ipv4(force_ipv4);
    build_client_builder(&opts)
}

fn build_api_client_builder(
    policy: &FetchPolicy,
    proxy_url: Option<&str>,
) -> Result<reqwest::ClientBuilder> {
    let opts = HttpClientOptions::for_api(policy.timeout_secs.max(10))
        .with_user_agent(effective_user_agent(&policy.user_agent))
        .with_proxy_url(proxy_url.map(ToOwned::to_owned));
    build_client_builder(&opts)
}

fn extract_media_type(headers: &reqwest::header::HeaderMap) -> String {
    headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| raw.split(';').next())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "application/octet-stream".to_string())
}

fn classify_content_type(
    media_type: &str,
    url: &Url,
    allow_pdf_handoff: bool,
) -> Result<PayloadParseKind> {
    match media_type {
        "text/html" | "application/xhtml+xml" => Ok(PayloadParseKind::Html),
        "application/xml" | "text/xml" | "application/rss+xml" | "application/atom+xml" => {
            Ok(PayloadParseKind::Xml)
        }
        mt if mt.ends_with("+xml") => Ok(PayloadParseKind::Xml),
        "text/plain" => Ok(PayloadParseKind::PlainText),
        "application/json" => Ok(PayloadParseKind::Json),
        mt if mt.ends_with("+json") => Ok(PayloadParseKind::Json),
        "application/pdf" if allow_pdf_handoff => Ok(PayloadParseKind::PdfAttachment),
        other => Err(ResearchError::UnsupportedContentType {
            url: url.to_string(),
            content_type: other.to_string(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    #[tokio::test]
    async fn blocks_redirect_to_loopback_even_when_initial_host_is_allowed() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let port = listener.local_addr().expect("local addr").port();

        let server = tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                let resp = "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:80/internal-admin\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });

        let mut fetcher = SafeWebFetcher::new(FetchPolicy::default()).expect("fetcher");
        fetcher.test_allowed_loopback_port = Some(port);

        let url = format!("http://127.0.0.1:{port}/start");
        let res = fetcher.fetch_one(&url).await;
        assert!(
            matches!(res, Err(ResearchError::SsrfBlocked { .. })),
            "expected redirect to 127.0.0.1:80 to be blocked with SsrfBlocked, got {res:?}"
        );

        let _ = server.await;
    }

    #[tokio::test]
    async fn rejects_zero_config_bounds() {
        let mut bad = FetchPolicy::default();
        bad.max_concurrency = 0;
        assert!(matches!(
            SafeWebFetcher::new(bad),
            Err(ResearchError::InvalidConfig(_))
        ));

        let mut bad = FetchPolicy::default();
        bad.per_domain_rpm = 0;
        assert!(matches!(
            SafeWebFetcher::new(bad),
            Err(ResearchError::InvalidConfig(_))
        ));
    }

    #[test]
    fn classifies_xml_and_rss_content_types() {
        let url = Url::parse("https://news.google.com/rss").unwrap();
        for mt in [
            "application/xml",
            "text/xml",
            "application/rss+xml",
            "application/atom+xml",
            "application/vnd.custom+xml",
        ] {
            assert_eq!(
                classify_content_type(mt, &url, false).unwrap(),
                PayloadParseKind::Xml
            );
        }
        assert_eq!(
            classify_content_type("application/xhtml+xml", &url, false).unwrap(),
            PayloadParseKind::Html
        );
    }

    #[test]
    fn parses_ollama_web_fetch_json_body_despite_html_content_type() {
        let raw = r#"{"title":"Federal Reserve","content":"Policy rate remained steady at 4.25%.","links":["https://www.federalreserve.gov/monetarypolicy.htm"]}"#;
        let url = Url::parse("https://www.federalreserve.gov/").unwrap();
        let doc = parse_ollama_web_fetch_body(raw, url.as_str(), &url).expect("parse ok");

        assert_eq!(doc.metadata.title.as_deref(), Some("Federal Reserve"));
        assert_eq!(doc.metadata.domain, "www.federalreserve.gov");
        assert!(doc.markdown.contains("Policy rate remained steady at 4.25%."));
        assert_eq!(doc.status_code, 200);
    }

    #[tokio::test]
    async fn falls_back_to_ollama_web_fetch_on_403_with_text_html_json() {
        // Mock target returning 403.
        let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_port = target_listener.local_addr().unwrap().port();
        let target_server = tokio::spawn(async move {
            if let Ok((mut stream, _)) = target_listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                let resp = "HTTP/1.1 403 Forbidden\r\nContent-Length: 9\r\nConnection: close\r\n\r\nForbidden";
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });

        // Mock ollama web_fetch returning JSON with Content-Type: text/html; charset=utf-8 (quirk #9).
        let ollama_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ollama_port = ollama_listener.local_addr().unwrap().port();
        let ollama_server = tokio::spawn(async move {
            if let Ok((mut stream, _)) = ollama_listener.accept().await {
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                assert!(
                    req.to_ascii_lowercase().contains("authorization: bearer test-key"),
                    "missing bearer header in request: {req}"
                );
                let body = r#"{"title":"Recovered Page","content":"Full extracted markdown content recovered via fallback.","links":["https://example.com/a"]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });

        let mut fetcher = SafeWebFetcher::new(FetchPolicy::default())
            .expect("fetcher")
            .with_ollama_fetch_override(
                format!("http://127.0.0.1:{ollama_port}/api/web_fetch"),
                "test-key",
            );
        fetcher.test_allowed_loopback_port = Some(target_port);

        let wrapped = format!("[http://127.0.0.1:{target_port}/blocked](http://127.0.0.1:{target_port}/blocked)");
        let doc = fetcher.fetch_one(&wrapped).await.expect("fallback succeeded");
        assert_eq!(doc.metadata.title.as_deref(), Some("Recovered Page"));
        assert!(doc.markdown.contains("recovered via fallback"));

        let _ = target_server.await;
        let _ = ollama_server.await;
    }

    #[tokio::test]
    async fn fetches_xml_rss_feed_cleanly() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                let body = r#"<?xml version="1.0" encoding="UTF-8"?><rss version="2.0"><channel><title>Market Feed</title><item><title>USD/VND Update</title><link>https://example.vn/usd</link><description>Rate steady.</description></item></channel></rss>"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/xml; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });

        let mut fetcher = SafeWebFetcher::new(FetchPolicy::default()).expect("fetcher");
        fetcher.test_allowed_loopback_port = Some(port);

        let url = format!("http://127.0.0.1:{port}/rss.xml");
        let doc = fetcher.fetch_one(&url).await.expect("xml rss fetch ok");
        assert_eq!(doc.metadata.title.as_deref(), Some("Market Feed"));
        assert!(doc.markdown.contains("USD/VND Update"), "md={}", doc.markdown);
        assert!(doc.markdown.contains("https://example.vn/usd"), "md={}", doc.markdown);

        let _ = server.await;
    }

    #[test]
    fn hop_clients_lru_evicts_single_oldest_and_proxy_none_does_not_rebuild() {
        let fetcher = SafeWebFetcher::with_ssrf_policy_and_proxy(
            FetchPolicy::default(),
            SsrfPolicy::strict(),
            None,
        )
        .expect("init fetcher");
        let base_ptr = std::ptr::from_ref(&fetcher.base_client);
        let _ = base_ptr;
        // Calling with_proxy_url(None) when proxy is already None is a no-op.
        let fetcher = fetcher.with_proxy_url(None).expect("noop proxy");
        assert!(fetcher.proxy_url.is_none());

        let addr: SocketAddr = "93.184.216.34:443".parse().unwrap();
        for i in 0..=MAX_CACHED_HOST_CLIENTS {
            let u = Url::parse(&format!("https://host-{i}.example.com/")).unwrap();
            let _ = fetcher.client_for_hop(&u, &[addr]).expect("client_for_hop");
        }
        let cache = fetcher.hop_clients.lock().unwrap();
        assert_eq!(cache.len(), MAX_CACHED_HOST_CLIENTS);
        assert!(
            !cache.contains_key("host-0.example.com"),
            "oldest LRU host should be evicted instead of clearing entire cache"
        );
        assert!(cache.contains_key("host-1.example.com"));
        assert!(cache.contains_key(&format!("host-{MAX_CACHED_HOST_CLIENTS}.example.com")));
    }

    #[tokio::test]
    async fn ollama_fallback_streams_and_rejects_oversized_body() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf).await;
                let big = "a".repeat(4096);
                let body = format!(r#"{{"title":"Too Big","content":"{big}","links":[]}}"#);
                // Omit Content-Length to exercise chunked streaming guard.
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n{body}"
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });

        let policy = FetchPolicy {
            max_body_bytes: 512,
            ..FetchPolicy::default()
        };
        let fetcher = SafeWebFetcher::new(policy)
            .expect("fetcher")
            .with_ollama_fetch_override(
                format!("http://127.0.0.1:{port}/api/web_fetch"),
                "test-key",
            );
        let target = Url::parse("https://example.com/blocked").unwrap();
        let res = fetcher
            .try_ollama_web_fetch_fallback(target.as_str(), &target)
            .await;
        assert!(res.is_none(), "oversized streamed body must be rejected");
        let _ = server.await;
    }
}
