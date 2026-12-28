use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::{ResearchError, Result};
use crate::types::SearchResultItem;

const TRACKING_PARAMS: &[&str] = &[
    "fbclid",
    "gclid",
    "mc_cid",
    "mc_eid",
    "ref",
    "ref_src",
    "igshid",
    "yclid",
];

/// Unwraps common LLM / Markdown / prose wrappers around URLs so callers receive a
/// clean URL candidate before parsing:
/// - Markdown links: `[label](https://example.com/a)` or `[https://...](https://...)`
///   (including optional Markdown title `"..."` and balanced parens in Wikipedia URLs)
/// - Angle-bracket autolinks: `<https://example.com/a>`
/// - Surrounding whitespace or matching quotes/backticks
/// - Trailing prose punctuation (`.,;:!?'`) and unmatched closing delimiters (`)`, `]`, `>`)
pub fn unwrap_url_input(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    if s.is_empty() {
        return s;
    }

    for _ in 0..4 {
        let prev = s.clone();
        s = s.trim().to_string();

        // Strip matching outer quotes or backticks.
        if s.len() >= 2 {
            let bytes = s.as_bytes();
            let first = bytes[0];
            let last = bytes[s.len() - 1];
            if (first == b'"' && last == b'"')
                || (first == b'\'' && last == b'\'')
                || (first == b'`' && last == b'`')
            {
                s = s[1..s.len() - 1].trim().to_string();
                continue;
            }
        }

        // Unwrap Markdown link `[label](target)` (with optional trailing prose punctuation).
        if let Some(extracted) = extract_markdown_link_url(&s) {
            s = extracted;
            continue;
        }

        // Unwrap `<https://...>` autolinks.
        if let Some(inner) = s.strip_prefix('<').and_then(|rest| rest.strip_suffix('>')) {
            let inner = inner.trim();
            if !inner.is_empty() {
                s = inner.to_string();
                continue;
            }
        }

        // Strip trailing prose punctuation and unmatched closing brackets/parens.
        let trimmed_trailing = strip_trailing_prose_punctuation(&s);
        if trimmed_trailing.len() != s.len() {
            s = trimmed_trailing.to_string();
            continue;
        }

        if s == prev {
            break;
        }
    }

    s.trim().to_string()
}

fn extract_markdown_link_url(s: &str) -> Option<String> {
    if !s.starts_with('[') {
        return None;
    }
    let sep = s.find("](")?;
    let rest = &s[sep + 2..];

    // Match balanced parentheses so URLs like `https://en.wikipedia.org/wiki/Foo_(bar)` survive.
    let mut depth: usize = 0;
    let mut end_idx: Option<usize> = None;
    for (idx, ch) in rest.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                if depth == 0 {
                    end_idx = Some(idx);
                    break;
                }
                depth -= 1;
            }
            _ => {}
        }
    }

    let close_idx = end_idx?;
    let trailing = rest[close_idx + 1..].trim();
    // Only unwrap if nothing substantive follows the Markdown link (allow prose punctuation).
    if !trailing
        .chars()
        .all(|c| matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | '"' | '\'' | ')'))
    {
        return None;
    }

    let mut target = rest[..close_idx].trim();
    // Handle Markdown link `<url>` inside parens.
    if let Some(inner) = target
        .strip_prefix('<')
        .and_then(|r| r.split_once('>').map(|(u, _)| u.trim()))
    {
        target = inner;
    } else if let Some((first_token, _rest)) = target.split_once(char::is_whitespace) {
        // Handle optional Markdown title: `[text](https://example.com "Title")`.
        target = first_token.trim();
    }

    if target.starts_with("http://") || target.starts_with("https://") {
        Some(target.to_string())
    } else {
        None
    }
}

