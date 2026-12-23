//! Tool registry, schema normalization, technical tag extraction, atomic
//! bincode index persistence (`tools_index.bin`), and MCP supervisor indexing.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent_mcp::{McpSupervisor, McpToolAnnotations, McpToolInfo};
use agent_types::ToolSpec;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::domain::{ActionGroup, AppDomain, ExecutionMode, domain_scope_for_server};
use crate::embedder::{Embedder, default_embedder, fold_vietnamese_ascii, tokenize_folded};
use crate::error::{Result, RouterError};
use crate::overrides::{
    ToolExposureTier, ToolOverride, ToolOverrides, default_exposure_tier_for_server,
};

/// Magic header bytes identifying a serialized `tools_index.bin` file.
pub const INDEX_MAGIC: &[u8; 8] = b"EAATIDX\0";

/// Legacy v1 binary format version supported for backward-compatible reads.
const INDEX_VERSION_V1: u32 = 1;

/// Legacy v2 binary format version supported for backward-compatible reads.
const INDEX_VERSION_V2: u32 = 2;

/// Current binary format version for `tools_index.bin`.
/// Bumped to `3` to persist `exposure_tier` (`ToolExposureTier`).
pub const INDEX_VERSION: u32 = 3;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Bincode-safe representation of [`McpToolAnnotations`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredToolAnnotations {
    pub read_only_hint: Option<bool>,
    pub destructive_hint: Option<bool>,
    pub idempotent_hint: Option<bool>,
    pub open_world_hint: Option<bool>,
}

impl From<&McpToolAnnotations> for StoredToolAnnotations {
    fn from(ann: &McpToolAnnotations) -> Self {
        Self {
            read_only_hint: ann.read_only_hint,
            destructive_hint: ann.destructive_hint,
            idempotent_hint: ann.idempotent_hint,
            open_world_hint: ann.open_world_hint,
        }
    }
}

impl From<&StoredToolAnnotations> for McpToolAnnotations {
    fn from(ann: &StoredToolAnnotations) -> Self {
        Self {
            read_only_hint: ann.read_only_hint,
            destructive_hint: ann.destructive_hint,
            idempotent_hint: ann.idempotent_hint,
            open_world_hint: ann.open_world_hint,
        }
    }
}

/// Hot metadata entry stored for each indexed MCP tool.
///
/// Cold JSON input schemas live in [`ToolSchemaPayload`] so turn-time retrieval
/// never parses full input schemas until a tool is selected for an LLM turn.
/// Bincode persistence encodes `batch_schema` as a JSON string in the wire format
/// so `bincode` never triggers `deserialize_any`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolIndexEntry {
    /// Namespaced identifier: `<server_id>__<raw_name>`.
    pub full_name: String,
    /// Configured MCP server identifier (e.g. `"grid"`, `"cad"`, `"word"`).
    pub server_id: String,
    /// Unprefixed MCP tool name advertised by the server.
    pub raw_name: String,
    /// Classified application domain, if known.
    pub domain: Option<AppDomain>,
    /// Cleaned human-readable tool description.
    pub description: String,
    /// Flattened text used for embedding and lexical search.
    pub search_text: String,
    /// Extracted technical tags, aliases, properties, enums, and extensions.
    pub tags: Vec<String>,
    /// L2-normalized embedding vector matching `ToolRegistry::embedder_dim`.
    pub embedding: Vec<f32>,
    /// Whether this is a core/commonly-used read or primary action tool in its domain.
    pub is_core: bool,
    /// Whether the tool is flagged destructive via annotations or naming conventions.
    pub is_destructive: bool,
    /// Owning application identifier (e.g. `"grid"`, `"word"`, `"craft-anything"`).
    #[serde(default)]
    pub app_name: Option<String>,
    /// Two-tier hierarchical domain scope (e.g. `"office.spreadsheet"`, `"cad.drawing"`).
    #[serde(default)]
    pub domain_scope: Option<String>,
    /// Inferred functional action group (`Inspect`, `WriteData`, `StyleLayout`, `ConvertExport`).
    #[serde(default)]
    pub action_group: ActionGroup,
    /// Execution backend mode (`CliDirect`, `CliBatch`, `McpStateful`, `Hybrid`).
    #[serde(default)]
    pub execution_mode: ExecutionMode,
    /// Optional JSON Schema describing batch-invocation payloads for CLI batch/hybrid tools.
    #[serde(default)]
    pub batch_schema: Option<Value>,
    /// Turn-1 exposure tier (`Default`, `Patch`, or `EscapeHatch`).
    #[serde(default)]
    pub exposure_tier: ToolExposureTier,
}

