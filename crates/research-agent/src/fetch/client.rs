use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use futures::future::join_all;
use governor::{DefaultKeyedRateLimiter, Quota, RateLimiter};
use reqwest::Client;
use tokio::sync::Semaphore;
use url::{Host, Url};

use crate::error::{ResearchError, Result};
use crate::fetch::extractor::html_to_clean_markdown;
use crate::fetch::ssrf::{SsrfPolicy, validate_url_and_resolve};
use crate::search::HiddenBrowserBackend;
use crate::types::{
    ExtractedDocument, FetchOutcome, FetchPolicy, FetchedPayloadKind, PageMetadata,
};
use crate::url_utils::{canonicalize_url, extract_domain};

/// SSRF-hardened, concurrency-bounded, rate-limited HTTP fetcher and content extractor.
#[derive(Clone)]
pub struct SafeWebFetcher {
    policy: FetchPolicy,
    ssrf_policy: SsrfPolicy,
    base_client: Client,
    semaphore: Arc<Semaphore>,
    rate_limiter: Arc<DefaultKeyedRateLimiter<String>>,
    browser_backend: Option<Arc<dyn HiddenBrowserBackend>>,
    #[cfg(test)]
    test_allowed_loopback_port: Option<u16>,
}

enum HopOutcome {
    Redirect(Url),
    Body {
        status: u16,
        content_type: String,
        body: Vec<u8>,
    },
}

impl SafeWebFetcher {
    /// Creates a new `SafeWebFetcher` enforcing the strict production `SsrfPolicy`.
    pub fn new(policy: FetchPolicy) -> Result<Self> {
        Self::with_ssrf_policy(policy, SsrfPolicy::strict())
    }

    /// Creates a new `SafeWebFetcher` with an explicit `SsrfPolicy`
    /// (use `SsrfPolicy::allow_loopback_for_testing()` only in local mock HTTP tests).
    pub fn with_ssrf_policy(policy: FetchPolicy, ssrf_policy: SsrfPolicy) -> Result<Self> {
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

        let base_client = build_client_builder(&policy).build()?;
        let semaphore = Arc::new(Semaphore::new(policy.max_concurrency));
        let rate_limiter = Arc::new(RateLimiter::keyed(Quota::per_minute(rpm)));

        Ok(Self {
            policy,
            ssrf_policy,
            base_client,
            semaphore,
            rate_limiter,
            browser_backend: None,
            #[cfg(test)]
            test_allowed_loopback_port: None,
        })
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
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            return Err(ResearchError::InvalidUrl("empty URL".to_string()));
        }
        let mut current_url = Url::parse(trimmed)
            .map_err(|err| ResearchError::InvalidUrl(format!("{trimmed}: {err}")))?;

        for hop in 0..=self.policy.max_redirects {
            let resolved_addrs = self.validate_hop(&current_url).await?;

            let domain = extract_domain(&current_url);
            if !domain.is_empty() {
                self.rate_limiter.until_key_ready(&domain).await;
            }

            let client = self.client_for_hop(&current_url, &resolved_addrs)?;
            let hop_timeout = Duration::from_secs(self.policy.timeout_secs);

            let outcome = match tokio::time::timeout(
                hop_timeout,
                self.execute_hop(&client, &current_url),
            )
            .await
            {
                Ok(Ok(outcome)) => outcome,
                Ok(Err(ResearchError::HttpStatus { status, .. }))
                    if matches!(status, 403 | 503) && self.browser_backend.is_some() =>
                {
                    if let Some(doc) = self
                        .try_browser_render_fallback(trimmed, &current_url)
                        .await
                    {
                        return Ok(doc);
                    }
                    return Err(ResearchError::HttpStatus {
                        url: current_url.to_string(),
                        status,
                    });
                }
                Ok(Err(err)) => return Err(err),
                Err(_) => {
                    return Err(ResearchError::Timeout {
                        url: current_url.to_string(),
                    });
                }
            };

            match outcome {
                HopOutcome::Redirect(next_url) => {
                    if hop == self.policy.max_redirects {
                        return Err(ResearchError::InvalidUrl(format!(
                            "exceeded maximum redirect limit ({}) starting from {trimmed}",
                            self.policy.max_redirects
                        )));
                    }
                    current_url = next_url;
                }
                HopOutcome::Body {
                    status,
                    content_type,
                    body,
                } => {
                    let doc = self.build_document(
                        trimmed,
                        &current_url,
                        status,
                        content_type,
                        body,
                    )?;
                    if doc.payload_kind == FetchedPayloadKind::Html
                        && doc.markdown.trim().len() < 120
                        && self.browser_backend.is_some()
                    {
                        if let Some(rendered_doc) = self
                            .try_browser_render_fallback(trimmed, &current_url)
                            .await
                        {
                            if rendered_doc.markdown.trim().len() > doc.markdown.trim().len() {
                                return Ok(rendered_doc);
                            }
                        }
                    }
                    return Ok(doc);
                }
            }
        }

