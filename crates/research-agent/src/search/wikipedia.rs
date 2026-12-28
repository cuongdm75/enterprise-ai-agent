use async_trait::async_trait;
use futures::future::join_all;
use reqwest::header::HeaderMap;
use serde::Deserialize;
use tracing::warn;

use crate::error::{ResearchError, Result};
use crate::search::{
    SearchProvider, apply_query_domain_filters, build_extra_headers, build_http_client,
    build_search_item, execute_text_request, is_vietnamese_query, strip_html_tags,
};
use crate::types::{SearchProviderConfig, SearchProviderKind, SearchQuery, SearchResultItem};
use crate::url_utils::dedupe_search_results;

const DEFAULT_EN_WIKI_API: &str = "https://en.wikipedia.org/w/api.php";
const DEFAULT_VI_WIKI_API: &str = "https://vi.wikipedia.org/w/api.php";
const DEFAULT_EN_WIKI_ARTICLE_BASE: &str = "https://en.wikipedia.org/wiki";
const DEFAULT_VI_WIKI_ARTICLE_BASE: &str = "https://vi.wikipedia.org/wiki";
const DEFAULT_DDG_IA_API: &str = "https://api.duckduckgo.com/";

/// Keyless reference search provider combining the Wikipedia Search API
/// (`vi.wikipedia.org` / `en.wikipedia.org` based on query language) and the
/// DuckDuckGo Instant Answer API (`api.duckduckgo.com/?format=json&no_html=1`).
pub struct WikipediaSearchProvider {
    id: String,
    en_wiki_api: String,
    vi_wiki_api: String,
    en_wiki_article_base: String,
    vi_wiki_article_base: String,
    ddg_ia_api: String,
    extra_headers: HeaderMap,
    client: reqwest::Client,
}

impl WikipediaSearchProvider {
    pub fn new(config: &SearchProviderConfig) -> Result<Self> {
        let extra_headers = build_extra_headers(&config.extra_headers)?;
        let client = build_http_client(config.timeout_secs)?;
        Ok(Self {
            id: config.id.clone(),
            en_wiki_api: DEFAULT_EN_WIKI_API.to_string(),
            vi_wiki_api: DEFAULT_VI_WIKI_API.to_string(),
            en_wiki_article_base: DEFAULT_EN_WIKI_ARTICLE_BASE.to_string(),
            vi_wiki_article_base: DEFAULT_VI_WIKI_ARTICLE_BASE.to_string(),
            ddg_ia_api: DEFAULT_DDG_IA_API.to_string(),
            extra_headers,
            client,
        })
    }

    pub fn default_fallback() -> Result<Self> {
        Self::new(&SearchProviderConfig::new(
            "wikipedia",
            SearchProviderKind::Wikipedia,
        ))
    }

    pub fn with_endpoints(
        mut self,
        en_wiki_api: impl Into<String>,
        vi_wiki_api: impl Into<String>,
        ddg_ia_api: impl Into<String>,
    ) -> Self {
        self.en_wiki_api = en_wiki_api.into();
        self.vi_wiki_api = vi_wiki_api.into();
        self.ddg_ia_api = ddg_ia_api.into();
        self
    }

    async fn search_wikipedia(&self, query: &SearchQuery, limit: usize) -> Result<Vec<SearchResultItem>> {
        let is_vi = is_vietnamese_query(query);
        let api_url = if is_vi {
            &self.vi_wiki_api
        } else {
            &self.en_wiki_api
        };
        let article_base = if is_vi {
            &self.vi_wiki_article_base
        } else {
            &self.en_wiki_article_base
        };

        let request = self
            .client
            .get(api_url)
            .headers(self.extra_headers.clone())
            .header("Accept", "application/json")
            .query(&[
                ("action", "query"),
                ("list", "search"),
                ("srsearch", query.query.trim()),
                ("utf8", ""),
                ("format", "json"),
                ("srlimit", &limit.clamp(1, 20).to_string()),
            ]);

        let body = execute_text_request(&format!("{}:wiki_api", self.id), request).await?;
        let parsed: WikiApiResponse =
            serde_json::from_str(&body).map_err(|err| ResearchError::ProviderFailed {
                provider: self.id.clone(),
                message: format!("invalid Wikipedia API JSON: {err}"),
            })?;

        let items = parsed
            .query
            .map(|q| q.search)
            .unwrap_or_default()
            .into_iter()
            .enumerate()
            .filter_map(|(idx, hit)| {
                let slug = encode_wiki_title(&hit.title);
                if slug.is_empty() {
                    return None;
                }
                let url = format!("{}/{slug}", article_base.trim_end_matches('/'));
                let snippet = strip_html_tags(&hit.snippet);
                let score = Some((0.75 - (idx as f64 * 0.05)).max(0.40));
                build_search_item(
                    url,
                    hit.title,
                    snippet,
                    None,
                    hit.timestamp,
                    score,
                    SearchProviderKind::Wikipedia,
                )
            })
            .collect();

        Ok(items)
    }

