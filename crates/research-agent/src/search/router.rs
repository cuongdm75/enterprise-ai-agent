use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::future::join_all;
use tokio::sync::Semaphore;
use tracing::{debug, warn};

use crate::error::{ResearchError, ResearchErrorCategory, Result};
use crate::search::{
    BraveSearchProvider, DuckDuckGoLiteProvider, ExaProvider, HiddenBrowserBackend,
    HiddenBrowserSearchProvider, OllamaWebSearchProvider, RssSearchProvider, SearchProvider,
    SearxngProvider, TavilyProvider, WikipediaSearchProvider,
};
use crate::types::{
    SearchProviderConfig, SearchProviderKind, SearchQuery, SearchResponse, SearchResultItem,
    SearchTelemetry,
};
use crate::url_utils::{
    DomainFilter, canonicalize_url, dedupe_search_results, rank_and_diversify_results,
};

const DEFAULT_CIRCUIT_BREAKER_COOLDOWN: Duration = Duration::from_secs(90);
const CONSECUTIVE_TIMEOUT_TRIP_THRESHOLD: u32 = 2;
const DEFAULT_CACHE_TTL: Duration = Duration::from_secs(300);
const DEFAULT_CACHE_CAPACITY: usize = 128;
const RRF_K: f64 = 60.0;

/// Builder for [`SearchRouter`], mirroring `LlmGatewayBuilder`.
pub struct SearchRouterBuilder {
    configs: Vec<SearchProviderConfig>,
    custom_backends: Vec<Arc<dyn SearchProvider>>,
    primary_route: Option<String>,
    fallback_routes: Vec<String>,
    domain_filter: DomainFilter,
    browser_backend: Option<Arc<dyn HiddenBrowserBackend>>,
    browser_fallback: bool,
    ddg_fallback: bool,
    auto_ollama_fallback: bool,
    rss_fallback: bool,
    wikipedia_fallback: bool,
    circuit_breaker_cooldown: Duration,
    cache_ttl: Duration,
    cache_capacity: usize,
}

impl Default for SearchRouterBuilder {
    fn default() -> Self {
        Self {
            configs: Vec::new(),
            custom_backends: Vec::new(),
            primary_route: None,
            fallback_routes: Vec::new(),
            domain_filter: DomainFilter::default(),
            browser_backend: None,
            browser_fallback: false,
            ddg_fallback: false,
            auto_ollama_fallback: false,
            rss_fallback: false,
            wikipedia_fallback: false,
            circuit_breaker_cooldown: DEFAULT_CIRCUIT_BREAKER_COOLDOWN,
            cache_ttl: DEFAULT_CACHE_TTL,
            cache_capacity: DEFAULT_CACHE_CAPACITY,
        }
    }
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

    /// Enables automatic fallback to `OllamaWebSearchProvider` when `OLLAMA_API_KEY`
    /// is set in the environment and no `OllamaWebSearch` provider is already configured.
    pub fn with_auto_ollama_fallback(mut self, enabled: bool) -> Self {
        self.auto_ollama_fallback = enabled;
        self
    }

    /// Enables automatic fallback to keyless multi-feed RSS search (Google News, Bing Web,
    /// Bing News) when no `RssSearch` provider is already configured.
    pub fn with_rss_fallback(mut self, enabled: bool) -> Self {
        self.rss_fallback = enabled;
        self
    }

    /// Enables automatic fallback to keyless Wikipedia + DuckDuckGo Instant Answer search
    /// when no `Wikipedia` provider is already configured.
    pub fn with_wikipedia_fallback(mut self, enabled: bool) -> Self {
        self.wikipedia_fallback = enabled;
        self
    }

    /// Enables all resilient default fallbacks (Ollama when keyed, RSS, Wikipedia, and
    /// hidden-browser).
    pub fn with_resilient_defaults(self) -> Self {
        self.with_auto_ollama_fallback(true)
            .with_rss_fallback(true)
            .with_wikipedia_fallback(true)
            .with_browser_fallback(true)
    }

    /// Configures the TTL circuit-breaker cooldown duration after 429/202/Challenge/TLS errors.
    pub fn with_circuit_breaker_cooldown(mut self, cooldown: Duration) -> Self {
        self.circuit_breaker_cooldown = cooldown;
        self
    }

