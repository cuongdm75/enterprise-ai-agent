//! Portable `.eaa-opt` Optimization Pack format (Session 10).
//!
//! Bundles learned [`ToolOverrides`] and portable routing hints into a
//! deflate-compressed ZIP archive with SHA-256 payload integrity verification,
//! embedder compatibility checks, delta extraction, and human-friendly diffing.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::domain::AppDomain;
use crate::embedder::Embedder;
use crate::error::{Result, RouterError};
use crate::overrides::{ToolOverride, ToolOverrides};
use crate::registry::split_namespaced;

/// Magic identifier written into `manifest.json` for `.eaa-opt` archives.
pub const OPTIMIZATION_PACK_MAGIC: &str = "eaa-optimization-pack";

/// Current `.eaa-opt` archive format version.
pub const OPTIMIZATION_PACK_FORMAT_VERSION: u32 = 1;

/// Archive entry name for the pack manifest.
pub const MANIFEST_ENTRY_NAME: &str = "manifest.json";

/// Archive entry name for the bundled tool overrides TOML.
pub const OVERRIDES_ENTRY_NAME: &str = "tool_overrides.toml";

/// Archive entry name for the bundled portable routing metadata JSON.
pub const ROUTING_HINTS_ENTRY_NAME: &str = "routing_hints.json";

/// Maximum allowed uncompressed size (16 MiB) for any single archive entry.
pub const MAX_ARCHIVE_ENTRY_BYTES: u64 = 16 * 1024 * 1024;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Computes the lowercase hexadecimal SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Builds a canonical embedder fingerprint string for an [`Embedder`].
pub fn embedder_fingerprint(embedder: &dyn Embedder) -> String {
    embedder_fingerprint_from_parts(embedder.id(), embedder.dim())
}

/// Builds a canonical embedder fingerprint string from explicit `(id, dim)` parts.
pub fn embedder_fingerprint_from_parts(id: &str, dim: usize) -> String {
    format!("{}::dim={}", id.trim(), dim)
}

/// Compatibility assessment between a pack's recorded embedder and the local embedder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmbedderCompatibility {
    /// Pack and local workspace use the exact same embedder identifier and dimensionality.
    ExactMatch,
    /// Embedders differ; overrides remain portable and local vectors will be re-embedded.
    CompatibleReembedRequired,
    /// Pack manifest lacks a valid or parseable embedder fingerprint.
    Unknown,
}

/// Strategy for applying imported [`ToolOverrides`] onto existing workspace overrides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeMode {
    /// Union tags, append novel guidance, and preserve existing overrides for untouched tools.
    Merge,
    /// Replace all existing workspace overrides with the incoming pack overrides.
    Replace,
}

impl MergeMode {
    /// Parses a merge mode string (`"merge"` or `"replace"`, case-insensitive).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "merge" => Some(Self::Merge),
            "replace" => Some(Self::Replace),
            _ => None,
        }
    }

    /// Returns the canonical lowercase string representation of this [`MergeMode`].
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Replace => "replace",
        }
    }
}

/// Classification of how a single tool's override changes under an import preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolDiffKind {
    /// Tool override is newly introduced.
    Added,
    /// Existing tool override is modified.
    Updated,
    /// Existing tool override is removed (possible in [`MergeMode::Replace`]).
    Removed,
    /// Existing tool override remains identical.
    Unchanged,
}

/// Portable routing hint stripped of raw local vector payloads so packs remain compact and
/// embedder-agnostic across installations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortableRoutingHint {
    /// Representative natural-language intent phrase or query pattern.
    pub intent_sample: String,
    /// Target namespaced tool full name (`<server>__<tool>`).
    pub target_tool_full_name: String,
    /// Optional application domain scope for the routing hint.
    #[serde(default)]
    pub domain: Option<AppDomain>,
    /// Human-readable explanation of why this routing hint helps.
    #[serde(default)]
    pub summary: String,
    /// Confidence score in `[0.0, 1.0]`.
    #[serde(default)]
    pub confidence: f64,
}

/// Portable routing metadata stored in `routing_hints.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PortableRoutingMetadata {
    /// Collected routing hints without raw float embedding vectors.
    #[serde(default)]
    pub routing_hints: Vec<PortableRoutingHint>,
    /// Distinct domain names covered by this optimization pack.
    #[serde(default)]
    pub covered_domains: Vec<String>,
}

/// Manifest stored in `manifest.json` inside an `.eaa-opt` ZIP archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptimizationPackManifest {
    /// Format magic identifier (`"eaa-optimization-pack"`).
    pub magic: String,
    /// Archive format version (`1`).
    pub format_version: u32,
    /// Human-readable pack name.
    pub name: String,
    /// Human-readable pack description.
    pub description: String,
    /// Pack author name or handle.
    pub author: String,
    /// RFC 3339 UTC timestamp when the pack was built.
    pub created_at: String,
    /// Identifier of the embedder active when the pack was exported.
    pub embedder_id: String,
    /// Dimensionality of the embedder active when the pack was exported.
    pub embedder_dim: usize,
    /// Canonical embedder fingerprint (`"<id>::dim=<dim>"`).
    pub embedder_fingerprint: String,
    /// Number of tool overrides bundled in `tool_overrides.toml`.
    pub tool_override_count: usize,
    /// Number of portable routing hints bundled in `routing_hints.json`.
    pub routing_hint_count: usize,
    /// Map of archive entry name to lowercase SHA-256 hex digest.
    #[serde(default)]
    pub payload_sha256: BTreeMap<String, String>,
}

