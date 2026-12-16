//! Self-tuning routing engine: post-job friction analysis, optional LLM refinement
//! with deterministic fallback, atomic snapshot backups, hot-reloaded `ToolRegistry`
//! + `SemanticRoutingCache` updates, and full rollback.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use agent_harness::friction::{
    CONFIDENCE_RETRIEVAL_MISS, CONFIDENCE_USER_CORRECTION, CONFIDENCE_VALIDATION_RETRY,
    FrictionEvent, contains_raw_json_or_toml, detect_user_correction_at,
    extract_concise_error_hint, is_trackable_mcp_tool, sanitize_plain_text,
    synthesize_deterministic_proposal,
};
use agent_llm::{ChatRequest, LlmProvider};
use agent_mcp::{McpToolAnnotations, McpToolInfo};
use agent_storage::{
    FrictionSignalKind, NewRoutingProposal, RoutingProposal, RoutingProposalStatus, Storage,
    StorageError,
};
use agent_types::{DataPaths, Message, MessageRole, Step};
use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use mcp_router::{
    AppDomain, Embedder, SemanticRoutingCache, ToolOverride, ToolOverrides, ToolRegistry,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Minimum proposal confidence returned by [`SelfTuningEngine::analyze_job`].
pub const DEFAULT_SUGGESTION_CONFIDENCE_THRESHOLD: f64 = 0.70;

static SNAPSHOT_SEQ: AtomicU64 = AtomicU64::new(0);

const SNAPSHOT_META_FILE: &str = "snapshot_meta.json";
const SNAPSHOT_OVERRIDES_FILE: &str = "tool_overrides.toml";
const SNAPSHOT_ROUTING_CACHE_FILE: &str = "routing_cache.bin";
const SNAPSHOT_TOOLS_INDEX_FILE: &str = "tools_index.bin";

/// Metadata stored inside each `<data_dir>/overrides_history/<epoch_ms_16>_<seq_06>/` snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OverrideSnapshotMeta {
    pub proposal_id: String,
    pub target_tool_full_name: String,
    pub created_at_epoch_ms: u64,
    pub had_tool_overrides: bool,
    pub had_routing_cache: bool,
    pub had_tools_index: bool,
}

/// Summary returned after applying a [`RoutingProposal`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyImprovementReport {
    pub proposal_id: String,
    pub target_tool_full_name: String,
    pub snapshot_dir: PathBuf,
    pub added_tags: Vec<String>,
    pub description_updated: bool,
    pub registry_tools_count: usize,
    pub routing_cache_warmed: bool,
    pub status: RoutingProposalStatus,
}

/// Summary returned after reverting the latest optimization snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevertImprovementReport {
    pub proposal_id: Option<String>,
    pub snapshot_dir: PathBuf,
    pub restored_overrides: bool,
    pub restored_routing_cache: bool,
    pub restored_tools_index: bool,
    pub registry_tools_count: usize,
    pub proposal_reverted: bool,
}

#[derive(Debug, Deserialize)]
struct LlmProposalRefinement {
    #[serde(default)]
    human_readable_summary: Option<String>,
    #[serde(default)]
    proposed_tags: Option<Vec<String>>,
    #[serde(default)]
    proposed_append_description: Option<String>,
    #[serde(default)]
    confidence: Option<f64>,
}

/// Coordinates friction reconstruction, LLM/deterministic proposal synthesis,
/// atomic override/cache/index updates, hot-swap into memory, and rollback.
pub struct SelfTuningEngine {
    pub(crate) paths: DataPaths,
    pub(crate) storage: Storage,
    pub(crate) tool_registry: Arc<RwLock<ToolRegistry>>,
    pub(crate) embedder: Arc<dyn Embedder>,
    confidence_threshold: f64,
}

impl SelfTuningEngine {
    /// Creates a [`SelfTuningEngine`] bound to `paths`, `storage`, `tool_registry`, and `embedder`.
    pub fn new(
        paths: DataPaths,
        storage: Storage,
        tool_registry: Arc<RwLock<ToolRegistry>>,
        embedder: Arc<dyn Embedder>,
    ) -> Self {
        Self {
            paths,
            storage,
            tool_registry,
            embedder,
            confidence_threshold: DEFAULT_SUGGESTION_CONFIDENCE_THRESHOLD,
        }
    }

    /// Overrides the minimum confidence threshold used by [`Self::analyze_job`].
    pub fn with_confidence_threshold(mut self, threshold: f64) -> Self {
        self.confidence_threshold = threshold.clamp(0.0, 1.0);
        self
    }

    /// Returns the active confidence threshold.
    pub fn confidence_threshold(&self) -> f64 {
        self.confidence_threshold
    }

    /// Counts available optimization snapshots in `<data_dir>/overrides_history`.
    pub fn history_count(&self) -> Result<usize> {
        Ok(list_snapshot_dirs(&self.paths.overrides_history_dir())?.len())
    }

    /// Analyzes a completed/recorded job for routing & schema friction, optionally refining
    /// proposals via `llm` (with deterministic fallback), deduplicates in SQLite, and returns
    /// proposals meeting `confidence_threshold`.
    pub async fn analyze_job(
        &self,
        job_id: &str,
        llm: Option<Arc<dyn LlmProvider>>,
    ) -> Result<Vec<RoutingProposal>> {
        let job = self.storage.get_job(job_id)?;
        let steps = self.storage.list_steps(job_id)?;
        let messages: Vec<Message> = serde_json::from_str(&job.messages_json)?;
        let existing = self.storage.list_routing_proposals_for_job(job_id)?;

        let reconstructed = reconstruct_friction_events(job_id, &steps, &messages);
        let active_llm = llm.filter(|p| !is_scripted_provider(p.as_ref()));

        let mut handled_keys: HashSet<(String, String)> = HashSet::new();

        for ev in &reconstructed {
            let key = (
                ev.signal_kind.as_str().to_string(),
                ev.target_tool_full_name.clone(),
            );
            let already_decided = existing.iter().any(|p| {
                p.signal_kind == ev.signal_kind
                    && p.target_tool_full_name == ev.target_tool_full_name
                    && matches!(
                        p.status,
                        RoutingProposalStatus::Approved | RoutingProposalStatus::Rejected
                    )
            });
            if already_decided {
                handled_keys.insert(key);
                continue;
            }

            let mut proposal = synthesize_deterministic_proposal(ev);
            if let Some(ref provider) = active_llm {
                proposal = refine_proposal_with_llm(provider.as_ref(), ev, proposal).await;
            }
            self.storage.upsert_pending_routing_proposal(&proposal)?;
            handled_keys.insert(key);
        }

        // If an LLM is provided and there are existing pending proposals recorded live by
        // FrictionTracker that were not reconstructed from steps/messages, refine them too.
        if let Some(ref provider) = active_llm {
            for pending in existing
                .iter()
                .filter(|p| p.status == RoutingProposalStatus::Pending)
            {
                let key = (
                    pending.signal_kind.as_str().to_string(),
                    pending.target_tool_full_name.clone(),
                );
                if handled_keys.contains(&key) {
                    continue;
                }
                let synthetic_ev = FrictionEvent {
                    job_id: pending.job_id.clone(),
                    signal_kind: pending.signal_kind,
                    user_intent_sample: pending.user_intent_sample.clone(),
                    target_tool_full_name: pending.target_tool_full_name.clone(),
                    prior_tool_full_name: None,
                    discovery_query: None,
                    parameter_hint: None,
                    correction_cue: None,
                    confidence: pending.confidence,
                };
                let base_prop = NewRoutingProposal {
                    proposal_id: None,
                    job_id: pending.job_id.clone(),
                    signal_kind: pending.signal_kind,
                    user_intent_sample: pending.user_intent_sample.clone(),
                    target_tool_full_name: pending.target_tool_full_name.clone(),
                    human_readable_summary: pending.human_readable_summary.clone(),
                    proposed_tags: pending.proposed_tags.clone(),
                    proposed_append_description: pending.proposed_append_description.clone(),
                    confidence: pending.confidence,
                    status: RoutingProposalStatus::Pending,
                };
                let refined =
                    refine_proposal_with_llm(provider.as_ref(), &synthetic_ev, base_prop).await;
                self.storage.upsert_pending_routing_proposal(&refined)?;
            }
        }

        let proposals = self.storage.list_routing_proposals_for_job(job_id)?;
        Ok(proposals
            .into_iter()
            .filter(|p| p.confidence >= self.confidence_threshold)
            .collect())
    }

