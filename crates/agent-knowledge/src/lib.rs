use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use agent_storage::Storage;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

const EMBED_DIM: usize = 256;
const RRF_K: f64 = 60.0;
const MAX_KNOWLEDGE_FILE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_CHUNK_CHARS: usize = 2_400;
const CHUNK_OVERLAP_CHARS: usize = 200;
const DEFAULT_RAG_MAX_CHARS: usize = 5_600;

#[derive(Debug, Error)]
pub enum KnowledgeError {
    #[error("storage error: {0}")]
    Storage(#[from] agent_storage::StorageError),
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, KnowledgeError>;

fn default_tag() -> String {
    "SOP".to_string()
}

fn default_match_source() -> String {
    "hybrid".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnowledgeHit {
    pub id: String,
    pub file_path: String,
    pub heading: String,
    pub content: String,
    pub rank: f64,
    #[serde(default = "default_tag")]
    pub tag: String,
    #[serde(default = "default_match_source")]
    pub match_source: String,
}

impl KnowledgeHit {
    pub fn citation(&self) -> String {
        let file_name = Path::new(&self.file_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&self.file_path);
        format!("{file_name} > {}", self.heading)
    }
}

pub struct KnowledgeStore {
    storage: Storage,
}

impl KnowledgeStore {
    pub fn new(storage: Storage) -> Result<Self> {
        let store = Self { storage };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&self) -> Result<()> {
        self.storage.with_conn(|conn| {
            conn.execute_batch(
                r#"
                CREATE TABLE IF NOT EXISTS knowledge_chunks (
                    id TEXT PRIMARY KEY,
                    file_path TEXT NOT NULL,
                    heading TEXT NOT NULL,
                    content TEXT NOT NULL,
                    tag TEXT NOT NULL DEFAULT 'SOP'
                );
                CREATE VIRTUAL TABLE IF NOT EXISTS knowledge_fts USING fts5(
                    chunk_id UNINDEXED,
                    file_path UNINDEXED,
                    heading,
                    content,
                    folded_heading,
                    folded_content
                );
                CREATE TABLE IF NOT EXISTS knowledge_embeddings (
                    chunk_id TEXT PRIMARY KEY REFERENCES knowledge_chunks(id) ON DELETE CASCADE,
                    dim INTEGER NOT NULL,
                    vec BLOB NOT NULL
                );
                CREATE TABLE IF NOT EXISTS knowledge_files (
                    file_path TEXT PRIMARY KEY,
                    tag TEXT NOT NULL,
                    mtime_secs INTEGER NOT NULL,
                    size_bytes INTEGER NOT NULL
                );
                "#,
            )?;

            // Migrate legacy M1/M2 knowledge_chunks without `tag` column.
            let mut stmt = conn.prepare("PRAGMA table_info(knowledge_chunks)")?;
            let existing_cols: HashSet<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(|r| r.ok())
                .collect();
            drop(stmt);
            if !existing_cols.contains("tag") {
                conn.execute(
                    "ALTER TABLE knowledge_chunks ADD COLUMN tag TEXT NOT NULL DEFAULT 'SOP'",
                    [],
                )?;
            }

            // Upgrade legacy knowledge_fts without `folded_content` (fixes Vietnamese `đ -> d` & `file_path` noise).
            let mut fts_stmt = conn.prepare("PRAGMA table_info(knowledge_fts)")?;
            let fts_cols: HashSet<String> = fts_stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(|r| r.ok())
                .collect();
            drop(fts_stmt);
            if !fts_cols.contains("folded_content") {
                conn.execute_batch(
                    r#"
                    DROP TABLE IF EXISTS knowledge_fts;
                    CREATE VIRTUAL TABLE knowledge_fts USING fts5(
                        chunk_id UNINDEXED,
                        file_path UNINDEXED,
                        heading,
                        content,
                        folded_heading,
                        folded_content
                    );
                    "#,
                )?;
                let mut all_chunks =
                    conn.prepare("SELECT id, file_path, heading, content FROM knowledge_chunks")?;
                let rows: Vec<(String, String, String, String)> = all_chunks
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                    .filter_map(|r| r.ok())
                    .collect();
                for (id, fp, heading, content) in rows {
                    let fh = fold_vi_ascii(&heading);
                    let fc = fold_vi_ascii(&content);
                    conn.execute(
                        "INSERT INTO knowledge_fts (chunk_id, file_path, heading, content, folded_heading, folded_content) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![id, fp, heading, content, fh, fc],
                    )?;
                }
            }

            // Backfill embeddings for any legacy chunks missing vector rows.
            let mut missing_stmt = conn.prepare(
                r#"
                SELECT c.id, c.heading, c.content
                FROM knowledge_chunks c
                LEFT JOIN knowledge_embeddings e ON e.chunk_id = c.id
                WHERE e.chunk_id IS NULL
                "#,
            )?;
            let missing: Vec<(String, String, String)> = missing_stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .filter_map(|r| r.ok())
                .collect();
            for (id, heading, content) in missing {
                let emb = embed_text(&format!("{heading}\n{content}"));
                let blob = encode_vec(&emb);
                conn.execute(
                    "INSERT OR REPLACE INTO knowledge_embeddings (chunk_id, dim, vec) VALUES (?1, ?2, ?3)",
                    params![id, EMBED_DIM as i64, blob],
                )?;
            }

            Ok(())
        })?;
        Ok(())
    }

    pub fn index_dir(&self, dir: &Path) -> Result<usize> {
        self.index_dir_with_tag(dir, "SOP")
    }

    pub fn index_dir_with_tag(&self, dir: &Path, tag: &str) -> Result<usize> {
        let mut files = Vec::new();
        collect_docs(dir, &mut files)?;
        let normalized_tag = if tag.trim().is_empty() {
            "SOP".to_string()
        } else {
            tag.trim().to_string()
        };
        let dir_prefix = if dir.exists() {
            let abs_dir = agent_storage::normalize_absolute_path(dir)?;
            let mut s = abs_dir.to_string_lossy().to_string();
            if dir.is_dir() && !s.ends_with(std::path::MAIN_SEPARATOR) {
                s.push(std::path::MAIN_SEPARATOR);
            }
            Some((abs_dir.to_string_lossy().to_string(), s))
        } else {
            None
        };

        let mut current_files: Vec<(String, i64, i64, PathBuf)> = Vec::with_capacity(files.len());
        let mut current_set: HashSet<String> = HashSet::with_capacity(files.len());
        for file in &files {
            let abs = agent_storage::normalize_absolute_path(file)?;
            let abs_str = abs.to_string_lossy().to_string();
            let (mtime_secs, size_bytes) = file_stamp(&abs);
            current_set.insert(abs_str.clone());
            current_files.push((abs_str, mtime_secs, size_bytes, abs));
        }

        let mut chunks_added = 0usize;
        self.storage.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;

            // Prune chunks for files that were deleted from the indexed directory.
            if let Some((exact_dir, with_sep)) = &dir_prefix {
                let mut existing_stmt =
                    tx.prepare("SELECT file_path FROM knowledge_files WHERE tag = ?1")?;
                let tracked: Vec<String> = existing_stmt
                    .query_map(params![&normalized_tag], |r| r.get(0))?
                    .filter_map(|r| r.ok())
                    .collect();
                drop(existing_stmt);
                for fp in tracked {
                    let belongs = if dir.is_file() {
                        &fp == exact_dir
                    } else {
                        fp.starts_with(with_sep) || &fp == exact_dir
                    };
                    if belongs && !current_set.contains(&fp) {
                        tx.execute(
                            "DELETE FROM knowledge_fts WHERE file_path = ?1",
                            params![&fp],
                        )?;
                        tx.execute(
                            "DELETE FROM knowledge_chunks WHERE file_path = ?1",
                            params![&fp],
                        )?;
                        tx.execute(
                            "DELETE FROM knowledge_files WHERE file_path = ?1",
                            params![&fp],
                        )?;
                    }
                }
            }

            for (abs_str, mtime_secs, size_bytes, abs) in &current_files {
                let unchanged: Option<(String, i64, i64)> = tx
                    .query_row(
                        "SELECT tag, mtime_secs, size_bytes FROM knowledge_files WHERE file_path = ?1",
                        params![abs_str],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .ok();
                if let Some((prev_tag, prev_mtime, prev_size)) = unchanged
                    && prev_tag == normalized_tag
                    && prev_mtime == *mtime_secs
                    && prev_size == *size_bytes
                {
                    let existing_chunks: i64 = tx
                        .query_row(
                            "SELECT COUNT(*) FROM knowledge_chunks WHERE file_path = ?1",
                            params![abs_str],
                            |r| r.get(0),
                        )
                        .unwrap_or(0);
                    if existing_chunks > 0 {
                        chunks_added += existing_chunks as usize;
                        continue;
                    }
                }

                let text = read_knowledge_file_bounded(abs)?;
                let sections = split_by_headings(&text);

                // Remove old chunks & embeddings for this file before re-indexing
                tx.execute(
                    "DELETE FROM knowledge_fts WHERE file_path = ?1",
                    params![abs_str],
                )?;
                tx.execute(
                    "DELETE FROM knowledge_chunks WHERE file_path = ?1",
                    params![abs_str],
                )?;

                for (heading, body) in sections {
                    if body.trim().is_empty() {
                        continue;
                    }
                    for (chunk_heading, chunk_body) in
                        split_large_section(&heading, &body, MAX_CHUNK_CHARS, CHUNK_OVERLAP_CHARS)
                    {
                        let id = Uuid::new_v4().to_string();
                        let fh = fold_vi_ascii(&chunk_heading);
                        let fc = fold_vi_ascii(&chunk_body);
                        tx.execute(
                            "INSERT INTO knowledge_chunks (id, file_path, heading, content, tag) VALUES (?1, ?2, ?3, ?4, ?5)",
                            params![&id, abs_str, &chunk_heading, &chunk_body, &normalized_tag],
                        )?;
                        tx.execute(
                            "INSERT INTO knowledge_fts (chunk_id, file_path, heading, content, folded_heading, folded_content) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                            params![&id, abs_str, &chunk_heading, &chunk_body, &fh, &fc],
                        )?;

                        let emb = embed_text(&format!("{chunk_heading}\n{chunk_body}"));
                        let blob = encode_vec(&emb);
                        tx.execute(
                            "INSERT INTO knowledge_embeddings (chunk_id, dim, vec) VALUES (?1, ?2, ?3)",
                            params![&id, EMBED_DIM as i64, blob],
                        )?;

                        chunks_added += 1;
                    }
                }

                tx.execute(
                    "INSERT OR REPLACE INTO knowledge_files (file_path, tag, mtime_secs, size_bytes) VALUES (?1, ?2, ?3, ?4)",
                    params![abs_str, &normalized_tag, *mtime_secs, *size_bytes],
                )?;
            }

            tx.commit()?;
            Ok(())
        })?;

        Ok(chunks_added)
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<KnowledgeHit>> {
        self.search_with_tag(query, None, limit)
    }

    /// Search with an explicit character budget for prompt-safe RAG injection.
    pub fn search_with_budget(
        &self,
        query: &str,
        tag_filter: Option<&str>,
        limit: usize,
        max_chars: usize,
    ) -> Result<Vec<KnowledgeHit>> {
        let budget = if max_chars == 0 {
            DEFAULT_RAG_MAX_CHARS
        } else {
            max_chars
        };
        let hits = self.search_with_tag(query, tag_filter, limit)?;
        let mut selected = Vec::with_capacity(hits.len());
        let mut used = 0usize;

        for mut hit in hits {
            let cost = hit.heading.chars().count() + hit.content.chars().count() + 48;
            if used + cost <= budget {
                used += cost;
                selected.push(hit);
            } else if selected.is_empty() {
                let keep = budget.saturating_sub(hit.heading.chars().count() + 64);
                hit.content = truncate_chars_clean(&hit.content, keep.max(120));
                selected.push(hit);
                break;
            } else {
                break;
            }
        }
        Ok(selected)
    }

    pub fn search_with_tag(
        &self,
        query: &str,
        tag_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<KnowledgeHit>> {
        if query.trim().is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let tag_opt = tag_filter
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("ALL"));

        let fts_query = sanitize_fts_query(query);
        let q_vec = embed_text(query);
        let candidate_k = (limit * 4).max(16);

        let hits = self.storage.with_conn(|conn| {
            struct ChunkRow {
                id: String,
                file_path: String,
                heading: String,
                content: String,
                tag: String,
            }

            let mut by_id: HashMap<String, ChunkRow> = HashMap::new();
            let mut fts_ranks: HashMap<String, usize> = HashMap::new();

            if !fts_query.is_empty() {
                let sql = if tag_opt.is_some() {
                    r#"
                    SELECT c.id, c.file_path, c.heading, c.content, c.tag, bm25(knowledge_fts) AS score
                    FROM knowledge_fts
                    JOIN knowledge_chunks c ON c.id = knowledge_fts.chunk_id
                    WHERE knowledge_fts MATCH ?1 AND c.tag = ?2
                    ORDER BY score ASC
                    LIMIT ?3
                    "#
                } else {
                    r#"
                    SELECT c.id, c.file_path, c.heading, c.content, c.tag, bm25(knowledge_fts) AS score
                    FROM knowledge_fts
                    JOIN knowledge_chunks c ON c.id = knowledge_fts.chunk_id
                    WHERE knowledge_fts MATCH ?1
                    ORDER BY score ASC
                    LIMIT ?2
                    "#
                };
                let mut stmt = conn.prepare(sql)?;
                let mut rows = if let Some(tag) = tag_opt {
                    stmt.query(params![fts_query, tag, candidate_k as i64])?
                } else {
                    stmt.query(params![fts_query, candidate_k as i64])?
                };
                let mut rank_idx = 0usize;
                while let Some(r) = rows.next()? {
                    let id: String = r.get(0)?;
                    by_id.insert(
                        id.clone(),
                        ChunkRow {
                            id: id.clone(),
                            file_path: r.get(1)?,
                            heading: r.get(2)?,
                            content: r.get(3)?,
                            tag: r.get(4)?,
                        },
                    );
                    fts_ranks.insert(id, rank_idx);
                    rank_idx += 1;
                }
            }

            // Vector similarity candidate retrieval
            let vec_sql = if tag_opt.is_some() {
                r#"
                SELECT c.id, c.file_path, c.heading, c.content, c.tag, e.vec
                FROM knowledge_embeddings e
                JOIN knowledge_chunks c ON c.id = e.chunk_id
                WHERE c.tag = ?1
                "#
            } else {
                r#"
                SELECT c.id, c.file_path, c.heading, c.content, c.tag, e.vec
                FROM knowledge_embeddings e
                JOIN knowledge_chunks c ON c.id = e.chunk_id
                "#
            };
            let mut vstmt = conn.prepare(vec_sql)?;
            let mut vrows = if let Some(tag) = tag_opt {
                vstmt.query(params![tag])?
            } else {
                vstmt.query([])?
            };

            let mut vec_scored: Vec<(String, f32)> = Vec::new();
            while let Some(r) = vrows.next()? {
                let id: String = r.get(0)?;
                let blob: Vec<u8> = r.get(5)?;
                let sim = cosine_similarity_blob(&q_vec, &blob);
                if sim > 0.05 {
                    by_id.entry(id.clone()).or_insert(ChunkRow {
                        id: id.clone(),
                        file_path: r.get(1)?,
                        heading: r.get(2)?,
                        content: r.get(3)?,
                        tag: r.get(4)?,
                    });
                    vec_scored.push((id, sim));
                }
            }
            vec_scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            vec_scored.truncate(candidate_k);

            let mut vec_ranks: HashMap<String, usize> = HashMap::new();
            for (idx, (id, _)) in vec_scored.iter().enumerate() {
                vec_ranks.insert(id.clone(), idx);
            }

            // Hybrid Reciprocal Rank Fusion (RRF)
            let mut combined: Vec<(String, f64, &'static str)> = Vec::new();
            for id in by_id.keys() {
                let f_rank = fts_ranks.get(id).copied();
                let v_rank = vec_ranks.get(id).copied();
                let score = f_rank.map(|r| 1.0 / (RRF_K + r as f64)).unwrap_or(0.0)
                    + v_rank.map(|r| 1.0 / (RRF_K + r as f64)).unwrap_or(0.0);
                let src = match (f_rank.is_some(), v_rank.is_some()) {
                    (true, true) => "hybrid",
                    (true, false) => "fts",
                    (false, true) => "vector",
                    (false, false) => continue,
                };
                combined.push((id.clone(), score, src));
            }
            combined.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            combined.truncate(limit);

            let mut out = Vec::with_capacity(combined.len());
            for (id, score, src) in combined {
                if let Some(c) = by_id.remove(&id) {
                    out.push(KnowledgeHit {
                        id: c.id,
                        file_path: c.file_path,
                        heading: c.heading,
                        content: c.content,
                        rank: score,
                        tag: c.tag,
                        match_source: src.to_string(),
                    });
                }
            }
            Ok(out)
        })?;

        Ok(hits)
    }
}

/// Pure-Rust 256-dim L2-normalized token + syllable-bigram + character-trigram feature hashing embedding.
/// Enables multilingual (Vietnamese/English) semantic/fuzzy matching alongside FTS5 BM25.
fn embed_text(text: &str) -> [f32; EMBED_DIM] {
    let mut vec = [0.0_f32; EMBED_DIM];
    let folded = fold_vi_ascii(text).to_ascii_lowercase();

    let tokens: Vec<&str> = folded
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|t| t.len() >= 2)
        .collect();

    for token in &tokens {
        let idx = (fnv1a_hash(token.as_bytes()) as usize) % EMBED_DIM;
        vec[idx] += 2.0;

        let bytes = token.as_bytes();
        if bytes.len() >= 3 {
            for w in bytes.windows(3) {
                let g_idx = (fnv1a_hash(w) as usize) % EMBED_DIM;
                vec[g_idx] += 1.0;
            }
        }
    }

    // Add adjacent syllable/word bigrams for multi-syllable Vietnamese terms (e.g. "bao_gia", "dieu_phoi").
    for pair in tokens.windows(2) {
        let bigram = format!("{}_{}", pair[0], pair[1]);
        let b_idx = (fnv1a_hash(bigram.as_bytes()) as usize) % EMBED_DIM;
        vec[b_idx] += 1.5;
    }

    let norm: f32 = vec.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        for x in &mut vec {
            *x /= norm;
        }
    }
    vec
}

fn fnv1a_hash(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn encode_vec(vec: &[f32; EMBED_DIM]) -> Vec<u8> {
    let mut out = Vec::with_capacity(EMBED_DIM * 4);
    for &v in vec {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

fn cosine_similarity_blob(query: &[f32; EMBED_DIM], blob: &[u8]) -> f32 {
    if blob.len() != EMBED_DIM * 4 {
        return 0.0;
    }
    let mut dot = 0.0_f32;
    let (chunks, _) = blob.as_chunks::<4>();
    for (i, chunk) in chunks.iter().enumerate() {
        let v = f32::from_le_bytes(*chunk);
        dot += query[i] * v;
    }
    dot
}

fn fold_vi_ascii(input: &str) -> String {
    input
        .chars()
        .map(|c| match c {
            'à' | 'á' | 'ạ' | 'ả' | 'ã' | 'â' | 'ầ' | 'ấ' | 'ậ' | 'ẩ' | 'ẫ' | 'ă' | 'ằ' | 'ắ'
            | 'ặ' | 'ẳ' | 'ẵ' | 'À' | 'Á' | 'Ạ' | 'Ả' | 'Ã' | 'Â' | 'Ầ' | 'Ấ' | 'Ậ' | 'Ẩ' | 'Ẫ'
            | 'Ă' | 'Ằ' | 'Ắ' | 'Ặ' | 'Ẳ' | 'Ẵ' => 'a',
            'è' | 'é' | 'ẹ' | 'ẻ' | 'ẽ' | 'ê' | 'ề' | 'ế' | 'ệ' | 'ể' | 'ễ' | 'È' | 'É' | 'Ẹ'
            | 'Ẻ' | 'Ẽ' | 'Ê' | 'Ề' | 'Ế' | 'Ệ' | 'Ể' | 'Ễ' => 'e',
            'ì' | 'í' | 'ị' | 'ỉ' | 'ĩ' | 'Ì' | 'Í' | 'Ị' | 'Ỉ' | 'Ĩ' => 'i',
            'ò' | 'ó' | 'ọ' | 'ỏ' | 'õ' | 'ô' | 'ồ' | 'ố' | 'ộ' | 'ổ' | 'ỗ' | 'ơ' | 'ờ' | 'ớ'
            | 'ợ' | 'ở' | 'ỡ' | 'Ò' | 'Ó' | 'Ọ' | 'Ỏ' | 'Õ' | 'Ô' | 'Ồ' | 'Ố' | 'Ộ' | 'Ổ' | 'Ỗ'
            | 'Ơ' | 'Ờ' | 'Ớ' | 'Ợ' | 'Ở' | 'Ỡ' => 'o',
            'ù' | 'ú' | 'ụ' | 'ủ' | 'ũ' | 'ư' | 'ừ' | 'ứ' | 'ự' | 'ử' | 'ữ' | 'Ù' | 'Ú' | 'Ụ'
            | 'Ủ' | 'Ũ' | 'Ư' | 'Ừ' | 'Ứ' | 'Ự' | 'Ử' | 'Ữ' => 'u',
            'ỳ' | 'ý' | 'ỵ' | 'ỷ' | 'ỹ' | 'Ỳ' | 'Ý' | 'Ỵ' | 'Ỷ' | 'Ỹ' => 'y',
            'đ' | 'Đ' => 'd',
            other => other,
        })
        .collect()
}

fn collect_docs(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    if dir.is_file() {
        if is_supported_doc(dir) {
            out.push(dir.to_path_buf());
        }
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_docs(&path, out)?;
        } else if is_supported_doc(&path) {
            out.push(path);
        }
    }
    Ok(())
}

fn file_stamp(path: &Path) -> (i64, i64) {
    let Ok(meta) = fs::metadata(path) else {
        return (0, 0);
    };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    (mtime, meta.len() as i64)
}

fn truncate_chars_clean(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let end_byte = text
        .char_indices()
        .nth(max_chars)
        .map(|(i, _)| i)
        .unwrap_or(text.len());
    let slice = &text[..end_byte];
    let cut = slice
        .rfind("\n\n")
        .or_else(|| slice.rfind('\n'))
        .or_else(|| slice.rfind(char::is_whitespace))
        .filter(|&p| p >= end_byte / 2)
        .unwrap_or(end_byte);
    format!("{}...", text[..cut].trim_end())
}

fn is_supported_doc(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("md" | "txt" | "csv" | "tsv")
    )
}

fn split_by_headings(text: &str) -> Vec<(String, String)> {
    let mut sections: Vec<(String, String)> = Vec::new();
    let mut heading_stack: Vec<(usize, String)> = Vec::new();
    let mut current_heading = "Overview".to_string();
    let mut current_parent_hint: Option<String> = None;
    let mut current_body = String::new();
    let mut in_fence = false;
    let mut fence_marker = "";

    let push_section =
        |sections: &mut Vec<(String, String)>,
         heading: &str,
         parent_hint: Option<&str>,
         body: &str| {
            let trimmed = body.trim();
            if trimmed.is_empty() {
                return;
            }
            let full_body = match parent_hint {
                Some(parent) if !parent.is_empty() && parent != heading => {
                    format!("[Mục: {parent} > {heading}]\n{trimmed}")
                }
                _ => trimmed.to_string(),
            };
            sections.push((heading.to_string(), full_body));
        };

    for line in text.lines() {
        let trimmed = line.trim_start();
        if in_fence {
            if trimmed.starts_with(fence_marker) {
                in_fence = false;
                fence_marker = "";
            }
            current_body.push_str(line);
            current_body.push('\n');
            continue;
        }
        if trimmed.starts_with("```") {
            in_fence = true;
            fence_marker = "```";
            current_body.push_str(line);
            current_body.push('\n');
            continue;
        }
        if trimmed.starts_with("~~~") {
            in_fence = true;
            fence_marker = "~~~";
            current_body.push_str(line);
            current_body.push('\n');
            continue;
        }

        if trimmed.starts_with('#') {
            let hashes = trimmed.chars().take_while(|c| *c == '#').count();
            let rest = trimmed[hashes..].trim();
            if hashes > 0
                && hashes <= 6
                && !rest.is_empty()
                && trimmed.chars().nth(hashes) == Some(' ')
            {
                push_section(
                    &mut sections,
                    &current_heading,
                    current_parent_hint.as_deref(),
                    &current_body,
                );
                while heading_stack.last().is_some_and(|(lvl, _)| *lvl >= hashes) {
                    heading_stack.pop();
                }
                current_parent_hint = if heading_stack.is_empty() {
                    None
                } else {
                    Some(
                        heading_stack
                            .iter()
                            .map(|(_, h)| h.as_str())
                            .collect::<Vec<_>>()
                            .join(" > "),
                    )
                };
                heading_stack.push((hashes, rest.to_string()));
                current_heading = rest.to_string();
                current_body.clear();
                continue;
            }
        }
        current_body.push_str(line);
        current_body.push('\n');
    }
    push_section(
        &mut sections,
        &current_heading,
        current_parent_hint.as_deref(),
        &current_body,
    );
    sections
}

fn read_knowledge_file_bounded(abs: &Path) -> std::io::Result<String> {
    let meta_len = fs::metadata(abs)?.len();
    if meta_len <= MAX_KNOWLEDGE_FILE_BYTES {
        return fs::read_to_string(abs);
    }
    eprintln!(
        "WARN agent-knowledge: file `{}` is {} bytes (> {} bytes); reading only first {} bytes",
        abs.display(),
        meta_len,
        MAX_KNOWLEDGE_FILE_BYTES,
        MAX_KNOWLEDGE_FILE_BYTES
    );
    let file = fs::File::open(abs)?;
    let mut buf = Vec::with_capacity(MAX_KNOWLEDGE_FILE_BYTES as usize);
    file.take(MAX_KNOWLEDGE_FILE_BYTES).read_to_end(&mut buf)?;
    match std::str::from_utf8(&buf) {
        Ok(s) => Ok(s.to_string()),
        Err(e) if e.error_len().is_none() => {
            let valid_len = e.valid_up_to();
            Ok(std::str::from_utf8(&buf[..valid_len])
                .unwrap_or_default()
                .to_string())
        }
        Err(_) => Ok(String::from_utf8_lossy(&buf).into_owned()),
    }
}

fn split_large_section(
    heading: &str,
    body: &str,
    max_chars: usize,
    overlap_chars: usize,
) -> Vec<(String, String)> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let char_offsets: Vec<usize> = trimmed
        .char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(trimmed.len()))
        .collect();
    let total_chars = char_offsets.len().saturating_sub(1);

    if total_chars <= max_chars {
        return vec![(heading.to_string(), trimmed.to_string())];
    }

    let effective_overlap = overlap_chars.min(max_chars / 2);
    let min_step_chars = (max_chars / 3).max(effective_overlap + 1);

    let mut chunks: Vec<String> = Vec::new();
    let mut start_c = 0usize;

    while start_c < total_chars {
        let max_end_c = (start_c + max_chars).min(total_chars);
        let end_c = if max_end_c == total_chars {
            total_chars
        } else {
            let start_b = char_offsets[start_c];
            let max_end_b = char_offsets[max_end_c];
            let slice = &trimmed[start_b..max_end_b];
            let min_c = (start_c + min_step_chars).min(max_end_c);
            let min_rel_b = char_offsets[min_c] - start_b;

            let break_rel_b = slice
                .rfind("\n\n")
                .filter(|&p| p >= min_rel_b)
                .or_else(|| slice.rfind('\n').filter(|&p| p >= min_rel_b))
                .or_else(|| slice.rfind(char::is_whitespace).filter(|&p| p >= min_rel_b));

            match break_rel_b {
                Some(rel_b) => char_offsets
                    .binary_search(&(start_b + rel_b))
                    .unwrap_or(max_end_c),
                None => max_end_c,
            }
        };

        let chunk = trimmed[char_offsets[start_c]..char_offsets[end_c]].trim();
        if !chunk.is_empty() {
            chunks.push(chunk.to_string());
        }

        if end_c >= total_chars {
            break;
        }

        let mut next_start_c = end_c.saturating_sub(effective_overlap);
        if next_start_c <= start_c {
            next_start_c = end_c;
        }
        start_c = next_start_c;
    }

    let total_parts = chunks.len();
    if total_parts <= 1 {
        return chunks
            .into_iter()
            .map(|c| (heading.to_string(), c))
            .collect();
    }

    chunks
        .into_iter()
        .enumerate()
        .map(|(i, c)| (format!("{heading} (part {}/{total_parts})", i + 1), c))
        .collect()
}

fn sanitize_fts_query(raw: &str) -> String {
    const STOP_WORDS: &[&str] = &[
        "the", "and", "for", "with", "from", "into", "this", "that", "your", "have", "will",
        "are", "was", "cua", "cho", "voi", "cac", "trong", "mot", "nhung", "duoc", "theo", "hay",
        "lam", "tao", "tu", "va", "de", "la", "co", "den", "ve", "nguoi", "nay", "khi", "sau",
    ];
    let folded = fold_vi_ascii(raw).to_ascii_lowercase();
    let all_tokens: Vec<String> = folded
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|t| t.chars().count() >= 2)
        .map(|t| t.replace('"', ""))
        .filter(|t| !t.is_empty())
        .collect();