fn strip_trailing_prose_punctuation(s: &str) -> &str {
    let mut cur = s.trim_end();
    loop {
        let Some(last) = cur.chars().next_back() else {
            break;
        };
        let should_strip = match last {
            '.' | ',' | ';' | ':' | '!' | '?' => true,
            ')' => count_char(cur, ')') > count_char(cur, '('),
            ']' => count_char(cur, ']') > count_char(cur, '['),
            '>' => count_char(cur, '>') > count_char(cur, '<'),
            _ => false,
        };
        if should_strip {
            cur = cur[..cur.len() - last.len_utf8()].trim_end();
        } else {
            break;
        }
    }
    cur
}

fn count_char(s: &str, needle: char) -> usize {
    s.chars().filter(|&c| c == needle).count()
}

/// Canonicalizes a URL by unwrapping Markdown/prose wrappers, normalizing scheme/host,
/// stripping default ports and fragments, removing common tracking query parameters,
/// sorting remaining query parameters deterministically, and removing trailing slashes
/// on non-root paths.
pub fn canonicalize_url(raw: &str) -> Result<String> {
    let unwrapped = unwrap_url_input(raw);
    let trimmed = unwrapped.trim();
    if trimmed.is_empty() {
        return Err(ResearchError::InvalidUrl("empty URL".to_string()));
    }

    let mut parsed =
        Url::parse(trimmed).map_err(|err| ResearchError::InvalidUrl(format!("{trimmed}: {err}")))?;

    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(ResearchError::InvalidUrl(format!(
            "unsupported URL scheme '{scheme}' in {trimmed}"
        )));
    }
    if parsed.host_str().is_none() {
        return Err(ResearchError::InvalidUrl(format!(
            "missing host in {trimmed}"
        )));
    }

    // Strip default port if explicitly present (url::Url usually clears it, but be explicit).
    if let Some(port) = parsed.port() {
        let is_default = (scheme == "http" && port == 80) || (scheme == "https" && port == 443);
        if is_default {
            let _ = parsed.set_port(None);
        }
    }

    // Strip fragment.
    parsed.set_fragment(None);

    // Filter out tracking query parameters and sort deterministically.
    let mut kept_params: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(key, _)| !is_tracking_param(key))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();

    if kept_params.is_empty() {
        parsed.set_query(None);
    } else {
        kept_params.sort();
        parsed
            .query_pairs_mut()
            .clear()
            .extend_pairs(kept_params.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    }

    // Normalize trailing slash on non-root paths.
    let path = parsed.path().to_string();
    if path.len() > 1 && path.ends_with('/') {
        let normalized = path.trim_end_matches('/');
        if normalized.is_empty() {
            parsed.set_path("/");
        } else {
            parsed.set_path(normalized);
        }
    }

    Ok(parsed.to_string())
}

fn is_tracking_param(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.starts_with("utm_") || TRACKING_PARAMS.contains(&lower.as_str())
}

/// Extracts a lowercase domain (host) from a parsed `Url`.
pub fn extract_domain(url: &Url) -> String {
    url.host_str().unwrap_or_default().to_ascii_lowercase()
}

/// Extracts a lowercase domain from a raw URL string, returning empty string if invalid.
pub fn extract_domain_str(raw: &str) -> String {
    let unwrapped = unwrap_url_input(raw);
    Url::parse(unwrapped.trim())
        .map(|u| extract_domain(&u))
        .unwrap_or_default()
}

/// Configurable domain filter supporting exact and subdomain suffix matching.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainFilter {
    blocked_domains: Vec<String>,
}

impl DomainFilter {
    pub fn new<I, S>(domains: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut filter = Self::default();
        for domain in domains {
            filter.add_blocked_domain(domain);
        }
        filter
    }

    /// Creates a filter pre-populated with common low-signal / content-aggregator domains.
    pub fn with_default_junk_domains() -> Self {
        Self::new(["pinterest.com", "quora.com"])
    }

