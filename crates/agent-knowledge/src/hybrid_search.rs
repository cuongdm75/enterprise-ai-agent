//! Phase 3 Hybrid Search Engine (`chunks_fts` BM25 + `chunks_vec` Cosine KNN fused via RRF).
//!
//! Designed for sub-30ms retrieval latency over 10,000+ chunks in `eaa_knowledge.db`,
//! supporting exact codes/form IDs/numbers, Vietnamese diacritic-folded + raw queries,
//! workspace partitioning, and rich citation metadata.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use llm_gateway::{EmbeddingService, LocalFallbackEmbedder};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::{KnowledgeError, KnowledgeStore, Result, fold_vi_ascii, normalize_vec_nonzero};

pub const DEFAULT_RRF_K: f64 = 60.0;
pub const DEFAULT_CANDIDATE_MULTIPLIER: usize = 4;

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
}

impl Default for HybridSearchOptions {
    fn default() -> Self {
        Self {
            workspace_id: None,
            tag_filter: None,
            top_k: 10,
            rrf_k: DEFAULT_RRF_K,
            candidate_multiplier: DEFAULT_CANDIDATE_MULTIPLIER,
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WorkspaceVecFingerprint {
    mutation_epoch: u64,
    data_version: i64,
    chunk_count: i64,
    max_chunk_id: i64,
    max_doc_updated_at: String,
}

struct WorkspaceVecSnapshot {
    fingerprint: WorkspaceVecFingerprint,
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
    vec_cache: Arc<RwLock<HashMap<String, Arc<WorkspaceVecSnapshot>>>>,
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
        self.search_with_vector(query, &q_vec, options)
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
        self.search_with_vector(query, &q_vec, options)
    }

    /// Executes Hybrid RRF search with a pre-computed query vector (ideal for low-latency
    /// benchmarks or callers caching query embeddings).
    pub fn search_with_vector(
        &self,
        query: &str,
        query_vec: &[f32],
        options: &HybridSearchOptions,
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

        let now = chrono::Utc::now().to_rfc3339();

        self.store.with_conn(|conn| {
            // 1. FTS5 BM25 candidates (1-based ranks)
            let mut fts_ranks: HashMap<i64, usize> = HashMap::with_capacity(candidate_k);
            if !fts_query.is_empty() {
                run_fts_candidates(conn, &fts_query, ws_opt, tag_opt, &now, candidate_k, &mut fts_ranks)?;
            }

            // 2. Cosine KNN candidates from `chunks_vec` partitioned by `workspace_id` (1-based ranks)
            let mut vec_ranks: HashMap<i64, usize> = HashMap::with_capacity(candidate_k);
            self.run_vec_candidates(
                conn,
                &normalized_q,
                ws_opt,
                tag_opt,
                &now,
                candidate_k,
                &mut vec_ranks,
            )?;

            if fts_ranks.is_empty() && vec_ranks.is_empty() {
                return Ok(Vec::new());
            }

            // 3. Collect unique candidate chunk IDs and compute RRF scores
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
                scored.push((chunk_id, score, f_rank, v_rank));
            }

            // Sort by RRF score descending (tie-break by chunk_id ascending for determinism)
            scored.sort_by(|a, b| {
                b.1.partial_cmp(&a.1)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.0.cmp(&b.0))
            });

            // Over-fetch slightly to account for tag filtering or expired ephemeral web docs.
            let hydrate_limit = scored.len().min((options.top_k * 3).max(32));

            let mut meta_stmt = conn.prepare_cached(
                r#"
                SELECT c.chunk_uid, c.doc_id, c.workspace_id, d.file_path, d.file_name,
                       d.app_source, c.structural_path, c.heading, c.content, d.tag,
                       d.source_type, d.source_url, d.domain
                FROM document_chunks c
                JOIN documents d ON d.id = c.doc_id
                WHERE c.id = ?1
                  AND (d.expires_at IS NULL OR d.expires_at > ?2)
                "#,
            )?;

            let mut hits = Vec::with_capacity(options.top_k);
            for (chunk_id, rrf_score, fts_rank, vec_rank) in scored.into_iter().take(hydrate_limit) {
                let mut rows = meta_stmt.query(params![chunk_id, &now])?;
                if let Some(r) = rows.next()? {
                    let tag: String = r.get(9)?;
                    if let Some(required_tag) = tag_opt
                        && tag != required_tag
                    {
                        continue;
                    }
                    let source_type: Option<String> = r.get(10)?;
                    hits.push(HybridCitationHit {
                        chunk_id,
                        chunk_uid: r.get(0)?,
                        doc_id: r.get(1)?,
                        workspace_id: r.get(2)?,
                        file_path: r.get(3)?,
                        file_name: r.get(4)?,
                        app_source: r.get(5)?,
                        structural_path: r.get(6)?,
                        heading: r.get(7)?,
                        content: r.get(8)?,
                        tag,
                        rrf_score,
                        fts_rank,
                        vec_rank,
                        source_type: source_type.unwrap_or_else(crate::default_source_type),
                        source_url: r.get(11)?,
                        domain: r.get(12)?,
                    });
                    if hits.len() >= options.top_k {
                        break;
                    }
                }
            }

            Ok(hits)
        })
    }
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
    #[allow(clippy::too_many_arguments)]
    fn run_vec_candidates(
        &self,
        conn: &Connection,
        query_vec: &[f32],
        ws_opt: Option<&str>,
        tag_opt: Option<&str>,
        now: &str,
        candidate_k: usize,
        out_ranks: &mut HashMap<i64, usize>,
    ) -> Result<()> {
        let target_workspaces: Vec<String> = if let Some(ws) = ws_opt {
            vec![ws.to_string()]
        } else {
            let mut ws_stmt = conn.prepare_cached("SELECT id FROM workspaces")?;
            ws_stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .filter_map(|r| r.ok())
                .collect()
        };

        let dim = self.store.embedder_dim();
        let mut all_scored: Vec<(i64, f32)> =
            Vec::with_capacity(candidate_k * target_workspaces.len().max(1));

        for ws in &target_workspaces {
            let snapshot = self.get_or_load_workspace_vectors(conn, ws, dim)?;
            if snapshot.chunk_ids.is_empty() {
                continue;
            }
            score_workspace_topk(&snapshot, query_vec, tag_opt, now, candidate_k, &mut all_scored);
        }

        all_scored.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });
        all_scored.truncate(candidate_k);

        for (idx, (chunk_id, _)) in all_scored.into_iter().enumerate() {
            out_ranks.entry(chunk_id).or_insert(idx + 1);
        }

        Ok(())
    }

    fn get_or_load_workspace_vectors(
        &self,
        conn: &Connection,
        workspace_id: &str,
        dim: usize,
    ) -> Result<Arc<WorkspaceVecSnapshot>> {
        let fp = read_workspace_fingerprint(conn, workspace_id, self.store.mutation_epoch())?;

        if let Ok(guard) = self.vec_cache.read()
            && let Some(cached) = guard.get(workspace_id)
            && cached.fingerprint == fp
            && cached.dim == dim
        {
            return Ok(Arc::clone(cached));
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
            fingerprint: fp,
            dim,
            chunk_ids,
            tags,
            expires_at,
            flat_embeddings,
        });

        if let Ok(mut guard) = self.vec_cache.write() {
            guard.insert(workspace_id.to_string(), Arc::clone(&snapshot));
        }

        Ok(snapshot)
    }
}