    async fn search_ddg_instant_answer(
        &self,
        query: &SearchQuery,
        limit: usize,
    ) -> Result<Vec<SearchResultItem>> {
        let request = self
            .client
            .get(&self.ddg_ia_api)
            .headers(self.extra_headers.clone())
            .header("Accept", "application/json")
            .query(&[
                ("q", query.query.trim()),
                ("format", "json"),
                ("no_html", "1"),
                ("skip_disambig", "1"),
            ]);

        let body = execute_text_request(&format!("{}:ddg_ia", self.id), request).await?;
        // DDG Instant Answer returns `Content-Type: application/x-javascript`; parse JSON directly.
        let parsed: DdgInstantAnswer =
            serde_json::from_str(&body).map_err(|err| ResearchError::ProviderFailed {
                provider: self.id.clone(),
                message: format!("invalid DuckDuckGo Instant Answer JSON: {err}"),
            })?;

        let mut items = Vec::new();
        if !parsed.abstract_url.trim().is_empty() && !parsed.abstract_text.trim().is_empty() {
            let title = if parsed.heading.trim().is_empty() {
                query.query.clone()
            } else {
                parsed.heading.clone()
            };
            let abstract_clean = strip_html_tags(&parsed.abstract_text);
            if let Some(item) = build_search_item(
                parsed.abstract_url,
                title,
                abstract_clean.clone(),
                Some(abstract_clean),
                None,
                Some(0.80),
                SearchProviderKind::Wikipedia,
            ) {
                items.push(item);
            }
        }

        collect_related_topics(&parsed.related_topics, limit, &mut items);
        Ok(items)
    }
}

#[async_trait]
impl SearchProvider for WikipediaSearchProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> SearchProviderKind {
        SearchProviderKind::Wikipedia
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchResultItem>> {
        let max_results = query.max_results.clamp(1, 20) as usize;
        let wiki_fut = async { ("wikipedia_api", self.search_wikipedia(query, max_results).await) };
        let ddg_fut = async {
            (
                "ddg_instant_answer",
                self.search_ddg_instant_answer(query, max_results).await,
            )
        };

        let results = join_all([
            Box::pin(wiki_fut) as std::pin::Pin<Box<dyn std::future::Future<Output = _> + Send>>,
            Box::pin(ddg_fut),
        ])
        .await;

        let mut combined = Vec::new();
        let mut errors = Vec::new();
        let mut any_ok = false;

        for (source_name, res) in results {
            match res {
                Ok(items) => {
                    any_ok = true;
                    combined.extend(items);
                }
                Err(err) => {
                    let msg = format!("{source_name}: {err}");
                    warn!(provider = %self.id, "{msg}");
                    errors.push(msg);
                }
            }
        }

        if combined.is_empty() && !any_ok {
            return Err(ResearchError::ProviderFailed {
                provider: self.id.clone(),
                message: format!("wikipedia/ddg_ia failed: {}", errors.join("; ")),
            });
        }

        let deduped = dedupe_search_results(combined);
        let mut filtered = apply_query_domain_filters(deduped, query);
        filtered.truncate(max_results);
        Ok(filtered)
    }
}

fn encode_wiki_title(title: &str) -> String {
    let normalized = title.trim().replace(' ', "_");
    url::form_urlencoded::byte_serialize(normalized.as_bytes())
        .collect::<String>()
        .replace('+', "_")
}

fn collect_related_topics(topics: &[DdgTopic], limit: usize, out: &mut Vec<SearchResultItem>) {
    for topic in topics {
        if out.len() >= limit {
            break;
        }
        match topic {
            DdgTopic::Entry { first_url, text } => {
                if first_url.trim().is_empty() || text.trim().is_empty() {
                    continue;
                }
                let cleaned = strip_html_tags(text);
                let title = cleaned
                    .split(" - ")
                    .next()
                    .unwrap_or(&cleaned)
                    .chars()
                    .take(100)
                    .collect::<String>();
                if let Some(item) = build_search_item(
                    first_url.clone(),
                    title,
                    cleaned,
                    None,
                    None,
                    Some(0.60),
                    SearchProviderKind::Wikipedia,
                ) {
                    out.push(item);
                }
            }
            DdgTopic::Group { topics: nested } => {
                collect_related_topics(nested, limit, out);
            }
        }
    }
}

#[derive(Deserialize)]
struct WikiApiResponse {
    #[serde(default)]
    query: Option<WikiQueryPayload>,
}

#[derive(Deserialize)]
struct WikiQueryPayload {
    #[serde(default)]
    search: Vec<WikiSearchHit>,
}

#[derive(Deserialize)]
struct WikiSearchHit {
    #[serde(default)]
    title: String,
    #[serde(default)]
    snippet: String,
    #[serde(default)]
    timestamp: Option<String>,
}

