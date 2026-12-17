use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use futures::future::join_all;
use tracing::warn;

use crate::error::{ResearchError, Result};
use crate::search::{
    BraveSearchProvider, DuckDuckGoLiteProvider, ExaProvider, HiddenBrowserBackend,
    HiddenBrowserSearchProvider, SearchProvider, SearxngProvider, TavilyProvider,
};
use crate::types::{
    SearchProviderConfig, SearchProviderKind, SearchQuery, SearchResponse, SearchResultItem,
    SearchTelemetry,
};
use crate::url_utils::{DomainFilter, dedupe_search_results};

/// Builder for [`SearchRouter`], mirroring `LlmGatewayBuilder`.
#[derive(Default)]
pub struct SearchRouterBuilder {
    configs: Vec<SearchProviderConfig>,
    custom_backends: Vec<Arc<dyn SearchProvider>>,
    primary_route: Option<String>,
    fallback_routes: Vec<String>,
    domain_filter: DomainFilter,
    browser_backend: Option<Arc<dyn HiddenBrowserBackend>>,
    browser_fallback: bool,
    ddg_fallback: bool,
}

impl SearchRouterBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_provider(mut self, cfg: SearchProviderConfig) -> Self {
        self.configs.push(cfg);
        self
    }

    pub fn add_providers(mut self, cfgs: impl IntoIterator<Item = SearchProviderConfig>) -> Self {
        self.configs.extend(cfgs);
        self
    }

    pub fn add_backend(mut self, backend: Arc<dyn SearchProvider>) -> Self {
        self.custom_backends.push(backend);
        self
    }

    pub fn primary_route(mut self, id: impl Into<String>) -> Self {
        self.primary_route = Some(id.into());
        self
    }

    pub fn fallback_routes(mut self, ids: Vec<String>) -> Self {
        self.fallback_routes = ids;
        self
    }

    pub fn domain_filter(mut self, filter: DomainFilter) -> Self {
        self.domain_filter = filter;
        self
    }

    /// Injects a custom hidden-browser backend (e.g. EAA's Tauri hidden WebView)
    /// for any `SearchProviderKind::HiddenBrowser` provider or automatic browser fallback.
    pub fn with_browser_backend(mut self, backend: Arc<dyn HiddenBrowserBackend>) -> Self {
        self.browser_backend = Some(backend);
        self
    }

    /// Enables automatic fallback to the hidden-browser multi-engine search provider
    /// if no `HiddenBrowser` provider is explicitly configured.
    pub fn with_browser_fallback(mut self, enabled: bool) -> Self {
        self.browser_fallback = enabled;
        self
    }

    /// Enables automatic fallback to DuckDuckGo Lite HTML search if no DDG
    /// provider is explicitly configured.
    pub fn with_ddg_fallback(mut self, enabled: bool) -> Self {
        self.ddg_fallback = enabled;
        self
    }

    pub fn build(self) -> Result<SearchRouter> {
        let mut providers: Vec<Arc<dyn SearchProvider>> =
            Vec::with_capacity(self.configs.len() + self.custom_backends.len() + 2);
        let mut startup_warnings = Vec::new();

        for cfg in self.configs {
            match instantiate_provider(&cfg, self.browser_backend.clone())? {
                Some(provider) => providers.push(provider),
                None => {
                    startup_warnings.push(format!(
                        "skipped search provider '{}' ({}): disabled or missing credentials/endpoint",
                        cfg.id, cfg.kind
                    ));
                }
            }
        }

        providers.extend(self.custom_backends);

        let ordered = order_routes(
            providers,
            self.primary_route.as_deref(),
            &self.fallback_routes,
        );

        let mut routes = ordered;
        if self.browser_fallback
            && !routes
                .iter()
                .any(|p| p.kind() == SearchProviderKind::HiddenBrowser)
        {
            routes.push(Arc::new(HiddenBrowserSearchProvider::default_fallback(
                self.browser_backend.clone(),
            )?));
        }
        if self.ddg_fallback
            && !routes
                .iter()
                .any(|p| p.kind() == SearchProviderKind::DuckDuckGoLite)
        {
            routes.push(Arc::new(DuckDuckGoLiteProvider::default_fallback()?));
        }

        if routes.is_empty() {
            return Err(ResearchError::InvalidConfig(
                "no enabled and configured search providers".to_string(),
            ));
        }

        Ok(SearchRouter {
            routes,
            domain_filter: self.domain_filter,
            startup_warnings,
        })
    }
}

