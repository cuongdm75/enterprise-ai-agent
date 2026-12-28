use async_trait::async_trait;
use futures::future::join_all;
use reqwest::header::HeaderMap;
use tracing::{debug, warn};
use url::Url;

use crate::error::{ResearchError, Result};
use crate::search::{
    SearchProvider, apply_query_domain_filters, build_browser_http_client, build_extra_headers,
    build_search_item, execute_text_request, is_vietnamese_query, strip_html_tags,
};
use crate::types::{SearchProviderConfig, SearchProviderKind, SearchQuery, SearchResultItem};
use crate::url_utils::dedupe_search_results;

const DEFAULT_GOOGLE_NEWS_RSS_BASE: &str = "https://news.google.com/rss/search";
const DEFAULT_BING_WEB_RSS_BASE: &str = "https://www.bing.com/search";
const DEFAULT_BING_NEWS_RSS_BASE: &str = "https://www.bing.com/news/search";

/// Keyless multi-feed RSS/Atom search provider combining:
/// 1. Google News RSS (language-aware: `hl=vi&gl=VN&ceid=VN:vi` for Vietnamese queries,
///    else `hl=en-US&gl=US&ceid=US:en`)
/// 2. Bing Web RSS (`?format=rss&q=...`, retried once on HTTP 200 with 0 items)
/// 3. Bing News RSS (`?q=...&format=rss`)
pub struct RssSearchProvider {
    id: String,
    google_news_base: String,
    bing_web_base: String,
    bing_news_base: String,
    extra_headers: HeaderMap,
    client: reqwest::Client,
}

impl RssSearchProvider {
    pub fn new(config: &SearchProviderConfig) -> Result<Self> {
        let extra_headers = build_extra_headers(&config.extra_headers)?;
        let client = build_browser_http_client(config.timeout_secs)?;
        Ok(Self {
            id: config.id.clone(),
            google_news_base: DEFAULT_GOOGLE_NEWS_RSS_BASE.to_string(),
            bing_web_base: DEFAULT_BING_WEB_RSS_BASE.to_string(),
            bing_news_base: DEFAULT_BING_NEWS_RSS_BASE.to_string(),
            extra_headers,
            client,
        })
    }

    pub fn default_fallback() -> Result<Self> {
        Self::new(&SearchProviderConfig::new(
            "rss-search",
            SearchProviderKind::RssSearch,
        ))
    }

    pub fn with_feed_bases(
        mut self,
        google_news_base: impl Into<String>,
        bing_web_base: impl Into<String>,
        bing_news_base: impl Into<String>,
    ) -> Self {
        self.google_news_base = google_news_base.into();
        self.bing_web_base = bing_web_base.into();
        self.bing_news_base = bing_news_base.into();
        self
    }

    pub(crate) fn build_google_news_url(&self, query: &SearchQuery) -> String {
        let encoded = encode_query(&query.query);
        if is_vietnamese_query(query) {
            format!(
                "{}?q={encoded}&hl=vi&gl=VN&ceid=VN:vi",
                self.google_news_base.trim_end_matches('/')
            )
        } else {
            format!(
                "{}?q={encoded}&hl=en-US&gl=US&ceid=US:en",
                self.google_news_base.trim_end_matches('/')
            )
        }
    }

    pub(crate) fn build_bing_web_url(&self, query: &SearchQuery) -> String {
        let encoded = encode_query(&query.query);
        format!(
            "{}?format=rss&q={encoded}",
            self.bing_web_base.trim_end_matches('/')
        )
    }

    pub(crate) fn build_bing_news_url(&self, query: &SearchQuery) -> String {
        let encoded = encode_query(&query.query);
        format!(
            "{}?q={encoded}&format=rss",
            self.bing_news_base.trim_end_matches('/')
        )
    }