    /// Configures the bounded query result cache TTL (`Duration::ZERO` disables caching).
    pub fn with_cache_ttl(mut self, ttl: Duration) -> Self {
        self.cache_ttl = ttl;
        self
    }

    pub fn build(self) -> Result<SearchRouter> {
        let mut providers: Vec<Arc<dyn SearchProvider>> =
            Vec::with_capacity(self.configs.len() + self.custom_backends.len() + 5);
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

        let mut routes = order_routes(
            providers,
            self.primary_route.as_deref(),
            &self.fallback_routes,
        );

        if self.auto_ollama_fallback
            && OllamaWebSearchProvider::has_env_api_key()
            && !routes
                .iter()
                .any(|p| p.kind() == SearchProviderKind::OllamaWebSearch)
        {
            match OllamaWebSearchProvider::from_env() {
                Ok(p) => routes.push(Arc::new(p)),
                Err(err) => startup_warnings.push(format!(
                    "skipped auto OllamaWebSearch fallback: {err}"
                )),
            }
        }
        if self.rss_fallback
            && !routes
                .iter()
                .any(|p| p.kind() == SearchProviderKind::RssSearch)
        {
            routes.push(Arc::new(RssSearchProvider::default_fallback()?));
        }
        if self.wikipedia_fallback
            && !routes
                .iter()
                .any(|p| p.kind() == SearchProviderKind::Wikipedia)
        {
            routes.push(Arc::new(WikipediaSearchProvider::default_fallback()?));
        }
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

        let semaphores = routes
            .iter()
            .map(|p| {
                let permits = provider_concurrency_limit(p.kind());
                (p.id().to_string(), Arc::new(Semaphore::new(permits)))
            })
            .collect();

        Ok(SearchRouter {
            routes,
            semaphores,
            breaker_states: Mutex::new(HashMap::new()),
            circuit_breaker_cooldown: self.circuit_breaker_cooldown,
            cache: Mutex::new(QueryCache::new(self.cache_ttl, self.cache_capacity)),
            domain_filter: self.domain_filter,
            startup_warnings,
        })
    }
}

fn provider_concurrency_limit(kind: SearchProviderKind) -> usize {
    match kind {
        // Scrapers are throttled strictly to 1 concurrent request to avoid CAPTCHAs.
        SearchProviderKind::DuckDuckGoLite | SearchProviderKind::HiddenBrowser => 1,
        // API, RSS, and encyclopedia endpoints safely handle up to 3 concurrent requests.
        SearchProviderKind::Tavily
        | SearchProviderKind::Exa
        | SearchProviderKind::Brave
        | SearchProviderKind::Searxng
        | SearchProviderKind::OllamaWebSearch
        | SearchProviderKind::RssSearch
        | SearchProviderKind::Wikipedia
        | SearchProviderKind::Serper
        | SearchProviderKind::GeminiGrounded => 3,
    }
}

fn should_trip_circuit_breaker(err: &ResearchError) -> bool {
    matches!(
        err.category(),
        ResearchErrorCategory::RateLimited
            | ResearchErrorCategory::Challenge
            | ResearchErrorCategory::Tls
    )
}

#[derive(Default)]
struct ProviderBreakerState {
    cooldown_until: Option<Instant>,
    consecutive_timeouts: u32,
}

#[derive(Clone)]
struct CachedQueryOutcome {
    inserted_at: Instant,
    provider_kind: SearchProviderKind,
    provider_id: String,
    used_fallback: bool,
    items: Vec<SearchResultItem>,
}

struct QueryCache {
    ttl: Duration,
    capacity: usize,
    entries: HashMap<String, CachedQueryOutcome>,
    order: Vec<(String, Instant)>,
}

impl QueryCache {
    fn new(ttl: Duration, capacity: usize) -> Self {
        Self {
            ttl,
            capacity: capacity.max(1),
            entries: HashMap::new(),
            order: Vec::new(),
        }
    }

    fn get(&mut self, key: &str) -> Option<CachedQueryOutcome> {
        if self.ttl.is_zero() {
            return None;
        }
        let now = Instant::now();
        let entry = self.entries.get(key)?;
        if now.duration_since(entry.inserted_at) >= self.ttl {
            self.entries.remove(key);
            self.order.retain(|(k, _)| k != key);
            return None;
        }
        Some(entry.clone())
    }

