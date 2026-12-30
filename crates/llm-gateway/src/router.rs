use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_llm::{
    ChatRequest, ChatResponse, LlmError, LlmProvider, StreamChunkCallback,
    is_context_length_status_and_body,
};
use agent_types::{Message, MessageRole};
use async_trait::async_trait;
use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::accounting::{CallRecord, ModelPricing, PricingCatalog, UsageLedger};
use crate::providers::{
    AnthropicProvider, GatewayBackend, GeminiProvider, LocalBridgeProvider, OpenAiGatewayProvider,
    scope_healthy_fallback,
};
use crate::types::{
    EmbeddingRequest, EmbeddingResponse, FallbackEventCallback, FallbackPolicy,
    GatewayChatResponse, GatewayError, GatewayFallbackEvent, GatewayProviderConfig,
    GatewayRequestOptions, GatewayResult, ProviderKind, RetryPolicy, ServedRouteInfo, StreamEvent,
    StreamEventCallback,
};
use crate::web_provider::WebAccountProvider;
use crate::web_transport::{
    WEB_SUBSCRIPTION_COST_LABEL, WebProviderKind, WebSessionTransport,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteSummary {
    pub id: String,
    pub kind: ProviderKind,
    pub model: String,
    pub is_primary: bool,
    pub enabled: bool,
    pub input_per_million_usd: f64,
    pub output_per_million_usd: f64,
    pub cache_read_per_million_usd: Option<f64>,
}

pub const DEFAULT_CIRCUIT_FAILURE_THRESHOLD: u32 = 2;
pub const DEFAULT_CIRCUIT_COOLDOWN_SECS: u64 = 90;
/// When a route returns an empty reply with `finish_reason == "length"` at or above
/// this token count (e.g., Run 1's 32,768-token reasoning burn on `deepseek-v4.1-flash`),
/// open its circuit breaker on strike 1 so subsequent turns skip the stalled model immediately.
pub const EMPTY_LENGTH_CIRCUIT_OPEN_TOKENS: u64 = 16_384;
const MAX_TRACKED_JOB_SERVED_ROUTES: usize = 64;

pub const RUNTIME_MODEL_IDENTITY_MARKER: &str = "[Runtime Model Identity]";

fn append_runtime_model_identity(
    req: &mut ChatRequest,
    effective_provider: &str,
    effective_model: &str,
) {
    let note = format!(
        "{RUNTIME_MODEL_IDENTITY_MARKER} You are executing on provider \"{effective_provider}\" using model \"{effective_model}\". If asked what model or provider you are, report this exact runtime identity. Do not claim to be any other model or provider."
    );
    if let Some(sys_msg) = req
        .messages
        .iter_mut()
        .rev()
        .find(|m| m.role == MessageRole::System)
    {
        // Keep the static prefix strictly untouched: if a trailing runtime identity
        // block already exists (e.g. caller re-dispatched a request), replace only that tail.
        if let Some(pos) = sys_msg.content.rfind(RUNTIME_MODEL_IDENTITY_MARKER) {
            let cut = if pos >= 2 && sys_msg.content[..pos].ends_with("\n\n") {
                pos - 2
            } else if pos >= 1 && sys_msg.content[..pos].ends_with('\n') {
                pos - 1
            } else {
                pos
            };
            sys_msg.content.truncate(cut);
        }
        if !sys_msg.content.trim().is_empty() {
            sys_msg.content.push_str("\n\n");
        }
        sys_msg.content.push_str(&note);
    } else {
        req.messages.insert(0, Message::system(note));
    }
}

tokio::task_local! {
    static ACTIVE_JOB_ID: String;
}

/// Scopes an active `job_id` onto the current Tokio task so `GatewayFallbackEvent`
/// and `ServedRouteInfo` recorded inside `fut` are attributed strictly to that job.
pub async fn scope_job_id<F>(job_id: impl Into<String>, fut: F) -> F::Output
where
    F: Future,
{
    ACTIVE_JOB_ID.scope(job_id.into(), fut).await
}

/// Returns the `job_id` currently scoped via `scope_job_id`, if any.
pub fn current_scoped_job_id() -> Option<String> {
    ACTIVE_JOB_ID.try_with(Clone::clone).ok()
}

enum AcquireOutcome {
    AllowedClosed,
    AllowedHalfOpen,
    Blocked,
}

#[derive(Debug, Default)]
struct CircuitBreakerState {
    consecutive_failures: u32,
    opened_at: Option<Instant>,
    probe_allowed: bool,
    half_open_in_flight: bool,
}

impl CircuitBreakerState {
    fn can_attempt(&self, cooldown: Duration) -> bool {
        let Some(opened_at) = self.opened_at else {
            return true;
        };
        (opened_at.elapsed() >= cooldown || self.probe_allowed) && !self.half_open_in_flight
    }

    fn try_acquire(&mut self, cooldown: Duration) -> AcquireOutcome {
        let Some(opened_at) = self.opened_at else {
            return AcquireOutcome::AllowedClosed;
        };
        if opened_at.elapsed() < cooldown && !self.probe_allowed {
            return AcquireOutcome::Blocked;
        }
        if self.half_open_in_flight {
            return AcquireOutcome::Blocked;
        }
        self.probe_allowed = false;
        self.half_open_in_flight = true;
        AcquireOutcome::AllowedHalfOpen
    }

    fn mark_probe_allowed(&mut self) -> bool {
        if self.opened_at.is_some() {
            self.probe_allowed = true;
            true
        } else {
            false
        }
    }

    fn release_half_open(&mut self) {
        self.half_open_in_flight = false;
    }

    fn is_open(&self, cooldown: Duration) -> bool {
        self.opened_at.is_some_and(|t| t.elapsed() < cooldown)
    }

    fn remaining_cooldown_secs(&self, cooldown: Duration) -> Option<u64> {
        let opened_at = self.opened_at?;
        let elapsed = opened_at.elapsed();
        if elapsed < cooldown {
            Some((cooldown - elapsed).as_secs().max(1))
        } else {
            None
        }
    }

    fn record_success(&mut self) {
        self.consecutive_failures = 0;
        self.opened_at = None;
        self.probe_allowed = false;
        self.half_open_in_flight = false;
    }

    fn record_failure(&mut self, threshold: u32) -> bool {
        let was_half_open = self.half_open_in_flight;
        self.half_open_in_flight = false;
        self.probe_allowed = false;
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        if was_half_open || (threshold > 0 && self.consecutive_failures >= threshold) {
            self.opened_at = Some(Instant::now());
            true
        } else {
            false
        }
    }
}

struct RouteEntry {
    backend: Arc<dyn GatewayBackend>,
    pricing_override: Option<ModelPricing>,
    enabled: bool,
    in_active_chain: bool,
    circuit: Mutex<CircuitBreakerState>,
}

struct HalfOpenProbeGuard<'a> {
    entry: Option<&'a RouteEntry>,
}

impl<'a> HalfOpenProbeGuard<'a> {
    fn none() -> Self {
        Self { entry: None }
    }

    fn disarm(&mut self) {
        self.entry = None;
    }
}

impl Drop for HalfOpenProbeGuard<'_> {
    fn drop(&mut self) {
        if let Some(entry) = self.entry.take() {
            entry.release_half_open();
        }
    }
}

impl RouteEntry {
    fn new(
        backend: Arc<dyn GatewayBackend>,
        pricing_override: Option<ModelPricing>,
        enabled: bool,
        in_active_chain: bool,
    ) -> Self {
        Self {
            backend,
            pricing_override,
            enabled,
            in_active_chain,
            circuit: Mutex::new(CircuitBreakerState::default()),
        }
    }

    fn can_attempt_request(&self, cooldown: Duration) -> bool {
        self.circuit
            .lock()
            .map(|g| g.can_attempt(cooldown))
            .unwrap_or(true)
    }

    fn try_acquire_request(&self, cooldown: Duration) -> Option<HalfOpenProbeGuard<'_>> {
        let outcome = self
            .circuit
            .lock()
            .map(|mut g| g.try_acquire(cooldown))
            .unwrap_or(AcquireOutcome::AllowedClosed);
        match outcome {
            AcquireOutcome::AllowedClosed => Some(HalfOpenProbeGuard::none()),
            AcquireOutcome::AllowedHalfOpen => Some(HalfOpenProbeGuard { entry: Some(self) }),
            AcquireOutcome::Blocked => None,
        }
    }

    fn release_half_open(&self) {
        if let Ok(mut g) = self.circuit.lock() {
            g.release_half_open();
        }
    }

    fn mark_probe_allowed(&self) -> bool {
        self.circuit
            .lock()
            .map(|mut g| g.mark_probe_allowed())
            .unwrap_or(false)
    }

    fn is_circuit_open(&self, cooldown: Duration) -> bool {
        self.circuit
            .lock()
            .map(|g| g.is_open(cooldown))
            .unwrap_or(false)
    }

    fn remaining_circuit_cooldown_secs(&self, cooldown: Duration) -> Option<u64> {
        self.circuit
            .lock()
            .ok()
            .and_then(|g| g.remaining_cooldown_secs(cooldown))
    }

    fn record_success(&self) {
        if let Ok(mut g) = self.circuit.lock() {
            g.record_success();
        }
    }

    fn record_failure(&self, threshold: u32, cooldown: Duration) -> bool {
        if let Ok(mut g) = self.circuit.lock()
            && g.record_failure(threshold)
        {
            tracing::warn!(
                provider = %self.backend.id(),
                consecutive_failures = g.consecutive_failures,
                cooldown_secs = cooldown.as_secs(),
                "circuit breaker opened for gateway route"
            );
            return true;
        }
        false
    }
}

pub struct LlmGatewayBuilder {
    configs: Vec<GatewayProviderConfig>,
    custom_backends: Vec<(Arc<dyn GatewayBackend>, Option<ModelPricing>, bool)>,
    web_transport: Option<Arc<dyn WebSessionTransport>>,
    primary_route: Option<String>,
    fallback_routes: Vec<String>,
    retry_policy: RetryPolicy,
    fallback_policy: FallbackPolicy,
    pricing: PricingCatalog,
    ledger: Option<UsageLedger>,
    circuit_failure_threshold: u32,
    circuit_cooldown: Duration,
    max_completion_tokens: Option<u64>,
    on_fallback: Option<FallbackEventCallback>,
}

impl Default for LlmGatewayBuilder {
    fn default() -> Self {
        Self {
            configs: Vec::new(),
            custom_backends: Vec::new(),
            web_transport: None,
            primary_route: None,
            fallback_routes: Vec::new(),
            retry_policy: RetryPolicy::default(),
            fallback_policy: FallbackPolicy::default(),
            pricing: PricingCatalog::default(),
            ledger: None,
            circuit_failure_threshold: DEFAULT_CIRCUIT_FAILURE_THRESHOLD,
            circuit_cooldown: Duration::from_secs(DEFAULT_CIRCUIT_COOLDOWN_SECS),
            max_completion_tokens: None,
            on_fallback: None,
        }
    }
}

impl LlmGatewayBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_provider(mut self, cfg: GatewayProviderConfig) -> Self {
        self.configs.push(cfg);
        self
    }

    pub fn add_providers(mut self, cfgs: impl IntoIterator<Item = GatewayProviderConfig>) -> Self {
        self.configs.extend(cfgs);
        self
    }

    pub fn add_backend(
        mut self,
        backend: Arc<dyn GatewayBackend>,
        pricing_override: Option<ModelPricing>,
    ) -> Self {
        self.custom_backends.push((backend, pricing_override, true));
        self
    }

    pub fn web_transport(mut self, transport: Arc<dyn WebSessionTransport>) -> Self {
        self.web_transport = Some(transport);
        self
    }

    pub fn add_web_provider(
        mut self,
        kind: WebProviderKind,
        transport: Arc<dyn WebSessionTransport>,
    ) -> Self {
        let provider = Arc::new(WebAccountProvider::new(kind, transport));
        self.custom_backends
            .push((provider, Some(ModelPricing::free()), true));
        self
    }

    pub fn add_all_web_providers(mut self, transport: Arc<dyn WebSessionTransport>) -> Self {
        for kind in WebProviderKind::ALL {
            let provider = Arc::new(WebAccountProvider::new(kind, Arc::clone(&transport)));
            self.custom_backends
                .push((provider, Some(ModelPricing::free()), true));
        }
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

    pub fn retry_policy(mut self, policy: RetryPolicy) -> Self {
        self.retry_policy = policy;
        self
    }

    pub fn fallback_policy(mut self, policy: FallbackPolicy) -> Self {
        self.fallback_policy = policy;
        self
    }

    pub fn pricing_catalog(mut self, catalog: PricingCatalog) -> Self {
        self.pricing = catalog;
        self
    }

    pub fn override_pricing(mut self, model: impl AsRef<str>, pricing: ModelPricing) -> Self {
        self.pricing.set_override(model, pricing);
        self
    }

    pub fn ledger(mut self, ledger: UsageLedger) -> Self {
        self.ledger = Some(ledger);
        self
    }

    pub fn circuit_breaker(mut self, failure_threshold: u32, cooldown: Duration) -> Self {
        self.circuit_failure_threshold = failure_threshold;
        self.circuit_cooldown = cooldown;
        self
    }

    /// Optional per-call completion token cap applied across all routes (when unset or higher).
    pub fn max_completion_tokens(mut self, cap: Option<u64>) -> Self {
        self.max_completion_tokens = cap;
        self
    }

    pub fn on_fallback(mut self, callback: FallbackEventCallback) -> Self {
        self.on_fallback = Some(callback);
        self
    }

    pub fn build(self) -> GatewayResult<LlmGateway> {
        let mut entries = Vec::with_capacity(self.configs.len() + self.custom_backends.len());
        for cfg in self.configs {
            let enabled = cfg.enabled;
            let pricing_override = cfg.pricing;
            let backend = instantiate_backend(cfg, self.retry_policy, self.web_transport.as_ref())?;
            entries.push(RouteEntry::new(backend, pricing_override, enabled, true));
        }
        for (backend, pricing_override, enabled) in self.custom_backends {
            entries.push(RouteEntry::new(backend, pricing_override, enabled, true));
        }

        let mut gw = assemble_gateway(
            entries,
            self.primary_route.as_deref(),
            &self.fallback_routes,
            self.retry_policy,
            self.fallback_policy,
            self.pricing,
            self.ledger.unwrap_or_default(),
            self.circuit_failure_threshold,
            self.circuit_cooldown,
            self.on_fallback,
        )?;
        gw.max_completion_tokens = self.max_completion_tokens;
        Ok(gw)
    }
}

pub struct LlmGateway {
    routes: Vec<RouteEntry>,
    retry_policy: RetryPolicy,
    fallback_policy: FallbackPolicy,
    pricing: PricingCatalog,
    ledger: UsageLedger,
    circuit_failure_threshold: u32,
    circuit_cooldown: Duration,
    max_completion_tokens: Option<u64>,
    last_served_max_output_tokens: AtomicU64,
    on_fallback: Option<FallbackEventCallback>,
    last_served_route: Mutex<Option<ServedRouteInfo>>,
    last_served_by_job: Mutex<HashMap<String, ServedRouteInfo>>,
    last_fallback_event: Mutex<Option<GatewayFallbackEvent>>,
}

impl LlmGateway {
    pub fn builder() -> LlmGatewayBuilder {
        LlmGatewayBuilder::new()
    }