    async fn fetch_feed(
        &self,
        feed_name: &str,
        url: &str,
        retry_once_if_empty: bool,
        max_items: usize,
    ) -> Result<Vec<SearchResultItem>> {
        let attempts = if retry_once_if_empty { 2 } else { 1 };
        let mut last_items = Vec::new();

        for attempt in 0..attempts {
            let request = self
                .client
                .get(url)
                .headers(self.extra_headers.clone())
                .header(
                    "Accept",
                    "application/rss+xml, application/atom+xml, application/xml, text/xml;q=0.9, */*;q=0.8",
                );

            let xml = execute_text_request(&format!("{}:{feed_name}", self.id), request).await?;
            let items = parse_rss_or_atom_feed(&xml, max_items);
            if !items.is_empty() {
                return Ok(items);
            }
            last_items = items;
            if attempt + 1 < attempts {
                debug!(
                    provider = %self.id,
                    feed = feed_name,
                    "RSS feed returned HTTP 200 with 0 items; retrying once"
                );
            }
        }

        Ok(last_items)
    }
}

#[async_trait]
impl SearchProvider for RssSearchProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> SearchProviderKind {
        SearchProviderKind::RssSearch
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchResultItem>> {
        let max_results = query.max_results.clamp(1, 25) as usize;
        let per_feed_cap = max_results.max(10);

        let gnews_url = self.build_google_news_url(query);
        let bing_web_url = self.build_bing_web_url(query);
        let bing_news_url = self.build_bing_news_url(query);

        let feeds = [
            ("google_news_rss", gnews_url, false),
            ("bing_web_rss", bing_web_url, true),
            ("bing_news_rss", bing_news_url, false),
        ];

        let futures = feeds.iter().map(|(name, url, retry_empty)| async move {
            (
                *name,
                self.fetch_feed(name, url, *retry_empty, per_feed_cap).await,
            )
        });
        let outcomes = join_all(futures).await;

        let mut gnews_direct = Vec::new();
        let mut bing_news_direct = Vec::new();
        let mut bing_web_direct = Vec::new();
        let mut opaque_redirects = Vec::new();
        let mut errors = Vec::new();
        let mut any_ok = false;

        for (feed_name, result) in outcomes {
            match result {
                Ok(items) => {
                    any_ok = true;
                    for item in items {
                        if is_opaque_redirect_url(&item.canonical_url) {
                            opaque_redirects.push(item);
                        } else {
                            match feed_name {
                                "bing_news_rss" => bing_news_direct.push(item),
                                "bing_web_rss" => bing_web_direct.push(item),
                                _ => gnews_direct.push(item),
                            }
                        }
                    }
                }
                Err(err) => {
                    let msg = format!("{feed_name}: {err}");
                    warn!(provider = %self.id, "{msg}");
                    errors.push(msg);
                }
            }
        }

        // Prioritize direct readable article URLs via round-robin interleaving across
        // Bing News RSS, Bing Web RSS, and any direct Google News items before falling
        // back to opaque Google News redirect tokens (`news.google.com/rss/articles/...`).
        let mut combined =
            interleave_feed_buckets(vec![gnews_direct, bing_news_direct, bing_web_direct]);
        combined.extend(opaque_redirects);

        if combined.is_empty() {
            if !any_ok || !errors.is_empty() {
                return Err(ResearchError::ProviderFailed {
                    provider: self.id.clone(),
                    message: format!("all RSS feeds failed or empty: {}", errors.join("; ")),
                });
            }
            return Ok(Vec::new());
        }

        let deduped = dedupe_search_results(combined);
        let mut filtered = apply_query_domain_filters(deduped, query);
        filtered.truncate(max_results);
        Ok(filtered)
    }
}

/// Returns `true` when `raw_url` is an opaque redirect wrapper such as a Google News RSS
/// article token (`https://news.google.com/rss/articles/CBMi...`) rather than a direct
/// readable publisher URL.
pub(crate) fn is_opaque_redirect_url(raw_url: &str) -> bool {
    let Ok(parsed) = Url::parse(raw_url.trim()) else {
        return false;
    };
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    let path = parsed.path().to_ascii_lowercase();
    (host == "news.google.com" || host.ends_with(".news.google.com"))
        && (path.starts_with("/rss/articles/") || path.starts_with("/articles/"))
}

fn interleave_feed_buckets(buckets: Vec<Vec<SearchResultItem>>) -> Vec<SearchResultItem> {
    let total: usize = buckets.iter().map(Vec::len).sum();
    let mut iters: Vec<_> = buckets.into_iter().map(Vec::into_iter).collect();
    let mut out = Vec::with_capacity(total);
    loop {
        let mut pushed = false;
        for iter in &mut iters {
            if let Some(item) = iter.next() {
                out.push(item);
                pushed = true;
            }
        }
        if !pushed {
            break;
        }
    }
    out
}