    let filtered: Vec<String> = all_tokens
        .iter()
        .filter(|t| !STOP_WORDS.contains(&t.as_str()))
        .map(|t| format!("\"{t}\""))
        .collect();

    if !filtered.is_empty() {
        filtered.join(" OR ")
    } else {
        all_tokens
            .into_iter()
            .map(|t| format!("\"{t}\""))
            .collect::<Vec<_>>()
            .join(" OR ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn index_and_search_returns_citations() {
        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("state.db"), &tmp.path().join("snapshots")).unwrap();
        let kb = KnowledgeStore::new(storage).unwrap();

        let docs_dir = tmp.path().join("docs");
        fs::create_dir_all(&docs_dir).unwrap();
        fs::write(
            docs_dir.join("sop_quote.md"),
            "# Quy trinh Bao gia\n\n## Quy tac Bang tinh\nLuong VAT mac dinh la 10% va luon co cot Total.\n\n## Quy tac Bao cao\nBao cao Word phai neu ro tong gia tri don hang.\n",
        )
        .unwrap();

        let count = kb.index_dir(&docs_dir).unwrap();
        assert_eq!(count, 2);

        let hits = kb.search("VAT Total", 3).unwrap();
        assert!(!hits.is_empty());
        assert_eq!(hits[0].citation(), "sop_quote.md > Quy tac Bang tinh");

        let hits2 = kb.search("Word bao cao", 3).unwrap();
        assert!(!hits2.is_empty());
        assert_eq!(hits2[0].citation(), "sop_quote.md > Quy tac Bao cao");
    }