    /// Applies a `Pending` routing proposal: snapshots live artifacts first, merges
    /// `tool_overrides.toml`, rebuilds `tools_index.bin`, warms `routing_cache.bin`,
    /// hot-swaps the in-memory `ToolRegistry`, and marks the proposal `Approved`.
    pub fn apply_improvement_proposal(&self, proposal_id: &str) -> Result<ApplyImprovementReport> {
        let proposal = self.storage.get_routing_proposal(proposal_id)?;
        if proposal.status != RoutingProposalStatus::Pending {
            bail!(
                "routing proposal `{}` cannot be applied because its status is `{}` (expected `pending`)",
                proposal.proposal_id,
                proposal.status.as_str()
            );
        }

        let overrides_path = self.paths.tool_overrides_path();
        let routing_cache_path = self.paths.routing_cache_path();
        let tools_index_path = &self.paths.tools_index_path;

        // 1. Create backup snapshot BEFORE mutating live files.
        let snapshot_dir = self.create_snapshot_backup(
            &proposal.proposal_id,
            &proposal.target_tool_full_name,
            &overrides_path,
            &routing_cache_path,
            tools_index_path,
        )?;

        // 2. Load existing ToolOverrides (for description-strip + merge) and save updated TOML.
        let old_overrides = if overrides_path.is_file() {
            ToolOverrides::load_from_path(&overrides_path).with_context(|| {
                format!("failed to load {}", overrides_path.display())
            })?
        } else {
            ToolOverrides::default()
        };
        let mut new_overrides = old_overrides.clone();
        let append_desc = proposal.proposed_append_description.trim();
        let (added_tags, description_updated) = new_overrides.merge_improvement(
            &proposal.target_tool_full_name,
            &proposal.proposed_tags,
            if append_desc.is_empty() {
                None
            } else {
                Some(append_desc)
            },
        );
        new_overrides
            .save_to_path(&overrides_path)
            .with_context(|| format!("failed to save {}", overrides_path.display()))?;

        // 3. Rebuild ToolRegistry from current tools (stripping old append_description first).
        let source_registry = self.snapshot_or_load_registry(tools_index_path)?;
        let rebuilt_tools = extract_tools_stripping_overrides(&source_registry, &old_overrides);
        let new_registry = ToolRegistry::build_from_tools_with_overrides(
            rebuilt_tools,
            self.embedder.as_ref(),
            Some(&new_overrides),
        )
        .map_err(|e| anyhow!("failed to rebuild tool registry with overrides: {e}"))?;
        let registry_tools_count = new_registry.len();
        new_registry
            .save_bincode(tools_index_path)
            .map_err(|e| anyhow!("failed to save {}: {e}", tools_index_path.display()))?;

        // 4. Warm SemanticRoutingCache with user_intent_sample -> target tool.
        let routing_cache_warmed =
            self.warm_routing_cache(&proposal, &new_registry, &routing_cache_path)?;

        // 5. Hot-swap in-memory ToolRegistry.
        {
            let mut guard = self
                .tool_registry
                .write()
                .map_err(|_| anyhow!("tool_registry write lock poisoned"))?;
            *guard = new_registry;
        }

        // 6. Mark proposal Approved in SQLite.
        let updated = self
            .storage
            .update_routing_proposal_status(proposal_id, RoutingProposalStatus::Approved)?;

        Ok(ApplyImprovementReport {
            proposal_id: updated.proposal_id,
            target_tool_full_name: updated.target_tool_full_name,
            snapshot_dir,
            added_tags,
            description_updated,
            registry_tools_count,
            routing_cache_warmed,
            status: updated.status,
        })
    }

