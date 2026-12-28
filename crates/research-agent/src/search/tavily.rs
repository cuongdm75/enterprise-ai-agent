use async_trait::async_trait;
use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};

use crate::error::{ResearchError, Result};
use crate::search::{
    SearchProvider, build_extra_headers, build_http_client, build_search_item,
    execute_text_request, normalize_endpoint,
};
use crate::types::{SearchProviderConfig, SearchProviderKind, SearchQuery, SearchResultItem};

const DEFAULT_TAVILY_ENDPOINT: &str = "https://api.tavily.com/search";

pub struct TavilyProvider {
    id: String,
    api_key: String,
    endpoint: String,
    extra_headers: HeaderMap,
    client: reqwest::Client,
}

impl TavilyProvider {
    pub fn new(config: &SearchProviderConfig) -> Result<Self> {
        let api_key = config
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .ok_or_else(|| {
                ResearchError::InvalidConfig(format!(
                    "tavily provider '{}' requires an api_key",
                    config.id
                ))
            })?
            .to_string();

        let endpoint = normalize_endpoint(
            config.endpoint.as_deref(),
            DEFAULT_TAVILY_ENDPOINT,
            "/search",
        );
        let extra_headers = build_extra_headers(&config.extra_headers)?;
        let client = build_http_client(config.timeout_secs)?;

        Ok(Self {
            id: config.id.clone(),
            api_key,
            endpoint,
            extra_headers,
            client,
        })
    }
}

#[derive(Serialize)]
struct TavilyRequest<'a> {
    api_key: &'a str,
    query: &'a str,
    max_results: u8,
    include_raw_content: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    topic: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    days: Option<u32>,
}

#[derive(Deserialize)]
struct TavilyResponse {
    #[serde(default)]
    results: Vec<TavilyResult>,
}

#[derive(Deserialize)]
struct TavilyResult {
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    raw_content: Option<String>,
    #[serde(default)]
    score: Option<f64>,
    #[serde(default)]
    published_date: Option<String>,
}

#[async_trait]
impl SearchProvider for TavilyProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> SearchProviderKind {
        SearchProviderKind::Tavily
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchResultItem>> {
        let payload = TavilyRequest {
            api_key: &self.api_key,
            query: &query.query,
            max_results: query.max_results.clamp(1, 20),
            include_raw_content: query.include_raw_content,
            topic: query.topic.as_deref(),
            days: query.days,
        };

        let request = self
            .client
            .post(&self.endpoint)
            .headers(self.extra_headers.clone())
            .bearer_auth(&self.api_key)
            .json(&payload);

        let body = execute_text_request(&self.id, request).await?;
        let parsed: TavilyResponse = serde_json::from_str(&body).map_err(|err| {
            ResearchError::ProviderFailed {
                provider: self.id.clone(),
                message: format!("invalid Tavily JSON response: {err}"),
            }
        })?;

        let items = parsed
            .results
            .into_iter()
            .filter_map(|r| {
                let raw = r
                    .raw_content
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let snippet = r.content.trim().to_string();
                build_search_item(
                    r.url,
                    r.title,
                    snippet,
                    raw,
                    r.published_date,
                    r.score,
                    SearchProviderKind::Tavily,
                )
            })
            .take(query.max_results as usize)
            .collect();

        Ok(items)
    }
}