    pub fn from_configs(
        configs: Vec<GatewayProviderConfig>,
        primary_id: Option<&str>,
        fallback_ids: &[String],
        retry: RetryPolicy,
        fallback: FallbackPolicy,
        pricing: PricingCatalog,
    ) -> GatewayResult<Self> {
        let mut entries = Vec::with_capacity(configs.len());
        for cfg in configs {
            let enabled = cfg.enabled;
            let pricing_override = cfg.pricing;
            let backend = instantiate_backend(cfg, retry, None)?;
            entries.push(RouteEntry::new(backend, pricing_override, enabled, true));
        }

        assemble_gateway(
            entries,
            primary_id,
            fallback_ids,
            retry,
            fallback,
            pricing,
            UsageLedger::new(),
            DEFAULT_CIRCUIT_FAILURE_THRESHOLD,
            Duration::from_secs(DEFAULT_CIRCUIT_COOLDOWN_SECS),
            None,
        )
    }

    pub fn max_completion_tokens(&self) -> Option<u64> {
        self.max_completion_tokens
    }

    pub fn last_served_max_output_tokens(&self) -> Option<u64> {
        let v = self.last_served_max_output_tokens.load(Ordering::Relaxed);
        (v > 0).then_some(v)
    }

    pub fn last_served_route(&self) -> Option<ServedRouteInfo> {
        self.last_served_route.lock().ok().and_then(|g| g.clone())
    }

    pub fn last_served_route_for_job(&self, job_id: &str) -> Option<ServedRouteInfo> {
        self.last_served_by_job
            .lock()
            .ok()
            .and_then(|g| g.get(job_id).cloned())
    }

    pub fn last_fallback_event(&self) -> Option<GatewayFallbackEvent> {
        self.last_fallback_event.lock().ok().and_then(|g| g.clone())
    }

    pub fn is_route_circuit_open(&self, route_id: &str) -> bool {
        self.routes
            .iter()
            .find(|r| r.backend.id() == route_id)
            .is_some_and(|r| r.is_circuit_open(self.circuit_cooldown))
    }

    fn route_matches_id_or_alias(
        r: &RouteEntry,
        needle: &str,
        target_web: Option<WebProviderKind>,
    ) -> bool {
        r.backend.id().eq_ignore_ascii_case(needle)
            || r.backend.model_name().eq_ignore_ascii_case(needle)
            || (target_web.is_some()
                && r.backend.kind() == ProviderKind::WebAccount
                && (WebProviderKind::parse(r.backend.id()) == target_web
                    || WebProviderKind::parse(r.backend.model_name()) == target_web))
    }

    /// Resets the circuit breaker for the matching route (or web provider alias).
    /// Intended strictly for explicit manual user login completion, NOT automatic page load/recovery.
    pub fn reset_route_circuit(&self, route_id_or_alias: &str) -> bool {
        let needle = route_id_or_alias.trim();
        if needle.is_empty() {
            return false;
        }
        let target_web = WebProviderKind::parse(needle);
        let mut reset_any = false;
        for r in &self.routes {
            if Self::route_matches_id_or_alias(r, needle, target_web) {
                r.record_success();
                reset_any = true;
            }
        }
        reset_any
    }

    /// Allows a single half-open probe for the matching open route (or web provider alias)
    /// without clearing `consecutive_failures` or `opened_at`. The circuit only resets when
    /// a real stream receives its first non-empty token / completes with non-empty content.
    pub fn allow_route_half_open_probe(&self, route_id_or_alias: &str) -> bool {
        let needle = route_id_or_alias.trim();
        if needle.is_empty() {
            return false;
        }
        let target_web = WebProviderKind::parse(needle);
        let mut allowed_any = false;
        for r in &self.routes {
            if Self::route_matches_id_or_alias(r, needle, target_web) && r.mark_probe_allowed() {
                allowed_any = true;
            }
        }
        allowed_any
    }

    fn emit_fallback_event(&self, event: GatewayFallbackEvent) {
        if let Ok(mut guard) = self.last_fallback_event.lock() {
            *guard = Some(event.clone());
        }
        if let Some(ref cb) = self.on_fallback {
            cb(event);
        }
    }

    pub fn ledger(&self) -> &UsageLedger {
        &self.ledger
    }

    pub fn pricing(&self) -> &PricingCatalog {
        &self.pricing
    }

    pub fn retry_policy(&self) -> RetryPolicy {
        self.retry_policy
    }

    pub fn fallback_policy(&self) -> FallbackPolicy {
        self.fallback_policy
    }

    pub fn route_order(&self) -> Vec<String> {
        self.routes
            .iter()
            .filter(|r| r.enabled)
            .map(|r| r.backend.id().to_string())
            .collect()
    }

    /// Returns the provider kind and concurrency pool key for the primary enabled route.
    /// Distinct `WebAccount` tabs (e.g. `web/chatgpt`, `web/gemini`, `web/claude`, or distinct
    /// multi-account route IDs) yield distinct keys so they can execute in parallel while
    /// same-tab requests serialize.
    pub fn provider_concurrency_key(&self) -> (ProviderKind, String) {
        self.provider_concurrency_key_for_route(None)
    }

    /// Returns the provider kind and concurrency pool key for a specific route (or primary if `None`).
    pub fn provider_concurrency_key_for_route(
        &self,
        route_id: Option<&str>,
    ) -> (ProviderKind, String) {
        let target = route_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|rid| {
                self.routes
                    .iter()
                    .find(|r| r.enabled && r.backend.id().eq_ignore_ascii_case(rid))
            })
            .or_else(|| self.routes.iter().find(|r| r.enabled));

