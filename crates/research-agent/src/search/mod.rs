pub mod brave;
pub mod browser;
pub mod ddg;
pub mod exa;
pub mod router;
pub mod searxng;
pub mod tavily;

pub use brave::BraveSearchProvider;
pub use browser::{
    BrowserPageSnapshot, BrowserSearchEngine, HeadlessBrowserBackend, HiddenBrowserBackend,
    HiddenBrowserSearchProvider, discover_headless_browser_binary, parse_bing_serp_html,
    parse_ddg_browser_html, parse_google_serp_html,
};
pub use ddg::DuckDuckGoLiteProvider;
pub use exa::ExaProvider;
pub use router::{SearchRouter, SearchRouterBuilder};
pub use searxng::SearxngProvider;
pub use tavily::TavilyProvider;

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use crate::error::{ResearchError, Result};
use crate::types::{SearchProviderKind, SearchQuery, SearchResultItem};
use crate::url_utils::{canonicalize_url, extract_domain_str};

/// Common interface for all web search backends.
#[async_trait]
pub trait SearchProvider: Send + Sync {
    fn id(&self) -> &str;
    fn kind(&self) -> SearchProviderKind;
    async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchResultItem>>;
}

pub(crate) fn build_http_client(timeout_secs: u64) -> Result<reqwest::Client> {
    let timeout = Duration::from_secs(timeout_secs.max(1));
    reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(timeout.min(Duration::from_secs(10)))
        .user_agent("EnterpriseAiAgent-Research/0.1")
        .build()
        .map_err(ResearchError::Http)
}

pub(crate) fn build_extra_headers(extra: &BTreeMap<String, String>) -> Result<HeaderMap> {
    let mut map = HeaderMap::new();
    for (name, value) in extra {
        let header_name = HeaderName::from_bytes(name.trim().as_bytes()).map_err(|err| {
            ResearchError::InvalidConfig(format!("invalid header name '{name}': {err}"))
        })?;
        let header_value = HeaderValue::from_str(value.trim()).map_err(|err| {
            ResearchError::InvalidConfig(format!("invalid header value for '{name}': {err}"))
        })?;
        map.insert(header_name, header_value);
    }
    Ok(map)
}

pub(crate) fn normalize_endpoint(
    configured: Option<&str>,
    default_endpoint: &str,
    required_suffix: &str,
) -> String {
    let raw = configured
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_endpoint);
    let trimmed = raw.trim_end_matches('/');
    if required_suffix.is_empty() || trimmed.ends_with(required_suffix) {
        trimmed.to_string()
    } else {
        format!("{trimmed}{required_suffix}")
    }
}

pub(crate) async fn execute_text_request(
    provider_id: &str,
    request: reqwest::RequestBuilder,
) -> Result<String> {
    let response = request.send().await.map_err(|err| ResearchError::ProviderFailed {
        provider: provider_id.to_string(),
        message: err.to_string(),
    })?;

    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|err| ResearchError::ProviderFailed {
            provider: provider_id.to_string(),
            message: format!("failed reading response body: {err}"),
        })?;

    if !status.is_success() || status == reqwest::StatusCode::ACCEPTED {
        let preview: String = body.chars().take(240).collect();
        return Err(ResearchError::ProviderFailed {
            provider: provider_id.to_string(),
            message: format!("HTTP {}: {}", status.as_u16(), preview),
        });
    }

    Ok(body)
}

pub(crate) fn build_search_item(
    raw_url: String,
    title: String,
    snippet: String,
    content: Option<String>,
    published_at: Option<String>,
    score: Option<f64>,
    provider: SearchProviderKind,
) -> Option<SearchResultItem> {
    let canonical_url = canonicalize_url(&raw_url).ok()?;
    let domain = extract_domain_str(&canonical_url);
    if domain.is_empty() {
        return None;
    }

    let cleaned_title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned_snippet = snippet.split_whitespace().collect::<Vec<_>>().join(" ");

    Some(SearchResultItem {
        url: raw_url,
        canonical_url,
        title: if cleaned_title.is_empty() {
            domain.clone()
        } else {
            cleaned_title
        },
        snippet: cleaned_snippet,
        content: content.filter(|c| !c.trim().is_empty()),
        domain,
        published_at: published_at.filter(|p| !p.trim().is_empty()),
        score,
        provider,
    })
}