        Err(ResearchError::InvalidUrl(format!(
            "exceeded maximum redirect limit ({}) starting from {trimmed}",
            self.policy.max_redirects
        )))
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
        let bytes = snapshot.html.into_bytes();
        if bytes.is_empty() || bytes.len() > self.policy.max_body_bytes {
            return None;
        }
        let final_url = Url::parse(&snapshot.url)
            .ok()
            .unwrap_or_else(|| validated_url.clone());
        self.build_document(
            original_url,
            &final_url,
            200,
            "text/html".to_string(),
            bytes,
        )
        .ok()
    }

    async fn validate_hop(&self, url: &Url) -> Result<Vec<std::net::SocketAddr>> {
        #[cfg(test)]
        if let Some(allowed_port) = self.test_allowed_loopback_port {
            if url.scheme() == "http"
                && url.host_str() == Some("127.0.0.1")
                && url.port() == Some(allowed_port)
            {
                return Ok(vec![std::net::SocketAddr::from((
                    [127, 0, 0, 1],
                    allowed_port,
                ))]);
            }
        }

        validate_url_and_resolve(url, &self.ssrf_policy).await
    }

    fn client_for_hop(
        &self,
        url: &Url,
        resolved_addrs: &[std::net::SocketAddr],
    ) -> Result<Client> {
        match url.host() {
            Some(Host::Domain(domain)) => Ok(build_client_builder(&self.policy)
                .resolve_to_addrs(domain, resolved_addrs)
                .build()?),
            _ => Ok(self.base_client.clone()),
        }
    }

    async fn execute_hop(&self, client: &Client, url: &Url) -> Result<HopOutcome> {
        let mut response = client
            .get(url.clone())
            .send()
            .await
            .map_err(|err| map_reqwest_error(err, url))?;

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
            .map_err(|err| map_reqwest_error(err, url))?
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
            body,
        })
    }

    fn build_document(
        &self,
        original_url: &str,
        final_url: &Url,
        status_code: u16,
        content_type: String,
        body: Vec<u8>,
    ) -> Result<ExtractedDocument> {
        let payload_kind =
            classify_content_type(&content_type, final_url, self.policy.allow_pdf_handoff)?;
        let raw_bytes = body.len();
        let blake3_hash = blake3::hash(&body).to_hex().to_string();
        let fetched_at = Utc::now().to_rfc3339();
        let final_url_str = final_url.to_string();
        let fallback_canonical =
            canonicalize_url(&final_url_str).unwrap_or_else(|_| final_url_str.clone());

        let (metadata, markdown, canonical_url, pdf_bytes) = match payload_kind {
            FetchedPayloadKind::Html => {
                let html = String::from_utf8_lossy(&body);
                let (metadata, markdown) = html_to_clean_markdown(&html, final_url)?;
                let canonical = metadata
                    .canonical_url
                    .as_deref()
                    .and_then(|u| canonicalize_url(u).ok())
                    .unwrap_or(fallback_canonical);
                (metadata, markdown, canonical, None)
            }
            FetchedPayloadKind::PlainText => {
                let text = String::from_utf8_lossy(&body).trim().to_string();
                let metadata = PageMetadata {
                    domain: extract_domain(final_url),
                    ..PageMetadata::default()
                };
                (metadata, text, fallback_canonical, None)
            }
            FetchedPayloadKind::Json => {
                let formatted = match serde_json::from_slice::<serde_json::Value>(&body) {
                    Ok(value) => serde_json::to_string_pretty(&value)
                        .unwrap_or_else(|_| String::from_utf8_lossy(&body).into_owned()),
                    Err(_) => String::from_utf8_lossy(&body).into_owned(),
                };
                let markdown = format!("```json\n{}\n```", formatted.trim());
                let metadata = PageMetadata {
                    domain: extract_domain(final_url),
                    ..PageMetadata::default()
                };
                (metadata, markdown, fallback_canonical, None)
            }
            FetchedPayloadKind::PdfAttachment => {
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

fn build_client_builder(policy: &FetchPolicy) -> reqwest::ClientBuilder {
    let timeout = Duration::from_secs(policy.timeout_secs);
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(timeout)
        .timeout(timeout)
        .user_agent(&policy.user_agent)
}

fn map_reqwest_error(err: reqwest::Error, url: &Url) -> ResearchError {
    if err.is_timeout() {
        ResearchError::Timeout {
            url: url.to_string(),
        }
    } else {
        ResearchError::Http(err)
    }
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
) -> Result<FetchedPayloadKind> {
    match media_type {
        "text/html" | "application/xhtml+xml" => Ok(FetchedPayloadKind::Html),
        "text/plain" => Ok(FetchedPayloadKind::PlainText),
        "application/json" => Ok(FetchedPayloadKind::Json),
        mt if mt.ends_with("+json") => Ok(FetchedPayloadKind::Json),
        "application/pdf" if allow_pdf_handoff => Ok(FetchedPayloadKind::PdfAttachment),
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
}