    /// Reverts the most recent optimization snapshot in `<data_dir>/overrides_history`,
    /// restoring or removing live files per `snapshot_meta.json`, hot-swapping
    /// `ToolRegistry`, marking the proposal `Reverted`, and deleting the consumed snapshot.
    pub fn revert_last_improvement(&self) -> Result<RevertImprovementReport> {
        let history_dir = self.paths.overrides_history_dir();
        let dirs = list_snapshot_dirs(&history_dir)?;
        let snapshot_dir = dirs
            .into_iter()
            .max_by(|a, b| a.file_name().cmp(&b.file_name()))
            .ok_or_else(|| anyhow!("no optimization snapshots available to revert"))?;

        let meta_path = snapshot_dir.join(SNAPSHOT_META_FILE);
        let meta_raw = fs::read_to_string(&meta_path)
            .with_context(|| format!("failed to read {}", meta_path.display()))?;
        let meta: OverrideSnapshotMeta = serde_json::from_str(&meta_raw)
            .with_context(|| format!("failed to parse {}", meta_path.display()))?;

        let overrides_path = self.paths.tool_overrides_path();
        let routing_cache_path = self.paths.routing_cache_path();
        let tools_index_path = &self.paths.tools_index_path;

        // Read current overrides before restoring so we can cleanly strip them if we need to
        // rebuild an in-memory registry when `had_tools_index == false`.
        let pre_revert_overrides = if overrides_path.is_file() {
            ToolOverrides::load_from_path(&overrides_path).unwrap_or_default()
        } else {
            ToolOverrides::default()
        };

        let restored_overrides = restore_or_remove_file(
            &snapshot_dir.join(SNAPSHOT_OVERRIDES_FILE),
            &overrides_path,
            meta.had_tool_overrides,
        )?;
        let restored_routing_cache = restore_or_remove_file(
            &snapshot_dir.join(SNAPSHOT_ROUTING_CACHE_FILE),
            &routing_cache_path,
            meta.had_routing_cache,
        )?;

        let snap_index = snapshot_dir.join(SNAPSHOT_TOOLS_INDEX_FILE);
        let (restored_tools_index, restored_registry) = if meta.had_tools_index
            && snap_index.is_file()
        {
            let restored = restore_or_remove_file(&snap_index, tools_index_path, true)?;
            let reg = ToolRegistry::load_bincode(tools_index_path)
                .map_err(|e| anyhow!("failed to reload restored tools_index.bin: {e}"))?;
            (restored, reg)
        } else {
            let removed = restore_or_remove_file(&snap_index, tools_index_path, false)?;
            let restored_ov = if overrides_path.is_file() {
                Some(ToolOverrides::load_from_path(&overrides_path).with_context(|| {
                    format!("failed to reload {}", overrides_path.display())
                })?)
            } else {
                None
            };
            let current_reg = {
                let guard = self
                    .tool_registry
                    .read()
                    .map_err(|_| anyhow!("tool_registry read lock poisoned"))?;
                guard.clone()
            };
            let base_tools =
                extract_tools_stripping_overrides(&current_reg, &pre_revert_overrides);
            let reg = ToolRegistry::build_from_tools_with_overrides(
                base_tools,
                self.embedder.as_ref(),
                restored_ov.as_ref(),
            )
            .map_err(|e| anyhow!("failed to rebuild tool registry during revert: {e}"))?;
            (removed, reg)
        };

        let registry_tools_count = restored_registry.len();
        {
            let mut guard = self
                .tool_registry
                .write()
                .map_err(|_| anyhow!("tool_registry write lock poisoned"))?;
            *guard = restored_registry;
        }

        let proposal_reverted = match self
            .storage
            .update_routing_proposal_status(&meta.proposal_id, RoutingProposalStatus::Reverted)
        {
            Ok(_) => true,
            Err(StorageError::ProposalNotFound(_)) => false,
            Err(err) => return Err(err.into()),
        };

        fs::remove_dir_all(&snapshot_dir).with_context(|| {
            format!(
                "failed to remove consumed snapshot directory {}",
                snapshot_dir.display()
            )
        })?;

        Ok(RevertImprovementReport {
            proposal_id: Some(meta.proposal_id),
            snapshot_dir,
            restored_overrides,
            restored_routing_cache,
            restored_tools_index,
            registry_tools_count,
            proposal_reverted,
        })
    }

    pub(crate) fn create_snapshot_backup(
        &self,
        proposal_id: &str,
        target_tool_full_name: &str,
        overrides_path: &Path,
        routing_cache_path: &Path,
        tools_index_path: &Path,
    ) -> Result<PathBuf> {
        let history_dir = self.paths.overrides_history_dir();
        fs::create_dir_all(&history_dir)?;

        let epoch_ms = Utc::now().timestamp_millis().max(0) as u64;
        let seq = SNAPSHOT_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir_name = format!("{epoch_ms:016}_{seq:06}");
        let snapshot_dir = history_dir.join(dir_name);
        fs::create_dir_all(&snapshot_dir)?;

        let had_tool_overrides = copy_if_exists(
            overrides_path,
            &snapshot_dir.join(SNAPSHOT_OVERRIDES_FILE),
        )?;
        let had_routing_cache = copy_if_exists(
            routing_cache_path,
            &snapshot_dir.join(SNAPSHOT_ROUTING_CACHE_FILE),
        )?;
        let had_tools_index = copy_if_exists(
            tools_index_path,
            &snapshot_dir.join(SNAPSHOT_TOOLS_INDEX_FILE),
        )?;

        let meta = OverrideSnapshotMeta {
            proposal_id: proposal_id.to_string(),
            target_tool_full_name: target_tool_full_name.to_string(),
            created_at_epoch_ms: epoch_ms,
            had_tool_overrides,
            had_routing_cache,
            had_tools_index,
        };
        let meta_json = serde_json::to_string_pretty(&meta)?;
        let meta_path = snapshot_dir.join(SNAPSHOT_META_FILE);
        write_atomic_bytes(&meta_path, meta_json.as_bytes())?;

        Ok(snapshot_dir)
    }

    pub(crate) fn snapshot_or_load_registry(&self, tools_index_path: &Path) -> Result<ToolRegistry> {
        let mem_reg = {
            let guard = self
                .tool_registry
                .read()
                .map_err(|_| anyhow!("tool_registry read lock poisoned"))?;
            guard.clone()
        };
        if !mem_reg.is_empty() || !tools_index_path.is_file() {
            return Ok(mem_reg);
        }
        ToolRegistry::load_bincode(tools_index_path)
            .map_err(|e| anyhow!("failed to load {}: {e}", tools_index_path.display()))
    }

    fn warm_routing_cache(
        &self,
        proposal: &RoutingProposal,
        registry: &ToolRegistry,
        cache_path: &Path,
    ) -> Result<bool> {
        let intent = proposal.user_intent_sample.trim();
        if intent.is_empty() {
            return Ok(false);
        }
        let mut cache = if cache_path.is_file() {
            match SemanticRoutingCache::load_bincode(cache_path) {
                Ok(c) => c,
                Err(err) => {
                    tracing::warn!(
                        path = %cache_path.display(),
                        error = %err,
                        "failed to load existing routing cache; starting fresh"
                    );
                    SemanticRoutingCache::new()
                }
            }
        } else {
            SemanticRoutingCache::new()
        };

        let vec = self
            .embedder
            .embed_one(intent)
            .map_err(|e| anyhow!("failed to embed user_intent_sample: {e}"))?;
        let target_domain = registry
            .get_entry(&proposal.target_tool_full_name)
            .and_then(|e| e.domain)
            .or_else(|| {
                proposal
                    .target_tool_full_name
                    .split_once("__")
                    .and_then(|(srv, _)| AppDomain::from_server_id(srv))
            });

        let targets = vec![proposal.target_tool_full_name.clone()];
        cache.record(vec.clone(), None, targets.clone());
        if let Some(dom) = target_domain {
            cache.record(vec, Some(dom), targets);
        }
        cache
            .save_bincode(cache_path)
            .map_err(|e| anyhow!("failed to save {}: {e}", cache_path.display()))?;
        Ok(true)
    }
}

