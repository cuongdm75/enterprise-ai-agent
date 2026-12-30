//! Sticky tool tracking (TTL window across turns) and bounded turn-level
//! tool selection (pinned meta-tools + active sticky + hybrid retrieved).

use std::collections::{HashMap, HashSet};

use agent_types::ToolSpec;

use crate::domain::{ActionGroup, AppDomain};
use crate::error::Result;
use crate::meta_tools::{meta_tool_specs, meta_tool_specs_aggressive, meta_tool_specs_minified};
use crate::overrides::ToolExposureTier;
use crate::registry::ToolRegistry;
use crate::retriever::HybridRetriever;
use crate::routing_cache::SemanticRoutingCache;

/// Minimum per-turn tool cap enforced by [`select_scoped_turn_tools`].
pub const SCOPED_TURN_MIN_TOOLS: usize = 5;

/// Maximum per-turn tool cap enforced by [`select_scoped_turn_tools`].
pub const SCOPED_TURN_MAX_TOOLS: usize = 10;

#[derive(Debug, Clone)]
struct StickyEntry {
    expires_at_turn: usize,
    last_touched_turn: usize,
    seq: u64,
    unlocked_by_meta: bool,
    used_count: usize,
}

/// Tracks recently executed and meta-tool-unlocked tools across turns using a
/// sliding TTL window (default 3-5 turns) so multi-step workflows retain their
/// working toolset without overflowing the LLM context window.
#[derive(Debug, Clone)]
pub struct StickyToolTracker {
    window_turns: usize,
    current_turn: usize,
    next_seq: u64,
    entries: HashMap<String, StickyEntry>,
    unlocked_escape_hatch_servers: HashSet<String>,
    pinned_unminified_tools: HashSet<String>,
    pinned_lifecycle: HashSet<String>,
    pinned_lifecycle_order: Vec<String>,
}

impl Default for StickyToolTracker {
    fn default() -> Self {
        Self::new(5)
    }
}

impl StickyToolTracker {
    /// Creates a new tracker retaining tools for `window_turns` turns after each use or unlock.
    pub fn new(window_turns: usize) -> Self {
        Self {
            window_turns,
            current_turn: 0,
            next_seq: 0,
            entries: HashMap::new(),
            unlocked_escape_hatch_servers: HashSet::new(),
            pinned_unminified_tools: HashSet::new(),
            pinned_lifecycle: HashSet::new(),
            pinned_lifecycle_order: Vec::new(),
        }
    }

    /// Pins a domain lifecycle tool so it is never evicted by the TTL window
    /// and is always inserted right after discovery meta-tools when allowed.
    pub fn pin_lifecycle(&mut self, full_name: &str) {
        let trimmed = full_name.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.pinned_lifecycle.insert(trimmed.to_string()) {
            self.pinned_lifecycle_order.push(trimmed.to_string());
        }
    }

    /// Pins multiple lifecycle tools at once, preserving caller priority order.
    pub fn pin_lifecycle_many<I>(&mut self, names: I)
    where
        I: IntoIterator<Item = String>,
    {
        for name in names {
            self.pin_lifecycle(&name);
        }
    }

    /// Removes a lifecycle pin for `full_name`.
    pub fn unpin_lifecycle(&mut self, full_name: &str) {
        if self.pinned_lifecycle.remove(full_name) {
            self.pinned_lifecycle_order.retain(|n| n != full_name);
        }
    }

    /// Returns `true` if `full_name` is pinned as a TTL-exempt lifecycle tool.
    pub fn is_lifecycle_pinned(&self, full_name: &str) -> bool {
        self.pinned_lifecycle.contains(full_name)
    }

    /// Returns lifecycle-pinned tool names in deterministic insertion priority order.
    pub fn lifecycle_pinned_tools(&self) -> &[String] {
        &self.pinned_lifecycle_order
    }

    /// Explicitly unlocks Tier-3 raw Craft MCP escape-hatch tools for `server`.
    pub fn unlock_escape_hatch(&mut self, server: &str) {
        let norm = server.trim().to_ascii_lowercase();
        if !norm.is_empty() {
            self.unlocked_escape_hatch_servers.insert(norm);
        }
    }

    /// Returns `true` if Tier-3 escape-hatch tools have been unlocked for `server`.
    pub fn is_escape_hatch_unlocked(&self, server: &str) -> bool {
        self.unlocked_escape_hatch_servers
            .contains(&server.trim().to_ascii_lowercase())
    }

    /// Returns the set of normalized server IDs whose escape hatch is unlocked.
    pub fn unlocked_escape_hatch_servers(&self) -> &HashSet<String> {
        &self.unlocked_escape_hatch_servers
    }