/// Per-tool diff entry produced by [`compute_pack_diff`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOverrideDiffItem {
    /// Raw namespaced tool identifier (`<server>__<tool>` or `<tool>`).
    pub full_name: String,
    /// Human-friendly display title (e.g. `"Grid · Write Sheet"`).
    pub display_name: String,
    /// Classification of the change for this tool.
    pub change_kind: ToolDiffKind,
    /// Tags added relative to the current configuration.
    pub added_tags: Vec<String>,
    /// Tags removed relative to the current configuration.
    pub removed_tags: Vec<String>,
    /// Whether `description` or `append_description` changed.
    pub description_changed: bool,
    /// Whether `is_core`, `is_destructive`, `domain`, or `replace_tags` changed.
    pub flags_changed: bool,
    /// Plain-language summary free of raw JSON/TOML syntax.
    pub human_summary: String,
}

/// Aggregate preview diff produced by [`compute_pack_diff`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptimizationPackDiff {
    /// Merge mode used to evaluate this preview.
    pub merge_mode: MergeMode,
    /// Number of newly added tool overrides.
    pub added_tools: usize,
    /// Number of updated tool overrides.
    pub updated_tools: usize,
    /// Number of removed tool overrides.
    pub removed_tools: usize,
    /// Number of unchanged tool overrides.
    pub unchanged_tools: usize,
    /// Total count of added tags across all tools.
    pub total_added_tags: usize,
    /// Total count of removed tags across all tools.
    pub total_removed_tags: usize,
    /// Sorted per-tool diff items.
    pub items: Vec<ToolOverrideDiffItem>,
}

/// In-memory representation of a complete `.eaa-opt` Optimization Pack.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptimizationPack {
    /// Pack manifest metadata and SHA-256 payload checksums.
    pub manifest: OptimizationPackManifest,
    /// Bundled tool metadata overrides.
    pub overrides: ToolOverrides,
    /// Bundled portable routing hints and domain coverage.
    pub routing_metadata: PortableRoutingMetadata,
}

impl OptimizationPack {
    /// Builds a new [`OptimizationPack`] with exact SHA-256 digests computed over the
    /// serialized `tool_overrides.toml` and `routing_hints.json` payloads.
    pub fn build(
        name: impl Into<String>,
        description: impl Into<String>,
        author: impl Into<String>,
        embedder: &dyn Embedder,
        overrides: ToolOverrides,
        routing_metadata: PortableRoutingMetadata,
    ) -> Result<Self> {
        let overrides_toml = overrides.to_toml_string()?;
        let routing_bytes = serde_json::to_vec_pretty(&routing_metadata)?;

        let mut payload_sha256 = BTreeMap::new();
        payload_sha256.insert(
            OVERRIDES_ENTRY_NAME.to_string(),
            sha256_hex(overrides_toml.as_bytes()),
        );
        payload_sha256.insert(
            ROUTING_HINTS_ENTRY_NAME.to_string(),
            sha256_hex(&routing_bytes),
        );

        let embedder_id = embedder.id().trim().to_string();
        let embedder_dim = embedder.dim();
        let fingerprint = embedder_fingerprint(embedder);

        let manifest = OptimizationPackManifest {
            magic: OPTIMIZATION_PACK_MAGIC.to_string(),
            format_version: OPTIMIZATION_PACK_FORMAT_VERSION,
            name: name.into(),
            description: description.into(),
            author: author.into(),
            created_at: Utc::now().to_rfc3339(),
            embedder_id,
            embedder_dim,
            embedder_fingerprint: fingerprint,
            tool_override_count: overrides.len(),
            routing_hint_count: routing_metadata.routing_hints.len(),
            payload_sha256,
        };

        Ok(Self {
            manifest,
            overrides,
            routing_metadata,
        })
    }

    /// Serializes the pack into deflate-compressed ZIP bytes.
    ///
    /// The bytes written for `tool_overrides.toml` and `routing_hints.json` use the exact
    /// same deterministic encoders used by [`OptimizationPack::build`] so their SHA-256
    /// checksums match `manifest.payload_sha256`.
    pub fn write_to_bytes(&self) -> Result<Vec<u8>> {
        let manifest_bytes = serde_json::to_vec_pretty(&self.manifest)?;
        let overrides_bytes = self.overrides.to_toml_string()?.into_bytes();
        let routing_bytes = serde_json::to_vec_pretty(&self.routing_metadata)?;

        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut cursor);
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

            writer.start_file(MANIFEST_ENTRY_NAME, options)?;
            writer.write_all(&manifest_bytes)?;

            writer.start_file(OVERRIDES_ENTRY_NAME, options)?;
            writer.write_all(&overrides_bytes)?;

            writer.start_file(ROUTING_HINTS_ENTRY_NAME, options)?;
            writer.write_all(&routing_bytes)?;