/// Multi-provider search router with ordered failover, parallel multi-query
/// execution, canonical URL deduplication, and domain blocklist filtering.
pub struct SearchRouter {
    routes: Vec<Arc<dyn SearchProvider>>,
    domain_filter: DomainFilter,
    startup_warnings: Vec<String>,
}

impl SearchRouter {
    pub fn builder() -> SearchRouterBuilder {
        SearchRouterBuilder::new()
    }

    pub fn route_order(&self) -> Vec<&str> {
        self.routes.iter().map(|r| r.id()).collect()
    }

    pub fn domain_filter(&self) -> &DomainFilter {
        &self.domain_filter
    }

    /// Executes a single search query against the ordered provider chain.
    pub async fn search_single(&self, query: &SearchQuery) -> Result<SearchResponse> {
        self.search_many(std::slice::from_ref(query), query.max_results as usize)
            .await
    }

    /// Executes multiple queries concurrently via `join_all`, failing over per
    /// query when a provider errors (e.g. HTTP 429/5xx), then deduplicates and
    /// applies domain filtering and result capping.
    pub async fn search_many(
        &self,
        queries: &[SearchQuery],
        max_results: usize,
    ) -> Result<SearchResponse> {
        let started = Instant::now();
        let mut warnings = self.startup_warnings.clone();

        if queries.is_empty() {
            let primary = &self.routes[0];
            return Ok(SearchResponse {
                results: Vec::new(),
                telemetry: SearchTelemetry {
                    provider: primary.kind(),
                    provider_id: primary.id().to_string(),
                    query_count: 0,
                    latency_ms: 0,
                    result_count: 0,
                    fallback_used: false,
                    deduped_count: 0,
                },
                warnings,
            });
        }

        let futures = queries.iter().map(|q| self.execute_query_with_failover(q));
        let outcomes = join_all(futures).await;

        let mut raw_results: Vec<SearchResultItem> = Vec::new();
        let mut any_success = false;
        let mut fallback_used = false;
        let mut winning_provider: Option<(SearchProviderKind, String)> = None;
        let mut all_errors: Vec<String> = Vec::new();

        for outcome in outcomes {
            match outcome {
                QueryAttemptOutcome::Success {
                    provider_kind,
                    provider_id,
                    used_fallback,
                    items,
                    warnings: q_warnings,
                } => {
                    any_success = true;
                    if used_fallback {
                        fallback_used = true;
                    }
                    if winning_provider.is_none() {
                        winning_provider = Some((provider_kind, provider_id));
                    }
                    warnings.extend(q_warnings);
                    raw_results.extend(items);
                }
                QueryAttemptOutcome::Failed { errors } => {
                    all_errors.extend(errors);
                }
            }
        }

        if !any_success {
            return Err(ResearchError::AllProvidersFailed(all_errors));
        }

        if !all_errors.is_empty() {
            warnings.extend(all_errors);
        }

        let raw_count = raw_results.len();
        let deduped = dedupe_search_results(raw_results);
        let deduped_count = raw_count.saturating_sub(deduped.len());

        let mut filtered = self.domain_filter.filter_results(deduped);
        if max_results > 0 && filtered.len() > max_results {
            filtered.truncate(max_results);
        }

        let (provider, provider_id) = winning_provider.unwrap_or_else(|| {
            (self.routes[0].kind(), self.routes[0].id().to_string())
        });

        let telemetry = SearchTelemetry {
            provider,
            provider_id,
            query_count: queries.len(),
            latency_ms: started.elapsed().as_millis() as u64,
            result_count: filtered.len(),
            fallback_used,
            deduped_count,
        };

        Ok(SearchResponse {
            results: filtered,
            telemetry,
            warnings,
        })
    }

