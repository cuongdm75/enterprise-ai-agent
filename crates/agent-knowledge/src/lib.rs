use std::fs;
use std::path::{Path, PathBuf};

use agent_storage::Storage;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

// M3 roadmap: Integrate sqlite-vec embeddings for hybrid BM25 (FTS5) + semantic vector search.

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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnowledgeHit {
    pub id: String,
    pub file_path: String,
    pub heading: String,
    pub content: String,
    pub rank: f64,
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
                    content TEXT NOT NULL
                );
                CREATE VIRTUAL TABLE IF NOT EXISTS knowledge_fts USING fts5(
                    chunk_id UNINDEXED,
                    file_path,
                    heading,
                    content
                );
                "#,
            )?;
            Ok(())
        })?;
        Ok(())
    }

    pub fn index_dir(&self, dir: &Path) -> Result<usize> {
        let mut files = Vec::new();
        collect_docs(dir, &mut files)?;

        let mut chunks_added = 0usize;
        self.storage.with_conn(|conn| {
            for file in &files {
                let abs = agent_storage::normalize_absolute_path(file)?;
                let abs_str = abs.to_string_lossy().to_string();
                let text = fs::read_to_string(&abs)?;
                let sections = split_by_headings(&text);

                // Remove old chunks for this file before re-indexing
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
                        "INSERT INTO knowledge_chunks (id, file_path, heading, content) VALUES (?1, ?2, ?3, ?4)",
                        params![&id, &abs_str, &heading, &body],
                    )?;
                    conn.execute(
                        "INSERT INTO knowledge_fts (chunk_id, file_path, heading, content) VALUES (?1, ?2, ?3, ?4)",
                        params![&id, &abs_str, &heading, &body],
                    )?;
                    chunks_added += 1;
                }
            }
            Ok(())
        })?;

        Ok(chunks_added)
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<KnowledgeHit>> {
        let fts_query = sanitize_fts_query(query);
        if fts_query.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }

        let hits = self.storage.with_conn(|conn| {
            let mut stmt = conn.prepare(
                r#"
                SELECT c.id, c.file_path, c.heading, c.content, bm25(knowledge_fts) AS score
                FROM knowledge_fts
                JOIN knowledge_chunks c ON c.id = knowledge_fts.chunk_id
                WHERE knowledge_fts MATCH ?1
                ORDER BY score ASC
                LIMIT ?2
                "#,
            )?;
            let rows = stmt.query_map(params![fts_query, limit as i64], |r| {
                Ok(KnowledgeHit {
                    id: r.get(0)?,
                    file_path: r.get(1)?,
                    heading: r.get(2)?,
                    content: r.get(3)?,
                    rank: r.get(4)?,
                })
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })?;

        Ok(hits)
    }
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
        path.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()).as_deref(),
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
            if hashes > 0 && hashes <= 6 && !rest.is_empty() && trimmed.chars().nth(hashes) == Some(' ')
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
}
