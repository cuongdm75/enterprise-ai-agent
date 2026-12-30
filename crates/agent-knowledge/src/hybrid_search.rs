//! Phase 3 Hybrid Search Engine (`chunks_fts` BM25 + `chunks_vec` Cosine KNN fused via RRF),
//! Stage 2 deterministic cross-signal reranking, Stage 3 post-rerank MMR deduplication, and
//! prompt-budgeted context formatting.
//!
//! Designed for sub-30ms retrieval latency over 10,000+ chunks in `eaa_knowledge.db`,
//! supporting exact codes/form IDs/numbers, Vietnamese diacritic-folded + raw queries,
//! workspace partitioning, bounded LRU vector caching, and rich citation metadata.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use llm_gateway::{EmbeddingMode, EmbeddingService, LocalFallbackEmbedder};
use rusqlite::{Connection, params, types::Value as SqlValue};
use serde::{Deserialize, Serialize};

use crate::{
    DEFAULT_MAX_CHUNKS_PER_DOC, DEFAULT_RAG_MAX_CHARS, KnowledgeError, KnowledgeStore, Result,
    fold_vi_ascii, normalize_vec_nonzero, trim_chunk_overlap, truncate_chars_clean,
};

pub const DEFAULT_RRF_K: f64 = 60.0;
pub const DEFAULT_CANDIDATE_MULTIPLIER: usize = 4;
/// Default minimum cosine similarity threshold for semantic (API/neural) embedders.
pub const DEFAULT_MIN_VEC_SIM_SEMANTIC: f32 = 0.25;
/// Default minimum cosine similarity threshold for local hash-n-gram fallback embedders.
pub const DEFAULT_MIN_VEC_SIM_FALLBACK: f32 = 0.16;
/// Stricter minimum cosine similarity threshold when FTS5 returns zero lexical hits
/// for a non-empty lexical query, preventing local hash-n-gram noise from returning
/// unrelated filler documents for deleted/absent markers.
pub const DEFAULT_MIN_VEC_SIM_FALLBACK_NO_FTS: f32 = 0.24;
/// Default minimum RRF score cutoff (scales safely when `min_rrf_score` is `None`).
pub const DEFAULT_MIN_RRF_SCORE: f64 = 0.008;
/// Default MMR trade-off parameter balancing relevance vs diversity.
pub const DEFAULT_MMR_LAMBDA: f32 = 0.7;
/// Maximum number of primary high-signal terms emitted by `build_hybrid_fts_query`.
pub const MAX_HYBRID_FTS_TERMS: usize = 10;
/// Maximum number of workspaces held in RAM by `HybridSearchEngine::vec_cache`.
pub const MAX_CACHED_WORKSPACES: usize = 16;
/// Default byte budget for `HybridSearchEngine::vec_cache` (48 MiB).
pub const DEFAULT_VEC_CACHE_MAX_BYTES: usize = 48 * 1024 * 1024;
/// Default idle TTL before cached workspace vector snapshots are evicted (15 minutes).
pub const DEFAULT_VEC_CACHE_IDLE_TTL: Duration = Duration::from_secs(15 * 60);

/// Top-K hybrid search result with full document & structural citation metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HybridCitationHit {
    pub chunk_id: i64,
    pub chunk_uid: String,
    pub doc_id: String,
    pub workspace_id: String,
    pub file_path: String,
    pub file_name: String,
    pub app_source: String,
    pub structural_path: String,
    pub heading: String,
    pub content: String,
    pub tag: String,
    pub rrf_score: f64,
    /// 1-based rank in the FTS5 BM25 candidate list (`None` if matched only by vector KNN).
    pub fts_rank: Option<usize>,
    /// 1-based rank in the `sqlite-vec` Cosine KNN candidate list (`None` if matched only by FTS5).
    pub vec_rank: Option<usize>,
    #[serde(default = "crate::default_source_type")]
    pub source_type: String,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
}

impl HybridCitationHit {
    /// Formats a human-readable citation (`<file_name> > <structural_path>`).
    pub fn citation(&self) -> String {
        if self.structural_path.trim().is_empty() {
            format!("{} > {}", self.file_name, self.heading)
        } else {
            format!("{} > {}", self.file_name, self.structural_path)
        }
    }
}

/// Prompt-budgeted hybrid search output containing selected hits, formatted citation blocks,
/// and ordered unique citation labels.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BudgetedHybridContext {
    pub hits: Vec<HybridCitationHit>,
    pub formatted_context: String,
    pub citations: Vec<String>,
}

fn default_mmr_lambda() -> Option<f32> {
    Some(DEFAULT_MMR_LAMBDA)
}

/// Query configuration for [`HybridSearchEngine`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HybridSearchOptions {
    pub workspace_id: Option<String>,
    pub tag_filter: Option<String>,
    pub top_k: usize,
    pub rrf_k: f64,
    pub candidate_multiplier: usize,
    /// Optional minimum cosine similarity cutoff for vector KNN candidates.
    /// When `None`, defaults to `DEFAULT_MIN_VEC_SIM_SEMANTIC` (0.25) for semantic embedders
    /// and `DEFAULT_MIN_VEC_SIM_FALLBACK` (0.16, raised to `DEFAULT_MIN_VEC_SIM_FALLBACK_NO_FTS`
    /// 0.24 when FTS5 returns zero hits) for local hash fallback embedders.
    #[serde(default)]
    pub min_vec_sim: Option<f32>,
    /// Optional minimum RRF score cutoff. When `None`, uses a small adaptive cutoff based on `rrf_k`.
    #[serde(default)]
    pub min_rrf_score: Option<f64>,
    #[serde(default)]
    pub source_type_filter: Option<String>,
    #[serde(default)]
    pub doc_id_filter: Option<String>,
    #[serde(default)]
    pub exclude_workspaces: Vec<String>,
    /// Post-rerank MMR diversity parameter (`0.0` = max diversity, `1.0` = pure relevance).
    /// Defaults to `Some(0.7)`.
    #[serde(default = "default_mmr_lambda")]
    pub mmr_lambda: Option<f32>,
    /// Optional per-document chunk cap applied during MMR selection / budgeted packing.
    #[serde(default)]
    pub max_chunks_per_doc: Option<usize>,
}

impl Default for HybridSearchOptions {
    fn default() -> Self {
        Self {
            workspace_id: None,
            tag_filter: None,
            top_k: 10,
            rrf_k: DEFAULT_RRF_K,
            candidate_multiplier: DEFAULT_CANDIDATE_MULTIPLIER,
            min_vec_sim: None,
            min_rrf_score: None,
            source_type_filter: None,
            doc_id_filter: None,
            exclude_workspaces: Vec::new(),
            mmr_lambda: Some(DEFAULT_MMR_LAMBDA),
            max_chunks_per_doc: None,
        }
    }
}

impl HybridSearchOptions {
    pub fn new(top_k: usize) -> Self {
        Self {
            top_k,
            ..Default::default()
        }
    }

    pub fn with_workspace(mut self, workspace_id: impl Into<String>) -> Self {
        self.workspace_id = Some(workspace_id.into());
        self
    }

    pub fn with_tag(mut self, tag: impl Into<String>) -> Self {
        self.tag_filter = Some(tag.into());
        self
    }

    pub fn with_min_vec_sim(mut self, min_vec_sim: f32) -> Self {
        self.min_vec_sim = Some(min_vec_sim);
        self
    }

    pub fn with_min_rrf_score(mut self, min_rrf_score: f64) -> Self {
        self.min_rrf_score = Some(min_rrf_score);
        self
    }

    pub fn with_source_type(mut self, source_type: impl Into<String>) -> Self {
        self.source_type_filter = Some(source_type.into());
        self
    }

    pub fn with_doc_id(mut self, doc_id: impl Into<String>) -> Self {
        self.doc_id_filter = Some(doc_id.into());
        self
    }

    pub fn with_exclude_workspaces(mut self, workspaces: Vec<String>) -> Self {
        self.exclude_workspaces = workspaces;
        self
    }

    pub fn with_mmr_lambda(mut self, lambda: f32) -> Self {
        self.mmr_lambda = Some(lambda);
        self
    }

