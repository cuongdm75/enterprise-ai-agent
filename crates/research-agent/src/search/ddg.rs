use async_trait::async_trait;
use reqwest::header::HeaderMap;
use scraper::{Html, Selector};
use url::Url;

use crate::error::{ResearchError, Result};
use crate::search::{
    SearchProvider, build_browser_http_client, build_extra_headers, build_search_item,
    execute_text_request,
};
use crate::types::{SearchProviderConfig, SearchProviderKind, SearchQuery, SearchResultItem};

const DEFAULT_DDG_LITE_ENDPOINT: &str = "https://lite.duckduckgo.com/lite/";

pub struct DuckDuckGoLiteProvider {
    id: String,
    endpoint: String,
    extra_headers: HeaderMap,
    client: reqwest::Client,
}

impl DuckDuckGoLiteProvider {
    pub fn new(config: &SearchProviderConfig) -> Result<Self> {
        let endpoint = config
            .endpoint
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .unwrap_or(DEFAULT_DDG_LITE_ENDPOINT)
            .to_string();
        let extra_headers = build_extra_headers(&config.extra_headers)?;
        let client = build_browser_http_client(config.timeout_secs)?;

        Ok(Self {
            id: config.id.clone(),
            endpoint,
            extra_headers,
            client,
        })
    }

    pub fn default_fallback() -> Result<Self> {
        Self::new(&SearchProviderConfig::new(
            "duckduckgo-lite",
            SearchProviderKind::DuckDuckGoLite,
        ))
    }
}

#[async_trait]
impl SearchProvider for DuckDuckGoLiteProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> SearchProviderKind {
        SearchProviderKind::DuckDuckGoLite
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchResultItem>> {
        let mut form: Vec<(&str, String)> = vec![("q", query.query.clone())];
        if let Some(days) = query.days {
            let df = if days <= 1 {
                "d"
            } else if days <= 7 {
                "w"
            } else if days <= 31 {
                "m"
            } else {
                "y"
            };
            form.push(("df", df.to_string()));
        }

        let request = self
            .client
            .post(&self.endpoint)
            .headers(self.extra_headers.clone())
            .header(
                "Accept",
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            )
            .header("Origin", "https://lite.duckduckgo.com")
            .header("Referer", "https://lite.duckduckgo.com/")
            .header("Sec-Fetch-Site", "same-origin")
            .header("Sec-Fetch-Mode", "navigate")
            .header("Sec-Fetch-Dest", "document")
            .header("Upgrade-Insecure-Requests", "1")
            .form(&form);

        let html = execute_text_request(&self.id, request).await?;
        if let Some(marker) = detect_ddg_challenge(&html) {
            return Err(ResearchError::Challenge {
                provider: self.id.clone(),
                url: self.endpoint.clone(),
                kind: marker.to_string(),
            });
        }
        parse_ddg_lite_html(&html, query.max_results as usize)
    }
}

/// Detects DuckDuckGo anti-bot / anomaly challenge pages without false-positives on
/// standard search result pages (e.g. `<meta name="robots" ...>`).
pub(crate) fn detect_ddg_challenge(html: &str) -> Option<&'static str> {
    let lower = html.to_ascii_lowercase();
    const CHALLENGE_MARKERS: &[&str] = &[
        "anomaly-modal",
        "challenge-form",
        "bots use duckduckgo",
        "unfortunately, bots use duckduckgo",
        "please complete the following challenge",
        "anomaly.js",
        "g-recaptcha",
        "h-captcha",
        "cf-turnstile",
        "cc=bot",
    ];
    CHALLENGE_MARKERS
        .iter()
        .copied()
        .find(|marker| lower.contains(marker))
}

