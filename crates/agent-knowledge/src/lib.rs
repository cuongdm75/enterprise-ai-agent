use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use agent_storage::Storage;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

const EMBED_DIM: usize = 256;
const RRF_K: f64 = 60.0;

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
                    file_path,
                    heading,
                    content
                );
                CREATE TABLE IF NOT EXISTS knowledge_embeddings (
                    chunk_id TEXT PRIMARY KEY REFERENCES knowledge_chunks(id) ON DELETE CASCADE,
                    dim INTEGER NOT NULL,
                    vec BLOB NOT NULL
                );
                "#,
            )?;

            // Migrate legacy M1/M2 knowledge_chunks without `tag` column.
            let mut stmt = conn.prepare("PRAGMA table_info(knowledge_chunks)")?;
            let existing_cols: HashSet<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(|r| r.ok())
                .collect();
            if !existing_cols.contains("tag") {
                conn.execute(
                    "ALTER TABLE knowledge_chunks ADD COLUMN tag TEXT NOT NULL DEFAULT 'SOP'",
                    [],
                )?;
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

        let mut chunks_added = 0usize;
        self.storage.with_conn(|conn| {
            for file in &files {
                let abs = agent_storage::normalize_absolute_path(file)?;
                let abs_str = abs.to_string_lossy().to_string();
                let text = fs::read_to_string(&abs)?;
                let sections = split_by_headings(&text);

                // Remove old chunks & embeddings for this file before re-indexing
                conn.execute(
                    "DELETE FROM knowledge_fts WHERE file_path = ?1",
                    params![&abs_str],
                )?;
                conn.execute(
                    "DELETE FROM knowledge_chunks WHERE file_path = ?1",
                    params![&abs_str],
                )?;

                for (heading, body) in sections {
                    if body.trim().is_empty() {
                        continue;
                    }
                    let id = Uuid::new_v4().to_string();
                    conn.execute(
                        "INSERT INTO knowledge_chunks (id, file_path, heading, content, tag) VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![&id, &abs_str, &heading, &body, &normalized_tag],
                    )?;
                    conn.execute(
                        "INSERT INTO knowledge_fts (chunk_id, file_path, heading, content) VALUES (?1, ?2, ?3, ?4)",
                        params![&id, &abs_str, &heading, &body],
                    )?;

                    let emb = embed_text(&format!("{heading}\n{body}"));
                    let blob = encode_vec(&emb);
                    conn.execute(
                        "INSERT INTO knowledge_embeddings (chunk_id, dim, vec) VALUES (?1, ?2, ?3)",
                        params![&id, EMBED_DIM as i64, blob],
                    )?;

                    chunks_added += 1;
                }
            }
            Ok(())
        })?;

        Ok(chunks_added)
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<KnowledgeHit>> {
        self.search_with_tag(query, None, limit)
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

/// Pure-Rust 256-dim L2-normalized token + character-trigram feature hashing embedding.
/// Enables multilingual (Vietnamese/English) semantic/fuzzy matching alongside FTS5 BM25.
fn embed_text(text: &str) -> [f32; EMBED_DIM] {
    let mut vec = [0.0_f32; EMBED_DIM];
    let folded = fold_vi_ascii(text).to_ascii_lowercase();

    for token in folded
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|t| t.len() >= 2)
    {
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
    for (i, chunk) in blob.chunks_exact(4).enumerate() {
        let v = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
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

fn is_supported_doc(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("md" | "txt")
    )
}

fn split_by_headings(text: &str) -> Vec<(String, String)> {
    let mut sections: Vec<(String, String)> = Vec::new();
    let mut current_heading = "Overview".to_string();
    let mut current_body = String::new();

    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            let hashes = trimmed.chars().take_while(|c| *c == '#').count();
            let rest = trimmed[hashes..].trim();
            if hashes > 0
                && hashes <= 6
                && !rest.is_empty()
                && trimmed.chars().nth(hashes) == Some(' ')
            {
                if !current_body.trim().is_empty() {
                    sections.push((current_heading.clone(), current_body.trim().to_string()));
                }
                current_heading = rest.to_string();
                current_body.clear();
                continue;
            }
        }
        current_body.push_str(line);
        current_body.push('\n');
    }
    if !current_body.trim().is_empty() {
        sections.push((current_heading, current_body.trim().to_string()));
    }
    sections
}

fn sanitize_fts_query(raw: &str) -> String {
    let tokens: Vec<String> = raw
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|t| t.len() >= 2)
        .map(|t| format!("\"{}\"", t.replace('"', "")))
        .collect();
    tokens.join(" OR ")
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
}