    async fn execute_query_with_failover(&self, query: &SearchQuery) -> QueryAttemptOutcome {
        let mut errors = Vec::new();
        let mut warnings = Vec::new();

        for (idx, provider) in self.routes.iter().enumerate() {
            match provider.search(query).await {
                Ok(items) => {
                    return QueryAttemptOutcome::Success {
                        provider_kind: provider.kind(),
                        provider_id: provider.id().to_string(),
                        used_fallback: idx > 0,
                        items,
                        warnings,
                    };
                }
                Err(err) => {
                    let msg = format!("provider '{}' ({}) failed: {err}", provider.id(), provider.kind());
                    warn!(provider_id = provider.id(), kind = %provider.kind(), "search failover: {err}");
                    warnings.push(msg.clone());
                    errors.push(msg);
                }
            }
        }

        QueryAttemptOutcome::Failed { errors }
    }
}

enum QueryAttemptOutcome {
    Success {
        provider_kind: SearchProviderKind,
        provider_id: String,
        used_fallback: bool,
        items: Vec<SearchResultItem>,
        warnings: Vec<String>,
    },
    Failed {
        errors: Vec<String>,
    },
}

fn instantiate_provider(
    cfg: &SearchProviderConfig,
    browser_backend: Option<Arc<dyn HiddenBrowserBackend>>,
) -> Result<Option<Arc<dyn SearchProvider>>> {
    if !cfg.enabled {
        return Ok(None);
    }

    let has_non_empty = |opt: &Option<String>| {
        opt.as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
    };

    let provider: Arc<dyn SearchProvider> = match cfg.kind {
        SearchProviderKind::Tavily => {
            if !has_non_empty(&cfg.api_key) {
                return Ok(None);
            }
            Arc::new(TavilyProvider::new(cfg)?)
        }
        SearchProviderKind::Exa => {
            if !has_non_empty(&cfg.api_key) {
                return Ok(None);
            }
            Arc::new(ExaProvider::new(cfg)?)
        }
        SearchProviderKind::Brave => {
            if !has_non_empty(&cfg.api_key) {
                return Ok(None);
            }
            Arc::new(BraveSearchProvider::new(cfg)?)
        }
        SearchProviderKind::Searxng => {
            if !has_non_empty(&cfg.endpoint) {
                return Ok(None);
            }
            Arc::new(SearxngProvider::new(cfg)?)
        }
        SearchProviderKind::DuckDuckGoLite => Arc::new(DuckDuckGoLiteProvider::new(cfg)?),
        SearchProviderKind::HiddenBrowser => {
            Arc::new(HiddenBrowserSearchProvider::new(cfg, browser_backend)?)
        }
    };

    Ok(Some(provider))
}

fn order_routes(
    providers: Vec<Arc<dyn SearchProvider>>,
    primary_id: Option<&str>,
    fallback_ids: &[String],
) -> Vec<Arc<dyn SearchProvider>> {
    let mut ordered = Vec::with_capacity(providers.len());
    let mut seen = HashSet::new();

    if let Some(primary) = primary_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(p) = providers.iter().find(|p| p.id() == primary) {
            seen.insert(p.id().to_string());
            ordered.push(Arc::clone(p));
        }
    }

    for fb in fallback_ids {
        let fb = fb.trim();
        if fb.is_empty() || seen.contains(fb) {
            continue;
        }
        if let Some(p) = providers.iter().find(|p| p.id() == fb) {
            seen.insert(p.id().to_string());
            ordered.push(Arc::clone(p));
        }
    }

    for p in providers {
        if !seen.contains(p.id()) {
            seen.insert(p.id().to_string());
            ordered.push(p);
        }
    }

    ordered
}

