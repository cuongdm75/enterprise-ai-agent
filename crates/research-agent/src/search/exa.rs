use async_trait::async_trait;
use chrono::{Duration as ChronoDuration, Utc};
use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};

use crate::error::{ResearchError, Result};
use crate::search::{
    SearchProvider, build_extra_headers, build_http_client, build_search_item,
    execute_text_request, normalize_endpoint,
};
use crate::types::{SearchProviderConfig, SearchProviderKind, SearchQuery, SearchResultItem};

const DEFAULT_EXA_ENDPOINT: &str = "https://api.exa.ai/search";

pub struct ExaProvider {
    id: String,
    api_key: String,
    endpoint: String,
    extra_headers: HeaderMap,
    client: reqwest::Client,
}

impl ExaProvider {
    pub fn new(config: &SearchProviderConfig) -> Result<Self> {
        let api_key = config
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .ok_or_else(|| {
                ResearchError::InvalidConfig(format!(
                    "exa provider '{}' requires an api_key",
                    config.id
                ))
            })?
            .to_string();

        let endpoint =
            normalize_endpoint(config.endpoint.as_deref(), DEFAULT_EXA_ENDPOINT, "/search");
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
#[serde(rename_all = "camelCase")]
struct ExaRequest<'a> {
    query: &'a str,
    num_results: u8,
    contents: ExaContentsRequest,
    #[serde(skip_serializing_if = "Option::is_none")]
    category: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_published_date: Option<String>,
}

#[derive(Serialize)]
struct ExaContentsRequest {
    text: bool,
    highlights: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExaResponse {
    #[serde(default)]
    results: Vec<ExaResult>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExaResult {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    url: String,
    #[serde(default)]
    published_date: Option<String>,
    #[serde(default)]
    score: Option<f64>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    highlights: Vec<String>,
}

#[async_trait]
impl SearchProvider for ExaProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> SearchProviderKind {
        SearchProviderKind::Exa
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchResultItem>> {
        let start_published_date = query
            .days
            .map(|d| (Utc::now() - ChronoDuration::days(i64::from(d))).to_rfc3339());

        let payload = ExaRequest {
            query: &query.query,
            num_results: query.max_results.clamp(1, 20),
            contents: ExaContentsRequest {
                text: query.include_raw_content,
                highlights: true,
            },
            category: query.topic.as_deref(),
            start_published_date,
        };

        let request = self
            .client
            .post(&self.endpoint)
            .headers(self.extra_headers.clone())
            .header("x-api-key", &self.api_key)
            .json(&payload);

        let body = execute_text_request(&self.id, request).await?;
        let parsed: ExaResponse =
            serde_json::from_str(&body).map_err(|err| ResearchError::ProviderFailed {
                provider: self.id.clone(),
                message: format!("invalid Exa JSON response: {err}"),
            })?;

        let items = parsed
            .results
            .into_iter()
            .filter_map(|r| {
                let snippet = if !r.highlights.is_empty() {
                    r.highlights.join(" ... ")
                } else if let Some(summary) = r.summary {
                    summary
                } else {
                    r.text
                        .as_deref()
                        .unwrap_or_default()
                        .chars()
                        .take(320)
                        .collect()
                };
                let content = if query.include_raw_content {
                    r.text
                } else {
                    None
                };
                build_search_item(
                    r.url,
                    r.title.unwrap_or_default(),
                    snippet,
                    content,
                    r.published_date,
                    r.score,
                    SearchProviderKind::Exa,
                )
            })
            .take(query.max_results as usize)
            .collect();

        Ok(items)
    }
}