    fn insert(&mut self, key: String, mut value: CachedQueryOutcome) {
        if self.ttl.is_zero() {
            return;
        }
        let now = Instant::now();
        value.inserted_at = now;

        // Evict expired entries first.
        let ttl = self.ttl;
        self.entries
            .retain(|_, v| now.duration_since(v.inserted_at) < ttl);
        self.order.retain(|(k, _)| self.entries.contains_key(k));

        // Evict oldest entries if at capacity.
        while self.entries.len() >= self.capacity && !self.order.is_empty() {
            let (oldest_key, _) = self.order.remove(0);
            self.entries.remove(&oldest_key);
        }

        self.order.retain(|(k, _)| k != &key);
        self.order.push((key.clone(), now));
        self.entries.insert(key, value);
    }
}

fn cache_key_for_query(query: &SearchQuery) -> String {
    let mut include = query.include_domains.clone();
    include.sort();
    let mut exclude = query.exclude_domains.clone();
    exclude.sort();
    format!(
        "{}|{}|{}|{}|{}|{}|{}|{}",
        query.query.trim().to_ascii_lowercase(),
        query.max_results,
        query.include_raw_content,
        query.topic.as_deref().unwrap_or("").trim().to_ascii_lowercase(),
        query.days.map(|d| d.to_string()).unwrap_or_default(),
        query.language.as_deref().unwrap_or("").trim().to_ascii_lowercase(),
        include.join(","),
        exclude.join(",")
    )
}

/// Multi-provider search router with ordered failover, per-provider concurrency
/// semaphores, TTL circuit-breaker cooldowns, bounded TTL query caching,
/// RRF multi-query/multi-provider fusion ranking, and domain blocklist filtering.
pub struct SearchRouter {
    routes: Vec<Arc<dyn SearchProvider>>,
    semaphores: HashMap<String, Arc<Semaphore>>,
    breaker_states: Mutex<HashMap<String, ProviderBreakerState>>,
    circuit_breaker_cooldown: Duration,
    cache: Mutex<QueryCache>,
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

    /// Returns `true` if `provider_id` is currently inside its circuit-breaker cooldown window.
    pub fn is_provider_cooling_down(&self, provider_id: &str) -> bool {
        let Ok(mut guard) = self.breaker_states.lock() else {
            return false;
        };
        let Some(state) = guard.get_mut(provider_id) else {
            return false;
        };
        let Some(until) = state.cooldown_until else {
            return false;
        };
        if Instant::now() < until {
            true
        } else {
            state.cooldown_until = None;
            false
        }
    }

    fn trip_cooldown(&self, provider_id: &str) {
        if self.circuit_breaker_cooldown.is_zero() {
            return;
        }
        if let Ok(mut guard) = self.breaker_states.lock() {
            let state = guard.entry(provider_id.to_string()).or_default();
            state.cooldown_until = Some(Instant::now() + self.circuit_breaker_cooldown);
            state.consecutive_timeouts = 0;
        }
    }

    fn record_failure(&self, provider_id: &str, err: &ResearchError) {
        if self.circuit_breaker_cooldown.is_zero() {
            return;
        }
        if should_trip_circuit_breaker(err) {
            self.trip_cooldown(provider_id);
            return;
        }
        if err.category() == ResearchErrorCategory::Timeout {
            if let Ok(mut guard) = self.breaker_states.lock() {
                let state = guard.entry(provider_id.to_string()).or_default();
                state.consecutive_timeouts = state.consecutive_timeouts.saturating_add(1);
                if state.consecutive_timeouts >= CONSECUTIVE_TIMEOUT_TRIP_THRESHOLD {
                    state.cooldown_until = Some(Instant::now() + self.circuit_breaker_cooldown);
                    state.consecutive_timeouts = 0;
                }
            }
        }
    }

    fn clear_cooldown(&self, provider_id: &str) {
        if let Ok(mut guard) = self.breaker_states.lock() {
            guard.remove(provider_id);
        }
    }

    /// Executes a single search query against the ordered provider chain.
    pub async fn search_single(&self, query: &SearchQuery) -> Result<SearchResponse> {
        self.search_many(std::slice::from_ref(query), query.max_results as usize)
            .await
    }