/// Strips a previously applied `ToolOverride::append_description` suffix from `desc`
/// so rebuilding a [`ToolRegistry`] never duplicates appended hints.
pub(crate) fn strip_existing_append_description(desc: &str, ov: Option<&ToolOverride>) -> String {
    let Some(append) = ov.and_then(|o| o.append_description.as_deref()) else {
        return desc.to_string();
    };
    let trimmed = append.trim();
    if trimmed.is_empty() {
        return desc.to_string();
    }
    if let Some(prefix) = desc.strip_suffix(trimmed) {
        let cleaned = prefix.strip_suffix(' ').unwrap_or(prefix);
        if !cleaned.is_empty() || desc == trimmed {
            return cleaned.to_string();
        }
    }
    desc.to_string()
}

pub(crate) fn extract_tools_stripping_overrides(
    registry: &ToolRegistry,
    old_overrides: &ToolOverrides,
) -> Vec<(String, McpToolInfo)> {
    let mut out = Vec::with_capacity(registry.len());
    for (entry, payload) in registry.entries.iter().zip(registry.payloads.iter()) {
        let input_schema = serde_json::from_str::<Value>(&payload.input_schema_json)
            .unwrap_or_else(|_| json!({ "type": "object", "properties": {} }));
        let old_ov = old_overrides.get(&entry.full_name, &entry.raw_name);
        let description = strip_existing_append_description(&entry.description, old_ov);
        out.push((
            entry.server_id.clone(),
            McpToolInfo {
                name: entry.raw_name.clone(),
                description,
                input_schema,
                annotations: payload.annotations.as_ref().map(McpToolAnnotations::from),
            },
        ));
    }
    out
}

fn is_scripted_provider(llm: &dyn LlmProvider) -> bool {
    let m = llm.model_name().trim().to_ascii_lowercase();
    m.is_empty() || m == "scripted" || m.starts_with("scripted-")
}

async fn refine_proposal_with_llm(
    llm: &dyn LlmProvider,
    event: &FrictionEvent,
    fallback: NewRoutingProposal,
) -> NewRoutingProposal {
    let prompt = format!(
        "You are a routing optimization analyzer for an enterprise desktop AI agent.\n\
         Analyze this tool routing friction event and return ONLY a single JSON object with keys:\n\
         - \"human_readable_summary\": concise plain English/Vietnamese sentence (NO JSON, NO TOML, NO code fences)\n\
         - \"proposed_tags\": array of 3-8 short lowercase search tags (English/Vietnamese keywords)\n\
         - \"proposed_append_description\": short plain sentence to append to the tool description\n\
         - \"confidence\": float in [0.0, 1.0]\n\n\
         Signal: {}\n\
         Target tool: {}\n\
         Prior tool: {}\n\
         User intent: {}\n\
         Discovery query: {}\n\
         Parameter hint: {}\n",
        event.signal_kind.as_str(),
        event.target_tool_full_name,
        event.prior_tool_full_name.as_deref().unwrap_or("none"),
        event.user_intent_sample,
        event.discovery_query.as_deref().unwrap_or("none"),
        event.parameter_hint.as_deref().unwrap_or("none"),
    );

    let req = ChatRequest {
        messages: vec![
            Message::system(
                "Respond with valid JSON only. Never put JSON or TOML inside human_readable_summary.",
            ),
            Message::user(prompt),
        ],
        tools: Vec::new(),
    };

    let Ok(resp) = llm.chat(req).await else {
        return fallback;
    };
    let cleaned = llm_gateway::strip_code_fences(&resp.content);
    let Ok(parsed) = serde_json::from_str::<LlmProposalRefinement>(cleaned) else {
        return fallback;
    };

    let summary = parsed
        .human_readable_summary
        .as_deref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && !contains_raw_json_or_toml(s))
        .map(|s| sanitize_plain_text(s, 400))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback.human_readable_summary.clone());

    let mut tags: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    if let Some(llm_tags) = parsed.proposed_tags {
        for tag in llm_tags {
            let trimmed = sanitize_plain_text(&tag, 48);
            if trimmed.is_empty() || contains_raw_json_or_toml(&trimmed) {
                continue;
            }
            let key = trimmed.to_lowercase();
            if seen.insert(key) {
                tags.push(trimmed);
            }
        }
    }
    if tags.is_empty() {
        tags = fallback.proposed_tags.clone();
    } else {
        for tag in &fallback.proposed_tags {
            let key = tag.trim().to_lowercase();
            if !key.is_empty() && seen.insert(key) {
                tags.push(tag.clone());
            }
        }
    }

    let append_description = parsed
        .proposed_append_description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !contains_raw_json_or_toml(s))
        .map(|s| sanitize_plain_text(s, 220))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback.proposed_append_description.clone());

    let confidence = parsed
        .confidence
        .filter(|c| c.is_finite())
        .map(|c| c.clamp(0.0, 1.0))
        .unwrap_or(fallback.confidence);

    NewRoutingProposal {
        proposal_id: fallback.proposal_id,
        job_id: fallback.job_id,
        signal_kind: fallback.signal_kind,
        user_intent_sample: fallback.user_intent_sample,
        target_tool_full_name: fallback.target_tool_full_name,
        human_readable_summary: summary,
        proposed_tags: tags,
        proposed_append_description: append_description,
        confidence,
        status: RoutingProposalStatus::Pending,
    }
}