    pub fn add_blocked_domain(&mut self, domain: impl AsRef<str>) {
        let normalized = normalize_domain_pattern(domain.as_ref());
        if !normalized.is_empty() && !self.blocked_domains.contains(&normalized) {
            self.blocked_domains.push(normalized);
        }
    }

    pub fn blocked_domains(&self) -> &[String] {
        &self.blocked_domains
    }

    pub fn is_blocked(&self, domain: &str) -> bool {
        let candidate = domain.trim().trim_end_matches('.').to_ascii_lowercase();
        if candidate.is_empty() {
            return false;
        }
        self.blocked_domains.iter().any(|blocked| {
            candidate == *blocked
                || (candidate.len() > blocked.len()
                    && candidate.ends_with(blocked.as_str())
                    && candidate.as_bytes()[candidate.len() - blocked.len() - 1] == b'.')
        })
    }

    pub fn is_url_blocked(&self, raw_url: &str) -> bool {
        let domain = extract_domain_str(raw_url);
        !domain.is_empty() && self.is_blocked(&domain)
    }

    pub fn filter_results(&self, items: Vec<SearchResultItem>) -> Vec<SearchResultItem> {
        if self.blocked_domains.is_empty() {
            return items;
        }
        items
            .into_iter()
            .filter(|item| !self.is_blocked(&item.domain) && !self.is_url_blocked(&item.url))
            .collect()
    }
}

