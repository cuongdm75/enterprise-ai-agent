use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, OnceLock, RwLock};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::types::{ProviderKind, UsageStats};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ModelPricing {
    pub input_per_million_usd: f64,
    pub output_per_million_usd: f64,
    #[serde(default)]
    pub cache_read_per_million_usd: Option<f64>,
}

impl ModelPricing {
    pub const fn new(input_per_million_usd: f64, output_per_million_usd: f64) -> Self {
        Self {
            input_per_million_usd,
            output_per_million_usd,
            cache_read_per_million_usd: None,
        }
    }

    pub const fn with_cache_read(mut self, cache_read_per_million_usd: f64) -> Self {
        self.cache_read_per_million_usd = Some(cache_read_per_million_usd);
        self
    }

    pub const fn free() -> Self {
        Self::new(0.0, 0.0)
    }

    /// Default cache-write rate per 1M tokens (Anthropic 5-minute ephemeral cache write = 1.25x input rate).
    pub fn cache_write_per_million_usd(&self) -> f64 {
        self.input_per_million_usd * 1.25
    }

    /// Computes cost assuming `usage.prompt_tokens` already excludes `cache_read_tokens`
    /// (Anthropic semantics). Prefer [`Self::compute_cost_for_provider`] when the provider
    /// kind is known so OpenAI/Gemini cached tokens are not double-counted.
    pub fn compute_cost(&self, usage: &UsageStats) -> f64 {
        self.compute_cost_with_rates(usage, false, None)
    }

    /// Computes cost taking provider-specific token accounting into account:
    /// - OpenAI & Gemini include `cache_read_tokens` inside `prompt_tokens`, so uncached
    ///   input tokens are `prompt_tokens.saturating_sub(cache_read_tokens)`.
    /// - Anthropic reports `prompt_tokens` as uncached input only, and charges
    ///   `cache_write_tokens` at `cache_write_per_million_usd` (default 1.25x input rate).
    pub fn compute_cost_for_provider(&self, provider_kind: ProviderKind, usage: &UsageStats) -> f64 {
        self.compute_cost_for_provider_with_cache_write(provider_kind, usage, None)
    }

    pub fn compute_cost_for_provider_with_cache_write(
        &self,
        provider_kind: ProviderKind,
        usage: &UsageStats,
        cache_write_rate_override: Option<f64>,
    ) -> f64 {
        let prompt_includes_cache_read = matches!(
            provider_kind,
            ProviderKind::OpenAiCompatible
                | ProviderKind::Gemini
                | ProviderKind::LocalBridge
                | ProviderKind::Ollama
        );
        self.compute_cost_with_rates(usage, prompt_includes_cache_read, cache_write_rate_override)
    }

    fn compute_cost_with_rates(
        &self,
        usage: &UsageStats,
        prompt_includes_cache_read: bool,
        cache_write_rate_override: Option<f64>,
    ) -> f64 {
        let uncached_prompt_tokens = if prompt_includes_cache_read {
            usage.prompt_tokens.saturating_sub(usage.cache_read_tokens)
        } else {
            usage.prompt_tokens
        };
        let input_cost =
            (uncached_prompt_tokens as f64 / 1_000_000.0) * self.input_per_million_usd;
        let output_cost =
            (usage.completion_tokens as f64 / 1_000_000.0) * self.output_per_million_usd;
        let cache_read_cost = if usage.cache_read_tokens > 0 {
            let rate = self
                .cache_read_per_million_usd
                .unwrap_or(self.input_per_million_usd);
            (usage.cache_read_tokens as f64 / 1_000_000.0) * rate
        } else {
            0.0
        };
        let cache_write_cost = if usage.cache_write_tokens > 0 {
            let rate = cache_write_rate_override.unwrap_or_else(|| self.cache_write_per_million_usd());
            (usage.cache_write_tokens as f64 / 1_000_000.0) * rate
        } else {
            0.0
        };
        input_cost + output_cost + cache_read_cost + cache_write_cost
    }
}

#[derive(Debug, Clone)]
pub struct PricingCatalog {
    entries: BTreeMap<String, ModelPricing>,
    cache_write_rates: BTreeMap<String, f64>,
}

