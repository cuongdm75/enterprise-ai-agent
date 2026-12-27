//! Tier-2 internal subtool, command, and formula-function index (`subtools_index.bin`
//! and domain-partitioned `<root>/subtools/<domain>.bin` shards).
//!
//! Indexes thousands of internal Craft MCP commands, compact tools, and Excel
//! functions into domain-isolated `Arc<SubtoolDomainShard>` sparse BM25 + exact-ID
//! + Vietnamese/English synonym shards backed by atomic bincode persistence (zero SQLite).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{Cursor, Write};
use std::path::{Component, Path};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use zip::ZipArchive;

use crate::domain::AppDomain;
use crate::embedder::{fold_vietnamese_ascii, tokenize_folded};
use crate::error::{Result, RouterError};
use crate::subdomain::{SubdomainSummary, classify_subdomain, normalize_subdomain_filter};

/// Magic header bytes identifying a serialized monolithic `subtools_index.bin` file.
pub const SUBTOOL_INDEX_MAGIC: &[u8; 8] = b"EAASUBT\0";

/// Magic header bytes identifying a serialized single-domain `<domain>.bin` shard file.
pub const SUBTOOL_SHARD_MAGIC: &[u8; 8] = b"EAASUBD\0";

/// Magic header bytes identifying a serialized `<root>/subtools/manifest.bin` file.
pub const SUBTOOL_MANIFEST_MAGIC: &[u8; 8] = b"EAASUBM\0";

/// Current binary format version for `subtools_index.bin`, shard `.bin`, and `manifest.bin`.
pub const SUBTOOL_INDEX_VERSION: u32 = 3;

const CRAFT_SUBTOOLS_CATALOG_ZIP: &[u8] = include_bytes!("../assets/craft_subtools_catalog.zip");
const CRAFT_SUBTOOLS_ENTRY_NAME: &str = "craft_subtools_catalog.json";

const BM25_K1: f32 = 1.2;
const BM25_B: f32 = 0.75;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Classification of an internal Tier-2 subtool entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubtoolKind {
    /// Internal command invoked via a parent `command_run` / `execute` / `run_command` tool.
    Command,
    /// Compact sub-tool invoked via `pdf__tool_call`.
    CompactTool,
    /// Spreadsheet formula function evaluated via `grid__evaluate_formula`.
    Function,
}

impl SubtoolKind {
    /// Canonical lowercase identifier for this subtool kind.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::CompactTool => "compact_tool",
            Self::Function => "function",
        }
    }
}

/// Raw seed record deserialized from `craft_subtools_catalog.json` inside the
/// bundled ZIP catalog or constructed programmatically in tests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtoolSeed {
    pub server_id: String,
    pub subtool_id: String,
    pub parent_tool: String,
    #[serde(default)]
    pub batch_tool: Option<String>,
    pub kind: SubtoolKind,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub params_compact: String,
    #[serde(default)]
    pub param_names: Vec<String>,
    #[serde(default)]
    pub invocation_hint: String,
    #[serde(default)]
    pub is_destructive: bool,
}

/// Frozen v1 layout of a Tier-2 subtool entry for positional `bincode` migration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtoolEntryV1 {
    pub server_id: String,
    pub domain: Option<AppDomain>,
    pub subtool_id: String,
    pub parent_tool: String,
    pub batch_tool: Option<String>,
    pub kind: SubtoolKind,
    pub category: String,
    pub title: String,
    pub description: String,
    pub params_compact: String,
    pub param_names: Vec<String>,
    pub invocation_hint: String,
    pub is_destructive: bool,
}

/// Frozen v1 layout of [`SubtoolIndex`] for positional `bincode` migration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtoolIndexV1 {
    pub entries: Vec<SubtoolEntryV1>,
    pub by_domain: HashMap<AppDomain, Vec<u32>>,
    pub by_server: HashMap<String, Vec<u32>>,
    pub by_exact_id: HashMap<String, Vec<u32>>,
    pub postings: HashMap<String, Vec<(u32, u16)>>,
    pub idf: HashMap<String, f32>,
    pub doc_lens: Vec<f32>,
    pub avg_doc_len: f32,
}

/// Normalized Tier-2 subtool entry stored inside a [`SubtoolDomainShard`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtoolEntry {
    pub server_id: String,
    pub domain: Option<AppDomain>,
    #[serde(default)]
    pub subdomain: String,
    pub subtool_id: String,
    pub parent_tool: String,
    pub batch_tool: Option<String>,
    pub kind: SubtoolKind,
    pub category: String,
    pub title: String,
    pub description: String,
    pub params_compact: String,
    pub param_names: Vec<String>,
    pub invocation_hint: String,
    pub is_destructive: bool,
}

/// Options controlling a [`SubtoolIndex::search`] query.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtoolSearchOptions {
    /// Maximum number of ranked subtools to return.
    #[serde(default = "default_top_k")]
    pub top_k: usize,
    /// Optional explicit single domain filter or preference.
    #[serde(default)]
    pub domain: Option<AppDomain>,
    /// Optional multi-domain filter/preference list (merged with `domain`).
    #[serde(default)]
    pub domains: Vec<AppDomain>,
    /// Optional functional sub-domain filter (e.g. `layers_masks`, `formulas_lookup_text_logic`).
    #[serde(default)]
    pub subdomain: Option<String>,
    /// Optional list of active server IDs to restrict results to (case-insensitive).
    #[serde(default)]
    pub servers: Vec<String>,
    /// When `true` and `domain`/`domains` is non-empty, strictly restricts results to
    /// those domain shards (returning empty if no entries exist in those domains).
    #[serde(default = "default_true")]
    pub strict_domain_filter: bool,
    /// Whether destructive subtools may be returned.
    #[serde(default = "default_true")]
    pub include_destructive: bool,
}

const fn default_top_k() -> usize {
    6
}

const fn default_true() -> bool {
    true
}

impl Default for SubtoolSearchOptions {
    fn default() -> Self {
        Self {
            top_k: 6,
            domain: None,
            domains: Vec::new(),
            subdomain: None,
            servers: Vec::new(),
            strict_domain_filter: true,
            include_destructive: true,
        }
    }
}

/// Ranked Tier-2 subtool match returned by [`SubtoolIndex::search`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetrievedSubtool {
    pub index: usize,
    pub server_id: String,
    pub domain: Option<AppDomain>,
    #[serde(default)]
    pub subdomain: String,
    pub subtool_id: String,
    pub parent_tool: String,
    pub batch_tool: Option<String>,
    pub kind: SubtoolKind,
    pub category: String,
    pub title: String,
    pub description: String,
    pub params_compact: String,
    pub invocation_hint: String,
    pub score: f32,
    pub is_destructive: bool,
}

/// Isolated per-domain (or per-custom-server) Tier-2 subtool shard with independent
/// BM25 postings, IDF weights, doc lengths, exact-ID lookup, and sub-domain buckets.
#[derive(Debug, Clone)]
pub struct SubtoolDomainShard {
    pub domain: Option<AppDomain>,
    pub shard_key: String,
    pub entries: Vec<SubtoolEntry>,
    pub by_subdomain: HashMap<String, Vec<u32>>,
    pub by_server: HashMap<String, Vec<u32>>,
    pub by_exact_id: HashMap<String, Vec<u32>>,
    pub postings: HashMap<String, Vec<(u32, u16)>>,
    pub idf: HashMap<String, f32>,
    pub doc_lens: Vec<f32>,
    pub avg_doc_len: f32,
    postings_arena: Vec<(u32, u16)>,
    postings_slices: HashMap<String, (u32, u32)>,
    exact_id_sorted: Vec<(u64, u32)>,
}

impl SubtoolDomainShard {
    /// Number of subtool entries in this shard.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if this shard has no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the entry at `local_idx` inside this shard.
    pub fn get(&self, local_idx: usize) -> Option<&SubtoolEntry> {
        self.entries.get(local_idx)
    }

    /// Returns sorted counts per functional sub-domain within this shard.
    pub fn subdomain_counts(&self) -> BTreeMap<String, usize> {
        let mut counts = BTreeMap::new();
        for (sub, docs) in &self.by_subdomain {
            counts.insert(sub.clone(), docs.len());
        }
        counts
    }

    /// Builds a [`SubtoolDomainShard`] from pre-normalized [`SubtoolEntry`] records.
    pub fn build_from_entries(
        domain: Option<AppDomain>,
        shard_key: String,
        mut entries: Vec<SubtoolEntry>,
    ) -> Self {
        let mut by_subdomain: HashMap<String, Vec<u32>> = HashMap::new();
        let mut by_server: HashMap<String, Vec<u32>> = HashMap::new();
        let mut by_exact_id: HashMap<String, Vec<u32>> = HashMap::new();
        let mut postings: HashMap<String, Vec<(u32, u16)>> = HashMap::new();
        let mut doc_lens = Vec::with_capacity(entries.len());
        let mut exact_id_sorted = Vec::with_capacity(entries.len());

        for (i, entry) in entries.iter_mut().enumerate() {
            let doc_idx = i as u32;
            if entry.subdomain.trim().is_empty() {
                entry.subdomain = classify_subdomain(
                    entry.domain,
                    &entry.server_id,
                    &entry.subtool_id,
                    &entry.category,
                    entry.kind,
                )
                .to_string();
            }

            let server_lower = entry.server_id.trim().to_ascii_lowercase();
            by_server.entry(server_lower.clone()).or_default().push(doc_idx);
            by_subdomain
                .entry(entry.subdomain.clone())
                .or_default()
                .push(doc_idx);

            let exact_key = entry.subtool_id.to_ascii_lowercase();
            by_exact_id.entry(exact_key).or_default().push(doc_idx);
            exact_id_sorted.push((fnv1a_ascii_lower(&entry.subtool_id), doc_idx));

            let mut tf_map: HashMap<String, u16> = HashMap::new();
            add_weighted_tokens(&mut tf_map, &entry.subtool_id, 5);
            add_weighted_tokens(&mut tf_map, &entry.title, 3);
            add_weighted_tokens(&mut tf_map, &entry.category, 2);
            add_weighted_tokens(&mut tf_map, &entry.description, 2);
            for param in &entry.param_names {
                add_weighted_tokens(&mut tf_map, param, 1);
            }
            add_weighted_tokens(&mut tf_map, &server_lower, 1);
            add_weighted_tokens(&mut tf_map, entry.kind.as_str(), 1);

            let doc_len: f32 = tf_map.values().map(|&v| f32::from(v)).sum::<f32>().max(1.0);
            doc_lens.push(doc_len);

            for (term, tf) in tf_map {
                postings.entry(term).or_default().push((doc_idx, tf));
            }
        }

        exact_id_sorted.sort_unstable();
        let n = entries.len();
        let avg_doc_len = if n == 0 {
            1.0
        } else {
            (doc_lens.iter().sum::<f32>() / n as f32).max(1.0)
        };

        let n_f = n.max(1) as f32;
        let mut idf = HashMap::with_capacity(postings.len());
        for (term, list) in &postings {
            let df = list.len() as f32;
            let score = ((n_f - df + 0.5) / (df + 0.5) + 1.0).ln().max(0.01);
            idf.insert(term.clone(), score);
        }

        Self {
            domain,
            shard_key,
            entries,
            by_subdomain,
            by_server,
            by_exact_id,
            postings,
            idf,
            doc_lens,
            avg_doc_len,
            postings_arena: Vec::new(),
            postings_slices: HashMap::new(),
            exact_id_sorted,
        }
    }
}

/// Metadata entry for a single `.bin` shard inside [`SubtoolShardManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtoolShardInfo {
    pub domain: Option<AppDomain>,
    pub shard_key: String,
    pub file_name: String,
    pub entry_count: usize,
    pub servers: Vec<String>,
}

/// Manifest stored at `<root>/subtools/manifest.bin` describing active domain & custom shards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtoolShardManifest {
    pub version: u32,
    pub total_entries: usize,
    pub shards: Vec<SubtoolShardInfo>,
}

#[derive(Debug, Clone)]
enum ShardKey {
    Domain(AppDomain),
    Custom(String),
}

#[derive(Debug, Clone)]
struct ShardOffset {
    base: usize,
    len: usize,
    key: ShardKey,
}

/// Sharded Tier-2 subtool index partitioned by [`AppDomain`] + custom external server IDs,
/// with zero-duplication `Arc<SubtoolDomainShard>` sharing and deterministic global index offsets.
#[derive(Debug, Clone, Default)]
pub struct SubtoolIndex {
    shards: BTreeMap<AppDomain, Arc<SubtoolDomainShard>>,
    custom_shards: BTreeMap<String, Arc<SubtoolDomainShard>>,
    shard_offsets: Vec<ShardOffset>,
    total_len: usize,
}