            writer.finish()?;
        }

        Ok(cursor.into_inner())
    }

    /// Atomically writes the `.eaa-opt` archive to `path` (create parent directories, write
    /// temporary file, `sync_all`, and rename into place), returning the written byte count.
    pub fn write_to_path(&self, path: &Path) -> Result<u64> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let encoded = self.write_to_bytes()?;
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("pack.eaa-opt");
        let tmp_name = format!(".{file_name}.tmp.{}.{seq}", std::process::id());
        let tmp_path = path.with_file_name(tmp_name);

        let write_result = (|| -> Result<()> {
            let mut file = fs::File::create(&tmp_path)?;
            file.write_all(&encoded)?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        if let Err(err) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(RouterError::Io(err));
        }

        Ok(encoded.len() as u64)
    }

    /// Reads and verifies an `.eaa-opt` archive from raw ZIP bytes.
    ///
    /// Rejects corrupt ZIP archives, path traversal entries, symlinks, entries exceeding
    /// [`MAX_ARCHIVE_ENTRY_BYTES`], invalid manifest magic/version, missing required
    /// payloads, missing checksum entries, and SHA-256 mismatches.
    pub fn read_from_bytes(bytes: &[u8]) -> Result<Self> {
        let mut archive = ZipArchive::new(Cursor::new(bytes))?;
        let mut entries: BTreeMap<String, Vec<u8>> = BTreeMap::new();

        for i in 0..archive.len() {
            let entry = archive.by_index(i)?;
            let raw_name = entry.name().to_string();
            validate_safe_archive_entry_name(&raw_name, entry.enclosed_name().is_some())?;

            if entry.is_symlink() {
                return Err(RouterError::OptimizationPack(format!(
                    "archive entry `{raw_name}` is a symlink, which is not permitted"
                )));
            }
            if entry.is_dir() {
                continue;
            }

            if entry.size() > MAX_ARCHIVE_ENTRY_BYTES {
                return Err(RouterError::OptimizationPack(format!(
                    "archive entry `{raw_name}` exceeds maximum allowed size of {MAX_ARCHIVE_ENTRY_BYTES} bytes"
                )));
            }

            if entries.contains_key(&raw_name) {
                return Err(RouterError::OptimizationPack(format!(
                    "duplicate archive entry `{raw_name}`"
                )));
            }

            let mut limited = entry.take(MAX_ARCHIVE_ENTRY_BYTES + 1);
            let mut content = Vec::new();
            limited.read_to_end(&mut content)?;
            if content.len() as u64 > MAX_ARCHIVE_ENTRY_BYTES {
                return Err(RouterError::OptimizationPack(format!(
                    "archive entry `{raw_name}` decompressed beyond maximum allowed size of {MAX_ARCHIVE_ENTRY_BYTES} bytes"
                )));
            }

            entries.insert(raw_name, content);
        }

        let manifest_bytes = entries.get(MANIFEST_ENTRY_NAME).ok_or_else(|| {
            RouterError::OptimizationPack(format!(
                "missing required manifest entry `{MANIFEST_ENTRY_NAME}`"
            ))
        })?;
        let manifest: OptimizationPackManifest = serde_json::from_slice(manifest_bytes)?;

        if manifest.magic != OPTIMIZATION_PACK_MAGIC {
            return Err(RouterError::OptimizationPack(format!(
                "invalid optimization pack magic `{}` (expected `{OPTIMIZATION_PACK_MAGIC}`)",
                manifest.magic
            )));
        }

        if manifest.format_version != OPTIMIZATION_PACK_FORMAT_VERSION {
            return Err(RouterError::OptimizationPack(format!(
                "unsupported optimization pack format version {} (expected {OPTIMIZATION_PACK_FORMAT_VERSION})",
                manifest.format_version
            )));
        }

        for required in [OVERRIDES_ENTRY_NAME, ROUTING_HINTS_ENTRY_NAME] {
            if !entries.contains_key(required) {
                return Err(RouterError::OptimizationPack(format!(
                    "missing required payload entry `{required}`"
                )));
            }
            if !manifest.payload_sha256.contains_key(required) {
                return Err(RouterError::OptimizationPack(format!(
                    "manifest payload_sha256 is missing required digest for `{required}`"
                )));
            }
        }

        for (entry_name, expected_hex) in &manifest.payload_sha256 {
            let entry_bytes = entries.get(entry_name).ok_or_else(|| {
                RouterError::OptimizationPack(format!(
                    "manifest lists digest for missing archive entry `{entry_name}`"
                ))
            })?;
            let actual_hex = sha256_hex(entry_bytes);
            if !actual_hex.eq_ignore_ascii_case(expected_hex.trim()) {
                return Err(RouterError::OptimizationPack(format!(
                    "SHA-256 integrity check failed for `{entry_name}` (expected {}, got {actual_hex})",
                    expected_hex.trim()
                )));
            }
        }

        let overrides_bytes = entries.get(OVERRIDES_ENTRY_NAME).ok_or_else(|| {
            RouterError::OptimizationPack(format!("missing `{OVERRIDES_ENTRY_NAME}`"))
        })?;
        let overrides_str = std::str::from_utf8(overrides_bytes).map_err(|err| {
            RouterError::OptimizationPack(format!(
                "`{OVERRIDES_ENTRY_NAME}` is not valid UTF-8: {err}"
            ))
        })?;
        let overrides = ToolOverrides::from_toml_str(overrides_str)?;

        let routing_bytes = entries.get(ROUTING_HINTS_ENTRY_NAME).ok_or_else(|| {
            RouterError::OptimizationPack(format!("missing `{ROUTING_HINTS_ENTRY_NAME}`"))
        })?;
        let routing_metadata: PortableRoutingMetadata = serde_json::from_slice(routing_bytes)?;

        Ok(Self {
            manifest,
            overrides,
            routing_metadata,
        })
    }

    /// Reads and verifies an `.eaa-opt` archive from `path`.
    pub fn read_from_path(path: &Path) -> Result<Self> {
        let bytes = fs::read(path)?;
        Self::read_from_bytes(&bytes)
    }

    /// Evaluates compatibility between the pack's recorded embedder and `local_embedder`.
    pub fn check_embedder_compatibility(
        &self,
        local_embedder: &dyn Embedder,
    ) -> (EmbedderCompatibility, Option<String>) {
        let Some((pack_id, pack_dim)) =
            parse_embedder_fingerprint(&self.manifest.embedder_fingerprint)
        else {
            return (
                EmbedderCompatibility::Unknown,
                Some(
                    "This optimization pack has an empty or unrecognized embedder fingerprint. Tool overrides can still be imported, and local search vectors will be rebuilt automatically."
                        .to_string(),
                ),
            );
        };

        let local_id = local_embedder.id().trim();
        let local_dim = local_embedder.dim();

        if pack_id == local_id && pack_dim == local_dim {
            (EmbedderCompatibility::ExactMatch, None)
        } else {
            (
                EmbedderCompatibility::CompatibleReembedRequired,
                Some(format!(
                    "This optimization pack was created with embedder `{pack_id}` ({pack_dim} dimensions), while your workspace uses `{local_id}` ({local_dim} dimensions). Tool overrides will still apply, and local embeddings will be recomputed automatically."
                )),
            )
        }
    }
}