impl Default for PricingCatalog {
    fn default() -> Self {
        let mut catalog = Self {
            entries: BTreeMap::new(),
            cache_write_rates: BTreeMap::new(),
        };
        // OpenAI rates (USD per 1M tokens)
        catalog.insert_builtin("gpt-4o", ModelPricing::new(2.50, 10.00).with_cache_read(1.25));
        catalog.insert_builtin(
            "gpt-4o-mini",
            ModelPricing::new(0.15, 0.60).with_cache_read(0.075),
        );
        catalog.insert_builtin("gpt-4.1", ModelPricing::new(2.00, 8.00).with_cache_read(0.50));
        catalog.insert_builtin(
            "gpt-4.1-mini",
            ModelPricing::new(0.40, 1.60).with_cache_read(0.10),
        );
        catalog.insert_builtin("o3-mini", ModelPricing::new(1.10, 4.40).with_cache_read(0.55));
        catalog.insert_builtin("o4-mini", ModelPricing::new(1.10, 4.40).with_cache_read(0.275));
        catalog.insert_builtin("gpt-5", ModelPricing::new(1.25, 10.00).with_cache_read(0.125));

        // Anthropic rates (USD per 1M tokens)
        catalog.insert_builtin(
            "claude-opus-4",
            ModelPricing::new(15.00, 75.00).with_cache_read(1.50),
        );
        catalog.set_cache_write_override("claude-opus-4", 18.75);
        catalog.insert_builtin(
            "claude-sonnet-4",
            ModelPricing::new(3.00, 15.00).with_cache_read(0.30),
        );
        catalog.set_cache_write_override("claude-sonnet-4", 3.75);
        catalog.insert_builtin(
            "claude-3-7-sonnet",
            ModelPricing::new(3.00, 15.00).with_cache_read(0.30),
        );
        catalog.set_cache_write_override("claude-3-7-sonnet", 3.75);
        catalog.insert_builtin(
            "claude-3-5-sonnet",
            ModelPricing::new(3.00, 15.00).with_cache_read(0.30),
        );
        catalog.set_cache_write_override("claude-3-5-sonnet", 3.75);
        catalog.insert_builtin(
            "claude-3-5-haiku",
            ModelPricing::new(0.80, 4.00).with_cache_read(0.08),
        );
        catalog.set_cache_write_override("claude-3-5-haiku", 1.00);

        // Gemini rates (USD per 1M tokens)
        catalog.insert_builtin(
            "gemini-2.5-pro",
            ModelPricing::new(1.25, 10.00).with_cache_read(0.31),
        );
        catalog.insert_builtin(
            "gemini-2.5-flash",
            ModelPricing::new(0.30, 2.50).with_cache_read(0.075),
        );
        catalog.insert_builtin(
            "gemini-2.0-flash",
            ModelPricing::new(0.10, 0.40).with_cache_read(0.025),
        );
        catalog.insert_builtin(
            "gemini-1.5-pro",
            ModelPricing::new(1.25, 5.00).with_cache_read(0.3125),
        );

        // Embedding model rates (USD per 1M input tokens)
        catalog.insert_builtin("text-embedding-3-small", ModelPricing::new(0.02, 0.0));
        catalog.insert_builtin("text-embedding-3-large", ModelPricing::new(0.13, 0.0));
        catalog.insert_builtin("text-embedding-ada-002", ModelPricing::new(0.10, 0.0));
        catalog.insert_builtin("gemini-embedding-001", ModelPricing::new(0.15, 0.0));
        catalog.insert_builtin("text-embedding-004", ModelPricing::free());

        // Local / Ollama / Bridge / Web Subscription defaults ($0.0)
        catalog.insert_builtin("local-fallback-384", ModelPricing::free());
        catalog.insert_builtin("scripted", ModelPricing::free());
        catalog.insert_builtin("ollama", ModelPricing::free());
        catalog.insert_builtin("local", ModelPricing::free());
        catalog.insert_builtin("bridge", ModelPricing::free());
        catalog.insert_builtin("web/chatgpt-default", ModelPricing::free());
        catalog.insert_builtin("web/claude-default", ModelPricing::free());
        catalog.insert_builtin("web/gemini-default", ModelPricing::free());
        catalog.insert_builtin("web/", ModelPricing::free());

        catalog
    }
}

impl PricingCatalog {
    pub fn new() -> Self {
        Self::default()
    }

    fn insert_builtin(&mut self, model: &str, pricing: ModelPricing) {
        self.entries.insert(model.trim().to_ascii_lowercase(), pricing);
    }

    pub fn with_override(mut self, model: impl AsRef<str>, pricing: ModelPricing) -> Self {
        self.set_override(model, pricing);
        self
    }

