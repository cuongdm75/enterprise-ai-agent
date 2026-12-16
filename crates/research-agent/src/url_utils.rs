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

/// Canonicalizes a URL by normalizing scheme/host, stripping default ports and
/// fragments, removing common tracking query parameters, sorting remaining
/// query parameters deterministically, and removing trailing slashes on
/// non-root paths.
pub fn canonicalize_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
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
    Url::parse(raw.trim())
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
}
