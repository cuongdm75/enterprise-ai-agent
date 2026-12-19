//! Phase 3 Hybrid Search Engine (`chunks_fts` BM25 + `chunks_vec` Cosine KNN fused via RRF).
//!
//! Designed for sub-30ms retrieval latency over 10,000+ chunks in `eaa_knowledge.db`,
//! supporting exact codes/form IDs/numbers, Vietnamese diacritic-folded + raw queries,
//! workspace partitioning, and rich citation metadata.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use llm_gateway::{EmbeddingMode, EmbeddingService, LocalFallbackEmbedder};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::{KnowledgeError, KnowledgeStore, Result, fold_vi_ascii, normalize_vec_nonzero};

pub const DEFAULT_RRF_K: f64 = 60.0;
pub const DEFAULT_CANDIDATE_MULTIPLIER: usize = 4;
/// Default minimum cosine similarity threshold for semantic (API/neural) embedders.
pub const DEFAULT_MIN_VEC_SIM_SEMANTIC: f32 = 0.25;
/// Default minimum cosine similarity threshold for local hash-n-gram fallback embedders.
pub const DEFAULT_MIN_VEC_SIM_FALLBACK: f32 = 0.02;
/// Default minimum RRF score cutoff (scales safely when `min_rrf_score` is `None`).
pub const DEFAULT_MIN_RRF_SCORE: f64 = 0.008;
/// Maximum number of primary high-signal terms emitted by `build_hybrid_fts_query`.
pub const MAX_HYBRID_FTS_TERMS: usize = 10;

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
    /// and `DEFAULT_MIN_VEC_SIM_FALLBACK` (0.08) for local hash fallback embedders.
    #[serde(default)]
    pub min_vec_sim: Option<f32>,
    /// Optional minimum RRF score cutoff. When `None`, uses a small adaptive cutoff based on `rrf_k`.
    #[serde(default)]
    pub min_rrf_score: Option<f64>,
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
}

struct WorkspaceVecSnapshot {
    dim: usize,
    chunk_ids: Vec<i64>,
    tags: Vec<String>,
    expires_at: Vec<Option<String>>,
    /// Contiguous row-major L2-normalized embeddings (`chunk_ids.len() * dim`) loaded from `chunks_vec`.
    flat_embeddings: Vec<f32>,
}

/// Hybrid FTS5 BM25 + `sqlite-vec` Cosine KNN search engine fused with Reciprocal Rank Fusion (RRF).
#[derive(Clone)]
pub struct HybridSearchEngine {
    store: KnowledgeStore,
    /// Coherency-checked per-workspace vector cache hydrated directly from `chunks_vec`
    /// (invalidated automatically via SQLite `data_version`, chunk count/max-id, and doc timestamp).
    vec_cache: Arc<RwLock<HashMap<String, CachedWorkspaceVec>>>,
}