    pub fn with_max_chunks_per_doc(mut self, max_chunks: usize) -> Self {
        self.max_chunks_per_doc = Some(max_chunks);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WorkspaceVecFingerprint {
    mutation_epoch: u64,
    data_version: i64,
    chunk_count: i64,
    max_chunk_id: i64,
    max_doc_updated_at: String,
}

struct CachedWorkspaceVec {
    fingerprint: WorkspaceVecFingerprint,
    snapshot: Arc<WorkspaceVecSnapshot>,
    last_used: AtomicU64,
    last_used_ms: AtomicU64,
}

struct WorkspaceVecSnapshot {
    dim: usize,
    chunk_ids: Vec<i64>,
    doc_ids: Vec<String>,
    tags: Vec<String>,
    source_types: Vec<String>,
    expires_at: Vec<Option<String>>,
    chunk_pos_by_id: HashMap<i64, usize>,
    /// Contiguous row-major L2-normalized embeddings (`chunk_ids.len() * dim`) loaded from `chunks_vec`.
    flat_embeddings: Vec<f32>,
    /// Approximate heap footprint in bytes (embeddings + metadata strings/vectors + index map).
    estimated_bytes: usize,
}

fn estimate_snapshot_bytes(
    chunk_ids: &[i64],
    doc_ids: &[String],
    tags: &[String],
    source_types: &[String],
    expires_at: &[Option<String>],
    chunk_pos_by_id: &HashMap<i64, usize>,
    flat_embeddings: &[f32],
) -> usize {
    use std::mem::size_of;
    let emb_bytes = flat_embeddings.len().saturating_mul(size_of::<f32>());
    let ids_bytes = chunk_ids.len().saturating_mul(size_of::<i64>());
    let str_vec_bytes = |items: &[String]| -> usize {
        items
            .iter()
            .fold(items.len().saturating_mul(size_of::<String>()), |acc, s| {
                acc.saturating_add(s.capacity())
            })
    };
    let opt_str_bytes = expires_at.iter().fold(
        expires_at.len().saturating_mul(size_of::<Option<String>>()),
        |acc, opt| acc.saturating_add(opt.as_ref().map_or(0, String::capacity)),
    );
    let map_bytes = chunk_pos_by_id
        .capacity()
        .saturating_mul(size_of::<i64>() + size_of::<usize>() + 1);
    emb_bytes
        .saturating_add(ids_bytes)
        .saturating_add(str_vec_bytes(doc_ids))
        .saturating_add(str_vec_bytes(tags))
        .saturating_add(str_vec_bytes(source_types))
        .saturating_add(opt_str_bytes)
        .saturating_add(map_bytes)
}

/// Hybrid FTS5 BM25 + `sqlite-vec` Cosine KNN search engine fused with Reciprocal Rank Fusion (RRF),
/// deterministic cross-signal reranking, and post-rerank MMR deduplication.
#[derive(Clone)]
pub struct HybridSearchEngine {
    store: KnowledgeStore,
    /// Byte-weighted, idle-TTL LRU, coherency-checked per-workspace vector cache hydrated from `chunks_vec`
    /// (invalidated automatically via SQLite `data_version`, chunk count/max-id, and doc timestamp).
    vec_cache: Arc<RwLock<HashMap<String, CachedWorkspaceVec>>>,
    lru_clock: Arc<AtomicU64>,
    cache_origin: Instant,
    max_cache_bytes: usize,
    cache_idle_ttl: Duration,
}

impl HybridSearchEngine {
    pub fn new(store: KnowledgeStore) -> Self {
        Self {
            store,
            vec_cache: Arc::new(RwLock::new(HashMap::new())),
            lru_clock: Arc::new(AtomicU64::new(1)),
            cache_origin: Instant::now(),
            max_cache_bytes: DEFAULT_VEC_CACHE_MAX_BYTES,
            cache_idle_ttl: DEFAULT_VEC_CACHE_IDLE_TTL,
        }
    }

    /// Configures the byte budget and idle TTL for the per-workspace vector cache.
    pub fn with_cache_limits(mut self, max_bytes: usize, idle_ttl: Duration) -> Self {
        self.max_cache_bytes = max_bytes;
        self.cache_idle_ttl = idle_ttl;
        self
    }

    /// Returns the total estimated heap bytes currently retained by `vec_cache`.
    pub fn cached_vec_bytes(&self) -> usize {
        self.vec_cache
            .read()
            .map(|guard| {
                guard
                    .values()
                    .fold(0usize, |acc, c| acc.saturating_add(c.snapshot.estimated_bytes))
            })
            .unwrap_or(0)
    }

    /// Returns the number of workspaces currently held in `vec_cache`.
    pub fn cached_workspace_count(&self) -> usize {
        self.vec_cache.read().map(|g| g.len()).unwrap_or(0)
    }

    /// Drops all cached workspace vector snapshots immediately.
    pub fn evict_vec_cache(&self) {
        if let Ok(mut guard) = self.vec_cache.write() {
            guard.clear();
            guard.shrink_to_fit();
        }
    }

    /// Evicts any cached workspace vector snapshot idle for at least `cache_idle_ttl`.
    pub fn evict_idle_vec_cache(&self) -> usize {
        if self.cache_idle_ttl.is_zero() {
            return 0;
        }
        let now_ms = self.now_monotonic_ms();
        let ttl_ms = self.cache_idle_ttl.as_millis() as u64;
        if let Ok(mut guard) = self.vec_cache.write() {
            let before = guard.len();
            guard.retain(|_, v| {
                let last = v.last_used_ms.load(Ordering::Relaxed);
                now_ms.saturating_sub(last) < ttl_ms
            });
            return before.saturating_sub(guard.len());
        }
        0
    }

    pub fn store(&self) -> &KnowledgeStore {
        &self.store
    }

    fn next_lru_tick(&self) -> u64 {
        self.lru_clock.fetch_add(1, Ordering::Relaxed)
    }

    fn now_monotonic_ms(&self) -> u64 {
        self.cache_origin.elapsed().as_millis() as u64
    }

    /// Executes Hybrid RRF search using `llm_gateway::EmbeddingService` to embed the query.
    pub async fn search_with_embedder(
        &self,
        query: &str,
        options: &HybridSearchOptions,
        embedder: &EmbeddingService,
    ) -> Result<Vec<HybridCitationHit>> {
        if query.trim().is_empty() || options.top_k == 0 {
            return Ok(Vec::new());
        }
        let mut q_vec = embedder
            .embed_one(query.to_string())
            .await
            .map_err(|e| KnowledgeError::Embedding(e.to_string()))?;
        normalize_vec_nonzero(&mut q_vec, self.store.embedder_dim());
        let default_min_sim = match embedder.mode() {
            EmbeddingMode::LocalOnly => DEFAULT_MIN_VEC_SIM_FALLBACK,
            EmbeddingMode::ApiOnly | EmbeddingMode::ApiWithFallback => DEFAULT_MIN_VEC_SIM_SEMANTIC,
        };
        let engine = self.clone();
        let query_owned = query.to_string();
        let options_owned = options.clone();
        tokio::task::spawn_blocking(move || {
            engine.search_with_vector_inner(&query_owned, &q_vec, &options_owned, default_min_sim)
        })
        .await
        .map_err(|e| KnowledgeError::Embedding(format!("hybrid search task join failed: {e}")))?
    }

    /// Executes Hybrid RRF search synchronously using `llm_gateway::LocalFallbackEmbedder`
    /// matching the store's embedding dimension.
    pub fn search(
        &self,
        query: &str,
        options: &HybridSearchOptions,
    ) -> Result<Vec<HybridCitationHit>> {
        if query.trim().is_empty() || options.top_k == 0 {
            return Ok(Vec::new());
        }
        let local = LocalFallbackEmbedder::with_dim(self.store.embedder_dim());
        let mut q_vec = local.embed_one(query);
        normalize_vec_nonzero(&mut q_vec, self.store.embedder_dim());
        self.search_with_vector_inner(query, &q_vec, options, DEFAULT_MIN_VEC_SIM_FALLBACK)
    }

    /// Executes Hybrid RRF search with a pre-computed query vector (ideal for low-latency
    /// benchmarks or callers caching query embeddings).
    pub fn search_with_vector(
        &self,
        query: &str,
        query_vec: &[f32],
        options: &HybridSearchOptions,
    ) -> Result<Vec<HybridCitationHit>> {
        self.search_with_vector_inner(query, query_vec, options, DEFAULT_MIN_VEC_SIM_FALLBACK)
    }

    /// Runs hybrid search + rerank + MMR and packs hits into a prompt-safe character budget,
    /// enforcing per-document chunk caps, trimming overlapping adjacent boundaries, and
    /// formatting `[Citation: {file_name} > {structural_path}]\n{content}\n\n`.
    pub fn search_with_budget(
        &self,
        query: &str,
        opts: &HybridSearchOptions,
        max_chars: usize,
    ) -> Result<BudgetedHybridContext> {
        if query.trim().is_empty() || opts.top_k == 0 {
            return Ok(BudgetedHybridContext {
                hits: Vec::new(),
                formatted_context: String::new(),
                citations: Vec::new(),
            });
        }
        let budget = if max_chars == 0 {
            DEFAULT_RAG_MAX_CHARS
        } else {
            max_chars
        };
        let max_per_doc = opts
            .max_chunks_per_doc
            .unwrap_or(DEFAULT_MAX_CHUNKS_PER_DOC)
            .max(1);

        let mut fetch_opts = opts.clone();
        fetch_opts.top_k = opts.top_k.saturating_mul(2).max(opts.top_k);
        fetch_opts.max_chunks_per_doc = Some(max_per_doc);

        let candidates = self.search(query, &fetch_opts)?;

        let mut selected: Vec<HybridCitationHit> = Vec::with_capacity(opts.top_k.min(candidates.len()));
        let mut per_doc_counts: HashMap<String, usize> = HashMap::new();
        let mut citations: Vec<String> = Vec::new();
        let mut seen_citations: HashSet<String> = HashSet::new();
        let mut formatted_context = String::new();
        let mut used_chars = 0usize;

        for mut hit in candidates {
            if selected.len() >= opts.top_k {
                break;
            }
            let doc_count = per_doc_counts.get(&hit.doc_id).copied().unwrap_or(0);
            if doc_count >= max_per_doc {
                continue;
            }

            if doc_count > 0 {
                let mut trimmed = hit.content.clone();
                for prev in selected.iter().filter(|p| p.doc_id == hit.doc_id) {
                    trimmed = trim_chunk_overlap(&prev.content, &trimmed);
                    if trimmed.is_empty() {
                        break;
                    }
                }
                if trimmed.is_empty() {
                    continue;
                }
                hit.content = trimmed;
            }

            let citation_label = hit.citation();
            let header = format!("[Citation: {citation_label}]\n");
            let block = format!("{header}{}\n\n", hit.content);
            let block_chars = block.chars().count();

            if used_chars + block_chars <= budget {
                used_chars += block_chars;
                formatted_context.push_str(&block);
                *per_doc_counts.entry(hit.doc_id.clone()).or_insert(0) += 1;
                if seen_citations.insert(citation_label.clone()) {
                    citations.push(citation_label);
                }
                selected.push(hit);
            } else if selected.is_empty() {
                let header_chars = header.chars().count();
                let keep = budget.saturating_sub(header_chars + 2).max(16);
                let truncated_content = truncate_chars_clean(&hit.content, keep);
                hit.content = truncated_content;
                let truncated_block = format!("{header}{}\n\n", hit.content);
                formatted_context.push_str(&truncated_block);
                *per_doc_counts.entry(hit.doc_id.clone()).or_insert(0) += 1;
                if seen_citations.insert(citation_label.clone()) {
                    citations.push(citation_label);
                }
                selected.push(hit);
                break;
            } else {
                break;
            }
        }

        Ok(BudgetedHybridContext {
            hits: selected,
            formatted_context,
            citations,
        })
    }

    fn search_with_vector_inner(
        &self,
        query: &str,
        query_vec: &[f32],
        options: &HybridSearchOptions,
        default_min_vec_sim: f32,
    ) -> Result<Vec<HybridCitationHit>> {
        if query.trim().is_empty() || options.top_k == 0 {
            return Ok(Vec::new());
        }
        if query_vec.len() != self.store.embedder_dim() {
            return Err(KnowledgeError::InvalidEmbedDim(query_vec.len()));
        }

        let tag_opt = options
            .tag_filter
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("ALL"));
        let ws_opt = options
            .workspace_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let source_type_opt = options
            .source_type_filter
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("ALL"));
        let doc_id_opt = options
            .doc_id_filter
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let excluded_ws: HashSet<String> = options
            .exclude_workspaces
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        if let Some(ws) = ws_opt
            && excluded_ws.contains(ws)
        {
            return Ok(Vec::new());
        }

        let fts_query = build_hybrid_fts_query(query);
        let mut normalized_q = query_vec.to_vec();
        normalize_vec_nonzero(&mut normalized_q, self.store.embedder_dim());
        let candidate_k = (options.top_k * options.candidate_multiplier.max(2)).max(24);
        let rrf_k = if options.rrf_k.is_finite() && options.rrf_k > 0.0 {
            options.rrf_k
        } else {
            DEFAULT_RRF_K
        };
        let min_vec_sim = options
            .min_vec_sim
            .filter(|v| v.is_finite())
            .unwrap_or(default_min_vec_sim);
        let min_rrf_score = options
            .min_rrf_score
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or_else(|| DEFAULT_MIN_RRF_SCORE.min(1.0 / (rrf_k + candidate_k as f64)));

        let now = chrono::Utc::now().to_rfc3339();
        let dim = self.store.embedder_dim();

        // Phase 1 (short DB lock): fetch FTS5 candidates, target workspaces, and coherency stamps.
        let (fts_ranks, target_workspaces, mutation_epoch, data_version) =
            self.store.with_conn(|conn| {
                let mut fts_ranks: HashMap<i64, usize> = HashMap::with_capacity(candidate_k);
                if !fts_query.is_empty() {
                    run_fts_candidates(
                        conn,
                        &fts_query,
                        ws_opt,
                        tag_opt,
                        source_type_opt,
                        doc_id_opt,
                        &excluded_ws,
                        &now,
                        candidate_k,
                        &mut fts_ranks,
                    )?;
                }

                let target_workspaces: Vec<String> = if let Some(ws) = ws_opt {
                    vec![ws.to_string()]
                } else {
                    let mut ws_stmt = conn.prepare_cached("SELECT id FROM workspaces")?;
                    ws_stmt
                        .query_map([], |r| r.get::<_, String>(0))?
                        .filter_map(|r| r.ok())
                        .filter(|ws| !excluded_ws.contains(ws))
                        .collect()
                };

                let mutation_epoch = self.store.mutation_epoch();
                let data_version: i64 =
                    conn.query_row("PRAGMA data_version", [], |r| r.get(0))?;
                Ok((fts_ranks, target_workspaces, mutation_epoch, data_version))
            })?;

        // Phase 2: score one workspace at a time (releasing DB lock before cosine scan and dropping
        // each Arc<WorkspaceVecSnapshot> immediately afterward) so cross-workspace search never
        // pins multiple oversized uncached workspaces simultaneously.
        // When FTS5 returns zero lexical hits for a non-empty lexical query (e.g., querying a
        // deleted unique marker), enforce a stricter vector similarity floor unless the caller
        // explicitly provided `options.min_vec_sim`.
        let effective_min_vec_sim = if options.min_vec_sim.is_none()
            && fts_ranks.is_empty()
            && !fts_query.is_empty()
        {
            min_vec_sim.max(DEFAULT_MIN_VEC_SIM_FALLBACK_NO_FTS)
        } else {
            min_vec_sim
        };

        let mut all_scored: Vec<(i64, f32)> =
            Vec::with_capacity(candidate_k * target_workspaces.len().max(1));
        let mut candidate_vecs: HashMap<i64, Vec<f32>> = HashMap::new();
        let mut ws_scored: Vec<(i64, f32)> = Vec::with_capacity(candidate_k);

        for ws in &target_workspaces {
            let snapshot = self.store.with_conn(|conn| {
                self.get_or_load_workspace_vectors(conn, ws, dim, mutation_epoch, data_version)
            })?;
            if snapshot.chunk_ids.is_empty() {
                continue;
            }
            ws_scored.clear();
            score_workspace_topk(
                &snapshot,
                &normalized_q,
                tag_opt,
                source_type_opt,
                doc_id_opt,
                &now,
                candidate_k,
                effective_min_vec_sim,
                &mut ws_scored,
            );
            for &(chunk_id, _) in &ws_scored {
                if let Some(&pos) = snapshot.chunk_pos_by_id.get(&chunk_id) {
                    let start = pos * snapshot.dim;
                    if let Some(slice) = snapshot.flat_embeddings.get(start..start + snapshot.dim) {
                        candidate_vecs
                            .entry(chunk_id)
                            .or_insert_with(|| slice.to_vec());
                    }
                }
            }
            for &fts_id in fts_ranks.keys() {
                if !candidate_vecs.contains_key(&fts_id)
                    && let Some(&pos) = snapshot.chunk_pos_by_id.get(&fts_id)
                {
                    let start = pos * snapshot.dim;
                    if let Some(slice) = snapshot.flat_embeddings.get(start..start + snapshot.dim) {
                        candidate_vecs.insert(fts_id, slice.to_vec());
                    }
                }
            }
            all_scored.extend_from_slice(&ws_scored);
            drop(snapshot);
        }

        all_scored.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });
        all_scored.truncate(candidate_k);

        let mut vec_ranks: HashMap<i64, usize> = HashMap::with_capacity(all_scored.len());
        for (idx, (chunk_id, _)) in all_scored.into_iter().enumerate() {
            vec_ranks.entry(chunk_id).or_insert(idx + 1);
        }

        if fts_ranks.is_empty() && vec_ranks.is_empty() {
            return Ok(Vec::new());
        }

        let mut candidate_ids: Vec<i64> = Vec::with_capacity(fts_ranks.len() + vec_ranks.len());
        for &id in fts_ranks.keys() {
            candidate_ids.push(id);
        }
        for &id in vec_ranks.keys() {
            if !fts_ranks.contains_key(&id) {
                candidate_ids.push(id);
            }
        }

        let mut scored: Vec<(i64, f64, Option<usize>, Option<usize>)> =
            Vec::with_capacity(candidate_ids.len());
        for chunk_id in candidate_ids {
            let f_rank = fts_ranks.get(&chunk_id).copied();
            let v_rank = vec_ranks.get(&chunk_id).copied();
            let score = f_rank.map(|r| 1.0 / (rrf_k + r as f64)).unwrap_or(0.0)
                + v_rank.map(|r| 1.0 / (rrf_k + r as f64)).unwrap_or(0.0);
            if score >= min_rrf_score {
                scored.push((chunk_id, score, f_rank, v_rank));
            }
        }

        if scored.is_empty() {
            return Ok(Vec::new());
        }

        scored.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });

        let hydrate_limit = scored.len().min((options.top_k * 3).max(32));
        scored.truncate(hydrate_limit);

        // Phase 3 (short DB lock): single batch-hydration query using `WHERE c.id IN (...)`.
        let mut hydrated_map = self.store.with_conn(|conn| {
            let placeholders = (0..scored.len())
                .map(|i| format!("?{}", i + 2))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                r#"
                SELECT c.id, c.chunk_uid, c.doc_id, c.workspace_id, d.file_path, d.file_name,
                       d.app_source, c.structural_path, c.heading, c.content, d.tag,
                       d.source_type, d.source_url, d.domain
                FROM document_chunks c
                JOIN documents d ON d.id = c.doc_id
                WHERE c.id IN ({placeholders})
                  AND (d.expires_at IS NULL OR d.expires_at > ?1)
                "#
            );
            let mut stmt = conn.prepare(&sql)?;
            let mut sql_params: Vec<SqlValue> = Vec::with_capacity(scored.len() + 1);
            sql_params.push(SqlValue::Text(now.clone()));
            for (chunk_id, _, _, _) in &scored {
                sql_params.push(SqlValue::Integer(*chunk_id));
            }
            let mut rows = stmt.query(rusqlite::params_from_iter(sql_params.iter()))?;
            let mut by_id: HashMap<i64, HydratedChunkMeta> = HashMap::with_capacity(scored.len());
            while let Some(r) = rows.next()? {
                let id: i64 = r.get(0)?;
                let source_type: Option<String> = r.get(11)?;
                by_id.insert(
                    id,
                    HydratedChunkMeta {
                        chunk_uid: r.get(1)?,
                        doc_id: r.get(2)?,
                        workspace_id: r.get(3)?,
                        file_path: r.get(4)?,
                        file_name: r.get(5)?,
                        app_source: r.get(6)?,
                        structural_path: r.get(7)?,
                        heading: r.get(8)?,
                        content: r.get(9)?,
                        tag: r.get(10)?,
                        source_type: source_type.unwrap_or_else(crate::default_source_type),
                        source_url: r.get(12)?,
                        domain: r.get(13)?,
                    },
                );
            }
            Ok(by_id)
        })?;

        let mut candidates: Vec<HybridCitationHit> = Vec::with_capacity(scored.len());
        for (chunk_id, rrf_score, fts_rank, vec_rank) in scored {
            let Some(meta) = hydrated_map.remove(&chunk_id) else {
                continue;
            };
            if excluded_ws.contains(&meta.workspace_id) {
                continue;
            }
            if let Some(req_tag) = tag_opt
                && meta.tag != req_tag
            {
                continue;
            }
            if let Some(req_source) = source_type_opt
                && meta.source_type != req_source
            {
                continue;
            }
            if let Some(req_doc) = doc_id_opt
                && meta.doc_id != req_doc
            {
                continue;
            }
            candidates.push(HybridCitationHit {
                chunk_id,
                chunk_uid: meta.chunk_uid,
                doc_id: meta.doc_id,
                workspace_id: meta.workspace_id,
                file_path: meta.file_path,
                file_name: meta.file_name,
                app_source: meta.app_source,
                structural_path: meta.structural_path,
                heading: meta.heading,
                content: meta.content,
                tag: meta.tag,
                rrf_score,
                fts_rank,
                vec_rank,
                source_type: meta.source_type,
                source_url: meta.source_url,
                domain: meta.domain,
            });
        }

        if candidates.is_empty() {
            return Ok(Vec::new());
        }

        // Stage 2: deterministic cross-signal reranker (preserves rrf_score / fts_rank / vec_rank).
        let reranked = rerank_candidates(query, candidates);

        // Stage 3: post-rerank MMR deduplication with optional per-document cap.
        let lambda = options
            .mmr_lambda
            .filter(|v| v.is_finite())
            .unwrap_or(DEFAULT_MMR_LAMBDA)
            .clamp(0.0, 1.0);
        let max_per_doc = options.max_chunks_per_doc.filter(|&n| n > 0);

        let selected = mmr_select(
            reranked,
            options.top_k,
            lambda,
            max_per_doc,
            &candidate_vecs,
        );

        Ok(selected)
    }
}

