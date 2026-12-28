use async_trait::async_trait;
use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};

use crate::error::{ResearchError, Result};
use crate::search::{
    SearchProvider, apply_query_domain_filters, build_extra_headers, build_http_client,
    build_search_item, execute_text_request, normalize_endpoint, truncate_chars,
};
use crate::types::{SearchProviderConfig, SearchProviderKind, SearchQuery, SearchResultItem};

const DEFAULT_OLLAMA_WEB_SEARCH_ENDPOINT: &str = "https://ollama.com/api/web_search";
const OLLAMA_API_KEY_ENV: &str = "OLLAMA_API_KEY";
const MAX_SNIPPET_CHARS: usize = 400;

/// Search provider backed by Ollama's hosted Web Search API (`POST /api/web_search`).
///
/// NOTE: Ollama's endpoint returns `Content-Type: text/html; charset=utf-8` even though
/// the response body is JSON `{ "results": [{ "title", "url", "content" }] }`, so this
/// provider always parses the response body directly as JSON without gating on `Content-Type`.
pub struct OllamaWebSearchProvider {
    id: String,
    api_key: String,
    endpoint: String,
    extra_headers: HeaderMap,
    client: reqwest::Client,
}

impl OllamaWebSearchProvider {
    pub fn new(config: &SearchProviderConfig) -> Result<Self> {
        let api_key = resolve_ollama_api_key(config.api_key.as_deref()).ok_or_else(|| {
            ResearchError::InvalidConfig(format!(
                "ollama web search provider '{}' requires an api_key or {OLLAMA_API_KEY_ENV} env var",
                config.id
            ))
        })?;

        let endpoint = normalize_endpoint(
            config.endpoint.as_deref(),
            DEFAULT_OLLAMA_WEB_SEARCH_ENDPOINT,
            "/api/web_search",
        );
        let extra_headers = build_extra_headers(&config.extra_headers)?;
        // HttpClientOptions::for_api sets an explicit desktop User-Agent (required by ollama.com).
        let client = build_http_client(config.timeout_secs)?;

        Ok(Self {
            id: config.id.clone(),
            api_key,
            endpoint,
            extra_headers,
            client,
        })
    }

    /// Creates a provider reading `OLLAMA_API_KEY` from the process environment.
    pub fn from_env() -> Result<Self> {
        Self::new(&SearchProviderConfig::new(
            "ollama-web-search",
            SearchProviderKind::OllamaWebSearch,
        ))
    }

    /// Returns `true` if `OLLAMA_API_KEY` is set and non-empty in the environment.
    pub fn has_env_api_key() -> bool {
        std::env::var(OLLAMA_API_KEY_ENV)
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
    }
}

pub(crate) fn resolve_ollama_api_key(configured: Option<&str>) -> Option<String> {
    configured
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            std::env::var(OLLAMA_API_KEY_ENV)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        })
}

#[derive(Serialize)]
struct OllamaSearchRequest<'a> {
    query: &'a str,
    max_results: u8,
}

#[derive(Deserialize)]
struct OllamaSearchResponse {
    #[serde(default)]
    results: Vec<OllamaSearchResult>,
}

#[derive(Deserialize)]
struct OllamaSearchResult {
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    content: String,
}

