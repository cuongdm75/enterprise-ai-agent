use async_trait::async_trait;
use reqwest::header::HeaderMap;
use serde::Deserialize;

use crate::error::{ResearchError, Result};
use crate::search::{
    SearchProvider, build_extra_headers, build_http_client, build_search_item,
    execute_text_request, normalize_endpoint,
};
use crate::types::{SearchProviderConfig, SearchProviderKind, SearchQuery, SearchResultItem};

const DEFAULT_BRAVE_ENDPOINT: &str = "https://api.search.brave.com/res/v1/web/search";

pub struct BraveSearchProvider {
    id: String,
    api_key: String,
    endpoint: String,
    extra_headers: HeaderMap,
    client: reqwest::Client,
}

impl BraveSearchProvider {
    pub fn new(config: &SearchProviderConfig) -> Result<Self> {
        let api_key = config
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .ok_or_else(|| {
                ResearchError::InvalidConfig(format!(
                    "brave provider '{}' requires an api_key",
                    config.id
                ))
            })?
            .to_string();

        let endpoint = normalize_endpoint(
            config.endpoint.as_deref(),
            DEFAULT_BRAVE_ENDPOINT,
            "/res/v1/web/search",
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

#[derive(Deserialize)]
struct BraveResponse {
    #[serde(default)]
    web: Option<BraveWebResults>,
}

#[derive(Deserialize)]
struct BraveWebResults {
    #[serde(default)]
    results: Vec<BraveResult>,
}

#[derive(Deserialize)]
struct BraveResult {
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    page_age: Option<String>,
    #[serde(default)]
    age: Option<String>,
    #[serde(default)]
    extra_snippets: Vec<String>,
}

#[async_trait]
impl SearchProvider for BraveSearchProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> SearchProviderKind {
        SearchProviderKind::Brave
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchResultItem>> {
        let count = query.max_results.clamp(1, 20).to_string();
        let mut params: Vec<(&str, String)> = vec![
            ("q", query.query.clone()),
            ("count", count),
        ];
        if let Some(days) = query.days {
            let freshness = if days <= 1 {
                "pd"
            } else if days <= 7 {
                "pw"
            } else if days <= 31 {
                "pm"
            } else {
                "py"
            };
            params.push(("freshness", freshness.to_string()));
        }

        let request = self
            .client
            .get(&self.endpoint)
            .headers(self.extra_headers.clone())
            .header("Accept", "application/json")
            .header("X-Subscription-Token", &self.api_key)
            .query(&params);

        let body = execute_text_request(&self.id, request).await?;
        let parsed: BraveResponse =
            serde_json::from_str(&body).map_err(|err| ResearchError::ProviderFailed {
                provider: self.id.clone(),
                message: format!("invalid Brave JSON response: {err}"),
            })?;

        let items = parsed
            .web
            .map(|w| w.results)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|r| {
                let content = if query.include_raw_content && !r.extra_snippets.is_empty() {
                    Some(r.extra_snippets.join("\n"))
                } else {
                    None
                };
                build_search_item(
                    r.url,
                    r.title,
                    r.description,
                    content,
                    r.page_age.or(r.age),
                    None,
                    SearchProviderKind::Brave,
                )
            })
            .take(query.max_results as usize)
            .collect();

        Ok(items)
    }
}