impl HybridSearchEngine {
    pub fn new(store: KnowledgeStore) -> Self {
        Self {
            store,
            vec_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn store(&self) -> &KnowledgeStore {
        &self.store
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

        // Phase 1 (short DB lock): fetch FTS5 candidates and cached/hydrated workspace vector snapshots.
        let (fts_ranks, snapshots) = self.store.with_conn(|conn| {
            let mut fts_ranks: HashMap<i64, usize> = HashMap::with_capacity(candidate_k);
            if !fts_query.is_empty() {
                run_fts_candidates(
                    conn,
                    &fts_query,
                    ws_opt,
                    tag_opt,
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
                    .collect()
            };

            let mutation_epoch = self.store.mutation_epoch();
            let data_version: i64 = conn.query_row("PRAGMA data_version", [], |r| r.get(0))?;
            let mut snapshots = Vec::with_capacity(target_workspaces.len());
            for ws in &target_workspaces {
                let snapshot = self.get_or_load_workspace_vectors(
                    conn,
                    ws,
                    dim,
                    mutation_epoch,
                    data_version,
                )?;
                if !snapshot.chunk_ids.is_empty() {
                    snapshots.push(snapshot);
                }
            }
            Ok((fts_ranks, snapshots))
        })?;

        // Phase 2 (DB lock released): brute-force cosine top-K scan + RRF fusion + relevance cutoffs.
        let mut all_scored: Vec<(i64, f32)> =
            Vec::with_capacity(candidate_k * snapshots.len().max(1));
        for snapshot in &snapshots {
            score_workspace_topk(
                snapshot,
                &normalized_q,
                tag_opt,
                &now,
                candidate_k,
                min_vec_sim,
                &mut all_scored,
            );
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

        // Sort by RRF score descending (tie-break by chunk_id ascending for determinism)
        scored.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });

        // Over-fetch slightly to account for tag filtering or expired ephemeral web docs.
        let hydrate_limit = scored.len().min((options.top_k * 3).max(32));
        scored.truncate(hydrate_limit);

        // Phase 3 (short DB lock): single batch-hydration query using `WHERE c.id IN (...)`.
        let hydrated_map = self.store.with_conn(|conn| {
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
            let mut sql_params: Vec<rusqlite::types::Value> = Vec::with_capacity(scored.len() + 1);
            sql_params.push(rusqlite::types::Value::Text(now.clone()));
            for (chunk_id, _, _, _) in &scored {
                sql_params.push(rusqlite::types::Value::Integer(*chunk_id));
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

        let mut hits = Vec::with_capacity(options.top_k);
        let mut hydrated_map = hydrated_map;
        for (chunk_id, rrf_score, fts_rank, vec_rank) in scored {
            let Some(meta) = hydrated_map.remove(&chunk_id) else {
                continue;
            };
            if let Some(required_tag) = tag_opt
                && meta.tag != required_tag
            {
                continue;
            }
            hits.push(HybridCitationHit {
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
            if hits.len() >= options.top_k {
                break;
            }
        }

        Ok(hits)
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

fn run_fts_candidates(
    conn: &Connection,
    fts_query: &str,
    ws_opt: Option<&str>,
    tag_opt: Option<&str>,
    now: &str,
    limit: usize,
    out_ranks: &mut HashMap<i64, usize>,
) -> Result<()> {
    let mut rank = 1usize;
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
        // since this workspace snapshot was cached, skip all SQLite aggregate scans.
        if let Ok(guard) = self.vec_cache.read()
            && let Some(cached) = guard.get(workspace_id)
            && cached.fingerprint.mutation_epoch == mutation_epoch
            && cached.fingerprint.data_version == data_version
            && cached.snapshot.dim == dim
        {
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
            if let Ok(mut guard) = self.vec_cache.write() {
                guard.insert(
                    workspace_id.to_string(),
                    CachedWorkspaceVec {
                        fingerprint: fp,
                        snapshot: Arc::clone(&snapshot),
                    },
                );
            }
            return Ok(snapshot);
        }

        // Hydrate contiguous L2-normalized vectors + doc tag/TTL metadata from `chunks_vec`
        let mut stmt = conn.prepare_cached(
            r#"
            SELECT v.chunk_id, v.embedding, d.tag, d.expires_at
            FROM chunks_vec v
            JOIN document_chunks c ON c.id = v.chunk_id
            JOIN documents d ON d.id = c.doc_id
            WHERE v.workspace_id = ?1
            "#,
        )?;
        let expected_bytes = dim * 4;
        let cap = usize::try_from(fp.chunk_count).unwrap_or(0);
        let mut chunk_ids = Vec::with_capacity(cap);
        let mut tags = Vec::with_capacity(cap);
        let mut expires_at = Vec::with_capacity(cap);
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
            chunk_ids.push(chunk_id);
            tags.push(tag);
            expires_at.push(exp);
        }

        let snapshot = Arc::new(WorkspaceVecSnapshot {
            dim,
            chunk_ids,
            tags,
            expires_at,
            flat_embeddings,
        });

        if let Ok(mut guard) = self.vec_cache.write() {
            guard.insert(
                workspace_id.to_string(),
                CachedWorkspaceVec {
                    fingerprint: fp,
                    snapshot: Arc::clone(&snapshot),
                },
            );
        }

        Ok(snapshot)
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

fn score_workspace_topk(
    snapshot: &WorkspaceVecSnapshot,
    query_vec: &[f32],
    tag_opt: Option<&str>,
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

/// Builds a tightened FTS5 MATCH query that preserves exact codes, form IDs, and numbers
/// (e.g. `BM-04/KT`, `ISO-9001`, `2026`) alongside top-N highest-signal Vietnamese
/// diacritic-folded and raw tokens, avoiding unbounded `OR` explosion on long prompts.
pub fn build_hybrid_fts_query(raw: &str) -> String {
    const STOP_WORDS: &[&str] = &[
        "the", "and", "for", "with", "from", "into", "this", "that", "your", "have", "will",
        "are", "was", "were", "what", "when", "where", "which", "about", "please", "could",
        "would", "should", "there", "their", "them", "they", "been", "being", "also", "just",
        "cua", "cho", "voi", "cac", "trong", "mot", "nhung", "duoc", "theo", "hay", "lam", "tao",
        "tu", "va", "de", "la", "co", "den", "ve", "nguoi", "nay", "khi", "sau", "khong", "nhu",
        "tai", "tren", "duoi", "giua", "bang", "cac", "nhieu", "hon", "nhat", "phan", "muc",
    ];

    let mut primary_terms: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    // 1. Highest-signal: exact codes, form IDs, and numeric tokens (e.g. "BM-04/KT", "ISO-9001", "2026")
    let mut code_subparts: std::collections::HashSet<String> = std::collections::HashSet::new();
    for word in raw.split_whitespace() {
        let cleaned = word
            .trim_matches(|c: char| !c.is_alphanumeric())
            .replace('"', "");
        if cleaned.is_empty() {
            continue;
        }
        let has_code_punct = cleaned.contains('-') || cleaned.contains('/') || cleaned.contains('.');
        let has_digit = cleaned.chars().any(|c| c.is_ascii_digit());
        if (has_code_punct || has_digit) && cleaned.chars().count() >= 2 {
            let quoted = format!("\"{cleaned}\"");
            if seen.insert(quoted.to_ascii_lowercase()) {
                primary_terms.push(quoted);
                if has_code_punct {
                    for part in fold_vi_ascii(&cleaned)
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

    // 2. Collect folded tokens and prioritize highest-signal non-stop terms (longer & numeric-bearing first).
    let mut folded_candidates: Vec<(usize, String, Option<String>)> = Vec::new();
    let mut seen_folded: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (pos, raw_tok) in raw
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .enumerate()
    {
        let clean_raw = raw_tok.replace('"', "");
        if clean_raw.chars().count() < 2 {
            continue;
        }
        let folded_tok = fold_vi_ascii(&clean_raw).to_ascii_lowercase();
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
        .filter(|(_, tok, _)| !STOP_WORDS.contains(&tok.as_str()))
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