    pub fn set_override(&mut self, model: impl AsRef<str>, pricing: ModelPricing) {
        let key = model.as_ref().trim().to_ascii_lowercase();
        if !key.is_empty() {
            self.entries.insert(key, pricing);
        }
    }

    pub fn set_cache_write_override(
        &mut self,
        model: impl AsRef<str>,
        cache_write_per_million_usd: f64,
    ) {
        let key = model.as_ref().trim().to_ascii_lowercase();
        if !key.is_empty() {
            self.cache_write_rates
                .insert(key, cache_write_per_million_usd);
        }
    }

    pub fn lookup_cache_write_per_million_usd(&self, model: &str) -> Option<f64> {
        let lower = model.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return None;
        }
        if let Some(&exact) = self.cache_write_rates.get(&lower) {
            return Some(exact);
        }
        let mut best: Option<(usize, f64)> = None;
        for (pattern, &rate) in &self.cache_write_rates {
            if lower.starts_with(pattern.as_str()) {
                let len = pattern.len();
                if best.is_none_or(|(best_len, _)| len > best_len) {
                    best = Some((len, rate));
                }
            }
        }
        best.map(|(_, r)| r)
    }

    pub fn lookup(&self, model: &str) -> ModelPricing {
        let lower = model.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return ModelPricing::free();
        }
        if let Some(exact) = self.entries.get(&lower) {
            return *exact;
        }
        let mut best: Option<(usize, ModelPricing)> = None;
        for (pattern, pricing) in &self.entries {
            if lower.starts_with(pattern.as_str()) {
                let len = pattern.len();
                if best.is_none_or(|(best_len, _)| len > best_len) {
                    best = Some((len, *pricing));
                }
            }
        }
        best.map(|(_, p)| p).unwrap_or_else(ModelPricing::free)
    }

    pub fn estimate_cost_usd(&self, model: &str, usage: &UsageStats) -> f64 {
        self.lookup(model).compute_cost(usage)
    }

    pub fn estimate_cost_for_provider_usd(
        &self,
        provider_kind: ProviderKind,
        model: &str,
        pricing_override: Option<ModelPricing>,
        usage: &UsageStats,
    ) -> f64 {
        let pricing = pricing_override.unwrap_or_else(|| self.lookup(model));
        let cw_override = if pricing_override.is_some() || usage.cache_write_tokens == 0 {
            None
        } else {
            self.lookup_cache_write_per_million_usd(model)
        };
        pricing.compute_cost_for_provider_with_cache_write(provider_kind, usage, cw_override)
    }
}

static DEFAULT_PRICING_CATALOG: OnceLock<PricingCatalog> = OnceLock::new();