impl ToolOverrides {
    /// Extracts only the overrides and field-level additions/changes in `self` relative to
    /// `baseline`, omitting unchanged tools and unchanged fields.
    pub fn delta_against(&self, baseline: &ToolOverrides) -> ToolOverrides {
        let mut delta = ToolOverrides::default();

        for (full_name, current_ov) in &self.tools {
            let Some(base_ov) = baseline.tools.get(full_name) else {
                delta.tools.insert(full_name.clone(), current_ov.clone());
                continue;
            };

            if current_ov == base_ov {
                continue;
            }

            let base_tag_keys = normalized_tag_key_set(&base_ov.tags);
            let cur_tag_keys = normalized_tag_key_set(&current_ov.tags);
            let added_tags = collect_missing_tags(&current_ov.tags, &base_tag_keys);
            let tags_removed = base_tag_keys.iter().any(|k| !cur_tag_keys.contains(k));

            let (tags, replace_tags) = if current_ov.replace_tags
                || (tags_removed && added_tags.is_empty())
            {
                if current_ov.tags != base_ov.tags || current_ov.replace_tags != base_ov.replace_tags
                {
                    (current_ov.tags.clone(), true)
                } else {
                    (Vec::new(), false)
                }
            } else {
                (added_tags, false)
            };

            let description = if current_ov.description != base_ov.description {
                current_ov.description.clone()
            } else {
                None
            };

            let append_description =
                if current_ov.append_description != base_ov.append_description {
                    current_ov.append_description.clone()
                } else {
                    None
                };

            let is_core = if current_ov.is_core != base_ov.is_core {
                current_ov.is_core
            } else {
                None
            };

            let is_destructive = if current_ov.is_destructive != base_ov.is_destructive {
                current_ov.is_destructive
            } else {
                None
            };

            let domain = if current_ov.domain != base_ov.domain {
                current_ov.domain
            } else {
                None
            };

            let exposure_tier = if current_ov.exposure_tier != base_ov.exposure_tier {
                current_ov.exposure_tier
            } else {
                None
            };

            let patch = ToolOverride {
                description,
                append_description,
                tags,
                replace_tags,
                is_core,
                is_destructive,
                domain,
                exposure_tier,
                dormant: current_ov.dormant,
            };

            if patch != ToolOverride::default() {
                delta.tools.insert(full_name.clone(), patch);
            }
        }

        delta
    }
}

/// Applies `incoming` overrides onto `current` according to `mode`.
pub fn merge_tool_overrides(
    current: &ToolOverrides,
    incoming: &ToolOverrides,
    mode: MergeMode,
) -> ToolOverrides {
    match mode {
        MergeMode::Replace => incoming.clone(),
        MergeMode::Merge => ToolOverrides::merge_layers(current, incoming),
    }
}

/// Computes a human-readable diff preview of applying `incoming` onto `current` under `mode`.
pub fn compute_pack_diff(
    current: &ToolOverrides,
    incoming: &ToolOverrides,
    mode: MergeMode,
) -> OptimizationPackDiff {
    let resulting = merge_tool_overrides(current, incoming, mode);

    let mut all_keys: BTreeSet<&str> = BTreeSet::new();
    for key in current.tools.keys() {
        all_keys.insert(key.as_str());
    }
    for key in resulting.tools.keys() {
        all_keys.insert(key.as_str());
    }

    let mut items = Vec::with_capacity(all_keys.len());
    let mut added_tools = 0usize;
    let mut updated_tools = 0usize;
    let mut removed_tools = 0usize;
    let mut unchanged_tools = 0usize;
    let mut total_added_tags = 0usize;
    let mut total_removed_tags = 0usize;

    for full_name in all_keys {
        let cur_opt = current.tools.get(full_name);
        let res_opt = resulting.tools.get(full_name);
        let display_name = humanize_tool_name(full_name);

        let item = match (cur_opt, res_opt) {
            (None, Some(res_ov)) => {
                added_tools += 1;
                let added_tags = deduplicate_tags(&res_ov.tags);
                let description_changed = has_non_empty_text(res_ov.description.as_deref())
                    || has_non_empty_text(res_ov.append_description.as_deref());
                let flags_changed = res_ov.is_core.is_some()
                    || res_ov.is_destructive.is_some()
                    || res_ov.domain.is_some()
                    || res_ov.replace_tags;
                total_added_tags += added_tags.len();
                let human_summary = format_added_summary(
                    &display_name,
                    &added_tags,
                    description_changed,
                    flags_changed,
                );
                ToolOverrideDiffItem {
                    full_name: full_name.to_string(),
                    display_name,
                    change_kind: ToolDiffKind::Added,
                    added_tags,
                    removed_tags: Vec::new(),
                    description_changed,
                    flags_changed,
                    human_summary,
                }
            }
            (Some(cur_ov), None) => {
                removed_tools += 1;
                let removed_tags = deduplicate_tags(&cur_ov.tags);
                let description_changed = has_non_empty_text(cur_ov.description.as_deref())
                    || has_non_empty_text(cur_ov.append_description.as_deref());
                let flags_changed = cur_ov.is_core.is_some()
                    || cur_ov.is_destructive.is_some()
                    || cur_ov.domain.is_some()
                    || cur_ov.replace_tags;
                total_removed_tags += removed_tags.len();
                let human_summary = format_removed_summary(&display_name, &removed_tags);
                ToolOverrideDiffItem {
                    full_name: full_name.to_string(),
                    display_name,
                    change_kind: ToolDiffKind::Removed,
                    added_tags: Vec::new(),
                    removed_tags,
                    description_changed,
                    flags_changed,
                    human_summary,
                }
            }
            (Some(cur_ov), Some(res_ov)) => {
                let cur_keys = normalized_tag_key_set(&cur_ov.tags);
                let res_keys = normalized_tag_key_set(&res_ov.tags);
                let added_tags = collect_missing_tags(&res_ov.tags, &cur_keys);
                let removed_tags = collect_missing_tags(&cur_ov.tags, &res_keys);

                let description_changed = cur_ov.description != res_ov.description
                    || cur_ov.append_description != res_ov.append_description;
                let flags_changed = cur_ov.is_core != res_ov.is_core
                    || cur_ov.is_destructive != res_ov.is_destructive
                    || cur_ov.domain != res_ov.domain
                    || cur_ov.replace_tags != res_ov.replace_tags;

                let is_updated = !added_tags.is_empty()
                    || !removed_tags.is_empty()
                    || description_changed
                    || flags_changed;

                if is_updated {
                    updated_tools += 1;
                    total_added_tags += added_tags.len();
                    total_removed_tags += removed_tags.len();
                    let human_summary = format_updated_summary(
                        &display_name,
                        &added_tags,
                        &removed_tags,
                        description_changed,
                        flags_changed,
                    );
                    ToolOverrideDiffItem {
                        full_name: full_name.to_string(),
                        display_name,
                        change_kind: ToolDiffKind::Updated,
                        added_tags,
                        removed_tags,
                        description_changed,
                        flags_changed,
                        human_summary,
                    }
                } else {
                    unchanged_tools += 1;
                    let human_summary = format!("No changes to {display_name}.");
                    ToolOverrideDiffItem {
                        full_name: full_name.to_string(),
                        display_name,
                        change_kind: ToolDiffKind::Unchanged,
                        added_tags,
                        removed_tags,
                        description_changed,
                        flags_changed,
                        human_summary,
                    }
                }
            }
            (None, None) => continue,
        };

        items.push(item);
    }

    OptimizationPackDiff {
        merge_mode: mode,
        added_tools,
        updated_tools,
        removed_tools,
        unchanged_tools,
        total_added_tags,
        total_removed_tags,
        items,
    }
}