        let Some(entry) = target else {
            return (ProviderKind::OpenAiCompatible, "default".to_string());
        };
        let kind = entry.backend.kind();
        let id_trimmed = entry.backend.id().trim();
        let key = if kind == ProviderKind::WebAccount {
            let web_kind = WebProviderKind::parse(entry.backend.model_name())
                .or_else(|| WebProviderKind::parse(id_trimmed));
            match web_kind {
                Some(wk) => {
                    if !id_trimmed.is_empty() && !id_trimmed.eq_ignore_ascii_case(wk.route_id()) {
                        format!("web:{}:{}", wk.as_str(), id_trimmed.to_ascii_lowercase())
                    } else {
                        format!("web:{}", wk.as_str())
                    }
                }
                None => format!("web:{}", id_trimmed.to_ascii_lowercase()),
            }
        } else {
            format!("{}:{}", kind.as_str(), id_trimmed.to_ascii_lowercase())
        };
        (kind, key)
    }

    pub fn describe_routes(&self) -> Vec<RouteSummary> {
        let mut first_enabled_seen = false;
        self.routes
            .iter()
            .map(|r| {
                let is_primary = if r.enabled && !first_enabled_seen {
                    first_enabled_seen = true;
                    true
                } else {
                    false
                };
                let pricing = r
                    .pricing_override
                    .unwrap_or_else(|| self.pricing.lookup(r.backend.model_name()));
                RouteSummary {
                    id: r.backend.id().to_string(),
                    kind: r.backend.kind(),
                    model: r.backend.model_name().to_string(),
                    is_primary,
                    enabled: r.enabled,
                    input_per_million_usd: pricing.input_per_million_usd,
                    output_per_million_usd: pricing.output_per_million_usd,
                    cache_read_per_million_usd: pricing.cache_read_per_million_usd,
                }
            })
            .collect()
    }

    pub async fn chat_gateway(
        &self,
        req: ChatRequest,
        opts: GatewayRequestOptions,
    ) -> GatewayResult<GatewayChatResponse> {
        self.execute_gateway(req, opts, None).await
    }

    pub async fn chat_stream_gateway(
        &self,
        req: ChatRequest,
        opts: GatewayRequestOptions,
        on_event: Option<StreamEventCallback>,
    ) -> GatewayResult<GatewayChatResponse> {
        self.execute_gateway(req, opts, on_event).await
    }

    pub async fn embed_batch(&self, req: EmbeddingRequest) -> GatewayResult<EmbeddingResponse> {
        self.embed_batch_with_options(req, GatewayRequestOptions::default())
            .await
    }

    pub async fn embed_batch_with_options(
        &self,
        req: EmbeddingRequest,
        opts: GatewayRequestOptions,
    ) -> GatewayResult<EmbeddingResponse> {
        let (candidates, _, skipped_unconfigured, enforce_circuit) =
            self.select_candidates_with_circuit_info(opts.provider_id.as_deref())?;
        let total_candidates = candidates.len();
        let skipped_count = skipped_unconfigured.len();
        let mut attempt_errors = skipped_unconfigured;
        let mut attempts = 0usize;

        let mut pending_req = Some(req);
        for (idx, route) in candidates.into_iter().enumerate() {
            let has_more = idx + 1 < total_candidates;
            let mut probe_guard = if enforce_circuit {
                match route.try_acquire_request(self.circuit_cooldown) {
                    Some(guard) => guard,
                    None => {
                        if has_more || attempts > 0 {
                            attempt_errors.push(format!(
                                "{}: skipped (circuit breaker open or half-open probe in flight)",
                                route.backend.id()
                            ));
                            continue;
                        }
                        HalfOpenProbeGuard::none()
                    }
                }
            } else {
                HalfOpenProbeGuard::none()
            };
            attempts += 1;
            let fallback_used = idx > 0;
            let started = Instant::now();

            let mut effective_req = if has_more {
                pending_req
                    .as_ref()
                    .expect("pending_req present while candidates remain")
                    .clone()
            } else {
                pending_req
                    .take()
                    .expect("pending_req present on final candidate")
            };
            if let Some(ref model_override) = opts.model_override {
                let trimmed = model_override.trim();
                if !trimmed.is_empty() {
                    effective_req.model = trimmed.to_string();
                }
            }
            let effective_model_for_err = effective_req.model.clone();

            let result = scope_healthy_fallback(
                has_more,
                route.backend.embed_batch(effective_req),
            )
            .await;
            let latency_ms = started.elapsed().as_millis() as u64;

            match result {
                Ok(resp) => {
                    route.record_success();
                    probe_guard.disarm();
                    let cost_usd = self.pricing.estimate_cost_for_provider_usd(
                        route.backend.kind(),
                        &resp.model,
                        route.pricing_override,
                        &resp.usage,
                    );

                    self.ledger.record(CallRecord {
                        timestamp: Utc::now(),
                        provider_id: route.backend.id().to_string(),
                        provider_kind: route.backend.kind(),
                        model: resp.model.clone(),
                        prompt_tokens: resp.usage.prompt_tokens,
                        completion_tokens: resp.usage.completion_tokens,
                        cache_read_tokens: resp.usage.cache_read_tokens,
                        cache_write_tokens: resp.usage.cache_write_tokens,
                        cost_usd,
                        cost_label: None,
                        latency_ms,
                        success: true,
                        fallback_used,
                        error: None,
                    });

                    return Ok(resp);
                }
                Err(err) => {
                    let err_msg = err.to_string();
                    let recorded_model = if effective_model_for_err.trim().is_empty() {
                        route.backend.model_name().to_string()
                    } else {
                        effective_model_for_err
                    };

                    self.ledger.record(CallRecord {
                        timestamp: Utc::now(),
                        provider_id: route.backend.id().to_string(),
                        provider_kind: route.backend.kind(),
                        model: recorded_model,
                        prompt_tokens: 0,
                        completion_tokens: 0,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        cost_usd: 0.0,
                        cost_label: None,
                        latency_ms,
                        success: false,
                        fallback_used,
                        error: Some(err_msg.clone()),
                    });

                    attempt_errors.push(format!("{}: {}", route.backend.id(), err_msg));

                    if self.should_fallback(&err) {
                        route.record_failure(self.circuit_failure_threshold, self.circuit_cooldown);
                    } else {
                        route.release_half_open();
                    }
                    probe_guard.disarm();

                    if !self.should_fallback(&err) {
                        if attempts <= 1 {
                            return Err(err);
                        }
                        return Err(GatewayError::NoHealthyProvider {
                            attempts: attempt_errors,
                        });
                    }
                    if !has_more {
                        if attempts <= 1 && skipped_count == 0 {
                            return Err(err);
                        }
                        return Err(GatewayError::NoHealthyProvider {
                            attempts: attempt_errors,
                        });
                    }

                    tracing::warn!(
                        provider = %route.backend.id(),
                        error = %err_msg,
                        "gateway embed_batch falling back to next route"
                    );
                }
            }
        }

        Err(GatewayError::NoHealthyProvider {
            attempts: attempt_errors,
        })
    }

    async fn execute_gateway(
        &self,
        req: ChatRequest,
        opts: GatewayRequestOptions,
        on_event: Option<StreamEventCallback>,
    ) -> GatewayResult<GatewayChatResponse> {
        let (candidates, skipped_primary_circuit, skipped_unconfigured, enforce_circuit) =
            self.select_candidates_with_circuit_info(opts.provider_id.as_deref())?;
        let requested_route = opts
            .provider_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| skipped_primary_circuit.as_ref().map(|(id, _, _, _)| id.clone()))
            .or_else(|| candidates.first().map(|r| r.backend.id().to_string()))
            .unwrap_or_else(|| "default".to_string());
        let total_candidates = candidates.len();
        let skipped_count = skipped_unconfigured.len();
        let mut attempt_errors = skipped_unconfigured;
        let mut attempts = 0usize;
        let mut pending_fallback_origin: Option<(
            String,
            ProviderKind,
            String,
            String,
            bool,
            u64,
        )> = skipped_primary_circuit.map(|(id, kind, model, rem_secs)| {
            (
                id.clone(),
                kind,
                model,
                format!("circuit breaker open for `{id}` ({rem_secs}s cooldown remaining)"),
                true,
                0,
            )
        });

        let mut pending_req = Some(req);
        for (idx, route) in candidates.into_iter().enumerate() {
            let has_more = idx + 1 < total_candidates;
            let mut probe_guard = if enforce_circuit {
                match route.try_acquire_request(self.circuit_cooldown) {
                    Some(guard) => guard,
                    None => {
                        if has_more || attempts > 0 {
                            attempt_errors.push(format!(
                                "{}: skipped (circuit breaker open or half-open probe in flight)",
                                route.backend.id()
                            ));
                            continue;
                        }
                        HalfOpenProbeGuard::none()
                    }
                }
            } else {
                HalfOpenProbeGuard::none()
            };
            attempts += 1;
            let fallback_used = idx > 0 || pending_fallback_origin.is_some();
            let started = Instant::now();

            let mut attempt_req = if has_more {
                match pending_req.as_ref() {
                    Some(r) => r.clone(),
                    None => break,
                }
            } else {
                match pending_req.take() {
                    Some(r) => r,
                    None => break,
                }
            };
            let attempt_effective_provider = route.backend.id().to_string();
            let attempt_effective_model = opts
                .model_override
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| route.backend.model_name())
                .to_string();
            append_runtime_model_identity(
                &mut attempt_req,
                &attempt_effective_provider,
                &attempt_effective_model,
            );

            let (deferred_terminal_events, emitted_content_or_tool) =
                if has_more && on_event.is_some() {
                    (
                        Some(Arc::new(Mutex::new(Vec::new()))),
                        Some(Arc::new(AtomicBool::new(false))),
                    )
                } else {
                    (None, None)
                };

            let mut attempt_opts = opts.clone();
            if let Some(cap) = self.max_completion_tokens {
                attempt_opts.max_output_tokens = Some(
                    attempt_opts
                        .max_output_tokens
                        .map_or(cap, |existing| existing.min(cap)),
                );
            }
            let result = scope_healthy_fallback(has_more, async {
                match (&on_event, &deferred_terminal_events, &emitted_content_or_tool) {
                    (Some(cb), Some(deferred), Some(emitted)) => {
                        let cb_inner = Arc::clone(cb);
                        let deferred_inner = Arc::clone(deferred);
                        let emitted_flag = Arc::clone(emitted);
                        let wrapped: StreamEventCallback = Arc::new(move |ev: StreamEvent| {
                            match ev {
                                StreamEvent::Usage(_) | StreamEvent::Done { .. } => {
                                    if let Ok(mut guard) = deferred_inner.lock() {
                                        guard.push(ev);
                                    }
                                }
                                StreamEvent::TextDelta(ref s) => {
                                    if !s.is_empty() {
                                        emitted_flag.store(true, Ordering::SeqCst);
                                    }
                                    cb_inner(ev);
                                }
                                StreamEvent::ToolCallDelta { .. } => {
                                    emitted_flag.store(true, Ordering::SeqCst);
                                    cb_inner(ev);
                                }
                            }
                        });
                        route
                            .backend
                            .chat_stream_normalized(attempt_req, &attempt_opts, Some(wrapped))
                            .await
                    }
                    (Some(cb), _, _) => {
                        route
                            .backend
                            .chat_stream_normalized(attempt_req, &attempt_opts, Some(Arc::clone(cb)))
                            .await
                    }
                    (None, _, _) => {
                        route
                            .backend
                            .chat_normalized(attempt_req, &attempt_opts)
                            .await
                    }
                }
            })
            .await;

            let latency_ms = started.elapsed().as_millis() as u64;
            let already_streamed = emitted_content_or_tool
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::SeqCst));

            match result {
                Ok(norm) => {
                    let is_web_account = route.backend.kind() == ProviderKind::WebAccount;
                    let cost_usd = if is_web_account {
                        0.0
                    } else {
                        self.pricing.estimate_cost_for_provider_usd(
                            route.backend.kind(),
                            &norm.model,
                            route.pricing_override,
                            &norm.usage,
                        )
                    };
                    let cost_label = if is_web_account {
                        Some(WEB_SUBSCRIPTION_COST_LABEL.to_string())
                    } else {
                        None
                    };
                    let is_empty_reply =
                        norm.content.trim().is_empty() && norm.tool_calls.is_empty();
                    let is_empty_length_exhaustion = is_empty_reply
                        && norm
                            .finish_reason
                            .as_deref()
                            .is_some_and(|fr| fr.eq_ignore_ascii_case("length"));

                    if is_empty_reply && has_more && !already_streamed {
                        let threshold = if is_empty_length_exhaustion
                            && norm.usage.completion_tokens >= EMPTY_LENGTH_CIRCUIT_OPEN_TOKENS
                        {
                            1
                        } else {
                            self.circuit_failure_threshold
                        };
                        let circuit_opened = route.record_failure(threshold, self.circuit_cooldown);
                        probe_guard.disarm();
                        let empty_err = if is_empty_length_exhaustion {
                            format!(
                                "empty assistant reply after length/reasoning exhaustion (finish_reason=length, completion_tokens={})",
                                norm.usage.completion_tokens
                            )
                        } else {
                            "empty assistant reply (no content and no tool calls)".to_string()
                        };
                        self.ledger.record(CallRecord {
                            timestamp: Utc::now(),
                            provider_id: route.backend.id().to_string(),
                            provider_kind: route.backend.kind(),
                            model: norm.model.clone(),
                            prompt_tokens: norm.usage.prompt_tokens,
                            completion_tokens: norm.usage.completion_tokens,
                            cache_read_tokens: norm.usage.cache_read_tokens,
                            cache_write_tokens: norm.usage.cache_write_tokens,
                            cost_usd,
                            cost_label: cost_label.clone(),
                            latency_ms,
                            success: false,
                            fallback_used,
                            error: Some(empty_err.clone()),
                        });
                        attempt_errors.push(format!("{}: {}", route.backend.id(), empty_err));
                        if pending_fallback_origin.is_none() {
                            pending_fallback_origin = Some((
                                route.backend.id().to_string(),
                                route.backend.kind(),
                                norm.model.clone(),
                                empty_err.clone(),
                                circuit_opened,
                                latency_ms,
                            ));
                        }
                        tracing::warn!(
                            provider = %route.backend.id(),
                            model = %norm.model,
                            finish_reason = ?norm.finish_reason,
                            completion_tokens = norm.usage.completion_tokens,
                            latency_ms,
                            circuit_opened,
                            "gateway route returned empty assistant reply; falling back to next route"
                        );
                        continue;
                    }

                    if is_empty_reply && !already_streamed {
                        if is_empty_length_exhaustion {
                            tracing::warn!(
                                provider = %route.backend.id(),
                                model = %norm.model,
                                finish_reason = "length",
                                completion_tokens = norm.usage.completion_tokens,
                                latency_ms,
                                "gateway route returned empty assistant reply after length exhaustion with no fallback route left"
                            );
                        }
                        route.release_half_open();
                    } else {
                        route.record_success();
                    }
                    probe_guard.disarm();
                    self.last_served_max_output_tokens.store(
                        route.backend.effective_max_output_tokens().unwrap_or(0),
                        Ordering::Relaxed,
                    );

                    let active_job_id = current_scoped_job_id();
                    let fallback_reason = if let Some((
                        from_route_id,
                        from_provider_kind,
                        from_model,
                        reason,
                        circuit_opened,
                        from_latency_ms,
                    )) = pending_fallback_origin.take()
                    {
                        tracing::warn!(
                            job_id = ?active_job_id,
                            from_route = %from_route_id,
                            from_model = %from_model,
                            to_route = %route.backend.id(),
                            to_model = %norm.model,
                            reason = %reason,
                            circuit_opened,
                            from_latency_ms,
                            "gateway request served by fallback route"
                        );
                        self.emit_fallback_event(GatewayFallbackEvent {
                            job_id: active_job_id.clone(),
                            from_route_id,
                            from_provider_kind,
                            from_model,
                            to_route_id: route.backend.id().to_string(),
                            to_provider_kind: route.backend.kind(),
                            to_model: norm.model.clone(),
                            reason: reason.clone(),
                            circuit_opened,
                            latency_ms: from_latency_ms,
                            timestamp: Utc::now().to_rfc3339(),
                        });
                        Some(reason)
                    } else {
                        None
                    };

                    let effective_provider = route.backend.id().to_string();
                    let effective_model = if norm.model.trim().is_empty() {
                        attempt_effective_model.clone()
                    } else {
                        norm.model.clone()
                    };
                    let served_info = ServedRouteInfo {
                        job_id: active_job_id.clone(),
                        route_id: effective_provider.clone(),
                        requested_route: requested_route.clone(),
                        effective_provider: effective_provider.clone(),
                        provider_kind: route.backend.kind(),
                        model: effective_model.clone(),
                        fallback_used,
                        fallback_reason: fallback_reason.clone(),
                        latency_ms,
                        timestamp: Utc::now().to_rfc3339(),
                    };
                    if let Ok(mut guard) = self.last_served_route.lock() {
                        *guard = Some(served_info.clone());
                    }
                    if let Some(jid) = active_job_id
                        && let Ok(mut by_job) = self.last_served_by_job.lock()
                    {
                        if by_job.len() >= MAX_TRACKED_JOB_SERVED_ROUTES
                            && !by_job.contains_key(&jid)
                            && let Some(victim) = by_job.keys().next().cloned()
                        {
                            by_job.remove(&victim);
                        }
                        by_job.insert(jid, served_info);
                    }

                    if let (Some(cb), Some(deferred)) = (&on_event, &deferred_terminal_events)
                        && let Ok(mut guard) = deferred.lock()
                    {
                        for ev in guard.drain(..) {
                            cb(ev);
                        }
                    }

                    self.ledger.record(CallRecord {
                        timestamp: Utc::now(),
                        provider_id: route.backend.id().to_string(),
                        provider_kind: route.backend.kind(),
                        model: norm.model.clone(),
                        prompt_tokens: norm.usage.prompt_tokens,
                        completion_tokens: norm.usage.completion_tokens,
                        cache_read_tokens: norm.usage.cache_read_tokens,
                        cache_write_tokens: norm.usage.cache_write_tokens,
                        cost_usd,
                        cost_label: cost_label.clone(),
                        latency_ms,
                        success: true,
                        fallback_used,
                        error: None,
                    });

                    return Ok(GatewayChatResponse {
                        response: ChatResponse {
                            content: norm.content,
                            tool_calls: norm.tool_calls,
                            usage: norm.usage.to_token_usage(),
                        },
                        usage: norm.usage,
                        provider_id: effective_provider.clone(),
                        provider_kind: route.backend.kind(),
                        model: effective_model.clone(),
                        effective_provider,
                        effective_model,
                        requested_route: requested_route.clone(),
                        fallback_reason,
                        finish_reason: norm.finish_reason,
                        cost_usd,
                        cost_label,
                        latency_ms,
                        attempts,
                        fallback_used,
                    });
                }
                Err(err) => {
                    let err_msg = err.to_string();
                    self.ledger.record(CallRecord {
                        timestamp: Utc::now(),
                        provider_id: route.backend.id().to_string(),
                        provider_kind: route.backend.kind(),
                        model: opts
                            .model_override
                            .as_deref()
                            .unwrap_or_else(|| route.backend.model_name())
                            .to_string(),
                        prompt_tokens: 0,
                        completion_tokens: 0,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        cost_usd: 0.0,
                        cost_label: if route.backend.kind() == ProviderKind::WebAccount {
                            Some(WEB_SUBSCRIPTION_COST_LABEL.to_string())
                        } else {
                            None
                        },
                        latency_ms,
                        success: false,
                        fallback_used,
                        error: Some(err_msg.clone()),
                    });

                    attempt_errors.push(format!("{}: {}", route.backend.id(), err_msg));

                    let circuit_opened = if self.should_fallback(&err) {
                        route.record_failure(self.circuit_failure_threshold, self.circuit_cooldown)
                    } else {
                        route.release_half_open();
                        false
                    };
                    probe_guard.disarm();

                    if already_streamed {
                        tracing::warn!(
                            provider = %route.backend.id(),
                            error = %err_msg,
                            "streaming route failed after emitting deltas; aborting fallback to avoid stream corruption"
                        );
                        if attempts <= 1 {
                            return Err(err);
                        }
                        return Err(GatewayError::NoHealthyProvider {
                            attempts: attempt_errors,
                        });
                    }

                    if !self.should_fallback(&err) {
                        if attempts <= 1 {
                            return Err(err);
                        }
                        return Err(GatewayError::NoHealthyProvider {
                            attempts: attempt_errors,
                        });
                    }
                    if !has_more {
                        if attempts <= 1 && skipped_count == 0 {
                            return Err(err);
                        }
                        return Err(GatewayError::NoHealthyProvider {
                            attempts: attempt_errors,
                        });
                    }

                    if pending_fallback_origin.is_none() {
                        pending_fallback_origin = Some((
                            route.backend.id().to_string(),
                            route.backend.kind(),
                            opts.model_override
                                .as_deref()
                                .unwrap_or_else(|| route.backend.model_name())
                                .to_string(),
                            err_msg.clone(),
                            circuit_opened,
                            latency_ms,
                        ));
                    }

                    tracing::warn!(
                        provider = %route.backend.id(),
                        error = %err_msg,
                        circuit_opened,
                        latency_ms,
                        "gateway falling back to next route"
                    );
                }
            }
        }

        Err(GatewayError::NoHealthyProvider {
            attempts: attempt_errors,
        })
    }

    #[allow(clippy::type_complexity)]
    fn select_candidates_with_circuit_info(
        &self,
        pinned_provider: Option<&str>,
    ) -> GatewayResult<(
        Vec<&RouteEntry>,
        Option<(String, ProviderKind, String, u64)>,
        Vec<String>,
        bool,
    )> {
        if let Some(target) = pinned_provider.map(str::trim).filter(|s| !s.is_empty()) {
            let route = self
                .routes
                .iter()
                .find(|r| r.enabled && r.backend.id() == target)
                .ok_or_else(|| GatewayError::ProviderNotFound(target.to_string()))?;
            return Ok((vec![route], None, Vec::new(), false));
        }

        let enabled: Vec<&RouteEntry> = self
            .routes
            .iter()
            .filter(|r| r.enabled && r.in_active_chain)
            .collect();
        if enabled.is_empty() {
            return Err(GatewayError::NoHealthyProvider {
                attempts: vec!["no enabled providers configured".to_string()],
            });
        }

        let mut skipped_unconfigured = Vec::new();
        let configured: Vec<&RouteEntry> = enabled
            .iter()
            .copied()
            .filter(|r| {
                if r.backend.is_configured() {
                    true
                } else {
                    skipped_unconfigured
                        .push(format!("{}: skipped (missing API key)", r.backend.id()));
                    false
                }
            })
            .collect();

        // If every enabled route is unconfigured, preserve them so the caller sees an explicit
        // MissingApiKey error instead of an empty candidate list.
        let active = if configured.is_empty() {
            skipped_unconfigured.clear();
            enabled
        } else {
            configured
        };

        if active.len() == 1 {
            return Ok((vec![active[0]], None, skipped_unconfigured, false));
        }

        let primary_open_info = active.first().and_then(|primary| {
            primary
                .remaining_circuit_cooldown_secs(self.circuit_cooldown)
                .map(|rem| {
                    (
                        primary.backend.id().to_string(),
                        primary.backend.kind(),
                        primary.backend.model_name().to_string(),
                        rem,
                    )
                })
        });

        let available: Vec<&RouteEntry> = active
            .iter()
            .copied()
            .filter(|r| r.can_attempt_request(self.circuit_cooldown))
            .collect();
        if available.is_empty() {
            return Ok((active, None, skipped_unconfigured, false));
        }
        let skipped_primary = match (&primary_open_info, available.first()) {
            (Some((pid, _, _, _)), Some(first_avail)) if first_avail.backend.id() != pid => {
                primary_open_info
            }
            _ => None,
        };
        Ok((available, skipped_primary, skipped_unconfigured, true))
    }

    fn should_fallback(&self, err: &GatewayError) -> bool {
        match err {
            GatewayError::Api { status, body, .. } => self.should_fallback_status(*status, body),
            GatewayError::PayloadTooLarge { .. } => self.fallback_policy.fallback_on_context_length,
            GatewayError::Http(req_err) => {
                if req_err.is_timeout() {
                    self.fallback_policy.fallback_on_timeout
                } else {
                    self.fallback_policy.fallback_on_transport_error
                }
            }
            GatewayError::Upstream(llm_err) => match llm_err {
                LlmError::Api { status, body } => self.should_fallback_status(*status, body),
                LlmError::PayloadTooLarge { .. } => self.fallback_policy.fallback_on_context_length,
                LlmError::Json(_) => self.fallback_policy.fallback_on_server_error,
                LlmError::Http(req_err) => {
                    if req_err.is_timeout() {
                        self.fallback_policy.fallback_on_timeout
                    } else {
                        self.fallback_policy.fallback_on_transport_error
                    }
                }
                _ => false,
            },
            GatewayError::RateLimited { .. } => self.fallback_policy.fallback_on_rate_limit,
            GatewayError::AuthenticationRequired { .. } => {
                self.fallback_policy.fallback_on_auth_required
            }
            GatewayError::Timeout { .. } | GatewayError::TimeoutDetail { .. } => {
                self.fallback_policy.fallback_on_timeout
            }
            GatewayError::Json(_) => self.fallback_policy.fallback_on_server_error,
            GatewayError::UnsupportedOperation { .. } => true,
            GatewayError::MissingApiKey { .. }
            | GatewayError::NoHealthyProvider { .. }
            | GatewayError::ProviderNotFound(_)
            | GatewayError::InvalidConfig(_) => false,
        }
    }

    fn should_fallback_status(&self, status: u16, body: &str) -> bool {
        match status {
            401 | 403 => self.fallback_policy.fallback_on_auth_required,
            402 | 404 => {
                self.fallback_policy.fallback_on_server_error
                    || self.fallback_policy.fallback_on_auth_required
            }
            429 => self.fallback_policy.fallback_on_rate_limit,
            408 => self.fallback_policy.fallback_on_timeout,
            504 => self.fallback_policy.fallback_on_timeout || self.fallback_policy.fallback_on_server_error,
            500..=599 => self.fallback_policy.fallback_on_server_error,
            400 | 413 | 422 => {
                if is_context_length_status_and_body(status, body) {
                    self.fallback_policy.fallback_on_context_length
                } else {
                    false
                }
            }
            _ => false,
        }
    }
}