pub fn estimate_cost_usd(model: &str, prompt_tokens: u64, completion_tokens: u64) -> f64 {
    let catalog = DEFAULT_PRICING_CATALOG.get_or_init(PricingCatalog::default);
    catalog.estimate_cost_usd(
        model,
        &UsageStats {
            prompt_tokens,
            completion_tokens,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        },
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallRecord {
    pub timestamp: DateTime<Utc>,
    pub provider_id: String,
    pub provider_kind: ProviderKind,
    pub model: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub cost_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_label: Option<String>,
    pub latency_ms: u64,
    pub success: bool,
    pub fallback_used: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProviderUsageSummary {
    pub calls: usize,
    pub successful_calls: usize,
    pub failed_calls: usize,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cost_usd: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UsageLedgerSnapshot {
    pub total_calls: usize,
    pub successful_calls: usize,
    pub failed_calls: usize,
    pub fallback_calls: usize,
    pub total_prompt_tokens: u64,
    pub total_completion_tokens: u64,
    pub total_cache_read_tokens: u64,
    pub total_cache_write_tokens: u64,
    pub total_cost_usd: f64,
    pub by_provider: BTreeMap<String, ProviderUsageSummary>,
    pub recent_records: Vec<CallRecord>,
}

pub const DEFAULT_MAX_RECENT_RECORDS: usize = 512;

#[derive(Debug)]
struct UsageLedgerInner {
    records: VecDeque<CallRecord>,
    max_records: usize,
    totals: UsageLedgerSnapshot,
}

impl Default for UsageLedgerInner {
    fn default() -> Self {
        Self {
            records: VecDeque::new(),
            max_records: DEFAULT_MAX_RECENT_RECORDS,
            totals: UsageLedgerSnapshot::default(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct UsageLedger {
    inner: Arc<RwLock<UsageLedgerInner>>,
}

impl UsageLedger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_max_records(max_records: usize) -> Self {
        Self {
            inner: Arc::new(RwLock::new(UsageLedgerInner {
                records: VecDeque::with_capacity(max_records.min(DEFAULT_MAX_RECENT_RECORDS)),
                max_records: max_records.max(1),
                totals: UsageLedgerSnapshot::default(),
            })),
        }
    }

    pub fn record(&self, record: CallRecord) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let totals = &mut guard.totals;
        totals.total_calls += 1;
        if record.success {
            totals.successful_calls += 1;
        } else {
            totals.failed_calls += 1;
        }
        if record.fallback_used {
            totals.fallback_calls += 1;
        }
        totals.total_prompt_tokens += record.prompt_tokens;
        totals.total_completion_tokens += record.completion_tokens;
        totals.total_cache_read_tokens += record.cache_read_tokens;
        totals.total_cache_write_tokens += record.cache_write_tokens;
        totals.total_cost_usd += record.cost_usd;

        let entry = totals
            .by_provider
            .entry(record.provider_id.clone())
            .or_default();
        entry.calls += 1;
        if record.success {
            entry.successful_calls += 1;
        } else {
            entry.failed_calls += 1;
        }
        entry.prompt_tokens += record.prompt_tokens;
        entry.completion_tokens += record.completion_tokens;
        entry.cost_usd += record.cost_usd;

        let max_records = guard.max_records;
        if guard.records.len() >= max_records {
            guard.records.pop_front();
        }
        guard.records.push_back(record);
    }

    pub fn clear(&self) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.records.clear();
        guard.totals = UsageLedgerSnapshot::default();
    }

    pub fn snapshot(&self) -> UsageLedgerSnapshot {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let mut snap = guard.totals.clone();
        snap.recent_records = guard.records.iter().cloned().collect();
        snap
    }

    pub fn totals(&self) -> UsageLedgerSnapshot {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let mut snap = guard.totals.clone();
        snap.recent_records.clear();
        snap
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pricing_catalog_exact_prefix_override_and_free_fallback() {
        let catalog = PricingCatalog::default();
        let mini = catalog.lookup("gpt-4o-mini-2024-07-18");
        assert!((mini.input_per_million_usd - 0.15).abs() < 1e-9);

        let claude = catalog.lookup("CLAUDE-3-5-SONNET-20241022");
        assert!((claude.output_per_million_usd - 15.0).abs() < 1e-9);

        let local = catalog.lookup("qwen3:8b");
        assert_eq!(local, ModelPricing::free());

        let overridden = catalog.with_override("qwen3:8b", ModelPricing::new(0.5, 1.5));
        assert!((overridden.lookup("qwen3:8b").input_per_million_usd - 0.5).abs() < 1e-9);

        let cost = estimate_cost_usd("gpt-4o-mini", 1_000_000, 1_000_000);
        assert!((cost - 0.75).abs() < 1e-9);
        assert_eq!(estimate_cost_usd("scripted-m1", 5000, 2000), 0.0);
    }

    #[test]
    fn usage_ledger_accumulates_records_by_provider() {
        let ledger = UsageLedger::new();
        ledger.record(CallRecord {
            timestamp: Utc::now(),
            provider_id: "anthropic-primary".to_string(),
            provider_kind: ProviderKind::Anthropic,
            model: "claude-sonnet-4".to_string(),
            prompt_tokens: 0,
            completion_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            cost_usd: 0.0,
            cost_label: None,
            latency_ms: 12,
            success: false,
            fallback_used: false,
            error: Some("503".to_string()),
        });
        ledger.record(CallRecord {
            timestamp: Utc::now(),
            provider_id: "openai-fallback".to_string(),
            provider_kind: ProviderKind::OpenAiCompatible,
            model: "gpt-4o-mini".to_string(),
            prompt_tokens: 1000,
            completion_tokens: 500,
            cache_read_tokens: 200,
            cache_write_tokens: 0,
            cost_usd: 0.00045,
            cost_label: None,
            latency_ms: 45,
            success: true,
            fallback_used: true,
            error: None,
        });

        let snap = ledger.snapshot();
        assert_eq!(snap.total_calls, 2);
        assert_eq!(snap.successful_calls, 1);
        assert_eq!(snap.failed_calls, 1);
        assert_eq!(snap.fallback_calls, 1);
        assert_eq!(snap.total_prompt_tokens, 1000);
        assert_eq!(snap.total_completion_tokens, 500);
        assert_eq!(snap.total_cache_read_tokens, 200);
        assert_eq!(snap.by_provider["anthropic-primary"].failed_calls, 1);
        assert_eq!(snap.by_provider["openai-fallback"].successful_calls, 1);
    }

    #[test]
    fn usage_ledger_caps_recent_records_while_preserving_running_totals() {
        let ledger = UsageLedger::with_max_records(2);
        for i in 0..5u64 {
            ledger.record(CallRecord {
                timestamp: Utc::now(),
                provider_id: "p1".to_string(),
                provider_kind: ProviderKind::OpenAiCompatible,
                model: "gpt-4o-mini".to_string(),
                prompt_tokens: 10,
                completion_tokens: 5,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                cost_usd: 0.01,
                cost_label: None,
                latency_ms: i,
                success: true,
                fallback_used: false,
                error: None,
            });
        }
        let snap = ledger.snapshot();
        assert_eq!(snap.total_calls, 5);
        assert_eq!(snap.total_prompt_tokens, 50);
        assert_eq!(snap.total_completion_tokens, 25);
        assert!((snap.total_cost_usd - 0.05).abs() < 1e-9);
        assert_eq!(snap.recent_records.len(), 2);
        assert_eq!(snap.recent_records[0].latency_ms, 3);
        assert_eq!(snap.recent_records[1].latency_ms, 4);

        let totals = ledger.totals();
        assert_eq!(totals.total_calls, 5);
        assert_eq!(totals.total_prompt_tokens, 50);
        assert_eq!(totals.total_completion_tokens, 25);
        assert!((totals.total_cost_usd - 0.05).abs() < 1e-9);
        assert!(totals.recent_records.is_empty());
        assert_eq!(totals.by_provider["p1"].calls, 5);
    }

    #[test]
    fn provider_aware_cost_avoids_double_counting_cached_tokens_and_charges_cache_writes() {
        let catalog = PricingCatalog::default();

        // OpenAI: prompt_tokens (1_000_000) INCLUDES cache_read_tokens (600_000).
        // gpt-4o: input $2.50/M, output $10.00/M, cache_read $1.25/M.
        // Expected: 400k uncached * $2.50/M ($1.00) + 600k cached * $1.25/M ($0.75) + 100k out * $10/M ($1.00) = $2.75.
        let openai_usage = UsageStats {
            prompt_tokens: 1_000_000,
            completion_tokens: 100_000,
            cache_read_tokens: 600_000,
            cache_write_tokens: 0,
        };
        let oa_cost = catalog.estimate_cost_for_provider_usd(
            ProviderKind::OpenAiCompatible,
            "gpt-4o",
            None,
            &openai_usage,
        );
        assert!((oa_cost - 2.75).abs() < 1e-9, "got {oa_cost}");

        // Gemini: prompt_tokens (1_000_000) INCLUDES cache_read_tokens (500_000).
        // gemini-2.5-pro: input $1.25/M, output $10.00/M, cache_read $0.31/M.
        // Expected: 500k * $1.25/M ($0.625) + 500k * $0.31/M ($0.155) = $0.78.
        let gemini_usage = UsageStats {
            prompt_tokens: 1_000_000,
            completion_tokens: 0,
            cache_read_tokens: 500_000,
            cache_write_tokens: 0,
        };
        let gem_cost = catalog.estimate_cost_for_provider_usd(
            ProviderKind::Gemini,
            "gemini-2.5-pro",
            None,
            &gemini_usage,
        );
        assert!((gem_cost - 0.78).abs() < 1e-9, "got {gem_cost}");

        // Anthropic: prompt_tokens excludes cache_read and cache_write.
        // claude-sonnet-4: input $3.00/M, output $15.00/M, cache_read $0.30/M, cache_write $3.75/M.
        // Expected: 100k * $3 ($0.30) + 500k * $0.30 ($0.15) + 200k * $3.75 ($0.75) = $1.20.
        let anthropic_usage = UsageStats {
            prompt_tokens: 100_000,
            completion_tokens: 0,
            cache_read_tokens: 500_000,
            cache_write_tokens: 200_000,
        };
        let ant_cost = catalog.estimate_cost_for_provider_usd(
            ProviderKind::Anthropic,
            "claude-sonnet-4",
            None,
            &anthropic_usage,
        );
        assert!((ant_cost - 1.20).abs() < 1e-9, "got {ant_cost}");
    }
}