    /// Unlocks `tool_name` and pins it so its full unminified JSON schema is sent
    /// on the next turn (used during targeted validation retries).
    pub fn unlock_pinned_unminified(&mut self, tool_name: &str) {
        self.unlock(tool_name);
        if !tool_name.trim().is_empty() {
            self.pinned_unminified_tools.insert(tool_name.to_string());
        }
    }

    /// Returns `true` if `tool_name` is pinned for unminified schema delivery.
    pub fn is_pinned_unminified(&self, tool_name: &str) -> bool {
        self.pinned_unminified_tools.contains(tool_name)
    }

    /// Removes the unminified schema pin for `tool_name` (e.g. after successful call).
    pub fn clear_pinned_unminified(&mut self, tool_name: &str) {
        self.pinned_unminified_tools.remove(tool_name);
    }

    /// Configured sticky turn window size.
    pub fn window_turns(&self) -> usize {
        self.window_turns
    }

    /// Current logical turn counter.
    pub fn current_turn(&self) -> usize {
        self.current_turn
    }

    /// Advances the logical turn counter by 1 and evicts entries whose TTL expired.
    pub fn advance_turn(&mut self) {
        self.current_turn = self.current_turn.saturating_add(1);
        let turn = self.current_turn;
        self.entries.retain(|_, entry| entry.expires_at_turn >= turn);
    }

    /// Marks `full_name` as used in the current turn, refreshing its TTL.
    pub fn record_used(&mut self, full_name: &str) {
        self.touch(full_name, false, true);
    }

    /// Marks `full_name` as unlocked by a meta-tool in the current turn, refreshing its TTL.
    pub fn unlock(&mut self, full_name: &str) {
        self.touch(full_name, true, false);
    }

    /// Unlocks multiple tool names at once, preserving the caller's priority order
    /// (earlier entries retain higher priority than later entries when capped).
    pub fn unlock_many<I>(&mut self, names: I)
    where
        I: IntoIterator<Item = String>,
    {
        let mut seen = HashSet::new();
        let mut ordered = Vec::new();
        for name in names {
            if seen.insert(name.clone()) {
                ordered.push(name);
            }
        }
        for name in ordered.into_iter().rev() {
            self.unlock(&name);
        }
    }

    fn touch(&mut self, full_name: &str, from_meta: bool, increment_use: bool) {
        self.next_seq = self.next_seq.saturating_add(1);
        let seq = self.next_seq;
        let turn = self.current_turn;
        let expires = turn.saturating_add(self.window_turns);

        let entry = self
            .entries
            .entry(full_name.to_string())
            .or_insert(StickyEntry {
                expires_at_turn: expires,
                last_touched_turn: turn,
                seq,
                unlocked_by_meta: from_meta,
                used_count: 0,
            });

        entry.expires_at_turn = expires;
        entry.last_touched_turn = turn;
        entry.seq = seq;
        if from_meta {
            entry.unlocked_by_meta = true;
        }
        if increment_use {
            entry.used_count = entry.used_count.saturating_add(1);
        }
    }

    /// Returns `true` if `full_name` is currently active in the sticky window
    /// or pinned as a TTL-exempt lifecycle tool.
    pub fn is_active(&self, full_name: &str) -> bool {
        self.pinned_lifecycle.contains(full_name)
            || self
                .entries
                .get(full_name)
                .is_some_and(|e| e.expires_at_turn >= self.current_turn)
    }

    /// Returns active tool full names ordered by recency and usage.
    pub fn active_tools(&self) -> Vec<String> {
        let mut active: Vec<(&String, &StickyEntry)> = self
            .entries
            .iter()
            .filter(|(_, e)| e.expires_at_turn >= self.current_turn)
            .collect();

        active.sort_by(|(name_a, a), (name_b, b)| {
            b.last_touched_turn
                .cmp(&a.last_touched_turn)
                .then_with(|| b.used_count.cmp(&a.used_count))
                .then_with(|| b.seq.cmp(&a.seq))
                .then_with(|| name_a.cmp(name_b))
        });

        active.into_iter().map(|(k, _)| k.clone()).collect()
    }
}

/// Result of assembling the active toolset for a single LLM turn.
#[derive(Debug, Clone)]
pub struct TurnToolSelection {
    /// Deduplicated, capped list of [`ToolSpec`]s ready for the LLM request.
    pub tools: Vec<ToolSpec>,
    /// Number of pinned discovery meta-tools included.
    pub meta_tool_count: usize,
    /// Number of sticky/meta-unlocked tools included.
    pub sticky_count: usize,
    /// Number of freshly retrieved tools included.
    pub retrieved_count: usize,
}