struct HydratedChunkMeta {
    chunk_uid: String,
    doc_id: String,
    workspace_id: String,
    file_path: String,
    file_name: String,
    app_source: String,
    structural_path: String,
    heading: String,
    content: String,
    tag: String,
    source_type: String,
    source_url: Option<String>,
    domain: Option<String>,
}

struct QuerySignals {
    folded_phrase: String,
    tokens: Vec<String>,
    code_tokens: Vec<String>,
}

fn extract_query_signals(query: &str) -> QuerySignals {
    const STOP_WORDS: &[&str] = &[
        "the", "and", "for", "with", "from", "into", "this", "that", "your", "have", "will",
        "are", "was", "were", "what", "when", "where", "which", "about", "please", "cua", "cho",
        "voi", "cac", "trong", "mot", "nhung", "duoc", "theo", "hay", "lam", "tao", "tu", "va",
        "de", "la", "co", "den", "ve", "nay", "khi", "sau", "khong", "nhu", "tai", "tren",
    ];
    let folded_full = fold_vi_ascii(query).to_ascii_lowercase();
    let normalized_phrase = folded_full
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");

    let mut code_tokens = Vec::new();
    let mut seen_code = HashSet::new();
    for word in query.split_whitespace() {
        let cleaned = fold_vi_ascii(word)
            .to_ascii_lowercase()
            .trim_matches(|c: char| !c.is_alphanumeric())
            .to_string();
        let has_code_punct = cleaned.contains('-') || cleaned.contains('/') || cleaned.contains('.');
        let has_digit = cleaned.chars().any(|c| c.is_ascii_digit());
        if (has_code_punct || has_digit)
            && cleaned.chars().count() >= 2
            && seen_code.insert(cleaned.clone())
        {
            code_tokens.push(cleaned);
        }
    }

    let mut all_tokens = Vec::new();
    let mut non_stop_tokens = Vec::new();
    let mut seen_tok = HashSet::new();
    for tok in folded_full.split(|c: char| !c.is_alphanumeric() && c != '_') {
        if tok.chars().count() < 2 || !seen_tok.insert(tok.to_string()) {
            continue;
        }
        all_tokens.push(tok.to_string());
        if !STOP_WORDS.contains(&tok) {
            non_stop_tokens.push(tok.to_string());
        }
    }

    let tokens = if non_stop_tokens.is_empty() {
        all_tokens
    } else {
        non_stop_tokens
    };

    QuerySignals {
        folded_phrase: normalized_phrase,
        tokens,
        code_tokens,
    }
}