fn encode_query(raw: &str) -> String {
    url::form_urlencoded::byte_serialize(raw.trim().as_bytes()).collect()
}

/// Parses RSS 2.0 (`<item>`) or Atom (`<entry>`) XML feeds into normalized `SearchResultItem`s.
pub fn parse_rss_or_atom_feed(xml: &str, max_items: usize) -> Vec<SearchResultItem> {
    let mut items = Vec::new();
    let lower = xml.to_ascii_lowercase();

    // Parse RSS 2.0 `<item>...</item>` blocks.
    for block in extract_tag_blocks(xml, &lower, "item") {
        if items.len() >= max_items {
            break;
        }
        let title = strip_html_tags(&extract_first_tag_text(block, "title").unwrap_or_default());
        let raw_link = extract_first_tag_text(block, "link")
            .or_else(|| extract_first_tag_text(block, "guid"))
            .unwrap_or_default();
        let link = unwrap_feed_link(&decode_xml_entities(raw_link.trim()));
        if link.is_empty() {
            continue;
        }

        let raw_desc = extract_first_tag_text(block, "description")
            .or_else(|| extract_first_tag_text(block, "content:encoded"))
            .unwrap_or_default();
        let snippet = strip_html_tags(&decode_xml_entities(&raw_desc));
        let published_at = extract_first_tag_text(block, "pubdate")
            .or_else(|| extract_first_tag_text(block, "dc:date"))
            .map(|s| decode_xml_entities(s.trim()));

        let item_score = if is_opaque_redirect_url(&link) {
            Some(0.45)
        } else {
            Some(0.65)
        };
        if let Some(item) = build_search_item(
            link,
            title,
            snippet,
            None,
            published_at,
            item_score,
            SearchProviderKind::RssSearch,
        ) {
            items.push(item);
        }
    }

    if !items.is_empty() {
        return items;
    }

    // Fallback: Atom `<entry>...</entry>` blocks.
    for block in extract_tag_blocks(xml, &lower, "entry") {
        if items.len() >= max_items {
            break;
        }
        let title = strip_html_tags(&extract_first_tag_text(block, "title").unwrap_or_default());
        let raw_link = extract_atom_link_href(block)
            .or_else(|| extract_first_tag_text(block, "id"))
            .unwrap_or_default();
        let link = unwrap_feed_link(&decode_xml_entities(raw_link.trim()));
        if link.is_empty() {
            continue;
        }

        let raw_desc = extract_first_tag_text(block, "summary")
            .or_else(|| extract_first_tag_text(block, "content"))
            .unwrap_or_default();
        let snippet = strip_html_tags(&decode_xml_entities(&raw_desc));
        let published_at = extract_first_tag_text(block, "published")
            .or_else(|| extract_first_tag_text(block, "updated"))
            .map(|s| decode_xml_entities(s.trim()));

        let item_score = if is_opaque_redirect_url(&link) {
            Some(0.45)
        } else {
            Some(0.65)
        };
        if let Some(item) = build_search_item(
            link,
            title,
            snippet,
            None,
            published_at,
            item_score,
            SearchProviderKind::RssSearch,
        ) {
            items.push(item);
        }
    }

    items
}

fn unwrap_feed_link(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(parsed) = Url::parse(trimmed) {
        if parsed
            .host_str()
            .is_some_and(|h| h == "www.bing.com" || h.ends_with(".bing.com"))
            && parsed.path().contains("apiclick.aspx")
        {
            if let Some((_, target)) = parsed.query_pairs().find(|(k, _)| k == "url") {
                let target = target.into_owned();
                if target.starts_with("http://") || target.starts_with("https://") {
                    return target;
                }
            }
        }
    }
    trimmed.to_string()
}