/// Assembles the capped per-turn toolset (`total_limit`, typically 10-15):
/// 1. 2 pinned discovery meta-tools (`search_available_tools`, `activate_app_domain`)
/// 2. Active sticky / meta-unlocked tools from [`StickyToolTracker`]
/// 3. Top-K hybrid-retrieved tools matching `user_query` and optional `domain_hint`
///
/// Deduplicates by tool name and lazily materializes JSON schemas only for selected tools.
pub fn select_turn_tools(
    registry: &ToolRegistry,
    retriever: &HybridRetriever,
    tracker: &StickyToolTracker,
    user_query: &str,
    domain_hint: Option<AppDomain>,
    total_limit: usize,
) -> Result<TurnToolSelection> {
    select_turn_tools_with_cache(
        registry,
        retriever,
        tracker,
        user_query,
        domain_hint,
        total_limit,
        None,
        false,
    )
}

/// Same as [`select_turn_tools`], but applies [`minify_tool_specs`] to every
/// selected [`ToolSpec`] to reduce prompt token usage while keeping schemas valid.
pub fn select_turn_tools_with_minification(
    registry: &ToolRegistry,
    retriever: &HybridRetriever,
    tracker: &StickyToolTracker,
    user_query: &str,
    domain_hint: Option<AppDomain>,
    total_limit: usize,
) -> Result<TurnToolSelection> {
    select_turn_tools_with_cache(
        registry,
        retriever,
        tracker,
        user_query,
        domain_hint,
        total_limit,
        None,
        true,
    )
}

/// Assembles the capped per-turn toolset with optional [`SemanticRoutingCache`]
/// lookup/recording and optional [`ToolSpec`] schema minification.
#[allow(clippy::too_many_arguments)]
pub fn select_turn_tools_with_cache(
    registry: &ToolRegistry,
    retriever: &HybridRetriever,
    tracker: &StickyToolTracker,
    user_query: &str,
    domain_hint: Option<AppDomain>,
    total_limit: usize,
    cache: Option<&mut SemanticRoutingCache>,
    minify: bool,
) -> Result<TurnToolSelection> {
    let domains: Vec<AppDomain> = domain_hint.into_iter().collect();
    select_turn_tools_with_cache_for_servers(
        registry,
        retriever,
        tracker,
        user_query,
        &domains,
        None,
        total_limit,
        cache,
        minify,
    )
}

/// Assembles the capped per-turn toolset with optional multi-domain hints,
/// server allowlist filtering (`allowed_servers`), [`SemanticRoutingCache`] lookup/recording,
/// and optional [`ToolSpec`] schema minification.
///
/// When `allowed_servers` is `Some(&[])`, returns an empty [`TurnToolSelection`] (no meta-tools,
/// no sticky tools, no retrieved MCP tools) so pure-text / builtin-only turns carry zero MCP bloat.
#[allow(clippy::too_many_arguments)]
pub fn select_turn_tools_with_cache_for_servers(
    registry: &ToolRegistry,
    retriever: &HybridRetriever,
    tracker: &StickyToolTracker,
    user_query: &str,
    domain_hints: &[AppDomain],
    allowed_servers: Option<&[String]>,
    total_limit: usize,
    cache: Option<&mut SemanticRoutingCache>,
    minify: bool,
) -> Result<TurnToolSelection> {
    let allowed_set: Option<HashSet<String>> = allowed_servers.map(|srvs| {
        srvs.iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    });
    if let Some(ref set) = allowed_set
        && set.is_empty()
    {
        return Ok(TurnToolSelection {
            tools: Vec::new(),
            meta_tool_count: 0,
            sticky_count: 0,
            retrieved_count: 0,
        });
    }

    let cap = total_limit.max(2);
    let mut selected = Vec::with_capacity(cap);
    let mut seen = HashSet::with_capacity(cap);

    // 1. Pinned discovery meta-tools (cached raw or minified).
    let mut meta_tool_count = 0usize;
    let pinned_meta = if minify {
        meta_tool_specs_minified()
    } else {
        meta_tool_specs()
    };
    for spec in pinned_meta {
        if selected.len() >= cap {
            break;
        }
        if seen.insert(spec.name.clone()) {
            selected.push(spec);
            meta_tool_count += 1;
        }
    }

    // 1b. TTL-exempt lifecycle-pinned tools (inserted right after meta-tools, filtered by allowed_servers if set).
    let mut sticky_count = 0usize;
    for full_name in tracker.lifecycle_pinned_tools() {
        if selected.len() >= cap {
            break;
        }
        if seen.contains(full_name) {
            continue;
        }
        if let Some(idx) = registry.index_of(full_name) {
            if let Some(ref set) = allowed_set
                && let Some(entry) = registry.entries.get(idx)
                && !set.contains(&entry.server_id.to_ascii_lowercase())
            {
                continue;
            }
            let spec = if minify && !tracker.is_pinned_unminified(full_name) {
                registry.to_minified_tool_spec(idx)?
            } else {
                registry.to_tool_spec(idx)?
            };
            seen.insert(spec.name.clone());
            selected.push(spec);
            sticky_count += 1;
        }
    }

    // 2. Active sticky and meta-unlocked tools (filtered by allowed_servers if set).
    for full_name in tracker.active_tools() {
        if selected.len() >= cap {
            break;
        }
        if seen.contains(&full_name) {
            continue;
        }
        if let Some(idx) = registry.index_of(&full_name) {
            if let Some(ref set) = allowed_set
                && let Some(entry) = registry.entries.get(idx)
                && !set.contains(&entry.server_id.to_ascii_lowercase())
            {
                continue;
            }
            let spec = if minify && !tracker.is_pinned_unminified(&full_name) {
                registry.to_minified_tool_spec(idx)?
            } else {
                registry.to_tool_spec(idx)?
            };
            seen.insert(spec.name.clone());
            selected.push(spec);
            sticky_count += 1;
        }
    }

    // 3. Top-K hybrid-retrieved tools filling remaining budget.
    let mut retrieved_count = 0usize;
    let remaining = cap.saturating_sub(selected.len());
    if remaining > 0 {
        let fetch_k = remaining.saturating_add(sticky_count).saturating_add(4);
        let hits = retriever.search_with_cache_for_servers(
            user_query,
            domain_hints,
            allowed_servers,
            fetch_k,
            cache,
        )?;
        for hit in hits {
            if selected.len() >= cap {
                break;
            }
            if let Some(entry) = registry.entries.get(hit.index)
                && entry.exposure_tier == ToolExposureTier::EscapeHatch
                && !tracker.is_escape_hatch_unlocked(&entry.server_id)
                && !tracker.is_active(&entry.full_name)
            {
                continue;
            }
            if seen.insert(hit.full_name.clone()) {
                let spec = if minify && !tracker.is_pinned_unminified(&hit.full_name) {
                    registry.to_minified_tool_spec(hit.index)?
                } else {
                    registry.to_tool_spec(hit.index)?
                };
                selected.push(spec);
                retrieved_count += 1;
            }
        }
    }

    Ok(TurnToolSelection {
        tools: selected,
        meta_tool_count,
        sticky_count,
        retrieved_count,
    })
}