fn validate_safe_archive_entry_name(raw_name: &str, enclosed_ok: bool) -> Result<()> {
    if raw_name.is_empty() {
        return Err(RouterError::OptimizationPack(
            "archive contains an empty entry name".to_string(),
        ));
    }
    if raw_name.starts_with('/') || raw_name.starts_with('\\') {
        return Err(RouterError::OptimizationPack(format!(
            "unsafe absolute path in archive entry `{raw_name}`"
        )));
    }
    if raw_name.contains('\0') {
        return Err(RouterError::OptimizationPack(format!(
            "unsafe null byte in archive entry `{raw_name}`"
        )));
    }
    for segment in raw_name.split(['/', '\\']) {
        if segment == ".." || segment.contains(':') {
            return Err(RouterError::OptimizationPack(format!(
                "unsafe path traversal in archive entry `{raw_name}`"
            )));
        }
    }
    if !enclosed_ok {
        return Err(RouterError::OptimizationPack(format!(
            "unsafe archive entry path `{raw_name}`"
        )));
    }
    Ok(())
}

fn parse_embedder_fingerprint(fp: &str) -> Option<(&str, usize)> {
    let trimmed = fp.trim();
    let (id, dim_str) = trimmed.split_once("::dim=")?;
    let id = id.trim();
    if id.is_empty() {
        return None;
    }
    let dim = dim_str.trim().parse::<usize>().ok()?;
    if dim == 0 {
        return None;
    }
    Some((id, dim))
}

fn normalized_tag_key_set(tags: &[String]) -> HashSet<String> {
    tags.iter()
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty())
        .collect()
}

fn deduplicate_tags(tags: &[String]) -> Vec<String> {
    let empty_set = HashSet::new();
    collect_missing_tags(tags, &empty_set)
}

