use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{Result, Storage, StorageError, parse_dt};

const TOOL_EMBEDDING_COLS: &str =
    "tool_key, source_kind, app_name, domain_scope, embedder_id, dim, vec, text_hash, updated_at";

/// Source kind for an embedded tool descriptor in `tool_embeddings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolEmbeddingSourceKind {
    McpTool,
    CliCommand,
}

impl ToolEmbeddingSourceKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::McpTool => "mcp_tool",
            Self::CliCommand => "cli_command",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "mcp_tool" => Some(Self::McpTool),
            "cli_command" => Some(Self::CliCommand),
            _ => None,
        }
    }
}

/// Persisted L2-normalized tool embedding row in `tool_embeddings`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolEmbedding {
    pub tool_key: String,
    pub source_kind: ToolEmbeddingSourceKind,
    pub app_name: String,
    pub domain_scope: String,
    pub embedder_id: String,
    pub dim: i64,
    pub vec: Vec<f32>,
    pub text_hash: String,
    pub updated_at: DateTime<Utc>,
}

/// Encodes a slice of `f32` values into little-endian bytes for SQLite `BLOB` storage.
pub fn f32_slice_to_le_bytes(vec: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(vec.len() * 4);
    for &v in vec {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// Decodes little-endian `BLOB` bytes back into `Vec<f32>`.
pub fn le_bytes_to_f32_vec(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect()
}

impl Storage {
    /// Inserts or updates a tool embedding row in `tool_embeddings`.
    pub fn upsert_tool_embedding(&self, entry: &ToolEmbedding) -> Result<()> {
        let conn = self.lock_conn()?;
        let found: Option<String> = conn
            .query_row(
                "SELECT app_name FROM installed_apps WHERE app_name = ?1",
                params![entry.app_name],
                |r| r.get(0),
            )
            .optional()?;
        if found.is_none() {
            return Err(StorageError::InstalledAppNotFound(entry.app_name.clone()));
        }

        let dim = if entry.dim > 0 {
            entry.dim
        } else {
            i64::try_from(entry.vec.len()).unwrap_or(0)
        };
        let blob = f32_slice_to_le_bytes(&entry.vec);
        conn.execute(
            r#"
            INSERT INTO tool_embeddings (
                tool_key, source_kind, app_name, domain_scope, embedder_id,
                dim, vec, text_hash, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            ON CONFLICT(tool_key) DO UPDATE SET
                source_kind = excluded.source_kind,
                app_name = excluded.app_name,
                domain_scope = excluded.domain_scope,
                embedder_id = excluded.embedder_id,
                dim = excluded.dim,
                vec = excluded.vec,
                text_hash = excluded.text_hash,
                updated_at = excluded.updated_at
            "#,
            params![
                entry.tool_key,
                entry.source_kind.as_str(),
                entry.app_name,
                entry.domain_scope,
                entry.embedder_id,
                dim,
                blob,
                entry.text_hash,
                entry.updated_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    /// Fetches a single tool embedding by `tool_key`.
    pub fn get_tool_embedding(&self, tool_key: &str) -> Result<Option<ToolEmbedding>> {
        let conn = self.lock_conn()?;
        let sql = format!("SELECT {TOOL_EMBEDDING_COLS} FROM tool_embeddings WHERE tool_key = ?1");
        let row = conn
            .query_row(&sql, params![tool_key], row_to_tool_embedding)
            .optional()?;
        Ok(row)
    }

    /// Lists tool embeddings optionally filtered by `domain_scope` and `embedder_id`.
    pub fn list_tool_embeddings(
        &self,
        domain_scope: Option<&str>,
        embedder_id: Option<&str>,
    ) -> Result<Vec<ToolEmbedding>> {
        let conn = self.lock_conn()?;
        let mut out = Vec::new();
        match (domain_scope, embedder_id) {
            (Some(scope), Some(emb)) => {
                let sql = format!(
                    "SELECT {TOOL_EMBEDDING_COLS} FROM tool_embeddings \
                     WHERE domain_scope = ?1 AND embedder_id = ?2 ORDER BY tool_key ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![scope, emb], row_to_tool_embedding)?;
                for row in rows {
                    out.push(row?);
                }
            }
            (Some(scope), None) => {
                let sql = format!(
                    "SELECT {TOOL_EMBEDDING_COLS} FROM tool_embeddings \
                     WHERE domain_scope = ?1 ORDER BY tool_key ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![scope], row_to_tool_embedding)?;
                for row in rows {
                    out.push(row?);
                }
            }
            (None, Some(emb)) => {
                let sql = format!(
                    "SELECT {TOOL_EMBEDDING_COLS} FROM tool_embeddings \
                     WHERE embedder_id = ?1 ORDER BY tool_key ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![emb], row_to_tool_embedding)?;
                for row in rows {
                    out.push(row?);
                }
            }
            (None, None) => {
                let sql = format!(
                    "SELECT {TOOL_EMBEDDING_COLS} FROM tool_embeddings ORDER BY tool_key ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map([], row_to_tool_embedding)?;
                for row in rows {
                    out.push(row?);
                }
            }
        }
        Ok(out)
    }

    /// Deletes all `tool_embeddings` rows belonging to `app_name`.
    pub fn delete_tool_embeddings_for_app(&self, app_name: &str) -> Result<usize> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "DELETE FROM tool_embeddings WHERE app_name = ?1",
            params![app_name],
        )?;
        Ok(affected)
    }
}

fn row_to_tool_embedding(r: &rusqlite::Row<'_>) -> rusqlite::Result<ToolEmbedding> {
    let source_kind_str: String = r.get(1)?;
    let source_kind = ToolEmbeddingSourceKind::parse(&source_kind_str).unwrap_or_else(|| {
        tracing::warn!(
            source_kind = %source_kind_str,
            "unknown tool_embeddings.source_kind in DB; defaulting to mcp_tool"
        );
        ToolEmbeddingSourceKind::McpTool
    });
    let blob: Vec<u8> = r.get(6)?;
    let updated_str: String = r.get(8)?;
    Ok(ToolEmbedding {
        tool_key: r.get(0)?,
        source_kind,
        app_name: r.get(2)?,
        domain_scope: r.get(3)?,
        embedder_id: r.get(4)?,
        dim: r.get(5)?,
        vec: le_bytes_to_f32_vec(&blob),
        text_hash: r.get(7)?,
        updated_at: parse_dt(&updated_str),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::InstalledApp;
    use tempfile::TempDir;

    #[test]
    fn tool_embeddings_crud_and_cascade_on_app_delete() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::open(
            &tmp.path().join("eaa_system.db"),
            &tmp.path().join("snaps"),
        )
        .unwrap();

        storage
            .upsert_installed_app(&InstalledApp::new("wordcraft", "word", "v1"))
            .unwrap();

        let emb = ToolEmbedding {
            tool_key: "word__read_document".to_string(),
            source_kind: ToolEmbeddingSourceKind::McpTool,
            app_name: "wordcraft".to_string(),
            domain_scope: "word".to_string(),
            embedder_id: "local-hash-384".to_string(),
            dim: 4,
            vec: vec![0.5, 0.5, 0.5, 0.5],
            text_hash: blake3::hash(b"word__read_document").to_hex().to_string(),
            updated_at: Utc::now(),
        };
        storage.upsert_tool_embedding(&emb).unwrap();

        let fetched = storage
            .get_tool_embedding("word__read_document")
            .unwrap()
            .unwrap();
        assert_eq!(fetched.source_kind, ToolEmbeddingSourceKind::McpTool);
        assert_eq!(fetched.dim, 4);
        assert_eq!(fetched.vec, vec![0.5, 0.5, 0.5, 0.5]);

        let listed = storage
            .list_tool_embeddings(Some("word"), Some("local-hash-384"))
            .unwrap();
        assert_eq!(listed.len(), 1);

        // Deleting installed_app cascades to tool_embeddings.
        assert!(storage.delete_installed_app("wordcraft").unwrap());
        assert_eq!(
            storage.get_tool_embedding("word__read_document").unwrap(),
            None
        );
    }

    #[test]
    fn tool_embeddings_rejects_unknown_app() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::open(
            &tmp.path().join("eaa_system.db"),
            &tmp.path().join("snaps"),
        )
        .unwrap();

        let emb = ToolEmbedding {
            tool_key: "ghost__cmd".to_string(),
            source_kind: ToolEmbeddingSourceKind::CliCommand,
            app_name: "missing_app".to_string(),
            domain_scope: "ghost".to_string(),
            embedder_id: "local-hash-384".to_string(),
            dim: 2,
            vec: vec![1.0, 0.0],
            text_hash: "abc".to_string(),
            updated_at: Utc::now(),
        };
        let err = storage.upsert_tool_embedding(&emb).unwrap_err();
        assert!(matches!(err, StorageError::InstalledAppNotFound(_)));
    }
}
