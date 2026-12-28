pub mod brave;
pub mod browser;
pub mod ddg;
pub mod exa;
pub mod ollama;
pub mod router;
pub mod rss;
pub mod searxng;
pub mod tavily;
pub mod wikipedia;

pub use brave::BraveSearchProvider;
pub use browser::{
    BrowserPageSnapshot, BrowserSearchEngine, HeadlessBrowserBackend, HiddenBrowserBackend,
    HiddenBrowserSearchProvider, discover_headless_browser_binary, parse_bing_serp_html,
    parse_ddg_browser_html, parse_google_serp_html,
};
pub use ddg::DuckDuckGoLiteProvider;
pub use exa::ExaProvider;
pub use ollama::OllamaWebSearchProvider;
pub use router::{SearchRouter, SearchRouterBuilder};
pub use rss::RssSearchProvider;
pub use searxng::SearxngProvider;
pub use tavily::TavilyProvider;
pub use wikipedia::WikipediaSearchProvider;

use std::collections::BTreeMap;

use async_trait::async_trait;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use scraper::Html;

use crate::error::{ResearchError, Result};
use crate::http::{HttpClientOptions, build_pooled_client, format_reqwest_error};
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
    build_pooled_client(&HttpClientOptions::for_api(timeout_secs))
}

pub(crate) fn build_browser_http_client(timeout_secs: u64) -> Result<reqwest::Client> {
    build_pooled_client(&HttpClientOptions::for_browser_fetch(timeout_secs))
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

/// Executes an HTTP request and returns the raw response body as UTF-8 text without
/// gating on `Content-Type` (important for endpoints like Ollama web search and DDG IA).
///
/// Preserves the full reqwest `.source()` chain on transport/TLS/proxy/decode errors
/// and classifies HTTP 202 as `ResearchError::Challenge` and HTTP 429 as
/// `ResearchError::HttpStatus { status: 429 }`.
pub(crate) async fn execute_text_request(
    provider_id: &str,
    request: reqwest::RequestBuilder,
) -> Result<String> {
    let response = request.send().await.map_err(|err| {
        let url = err.url().map(|u| u.as_str().to_string()).unwrap_or_default();
        ResearchError::from_reqwest(url, err)
    })?;

    let status = response.status();
    let final_url = response.url().to_string();
    let body = response.text().await.map_err(|err| {
        let mapped = ResearchError::from_reqwest(final_url.clone(), err);
        match mapped {
            ResearchError::Tls { .. }
            | ResearchError::Proxy { .. }
            | ResearchError::Timeout { .. } => mapped,
            ResearchError::Http(inner) => ResearchError::ProviderFailed {
                provider: provider_id.to_string(),
                message: format!(
                    "failed reading response body: {}",
                    format_reqwest_error(&final_url, &inner)
                ),
            },
            other => other,
        }
    })?;

    if status == reqwest::StatusCode::ACCEPTED {
        return Err(ResearchError::Challenge {
            provider: provider_id.to_string(),
            url: final_url,
            kind: "HTTP 202".to_string(),
        });
    }
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err(ResearchError::HttpStatus {
            url: final_url,
            status: 429,
        });
    }
    if status == reqwest::StatusCode::PROXY_AUTHENTICATION_REQUIRED {
        let preview: String = body.chars().take(240).collect();
        return Err(ResearchError::Proxy {
            url: final_url,
            message: format!("HTTP 407: {preview}"),
        });
    }

    if !status.is_success() {
        let preview: String = body.chars().take(240).collect();
        return Err(ResearchError::ProviderFailed {
            provider: provider_id.to_string(),
            message: format!("HTTP {}: {}", status.as_u16(), preview),
        });
    }

    Ok(body)
}

/// Returns `true` when `query` targets Vietnamese content based on explicit
/// `query.language` or Vietnamese diacritics in the query text.
pub(crate) fn is_vietnamese_query(query: &SearchQuery) -> bool {
    if let Some(lang) = query
        .language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let lower = lang.to_ascii_lowercase();
        if lower == "vi" || lower.starts_with("vi-") || lower.starts_with("vi_") {
            return true;
        }
        if lower == "en" || lower.starts_with("en-") || lower.starts_with("en_") {
            return false;
        }
    }

    query.query.chars().any(is_vietnamese_char)
}