    #[test]
    fn hybrid_vector_search_matches_unaccented_or_partial_terms_and_filters_tags() {
        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("state.db"), &tmp.path().join("snapshots")).unwrap();
        let kb = KnowledgeStore::new(storage).unwrap();

        let sop_dir = tmp.path().join("sop");
        let pol_dir = tmp.path().join("pol");
        fs::create_dir_all(&sop_dir).unwrap();
        fs::create_dir_all(&pol_dir).unwrap();

        fs::write(
            sop_dir.join("assignment.md"),
            "## Ma trận điều phối\nMọi yêu cầu báo giá máy chủ chuyển tới Phòng Kinh doanh.\n",
        )
        .unwrap();
        fs::write(
            pol_dir.join("security.md"),
            "## Chính sách bảo mật\nCấm chia sẻ khóa API ra ngoài hệ thống nội bộ.\n",
        )
        .unwrap();

        kb.index_dir_with_tag(&sop_dir, "SOP").unwrap();
        kb.index_dir_with_tag(&pol_dir, "Policy").unwrap();

        // Unaccented / partial query misses exact Vietnamese accented FTS5 tokens ("điều phối", "máy chủ"),
        // yet vector similarity still retrieves the right SOP chunk!
        let hits = kb
            .search_with_tag("dieu phoi may chu", Some("SOP"), 3)
            .unwrap();
        assert!(
            !hits.is_empty(),
            "vector fallback should find matching SOP chunk"
        );
        assert_eq!(hits[0].tag, "SOP");
        assert_eq!(hits[0].citation(), "assignment.md > Ma trận điều phối");

