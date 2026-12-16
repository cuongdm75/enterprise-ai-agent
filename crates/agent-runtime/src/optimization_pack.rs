//! Runtime `.eaa-opt` Optimization Pack Export, Preview, and Import workflows (Session 10).
//!
//! Coordinates exporting learned `tool_overrides.toml` + approved SQLite routing hints into a
//! portable `.eaa-opt` ZIP archive, read-only preview/diffing with embedder compatibility
//! checks, and transactional import with `overrides_history` snapshot backups + hot-reloaded
//! `ToolRegistry` & `SemanticRoutingCache` warming.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use agent_harness::friction::{contains_raw_json_or_toml, sanitize_plain_text};
use agent_storage::RoutingProposalStatus;
use anyhow::{Context, Result, anyhow};
use mcp_router::{
    AppDomain, EmbedderCompatibility, MergeMode, OptimizationPack, OptimizationPackDiff,
    OptimizationPackManifest, PortableRoutingHint, PortableRoutingMetadata, SemanticRoutingCache,
    ToolOverrides, ToolRegistry, compute_pack_diff, embedder_fingerprint, merge_tool_overrides,
    split_namespaced,
};
use serde::{Deserialize, Serialize};

use crate::self_tuning::{SelfTuningEngine, extract_tools_stripping_overrides};

const MAX_PACK_NAME_CHARS: usize = 120;
const MAX_PACK_DESC_CHARS: usize = 400;
const MAX_PACK_AUTHOR_CHARS: usize = 120;
const MAX_HINT_INTENT_CHARS: usize = 240;
const MAX_HINT_SUMMARY_CHARS: usize = 400;
const MAX_PREVIEW_INTENT_CHARS: usize = 140;

/// Options controlling [`SelfTuningEngine::export_optimization_pack`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportPackOptions {
    pub name: String,
    pub description: String,
    pub author: String,
    pub include_routing_hints: bool,
}

impl Default for ExportPackOptions {
    fn default() -> Self {
        Self {
            name: "Team Routing Pack".to_string(),
            description: String::new(),
            author: String::new(),
            include_routing_hints: true,
        }
    }
}

/// Summary returned after exporting an `.eaa-opt` Optimization Pack.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportOptimizationPackReport {
    pub output_path: PathBuf,
    pub file_size_bytes: u64,
    pub manifest: OptimizationPackManifest,
    pub human_summary: String,
}

/// Read-only preview returned by [`SelfTuningEngine::preview_optimization_pack`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewOptimizationPackReport {
    pub pack_path: PathBuf,
    pub manifest: OptimizationPackManifest,
    pub sha256_verified: bool,
    pub local_embedder_fingerprint: String,
    pub embedder_compatibility: EmbedderCompatibility,
    pub compatibility_warning: Option<String>,
    pub diff: OptimizationPackDiff,
    pub routing_hints_count: usize,
    pub routing_hints_preview: Vec<String>,
    pub covered_domains: Vec<String>,
    pub human_summary: String,
}

/// Summary returned after importing an `.eaa-opt` Optimization Pack.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportOptimizationPackReport {
    pub pack_path: PathBuf,
    pub manifest: OptimizationPackManifest,
    pub merge_mode: MergeMode,
    pub snapshot_dir: PathBuf,
    pub sha256_verified: bool,
    pub embedder_compatibility: EmbedderCompatibility,
    pub compatibility_warning: Option<String>,
    pub diff: OptimizationPackDiff,
    pub total_overrides_after: usize,
    pub registry_tools_count: usize,
    pub routing_hints_applied: usize,
    pub routing_cache_warmed: bool,
    pub history_count: usize,
    pub human_summary: String,
}