fn read_workspace_fingerprint(
    conn: &Connection,
    workspace_id: &str,
    mutation_epoch: u64,
) -> Result<WorkspaceVecFingerprint> {
    let data_version: i64 = conn.query_row("PRAGMA data_version", [], |r| r.get(0))?;
    let (chunk_count, max_chunk_id): (i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(MAX(id), 0) FROM document_chunks WHERE workspace_id = ?1",
        params![workspace_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let max_doc_updated_at: String = conn.query_row(
        "SELECT COALESCE(MAX(updated_at), '') FROM documents WHERE workspace_id = ?1",
        params![workspace_id],
        |r| r.get(0),
    )?;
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
        if !sim.is_finite() {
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

/// Builds an FTS5 MATCH query that preserves exact codes, form IDs, and numbers (e.g. `BM-04/KT`,
/// `ISO-9001`, `2026`) alongside Vietnamese diacritic-folded AND raw tokens.
pub fn build_hybrid_fts_query(raw: &str) -> String {
    const STOP_WORDS: &[&str] = &[
        "the", "and", "for", "with", "from", "into", "this", "that", "your", "have", "will",
        "are", "was", "cua", "cho", "voi", "cac", "trong", "mot", "nhung", "duoc", "theo", "hay",
        "lam", "tao", "tu", "va", "de", "la", "co", "den", "ve", "nguoi", "nay", "khi", "sau",
    ];

    let mut terms: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    // 1. Preserve raw tokens (including exact codes with digits/diacritics, e.g., "BM-04/KT" -> phrase "BM-04/KT" + parts)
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
                terms.push(quoted);
            }
        }
    }

    // 2. Add folded alphanumeric tokens (matches `folded_heading` / `folded_content`)
    let folded = fold_vi_ascii(raw).to_ascii_lowercase();
    let folded_tokens: Vec<String> = folded
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|t| t.chars().count() >= 2)
        .map(|t| t.replace('"', ""))
        .filter(|t| !t.is_empty())
        .collect();

    let non_stop: Vec<&String> = folded_tokens
        .iter()
        .filter(|t| !STOP_WORDS.contains(&t.as_str()))
        .collect();

    let chosen: Vec<&String> = if !non_stop.is_empty() {
        non_stop
    } else {
        folded_tokens.iter().collect()
    };

    for tok in chosen {
        let quoted = format!("\"{tok}\"");
        if seen.insert(quoted.to_ascii_lowercase()) {
            terms.push(quoted);
        }
    }

    // 3. Also include raw lowercase Vietnamese tokens with diacritics (when different from folded)
    for tok in raw
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|t| t.chars().count() >= 2)
    {
        let clean = tok.replace('"', "");
        if !clean.is_empty() && clean != fold_vi_ascii(&clean).to_ascii_lowercase() {
            let quoted = format!("\"{clean}\"");
            if seen.insert(quoted.to_lowercase()) {
                terms.push(quoted);
            }
        }
    }

    terms.join(" OR ")
}