fn normalize_domain_pattern(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// Deduplicates search results by canonical URL while preserving first-seen order
/// and merging missing optional metadata (`content`, `published_at`, higher `score`).
pub fn dedupe_search_results(items: Vec<SearchResultItem>) -> Vec<SearchResultItem> {
    let mut deduped: Vec<SearchResultItem> = Vec::with_capacity(items.len());
    let mut index_by_key: HashMap<String, usize> = HashMap::with_capacity(items.len());

    for mut item in items {
        let key = if !item.canonical_url.is_empty() {
            canonicalize_url(&item.canonical_url).unwrap_or_else(|_| item.canonical_url.clone())
        } else {
            canonicalize_url(&item.url).unwrap_or_else(|_| item.url.clone())
        };
        item.canonical_url = key.clone();

        if item.domain.is_empty() {
            item.domain = extract_domain_str(&key);
        }

        if let Some(&existing_idx) = index_by_key.get(&key) {
            let existing = &mut deduped[existing_idx];
            if existing.content.is_none() && item.content.is_some() {
                existing.content = item.content;
            }
            if existing.published_at.is_none() && item.published_at.is_some() {
                existing.published_at = item.published_at;
            }
            if existing.snippet.is_empty() && !item.snippet.is_empty() {
                existing.snippet = item.snippet;
            }
            match (existing.score, item.score) {
                (None, Some(s)) => existing.score = Some(s),
                (Some(cur), Some(cand)) if cand > cur => existing.score = Some(cand),
                _ => {}
            }
        } else {
            index_by_key.insert(key, deduped.len());
            deduped.push(item);
        }
    }

    deduped
}

/// Returns a deterministic domain quality/authority hint in `[0.0, 1.0]`
/// (baseline `0.50`) for candidate ranking and source prioritization.
pub fn domain_quality_score(domain: &str) -> f64 {
    let d = domain
        .trim()
        .trim_start_matches("www.")
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if d.is_empty() {
        return 0.0;
    }

    let matches_suffix = |suffix: &str| {
        d == suffix
            || (d.len() > suffix.len()
                && d.ends_with(suffix)
                && d.as_bytes()[d.len() - suffix.len() - 1] == b'.')
    };

    // High-authority primary/official institutional and technical reference domains.
    if d.ends_with(".gov")
        || d.ends_with(".gov.vn")
        || d.ends_with(".mil")
        || d.ends_with(".int")
        || d.ends_with(".edu")
        || d.ends_with(".edu.vn")
        || d.ends_with(".ac.uk")
    {
        return 0.92;
    }

    const HIGH_AUTHORITY: &[&str] = &[
        "reuters.com",
        "apnews.com",
        "bloomberg.com",
        "ft.com",
        "wsj.com",
        "economist.com",
        "worldbank.org",
        "imf.org",
        "oecd.org",
        "bis.org",
        "who.int",
        "ietf.org",
        "w3.org",
        "rust-lang.org",
        "docs.rs",
        "developer.mozilla.org",
        "learn.microsoft.com",
        "cloud.google.com",
        "docs.aws.amazon.com",
        "wikipedia.org",
        "tradingeconomics.com",
        "vnexpress.net",
        "vietnamnews.vn",
        "baochinhphu.vn",
        "cafef.vn",
        "vietstock.vn",
    ];
    if HIGH_AUTHORITY.iter().any(|s| matches_suffix(s)) {
        return 0.85;
    }

    const GOOD_REFERENCE: &[&str] = &[
        "github.com",
        "arxiv.org",
        "nature.com",
        "sciencedirect.com",
        "stackoverflow.com",
        "cnbc.com",
        "bbc.com",
        "bbc.co.uk",
        "theguardian.com",
        "tuoitre.vn",
        "thanhnien.vn",
        "vneconomy.vn",
        "ndh.vn",
    ];
    if GOOD_REFERENCE.iter().any(|s| matches_suffix(s)) {
        return 0.72;
    }

    // Low-signal aggregators / social feeds.
    const LOW_SIGNAL: &[&str] = &[
        "pinterest.com",
        "quora.com",
        "tiktok.com",
        "instagram.com",
        "facebook.com",
        "x.com",
        "twitter.com",
    ];
    if LOW_SIGNAL.iter().any(|s| matches_suffix(s)) || d.starts_with("pinterest.") {
        return 0.18;
    }

    if matches_suffix("reddit.com") || matches_suffix("medium.com") {
        return 0.38;
    }

    0.50
}

/// Computes a composite ranking score combining provider score, domain authority,
/// snippet/content richness, and HTTPS preference.
pub fn score_search_result(item: &SearchResultItem) -> f64 {
    let provider_score = item.score.unwrap_or(0.50).clamp(0.0, 1.0);
    let fallback_domain;
    let domain = if !item.domain.is_empty() {
        item.domain.as_str()
    } else {
        fallback_domain = extract_domain_str(&item.url);
        fallback_domain.as_str()
    };
    let authority = domain_quality_score(domain);
    let content_bonus = if item
        .content
        .as_deref()
        .is_some_and(|c| c.trim().len() >= 120)
    {
        0.10
    } else if item.snippet.trim().len() >= 80 {
        0.04
    } else {
        0.0
    };
    let https_bonus = if item.canonical_url.starts_with("https://")
        || item.url.starts_with("https://")
    {
        0.03
    } else {
        0.0
    };
    let recency_bonus = if item.published_at.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        0.02
    } else {
        0.0
    };

    (provider_score * 0.45) + (authority * 0.40) + content_bonus + https_bonus + recency_bonus
}

