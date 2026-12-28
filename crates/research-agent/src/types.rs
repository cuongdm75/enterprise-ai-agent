use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::Result;

/// Supported search backend kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchProviderKind {
    Tavily,
    Exa,
    Brave,
    Searxng,
    DuckDuckGoLite,
    HiddenBrowser,
    OllamaWebSearch,
    RssSearch,
    Wikipedia,
    Serper,
    GeminiGrounded,
}

impl SearchProviderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tavily => "tavily",
            Self::Exa => "exa",
            Self::Brave => "brave",
            Self::Searxng => "searxng",
            Self::DuckDuckGoLite => "duckduckgo_lite",
            Self::HiddenBrowser => "hidden_browser",
            Self::OllamaWebSearch => "ollama_web_search",
            Self::RssSearch => "rss_search",
            Self::Wikipedia => "wikipedia",
            Self::Serper => "serper",
            Self::GeminiGrounded => "gemini_grounded",
        }
    }
}

impl fmt::Display for SearchProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Configuration for a search provider instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchProviderConfig {
    pub id: String,
    pub kind: SearchProviderKind,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_search_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub extra_headers: BTreeMap<String, String>,
}

fn default_true() -> bool {
    true
}

fn default_search_timeout_secs() -> u64 {
    15
}

impl SearchProviderConfig {
    pub fn new(id: impl Into<String>, kind: SearchProviderKind) -> Self {
        Self {
            id: id.into(),
            kind,
            api_key: None,
            endpoint: None,
            enabled: true,
            timeout_secs: default_search_timeout_secs(),
            extra_headers: BTreeMap::new(),
        }
    }

    pub fn with_api_key(mut self, api_key: impl Into<String>) -> Self {
        self.api_key = Some(api_key.into());
        self
    }

    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = Some(endpoint.into());
        self
    }

    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn with_timeout_secs(mut self, timeout_secs: u64) -> Self {
        self.timeout_secs = timeout_secs;
        self
    }
}

/// Parameters for a single search query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchQuery {
    pub query: String,
    #[serde(default = "default_max_results")]
    pub max_results: u8,
    #[serde(default)]
    pub include_raw_content: bool,
    #[serde(default)]
    pub topic: Option<String>,
    #[serde(default)]
    pub days: Option<u32>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub include_domains: Vec<String>,
    #[serde(default)]
    pub exclude_domains: Vec<String>,
}

fn default_max_results() -> u8 {
    5
}

impl Default for SearchQuery {
    fn default() -> Self {
        Self {
            query: String::new(),
            max_results: default_max_results(),
            include_raw_content: false,
            topic: None,
            days: None,
            language: None,
            include_domains: Vec::new(),
            exclude_domains: Vec::new(),
        }
    }
}

impl SearchQuery {
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            ..Self::default()
        }
    }

    pub fn with_max_results(mut self, max_results: u8) -> Self {
        self.max_results = max_results;
        self
    }

    pub fn with_include_raw_content(mut self, include: bool) -> Self {
        self.include_raw_content = include;
        self
    }

    pub fn with_topic(mut self, topic: impl Into<String>) -> Self {
        let trimmed = topic.into().trim().to_string();
        self.topic = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        };
        self
    }

    pub fn with_days(mut self, days: u32) -> Self {
        self.days = Some(days);
        self
    }

    pub fn with_language(mut self, language: impl Into<String>) -> Self {
        let trimmed = language.into().trim().to_string();
        self.language = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        };
        self
    }

    pub fn with_include_domains<I, S>(mut self, domains: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.include_domains = domains
            .into_iter()
            .map(|d| d.as_ref().trim().to_ascii_lowercase())
            .filter(|d| !d.is_empty())
            .collect();
        self
    }

    pub fn with_exclude_domains<I, S>(mut self, domains: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.exclude_domains = domains
            .into_iter()
            .map(|d| d.as_ref().trim().to_ascii_lowercase())
            .filter(|d| !d.is_empty())
            .collect();
        self
    }
}

/// Normalized search result item returned by any provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResultItem {
    pub url: String,
    pub canonical_url: String,
    pub title: String,
    pub snippet: String,
    #[serde(default)]
    pub content: Option<String>,
    pub domain: String,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub score: Option<f64>,
    pub provider: SearchProviderKind,
}

/// Execution telemetry for a routed search call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchTelemetry {
    pub provider: SearchProviderKind,
    pub provider_id: String,
    pub query_count: usize,
    pub latency_ms: u64,
    pub result_count: usize,
    pub fallback_used: bool,
    pub deduped_count: usize,
}

/// Aggregated search response from `SearchRouter`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResponse {
    pub results: Vec<SearchResultItem>,
    pub telemetry: SearchTelemetry,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Policy controlling safe web fetching, concurrency, rate limits, and payload bounds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchPolicy {
    pub max_concurrency: usize,
    pub per_domain_rpm: u32,
    pub timeout_secs: u64,
    pub max_body_bytes: usize,
    pub max_redirects: usize,
    pub allow_pdf_handoff: bool,
    pub user_agent: String,
}

impl Default for FetchPolicy {
    fn default() -> Self {
        Self {
            max_concurrency: 6,
            per_domain_rpm: 30,
            timeout_secs: 10,
            max_body_bytes: 2_097_152,
            max_redirects: 5,
            allow_pdf_handoff: false,
            user_agent: "EnterpriseAiAgent-Research/0.1".to_string(),
        }
    }
}

/// Metadata extracted from a fetched web page.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageMetadata {
    pub title: Option<String>,
    pub author: Option<String>,
    pub published_at: Option<String>,
    pub description: Option<String>,
    pub canonical_url: Option<String>,
    pub favicon_url: Option<String>,
    pub domain: String,
}

/// Discriminant describing the kind of fetched payload without duplicating raw bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FetchedPayloadKind {
    Html,
    PlainText,
    Json,
    PdfAttachment,
}

/// Payload representation for fetched content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FetchedPayload {
    Html,
    PlainText,
    Json,
    PdfAttachment {
        bytes: Vec<u8>,
        suggested_filename: String,
    },
}

impl FetchedPayload {
    pub fn kind(&self) -> FetchedPayloadKind {
        match self {
            Self::Html => FetchedPayloadKind::Html,
            Self::PlainText => FetchedPayloadKind::PlainText,
            Self::Json => FetchedPayloadKind::Json,
            Self::PdfAttachment { .. } => FetchedPayloadKind::PdfAttachment,
        }
    }
}

/// Extracted document produced by `SafeWebFetcher`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedDocument {
    pub url: String,
    pub final_url: String,
    pub canonical_url: String,
    pub content_type: String,
    pub status_code: u16,
    pub metadata: PageMetadata,
    pub markdown: String,
    pub raw_bytes: usize,
    pub fetched_at: String,
    pub blake3_hash: String,
    pub payload_kind: FetchedPayloadKind,
    pub pdf_bytes: Option<Vec<u8>>,
}

/// Outcome of fetching a single URL in a batch `fetch_many` call.
#[derive(Debug)]
pub struct FetchOutcome {
    pub url: String,
    pub result: Result<ExtractedDocument>,
}