#[async_trait]
impl SearchProvider for OllamaWebSearchProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> SearchProviderKind {
        SearchProviderKind::OllamaWebSearch
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchResultItem>> {
        let max_results = query.max_results.clamp(1, 10);
        let payload = OllamaSearchRequest {
            query: &query.query,
            max_results,
        };

        let request = self
            .client
            .post(&self.endpoint)
            .headers(self.extra_headers.clone())
            .bearer_auth(&self.api_key)
            .json(&payload);

        let body = execute_text_request(&self.id, request).await?;
        // Deliberately parse JSON directly regardless of Content-Type (ollama.com sends text/html).
        let parsed: OllamaSearchResponse =
            serde_json::from_str(&body).map_err(|err| ResearchError::ProviderFailed {
                provider: self.id.clone(),
                message: format!("invalid Ollama web_search JSON response: {err}"),
            })?;

        let items: Vec<SearchResultItem> = parsed
            .results
            .into_iter()
            .enumerate()
            .filter_map(|(idx, r)| {
                let full_content = r.content.trim().to_string();
                let snippet = truncate_chars(&full_content, MAX_SNIPPET_CHARS);
                let raw_content = if full_content.is_empty() {
                    None
                } else {
                    Some(full_content)
                };
                let score = Some((1.0 - (idx as f64 * 0.05)).max(0.50));
                build_search_item(
                    r.url,
                    r.title,
                    snippet,
                    raw_content,
                    None,
                    score,
                    SearchProviderKind::OllamaWebSearch,
                )
            })
            .collect();

        let mut filtered = apply_query_domain_filters(items, query);
        filtered.truncate(query.max_results.max(1) as usize);
        Ok(filtered)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    async fn spawn_mock_server<F>(handler: F) -> String
    where
        F: Fn(String) -> (u16, &'static str, String) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock server");
        let addr = listener.local_addr().expect("local addr");
        let handler = Arc::new(handler);

        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let handler = Arc::clone(&handler);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let (status, content_type, body) = handler(req);
                    let reason = match status {
                        200 => "OK",
                        401 => "Unauthorized",
                        _ => "Error",
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                });
            }
        });

        format!("http://{addr}")
    }

    #[tokio::test]
    async fn ollama_parses_json_even_when_content_type_is_text_html() {
        let long_content = format!("Federal Reserve policy overview. {}", "Rates remain steady. ".repeat(30));
        let long_content_clone = long_content.clone();

        let base_url = spawn_mock_server(move |req| {
            let lower = req.to_ascii_lowercase();
            assert!(req.starts_with("POST /api/web_search "));
            assert!(lower.contains("authorization: bearer test-ollama-token"));
            assert!(lower.contains("user-agent: mozilla/5.0"));
            assert!(req.contains("\"query\":\"fed interest rate\""));

            let body = serde_json::json!({
                "results": [
                    {
                        "title": "Federal Reserve Policy",
                        "url": "https://www.federalreserve.gov/monetarypolicy/?utm_source=ollama",
                        "content": long_content_clone
                    },
                    {
                        "title": "Example Blog",
                        "url": "https://blog.example.com/rates",
                        "content": "Commentary about Fed policy."
                    }
                ]
            })
            .to_string();
            // Reproduce exact ollama.com quirk: Content-Type: text/html; charset=utf-8 with JSON body.
            (200, "text/html; charset=utf-8", body)
        })
        .await;

        let cfg = SearchProviderConfig::new("ollama-test", SearchProviderKind::OllamaWebSearch)
            .with_api_key("test-ollama-token")
            .with_endpoint(base_url);
        let provider = OllamaWebSearchProvider::new(&cfg).expect("provider");

        let items = provider
            .search(&SearchQuery::new("fed interest rate").with_max_results(5))
            .await
            .expect("ollama search");

        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Federal Reserve Policy");
        assert_eq!(
            items[0].canonical_url,
            "https://www.federalreserve.gov/monetarypolicy"
        );
        assert_eq!(items[0].provider, SearchProviderKind::OllamaWebSearch);
        assert!(items[0].snippet.chars().count() <= MAX_SNIPPET_CHARS);
        assert!(items[0].snippet.starts_with("Federal Reserve policy overview."));
        assert_eq!(items[0].content.as_deref(), Some(long_content.trim()));
        assert_eq!(items[0].score, Some(1.0));
        assert!(items[1].score.unwrap() < items[0].score.unwrap());
    }

    #[tokio::test]
    async fn ollama_applies_client_side_include_and_exclude_domains() {
        let base_url = spawn_mock_server(|_req| {
            let body = serde_json::json!({
                "results": [
                    {
                        "title": "Fed Official",
                        "url": "https://www.federalreserve.gov/a",
                        "content": "Official statement."
                    },
                    {
                        "title": "SBV Official",
                        "url": "https://sbv.gov.vn/b",
                        "content": "Vietnamese central bank."
                    },
                    {
                        "title": "Noise",
                        "url": "https://spam.example.com/c",
                        "content": "Should be excluded."
                    }
                ]
            })
            .to_string();
            (200, "text/html; charset=utf-8", body)
        })
        .await;

        let cfg = SearchProviderConfig::new("ollama-filter", SearchProviderKind::OllamaWebSearch)
            .with_api_key("k")
            .with_endpoint(base_url);
        let provider = OllamaWebSearchProvider::new(&cfg).expect("provider");

        let include_items = provider
            .search(
                &SearchQuery::new("central bank")
                    .with_include_domains(["federalreserve.gov", "gov.vn"]),
            )
            .await
            .expect("include filter");
        assert_eq!(include_items.len(), 2);

        let exclude_items = provider
            .search(&SearchQuery::new("central bank").with_exclude_domains(["spam.example.com"]))
            .await
            .expect("exclude filter");
        assert_eq!(exclude_items.len(), 2);
        assert!(exclude_items.iter().all(|i| i.domain != "spam.example.com"));
    }

    #[tokio::test]
    async fn ollama_handles_401_without_leaking_key() {
        let secret = "super-secret-ollama-key-xyz";
        let base_url = spawn_mock_server(|_req| {
            (401, "application/json", r#"{"error":"Unauthorized"}"#.to_string())
        })
        .await;

        let cfg = SearchProviderConfig::new("ollama-401", SearchProviderKind::OllamaWebSearch)
            .with_api_key(secret)
            .with_endpoint(base_url);
        let provider = OllamaWebSearchProvider::new(&cfg).expect("provider");
        let err = provider
            .search(&SearchQuery::new("test"))
            .await
            .expect_err("should fail");
        let msg = err.to_string();
        assert!(msg.contains("401"));
        assert!(!msg.contains(secret));
    }
}