fn extract_tag_blocks<'a>(xml: &'a str, lower_xml: &str, tag_name: &str) -> Vec<&'a str> {
    let mut blocks = Vec::new();
    let open_prefix = format!("<{tag_name}");
    let close_tag = format!("</{tag_name}>");
    let mut cursor = 0;

    while cursor < lower_xml.len() {
        let Some(rel_start) = lower_xml[cursor..].find(&open_prefix) else {
            break;
        };
        let start = cursor + rel_start;
        let after_name = start + open_prefix.len();
        if let Some(next_ch) = lower_xml.as_bytes().get(after_name) {
            if !matches!(*next_ch, b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/') {
                cursor = after_name;
                continue;
            }
        }
        let Some(rel_open_end) = lower_xml[after_name..].find('>') else {
            break;
        };
        let content_start = after_name + rel_open_end + 1;
        // Skip self-closing tags like `<item/>`.
        if lower_xml[after_name..content_start - 1].trim_end().ends_with('/') {
            cursor = content_start;
            continue;
        }
        let Some(rel_close) = lower_xml[content_start..].find(&close_tag) else {
            break;
        };
        let content_end = content_start + rel_close;
        blocks.push(&xml[content_start..content_end]);
        cursor = content_end + close_tag.len();
    }

    blocks
}

fn extract_first_tag_text(block: &str, tag_name: &str) -> Option<String> {
    let lower = block.to_ascii_lowercase();
    let target = tag_name.to_ascii_lowercase();
    let found = extract_tag_blocks(block, &lower, &target);
    let raw = found.first()?;
    Some(strip_cdata(raw))
}

fn extract_atom_link_href(block: &str) -> Option<String> {
    let lower = block.to_ascii_lowercase();
    let mut cursor = 0;
    let mut fallback_href = None;

    while cursor < lower.len() {
        let Some(rel_start) = lower[cursor..].find("<link") else {
            break;
        };
        let start = cursor + rel_start;
        let after_name = start + 5;
        if let Some(next_ch) = lower.as_bytes().get(after_name) {
            if !matches!(*next_ch, b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/') {
                cursor = after_name;
                continue;
            }
        }
        let Some(rel_end) = lower[after_name..].find('>') else {
            break;
        };
        let attrs = &block[after_name..after_name + rel_end];
        if let Some(href) = extract_xml_attr(attrs, "href") {
            let rel = extract_xml_attr(attrs, "rel").unwrap_or_default();
            if rel.is_empty() || rel.eq_ignore_ascii_case("alternate") {
                return Some(href);
            }
            if fallback_href.is_none() {
                fallback_href = Some(href);
            }
        }
        cursor = after_name + rel_end + 1;
    }

    fallback_href
}

fn extract_xml_attr(attrs: &str, attr_name: &str) -> Option<String> {
    let lower = attrs.to_ascii_lowercase();
    let needle = format!("{attr_name}=");
    let pos = lower.find(&needle)?;
    let rest = attrs[pos + needle.len()..].trim_start();
    let quote = rest.chars().next()?;
    if quote == '"' || quote == '\'' {
        let inner = &rest[1..];
        let end = inner.find(quote)?;
        return Some(inner[..end].to_string());
    }
    None
}

fn strip_cdata(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed
        .strip_prefix("<![CDATA[")
        .and_then(|s| s.strip_suffix("]]>"))
    {
        inner.to_string()
    } else {
        trimmed.to_string()
    }
}