fn reconstruct_friction_events(
    job_id: &str,
    steps: &[Step],
    messages: &[Message],
) -> Vec<FrictionEvent> {
    let mut events = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    let latest_intent = messages
        .iter()
        .rev()
        .find(|m| {
            m.role == MessageRole::User && !is_synthetic_user_content(&m.content)
        })
        .map(|m| sanitize_plain_text(&m.content, 240))
        .unwrap_or_default();

    let mut ordered_steps: Vec<&Step> = steps.iter().collect();
    ordered_steps.sort_by_key(|s| s.step_no);

    let mut failed_tools: HashMap<String, Option<String>> = HashMap::new();
    let mut discovery_used = false;
    let mut last_discovery_query: Option<String> = None;
    let mut unlocked_tools: HashSet<String> = HashSet::new();
    let mut tools_used_before_discovery: HashSet<String> = HashSet::new();

    for st in &ordered_steps {
        let Some(ref tname) = st.tool_name else {
            continue;
        };
        if mcp_router::is_meta_tool(tname) && st.status == "ok" {
            discovery_used = true;
            if let Some(ref args_str) = st.args_json
                && let Ok(args_val) = serde_json::from_str::<Value>(args_str)
            {
                let q = args_val
                    .get("query")
                    .and_then(Value::as_str)
                    .or_else(|| args_val.get("task_hint").and_then(Value::as_str))
                    .or_else(|| args_val.get("domain").and_then(Value::as_str));
                if let Some(q_str) = q {
                    let cleaned = sanitize_plain_text(q_str, 100);
                    if !cleaned.is_empty() {
                        last_discovery_query = Some(cleaned);
                    }
                }
            }
            if let Some(ref res_str) = st.result_ref
                && let Ok(meta_out) = serde_json::from_str::<Value>(res_str)
                && let Some(arr) = meta_out.get("unlocked_tools").and_then(Value::as_array)
            {
                for item in arr {
                    if let Some(name) = item.as_str() {
                        unlocked_tools.insert(name.to_string());
                    }
                }
            }
            continue;
        }

        if !is_trackable_mcp_tool(tname) {
            continue;
        }

        let is_failure = matches!(
            st.status.as_str(),
            "validation_error" | "tool_error" | "mcp_error"
        );
        if is_failure {
            let hint = st
                .result_ref
                .as_deref()
                .and_then(extract_concise_error_hint);
            failed_tools
                .entry(tname.clone())
                .and_modify(|existing| {
                    if existing.is_none() && hint.is_some() {
                        *existing = hint.clone();
                    }
                })
                .or_insert(hint);
            continue;
        }

        if st.status == "ok" {
            if !discovery_used {
                tools_used_before_discovery.insert(tname.clone());
            } else if (unlocked_tools.contains(tname)
                || !tools_used_before_discovery.contains(tname))
                && seen.insert(("retrieval_miss".to_string(), tname.clone()))
            {
                events.push(FrictionEvent {
                    job_id: Some(job_id.to_string()),
                    signal_kind: FrictionSignalKind::RetrievalMiss,
                    user_intent_sample: latest_intent.clone(),
                    target_tool_full_name: tname.clone(),
                    prior_tool_full_name: None,
                    discovery_query: last_discovery_query.clone(),
                    parameter_hint: None,
                    correction_cue: None,
                    confidence: CONFIDENCE_RETRIEVAL_MISS,
                });
            }

            if let Some(hint) = failed_tools.remove(tname)
                && seen.insert(("validation_retry".to_string(), tname.clone()))
            {
                events.push(FrictionEvent {
                    job_id: Some(job_id.to_string()),
                    signal_kind: FrictionSignalKind::ValidationRetry,
                    user_intent_sample: latest_intent.clone(),
                    target_tool_full_name: tname.clone(),
                    prior_tool_full_name: None,
                    discovery_query: None,
                    parameter_hint: hint,
                    correction_cue: None,
                    confidence: CONFIDENCE_VALIDATION_RETRY,
                });
            }
        }
    }

    // Reconstruct UserCorrection across any follow-up user turns in messages.
    let mut failed_tool_call_ids: HashSet<String> = HashSet::new();
    for m in messages {
        if m.role == MessageRole::Tool
            && is_failed_tool_content(&m.content)
            && let Some(ref id) = m.tool_call_id
        {
            failed_tool_call_ids.insert(id.clone());
        }
    }

    for user_idx in 0..messages.len() {
        let Some(corr) = detect_user_correction_at(messages, user_idx) else {
            continue;
        };
        let mut turn_tools: Vec<String> = Vec::new();
        for m in &messages[user_idx + 1..] {
            if m.role == MessageRole::User && !is_synthetic_user_content(&m.content) {
                break;
            }
            if m.role == MessageRole::Assistant {
                for tc in &m.tool_calls {
                    let failed_by_id = tc
                        .id
                        .as_deref()
                        .is_some_and(|id| failed_tool_call_ids.contains(id));
                    if !failed_by_id
                        && is_trackable_mcp_tool(&tc.name)
                        && !turn_tools.contains(&tc.name)
                    {
                        turn_tools.push(tc.name.clone());
                    }
                }
            } else if m.role == MessageRole::Tool
                && !is_failed_tool_content(&m.content)
                && let Some(ref tname) = m.tool_name
                && is_trackable_mcp_tool(tname)
                && !turn_tools.contains(tname)
            {
                turn_tools.push(tname.clone());
            }
        }

        if let Some(target_tool) = turn_tools
            .iter()
            .find(|t| !corr.prior_tools.contains(t))
            .or_else(|| turn_tools.first())
            && seen.insert(("user_correction".to_string(), target_tool.clone()))
        {
            let prior_tool = corr
                .prior_tools
                .iter()
                .rev()
                .find(|p| p.as_str() != target_tool.as_str())
                .cloned()
                .or_else(|| corr.prior_tools.last().cloned());
            events.push(FrictionEvent {
                job_id: Some(job_id.to_string()),
                signal_kind: FrictionSignalKind::UserCorrection,
                user_intent_sample: sanitize_plain_text(&corr.user_message, 240),
                target_tool_full_name: target_tool.clone(),
                prior_tool_full_name: prior_tool,
                discovery_query: None,
                parameter_hint: None,
                correction_cue: Some(corr.matched_cue),
                confidence: CONFIDENCE_USER_CORRECTION,
            });
        }
    }

    events
}

fn is_synthetic_user_content(content: &str) -> bool {
    let trimmed = content.trim_start();
    trimmed.starts_with("<compacted_context>")
        || trimmed.starts_with("<context_handoff>")
        || trimmed.starts_with("Verification failed with the following issues:")
}

fn is_failed_tool_content(content: &str) -> bool {
    content.starts_with("ERROR:")
        || content.starts_with("MCP call failed:")
        || content.starts_with("MCP tool `")
        || content.starts_with("Preflight argument validation failed")
}

fn list_snapshot_dirs(history_dir: &Path) -> Result<Vec<PathBuf>> {
    if !history_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut dirs = Vec::new();
    for entry in fs::read_dir(history_dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() && path.join(SNAPSHOT_META_FILE).is_file() {
            dirs.push(path);
        }
    }
    dirs.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    Ok(dirs)
}

fn copy_if_exists(src: &Path, dst: &Path) -> Result<bool> {
    if !src.is_file() {
        return Ok(false);
    }
    if let Some(parent) = dst.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    fs::copy(src, dst).with_context(|| {
        format!("failed to copy {} to {}", src.display(), dst.display())
    })?;
    Ok(true)
}

fn restore_or_remove_file(snapshot_file: &Path, live_file: &Path, existed: bool) -> Result<bool> {
    if existed && snapshot_file.is_file() {
        if let Some(parent) = live_file.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let bytes = fs::read(snapshot_file)
            .with_context(|| format!("failed to read {}", snapshot_file.display()))?;
        write_atomic_bytes(live_file, &bytes)?;
        Ok(true)
    } else if live_file.exists() {
        fs::remove_file(live_file)
            .with_context(|| format!("failed to remove {}", live_file.display()))?;
        Ok(true)
    } else {
        Ok(false)
    }
}