/// Deduplicates, scores, and diversifies search results so no single domain dominates
/// the candidate pool. When `max_per_domain == 0`, per-domain capping is disabled.
/// When `limit == 0`, all deduplicated candidates are returned.
pub fn rank_and_diversify_results(
    items: Vec<SearchResultItem>,
    max_per_domain: usize,
    limit: usize,
) -> Vec<SearchResultItem> {
    let deduped = dedupe_search_results(items);
    if deduped.is_empty() {
        return deduped;
    }

    let mut scored: Vec<(f64, usize, SearchResultItem)> = deduped
        .into_iter()
        .enumerate()
        .map(|(idx, item)| {
            let s = score_search_result(&item);
            (s, idx, item)
        })
        .collect();

    // Sort highest score first; preserve original order on ties.
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let target_len = if limit == 0 {
        scored.len()
    } else {
        limit.min(scored.len())
    };

    if max_per_domain == 0 {
        return scored
            .into_iter()
            .take(target_len)
            .map(|(_, _, item)| item)
            .collect();
    }

    let mut selected: Vec<SearchResultItem> = Vec::with_capacity(target_len);
    let mut deferred: Vec<SearchResultItem> = Vec::new();
    let mut counts: HashMap<String, usize> = HashMap::new();

    for (_, _, item) in scored {
        let domain_key = item
            .domain
            .trim()
            .trim_start_matches("www.")
            .to_ascii_lowercase();
        let count = counts.entry(domain_key).or_insert(0);
        if *count < max_per_domain && selected.len() < target_len {
            *count += 1;
            selected.push(item);
        } else {
            deferred.push(item);
        }
    }

    // Backfill remaining slots with highest-scoring deferred items if diversity cap left room.
    for item in deferred {
        if selected.len() >= target_len {
            break;
        }
        selected.push(item);
    }

    selected
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::SearchProviderKind;

    #[test]
    fn canonicalize_strips_tracking_ports_fragments_and_sorts_params() {
        let raw = "HTTPS://Example.COM:443/docs/page/?utm_source=x&b=2&fbclid=123&a=1&utm_medium=cpc&ref=home#section";
        let got = canonicalize_url(raw).expect("valid url");
        assert_eq!(got, "https://example.com/docs/page?a=1&b=2");
    }

    #[test]
    fn canonicalize_preserves_root_slash_and_strips_http_default_port() {
        let root = canonicalize_url("http://example.com:80/").expect("valid root");
        assert_eq!(root, "http://example.com/");

        let non_root =
            canonicalize_url("https://example.com/a/b///?gclid=abc&yclid=xyz").expect("valid");
        assert_eq!(non_root, "https://example.com/a/b");
    }

    #[test]
    fn canonicalize_rejects_non_http_schemes() {
        assert!(canonicalize_url("file:///etc/passwd").is_err());
        assert!(canonicalize_url("javascript:alert(1)").is_err());
        assert!(canonicalize_url("").is_err());
    }

    #[test]
    fn domain_filter_matches_exact_and_subdomains_without_false_positives() {
        let filter = DomainFilter::new(["spam.com", ".junk.org"]);
        assert!(filter.is_blocked("spam.com"));
        assert!(filter.is_blocked("sub.spam.com"));
        assert!(filter.is_blocked("A.B.JUNK.ORG"));
        assert!(!filter.is_blocked("notspam.com"));
        assert!(!filter.is_blocked("myjunk.org"));
    }

    #[test]
    fn dedupe_preserves_order_and_merges_fields() {
        let items = vec![
            SearchResultItem {
                url: "https://example.com/article/?utm_source=a".to_string(),
                canonical_url: String::new(),
                title: "First".to_string(),
                snippet: "Short".to_string(),
                content: None,
                domain: "example.com".to_string(),
                published_at: None,
                score: Some(0.4),
                provider: SearchProviderKind::Tavily,
            },
            SearchResultItem {
                url: "https://example.com/other".to_string(),
                canonical_url: String::new(),
                title: "Other".to_string(),
                snippet: "Other snippet".to_string(),
                content: None,
                domain: "example.com".to_string(),
                published_at: None,
                score: Some(0.5),
                provider: SearchProviderKind::Tavily,
            },
            SearchResultItem {
                url: "https://example.com/article?fbclid=999".to_string(),
                canonical_url: String::new(),
                title: "Duplicate".to_string(),
                snippet: "Longer".to_string(),
                content: Some("Full body".to_string()),
                domain: "example.com".to_string(),
                published_at: Some("2026-01-01".to_string()),
                score: Some(0.9),
                provider: SearchProviderKind::Exa,
            },
        ];

        let out = dedupe_search_results(items);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].title, "First");
        assert_eq!(out[0].canonical_url, "https://example.com/article");
        assert_eq!(out[0].content.as_deref(), Some("Full body"));
        assert_eq!(out[0].published_at.as_deref(), Some("2026-01-01"));
        assert_eq!(out[0].score, Some(0.9));
        assert_eq!(out[1].title, "Other");
    }

    #[test]
    fn unwrap_url_input_handles_markdown_angles_quotes_and_balanced_parens() {
        // Exact failure pattern observed from web/gemini/4-hydrogen (#5).
        assert_eq!(
            unwrap_url_input(
                "[https://www.federalreserve.gov/monetarypolicy/openmarket.htm](https://www.federalreserve.gov/monetarypolicy/openmarket.htm)"
            ),
            "https://www.federalreserve.gov/monetarypolicy/openmarket.htm"
        );
        assert_eq!(
            unwrap_url_input(
                "\"[Brent Oil](https://tradingeconomics.com/commodity/brent-crude-oil).\""
            ),
            "https://tradingeconomics.com/commodity/brent-crude-oil"
        );
        assert_eq!(
            unwrap_url_input(
                "[Rust](https://en.wikipedia.org/wiki/Rust_(programming_language) \"Wiki\"),"
            ),
            "https://en.wikipedia.org/wiki/Rust_(programming_language)"
        );
        assert_eq!(
            unwrap_url_input("<https://fred.stlouisfed.org/series/DFF>;"),
            "https://fred.stlouisfed.org/series/DFF"
        );
        // Balanced parens in plain URL must survive while trailing period is stripped.
        assert_eq!(
            unwrap_url_input("https://en.wikipedia.org/wiki/Rust_(programming_language)."),
            "https://en.wikipedia.org/wiki/Rust_(programming_language)"
        );
        // Unmatched trailing paren/bracket stripped cleanly.
        assert_eq!(
            unwrap_url_input("https://example.com/report)."),
            "https://example.com/report"
        );
        // canonicalize_url also accepts wrapped markdown links cleanly.
        assert_eq!(
            canonicalize_url("[https://example.com/a/?utm_source=x](https://example.com/a/?utm_source=x)")
                .expect("canonical"),
            "https://example.com/a"
        );
    }

    #[test]
    fn domain_quality_and_diversity_ranking_prioritize_authority_and_spread() {
        assert!(domain_quality_score("www.federalreserve.gov") > domain_quality_score("example.com"));
        assert!(domain_quality_score("reuters.com") > domain_quality_score("pinterest.com"));
        assert!(domain_quality_score("sbv.gov.vn") > domain_quality_score("quora.com"));

        let mk = |url: &str, domain: &str, score: f64| SearchResultItem {
            url: url.to_string(),
            canonical_url: String::new(),
            title: url.to_string(),
            snippet: "Relevant economic update with enough detail to earn a small snippet bonus.".to_string(),
            content: None,
            domain: domain.to_string(),
            published_at: None,
            score: Some(score),
            provider: SearchProviderKind::Tavily,
        };

        let items = vec![
            mk("https://reuters.com/1", "reuters.com", 0.9),
            mk("https://reuters.com/2", "reuters.com", 0.88),
            mk("https://reuters.com/3", "reuters.com", 0.85),
            mk("https://www.federalreserve.gov/1", "www.federalreserve.gov", 0.8),
            mk("https://pinterest.com/pin/1", "pinterest.com", 0.95),
        ];

        let ranked = rank_and_diversify_results(items, 1, 3);
        assert_eq!(ranked.len(), 3);
        // Diversity cap of 1 per domain keeps top distinct domains (reuters.com, federalreserve.gov, pinterest.com).
        assert_eq!(ranked[0].domain, "reuters.com");
        assert_eq!(ranked[1].domain, "www.federalreserve.gov");
        assert_eq!(ranked[2].domain, "pinterest.com");
    }
}