/// Deterministic Stage 2 cross-signal reranker.
/// Computes an ordering score blending RRF base score with exact phrase/code/number hits,
/// heading/`structural_path` overlap, and Vietnamese folded token coverage without mutating
/// `hit.rrf_score`, `hit.fts_rank`, or `hit.vec_rank`.
fn rerank_candidates(
    query: &str,
    candidates: Vec<HybridCitationHit>,
) -> Vec<(HybridCitationHit, f64)> {
    let signals = extract_query_signals(query);
    let max_rrf = candidates
        .iter()
        .map(|h| h.rrf_score)
        .fold(0.0_f64, f64::max)
        .max(1e-9);
    let has_multi_word_phrase = signals.folded_phrase.contains(' ')
        && signals.folded_phrase.chars().count() >= 5;

    let mut scored: Vec<(HybridCitationHit, f64)> = candidates
        .into_iter()
        .map(|hit| {
            let base_norm = hit.rrf_score / max_rrf;
            let folded_heading = fold_vi_ascii(&hit.heading).to_ascii_lowercase();
            let folded_path = fold_vi_ascii(&hit.structural_path).to_ascii_lowercase();
            let folded_content = fold_vi_ascii(&hit.content).to_ascii_lowercase();
            let folded_header = format!("{folded_heading} {folded_path}");

            let mut bonus = 0.0_f64;

            // 1. Exact phrase match bonus (stronger in heading/path)
            if has_multi_word_phrase {
                if folded_header.contains(&signals.folded_phrase) {
                    bonus += 0.35;
                } else if folded_content.contains(&signals.folded_phrase) {
                    bonus += 0.22;
                }
            }

            // 2. Exact code / form ID / number bonus
            if !signals.code_tokens.is_empty() {
                let mut code_hits = 0usize;
                for code in &signals.code_tokens {
                    if folded_header.contains(code.as_str())
                        || folded_content.contains(code.as_str())
                    {
                        code_hits += 1;
                    }
                }
                let code_ratio = code_hits as f64 / signals.code_tokens.len() as f64;
                bonus += 0.30 * code_ratio;
            }

            // 3. Heading / structural_path overlap + folded full-text token coverage
            if !signals.tokens.is_empty() {
                let mut header_hits = 0usize;
                let mut doc_hits = 0usize;
                for tok in &signals.tokens {
                    let in_header = folded_header.contains(tok.as_str());
                    if in_header {
                        header_hits += 1;
                        doc_hits += 1;
                    } else if folded_content.contains(tok.as_str()) {
                        doc_hits += 1;
                    }
                }
                let denom = signals.tokens.len() as f64;
                bonus += 0.18 * (header_hits as f64 / denom);
                bonus += 0.16 * (doc_hits as f64 / denom);
            }

            // 4. Dual-channel agreement bonus (both FTS5 and vector KNN retrieved this chunk)
            if hit.fts_rank.is_some() && hit.vec_rank.is_some() {
                bonus += 0.06;
            }

            let rerank_score = base_norm + bonus;
            (hit, rerank_score)
        })
        .collect();

    scored.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                b.0.rrf_score
                    .partial_cmp(&a.0.rrf_score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.0.chunk_id.cmp(&b.0.chunk_id))
    });

    scored
}

