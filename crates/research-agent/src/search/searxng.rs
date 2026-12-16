use async_trait::async_trait;
use reqwest::header::HeaderMap;
use serde::Deserialize;

use crate::error::{ResearchError, Result};
use crate::search::{
    SearchProvider, build_extra_headers, build_http_client, build_search_item,
    execute_text_request, normalize_endpoint,
};
use crate::types::{SearchProviderConfig, SearchProviderKind, SearchQuery, SearchResultItem};

pub struct SearxngProvider {
    id: String,
    api_key: Option<String>,
    endpoint: String,
    extra_headers: HeaderMap,
    client: reqwest::Client,
}

impl SearxngProvider {
    pub fn new(config: &SearchProviderConfig) -> Result<Self> {
        let raw_endpoint = config
            .endpoint
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .ok_or_else(|| {
                ResearchError::InvalidConfig(format!(
                    "searxng provider '{}' requires an endpoint URL",
                    config.id
                ))
            })?;

        let endpoint = normalize_endpoint(Some(raw_endpoint), raw_endpoint, "/search");
        let extra_headers = build_extra_headers(&config.extra_headers)?;
        let client = build_http_client(config.timeout_secs)?;

        Ok(Self {
            id: config.id.clone(),
            api_key: config
                .api_key
                .as_deref()
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .map(str::to_string),
            endpoint,
            extra_headers,
            client,
        })
    }
}

#[derive(Deserialize)]
struct SearxngResponse {
    #[serde(default)]
    results: Vec<SearxngResult>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearxngResult {
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    published_date: Option<String>,
    #[serde(default)]
    score: Option<f64>,
}

#[async_trait]
impl SearchProvider for SearxngProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> SearchProviderKind {
        SearchProviderKind::Searxng
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchResultItem>> {
        let mut params: Vec<(&str, String)> = vec![
            ("q", query.query.clone()),
            ("format", "json".to_string()),
        ];

        if let Some(topic) = query.topic.as_deref().filter(|t| !t.trim().is_empty()) {
            if topic.eq_ignore_ascii_case("news") {
                params.push(("categories", "news".to_string()));
            }
        }
        if let Some(days) = query.days {
            let range = if days <= 1 {
                "day"
            } else if days <= 7 {
                "week"
            } else if days <= 31 {
                "month"
            } else {
                "year"
            };
            params.push(("time_range", range.to_string()));
        }

        let mut request = self
            .client
            .get(&self.endpoint)
            .headers(self.extra_headers.clone())
            .header("Accept", "application/json")
            .query(&params);

        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }

        let body = execute_text_request(&self.id, request).await?;
        let parsed: SearxngResponse =
            serde_json::from_str(&body).map_err(|err| ResearchError::ProviderFailed {
                provider: self.id.clone(),
                message: format!("invalid SearXNG JSON response: {err}"),
            })?;

        let items = parsed
            .results
            .into_iter()
            .filter_map(|r| {
                build_search_item(
                    r.url,
                    r.title,
                    r.content,
                    None,
                    r.published_date,
                    r.score,
                    SearchProviderKind::Searxng,
                )
            })
            .take(query.max_results as usize)
            .collect();

        Ok(items)
    }
}