impl SubtoolIndex {
    /// Creates an empty [`SubtoolIndex`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Assembles a [`SubtoolIndex`] from pre-built domain and custom shards, computing
    /// deterministic global index offsets without duplicating entries.
    pub fn from_shards(
        shards: BTreeMap<AppDomain, Arc<SubtoolDomainShard>>,
        custom_shards: BTreeMap<String, Arc<SubtoolDomainShard>>,
    ) -> Self {
        let mut idx = Self {
            shards,
            custom_shards,
            shard_offsets: Vec::new(),
            total_len: 0,
        };
        idx.rebuild_offsets();
        idx
    }

    fn rebuild_offsets(&mut self) {
        self.shard_offsets.clear();
        let mut offset = 0usize;
        for (&dom, shard) in &self.shards {
            let len = shard.len();
            if len > 0 {
                self.shard_offsets.push(ShardOffset {
                    base: offset,
                    len,
                    key: ShardKey::Domain(dom),
                });
                offset += len;
            }
        }
        for (srv, shard) in &self.custom_shards {
            let len = shard.len();
            if len > 0 {
                self.shard_offsets.push(ShardOffset {
                    base: offset,
                    len,
                    key: ShardKey::Custom(srv.clone()),
                });
                offset += len;
            }
        }
        self.total_len = offset;
    }

    fn shard_by_key(&self, key: &ShardKey) -> Option<&Arc<SubtoolDomainShard>> {
        match key {
            ShardKey::Domain(d) => self.shards.get(d),
            ShardKey::Custom(s) => self.custom_shards.get(s),
        }
    }

    /// Total number of indexed Tier-2 subtools across all shards.
    pub fn len(&self) -> usize {
        self.total_len
    }

    /// Returns `true` if no subtools are indexed across any shard.
    pub fn is_empty(&self) -> bool {
        self.total_len == 0
    }

    /// Returns the entry at global `index` (`0..self.len()`) in O(log S) time with zero duplication.
    pub fn get(&self, index: usize) -> Option<&SubtoolEntry> {
        if index >= self.total_len || self.shard_offsets.is_empty() {
            return None;
        }
        let pos = self
            .shard_offsets
            .partition_point(|s| s.base + s.len <= index);
        let meta = self.shard_offsets.get(pos)?;
        let local_idx = index.checked_sub(meta.base)?;
        self.shard_by_key(&meta.key)?.get(local_idx)
    }

    /// Iterates over every [`SubtoolEntry`] in deterministic global index order.
    pub fn iter(&self) -> impl Iterator<Item = &SubtoolEntry> {
        self.shard_offsets
            .iter()
            .filter_map(|meta| self.shard_by_key(&meta.key))
            .flat_map(|shard| shard.entries.iter())
    }

    /// Map of Craft [`AppDomain`] shards.
    pub fn shards(&self) -> &BTreeMap<AppDomain, Arc<SubtoolDomainShard>> {
        &self.shards
    }

    /// Map of custom/external non-Craft server shards.
    pub fn custom_shards(&self) -> &BTreeMap<String, Arc<SubtoolDomainShard>> {
        &self.custom_shards
    }

    /// Returns the shard for `domain`, if loaded/present.
    pub fn shard_for_domain(&self, domain: AppDomain) -> Option<&Arc<SubtoolDomainShard>> {
        self.shards.get(&domain)
    }

    /// Returns per-server subtool counts in deterministic sorted order.
    pub fn server_counts(&self) -> BTreeMap<String, usize> {
        let mut counts = BTreeMap::new();
        for entry in self.iter() {
            *counts.entry(entry.server_id.clone()).or_insert(0) += 1;
        }
        counts
    }

    /// Returns per-[`AppDomain`] subtool counts in deterministic sorted order.
    pub fn domain_counts(&self) -> BTreeMap<AppDomain, usize> {
        let mut counts = BTreeMap::new();
        for (&dom, shard) in &self.shards {
            if !shard.is_empty() {
                counts.insert(dom, shard.len());
            }
        }
        counts
    }

    /// Builds a sharded [`SubtoolIndex`] from raw [`SubtoolSeed`] records, deduplicating by
    /// `(server_id, parent_tool, subtool_id)`, classifying each subtool's domain and functional
    /// `subdomain`, and partitioning into isolated [`SubtoolDomainShard`]s.
    pub fn build_from_seeds(seeds: Vec<SubtoolSeed>) -> Self {
        let mut dedup = HashSet::with_capacity(seeds.len());
        let mut domain_buckets: BTreeMap<AppDomain, Vec<SubtoolEntry>> = BTreeMap::new();
        let mut custom_buckets: BTreeMap<String, Vec<SubtoolEntry>> = BTreeMap::new();

        for seed in seeds {
            let server_lower = seed.server_id.trim().to_ascii_lowercase();
            let subtool_trimmed = seed.subtool_id.trim().to_string();
            let parent_trimmed = seed.parent_tool.trim().to_string();
            if server_lower.is_empty() || subtool_trimmed.is_empty() || parent_trimmed.is_empty() {
                continue;
            }
            if !dedup.insert((
                server_lower.clone(),
                parent_trimmed.to_ascii_lowercase(),
                subtool_trimmed.to_ascii_lowercase(),
            )) {
                continue;
            }

            let domain = AppDomain::from_server_id(&server_lower);
            let subdomain = classify_subdomain(
                domain,
                &server_lower,
                &subtool_trimmed,
                &seed.category,
                seed.kind,
            )
            .to_string();

            let entry = SubtoolEntry {
                server_id: seed.server_id.trim().to_string(),
                domain,
                subdomain,
                subtool_id: subtool_trimmed,
                parent_tool: parent_trimmed,
                batch_tool: seed.batch_tool.and_then(|b| {
                    let t = b.trim().to_string();
                    if t.is_empty() { None } else { Some(t) }
                }),
                kind: seed.kind,
                category: seed.category,
                title: seed.title,
                description: seed.description,
                params_compact: seed.params_compact,
                param_names: seed.param_names,
                invocation_hint: seed.invocation_hint,
                is_destructive: seed.is_destructive,
            };

            match domain {
                Some(dom) => domain_buckets.entry(dom).or_default().push(entry),
                None => custom_buckets.entry(server_lower).or_default().push(entry),
            }
        }

        let shards = domain_buckets
            .into_iter()
            .map(|(dom, entries)| {
                let shard = SubtoolDomainShard::build_from_entries(
                    Some(dom),
                    dom.canonical_name().to_string(),
                    entries,
                );
                (dom, Arc::new(shard))
            })
            .collect();

        let custom_shards = custom_buckets
            .into_iter()
            .map(|(srv, entries)| {
                let shard = SubtoolDomainShard::build_from_entries(None, srv.clone(), entries);
                (srv, Arc::new(shard))
            })
            .collect();

        Self::from_shards(shards, custom_shards)
    }

    fn from_migrated_entries(entries: Vec<SubtoolEntry>) -> Self {
        let mut domain_buckets: BTreeMap<AppDomain, Vec<SubtoolEntry>> = BTreeMap::new();
        let mut custom_buckets: BTreeMap<String, Vec<SubtoolEntry>> = BTreeMap::new();
        for mut entry in entries {
            if entry.domain.is_none() {
                entry.domain = AppDomain::from_server_id(&entry.server_id);
            }
            if entry.subdomain.trim().is_empty() {
                entry.subdomain = classify_subdomain(
                    entry.domain,
                    &entry.server_id,
                    &entry.subtool_id,
                    &entry.category,
                    entry.kind,
                )
                .to_string();
            }
            match entry.domain {
                Some(dom) => domain_buckets.entry(dom).or_default().push(entry),
                None => {
                    let key = entry.server_id.trim().to_ascii_lowercase();
                    custom_buckets.entry(key).or_default().push(entry);
                }
            }
        }
        let shards = domain_buckets
            .into_iter()
            .map(|(dom, list)| {
                let shard = SubtoolDomainShard::build_from_entries(
                    Some(dom),
                    dom.canonical_name().to_string(),
                    list,
                );
                (dom, Arc::new(shard))
            })
            .collect();
        let custom_shards = custom_buckets
            .into_iter()
            .map(|(srv, list)| {
                let shard = SubtoolDomainShard::build_from_entries(None, srv.clone(), list);
                (srv, Arc::new(shard))
            })
            .collect();
        Self::from_shards(shards, custom_shards)
    }