    /// Executes multiple queries concurrently (gated by per-provider semaphores),
    /// failing over per query when a provider errors or is in cooldown, then fuses
    /// results via Reciprocal Rank Fusion (RRF), applies domain filtering, and
    /// ranks/diversifies via `rank_and_diversify_results`.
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

        let mut result_lists: Vec<Vec<SearchResultItem>> = Vec::new();
        let mut raw_count = 0usize;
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
                    raw_count += items.len();
                    result_lists.push(items);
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

        let fused = rrf_fuse_result_lists(result_lists);
        let deduped_count = raw_count.saturating_sub(fused.len());

        let domain_filtered = self.domain_filter.filter_results(fused);
        let max_per_domain = if max_results == 0 || max_results <= 3 {
            0
        } else {
            3
        };
        let filtered = rank_and_diversify_results(domain_filtered, max_per_domain, max_results);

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
        let key = cache_key_for_query(query);
        if let Ok(mut guard) = self.cache.lock() {
            if let Some(cached) = guard.get(&key) {
                debug!(query = %query.query, provider = %cached.provider_id, "search cache hit");
                return QueryAttemptOutcome::Success {
                    provider_kind: cached.provider_kind,
                    provider_id: cached.provider_id,
                    used_fallback: cached.used_fallback,
                    items: cached.items,
                    warnings: Vec::new(),
                };
            }
        }

        let mut errors = Vec::new();
        let mut warnings = Vec::new();

        for (idx, provider) in self.routes.iter().enumerate() {
            let pid = provider.id();
            if self.is_provider_cooling_down(pid) {
                let msg = format!(
                    "provider '{}' ({}) skipped (circuit breaker cooldown)",
                    pid,
                    provider.kind()
                );
                debug!("{msg}");
                warnings.push(msg.clone());
                errors.push(msg);
                continue;
            }

            let permit = match self.semaphores.get(pid) {
                Some(sem) => match sem.acquire().await {
                    Ok(p) => Some(p),
                    Err(_) => {
                        let msg = format!("provider '{pid}' semaphore closed");
                        warnings.push(msg.clone());
                        errors.push(msg);
                        continue;
                    }
                },
                None => None,
            };

            // Re-check circuit breaker after acquiring the semaphore permit so queued
            // queries fail fast instead of stalling in timeout waves.
            if self.is_provider_cooling_down(pid) {
                drop(permit);
                let msg = format!(
                    "provider '{}' ({}) skipped (circuit breaker cooldown)",
                    pid,
                    provider.kind()
                );
                debug!("{msg}");
                warnings.push(msg.clone());
                errors.push(msg);
                continue;
            }

            let result = provider.search(query).await;
            drop(permit);

            match result {
                Ok(items) => {
                    self.clear_cooldown(pid);
                    if !items.is_empty() {
                        if let Ok(mut guard) = self.cache.lock() {
                            guard.insert(
                                key,
                                CachedQueryOutcome {
                                    inserted_at: Instant::now(),
                                    provider_kind: provider.kind(),
                                    provider_id: pid.to_string(),
                                    used_fallback: idx > 0,
                                    items: items.clone(),
                                },
                            );
                        }
                    }
                    return QueryAttemptOutcome::Success {
                        provider_kind: provider.kind(),
                        provider_id: pid.to_string(),
                        used_fallback: idx > 0,
                        items,
                        warnings,
                    };
                }
                Err(err) => {
                    self.record_failure(pid, &err);
                    let msg = format!(
                        "provider '{}' ({}) failed: {}",
                        pid,
                        provider.kind(),
                        err.detailed_message()
                    );
                    warn!(
                        provider_id = pid,
                        kind = %provider.kind(),
                        category = err.category().as_str(),
                        "search failover: {}",
                        err.detailed_message()
                    );
                    warnings.push(msg.clone());
                    errors.push(msg);
                }
            }
        }

        QueryAttemptOutcome::Failed { errors }
    }
}