        // Tag filter excludes SOP when querying Policy
        let pol_hits = kb
            .search_with_tag("bảo mật API", Some("Policy"), 3)
            .unwrap();
        assert_eq!(pol_hits.len(), 1);
        assert_eq!(pol_hits[0].tag, "Policy");
    }

    #[test]
    fn large_section_splits_into_overlapping_parts_with_utf8_vietnamese_safety() {
        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("state.db"), &tmp.path().join("snapshots")).unwrap();
        let kb = KnowledgeStore::new(storage).unwrap();

        let docs_dir = tmp.path().join("docs");
        fs::create_dir_all(&docs_dir).unwrap();

        // Build a large Vietnamese section (~6,000+ chars across multiple paragraphs)
        let para = "Quy định quản trị rủi ro tín dụng và bảo lãnh ngân hàng đối với doanh nghiệp vừa và nhỏ tại Việt Nam yêu cầu thẩm định dòng tiền, tài sản đảm bảo, tỷ lệ an toàn vốn và điều khoản thanh toán rõ ràng.\n\n";
        let mut long_body = para.repeat(35);
        long_body.push_str("Từ khóa đặc biệt cuối tài liệu: Hạn mức phê duyệt cấp Giám đốc.");

        let md = format!("# Chính sách tín dụng\n\n## Điều khoản chi tiết\n{long_body}\n");
        fs::write(docs_dir.join("credit.md"), md).unwrap();

        let added = kb.index_dir(&docs_dir).unwrap();
        assert!(
            added >= 3,
            "expected oversized section to split into >= 3 sub-chunks, got {added}"
        );

        let hits = kb
            .search("Hạn mức phê duyệt cấp Giám đốc", 5)
            .unwrap();
        assert!(!hits.is_empty());
        assert!(
            hits[0].heading.starts_with("Điều khoản chi tiết (part "),
            "unexpected heading: {}",
            hits[0].heading
        );
        assert!(hits[0].heading.ends_with(&format!("/{added})")));

        // Verify unspaced multi-byte Vietnamese characters split without panicking
        let unspaced = "đ".repeat(3_000) + &"ệ".repeat(3_000);
        let parts = split_large_section("Không dấu cách", &unspaced, MAX_CHUNK_CHARS, CHUNK_OVERLAP_CHARS);
        assert!(parts.len() >= 3);
        for (idx, (h, body)) in parts.iter().enumerate() {
            assert_eq!(h, &format!("Không dấu cách (part {}/{})", idx + 1, parts.len()));
            assert!(body.chars().count() <= MAX_CHUNK_CHARS);
        }
    }

    #[test]
    fn vietnamese_d_folding_fts_code_fence_pruning_and_budget() {
        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("state.db"), &tmp.path().join("snapshots")).unwrap();
        let kb = KnowledgeStore::new(storage).unwrap();

        let docs_dir = tmp.path().join("docs");
        fs::create_dir_all(&docs_dir).unwrap();
        let md_path = docs_dir.join("policy.md");
        fs::write(
            &md_path,
            concat!(
                "# Quy định chung\n\n",
                "## Đường đi công tác\n",
                "Đề nghị thanh toán công tác phí nộp trước thứ Sáu.\n\n",
                "```python\n",
                "# Not a markdown heading inside code\n",
                "def calc():\n",
                "    return 42\n",
                "```\n\n",
                "## Hóa đơn điện tử\n",
                "Xuất hóa đơn VAT 10% theo đúng mã số thuế.\n"
            ),
        )
        .unwrap();
        let extra_path = docs_dir.join("temp_note.md");
        fs::write(&extra_path, "## Ghi chú tạm\nNội dung tạm thời cần xóa.\n").unwrap();

        let sections = split_by_headings(&fs::read_to_string(&md_path).unwrap());
        assert_eq!(sections.len(), 2, "code fence # comment must not split heading");
        assert!(sections[0].1.contains("[Mục: Quy định chung > Đường đi công tác]"));

        let added = kb.index_dir(&docs_dir).unwrap();
        assert_eq!(added, 3);

        // Unaccented query with `đ -> d` ("duong di cong tac") must hit via hybrid/FTS5!
        let d_hits = kb.search("duong di cong tac", 3).unwrap();
        assert!(!d_hits.is_empty());
        assert_eq!(d_hits[0].heading, "Đường đi công tác");
        assert_eq!(d_hits[0].match_source, "hybrid");

        // Search budget caps total returned characters cleanly.
        let budgeted = kb.search_with_budget("hoa don duong di", None, 5, 160).unwrap();
        assert_eq!(budgeted.len(), 1);
        let total_chars: usize = budgeted
            .iter()
            .map(|h| h.heading.chars().count() + h.content.chars().count())
            .sum();
        assert!(total_chars <= 200);

        // Deleted file is pruned on next index_dir call.
        fs::remove_file(&extra_path).unwrap();
        let after_prune = kb.index_dir(&docs_dir).unwrap();
        assert_eq!(after_prune, 2);
        let gone = kb.search("Nội dung tạm thời cần xóa", 3).unwrap();
        assert!(gone.iter().all(|h| !h.file_path.contains("temp_note.md")));
    }

    #[test]
    fn migrates_legacy_4col_fts5_table_seamlessly() {
        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("legacy_kb.db"), &tmp.path().join("snapshots")).unwrap();
        storage
            .with_conn(|conn| {
                conn.execute_batch(
                    r#"
                    CREATE TABLE knowledge_chunks (
                        id TEXT PRIMARY KEY,
                        file_path TEXT NOT NULL,
                        heading TEXT NOT NULL,
                        content TEXT NOT NULL
                    );
                    CREATE VIRTUAL TABLE knowledge_fts USING fts5(
                        chunk_id UNINDEXED,
                        file_path,
                        heading,
                        content
                    );
                    INSERT INTO knowledge_chunks (id, file_path, heading, content)
                    VALUES ('c1', 'C:\\docs\\sop.md', 'Điều phối', 'Đơn hàng đặc biệt');
                    INSERT INTO knowledge_fts (chunk_id, file_path, heading, content)
                    VALUES ('c1', 'C:\\docs\\sop.md', 'Điều phối', 'Đơn hàng đặc biệt');
                    "#,
                )?;
                Ok(())
            })
            .unwrap();

        let kb = KnowledgeStore::new(storage).unwrap();
        let hits = kb.search("don hang dac biet", 3).unwrap();
        assert!(!hits.is_empty());
        assert_eq!(hits[0].heading, "Điều phối");
        assert_eq!(hits[0].match_source, "hybrid");
    }
}