impl SelfTuningEngine {
    /// Exports local `tool_overrides.toml` and (optionally) approved routing hints into an
    /// atomic, SHA-256 verified `.eaa-opt` archive at `output_path`.
    pub fn export_optimization_pack(
        &self,
        output_path: &Path,
        options: ExportPackOptions,
    ) -> Result<ExportOptimizationPackReport> {
        let overrides_path = self.paths.tool_overrides_path();
        let overrides = load_overrides_or_default(&overrides_path)?;
        let registry = self.snapshot_or_load_registry(&self.paths.tools_index_path)?;

        let mut routing_hints = Vec::new();
        if options.include_routing_hints {
            let approved = self
                .storage
                .list_routing_proposals(Some(RoutingProposalStatus::Approved))?;
            let mut seen_hints: HashSet<(String, String)> = HashSet::new();

            for prop in approved {
                if contains_raw_json_or_toml(&prop.user_intent_sample)
                    || contains_raw_json_or_toml(&prop.human_readable_summary)
                {
                    continue;
                }
                let intent_sample = strip_brackets_plain(&sanitize_plain_text(
                    &prop.user_intent_sample,
                    MAX_HINT_INTENT_CHARS,
                ));
                let summary = strip_brackets_plain(&sanitize_plain_text(
                    &prop.human_readable_summary,
                    MAX_HINT_SUMMARY_CHARS,
                ));
                let target_tool = prop.target_tool_full_name.trim().to_string();

                if intent_sample.is_empty()
                    || target_tool.is_empty()
                    || contains_raw_json_or_toml(&intent_sample)
                    || contains_raw_json_or_toml(&summary)
                {
                    continue;
                }

                let dedup_key = (intent_sample.to_lowercase(), target_tool.clone());
                if !seen_hints.insert(dedup_key) {
                    continue;
                }

                let domain = resolve_tool_domain(&target_tool, &overrides, Some(&registry));
                let confidence = if prop.confidence.is_finite() {
                    prop.confidence.clamp(0.0, 1.0)
                } else {
                    0.8
                };

                routing_hints.push(PortableRoutingHint {
                    intent_sample,
                    target_tool_full_name: target_tool,
                    domain,
                    summary,
                    confidence,
                });
            }
        }

        let covered_domains =
            collect_covered_domains(&overrides, &routing_hints, Some(&registry), &[]);

        let raw_name = strip_brackets_plain(&sanitize_plain_text(&options.name, MAX_PACK_NAME_CHARS));
        let pack_name = if raw_name.is_empty() {
            "Team Routing Pack".to_string()
        } else {
            raw_name
        };
        let pack_description = strip_brackets_plain(&sanitize_plain_text(
            &options.description,
            MAX_PACK_DESC_CHARS,
        ));
        let pack_author =
            strip_brackets_plain(&sanitize_plain_text(&options.author, MAX_PACK_AUTHOR_CHARS));

        let routing_metadata = PortableRoutingMetadata {
            routing_hints,
            covered_domains,
        };

        let pack = OptimizationPack::build(
            pack_name,
            pack_description,
            pack_author,
            self.embedder.as_ref(),
            overrides,
            routing_metadata,
        )
        .map_err(|e| anyhow!("failed to build optimization pack: {e}"))?;

        let file_size_bytes = pack.write_to_path(output_path).map_err(|e| {
            anyhow!(
                "failed to write optimization pack to {}: {e}",
                output_path.display()
            )
        })?;

        let human_summary = format!(
            "Exported \"{}\" with {} tool rule{} and {} routing shortcut{} ({} bytes).",
            pack.manifest.name,
            pack.manifest.tool_override_count,
            plural_s(pack.manifest.tool_override_count),
            pack.manifest.routing_hint_count,
            plural_s(pack.manifest.routing_hint_count),
            file_size_bytes
        );

        Ok(ExportOptimizationPackReport {
            output_path: output_path.to_path_buf(),
            file_size_bytes,
            manifest: pack.manifest,
            human_summary,
        })
    }

    /// Reads and verifies an `.eaa-opt` archive in pure read-only mode, computing a diff
    /// against current local overrides and checking embedder compatibility.
    pub fn preview_optimization_pack(
        &self,
        pack_path: &Path,
        mode: MergeMode,
    ) -> Result<PreviewOptimizationPackReport> {
        let pack = OptimizationPack::read_from_path(pack_path).map_err(|e| {
            anyhow!(
                "failed to read optimization pack {}: {e}",
                pack_path.display()
            )
        })?;

        let (embedder_compatibility, compatibility_warning) =
            pack.check_embedder_compatibility(self.embedder.as_ref());
        let local_embedder_fingerprint = embedder_fingerprint(self.embedder.as_ref());

        let overrides_path = self.paths.tool_overrides_path();
        let current_overrides = load_overrides_or_default(&overrides_path)?;
        let diff = compute_pack_diff(&current_overrides, &pack.overrides, mode);

        let routing_hints_count = pack.routing_metadata.routing_hints.len();
        let mut routing_hints_preview = Vec::with_capacity(routing_hints_count);
        for hint in &pack.routing_metadata.routing_hints {
            let clean_intent = strip_brackets_plain(&sanitize_plain_text(
                &hint.intent_sample,
                MAX_PREVIEW_INTENT_CHARS,
            ));
            let clean_target = humanize_tool_name(&hint.target_tool_full_name);
            if !clean_intent.is_empty() && !clean_target.is_empty() {
                routing_hints_preview.push(format!("\"{clean_intent}\" -> {clean_target}"));
            }
        }

        let covered_domains = collect_covered_domains(
            &pack.overrides,
            &pack.routing_metadata.routing_hints,
            None,
            &pack.routing_metadata.covered_domains,
        );

        let clean_name = strip_brackets_plain(&sanitize_plain_text(
            &pack.manifest.name,
            MAX_PACK_NAME_CHARS,
        ));
        let mode_label = match mode {
            MergeMode::Merge => "merge",
            MergeMode::Replace => "replace",
        };
        let human_summary = format!(
            "Previewing \"{}\" ({mode_label} mode): {} added, {} updated, {} removed, and {} routing shortcut{}.",
            clean_name,
            diff.added_tools,
            diff.updated_tools,
            diff.removed_tools,
            routing_hints_count,
            plural_s(routing_hints_count),
        );

        Ok(PreviewOptimizationPackReport {
            pack_path: pack_path.to_path_buf(),
            manifest: pack.manifest,
            sha256_verified: true,
            local_embedder_fingerprint,
            embedder_compatibility,
            compatibility_warning,
            diff,
            routing_hints_count,
            routing_hints_preview,
            covered_domains,
            human_summary,
        })
    }