/// Parses DuckDuckGo Lite HTML into normalized `SearchResultItem` entries.
pub fn parse_ddg_lite_html(html: &str, max_results: usize) -> Result<Vec<SearchResultItem>> {
    if let Some(marker) = detect_ddg_challenge(html) {
        return Err(ResearchError::Challenge {
            provider: "duckduckgo-lite".to_string(),
            url: String::new(),
            kind: marker.to_string(),
        });
    }
    let document = Html::parse_document(html);
    let combined_selector =
        Selector::parse("a.result-link, a.result__a, td.result-snippet, .result__snippet")
            .map_err(|err| ResearchError::ParseError(format!("ddg selector: {err}")))?;

    struct PendingResult {
        url: String,
        title: String,
        snippet: String,
    }

    let mut items = Vec::new();
    let mut pending: Option<PendingResult> = None;

    let flush_pending = |pending: &mut Option<PendingResult>, items: &mut Vec<SearchResultItem>| {
        if items.len() >= max_results {
            *pending = None;
            return;
        }
        if let Some(p) = pending.take() {
            if let Some(item) = build_search_item(
                p.url,
                p.title,
                p.snippet,
                None,
                None,
                None,
                SearchProviderKind::DuckDuckGoLite,
            ) {
                items.push(item);
            }
        }
    };

    for el in document.select(&combined_selector) {
        let name = el.value().name();
        if name == "a" {
            flush_pending(&mut pending, &mut items);
            if items.len() >= max_results {
                break;
            }
            let Some(raw_href) = el.value().attr("href") else {
                continue;
            };
            let resolved_url = resolve_ddg_href(raw_href);
            if is_ddg_internal_or_ad(&resolved_url) {
                pending = None;
                continue;
            }
            let title = el.text().collect::<Vec<_>>().join(" ");
            pending = Some(PendingResult {
                url: resolved_url,
                title,
                snippet: String::new(),
            });
        } else if let Some(ref mut current) = pending {
            if current.snippet.is_empty() {
                current.snippet = el.text().collect::<Vec<_>>().join(" ");
            }
        }
    }

    flush_pending(&mut pending, &mut items);
    Ok(items)
}

fn resolve_ddg_href(raw_href: &str) -> String {
    let trimmed = raw_href.trim();
    let normalized = if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else if trimmed.starts_with('/') {
        format!("https://duckduckgo.com{trimmed}")
    } else {
        trimmed.to_string()
    };

    if let Ok(parsed) = Url::parse(&normalized) {
        if parsed.host_str().is_some_and(|h| h.ends_with("duckduckgo.com"))
            && parsed.path().starts_with("/l")
        {
            if let Some((_, target)) = parsed.query_pairs().find(|(k, _)| k == "uddg") {
                return target.into_owned();
            }
        }
    }

    normalized
}

fn is_ddg_internal_or_ad(url: &str) -> bool {
    if let Ok(parsed) = Url::parse(url) {
        if let Some(host) = parsed.host_str() {
            let lower = host.to_ascii_lowercase();
            return lower == "duckduckgo.com" || lower.ends_with(".duckduckgo.com");
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ddg_parser_keeps_snippets_aligned_when_ad_has_no_snippet() {
        let html = r#"
        <html><body>
          <table>
            <tr><td><a href="https://duckduckgo.com/y.js?ad=1" class="result-link">Sponsored Ad Without Snippet</a></td></tr>
            <tr><td><a href="https://example.com/first" class="result-link">First Real</a></td></tr>
            <tr><td class="result-snippet">First snippet</td></tr>
            <tr><td><a href="https://example.com/second" class="result-link">Second Real Without Snippet</a></td></tr>
            <tr><td><a href="https://example.com/third" class="result-link">Third Real</a></td></tr>
            <tr><td class="result-snippet">Third snippet</td></tr>
          </table>
        </body></html>
        "#;

        let items = parse_ddg_lite_html(html, 5).expect("parse ddg");
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].title, "First Real");
        assert_eq!(items[0].snippet, "First snippet");
        assert_eq!(items[1].title, "Second Real Without Snippet");
        assert_eq!(items[1].snippet, "");
        assert_eq!(items[2].title, "Third Real");
        assert_eq!(items[2].snippet, "Third snippet");
    }

    #[test]
    fn ddg_challenge_detection_catches_antibot_without_false_positive_on_robots_meta() {
        let normal_html = r#"
        <html><head><meta name="robots" content="noindex, nofollow" /></head>
        <body><table>
          <tr><td><a href="https://example.com" class="result-link">Example</a></td></tr>
          <tr><td class="result-snippet">Normal snippet</td></tr>
        </table></body></html>"#;
        assert_eq!(detect_ddg_challenge(normal_html), None);
        assert_eq!(parse_ddg_lite_html(normal_html, 5).expect("ok").len(), 1);

        let challenge_html = r#"
        <html><body>
          <div class="anomaly-modal__modal">
            <form id="challenge-form">Unfortunately, bots use DuckDuckGo too.</form>
          </div>
        </body></html>"#;
        assert!(detect_ddg_challenge(challenge_html).is_some());
        let err = parse_ddg_lite_html(challenge_html, 5).expect_err("challenge must error");
        assert!(matches!(err, ResearchError::Challenge { .. }));
        assert!(err.is_challenge());
    }
}