/// Cold schema payload stored separately from [`ToolIndexEntry`].
///
/// Stores `input_schema_json` as a raw JSON string rather than `serde_json::Value`
/// because `bincode` does not support `deserialize_any`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSchemaPayload {
    /// Normalized JSON Schema serialized as a JSON string.
    pub input_schema_json: String,
    /// Top-level `required` property names extracted from the schema.
    pub required_fields: Vec<String>,
    /// Optional MCP tool annotations.
    pub annotations: Option<StoredToolAnnotations>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ToolIndexEntryV1 {
    full_name: String,
    server_id: String,
    raw_name: String,
    domain: Option<AppDomain>,
    description: String,
    search_text: String,
    tags: Vec<String>,
    embedding: Vec<f32>,
    is_core: bool,
    is_destructive: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ToolIndexFileV1 {
    embedder_id: String,
    embedder_dim: usize,
    generated_at_epoch_secs: i64,
    entries: Vec<ToolIndexEntryV1>,
    payloads: Vec<ToolSchemaPayload>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ToolIndexEntryV2 {
    full_name: String,
    server_id: String,
    raw_name: String,
    domain: Option<AppDomain>,
    description: String,
    search_text: String,
    tags: Vec<String>,
    embedding: Vec<f32>,
    is_core: bool,
    is_destructive: bool,
    app_name: Option<String>,
    domain_scope: Option<String>,
    action_group: ActionGroup,
    execution_mode: ExecutionMode,
    batch_schema_json: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ToolIndexFileV2 {
    embedder_id: String,
    embedder_dim: usize,
    generated_at_epoch_secs: i64,
    entries: Vec<ToolIndexEntryV2>,
    payloads: Vec<ToolSchemaPayload>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ToolIndexEntryV3 {
    full_name: String,
    server_id: String,
    raw_name: String,
    domain: Option<AppDomain>,
    description: String,
    search_text: String,
    tags: Vec<String>,
    embedding: Vec<f32>,
    is_core: bool,
    is_destructive: bool,
    app_name: Option<String>,
    domain_scope: Option<String>,
    action_group: ActionGroup,
    execution_mode: ExecutionMode,
    batch_schema_json: Option<String>,
    #[serde(default)]
    exposure_tier: ToolExposureTier,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ToolIndexFileV3 {
    embedder_id: String,
    embedder_dim: usize,
    generated_at_epoch_secs: i64,
    entries: Vec<ToolIndexEntryV3>,
    payloads: Vec<ToolSchemaPayload>,
}

impl ToolIndexEntryV1 {
    fn into_v2(self) -> ToolIndexEntry {
        let domain_scope = self
            .domain
            .map(|d| d.domain_scope().to_string())
            .or_else(|| domain_scope_for_server(&self.server_id).map(str::to_string));
        let action_group = ActionGroup::infer(&self.raw_name, &self.description);
        let app_name = Some(self.server_id.clone());
        let exposure_tier = default_exposure_tier_for_server(&self.server_id);
        ToolIndexEntry {
            full_name: self.full_name,
            server_id: self.server_id,
            raw_name: self.raw_name,
            domain: self.domain,
            description: self.description,
            search_text: self.search_text,
            tags: self.tags,
            embedding: self.embedding,
            is_core: self.is_core,
            is_destructive: self.is_destructive,
            app_name,
            domain_scope,
            action_group,
            execution_mode: ExecutionMode::McpStateful,
            batch_schema: None,
            exposure_tier,
        }
    }
}

impl ToolIndexEntryV2 {
    fn into_entry(self) -> Result<ToolIndexEntry> {
        let batch_schema = self
            .batch_schema_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?;
        let exposure_tier = default_exposure_tier_for_server(&self.server_id);
        Ok(ToolIndexEntry {
            full_name: self.full_name,
            server_id: self.server_id,
            raw_name: self.raw_name,
            domain: self.domain,
            description: self.description,
            search_text: self.search_text,
            tags: self.tags,
            embedding: self.embedding,
            is_core: self.is_core,
            is_destructive: self.is_destructive,
            app_name: self.app_name,
            domain_scope: self.domain_scope,
            action_group: self.action_group,
            execution_mode: self.execution_mode,
            batch_schema,
            exposure_tier,
        })
    }
}

impl ToolIndexEntryV3 {
    fn from_entry(entry: &ToolIndexEntry) -> Result<Self> {
        let batch_schema_json = entry
            .batch_schema
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        Ok(Self {
            full_name: entry.full_name.clone(),
            server_id: entry.server_id.clone(),
            raw_name: entry.raw_name.clone(),
            domain: entry.domain,
            description: entry.description.clone(),
            search_text: entry.search_text.clone(),
            tags: entry.tags.clone(),
            embedding: entry.embedding.clone(),
            is_core: entry.is_core,
            is_destructive: entry.is_destructive,
            app_name: entry.app_name.clone(),
            domain_scope: entry.domain_scope.clone(),
            action_group: entry.action_group,
            execution_mode: entry.execution_mode,
            batch_schema_json,
            exposure_tier: entry.exposure_tier,
        })
    }

    fn into_entry(self) -> Result<ToolIndexEntry> {
        let batch_schema = self
            .batch_schema_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?;
        Ok(ToolIndexEntry {
            full_name: self.full_name,
            server_id: self.server_id,
            raw_name: self.raw_name,
            domain: self.domain,
            description: self.description,
            search_text: self.search_text,
            tags: self.tags,
            embedding: self.embedding,
            is_core: self.is_core,
            is_destructive: self.is_destructive,
            app_name: self.app_name,
            domain_scope: self.domain_scope,
            action_group: self.action_group,
            execution_mode: self.execution_mode,
            batch_schema,
            exposure_tier: self.exposure_tier,
        })
    }
}

#[derive(Debug, Clone)]
struct CachedToolSpecs {
    raw: ToolSpec,
    minified: Option<ToolSpec>,
    aggressive: Option<ToolSpec>,
}

/// In-memory and disk-backed index of all MCP tools across configured servers.
#[derive(Debug, Clone)]
pub struct ToolRegistry {
    /// Identifier of the embedder that produced `entries[i].embedding`.
    pub embedder_id: String,
    /// Dimensionality of every embedding vector in `entries`.
    pub embedder_dim: usize,
    /// Unix timestamp (seconds) when this index was built.
    pub generated_at_epoch_secs: i64,
    /// Hot index entries (1-to-1 aligned with `payloads`).
    pub entries: Vec<ToolIndexEntry>,
    /// Cold schema payloads (1-to-1 aligned with `entries`).
    pub payloads: Vec<ToolSchemaPayload>,
    by_full_name: HashMap<String, usize>,
    spec_cache: Arc<RwLock<HashMap<usize, CachedToolSpecs>>>,
}

impl ToolRegistry {
    /// Builds a [`ToolRegistry`] from `(server_id, McpToolInfo)` pairs using the
    /// provided [`Embedder`].
    pub fn build_from_tools(
        tools: Vec<(String, McpToolInfo)>,
        embedder: &dyn Embedder,
    ) -> Result<Self> {
        Self::build_from_tools_with_overrides(tools, embedder, None)
    }

    /// Builds a [`ToolRegistry`] from `(server_id, McpToolInfo)` pairs while
    /// applying optional [`ToolOverrides`] before search text assembly and embedding.
    pub fn build_from_tools_with_overrides(
        tools: Vec<(String, McpToolInfo)>,
        embedder: &dyn Embedder,
        overrides: Option<&ToolOverrides>,
    ) -> Result<Self> {
        let mut entries = Vec::with_capacity(tools.len());
        let mut payloads = Vec::with_capacity(tools.len());
        let mut by_full_name = HashMap::with_capacity(tools.len());
        let mut search_texts = Vec::with_capacity(tools.len());

        for (server_id, info) in tools {
            let full_name = make_namespaced(&server_id, &info.name);
            if by_full_name.contains_key(&full_name) {
                continue;
            }

            let ov = overrides.and_then(|o| o.get_active(&full_name, &info.name));
            let domain = ov
                .and_then(|o| o.domain)
                .or_else(|| AppDomain::from_server_id(&server_id));
            let domain_scope = domain
                .map(|d| d.domain_scope().to_string())
                .or_else(|| domain_scope_for_server(&server_id).map(str::to_string));
            let normalized_schema = normalize_input_schema(&info.input_schema);
            let input_schema_json = serde_json::to_string(&normalized_schema)?;
            let required_fields = extract_required_fields(&normalized_schema);
            let mut description = clean_description(&info.description, &info.name, &server_id);
            if let Some(ov) = ov {
                apply_description_override(&mut description, ov);
            }
            let action_group = ActionGroup::infer(&info.name, &description);
            let app_name = Some(server_id.clone());
            let tags = apply_tag_overrides(
                &server_id,
                &info.name,
                domain,
                &description,
                &normalized_schema,
                ov,
            );
            let is_destructive = ov
                .and_then(|o| o.is_destructive)
                .unwrap_or_else(|| detect_destructive(&info));
            let is_core = ov
                .and_then(|o| o.is_core)
                .unwrap_or_else(|| detect_core(&info.name, &info, is_destructive));
            let exposure_tier = ov
                .and_then(|o| o.exposure_tier)
                .unwrap_or_else(|| default_exposure_tier_for_server(&server_id));
            let search_text = build_search_text(
                &full_name,
                &server_id,
                &info.name,
                domain,
                &description,
                &tags,
                &normalized_schema,
            );

            let idx = entries.len();
            by_full_name.insert(full_name.clone(), idx);
            search_texts.push(search_text.clone());

            entries.push(ToolIndexEntry {
                full_name,
                server_id,
                raw_name: info.name,
                domain,
                description,
                search_text,
                tags,
                embedding: Vec::new(),
                is_core,
                is_destructive,
                app_name,
                domain_scope,
                action_group,
                execution_mode: ExecutionMode::McpStateful,
                batch_schema: None,
                exposure_tier,
            });
            payloads.push(ToolSchemaPayload {
                input_schema_json,
                required_fields,
                annotations: info.annotations.as_ref().map(StoredToolAnnotations::from),
            });
        }

        let refs: Vec<&str> = search_texts.iter().map(String::as_str).collect();
        let embeddings = embedder.embed_batch(&refs)?;
        if embeddings.len() != entries.len() {
            return Err(RouterError::Embedder(format!(
                "embedder returned {} vectors for {} tools",
                embeddings.len(),
                entries.len()
            )));
        }

        for (entry, emb) in entries.iter_mut().zip(embeddings) {
            entry.embedding = emb;
        }

        let generated_at_epoch_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        Ok(Self {
            embedder_id: embedder.id().to_string(),
            embedder_dim: embedder.dim(),
            generated_at_epoch_secs,
            entries,
            payloads,
            by_full_name,
            spec_cache: Arc::new(RwLock::new(HashMap::new())),
        })
    }

    /// Number of indexed tools.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no tools are indexed.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the index of `full_name` in `entries` and `payloads`, if present.
    pub fn index_of(&self, full_name: &str) -> Option<usize> {
        self.by_full_name.get(full_name).copied()
    }

    /// Looks up a hot [`ToolIndexEntry`] by `full_name`.
    pub fn get_entry(&self, full_name: &str) -> Option<&ToolIndexEntry> {
        self.index_of(full_name).and_then(|i| self.entries.get(i))
    }

    /// Lazily parses the cold JSON schema payload at `idx` and produces a [`ToolSpec`],
    /// caching the parsed spec in memory so subsequent turns avoid `serde_json::from_str`.
    pub fn to_tool_spec(&self, idx: usize) -> Result<ToolSpec> {
        let entry = self
            .entries
            .get(idx)
            .ok_or_else(|| RouterError::UnknownTool(format!("index {idx}")))?;
        if let Ok(guard) = self.spec_cache.read()
            && let Some(cached) = guard.get(&idx)
            && cached.raw.name == entry.full_name
            && cached.raw.description == entry.description
        {
            return Ok(cached.raw.clone());
        }
        let payload = self
            .payloads
            .get(idx)
            .ok_or_else(|| RouterError::UnknownTool(entry.full_name.clone()))?;
        let input_schema: Value = serde_json::from_str(&payload.input_schema_json)?;
        let spec = ToolSpec {
            name: entry.full_name.clone(),
            description: entry.description.clone(),
            input_schema,
        };
        if let Ok(mut guard) = self.spec_cache.write() {
            guard.insert(
                idx,
                CachedToolSpecs {
                    raw: spec.clone(),
                    minified: None,
                    aggressive: None,
                },
            );
        }
        Ok(spec)
    }

    /// Lazily parses, minifies, and caches the [`ToolSpec`] at `idx`.
    pub fn to_minified_tool_spec(&self, idx: usize) -> Result<ToolSpec> {
        let entry = self
            .entries
            .get(idx)
            .ok_or_else(|| RouterError::UnknownTool(format!("index {idx}")))?;
        if let Ok(guard) = self.spec_cache.read()
            && let Some(cached) = guard.get(&idx)
            && cached.raw.name == entry.full_name
            && cached.raw.description == entry.description
            && let Some(minified) = &cached.minified
        {
            return Ok(minified.clone());
        }
        let raw = self.to_tool_spec(idx)?;
        let minified = crate::minify::minify_tool_spec(&raw);
        if let Ok(mut guard) = self.spec_cache.write() {
            let slot = guard.entry(idx).or_insert_with(|| CachedToolSpecs {
                raw,
                minified: None,
                aggressive: None,
            });
            slot.minified = Some(minified.clone());
        }
        Ok(minified)
    }

    /// Lazily parses, aggressively compresses, and caches the [`ToolSpec`] at `idx`.
    pub fn to_aggressive_tool_spec(&self, idx: usize) -> Result<ToolSpec> {
        let entry = self
            .entries
            .get(idx)
            .ok_or_else(|| RouterError::UnknownTool(format!("index {idx}")))?;
        if let Ok(guard) = self.spec_cache.read()
            && let Some(cached) = guard.get(&idx)
            && cached.raw.name == entry.full_name
            && cached.raw.description == entry.description
            && let Some(aggressive) = &cached.aggressive
        {
            return Ok(aggressive.clone());
        }
        let raw = self.to_tool_spec(idx)?;
        let aggressive = crate::minify::compress_tool_spec_aggressive(&raw);
        if let Ok(mut guard) = self.spec_cache.write() {
            let slot = guard.entry(idx).or_insert_with(|| CachedToolSpecs {
                raw,
                minified: None,
                aggressive: None,
            });
            slot.aggressive = Some(aggressive.clone());
        }
        Ok(aggressive)
    }

    /// Lazily converts a named tool into a [`ToolSpec`].
    pub fn to_tool_spec_by_name(&self, full_name: &str) -> Result<ToolSpec> {
        let idx = self
            .index_of(full_name)
            .ok_or_else(|| RouterError::UnknownTool(full_name.to_string()))?;
        self.to_tool_spec(idx)
    }

    /// Returns a cloned [`ToolRegistry`] containing only tools whose `server_id`
    /// (case-insensitive) is present in `allowed_servers`. Preserves embeddings without re-embedding.
    pub fn retain_servers(&self, allowed_servers: &std::collections::HashSet<String>) -> Self {
        let mut entries = Vec::with_capacity(self.entries.len());
        let mut payloads = Vec::with_capacity(self.payloads.len());
        let mut by_full_name = HashMap::with_capacity(self.entries.len());

        for (entry, payload) in self.entries.iter().zip(self.payloads.iter()) {
            if allowed_servers.contains(&entry.server_id.to_ascii_lowercase()) {
                let idx = entries.len();
                by_full_name.insert(entry.full_name.clone(), idx);
                entries.push(entry.clone());
                payloads.push(payload.clone());
            }
        }

        Self {
            embedder_id: self.embedder_id.clone(),
            embedder_dim: self.embedder_dim,
            generated_at_epoch_secs: self.generated_at_epoch_secs,
            entries,
            payloads,
            by_full_name,
            spec_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Returns a cloned [`ToolRegistry`] containing only tools whose `server_id`
    /// or `app_name` (case-insensitive) is present in `active_apps`.
    pub fn retain_active_apps(&self, active_apps: &std::collections::HashSet<String>) -> Self {
        let mut entries = Vec::with_capacity(self.entries.len());
        let mut payloads = Vec::with_capacity(self.payloads.len());
        let mut by_full_name = HashMap::with_capacity(self.entries.len());

        for (entry, payload) in self.entries.iter().zip(self.payloads.iter()) {
            let server_ok = active_apps.contains(&entry.server_id.to_ascii_lowercase());
            let app_ok = entry
                .app_name
                .as_deref()
                .is_some_and(|a| active_apps.contains(&a.to_ascii_lowercase()));
            if server_ok || app_ok {
                let idx = entries.len();
                by_full_name.insert(entry.full_name.clone(), idx);
                entries.push(entry.clone());
                payloads.push(payload.clone());
            }
        }

        Self {
            embedder_id: self.embedder_id.clone(),
            embedder_dim: self.embedder_dim,
            generated_at_epoch_secs: self.generated_at_epoch_secs,
            entries,
            payloads,
            by_full_name,
            spec_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Returns indexed tool entries filtered by 2-tier `domain_scope` (e.g. `"office.spreadsheet"`),
    /// optional [`ActionGroup`], and optional `active_apps` allowlist.
    pub fn entries_by_domain_scope(
        &self,
        domain_scope: &str,
        action_group: Option<ActionGroup>,
        active_apps: Option<&[String]>,
    ) -> Vec<&ToolIndexEntry> {
        let scope_norm = domain_scope.trim().to_ascii_lowercase();
        let active_set: Option<std::collections::HashSet<String>> = active_apps.map(|apps| {
            apps.iter()
                .map(|a| a.trim().to_ascii_lowercase())
                .filter(|a| !a.is_empty())
                .collect()
        });
        if let Some(ref set) = active_set
            && set.is_empty()
        {
            return Vec::new();
        }

        self.entries
            .iter()
            .filter(|entry| {
                let scope_matches = entry
                    .domain_scope
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(&scope_norm));
                if !scope_matches {
                    return false;
                }
                if let Some(ag) = action_group
                    && entry.action_group != ag
                {
                    return false;
                }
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
                true
            })
            .collect()
    }

    /// Appends any tools from `other` whose `full_name` is not already present in `self`
    /// (requires matching `embedder_id` and `embedder_dim`). Returns count of appended tools.
    pub fn merge_missing_from(&mut self, other: Self) -> usize {
        if self.embedder_id != other.embedder_id || self.embedder_dim != other.embedder_dim {
            return 0;
        }
        let mut added = 0usize;
        for (entry, payload) in other.entries.into_iter().zip(other.payloads) {
            if self.by_full_name.contains_key(&entry.full_name) {
                continue;
            }
            let idx = self.entries.len();
            self.by_full_name.insert(entry.full_name.clone(), idx);
            self.entries.push(entry);
            self.payloads.push(payload);
            added += 1;
        }
        added
    }

    /// Parses and returns the cold JSON schema for `full_name`.
    pub fn parse_input_schema(&self, full_name: &str) -> Result<Value> {
        let idx = self
            .index_of(full_name)
            .ok_or_else(|| RouterError::UnknownTool(full_name.to_string()))?;
        let payload = self
            .payloads
            .get(idx)
            .ok_or_else(|| RouterError::UnknownTool(full_name.to_string()))?;
        Ok(serde_json::from_str(&payload.input_schema_json)?)
    }

    /// Persists the registry atomically to `path` using magic header `b"EAATIDX\0"`,
    /// format version, and bincode serialization (write-temp + sync + rename).
    pub fn save_bincode(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let wire_entries: Vec<ToolIndexEntryV3> = self
            .entries
            .iter()
            .map(ToolIndexEntryV3::from_entry)
            .collect::<Result<Vec<_>>>()?;

        let file_data = ToolIndexFileV3 {
            embedder_id: self.embedder_id.clone(),
            embedder_dim: self.embedder_dim,
            generated_at_epoch_secs: self.generated_at_epoch_secs,
            entries: wire_entries,
            payloads: self.payloads.clone(),
        };
        let encoded = bincode::serialize(&file_data)?;

        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("tools_index.bin");
        let tmp_name = format!(".{file_name}.tmp.{}.{seq}", std::process::id());
        let tmp_path = path.with_file_name(tmp_name);

        let write_result = (|| -> Result<()> {
            let mut file = fs::File::create(&tmp_path)?;
            file.write_all(INDEX_MAGIC)?;
            file.write_all(&INDEX_VERSION.to_le_bytes())?;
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

        Ok(())
    }

    /// Loads a [`ToolRegistry`] from a `tools_index.bin` file written by [`Self::save_bincode`].
    pub fn load_bincode(path: &Path) -> Result<Self> {
        let bytes = fs::read(path)?;
        if bytes.len() < 12 {
            return Err(RouterError::InvalidIndexFormat(
                "file is shorter than 12-byte header".to_string(),
            ));
        }
        if &bytes[..8] != INDEX_MAGIC {
            return Err(RouterError::InvalidIndexFormat(
                "invalid magic bytes (expected EAATIDX)".to_string(),
            ));
        }
        let version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let (embedder_id, embedder_dim, generated_at_epoch_secs, entries, payloads) = match version
        {
            INDEX_VERSION => {
                let file_data: ToolIndexFileV3 = bincode::deserialize(&bytes[12..])?;
                let entries = file_data
                    .entries
                    .into_iter()
                    .map(ToolIndexEntryV3::into_entry)
                    .collect::<Result<Vec<_>>>()?;
                (
                    file_data.embedder_id,
                    file_data.embedder_dim,
                    file_data.generated_at_epoch_secs,
                    entries,
                    file_data.payloads,
                )
            }
            INDEX_VERSION_V2 => {
                let file_data: ToolIndexFileV2 = bincode::deserialize(&bytes[12..])?;
                let entries = file_data
                    .entries
                    .into_iter()
                    .map(ToolIndexEntryV2::into_entry)
                    .collect::<Result<Vec<_>>>()?;
                (
                    file_data.embedder_id,
                    file_data.embedder_dim,
                    file_data.generated_at_epoch_secs,
                    entries,
                    file_data.payloads,
                )
            }
            INDEX_VERSION_V1 => {
                let file_data: ToolIndexFileV1 = bincode::deserialize(&bytes[12..])?;
                let entries = file_data
                    .entries
                    .into_iter()
                    .map(ToolIndexEntryV1::into_v2)
                    .collect();
                (
                    file_data.embedder_id,
                    file_data.embedder_dim,
                    file_data.generated_at_epoch_secs,
                    entries,
                    file_data.payloads,
                )
            }
            other => {
                return Err(RouterError::InvalidIndexFormat(format!(
                    "unsupported index version {other} (expected {INDEX_VERSION}, {INDEX_VERSION_V2}, or {INDEX_VERSION_V1})"
                )));
            }
        };

        if entries.len() != payloads.len() {
            return Err(RouterError::InvalidIndexFormat(format!(
                "entry count ({}) does not match payload count ({})",
                entries.len(),
                payloads.len()
            )));
        }

        let mut by_full_name = HashMap::with_capacity(entries.len());
        for (idx, entry) in entries.iter().enumerate() {
            by_full_name.insert(entry.full_name.clone(), idx);
        }

        Ok(Self {
            embedder_id,
            embedder_dim,
            generated_at_epoch_secs,
            entries,
            payloads,
            by_full_name,
            spec_cache: Arc::new(RwLock::new(HashMap::new())),
        })
    }
}

/// Summary returned by [`ToolIndexer::sync_from_supervisor`] and [`ToolIndexer::sync_tools`].
#[derive(Debug, Clone)]
pub struct SyncResult {
    /// Newly constructed tool registry.
    pub registry: ToolRegistry,
    /// Number of tools indexed per responsive server.
    pub server_counts: BTreeMap<String, usize>,
    /// Servers that failed or timed out during discovery `(server_id, error)`.
    pub failed_servers: Vec<(String, String)>,
    /// Number of indexed tools that matched a configured [`ToolOverride`].
    pub overrides_applied: usize,
}

/// Discovers tools from MCP servers or static catalogs, embeds them, and persists `tools_index.bin`.
pub struct ToolIndexer {
    embedder: Arc<dyn Embedder>,
    per_server_timeout: Duration,
    overrides: Option<ToolOverrides>,
}

impl Default for ToolIndexer {
    fn default() -> Self {
        Self::new(default_embedder(), Duration::from_secs(15))
    }
}

impl ToolIndexer {
    /// Creates a new [`ToolIndexer`] using `embedder` and `per_server_timeout`.
    pub fn new(embedder: Arc<dyn Embedder>, per_server_timeout: Duration) -> Self {
        Self {
            embedder,
            per_server_timeout,
            overrides: None,
        }
    }

    /// Attaches [`ToolOverrides`] to apply during indexing and sync.
    pub fn with_overrides(mut self, overrides: ToolOverrides) -> Self {
        self.overrides = Some(overrides);
        self
    }

    /// Indexes an explicit list of `(server_id, McpToolInfo)` pairs in memory.
    pub fn index_from_catalog(&self, catalog: Vec<(String, McpToolInfo)>) -> Result<ToolRegistry> {
        ToolRegistry::build_from_tools_with_overrides(
            catalog,
            self.embedder.as_ref(),
            self.overrides.as_ref(),
        )
    }

    /// Queries each specified MCP server temporarily via `McpSupervisor::list_tools_ephemeral`,
    /// spawning inactive servers only long enough to call `tools/list` and shutting them back
    /// down immediately afterward so idle processes are not left running.
    pub async fn sync_from_supervisor(
        &self,
        supervisor: &McpSupervisor,
        servers: &[String],
    ) -> Result<SyncResult> {
        let mut catalog = Vec::new();
        let mut server_counts = BTreeMap::new();
        let mut failed_servers = Vec::new();

        for server in servers {
            match supervisor
                .list_tools_ephemeral(server, self.per_server_timeout)
                .await
            {
                Ok(tools) => {
                    server_counts.insert(server.clone(), tools.len());
                    for tool in tools {
                        catalog.push((server.clone(), tool));
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        server = %server,
                        error = %err,
                        "sync_tools: failed to discover tools from MCP server"
                    );
                    failed_servers.push((server.clone(), err.to_string()));
                }
            }
        }

        let registry = self.index_from_catalog(catalog)?;
        let overrides_applied = self
            .overrides
            .as_ref()
            .map_or(0, |ov| ov.count_matching(&registry));
        Ok(SyncResult {
            registry,
            server_counts,
            failed_servers,
            overrides_applied,
        })
    }

    /// Runs [`Self::sync_from_supervisor`] and atomically writes the resulting
    /// [`ToolRegistry`] to `index_path` (`tools_index.bin`).
    pub async fn sync_tools(
        &self,
        supervisor: &McpSupervisor,
        servers: &[String],
        index_path: &Path,
    ) -> Result<SyncResult> {
        let result = self.sync_from_supervisor(supervisor, servers).await?;
        result.registry.save_bincode(index_path)?;
        Ok(result)
    }

    /// Discovers tools from all servers returned by `supervisor.configured_servers()`
    /// and atomically persists `index_path`.
    pub async fn sync_all_configured(
        &self,
        supervisor: &McpSupervisor,
        index_path: &Path,
    ) -> Result<SyncResult> {
        let servers = supervisor.configured_servers();
        self.sync_tools(supervisor, &servers, index_path).await
    }
}

/// Joins a server ID and raw MCP tool name into `<server_id>__<raw_name>`.
pub fn make_namespaced(server_id: &str, raw_name: &str) -> String {
    format!("{server_id}__{raw_name}")
}

/// Splits `<server_id>__<raw_name>` back into `(server_id, raw_name)`.
pub fn split_namespaced(full_name: &str) -> Option<(&str, &str)> {
    full_name.split_once("__")
}

/// Normalizes an MCP `inputSchema` JSON value:
/// - Ensures top-level `"type": "object"` and `"properties": {}` when missing.
/// - Cleans whitespace in `description` fields.
/// - Preserves `enum`, `items`, `required`, `additionalProperties`, `default`, and constraints.
pub fn normalize_input_schema(schema: &Value) -> Value {
    let mut obj = match schema.as_object() {
        Some(map) => map.clone(),
        None => Map::new(),
    };

    if !obj.contains_key("type") {
        obj.insert("type".to_string(), json!("object"));
    }

    if let Some(desc) = obj.get("description").and_then(Value::as_str) {
        let trimmed = desc.trim();
        if trimmed.is_empty() {
            obj.remove("description");
        } else {
            obj.insert("description".to_string(), Value::String(trimmed.to_string()));
        }
    }

    let props = match obj.get("properties").and_then(Value::as_object) {
        Some(existing) => {
            let mut cleaned = Map::new();
            for (prop_name, prop_schema) in existing {
                cleaned.insert(prop_name.clone(), normalize_property_schema(prop_schema));
            }
            cleaned
        }
        None => Map::new(),
    };
    obj.insert("properties".to_string(), Value::Object(props));

    Value::Object(obj)
}

fn normalize_property_schema(prop: &Value) -> Value {
    let Some(map) = prop.as_object() else {
        return json!({ "type": "string" });
    };
    let mut out = map.clone();
    if let Some(desc) = out.get("description").and_then(Value::as_str) {
        let trimmed = desc.trim();
        if trimmed.is_empty() {
            out.remove("description");
        } else {
            out.insert("description".to_string(), Value::String(trimmed.to_string()));
        }
    }
    if let Some(items) = out.get("items") {
        let normalized_items = normalize_property_schema(items);
        out.insert("items".to_string(), normalized_items);
    }
    if let Some(nested_props) = out.get("properties").and_then(Value::as_object) {
        let mut cleaned_nested = Map::new();
        for (k, v) in nested_props {
            cleaned_nested.insert(k.clone(), normalize_property_schema(v));
        }
        out.insert("properties".to_string(), Value::Object(cleaned_nested));
    }
    Value::Object(out)
}

/// Extracts top-level `required` field names from a JSON Schema.
pub fn extract_required_fields(schema: &Value) -> Vec<String> {
    schema
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Extracts rich, deduplicated technical tags from server/domain aliases, raw name tokens,
/// schema property names, enum values, and file extensions.
pub fn extract_tags(
    server_id: &str,
    raw_name: &str,
    domain: Option<AppDomain>,
    description: &str,
    normalized_schema: &Value,
) -> Vec<String> {
    let mut tags = BTreeSet::new();
    let server_lower = server_id.trim().to_ascii_lowercase();
    if !server_lower.is_empty() {
        tags.insert(server_lower);
    }

    if let Some(dom) = domain {
        tags.insert(dom.canonical_name().to_string());
        tags.insert(dom.canonical_server_id().to_string());
        for &alias in dom.server_aliases() {
            tags.insert(alias.to_string());
        }
    }

    for tok in tokenize_folded(raw_name) {
        tags.insert(tok);
    }

    if let Some(props) = normalized_schema.get("properties").and_then(Value::as_object) {
        for (prop_name, prop_schema) in props {
            tags.insert(prop_name.to_ascii_lowercase());
            for tok in tokenize_folded(prop_name) {
                tags.insert(tok);
            }
            if let Some(enum_vals) = prop_schema.get("enum").and_then(Value::as_array) {
                for val in enum_vals {
                    if let Some(s) = val.as_str() {
                        let norm = fold_vietnamese_ascii(s).to_ascii_lowercase();
                        if !norm.is_empty() {
                            tags.insert(norm);
                        }
                    }
                }
            }
            if let Some(prop_desc) = prop_schema.get("description").and_then(Value::as_str) {
                extract_extensions_into(prop_desc, &mut tags);
            }
        }
    }

    extract_extensions_into(description, &mut tags);
    tags.into_iter().collect()
}

fn extract_extensions_into(text: &str, out: &mut BTreeSet<String>) {
    let lower = text.to_ascii_lowercase();
    for raw_tok in lower.split(|c: char| !c.is_ascii_alphanumeric() && c != '.') {
        let cleaned = raw_tok.trim_end_matches('.');
        if let Some((_, ext)) = cleaned.rsplit_once('.')
            && AppDomain::from_extension(ext).is_some()
        {
            out.insert(format!(".{ext}"));
            out.insert(ext.to_string());
        }
    }
}

fn clean_description(desc: &str, raw_name: &str, server_id: &str) -> String {
    let trimmed = desc.trim();
    if trimmed.is_empty() {
        format!("Execute `{raw_name}` on `{server_id}` MCP server.")
    } else {
        trimmed.to_string()
    }
}

fn detect_destructive(info: &McpToolInfo) -> bool {
    if let Some(ann) = &info.annotations
        && let Some(destructive) = ann.destructive_hint
    {
        return destructive;
    }
    let lower = info.name.to_ascii_lowercase();
    lower.starts_with("delete_")
        || lower.starts_with("remove_")
        || lower.starts_with("purge_")
        || lower.starts_with("drop_")
        || lower.contains("redact")
        || lower.contains("overwrite")
        || lower == "send_email"
        || lower == "send_mail"
}

fn detect_core(raw_name: &str, info: &McpToolInfo, is_destructive: bool) -> bool {
    if is_destructive {
        return false;
    }
    if info
        .annotations
        .as_ref()
        .is_some_and(|a| a.read_only_hint == Some(true))
    {
        return true;
    }
    let lower = raw_name.to_ascii_lowercase();
    lower.starts_with("read_")
        || lower.starts_with("list_")
        || lower.starts_with("get_")
        || lower.starts_with("create_")
        || lower.starts_with("write_")
        || lower.starts_with("insert_")
        || lower.starts_with("add_")
        || lower.starts_with("export_")
        || lower.starts_with("extract_")
        || lower.starts_with("draw_")
}

fn apply_description_override(description: &mut String, ov: &ToolOverride) {
    if let Some(ref replacement) = ov.description {
        let trimmed = replacement.trim();
        if !trimmed.is_empty() {
            *description = trimmed.to_string();
        }
    }
    if let Some(ref append) = ov.append_description {
        let trimmed = append.trim();
        if !trimmed.is_empty() {
            if description.is_empty() {
                *description = trimmed.to_string();
            } else {
                description.push(' ');
                description.push_str(trimmed);
            }
        }
    }
}

fn apply_tag_overrides(
    server_id: &str,
    raw_name: &str,
    domain: Option<AppDomain>,
    description: &str,
    normalized_schema: &Value,
    ov: Option<&ToolOverride>,
) -> Vec<String> {
    let mut tags: BTreeSet<String> = if ov.is_some_and(|o| o.replace_tags) {
        BTreeSet::new()
    } else {
        extract_tags(server_id, raw_name, domain, description, normalized_schema)
            .into_iter()
            .collect()
    };

    if let Some(ov) = ov {
        for tag in &ov.tags {
            let cleaned = tag.trim().to_lowercase();
            if !cleaned.is_empty() {
                tags.insert(cleaned);
            }
        }
    }

    tags.into_iter().collect()
}

fn build_search_text(
    full_name: &str,
    server_id: &str,
    raw_name: &str,
    domain: Option<AppDomain>,
    description: &str,
    tags: &[String],
    normalized_schema: &Value,
) -> String {
    let mut parts = vec![
        full_name.to_string(),
        server_id.to_string(),
        raw_name.replace('_', " "),
        description.to_string(),
    ];
    if let Some(dom) = domain {
        parts.push(dom.canonical_name().to_string());
        parts.push(dom.domain_synonyms().join(" "));
    }
    if !tags.is_empty() {
        parts.push(tags.join(" "));
    }
    if let Some(props) = normalized_schema.get("properties").and_then(Value::as_object) {
        for (prop_name, prop_val) in props {
            parts.push(prop_name.replace('_', " "));
            if let Some(p_desc) = prop_val.get("description").and_then(Value::as_str) {
                parts.push(p_desc.to_string());
            }
        }
    }
    parts.join(" | ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_fixtures::build_mock_catalog;
    use tempfile::TempDir;

    #[test]
    fn bincode_roundtrip_and_lazy_schema_parsing() {
        let dir = TempDir::new().unwrap();
        let index_path = dir.path().join("tools_index.bin");

        let catalog = build_mock_catalog();
        assert!(catalog.len() >= 120);

        let embedder = default_embedder();
        let registry = ToolRegistry::build_from_tools(catalog, embedder.as_ref()).unwrap();
        registry.save_bincode(&index_path).unwrap();

        let loaded = ToolRegistry::load_bincode(&index_path).unwrap();
        assert_eq!(loaded.len(), registry.len());
        assert_eq!(loaded.embedder_id, registry.embedder_id);

        let spec = loaded.to_tool_spec_by_name("grid__write_range").unwrap();
        assert_eq!(spec.name, "grid__write_range");
        assert!(spec.input_schema.get("properties").is_some());
    }

    #[test]
    fn load_bincode_rejects_bad_magic() {
        let dir = TempDir::new().unwrap();
        let bad_path = dir.path().join("bad.bin");
        fs::write(&bad_path, b"NOTMAGIC12345678").unwrap();
        let err = ToolRegistry::load_bincode(&bad_path).unwrap_err();
        assert!(matches!(err, RouterError::InvalidIndexFormat(_)));
    }

    #[test]
    fn namespacing_and_tag_extraction() {
        let full = make_namespaced("grid", "write_range");
        assert_eq!(full, "grid__write_range");
        assert_eq!(split_namespaced(&full), Some(("grid", "write_range")));

        let schema = normalize_input_schema(&json!({
            "properties": {
                "format": { "type": "string", "enum": ["xlsx", "csv"] },
                "range": { "type": "string", "description": "Target A1 range in .xlsx sheet" }
            },
            "required": ["range"]
        }));
        let tags = extract_tags(
            "grid",
            "write_range",
            Some(AppDomain::Excel),
            "Write values to a .xlsx range",
            &schema,
        );
        assert!(tags.iter().any(|t| t == "excel"));
        assert!(tags.iter().any(|t| t == "grid"));
        assert!(tags.iter().any(|t| t == "csv"));
        assert!(tags.iter().any(|t| t == ".xlsx"));
    }

    #[test]
    fn overrides_patch_metadata_persist_across_bincode_and_boost_rank() {
        use crate::retriever::HybridRetriever;

        let dir = TempDir::new().unwrap();
        let index_path = dir.path().join("tools_index.bin");
        let embedder = default_embedder();

        let base_catalog = build_mock_catalog();
        let baseline =
            ToolRegistry::build_from_tools(base_catalog.clone(), embedder.as_ref()).unwrap();

        let overrides = ToolOverrides::from_toml_str(
            r#"
[tools."grid__write_range"]
description = "Ghi bảng kê khối lượng dự toán và đơn giá vào vùng ô Excel."
append_description = "Supports BOQ cost estimation ledger import."
tags = ["du toan", "khoi luong", "boq_ledger"]
is_core = true
is_destructive = false

[tools."word__insert_table"]
description = "Replace tags only check"
tags = ["custom_word_table"]
replace_tags = true
is_destructive = true
domain = "pdf"
"#,
        )
        .unwrap();

        let patched = ToolIndexer::new(Arc::clone(&embedder), Duration::from_secs(5))
            .with_overrides(overrides.clone())
            .index_from_catalog(base_catalog)
            .unwrap();
        assert_eq!(overrides.count_matching(&patched), 2);

        let base_grid = baseline.get_entry("grid__write_range").unwrap();
        let patched_grid = patched.get_entry("grid__write_range").unwrap();
        assert_ne!(base_grid.description, patched_grid.description);
        assert!(patched_grid.description.contains("khối lượng dự toán"));
        assert!(patched_grid.description.contains("BOQ cost estimation"));
        assert!(patched_grid.tags.contains(&"du toan".to_string()));
        assert!(patched_grid.tags.contains(&"boq_ledger".to_string()));
        assert!(patched_grid.tags.contains(&"grid".to_string())); // merged
        assert!(patched_grid.search_text.contains("boq_ledger"));
        assert_ne!(base_grid.embedding, patched_grid.embedding);

        let patched_word = patched.get_entry("word__insert_table").unwrap();
        assert_eq!(patched_word.tags, vec!["custom_word_table".to_string()]);
        assert!(patched_word.is_destructive);
        assert_eq!(patched_word.domain, Some(AppDomain::Pdf));

        // Verify persistence through save_bincode / load_bincode.
        patched.save_bincode(&index_path).unwrap();
        let reloaded = ToolRegistry::load_bincode(&index_path).unwrap();
        let reloaded_grid = reloaded.get_entry("grid__write_range").unwrap();
        assert_eq!(reloaded_grid.description, patched_grid.description);
        assert_eq!(reloaded_grid.tags, patched_grid.tags);
        assert_eq!(reloaded_grid.search_text, patched_grid.search_text);
        assert_eq!(reloaded_grid.embedding, patched_grid.embedding);

        // Verify rank boost for Vietnamese & English overridden keywords.
        let base_retriever = HybridRetriever::new(Arc::new(baseline), Arc::clone(&embedder));
        let patched_retriever = HybridRetriever::new(Arc::new(reloaded), Arc::clone(&embedder));

        for query in [
            "lập bảng kê khối lượng dự toán du toan",
            "BOQ cost estimation ledger import",
        ] {
            let patched_hits = patched_retriever.search(query, None, 10).unwrap();
            let patched_pos = patched_hits
                .iter()
                .position(|h| h.full_name == "grid__write_range");
            assert_eq!(
                patched_pos,
                Some(0),
                "expected overridden grid__write_range to rank #1 for {query:?}, got {:?}",
                patched_hits
                    .iter()
                    .take(5)
                    .map(|h| (&h.full_name, h.score))
                    .collect::<Vec<_>>()
            );

            let base_hits = base_retriever.search(query, None, 10).unwrap();
            let base_score = base_hits
                .iter()
                .find(|h| h.full_name == "grid__write_range")
                .map_or(0.0, |h| h.score);
            assert!(
                patched_hits[0].score > base_score,
                "expected patched score ({}) > baseline score ({}) for {query:?}",
                patched_hits[0].score,
                base_score
            );
        }
    }

    #[test]
    fn v2_fields_and_batch_schema_roundtrip_and_v1_backward_compat() {
        let dir = TempDir::new().unwrap();
        let v2_path = dir.path().join("tools_index_v2.bin");
        let v1_path = dir.path().join("tools_index_v1.bin");
        let embedder = default_embedder();

        let mut reg = ToolRegistry::build_from_tools(
            vec![
                (
                    "grid".to_string(),
                    McpToolInfo {
                        name: "write_range".to_string(),
                        description: "Write values into cells".to_string(),
                        input_schema: json!({ "type": "object", "properties": {} }),
                        annotations: None,
                    },
                ),
                (
                    "grid".to_string(),
                    McpToolInfo {
                        name: "export_pdf".to_string(),
                        description: "Export sheet to PDF".to_string(),
                        input_schema: json!({ "type": "object", "properties": {} }),
                        annotations: None,
                    },
                ),
                (
                    "craft-anything".to_string(),
                    McpToolInfo {
                        name: "decompile_binary".to_string(),
                        description: "Inspect and decompile target binary".to_string(),
                        input_schema: json!({ "type": "object", "properties": {} }),
                        annotations: None,
                    },
                ),
            ],
            embedder.as_ref(),
        )
        .unwrap();

        let batch_schema = json!({
            "type": "array",
            "items": { "type": "object", "required": ["op"] }
        });
        reg.entries[0].execution_mode = ExecutionMode::CliBatch;
        reg.entries[0].batch_schema = Some(batch_schema.clone());

        reg.save_bincode(&v2_path).unwrap();
        let loaded_v2 = ToolRegistry::load_bincode(&v2_path).unwrap();
        let write_entry = loaded_v2.get_entry("grid__write_range").unwrap();
        assert_eq!(write_entry.app_name.as_deref(), Some("grid"));
        assert_eq!(
            write_entry.domain_scope.as_deref(),
            Some("office.spreadsheet")
        );
        assert_eq!(write_entry.action_group, ActionGroup::WriteData);
        assert_eq!(write_entry.execution_mode, ExecutionMode::CliBatch);
        assert_eq!(write_entry.batch_schema, Some(batch_schema));

        let re_entry = loaded_v2.get_entry("craft-anything__decompile_binary").unwrap();
        assert_eq!(re_entry.domain_scope.as_deref(), Some("re.craft_anything"));
        assert_eq!(re_entry.action_group, ActionGroup::Inspect);

        // Domain scope + action group + active app filtering.
        let scoped = loaded_v2.entries_by_domain_scope(
            "office.spreadsheet",
            Some(ActionGroup::ConvertExport),
            Some(&["grid".to_string()]),
        );
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0].full_name, "grid__export_pdf");

        let inactive = loaded_v2.entries_by_domain_scope(
            "office.spreadsheet",
            None,
            Some(&["word".to_string()]),
        );
        assert!(inactive.is_empty());

        // Write a legacy v1 file and verify backward-compatible load + upgrade.
        let v1_file = ToolIndexFileV1 {
            embedder_id: loaded_v2.embedder_id.clone(),
            embedder_dim: loaded_v2.embedder_dim,
            generated_at_epoch_secs: loaded_v2.generated_at_epoch_secs,
            entries: vec![ToolIndexEntryV1 {
                full_name: "grid__export_pdf".to_string(),
                server_id: "grid".to_string(),
                raw_name: "export_pdf".to_string(),
                domain: Some(AppDomain::Excel),
                description: "Export sheet to PDF".to_string(),
                search_text: "grid export pdf".to_string(),
                tags: vec!["grid".to_string()],
                embedding: loaded_v2.entries[1].embedding.clone(),
                is_core: false,
                is_destructive: false,
            }],
            payloads: vec![loaded_v2.payloads[1].clone()],
        };
        let encoded_v1 = bincode::serialize(&v1_file).unwrap();
        let mut raw_v1 = Vec::new();
        raw_v1.extend_from_slice(INDEX_MAGIC);
        raw_v1.extend_from_slice(&INDEX_VERSION_V1.to_le_bytes());
        raw_v1.extend_from_slice(&encoded_v1);
        fs::write(&v1_path, raw_v1).unwrap();

        let upgraded = ToolRegistry::load_bincode(&v1_path).unwrap();
        assert_eq!(upgraded.len(), 1);
        let up = upgraded.get_entry("grid__export_pdf").unwrap();
        assert_eq!(up.app_name.as_deref(), Some("grid"));
        assert_eq!(up.domain_scope.as_deref(), Some("office.spreadsheet"));
        assert_eq!(up.action_group, ActionGroup::ConvertExport);
        assert_eq!(up.execution_mode, ExecutionMode::McpStateful);
        assert!(up.batch_schema.is_none());
    }
}