fn write_atomic_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let seq = SNAPSHOT_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file.tmp");
    let tmp_path = path.with_file_name(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

    let write_res = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_llm::{ChatResponse, LlmError, TokenUsage};
    use agent_types::{Job, JobStatus, ToolCall};
    use mcp_router::{HybridRetriever, default_embedder};
    use std::collections::VecDeque;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Mutex;
    use tempfile::TempDir;

    struct MockJsonLlm {
        model: String,
        responses: Mutex<VecDeque<agent_llm::Result<ChatResponse>>>,
    }

    impl MockJsonLlm {
        fn new(model: &str, items: Vec<agent_llm::Result<ChatResponse>>) -> Self {
            Self {
                model: model.to_string(),
                responses: Mutex::new(VecDeque::from(items)),
            }
        }
    }

    impl LlmProvider for MockJsonLlm {
        fn model_name(&self) -> &str {
            &self.model
        }

        fn chat<'life0, 'async_trait>(
            &'life0 self,
            _req: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move {
                self.responses
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or(Err(LlmError::ScriptExhausted))
            })
        }
    }

    fn build_vague_test_registry(embedder: &dyn Embedder) -> ToolRegistry {
        let tools = vec![
            (
                "word".to_string(),
                McpToolInfo {
                    name: "new_document".to_string(),
                    description: "Create a new Word document for reports and text".to_string(),
                    input_schema: json!({"type": "object", "properties": {}}),
                    annotations: None,
                },
            ),
            (
                "word".to_string(),
                McpToolInfo {
                    name: "insert_table".to_string(),
                    description: "Insert a formatted table into Word document".to_string(),
                    input_schema: json!({
                        "type": "object",
                        "properties": { "rows": { "type": "integer" } },
                        "required": ["rows"]
                    }),
                    annotations: None,
                },
            ),
            (
                "grid".to_string(),
                McpToolInfo {
                    name: "op_x".to_string(),
                    description: "Perform grid operation X".to_string(),
                    input_schema: json!({
                        "type": "object",
                        "properties": {
                            "range": { "type": "string" },
                            "values": { "type": "array" }
                        },
                        "required": ["range", "values"]
                    }),
                    annotations: None,
                },
            ),
        ];
        ToolRegistry::build_from_tools(tools, embedder).unwrap()
    }

    fn create_test_job_with_friction(storage: &Storage, ws: &Path) -> Job {
        let now = Utc::now();
        let messages = vec![
            Message::system("sys"),
            Message::user("Lập bảng chấm công tăng ca tháng 12 xuất Excel"),
            Message::assistant(
                "Searching",
                vec![ToolCall {
                    id: Some("m1".into()),
                    name: "search_available_tools".into(),
                    arguments: json!({"query": "cham cong tang ca excel"}),
                }],
            ),
            Message::tool_result(
                "search_available_tools",
                Some("m1".into()),
                json!({"unlocked_tools": ["grid__op_x"]}).to_string(),
            ),
            Message::assistant(
                "Calling op_x",
                vec![ToolCall {
                    id: Some("t1".into()),
                    name: "grid__op_x".into(),
                    arguments: json!({}),
                }],
            ),
            Message::tool_result(
                "grid__op_x",
                Some("t1".into()),
                "Preflight argument validation failed: missing required field `range`",
            ),
            Message::assistant(
                "Retrying op_x",
                vec![ToolCall {
                    id: Some("t2".into()),
                    name: "grid__op_x".into(),
                    arguments: json!({"range": "A1:B2", "values": [["A", 1]]}),
                }],
            ),
            Message::tool_result("grid__op_x", Some("t2".into()), "{\"ok\":true}"),
        ];
        let job = Job {
            id: "job-self-tune-1".to_string(),
            title: "Cham cong Excel".to_string(),
            source: "test".to_string(),
            flow_id: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            status: JobStatus::Completed,
            tainted: false,
            messages_json: serde_json::to_string(&messages).unwrap(),
            active_servers_json: serde_json::to_string(&vec!["word", "grid"]).unwrap(),
            step_count: 3,
            verify_attempts: 0,
            token_in: 100,
            token_out: 50,
            cost_usd: 0.0,
            last_error: None,
            created_at: now,
            updated_at: now,
        };
        storage.create_job(&job).unwrap();

        storage
            .insert_step(&Step {
                id: "s1".into(),
                job_id: job.id.clone(),
                step_no: 1,
                phase: "executing".into(),
                tool_name: Some("search_available_tools".into()),
                args_json: Some(json!({"query": "cham cong tang ca excel"}).to_string()),
                result_ref: Some(json!({"unlocked_tools": ["grid__op_x"]}).to_string()),
                status: "ok".into(),
                latency_ms: 5,
                created_at: now,
            })
            .unwrap();
        storage
            .insert_step(&Step {
                id: "s2".into(),
                job_id: job.id.clone(),
                step_no: 2,
                phase: "executing".into(),
                tool_name: Some("grid__op_x".into()),
                args_json: Some("{}".into()),
                result_ref: Some("Preflight argument validation failed: missing required: range".into()),
                status: "validation_error".into(),
                latency_ms: 2,
                created_at: now,
            })
            .unwrap();
        storage
            .insert_step(&Step {
                id: "s3".into(),
                job_id: job.id.clone(),
                step_no: 3,
                phase: "executing".into(),
                tool_name: Some("grid__op_x".into()),
                args_json: Some(json!({"range": "A1:B2", "values": [["A", 1]]}).to_string()),
                result_ref: Some("{\"ok\":true}".into()),
                status: "ok".into(),
                latency_ms: 8,
                created_at: now,
            })
            .unwrap();

        job
    }

    #[tokio::test]
    async fn full_self_tuning_cycle_improves_hybrid_retrieval_and_cache_then_reverts_cleanly() {
        let tmp = TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let embedder = default_embedder();
        let initial_reg = build_vague_test_registry(embedder.as_ref());
        initial_reg.save_bincode(&paths.tools_index_path).unwrap();
        let registry = Arc::new(RwLock::new(initial_reg));

        let job = create_test_job_with_friction(&storage, &ws);
        let engine = SelfTuningEngine::new(
            paths.clone(),
            storage.clone(),
            Arc::clone(&registry),
            Arc::clone(&embedder),
        );

        let query = "Lập bảng chấm công tăng ca tháng 12 xuất Excel";

        // Baseline score for vague grid__op_x before improvement
        let score_before = {
            let guard = registry.read().unwrap();
            let retriever = HybridRetriever::new(Arc::new(guard.clone()), Arc::clone(&embedder));
            retriever
                .search(query, None, 3)
                .unwrap()
                .into_iter()
                .find(|h| h.full_name == "grid__op_x")
                .map(|h| h.score)
                .unwrap_or(0.0)
        };

        // 1. Deterministic analyze_job (llm = None)
        // RetrievalMiss + ValidationRetry on same tool & intent deduplicate into 1 enriched proposal.
        let det_props = engine.analyze_job(&job.id, None).await.unwrap();
        assert_eq!(
            det_props.len(),
            1,
            "expected RetrievalMiss + ValidationRetry for same tool+intent to deduplicate into 1 proposal"
        );
        assert!(det_props[0].confidence >= DEFAULT_SUGGESTION_CONFIDENCE_THRESHOLD);
        assert!(!contains_raw_json_or_toml(&det_props[0].human_readable_summary));
        assert!(det_props[0].proposed_append_description.contains("range"));

        // 2. Mock-JSON-LLM analyze_job (with code fences) + deduplication (still 1 proposal, refined)
        let mock_llm: Arc<dyn LlmProvider> = Arc::new(MockJsonLlm::new(
            "mock-qwen3",
            vec![
                Ok(ChatResponse {
                    content: "```json\n{\n  \"human_readable_summary\": \"Bo sung tu khoa cham cong tang ca cho grid__op_x\",\n  \"proposed_tags\": [\"cham cong\", \"tang ca\", \"bang luong\", \".xlsx\"],\n  \"proposed_append_description\": \"Ghi bang cham cong tang ca, bang luong va du lieu Excel theo vung o (pass required range and values array).\",\n  \"confidence\": 0.95\n}\n```".into(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                }),
                // Second event: invalid JSON -> must fall back cleanly to deterministic without failing
                Ok(ChatResponse {
                    content: "not valid json {{{".into(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                }),
            ],
        ));
        let refined_props = engine.analyze_job(&job.id, Some(mock_llm)).await.unwrap();
        assert_eq!(
            refined_props.len(),
            1,
            "deduplication must keep exactly 1 proposal, not duplicate"
        );
        let rm_prop = &refined_props[0];
        assert!((rm_prop.confidence - 0.95).abs() < 1e-6);
        assert!(rm_prop.proposed_tags.iter().any(|t| t == "cham cong"));
        assert!(!contains_raw_json_or_toml(&rm_prop.human_readable_summary));

        // 3. Apply RetrievalMiss proposal
        let apply_report = engine.apply_improvement_proposal(&rm_prop.proposal_id).unwrap();
        assert_eq!(apply_report.status, RoutingProposalStatus::Approved);
        assert!(apply_report.routing_cache_warmed);
        assert!(apply_report.snapshot_dir.is_dir());
        assert!(apply_report.snapshot_dir.join("snapshot_meta.json").is_file());
        assert!(paths.tool_overrides_path().is_file());
        assert!(paths.routing_cache_path().is_file());
        assert_eq!(engine.history_count().unwrap(), 1);

        // 4. Verify HybridRetriever score/rank immediately improves on hot-reloaded ToolRegistry
        let (hits_after, score_after) = {
            let guard = registry.read().unwrap();
            let entry = guard.get_entry("grid__op_x").unwrap();
            assert!(entry.description.contains("Ghi bang cham cong tang ca"));
            let retriever = HybridRetriever::new(Arc::new(guard.clone()), Arc::clone(&embedder));
            let hits = retriever.search(query, None, 3).unwrap();
            let s = hits
                .iter()
                .find(|h| h.full_name == "grid__op_x")
                .map(|h| h.score)
                .unwrap_or(0.0);
            (hits, s)
        };
        assert!(
            score_after > score_before,
            "expected HybridRetriever score to improve: before={score_before}, after={score_after}"
        );
        assert_eq!(
            hits_after[0].full_name, "grid__op_x",
            "expected grid__op_x to rank #1 after applying override, got {:?}",
            hits_after.iter().map(|h| &h.full_name).collect::<Vec<_>>()
        );

        // 5. Verify SemanticRoutingCache warms and hits immediately for both None & Some(Excel)
        let mut loaded_cache = SemanticRoutingCache::load_bincode(&paths.routing_cache_path()).unwrap();
        let q_vec = embedder.embed_one(&rm_prop.user_intent_sample).unwrap();
        assert_eq!(
            loaded_cache.lookup_default(&q_vec, None),
            Some(vec!["grid__op_x".to_string()])
        );
        assert_eq!(
            loaded_cache.lookup_default(&q_vec, Some(AppDomain::Excel)),
            Some(vec!["grid__op_x".to_string()])
        );

        // 6. Revert last improvement -> restores files, scores, registry, marks Reverted, removes snapshot
        let revert_report = engine.revert_last_improvement().unwrap();
        assert_eq!(
            revert_report.proposal_id.as_deref(),
            Some(rm_prop.proposal_id.as_str())
        );
        assert!(revert_report.proposal_reverted);
        assert!(!apply_report.snapshot_dir.exists());
        assert_eq!(engine.history_count().unwrap(), 0);
        assert!(!paths.tool_overrides_path().exists());
        assert!(!paths.routing_cache_path().exists());

        let reverted_prop = storage.get_routing_proposal(&rm_prop.proposal_id).unwrap();
        assert_eq!(reverted_prop.status, RoutingProposalStatus::Reverted);

        let score_reverted = {
            let guard = registry.read().unwrap();
            let entry = guard.get_entry("grid__op_x").unwrap();
            assert!(!entry.description.contains("Ghi bang cham cong tang ca"));
            let retriever = HybridRetriever::new(Arc::new(guard.clone()), Arc::clone(&embedder));
            retriever
                .search(query, None, 3)
                .unwrap()
                .into_iter()
                .find(|h| h.full_name == "grid__op_x")
                .map(|h| h.score)
                .unwrap_or(0.0)
        };
        assert!(
            (score_reverted - score_before).abs() < 1e-5,
            "expected reverted score {score_reverted} to match baseline {score_before}"
        );
    }

    #[test]
    fn multi_snapshot_sequential_revert_and_no_description_duplication() {
        let tmp = TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let embedder = default_embedder();
        // Deliberately do NOT write tools_index.bin initially to also verify !had_tools_index revert!
        let registry = Arc::new(RwLock::new(build_vague_test_registry(embedder.as_ref())));

        let engine = SelfTuningEngine::new(
            paths.clone(),
            storage.clone(),
            Arc::clone(&registry),
            Arc::clone(&embedder),
        );

        let p1 = storage
            .insert_routing_proposal(&NewRoutingProposal {
                proposal_id: None,
                job_id: None,
                signal_kind: FrictionSignalKind::RetrievalMiss,
                user_intent_sample: "bang tinh excel".into(),
                target_tool_full_name: "grid__op_x".into(),
                human_readable_summary: "Add spreadsheet tags".into(),
                proposed_tags: vec!["spreadsheet".into(), "bang tinh".into()],
                proposed_append_description: "Supports Excel spreadsheets.".into(),
                confidence: 0.88,
                status: RoutingProposalStatus::Pending,
            })
            .unwrap();

        let p2 = storage
            .insert_routing_proposal(&NewRoutingProposal {
                proposal_id: None,
                job_id: None,
                signal_kind: FrictionSignalKind::ValidationRetry,
                user_intent_sample: "range A1:B2 values".into(),
                target_tool_full_name: "grid__op_x".into(),
                human_readable_summary: "Add range parameter hint".into(),
                proposed_tags: vec!["range".into(), "A1".into()],
                proposed_append_description: "Pass range and values array.".into(),
                confidence: 0.85,
                status: RoutingProposalStatus::Pending,
            })
            .unwrap();

        let r1 = engine.apply_improvement_proposal(&p1.proposal_id).unwrap();
        let r2 = engine.apply_improvement_proposal(&p2.proposal_id).unwrap();
        assert!(r2.snapshot_dir > r1.snapshot_dir, "snapshots must sort chronologically");
        assert_eq!(engine.history_count().unwrap(), 2);

        // Verify no duplicate append_description from p1 when p2 was applied
        {
            let guard = registry.read().unwrap();
            let desc = &guard.get_entry("grid__op_x").unwrap().description;
            assert_eq!(desc.matches("Supports Excel spreadsheets.").count(), 1);
            assert_eq!(desc.matches("Pass range and values array.").count(), 1);
        }

        // Revert #1 (undoes p2, preserves p1)
        let rev1 = engine.revert_last_improvement().unwrap();
        assert_eq!(rev1.proposal_id.as_deref(), Some(p2.proposal_id.as_str()));
        assert_eq!(
            storage.get_routing_proposal(&p2.proposal_id).unwrap().status,
            RoutingProposalStatus::Reverted
        );
        assert_eq!(
            storage.get_routing_proposal(&p1.proposal_id).unwrap().status,
            RoutingProposalStatus::Approved
        );
        assert_eq!(engine.history_count().unwrap(), 1);
        {
            let guard = registry.read().unwrap();
            let desc = &guard.get_entry("grid__op_x").unwrap().description;
            assert!(desc.contains("Supports Excel spreadsheets."));
            assert!(!desc.contains("Pass range and values array."));
        }

        // Revert #2 (undoes p1, deletes tool_overrides.toml / routing_cache.bin / tools_index.bin)
        let rev2 = engine.revert_last_improvement().unwrap();
        assert_eq!(rev2.proposal_id.as_deref(), Some(p1.proposal_id.as_str()));
        assert_eq!(
            storage.get_routing_proposal(&p1.proposal_id).unwrap().status,
            RoutingProposalStatus::Reverted
        );
        assert_eq!(engine.history_count().unwrap(), 0);
        assert!(!paths.tool_overrides_path().exists());
        assert!(!paths.routing_cache_path().exists());
        assert!(!paths.tools_index_path.exists());
        {
            let guard = registry.read().unwrap();
            let desc = &guard.get_entry("grid__op_x").unwrap().description;
            assert_eq!(desc, "Perform grid operation X");
        }
    }

    #[tokio::test]
    async fn agent_runtime_self_tuning_api_end_to_end() {
        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("data");
        let rt = crate::AgentRuntime::open(Some(data_dir)).unwrap();
        rt.update_config(|cfg| {
            cfg.llm.provider = "scripted".to_string();
        })
        .unwrap();

        let embedder = rt.embedder();
        {
            let reg_arc = rt.tool_registry();
            let mut guard = reg_arc.write().unwrap();
            *guard = build_vague_test_registry(embedder.as_ref());
        }

        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();
        let job = create_test_job_with_friction(rt.storage(), &ws);

        assert_eq!(rt.optimization_history_count().unwrap(), 0);

        let proposals = rt
            .analyze_job_for_improvements(&job.id, None)
            .await
            .unwrap();
        assert_eq!(proposals.len(), 1);

        // Insert a second distinct pending proposal for word__insert_table to test reject + apply flow
        rt.storage()
            .insert_routing_proposal(&NewRoutingProposal {
                proposal_id: None,
                job_id: Some(job.id.clone()),
                signal_kind: FrictionSignalKind::UserCorrection,
                user_intent_sample: "Insert summary table in Word".into(),
                target_tool_full_name: "word__insert_table".into(),
                human_readable_summary: "Boost word__insert_table for summary table requests".into(),
                proposed_tags: vec!["table".into(), "summary".into()],
                proposed_append_description: "Use for inserting formatted Word tables.".into(),
                confidence: 0.91,
                status: RoutingProposalStatus::Pending,
            })
            .unwrap();

        let pending = rt
            .list_improvement_proposals(Some(RoutingProposalStatus::Pending))
            .unwrap();
        assert_eq!(pending.len(), 2);

        let first = &pending[0];
        let second = &pending[1];

        let rejected = rt.reject_improvement_proposal(&second.proposal_id).unwrap();
        assert_eq!(rejected.status, RoutingProposalStatus::Rejected);

        let applied = rt.apply_improvement_proposal(&first.proposal_id).unwrap();
        assert_eq!(applied.status, RoutingProposalStatus::Approved);
        assert_eq!(rt.optimization_history_count().unwrap(), 1);

        let reverted = rt.revert_last_improvement().unwrap();
        assert!(reverted.proposal_reverted);
        assert_eq!(rt.optimization_history_count().unwrap(), 0);
    }

    #[tokio::test]
    async fn analyze_job_sanitizes_llm_summary_that_leaks_json_or_toml() {
        let tmp = TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let embedder = default_embedder();
        let registry = Arc::new(RwLock::new(build_vague_test_registry(embedder.as_ref())));
        let job = create_test_job_with_friction(&storage, &ws);
        let engine = SelfTuningEngine::new(paths, storage, registry, embedder);

        let leaky_llm: Arc<dyn LlmProvider> = Arc::new(MockJsonLlm::new(
            "mock-leaky",
            vec![Ok(ChatResponse {
                content: json!({
                    "human_readable_summary": "[tools.\"grid__op_x\"] {\"bad\": true}",
                    "proposed_tags": ["cham cong", "{bad_tag}"],
                    "proposed_append_description": "Use for timesheets.",
                    "confidence": 0.90
                })
                .to_string(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            })],
        ));

        let props = engine.analyze_job(&job.id, Some(leaky_llm)).await.unwrap();
        assert!(!props.is_empty());
        for p in &props {
            assert!(
                !contains_raw_json_or_toml(&p.human_readable_summary),
                "leaky summary must be rejected: {}",
                p.human_readable_summary
            );
            assert!(!p.proposed_tags.iter().any(|t| t.contains('{')));
        }
    }
}