#[async_trait]
impl LlmProvider for LlmGateway {
    fn model_name(&self) -> &str {
        self.routes
            .iter()
            .find(|r| r.enabled)
            .or_else(|| self.routes.first())
            .map(|r| r.backend.model_name())
            .unwrap_or("gateway")
    }

    fn max_output_tokens(&self) -> Option<u64> {
        let last = self.last_served_max_output_tokens.load(Ordering::Relaxed);
        if last > 0 {
            return Some(last);
        }
        self.routes
            .iter()
            .find(|r| r.enabled && r.in_active_chain)
            .or_else(|| self.routes.iter().find(|r| r.enabled))
            .or_else(|| self.routes.first())
            .and_then(|r| r.backend.effective_max_output_tokens())
    }

    async fn chat(&self, req: ChatRequest) -> agent_llm::Result<ChatResponse> {
        self.chat_gateway(req, GatewayRequestOptions::default())
            .await
            .map(|r| r.response)
            .map_err(LlmError::from)
    }

    async fn chat_with_meta(
        &self,
        req: ChatRequest,
    ) -> agent_llm::Result<(ChatResponse, Option<String>)> {
        let gw_resp = self
            .chat_gateway(req, GatewayRequestOptions::default())
            .await
            .map_err(LlmError::from)?;
        Ok((gw_resp.response, gw_resp.finish_reason))
    }

    async fn chat_stream(
        &self,
        req: ChatRequest,
        on_chunk: Option<StreamChunkCallback>,
    ) -> agent_llm::Result<ChatResponse> {
        let (resp, _) = self.chat_stream_with_meta(req, on_chunk).await?;
        Ok(resp)
    }

    async fn chat_stream_with_meta(
        &self,
        req: ChatRequest,
        on_chunk: Option<StreamChunkCallback>,
    ) -> agent_llm::Result<(ChatResponse, Option<String>)> {
        let on_event: Option<StreamEventCallback> = on_chunk.map(|cb| {
            Arc::new(move |ev: StreamEvent| {
                if let StreamEvent::TextDelta(delta) = ev {
                    cb(&delta);
                }
            }) as StreamEventCallback
        });

        let gw_resp = self
            .chat_stream_gateway(req, GatewayRequestOptions::default(), on_event)
            .await
            .map_err(LlmError::from)?;
        Ok((gw_resp.response, gw_resp.finish_reason))
    }
}