fn candidate_token_set(hit: &HybridCitationHit) -> HashSet<String> {
    let folded = fold_vi_ascii(&format!("{} {}", hit.heading, hit.content)).to_ascii_lowercase();
    folded
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|t| t.chars().count() >= 2)
        .map(ToOwned::to_owned)
        .collect()
}

fn jaccard_sim(a: &HashSet<String>, b: &HashSet<String>) -> f32 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let inter = small.iter().filter(|t| large.contains(*t)).count();
    let union = a.len() + b.len() - inter;
    if union == 0 {
        0.0
    } else {
        inter as f32 / union as f32
    }
}

/// Stage 3 post-rerank Maximal Marginal Relevance (MMR) selector.
/// Uses extracted L2-normalized embedding cosine similarity when available, falling back to
/// folded-token Jaccard similarity.
fn mmr_select(
    reranked: Vec<(HybridCitationHit, f64)>,
    top_k: usize,
    lambda: f32,
    max_per_doc: Option<usize>,
    candidate_vecs: &HashMap<i64, Vec<f32>>,
) -> Vec<HybridCitationHit> {
    if top_k == 0 || reranked.is_empty() {
        return Vec::new();
    }

    // Fast path when MMR diversity penalty is disabled.
    if lambda >= 0.999 || reranked.len() == 1 {
        let mut out = Vec::with_capacity(top_k.min(reranked.len()));
        let mut per_doc: HashMap<String, usize> = HashMap::new();
        for (hit, _) in reranked {
            if let Some(cap) = max_per_doc {
                let c = per_doc.entry(hit.doc_id.clone()).or_insert(0);
                if *c >= cap {
                    continue;
                }
                *c += 1;
            }
            out.push(hit);
            if out.len() >= top_k {
                break;
            }
        }
        return out;
    }

    let max_score = reranked.iter().map(|(_, s)| *s).fold(0.0_f64, f64::max);
    let min_score = reranked.iter().map(|(_, s)| *s).fold(f64::INFINITY, f64::min);
    let span = (max_score - min_score).max(1e-9);

    let norm_rels: Vec<f32> = reranked
        .iter()
        .map(|(_, s)| {
            if (max_score - min_score).abs() <= 1e-9 {
                1.0
            } else {
                ((*s - min_score) / span) as f32
            }
        })
        .collect();

    let vec_refs: Vec<Option<&[f32]>> = reranked
        .iter()
        .map(|(h, _)| candidate_vecs.get(&h.chunk_id).map(Vec::as_slice))
        .collect();
    let token_sets: Vec<Option<HashSet<String>>> = reranked
        .iter()
        .enumerate()
        .map(|(i, (h, _))| {
            if vec_refs[i].is_none() {
                Some(candidate_token_set(h))
            } else {
                None
            }
        })
        .collect();
    let mut lazy_tokens: Vec<Option<HashSet<String>>> = token_sets;

    let mut chosen_indices: Vec<usize> = Vec::with_capacity(top_k.min(reranked.len()));
    let mut used: Vec<bool> = vec![false; reranked.len()];
    let mut per_doc: HashMap<&str, usize> = HashMap::new();

    // Always seed with the highest-ranked eligible item.
    chosen_indices.push(0);
    used[0] = true;
    *per_doc.entry(reranked[0].0.doc_id.as_str()).or_insert(0) += 1;

    while chosen_indices.len() < top_k {
        let mut best_idx: Option<usize> = None;
        let mut best_mmr = f32::NEG_INFINITY;

        for i in 0..reranked.len() {
            if used[i] {
                continue;
            }
            if let Some(cap) = max_per_doc {
                let c = per_doc
                    .get(reranked[i].0.doc_id.as_str())
                    .copied()
                    .unwrap_or(0);
                if c >= cap {
                    continue;
                }
            }

            let mut max_sim = 0.0_f32;
            for &j in &chosen_indices {
                let sim = match (vec_refs[i], vec_refs[j]) {
                    (Some(va), Some(vb)) => dot_product_fast(va, vb).clamp(0.0, 1.0),
                    _ => {
                        if lazy_tokens[i].is_none() {
                            lazy_tokens[i] = Some(candidate_token_set(&reranked[i].0));
                        }
                        if lazy_tokens[j].is_none() {
                            lazy_tokens[j] = Some(candidate_token_set(&reranked[j].0));
                        }
                        match (&lazy_tokens[i], &lazy_tokens[j]) {
                            (Some(ta), Some(tb)) => jaccard_sim(ta, tb),
                            _ => 0.0,
                        }
                    }
                };
                if sim > max_sim {
                    max_sim = sim;
                }
            }

            let mmr = lambda * norm_rels[i] - (1.0 - lambda) * max_sim;
            if mmr > best_mmr {
                best_mmr = mmr;
                best_idx = Some(i);
            }
        }

        let Some(pick) = best_idx else {
            break;
        };
        used[pick] = true;
        chosen_indices.push(pick);
        *per_doc.entry(reranked[pick].0.doc_id.as_str()).or_insert(0) += 1;
    }

    let mut slots: Vec<Option<HybridCitationHit>> =
        reranked.into_iter().map(|(h, _)| Some(h)).collect();
    let mut out = Vec::with_capacity(chosen_indices.len());
    for idx in chosen_indices {
        if let Some(hit) = slots[idx].take() {
            out.push(hit);
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn run_fts_candidates(
    conn: &Connection,
    fts_query: &str,
    ws_opt: Option<&str>,
    tag_opt: Option<&str>,
    source_type_opt: Option<&str>,
    doc_id_opt: Option<&str>,
    excluded_ws: &HashSet<String>,
    now: &str,
    limit: usize,
    out_ranks: &mut HashMap<i64, usize>,
) -> Result<()> {
    let mut rank = 1usize;

    // Fast path using cached prepared statements when no extended filters are set.
    if source_type_opt.is_none() && doc_id_opt.is_none() && excluded_ws.is_empty() {
        match (ws_opt, tag_opt) {
            (Some(ws), Some(tag)) => {
                let mut stmt = conn.prepare_cached(
                    r#"
                    SELECT c.id, bm25(chunks_fts) AS score
                    FROM chunks_fts
                    JOIN document_chunks c ON c.id = chunks_fts.rowid
                    JOIN documents d ON d.id = c.doc_id
                    WHERE chunks_fts MATCH ?1 AND c.workspace_id = ?2 AND d.tag = ?3
                      AND (d.expires_at IS NULL OR d.expires_at > ?4)
                    ORDER BY score ASC
                    LIMIT ?5
                    "#,
                )?;
                let mut rows = stmt.query(params![fts_query, ws, tag, now, limit as i64])?;
                while let Some(r) = rows.next()? {
                    let id: i64 = r.get(0)?;
                    out_ranks.entry(id).or_insert_with(|| {
                        let assigned = rank;
                        rank += 1;
                        assigned
                    });
                }
            }
            (Some(ws), None) => {
                let mut stmt = conn.prepare_cached(
                    r#"
                    SELECT c.id, bm25(chunks_fts) AS score
                    FROM chunks_fts
                    JOIN document_chunks c ON c.id = chunks_fts.rowid
                    JOIN documents d ON d.id = c.doc_id
                    WHERE chunks_fts MATCH ?1 AND c.workspace_id = ?2
                      AND (d.expires_at IS NULL OR d.expires_at > ?3)
                    ORDER BY score ASC
                    LIMIT ?4
                    "#,
                )?;
                let mut rows = stmt.query(params![fts_query, ws, now, limit as i64])?;
                while let Some(r) = rows.next()? {
                    let id: i64 = r.get(0)?;
                    out_ranks.entry(id).or_insert_with(|| {
                        let assigned = rank;
                        rank += 1;
                        assigned
                    });
                }
            }
            (None, Some(tag)) => {
                let mut stmt = conn.prepare_cached(
                    r#"
                    SELECT c.id, bm25(chunks_fts) AS score
                    FROM chunks_fts
                    JOIN document_chunks c ON c.id = chunks_fts.rowid
                    JOIN documents d ON d.id = c.doc_id
                    WHERE chunks_fts MATCH ?1 AND d.tag = ?2
                      AND (d.expires_at IS NULL OR d.expires_at > ?3)
                    ORDER BY score ASC
                    LIMIT ?4
                    "#,
                )?;
                let mut rows = stmt.query(params![fts_query, tag, now, limit as i64])?;
                while let Some(r) = rows.next()? {
                    let id: i64 = r.get(0)?;
                    out_ranks.entry(id).or_insert_with(|| {
                        let assigned = rank;
                        rank += 1;
                        assigned
                    });
                }
            }
            (None, None) => {
                let mut stmt = conn.prepare_cached(
                    r#"
                    SELECT c.id, bm25(chunks_fts) AS score
                    FROM chunks_fts
                    JOIN document_chunks c ON c.id = chunks_fts.rowid
                    JOIN documents d ON d.id = c.doc_id
                    WHERE chunks_fts MATCH ?1
                      AND (d.expires_at IS NULL OR d.expires_at > ?2)
                    ORDER BY score ASC
                    LIMIT ?3
                    "#,
                )?;
                let mut rows = stmt.query(params![fts_query, now, limit as i64])?;
                while let Some(r) = rows.next()? {
                    let id: i64 = r.get(0)?;
                    out_ranks.entry(id).or_insert_with(|| {
                        let assigned = rank;
                        rank += 1;
                        assigned
                    });
                }
            }
        }
        return Ok(());
    }

    // Dynamic parameterized path when source_type, doc_id, or exclude_workspaces filters are active.
    let mut bind_vals: Vec<SqlValue> = Vec::with_capacity(6 + excluded_ws.len());
    bind_vals.push(SqlValue::Text(fts_query.to_string()));
    bind_vals.push(SqlValue::Text(now.to_string()));

    let mut clauses: Vec<String> = vec![
        "chunks_fts MATCH ?1".to_string(),
        "(d.expires_at IS NULL OR d.expires_at > ?2)".to_string(),
    ];

    if let Some(ws) = ws_opt {
        bind_vals.push(SqlValue::Text(ws.to_string()));
        clauses.push(format!("c.workspace_id = ?{}", bind_vals.len()));
    }
    if let Some(tag) = tag_opt {
        bind_vals.push(SqlValue::Text(tag.to_string()));
        clauses.push(format!("d.tag = ?{}", bind_vals.len()));
    }
    if let Some(st) = source_type_opt {
        bind_vals.push(SqlValue::Text(st.to_string()));
        clauses.push(format!("d.source_type = ?{}", bind_vals.len()));
    }
    if let Some(doc_id) = doc_id_opt {
        bind_vals.push(SqlValue::Text(doc_id.to_string()));
        clauses.push(format!("c.doc_id = ?{}", bind_vals.len()));
    }
    if !excluded_ws.is_empty() {
        let mut placeholders = Vec::with_capacity(excluded_ws.len());
        for ws in excluded_ws {
            bind_vals.push(SqlValue::Text(ws.clone()));
            placeholders.push(format!("?{}", bind_vals.len()));
        }
        clauses.push(format!(
            "c.workspace_id NOT IN ({})",
            placeholders.join(", ")
        ));
    }

    bind_vals.push(SqlValue::Integer(limit as i64));
    let limit_idx = bind_vals.len();

    let sql = format!(
        r#"
        SELECT c.id, bm25(chunks_fts) AS score
        FROM chunks_fts
        JOIN document_chunks c ON c.id = chunks_fts.rowid
        JOIN documents d ON d.id = c.doc_id
        WHERE {}
        ORDER BY score ASC
        LIMIT ?{limit_idx}
        "#,
        clauses.join(" AND ")
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(rusqlite::params_from_iter(bind_vals.iter()))?;
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        out_ranks.entry(id).or_insert_with(|| {
            let assigned = rank;
            rank += 1;
            assigned
        });
    }
    Ok(())
}

impl HybridSearchEngine {
    fn get_or_load_workspace_vectors(
        &self,
        conn: &Connection,
        workspace_id: &str,
        dim: usize,
        mutation_epoch: u64,
        data_version: i64,
    ) -> Result<Arc<WorkspaceVecSnapshot>> {
        // O(1) fast-path: if neither in-process mutations nor external DB writes occurred
        // since this workspace snapshot was cached (and it has not expired), skip SQLite scans.
        let now_ms = self.now_monotonic_ms();
        let ttl_ms = self.cache_idle_ttl.as_millis() as u64;
        if let Ok(guard) = self.vec_cache.read()
            && let Some(cached) = guard.get(workspace_id)
            && cached.fingerprint.mutation_epoch == mutation_epoch
            && cached.fingerprint.data_version == data_version
            && cached.snapshot.dim == dim
            && (ttl_ms == 0 || now_ms.saturating_sub(cached.last_used_ms.load(Ordering::Relaxed)) < ttl_ms)
        {
            cached
                .last_used
                .store(self.next_lru_tick(), Ordering::Relaxed);
            cached.last_used_ms.store(now_ms, Ordering::Relaxed);
            return Ok(Arc::clone(&cached.snapshot));
        }

        let fp = read_workspace_fingerprint(conn, workspace_id, mutation_epoch, data_version)?;

        // Secondary fast-path: another workspace mutated, but this workspace's content fingerprint
        // is unchanged — refresh its (mutation_epoch, data_version) without reloading blobs.
        let unchanged_snapshot = if let Ok(guard) = self.vec_cache.read()
            && let Some(cached) = guard.get(workspace_id)
            && cached.fingerprint.chunk_count == fp.chunk_count
            && cached.fingerprint.max_chunk_id == fp.max_chunk_id
            && cached.fingerprint.max_doc_updated_at == fp.max_doc_updated_at
            && cached.snapshot.dim == dim
        {
            Some(Arc::clone(&cached.snapshot))
        } else {
            None
        };
        if let Some(snapshot) = unchanged_snapshot {
            self.insert_cached_workspace(workspace_id.to_string(), fp, Arc::clone(&snapshot));
            return Ok(snapshot);
        }

        // Hydrate contiguous L2-normalized vectors + doc metadata from `chunks_vec`
        let mut stmt = conn.prepare_cached(
            r#"
            SELECT v.chunk_id, v.embedding, d.tag, d.expires_at, d.source_type, c.doc_id
            FROM chunks_vec v
            JOIN document_chunks c ON c.id = v.chunk_id
            JOIN documents d ON d.id = c.doc_id
            WHERE v.workspace_id = ?1
            "#,
        )?;
        let expected_bytes = dim * 4;
        let cap = usize::try_from(fp.chunk_count).unwrap_or(0);
        let mut chunk_ids = Vec::with_capacity(cap);
        let mut doc_ids = Vec::with_capacity(cap);
        let mut tags = Vec::with_capacity(cap);
        let mut source_types = Vec::with_capacity(cap);
        let mut expires_at = Vec::with_capacity(cap);
        let mut chunk_pos_by_id = HashMap::with_capacity(cap);
        let mut flat_embeddings = Vec::with_capacity(cap.saturating_mul(dim));

        let mut rows = stmt.query(params![workspace_id])?;
        while let Some(r) = rows.next()? {
            let chunk_id: i64 = r.get(0)?;
            let blob: Vec<u8> = r.get(1)?;
            if blob.len() != expected_bytes {
                continue;
            }
            let tag: String = r.get(2)?;
            let exp: Option<String> = r.get(3)?;
            let source_type: Option<String> = r.get(4)?;
            let doc_id: String = r.get(5)?;
            let start = flat_embeddings.len();
            let mut norm_sq = 0.0_f32;
            for chunk in blob.chunks_exact(4) {
                let v = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                norm_sq += v * v;
                flat_embeddings.push(v);
            }
            if norm_sq.is_finite() && norm_sq > 0.0 {
                let inv_norm = 1.0 / norm_sq.sqrt();
                if (inv_norm - 1.0).abs() > 1e-4 {
                    for x in &mut flat_embeddings[start..] {
                        *x *= inv_norm;
                    }
                }
            }
            let pos = chunk_ids.len();
            chunk_pos_by_id.insert(chunk_id, pos);
            chunk_ids.push(chunk_id);
            doc_ids.push(doc_id);
            tags.push(tag);
            source_types.push(source_type.unwrap_or_else(crate::default_source_type));
            expires_at.push(exp);
        }

        let estimated_bytes = estimate_snapshot_bytes(
            &chunk_ids,
            &doc_ids,
            &tags,
            &source_types,
            &expires_at,
            &chunk_pos_by_id,
            &flat_embeddings,
        );
        let snapshot = Arc::new(WorkspaceVecSnapshot {
            dim,
            chunk_ids,
            doc_ids,
            tags,
            source_types,
            expires_at,
            chunk_pos_by_id,
            flat_embeddings,
            estimated_bytes,
        });

        self.insert_cached_workspace(workspace_id.to_string(), fp, Arc::clone(&snapshot));
        Ok(snapshot)
    }

    fn insert_cached_workspace(
        &self,
        workspace_id: String,
        fingerprint: WorkspaceVecFingerprint,
        snapshot: Arc<WorkspaceVecSnapshot>,
    ) {
        let now_ms = self.now_monotonic_ms();
        let ttl_ms = self.cache_idle_ttl.as_millis() as u64;
        let incoming_bytes = snapshot.estimated_bytes;

        if let Ok(mut guard) = self.vec_cache.write() {
            if ttl_ms > 0 {
                guard.retain(|_, v| {
                    let last = v.last_used_ms.load(Ordering::Relaxed);
                    now_ms.saturating_sub(last) < ttl_ms
                });
            }

            // Never cache a single workspace snapshot that alone exceeds the byte budget.
            if self.max_cache_bytes == 0 || incoming_bytes > self.max_cache_bytes {
                guard.remove(&workspace_id);
                return;
            }

            guard.remove(&workspace_id);
            let mut total_bytes: usize = guard
                .values()
                .fold(0usize, |acc, c| acc.saturating_add(c.snapshot.estimated_bytes));

            while !guard.is_empty()
                && (guard.len() >= MAX_CACHED_WORKSPACES
                    || total_bytes.saturating_add(incoming_bytes) > self.max_cache_bytes)
            {
                if let Some((evict_key, evicted_bytes)) = guard
                    .iter()
                    .min_by_key(|(_, v)| v.last_used.load(Ordering::Relaxed))
                    .map(|(k, v)| (k.clone(), v.snapshot.estimated_bytes))
                {
                    guard.remove(&evict_key);
                    total_bytes = total_bytes.saturating_sub(evicted_bytes);
                } else {
                    break;
                }
            }

            guard.insert(
                workspace_id,
                CachedWorkspaceVec {
                    fingerprint,
                    snapshot,
                    last_used: AtomicU64::new(self.next_lru_tick()),
                    last_used_ms: AtomicU64::new(now_ms),
                },
            );
        }
    }
}

fn read_workspace_fingerprint(
    conn: &Connection,
    workspace_id: &str,
    mutation_epoch: u64,
    data_version: i64,
) -> Result<WorkspaceVecFingerprint> {
    let mut chunk_stmt = conn.prepare_cached(
        "SELECT COUNT(*), COALESCE(MAX(id), 0) FROM document_chunks WHERE workspace_id = ?1",
    )?;
    let (chunk_count, max_chunk_id): (i64, i64) =
        chunk_stmt.query_row(params![workspace_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let mut doc_stmt = conn.prepare_cached(
        "SELECT COALESCE(MAX(updated_at), '') FROM documents WHERE workspace_id = ?1",
    )?;
    let max_doc_updated_at: String = doc_stmt.query_row(params![workspace_id], |r| r.get(0))?;
    Ok(WorkspaceVecFingerprint {
        mutation_epoch,
        data_version,
        chunk_count,
        max_chunk_id,
        max_doc_updated_at,
    })
}

#[inline]
fn dot_product_fast(a: &[f32], b: &[f32]) -> f32 {
    let mut s0 = 0.0_f32;
    let mut s1 = 0.0_f32;
    let mut s2 = 0.0_f32;
    let mut s3 = 0.0_f32;
    let chunks_a = a.chunks_exact(4);
    let chunks_b = b.chunks_exact(4);
    let rem_a = chunks_a.remainder();
    let rem_b = chunks_b.remainder();
    for (ca, cb) in chunks_a.zip(chunks_b) {
        s0 += ca[0] * cb[0];
        s1 += ca[1] * cb[1];
        s2 += ca[2] * cb[2];
        s3 += ca[3] * cb[3];
    }
    let mut sum = (s0 + s1) + (s2 + s3);
    for (&x, &y) in rem_a.iter().zip(rem_b.iter()) {
        sum += x * y;
    }
    sum
}

#[allow(clippy::too_many_arguments)]
fn score_workspace_topk(
    snapshot: &WorkspaceVecSnapshot,
    query_vec: &[f32],
    tag_opt: Option<&str>,
    source_type_opt: Option<&str>,
    doc_id_opt: Option<&str>,
    now: &str,
    k: usize,
    min_vec_sim: f32,
    out: &mut Vec<(i64, f32)>,
) {
    let dim = snapshot.dim;
    if dim == 0 || k == 0 {
        return;
    }
    let mut top: Vec<(i64, f32)> = Vec::with_capacity(k + 1);
    let mut min_pos: usize = 0;
    let mut min_score: f32 = f32::NEG_INFINITY;

    for (idx, &chunk_id) in snapshot.chunk_ids.iter().enumerate() {
        if let Some(req_tag) = tag_opt
            && snapshot.tags[idx] != req_tag
        {
            continue;
        }
        if let Some(req_source) = source_type_opt
            && snapshot.source_types[idx] != req_source
        {
            continue;
        }
        if let Some(req_doc) = doc_id_opt
            && snapshot.doc_ids[idx] != req_doc
        {
            continue;
        }
        if let Some(ref exp) = snapshot.expires_at[idx]
            && exp.as_str() <= now
        {
            continue;
        }
        let base = idx * dim;
        let sim = dot_product_fast(&snapshot.flat_embeddings[base..base + dim], query_vec);
        if !sim.is_finite() || sim < min_vec_sim {
            continue;
        }
        if top.len() < k {
            top.push((chunk_id, sim));
            if top.len() == k {
                let (mp, ms) = find_min_entry(&top);
                min_pos = mp;
                min_score = ms;
            }
        } else if sim > min_score {
            top[min_pos] = (chunk_id, sim);
            let (mp, ms) = find_min_entry(&top);
            min_pos = mp;
            min_score = ms;
        }
    }

    out.extend(top);
}

#[inline]
fn find_min_entry(items: &[(i64, f32)]) -> (usize, f32) {
    let mut min_idx = 0usize;
    let mut min_val = f32::INFINITY;
    for (i, &(_, score)) in items.iter().enumerate() {
        if score < min_val {
            min_val = score;
            min_idx = i;
        }
    }
    (min_idx, min_val)
}

fn sanitize_fts_atom(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control() && *c != '"')
        .collect::<String>()
        .trim()
        .to_string()
}

fn is_fts5_reserved_keyword(tok: &str) -> bool {
    matches!(
        tok.to_ascii_uppercase().as_str(),
        "AND" | "OR" | "NOT" | "NEAR"
    )
}

/// Builds a 100%-safe FTS5 MATCH query that preserves exact codes, form IDs, and numbers
/// (e.g. `BM-04/KT`, `ISO-9001`, `2026`) alongside top-N highest-signal Vietnamese
/// diacritic-folded (`đ`/`Đ` -> `d`/`D`) and raw tokens.
///
/// Every emitted term is sanitized and double-quoted so punctuation (quotes, colons, dashes,
/// parens, slashes) and FTS5 reserved keywords (`AND`/`OR`/`NOT`/`NEAR`) can never trigger
/// an `fts5: syntax error`.
pub fn build_hybrid_fts_query(raw: &str) -> String {
    const STOP_WORDS: &[&str] = &[
        "the", "and", "for", "with", "from", "into", "this", "that", "your", "have", "will",
        "are", "was", "were", "what", "when", "where", "which", "about", "please", "could",
        "would", "should", "there", "their", "them", "they", "been", "being", "also", "just",
        "cua", "cho", "voi", "cac", "trong", "mot", "nhung", "duoc", "theo", "hay", "lam", "tao",
        "tu", "va", "de", "la", "co", "den", "ve", "nguoi", "nay", "khi", "sau", "khong", "nhu",
        "tai", "tren", "duoi", "giua", "bang", "nhieu", "hon", "nhat", "phan", "muc",
    ];

    let mut primary_terms: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    // 1. Highest-signal: exact codes, form IDs, and numeric tokens (e.g. "BM-04/KT", "ISO-9001", "2026")
    let mut code_subparts: HashSet<String> = HashSet::new();
    for word in raw.split_whitespace() {
        let cleaned = sanitize_fts_atom(
            word.trim_matches(|c: char| !c.is_alphanumeric()),
        );
        if cleaned.is_empty() {
            continue;
        }
        // Reject unbalanced/internal syntax characters except safe code separators.
        let safe_code: String = cleaned
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, '-' | '/' | '.' | '_'))
            .collect();
        let trimmed_code = safe_code.trim_matches(|c: char| !c.is_alphanumeric());
        if trimmed_code.chars().count() < 2 {
            continue;
        }
        let has_code_punct =
            trimmed_code.contains('-') || trimmed_code.contains('/') || trimmed_code.contains('.');
        let has_digit = trimmed_code.chars().any(|c| c.is_ascii_digit());
        if has_code_punct || has_digit {
            let quoted = format!("\"{trimmed_code}\"");
            if seen.insert(quoted.to_ascii_lowercase()) {
                primary_terms.push(quoted);
                if has_code_punct {
                    for part in fold_vi_ascii(trimmed_code)
                        .to_ascii_lowercase()
                        .split(|c: char| !c.is_alphanumeric() && c != '_')
                        .filter(|p| p.chars().count() >= 2)
                    {
                        code_subparts.insert(part.to_string());
                    }
                }
                if primary_terms.len() >= MAX_HYBRID_FTS_TERMS {
                    break;
                }
            }
        }
    }

    // 2. Collect folded tokens and prioritize highest-signal non-stop terms.
    let mut folded_candidates: Vec<(usize, String, Option<String>)> = Vec::new();
    let mut seen_folded: HashSet<String> = HashSet::new();
    for (pos, raw_tok) in raw
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .enumerate()
    {
        let clean_raw = sanitize_fts_atom(raw_tok);
        if clean_raw.chars().count() < 2 {
            continue;
        }
        let folded_tok = sanitize_fts_atom(&fold_vi_ascii(&clean_raw).to_ascii_lowercase());
        if folded_tok.chars().count() < 2
            || code_subparts.contains(&folded_tok)
            || !seen_folded.insert(folded_tok.clone())
        {
            continue;
        }
        let diacritic_variant = (clean_raw != folded_tok).then_some(clean_raw);
        folded_candidates.push((pos, folded_tok, diacritic_variant));
    }

    let non_stop: Vec<&(usize, String, Option<String>)> = folded_candidates
        .iter()
        .filter(|(_, tok, _)| {
            !STOP_WORDS.contains(&tok.as_str()) && !is_fts5_reserved_keyword(tok)
        })
        .collect();

    let mut ranked: Vec<&(usize, String, Option<String>)> = if !non_stop.is_empty() {
        non_stop
    } else {
        folded_candidates.iter().collect()
    };

    // Rank by signal: tokens with digits/underscores first, then longer tokens, then earlier position.
    ranked.sort_by(|a, b| {
        let sig_a = (
            a.1.chars().any(|c| c.is_ascii_digit() || c == '_'),
            a.1.chars().count(),
        );
        let sig_b = (
            b.1.chars().any(|c| c.is_ascii_digit() || c == '_'),
            b.1.chars().count(),
        );
        sig_b.cmp(&sig_a).then_with(|| a.0.cmp(&b.0))
    });

    let remaining_budget = MAX_HYBRID_FTS_TERMS.saturating_sub(primary_terms.len());
    let mut diacritic_extras: Vec<String> = Vec::new();
    for (_, tok, raw_variant) in ranked.into_iter().take(remaining_budget) {
        let quoted = format!("\"{tok}\"");
        if seen.insert(quoted.to_ascii_lowercase()) {
            primary_terms.push(quoted);
            if let Some(raw_v) = raw_variant {
                let raw_q = format!("\"{raw_v}\"");
                if seen.insert(raw_q.to_lowercase()) {
                    diacritic_extras.push(raw_q);
                }
            }
        }
    }

    // Cap diacritic extras to keep total FTS clause count tightly bounded.
    diacritic_extras.truncate(4);
    primary_terms.extend(diacritic_extras);
    primary_terms.join(" OR ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crud::ManualKnowledgeInput;

    #[test]
    fn vec_cache_enforces_byte_budget_ttl_and_preserves_cross_workspace_recall() {
        let store = KnowledgeStore::open_in_memory().expect("open in-memory store");
        for ws in ["ws_alpha", "ws_beta", "ws_gamma"] {
            store.ensure_workspace(ws, ws, None).expect("ensure ws");
        }
        store
            .add_manual_knowledge(&ManualKnowledgeInput {
                workspace_id: "ws_alpha".to_string(),
                title: "Alpha SOP".to_string(),
                content: "Alpha turbine maintenance checklist ZENITH-701.".to_string(),
                tag: "SOP".to_string(),
                source_kind: "note".to_string(),
            })
            .expect("add alpha");
        store
            .add_manual_knowledge(&ManualKnowledgeInput {
                workspace_id: "ws_beta".to_string(),
                title: "Beta Policy".to_string(),
                content: "Beta procurement limit approval ORION-802.".to_string(),
                tag: "SOP".to_string(),
                source_kind: "note".to_string(),
            })
            .expect("add beta");
        store
            .add_manual_knowledge(&ManualKnowledgeInput {
                workspace_id: "ws_gamma".to_string(),
                title: "Gamma Spec".to_string(),
                content: "Gamma hydraulic pressure specification NOVA-903.".to_string(),
                tag: "SOP".to_string(),
                source_kind: "note".to_string(),
            })
            .expect("add gamma");

        // Measure a single workspace snapshot footprint first.
        let unbounded = HybridSearchEngine::new(store.clone());
        let _ = unbounded
            .search("ZENITH-701", &HybridSearchOptions::new(3).with_workspace("ws_alpha"))
            .expect("seed alpha");
        let single_ws_bytes = unbounded.cached_vec_bytes();
        assert!(single_ws_bytes > 0);
        unbounded.evict_vec_cache();
        assert_eq!(unbounded.cached_vec_bytes(), 0);
        assert_eq!(unbounded.cached_workspace_count(), 0);

        // Set cap just large enough for ~1 workspace so cross-workspace search MUST evict
        // while still returning exact hits from ALL 3 workspaces.
        let cap_bytes = single_ws_bytes.saturating_add(128);
        let engine = HybridSearchEngine::new(store.clone())
            .with_cache_limits(cap_bytes, Duration::from_millis(60));

        let hits_alpha = engine
            .search("ZENITH-701", &HybridSearchOptions::new(5))
            .expect("cross-ws alpha");
        assert!(
            hits_alpha.iter().any(|h| h.workspace_id == "ws_alpha" && h.content.contains("ZENITH-701")),
            "alpha hit must be recalled across workspaces under tight cache cap"
        );
        assert!(
            engine.cached_vec_bytes() <= cap_bytes,
            "cached_vec_bytes ({}) exceeded cap ({cap_bytes})",
            engine.cached_vec_bytes()
        );

        let hits_gamma = engine
            .search("NOVA-903", &HybridSearchOptions::new(5))
            .expect("cross-ws gamma");
        assert!(
            hits_gamma.iter().any(|h| h.workspace_id == "ws_gamma" && h.content.contains("NOVA-903")),
            "gamma hit must be recalled across workspaces under tight cache cap"
        );
        assert!(engine.cached_vec_bytes() <= cap_bytes);

        // Zero-byte cap keeps cache completely empty while recall remains intact.
        let no_cache = HybridSearchEngine::new(store)
            .with_cache_limits(0, Duration::from_secs(60));
        let hits_beta = no_cache
            .search("ORION-802", &HybridSearchOptions::new(5))
            .expect("no-cache beta");
        assert!(
            hits_beta.iter().any(|h| h.workspace_id == "ws_beta" && h.content.contains("ORION-802"))
        );
        assert_eq!(no_cache.cached_vec_bytes(), 0);
        assert_eq!(no_cache.cached_workspace_count(), 0);

        // Idle TTL eviction clears stale snapshots.
        std::thread::sleep(Duration::from_millis(90));
        let evicted = engine.evict_idle_vec_cache();
        assert!(evicted >= 1, "idle TTL must evict stale workspace snapshot");
        assert_eq!(engine.cached_vec_bytes(), 0);
    }
}