#[cfg(test)]
mod tests {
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
                        202 => "Accepted",
                        429 => "Too Many Requests",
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
    async fn tavily_mock_http_request_parses_results() {
        let base_url = spawn_mock_server(|req| {
            assert!(req.starts_with("POST /search "));
            assert!(req.contains("\"query\":\"rust async\""));
            let body = serde_json::json!({
                "results": [
                    {
                        "title": "Tokio Guide",
                        "url": "https://tokio.rs/tokio/tutorial/?utm_source=test",
                        "content": "Async runtime for Rust.",
                        "raw_content": "Full raw tutorial",
                        "score": 0.98,
                        "published_date": "2026-01-15"
                    }
                ]
            })
            .to_string();
            (200, "application/json", body)
        })
        .await;

        let cfg = SearchProviderConfig::new("tavily-1", SearchProviderKind::Tavily)
            .with_api_key("tvly-test")
            .with_endpoint(base_url);
        let provider = TavilyProvider::new(&cfg).expect("provider");
        let items = provider
            .search(&SearchQuery::new("rust async").with_include_raw_content(true))
            .await
            .expect("tavily search");

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].canonical_url, "https://tokio.rs/tokio/tutorial");
        assert_eq!(items[0].domain, "tokio.rs");
        assert_eq!(items[0].content.as_deref(), Some("Full raw tutorial"));
        assert_eq!(items[0].provider, SearchProviderKind::Tavily);
    }

    #[tokio::test]
    async fn exa_mock_http_request_parses_results() {
        let base_url = spawn_mock_server(|req| {
            assert!(req.starts_with("POST /search "));
            assert!(req.to_ascii_lowercase().contains("x-api-key: exa-key"));
            let body = serde_json::json!({
                "results": [
                    {
                        "title": "Exa Paper",
                        "url": "https://arxiv.org/abs/2501.00001#abstract",
                        "publishedDate": "2025-01-01",
                        "score": 0.91,
                        "highlights": ["Key finding one", "Key finding two"],
                        "text": "Full paper text"
                    }
                ]
            })
            .to_string();
            (200, "application/json", body)
        })
        .await;

        let cfg = SearchProviderConfig::new("exa-1", SearchProviderKind::Exa)
            .with_api_key("exa-key")
            .with_endpoint(base_url);
        let provider = ExaProvider::new(&cfg).expect("provider");
        let items = provider
            .search(&SearchQuery::new("hybrid search").with_include_raw_content(true))
            .await
            .expect("exa search");

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].canonical_url, "https://arxiv.org/abs/2501.00001");
        assert_eq!(items[0].snippet, "Key finding one ... Key finding two");
        assert_eq!(items[0].content.as_deref(), Some("Full paper text"));
        assert_eq!(items[0].provider, SearchProviderKind::Exa);
    }

    #[tokio::test]
    async fn brave_mock_http_request_parses_results() {
        let base_url = spawn_mock_server(|req| {
            assert!(req.starts_with("GET /res/v1/web/search?"));
            assert!(req.to_ascii_lowercase().contains("x-subscription-token: brave-key"));
            let body = serde_json::json!({
                "web": {
                    "results": [
                        {
                            "title": "Brave Docs",
                            "url": "https://search.brave.com/docs/?gclid=99",
                            "description": "Privacy search API",
                            "page_age": "2026-02-02"
                        }
                    ]
                }
            })
            .to_string();
            (200, "application/json", body)
        })
        .await;

        let cfg = SearchProviderConfig::new("brave-1", SearchProviderKind::Brave)
            .with_api_key("brave-key")
            .with_endpoint(base_url);
        let provider = BraveSearchProvider::new(&cfg).expect("provider");
        let items = provider
            .search(&SearchQuery::new("brave api"))
            .await
            .expect("brave search");

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].canonical_url, "https://search.brave.com/docs");
        assert_eq!(items[0].published_at.as_deref(), Some("2026-02-02"));
        assert_eq!(items[0].provider, SearchProviderKind::Brave);
    }

    #[tokio::test]
    async fn searxng_mock_http_request_parses_results() {
        let base_url = spawn_mock_server(|req| {
            assert!(req.starts_with("GET /search?"));
            assert!(req.contains("format=json"));
            let body = serde_json::json!({
                "results": [
                    {
                        "title": "SearXNG Wiki",
                        "url": "https://docs.searxng.org/",
                        "content": "Metasearch engine",
                        "score": 2.5
                    }
                ]
            })
            .to_string();
            (200, "application/json", body)
        })
        .await;

        let cfg = SearchProviderConfig::new("searx-1", SearchProviderKind::Searxng)
            .with_endpoint(base_url);
        let provider = SearxngProvider::new(&cfg).expect("provider");
        let items = provider
            .search(&SearchQuery::new("searxng"))
            .await
            .expect("searxng search");

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].domain, "docs.searxng.org");
        assert_eq!(items[0].provider, SearchProviderKind::Searxng);
    }

    #[tokio::test]
    async fn ddg_lite_html_parsing_extracts_and_unwraps_uddg_links() {
        let html = r#"
        <html><body>
          <table>
            <tr><td><a rel="nofollow" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Frust-lang.org%2Flearn%3Futm_source%3Dddg" class="result-link">Learn Rust</a></td></tr>
            <tr><td class="result-snippet">Official Rust learning resources.</td></tr>
            <tr><td><a rel="nofollow" href="https://duckduckgo.com/y.js?ad=1" class="result-link">Ad Link</a></td></tr>
            <tr><td class="result-snippet">Should be skipped.</td></tr>
            <tr><td><a rel="nofollow" href="https://docs.rs/tokio/latest/tokio/" class="result-link">Tokio Docs</a></td></tr>
            <tr><td class="result-snippet">Asynchronous runtime documentation.</td></tr>
          </table>
        </body></html>
        "#;

        let base_url = spawn_mock_server(move |_req| {
            (200, "text/html; charset=utf-8", html.to_string())
        })
        .await;

        let cfg = SearchProviderConfig::new("ddg-1", SearchProviderKind::DuckDuckGoLite)
            .with_endpoint(base_url);
        let provider = DuckDuckGoLiteProvider::new(&cfg).expect("provider");
        let items = provider
            .search(&SearchQuery::new("rust").with_max_results(5))
            .await
            .expect("ddg search");

        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Learn Rust");
        assert_eq!(items[0].canonical_url, "https://rust-lang.org/learn");
        assert_eq!(items[0].snippet, "Official Rust learning resources.");
        assert_eq!(items[1].title, "Tokio Docs");
        assert_eq!(items[1].domain, "docs.rs");
    }

    #[tokio::test]
    async fn router_fails_over_on_429_and_500_to_fallback() {
        let failing_429 = spawn_mock_server(|_req| {
            (429, "application/json", r#"{"error":"rate limit"}"#.to_string())
        })
        .await;
        let failing_500 = spawn_mock_server(|_req| {
            (500, "application/json", r#"{"error":"internal error"}"#.to_string())
        })
        .await;
        let healthy_searx = spawn_mock_server(|_req| {
            let body = serde_json::json!({
                "results": [
                    {
                        "title": "Fallback Result",
                        "url": "https://example.org/guide",
                        "content": "Served by SearXNG fallback"
                    }
                ]
            })
            .to_string();
            (200, "application/json", body)
        })
        .await;

        let router = SearchRouter::builder()
            .add_provider(
                SearchProviderConfig::new("tavily-disabled", SearchProviderKind::Tavily)
                    .with_api_key("k")
                    .with_enabled(false),
            )
            .add_provider(
                SearchProviderConfig::new("tavily-unconfigured", SearchProviderKind::Tavily),
            )
            .add_provider(
                SearchProviderConfig::new("tavily-primary", SearchProviderKind::Tavily)
                    .with_api_key("k1")
                    .with_endpoint(failing_429),
            )
            .add_provider(
                SearchProviderConfig::new("brave-secondary", SearchProviderKind::Brave)
                    .with_api_key("k2")
                    .with_endpoint(failing_500),
            )
            .add_provider(
                SearchProviderConfig::new("searx-fallback", SearchProviderKind::Searxng)
                    .with_endpoint(healthy_searx),
            )
            .primary_route("tavily-primary")
            .fallback_routes(vec![
                "brave-secondary".to_string(),
                "searx-fallback".to_string(),
            ])
            .build()
            .expect("build router");

        assert_eq!(
            router.route_order(),
            vec!["tavily-primary", "brave-secondary", "searx-fallback"]
        );

        let resp = router
            .search_single(&SearchQuery::new("failover test"))
            .await
            .expect("fallback succeeds");

        assert_eq!(resp.results.len(), 1);
        assert_eq!(resp.results[0].title, "Fallback Result");
        assert!(resp.telemetry.fallback_used);
        assert_eq!(resp.telemetry.provider, SearchProviderKind::Searxng);
        assert_eq!(resp.telemetry.provider_id, "searx-fallback");
        assert!(resp.warnings.iter().any(|w| w.contains("tavily-primary")));
        assert!(resp.warnings.iter().any(|w| w.contains("brave-secondary")));
    }

    #[tokio::test]
    async fn router_parallel_multi_query_dedupes_and_filters_blocked_domains() {
        let call_count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&call_count);

        let base_url = spawn_mock_server(move |req| {
            let idx = counter.fetch_add(1, Ordering::SeqCst);
            let body = if req.contains("query+alpha") || req.contains("query alpha") {
                serde_json::json!({
                    "results": [
                        {
                            "title": "Shared Guide",
                            "url": "https://docs.example.com/guide/?utm_source=q1",
                            "content": "Alpha snippet"
                        },
                        {
                            "title": "Junk Page",
                            "url": "https://www.pinterest.com/pin/123",
                            "content": "Should be filtered"
                        }
                    ]
                })
                .to_string()
            } else {
                serde_json::json!({
                    "results": [
                        {
                            "title": "Shared Guide Duplicate",
                            "url": "https://docs.example.com/guide?fbclid=xyz",
                            "content": "Beta snippet"
                        },
                        {
                            "title": format!("Unique Beta {idx}"),
                            "url": "https://rust-lang.org/tools",
                            "content": "Rust tooling"
                        }
                    ]
                })
                .to_string()
            };
            (200, "application/json", body)
        })
        .await;

        let router = SearchRouter::builder()
            .add_provider(
                SearchProviderConfig::new("searx", SearchProviderKind::Searxng)
                    .with_endpoint(base_url),
            )
            .domain_filter(DomainFilter::new(["pinterest.com"]))
            .build()
            .expect("router");

        let queries = vec![
            SearchQuery::new("query alpha").with_max_results(5),
            SearchQuery::new("query beta").with_max_results(5),
        ];

        let resp = router.search_many(&queries, 10).await.expect("multi query");
        assert_eq!(call_count.load(Ordering::SeqCst), 2);
        assert_eq!(resp.telemetry.query_count, 2);
        assert_eq!(resp.telemetry.deduped_count, 1);
        assert_eq!(resp.results.len(), 2);
        assert!(resp.results.iter().all(|r| r.domain != "pinterest.com"));
        assert_eq!(resp.results[0].canonical_url, "https://docs.example.com/guide");
        assert_eq!(resp.results[1].canonical_url, "https://rust-lang.org/tools");
    }

    #[tokio::test]
    async fn router_returns_all_providers_failed_when_every_route_errors() {
        let err_server = spawn_mock_server(|_req| {
            (500, "text/plain", "upstream down".to_string())
        })
        .await;

        let router = SearchRouter::builder()
            .add_provider(
                SearchProviderConfig::new("tavily-err", SearchProviderKind::Tavily)
                    .with_api_key("k")
                    .with_endpoint(err_server.clone()),
            )
            .add_provider(
                SearchProviderConfig::new("searx-err", SearchProviderKind::Searxng)
                    .with_endpoint(err_server),
            )
            .build()
            .expect("router");

        let err = router
            .search_single(&SearchQuery::new("test"))
            .await
            .expect_err("all should fail");
        assert!(matches!(err, ResearchError::AllProvidersFailed(ref errs) if errs.len() == 2));
    }

    #[tokio::test]
    async fn router_fails_over_when_ddg_returns_http_202_or_challenge_html() {
        let ddg_202 = spawn_mock_server(|_req| {
            (
                202,
                "text/html; charset=utf-8",
                r#"<html><body><div class="anomaly-modal">Challenge</div></body></html>"#
                    .to_string(),
            )
        })
        .await;
        let ddg_200_challenge = spawn_mock_server(|_req| {
            (
                200,
                "text/html; charset=utf-8",
                r#"<html><body><form id="challenge-form">Please complete the following challenge</form></body></html>"#
                    .to_string(),
            )
        })
        .await;
        let healthy_searx = spawn_mock_server(|_req| {
            let body = serde_json::json!({
                "results": [
                    {
                        "title": "SearXNG Fallback Result",
                        "url": "https://example.org/oil-market",
                        "content": "Brent crude report"
                    }
                ]
            })
            .to_string();
            (200, "application/json", body)
        })
        .await;

        // 1. Both DDG challenge variants fail fast and failover reaches SearXNG.
        let router = SearchRouter::builder()
            .add_provider(
                SearchProviderConfig::new("ddg-202", SearchProviderKind::DuckDuckGoLite)
                    .with_endpoint(ddg_202.clone()),
            )
            .add_provider(
                SearchProviderConfig::new("ddg-200-challenge", SearchProviderKind::DuckDuckGoLite)
                    .with_endpoint(ddg_200_challenge.clone()),
            )
            .add_provider(
                SearchProviderConfig::new("searx-ok", SearchProviderKind::Searxng)
                    .with_endpoint(healthy_searx),
            )
            .primary_route("ddg-202")
            .fallback_routes(vec![
                "ddg-200-challenge".to_string(),
                "searx-ok".to_string(),
            ])
            .build()
            .expect("build router");

        let resp = router
            .search_single(&SearchQuery::new("brent crude"))
            .await
            .expect("should fail over past DDG challenges");
        assert!(resp.telemetry.fallback_used);
        assert_eq!(resp.telemetry.provider, SearchProviderKind::Searxng);
        assert_eq!(resp.results[0].title, "SearXNG Fallback Result");
        assert!(resp.warnings.iter().any(|w| w.contains("ddg-202") && w.contains("202")));
        assert!(resp.warnings.iter().any(|w| w.contains("ddg-200-challenge") && w.contains("challenge-form")));

        // 2. When only DDG challenge is available, return AllProvidersFailed (never silent empty).
        let solo_err = SearchRouter::builder()
            .add_provider(
                SearchProviderConfig::new("ddg-only", SearchProviderKind::DuckDuckGoLite)
                    .with_endpoint(ddg_200_challenge),
            )
            .build()
            .expect("solo router")
            .search_single(&SearchQuery::new("brent crude"))
            .await
            .expect_err("challenge-only must error");
        assert!(matches!(solo_err, ResearchError::AllProvidersFailed(ref errs) if errs.len() == 1));
    }

    #[tokio::test]
    async fn router_works_without_api_keys_via_hidden_browser_fallback() {
        struct StubBrowser;

        #[async_trait::async_trait]
        impl HiddenBrowserBackend for StubBrowser {
            fn backend_name(&self) -> &'static str {
                "stub_webview"
            }

            async fn fetch_rendered_html(
                &self,
                url: &str,
                _timeout_secs: u64,
            ) -> Result<crate::search::BrowserPageSnapshot> {
                Ok(crate::search::BrowserPageSnapshot {
                    url: url.to_string(),
                    html: r#"
                    <html><body>
                      <table>
                        <tr><td><a href="https://example.org/zero-key-study" class="result-link">Zero-Key Study</a></td></tr>
                        <tr><td class="result-snippet">Autonomous hidden browser search works out of the box.</td></tr>
                      </table>
                    </body></html>
                    "#
                    .to_string(),
                })
            }
        }

        // Unconfigured paid providers (missing API keys) are skipped cleanly and
        // hidden-browser fallback executes autonomously with zero API keys.
        let router = SearchRouter::builder()
            .add_provider(SearchProviderConfig::new("tavily", SearchProviderKind::Tavily))
            .add_provider(SearchProviderConfig::new("brave", SearchProviderKind::Brave))
            .with_browser_backend(Arc::new(StubBrowser))
            .with_browser_fallback(true)
            .build()
            .expect("zero-key router builds");

        assert_eq!(router.route_order(), vec!["hidden-browser"]);

        let resp = router
            .search_single(&SearchQuery::new("autonomous research agent"))
            .await
            .expect("hidden browser search succeeds");
        assert_eq!(resp.results.len(), 1);
        assert_eq!(resp.results[0].title, "Zero-Key Study");
        assert_eq!(resp.results[0].provider, SearchProviderKind::HiddenBrowser);
        assert_eq!(resp.telemetry.provider, SearchProviderKind::HiddenBrowser);
    }
}