/// Options for domain + action-group scoped turn tool retrieval.
#[derive(Debug, Clone)]
pub struct ScopedTurnRetrievalOptions<'a> {
    /// Optional 2-tier hierarchical domain scope (e.g. `"office.spreadsheet"`, `"cad.drawing"`, `"re.craft_anything"`).
    pub domain_scope: Option<&'a str>,
    /// Optional explicit action group (`Inspect`, `WriteData`, `StyleLayout`, `ConvertExport`).
    /// When `None`, inferred automatically from `user_query` when possible.
    pub action_group: Option<ActionGroup>,
    /// Optional allowlist of active/installed app or server IDs.
    /// When `Some(&[])`, returns an empty [`TurnToolSelection`].
    pub active_apps: Option<&'a [String]>,
    /// Desired total tool budget for the LLM turn, clamped to `[5, 10]`
    /// ([`SCOPED_TURN_MIN_TOOLS`]..=[`SCOPED_TURN_MAX_TOOLS`]).
    pub max_tools: usize,
    /// When `true`, aggressively compresses selected tool schemas via [`compress_tool_specs_aggressive`].
    pub aggressive_minify: bool,
}

impl Default for ScopedTurnRetrievalOptions<'_> {
    fn default() -> Self {
        Self {
            domain_scope: None,
            action_group: None,
            active_apps: None,
            max_tools: 8,
            aggressive_minify: false,
        }
    }
}