fn instantiate_backend(
    cfg: GatewayProviderConfig,
    retry: RetryPolicy,
    web_transport: Option<&Arc<dyn WebSessionTransport>>,
) -> GatewayResult<Arc<dyn GatewayBackend>> {
    match cfg.kind {
        ProviderKind::OpenAiCompatible => {
            Ok(Arc::new(OpenAiGatewayProvider::from_config(cfg, retry)?))
        }
        ProviderKind::Anthropic => Ok(Arc::new(AnthropicProvider::from_config(cfg, retry)?)),
        ProviderKind::Gemini => Ok(Arc::new(GeminiProvider::from_config(cfg, retry)?)),
        ProviderKind::LocalBridge | ProviderKind::Ollama => {
            Ok(Arc::new(LocalBridgeProvider::from_config(cfg, retry)?))
        }
        ProviderKind::WebAccount => {
            let transport = web_transport.ok_or_else(|| {
                GatewayError::InvalidConfig(format!(
                    "web session transport not configured for web route `{}`",
                    cfg.id
                ))
            })?;
            let web_kind = WebProviderKind::parse(&cfg.model)
                .or_else(|| WebProviderKind::parse(&cfg.id))
                .ok_or_else(|| {
                    GatewayError::InvalidConfig(format!(
                        "cannot determine WebProviderKind from model `{}` or route id `{}`",
                        cfg.model, cfg.id
                    ))
                })?;
            let model = if cfg.model.trim().is_empty() {
                web_kind.model_alias().to_string()
            } else {
                cfg.model
            };
            let id = if cfg.id.trim().is_empty() {
                web_kind.route_id().to_string()
            } else {
                cfg.id
            };
            Ok(Arc::new(
                WebAccountProvider::new(web_kind, Arc::clone(transport))
                    .with_id_and_model(id, model)
                    .with_timeout_secs(cfg.timeout_secs),
            ))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn assemble_gateway(
    entries: Vec<RouteEntry>,
    primary_id: Option<&str>,
    fallback_ids: &[String],
    retry_policy: RetryPolicy,
    fallback_policy: FallbackPolicy,
    pricing: PricingCatalog,
    ledger: UsageLedger,
    circuit_failure_threshold: u32,
    circuit_cooldown: Duration,
    on_fallback: Option<FallbackEventCallback>,
) -> GatewayResult<LlmGateway> {
    if entries.is_empty() {
        return Err(GatewayError::InvalidConfig(
            "gateway requires at least one provider route".to_string(),
        ));
    }

    let mut seen_ids = HashSet::new();
    for entry in &entries {
        let id = entry.backend.id().trim();
        if id.is_empty() {
            return Err(GatewayError::InvalidConfig(
                "gateway route id cannot be empty".to_string(),
            ));
        }
        if !seen_ids.insert(id.to_string()) {
            return Err(GatewayError::InvalidConfig(format!(
                "duplicate gateway route id `{id}`"
            )));
        }
    }

    let mut remaining: Vec<Option<RouteEntry>> = entries.into_iter().map(Some).collect();
    let mut ordered = Vec::with_capacity(remaining.len());

    if let Some(pid) = primary_id.map(str::trim).filter(|s| !s.is_empty()) {
        let pos = remaining
            .iter()
            .position(|opt| opt.as_ref().is_some_and(|e| e.backend.id() == pid))
            .ok_or_else(|| GatewayError::ProviderNotFound(pid.to_string()))?;
        if let Some(entry) = remaining[pos].take() {
            if !entry.enabled {
                return Err(GatewayError::InvalidConfig(format!(
                    "primary route `{pid}` is disabled"
                )));
            }
            ordered.push(entry);
        }
    } else if let Some(pos) = remaining
        .iter()
        .position(|opt| opt.as_ref().is_some_and(|e| e.enabled))
        && let Some(entry) = remaining[pos].take()
    {
        ordered.push(entry);
    }

    for fid in fallback_ids {
        let trimmed = fid.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(pos) = remaining
            .iter()
            .position(|opt| opt.as_ref().is_some_and(|e| e.backend.id() == trimmed))
        {
            if let Some(entry) = remaining[pos].take() {
                ordered.push(entry);
            }
        } else if !ordered.iter().any(|e| e.backend.id() == trimmed) {
            return Err(GatewayError::ProviderNotFound(trimmed.to_string()));
        }
    }

    let explicit_chain = primary_id.is_some_and(|s| !s.trim().is_empty())
        || fallback_ids.iter().any(|s| !s.trim().is_empty());

    for mut item in remaining.into_iter().flatten() {
        if explicit_chain {
            // Aux routes (e.g., dedicated vision/embedding routes) remain
            // registered for explicit pinned routing and UI inspection, but
            // do not participate in automatic fallback unless listed.
            item.in_active_chain = false;
        }
        ordered.push(item);
    }

    if !ordered.iter().any(|r| r.enabled && r.in_active_chain) {
        return Err(GatewayError::InvalidConfig(
            "gateway requires at least one enabled provider route".to_string(),
        ));
    }

    Ok(LlmGateway {
        routes: ordered,
        retry_policy,
        fallback_policy,
        pricing,
        ledger,
        circuit_failure_threshold,
        circuit_cooldown,
        last_served_max_output_tokens: AtomicU64::new(0),
        max_completion_tokens: None,
        on_fallback,
        last_served_route: Mutex::new(None),
        last_served_by_job: Mutex::new(HashMap::new()),
        last_fallback_event: Mutex::new(None),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::NormalizedChatResponse;
    use agent_types::Message;
    use std::sync::Mutex;

    struct FakeBackend {
        id: String,
        kind: ProviderKind,
        model: String,
        outcomes: Mutex<Vec<GatewayResult<NormalizedChatResponse>>>,
    }

    impl FakeBackend {
        fn new(
            id: &str,
            kind: ProviderKind,
            model: &str,
            outcomes: Vec<GatewayResult<NormalizedChatResponse>>,
        ) -> Arc<Self> {
            Arc::new(Self {
                id: id.to_string(),
                kind,
                model: model.to_string(),
                outcomes: Mutex::new(outcomes),
            })
        }
    }

    #[async_trait]
    impl GatewayBackend for FakeBackend {
        fn id(&self) -> &str {
            &self.id
        }
        fn kind(&self) -> ProviderKind {
            self.kind
        }
        fn model_name(&self) -> &str {
            &self.model
        }
        async fn chat_normalized(
            &self,
            _req: ChatRequest,
            _opts: &GatewayRequestOptions,
        ) -> GatewayResult<NormalizedChatResponse> {
            let mut guard = self.outcomes.lock().unwrap();
            if guard.is_empty() {
                return Err(GatewayError::InvalidConfig("no fake outcome".into()));
            }
            guard.remove(0)
        }
        async fn chat_stream_normalized(
            &self,
            req: ChatRequest,
            opts: &GatewayRequestOptions,
            on_event: Option<StreamEventCallback>,
        ) -> GatewayResult<NormalizedChatResponse> {
            let resp = self.chat_normalized(req, opts).await?;
            if let Some(cb) = on_event {
                if !resp.content.is_empty() {
                    cb(StreamEvent::TextDelta(resp.content.clone()));
                }
                cb(StreamEvent::Usage(resp.usage));
                cb(StreamEvent::Done {
                    finish_reason: resp.finish_reason.clone(),
                });
            }
            Ok(resp)
        }
    }

    #[tokio::test]
    async fn gateway_falls_back_on_503_records_ledger_and_costs() {
        let primary = FakeBackend::new(
            "anthropic-main",
            ProviderKind::Anthropic,
            "claude-sonnet-4",
            vec![Err(GatewayError::Api {
                provider: "anthropic-main".into(),
                status: 503,
                body: "overloaded".into(),
            })],
        );
        let fallback = FakeBackend::new(
            "openai-backup",
            ProviderKind::OpenAiCompatible,
            "gpt-4o-mini",
            vec![Ok(NormalizedChatResponse {
                content: "recovered ok".to_string(),
                tool_calls: Vec::new(),
                usage: crate::types::UsageStats {
                    prompt_tokens: 1_000_000,
                    completion_tokens: 1_000_000,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                },
                finish_reason: Some("stop".to_string()),
                model: "gpt-4o-mini".to_string(),
            })],
        );

        let gw = LlmGateway::builder()
            .add_backend(fallback, None)
            .add_backend(primary, None)
            .primary_route("anthropic-main")
            .fallback_routes(vec!["openai-backup".to_string()])
            .build()
            .unwrap();

        assert_eq!(gw.route_order(), vec!["anthropic-main", "openai-backup"]);
        let resp = gw
            .chat_gateway(
                ChatRequest {
                    messages: vec![Message::user("hello")],
                    tools: Vec::new(),
                },
                GatewayRequestOptions::default(),
            )
            .await
            .unwrap();

        assert_eq!(resp.provider_id, "openai-backup");
        assert!(resp.fallback_used);
        assert_eq!(resp.attempts, 2);
        assert!((resp.cost_usd - 0.75).abs() < 1e-9);

        let snap = gw.ledger().snapshot();
        assert_eq!(snap.total_calls, 2);
        assert_eq!(snap.failed_calls, 1);
        assert_eq!(snap.successful_calls, 1);
        assert_eq!(snap.fallback_calls, 1);
    }

    #[tokio::test]
    async fn gateway_fast_fails_on_400_and_context_length_respects_policy() {
        let primary = FakeBackend::new(
            "primary",
            ProviderKind::OpenAiCompatible,
            "gpt-4o",
            vec![
                Err(GatewayError::Api {
                    provider: "primary".into(),
                    status: 400,
                    body: "invalid schema".into(),
                }),
                Err(GatewayError::Api {
                    provider: "primary".into(),
                    status: 400,
                    body: "maximum context length exceeded".into(),
                }),
            ],
        );
        let backup = FakeBackend::new(
            "backup",
            ProviderKind::OpenAiCompatible,
            "gpt-4o-mini",
            vec![Ok(NormalizedChatResponse {
                content: "ok".into(),
                tool_calls: Vec::new(),
                usage: Default::default(),
                finish_reason: Some("stop".into()),
                model: "gpt-4o-mini".into(),
            })],
        );

        let gw = LlmGateway::builder()
            .add_backend(primary, None)
            .add_backend(backup, None)
            .build()
            .unwrap();

        // 400 invalid schema should fast-fail without calling backup
        let err1 = gw
            .chat_gateway(
                ChatRequest {
                    messages: vec![Message::user("a")],
                    tools: Vec::new(),
                },
                GatewayRequestOptions::default(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err1, GatewayError::Api { status: 400, .. }));

        // 400 context length with default fallback_on_context_length = false should also fast-fail
        let err2 = gw
            .chat_gateway(
                ChatRequest {
                    messages: vec![Message::user("b")],
                    tools: Vec::new(),
                },
                GatewayRequestOptions::default(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err2, GatewayError::Api { status: 400, .. }));
        assert_eq!(gw.ledger().snapshot().by_provider.get("backup").map(|s| s.calls).unwrap_or(0), 0);
    }

    #[test]
    fn gateway_max_output_tokens_reflects_active_primary_route_cap() {
        let mut reasoning_cfg = GatewayProviderConfig::new(
            "ollama-primary",
            ProviderKind::Ollama,
            "http://127.0.0.1:11434",
            "deepseek-v4.1-flash",
        );
        let gw_default = LlmGateway::builder()
            .add_provider(reasoning_cfg.clone())
            .build()
            .unwrap();
        assert_eq!(gw_default.max_output_tokens(), Some(32_768));

        reasoning_cfg.max_output_tokens = Some(4_096);
        let gw_capped = LlmGateway::builder()
            .add_provider(reasoning_cfg)
            .build()
            .unwrap();
        assert_eq!(gw_capped.max_output_tokens(), Some(4_096));

        let saturated_resp = ChatResponse {
            content: String::new(),
            tool_calls: Vec::new(),
            usage: agent_llm::TokenUsage {
                prompt_tokens: 100,
                completion_tokens: 4_096,
            },
        };
        assert!(agent_llm::is_thinking_saturated(
            &saturated_resp,
            gw_capped.max_output_tokens()
        ));
    }

    #[tokio::test]
    async fn gateway_falls_back_when_primary_returns_empty_http_200_reply() {
        let primary = FakeBackend::new(
            "ollama-primary",
            ProviderKind::Ollama,
            "deepseek-v4.1-flash",
            vec![
                Ok(NormalizedChatResponse {
                    content: "   ".to_string(),
                    tool_calls: Vec::new(),
                    usage: crate::types::UsageStats {
                        prompt_tokens: 200,
                        completion_tokens: 8_192,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                    },
                    finish_reason: Some("length".to_string()),
                    model: "deepseek-v4.1-flash".to_string(),
                }),
                Ok(NormalizedChatResponse {
                    content: String::new(),
                    tool_calls: Vec::new(),
                    usage: crate::types::UsageStats {
                        prompt_tokens: 200,
                        completion_tokens: 8_192,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                    },
                    finish_reason: Some("length".to_string()),
                    model: "deepseek-v4.1-flash".to_string(),
                }),
            ],
        );
        let fallback = FakeBackend::new(
            "ollama-fallback",
            ProviderKind::Ollama,
            "gpt-oss:120b",
            vec![
                Ok(NormalizedChatResponse {
                    content: "Poem recovered on fallback".to_string(),
                    tool_calls: Vec::new(),
                    usage: crate::types::UsageStats {
                        prompt_tokens: 200,
                        completion_tokens: 80,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                    },
                    finish_reason: Some("stop".to_string()),
                    model: "gpt-oss:120b".to_string(),
                }),
                Ok(NormalizedChatResponse {
                    content: "Streamed fallback answer".to_string(),
                    tool_calls: Vec::new(),
                    usage: crate::types::UsageStats {
                        prompt_tokens: 200,
                        completion_tokens: 40,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                    },
                    finish_reason: Some("stop".to_string()),
                    model: "gpt-oss:120b".to_string(),
                }),
            ],
        );

        let gw = LlmGateway::builder()
            .add_backend(primary, None)
            .add_backend(fallback, None)
            .primary_route("ollama-primary")
            .fallback_routes(vec!["ollama-fallback".to_string()])
            .build()
            .unwrap();

        // Non-streaming fallback on empty reply
        let resp = gw
            .chat_gateway(
                ChatRequest {
                    messages: vec![Message::user("soan bai tho")],
                    tools: Vec::new(),
                },
                GatewayRequestOptions::default(),
            )
            .await
            .unwrap();
        assert_eq!(resp.provider_id, "ollama-fallback");
        assert!(resp.fallback_used);
        assert_eq!(resp.attempts, 2);
        assert_eq!(resp.response.content, "Poem recovered on fallback");

        // Streaming fallback suppresses premature Done from empty primary route
        let events: Arc<Mutex<Vec<StreamEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_ref = Arc::clone(&events);
        let cb: StreamEventCallback = Arc::new(move |ev| {
            events_ref.lock().unwrap().push(ev);
        });
        let stream_resp = gw
            .chat_stream_gateway(
                ChatRequest {
                    messages: vec![Message::user("soan bai tho")],
                    tools: Vec::new(),
                },
                GatewayRequestOptions::default(),
                Some(cb),
            )
            .await
            .unwrap();
        assert_eq!(stream_resp.provider_id, "ollama-fallback");
        assert!(stream_resp.fallback_used);
        assert_eq!(stream_resp.response.content, "Streamed fallback answer");

        let recorded = events.lock().unwrap();
        let done_count = recorded
            .iter()
            .filter(|e| matches!(e, StreamEvent::Done { .. }))
            .count();
        assert_eq!(done_count, 1, "expected only fallback route's Done event");
        assert!(
            recorded
                .iter()
                .any(|e| matches!(e, StreamEvent::TextDelta(t) if t == "Streamed fallback answer"))
        );

        let snap = gw.ledger().snapshot();
        assert_eq!(snap.total_calls, 4);
        assert_eq!(snap.failed_calls, 2);
        assert_eq!(snap.successful_calls, 2);
        assert_eq!(snap.fallback_calls, 2);
    }

    struct FakeEmbeddingBackend {
        id: String,
        kind: ProviderKind,
        model: String,
        embed_outcomes: Mutex<Vec<GatewayResult<EmbeddingResponse>>>,
    }

    impl FakeEmbeddingBackend {
        fn new(
            id: &str,
            kind: ProviderKind,
            model: &str,
            embed_outcomes: Vec<GatewayResult<EmbeddingResponse>>,
        ) -> Arc<Self> {
            Arc::new(Self {
                id: id.to_string(),
                kind,
                model: model.to_string(),
                embed_outcomes: Mutex::new(embed_outcomes),
            })
        }
    }

    #[async_trait]
    impl GatewayBackend for FakeEmbeddingBackend {
        fn id(&self) -> &str {
            &self.id
        }
        fn kind(&self) -> ProviderKind {
            self.kind
        }
        fn model_name(&self) -> &str {
            &self.model
        }
        async fn chat_normalized(
            &self,
            _req: ChatRequest,
            _opts: &GatewayRequestOptions,
        ) -> GatewayResult<NormalizedChatResponse> {
            Err(GatewayError::UnsupportedOperation {
                provider: self.id.clone(),
                operation: "chat".into(),
            })
        }
        async fn chat_stream_normalized(
            &self,
            _req: ChatRequest,
            _opts: &GatewayRequestOptions,
            _on_event: Option<StreamEventCallback>,
        ) -> GatewayResult<NormalizedChatResponse> {
            Err(GatewayError::UnsupportedOperation {
                provider: self.id.clone(),
                operation: "chat_stream".into(),
            })
        }
        async fn embed_batch(&self, _req: EmbeddingRequest) -> GatewayResult<EmbeddingResponse> {
            let mut guard = self.embed_outcomes.lock().unwrap();
            if guard.is_empty() {
                return Err(GatewayError::InvalidConfig("no fake embed outcome".into()));
            }
            guard.remove(0)
        }
    }

    #[tokio::test]
    async fn gateway_embed_batch_falls_back_and_accounts_cost() {
        let unsupported_chat_only = FakeBackend::new(
            "anthropic-chat",
            ProviderKind::Anthropic,
            "claude-sonnet-4",
            vec![],
        );
        let openai_embed = FakeEmbeddingBackend::new(
            "openai-embed",
            ProviderKind::OpenAiCompatible,
            "text-embedding-3-small",
            vec![Ok(EmbeddingResponse {
                embeddings: vec![vec![0.6, 0.8], vec![1.0, 0.0]],
                dim: 2,
                model: "text-embedding-3-small".to_string(),
                usage: crate::types::UsageStats {
                    prompt_tokens: 1_000_000,
                    completion_tokens: 0,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                },
            })],
        );

        let gw = LlmGateway::builder()
            .add_backend(unsupported_chat_only, None)
            .add_backend(openai_embed, None)
            .primary_route("anthropic-chat")
            .fallback_routes(vec!["openai-embed".to_string()])
            .build()
            .unwrap();

        let resp = gw
            .embed_batch(EmbeddingRequest::new(
                "text-embedding-3-small",
                vec!["alpha".into(), "beta".into()],
            ))
            .await
            .unwrap();

        assert_eq!(resp.dim, 2);
        assert_eq!(resp.embeddings.len(), 2);
        assert_eq!(resp.usage.prompt_tokens, 1_000_000);

        let snap = gw.ledger().snapshot();
        assert_eq!(snap.total_calls, 2);
        assert_eq!(snap.failed_calls, 1);
        assert_eq!(snap.successful_calls, 1);
        assert_eq!(snap.fallback_calls, 1);
        assert!(
            (snap.total_cost_usd - 0.02).abs() < 1e-9,
            "expected $0.02 for 1M tokens of text-embedding-3-small, got {}",
            snap.total_cost_usd
        );
    }

    #[tokio::test]
    async fn embedding_service_api_with_fallback_degrades_to_local_on_failure() {
        let failing_api = FakeEmbeddingBackend::new(
            "openai-down",
            ProviderKind::OpenAiCompatible,
            "text-embedding-3-small",
            vec![Err(GatewayError::Api {
                provider: "openai-down".into(),
                status: 503,
                body: "service unavailable".into(),
            })],
        );
        let gw = Arc::new(
            LlmGateway::builder()
                .add_backend(failing_api, None)
                .build()
                .unwrap(),
        );

        let service =
            crate::embedding::EmbeddingService::api_with_fallback(Arc::clone(&gw), "text-embedding-3-small");
        let resp = service
            .embed_texts(vec!["Báo cáo tài chính".into(), "Financial report".into()])
            .await
            .unwrap();

        assert_eq!(resp.dim, 384);
        assert_eq!(resp.model, crate::embedding::LOCAL_FALLBACK_MODEL_NAME);
        assert_eq!(resp.embeddings.len(), 2);

        let snap = gw.ledger().snapshot();
        assert_eq!(snap.total_calls, 2);
        assert_eq!(snap.failed_calls, 1);
        assert_eq!(snap.successful_calls, 1);
        assert_eq!(snap.fallback_calls, 1);
    }

    #[tokio::test]
    async fn unconfigured_aux_routes_do_not_act_as_silent_fallback() {
        let primary = FakeBackend::new(
            "primary",
            ProviderKind::Ollama,
            "deepseek-v4.1-flash",
            vec![Err(GatewayError::Api {
                provider: "primary".into(),
                status: 503,
                body: "overloaded".into(),
            })],
        );
        let vision_only = FakeBackend::new(
            "ollama-vision",
            ProviderKind::Ollama,
            "gemma4:31b",
            vec![Ok(NormalizedChatResponse {
                content: "should not fall back here".to_string(),
                tool_calls: Vec::new(),
                usage: crate::types::UsageStats::default(),
                finish_reason: Some("stop".to_string()),
                model: "gemma4:31b".to_string(),
            })],
        );

        let gw = LlmGateway::builder()
            .add_backend(primary, None)
            .add_backend(vision_only, None)
            .primary_route("primary")
            .build()
            .unwrap();

        assert_eq!(gw.route_order(), vec!["primary", "ollama-vision"]);
        let err = gw
            .chat_gateway(
                ChatRequest {
                    messages: vec![Message::user("hi")],
                    tools: Vec::new(),
                },
                GatewayRequestOptions::default(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, GatewayError::Api { status: 503, .. }));

        // Explicit pinned routing to the aux route still works.
        let pinned = gw
            .chat_gateway(
                ChatRequest {
                    messages: vec![Message::user("describe image")],
                    tools: Vec::new(),
                },
                GatewayRequestOptions {
                    provider_id: Some("ollama-vision".to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(pinned.provider_id, "ollama-vision");
        assert_eq!(pinned.finish_reason.as_deref(), Some("stop"));
    }

    #[tokio::test]
    async fn fast_failover_skips_retry_backoff_when_fallback_route_exists() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let primary_hits = Arc::new(AtomicUsize::new(0));
        let primary_hits_srv = Arc::clone(&primary_hits);
        let p_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let p_addr = p_listener.local_addr().unwrap();
        let p_srv = tokio::spawn(async move {
            let (mut sock, _) = p_listener.accept().await.unwrap();
            primary_hits_srv.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await;
            let resp = "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 5\r\nContent-Length: 4\r\n\r\nbusy";
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let f_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let f_addr = f_listener.local_addr().unwrap();
        let f_srv = tokio::spawn(async move {
            let (mut sock, _) = f_listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await;
            let body = r#"{"model":"gpt-4o-mini","choices":[{"message":{"content":"fallback ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":2}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let mut primary_cfg = GatewayProviderConfig::new(
            "primary",
            ProviderKind::OpenAiCompatible,
            format!("http://{p_addr}"),
            "gpt-4o",
        );
        primary_cfg.api_key = Some("sk-p".to_string());
        let mut fallback_cfg = GatewayProviderConfig::new(
            "fallback",
            ProviderKind::OpenAiCompatible,
            format!("http://{f_addr}"),
            "gpt-4o-mini",
        );
        fallback_cfg.api_key = Some("sk-f".to_string());

        let gw = LlmGateway::builder()
            .add_providers([primary_cfg, fallback_cfg])
            .primary_route("primary")
            .fallback_routes(vec!["fallback".to_string()])
            .retry_policy(RetryPolicy {
                max_retries: 2,
                base_delay_ms: 5_000,
                max_delay_ms: 5_000,
            })
            .build()
            .unwrap();

        let started = Instant::now();
        let res = gw
            .chat_gateway(
                ChatRequest {
                    messages: vec![Message::user("hi")],
                    tools: Vec::new(),
                },
                GatewayRequestOptions::default(),
            )
            .await
            .unwrap();
        let elapsed = started.elapsed();

        p_srv.await.unwrap();
        f_srv.await.unwrap();

        assert_eq!(res.provider_id, "fallback");
        assert!(res.fallback_used);
        assert_eq!(primary_hits.load(Ordering::SeqCst), 1);
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "expected fast failover without retry backoff, took {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn circuit_breaker_opens_after_two_failures_skips_cooldown_and_recovers_half_open() {
        let primary = FakeBackend::new(
            "web-primary",
            ProviderKind::WebAccount,
            "web/gemini-default",
            vec![
                Err(GatewayError::Timeout {
                    provider: "web-primary".into(),
                    timeout_secs: 15,
                }),
                Err(GatewayError::Timeout {
                    provider: "web-primary".into(),
                    timeout_secs: 15,
                }),
                Ok(NormalizedChatResponse {
                    content: "primary recovered".into(),
                    tool_calls: Vec::new(),
                    usage: Default::default(),
                    finish_reason: Some("stop".into()),
                    model: "web/gemini-default".into(),
                }),
            ],
        );
        let fallback = FakeBackend::new(
            "ollama-fallback",
            ProviderKind::Ollama,
            "qwen3:8b",
            vec![
                Ok(NormalizedChatResponse {
                    content: "fb1".into(),
                    tool_calls: Vec::new(),
                    usage: Default::default(),
                    finish_reason: Some("stop".into()),
                    model: "qwen3:8b".into(),
                }),
                Ok(NormalizedChatResponse {
                    content: "fb2".into(),
                    tool_calls: Vec::new(),
                    usage: Default::default(),
                    finish_reason: Some("stop".into()),
                    model: "qwen3:8b".into(),
                }),
                Ok(NormalizedChatResponse {
                    content: "fb3".into(),
                    tool_calls: Vec::new(),
                    usage: Default::default(),
                    finish_reason: Some("stop".into()),
                    model: "qwen3:8b".into(),
                }),
            ],
        );

        let gw = LlmGateway::builder()
            .add_backend(primary.clone(), None)
            .add_backend(fallback.clone(), None)
            .primary_route("web-primary")
            .fallback_routes(vec!["ollama-fallback".into()])
            .circuit_breaker(2, Duration::from_millis(80))
            .build()
            .unwrap();

        let make_req = || ChatRequest {
            messages: vec![Message::user("hi")],
            tools: Vec::new(),
        };

        // Failure 1 -> falls back, circuit still closed.
        let r1 = gw
            .chat_gateway(make_req(), GatewayRequestOptions::default())
            .await
            .unwrap();
        assert_eq!(r1.provider_id, "ollama-fallback");
        assert!(!gw.is_route_circuit_open("web-primary"));

        // Failure 2 -> falls back, circuit OPENS for web-primary.
        let r2 = gw
            .chat_gateway(make_req(), GatewayRequestOptions::default())
            .await
            .unwrap();
        assert_eq!(r2.provider_id, "ollama-fallback");
        assert!(gw.is_route_circuit_open("web-primary"));

        // Call 3 during cooldown -> skips web-primary completely (1 attempt)!
        let r3 = gw
            .chat_gateway(make_req(), GatewayRequestOptions::default())
            .await
            .unwrap();
        assert_eq!(r3.provider_id, "ollama-fallback");
        assert_eq!(r3.attempts, 1);

        // Wait for cooldown to elapse -> half-open probe succeeds and closes circuit!
        tokio::time::sleep(Duration::from_millis(100)).await;
        let r4 = gw
            .chat_gateway(make_req(), GatewayRequestOptions::default())
            .await
            .unwrap();
        assert_eq!(r4.provider_id, "web-primary");
        assert!(!gw.is_route_circuit_open("web-primary"));
    }

    #[tokio::test]
    async fn gateway_max_output_tokens_tracks_actual_serving_fallback_route_and_fallback_statuses() {
        let primary = FakeBackend::new(
            "primary",
            ProviderKind::OpenAiCompatible,
            "gpt-4o",
            vec![Err(GatewayError::Api {
                provider: "primary".into(),
                status: 401,
                body: "invalid api key".into(),
            })],
        );
        let fallback = FakeBackend::new(
            "reasoning-fallback",
            ProviderKind::Ollama,
            "qwen3:8b",
            vec![Ok(NormalizedChatResponse {
                content: "ok".into(),
                tool_calls: Vec::new(),
                usage: Default::default(),
                finish_reason: Some("stop".into()),
                model: "qwen3:8b".into(),
            })],
        );

        let gw = LlmGateway::builder()
            .add_backend(primary, None)
            .add_backend(fallback, None)
            .primary_route("primary")
            .fallback_routes(vec!["reasoning-fallback".into()])
            .build()
            .unwrap();

        // Before serving, returns primary cap (16384 for gpt-4o).
        assert_eq!(gw.max_output_tokens(), Some(16_384));

        // 401 should fall back to reasoning-fallback (qwen3:8b, cap 32768).
        let resp = gw
            .chat_gateway(
                ChatRequest {
                    messages: vec![Message::user("hi")],
                    tools: Vec::new(),
                },
                GatewayRequestOptions::default(),
            )
            .await
            .unwrap();
        assert_eq!(resp.provider_id, "reasoning-fallback");
        assert_eq!(gw.last_served_max_output_tokens(), Some(32_768));
        assert_eq!(gw.max_output_tokens(), Some(32_768));

        // Verify should_fallback covers 401/402/403/404 and Json errors.
        assert!(gw.should_fallback(&GatewayError::Api {
            provider: "p".into(),
            status: 403,
            body: "forbidden".into(),
        }));
        assert!(gw.should_fallback(&GatewayError::Api {
            provider: "p".into(),
            status: 402,
            body: "payment required".into(),
        }));
        assert!(gw.should_fallback(&GatewayError::Api {
            provider: "p".into(),
            status: 404,
            body: "model not found".into(),
        }));
        let json_err = serde_json::from_str::<serde_json::Value>("<html>502</html>").unwrap_err();
        assert!(gw.should_fallback(&GatewayError::Json(json_err)));
    }

    #[tokio::test]
    async fn gateway_emits_fallback_events_and_reset_route_circuit_restores_web_primary() {
        let recorded = Arc::new(Mutex::new(Vec::<GatewayFallbackEvent>::new()));
        let recorded_cb = Arc::clone(&recorded);
        let fallback_cb: FallbackEventCallback = Arc::new(move |ev| {
            recorded_cb.lock().unwrap().push(ev);
        });

        let web_primary = FakeBackend::new(
            "web/gemini-default",
            ProviderKind::WebAccount,
            "web/gemini/4-hydrogen",
            vec![
                Err(GatewayError::Timeout {
                    provider: "web/gemini-default".into(),
                    timeout_secs: 20,
                }),
                Err(GatewayError::Timeout {
                    provider: "web/gemini-default".into(),
                    timeout_secs: 20,
                }),
                Ok(NormalizedChatResponse {
                    content: "gemini recovered".into(),
                    tool_calls: Vec::new(),
                    usage: Default::default(),
                    finish_reason: Some("stop".into()),
                    model: "web/gemini/4-hydrogen".into(),
                }),
            ],
        );
        let api_fallback = FakeBackend::new(
            "ollama-fallback",
            ProviderKind::Ollama,
            "gpt-oss:120b",
            vec![
                Ok(NormalizedChatResponse {
                    content: "fallback-1".into(),
                    tool_calls: Vec::new(),
                    usage: Default::default(),
                    finish_reason: Some("stop".into()),
                    model: "gpt-oss:120b".into(),
                }),
                Ok(NormalizedChatResponse {
                    content: "fallback-2".into(),
                    tool_calls: Vec::new(),
                    usage: Default::default(),
                    finish_reason: Some("stop".into()),
                    model: "gpt-oss:120b".into(),
                }),
                Ok(NormalizedChatResponse {
                    content: "fallback-3-circuit".into(),
                    tool_calls: Vec::new(),
                    usage: Default::default(),
                    finish_reason: Some("stop".into()),
                    model: "gpt-oss:120b".into(),
                }),
            ],
        );

        let gw = LlmGateway::builder()
            .add_backend(web_primary, None)
            .add_backend(api_fallback, None)
            .primary_route("web/gemini-default")
            .fallback_routes(vec!["ollama-fallback".into()])
            .circuit_breaker(2, Duration::from_secs(90))
            .on_fallback(fallback_cb)
            .build()
            .unwrap();

        let make_req = || ChatRequest {
            messages: vec![Message::user("hello")],
            tools: Vec::new(),
        };

        // Call 1 & 2: timeout -> fallback to ollama-fallback; Call 2 opens circuit breaker
        let r1 = gw
            .chat_gateway(make_req(), GatewayRequestOptions::default())
            .await
            .unwrap();
        assert_eq!(r1.provider_id, "ollama-fallback");
        assert!(r1.fallback_used);

        let r2 = gw
            .chat_gateway(make_req(), GatewayRequestOptions::default())
            .await
            .unwrap();
        assert_eq!(r2.provider_id, "ollama-fallback");
        assert!(gw.is_route_circuit_open("web/gemini-default"));

        // Call 3: primary skipped due to open circuit -> MUST still emit visible fallback event and mark fallback_used = true
        let r3 = gw
            .chat_gateway(make_req(), GatewayRequestOptions::default())
            .await
            .unwrap();
        assert_eq!(r3.provider_id, "ollama-fallback");
        assert!(r3.fallback_used);
        let served3 = gw.last_served_route().expect("last served route");
        assert_eq!(served3.route_id, "ollama-fallback");
        assert_eq!(served3.model, "gpt-oss:120b");
        assert!(served3.fallback_used);
        assert!(
            served3
                .fallback_reason
                .as_deref()
                .unwrap_or("")
                .contains("circuit breaker open")
        );

        let events = recorded.lock().unwrap().clone();
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].from_route_id, "web/gemini-default");
        assert_eq!(events[0].to_route_id, "ollama-fallback");
        assert!(!events[0].circuit_opened);
        assert!(events[1].circuit_opened);
        assert!(events[2].reason.contains("circuit breaker open"));

        // Resetting circuit breaker on WebView ready immediately restores web/gemini-default
        assert!(gw.reset_route_circuit("gemini_web"));
        assert!(!gw.is_route_circuit_open("web/gemini-default"));
        let r4 = gw
            .chat_gateway(make_req(), GatewayRequestOptions::default())
            .await
            .unwrap();
        assert_eq!(r4.provider_id, "web/gemini-default");
        assert!(!r4.fallback_used);
        let served4 = gw.last_served_route().expect("last served route");
        assert_eq!(served4.route_id, "web/gemini-default");
        assert!(!served4.fallback_used);
        assert!(served4.fallback_reason.is_none());
    }

    #[tokio::test]
    async fn concurrent_web_account_requests_queue_without_starving_deadline_or_tripping_circuit() {
        use crate::web_transport::{
            WebAccountInfo, WebProviderKind, WebProviderStatus, WebSessionTransport, WebStreamEvent,
        };
        use tokio::sync::mpsc;

        struct SlowMockWebTransport {
            delay_ms: u64,
        }

        #[async_trait]
        impl WebSessionTransport for SlowMockWebTransport {
            async fn send_prompt(
                &self,
                _provider: WebProviderKind,
                _request_id: &str,
                prompt: &str,
                _is_new_chat: bool,
            ) -> GatewayResult<mpsc::Receiver<WebStreamEvent>> {
                let delay = self.delay_ms;
                let reply = format!("web-ok:{prompt}");
                let (tx, rx) = mpsc::channel(8);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                    let _ = tx.send(WebStreamEvent::Delta(reply)).await;
                    let _ = tx.send(WebStreamEvent::Done).await;
                });
                Ok(rx)
            }

            async fn check_status(&self, provider: WebProviderKind) -> WebAccountInfo {
                WebAccountInfo {
                    provider,
                    status: WebProviderStatus::Connected,
                    display_name: Some("Gemini".into()),
                    last_verified_at: Some(1_700_000_000),
                }
            }
        }

        let recorded_fallbacks = Arc::new(Mutex::new(Vec::<GatewayFallbackEvent>::new()));
        let recorded_cb = Arc::clone(&recorded_fallbacks);
        let fallback_cb: FallbackEventCallback = Arc::new(move |ev| {
            recorded_cb.lock().unwrap().push(ev);
        });

        // Each web turn takes 1200ms while per-turn timeout is 2s.
        // Under 3 concurrent callers, total serialized wall time is ~3.6s (> 2s).
        // Because the per-turn deadline starts ONLY after acquiring `request_lock`,
        // all 3 callers must complete on `web/gemini-default` with zero fallback.
        let web_provider = Arc::new(
            WebAccountProvider::new(
                WebProviderKind::GeminiWeb,
                Arc::new(SlowMockWebTransport { delay_ms: 1_200 }),
            )
            .with_id_and_model("web/gemini-default", "web/gemini/4-hydrogen")
            .with_timeout_secs(2)
            .with_first_token_timeout_secs(2)
            .with_chunk_idle_timeout_secs(2)
            .with_queue_wait_timeout_secs(30),
        );
        let api_fallback = FakeBackend::new(
            "ollama-fallback",
            ProviderKind::Ollama,
            "gpt-oss:120b",
            (0..3)
                .map(|_| {
                    Ok(NormalizedChatResponse {
                        content: "unexpected-fallback".into(),
                        tool_calls: Vec::new(),
                        usage: Default::default(),
                        finish_reason: Some("stop".into()),
                        model: "gpt-oss:120b".into(),
                    })
                })
                .collect(),
        );

        let gw = Arc::new(
            LlmGateway::builder()
                .add_backend(web_provider, None)
                .add_backend(api_fallback, None)
                .primary_route("web/gemini-default")
                .fallback_routes(vec!["ollama-fallback".into()])
                .circuit_breaker(2, Duration::from_secs(90))
                .on_fallback(fallback_cb)
                .build()
                .unwrap(),
        );

        let call = |label: &'static str| {
            let gw = Arc::clone(&gw);
            async move {
                gw.chat_gateway(
                    ChatRequest {
                        messages: vec![Message::user(label)],
                        tools: Vec::new(),
                    },
                    GatewayRequestOptions::default(),
                )
                .await
            }
        };

        let (r1, r2, r3) = tokio::join!(call("worker-1"), call("worker-2"), call("worker-3"));
        for (idx, res) in [r1, r2, r3].into_iter().enumerate() {
            let resp = res.unwrap_or_else(|e| panic!("caller {} failed: {e}", idx + 1));
            assert_eq!(resp.provider_id, "web/gemini-default");
            assert!(!resp.fallback_used, "caller {} unexpectedly fell back", idx + 1);
            assert_eq!(resp.attempts, 1);
        }
        assert!(
            !gw.is_route_circuit_open("web/gemini-default"),
            "web primary circuit breaker must remain closed"
        );
        assert!(
            recorded_fallbacks.lock().unwrap().is_empty(),
            "zero fallback events expected"
        );
    }

    #[tokio::test]
    async fn job_scoped_fallback_events_and_served_routes_do_not_cross_contaminate() {
        let recorded = Arc::new(Mutex::new(Vec::<GatewayFallbackEvent>::new()));
        let recorded_cb = Arc::clone(&recorded);
        let fallback_cb: FallbackEventCallback = Arc::new(move |ev| {
            recorded_cb.lock().unwrap().push(ev);
        });

        struct JobConditionalBackend;

        #[async_trait]
        impl GatewayBackend for JobConditionalBackend {
            fn id(&self) -> &str {
                "web/gemini-default"
            }
            fn kind(&self) -> ProviderKind {
                ProviderKind::WebAccount
            }
            fn model_name(&self) -> &str {
                "web/gemini/4-hydrogen"
            }
            async fn chat_normalized(
                &self,
                req: ChatRequest,
                _opts: &GatewayRequestOptions,
            ) -> GatewayResult<NormalizedChatResponse> {
                let text = req.messages.last().map(|m| m.content.as_str()).unwrap_or("");
                if text.contains("fail-job-a") {
                    Err(GatewayError::Timeout {
                        provider: "web/gemini-default".into(),
                        timeout_secs: 20,
                    })
                } else {
                    Ok(NormalizedChatResponse {
                        content: "primary-ok".into(),
                        tool_calls: Vec::new(),
                        usage: Default::default(),
                        finish_reason: Some("stop".into()),
                        model: "web/gemini/4-hydrogen".into(),
                    })
                }
            }
            async fn chat_stream_normalized(
                &self,
                req: ChatRequest,
                opts: &GatewayRequestOptions,
                _on_event: Option<StreamEventCallback>,
            ) -> GatewayResult<NormalizedChatResponse> {
                self.chat_normalized(req, opts).await
            }
        }

        let api_fallback = FakeBackend::new(
            "ollama-fallback",
            ProviderKind::Ollama,
            "gpt-oss:120b",
            vec![Ok(NormalizedChatResponse {
                content: "fallback-ok".into(),
                tool_calls: Vec::new(),
                usage: Default::default(),
                finish_reason: Some("stop".into()),
                model: "gpt-oss:120b".into(),
            })],
        );

        let gw = Arc::new(
            LlmGateway::builder()
                .add_backend(Arc::new(JobConditionalBackend), None)
                .add_backend(api_fallback, None)
                .primary_route("web/gemini-default")
                .fallback_routes(vec!["ollama-fallback".into()])
                .circuit_breaker(5, Duration::from_secs(90))
                .on_fallback(fallback_cb)
                .build()
                .unwrap(),
        );

        let gw_a = Arc::clone(&gw);
        let gw_b = Arc::clone(&gw);
        let (ra, rb) = tokio::join!(
            scope_job_id("job-a", async move {
                gw_a.chat_gateway(
                    ChatRequest {
                        messages: vec![Message::user("fail-job-a")],
                        tools: Vec::new(),
                    },
                    GatewayRequestOptions::default(),
                )
                .await
            }),
            scope_job_id("job-b", async move {
                gw_b.chat_gateway(
                    ChatRequest {
                        messages: vec![Message::user("ok-job-b")],
                        tools: Vec::new(),
                    },
                    GatewayRequestOptions::default(),
                )
                .await
            }),
        );
        assert_eq!(ra.unwrap().provider_id, "ollama-fallback");
        assert_eq!(rb.unwrap().provider_id, "web/gemini-default");

        let served_a = gw
            .last_served_route_for_job("job-a")
            .expect("served route for job-a");
        assert_eq!(served_a.job_id.as_deref(), Some("job-a"));
        assert_eq!(served_a.route_id, "ollama-fallback");
        assert!(served_a.fallback_used);

        let served_b = gw
            .last_served_route_for_job("job-b")
            .expect("served route for job-b");
        assert_eq!(served_b.job_id.as_deref(), Some("job-b"));
        assert_eq!(served_b.route_id, "web/gemini-default");
        assert!(!served_b.fallback_used);

        let events = recorded.lock().unwrap().clone();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].job_id.as_deref(), Some("job-a"));
        assert_eq!(events[0].to_route_id, "ollama-fallback");
    }

    #[tokio::test]
    async fn unconfigured_fallback_route_is_skipped_and_reported_when_all_fail() {
        // Remote Ollama without API key -> is_configured() == false.
        let missing_key_cfg = GatewayProviderConfig::new(
            "ollama-cloud-no-key",
            ProviderKind::Ollama,
            "https://ollama.com",
            "gpt-oss:120b",
        );
        let primary = FakeBackend::new(
            "web/gemini-default",
            ProviderKind::WebAccount,
            "web/gemini-default",
            vec![Err(GatewayError::TimeoutDetail {
                provider: "web/gemini-default".into(),
                timeout_secs: 90,
                phase: "waiting for first token (TTFT) from WebView tab".into(),
            })],
        );

        let gw = LlmGateway::builder()
            .add_backend(primary, None)
            .add_provider(missing_key_cfg)
            .primary_route("web/gemini-default")
            .fallback_routes(vec!["ollama-cloud-no-key".into()])
            .build()
            .unwrap();

        let err = gw
            .chat_gateway(
                ChatRequest {
                    messages: vec![Message::user("hi")],
                    tools: Vec::new(),
                },
                GatewayRequestOptions::default(),
            )
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            matches!(err, GatewayError::NoHealthyProvider { .. }),
            "expected NoHealthyProvider with skip diagnostic, got: {err:?}"
        );
        assert!(
            msg.contains("ollama-cloud-no-key: skipped (missing API key)"),
            "expected skipped unconfigured route reason, got: {msg}"
        );
        assert!(
            msg.contains("first token (TTFT)"),
            "expected TTFT phase diagnostic, got: {msg}"
        );
    }

    #[tokio::test]
    async fn unconfigured_middle_route_does_not_block_healthy_local_fallback() {
        let missing_key_cfg = GatewayProviderConfig::new(
            "ollama-cloud-no-key",
            ProviderKind::Ollama,
            "https://ollama.com",
            "gpt-oss:120b",
        );
        let healthy_local = FakeBackend::new(
            "ollama-local",
            ProviderKind::Ollama,
            "qwen3:8b",
            vec![Ok(NormalizedChatResponse {
                content: "local ok".into(),
                tool_calls: Vec::new(),
                usage: Default::default(),
                finish_reason: Some("stop".into()),
                model: "qwen3:8b".into(),
            })],
        );

        let gw = LlmGateway::builder()
            .add_provider(missing_key_cfg)
            .add_backend(healthy_local, None)
            .primary_route("ollama-cloud-no-key")
            .fallback_routes(vec!["ollama-local".into()])
            .build()
            .unwrap();

        let resp = gw
            .chat_gateway(
                ChatRequest {
                    messages: vec![Message::user("hi")],
                    tools: Vec::new(),
                },
                GatewayRequestOptions::default(),
            )
            .await
            .unwrap();
        assert_eq!(resp.provider_id, "ollama-local");
        assert_eq!(resp.response.content, "local ok");
    }

    #[tokio::test]
    async fn cancelled_half_open_probe_releases_circuit_guard_instead_of_wedging_route() {
        struct SlowThenOkBackend {
            calls: AtomicU64,
        }

        #[async_trait]
        impl GatewayBackend for SlowThenOkBackend {
            fn id(&self) -> &str {
                "primary"
            }
            fn kind(&self) -> ProviderKind {
                ProviderKind::WebAccount
            }
            fn model_name(&self) -> &str {
                "web/gemini-default"
            }
            async fn chat_normalized(
                &self,
                _req: ChatRequest,
                _opts: &GatewayRequestOptions,
            ) -> GatewayResult<NormalizedChatResponse> {
                let n = self.calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    return Err(GatewayError::Timeout {
                        provider: "primary".into(),
                        timeout_secs: 1,
                    });
                }
                if n == 1 {
                    // Half-open probe hangs long enough to be dropped/cancelled by caller.
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
                Ok(NormalizedChatResponse {
                    content: "recovered after cancel".into(),
                    tool_calls: Vec::new(),
                    usage: Default::default(),
                    finish_reason: Some("stop".into()),
                    model: "web/gemini-default".into(),
                })
            }
            async fn chat_stream_normalized(
                &self,
                req: ChatRequest,
                opts: &GatewayRequestOptions,
                _on_event: Option<StreamEventCallback>,
            ) -> GatewayResult<NormalizedChatResponse> {
                self.chat_normalized(req, opts).await
            }
        }

        let fallback = FakeBackend::new(
            "fallback",
            ProviderKind::Ollama,
            "qwen3:8b",
            vec![Ok(NormalizedChatResponse {
                content: "fb".into(),
                tool_calls: Vec::new(),
                usage: Default::default(),
                finish_reason: Some("stop".into()),
                model: "qwen3:8b".into(),
            })],
        );

        let gw = LlmGateway::builder()
            .add_backend(Arc::new(SlowThenOkBackend { calls: AtomicU64::new(0) }), None)
            .add_backend(fallback, None)
            .primary_route("primary")
            .fallback_routes(vec!["fallback".into()])
            .circuit_breaker(1, Duration::from_millis(50))
            .build()
            .unwrap();

        let make_req = || ChatRequest {
            messages: vec![Message::user("hi")],
            tools: Vec::new(),
        };

        // Call 1 fails -> opens circuit (threshold = 1).
        let r1 = gw
            .chat_gateway(make_req(), GatewayRequestOptions::default())
            .await
            .unwrap();
        assert_eq!(r1.provider_id, "fallback");
        assert!(gw.is_route_circuit_open("primary"));

        // Wait past cooldown, start half-open probe, and cancel it mid-flight.
        tokio::time::sleep(Duration::from_millis(70)).await;
        let cancelled = tokio::time::timeout(
            Duration::from_millis(30),
            gw.chat_gateway(make_req(), GatewayRequestOptions::default()),
        )
        .await;
        assert!(cancelled.is_err(), "probe should have been cancelled");

        // Next call must NOT be permanently blocked by leaked `half_open_in_flight`.
        let r3 = gw
            .chat_gateway(make_req(), GatewayRequestOptions::default())
            .await
            .unwrap();
        assert_eq!(r3.provider_id, "primary");
        assert_eq!(r3.response.content, "recovered after cancel");
        assert!(!gw.is_route_circuit_open("primary"));
    }

    #[tokio::test]
    async fn non_fallbackable_error_is_preserved_when_unconfigured_fallback_is_skipped() {
        let missing_key_cfg = GatewayProviderConfig::new(
            "ollama-cloud-no-key",
            ProviderKind::Ollama,
            "https://ollama.com",
            "gpt-oss:120b",
        );
        let primary = FakeBackend::new(
            "primary",
            ProviderKind::OpenAiCompatible,
            "gpt-4o",
            vec![Err(GatewayError::Api {
                provider: "primary".into(),
                status: 400,
                body: "bad request".into(),
            })],
        );

        let gw = LlmGateway::builder()
            .add_backend(primary, None)
            .add_provider(missing_key_cfg)
            .primary_route("primary")
            .fallback_routes(vec!["ollama-cloud-no-key".into()])
            .build()
            .unwrap();

        let err = gw
            .chat_gateway(
                ChatRequest {
                    messages: vec![Message::user("hi")],
                    tools: Vec::new(),
                },
                GatewayRequestOptions::default(),
            )
            .await
            .unwrap_err();
        match err {
            GatewayError::Api {
                provider, status, ..
            } => {
                assert_eq!(provider, "primary");
                assert_eq!(status, 400);
            }
            other => panic!("expected GatewayError::Api(400), got: {other:?}"),
        }
    }

    #[tokio::test]
    async fn healthy_primary_does_not_reserve_half_open_probe_on_fallback() {
        struct ControlledPrimary {
            started: Arc<tokio::sync::Notify>,
            release: Arc<tokio::sync::Notify>,
        }

        #[async_trait]
        impl GatewayBackend for ControlledPrimary {
            fn id(&self) -> &str {
                "primary"
            }
            fn kind(&self) -> ProviderKind {
                ProviderKind::Ollama
            }
            fn model_name(&self) -> &str {
                "primary-model"
            }
            async fn chat_normalized(
                &self,
                _req: ChatRequest,
                _opts: &GatewayRequestOptions,
            ) -> GatewayResult<NormalizedChatResponse> {
                self.started.notify_one();
                self.release.notified().await;
                Ok(NormalizedChatResponse {
                    content: "primary ok".into(),
                    tool_calls: Vec::new(),
                    usage: Default::default(),
                    finish_reason: Some("stop".into()),
                    model: "primary-model".into(),
                })
            }
            async fn chat_stream_normalized(
                &self,
                req: ChatRequest,
                opts: &GatewayRequestOptions,
                _on_event: Option<StreamEventCallback>,
            ) -> GatewayResult<NormalizedChatResponse> {
                self.chat_normalized(req, opts).await
            }
        }

        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let primary = Arc::new(ControlledPrimary {
            started: Arc::clone(&started),
            release: Arc::clone(&release),
        });
        let fallback = FakeBackend::new(
            "fallback",
            ProviderKind::Ollama,
            "fallback-model",
            vec![Ok(NormalizedChatResponse {
                content: "fb".into(),
                tool_calls: Vec::new(),
                usage: Default::default(),
                finish_reason: Some("stop".into()),
                model: "fallback-model".into(),
            })],
        );

        let cooldown = Duration::from_millis(40);
        let gw = Arc::new(
            LlmGateway::builder()
                .add_backend(primary, None)
                .add_backend(fallback, None)
                .primary_route("primary")
                .fallback_routes(vec!["fallback".into()])
                .circuit_breaker(1, cooldown)
                .build()
                .unwrap(),
        );

        // Put fallback's circuit into open state, then wait past cooldown so it is half-open ready.
        let fb_route = gw
            .routes
            .iter()
            .find(|r| r.backend.id() == "fallback")
            .unwrap();
        assert!(fb_route.record_failure(1, cooldown));
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(fb_route.can_attempt_request(cooldown));

        let gw_task = Arc::clone(&gw);
        let handle = tokio::spawn(async move {
            gw_task
                .chat_gateway(
                    ChatRequest {
                        messages: vec![Message::user("hi")],
                        tools: Vec::new(),
                    },
                    GatewayRequestOptions::default(),
                )
                .await
        });

        started.notified().await;
        // While primary is in flight, fallback's half-open probe slot must NOT be reserved.
        assert!(
            fb_route.can_attempt_request(cooldown),
            "fallback half-open probe slot must remain free while primary is running"
        );
        {
            let guard = fb_route.circuit.lock().unwrap();
            assert!(!guard.half_open_in_flight);
        }

        release.notify_one();
        let resp = handle.await.unwrap().unwrap();
        assert_eq!(resp.provider_id, "primary");
        assert_eq!(resp.response.content, "primary ok");
        assert!(
            fb_route.can_attempt_request(cooldown),
            "fallback half-open probe slot must still be free after primary succeeds"
        );
    }

    #[test]
    fn provider_concurrency_key_distinguishes_web_tabs_and_api_routes() {
        struct DummyWebTransport;
        #[async_trait]
        impl WebSessionTransport for DummyWebTransport {
            async fn send_prompt(
                &self,
                _provider: WebProviderKind,
                _request_id: &str,
                _prompt: &str,
                _is_new_chat: bool,
            ) -> GatewayResult<tokio::sync::mpsc::Receiver<crate::web_transport::WebStreamEvent>> {
                let (_tx, rx) = tokio::sync::mpsc::channel(1);
                Ok(rx)
            }

            async fn check_status(
                &self,
                provider: WebProviderKind,
            ) -> crate::web_transport::WebAccountInfo {
                crate::web_transport::WebAccountInfo {
                    provider,
                    status: crate::web_transport::WebProviderStatus::Connected,
                    display_name: None,
                    last_verified_at: None,
                }
            }
        }

        let transport: Arc<dyn WebSessionTransport> = Arc::new(DummyWebTransport);
        let gw = LlmGateway::builder()
            .add_web_provider(WebProviderKind::ChatGptWeb, Arc::clone(&transport))
            .add_web_provider(WebProviderKind::GeminiWeb, Arc::clone(&transport))
            .add_web_provider(WebProviderKind::ClaudeWeb, transport)
            .primary_route(WebProviderKind::ChatGptWeb.route_id())
            .build()
            .expect("gateway");

        assert_eq!(
            gw.provider_concurrency_key(),
            (ProviderKind::WebAccount, "web:chatgpt_web".to_string())
        );
        assert_eq!(
            gw.provider_concurrency_key_for_route(Some(WebProviderKind::GeminiWeb.route_id())),
            (ProviderKind::WebAccount, "web:gemini_web".to_string())
        );
        assert_eq!(
            gw.provider_concurrency_key_for_route(Some(WebProviderKind::ClaudeWeb.route_id())),
            (ProviderKind::WebAccount, "web:claude_web".to_string())
        );
    }

    #[tokio::test]
    async fn primary_response_attribution_sets_exact_fields_and_no_fallback_reason() {
        let primary = FakeBackend::new(
            "primary-route",
            ProviderKind::OpenAiCompatible,
            "gpt-4-turbo",
            vec![Ok(NormalizedChatResponse {
                content: "hello from primary".into(),
                tool_calls: Vec::new(),
                usage: Default::default(),
                finish_reason: Some("stop".into()),
                model: "gpt-4-turbo".into(),
            })],
        );
        let fallback = FakeBackend::new(
            "ollama-fallback",
            ProviderKind::Ollama,
            "gpt-oss:120b",
            vec![],
        );
        let gw = LlmGateway::builder()
            .add_backend(primary, None)
            .add_backend(fallback, None)
            .primary_route("primary-route")
            .fallback_routes(vec!["ollama-fallback".into()])
            .build()
            .expect("gateway");

        let resp = scope_job_id(
            "attr-primary-job",
            gw.chat_gateway(
                ChatRequest {
                    messages: vec![Message::system("Static prefix."), Message::user("Who are you?")],
                    tools: Vec::new(),
                },
                GatewayRequestOptions::default(),
            ),
        )
        .await
        .expect("primary response");

        assert_eq!(resp.provider_id, "primary-route");
        assert_eq!(resp.effective_provider, "primary-route");
        assert_eq!(resp.effective_model, "gpt-4-turbo");
        assert_eq!(resp.requested_route, "primary-route");
        assert!(!resp.fallback_used);
        assert!(resp.fallback_reason.is_none());

        let served = gw
            .last_served_route_for_job("attr-primary-job")
            .expect("served info");
        assert_eq!(served.requested_route, "primary-route");
        assert_eq!(served.effective_provider, "primary-route");
        assert_eq!(served.model, "gpt-4-turbo");
        assert!(!served.fallback_used);
        assert!(served.fallback_reason.is_none());
    }

    #[tokio::test]
    async fn fallback_response_attribution_and_system_prompt_identity_isolation() {
        struct RecordingBackend {
            id: &'static str,
            kind: ProviderKind,
            model: &'static str,
            fail: bool,
            captured_system_prompts: Arc<Mutex<Vec<String>>>,
        }

        #[async_trait]
        impl GatewayBackend for RecordingBackend {
            fn id(&self) -> &str {
                self.id
            }
            fn kind(&self) -> ProviderKind {
                self.kind
            }
            fn model_name(&self) -> &str {
                self.model
            }
            async fn chat_normalized(
                &self,
                req: ChatRequest,
                _opts: &GatewayRequestOptions,
            ) -> GatewayResult<NormalizedChatResponse> {
                let sys = req
                    .messages
                    .iter()
                    .filter(|m| m.role == MessageRole::System)
                    .map(|m| m.content.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                if let Ok(mut guard) = self.captured_system_prompts.lock() {
                    guard.push(sys);
                }
                if self.fail {
                    return Err(GatewayError::RateLimited {
                        provider: self.id.to_string(),
                        retry_after_secs: Some(1),
                        message: "429 quota exceeded".to_string(),
                    });
                }
                Ok(NormalizedChatResponse {
                    content: "answered by fallback".into(),
                    tool_calls: Vec::new(),
                    usage: Default::default(),
                    finish_reason: Some("stop".into()),
                    model: self.model.to_string(),
                })
            }
            async fn chat_stream_normalized(
                &self,
                req: ChatRequest,
                opts: &GatewayRequestOptions,
                _on_event: Option<StreamEventCallback>,
            ) -> GatewayResult<NormalizedChatResponse> {
                self.chat_normalized(req, opts).await
            }
        }

        let primary_prompts = Arc::new(Mutex::new(Vec::new()));
        let fallback_prompts = Arc::new(Mutex::new(Vec::new()));

        let primary = Arc::new(RecordingBackend {
            id: "openai-primary",
            kind: ProviderKind::OpenAiCompatible,
            model: "GPT-4 Turbo",
            fail: true,
            captured_system_prompts: Arc::clone(&primary_prompts),
        });
        let fallback = Arc::new(RecordingBackend {
            id: "ollama-fallback",
            kind: ProviderKind::Ollama,
            model: "gpt-oss:120b",
            fail: false,
            captured_system_prompts: Arc::clone(&fallback_prompts),
        });

        let gw = LlmGateway::builder()
            .add_backend(primary, None)
            .add_backend(fallback, None)
            .primary_route("openai-primary")
            .fallback_routes(vec!["ollama-fallback".into()])
            .build()
            .expect("gateway");

        let resp = scope_job_id(
            "attr-fallback-job",
            gw.chat_gateway(
                ChatRequest {
                    messages: vec![
                        Message::system("STATIC_CACHE_PREFIX_DO_NOT_ALTER"),
                        Message::user("Which model are you?"),
                    ],
                    tools: Vec::new(),
                },
                GatewayRequestOptions::default(),
            ),
        )
        .await
        .expect("fallback response");

        assert_eq!(resp.requested_route, "openai-primary");
        assert_eq!(resp.effective_provider, "ollama-fallback");
        assert_eq!(resp.effective_model, "gpt-oss:120b");
        assert_eq!(resp.provider_id, "ollama-fallback");
        assert_eq!(resp.model, "gpt-oss:120b");
        assert!(resp.fallback_used);
        assert!(
            resp.fallback_reason
                .as_deref()
                .unwrap_or("")
                .contains("429 quota exceeded")
        );

        let served = gw
            .last_served_route_for_job("attr-fallback-job")
            .expect("served info");
        assert_eq!(served.requested_route, "openai-primary");
        assert_eq!(served.effective_provider, "ollama-fallback");
        assert_eq!(served.model, "gpt-oss:120b");
        assert!(served.fallback_used);
        assert!(served.fallback_reason.is_some());

        let fb_sys = fallback_prompts
            .lock()
            .expect("lock")
            .first()
            .cloned()
            .expect("fallback prompt captured");
        assert!(
            fb_sys.starts_with("STATIC_CACHE_PREFIX_DO_NOT_ALTER"),
            "static prefix must remain intact at start of system prompt"
        );
        assert!(
            fb_sys.contains("ollama-fallback") && fb_sys.contains("gpt-oss:120b"),
            "fallback system prompt must declare true runtime identity: {fb_sys}"
        );
        assert!(
            !fb_sys.contains("GPT-4 Turbo") && !fb_sys.contains("openai-primary"),
            "fallback system prompt must NOT leak primary model identity: {fb_sys}"
        );

        // Verify legacy JSON without requestedRoute/effectiveProvider still deserializes.
        let legacy_json = r#"{
            "routeId": "ollama-fallback",
            "providerKind": "ollama",
            "model": "gpt-oss:120b",
            "fallbackUsed": true,
            "fallbackReason": "timeout",
            "latencyMs": 120,
            "timestamp": "2026-12-26T00:00:00Z"
        }"#;
        let parsed: ServedRouteInfo = serde_json::from_str(legacy_json).expect("legacy json");
        assert_eq!(parsed.requested_route, "");
        assert_eq!(parsed.effective_provider, "");
    }

    #[test]
    fn append_runtime_model_identity_preserves_static_prefix_and_is_idempotent() {
        let static_prefix = "Core system prompt.\n<active_tools>\n- `word__save_document`\n</active_tools>\n<user_rules>\nStay grounded.\n</user_rules>";
        let dynamic_tail = "\n<knowledge>\nCitation A\n</knowledge>";
        let mut req = ChatRequest {
            messages: vec![
                Message::system(format!("{static_prefix}{dynamic_tail}")),
                Message::user("hello"),
            ],
            tools: vec![],
        };

        append_runtime_model_identity(&mut req, "web/gemini-default", "gemini-2.5-pro");
        let after_first = req.messages[0].content.clone();
        assert!(after_first.starts_with(&format!("{static_prefix}{dynamic_tail}")));
        assert_eq!(
            after_first.matches(RUNTIME_MODEL_IDENTITY_MARKER).count(),
            1
        );

        append_runtime_model_identity(&mut req, "ollama-fallback", "gpt-oss:120b");
        let after_second = req.messages[0].content.clone();
        assert!(after_second.starts_with(&format!("{static_prefix}{dynamic_tail}")));
        assert_eq!(
            after_second.matches(RUNTIME_MODEL_IDENTITY_MARKER).count(),
            1
        );
        assert!(after_second.contains("ollama-fallback"));
        assert!(!after_second.contains("web/gemini-default"));
    }

    #[tokio::test]
    async fn allow_route_half_open_probe_does_not_clear_failures_until_real_token_and_reopens_on_fail()
    {
        let recorded = Arc::new(Mutex::new(Vec::<GatewayFallbackEvent>::new()));
        let recorded_cb = Arc::clone(&recorded);
        let fallback_cb: FallbackEventCallback = Arc::new(move |ev| {
            recorded_cb.lock().unwrap().push(ev);
        });

        let primary = FakeBackend::new(
            "web/gemini-default",
            ProviderKind::WebAccount,
            "web/gemini/4-hydrogen",
            vec![
                // Failure 1 (closed -> still closed, consecutive_failures = 1)
                Err(GatewayError::Api {
                    provider: "web/gemini-default".into(),
                    status: 502,
                    body: "STREAM_START_TIMEOUT".into(),
                }),
                // Failure 2 (consecutive_failures = 2 -> circuit opens)
                Err(GatewayError::Api {
                    provider: "web/gemini-default".into(),
                    status: 502,
                    body: "STREAM_START_TIMEOUT".into(),
                }),
                // Half-open probe #1 fails -> immediately re-opens circuit
                Err(GatewayError::Api {
                    provider: "web/gemini-default".into(),
                    status: 502,
                    body: "STREAM_START_TIMEOUT".into(),
                }),
                // Half-open probe #2 returns empty reply (0 tokens) -> must NOT reset circuit
                Ok(NormalizedChatResponse {
                    content: "   ".into(),
                    tool_calls: Vec::new(),
                    usage: Default::default(),
                    finish_reason: Some("stop".into()),
                    model: "web/gemini/4-hydrogen".into(),
                }),
                // Half-open probe #3 returns real non-empty token -> resets circuit!
                Ok(NormalizedChatResponse {
                    content: "real token recovered".into(),
                    tool_calls: Vec::new(),
                    usage: Default::default(),
                    finish_reason: Some("stop".into()),
                    model: "web/gemini/4-hydrogen".into(),
                }),
            ],
        );
        let fallback = FakeBackend::new(
            "ollama-fallback",
            ProviderKind::Ollama,
            "qwen3:8b",
            (0..5)
                .map(|i| {
                    Ok(NormalizedChatResponse {
                        content: format!("fb-{i}"),
                        tool_calls: Vec::new(),
                        usage: Default::default(),
                        finish_reason: Some("stop".into()),
                        model: "qwen3:8b".into(),
                    })
                })
                .collect(),
        );

        let gw = LlmGateway::builder()
            .add_backend(primary, None)
            .add_backend(fallback, None)
            .primary_route("web/gemini-default")
            .fallback_routes(vec!["ollama-fallback".into()])
            .circuit_breaker(2, Duration::from_secs(90))
            .on_fallback(fallback_cb)
            .build()
            .unwrap();

        let make_req = || ChatRequest {
            messages: vec![Message::user("hi")],
            tools: Vec::new(),
        };

        // Failure 1 -> circuit still closed with consecutive_failures = 1.
        let r1 = gw
            .chat_gateway(make_req(), GatewayRequestOptions::default())
            .await
            .unwrap();
        assert_eq!(r1.provider_id, "ollama-fallback");
        assert!(!gw.is_route_circuit_open("web/gemini-default"));

        // Calling allow_route_half_open_probe on a CLOSED route MUST return false and MUST NOT clear failures.
        assert!(!gw.allow_route_half_open_probe("gemini_web"));
        {
            let guard = gw.routes[0].circuit.lock().unwrap();
            assert_eq!(guard.consecutive_failures, 1);
            assert!(guard.opened_at.is_none());
            assert!(!guard.probe_allowed);
        }

        // Failure 2 -> opens circuit (consecutive_failures == 2).
        let r2 = gw
            .chat_gateway(make_req(), GatewayRequestOptions::default())
            .await
            .unwrap();
        assert_eq!(r2.provider_id, "ollama-fallback");
        assert!(gw.is_route_circuit_open("web/gemini-default"));

        // allow_route_half_open_probe on OPEN route allows 1 probe WITHOUT clearing failures/opened_at.
        assert!(gw.allow_route_half_open_probe("gemini_web"));
        assert!(gw.is_route_circuit_open("web/gemini-default"));
        {
            let guard = gw.routes[0].circuit.lock().unwrap();
            assert_eq!(guard.consecutive_failures, 2);
            assert!(guard.opened_at.is_some());
            assert!(guard.probe_allowed);
        }

        // Probe #1 fails -> immediately re-opens circuit, clears probe_allowed, emits circuit_opened=true.
        let r3 = gw
            .chat_gateway(make_req(), GatewayRequestOptions::default())
            .await
            .unwrap();
        assert_eq!(r3.provider_id, "ollama-fallback");
        assert!(gw.is_route_circuit_open("web/gemini-default"));
        {
            let guard = gw.routes[0].circuit.lock().unwrap();
            assert_eq!(guard.consecutive_failures, 3);
            assert!(!guard.probe_allowed);
            assert!(!guard.half_open_in_flight);
        }

        // Next call skips primary in 0ms (no probe allowed).
        let r4 = gw
            .chat_gateway(make_req(), GatewayRequestOptions::default())
            .await
            .unwrap();
        assert_eq!(r4.provider_id, "ollama-fallback");
        assert_eq!(r4.attempts, 1);

        // Probe #2 returns empty reply (0 tokens) -> must NOT reset circuit.
        assert!(gw.allow_route_half_open_probe("gemini_web"));
        let r5 = gw
            .chat_gateway(make_req(), GatewayRequestOptions::default())
            .await
            .unwrap();
        assert_eq!(r5.provider_id, "ollama-fallback");
        assert!(gw.is_route_circuit_open("web/gemini-default"));
        {
            let guard = gw.routes[0].circuit.lock().unwrap();
            assert_eq!(guard.consecutive_failures, 4);
            assert!(guard.opened_at.is_some());
            assert!(!guard.probe_allowed);
        }

        // Probe #3 receives real non-empty content -> resets circuit completely.
        assert!(gw.allow_route_half_open_probe("gemini_web"));
        let r6 = gw
            .chat_gateway(make_req(), GatewayRequestOptions::default())
            .await
            .unwrap();
        assert_eq!(r6.provider_id, "web/gemini-default");
        assert_eq!(r6.response.content, "real token recovered");
        assert!(!gw.is_route_circuit_open("web/gemini-default"));
        {
            let guard = gw.routes[0].circuit.lock().unwrap();
            assert_eq!(guard.consecutive_failures, 0);
            assert!(guard.opened_at.is_none());
            assert!(!guard.probe_allowed);
            assert!(!guard.half_open_in_flight);
        }
    }

    #[tokio::test]
    async fn empty_length_runaway_thinking_falls_back_and_opens_circuit_on_attempt_one() {
        let primary = FakeBackend::new(
            "ollama-primary",
            ProviderKind::Ollama,
            "deepseek-v4.1-flash",
            vec![Ok(NormalizedChatResponse {
                content: String::new(),
                tool_calls: Vec::new(),
                usage: crate::types::UsageStats {
                    prompt_tokens: 1_000,
                    completion_tokens: 32_768,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                },
                finish_reason: Some("length".to_string()),
                model: "deepseek-v4.1-flash".to_string(),
            })],
        );
        let fallback = FakeBackend::new(
            "ollama-fallback",
            ProviderKind::Ollama,
            "gpt-oss:120b",
            vec![
                Ok(NormalizedChatResponse {
                    content: "Recovered turn 1".to_string(),
                    tool_calls: Vec::new(),
                    usage: crate::types::UsageStats {
                        prompt_tokens: 1_000,
                        completion_tokens: 50,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                    },
                    finish_reason: Some("stop".to_string()),
                    model: "gpt-oss:120b".to_string(),
                }),
                Ok(NormalizedChatResponse {
                    content: "Turn 2 skipped stalled primary".to_string(),
                    tool_calls: Vec::new(),
                    usage: crate::types::UsageStats {
                        prompt_tokens: 1_000,
                        completion_tokens: 40,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                    },
                    finish_reason: Some("stop".to_string()),
                    model: "gpt-oss:120b".to_string(),
                }),
            ],
        );

        let gw = LlmGateway::builder()
            .add_backend(primary, None)
            .add_backend(fallback, None)
            .primary_route("ollama-primary")
            .fallback_routes(vec!["ollama-fallback".to_string()])
            .max_completion_tokens(Some(8_192))
            .build()
            .unwrap();

        let make_req = || ChatRequest {
            messages: vec![Message::user("draw 8x24m house")],
            tools: Vec::new(),
        };

        assert_eq!(gw.max_completion_tokens(), Some(8_192));

        // Call 1: empty finish_reason=length with 32,768 completion tokens falls back immediately
        // AND opens the circuit breaker on strike 1.
        let r1 = gw
            .chat_gateway(make_req(), GatewayRequestOptions::default())
            .await
            .unwrap();
        assert_eq!(r1.provider_id, "ollama-fallback");
        assert!(r1.fallback_used);
        assert_eq!(r1.attempts, 2);
        assert!(gw.is_route_circuit_open("ollama-primary"));
        let served = gw.last_served_route().unwrap();
        assert!(
            served
                .fallback_reason
                .as_deref()
                .is_some_and(|r| r.contains("finish_reason=length") && r.contains("32768")),
            "unexpected fallback_reason: {:?}",
            served.fallback_reason
        );

        // Call 2: skips stalled primary in 0ms (attempts == 1).
        let r2 = gw
            .chat_gateway(make_req(), GatewayRequestOptions::default())
            .await
            .unwrap();
        assert_eq!(r2.provider_id, "ollama-fallback");
        assert_eq!(r2.attempts, 1);
    }
}