    /// Creates a lightweight subset [`SubtoolIndex`] restricted to `servers` (case-insensitive),
    /// sharing whole `Arc<SubtoolDomainShard>`s without cloning entries whenever all servers in a
    /// shard are permitted.
    pub fn snapshot_for_servers<S: AsRef<str>>(&self, servers: &[S]) -> Self {
        let allowed: HashSet<String> = servers
            .iter()
            .map(|s| s.as_ref().trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        if allowed.is_empty() {
            return Self::new();
        }

        let mut out_shards = BTreeMap::new();
        for (&dom, shard) in &self.shards {
            if !shard.by_server.keys().any(|s| allowed.contains(s)) {
                continue;
            }
            if shard.by_server.keys().all(|s| allowed.contains(s)) {
                out_shards.insert(dom, Arc::clone(shard));
            } else {
                let filtered: Vec<SubtoolEntry> = shard
                    .entries
                    .iter()
                    .filter(|e| allowed.contains(&e.server_id.to_ascii_lowercase()))
                    .cloned()
                    .collect();
                if !filtered.is_empty() {
                    out_shards.insert(
                        dom,
                        Arc::new(SubtoolDomainShard::build_from_entries(
                            Some(dom),
                            shard.shard_key.clone(),
                            filtered,
                        )),
                    );
                }
            }
        }

        let mut out_custom = BTreeMap::new();
        for (srv, shard) in &self.custom_shards {
            if !shard.by_server.keys().any(|s| allowed.contains(s)) {
                continue;
            }
            if shard.by_server.keys().all(|s| allowed.contains(s)) {
                out_custom.insert(srv.clone(), Arc::clone(shard));
            } else {
                let filtered: Vec<SubtoolEntry> = shard
                    .entries
                    .iter()
                    .filter(|e| allowed.contains(&e.server_id.to_ascii_lowercase()))
                    .cloned()
                    .collect();
                if !filtered.is_empty() {
                    out_custom.insert(
                        srv.clone(),
                        Arc::new(SubtoolDomainShard::build_from_entries(
                            None,
                            shard.shard_key.clone(),
                            filtered,
                        )),
                    );
                }
            }
        }

        Self::from_shards(out_shards, out_custom)
    }

    /// Lists canonical functional sub-domains with entry counts and sample IDs, optionally
    /// filtered by `domain` and `servers` (case-insensitive).
    pub fn list_subdomains(
        &self,
        domain: Option<AppDomain>,
        servers: &[String],
    ) -> Vec<SubdomainSummary> {
        let allowed_servers = normalize_allowed_servers(servers);
        let mut agg: BTreeMap<String, (usize, Vec<String>)> = BTreeMap::new();

        let mut collect_shard = |shard: &SubtoolDomainShard| {
            for entry in &shard.entries {
                if let Some(ref srvs) = allowed_servers
                    && !srvs.contains(&entry.server_id.to_ascii_lowercase())
                {
                    continue;
                }
                let bucket = agg.entry(entry.subdomain.clone()).or_insert_with(|| (0, Vec::new()));
                bucket.0 += 1;
                if bucket.1.len() < 5 && !bucket.1.iter().any(|id| id == &entry.subtool_id) {
                    bucket.1.push(entry.subtool_id.clone());
                }
            }
        };

        if let Some(dom) = domain {
            if let Some(shard) = self.shards.get(&dom) {
                collect_shard(shard);
            }
        } else {
            for shard in self.shards.values() {
                collect_shard(shard);
            }
            for shard in self.custom_shards.values() {
                collect_shard(shard);
            }
        }

        let mut out: Vec<SubdomainSummary> = agg
            .into_iter()
            .map(|(subdomain, (count, sample_ids))| SubdomainSummary {
                subdomain,
                count,
                sample_ids,
            })
            .collect();
        out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.subdomain.cmp(&b.subdomain)));
        out
    }

    /// Browses up to `limit` subtools within a specific `subdomain`, optionally scoped to `domain`
    /// and `servers`.
    pub fn browse_subdomain(
        &self,
        domain: Option<AppDomain>,
        subdomain: &str,
        servers: &[String],
        limit: usize,
    ) -> Vec<RetrievedSubtool> {
        if limit == 0 {
            return Vec::new();
        }
        let server_vec = servers.to_vec();
        self.search(
            "",
            &SubtoolSearchOptions {
                top_k: limit,
                domain,
                domains: Vec::new(),
                subdomain: Some(subdomain.to_string()),
                servers: server_vec,
                strict_domain_filter: domain.is_some(),
                include_destructive: true,
            },
        )
    }

    /// Persists the monolithic [`SubtoolIndex`] atomically to `path` using magic header
    /// `b"EAASUBT\0"`, format version [`SUBTOOL_INDEX_VERSION`] (v3 sharded stream), and
    /// atomic write (`sync_all` + rename).
    pub fn save_bincode(&self, path: &Path) -> Result<()> {
        let encoded = encode_subtool_index_v3(self);
        atomic_write_with_header(path, SUBTOOL_INDEX_MAGIC, SUBTOOL_INDEX_VERSION, &encoded)
    }

    /// Loads a [`SubtoolIndex`] from a `subtools_index.bin` file.
    /// Supports v3 (sharded binary), legacy v2 (`EAASUBT\0` v2), and frozen v1 (`SubtoolIndexV1`).
    pub fn load_bincode(path: &Path) -> Result<Self> {
        let bytes = fs::read(path)?;
        if bytes.len() < 12 {
            return Err(RouterError::InvalidIndexFormat(
                "subtools index file is shorter than 12-byte header".to_string(),
            ));
        }
        if &bytes[..8] != SUBTOOL_INDEX_MAGIC {
            return Err(RouterError::InvalidIndexFormat(
                "invalid magic bytes (expected EAASUBT)".to_string(),
            ));
        }
        let version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        match version {
            SUBTOOL_INDEX_VERSION => decode_subtool_index_v3(&bytes[12..]),
            2 => decode_subtool_index_v2(&bytes[12..]),
            1 => {
                let v1: SubtoolIndexV1 = bincode::deserialize(&bytes[12..])?;
                if v1.doc_lens.len() != v1.entries.len() {
                    return Err(RouterError::InvalidIndexFormat(format!(
                        "subtool v1 entry count ({}) does not match doc_lens count ({})",
                        v1.entries.len(),
                        v1.doc_lens.len()
                    )));
                }
                let migrated: Vec<SubtoolEntry> = v1
                    .entries
                    .into_iter()
                    .map(|e| {
                        let domain = e.domain.or_else(|| AppDomain::from_server_id(&e.server_id));
                        let subdomain = classify_subdomain(
                            domain,
                            &e.server_id,
                            &e.subtool_id,
                            &e.category,
                            e.kind,
                        )
                        .to_string();
                        SubtoolEntry {
                            server_id: e.server_id,
                            domain,
                            subdomain,
                            subtool_id: e.subtool_id,
                            parent_tool: e.parent_tool,
                            batch_tool: e.batch_tool,
                            kind: e.kind,
                            category: e.category,
                            title: e.title,
                            description: e.description,
                            params_compact: e.params_compact,
                            param_names: e.param_names,
                            invocation_hint: e.invocation_hint,
                            is_destructive: e.is_destructive,
                        }
                    })
                    .collect();
                Ok(Self::from_migrated_entries(migrated))
            }
            _ => Err(RouterError::InvalidIndexFormat(format!(
                "unsupported subtool index version {version} (expected 1..={SUBTOOL_INDEX_VERSION})"
            ))),
        }
    }

    /// Persists partitioned domain and custom server shards into `dir` (`<domain>.bin`,
    /// `custom_<server>.bin`, and `manifest.bin`) atomically, and prunes any stale `.bin`
    /// files in `dir` that do not belong to the current index.
    pub fn save_sharded(&self, dir: &Path) -> Result<()> {
        fs::create_dir_all(dir)?;

        let mut expected_files: HashSet<String> = HashSet::new();
        expected_files.insert("manifest.bin".to_string());
        let mut manifest_shards = Vec::with_capacity(self.shards.len() + self.custom_shards.len());

        for (&dom, shard) in &self.shards {
            if shard.is_empty() {
                continue;
            }
            let file_name = format!("{}.bin", dom.canonical_name());
            let shard_path = dir.join(&file_name);
            let payload = encode_shard_v3(shard);
            atomic_write_with_header(&shard_path, SUBTOOL_SHARD_MAGIC, SUBTOOL_INDEX_VERSION, &payload)?;
            expected_files.insert(file_name.clone());

            let mut servers: Vec<String> = shard.by_server.keys().cloned().collect();
            servers.sort();
            manifest_shards.push(SubtoolShardInfo {
                domain: Some(dom),
                shard_key: dom.canonical_name().to_string(),
                file_name,
                entry_count: shard.len(),
                servers,
            });
        }

        for (srv, shard) in &self.custom_shards {
            if shard.is_empty() {
                continue;
            }
            let safe_key = sanitize_shard_filename(srv);
            let mut file_name = format!("custom_{safe_key}.bin");
            let mut disambig = 1usize;
            while expected_files.contains(&file_name) {
                file_name = format!("custom_{safe_key}_{disambig}.bin");
                disambig += 1;
            }
            let shard_path = dir.join(&file_name);
            let payload = encode_shard_v3(shard);
            atomic_write_with_header(&shard_path, SUBTOOL_SHARD_MAGIC, SUBTOOL_INDEX_VERSION, &payload)?;
            expected_files.insert(file_name.clone());

            let mut servers: Vec<String> = shard.by_server.keys().cloned().collect();
            servers.sort();
            manifest_shards.push(SubtoolShardInfo {
                domain: None,
                shard_key: srv.clone(),
                file_name,
                entry_count: shard.len(),
                servers,
            });
        }

        let manifest = SubtoolShardManifest {
            version: SUBTOOL_INDEX_VERSION,
            total_entries: self.total_len,
            shards: manifest_shards,
        };
        let manifest_bytes = bincode::serialize(&manifest)?;
        atomic_write_with_header(
            &dir.join("manifest.bin"),
            SUBTOOL_MANIFEST_MAGIC,
            SUBTOOL_INDEX_VERSION,
            &manifest_bytes,
        )?;

        // Prune stale `.bin` files in `dir`.
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.ends_with(".bin") && !expected_files.contains(name) {
                let _ = fs::remove_file(&path);
            }
        }

        Ok(())
    }

    /// Loads all domain and custom shards listed in `<dir>/manifest.bin`.
    pub fn load_sharded(dir: &Path) -> Result<Self> {
        let manifest = read_sharded_manifest(dir)?;
        Self::load_shards_matching(dir, &manifest, |_| true)
    }

    /// Loads only the shard `.bin` files matching `domains` from `dir` (using `manifest.bin`).
    pub fn load_sharded_for_domains(dir: &Path, domains: &[AppDomain]) -> Result<Self> {
        let manifest = read_sharded_manifest(dir)?;
        if domains.is_empty() {
            return Ok(Self::new());
        }
        Self::load_shards_matching(dir, &manifest, |info| {
            info.domain.is_some_and(|d| domains.contains(&d))
        })
    }

    /// Loads only the shard `.bin` files containing any server in `servers` from `dir`.
    pub fn load_sharded_for_servers<S: AsRef<str>>(dir: &Path, servers: &[S]) -> Result<Self> {
        let allowed = normalize_allowed_servers(servers);
        let Some(allowed) = allowed else {
            return Ok(Self::new());
        };
        let manifest = read_sharded_manifest(dir)?;
        Self::load_shards_matching(dir, &manifest, |info| {
            info.servers
                .iter()
                .any(|s| allowed.contains(&s.to_ascii_lowercase()))
        })
    }

    fn load_shards_matching(
        dir: &Path,
        manifest: &SubtoolShardManifest,
        predicate: impl Fn(&SubtoolShardInfo) -> bool,
    ) -> Result<Self> {
        let mut shards = BTreeMap::new();
        let mut custom_shards = BTreeMap::new();

        for info in &manifest.shards {
            if !predicate(info) {
                continue;
            }
            validate_shard_filename(&info.file_name)?;
            let shard_path = dir.join(&info.file_name);
            let bytes = fs::read(&shard_path)?;
            if bytes.len() < 12 {
                return Err(RouterError::InvalidIndexFormat(format!(
                    "shard file {} is shorter than 12-byte header",
                    info.file_name
                )));
            }
            if &bytes[..8] != SUBTOOL_SHARD_MAGIC {
                return Err(RouterError::InvalidIndexFormat(format!(
                    "invalid magic bytes in shard {} (expected EAASUBD)",
                    info.file_name
                )));
            }
            let version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
            if version != SUBTOOL_INDEX_VERSION {
                return Err(RouterError::InvalidIndexFormat(format!(
                    "unsupported shard version {version} in {} (expected {SUBTOOL_INDEX_VERSION})",
                    info.file_name
                )));
            }
            let shard = Arc::new(decode_shard_v3(&bytes[12..])?);
            match shard.domain {
                Some(dom) => {
                    shards.insert(dom, shard);
                }
                None => {
                    custom_shards.insert(shard.shard_key.clone(), shard);
                }
            }
        }

        Ok(Self::from_shards(shards, custom_shards))
    }

    /// Searches Tier-2 subtool shards using domain/server/subdomain partitioning, per-shard
    /// sparse BM25 postings, O(log N) exact-ID lookup, dotted-ID prefix boosting,
    /// Vietnamese->English synonym expansion, and `Command`/`CompactTool` priority over
    /// `Function` unless formula/function cues appear.
    pub fn search(&self, query: &str, options: &SubtoolSearchOptions) -> Vec<RetrievedSubtool> {
        if self.is_empty() || options.top_k == 0 {
            return Vec::new();
        }

        let allowed_servers = normalize_allowed_servers(&options.servers);

        let mut requested_domains: Vec<AppDomain> = options.domains.clone();
        if let Some(dom) = options.domain
            && !requested_domains.contains(&dom)
        {
            requested_domains.push(dom);
        }

        let subdomain_filter = options.subdomain.as_deref().and_then(|raw| {
            let hint_dom = if requested_domains.len() == 1 {
                Some(requested_domains[0])
            } else {
                None
            };
            normalize_subdomain_filter(hint_dom, raw)
        });

        // Collect candidate `(base_offset, shard)` pairs touching only allowed servers/domains/subdomains.
        let mut selected_shards: Vec<(usize, &Arc<SubtoolDomainShard>)> = Vec::new();
        let strict_domain_active = options.strict_domain_filter && !requested_domains.is_empty();

        for meta in &self.shard_offsets {
            let Some(shard) = self.shard_by_key(&meta.key) else {
                continue;
            };
            if strict_domain_active {
                match shard.domain {
                    Some(dom) if requested_domains.contains(&dom) => {}
                    _ => continue,
                }
            }
            if let Some(ref srvs) = allowed_servers
                && !srvs.iter().any(|s| shard.by_server.contains_key(s))
            {
                continue;
            }
            if let Some(ref target_sub) = subdomain_filter
                && !shard.by_subdomain.contains_key(target_sub)
            {
                continue;
            }
            selected_shards.push((meta.base, shard));
        }

        if selected_shards.is_empty() {
            return Vec::new();
        }

        let trimmed_query = query.trim();
        if trimmed_query.is_empty() {
            return self.fallback_bucket_results(
                &selected_shards,
                options.top_k,
                subdomain_filter.as_deref(),
                allowed_servers.as_ref(),
                options.include_destructive,
            );
        }

        let lower_query = trimmed_query.to_ascii_lowercase();
        let folded_query = fold_vietnamese_ascii(trimmed_query).to_ascii_lowercase();
        let expanded_terms = expand_subtool_query_terms(trimmed_query, &folded_query);
        let has_function_cue = query_has_function_cue(trimmed_query, &folded_query);
        let dotted_tokens = extract_dotted_or_id_tokens(&lower_query);
        let inferred_domains = if requested_domains.is_empty() {
            AppDomain::infer_from_query(trimmed_query)
        } else {
            Vec::new()
        };

        let total_selected_docs: usize = selected_shards.iter().map(|(_, s)| s.len()).sum();
        let global_n_f = total_selected_docs.max(1) as f32;
        let single_shard_mode = selected_shards.len() == 1;
        let combined_avg_doc_len = if single_shard_mode {
            selected_shards[0].1.avg_doc_len
        } else {
            let weighted_sum: f32 = selected_shards
                .iter()
                .map(|(_, s)| s.avg_doc_len * (s.len() as f32))
                .sum();
            (weighted_sum / global_n_f).max(1.0)
        };

        // When searching across multiple shards, compute exact IDF across the selected shards
        // so small shards (e.g. pdf/note) and large shards (e.g. photo/grid) use comparable IDF.
        let multi_shard_idf: Vec<f32> = if single_shard_mode {
            Vec::new()
        } else {
            expanded_terms
                .iter()
                .map(|(term, _)| {
                    let df: usize = selected_shards
                        .iter()
                        .map(|(_, s)| {
                            if let Some(&(_, len)) = s.postings_slices.get(term) {
                                len as usize
                            } else if let Some(vec_list) = s.postings.get(term) {
                                vec_list.len()
                            } else {
                                0
                            }
                        })
                        .sum();
                    let df_f = df as f32;
                    ((global_n_f - df_f + 0.5) / (df_f + 0.5) + 1.0)
                        .ln()
                        .max(0.01)
                })
                .collect()
        };

        // Defer cloning SubtoolEntry strings until after top-K selection.
        let mut candidates: Vec<(usize, usize, u32, f32)> = Vec::with_capacity(options.top_k * 4);

        for (shard_pos, &(base_offset, shard)) in selected_shards.iter().enumerate() {
            let shard_len = shard.entries.len();
            if shard_len == 0 {
                continue;
            }
            let n_f = if single_shard_mode {
                shard_len.max(1) as f32
            } else {
                global_n_f
            };
            let avg_dl = if single_shard_mode {
                shard.avg_doc_len
            } else {
                combined_avg_doc_len
            };

            let mut raw_scores = vec![0.0_f32; shard_len];
            let mut touched: Vec<u32> = Vec::with_capacity(128.min(shard_len));

            // 1. Sparse inverted postings BM25 accumulation within this shard.
            for (term_idx, (term, q_weight)) in expanded_terms.iter().enumerate() {
                let list: &[(u32, u16)] = if let Some(&(off, len)) = shard.postings_slices.get(term) {
                    let start = off as usize;
                    let end = start.saturating_add(len as usize);
                    shard.postings_arena.get(start..end).unwrap_or(&[])
                } else if let Some(vec_list) = shard.postings.get(term) {
                    vec_list.as_slice()
                } else {
                    continue;
                };
                if list.is_empty() {
                    continue;
                }
                let term_idf = if single_shard_mode {
                    shard.idf.get(term).copied().unwrap_or_else(|| {
                        let df = list.len() as f32;
                        ((n_f - df + 0.5) / (df + 0.5) + 1.0).ln().max(0.01)
                    })
                } else {
                    multi_shard_idf[term_idx]
                };
                for &(doc_idx, tf_raw) in list {
                    let idx = doc_idx as usize;
                    if idx >= shard_len {
                        continue;
                    }
                    let tf = f32::from(tf_raw);
                    let dl = shard.doc_lens[idx];
                    let denom = tf + BM25_K1 * (1.0 - BM25_B + BM25_B * (dl / avg_dl));
                    if denom > 0.0 {
                        let delta = q_weight * term_idf * (tf * (BM25_K1 + 1.0)) / denom;
                        if delta > 0.0 {
                            if raw_scores[idx] == 0.0 {
                                touched.push(doc_idx);
                            }
                            raw_scores[idx] += delta;
                        }
                    }
                }
            }

            // 2. O(1) / O(log N) exact subtool ID lookup boost within this shard.
            let mut boost_exact = |doc_idx: u32, boost: f32| {
                let idx = doc_idx as usize;
                let Some(entry) = shard.entries.get(idx) else {
                    return;
                };
                if entry.kind == SubtoolKind::Function
                    && !has_function_cue
                    && !trimmed_query.contains(&entry.subtool_id)
                {
                    return;
                }
                if raw_scores[idx] == 0.0 {
                    touched.push(doc_idx);
                }
                raw_scores[idx] += boost;
            };

            let mut lookup_exact = |needle: &str, boost: f32| {
                if !shard.exact_id_sorted.is_empty() {
                    let target_hash = fnv1a_ascii_lower(needle);
                    let start = shard
                        .exact_id_sorted
                        .partition_point(|&(h, _)| h < target_hash);
                    for &(h, doc_idx) in &shard.exact_id_sorted[start..] {
                        if h != target_hash {
                            break;
                        }
                        if let Some(entry) = shard.entries.get(doc_idx as usize)
                            && entry.subtool_id.eq_ignore_ascii_case(needle)
                        {
                            boost_exact(doc_idx, boost);
                        }
                    }
                } else if let Some(exact_docs) = shard.by_exact_id.get(needle) {
                    for &doc_idx in exact_docs {
                        boost_exact(doc_idx, boost);
                    }
                }
            };

            lookup_exact(&lower_query, 18.0);
            for tok in &dotted_tokens {
                lookup_exact(tok, 14.0);
            }

            if touched.is_empty() {
                continue;
            }

            // 3. Score touched candidates inside this shard that pass server/subdomain/destructive filters.
            for &doc_idx in &touched {
                let idx = doc_idx as usize;
                let Some(entry) = shard.entries.get(idx) else {
                    continue;
                };
                if !options.include_destructive && entry.is_destructive {
                    continue;
                }
                if let Some(ref target_sub) = subdomain_filter
                    && !entry.subdomain.eq_ignore_ascii_case(target_sub)
                {
                    continue;
                }
                if let Some(ref servers) = allowed_servers
                    && !servers.contains(&entry.server_id.to_ascii_lowercase())
                {
                    continue;
                }

                let mut score = raw_scores[idx];
                let subtool_lower = entry.subtool_id.to_ascii_lowercase();

                for tok in &dotted_tokens {
                    if subtool_lower == *tok {
                        score += 6.0;
                    } else if subtool_lower.starts_with(tok.as_str()) {
                        score += 5.5;
                    } else if let Some((prefix, _)) = tok.split_once('.')
                        && !prefix.is_empty()
                        && subtool_lower.starts_with(prefix)
                        && subtool_lower.as_bytes().get(prefix.len()) == Some(&b'.')
                    {
                        score += 2.5;
                    } else if tok.len() >= 4 && subtool_lower.contains(tok.as_str()) {
                        score += 1.5;
                    }
                }

                match entry.kind {
                    SubtoolKind::Command | SubtoolKind::CompactTool => {
                        if !has_function_cue {
                            score += 1.8;
                        }
                    }
                    SubtoolKind::Function => {
                        if has_function_cue {
                            score += 2.2;
                        } else {
                            score *= 0.25;
                        }
                    }
                }

                if !requested_domains.is_empty() {
                    if entry.domain.is_some_and(|d| requested_domains.contains(&d)) {
                        score += if options.strict_domain_filter {
                            0.5
                        } else {
                            12.0
                        };
                    } else {
                        score *= 0.20;
                    }
                } else if !inferred_domains.is_empty() {
                    if entry.domain.is_some_and(|dom| inferred_domains.contains(&dom)) {
                        score += 12.0;
                    } else {
                        score *= 0.20;
                    }
                }

                candidates.push((shard_pos, base_offset, doc_idx, score));
            }
        }

        let cmp_candidate = |a: &(usize, usize, u32, f32), b: &(usize, usize, u32, f32)| {
            let entry_a = &selected_shards[a.0].1.entries[a.2 as usize];
            let entry_b = &selected_shards[b.0].1.entries[b.2 as usize];
            b.3.total_cmp(&a.3)
                .then_with(|| {
                    kind_priority(entry_a.kind, has_function_cue)
                        .cmp(&kind_priority(entry_b.kind, has_function_cue))
                })
                .then_with(|| entry_a.subtool_id.cmp(&entry_b.subtool_id))
                .then_with(|| entry_a.server_id.cmp(&entry_b.server_id))
        };

        if candidates.len() > options.top_k {
            candidates.select_nth_unstable_by(options.top_k, cmp_candidate);
            candidates.truncate(options.top_k);
        }
        candidates.sort_by(cmp_candidate);

        candidates
            .into_iter()
            .map(|(shard_pos, base_offset, doc_idx, score)| {
                let idx = doc_idx as usize;
                let entry = &selected_shards[shard_pos].1.entries[idx];
                RetrievedSubtool {
                    index: base_offset + idx,
                    server_id: entry.server_id.clone(),
                    domain: entry.domain,
                    subdomain: entry.subdomain.clone(),
                    subtool_id: entry.subtool_id.clone(),
                    parent_tool: entry.parent_tool.clone(),
                    batch_tool: entry.batch_tool.clone(),
                    kind: entry.kind,
                    category: entry.category.clone(),
                    title: entry.title.clone(),
                    description: entry.description.clone(),
                    params_compact: entry.params_compact.clone(),
                    invocation_hint: entry.invocation_hint.clone(),
                    score,
                    is_destructive: entry.is_destructive,
                }
            })
            .collect()
    }

    fn fallback_bucket_results(
        &self,
        selected_shards: &[(usize, &Arc<SubtoolDomainShard>)],
        top_k: usize,
        subdomain_filter: Option<&str>,
        allowed_servers: Option<&HashSet<String>>,
        include_destructive: bool,
    ) -> Vec<RetrievedSubtool> {
        let mut out = Vec::new();
        let push_if_match =
            |base_offset: usize, shard: &SubtoolDomainShard, doc_idx: u32, out: &mut Vec<RetrievedSubtool>| {
                let idx = doc_idx as usize;
                let Some(entry) = shard.entries.get(idx) else {
                    return;
                };
                if !include_destructive && entry.is_destructive {
                    return;
                }
                if let Some(target_sub) = subdomain_filter
                    && !entry.subdomain.eq_ignore_ascii_case(target_sub)
                {
                    return;
                }
                if let Some(servers) = allowed_servers
                    && !servers.contains(&entry.server_id.to_ascii_lowercase())
                {
                    return;
                }
                let score = match entry.kind {
                    SubtoolKind::Command | SubtoolKind::CompactTool => 1.0,
                    SubtoolKind::Function => 0.4,
                };
                out.push(RetrievedSubtool {
                    index: base_offset + idx,
                    server_id: entry.server_id.clone(),
                    domain: entry.domain,
                    subdomain: entry.subdomain.clone(),
                    subtool_id: entry.subtool_id.clone(),
                    parent_tool: entry.parent_tool.clone(),
                    batch_tool: entry.batch_tool.clone(),
                    kind: entry.kind,
                    category: entry.category.clone(),
                    title: entry.title.clone(),
                    description: entry.description.clone(),
                    params_compact: entry.params_compact.clone(),
                    invocation_hint: entry.invocation_hint.clone(),
                    score,
                    is_destructive: entry.is_destructive,
                });
            };

        for &(base_offset, shard) in selected_shards {
            if let Some(target_sub) = subdomain_filter {
                if let Some(bucket) = shard.by_subdomain.get(target_sub) {
                    for &doc_idx in bucket {
                        push_if_match(base_offset, shard, doc_idx, &mut out);
                    }
                }
            } else if let Some(servers) = allowed_servers {
                let mut sorted_servers: Vec<&String> = servers.iter().collect();
                sorted_servers.sort();
                for s in sorted_servers {
                    if let Some(bucket) = shard.by_server.get(s) {
                        for &doc_idx in bucket {
                            push_if_match(base_offset, shard, doc_idx, &mut out);
                        }
                    }
                }
            } else {
                for doc_idx in 0..shard.entries.len() as u32 {
                    push_if_match(base_offset, shard, doc_idx, &mut out);
                    if out.len() >= top_k * 4 && selected_shards.len() > 1 {
                        break;
                    }
                }
            }
        }

        out.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.subtool_id.cmp(&b.subtool_id))
                .then_with(|| a.server_id.cmp(&b.server_id))
        });
        out.truncate(top_k);
        out
    }
}