/// Fuses multiple ranked result lists using Reciprocal Rank Fusion (`1 / (k + rank)`),
/// boosting URLs that appear across multiple queries or providers while deduplicating
/// canonical URLs and merging metadata.
pub(crate) fn rrf_fuse_result_lists(lists: Vec<Vec<SearchResultItem>>) -> Vec<SearchResultItem> {
    if lists.len() <= 1 {
        let single = lists.into_iter().next().unwrap_or_default();
        return dedupe_search_results(single);
    }

    let mut rrf_scores: HashMap<String, f64> = HashMap::new();
    let mut hit_counts: HashMap<String, usize> = HashMap::new();
    let mut flat: Vec<SearchResultItem> = Vec::new();

    for list in lists {
        let mut seen_in_list: HashSet<String> = HashSet::new();
        for (rank_idx, item) in list.into_iter().enumerate() {
            let key = if !item.canonical_url.is_empty() {
                canonicalize_url(&item.canonical_url).unwrap_or_else(|_| item.canonical_url.clone())
            } else {
                canonicalize_url(&item.url).unwrap_or_else(|_| item.url.clone())
            };
            if seen_in_list.insert(key.clone()) {
                let contrib = 1.0 / (RRF_K + (rank_idx + 1) as f64);
                *rrf_scores.entry(key.clone()).or_insert(0.0) += contrib;
                *hit_counts.entry(key).or_insert(0) += 1;
            }
            flat.push(item);
        }
    }

    let mut deduped = dedupe_search_results(flat);
    let max_rrf = rrf_scores
        .values()
        .copied()
        .fold(0.0_f64, f64::max)
        .max(f64::EPSILON);

    for item in &mut deduped {
        let rrf = rrf_scores.get(&item.canonical_url).copied().unwrap_or(0.0);
        let hits = hit_counts.get(&item.canonical_url).copied().unwrap_or(1);
        let normalized_rrf = (rrf / max_rrf).clamp(0.0, 1.0);
        let multi_hit_bonus = if hits > 1 { 0.15 } else { 0.0 };
        let base_score = item.score.unwrap_or(0.50).clamp(0.0, 1.0);
        // Blend RRF signal so cross-query consensus URLs rise clearly while retaining quality priors.
        item.score = Some(((normalized_rrf * 0.65) + (base_score * 0.35) + multi_hit_bonus).clamp(0.0, 1.0));
    }

    deduped.sort_by(|a, b| {
        b.score
            .unwrap_or(0.0)
            .total_cmp(&a.score.unwrap_or(0.0))
    });
    deduped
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
        SearchProviderKind::OllamaWebSearch => {
            if !has_non_empty(&cfg.api_key) && !OllamaWebSearchProvider::has_env_api_key() {
                return Ok(None);
            }
            Arc::new(OllamaWebSearchProvider::new(cfg)?)
        }
        SearchProviderKind::RssSearch => Arc::new(RssSearchProvider::new(cfg)?),
        SearchProviderKind::Wikipedia => Arc::new(WikipediaSearchProvider::new(cfg)?),
        SearchProviderKind::Serper | SearchProviderKind::GeminiGrounded => return Ok(None),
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

    #[tokio::test]
    async fn router_circuit_breaker_skips_challenged_provider_during_cooldown() {
        let primary_calls = Arc::new(AtomicUsize::new(0));
        let p_calls = Arc::clone(&primary_calls);
        let fallback_calls = Arc::new(AtomicUsize::new(0));
        let f_calls = Arc::clone(&fallback_calls);

        struct CountingProvider {
            id: &'static str,
            kind: SearchProviderKind,
            calls: Arc<AtomicUsize>,
            fail_with_challenge: bool,
        }

        #[async_trait::async_trait]
        impl SearchProvider for CountingProvider {
            fn id(&self) -> &str {
                self.id
            }
            fn kind(&self) -> SearchProviderKind {
                self.kind
            }
            async fn search(&self, _query: &SearchQuery) -> Result<Vec<SearchResultItem>> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                if self.fail_with_challenge {
                    return Err(ResearchError::Challenge {
                        provider: self.id.to_string(),
                        url: "https://example.com".to_string(),
                        kind: "anomaly-modal".to_string(),
                    });
                }
                Ok(vec![SearchResultItem {
                    url: "https://example.org/ok".to_string(),
                    canonical_url: "https://example.org/ok".to_string(),
                    title: "Fallback OK".to_string(),
                    snippet: "Healthy fallback result.".to_string(),
                    content: None,
                    domain: "example.org".to_string(),
                    published_at: None,
                    score: Some(0.8),
                    provider: self.kind,
                }])
            }
        }

        let router = SearchRouter::builder()
            .add_backend(Arc::new(CountingProvider {
                id: "primary-ddg",
                kind: SearchProviderKind::DuckDuckGoLite,
                calls: p_calls,
                fail_with_challenge: true,
            }))
            .add_backend(Arc::new(CountingProvider {
                id: "fallback-rss",
                kind: SearchProviderKind::RssSearch,
                calls: f_calls,
                fail_with_challenge: false,
            }))
            .with_circuit_breaker_cooldown(Duration::from_secs(60))
            .with_cache_ttl(Duration::ZERO)
            .build()
            .expect("router");

        let r1 = router
            .search_single(&SearchQuery::new("first query"))
            .await
            .expect("r1");
        assert!(r1.telemetry.fallback_used);
        assert!(router.is_provider_cooling_down("primary-ddg"));
        assert_eq!(primary_calls.load(Ordering::SeqCst), 1);

        // Second distinct query must skip primary-ddg completely without calling it again.
        let r2 = router
            .search_single(&SearchQuery::new("second query"))
            .await
            .expect("r2");
        assert!(r2.telemetry.fallback_used);
        assert_eq!(primary_calls.load(Ordering::SeqCst), 1);
        assert_eq!(fallback_calls.load(Ordering::SeqCst), 2);
        assert!(r2.warnings.iter().any(|w| w.contains("cooldown")));
    }

    #[tokio::test]
    async fn router_query_cache_serves_repeat_query_without_rehitting_provider() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);

        let base_url = spawn_mock_server(move |_req| {
            counter.fetch_add(1, Ordering::SeqCst);
            let body = serde_json::json!({
                "results": [
                    {
                        "title": "Cached Guide",
                        "url": "https://example.org/cached",
                        "content": "Cache hit test"
                    }
                ]
            })
            .to_string();
            (200, "application/json", body)
        })
        .await;

        let router = SearchRouter::builder()
            .add_provider(
                SearchProviderConfig::new("searx", SearchProviderKind::Searxng)
                    .with_endpoint(base_url),
            )
            .with_cache_ttl(Duration::from_secs(60))
            .build()
            .expect("router");

        let q = SearchQuery::new("  Cache Test  ").with_max_results(5);
        let r1 = router.search_single(&q).await.expect("r1");
        let r2 = router
            .search_single(&SearchQuery::new("cache test").with_max_results(5))
            .await
            .expect("r2");

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(r1.results[0].canonical_url, r2.results[0].canonical_url);
    }

    #[test]
    fn rrf_fusion_promotes_consensus_url_across_multiple_queries() {
        let mk = |url: &str, domain: &str, score: f64| SearchResultItem {
            url: url.to_string(),
            canonical_url: url.to_string(),
            title: url.to_string(),
            snippet: "Relevant research snippet.".to_string(),
            content: None,
            domain: domain.to_string(),
            published_at: None,
            score: Some(score),
            provider: SearchProviderKind::RssSearch,
        };

        let list1 = vec![
            mk("https://only-q1.example.com/a", "only-q1.example.com", 0.9),
            mk("https://consensus.example.org/doc", "consensus.example.org", 0.6),
        ];
        let list2 = vec![
            mk("https://only-q2.example.com/b", "only-q2.example.com", 0.85),
            mk("https://consensus.example.org/doc", "consensus.example.org", 0.65),
        ];

        let fused = rrf_fuse_result_lists(vec![list1, list2]);
        assert_eq!(fused.len(), 3);
        assert_eq!(fused[0].canonical_url, "https://consensus.example.org/doc");
    }

    #[test]
    fn router_opt_in_rss_and_wikipedia_fallbacks_wire_cleanly() {
        let router = SearchRouter::builder()
            .with_rss_fallback(true)
            .with_wikipedia_fallback(true)
            .build()
            .expect("build opt-in fallbacks");
        assert_eq!(router.route_order(), vec!["rss-search", "wikipedia"]);
    }

    #[tokio::test]
    async fn router_consecutive_timeouts_trip_breaker_and_fast_skip_queued_queries() {
        let primary_calls = Arc::new(AtomicUsize::new(0));
        let p_calls = Arc::clone(&primary_calls);
        let fallback_calls = Arc::new(AtomicUsize::new(0));
        let f_calls = Arc::clone(&fallback_calls);

        struct TimeoutProvider {
            id: &'static str,
            kind: SearchProviderKind,
            calls: Arc<AtomicUsize>,
            delay: Duration,
        }

        #[async_trait::async_trait]
        impl SearchProvider for TimeoutProvider {
            fn id(&self) -> &str {
                self.id
            }
            fn kind(&self) -> SearchProviderKind {
                self.kind
            }
            async fn search(&self, _query: &SearchQuery) -> Result<Vec<SearchResultItem>> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(self.delay).await;
                Err(ResearchError::Timeout {
                    url: "https://ollama.com/api/web_search".to_string(),
                })
            }
        }

        struct HealthyFallback {
            calls: Arc<AtomicUsize>,
        }

        #[async_trait::async_trait]
        impl SearchProvider for HealthyFallback {
            fn id(&self) -> &str {
                "fallback-rss"
            }
            fn kind(&self) -> SearchProviderKind {
                SearchProviderKind::RssSearch
            }
            async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchResultItem>> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(vec![SearchResultItem {
                    url: format!("https://example.org/{}", query.query.replace(' ', "-")),
                    canonical_url: format!("https://example.org/{}", query.query.replace(' ', "-")),
                    title: format!("Fallback {}", query.query),
                    snippet: "Healthy fallback result.".to_string(),
                    content: None,
                    domain: "example.org".to_string(),
                    published_at: None,
                    score: Some(0.8),
                    provider: SearchProviderKind::RssSearch,
                }])
            }
        }

        let router = SearchRouter::builder()
            .add_backend(Arc::new(TimeoutProvider {
                id: "primary-ollama",
                kind: SearchProviderKind::OllamaWebSearch,
                calls: p_calls,
                delay: Duration::from_millis(80),
            }))
            .add_backend(Arc::new(HealthyFallback { calls: f_calls }))
            .with_circuit_breaker_cooldown(Duration::from_secs(60))
            .with_cache_ttl(Duration::ZERO)
            .build()
            .expect("router");

        // Single query timeout should NOT trip cooldown yet (threshold = 2).
        let r1 = router
            .search_single(&SearchQuery::new("q single"))
            .await
            .expect("r1");
        assert!(r1.telemetry.fallback_used);
        assert!(!router.is_provider_cooling_down("primary-ollama"));
        assert_eq!(primary_calls.load(Ordering::SeqCst), 1);

        // Non-timeout failure must NOT reset consecutive_timeouts counter.
        router.record_failure(
            "primary-ollama",
            &ResearchError::ProviderFailed {
                provider: "primary-ollama".to_string(),
                message: "HTTP 500: transient error".to_string(),
            },
        );
        assert!(!router.is_provider_cooling_down("primary-ollama"));

        // Fire 8 concurrent queries (concurrency limit = 3). The first in-flight timeout
        // hits threshold 2 and trips the breaker; queued queries must re-check cooldown
        // after acquiring a semaphore permit and skip immediately instead of forming waves.
        let started = Instant::now();
        let queries: Vec<SearchQuery> = (0..8)
            .map(|i| SearchQuery::new(format!("q wave {i}")))
            .collect();
        let resp = router
            .search_many(&queries, 8)
            .await
            .expect("wave falls back cleanly");
        let elapsed = started.elapsed();

        assert!(resp.telemetry.fallback_used);
        assert!(router.is_provider_cooling_down("primary-ollama"));
        assert_eq!(fallback_calls.load(Ordering::SeqCst), 9);
        // Wave 1 runs at most 3 calls in parallel; queued 5 queries fast-skip!
        assert!(
            primary_calls.load(Ordering::SeqCst) <= 4,
            "expected queued queries to fast-skip after breaker trip, got {} primary calls",
            primary_calls.load(Ordering::SeqCst)
        );
        let max_wave_elapsed = if cfg!(debug_assertions) {
            Duration::from_millis(500)
        } else {
            Duration::from_millis(220)
        };
        assert!(
            elapsed < max_wave_elapsed,
            "expected single wave (~80ms) without staircase (<{max_wave_elapsed:?}), got {elapsed:?}"
        );
        assert!(resp.warnings.iter().any(|w| w.contains("cooldown")));
    }
}