#[derive(Deserialize)]
struct DdgInstantAnswer {
    #[serde(default, rename = "Heading")]
    heading: String,
    #[serde(default, rename = "AbstractText")]
    abstract_text: String,
    #[serde(default, rename = "AbstractURL")]
    abstract_url: String,
    #[serde(default, rename = "RelatedTopics")]
    related_topics: Vec<DdgTopic>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum DdgTopic {
    Group {
        #[serde(rename = "Topics")]
        topics: Vec<DdgTopic>,
    },
    Entry {
        #[serde(rename = "FirstURL")]
        first_url: String,
        #[serde(rename = "Text")]
        text: String,
    },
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
                        500 => "Internal Server Error",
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
    async fn wikipedia_provider_parses_wiki_api_and_ddg_ia_javascript_content_type() {
        let en_wiki = spawn_mock_server(|req| {
            assert!(req.contains("action=query"));
            assert!(req.contains("list=search"));
            let body = serde_json::json!({
                "query": {
                    "search": [
                        {
                            "title": "Federal funds rate",
                            "snippet": "The <span class=\"searchmatch\">federal</span> funds rate is the interest rate.",
                            "timestamp": "2026-11-01T12:00:00Z"
                        }
                    ]
                }
            })
            .to_string();
            (200, "application/json; charset=utf-8", body)
        })
        .await;

        let vi_wiki = spawn_mock_server(|_req| {
            panic!("English query should not call vi.wikipedia.org");
        })
        .await;

        let ddg_ia = spawn_mock_server(|req| {
            assert!(req.contains("format=json"));
            assert!(req.contains("no_html=1"));
            let body = serde_json::json!({
                "Heading": "Federal Reserve",
                "AbstractText": "The Federal Reserve System is the central banking system of the United States.",
                "AbstractURL": "https://en.wikipedia.org/wiki/Federal_Reserve",
                "RelatedTopics": [
                    {
                        "FirstURL": "https://duckduckgo.com/Monetary_policy",
                        "Text": "Monetary policy - The policy adopted by the monetary authority."
                    },
                    {
                        "Topics": [
                            {
                                "FirstURL": "https://en.wikipedia.org/wiki/Open_market_operation",
                                "Text": "Open market operation - Buying and selling government securities."
                            }
                        ]
                    }
                ]
            })
            .to_string();
            // Reproduce live-probe quirk #9: DDG IA sends application/x-javascript.
            (200, "application/x-javascript", body)
        })
        .await;

        let provider = WikipediaSearchProvider::default_fallback()
            .expect("provider")
            .with_endpoints(en_wiki, vi_wiki, ddg_ia);

        let items = provider
            .search(&SearchQuery::new("federal reserve").with_max_results(5))
            .await
            .expect("wiki + ddg ia search");

        assert!(items.len() >= 3);
        assert!(items.iter().any(|i| {
            i.canonical_url == "https://en.wikipedia.org/wiki/Federal_funds_rate"
                && i.snippet == "The federal funds rate is the interest rate."
        }));
        assert!(items.iter().any(|i| {
            i.canonical_url == "https://en.wikipedia.org/wiki/Federal_Reserve"
                && i.content.as_deref().is_some_and(|c| c.contains("central banking"))
        }));
        assert!(items.iter().any(|i| {
            i.canonical_url == "https://en.wikipedia.org/wiki/Open_market_operation"
        }));
    }

    #[tokio::test]
    async fn wikipedia_provider_routes_vietnamese_queries_to_vi_wiki_and_survives_ddg_error() {
        let en_wiki = spawn_mock_server(|_req| {
            panic!("Vietnamese query should call vi.wikipedia.org");
        })
        .await;

        let vi_wiki = spawn_mock_server(|_req| {
            let body = serde_json::json!({
                "query": {
                    "search": [
                        {
                            "title": "Ngân hàng Nhà nước Việt Nam",
                            "snippet": "Cơ quan ngang bộ của <b>Chính phủ</b>."
                        }
                    ]
                }
            })
            .to_string();
            (200, "application/json", body)
        })
        .await;

        let ddg_err = spawn_mock_server(|_req| {
            (500, "text/plain", "ddg unavailable".to_string())
        })
        .await;

        let provider = WikipediaSearchProvider::default_fallback()
            .expect("provider")
            .with_endpoints(en_wiki, vi_wiki, ddg_err);

        let items = provider
            .search(&SearchQuery::new("Ngân hàng Nhà nước Việt Nam").with_max_results(5))
            .await
            .expect("vi wiki succeeds even if ddg ia errors");

        assert_eq!(items.len(), 1);
        assert!(items[0].canonical_url.starts_with("https://vi.wikipedia.org/wiki/"));
        assert_eq!(items[0].snippet, "Cơ quan ngang bộ của Chính phủ.");
    }
}