/// Reads and validates `<dir>/manifest.bin` without loading individual shard `.bin` files.
pub fn read_sharded_manifest(dir: &Path) -> Result<SubtoolShardManifest> {
    let bytes = fs::read(dir.join("manifest.bin"))?;
    if bytes.len() < 12 {
        return Err(RouterError::InvalidIndexFormat(
            "subtools manifest.bin is shorter than 12-byte header".to_string(),
        ));
    }
    if &bytes[..8] != SUBTOOL_MANIFEST_MAGIC {
        return Err(RouterError::InvalidIndexFormat(
            "invalid magic bytes in manifest.bin (expected EAASUBM)".to_string(),
        ));
    }
    let version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if version != SUBTOOL_INDEX_VERSION {
        return Err(RouterError::InvalidIndexFormat(format!(
            "unsupported subtool manifest version {version} (expected {SUBTOOL_INDEX_VERSION})"
        )));
    }
    let manifest: SubtoolShardManifest = bincode::deserialize(&bytes[12..])?;
    Ok(manifest)
}

fn normalize_allowed_servers<S: AsRef<str>>(servers: &[S]) -> Option<HashSet<String>> {
    if servers.is_empty() {
        return None;
    }
    let set: HashSet<String> = servers
        .iter()
        .map(|s| s.as_ref().trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if set.is_empty() { None } else { Some(set) }
}

fn sanitize_shard_filename(server_key: &str) -> String {
    let mut out = String::with_capacity(server_key.len());
    for ch in server_key.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "server".to_string()
    } else {
        out
    }
}