fn decode_xml_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        if let Some(semi) = after_amp.find(';') {
            let entity = &after_amp[..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                s if s.starts_with("#x") || s.starts_with("#X") => {
                    u32::from_str_radix(&s[2..], 16).ok().and_then(char::from_u32)
                }
                s if s.starts_with('#') => s[1..].parse::<u32>().ok().and_then(char::from_u32),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after_amp[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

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

    #[test]
    fn google_news_url_is_language_aware() {
        let provider = RssSearchProvider::default_fallback().expect("rss");
        let vn_url = provider.build_google_news_url(&SearchQuery::new("giá vàng SJC hôm nay"));
        assert!(vn_url.contains("hl=vi&gl=VN&ceid=VN:vi"));

        let en_url = provider.build_google_news_url(&SearchQuery::new("federal reserve rate"));
        assert!(en_url.contains("hl=en-US&gl=US&ceid=US:en"));

        let forced_vi = provider.build_google_news_url(
            &SearchQuery::new("SJC gold price").with_language("vi-VN"),
        );
        assert!(forced_vi.contains("hl=vi&gl=VN&ceid=VN:vi"));
    }

    #[test]
    fn rss_and_atom_parser_strips_html_and_unwraps_bing_apiclick() {
        let rss_xml = r#"<?xml version="1.0" encoding="utf-8"?>
        <rss version="2.0"><channel>
          <title>Google News</title>
          <item>
            <title><![CDATA[Fed Holds Interest Rates Steady]]></title>
            <link>https://news.google.com/rss/articles/abc123?utm_source=gnews</link>
            <pubDate>Mon, 28 Dec 2026 01:00:00 GMT</pubDate>
            <description>&lt;a href="https://example.com"&gt;Reuters&lt;/a&gt; &amp;mdash; Policy rate unchanged at 4.25%.</description>
          </item>
          <item>
            <title>Bing News Item</title>
            <link>https://www.bing.com/news/apiclick.aspx?ref=FexRss&amp;url=https%3A%2F%2Freuters.com%2Fmarkets%2Ffed</link>
            <description><![CDATA[<p>Central bank signal &amp; outlook.</p>]]></description>
          </item>
        </channel></rss>"#;

        let items = parse_rss_or_atom_feed(rss_xml, 10);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Fed Holds Interest Rates Steady");
        assert_eq!(
            items[0].canonical_url,
            "https://news.google.com/rss/articles/abc123"
        );
        assert!(!items[0].snippet.contains('<'));
        assert!(items[0].snippet.contains("Policy rate unchanged"));
        assert_eq!(items[1].canonical_url, "https://reuters.com/markets/fed");
        assert_eq!(items[1].snippet, "Central bank signal & outlook.");

        let atom_xml = r#"<?xml version="1.0" encoding="utf-8"?>
        <feed xmlns="http://www.w3.org/2005/Atom">
          <entry>
            <title>Atom Entry</title>
            <link rel="alternate" href="https://example.org/atom-article"/>
            <updated>2026-12-28T00:00:00Z</updated>
            <summary type="html">&lt;b&gt;Summary&lt;/b&gt; text here.</summary>
          </entry>
        </feed>"#;
        let atom_items = parse_rss_or_atom_feed(atom_xml, 5);
        assert_eq!(atom_items.len(), 1);
        assert_eq!(atom_items[0].title, "Atom Entry");
        assert_eq!(atom_items[0].canonical_url, "https://example.org/atom-article");
        assert_eq!(atom_items[0].snippet, "Summary text here.");
        assert_eq!(
            atom_items[0].published_at.as_deref(),
            Some("2026-12-28T00:00:00Z")
        );
    }

    #[tokio::test]
    async fn rss_provider_retries_bing_web_once_on_empty_200_and_combines_feeds() {
        let bing_calls = Arc::new(AtomicUsize::new(0));
        let bing_calls_clone = Arc::clone(&bing_calls);

        let gnews_base = spawn_mock_server(|req| {
            assert!(req.contains("hl=vi&gl=VN&ceid=VN:vi"));
            let xml = r#"<rss version="2.0"><channel><item>
                <title>Gia vang SJC</title>
                <link>https://vnexpress.net/gia-vang-sjc-123</link>
                <description><![CDATA[Cap nhat &lt;b&gt;moi nhat&lt;/b&gt;.]]></description>
            </item></channel></rss>"#;
            (200, "application/xml; charset=utf-8", xml.to_string())
        })
        .await;

        let bing_web_base = spawn_mock_server(move |_req| {
            let n = bing_calls_clone.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                // Reproduce live-probe quirk #9: 1st call returns HTTP 200 with 0 items.
                (
                    200,
                    "text/xml; charset=utf-8",
                    r#"<rss version="2.0"><channel><title>Bing</title></channel></rss>"#
                        .to_string(),
                )
            } else {
                (
                    200,
                    "text/xml; charset=utf-8",
                    r#"<rss version="2.0"><channel><item>
                        <title>Bing Retried Result</title>
                        <link>https://cafef.vn/gia-vang-hom-nay</link>
                        <description>Retried successfully.</description>
                    </item></channel></rss>"#
                        .to_string(),
                )
            }
        })
        .await;

        let bing_news_base = spawn_mock_server(|_req| {
            (500, "text/plain", "temporary error".to_string())
        })
        .await;

        let provider = RssSearchProvider::default_fallback()
            .expect("rss")
            .with_feed_bases(gnews_base, bing_web_base, bing_news_base);

        let items = provider
            .search(&SearchQuery::new("giá vàng SJC").with_max_results(5))
            .await
            .expect("rss succeeds with partial feed failure");

        assert_eq!(bing_calls.load(Ordering::SeqCst), 2);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].domain, "vnexpress.net");
        assert_eq!(items[0].snippet, "Cap nhat moi nhat.");
        assert_eq!(items[1].domain, "cafef.vn");
        assert!(items.iter().all(|i| i.provider == SearchProviderKind::RssSearch));
    }

    #[tokio::test]
    async fn rss_interleaves_direct_bing_urls_ahead_of_google_news_opaque_redirects() {
        let gnews_base = spawn_mock_server(|_req| {
            let mut items = String::new();
            for i in 0..8 {
                items.push_str(&format!(
                    "<item><title>GNews Opaque {i}</title><link>https://news.google.com/rss/articles/CBMiOpaqueToken{i}</link><description>Headline only {i}</description></item>"
                ));
            }
            let xml = format!("<rss version=\"2.0\"><channel>{items}</channel></rss>");
            (200, "application/xml; charset=utf-8", xml)
        })
        .await;

        let bing_web_base = spawn_mock_server(|_req| {
            let xml = r#"<rss version="2.0"><channel>
                <item><title>Bing Web 0</title><link>https://reuters.com/markets/a</link><description>Direct web 0</description></item>
                <item><title>Bing Web 1</title><link>https://bloomberg.com/news/b</link><description>Direct web 1</description></item>
                <item><title>Bing Web 2</title><link>https://ft.com/content/c</link><description>Direct web 2</description></item>
            </channel></rss>"#;
            (200, "text/xml; charset=utf-8", xml.to_string())
        })
        .await;

        let bing_news_base = spawn_mock_server(|_req| {
            let xml = r#"<rss version="2.0"><channel>
                <item><title>Bing News 0</title><link>https://www.bing.com/news/apiclick.aspx?ref=FexRss&amp;url=https%3A%2F%2Fe.vnexpress.net%2Fnews-0.html</link><description>Direct news 0</description></item>
                <item><title>Bing News 1</title><link>https://www.bing.com/news/apiclick.aspx?ref=FexRss&amp;url=https%3A%2F%2Fnews.laodong.vn%2Fnews-1.ldo</link><description>Direct news 1</description></item>
                <item><title>Bing News 2</title><link>https://www.bing.com/news/apiclick.aspx?ref=FexRss&amp;url=https%3A%2F%2Fcafef.vn%2Fnews-2.chn</link><description>Direct news 2</description></item>
            </channel></rss>"#;
            (200, "text/xml; charset=utf-8", xml.to_string())
        })
        .await;

        let provider = RssSearchProvider::default_fallback()
            .expect("rss")
            .with_feed_bases(gnews_base, bing_web_base, bing_news_base);

        let items = provider
            .search(&SearchQuery::new("gold market update").with_max_results(8))
            .await
            .expect("rss search");

        assert_eq!(items.len(), 8);
        // First 6 must be interleaved direct Bing News + Bing Web URLs.
        assert_eq!(items[0].domain, "e.vnexpress.net");
        assert_eq!(items[1].domain, "reuters.com");
        assert_eq!(items[2].domain, "news.laodong.vn");
        assert_eq!(items[3].domain, "bloomberg.com");
        assert_eq!(items[4].domain, "cafef.vn");
        assert_eq!(items[5].domain, "ft.com");
        assert!(items[..6].iter().all(|i| !is_opaque_redirect_url(&i.canonical_url)));
        assert!(items[..6].iter().all(|i| i.score == Some(0.65)));

        // Remaining 2 slots may be filled by opaque Google News redirect URLs at lower score.
        assert!(items[6..].iter().all(|i| is_opaque_redirect_url(&i.canonical_url)));
        assert!(items[6..].iter().all(|i| i.score == Some(0.45)));
    }
}