fn is_vietnamese_char(c: char) -> bool {
    matches!(
        c,
        'ă' | 'â' | 'đ' | 'ê' | 'ô' | 'ơ' | 'ư'
        | 'Ă' | 'Â' | 'Đ' | 'Ê' | 'Ô' | 'Ơ' | 'Ư'
        | 'à' | 'á' | 'ả' | 'ã' | 'ạ'
        | 'ằ' | 'ắ' | 'ẳ' | 'ẵ' | 'ặ'
        | 'ầ' | 'ấ' | 'ẩ' | 'ẫ' | 'ậ'
        | 'è' | 'é' | 'ẻ' | 'ẽ' | 'ẹ'
        | 'ề' | 'ế' | 'ể' | 'ễ' | 'ệ'
        | 'ì' | 'í' | 'ỉ' | 'ĩ' | 'ị'
        | 'ò' | 'ó' | 'ỏ' | 'õ' | 'ọ'
        | 'ồ' | 'ố' | 'ổ' | 'ỗ' | 'ộ'
        | 'ờ' | 'ớ' | 'ở' | 'ỡ' | 'ợ'
        | 'ù' | 'ú' | 'ủ' | 'ũ' | 'ụ'
        | 'ừ' | 'ứ' | 'ử' | 'ữ' | 'ự'
        | 'ỳ' | 'ý' | 'ỷ' | 'ỹ' | 'ỵ'
        | 'À' | 'Á' | 'Ả' | 'Ã' | 'Ạ'
        | 'Ằ' | 'Ắ' | 'Ẳ' | 'Ẵ' | 'Ặ'
        | 'Ầ' | 'Ấ' | 'Ẩ' | 'Ẫ' | 'Ậ'
        | 'È' | 'É' | 'Ẻ' | 'Ẽ' | 'Ẹ'
        | 'Ề' | 'Ế' | 'Ể' | 'Ễ' | 'Ệ'
        | 'Ì' | 'Í' | 'Ỉ' | 'Ĩ' | 'Ị'
        | 'Ò' | 'Ó' | 'Ỏ' | 'Õ' | 'Ọ'
        | 'Ồ' | 'Ố' | 'Ổ' | 'Ỗ' | 'Ộ'
        | 'Ờ' | 'Ớ' | 'Ở' | 'Ỡ' | 'Ợ'
        | 'Ù' | 'Ú' | 'Ủ' | 'Ũ' | 'Ụ'
        | 'Ừ' | 'Ứ' | 'Ử' | 'Ữ' | 'Ự'
        | 'Ỳ' | 'Ý' | 'Ỷ' | 'Ỹ' | 'Ỵ'
    )
}

/// Checks whether a candidate domain satisfies optional `include_domains` and
/// `exclude_domains` filters (exact or subdomain suffix match).
pub(crate) fn matches_domain_filter(
    domain: &str,
    include_domains: &[String],
    exclude_domains: &[String],
) -> bool {
    let candidate = domain
        .trim()
        .trim_start_matches("www.")
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if candidate.is_empty() {
        return include_domains.is_empty();
    }

    let domain_matches = |pattern_raw: &str| {
        let pattern = pattern_raw
            .trim()
            .trim_start_matches("www.")
            .trim_start_matches('.')
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if pattern.is_empty() {
            return false;
        }
        candidate == pattern
            || (candidate.len() > pattern.len()
                && candidate.ends_with(&pattern)
                && candidate.as_bytes()[candidate.len() - pattern.len() - 1] == b'.')
    };

    if !include_domains.is_empty() && !include_domains.iter().any(|p| domain_matches(p)) {
        return false;
    }
    if exclude_domains.iter().any(|p| domain_matches(p)) {
        return false;
    }
    true
}

pub(crate) fn apply_query_domain_filters(
    items: Vec<SearchResultItem>,
    query: &SearchQuery,
) -> Vec<SearchResultItem> {
    if query.include_domains.is_empty() && query.exclude_domains.is_empty() {
        return items;
    }
    items
        .into_iter()
        .filter(|item| {
            matches_domain_filter(&item.domain, &query.include_domains, &query.exclude_domains)
        })
        .collect()
}

/// Strips HTML tags and decodes HTML entities into clean single-spaced plain text.
pub(crate) fn strip_html_tags(input: &str) -> String {
    if input.trim().is_empty() {
        return String::new();
    }
    if !input.contains('<') && !input.contains('&') {
        return input.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    let spaced = input
        .replace("<br>", " ")
        .replace("<br/>", " ")
        .replace("<br />", " ")
        .replace("</p>", " ")
        .replace("</div>", " ")
        .replace("</li>", " ");
    let fragment = Html::parse_fragment(&spaced);
    fragment
        .root_element()
        .text()
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Truncates a string cleanly on a UTF-8 char boundary up to `max_chars`.
pub(crate) fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    trimmed.chars().take(max_chars).collect::<String>().trim_end().to_string()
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
        content: content.map(|c| c.trim().to_string()).filter(|c| !c.is_empty()),
        domain,
        published_at: published_at.filter(|p| !p.trim().is_empty()),
        score,
        provider,
    })
}