fn collect_missing_tags(tags: &[String], existing_keys: &HashSet<String>) -> Vec<String> {
    let mut seen = existing_keys.clone();
    let mut out = Vec::new();
    for tag in tags {
        let trimmed = tag.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = trimmed.to_lowercase();
        if seen.insert(key) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn has_non_empty_text(text: Option<&str>) -> bool {
    text.is_some_and(|s| !s.trim().is_empty())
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
    let sanitized = sanitize_plain_text(raw);
    let words: Vec<String> = sanitized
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
        .collect();
    words.join(" ")
}

fn sanitize_plain_text(raw: &str) -> String {
    raw.replace(['{', '}', '[', ']'], "")
}

fn plural_s(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

fn format_added_summary(
    display_name: &str,
    added_tags: &[String],
    description_changed: bool,
    flags_changed: bool,
) -> String {
    let mut details = Vec::new();
    if !added_tags.is_empty() {
        details.push(format!(
            "{} keyword{}",
            added_tags.len(),
            plural_s(added_tags.len())
        ));
    }
    if description_changed {
        details.push("custom guidance".to_string());
    }
    if flags_changed {
        details.push("tool flags".to_string());
    }

    if details.is_empty() {
        format!("Added routing entry for {display_name}.")
    } else {
        format!(
            "Added routing rules for {display_name} with {}.",
            details.join(", ")
        )
    }
}

fn format_removed_summary(display_name: &str, removed_tags: &[String]) -> String {
    if removed_tags.is_empty() {
        format!("Removed custom routing rules for {display_name}.")
    } else {
        format!(
            "Removed custom routing rules for {display_name} ({} keyword{} removed).",
            removed_tags.len(),
            plural_s(removed_tags.len())
        )
    }
}

fn format_updated_summary(
    display_name: &str,
    added_tags: &[String],
    removed_tags: &[String],
    description_changed: bool,
    flags_changed: bool,
) -> String {
    let mut parts = Vec::new();
    if !added_tags.is_empty() {
        let preview: Vec<String> = added_tags
            .iter()
            .take(3)
            .map(|t| sanitize_plain_text(t))
            .filter(|t| !t.is_empty())
            .collect();
        if preview.is_empty() {
            parts.push(format!(
                "added {} keyword{}",
                added_tags.len(),
                plural_s(added_tags.len())
            ));
        } else {
            let suffix = if added_tags.len() > 3 {
                format!(", and {} more", added_tags.len() - 3)
            } else {
                String::new()
            };
            parts.push(format!(
                "added {} keyword{} ({}{})",
                added_tags.len(),
                plural_s(added_tags.len()),
                preview.join(", "),
                suffix
            ));
        }
    }
    if !removed_tags.is_empty() {
        parts.push(format!(
            "removed {} keyword{}",
            removed_tags.len(),
            plural_s(removed_tags.len())
        ));
    }
    if description_changed {
        parts.push("updated guidance".to_string());
    }
    if flags_changed {
        parts.push("updated tool flags".to_string());
    }

    if parts.is_empty() {
        format!("Updated {display_name}.")
    } else {
        format!("Updated {display_name}: {}.", parts.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embedder::{DEFAULT_EMBED_DIM, LocalHashEmbedder, default_embedder};
    use tempfile::TempDir;

    struct CustomEmbedder {
        id: &'static str,
        dim: usize,
    }

    impl Embedder for CustomEmbedder {
        fn id(&self) -> &str {
            self.id
        }

        fn dim(&self) -> usize {
            self.dim
        }

        fn embed_one(&self, _text: &str) -> Result<Vec<f32>> {
            Ok(vec![0.0; self.dim])
        }
    }

    fn sample_overrides() -> ToolOverrides {
        let mut overrides = ToolOverrides::default();
        overrides.tools.insert(
            "grid__write_sheet".to_string(),
            ToolOverride {
                description: Some("Write tabular rows into an Excel worksheet".to_string()),
                append_description: Some("Supports Vietnamese financial formulas.".to_string()),
                tags: vec!["bang tinh".to_string(), "excel".to_string()],
                replace_tags: false,
                is_core: Some(true),
                is_destructive: Some(false),
                domain: Some(AppDomain::Excel),
                exposure_tier: None,
                dormant: false,
            },
        );
        overrides.tools.insert(
            "pdf__extract_tables".to_string(),
            ToolOverride {
                description: None,
                append_description: Some("Extract invoice tables.".to_string()),
                tags: vec!["hoa don".to_string(), "invoice".to_string()],
                replace_tags: false,
                is_core: None,
                is_destructive: None,
                domain: Some(AppDomain::Pdf),
                exposure_tier: None,
                dormant: false,
            },
        );
        overrides
    }

    fn sample_routing_metadata() -> PortableRoutingMetadata {
        PortableRoutingMetadata {
            routing_hints: vec![PortableRoutingHint {
                intent_sample: "nhap bang tinh excel".to_string(),
                target_tool_full_name: "grid__write_sheet".to_string(),
                domain: Some(AppDomain::Excel),
                summary: "Routes Vietnamese spreadsheet entry intent to grid__write_sheet."
                    .to_string(),
                confidence: 0.96,
            }],
            covered_domains: vec!["excel".to_string(), "pdf".to_string()],
        }
    }

    #[test]
    fn roundtrip_bytes_and_atomic_path_with_deflate_compression() {
        let embedder = default_embedder();
        let pack = OptimizationPack::build(
            "Finance Pack",
            "Learned Vietnamese routing rules for Excel and PDF.",
            "ops-team",
            embedder.as_ref(),
            sample_overrides(),
            sample_routing_metadata(),
        )
        .unwrap();

        assert_eq!(pack.manifest.magic, OPTIMIZATION_PACK_MAGIC);
        assert_eq!(
            pack.manifest.format_version,
            OPTIMIZATION_PACK_FORMAT_VERSION
        );
        assert_eq!(pack.manifest.tool_override_count, 2);
        assert_eq!(pack.manifest.routing_hint_count, 1);
        assert_eq!(
            pack.manifest.embedder_fingerprint,
            format!("local-hash-vi-v1-{DEFAULT_EMBED_DIM}::dim={DEFAULT_EMBED_DIM}")
        );

        let zip_bytes = pack.write_to_bytes().unwrap();

        // Confirm every archive entry uses Deflate compression.
        let mut archive = ZipArchive::new(Cursor::new(&zip_bytes)).unwrap();
        assert_eq!(archive.len(), 3);
        for i in 0..archive.len() {
            let entry = archive.by_index(i).unwrap();
            assert_eq!(entry.compression(), CompressionMethod::Deflated);
        }

        let decoded = OptimizationPack::read_from_bytes(&zip_bytes).unwrap();
        assert_eq!(decoded, pack);

        // Atomic write_to_path and read_from_path roundtrip with no leftover temp files.
        let dir = TempDir::new().unwrap();
        let pack_path = dir.path().join("packs").join("finance.eaa-opt");
        let written = pack.write_to_path(&pack_path).unwrap();
        assert_eq!(written, zip_bytes.len() as u64);
        assert!(pack_path.exists());

        let from_disk = OptimizationPack::read_from_path(&pack_path).unwrap();
        assert_eq!(from_disk, pack);

        let leftovers: Vec<_> = fs::read_dir(pack_path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn rejects_one_byte_payload_tampering() {
        let embedder = LocalHashEmbedder::new();
        let pack = OptimizationPack::build(
            "Tamper Test",
            "Desc",
            "Author",
            &embedder,
            sample_overrides(),
            sample_routing_metadata(),
        )
        .unwrap();
        let zip_bytes = pack.write_to_bytes().unwrap();

        // Re-pack with 1 byte altered in tool_overrides.toml without updating manifest hashes.
        let mut src = ZipArchive::new(Cursor::new(&zip_bytes)).unwrap();
        let mut out_cursor = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut out_cursor);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            for i in 0..src.len() {
                let mut entry = src.by_index(i).unwrap();
                let name = entry.name().to_string();
                let mut data = Vec::new();
                entry.read_to_end(&mut data).unwrap();
                if name == OVERRIDES_ENTRY_NAME {
                    // Flip one byte inside the TOML text.
                    let idx = data.len() - 1;
                    data[idx] = if data[idx] == b' ' { b'\n' } else { b' ' };
                }
                writer.start_file(&name, opts).unwrap();
                writer.write_all(&data).unwrap();
            }
            writer.finish().unwrap();
        }

        let err = OptimizationPack::read_from_bytes(&out_cursor.into_inner()).unwrap_err();
        assert!(matches!(err, RouterError::OptimizationPack(_)));
        assert!(err.to_string().contains("SHA-256"));
    }

    #[test]
    fn rejects_missing_hash_in_manifest() {
        let embedder = LocalHashEmbedder::new();
        let mut pack = OptimizationPack::build(
            "Missing Hash",
            "Desc",
            "Author",
            &embedder,
            sample_overrides(),
            sample_routing_metadata(),
        )
        .unwrap();
        pack.manifest.payload_sha256.remove(ROUTING_HINTS_ENTRY_NAME);

        let bytes = pack.write_to_bytes().unwrap();
        let err = OptimizationPack::read_from_bytes(&bytes).unwrap_err();
        assert!(matches!(err, RouterError::OptimizationPack(_)));
        assert!(err.to_string().contains(ROUTING_HINTS_ENTRY_NAME));
    }

    #[test]
    fn rejects_unsupported_version_and_bad_magic() {
        let embedder = LocalHashEmbedder::new();
        let mut pack = OptimizationPack::build(
            "Bad Version",
            "Desc",
            "Author",
            &embedder,
            sample_overrides(),
            sample_routing_metadata(),
        )
        .unwrap();
        pack.manifest.format_version = 99;

        let bytes = pack.write_to_bytes().unwrap();
        let err = OptimizationPack::read_from_bytes(&bytes).unwrap_err();
        assert!(matches!(err, RouterError::OptimizationPack(_)));
        assert!(err.to_string().contains("version"));

        pack.manifest.format_version = OPTIMIZATION_PACK_FORMAT_VERSION;
        pack.manifest.magic = "wrong-magic".to_string();
        let bytes = pack.write_to_bytes().unwrap();
        let err = OptimizationPack::read_from_bytes(&bytes).unwrap_err();
        assert!(matches!(err, RouterError::OptimizationPack(_)));
        assert!(err.to_string().contains("magic"));
    }

    #[test]
    fn rejects_path_traversal_and_corrupt_zip() {
        for bad_name in ["../escape.txt", "/etc/passwd", "\\windows\\win.ini", "a/../b"] {
            let mut cursor = Cursor::new(Vec::new());
            {
                let mut writer = ZipWriter::new(&mut cursor);
                let opts = SimpleFileOptions::default();
                writer.start_file(bad_name, opts).unwrap();
                writer.write_all(b"evil").unwrap();
                writer.finish().unwrap();
            }
            let err = OptimizationPack::read_from_bytes(&cursor.into_inner()).unwrap_err();
            assert!(
                matches!(err, RouterError::OptimizationPack(_)),
                "expected OptimizationPack error for `{bad_name}`, got {err:?}"
            );
        }

        let err = OptimizationPack::read_from_bytes(b"not a zip archive").unwrap_err();
        assert!(matches!(err, RouterError::Zip(_)));
    }

    #[test]
    fn checks_embedder_fingerprint_compatibility() {
        let local = LocalHashEmbedder::new();
        let mut pack = OptimizationPack::build(
            "Compat Test",
            "Desc",
            "Author",
            &local,
            sample_overrides(),
            sample_routing_metadata(),
        )
        .unwrap();

        let (compat, warning) = pack.check_embedder_compatibility(&local);
        assert_eq!(compat, EmbedderCompatibility::ExactMatch);
        assert!(warning.is_none());

        let other = CustomEmbedder {
            id: "bge-small-en-v1.5",
            dim: 384,
        };
        let (compat, warning) = pack.check_embedder_compatibility(&other);
        assert_eq!(compat, EmbedderCompatibility::CompatibleReembedRequired);
        let warning_text = warning.unwrap();
        assert!(warning_text.contains("bge-small-en-v1.5"));
        assert!(warning_text.contains("local-hash-vi-v1-384"));

        pack.manifest.embedder_fingerprint = "   ".to_string();
        let (compat, warning) = pack.check_embedder_compatibility(&local);
        assert_eq!(compat, EmbedderCompatibility::Unknown);
        assert!(warning.is_some());

        pack.manifest.embedder_fingerprint = "malformed-no-dim".to_string();
        let (compat, warning) = pack.check_embedder_compatibility(&local);
        assert_eq!(compat, EmbedderCompatibility::Unknown);
        assert!(warning.is_some());
    }

    #[test]
    fn merge_modes_and_human_friendly_diff_summaries() {
        let mut current = ToolOverrides::default();
        current.tools.insert(
            "grid__write_sheet".to_string(),
            ToolOverride {
                description: Some("Write cells".to_string()),
                append_description: Some("Existing note.".to_string()),
                tags: vec!["excel".to_string(), "grid".to_string()],
                replace_tags: false,
                is_core: Some(true),
                is_destructive: Some(false),
                domain: Some(AppDomain::Excel),
                exposure_tier: None,
                dormant: false,
            },
        );
        current.tools.insert(
            "word__read_doc".to_string(),
            ToolOverride {
                description: Some("Read Word document".to_string()),
                append_description: None,
                tags: vec!["word".to_string(), "docx".to_string()],
                replace_tags: false,
                is_core: Some(true),
                is_destructive: Some(false),
                domain: Some(AppDomain::Word),
                exposure_tier: None,
                dormant: false,
            },
        );

        let mut incoming = ToolOverrides::default();
        incoming.tools.insert(
            "grid__write_sheet".to_string(),
            ToolOverride {
                description: None,
                append_description: Some("Supports Vietnamese formulas.".to_string()),
                tags: vec!["EXCEL".to_string(), "nhap lieu".to_string()],
                replace_tags: false,
                is_core: None,
                is_destructive: None,
                domain: None,
                exposure_tier: None,
                dormant: false,
            },
        );
        incoming.tools.insert(
            "pdf__extract_tables".to_string(),
            ToolOverride {
                description: Some("Extract tables from PDF".to_string()),
                append_description: None,
                tags: vec!["pdf".to_string(), "invoice".to_string()],
                replace_tags: false,
                is_core: Some(true),
                is_destructive: Some(false),
                domain: Some(AppDomain::Pdf),
                exposure_tier: None,
                dormant: false,
            },
        );

        // Merge mode preserves word__read_doc, adds pdf__extract_tables, updates grid__write_sheet.
        assert_eq!(MergeMode::parse("MERGE"), Some(MergeMode::Merge));
        assert_eq!(MergeMode::parse("replace"), Some(MergeMode::Replace));
        assert_eq!(MergeMode::parse("invalid"), None);
        assert_eq!(MergeMode::Merge.as_str(), "merge");
        assert_eq!(MergeMode::Replace.as_str(), "replace");

        let merged = merge_tool_overrides(&current, &incoming, MergeMode::Merge);
        assert_eq!(merged.len(), 3);
        let grid_merged = merged.tools.get("grid__write_sheet").unwrap();
        assert_eq!(
            grid_merged.tags,
            vec![
                "excel".to_string(),
                "grid".to_string(),
                "nhap lieu".to_string()
            ]
        );
        assert_eq!(
            grid_merged.append_description.as_deref(),
            Some("Existing note. Supports Vietnamese formulas.")
        );
        assert_eq!(grid_merged.description.as_deref(), Some("Write cells"));

        let merge_diff = compute_pack_diff(&current, &incoming, MergeMode::Merge);
        assert_eq!(merge_diff.merge_mode, MergeMode::Merge);
        assert_eq!(merge_diff.added_tools, 1);
        assert_eq!(merge_diff.updated_tools, 1);
        assert_eq!(merge_diff.removed_tools, 0);
        assert_eq!(merge_diff.unchanged_tools, 1);
        assert_eq!(merge_diff.total_added_tags, 3);
        assert_eq!(merge_diff.total_removed_tags, 0);

        let grid_item = merge_diff
            .items
            .iter()
            .find(|i| i.full_name == "grid__write_sheet")
            .unwrap();
        assert_eq!(grid_item.display_name, "Grid · Write Sheet");
        assert_eq!(grid_item.change_kind, ToolDiffKind::Updated);
        assert_eq!(grid_item.added_tags, vec!["nhap lieu".to_string()]);
        assert!(grid_item.description_changed);
        assert!(!grid_item.flags_changed);

        // Replace mode removes word__read_doc and drops unbundled grid tags.
        let replaced = merge_tool_overrides(&current, &incoming, MergeMode::Replace);
        assert_eq!(replaced, incoming);

        let replace_diff = compute_pack_diff(&current, &incoming, MergeMode::Replace);
        assert_eq!(replace_diff.added_tools, 1);
        assert_eq!(replace_diff.updated_tools, 1);
        assert_eq!(replace_diff.removed_tools, 1);
        assert_eq!(replace_diff.unchanged_tools, 0);

        for diff in [&merge_diff, &replace_diff] {
            for item in &diff.items {
                assert!(!item.human_summary.contains('{'));
                assert!(!item.human_summary.contains('}'));
                assert!(!item.human_summary.contains("[tools."));
            }
        }
    }

    #[test]
    fn delta_against_extracts_only_new_and_changed_fields() {
        let mut baseline = ToolOverrides::default();
        baseline.tools.insert(
            "grid__write_sheet".to_string(),
            ToolOverride {
                description: Some("Write cells".to_string()),
                append_description: None,
                tags: vec!["excel".to_string(), "grid".to_string()],
                replace_tags: false,
                is_core: Some(true),
                is_destructive: Some(false),
                domain: Some(AppDomain::Excel),
                exposure_tier: None,
                dormant: false,
            },
        );
        baseline.tools.insert(
            "word__read_doc".to_string(),
            ToolOverride {
                description: Some("Read Word document".to_string()),
                append_description: None,
                tags: vec!["word".to_string()],
                replace_tags: false,
                is_core: Some(true),
                is_destructive: Some(false),
                domain: Some(AppDomain::Word),
                exposure_tier: None,
                dormant: false,
            },
        );

        let mut current = baseline.clone();
        current.merge_improvement(
            "grid__write_sheet",
            &["EXCEL".to_string(), "nhap lieu".to_string()],
            Some("Supports Vietnamese formulas."),
        );
        current.tools.insert(
            "pdf__extract_tables".to_string(),
            ToolOverride {
                description: Some("Extract tables".to_string()),
                append_description: None,
                tags: vec!["invoice".to_string()],
                replace_tags: false,
                is_core: None,
                is_destructive: None,
                domain: Some(AppDomain::Pdf),
                exposure_tier: None,
                dormant: false,
            },
        );

        let delta = current.delta_against(&baseline);
        assert_eq!(delta.len(), 2);
        assert!(!delta.tools.contains_key("word__read_doc"));

        let grid_delta = delta.tools.get("grid__write_sheet").unwrap();
        assert_eq!(grid_delta.tags, vec!["nhap lieu".to_string()]);
        assert_eq!(
            grid_delta.append_description.as_deref(),
            Some("Supports Vietnamese formulas.")
        );
        assert!(grid_delta.description.is_none());
        assert!(grid_delta.is_core.is_none());
        assert!(grid_delta.domain.is_none());

        assert!(delta.tools.contains_key("pdf__extract_tables"));

        // Re-applying delta to baseline reproduces current.
        let roundtripped = merge_tool_overrides(&baseline, &delta, MergeMode::Merge);
        assert_eq!(roundtripped, current);

        // Identical overrides yield an empty delta.
        assert!(baseline.delta_against(&baseline).is_empty());
    }
}