/// Assembles a tightly-scoped per-turn toolset capped to **5–10** most relevant tools,
/// filtered to `active_apps` and prioritized by `domain_scope` + `action_group`.
///
/// Selection order:
/// 1. 2 pinned discovery meta-tools (`search_available_tools`, `activate_app_domain`)
/// 2. Active sticky tools passing `active_apps` and `domain_scope` filters
/// 3. Hybrid-retrieved tools matching `active_apps` + `domain_scope` + target [`ActionGroup`] first,
///    then remaining `domain_scope`-matched tools to fill up to the `[5, 10]` cap.
pub fn select_scoped_turn_tools(
    registry: &ToolRegistry,
    retriever: &HybridRetriever,
    tracker: &StickyToolTracker,
    user_query: &str,
    options: &ScopedTurnRetrievalOptions<'_>,
    cache: Option<&mut SemanticRoutingCache>,
) -> Result<TurnToolSelection> {
    let active_set: Option<HashSet<String>> = options.active_apps.map(|apps| {
        apps.iter()
            .map(|a| a.trim().to_ascii_lowercase())
            .filter(|a| !a.is_empty())
            .collect()
    });
    if let Some(ref set) = active_set
        && set.is_empty()
    {
        return Ok(TurnToolSelection {
            tools: Vec::new(),
            meta_tool_count: 0,
            sticky_count: 0,
            retrieved_count: 0,
        });
    }

    let cap = options
        .max_tools
        .clamp(SCOPED_TURN_MIN_TOOLS, SCOPED_TURN_MAX_TOOLS);
    let scope_norm = options
        .domain_scope
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let domain_hints: Vec<AppDomain> = scope_norm
        .as_deref()
        .and_then(AppDomain::from_domain_scope)
        .into_iter()
        .collect();
    let target_action = options
        .action_group
        .or_else(|| ActionGroup::infer_from_query(user_query));

    let entry_allowed = |idx: usize| -> bool {
        let Some(entry) = registry.entries.get(idx) else {
            return false;
        };
        if let Some(ref set) = active_set {
            let srv_ok = set.contains(&entry.server_id.to_ascii_lowercase());
            let app_ok = entry
                .app_name
                .as_deref()
                .is_some_and(|a| set.contains(&a.to_ascii_lowercase()));
            if !srv_ok && !app_ok {
                return false;
            }
        }
        if let Some(ref scope) = scope_norm {
            let scope_ok = entry
                .domain_scope
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case(scope));
            if !scope_ok {
                return false;
            }
        }
        true
    };

    let mut selected = Vec::with_capacity(cap);
    let mut seen = HashSet::with_capacity(cap);

    // 1. Pinned discovery meta-tools (cached minified or aggressive).
    let mut meta_tool_count = 0usize;
    let pinned_meta = if options.aggressive_minify {
        meta_tool_specs_aggressive()
    } else {
        meta_tool_specs_minified()
    };
    for spec in pinned_meta {
        if selected.len() >= cap {
            break;
        }
        if seen.insert(spec.name.clone()) {
            selected.push(spec);
            meta_tool_count += 1;
        }
    }

    // 1b. TTL-exempt lifecycle-pinned tools passing active_apps + domain_scope filters.
    let mut sticky_count = 0usize;
    for full_name in tracker.lifecycle_pinned_tools() {
        if selected.len() >= cap {
            break;
        }
        if seen.contains(full_name) {
            continue;
        }
        if let Some(idx) = registry.index_of(full_name)
            && entry_allowed(idx)
        {
            let spec = if tracker.is_pinned_unminified(full_name) {
                registry.to_tool_spec(idx)?
            } else if options.aggressive_minify {
                registry.to_aggressive_tool_spec(idx)?
            } else {
                registry.to_minified_tool_spec(idx)?
            };
            seen.insert(spec.name.clone());
            selected.push(spec);
            sticky_count += 1;
        }
    }

    // 2. Active sticky tools passing active_apps + domain_scope filters.
    for full_name in tracker.active_tools() {
        if selected.len() >= cap {
            break;
        }
        if seen.contains(&full_name) {
            continue;
        }
        if let Some(idx) = registry.index_of(&full_name)
            && entry_allowed(idx)
        {
            let spec = if tracker.is_pinned_unminified(&full_name) {
                registry.to_tool_spec(idx)?
            } else if options.aggressive_minify {
                registry.to_aggressive_tool_spec(idx)?
            } else {
                registry.to_minified_tool_spec(idx)?
            };
            seen.insert(spec.name.clone());
            selected.push(spec);
            sticky_count += 1;
        }
    }

    // 3. Domain + ActionGroup scoped hybrid retrieval filling remaining budget.
    let mut retrieved_count = 0usize;
    let remaining = cap.saturating_sub(selected.len());
    if remaining > 0 {
        let fetch_k = remaining.saturating_mul(4).max(20);
        let hits = retriever.search_with_cache_for_servers(
            user_query,
            &domain_hints,
            options.active_apps,
            fetch_k,
            cache,
        )?;

        let mut primary = Vec::new();
        let mut fallback = Vec::new();
        for hit in hits {
            if seen.contains(&hit.full_name) || !entry_allowed(hit.index) {
                continue;
            }
            if let Some(entry) = registry.entries.get(hit.index)
                && entry.exposure_tier == ToolExposureTier::EscapeHatch
                && !tracker.is_escape_hatch_unlocked(&entry.server_id)
                && !tracker.is_active(&entry.full_name)
            {
                continue;
            }
            let matches_action = target_action.is_none_or(|ag| {
                registry
                    .entries
                    .get(hit.index)
                    .is_some_and(|e| e.action_group == ag)
            });
            if matches_action {
                primary.push(hit);
            } else {
                fallback.push(hit);
            }
        }

        for hit in primary.into_iter().chain(fallback) {
            if selected.len() >= cap {
                break;
            }
            if seen.insert(hit.full_name.clone()) {
                let spec = if tracker.is_pinned_unminified(&hit.full_name) {
                    registry.to_tool_spec(hit.index)?
                } else if options.aggressive_minify {
                    registry.to_aggressive_tool_spec(hit.index)?
                } else {
                    registry.to_minified_tool_spec(hit.index)?
                };
                selected.push(spec);
                retrieved_count += 1;
            }
        }
    }

    Ok(TurnToolSelection {
        tools: selected,
        meta_tool_count,
        sticky_count,
        retrieved_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_fixtures::build_mock_catalog;
    use crate::embedder::default_embedder;
    use std::sync::Arc;

    #[test]
    fn sticky_ttl_retains_and_expires_after_window() {
        let mut tracker = StickyToolTracker::new(3);
        tracker.record_used("grid__read_range");
        assert!(tracker.is_active("grid__read_range"));

        for _ in 0..3 {
            tracker.advance_turn();
            assert!(tracker.is_active("grid__read_range"));
        }

        // 4th turn exceeds TTL=3
        tracker.advance_turn();
        assert!(!tracker.is_active("grid__read_range"));
    }

    #[test]
    fn lifecycle_pinned_tools_survive_twenty_turns_and_precede_ttl_sticky() {
        let embedder = default_embedder();
        let registry = Arc::new(
            ToolRegistry::build_from_tools(build_mock_catalog(), embedder.as_ref()).unwrap(),
        );
        let retriever = HybridRetriever::new(Arc::clone(&registry), embedder);
        let mut tracker = StickyToolTracker::new(3);

        tracker.pin_lifecycle_many([
            "cad__draw_polyline".to_string(),
            "cad__list_layers".to_string(),
            "cad__draw_polyline".to_string(), // duplicate ignored
        ]);
        assert_eq!(
            tracker.lifecycle_pinned_tools(),
            &["cad__draw_polyline", "cad__list_layers"]
        );
        tracker.record_used("grid__read_range");

        for _ in 0..20 {
            tracker.advance_turn();
            assert!(tracker.is_active("cad__draw_polyline"));
            assert!(tracker.is_active("cad__list_layers"));
            assert!(tracker.is_lifecycle_pinned("cad__draw_polyline"));
        }
        assert!(!tracker.is_active("grid__read_range"));

        let sel = select_turn_tools(
            &registry,
            &retriever,
            &tracker,
            "something unrelated",
            None,
            6,
        )
        .unwrap();
        let names: Vec<&str> = sel.tools.iter().map(|t| t.name.as_str()).collect();
        // Pinned meta tools (3) first, then lifecycle-pinned tools right after.
        assert_eq!(names[0], "search_available_tools");
        assert_eq!(names[1], "activate_app_domain");
        assert_eq!(names[2], "unlock_raw_craft_tools");
        assert_eq!(names[3], "cad__draw_polyline");
        assert_eq!(names[4], "cad__list_layers");

        tracker.unpin_lifecycle("cad__draw_polyline");
        assert!(!tracker.is_lifecycle_pinned("cad__draw_polyline"));
        assert!(!tracker.is_active("cad__draw_polyline"));
    }

    #[test]
    fn select_turn_tools_caps_and_deduplicates() {
        let embedder = default_embedder();
        let registry = Arc::new(
            ToolRegistry::build_from_tools(build_mock_catalog(), embedder.as_ref()).unwrap(),
        );
        let retriever = HybridRetriever::new(Arc::clone(&registry), embedder);
        let mut tracker = StickyToolTracker::new(5);
        tracker.unlock("cad__draw_polyline");
        tracker.record_used("cad__list_layers");

        let selection = select_turn_tools(
            &registry,
            &retriever,
            &tracker,
            "Kiểm tra layer và vẽ polyline trên bản vẽ CAD",
            Some(AppDomain::AutoCad),
            12,
        )
        .unwrap();

        assert_eq!(selection.meta_tool_count, 3);
        assert!(selection.tools.len() <= 12);
        assert!(selection.sticky_count >= 2);

        let unique: HashSet<&str> = selection.tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(unique.len(), selection.tools.len());
        assert_eq!(selection.tools[0].name, "search_available_tools");
        assert_eq!(selection.tools[1].name, "activate_app_domain");
        assert_eq!(selection.tools[2].name, "unlock_raw_craft_tools");
        assert!(unique.contains("cad__draw_polyline"));
        assert!(unique.contains("cad__list_layers"));
    }

    #[test]
    fn select_turn_tools_with_minification_shrinks_payload_and_keeps_schemas_valid() {
        let embedder = default_embedder();
        let registry = Arc::new(
            ToolRegistry::build_from_tools(build_mock_catalog(), embedder.as_ref()).unwrap(),
        );
        let retriever = HybridRetriever::new(Arc::clone(&registry), embedder);
        let tracker = StickyToolTracker::new(5);

        let plain = select_turn_tools(
            &registry,
            &retriever,
            &tracker,
            "Write values to spreadsheet range",
            Some(AppDomain::Excel),
            10,
        )
        .unwrap();

        let minified = select_turn_tools_with_minification(
            &registry,
            &retriever,
            &tracker,
            "Write values to spreadsheet range",
            Some(AppDomain::Excel),
            10,
        )
        .unwrap();

        assert_eq!(minified.tools.len(), plain.tools.len());
        assert_eq!(minified.meta_tool_count, plain.meta_tool_count);
        assert_eq!(minified.sticky_count, plain.sticky_count);
        assert_eq!(minified.retrieved_count, plain.retrieved_count);

        let plain_names: Vec<&str> = plain.tools.iter().map(|t| t.name.as_str()).collect();
        let mini_names: Vec<&str> = minified.tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(mini_names, plain_names);

        let plain_bytes = serde_json::to_vec(&plain.tools).unwrap().len();
        let mini_bytes = serde_json::to_vec(&minified.tools).unwrap().len();
        assert!(
            mini_bytes < plain_bytes,
            "expected minified bytes ({mini_bytes}) < plain ({plain_bytes})"
        );

        for tool in &minified.tools {
            jsonschema::validator_for(&tool.input_schema).unwrap();
        }
    }

    #[test]
    fn unlock_many_preserves_ranked_order_in_active_tools() {
        let mut tracker = StickyToolTracker::new(5);
        tracker.unlock("cad__old_tool");
        tracker.advance_turn();

        tracker.unlock_many([
            "grid__write_range".to_string(),
            "grid__evaluate_formula".to_string(),
            "grid__read_range".to_string(),
            "grid__sort_range".to_string(),
            // Duplicate later entry must not demote its earlier top rank.
            "grid__write_range".to_string(),
        ]);

        let active = tracker.active_tools();
        assert_eq!(
            active,
            vec![
                "grid__write_range",
                "grid__evaluate_formula",
                "grid__read_range",
                "grid__sort_range",
                "cad__old_tool",
            ]
        );
    }

    #[test]
    fn select_turn_tools_with_cache_for_servers_enforces_allowlist_and_multi_domain() {
        let embedder = default_embedder();
        let registry = Arc::new(
            ToolRegistry::bundled_craft_registry(embedder.as_ref()).unwrap(),
        );
        let retriever = HybridRetriever::new(Arc::clone(&registry), embedder);
        let mut tracker = StickyToolTracker::new(5);
        tracker.record_used("film__project_inspect");
        tracker.record_used("photo__doc_new");

        // Empty allowed_servers => zero tools (pure text / DirectText).
        let empty = select_turn_tools_with_cache_for_servers(
            &registry,
            &retriever,
            &tracker,
            "soạn một bài thơ chúc mừng năm mới",
            &[],
            Some(&[]),
            12,
            None,
            true,
        )
        .unwrap();
        assert!(empty.tools.is_empty());
        assert_eq!(empty.meta_tool_count, 0);

        // Restricted to ["photo"] => sticky film__ tool is excluded, only meta-tools + photo__ returned.
        let allowed_photo = vec!["photo".to_string()];
        let photo_only = select_turn_tools_with_cache_for_servers(
            &registry,
            &retriever,
            &tracker,
            "soạn bài thơ trên file ảnh",
            &[AppDomain::Photo],
            Some(&allowed_photo),
            12,
            None,
            false,
        )
        .unwrap();
        assert!(photo_only.tools.iter().any(|t| t.name == "photo__doc_new"));
        assert!(
            photo_only
                .tools
                .iter()
                .all(|t| !t.name.contains("__") || t.name.starts_with("photo__")),
            "disallowed server leaked: {:?}",
            photo_only.tools.iter().map(|t| &t.name).collect::<Vec<_>>()
        );

        // Multi-domain hints [Word, Photo] with ["word", "photo"]:
        // At Turn 1 (before escape hatch), raw word__* tools are hidden while photo__* tools are exposed.
        let allowed_both = vec!["word".to_string(), "photo".to_string()];
        let mixed_turn1 = select_turn_tools_with_cache_for_servers(
            &registry,
            &retriever,
            &tracker,
            "soạn bài thơ lưu file docx và tạo file ảnh",
            &[AppDomain::Word, AppDomain::Photo],
            Some(&allowed_both),
            12,
            None,
            false,
        )
        .unwrap();
        assert!(
            mixed_turn1.tools.iter().all(|t| !t.name.starts_with("word__")),
            "Tier-3 word__* tools must be hidden at Turn 1 before escape hatch unlock"
        );
        assert!(mixed_turn1.tools.iter().any(|t| t.name.starts_with("photo__")));

        // After explicitly unlocking escape hatch for "word", both word__* and photo__* are returned.
        tracker.unlock_escape_hatch("word");
        let mixed = select_turn_tools_with_cache_for_servers(
            &registry,
            &retriever,
            &tracker,
            "soạn bài thơ lưu file docx và tạo file ảnh",
            &[AppDomain::Word, AppDomain::Photo],
            Some(&allowed_both),
            12,
            None,
            false,
        )
        .unwrap();
        assert!(mixed.tools.iter().any(|t| t.name.starts_with("word__")));
        assert!(mixed.tools.iter().any(|t| t.name.starts_with("photo__")));
        assert!(
            mixed
                .tools
                .iter()
                .all(|t| !t.name.contains("__")
                    || t.name.starts_with("word__")
                    || t.name.starts_with("photo__"))
        );
    }

    #[test]
    fn select_scoped_turn_tools_enforces_cap_domain_scope_action_group_and_active_apps() {
        let embedder = default_embedder();
        let registry = Arc::new(
            ToolRegistry::build_from_tools(build_mock_catalog(), embedder.as_ref()).unwrap(),
        );
        let retriever = HybridRetriever::new(Arc::clone(&registry), embedder);
        let mut tracker = StickyToolTracker::new(5);

        // Active apps empty => 0 tools.
        let empty_apps: Vec<String> = Vec::new();
        let empty = select_scoped_turn_tools(
            &registry,
            &retriever,
            &tracker,
            "Write values to spreadsheet",
            &ScopedTurnRetrievalOptions {
                domain_scope: Some("office.spreadsheet"),
                action_group: Some(ActionGroup::WriteData),
                active_apps: Some(&empty_apps),
                max_tools: 8,
                aggressive_minify: true,
            },
            None,
        )
        .unwrap();
        assert!(empty.tools.is_empty());

        // Before escape hatch unlock, raw grid__* tools are hidden (only meta-tools returned).
        let active = vec!["grid".to_string(), "word".to_string()];
        let hidden_turn1 = select_scoped_turn_tools(
            &registry,
            &retriever,
            &tracker,
            "Write values and formulas into spreadsheet range",
            &ScopedTurnRetrievalOptions {
                domain_scope: Some("office.spreadsheet"),
                action_group: Some(ActionGroup::WriteData),
                active_apps: Some(&active),
                max_tools: 10,
                aggressive_minify: true,
            },
            None,
        )
        .unwrap();
        assert!(hidden_turn1.tools.iter().all(|t| !t.name.starts_with("grid__")));

        // After unlocking escape hatch for grid, requested max_tools = 50 clamps to SCOPED_TURN_MAX_TOOLS (10).
        tracker.unlock_escape_hatch("grid");
        let clamped_high = select_scoped_turn_tools(
            &registry,
            &retriever,
            &tracker,
            "Write values and formulas into spreadsheet range",
            &ScopedTurnRetrievalOptions {
                domain_scope: Some("office.spreadsheet"),
                action_group: Some(ActionGroup::WriteData),
                active_apps: Some(&active),
                max_tools: 50,
                aggressive_minify: true,
            },
            None,
        )
        .unwrap();
        assert!(clamped_high.tools.len() <= SCOPED_TURN_MAX_TOOLS);
        assert!(clamped_high.tools.len() >= SCOPED_TURN_MIN_TOOLS);
        // Every non-meta tool must belong to office.spreadsheet (grid) and never leak word/cad.
        assert!(
            clamped_high
                .tools
                .iter()
                .all(|t| !t.name.contains("__") || t.name.starts_with("grid__"))
        );
        // First retrieved tool should match WriteData action group.
        let first_retrieved = clamped_high
            .tools
            .iter()
            .find(|t| t.name.starts_with("grid__"))
            .unwrap();
        let entry = registry.get_entry(&first_retrieved.name).unwrap();
        assert_eq!(entry.action_group, ActionGroup::WriteData);

        // Requested max_tools = 2 must be clamped up to SCOPED_TURN_MIN_TOOLS (5).
        let clamped_low = select_scoped_turn_tools(
            &registry,
            &retriever,
            &tracker,
            "Read spreadsheet range",
            &ScopedTurnRetrievalOptions {
                domain_scope: Some("office.spreadsheet"),
                action_group: Some(ActionGroup::Inspect),
                active_apps: Some(&active),
                max_tools: 2,
                aggressive_minify: false,
            },
            None,
        )
        .unwrap();
        assert_eq!(clamped_low.tools.len(), SCOPED_TURN_MIN_TOOLS);
    }
}