fn validate_shard_filename(name: &str) -> Result<()> {
    let mut comps = Path::new(name).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) if name.ends_with(".bin") => Ok(()),
        _ => Err(RouterError::InvalidIndexFormat(format!(
            "unsafe shard filename `{name}` in manifest"
        ))),
    }
}

fn atomic_write_with_header(
    path: &Path,
    magic: &[u8; 8],
    version: u32,
    payload: &[u8],
) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("subtools_index.bin");
    let tmp_name = format!(".{file_name}.tmp.{}.{seq}", std::process::id());
    let tmp_path = path.with_file_name(tmp_name);

    let write_result = (|| -> Result<()> {
        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(magic)?;
        file.write_all(&version.to_le_bytes())?;
        file.write_all(payload)?;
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

fn encode_opt_domain(domain: Option<AppDomain>) -> u8 {
    match domain {
        None => 0,
        Some(dom) => AppDomain::all()
            .iter()
            .position(|&d| d == dom)
            .map(|i| (i + 1) as u8)
            .unwrap_or(0),
    }
}

fn decode_opt_domain(code: u8) -> Result<Option<AppDomain>> {
    if code == 0 {
        return Ok(None);
    }
    let idx = usize::from(code - 1);
    AppDomain::all()
        .get(idx)
        .copied()
        .map(Some)
        .ok_or_else(|| RouterError::InvalidIndexFormat(format!("invalid domain code {code}")))
}

fn encode_subtool_kind(kind: SubtoolKind) -> u8 {
    match kind {
        SubtoolKind::Command => 0,
        SubtoolKind::CompactTool => 1,
        SubtoolKind::Function => 2,
    }
}

fn decode_subtool_kind(code: u8) -> Result<SubtoolKind> {
    match code {
        0 => Ok(SubtoolKind::Command),
        1 => Ok(SubtoolKind::CompactTool),
        2 => Ok(SubtoolKind::Function),
        _ => Err(RouterError::InvalidIndexFormat(format!(
            "invalid subtool kind code {code}"
        ))),
    }
}

fn write_str_bin(buf: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    buf.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    buf.extend_from_slice(bytes);
}

fn write_opt_str_bin(buf: &mut Vec<u8>, opt: Option<&str>) {
    match opt {
        None => buf.push(0),
        Some(s) => {
            buf.push(1);
            write_str_bin(buf, s);
        }
    }
}

fn fnv1a_ascii_lower(s: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        hash ^= u64::from(b.to_ascii_lowercase());
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn encode_shard_v3(shard: &SubtoolDomainShard) -> Vec<u8> {
    let mut buf = Vec::with_capacity(shard.entries.len().saturating_mul(220).max(512));
    buf.push(encode_opt_domain(shard.domain));
    write_str_bin(&mut buf, &shard.shard_key);
    buf.extend_from_slice(&shard.avg_doc_len.to_le_bytes());
    buf.extend_from_slice(&(shard.entries.len() as u32).to_le_bytes());

    let mut exact_pairs: Vec<(u64, u32)> = Vec::with_capacity(shard.entries.len());
    for (idx, entry) in shard.entries.iter().enumerate() {
        exact_pairs.push((fnv1a_ascii_lower(&entry.subtool_id), idx as u32));
        write_str_bin(&mut buf, &entry.server_id);
        buf.push(encode_opt_domain(entry.domain));
        write_str_bin(&mut buf, &entry.subdomain);
        write_str_bin(&mut buf, &entry.subtool_id);
        write_str_bin(&mut buf, &entry.parent_tool);
        write_opt_str_bin(&mut buf, entry.batch_tool.as_deref());
        buf.push(encode_subtool_kind(entry.kind));
        write_str_bin(&mut buf, &entry.category);
        write_str_bin(&mut buf, &entry.title);
        write_str_bin(&mut buf, &entry.description);
        write_str_bin(&mut buf, &entry.params_compact);
        write_str_bin(&mut buf, &entry.invocation_hint);
        buf.push(u8::from(entry.is_destructive));
    }

    exact_pairs.sort_unstable();
    buf.extend_from_slice(&(exact_pairs.len() as u32).to_le_bytes());
    for (h, doc_idx) in exact_pairs {
        buf.extend_from_slice(&h.to_le_bytes());
        buf.extend_from_slice(&doc_idx.to_le_bytes());
    }

    buf.extend_from_slice(&(shard.doc_lens.len() as u32).to_le_bytes());
    for &dl in &shard.doc_lens {
        buf.extend_from_slice(&dl.to_le_bytes());
    }

    if !shard.postings_slices.is_empty() {
        buf.extend_from_slice(&(shard.postings_slices.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(shard.postings_arena.len() as u32).to_le_bytes());
        for (term, &(off, len)) in &shard.postings_slices {
            write_str_bin(&mut buf, term);
            buf.extend_from_slice(&off.to_le_bytes());
            buf.extend_from_slice(&len.to_le_bytes());
        }
        for &(doc_idx, tf) in &shard.postings_arena {
            buf.extend_from_slice(&doc_idx.to_le_bytes());
            buf.extend_from_slice(&tf.to_le_bytes());
        }
    } else {
        let total_postings: usize = shard.postings.values().map(Vec::len).sum();
        buf.extend_from_slice(&(shard.postings.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(total_postings as u32).to_le_bytes());
        let mut cursor: u32 = 0;
        let mut ordered_lists: Vec<&[(u32, u16)]> = Vec::with_capacity(shard.postings.len());
        for (term, list) in &shard.postings {
            let len = list.len() as u32;
            write_str_bin(&mut buf, term);
            buf.extend_from_slice(&cursor.to_le_bytes());
            buf.extend_from_slice(&len.to_le_bytes());
            cursor = cursor.saturating_add(len);
            ordered_lists.push(list.as_slice());
        }
        for list in ordered_lists {
            for &(doc_idx, tf) in list {
                buf.extend_from_slice(&doc_idx.to_le_bytes());
                buf.extend_from_slice(&tf.to_le_bytes());
            }
        }
    }

    buf
}

fn decode_shard_v3(data: &[u8]) -> Result<SubtoolDomainShard> {
    let mut r = FastReader::new(data);
    let shard_domain = decode_opt_domain(r.read_u8()?)?;
    let shard_key = r.read_string()?;
    let avg_doc_len = r.read_f32()?.max(1.0);
    let entry_count = r.read_u32()? as usize;
    if entry_count > r.remaining() {
        return Err(RouterError::InvalidIndexFormat(
            "corrupt entry count in subtool shard v3".to_string(),
        ));
    }

    let mut entries = Vec::with_capacity(entry_count);
    let mut by_subdomain: HashMap<String, Vec<u32>> = HashMap::with_capacity(12);
    let mut by_server: HashMap<String, Vec<u32>> = HashMap::with_capacity(4);

    for i in 0..entry_count {
        let doc_idx = i as u32;
        let server_id = r.read_string()?;
        let domain = decode_opt_domain(r.read_u8()?)?;
        let subdomain = r.read_string()?;
        let subtool_id = r.read_string()?;
        let parent_tool = r.read_string()?;
        let batch_tool = r.read_opt_string()?;
        let kind = decode_subtool_kind(r.read_u8()?)?;
        let category = r.read_string()?;
        let title = r.read_string()?;
        let description = r.read_string()?;
        let params_compact = r.read_string()?;
        let invocation_hint = r.read_string()?;
        let is_destructive = r.read_u8()? != 0;

        if let Some(bucket) = by_subdomain.get_mut(&subdomain) {
            bucket.push(doc_idx);
        } else {
            by_subdomain.insert(subdomain.clone(), vec![doc_idx]);
        }

        if let Some(bucket) = by_server.get_mut(&server_id) {
            bucket.push(doc_idx);
        } else {
            by_server
                .entry(server_id.to_ascii_lowercase())
                .or_default()
                .push(doc_idx);
        }

        entries.push(SubtoolEntry {
            server_id,
            domain,
            subdomain,
            subtool_id,
            parent_tool,
            batch_tool,
            kind,
            category,
            title,
            description,
            params_compact,
            param_names: Vec::new(),
            invocation_hint,
            is_destructive,
        });
    }

    let exact_count = r.read_u32()? as usize;
    if exact_count.saturating_mul(12) > r.remaining() {
        return Err(RouterError::InvalidIndexFormat(
            "corrupt exact_id table count in subtool shard v3".to_string(),
        ));
    }
    let mut exact_id_sorted = Vec::with_capacity(exact_count);
    for _ in 0..exact_count {
        let h = r.read_u64()?;
        let doc_idx = r.read_u32()?;
        exact_id_sorted.push((h, doc_idx));
    }

    let doc_lens_count = r.read_u32()? as usize;
    if doc_lens_count != entry_count || doc_lens_count.saturating_mul(4) > r.remaining() {
        return Err(RouterError::InvalidIndexFormat(
            "corrupt doc_lens count in subtool shard v3".to_string(),
        ));
    }
    let mut doc_lens = Vec::with_capacity(doc_lens_count);
    for _ in 0..doc_lens_count {
        doc_lens.push(r.read_f32()?);
    }

    let term_count = r.read_u32()? as usize;
    let arena_len = r.read_u32()? as usize;
    if term_count > r.remaining() || arena_len.saturating_mul(6) > r.remaining() {
        return Err(RouterError::InvalidIndexFormat(
            "corrupt postings header in subtool shard v3".to_string(),
        ));
    }
    let mut postings_slices = HashMap::with_capacity(term_count);
    for _ in 0..term_count {
        let term = r.read_string()?;
        let off = r.read_u32()?;
        let len = r.read_u32()?;
        postings_slices.insert(term, (off, len));
    }

    let mut postings_arena = Vec::with_capacity(arena_len);
    for _ in 0..arena_len {
        let doc_idx = r.read_u32()?;
        let tf = r.read_u16()?;
        postings_arena.push((doc_idx, tf));
    }

    Ok(SubtoolDomainShard {
        domain: shard_domain,
        shard_key,
        entries,
        by_subdomain,
        by_server,
        by_exact_id: HashMap::new(),
        postings: HashMap::new(),
        idf: HashMap::new(),
        doc_lens,
        avg_doc_len,
        postings_arena,
        postings_slices,
        exact_id_sorted,
    })
}

fn encode_subtool_index_v3(index: &SubtoolIndex) -> Vec<u8> {
    let mut shard_blobs: Vec<Vec<u8>> = Vec::with_capacity(index.shards.len() + index.custom_shards.len());
    for shard in index.shards.values() {
        if !shard.is_empty() {
            shard_blobs.push(encode_shard_v3(shard));
        }
    }
    for shard in index.custom_shards.values() {
        if !shard.is_empty() {
            shard_blobs.push(encode_shard_v3(shard));
        }
    }

    let total_bytes: usize = shard_blobs.iter().map(|b| 4 + b.len()).sum();
    let mut buf = Vec::with_capacity(4 + total_bytes);
    buf.extend_from_slice(&(shard_blobs.len() as u32).to_le_bytes());
    for blob in shard_blobs {
        buf.extend_from_slice(&(blob.len() as u32).to_le_bytes());
        buf.extend_from_slice(&blob);
    }
    buf
}

fn decode_subtool_index_v3(data: &[u8]) -> Result<SubtoolIndex> {
    let mut r = FastReader::new(data);
    let shard_count = r.read_u32()? as usize;
    if shard_count.saturating_mul(4) > r.remaining() {
        return Err(RouterError::InvalidIndexFormat(
            "corrupt shard count in subtools index v3".to_string(),
        ));
    }

    let mut shards = BTreeMap::new();
    let mut custom_shards = BTreeMap::new();
    for _ in 0..shard_count {
        let blob_len = r.read_u32()? as usize;
        let slice = r.take(blob_len)?;
        let shard = Arc::new(decode_shard_v3(slice)?);
        match shard.domain {
            Some(dom) => {
                shards.insert(dom, shard);
            }
            None => {
                custom_shards.insert(shard.shard_key.clone(), shard);
            }
        }
    }

    Ok(SubtoolIndex::from_shards(shards, custom_shards))
}

struct FastReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> FastReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&e| e <= self.data.len())
            .ok_or_else(|| {
                RouterError::InvalidIndexFormat("unexpected EOF in subtools index".to_string())
            })?;
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn read_u16(&mut self) -> Result<u16> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64(&mut self) -> Result<u64> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_f32(&mut self) -> Result<f32> {
        let b = self.take(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_string(&mut self) -> Result<String> {
        let len = self.read_u32()? as usize;
        if len == 0 {
            return Ok(String::new());
        }
        let bytes = self.take(len)?;
        let s = std::str::from_utf8(bytes).map_err(|e| {
            RouterError::InvalidIndexFormat(format!("invalid UTF-8 in subtools index: {e}"))
        })?;
        Ok(s.to_owned())
    }

    fn read_opt_string(&mut self) -> Result<Option<String>> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.read_string()?)),
            other => Err(RouterError::InvalidIndexFormat(format!(
                "invalid option tag {other} in subtools index"
            ))),
        }
    }
}

fn decode_subtool_index_v2(data: &[u8]) -> Result<SubtoolIndex> {
    let mut r = FastReader::new(data);
    let _avg_doc_len = r.read_f32()?;
    let entry_count = r.read_u32()? as usize;
    if entry_count > r.remaining() {
        return Err(RouterError::InvalidIndexFormat(
            "corrupt entry count in subtools index v2".to_string(),
        ));
    }

    let mut entries = Vec::with_capacity(entry_count);
    for _ in 0..entry_count {
        let server_id = r.read_string()?;
        let domain = decode_opt_domain(r.read_u8()?)?;
        let subtool_id = r.read_string()?;
        let parent_tool = r.read_string()?;
        let batch_tool = r.read_opt_string()?;
        let kind = decode_subtool_kind(r.read_u8()?)?;
        let category = r.read_string()?;
        let title = r.read_string()?;
        let description = r.read_string()?;
        let params_compact = r.read_string()?;
        let invocation_hint = r.read_string()?;
        let is_destructive = r.read_u8()? != 0;

        let resolved_domain = domain.or_else(|| AppDomain::from_server_id(&server_id));
        let subdomain = classify_subdomain(
            resolved_domain,
            &server_id,
            &subtool_id,
            &category,
            kind,
        )
        .to_string();

        entries.push(SubtoolEntry {
            server_id,
            domain: resolved_domain,
            subdomain,
            subtool_id,
            parent_tool,
            batch_tool,
            kind,
            category,
            title,
            description,
            params_compact,
            param_names: Vec::new(),
            invocation_hint,
            is_destructive,
        });
    }

    let exact_count = r.read_u32()? as usize;
    if exact_count.saturating_mul(12) > r.remaining() {
        return Err(RouterError::InvalidIndexFormat(
            "corrupt exact_id table count in subtools index v2".to_string(),
        ));
    }
    let _ = r.take(exact_count.saturating_mul(12))?;

    let doc_lens_count = r.read_u32()? as usize;
    if doc_lens_count != entry_count || doc_lens_count.saturating_mul(4) > r.remaining() {
        return Err(RouterError::InvalidIndexFormat(
            "corrupt doc_lens count in subtools index v2".to_string(),
        ));
    }

    Ok(SubtoolIndex::from_migrated_entries(entries))
}

/// Parses and returns all bundled [`SubtoolSeed`] records from the embedded
/// `craft_subtools_catalog.zip` archive.
pub fn bundled_craft_seeds() -> Result<Vec<SubtoolSeed>> {
    let cursor = Cursor::new(CRAFT_SUBTOOLS_CATALOG_ZIP);
    let mut archive = ZipArchive::new(cursor)?;
    let entry = archive.by_name(CRAFT_SUBTOOLS_ENTRY_NAME)?;
    let seeds: Vec<SubtoolSeed> = serde_json::from_reader(entry)?;
    Ok(seeds)
}

/// Builds a [`SubtoolIndex`] covering all bundled Craft apps from the embedded
/// `craft_subtools_catalog.zip` archive.
pub fn bundled_craft_subtools() -> Result<SubtoolIndex> {
    let seeds = bundled_craft_seeds()?;
    Ok(SubtoolIndex::build_from_seeds(seeds))
}

/// Builds a [`SubtoolIndex`] filtered to the requested `servers` (case-insensitive)
/// from the embedded `craft_subtools_catalog.zip` archive.
pub fn bundled_craft_subtools_for_servers<S: AsRef<str>>(servers: &[S]) -> Result<SubtoolIndex> {
    let allowed: HashSet<String> = servers
        .iter()
        .map(|s| s.as_ref().trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if allowed.is_empty() {
        return Ok(SubtoolIndex::new());
    }
    let filtered: Vec<SubtoolSeed> = bundled_craft_seeds()?
        .into_iter()
        .filter(|seed| allowed.contains(&seed.server_id.to_ascii_lowercase()))
        .collect();
    Ok(SubtoolIndex::build_from_seeds(filtered))
}

/// Formats a compact `<relevant_subtools>` prompt block bounded strictly to `max_chars`.
pub fn format_relevant_subtools_block(hits: &[RetrievedSubtool], max_chars: usize) -> String {
    if hits.is_empty() || max_chars == 0 {
        return String::new();
    }

    const HEADER: &str = "<relevant_subtools>\n";
    const FOOTER: &str = "\n</relevant_subtools>";
    let min_needed = HEADER.len() + FOOTER.len() + 12;
    if max_chars < min_needed {
        return String::new();
    }

    let mut body = String::with_capacity(max_chars.min(2048));
    body.push_str(HEADER);

    let budget = max_chars - FOOTER.len();
    let mut added_any = false;

    for hit in hits {
        let params_part = if hit.params_compact.trim().is_empty() {
            String::new()
        } else {
            format!(" | params: {}", truncate_chars(hit.params_compact.trim(), 70))
        };
        let batch_part = hit
            .batch_tool
            .as_deref()
            .map(|b| format!(" (batch: {b})"))
            .unwrap_or_default();
        let desc_part = if hit.description.trim().is_empty() {
            String::new()
        } else {
            format!(" — {}", truncate_chars(hit.description.trim(), 80))
        };
        let line = format!(
            "- [{}] {} ({}) -> {}{}{}{}",
            hit.server_id,
            hit.subtool_id,
            hit.kind.as_str(),
            hit.parent_tool,
            batch_part,
            params_part,
            desc_part
        );

        let separator_len = usize::from(added_any);
        let next_char_len = body.chars().count() + separator_len + line.chars().count();
        let next_byte_len = body.len() + separator_len + line.len();
        if next_char_len > budget || next_byte_len > budget {
            if !added_any {
                let available = budget.saturating_sub(body.chars().count());
                if available >= 12 {
                    let clipped = truncate_chars(&line, available);
                    if !clipped.is_empty() {
                        body.push_str(&clipped);
                        added_any = true;
                    }
                }
            }
            break;
        }
        if added_any {
            body.push('\n');
        }
        body.push_str(&line);
        added_any = true;
    }

    if !added_any {
        return String::new();
    }

    body.push_str(FOOTER);
    body
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    if input.chars().count() <= max_chars {
        return input.to_string();
    }
    if max_chars <= 3 {
        return input.chars().take(max_chars).collect();
    }
    let mut out: String = input.chars().take(max_chars - 3).collect();
    out.push_str("...");
    out
}

fn kind_priority(kind: SubtoolKind, has_function_cue: bool) -> u8 {
    if has_function_cue {
        match kind {
            SubtoolKind::Function => 0,
            SubtoolKind::Command => 1,
            SubtoolKind::CompactTool => 2,
        }
    } else {
        match kind {
            SubtoolKind::Command => 0,
            SubtoolKind::CompactTool => 1,
            SubtoolKind::Function => 2,
        }
    }
}

fn add_weighted_tokens(tf_map: &mut HashMap<String, u16>, text: &str, weight: u16) {
    if text.trim().is_empty() || weight == 0 {
        return;
    }
    for tok in tokenize_folded(text) {
        let entry = tf_map.entry(tok.clone()).or_insert(0);
        *entry = entry.saturating_add(weight);
        if let Some(stem) = simple_singular(&tok) {
            tf_map.entry(stem).or_insert(1);
        }
    }
}

fn simple_singular(token: &str) -> Option<String> {
    if token.len() >= 4
        && token.ends_with('s')
        && !token.ends_with("ss")
        && !token.ends_with("is")
        && !token.ends_with("us")
    {
        Some(token[..token.len() - 1].to_string())
    } else {
        None
    }
}

fn extract_dotted_or_id_tokens(lower_query: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in lower_query.split(|c: char| {
        c.is_whitespace() || matches!(c, ',' | ';' | '"' | '\'' | '`' | '(' | ')' | '[' | ']' | '{' | '}')
    }) {
        let clean = raw.trim_matches(|c: char| matches!(c, ':' | '?' | '!'));
        if clean.len() >= 2 && (clean.contains('.') || clean.contains('_')) && seen.insert(clean.to_string()) {
            out.push(clean.to_string());
        }
    }
    out
}

fn query_has_function_cue(raw_query: &str, folded_query: &str) -> bool {
    let raw_lower = raw_query.to_ascii_lowercase();
    if raw_lower.contains("hàm") || raw_lower.contains('=') {
        return true;
    }
    for tok in tokenize_folded(folded_query) {
        if matches!(
            tok.as_str(),
            "ham"
                | "formula"
                | "formulas"
                | "function"
                | "functions"
                | "tinh"
                | "sum"
                | "vlookup"
                | "xlookup"
                | "hlookup"
                | "excel"
                | "iferror"
                | "average"
                | "countif"
                | "sumif"
                | "evaluate"
        ) {
            return true;
        }
    }
    false
}

fn expand_subtool_query_terms(raw_query: &str, folded_query: &str) -> Vec<(String, f32)> {
    let mut weights: HashMap<String, f32> = HashMap::new();
    let mut insert_term = |term: &str, w: f32| {
        let entry = weights.entry(term.to_string()).or_insert(0.0);
        if w > *entry {
            *entry = w;
        }
    };

    let tokens = tokenize_folded(folded_query);
    for tok in &tokens {
        insert_term(tok, 1.0);
        if let Some(stem) = simple_singular(tok) {
            insert_term(&stem, 0.85);
        }
        for &syn in expand_single_token_synonyms(tok) {
            insert_term(syn, 0.65);
        }
    }

    let raw_lower = raw_query.to_lowercase();
    for (needle, syns) in DIACRITIC_VI_PHRASES {
        if raw_lower.contains(needle) {
            for &syn in *syns {
                insert_term(syn, 0.85);
            }
        }
    }

    for pair in tokens.windows(2) {
        for &syn in expand_bigram_synonyms(&pair[0], &pair[1]) {
            insert_term(syn, 0.80);
        }
    }
    for tri in tokens.windows(3) {
        for &syn in expand_trigram_synonyms(&tri[0], &tri[1], &tri[2]) {
            insert_term(syn, 0.85);
        }
    }

    let mut out: Vec<(String, f32)> = weights.into_iter().collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

const DIACRITIC_VI_PHRASES: &[(&str, &[&str])] = &[
    ("làm mờ", &["blur", "gaussian", "smooth", "soften"]),
    ("mờ", &["blur", "gaussian", "redact"]),
    ("mở", &["open", "load"]),
    ("cắt", &["crop", "trim", "cut", "split"]),
    ("chữ", &["text", "font", "typography", "ocr"]),
    ("văn bản", &["text", "document", "paragraph", "content"]),
    ("lớp", &["layer", "layers"]),
    ("lề", &["margin", "margins", "padding"]),
    ("khổ giấy", &["page", "size", "paper", "format"]),
    ("căn giữa", &["align", "center"]),
    ("căn lề", &["align", "justify", "margin"]),
    ("bảng", &["table", "grid", "cell"]),
    ("biểu đồ", &["chart", "graph", "plot"]),
    ("xuất", &["export", "save", "render"]),
    ("nền", &["background", "backdrop"]),
    ("màu", &["color", "fill", "hue", "palette"]),
    ("đổ bóng", &["shadow", "drop"]),
    ("bóng", &["shadow"]),
    ("phụ đề", &["subtitle", "subtitles", "caption", "srt"]),
    ("che mờ", &["redact", "blur", "mask"]),
    ("che", &["redact", "hide", "mask"]),
    ("ẩn", &["hide", "redact", "visibility"]),
    ("nhận dạng", &["ocr", "recognize", "detect"]),
    ("xoay", &["rotate", "angle", "flip", "transform"]),
    ("kích thước", &["resize", "size", "scale", "dimensions"]),
    ("chia", &["split", "separate", "divide"]),
    ("gộp", &["combine", "merge", "join", "concat", "group"]),
    ("hộp thư", &["mailbox", "inbox", "folder", "mail"]),
    ("đính kèm", &["attachment", "attachments", "attach"]),
    ("ghi chú", &["note", "notes", "memo", "comment"]),
    ("sổ tay", &["notebook", "note", "notes"]),
    ("tạo", &["create", "new", "add"]),
    ("vẽ", &["draw", "line", "circle", "rect", "rectangle", "shape", "path", "polyline"]),
    ("khung", &["frame", "frames", "border", "artboard"]),
    ("thành phần", &["component", "components"]),
    ("dòng thời gian", &["sequence", "timeline", "track"]),
    ("sơ đồ", &["smartart", "diagram", "chart"]),
    ("mẫu", &["template", "templates", "preset"]),
    ("thuyết trình", &["presentation", "slide", "deck"]),
];

fn expand_single_token_synonyms(token: &str) -> &'static [&'static str] {
    match token {
        "blur" => &["blur", "gaussian", "smooth", "soften"],
        "mo" => &["blur", "open"],
        "crop" | "cat" => &["crop", "trim", "cut", "clip", "split"],
        "text" | "chu" => &["text", "font", "typography", "paragraph", "char"],
        "layer" | "lop" => &["layer", "layers"],
        "margin" | "le" => &["margin", "margins", "padding"],
        "page" | "trang" => &["page", "pages", "size", "paper"],
        "size" => &["size", "resize", "dimensions", "width", "height"],
        "align" | "center" | "can" => &["align", "center", "justify", "distribute"],
        "table" | "bang" => &["table", "tables", "cell", "row", "column", "grid"],
        "chart" => &["chart", "charts", "graph", "plot"],
        "export" | "xuat" => &["export", "save", "render", "convert"],
        "background" | "nen" => &["background", "backdrop"],
        "color" | "mau" => &["color", "fill", "stroke", "palette", "hue", "template"],
        "shadow" | "bong" => &["shadow", "drop"],
        "subtitle" | "subtitles" | "caption" => &["subtitle", "subtitles", "caption", "srt", "vtt"],
        "redact" | "che" | "an" => &["redact", "hide", "mask", "censor"],
        "ocr" => &["ocr", "recognize", "scan", "text"],
        "rotate" | "xoay" => &["rotate", "angle", "flip", "transform"],
        "resize" => &["resize", "scale", "size", "dimensions", "width", "height"],
        "split" | "chia" => &["split", "separate", "divide", "extract"],
        "combine" | "merge" | "gop" => &["combine", "merge", "join", "concat", "group", "union"],
        "mailbox" | "inbox" => &["mailbox", "inbox", "folder", "mail", "list"],
        "attachment" | "attachments" => &["attachment", "attachments", "attach", "download"],
        "note" | "notes" => &["note", "notes", "memo", "comment", "speaker"],
        "draw" | "ve" => &["draw", "line", "circle", "rect", "rectangle", "shape", "path", "polyline"],
        "line" => &["line", "polyline", "stroke", "draw"],
        "circle" => &["circle", "ellipse", "arc", "draw"],
        "rect" | "rectang" | "rectangle" => &["rect", "rectangle", "box", "draw"],
        "frame" | "khung" => &["frame", "frames", "artboard", "border"],
        "component" | "components" => &["component", "components", "variant", "instance"],
        "sequence" | "timeline" => &["sequence", "timeline", "track", "clip"],
        "smartart" => &["smartart", "diagram", "chart", "hierarchy"],
        "template" | "templates" => &["template", "templates", "preset", "theme"],
        "powerpoint" => &["presentation", "slide", "deck"],
        "slide" | "slides" => &["slide", "slides", "presentation", "deck"],
        "dxf" | "vector" => &["dxf", "vector", "vectors", "svg", "cad", "path", "extract"],
        _ => &[],
    }
}

fn expand_bigram_synonyms(a: &str, b: &str) -> &'static [&'static str] {
    match (a, b) {
        ("lam", "mo") => &["blur", "gaussian", "smooth", "soften"],
        ("van", "ban") => &["text", "document", "paragraph", "content"],
        ("kho", "giay") | ("co", "trang") => &["page", "size", "paper", "format"],
        ("can", "giua") => &["align", "center"],
        ("can", "le") => &["align", "margin", "justify"],
        ("bieu", "do") => &["chart", "charts", "graph", "plot"],
        ("do", "bong") => &["shadow", "drop"],
        ("phu", "de") => &["subtitle", "subtitles", "caption", "srt"],
        ("che", "mo") => &["redact", "blur", "mask"],
        ("nhan", "dang") => &["ocr", "recognize", "detect", "text"],
        ("kich", "thuoc") => &["resize", "size", "scale", "dimensions"],
        ("hop", "thu") => &["mailbox", "inbox", "folder", "mail"],
        ("dinh", "kem") => &["attachment", "attachments", "attach"],
        ("ghi", "chu") => &["note", "notes", "memo", "comment"],
        ("so", "tay") => &["notebook", "note", "notes"],
        ("thanh", "phan") => &["component", "components"],
        ("so", "do") => &["smartart", "diagram", "chart"],
        ("ban", "mau") => &["template", "templates"],
        ("tach", "nen") | ("xoa", "nen") => &["background", "remove", "mask"],
        ("duong", "thang") => &["line", "polyline", "draw"],
        ("hinh", "tron") => &["circle", "ellipse", "draw"],
        ("khung", "hinh") => &["frame", "frames", "artboard"],
        ("thuyet", "trinh") => &["presentation", "slide", "deck"],
        _ => &[],
    }
}

fn expand_trigram_synonyms(a: &str, b: &str, c: &str) -> &'static [&'static str] {
    match (a, b, c) {
        ("hinh", "chu", "nhat") => &["rect", "rectangle", "box", "draw"],
        ("dong", "thoi", "gian") => &["sequence", "timeline", "track"],
        ("kho", "giay", "in") => &["page", "size", "paper"],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sample_seeds() -> Vec<SubtoolSeed> {
        vec![
            SubtoolSeed {
                server_id: "photo".to_string(),
                subtool_id: "filter.gaussianBlur".to_string(),
                parent_tool: "photo__command_run".to_string(),
                batch_tool: Some("photo__command_batch".to_string()),
                kind: SubtoolKind::Command,
                category: "filter".to_string(),
                title: "Gaussian Blur".to_string(),
                description: "Apply Gaussian blur filter to active layer".to_string(),
                params_compact: "{radius:number}".to_string(),
                param_names: vec!["radius".to_string()],
                invocation_hint: "photo__command_run {id:\"filter.gaussianBlur\", params:{radius}}".to_string(),
                is_destructive: false,
            },
            SubtoolSeed {
                server_id: "photo".to_string(),
                subtool_id: "image.crop".to_string(),
                parent_tool: "photo__command_run".to_string(),
                batch_tool: Some("photo__command_batch".to_string()),
                kind: SubtoolKind::Command,
                category: "image".to_string(),
                title: "Crop Image".to_string(),
                description: "Crop raster canvas to rectangle bounds".to_string(),
                params_compact: "{x:number, y:number, width:number, height:number}".to_string(),
                param_names: vec!["x".into(), "y".into(), "width".into(), "height".into()],
                invocation_hint: "photo__command_run {id:\"image.crop\"}".to_string(),
                is_destructive: false,
            },
            SubtoolSeed {
                server_id: "pdf".to_string(),
                subtool_id: "doc_extract_vectors".to_string(),
                parent_tool: "pdf__tool_call".to_string(),
                batch_tool: None,
                kind: SubtoolKind::CompactTool,
                category: "vector".to_string(),
                title: "Extract Vectors".to_string(),
                description: "Extract vector paths and geometry from PDF page".to_string(),
                params_compact: "{path:string, page:int}".to_string(),
                param_names: vec!["path".into(), "page".into()],
                invocation_hint: "pdf__tool_call {name:\"doc_extract_vectors\", arguments:{...}}".to_string(),
                is_destructive: false,
            },
            SubtoolSeed {
                server_id: "grid".to_string(),
                subtool_id: "VLOOKUP".to_string(),
                parent_tool: "grid__evaluate_formula".to_string(),
                batch_tool: None,
                kind: SubtoolKind::Function,
                category: "lookup".to_string(),
                title: "VLOOKUP".to_string(),
                description: "Vertical lookup across table range".to_string(),
                params_compact: "(lookup_value, table_array, col_index, [range_lookup])".to_string(),
                param_names: vec!["lookup_value".into(), "table_array".into()],
                invocation_hint: "grid__evaluate_formula {formula:\"=VLOOKUP(...)\"}".to_string(),
                is_destructive: false,
            },
            SubtoolSeed {
                server_id: "grid".to_string(),
                subtool_id: "IMAGE".to_string(),
                parent_tool: "grid__evaluate_formula".to_string(),
                batch_tool: None,
                kind: SubtoolKind::Function,
                category: "web".to_string(),
                title: "IMAGE".to_string(),
                description: "Insert image from URL into spreadsheet cell".to_string(),
                params_compact: "(url)".to_string(),
                param_names: vec!["url".into()],
                invocation_hint: "grid__evaluate_formula {formula:\"=IMAGE(...)\"}".to_string(),
                is_destructive: false,
            },
            SubtoolSeed {
                server_id: "word".to_string(),
                subtool_id: "page.setMargins".to_string(),
                parent_tool: "word__execute".to_string(),
                batch_tool: Some("word__batch".to_string()),
                kind: SubtoolKind::Command,
                category: "page".to_string(),
                title: "Set Page Margins".to_string(),
                description: "Adjust document page margins top bottom left right".to_string(),
                params_compact: "{top:number, bottom:number, left:number, right:number}".to_string(),
                param_names: vec!["top".into(), "bottom".into(), "left".into(), "right".into()],
                invocation_hint: "word__execute {command:\"page.setMargins\"}".to_string(),
                is_destructive: false,
            },
        ]
    }

    #[test]
    fn subtool_index_bincode_roundtrip_and_vietnamese_search() {
        let index = SubtoolIndex::build_from_seeds(sample_seeds());
        assert_eq!(index.len(), 6);

        let tmp = TempDir::new().unwrap();
        let bin_path = tmp.path().join("subtools_index.bin");
        index.save_bincode(&bin_path).unwrap();

        let raw = fs::read(&bin_path).unwrap();
        assert_eq!(&raw[..8], SUBTOOL_INDEX_MAGIC);
        assert_eq!(
            u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]),
            SUBTOOL_INDEX_VERSION
        );

        let loaded = SubtoolIndex::load_bincode(&bin_path).unwrap();
        assert_eq!(loaded.len(), 6);

        // Global index offset mapping invariant: get(hit.index) resolves cleanly.
        let blur_hits = loaded.search(
            "làm mờ ảnh",
            &SubtoolSearchOptions {
                top_k: 4,
                ..Default::default()
            },
        );
        assert!(!blur_hits.is_empty());
        assert_eq!(blur_hits[0].subtool_id, "filter.gaussianBlur");
        assert_eq!(
            loaded.get(blur_hits[0].index).map(|e| e.subtool_id.as_str()),
            Some("filter.gaussianBlur")
        );

        // Vietnamese margin query without exact plural: "chỉnh lề trang" -> page.setMargins
        let margin_hits = loaded.search(
            "chỉnh lề trang",
            &SubtoolSearchOptions {
                top_k: 4,
                ..Default::default()
            },
        );
        assert!(!margin_hits.is_empty());
        assert_eq!(margin_hits[0].subtool_id, "page.setMargins");

        // Exact ID lookup & dotted prefix boost
        let exact_hits = loaded.search(
            "filter.gaussianBlur",
            &SubtoolSearchOptions {
                top_k: 3,
                ..Default::default()
            },
        );
        assert_eq!(exact_hits[0].subtool_id, "filter.gaussianBlur");

        let prefix_hits = loaded.search(
            "filter.",
            &SubtoolSearchOptions {
                top_k: 3,
                ..Default::default()
            },
        );
        assert_eq!(prefix_hits[0].subtool_id, "filter.gaussianBlur");

        // Command priority over Function when no formula cue is present ("image")
        let crop_hits = loaded.search(
            "image",
            &SubtoolSearchOptions {
                top_k: 3,
                ..Default::default()
            },
        );
        assert_eq!(crop_hits[0].subtool_id, "image.crop");
        assert_eq!(crop_hits[0].kind, SubtoolKind::Command);

        // Function wins when formula/function cue appears ("hàm vlookup excel")
        let fn_hits = loaded.search(
            "hàm vlookup excel",
            &SubtoolSearchOptions {
                top_k: 3,
                ..Default::default()
            },
        );
        assert_eq!(fn_hits[0].subtool_id, "VLOOKUP");
        assert_eq!(fn_hits[0].kind, SubtoolKind::Function);

        // Prompt block formatting strictly respects max_chars
        let block = format_relevant_subtools_block(&blur_hits, 240);
        assert!(block.starts_with("<relevant_subtools>"));
        assert!(block.ends_with("</relevant_subtools>"));
        assert!(block.chars().count() <= 240);
        assert!(block.len() <= 240);
    }

    #[test]
    fn inferred_domain_affinity_prevents_cross_app_subtool_crosstalk() {
        let index = bundled_craft_subtools().unwrap();
        assert_eq!(index.len(), 9638);
        assert!(index.iter().all(|e| e.domain.is_some() && !e.subdomain.is_empty()));
        assert_eq!(encode_opt_domain(Some(AppDomain::WebResearch)), 13);
        assert_eq!(encode_opt_domain(Some(AppDomain::Effect)), 14);
        assert_eq!(decode_opt_domain(14).unwrap(), Some(AppDomain::Effect));

        let cases = [
            ("Create a CAD drawing and export to DXF", "cad"),
            (
                "Draft a formal business contract letter with headings and export to docx",
                "word",
            ),
            (
                "Tạo sổ tay ghi chú mới trong NoteCraft và tìm kiếm nội dung ghi chú",
                "note",
            ),
            (
                "Ghi chú biên bản cuộc họp dự án vào sổ tay theo từng mục và tìm kiếm lại",
                "note",
            ),
            (
                "Create a PowerPoint presentation slide deck with a title slide and bar chart",
                "deck",
            ),
            (
                "Làm bộ slide giới thiệu sản phẩm mới có biểu đồ cột và bảng so sánh",
                "deck",
            ),
            (
                "Nối 2 tài liệu PDF lại thành một file rồi đánh dấu bản mật và tách từng trang",
                "pdf",
            ),
            ("Chỉnh sửa ảnh trong PhotoCraft và xuất PNG", "photo"),
        ];

        for (query, expected_server) in cases {
            let hits = index.search(
                query,
                &SubtoolSearchOptions {
                    top_k: 5,
                    domain: None,
                    strict_domain_filter: false,
                    ..Default::default()
                },
            );
            assert!(!hits.is_empty(), "expected subtool hits for `{query}`");
            assert_eq!(
                hits[0].server_id, expected_server,
                "expected Top-1 subtool from `{expected_server}` for `{query}`, got {:?}",
                hits.iter()
                    .map(|h| (&h.server_id, &h.subtool_id, h.score))
                    .collect::<Vec<_>>()
            );
            assert_eq!(
                index.get(hits[0].index).map(|e| e.subtool_id.as_str()),
                Some(hits[0].subtool_id.as_str())
            );
        }
    }

    #[test]
    fn sharded_save_load_prunes_stale_files_and_supports_v1_v2_migration() {
        let mut seeds = sample_seeds();
        seeds.push(SubtoolSeed {
            server_id: "jira".to_string(),
            subtool_id: "issue.create".to_string(),
            parent_tool: "jira__create_issue".to_string(),
            batch_tool: None,
            kind: SubtoolKind::Command,
            category: "issues".to_string(),
            title: "Create Jira Issue".to_string(),
            description: "Create a new Jira issue in a project".to_string(),
            params_compact: "{project:string, summary:string}".to_string(),
            param_names: vec!["project".into(), "summary".into()],
            invocation_hint: "jira__create_issue {project, summary}".to_string(),
            is_destructive: false,
        });

        let index = SubtoolIndex::build_from_seeds(seeds);
        assert_eq!(index.len(), 7);
        assert!(index.custom_shards().contains_key("jira"));
        assert_eq!(index.get(6).map(|e| e.subdomain.as_str()), Some("general"));

        let tmp = TempDir::new().unwrap();
        let sharded_dir = tmp.path().join("subtools");
        fs::create_dir_all(&sharded_dir).unwrap();
        fs::write(sharded_dir.join("stale_old.bin"), b"stale").unwrap();
        fs::write(sharded_dir.join("notes.txt"), b"keep non-bin").unwrap();

        index.save_sharded(&sharded_dir).unwrap();
        assert!(!sharded_dir.join("stale_old.bin").exists());
        assert!(sharded_dir.join("notes.txt").exists());
        assert!(sharded_dir.join("manifest.bin").is_file());
        assert!(sharded_dir.join("photo.bin").is_file());
        assert!(sharded_dir.join("custom_jira.bin").is_file());

        // Partial domain load loads only requested domain shards.
        let photo_only = SubtoolIndex::load_sharded_for_domains(&sharded_dir, &[AppDomain::Photo]).unwrap();
        assert_eq!(photo_only.len(), 2);
        assert_eq!(photo_only.shards().len(), 1);
        assert!(photo_only.shards().contains_key(&AppDomain::Photo));

        // Full sharded load restores all 7 entries including custom shard.
        let full_sharded = SubtoolIndex::load_sharded(&sharded_dir).unwrap();
        assert_eq!(full_sharded.len(), 7);
        for i in 0..full_sharded.len() {
            assert_eq!(full_sharded.get(i).unwrap().subtool_id, index.get(i).unwrap().subtool_id);
        }

        // Re-saving with fewer domains prunes removed shard `.bin` files.
        photo_only.save_sharded(&sharded_dir).unwrap();
        assert!(sharded_dir.join("photo.bin").is_file());
        assert!(!sharded_dir.join("word.bin").exists());
        assert!(!sharded_dir.join("custom_jira.bin").exists());

        // Frozen v1 migration roundtrip.
        let v1_entries: Vec<SubtoolEntryV1> = index
            .iter()
            .map(|e| SubtoolEntryV1 {
                server_id: e.server_id.clone(),
                domain: e.domain,
                subtool_id: e.subtool_id.clone(),
                parent_tool: e.parent_tool.clone(),
                batch_tool: e.batch_tool.clone(),
                kind: e.kind,
                category: e.category.clone(),
                title: e.title.clone(),
                description: e.description.clone(),
                params_compact: e.params_compact.clone(),
                param_names: e.param_names.clone(),
                invocation_hint: e.invocation_hint.clone(),
                is_destructive: e.is_destructive,
            })
            .collect();
        let v1_doc_lens = vec![10.0; v1_entries.len()];
        let v1 = SubtoolIndexV1 {
            entries: v1_entries,
            by_domain: HashMap::new(),
            by_server: HashMap::new(),
            by_exact_id: HashMap::new(),
            postings: HashMap::new(),
            idf: HashMap::new(),
            doc_lens: v1_doc_lens,
            avg_doc_len: 10.0,
        };
        let v1_path = tmp.path().join("v1.bin");
        let v1_payload = bincode::serialize(&v1).unwrap();
        atomic_write_with_header(&v1_path, SUBTOOL_INDEX_MAGIC, 1, &v1_payload).unwrap();
        let loaded_v1 = SubtoolIndex::load_bincode(&v1_path).unwrap();
        assert_eq!(loaded_v1.len(), 7);
        assert!(loaded_v1.iter().all(|e| !e.subdomain.is_empty()));

        // Legacy v2 migration roundtrip (monolithic EAASUBT\0 v2 stream without subdomain).
        let mut v2_buf = Vec::new();
        v2_buf.extend_from_slice(&10.0_f32.to_le_bytes()); // avg_doc_len
        v2_buf.extend_from_slice(&1_u32.to_le_bytes()); // entry_count = 1
        write_str_bin(&mut v2_buf, "photo");
        v2_buf.push(encode_opt_domain(Some(AppDomain::Photo)));
        write_str_bin(&mut v2_buf, "filter.gaussianBlur");
        write_str_bin(&mut v2_buf, "photo__command_run");
        write_opt_str_bin(&mut v2_buf, Some("photo__command_batch"));
        v2_buf.push(encode_subtool_kind(SubtoolKind::Command));
        write_str_bin(&mut v2_buf, "filter");
        write_str_bin(&mut v2_buf, "Gaussian Blur");
        write_str_bin(&mut v2_buf, "Blur active layer");
        write_str_bin(&mut v2_buf, "{radius:number}");
        write_str_bin(&mut v2_buf, "photo__command_run");
        v2_buf.push(0); // is_destructive
        v2_buf.extend_from_slice(&1_u32.to_le_bytes()); // exact_count
        v2_buf.extend_from_slice(&fnv1a_ascii_lower("filter.gaussianBlur").to_le_bytes());
        v2_buf.extend_from_slice(&0_u32.to_le_bytes());
        v2_buf.extend_from_slice(&1_u32.to_le_bytes()); // doc_lens_count
        v2_buf.extend_from_slice(&10.0_f32.to_le_bytes());
        let v2_path = tmp.path().join("v2.bin");
        atomic_write_with_header(&v2_path, SUBTOOL_INDEX_MAGIC, 2, &v2_buf).unwrap();
        let loaded_v2 = SubtoolIndex::load_bincode(&v2_path).unwrap();
        assert_eq!(loaded_v2.len(), 1);
        assert_eq!(loaded_v2.get(0).unwrap().subdomain, "filters_effects");
    }

    #[test]
    fn multi_domain_subdomain_filtering_and_snapshot_for_servers() {
        let index = bundled_craft_subtools().unwrap();

        // Multi-domain search restricts strictly to requested domains.
        let multi_hits = index.search(
            "table",
            &SubtoolSearchOptions {
                top_k: 12,
                domains: vec![AppDomain::Word, AppDomain::Excel],
                strict_domain_filter: true,
                ..Default::default()
            },
        );
        assert!(!multi_hits.is_empty());
        assert!(multi_hits
            .iter()
            .all(|h| matches!(h.domain, Some(AppDomain::Word | AppDomain::Excel))));

        // Subdomain filter & browse_subdomain & list_subdomains.
        let subs = index.list_subdomains(Some(AppDomain::Excel), &[]);
        assert_eq!(subs.len(), 9);
        let lookup_hits = index.browse_subdomain(
            Some(AppDomain::Excel),
            "formulas_lookup_text_logic",
            &[],
            10,
        );
        assert_eq!(lookup_hits.len(), 10);
        assert!(lookup_hits
            .iter()
            .all(|h| h.subdomain == "formulas_lookup_text_logic"));

        // Solid now ships 1,211 bundled subtools; strict filtering returns only Solid entries.
        let solid_hits = index.search(
            "extrude",
            &SubtoolSearchOptions {
                top_k: 6,
                domain: Some(AppDomain::Solid),
                strict_domain_filter: true,
                ..Default::default()
            },
        );
        assert!(!solid_hits.is_empty(), "expected Solid subtool hits for `extrude`");
        assert!(solid_hits
            .iter()
            .all(|h| h.domain == Some(AppDomain::Solid) && h.server_id == "solid"));

        // Strict empty domain (WebResearch has 0 bundled entries) leaks 0 items.
        let empty_domain_hits = index.search(
            "search",
            &SubtoolSearchOptions {
                top_k: 6,
                domain: Some(AppDomain::WebResearch),
                strict_domain_filter: true,
                ..Default::default()
            },
        );
        assert!(empty_domain_hits.is_empty());

        // snapshot_for_servers shares Arc<SubtoolDomainShard> pointers and isolates servers.
        let snap = index.snapshot_for_servers(&["word", "pdf"]);
        assert_eq!(snap.len(), 686 + 462);
        assert_eq!(snap.shards().len(), 2);
        assert!(Arc::ptr_eq(
            snap.shard_for_domain(AppDomain::Word).unwrap(),
            index.shard_for_domain(AppDomain::Word).unwrap()
        ));
    }
}