    /// Reads, verifies, snapshots existing artifacts, merges/replaces `tool_overrides.toml`,
    /// rebuilds `tools_index.bin`, warms `routing_cache.bin`, and hot-swaps the in-memory
    /// `ToolRegistry`.
    pub fn import_optimization_pack(
        &self,
        pack_path: &Path,
        mode: MergeMode,
    ) -> Result<ImportOptimizationPackReport> {
        // 1. Read & verify ZIP + SHA-256 BEFORE creating any snapshot or mutating any files.
        let pack = OptimizationPack::read_from_path(pack_path).map_err(|e| {
            anyhow!(
                "failed to read optimization pack {}: {e}",
                pack_path.display()
            )
        })?;

        let (embedder_compatibility, compatibility_warning) =
            pack.check_embedder_compatibility(self.embedder.as_ref());

        let overrides_path = self.paths.tool_overrides_path();
        let routing_cache_path = self.paths.routing_cache_path();
        let tools_index_path = &self.paths.tools_index_path;

        let old_overrides = load_overrides_or_default(&overrides_path)?;
        let diff = compute_pack_diff(&old_overrides, &pack.overrides, mode);
        let mut new_overrides = merge_tool_overrides(&old_overrides, &pack.overrides, mode);

        // 2. Snapshot live files so `revert_last_improvement()` cleanly restores prior state.
        let snapshot_dir = self.create_snapshot_backup(
            &format!("pack-import:{}", pack.manifest.name),
            &format!("pack:{}", pack.manifest.name),
            &overrides_path,
            &routing_cache_path,
            tools_index_path,
        )?;

        // 3. Mark overrides for apps that are not currently `active` in `installed_apps`
        //    as dormant (and upsert those apps as `InstalledAppStatus::Dormant`), then
        //    persist merged/replaced tool_overrides.toml atomically.
        let source_registry = self.snapshot_or_load_registry(tools_index_path)?;
        let installed_rows = self
            .storage
            .list_installed_apps(None)
            .context("failed to read installed_apps during optimization pack import")?;
        let installed_status_by_app: HashMap<String, agent_storage::InstalledAppStatus> =
            installed_rows
                .into_iter()
                .map(|row| (row.app_name.to_ascii_lowercase(), row.status))
                .collect();
        let registry_servers: HashSet<String> = source_registry
            .entries
            .iter()
            .map(|e| e.server_id.to_ascii_lowercase())
            .collect();
        let mut dormant_apps_to_upsert: HashMap<String, String> = HashMap::new();

        for (tool_key, ov) in &mut new_overrides.tools {
            let Some(app_name) = tool_key
                .split_once("__")
                .map(|(prefix, _)| prefix.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let is_active = match installed_status_by_app.get(&app_name) {
                Some(agent_storage::InstalledAppStatus::Active) => true,
                Some(_) => false,
                None => {
                    installed_status_by_app.is_empty() && registry_servers.contains(&app_name)
                }
            };
            if !is_active {
                ov.dormant = true;
                let domain_scope = ov
                    .domain
                    .map(|d| d.domain_scope().to_string())
                    .or_else(|| mcp_router::domain_scope_for_server(&app_name).map(str::to_string))
                    .unwrap_or_else(|| format!("app.{app_name}"));
                dormant_apps_to_upsert
                    .entry(app_name)
                    .or_insert(domain_scope);
            }
        }

        for (app_name, domain_scope) in dormant_apps_to_upsert {
            if !installed_status_by_app.contains_key(&app_name) {
                let mut dormant_app = agent_storage::InstalledApp::new(app_name, domain_scope, "");
                dormant_app.status = agent_storage::InstalledAppStatus::Dormant;
                self.storage.upsert_installed_app(&dormant_app).context(
                    "failed to upsert dormant app during optimization pack import",
                )?;
            }
        }

        new_overrides
            .save_to_path(&overrides_path)
            .with_context(|| format!("failed to save {}", overrides_path.display()))?;

        // 4. Rebuild ToolRegistry from current tools (stripping old append_description first).
        let rebuilt_tools = extract_tools_stripping_overrides(&source_registry, &old_overrides);
        let new_registry = ToolRegistry::build_from_tools_with_overrides(
            rebuilt_tools,
            self.embedder.as_ref(),
            Some(&new_overrides),
        )
        .map_err(|e| anyhow!("failed to rebuild tool registry with imported overrides: {e}"))?;
        let registry_tools_count = new_registry.len();
        new_registry
            .save_bincode(tools_index_path)
            .map_err(|e| anyhow!("failed to save {}: {e}", tools_index_path.display()))?;

        // 5. Warm SemanticRoutingCache by re-embedding portable routing hints locally.
        let mut cache = match mode {
            MergeMode::Replace => SemanticRoutingCache::new(),
            MergeMode::Merge => load_routing_cache_or_new(&routing_cache_path),
        };

        let mut routing_hints_applied = 0usize;
        for hint in &pack.routing_metadata.routing_hints {
            let intent = hint.intent_sample.trim();
            let target = hint.target_tool_full_name.trim();
            if intent.is_empty() || target.is_empty() {
                continue;
            }
            let vec = self
                .embedder
                .embed_one(intent)
                .map_err(|e| anyhow!("failed to embed routing hint intent: {e}"))?;
            let domain = hint
                .domain
                .or_else(|| resolve_tool_domain(target, &new_overrides, Some(&new_registry)));
            let targets = vec![target.to_string()];
            cache.record(vec.clone(), None, targets.clone());
            if let Some(dom) = domain {
                cache.record(vec, Some(dom), targets);
            }
            routing_hints_applied += 1;
        }

        if routing_hints_applied > 0 || mode == MergeMode::Replace {
            cache
                .save_bincode(&routing_cache_path)
                .map_err(|e| anyhow!("failed to save {}: {e}", routing_cache_path.display()))?;
        }
        let routing_cache_warmed = routing_hints_applied > 0;

        // 6. Hot-swap in-memory ToolRegistry.
        {
            let mut guard = self
                .tool_registry
                .write()
                .map_err(|_| anyhow!("tool_registry write lock poisoned"))?;
            *guard = new_registry;
        }

        let history_count = self.history_count()?;
        let total_overrides_after = new_overrides.len();
        let clean_name = strip_brackets_plain(&sanitize_plain_text(
            &pack.manifest.name,
            MAX_PACK_NAME_CHARS,
        ));
        let mode_label = match mode {
            MergeMode::Merge => "merged",
            MergeMode::Replace => "replaced",
        };
        let human_summary = format!(
            "Imported \"{}\" ({mode_label} overrides): {} added, {} updated, {} removed, and {} routing shortcut{} warmed.",
            clean_name,
            diff.added_tools,
            diff.updated_tools,
            diff.removed_tools,
            routing_hints_applied,
            plural_s(routing_hints_applied),
        );

        Ok(ImportOptimizationPackReport {
            pack_path: pack_path.to_path_buf(),
            manifest: pack.manifest,
            merge_mode: mode,
            snapshot_dir,
            sha256_verified: true,
            embedder_compatibility,
            compatibility_warning,
            diff,
            total_overrides_after,
            registry_tools_count,
            routing_hints_applied,
            routing_cache_warmed,
            history_count,
            human_summary,
        })
    }
}

fn load_overrides_or_default(path: &Path) -> Result<ToolOverrides> {
    if path.is_file() {
        ToolOverrides::load_from_path(path)
            .with_context(|| format!("failed to load {}", path.display()))
    } else {
        Ok(ToolOverrides::default())
    }
}

fn load_routing_cache_or_new(cache_path: &Path) -> SemanticRoutingCache {
    if !cache_path.is_file() {
        return SemanticRoutingCache::new();
    }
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
}

fn resolve_tool_domain(
    full_name: &str,
    overrides: &ToolOverrides,
    registry: Option<&ToolRegistry>,
) -> Option<AppDomain> {
    if let Some(dom) = overrides
        .tools
        .get(full_name)
        .and_then(|ov| ov.domain)
    {
        return Some(dom);
    }
    if let Some(reg) = registry
        && let Some(dom) = reg.get_entry(full_name).and_then(|e| e.domain)
    {
        return Some(dom);
    }
    split_namespaced(full_name).and_then(|(srv, _)| AppDomain::from_server_id(srv))
}

fn collect_covered_domains(
    overrides: &ToolOverrides,
    hints: &[PortableRoutingHint],
    registry: Option<&ToolRegistry>,
    existing: &[String],
) -> Vec<String> {
    let mut domains: BTreeSet<String> = BTreeSet::new();
    for raw in existing {
        let cleaned = strip_brackets_plain(&sanitize_plain_text(raw, 48)).to_lowercase();
        if !cleaned.is_empty() {
            domains.insert(cleaned);
        }
    }
    for full_name in overrides.tools.keys() {
        if let Some(dom) = resolve_tool_domain(full_name, overrides, registry) {
            domains.insert(dom.canonical_name().to_string());
        }
    }
    for hint in hints {
        if let Some(dom) = hint.domain.or_else(|| {
            split_namespaced(&hint.target_tool_full_name)
                .and_then(|(srv, _)| AppDomain::from_server_id(srv))
        }) {
            domains.insert(dom.canonical_name().to_string());
        }
    }
    domains.into_iter().collect()
}

fn strip_brackets_plain(raw: &str) -> String {
    raw.replace(['{', '}', '[', ']'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn humanize_tool_name(full_name: &str) -> String {
    if let Some((server, raw)) = split_namespaced(full_name) {
        let server_title = title_case_words(server);
        let raw_title = title_case_words(raw);
        if server_title.is_empty() {
            raw_title
        } else if raw_title.is_empty() {
            server_title
        } else {
            format!("{server_title} · {raw_title}")
        }
    } else {
        title_case_words(full_name)
    }
}

fn title_case_words(raw: &str) -> String {
    let cleaned = strip_brackets_plain(raw);
    cleaned
        .split(['_', '-', '.', ' '])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => {
                    let mut word = String::new();
                    for ch in first.to_uppercase() {
                        word.push(ch);
                    }
                    word.push_str(&chars.as_str().to_lowercase());
                    word
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn plural_s(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_mcp::McpToolInfo;
    use agent_storage::{FrictionSignalKind, NewRoutingProposal, Storage};
    use agent_types::DataPaths;
    use mcp_router::{Embedder, HybridRetriever, ToolOverride, default_embedder};
    use serde_json::json;
    use std::fs;
    use std::sync::{Arc, RwLock};
    use tempfile::TempDir;

    struct AltEmbedder {
        id: &'static str,
        dim: usize,
    }

    impl Embedder for AltEmbedder {
        fn id(&self) -> &str {
            self.id
        }

        fn dim(&self) -> usize {
            self.dim
        }

        fn embed_one(&self, text: &str) -> mcp_router::Result<Vec<f32>> {
            // Simple deterministic unit-ish vector based on text bytes in `self.dim`.
            let mut vec = vec![0.0_f32; self.dim];
            for (idx, b) in text.bytes().enumerate() {
                vec[idx % self.dim] += (b as f32) / 255.0;
            }
            let norm: f32 = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
            if norm > 0.0 {
                for v in &mut vec {
                    *v /= norm;
                }
            }
            Ok(vec)
        }
    }

    fn build_test_registry(embedder: &dyn Embedder) -> ToolRegistry {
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
            (
                "pdf".to_string(),
                McpToolInfo {
                    name: "extract_tables".to_string(),
                    description: "Extract tables from a PDF document".to_string(),
                    input_schema: json!({
                        "type": "object",
                        "properties": { "path": { "type": "string" } },
                        "required": ["path"]
                    }),
                    annotations: None,
                },
            ),
        ];
        ToolRegistry::build_from_tools(tools, embedder).unwrap()
    }

    fn make_engine(
        root: &Path,
        embedder: Arc<dyn Embedder>,
    ) -> (DataPaths, Storage, Arc<RwLock<ToolRegistry>>, SelfTuningEngine) {
        let paths = DataPaths::from_root(root.join("data"));
        paths.ensure_dirs().unwrap();
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let reg = build_test_registry(embedder.as_ref());
        reg.save_bincode(&paths.tools_index_path).unwrap();
        let reg_arc = Arc::new(RwLock::new(reg));
        let engine = SelfTuningEngine::new(
            paths.clone(),
            storage.clone(),
            Arc::clone(&reg_arc),
            embedder,
        );
        (paths, storage, reg_arc, engine)
    }

    #[test]
    fn export_preview_import_merge_and_replace_and_revert_empty_and_populated() {
        let tmp = TempDir::new().unwrap();
        let embedder_a = default_embedder();
        let (_paths_a, storage_a, _reg_a, engine_a) =
            make_engine(&tmp.path().join("machine_a"), Arc::clone(&embedder_a));

        // Machine A approves a routing improvement + a leaky/duplicate row that must be filtered/deduped.
        let prop1 = storage_a
            .insert_routing_proposal(&NewRoutingProposal {
                proposal_id: None,
                job_id: None,
                signal_kind: FrictionSignalKind::RetrievalMiss,
                user_intent_sample: "Lập bảng chấm công tăng ca tháng 12 xuất Excel".into(),
                target_tool_full_name: "grid__op_x".into(),
                human_readable_summary: "Boost grid op_x for Vietnamese timesheet Excel requests."
                    .into(),
                proposed_tags: vec!["cham cong".into(), "tang ca".into(), ".xlsx".into()],
                proposed_append_description:
                    "Ghi bang cham cong tang ca va bang luong Excel.".into(),
                confidence: 0.92,
                status: RoutingProposalStatus::Pending,
            })
            .unwrap();
        engine_a
            .apply_improvement_proposal(&prop1.proposal_id)
            .unwrap();

        // Duplicate approved proposal (different casing) -> should deduplicate in export.
        let prop_dup = storage_a
            .insert_routing_proposal(&NewRoutingProposal {
                proposal_id: None,
                job_id: None,
                signal_kind: FrictionSignalKind::ValidationRetry,
                user_intent_sample: "lập bảng chấm công tăng ca tháng 12 xuất excel".into(),
                target_tool_full_name: "grid__op_x".into(),
                human_readable_summary: "Duplicate timesheet hint".into(),
                proposed_tags: vec!["timesheet".into()],
                proposed_append_description: "Pass range and values.".into(),
                confidence: 0.85,
                status: RoutingProposalStatus::Pending,
            })
            .unwrap();
        storage_a
            .update_routing_proposal_status(&prop_dup.proposal_id, RoutingProposalStatus::Approved)
            .unwrap();

        // Leaky approved proposal containing raw JSON/TOML -> must be skipped.
        let prop_leaky = storage_a
            .insert_routing_proposal(&NewRoutingProposal {
                proposal_id: None,
                job_id: None,
                signal_kind: FrictionSignalKind::UserCorrection,
                user_intent_sample: "[tools.\"grid__op_x\"] {\"bad\": 1}".into(),
                target_tool_full_name: "grid__op_x".into(),
                human_readable_summary: "Leaky summary".into(),
                proposed_tags: vec!["bad".into()],
                proposed_append_description: "bad".into(),
                confidence: 0.9,
                status: RoutingProposalStatus::Pending,
            })
            .unwrap();
        storage_a
            .update_routing_proposal_status(
                &prop_leaky.proposal_id,
                RoutingProposalStatus::Approved,
            )
            .unwrap();

        let pack_path = tmp.path().join("team-routing.eaa-opt");
        let export_rep = engine_a
            .export_optimization_pack(
                &pack_path,
                ExportPackOptions {
                    name: "Finance Team Pack".into(),
                    description: "Shared Vietnamese Excel routing rules".into(),
                    author: "Finance Ops".into(),
                    include_routing_hints: true,
                },
            )
            .unwrap();
        assert!(pack_path.is_file());
        assert!(export_rep.file_size_bytes > 0);
        assert_eq!(export_rep.manifest.tool_override_count, 1);
        assert_eq!(export_rep.manifest.routing_hint_count, 1);
        assert!(!contains_raw_json_or_toml(&export_rep.human_summary));

        // Machine B starts EMPTY (no tool_overrides.toml, no routing_cache.bin).
        let embedder_b = default_embedder();
        let (paths_b, _storage_b, reg_b, engine_b) =
            make_engine(&tmp.path().join("machine_b"), Arc::clone(&embedder_b));
        assert!(!paths_b.tool_overrides_path().exists());
        assert!(!paths_b.routing_cache_path().exists());

        let query = "Lập bảng chấm công tăng ca tháng 12 xuất Excel";
        let score_before = {
            let guard = reg_b.read().unwrap();
            let retriever = HybridRetriever::new(Arc::new(guard.clone()), Arc::clone(&embedder_b));
            retriever
                .search(query, None, 3)
                .unwrap()
                .into_iter()
                .find(|h| h.full_name == "grid__op_x")
                .map(|h| h.score)
                .unwrap_or(0.0)
        };

        // Preview in Merge mode (pure read-only -> zero snapshots/files created).
        let preview_merge = engine_b
            .preview_optimization_pack(&pack_path, MergeMode::Merge)
            .unwrap();
        assert!(preview_merge.sha256_verified);
        assert_eq!(
            preview_merge.embedder_compatibility,
            EmbedderCompatibility::ExactMatch
        );
        assert_eq!(preview_merge.diff.added_tools, 1);
        assert_eq!(preview_merge.routing_hints_count, 1);
        assert_eq!(preview_merge.covered_domains, vec!["excel".to_string()]);
        assert!(!contains_raw_json_or_toml(&preview_merge.human_summary));
        assert_eq!(engine_b.history_count().unwrap(), 0);
        assert!(!paths_b.tool_overrides_path().exists());

        // Import in Merge mode onto empty state.
        let import_merge = engine_b
            .import_optimization_pack(&pack_path, MergeMode::Merge)
            .unwrap();
        assert!(import_merge.sha256_verified);
        assert_eq!(import_merge.total_overrides_after, 1);
        assert_eq!(import_merge.routing_hints_applied, 1);
        assert!(import_merge.routing_cache_warmed);
        assert_eq!(import_merge.history_count, 1);
        assert!(paths_b.tool_overrides_path().is_file());
        assert!(paths_b.routing_cache_path().is_file());
        assert!(!contains_raw_json_or_toml(&import_merge.human_summary));

        // Verify HybridRetriever improved and SemanticRoutingCache warmed.
        let score_after = {
            let guard = reg_b.read().unwrap();
            let retriever = HybridRetriever::new(Arc::new(guard.clone()), Arc::clone(&embedder_b));
            retriever
                .search(query, None, 3)
                .unwrap()
                .into_iter()
                .find(|h| h.full_name == "grid__op_x")
                .map(|h| h.score)
                .unwrap_or(0.0)
        };
        assert!(score_after > score_before);

        let mut cache_b = SemanticRoutingCache::load_bincode(&paths_b.routing_cache_path()).unwrap();
        let q_vec = embedder_b.embed_one(query).unwrap();
        assert_eq!(
            cache_b.lookup_default(&q_vec, None),
            Some(vec!["grid__op_x".to_string()])
        );
        assert_eq!(
            cache_b.lookup_default(&q_vec, Some(AppDomain::Excel)),
            Some(vec!["grid__op_x".to_string()])
        );

        // Revert back to empty-before state.
        let rev_empty = engine_b.revert_last_improvement().unwrap();
        assert!(rev_empty.restored_overrides);
        assert!(rev_empty.restored_routing_cache);
        assert!(!paths_b.tool_overrides_path().exists());
        assert!(!paths_b.routing_cache_path().exists());
        assert_eq!(engine_b.history_count().unwrap(), 0);

        // Now populate Machine B with a pre-existing override + routing cache entry before Merge & Replace!
        let mut local_ov = ToolOverrides::default();
        local_ov.tools.insert(
            "word__new_document".to_string(),
            ToolOverride {
                description: None,
                append_description: Some("Local Word note.".into()),
                tags: vec!["local_word".into()],
                replace_tags: false,
                is_core: None,
                is_destructive: None,
                domain: Some(AppDomain::Word),
                dormant: false,
            },
        );
        local_ov
            .save_to_path(&paths_b.tool_overrides_path())
            .unwrap();
        let mut local_cache = SemanticRoutingCache::new();
        let word_vec = embedder_b.embed_one("create local word report").unwrap();
        local_cache.record(
            word_vec.clone(),
            Some(AppDomain::Word),
            vec!["word__new_document".to_string()],
        );
        local_cache
            .save_bincode(&paths_b.routing_cache_path())
            .unwrap();

        // Import Merge: keeps word__new_document + adds grid__op_x, keeps local cache + adds pack hint.
        let import_populated_merge = engine_b
            .import_optimization_pack(&pack_path, MergeMode::Merge)
            .unwrap();
        assert_eq!(import_populated_merge.total_overrides_after, 2);
        let mut merged_cache =
            SemanticRoutingCache::load_bincode(&paths_b.routing_cache_path()).unwrap();
        assert_eq!(
            merged_cache.lookup_default(&word_vec, Some(AppDomain::Word)),
            Some(vec!["word__new_document".to_string()])
        );
        assert_eq!(
            merged_cache.lookup_default(&q_vec, None),
            Some(vec!["grid__op_x".to_string()])
        );

        // Preview Replace: word__new_document will be removed.
        let preview_replace = engine_b
            .preview_optimization_pack(&pack_path, MergeMode::Replace)
            .unwrap();
        assert_eq!(preview_replace.diff.removed_tools, 1);
        assert_eq!(preview_replace.diff.unchanged_tools, 1);

        // Import Replace: removes word__new_document and resets routing cache to pack hints only.
        let import_replace = engine_b
            .import_optimization_pack(&pack_path, MergeMode::Replace)
            .unwrap();
        assert_eq!(import_replace.total_overrides_after, 1);
        assert_eq!(import_replace.history_count, 2);
        let mut replaced_cache =
            SemanticRoutingCache::load_bincode(&paths_b.routing_cache_path()).unwrap();
        assert_eq!(
            replaced_cache.lookup_default(&word_vec, Some(AppDomain::Word)),
            None
        );
        assert_eq!(
            replaced_cache.lookup_default(&q_vec, None),
            Some(vec!["grid__op_x".to_string()])
        );

        // Revert #1 (undoes Replace -> restores Merge state with 2 overrides + both cache entries).
        engine_b.revert_last_improvement().unwrap();
        let restored_merged = ToolOverrides::load_from_path(&paths_b.tool_overrides_path()).unwrap();
        assert_eq!(restored_merged.len(), 2);

        // Revert #2 (undoes Merge -> restores populated-before state with 1 local override + local cache).
        engine_b.revert_last_improvement().unwrap();
        let restored_local = ToolOverrides::load_from_path(&paths_b.tool_overrides_path()).unwrap();
        assert_eq!(restored_local.len(), 1);
        assert!(restored_local.tools.contains_key("word__new_document"));
        let mut restored_cache =
            SemanticRoutingCache::load_bincode(&paths_b.routing_cache_path()).unwrap();
        assert_eq!(
            restored_cache.lookup_default(&word_vec, Some(AppDomain::Word)),
            Some(vec!["word__new_document".to_string()])
        );
        assert_eq!(restored_cache.lookup_default(&q_vec, None), None);
        assert_eq!(engine_b.history_count().unwrap(), 0);
    }

    #[test]
    fn tampered_pack_fails_with_zero_snapshot_or_file_side_effects() {
        let tmp = TempDir::new().unwrap();
        let embedder = default_embedder();
        let (_paths_a, storage_a, _reg_a, engine_a) =
            make_engine(&tmp.path().join("a"), Arc::clone(&embedder));
        let p = storage_a
            .insert_routing_proposal(&NewRoutingProposal::new(
                FrictionSignalKind::RetrievalMiss,
                "export xlsx",
                "grid__op_x",
                "Boost grid op_x",
            ))
            .unwrap();
        engine_a.apply_improvement_proposal(&p.proposal_id).unwrap();

        let pack_path = tmp.path().join("valid.eaa-opt");
        engine_a
            .export_optimization_pack(&pack_path, ExportPackOptions::default())
            .unwrap();

        // Tamper 1 byte near the middle of the ZIP archive.
        let mut raw = fs::read(&pack_path).unwrap();
        let mid = raw.len() / 2;
        raw[mid] ^= 0xff;
        let tampered_path = tmp.path().join("tampered.eaa-opt");
        fs::write(&tampered_path, &raw).unwrap();

        let (paths_b, _storage_b, _reg_b, engine_b) =
            make_engine(&tmp.path().join("b"), Arc::clone(&embedder));
        let before_index_bytes = fs::read(&paths_b.tools_index_path).unwrap();

        assert!(
            engine_b
                .preview_optimization_pack(&tampered_path, MergeMode::Merge)
                .is_err()
        );
        assert!(
            engine_b
                .import_optimization_pack(&tampered_path, MergeMode::Merge)
                .is_err()
        );
        assert_eq!(engine_b.history_count().unwrap(), 0);
        assert!(!paths_b.tool_overrides_path().exists());
        assert!(!paths_b.routing_cache_path().exists());
        assert_eq!(
            fs::read(&paths_b.tools_index_path).unwrap(),
            before_index_bytes
        );
    }

    #[test]
    fn mismatched_embedder_fingerprint_warns_and_reembeds_cleanly() {
        let tmp = TempDir::new().unwrap();
        let embedder_a: Arc<dyn Embedder> = Arc::new(AltEmbedder {
            id: "alt-embed-v1",
            dim: 64,
        });
        let (_paths_a, storage_a, _reg_a, engine_a) =
            make_engine(&tmp.path().join("a"), Arc::clone(&embedder_a));

        let prop = storage_a
            .insert_routing_proposal(&NewRoutingProposal {
                proposal_id: None,
                job_id: None,
                signal_kind: FrictionSignalKind::RetrievalMiss,
                user_intent_sample: "trich xuat bang tu hoa don pdf".into(),
                target_tool_full_name: "pdf__extract_tables".into(),
                human_readable_summary: "Boost pdf extract_tables for invoice table extraction."
                    .into(),
                proposed_tags: vec!["hoa don".into(), "invoice table".into()],
                proposed_append_description: "Use for Vietnamese invoice tables.".into(),
                confidence: 0.9,
                status: RoutingProposalStatus::Pending,
            })
            .unwrap();
        engine_a
            .apply_improvement_proposal(&prop.proposal_id)
            .unwrap();

        let pack_path = tmp.path().join("cross-embedder.eaa-opt");
        engine_a
            .export_optimization_pack(&pack_path, ExportPackOptions::default())
            .unwrap();

        // Machine B uses the default 256-dim LocalHashEmbedder.
        let embedder_b = default_embedder();
        let (paths_b, _storage_b, reg_b, engine_b) =
            make_engine(&tmp.path().join("b"), Arc::clone(&embedder_b));

        let preview = engine_b
            .preview_optimization_pack(&pack_path, MergeMode::Merge)
            .unwrap();
        assert_eq!(
            preview.embedder_compatibility,
            EmbedderCompatibility::CompatibleReembedRequired
        );
        assert!(preview.compatibility_warning.is_some());

        let import_rep = engine_b
            .import_optimization_pack(&pack_path, MergeMode::Merge)
            .unwrap();
        assert_eq!(
            import_rep.embedder_compatibility,
            EmbedderCompatibility::CompatibleReembedRequired
        );
        assert!(import_rep.compatibility_warning.is_some());
        assert!(import_rep.routing_cache_warmed);

        // Verify cache was re-embedded in Machine B's 256-dim space and hits immediately.
        let mut cache_b = SemanticRoutingCache::load_bincode(&paths_b.routing_cache_path()).unwrap();
        let q_vec = embedder_b
            .embed_one("trich xuat bang tu hoa don pdf")
            .unwrap();
        assert_eq!(q_vec.len(), embedder_b.dim());
        assert_eq!(
            cache_b.lookup_default(&q_vec, Some(AppDomain::Pdf)),
            Some(vec!["pdf__extract_tables".to_string()])
        );
        let guard = reg_b.read().unwrap();
        assert_eq!(guard.embedder_id, embedder_b.id());
        assert_eq!(guard.embedder_dim, embedder_b.dim());
    }

    #[test]
    fn import_marks_uninstalled_app_overrides_dormant_and_upserts_dormant_app() {
        let tmp = TempDir::new().unwrap();
        let embedder = default_embedder();
        let (paths_a, _storage_a, _reg_a, engine_a) =
            make_engine(&tmp.path().join("a"), Arc::clone(&embedder));

        let mut pack_ov = ToolOverrides::default();
        pack_ov.tools.insert(
            "cad__draw_line".to_string(),
            ToolOverride {
                description: None,
                append_description: Some("CAD batch drawing rule.".into()),
                tags: vec!["cad_line".into()],
                replace_tags: false,
                is_core: None,
                is_destructive: None,
                domain: Some(AppDomain::AutoCad),
                dormant: false,
            },
        );
        pack_ov
            .save_to_path(&paths_a.tool_overrides_path())
            .unwrap();

        let pack_path = tmp.path().join("cad-pack.eaa-opt");
        engine_a
            .export_optimization_pack(&pack_path, ExportPackOptions::default())
            .unwrap();

        let (paths_b, storage_b, _reg_b, engine_b) =
            make_engine(&tmp.path().join("b"), Arc::clone(&embedder));
        // Seed `word` as active, but `cad` is NOT installed.
        let word_app = agent_storage::InstalledApp::new("word", "office.document", "v1");
        storage_b.upsert_installed_app(&word_app).unwrap();

        let rep = engine_b
            .import_optimization_pack(&pack_path, MergeMode::Merge)
            .unwrap();
        assert_eq!(rep.total_overrides_after, 1);

        let loaded = ToolOverrides::load_from_path(&paths_b.tool_overrides_path()).unwrap();
        assert!(loaded.tools["cad__draw_line"].dormant);

        let cad_row = storage_b
            .get_installed_app("cad")
            .unwrap()
            .expect("cad upserted as dormant");
        assert_eq!(cad_row.status, agent_storage::InstalledAppStatus::Dormant);
        assert_eq!(cad_row.domain, "cad.drawing");
    }
}
