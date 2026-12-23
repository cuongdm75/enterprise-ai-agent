pub mod chunker;
pub mod documents_rag;
pub mod hybrid_search;
pub mod ingestor;
pub mod ooxml_fast;
#[cfg(test)]
mod phase23_tests;
pub mod storage_manager;
pub mod worker;

pub use chunker::{
    ChunkerConfig, DeckSlideData, GridSheetInfo, PdfBookmark, PdfPageInput, StructuredChunk,
    chunk_deck_slides, chunk_delimited_sheet, chunk_grid_sheet_csv, chunk_markdown,
    chunk_pdf_pages, chunk_word_inspect_json, compute_chunk_content_hash,
};
pub use hybrid_search::{
    DEFAULT_CANDIDATE_MULTIPLIER, DEFAULT_MIN_RRF_SCORE, DEFAULT_MIN_VEC_SIM_FALLBACK,
    DEFAULT_MIN_VEC_SIM_SEMANTIC, DEFAULT_RRF_K, HybridCitationHit, HybridSearchEngine,
    HybridSearchOptions, build_hybrid_fts_query,
};
pub use ingestor::{
    ActiveCliLookup, CraftDocumentIngestor, DocumentSourceKind, DrainReport, IngestOutcome,
    StaticCliLookup, StorageCliLookup,
};
pub use ooxml_fast::{is_ooxml_fast_path_eligible, try_extract_ooxml_chunks};
pub use storage_manager::{
    BackupMode, BackupReport, BundleManifest, ConflictPolicy, ExportReport, ExportScope,
    KnowledgeStorageManager, MergeReport, RestoreReport,
};
pub use worker::{IngestionHandle, IngestionJob, IngestionWorker, IngestionWorkerConfig};

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::UNIX_EPOCH;

use agent_storage::Storage;
use chrono::Utc;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

pub const DEFAULT_EMBED_DIM: usize = 384;
pub const DEFAULT_EMBEDDER_ID: &str = "local-hash-384";
pub const DEFAULT_WORKSPACE_ID: &str = "default";
pub const EPHEMERAL_RESEARCH_WORKSPACE_ID: &str = "ephemeral_research";
pub const KB_SCHEMA_VERSION: &str = "1";
pub(crate) const VECTOR_SPACE_VERSION_KEY: &str = "vector_space_version";
pub(crate) const CURRENT_VECTOR_SPACE_VERSION: &str = "local_fallback_v2";

const RRF_K: f64 = 60.0;
const MAX_KNOWLEDGE_FILE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_CHUNK_CHARS: usize = 2_400;
const CHUNK_OVERLAP_CHARS: usize = 200;
const DEFAULT_RAG_MAX_CHARS: usize = 5_600;
const DEFAULT_MAX_CHUNKS_PER_DOC: usize = 3;

static REGISTER_SQLITE_VEC: Once = Once::new();

/// Registers the `sqlite-vec` extension globally via `sqlite3_auto_extension` once per process.
/// Must be called before opening any SQLite connection that uses `vec0` virtual tables.
pub fn ensure_sqlite_vec_registered() {
    REGISTER_SQLITE_VEC.call_once(|| unsafe {
        type SqliteAutoExtFn = unsafe extern "C" fn(
            *mut rusqlite::ffi::sqlite3,
            *mut *mut std::ffi::c_char,
            *const rusqlite::ffi::sqlite3_api_routines,
        ) -> std::ffi::c_int;
        let init_fn: SqliteAutoExtFn =
            std::mem::transmute(sqlite_vec::sqlite3_vec_init as *const ());
        rusqlite::ffi::sqlite3_auto_extension(Some(init_fn));
    });
}

#[derive(Debug, Error)]
pub enum KnowledgeError {
    #[error("storage error: {0}")]
    Storage(#[from] agent_storage::StorageError),
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("zip error: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("knowledge sqlite mutex poisoned")]
    LockPoisoned,
    #[error("workspace not found: {0}")]
    WorkspaceNotFound(String),
    #[error("invalid bundle: {0}")]
    InvalidBundle(String),
    #[error("bundle integrity check failed: {0}")]
    IntegrityCheckFailed(String),
    #[error("pre-operation snapshot failed: {0}")]
    SnapshotFailed(String),
    #[error("invalid embedding dimension: {0}")]
    InvalidEmbedDim(usize),
    #[error("craft cli execution error: {0}")]
    CliExecution(String),
    #[error("embedding error: {0}")]
    Embedding(String),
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceRecord {
    pub id: String,
    pub name: String,
    pub root_path: Option<String>,
    pub description: String,
    pub tags_json: String,
    pub created_at: String,
    pub updated_at: String,
}

pub(crate) fn default_source_type() -> String {
    "local_file".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebDocumentInput {
    pub workspace_id: String,
    pub url: String,
    pub canonical_url: String,
    pub title: String,
    pub domain: String,
    pub markdown: String,
    pub fetched_at: String,
    pub ttl_hours: Option<u64>,
    pub tag: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentRecord {
    pub id: String,
    pub workspace_id: String,
    pub file_path: String,
    pub file_name: String,
    pub ext: String,
    pub app_source: String,
    pub blake3_hash: String,
    pub size_bytes: i64,
    pub mtime_secs: i64,
    pub tag: String,
    pub index_status: String,
    pub required_app: Option<String>,
    pub chunk_count: i64,
    pub indexed_at: Option<String>,
    #[serde(default = "default_source_type")]
    pub source_type: String,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub fetched_at: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewIndexingQueueItem {
    pub doc_id: Option<String>,
    pub workspace_id: String,
    pub file_path: String,
    pub required_app: String,
    pub reason: String,
    pub status: String,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexingQueueItem {
    pub id: i64,
    pub doc_id: Option<String>,
    pub workspace_id: String,
    pub file_path: String,
    pub required_app: String,
    pub reason: String,
    pub status: String,
    pub retry_count: i64,
    pub last_error: Option<String>,
    pub enqueued_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LegacyMigrationReport {
    pub migrated_docs: usize,
    pub migrated_chunks: usize,
    pub skipped_existing_docs: usize,
}

struct WalCheckpointGuard(Arc<Mutex<Connection>>);

impl Drop for WalCheckpointGuard {
    fn drop(&mut self) {
        if let Ok(conn) = self.0.lock() {
            let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        }
    }
}

/// Standalone Knowledge Base store backed by `eaa_knowledge.db` (independent SQLite connection).
#[derive(Clone)]
pub struct KnowledgeStore {
    kb_path: PathBuf,
    conn: Arc<Mutex<Connection>>,
    _wal_guard: Arc<WalCheckpointGuard>,
    mutation_epoch: Arc<AtomicU64>,
    embedder_dim: usize,
}

impl KnowledgeStore {
    /// Opens (or creates) `eaa_knowledge.db` directly with the default 384-dim `chunks_vec` table.
    pub fn open(kb_path: &Path) -> Result<Self> {
        Self::open_with_dim(kb_path, DEFAULT_EMBED_DIM)
    }

    /// Opens (or creates) `eaa_knowledge.db` with an explicit embedding vector dimension.
    pub fn open_with_dim(kb_path: &Path, embedder_dim: usize) -> Result<Self> {
        if embedder_dim == 0 {
            return Err(KnowledgeError::InvalidEmbedDim(embedder_dim));
        }
        ensure_sqlite_vec_registered();
        if let Some(parent) = kb_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let mut conn = Connection::open(kb_path)?;
        apply_knowledge_pragmas(&conn)?;
        apply_knowledge_schema(&conn, embedder_dim, true)?;
        ensure_default_workspace(&conn)?;

        let (_, actual_dim) = read_kb_meta(&conn)?;
        let reembedded = reembed_legacy_vectors_if_needed(&mut conn, actual_dim)?;
        if reembedded > 0 {
            let _ = conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()));
        }
        let conn_arc = Arc::new(Mutex::new(conn));
        Ok(Self {
            kb_path: kb_path.to_path_buf(),
            _wal_guard: Arc::new(WalCheckpointGuard(Arc::clone(&conn_arc))),
            conn: conn_arc,
            mutation_epoch: Arc::new(AtomicU64::new(1)),
            embedder_dim: actual_dim,
        })
    }

    /// Opens an in-memory `KnowledgeStore` (useful for isolated unit tests).
    pub fn open_in_memory() -> Result<Self> {
        Self::open_in_memory_with_dim(DEFAULT_EMBED_DIM)
    }

    pub fn open_in_memory_with_dim(embedder_dim: usize) -> Result<Self> {
        if embedder_dim == 0 {
            return Err(KnowledgeError::InvalidEmbedDim(embedder_dim));
        }
        ensure_sqlite_vec_registered();
        let mut conn = Connection::open_in_memory()?;
        apply_knowledge_pragmas(&conn)?;
        apply_knowledge_schema(&conn, embedder_dim, true)?;
        ensure_default_workspace(&conn)?;
        let _ = reembed_legacy_vectors_if_needed(&mut conn, embedder_dim)?;
        let conn_arc = Arc::new(Mutex::new(conn));
        Ok(Self {
            kb_path: PathBuf::from(":memory:"),
            _wal_guard: Arc::new(WalCheckpointGuard(Arc::clone(&conn_arc))),
            conn: conn_arc,
            mutation_epoch: Arc::new(AtomicU64::new(1)),
            embedder_dim,
        })
    }

    /// Backward-compatible adapter for callers holding `agent_storage::Storage`.
    ///
    /// Opens an **independent** SQLite connection to sibling `eaa_knowledge.db` in the same
    /// directory as `Storage`'s database file (never sharing `Storage`'s SQLite connection).
    /// If `Storage`'s database file contains legacy `knowledge_chunks` and `eaa_knowledge.db`
    /// is empty, automatically migrates legacy chunks into `eaa_knowledge.db`.
    pub fn new(storage: Storage) -> Result<Self> {
        let storage_db_path: Option<PathBuf> = storage.with_conn(|conn| {
            let mut stmt = conn.prepare("PRAGMA database_list")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let name: String = row.get(1)?;
                if name == "main" {
                    let file: String = row.get(2)?;
                    if !file.is_empty() {
                        return Ok(Some(PathBuf::from(file)));
                    }
                }
            }
            Ok(None)
        })?;

        let Some(sys_path) = storage_db_path else {
            return Self::open_in_memory();
        };

        let kb_path = sys_path
            .parent()
            .map(|p| p.join("eaa_knowledge.db"))
            .unwrap_or_else(|| PathBuf::from("eaa_knowledge.db"));
        let store = Self::open(&kb_path)?;

        // Auto-migrate legacy `knowledge_chunks` from `sys_path` if `eaa_knowledge.db` is empty.
        let has_docs: i64 = store.with_conn(|conn| {
            let count: i64 =
                conn.query_row("SELECT COUNT(*) FROM documents", [], |r| r.get(0))?;
            Ok(count)
        })?;
        if has_docs == 0 && sys_path != kb_path && sys_path.exists() {
            let _ = store.migrate_from_legacy_state_db(&sys_path)?;
        }

        Ok(store)
    }

    pub fn kb_path(&self) -> &Path {
        &self.kb_path
    }

    pub fn embedder_dim(&self) -> usize {
        self.embedder_dim
    }

    pub fn mutation_epoch(&self) -> u64 {
        self.mutation_epoch.load(Ordering::Acquire)
    }

    pub(crate) fn bump_mutation_epoch(&self) {
        self.mutation_epoch.fetch_add(1, Ordering::AcqRel);
    }

    /// Runs a SQLite WAL checkpoint (`PASSIVE` or `TRUNCATE`) on `eaa_knowledge.db`.
    pub fn checkpoint_wal(&self, truncate: bool) -> Result<()> {
        let conn = self.lock_conn()?;
        let sql = if truncate {
            "PRAGMA wal_checkpoint(TRUNCATE)"
        } else {
            "PRAGMA wal_checkpoint(PASSIVE)"
        };
        let _: (i64, i64, i64) =
            conn.query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(())
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.conn.lock().map_err(|_| KnowledgeError::LockPoisoned)
    }

    pub fn with_conn<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Connection) -> Result<T>,
    {
        let conn = self.lock_conn()?;
        f(&conn)
    }

    pub(crate) fn with_conn_mut<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut Connection) -> Result<T>,
    {
        let mut conn = self.lock_conn()?;
        f(&mut conn)
    }

    /// Creates a [`HybridSearchEngine`] bound to this store.
    pub fn hybrid_search_engine(&self) -> HybridSearchEngine {
        HybridSearchEngine::new(self.clone())
    }

    /// Creates a [`KnowledgeStorageManager`] sharing this store's live connection handle.
    pub fn storage_manager(&self, backups_dir: PathBuf) -> KnowledgeStorageManager {
        KnowledgeStorageManager::new(
            self.kb_path.clone(),
            backups_dir,
            Arc::clone(&self.conn),
            Arc::clone(&self.mutation_epoch),
            self.embedder_dim,
        )
    }

    /// Creates or retrieves a workspace record in `eaa_knowledge.db`.
    pub fn ensure_workspace(
        &self,
        id: &str,
        name: &str,
        root_path: Option<&Path>,
    ) -> Result<WorkspaceRecord> {
        let now = Utc::now().to_rfc3339();
        let root_str = root_path.map(|p| p.to_string_lossy().to_string());
        let conn = self.lock_conn()?;
        if let Some(ref rs) = root_str
            && let Some(existing) = conn
                .query_row(
                    "SELECT id, name, root_path, description, tags_json, created_at, updated_at FROM workspaces WHERE root_path = ?1",
                    params![rs],
                    |r| {
                        Ok(WorkspaceRecord {
                            id: r.get(0)?,
                            name: r.get(1)?,
                            root_path: r.get(2)?,
                            description: r.get(3)?,
                            tags_json: r.get(4)?,
                            created_at: r.get(5)?,
                            updated_at: r.get(6)?,
                        })
                    },
                )
                .optional()?
        {
            return Ok(existing);
        }
        conn.execute(
            r#"
            INSERT OR IGNORE INTO workspaces (id, name, root_path, description, tags_json, created_at, updated_at)
            VALUES (?1, ?2, ?3, '', '[]', ?4, ?4)
            "#,
            params![id, name, root_str, now],
        )?;
        let rec = conn.query_row(
            "SELECT id, name, root_path, description, tags_json, created_at, updated_at FROM workspaces WHERE id = ?1",
            params![id],
            |r| {
                Ok(WorkspaceRecord {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    root_path: r.get(2)?,
                    description: r.get(3)?,
                    tags_json: r.get(4)?,
                    created_at: r.get(5)?,
                    updated_at: r.get(6)?,
                })
            },
        )?;
        Ok(rec)
    }

    pub fn list_workspaces(&self) -> Result<Vec<WorkspaceRecord>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, name, root_path, description, tags_json, created_at, updated_at FROM workspaces ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(WorkspaceRecord {
                id: r.get(0)?,
                name: r.get(1)?,
                root_path: r.get(2)?,
                description: r.get(3)?,
                tags_json: r.get(4)?,
                created_at: r.get(5)?,
                updated_at: r.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn delete_workspace(&self, workspace_id: &str) -> Result<bool> {
        let deleted = {
            let mut conn = self.lock_conn()?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "DELETE FROM chunks_vec WHERE workspace_id = ?1",
                params![workspace_id],
            )?;
            let deleted =
                tx.execute("DELETE FROM workspaces WHERE id = ?1", params![workspace_id])?;
            tx.commit()?;
            deleted > 0
        };
        if deleted {
            self.bump_mutation_epoch();
        }
        Ok(deleted)
    }

    pub fn list_documents(&self, workspace_id: Option<&str>) -> Result<Vec<DocumentRecord>> {
        let conn = self.lock_conn()?;
        let mut out = Vec::new();
        if let Some(ws_id) = workspace_id {
            let mut stmt = conn.prepare(
                r#"
                SELECT id, workspace_id, file_path, file_name, ext, app_source, blake3_hash,
                       size_bytes, mtime_secs, tag, index_status, required_app, chunk_count, indexed_at,
                       source_type, source_url, domain, fetched_at, expires_at
                FROM documents
                WHERE workspace_id = ?1
                ORDER BY file_path ASC
                "#,
            )?;
            let rows = stmt.query_map(params![ws_id], map_doc_row)?;
            for row in rows {
                out.push(row?);
            }
        } else {
            let mut stmt = conn.prepare(
                r#"
                SELECT id, workspace_id, file_path, file_name, ext, app_source, blake3_hash,
                       size_bytes, mtime_secs, tag, index_status, required_app, chunk_count, indexed_at,
                       source_type, source_url, domain, fetched_at, expires_at
                FROM documents
                ORDER BY workspace_id ASC, file_path ASC
                "#,
            )?;
            let rows = stmt.query_map([], map_doc_row)?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    /// Ingests an extracted web research document into `eaa_knowledge.db`, chunking its
    /// Markdown via `chunk_markdown` and indexing into `document_chunks`, `chunks_fts`, and
    /// `chunks_vec`.
    ///
    /// Returns `(doc_id, chunk_count)`.
    pub fn ingest_web_document(
        &self,
        input: &WebDocumentInput,
        embeddings: Option<&[Vec<f32>]>,
    ) -> Result<(String, usize)> {
        let workspace_id = {
            let trimmed = input.workspace_id.trim();
            if trimmed.is_empty() {
                EPHEMERAL_RESEARCH_WORKSPACE_ID
            } else {
                trimmed
            }
        };
        let canonical = {
            let c = input.canonical_url.trim();
            if c.is_empty() {
                input.url.trim()
            } else {
                c
            }
        };
        if canonical.is_empty() {
            return Err(KnowledgeError::InvalidBundle(
                "web document URL must not be empty".to_string(),
            ));
        }
        let source_url = {
            let u = input.url.trim();
            if u.is_empty() { canonical } else { u }
        };
        let title = {
            let t = input.title.trim();
            if t.is_empty() { canonical } else { t }
        };
        let domain = input.domain.trim().to_ascii_lowercase();
        let fetched_at = {
            let f = input.fetched_at.trim();
            if f.is_empty() {
                Utc::now().to_rfc3339()
            } else {
                f.to_string()
            }
        };
        let tag = input
            .tag
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("WebResearch");
        let expires_at = input.ttl_hours.map(|hours| {
            let clamped = i64::try_from(hours).unwrap_or(24 * 365).clamp(1, 24 * 365);
            (Utc::now() + chrono::Duration::hours(clamped)).to_rfc3339()
        });

        let chunks = chunk_markdown(&input.markdown, &ChunkerConfig::default());
        let target_dim = self.embedder_dim;

        let encoded_blobs: Vec<Vec<u8>> = if let Some(provided) = embeddings {
            if provided.len() != chunks.len() {
                return Err(KnowledgeError::Embedding(format!(
                    "web document embedding count mismatch: expected {}, got {}",
                    chunks.len(),
                    provided.len()
                )));
            }
            provided
                .iter()
                .map(|raw_vec| {
                    let mut normalized = raw_vec.clone();
                    normalize_web_embedding(&mut normalized, target_dim);
                    encode_vec_slice(&normalized)
                })
                .collect()
        } else {
            let local = llm_gateway::LocalFallbackEmbedder::with_dim(target_dim);
            chunks
                .iter()
                .map(|c| {
                    let mut vec = local.embed_one(&format!("{}\n{}", c.structural_path, c.content));
                    normalize_web_embedding(&mut vec, target_dim);
                    encode_vec_slice(&vec)
                })
                .collect()
        };

        let blake3_hash = blake3::hash(input.markdown.as_bytes()).to_hex().to_string();
        let size_bytes = i64::try_from(input.markdown.len()).unwrap_or(i64::MAX);
        let now = Utc::now().to_rfc3339();
        let mtime_secs = Utc::now().timestamp();

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let ws_name = if workspace_id == EPHEMERAL_RESEARCH_WORKSPACE_ID {
            "Ephemeral Web Research"
        } else {
            workspace_id
        };
        tx.execute(
            r#"
            INSERT OR IGNORE INTO workspaces (id, name, root_path, description, tags_json, created_at, updated_at)
            VALUES (?1, ?2, NULL, '', '[]', ?3, ?3)
            "#,
            params![workspace_id, ws_name, &now],
        )?;

        let existing_doc_id: Option<String> = tx
            .query_row(
                "SELECT id FROM documents WHERE workspace_id = ?1 AND file_path = ?2",
                params![workspace_id, canonical],
                |r| r.get(0),
            )
            .optional()?;
        let doc_id = existing_doc_id.unwrap_or_else(|| Uuid::new_v4().to_string());

        tx.execute(
            "DELETE FROM chunks_vec WHERE chunk_id IN (SELECT id FROM document_chunks WHERE doc_id = ?1)",
            params![&doc_id],
        )?;
        tx.execute(
            "DELETE FROM document_chunks WHERE doc_id = ?1",
            params![&doc_id],
        )?;

        tx.execute(
            r#"
            INSERT INTO documents (
                id, workspace_id, file_path, rel_path, file_name, ext, app_source,
                blake3_hash, size_bytes, mtime_secs, tag, index_status, required_app,
                error_message, chunk_count, indexed_at, created_at, updated_at,
                source_type, source_url, domain, fetched_at, expires_at
            ) VALUES (?1, ?2, ?3, NULL, ?4, 'web', 'web_research', ?5, ?6, ?7, ?8, 'indexed', NULL, NULL, ?9, ?10, ?10, ?10, 'web_research', ?11, ?12, ?13, ?14)
            ON CONFLICT(workspace_id, file_path) DO UPDATE SET
                file_name = excluded.file_name,
                app_source = excluded.app_source,
                blake3_hash = excluded.blake3_hash,
                size_bytes = excluded.size_bytes,
                mtime_secs = excluded.mtime_secs,
                tag = excluded.tag,
                index_status = 'indexed',
                required_app = NULL,
                error_message = NULL,
                chunk_count = excluded.chunk_count,
                indexed_at = excluded.indexed_at,
                updated_at = excluded.updated_at,
                source_type = excluded.source_type,
                source_url = excluded.source_url,
                domain = excluded.domain,
                fetched_at = excluded.fetched_at,
                expires_at = excluded.expires_at
            "#,
            params![
                &doc_id,
                workspace_id,
                canonical,
                title,
                &blake3_hash,
                size_bytes,
                mtime_secs,
                tag,
                chunks.len() as i64,
                &now,
                source_url,
                if domain.is_empty() { None } else { Some(domain.as_str()) },
                &fetched_at,
                expires_at.as_deref(),
            ],
        )?;

        let actual_doc_id: String = tx.query_row(
            "SELECT id FROM documents WHERE workspace_id = ?1 AND file_path = ?2",
            params![workspace_id, canonical],
            |r| r.get(0),
        )?;

        for (idx, chunk) in chunks.iter().enumerate() {
            let chunk_uid = Uuid::new_v4().to_string();
            let fh = fold_vi_ascii(&chunk.heading);
            let fc = fold_vi_ascii(&chunk.content);
            let char_count = chunk.content.chars().count() as i64;
            let token_estimate = (char_count / 4).max(1);

            tx.execute(
                r#"
                INSERT INTO document_chunks (
                    chunk_uid, doc_id, workspace_id, chunk_index, structural_path,
                    heading, content, content_hash, folded_heading, folded_content,
                    token_estimate, char_count, metadata_json, created_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
                "#,
                params![
                    &chunk_uid,
                    &actual_doc_id,
                    workspace_id,
                    idx as i64,
                    &chunk.structural_path,
                    &chunk.heading,
                    &chunk.content,
                    &chunk.content_hash,
                    &fh,
                    &fc,
                    token_estimate,
                    char_count,
                    chunk.metadata_json.as_deref(),
                    &now,
                ],
            )?;
            let chunk_rowid = tx.last_insert_rowid();
            if let Some(blob) = encoded_blobs.get(idx) {
                tx.execute(
                    "INSERT INTO chunks_vec (chunk_id, workspace_id, embedding) VALUES (?1, ?2, ?3)",
                    params![chunk_rowid, workspace_id, blob],
                )?;
            }
        }

        tx.commit()?;
        drop(conn);
        self.bump_mutation_epoch();
        Ok((actual_doc_id, chunks.len()))
    }

    /// Purges expired ephemeral `web_research` documents (`expires_at <= now`) while
    /// skipping permanent/promoted documents where `expires_at IS NULL`.
    pub fn purge_expired_web_documents(&self) -> Result<usize> {
        let now = Utc::now().to_rfc3339();
        let deleted = {
            let mut conn = self.lock_conn()?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                r#"
                DELETE FROM chunks_vec
                WHERE chunk_id IN (
                    SELECT c.id
                    FROM document_chunks c
                    JOIN documents d ON d.id = c.doc_id
                    WHERE d.source_type = 'web_research'
                      AND d.expires_at IS NOT NULL
                      AND d.expires_at <= ?1
                )
                "#,
                params![&now],
            )?;
            let deleted = tx.execute(
                r#"
                DELETE FROM documents
                WHERE source_type = 'web_research'
                  AND expires_at IS NOT NULL
                  AND expires_at <= ?1
                "#,
                params![&now],
            )?;
            tx.commit()?;
            if deleted > 0 {
                let _ = conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()));
            }
            deleted
        };
        if deleted > 0 {
            self.bump_mutation_epoch();
        }
        Ok(deleted)
    }

    /// Promotes an ephemeral web research document into a permanent user workspace
    /// (`expires_at = NULL`, updating `workspace_id` across `documents`, `document_chunks`,
    /// and `chunks_vec`).
    pub fn promote_web_document(&self, doc_id: &str, target_workspace_id: &str) -> Result<bool> {
        let trimmed_doc = doc_id.trim();
        if trimmed_doc.is_empty() {
            return Ok(false);
        }
        let target_ws = {
            let trimmed = target_workspace_id.trim();
            if trimmed.is_empty() {
                DEFAULT_WORKSPACE_ID
            } else {
                trimmed
            }
        };
        let now = Utc::now().to_rfc3339();

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let existing: Option<(String, String)> = tx
            .query_row(
                "SELECT workspace_id, file_path FROM documents WHERE id = ?1",
                params![trimmed_doc],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((old_ws, file_path)) = existing else {
            return Ok(false);
        };

        tx.execute(
            r#"
            INSERT OR IGNORE INTO workspaces (id, name, root_path, description, tags_json, created_at, updated_at)
            VALUES (?1, ?2, NULL, '', '[]', ?3, ?3)
            "#,
            params![target_ws, target_ws, &now],
        )?;

        if old_ws != target_ws {
            // Remove any prior copy at `(target_ws, file_path)` to avoid UNIQUE constraint conflict.
            if let Some(dup_id) = tx
                .query_row(
                    "SELECT id FROM documents WHERE workspace_id = ?1 AND file_path = ?2 AND id != ?3",
                    params![target_ws, &file_path, trimmed_doc],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                tx.execute(
                    "DELETE FROM chunks_vec WHERE chunk_id IN (SELECT id FROM document_chunks WHERE doc_id = ?1)",
                    params![&dup_id],
                )?;
                tx.execute("DELETE FROM documents WHERE id = ?1", params![&dup_id])?;
            }
        }

        tx.execute(
            "UPDATE documents SET workspace_id = ?2, expires_at = NULL, updated_at = ?3 WHERE id = ?1",
            params![trimmed_doc, target_ws, &now],
        )?;

        if old_ws != target_ws {
            tx.execute(
                "UPDATE document_chunks SET workspace_id = ?2 WHERE doc_id = ?1",
                params![trimmed_doc, target_ws],
            )?;

            let vec_rows: Vec<(i64, Vec<u8>)> = {
                let mut stmt = tx.prepare(
                    r#"
                    SELECT v.chunk_id, v.embedding
                    FROM chunks_vec v
                    JOIN document_chunks c ON c.id = v.chunk_id
                    WHERE c.doc_id = ?1
                    "#,
                )?;
                let mut rows = stmt.query(params![trimmed_doc])?;
                let mut out = Vec::new();
                while let Some(r) = rows.next()? {
                    out.push((r.get(0)?, r.get(1)?));
                }
                out
            };
            tx.execute(
                "DELETE FROM chunks_vec WHERE chunk_id IN (SELECT id FROM document_chunks WHERE doc_id = ?1)",
                params![trimmed_doc],
            )?;
            let mut ins_vec = tx.prepare(
                "INSERT INTO chunks_vec (chunk_id, workspace_id, embedding) VALUES (?1, ?2, ?3)",
            )?;
            for (chunk_id, blob) in vec_rows {
                ins_vec.execute(params![chunk_id, target_ws, blob])?;
            }
        }

        tx.commit()?;
        drop(conn);
        self.bump_mutation_epoch();
        Ok(true)
    }

    pub fn enqueue_indexing(&self, item: &NewIndexingQueueItem) -> Result<i64> {
        let now = Utc::now().to_rfc3339();
        let conn = self.lock_conn()?;
        conn.execute(
            r#"
            INSERT INTO indexing_queue (
                doc_id, workspace_id, file_path, required_app, reason, status,
                retry_count, last_error, enqueued_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?8, ?8)
            ON CONFLICT(workspace_id, file_path) DO UPDATE SET
                doc_id = excluded.doc_id,
                required_app = excluded.required_app,
                reason = excluded.reason,
                status = excluded.status,
                last_error = excluded.last_error,
                updated_at = excluded.updated_at
            "#,
            params![
                item.doc_id,
                item.workspace_id,
                item.file_path,
                item.required_app,
                item.reason,
                item.status,
                item.last_error,
                now
            ],
        )?;
        let id: i64 = conn.query_row(
            "SELECT id FROM indexing_queue WHERE workspace_id = ?1 AND file_path = ?2",
            params![item.workspace_id, item.file_path],
            |r| r.get(0),
        )?;
        Ok(id)
    }

    pub fn list_pending_queue(&self, required_app: Option<&str>) -> Result<Vec<IndexingQueueItem>> {
        let conn = self.lock_conn()?;
        let mut out = Vec::new();
        if let Some(app) = required_app {
            let mut stmt = conn.prepare(
                r#"
                SELECT id, doc_id, workspace_id, file_path, required_app, reason, status,
                       retry_count, last_error, enqueued_at, updated_at
                FROM indexing_queue
                WHERE required_app = ?1
                ORDER BY id ASC
                "#,
            )?;
            let rows = stmt.query_map(params![app], map_queue_row)?;
            for r in rows {
                out.push(r?);
            }
        } else {
            let mut stmt = conn.prepare(
                r#"
                SELECT id, doc_id, workspace_id, file_path, required_app, reason, status,
                       retry_count, last_error, enqueued_at, updated_at
                FROM indexing_queue
                ORDER BY id ASC
                "#,
            )?;
            let rows = stmt.query_map([], map_queue_row)?;
            for r in rows {
                out.push(r?);
            }
        }
        Ok(out)
    }

    /// Migrates legacy `knowledge_files` / `knowledge_chunks` from an older `state.db`
    /// into `eaa_knowledge.db` under the `"default"` workspace, re-embedding into `chunks_vec`.
    pub fn migrate_from_legacy_state_db(
        &self,
        legacy_state_db_path: &Path,
    ) -> Result<LegacyMigrationReport> {
        if !legacy_state_db_path.exists() {
            return Ok(LegacyMigrationReport::default());
        }
        ensure_sqlite_vec_registered();

        let legacy_conn = Connection::open_with_flags(
            legacy_state_db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;

        let has_legacy_chunks: bool = legacy_conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'knowledge_chunks'",
                [],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);
        if !has_legacy_chunks {
            return Ok(LegacyMigrationReport::default());
        }

        // Check if `tag` column exists on legacy `knowledge_chunks`
        let mut col_stmt = legacy_conn.prepare("PRAGMA table_info(knowledge_chunks)")?;
        let cols: HashSet<String> = col_stmt
            .query_map([], |r| r.get::<_, String>(1))?
            .filter_map(|r| r.ok())
            .collect();
        drop(col_stmt);
        let has_tag_col = cols.contains("tag");

        let has_legacy_files: bool = legacy_conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'knowledge_files'",
                [],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);

        let mut file_meta: HashMap<String, (String, i64, i64)> = HashMap::new();
        if has_legacy_files {
            let mut fstmt =
                legacy_conn.prepare("SELECT file_path, tag, mtime_secs, size_bytes FROM knowledge_files")?;
            let frows = fstmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?;
            for row in frows {
                let (fp, tag, mtime, size) = row?;
                file_meta.insert(fp, (tag, mtime, size));
            }
        }

        struct LegacyChunk {
            id: String,
            file_path: String,
            heading: String,
            content: String,
            tag: String,
        }

        let mut grouped: HashMap<String, Vec<LegacyChunk>> = HashMap::new();
        let query_sql = if has_tag_col {
            "SELECT id, file_path, heading, content, tag FROM knowledge_chunks ORDER BY rowid ASC"
        } else {
            "SELECT id, file_path, heading, content, 'SOP' AS tag FROM knowledge_chunks ORDER BY rowid ASC"
        };
        {
            let mut cstmt = legacy_conn.prepare(query_sql)?;
            let crows = cstmt.query_map([], |r| {
                Ok(LegacyChunk {
                    id: r.get(0)?,
                    file_path: r.get(1)?,
                    heading: r.get(2)?,
                    content: r.get(3)?,
                    tag: r.get(4)?,
                })
            })?;
            for row in crows {
                let chunk = row?;
                grouped
                    .entry(chunk.file_path.clone())
                    .or_default()
                    .push(chunk);
            }
        }
        drop(legacy_conn);

        if grouped.is_empty() {
            return Ok(LegacyMigrationReport::default());
        }

        let mut conn = self.lock_conn()?;
        ensure_default_workspace(&conn)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = Utc::now().to_rfc3339();
        let mut report = LegacyMigrationReport::default();

        for (file_path, chunks) in grouped {
            let already_exists: bool = tx
                .query_row(
                    "SELECT 1 FROM documents WHERE workspace_id = ?1 AND file_path = ?2",
                    params![DEFAULT_WORKSPACE_ID, &file_path],
                    |_| Ok(true),
                )
                .optional()?
                .unwrap_or(false);
            if already_exists {
                report.skipped_existing_docs += 1;
                continue;
            }

            let path_ref = Path::new(&file_path);
            let file_name = path_ref
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&file_path)
                .to_string();
            let ext = path_ref
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();

            let (tag, mtime_secs, size_bytes) = file_meta
                .get(&file_path)
                .cloned()
                .unwrap_or_else(|| {
                    let t = chunks
                        .first()
                        .map(|c| c.tag.clone())
                        .unwrap_or_else(default_tag);
                    let (mt, sz) = file_stamp(path_ref);
                    (t, mt, sz)
                });

            let (blake3_hash, index_status) = if path_ref.is_file() {
                match blake3_file_hex(path_ref) {
                    Ok(h) => (h, "indexed"),
                    Err(_) => {
                        let mut hasher = blake3::Hasher::new();
                        for c in &chunks {
                            hasher.update(c.content.as_bytes());
                        }
                        (hasher.finalize().to_hex().to_string(), "stale")
                    }
                }
            } else {
                let mut hasher = blake3::Hasher::new();
                for c in &chunks {
                    hasher.update(c.content.as_bytes());
                }
                (hasher.finalize().to_hex().to_string(), "stale")
            };

            let doc_id = Uuid::new_v4().to_string();
            let chunk_count = chunks.len() as i64;
            tx.execute(
                r#"
                INSERT INTO documents (
                    id, workspace_id, file_path, rel_path, file_name, ext, app_source,
                    blake3_hash, size_bytes, mtime_secs, tag, index_status, required_app,
                    error_message, chunk_count, indexed_at, created_at, updated_at
                ) VALUES (?1, ?2, ?3, NULL, ?4, ?5, 'native_text', ?6, ?7, ?8, ?9, ?10, NULL, NULL, ?11, ?12, ?12, ?12)
                "#,
                params![
                    &doc_id,
                    DEFAULT_WORKSPACE_ID,
                    &file_path,
                    &file_name,
                    &ext,
                    &blake3_hash,
                    size_bytes,
                    mtime_secs,
                    &tag,
                    index_status,
                    chunk_count,
                    &now,
                ],
            )?;

            for (idx, chunk) in chunks.into_iter().enumerate() {
                let fh = fold_vi_ascii(&chunk.heading);
                let fc = fold_vi_ascii(&chunk.content);
                let content_hash = blake3::hash(chunk.content.as_bytes()).to_hex().to_string();
                let char_count = chunk.content.chars().count() as i64;
                let token_estimate = (char_count / 4).max(1);
                let chunk_uid = if chunk.id.trim().is_empty() {
                    Uuid::new_v4().to_string()
                } else {
                    chunk.id
                };
                // Ensure chunk_uid uniqueness
                let uid_exists: bool = tx
                    .query_row(
                        "SELECT 1 FROM document_chunks WHERE chunk_uid = ?1",
                        params![&chunk_uid],
                        |_| Ok(true),
                    )
                    .optional()?
                    .unwrap_or(false);
                let final_uid = if uid_exists {
                    Uuid::new_v4().to_string()
                } else {
                    chunk_uid
                };

                tx.execute(
                    r#"
                    INSERT INTO document_chunks (
                        chunk_uid, doc_id, workspace_id, chunk_index, structural_path,
                        heading, content, content_hash, folded_heading, folded_content,
                        token_estimate, char_count, metadata_json, created_at
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL, ?13)
                    "#,
                    params![
                        &final_uid,
                        &doc_id,
                        DEFAULT_WORKSPACE_ID,
                        idx as i64,
                        &chunk.heading,
                        &chunk.heading,
                        &chunk.content,
                        &content_hash,
                        &fh,
                        &fc,
                        token_estimate,
                        char_count,
                        &now,
                    ],
                )?;
                let chunk_rowid = tx.last_insert_rowid();
                let emb = embed_text_dim(
                    &format!("{}\n{}", chunk.heading, chunk.content),
                    self.embedder_dim,
                );
                let blob = encode_vec_slice(&emb);
                tx.execute(
                    "INSERT INTO chunks_vec (chunk_id, workspace_id, embedding) VALUES (?1, ?2, ?3)",
                    params![chunk_rowid, DEFAULT_WORKSPACE_ID, blob],
                )?;
                report.migrated_chunks += 1;
            }
            report.migrated_docs += 1;
        }

        tx.commit()?;
        if report.migrated_docs > 0 {
            let _ = conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()));
        }
        drop(conn);
        if report.migrated_docs > 0 {
            self.bump_mutation_epoch();
        }
        Ok(report)
    }

    pub fn index_dir(&self, dir: &Path) -> Result<usize> {
        self.index_dir_with_tag(dir, "SOP")
    }

    /// Indexes a personal documents directory into `eaa_knowledge.db` (`documents_rag`).
    ///
    /// Strictly scoped to personal/enterprise documents (`documents_rag`); never used for MCP tool indexing.
    pub fn index_documents_dir(&self, dir: &Path) -> Result<usize> {
        self.index_dir(dir)
    }

    pub fn index_dir_with_tag(&self, dir: &Path, tag: &str) -> Result<usize> {
        self.index_dir_in_workspace(DEFAULT_WORKSPACE_ID, dir, tag)
    }

    /// Indexes plain-text documents in `dir` into the specified workspace inside `eaa_knowledge.db`.
    pub fn index_dir_in_workspace(
        &self,
        workspace_id: &str,
        dir: &Path,
        tag: &str,
    ) -> Result<usize> {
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

        struct PreparedChunk {
            structural_path: String,
            heading: String,
            content: String,
            content_hash: String,
            folded_heading: String,
            folded_content: String,
            token_estimate: i64,
            char_count: i64,
            embedding_blob: Vec<u8>,
        }

        struct PreparedDoc {
            old_doc_id: Option<String>,
            abs_str: String,
            rel_path: Option<String>,
            file_name: String,
            ext: String,
            blake3_hash: String,
            size_bytes: i64,
            mtime_secs: i64,
            chunks: Vec<PreparedChunk>,
        }

        let now = Utc::now().to_rfc3339();
        let (tracked_paths, existing_by_path) = {
            let conn = self.lock_conn()?;
            let mut tracked = Vec::new();
            if dir_prefix.is_some() {
                let mut existing_stmt = conn.prepare(
                    "SELECT id, file_path FROM documents WHERE workspace_id = ?1 AND tag = ?2",
                )?;
                tracked = existing_stmt
                    .query_map(params![workspace_id, &normalized_tag], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })?
                    .filter_map(|r| r.ok())
                    .collect();
            }

            let mut existing_map: HashMap<String, (String, String, i64, i64, i64)> = HashMap::new();
            let mut stmt = conn.prepare(
                "SELECT id, file_path, tag, mtime_secs, size_bytes, chunk_count FROM documents WHERE workspace_id = ?1",
            )?;
            let rows = stmt.query_map(params![workspace_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            })?;
            for row in rows {
                let (id, fp, prev_tag, prev_mtime, prev_size, prev_chunks) = row?;
                existing_map.insert(fp, (id, prev_tag, prev_mtime, prev_size, prev_chunks));
            }
            (tracked, existing_map)
        };

        let mut chunks_added = 0usize;
        let mut prepared_docs: Vec<PreparedDoc> = Vec::new();

        // Read, hash, chunk, and embed outside the SQLite connection lock.
        for (abs_str, mtime_secs, size_bytes, abs) in &current_files {
            let existing = existing_by_path.get(abs_str);
            if let Some((_, prev_tag, prev_mtime, prev_size, prev_chunks)) = existing
                && prev_tag == &normalized_tag
                && *prev_mtime == *mtime_secs
                && *prev_size == *size_bytes
                && *prev_chunks > 0
            {
                chunks_added += *prev_chunks as usize;
                continue;
            }

            let text = read_knowledge_file_bounded(abs)?;
            let blake3_hash = blake3_file_hex(abs)?;
            let sections = split_by_headings(&text);

            let file_name = abs
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(abs_str)
                .to_string();
            let ext = abs
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            let rel_path = dir_prefix
                .as_ref()
                .and_then(|(_, with_sep)| abs_str.strip_prefix(with_sep))
                .map(ToOwned::to_owned);

            let mut prepared_chunks = Vec::new();
            for (heading, structural_path, body) in sections {
                if body.trim().is_empty() {
                    continue;
                }
                for (chunk_heading, chunk_body) in
                    split_large_section(&heading, &body, MAX_CHUNK_CHARS, CHUNK_OVERLAP_CHARS)
                {
                    let fh = fold_vi_ascii(&chunk_heading);
                    let fc = fold_vi_ascii(&chunk_body);
                    let content_hash =
                        compute_chunk_content_hash(&structural_path, &chunk_heading, &chunk_body);
                    let char_count = chunk_body.chars().count() as i64;
                    let token_estimate = (char_count / 4).max(1);
                    let emb = embed_text_dim(
                        &format!("{structural_path}\n{chunk_body}"),
                        self.embedder_dim,
                    );
                    let blob = encode_vec_slice(&emb);
                    prepared_chunks.push(PreparedChunk {
                        structural_path: structural_path.clone(),
                        heading: chunk_heading,
                        content: chunk_body,
                        content_hash,
                        folded_heading: fh,
                        folded_content: fc,
                        token_estimate,
                        char_count,
                        embedding_blob: blob,
                    });
                    chunks_added += 1;
                }
            }

            prepared_docs.push(PreparedDoc {
                old_doc_id: existing.map(|(id, _, _, _, _)| id.clone()),
                abs_str: abs_str.clone(),
                rel_path,
                file_name,
                ext,
                blake3_hash,
                size_bytes: *size_bytes,
                mtime_secs: *mtime_secs,
                chunks: prepared_chunks,
            });
        }

        let mut docs_to_prune = Vec::new();
        if let Some((exact_dir, with_sep)) = &dir_prefix {
            for (doc_id, fp) in tracked_paths {
                let belongs = if dir.is_file() {
                    &fp == exact_dir
                } else {
                    fp.starts_with(with_sep) || &fp == exact_dir
                };
                if belongs && !current_set.contains(&fp) {
                    docs_to_prune.push(doc_id);
                }
            }
        }

        let did_mutate = !docs_to_prune.is_empty() || !prepared_docs.is_empty();
        {
            let mut conn = self.lock_conn()?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

            // Ensure workspace exists
            tx.execute(
                r#"
                INSERT OR IGNORE INTO workspaces (id, name, root_path, description, tags_json, created_at, updated_at)
                VALUES (?1, ?2, NULL, '', '[]', ?3, ?3)
                "#,
                params![workspace_id, workspace_id, &now],
            )?;

            for doc_id in &docs_to_prune {
                tx.execute(
                    "DELETE FROM chunks_vec WHERE chunk_id IN (SELECT id FROM document_chunks WHERE doc_id = ?1)",
                    params![doc_id],
                )?;
                tx.execute("DELETE FROM documents WHERE id = ?1", params![doc_id])?;
            }

            for doc in prepared_docs {
                if let Some(old_doc_id) = doc.old_doc_id {
                    tx.execute(
                        "DELETE FROM chunks_vec WHERE chunk_id IN (SELECT id FROM document_chunks WHERE doc_id = ?1)",
                        params![&old_doc_id],
                    )?;
                    tx.execute("DELETE FROM documents WHERE id = ?1", params![&old_doc_id])?;
                }

                let doc_id = Uuid::new_v4().to_string();
                let chunk_count = doc.chunks.len() as i64;
                tx.execute(
                    r#"
                    INSERT INTO documents (
                        id, workspace_id, file_path, rel_path, file_name, ext, app_source,
                        blake3_hash, size_bytes, mtime_secs, tag, index_status, required_app,
                        error_message, chunk_count, indexed_at, created_at, updated_at
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'native_text', ?7, ?8, ?9, ?10, 'indexed', NULL, NULL, ?11, ?12, ?12, ?12)
                    "#,
                    params![
                        &doc_id,
                        workspace_id,
                        &doc.abs_str,
                        doc.rel_path,
                        &doc.file_name,
                        &doc.ext,
                        &doc.blake3_hash,
                        doc.size_bytes,
                        doc.mtime_secs,
                        &normalized_tag,
                        chunk_count,
                        &now,
                    ],
                )?;

                for (idx, chunk) in doc.chunks.into_iter().enumerate() {
                    let chunk_uid = Uuid::new_v4().to_string();
                    tx.execute(
                        r#"
                        INSERT INTO document_chunks (
                            chunk_uid, doc_id, workspace_id, chunk_index, structural_path,
                            heading, content, content_hash, folded_heading, folded_content,
                            token_estimate, char_count, metadata_json, created_at
                        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL, ?13)
                        "#,
                        params![
                            &chunk_uid,
                            &doc_id,
                            workspace_id,
                            idx as i64,
                            &chunk.structural_path,
                            &chunk.heading,
                            &chunk.content,
                            &chunk.content_hash,
                            &chunk.folded_heading,
                            &chunk.folded_content,
                            chunk.token_estimate,
                            chunk.char_count,
                            &now,
                        ],
                    )?;
                    let chunk_rowid = tx.last_insert_rowid();
                    tx.execute(
                        "INSERT INTO chunks_vec (chunk_id, workspace_id, embedding) VALUES (?1, ?2, ?3)",
                        params![chunk_rowid, workspace_id, &chunk.embedding_blob],
                    )?;
                }
            }

            tx.commit()?;
            if did_mutate {
                let _ = conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()));
            }
        }

        if did_mutate {
            self.bump_mutation_epoch();
        }
        Ok(chunks_added)
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<KnowledgeHit>> {
        self.search_with_tag(query, None, limit)
    }

    /// Searches personal documents via hybrid FTS5 BM25 + `sqlite-vec` cosine KNN fused with RRF.
    ///
    /// Strictly scoped to personal/enterprise documents (`documents_rag`); never used for MCP tool indexing.
    pub fn search_documents(&self, query: &str, limit: usize) -> Result<Vec<KnowledgeHit>> {
        self.search(query, limit)
    }

    /// Searches personal documents with an explicit character budget for prompt-safe RAG injection.
    pub fn search_documents_with_budget(
        &self,
        query: &str,
        tag_filter: Option<&str>,
        limit: usize,
        max_chars: usize,
    ) -> Result<Vec<KnowledgeHit>> {
        self.search_with_budget(query, tag_filter, limit, max_chars)
    }

    /// Search with an explicit character budget for prompt-safe RAG injection.
    /// Enforces a per-document chunk cap (`DEFAULT_MAX_CHUNKS_PER_DOC`) and trims
    /// overlapping boundary text between chunks from the same document.
    pub fn search_with_budget(
        &self,
        query: &str,
        tag_filter: Option<&str>,
        limit: usize,
        max_chars: usize,
    ) -> Result<Vec<KnowledgeHit>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let budget = if max_chars == 0 {
            DEFAULT_RAG_MAX_CHARS
        } else {
            max_chars
        };
        let fetch_limit = limit.saturating_mul(2).max(limit);
        let hits = self.search_with_tag(query, tag_filter, fetch_limit)?;
        let mut selected: Vec<KnowledgeHit> = Vec::with_capacity(limit.min(hits.len()));
        let mut per_doc_counts: HashMap<String, usize> = HashMap::new();
        let mut used = 0usize;

        for mut hit in hits {
            if selected.len() >= limit {
                break;
            }
            let doc_count = per_doc_counts.get(&hit.file_path).copied().unwrap_or(0);
            if doc_count >= DEFAULT_MAX_CHUNKS_PER_DOC {
                continue;
            }

            // Trim overlapping boundary text against already-selected chunks from the same doc.
            if doc_count > 0 {
                let mut trimmed = hit.content.clone();
                for prev in selected.iter().filter(|p| p.file_path == hit.file_path) {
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

            let cost = hit.heading.chars().count() + hit.content.chars().count() + 48;
            if used + cost <= budget {
                used += cost;
                *per_doc_counts.entry(hit.file_path.clone()).or_insert(0) += 1;
                selected.push(hit);
            } else if selected.is_empty() {
                let keep = budget.saturating_sub(hit.heading.chars().count() + 64);
                hit.content = truncate_chars_clean(&hit.content, keep.max(120));
                *per_doc_counts.entry(hit.file_path.clone()).or_insert(0) += 1;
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
        self.search_in_workspace(None, query, tag_filter, limit)
    }

    /// Hybrid FTS5 (`chunks_fts`) + `sqlite-vec` KNN (`chunks_vec`) RRF search, optionally scoped to a workspace.
    pub fn search_in_workspace(
        &self,
        workspace_id: Option<&str>,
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
        let q_vec = embed_text_dim(query, self.embedder_dim);
        let q_blob = encode_vec_slice(&q_vec);
        let candidate_k = (limit * 4).max(16);
        let now = Utc::now().to_rfc3339();

        let conn = self.lock_conn()?;

        struct ChunkRow {
            chunk_uid: String,
            file_path: String,
            heading: String,
            content: String,
            tag: String,
        }

        let mut by_rowid: HashMap<i64, ChunkRow> = HashMap::new();
        let mut fts_ranks: HashMap<i64, usize> = HashMap::new();

        // 1. FTS5 BM25 candidates
        if !fts_query.is_empty() {
            let mut rank_idx = 0usize;
            match (workspace_id, tag_opt) {
                (Some(ws), Some(tag)) => {
                    let mut stmt = conn.prepare(
                        r#"
                        SELECT c.id, c.chunk_uid, d.file_path, c.heading, c.content, d.tag, bm25(chunks_fts) AS score
                        FROM chunks_fts
                        JOIN document_chunks c ON c.id = chunks_fts.rowid
                        JOIN documents d ON d.id = c.doc_id
                        WHERE chunks_fts MATCH ?1 AND c.workspace_id = ?2 AND d.tag = ?3
                          AND (d.expires_at IS NULL OR d.expires_at > ?4)
                        ORDER BY score ASC
                        LIMIT ?5
                        "#,
                    )?;
                    let mut rows = stmt.query(params![&fts_query, ws, tag, &now, candidate_k as i64])?;
                    while let Some(r) = rows.next()? {
                        let rowid: i64 = r.get(0)?;
                        by_rowid.insert(
                            rowid,
                            ChunkRow {
                                chunk_uid: r.get(1)?,
                                file_path: r.get(2)?,
                                heading: r.get(3)?,
                                content: r.get(4)?,
                                tag: r.get(5)?,
                            },
                        );
                        fts_ranks.insert(rowid, rank_idx);
                        rank_idx += 1;
                    }
                }
                (Some(ws), None) => {
                    let mut stmt = conn.prepare(
                        r#"
                        SELECT c.id, c.chunk_uid, d.file_path, c.heading, c.content, d.tag, bm25(chunks_fts) AS score
                        FROM chunks_fts
                        JOIN document_chunks c ON c.id = chunks_fts.rowid
                        JOIN documents d ON d.id = c.doc_id
                        WHERE chunks_fts MATCH ?1 AND c.workspace_id = ?2
                          AND (d.expires_at IS NULL OR d.expires_at > ?3)
                        ORDER BY score ASC
                        LIMIT ?4
                        "#,
                    )?;
                    let mut rows = stmt.query(params![&fts_query, ws, &now, candidate_k as i64])?;
                    while let Some(r) = rows.next()? {
                        let rowid: i64 = r.get(0)?;
                        by_rowid.insert(
                            rowid,
                            ChunkRow {
                                chunk_uid: r.get(1)?,
                                file_path: r.get(2)?,
                                heading: r.get(3)?,
                                content: r.get(4)?,
                                tag: r.get(5)?,
                            },
                        );
                        fts_ranks.insert(rowid, rank_idx);
                        rank_idx += 1;
                    }
                }
                (None, Some(tag)) => {
                    let mut stmt = conn.prepare(
                        r#"
                        SELECT c.id, c.chunk_uid, d.file_path, c.heading, c.content, d.tag, bm25(chunks_fts) AS score
                        FROM chunks_fts
                        JOIN document_chunks c ON c.id = chunks_fts.rowid
                        JOIN documents d ON d.id = c.doc_id
                        WHERE chunks_fts MATCH ?1 AND d.tag = ?2
                          AND (d.expires_at IS NULL OR d.expires_at > ?3)
                        ORDER BY score ASC
                        LIMIT ?4
                        "#,
                    )?;
                    let mut rows = stmt.query(params![&fts_query, tag, &now, candidate_k as i64])?;
                    while let Some(r) = rows.next()? {
                        let rowid: i64 = r.get(0)?;
                        by_rowid.insert(
                            rowid,
                            ChunkRow {
                                chunk_uid: r.get(1)?,
                                file_path: r.get(2)?,
                                heading: r.get(3)?,
                                content: r.get(4)?,
                                tag: r.get(5)?,
                            },
                        );
                        fts_ranks.insert(rowid, rank_idx);
                        rank_idx += 1;
                    }
                }
                (None, None) => {
                    let mut stmt = conn.prepare(
                        r#"
                        SELECT c.id, c.chunk_uid, d.file_path, c.heading, c.content, d.tag, bm25(chunks_fts) AS score
                        FROM chunks_fts
                        JOIN document_chunks c ON c.id = chunks_fts.rowid
                        JOIN documents d ON d.id = c.doc_id
                        WHERE chunks_fts MATCH ?1
                          AND (d.expires_at IS NULL OR d.expires_at > ?2)
                        ORDER BY score ASC
                        LIMIT ?3
                        "#,
                    )?;
                    let mut rows = stmt.query(params![&fts_query, &now, candidate_k as i64])?;
                    while let Some(r) = rows.next()? {
                        let rowid: i64 = r.get(0)?;
                        by_rowid.insert(
                            rowid,
                            ChunkRow {
                                chunk_uid: r.get(1)?,
                                file_path: r.get(2)?,
                                heading: r.get(3)?,
                                content: r.get(4)?,
                                tag: r.get(5)?,
                            },
                        );
                        fts_ranks.insert(rowid, rank_idx);
                        rank_idx += 1;
                    }
                }
            }
        }

        // 2. sqlite-vec KNN candidates (`distance_metric=cosine`, so cosine_sim = 1.0 - distance)
        let target_workspaces: Vec<String> = if let Some(ws) = workspace_id {
            vec![ws.to_string()]
        } else {
            let mut ws_stmt = conn.prepare("SELECT id FROM workspaces")?;
            ws_stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .filter_map(|r| r.ok())
                .collect()
        };

        let knn_k = (candidate_k * 2).max(32) as i64;
        let mut vec_scored: Vec<(i64, f64)> = Vec::new();

        let mut vec_stmt = conn.prepare(
            r#"
            SELECT chunk_id, distance
            FROM chunks_vec
            WHERE embedding MATCH ?1
              AND workspace_id = ?2
              AND k = ?3
            ORDER BY distance ASC
            "#,
        )?;
        let mut chunk_lookup = conn.prepare(
            r#"
            SELECT c.chunk_uid, d.file_path, c.heading, c.content, d.tag
            FROM document_chunks c
            JOIN documents d ON d.id = c.doc_id
            WHERE c.id = ?1
              AND (d.expires_at IS NULL OR d.expires_at > ?2)
            "#,
        )?;

        for ws in &target_workspaces {
            let mut vrows = vec_stmt.query(params![&q_blob, ws, knn_k])?;
            while let Some(r) = vrows.next()? {
                let chunk_id: i64 = r.get(0)?;
                let distance: f64 = r.get(1)?;
                let sim = 1.0 - distance;
                if sim <= 0.05 {
                    continue;
                }
                if let Some(existing) = by_rowid.get(&chunk_id) {
                    if let Some(tag) = tag_opt
                        && existing.tag != tag
                    {
                        continue;
                    }
                    vec_scored.push((chunk_id, sim));
                } else if let Some(row) = chunk_lookup
                    .query_row(params![chunk_id, &now], |cr| {
                        Ok(ChunkRow {
                            chunk_uid: cr.get(0)?,
                            file_path: cr.get(1)?,
                            heading: cr.get(2)?,
                            content: cr.get(3)?,
                            tag: cr.get(4)?,
                        })
                    })
                    .optional()?
                {
                    if let Some(tag) = tag_opt
                        && row.tag != tag
                    {
                        continue;
                    }
                    by_rowid.insert(chunk_id, row);
                    vec_scored.push((chunk_id, sim));
                }
            }
        }

        vec_scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        vec_scored.truncate(candidate_k);

        let mut vec_ranks: HashMap<i64, usize> = HashMap::new();
        for (idx, (id, _)) in vec_scored.iter().enumerate() {
            vec_ranks.insert(*id, idx);
        }

        // 3. Hybrid Reciprocal Rank Fusion (RRF)
        let mut combined: Vec<(i64, f64, &'static str)> = Vec::new();
        for &rowid in by_rowid.keys() {
            let f_rank = fts_ranks.get(&rowid).copied();
            let v_rank = vec_ranks.get(&rowid).copied();
            let score = f_rank.map(|r| 1.0 / (RRF_K + r as f64)).unwrap_or(0.0)
                + v_rank.map(|r| 1.0 / (RRF_K + r as f64)).unwrap_or(0.0);
            let src = match (f_rank.is_some(), v_rank.is_some()) {
                (true, true) => "hybrid",
                (true, false) => "fts",
                (false, true) => "vector",
                (false, false) => continue,
            };
            combined.push((rowid, score, src));
        }
        combined.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        combined.truncate(limit);

        let mut out = Vec::with_capacity(combined.len());
        for (rowid, score, src) in combined {
            if let Some(c) = by_rowid.remove(&rowid) {
                out.push(KnowledgeHit {
                    id: c.chunk_uid,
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
    }
}

pub(crate) fn apply_knowledge_pragmas(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        r#"
        PRAGMA journal_mode = WAL;
        PRAGMA synchronous = NORMAL;
        PRAGMA mmap_size = 268435456;
        PRAGMA cache_size = -32000;
        PRAGMA foreign_keys = ON;
        PRAGMA busy_timeout = 5000;
        PRAGMA temp_store = MEMORY;
        PRAGMA wal_autocheckpoint = 256;
        "#,
    )?;
    Ok(())
}

pub(crate) fn apply_knowledge_schema(
    conn: &Connection,
    embedder_dim: usize,
    include_fts: bool,
) -> Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS kb_meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS workspaces (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            root_path TEXT,
            description TEXT NOT NULL DEFAULT '',
            tags_json TEXT NOT NULL DEFAULT '[]',
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE UNIQUE INDEX IF NOT EXISTS idx_workspaces_root_path
            ON workspaces(root_path) WHERE root_path IS NOT NULL;

        CREATE TABLE IF NOT EXISTS documents (
            id TEXT PRIMARY KEY,
            workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
            file_path TEXT NOT NULL,
            rel_path TEXT,
            file_name TEXT NOT NULL,
            ext TEXT NOT NULL,
            app_source TEXT NOT NULL,
            blake3_hash TEXT NOT NULL,
            size_bytes INTEGER NOT NULL,
            mtime_secs INTEGER NOT NULL,
            tag TEXT NOT NULL DEFAULT 'SOP',
            index_status TEXT NOT NULL CHECK (index_status IN ('indexed', 'pending_cli', 'indexing', 'failed', 'stale')),
            required_app TEXT,
            error_message TEXT,
            chunk_count INTEGER NOT NULL DEFAULT 0,
            indexed_at TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            UNIQUE(workspace_id, file_path)
        );
        CREATE INDEX IF NOT EXISTS idx_documents_workspace_status ON documents(workspace_id, index_status);
        CREATE INDEX IF NOT EXISTS idx_documents_workspace_updated ON documents(workspace_id, updated_at);
        CREATE INDEX IF NOT EXISTS idx_documents_blake3 ON documents(workspace_id, blake3_hash);
        CREATE INDEX IF NOT EXISTS idx_documents_required_app ON documents(required_app) WHERE index_status = 'pending_cli';

        CREATE TABLE IF NOT EXISTS document_chunks (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            chunk_uid TEXT NOT NULL UNIQUE,
            doc_id TEXT NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
            workspace_id TEXT NOT NULL,
            chunk_index INTEGER NOT NULL,
            structural_path TEXT NOT NULL,
            heading TEXT NOT NULL,
            content TEXT NOT NULL,
            content_hash TEXT NOT NULL DEFAULT '',
            folded_heading TEXT NOT NULL,
            folded_content TEXT NOT NULL,
            token_estimate INTEGER NOT NULL DEFAULT 0,
            char_count INTEGER NOT NULL DEFAULT 0,
            metadata_json TEXT,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_document_chunks_doc ON document_chunks(doc_id, chunk_index);
        CREATE INDEX IF NOT EXISTS idx_document_chunks_workspace ON document_chunks(workspace_id);

        CREATE TABLE IF NOT EXISTS indexing_queue (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            doc_id TEXT REFERENCES documents(id) ON DELETE CASCADE,
            workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
            file_path TEXT NOT NULL,
            required_app TEXT NOT NULL,
            reason TEXT NOT NULL CHECK (reason IN ('missing_cli', 'file_changed', 'reembed', 'retry')),
            status TEXT NOT NULL CHECK (status IN ('pending', 'in_progress', 'blocked_missing_cli', 'failed')),
            retry_count INTEGER NOT NULL DEFAULT 0,
            last_error TEXT,
            enqueued_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            UNIQUE(workspace_id, file_path)
        );
        CREATE INDEX IF NOT EXISTS idx_indexing_queue_app_status ON indexing_queue(required_app, status);
        "#,
    )?;

    // Idempotent Phase 3 web_research column migration for existing `documents` tables.
    let mut doc_cols_stmt = conn.prepare("PRAGMA table_info(documents)")?;
    let existing_doc_cols: HashSet<String> = doc_cols_stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(|r| r.ok())
        .collect();
    drop(doc_cols_stmt);

    if !existing_doc_cols.contains("source_type") {
        conn.execute(
            "ALTER TABLE documents ADD COLUMN source_type TEXT NOT NULL DEFAULT 'local_file'",
            [],
        )?;
    }
    if !existing_doc_cols.contains("source_url") {
        conn.execute("ALTER TABLE documents ADD COLUMN source_url TEXT", [])?;
    }
    if !existing_doc_cols.contains("domain") {
        conn.execute("ALTER TABLE documents ADD COLUMN domain TEXT", [])?;
    }
    if !existing_doc_cols.contains("fetched_at") {
        conn.execute("ALTER TABLE documents ADD COLUMN fetched_at TEXT", [])?;
    }
    if !existing_doc_cols.contains("expires_at") {
        conn.execute("ALTER TABLE documents ADD COLUMN expires_at TEXT", [])?;
    }

    conn.execute_batch(
        r#"
        CREATE INDEX IF NOT EXISTS idx_documents_source_type
            ON documents(source_type, workspace_id);
        CREATE INDEX IF NOT EXISTS idx_documents_expires_at
            ON documents(expires_at) WHERE expires_at IS NOT NULL;
        "#,
    )?;

    if include_fts {
        conn.execute_batch(
            r#"
            CREATE VIRTUAL TABLE IF NOT EXISTS chunks_fts USING fts5(
                heading,
                content,
                folded_heading,
                folded_content,
                structural_path,
                content='document_chunks',
                content_rowid='id',
                tokenize='unicode61 remove_diacritics 0'
            );
            CREATE TRIGGER IF NOT EXISTS trg_chunks_ai AFTER INSERT ON document_chunks BEGIN
                INSERT INTO chunks_fts(rowid, heading, content, folded_heading, folded_content, structural_path)
                VALUES (new.id, new.heading, new.content, new.folded_heading, new.folded_content, new.structural_path);
            END;
            CREATE TRIGGER IF NOT EXISTS trg_chunks_ad AFTER DELETE ON document_chunks BEGIN
                INSERT INTO chunks_fts(chunks_fts, rowid, heading, content, folded_heading, folded_content, structural_path)
                VALUES ('delete', old.id, old.heading, old.content, old.folded_heading, old.folded_content, old.structural_path);
            END;
            CREATE TRIGGER IF NOT EXISTS trg_chunks_au AFTER UPDATE ON document_chunks BEGIN
                INSERT INTO chunks_fts(chunks_fts, rowid, heading, content, folded_heading, folded_content, structural_path)
                VALUES ('delete', old.id, old.heading, old.content, old.folded_heading, old.folded_content, old.structural_path);
                INSERT INTO chunks_fts(rowid, heading, content, folded_heading, folded_content, structural_path)
                VALUES (new.id, new.heading, new.content, new.folded_heading, new.folded_content, new.structural_path);
            END;
            "#,
        )?;
    }

    let vec_ddl = format!(
        r#"
        CREATE VIRTUAL TABLE IF NOT EXISTS chunks_vec USING vec0(
            chunk_id INTEGER PRIMARY KEY,
            workspace_id TEXT PARTITION KEY,
            embedding FLOAT[{embedder_dim}] distance_metric=cosine
        );
        "#
    );
    conn.execute_batch(&vec_ddl)?;

    // Seed kb_meta defaults if absent
    let dim_str = embedder_dim.to_string();
    conn.execute(
        "INSERT OR IGNORE INTO kb_meta (key, value) VALUES ('schema_version', ?1)",
        params![KB_SCHEMA_VERSION],
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO kb_meta (key, value) VALUES ('embedder_id', ?1)",
        params![DEFAULT_EMBEDDER_ID],
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO kb_meta (key, value) VALUES ('embedder_dim', ?1)",
        params![dim_str],
    )?;

    Ok(())
}

pub(crate) fn reembed_legacy_vectors_if_needed(
    conn: &mut Connection,
    fallback_dim: usize,
) -> Result<usize> {
    let space_version: Option<String> = conn
        .query_row(
            "SELECT value FROM kb_meta WHERE key = ?1",
            params![VECTOR_SPACE_VERSION_KEY],
            |r| r.get(0),
        )
        .optional()?;
    if space_version.as_deref() == Some(CURRENT_VECTOR_SPACE_VERSION) {
        return Ok(0);
    }

    let (embedder_id, meta_dim) = read_kb_meta(conn)?;
    if !embedder_id.starts_with("local-hash-") {
        conn.execute(
            "INSERT OR REPLACE INTO kb_meta (key, value) VALUES (?1, ?2)",
            params![VECTOR_SPACE_VERSION_KEY, CURRENT_VECTOR_SPACE_VERSION],
        )?;
        return Ok(0);
    }

    let dim = meta_dim.max(fallback_dim).max(1);
    let rows_to_reembed: Vec<(i64, String, String, String)> = {
        let mut stmt = conn.prepare(
            "SELECT id, workspace_id, structural_path, content FROM document_chunks ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        out
    };

    if rows_to_reembed.is_empty() {
        conn.execute(
            "INSERT OR REPLACE INTO kb_meta (key, value) VALUES (?1, ?2)",
            params![VECTOR_SPACE_VERSION_KEY, CURRENT_VECTOR_SPACE_VERSION],
        )?;
        return Ok(0);
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let count = rows_to_reembed.len();
    for (chunk_id, workspace_id, structural_path, content) in rows_to_reembed {
        let emb = embed_text_dim(&format!("{structural_path}\n{content}"), dim);
        let blob = encode_vec_slice(&emb);
        tx.execute(
            "DELETE FROM chunks_vec WHERE chunk_id = ?1",
            params![chunk_id],
        )?;
        tx.execute(
            "INSERT INTO chunks_vec (chunk_id, workspace_id, embedding) VALUES (?1, ?2, ?3)",
            params![chunk_id, workspace_id, blob],
        )?;
    }
    tx.execute(
        "INSERT OR REPLACE INTO kb_meta (key, value) VALUES (?1, ?2)",
        params![VECTOR_SPACE_VERSION_KEY, CURRENT_VECTOR_SPACE_VERSION],
    )?;
    tx.commit()?;
    Ok(count)
}

pub(crate) fn ensure_default_workspace(conn: &Connection) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    conn.execute(
        r#"
        INSERT OR IGNORE INTO workspaces (id, name, root_path, description, tags_json, created_at, updated_at)
        VALUES (?1, 'Default', NULL, 'Default knowledge workspace', '[]', ?2, ?2)
        "#,
        params![DEFAULT_WORKSPACE_ID, now],
    )?;
    Ok(())
}

pub(crate) fn read_kb_meta(conn: &Connection) -> Result<(String, usize)> {
    let embedder_id: String = conn
        .query_row(
            "SELECT value FROM kb_meta WHERE key = 'embedder_id'",
            [],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_else(|| DEFAULT_EMBEDDER_ID.to_string());
    let embedder_dim: usize = conn
        .query_row(
            "SELECT value FROM kb_meta WHERE key = 'embedder_dim'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&d| d > 0)
        .unwrap_or(DEFAULT_EMBED_DIM);
    Ok((embedder_id, embedder_dim))
}

pub(crate) fn blake3_file_hex(path: &Path) -> Result<String> {
    let file = File::open(path)?;
    let mut reader = BufReader::new(file);
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

fn map_doc_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<DocumentRecord> {
    let source_type: Option<String> = r.get(14)?;
    Ok(DocumentRecord {
        id: r.get(0)?,
        workspace_id: r.get(1)?,
        file_path: r.get(2)?,
        file_name: r.get(3)?,
        ext: r.get(4)?,
        app_source: r.get(5)?,
        blake3_hash: r.get(6)?,
        size_bytes: r.get(7)?,
        mtime_secs: r.get(8)?,
        tag: r.get(9)?,
        index_status: r.get(10)?,
        required_app: r.get(11)?,
        chunk_count: r.get(12)?,
        indexed_at: r.get(13)?,
        source_type: source_type.unwrap_or_else(default_source_type),
        source_url: r.get(15)?,
        domain: r.get(16)?,
        fetched_at: r.get(17)?,
        expires_at: r.get(18)?,
    })
}

pub(crate) fn normalize_vec_nonzero(vec: &mut Vec<f32>, target_dim: usize) {
    let dim = target_dim.max(1);
    if vec.len() < dim {
        vec.resize(dim, 0.0);
    } else if vec.len() > dim {
        vec.truncate(dim);
    }
    let norm_sq: f32 = vec.iter().map(|x| x * x).sum();
    if !norm_sq.is_finite() || norm_sq <= 0.0 {
        if let Some(first) = vec.first_mut() {
            *first = 1.0;
        }
    } else if (norm_sq - 1.0).abs() > 1e-6 {
        let norm = norm_sq.sqrt();
        for x in vec.iter_mut() {
            *x /= norm;
        }
    }
}

fn normalize_web_embedding(vec: &mut Vec<f32>, target_dim: usize) {
    normalize_vec_nonzero(vec, target_dim);
}

fn map_queue_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<IndexingQueueItem> {
    Ok(IndexingQueueItem {
        id: r.get(0)?,
        doc_id: r.get(1)?,
        workspace_id: r.get(2)?,
        file_path: r.get(3)?,
        required_app: r.get(4)?,
        reason: r.get(5)?,
        status: r.get(6)?,
        retry_count: r.get(7)?,
        last_error: r.get(8)?,
        enqueued_at: r.get(9)?,
        updated_at: r.get(10)?,
    })
}

/// Pure-Rust configurable-dim (default 384) L2-normalized embedding backed by
/// [`llm_gateway::LocalFallbackEmbedder`] so all KB ingestion, migration, and hybrid
/// search paths share a single unified vector space.
pub fn embed_text_dim(text: &str, dim: usize) -> Vec<f32> {
    let dim = dim.max(1);
    let mut vec = llm_gateway::LocalFallbackEmbedder::with_dim(dim).embed_one(text);
    normalize_vec_nonzero(&mut vec, dim);
    vec
}

pub fn encode_vec_slice(vec: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(vec.len() * 4);
    for &v in vec {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

pub fn fold_vi_ascii(input: &str) -> String {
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

pub(crate) fn file_stamp(path: &Path) -> (i64, i64) {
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

/// Trims overlapping boundary text (up to `CHUNK_OVERLAP_CHARS * 2` chars) between two chunks
/// from the same document so adjacent chunks do not repeat overlap text in prompt budgets.
fn trim_chunk_overlap(existing: &str, candidate: &str) -> String {
    const MIN_OVERLAP_CHARS: usize = 24;
    const MAX_OVERLAP_CHARS: usize = CHUNK_OVERLAP_CHARS * 2;

    let cand_trimmed = candidate.trim();
    if cand_trimmed.is_empty() || existing.contains(cand_trimmed) {
        return String::new();
    }

    let existing_chars: Vec<char> = existing.chars().collect();
    let cand_chars: Vec<char> = cand_trimmed.chars().collect();
    let max_len = existing_chars
        .len()
        .min(cand_chars.len())
        .min(MAX_OVERLAP_CHARS);

    if max_len >= MIN_OVERLAP_CHARS {
        // 1. Suffix of `existing` == Prefix of `candidate`
        for len in (MIN_OVERLAP_CHARS..=max_len).rev() {
            if existing_chars[existing_chars.len() - len..] == cand_chars[..len] {
                let remainder: String = cand_chars[len..].iter().collect();
                return remainder.trim_start().to_string();
            }
        }
        // 2. Suffix of `candidate` == Prefix of `existing`
        for len in (MIN_OVERLAP_CHARS..=max_len).rev() {
            if cand_chars[cand_chars.len() - len..] == existing_chars[..len] {
                let remainder: String = cand_chars[..cand_chars.len() - len].iter().collect();
                return remainder.trim_end().to_string();
            }
        }
    }

    candidate.to_string()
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

/// Returns `(heading, structural_path, body)` tuples.
fn split_by_headings(text: &str) -> Vec<(String, String, String)> {
    let mut sections: Vec<(String, String, String)> = Vec::new();
    let mut heading_stack: Vec<(usize, String)> = Vec::new();
    let mut current_heading = "Overview".to_string();
    let mut current_parent_hint: Option<String> = None;
    let mut current_body = String::new();
    let mut in_fence = false;
    let mut fence_marker = "";

    let push_section =
        |sections: &mut Vec<(String, String, String)>,
         heading: &str,
         parent_hint: Option<&str>,
         body: &str| {
            let trimmed = body.trim();
            if trimmed.is_empty() {
                return;
            }
            let (structural_path, full_body) = match parent_hint {
                Some(parent) if !parent.is_empty() && parent != heading => (
                    format!("{parent} > {heading}"),
                    format!("[Mục: {parent} > {heading}]\n{trimmed}"),
                ),
                _ => (heading.to_string(), trimmed.to_string()),
            };
            sections.push((heading.to_string(), structural_path, full_body));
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

pub(crate) fn read_knowledge_file_bounded(abs: &Path) -> std::io::Result<String> {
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
    fn dual_db_isolation_and_pragmas_verified() {
        let tmp = TempDir::new().unwrap();
        let sys_path = tmp.path().join("eaa_system.db");
        let kb_path = tmp.path().join("eaa_knowledge.db");

        let storage = Storage::open(&sys_path, &tmp.path().join("snapshots")).unwrap();
        let kb = KnowledgeStore::open(&kb_path).unwrap();

        assert!(sys_path.exists());
        assert!(kb_path.exists());
        assert_ne!(kb.kb_path(), sys_path.as_path());

        // Verify PRAGMAs on eaa_knowledge.db
        kb.with_conn(|conn| {
            let journal: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
            let sync_mode: i64 = conn.query_row("PRAGMA synchronous", [], |r| r.get(0))?;
            let cache_size: i64 = conn.query_row("PRAGMA cache_size", [], |r| r.get(0))?;
            let fk: i64 = conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?;
            let busy: i64 = conn.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?;
            let temp_store: i64 = conn.query_row("PRAGMA temp_store", [], |r| r.get(0))?;
            let mmap: i64 = conn.query_row("PRAGMA mmap_size", [], |r| r.get(0))?;

            assert_eq!(journal.to_ascii_lowercase(), "wal");
            assert_eq!(sync_mode, 1); // NORMAL
            assert_eq!(cache_size, -32000);
            assert_eq!(fk, 1);
            assert_eq!(busy, 5000);
            assert_eq!(temp_store, 2); // MEMORY
            assert!(mmap >= 0); // On some OS builds mmap_size may be clamped, verify query succeeds
            Ok(())
        })
        .unwrap();

        // Verify eaa_knowledge.db has required tables and ZERO system/tool tables
        let kb_tables: Vec<String> = kb
            .with_conn(|conn| {
                let mut stmt = conn
                    .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                let mut out = Vec::new();
                for r in rows {
                    out.push(r?);
                }
                Ok(out)
            })
            .unwrap();

        for required in [
            "kb_meta",
            "workspaces",
            "documents",
            "document_chunks",
            "chunks_fts",
            "chunks_vec",
            "indexing_queue",
        ] {
            assert!(
                kb_tables.iter().any(|t| t == required),
                "missing table `{required}` in eaa_knowledge.db: {kb_tables:?}"
            );
        }
        for forbidden in ["jobs", "mcp_tools", "installed_apps", "tool_embeddings", "chat_logs"] {
            assert!(
                !kb_tables.iter().any(|t| t == forbidden),
                "unexpected system/tool table `{forbidden}` in eaa_knowledge.db"
            );
        }

        // Verify Storage's system DB has ZERO new knowledge tables
        let sys_tables: Vec<String> = storage
            .with_conn(|conn| {
                let mut stmt = conn
                    .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                let mut out = Vec::new();
                for r in rows {
                    out.push(r?);
                }
                Ok(out)
            })
            .unwrap();
        assert!(!sys_tables.iter().any(|t| t == "document_chunks"));
        assert!(!sys_tables.iter().any(|t| t == "chunks_vec"));
    }

    #[test]
    fn index_and_search_returns_citations() {
        let tmp = TempDir::new().unwrap();
        let kb = KnowledgeStore::open(&tmp.path().join("eaa_knowledge.db")).unwrap();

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
        let kb = KnowledgeStore::open(&tmp.path().join("eaa_knowledge.db")).unwrap();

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

        let hits = kb
            .search_with_tag("dieu phoi may chu", Some("SOP"), 3)
            .unwrap();
        assert!(
            !hits.is_empty(),
            "hybrid sqlite-vec + FTS5 should find matching SOP chunk"
        );
        assert_eq!(hits[0].tag, "SOP");
        assert_eq!(hits[0].citation(), "assignment.md > Ma trận điều phối");

        let pol_hits = kb
            .search_with_tag("bảo mật API", Some("Policy"), 3)
            .unwrap();
        assert_eq!(pol_hits.len(), 1);
        assert_eq!(pol_hits[0].tag, "Policy");
    }

    #[test]
    fn workspace_partitioned_sqlite_vec_and_fts5_search() {
        let tmp = TempDir::new().unwrap();
        let kb = KnowledgeStore::open(&tmp.path().join("eaa_knowledge.db")).unwrap();

        kb.ensure_workspace("ws_finance", "Finance", None).unwrap();
        kb.ensure_workspace("ws_hr", "HR", None).unwrap();

        let fin_dir = tmp.path().join("fin");
        let hr_dir = tmp.path().join("hr");
        fs::create_dir_all(&fin_dir).unwrap();
        fs::create_dir_all(&hr_dir).unwrap();

        fs::write(
            fin_dir.join("budget.md"),
            "## Q4 Forecast\nEBITDA margin target is 28% with zero capex overrun.\n",
        )
        .unwrap();
        fs::write(
            hr_dir.join("leave.md"),
            "## Annual Leave\nEmployees receive 15 paid vacation days per year.\n",
        )
        .unwrap();

        kb.index_dir_in_workspace("ws_finance", &fin_dir, "Finance")
            .unwrap();
        kb.index_dir_in_workspace("ws_hr", &hr_dir, "HR").unwrap();

        let fin_hits = kb
            .search_in_workspace(Some("ws_finance"), "EBITDA margin target", None, 5)
            .unwrap();
        assert_eq!(fin_hits.len(), 1);
        assert_eq!(fin_hits[0].heading, "Q4 Forecast");

        // Querying HR workspace for Finance content must not leak ws_finance chunks
        let hr_leak = kb
            .search_in_workspace(Some("ws_hr"), "EBITDA margin target", None, 5)
            .unwrap();
        assert!(hr_leak.iter().all(|h| !h.file_path.contains("budget.md")));
    }

    #[test]
    fn large_section_splits_into_overlapping_parts_with_utf8_vietnamese_safety() {
        let tmp = TempDir::new().unwrap();
        let kb = KnowledgeStore::open(&tmp.path().join("eaa_knowledge.db")).unwrap();

        let docs_dir = tmp.path().join("docs");
        fs::create_dir_all(&docs_dir).unwrap();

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

        let unspaced = "đ".repeat(3_000) + &"ệ".repeat(3_000);
        let parts =
            split_large_section("Không dấu cách", &unspaced, MAX_CHUNK_CHARS, CHUNK_OVERLAP_CHARS);
        assert!(parts.len() >= 3);
        for (idx, (h, body)) in parts.iter().enumerate() {
            assert_eq!(
                h,
                &format!("Không dấu cách (part {}/{})", idx + 1, parts.len())
            );
            assert!(body.chars().count() <= MAX_CHUNK_CHARS);
        }
    }

    #[test]
    fn vietnamese_d_folding_fts_code_fence_pruning_and_budget() {
        let tmp = TempDir::new().unwrap();
        let kb = KnowledgeStore::open(&tmp.path().join("eaa_knowledge.db")).unwrap();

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
        assert_eq!(
            sections.len(),
            2,
            "code fence # comment must not split heading"
        );
        assert!(sections[0].2.contains("[Mục: Quy định chung > Đường đi công tác]"));

        let added = kb.index_dir(&docs_dir).unwrap();
        assert_eq!(added, 3);

        let d_hits = kb.search("duong di cong tac", 3).unwrap();
        assert!(!d_hits.is_empty());
        assert_eq!(d_hits[0].heading, "Đường đi công tác");
        assert_eq!(d_hits[0].match_source, "hybrid");

        let budgeted = kb.search_with_budget("hoa don duong di", None, 5, 160).unwrap();
        assert_eq!(budgeted.len(), 1);
        let total_chars: usize = budgeted
            .iter()
            .map(|h| h.heading.chars().count() + h.content.chars().count())
            .sum();
        assert!(total_chars <= 200);

        fs::remove_file(&extra_path).unwrap();
        let after_prune = kb.index_dir(&docs_dir).unwrap();
        assert_eq!(after_prune, 2);
        let gone = kb.search("Nội dung tạm thời cần xóa", 3).unwrap();
        assert!(gone.iter().all(|h| !h.file_path.contains("temp_note.md")));
    }

    #[test]
    fn migrates_legacy_state_db_into_standalone_knowledge_db() {
        let tmp = TempDir::new().unwrap();
        let legacy_path = tmp.path().join("state.db");
        let storage = Storage::open(&legacy_path, &tmp.path().join("snapshots")).unwrap();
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
                    INSERT INTO knowledge_chunks (id, file_path, heading, content)
                    VALUES ('c1', 'C:\\docs\\sop.md', 'Điều phối', 'Đơn hàng đặc biệt');
                    "#,
                )?;
                Ok(())
            })
            .unwrap();

        let kb = KnowledgeStore::open(&tmp.path().join("eaa_knowledge.db")).unwrap();
        let report = kb.migrate_from_legacy_state_db(&legacy_path).unwrap();
        assert_eq!(report.migrated_docs, 1);
        assert_eq!(report.migrated_chunks, 1);

        let hits = kb.search("don hang dac biet", 3).unwrap();
        assert!(!hits.is_empty());
        assert_eq!(hits[0].heading, "Điều phối");
        assert_eq!(hits[0].match_source, "hybrid");

        // Idempotent second run skips already migrated docs
        let report2 = kb.migrate_from_legacy_state_db(&legacy_path).unwrap();
        assert_eq!(report2.migrated_docs, 0);
        assert_eq!(report2.skipped_existing_docs, 1);
    }

    #[test]
    fn storage_manager_online_backup_live_and_compacted() {
        let tmp = TempDir::new().unwrap();
        let kb = KnowledgeStore::open(&tmp.path().join("eaa_knowledge.db")).unwrap();
        let docs_dir = tmp.path().join("docs");
        fs::create_dir_all(&docs_dir).unwrap();
        fs::write(
            docs_dir.join("manual.md"),
            "## Safety\nAlways wear helmet on site.\n",
        )
        .unwrap();
        kb.index_dir(&docs_dir).unwrap();

        let mgr = kb.storage_manager(tmp.path().join("backups"));

        let live_dest = tmp.path().join("backups").join("live.db");
        let live_rep = mgr.backup_online(&live_dest, BackupMode::Live).unwrap();
        assert!(live_rep.path.exists());
        assert!(live_rep.size_bytes > 0);
        assert_eq!(live_rep.blake3_hash.len(), 64);

        let compact_dest = tmp.path().join("backups").join("compact.db");
        let compact_rep = mgr
            .backup_online(&compact_dest, BackupMode::Compacted)
            .unwrap();
        assert!(compact_rep.path.exists());
        assert!(compact_rep.size_bytes > 0);

        // Verify backed-up DB can be opened and searched independently
        let restored_kb = KnowledgeStore::open(&compact_dest).unwrap();
        let hits = restored_kb.search("wear helmet", 3).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].heading, "Safety");
    }

    #[test]
    fn storage_manager_export_delete_and_restore_with_mandatory_snapshot() {
        let tmp = TempDir::new().unwrap();
        let kb_path = tmp.path().join("eaa_knowledge.db");
        let backups_dir = tmp.path().join("backups");
        let kb = KnowledgeStore::open(&kb_path).unwrap();

        kb.ensure_workspace("ws_a", "Workspace A", None).unwrap();
        kb.ensure_workspace("ws_b", "Workspace B", None).unwrap();

        let dir_a = tmp.path().join("a");
        let dir_b = tmp.path().join("b");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();
        fs::write(
            dir_a.join("alpha.md"),
            "## Alpha Spec\nQuantum flux capacitor calibration procedure.\n",
        )
        .unwrap();
        fs::write(
            dir_b.join("beta.md"),
            "## Beta Spec\nSolar panel inverter maintenance guide.\n",
        )
        .unwrap();

        kb.index_dir_in_workspace("ws_a", &dir_a, "Tech").unwrap();
        kb.index_dir_in_workspace("ws_b", &dir_b, "Tech").unwrap();

        let mgr = kb.storage_manager(backups_dir.clone());

        // 1. Export full bundle
        let full_bundle = tmp.path().join("full.eaa-kb");
        let full_exp = mgr.export_bundle(&full_bundle, ExportScope::Full).unwrap();
        assert!(full_bundle.exists());
        assert_eq!(full_exp.manifest.format_version, 1);
        assert_eq!(full_exp.manifest.doc_count, 2);
        assert_eq!(full_exp.manifest.chunk_count, 2);

        // 2. Export single workspace bundle
        let ws_a_bundle = tmp.path().join("ws_a.eaa-kb");
        let ws_exp = mgr
            .export_bundle(&ws_a_bundle, ExportScope::Workspace("ws_a".to_string()))
            .unwrap();
        assert_eq!(ws_exp.manifest.workspace_ids, vec!["ws_a".to_string()]);
        assert_eq!(ws_exp.manifest.doc_count, 1);
        assert_eq!(ws_exp.manifest.chunk_count, 1);

        // 3. Delete both workspaces from live KB
        assert!(kb.delete_workspace("ws_a").unwrap());
        assert!(kb.delete_workspace("ws_b").unwrap());
        assert!(kb.list_documents(None).unwrap().is_empty());

        // 4. Restore full bundle into live KB -> must create pre-restore snapshot & rebuild FTS5
        let restore_rep = mgr.restore_bundle(&full_bundle).unwrap();
        assert!(restore_rep.pre_restore_snapshot_path.exists());
        assert!(
            restore_rep
                .pre_restore_snapshot_path
                .starts_with(&backups_dir)
        );
        assert_eq!(restore_rep.docs_restored, 2);
        assert_eq!(restore_rep.chunks_restored, 2);
        assert!(restore_rep.embedder_mismatch_warning.is_none());

        // 5. Verify both FTS5 and sqlite-vec work immediately after restore!
        let hits = kb
            .search_in_workspace(Some("ws_a"), "Quantum flux capacitor", None, 3)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].heading, "Alpha Spec");
        assert_eq!(hits[0].match_source, "hybrid");

        let hits_b = kb
            .search_in_workspace(Some("ws_b"), "Solar panel inverter", None, 3)
            .unwrap();
        assert_eq!(hits_b.len(), 1);
        assert_eq!(hits_b[0].heading, "Beta Spec");
    }

    #[test]
    fn storage_manager_merge_deduplicates_by_blake3_and_preserves_vectors() {
        let tmp = TempDir::new().unwrap();

        // Source KB with 2 documents
        let src_kb = KnowledgeStore::open(&tmp.path().join("src_kb.db")).unwrap();
        src_kb.ensure_workspace("ws_src", "Source", None).unwrap();
        let src_dir = tmp.path().join("src_docs");
        fs::create_dir_all(&src_dir).unwrap();
        let shared_content = "## Shared Policy\nStandard procurement approval workflow.\n";
        fs::write(src_dir.join("shared.md"), shared_content).unwrap();
        fs::write(
            src_dir.join("unique_src.md"),
            "## Unique Source\nExport control compliance checklist.\n",
        )
        .unwrap();
        src_kb
            .index_dir_in_workspace("ws_src", &src_dir, "SOP")
            .unwrap();

        let src_mgr = src_kb.storage_manager(tmp.path().join("src_backups"));
        let bundle_path = tmp.path().join("share.eaa-kb");
        src_mgr
            .export_bundle(&bundle_path, ExportScope::Workspace("ws_src".to_string()))
            .unwrap();

        // Target KB already has `shared_copy.md` with IDENTICAL content (same blake3_hash!)
        let dst_kb = KnowledgeStore::open(&tmp.path().join("dst_kb.db")).unwrap();
        dst_kb.ensure_workspace("ws_dst", "Target", None).unwrap();
        let dst_dir = tmp.path().join("dst_docs");
        fs::create_dir_all(&dst_dir).unwrap();
        fs::write(dst_dir.join("shared_copy.md"), shared_content).unwrap();
        dst_kb
            .index_dir_in_workspace("ws_dst", &dst_dir, "SOP")
            .unwrap();

        let dst_mgr = dst_kb.storage_manager(tmp.path().join("dst_backups"));
        let merge_rep = dst_mgr
            .merge_bundle(&bundle_path, Some("ws_dst"), ConflictPolicy::KeepNewer)
            .unwrap();

        assert!(merge_rep.pre_merge_snapshot_path.exists());
        assert_eq!(merge_rep.docs_skipped_dedup, 1);
        assert_eq!(merge_rep.docs_inserted, 1);
        assert_eq!(merge_rep.docs_updated, 0);
        assert_eq!(merge_rep.chunks_inserted, 1);
        assert_eq!(merge_rep.reembed_queued, 0);

        // Merged document must be immediately searchable via hybrid FTS5 + sqlite-vec without re-embedding!
        let hits = dst_kb
            .search_in_workspace(Some("ws_dst"), "Export control compliance", None, 3)
            .unwrap();
        assert!(!hits.is_empty());
        assert_eq!(hits[0].heading, "Unique Source");
        assert_eq!(hits[0].match_source, "hybrid");

        // Merging the same bundle a second time skips all 2 docs via blake3_hash dedup
        let merge_rep2 = dst_mgr
            .merge_bundle(&bundle_path, Some("ws_dst"), ConflictPolicy::KeepNewer)
            .unwrap();
        assert_eq!(merge_rep2.docs_inserted, 0);
        assert_eq!(merge_rep2.docs_skipped_dedup, 2);
    }

    #[test]
    fn storage_manager_aborts_restore_when_pre_restore_snapshot_fails() {
        let tmp = TempDir::new().unwrap();
        let kb = KnowledgeStore::open(&tmp.path().join("eaa_knowledge.db")).unwrap();
        let docs_dir = tmp.path().join("docs");
        fs::create_dir_all(&docs_dir).unwrap();
        fs::write(docs_dir.join("doc.md"), "## Keep\nOriginal data.\n").unwrap();
        kb.index_dir(&docs_dir).unwrap();

        // Export valid bundle
        let valid_mgr = kb.storage_manager(tmp.path().join("good_backups"));
        let bundle = tmp.path().join("valid.eaa-kb");
        valid_mgr.export_bundle(&bundle, ExportScope::Full).unwrap();

        // Point backups_dir to an existing REGULAR FILE so create_dir_all fails
        let bad_backups_dir = tmp.path().join("not_a_directory");
        fs::write(&bad_backups_dir, b"blocking file").unwrap();
        let bad_mgr = kb.storage_manager(bad_backups_dir);

        let err = bad_mgr.restore_bundle(&bundle).unwrap_err();
        assert!(
            matches!(err, KnowledgeError::SnapshotFailed(_)),
            "expected SnapshotFailed, got: {err:?}"
        );
    }

    #[test]
    fn web_research_ingest_hybrid_search_promote_and_ttl_purge() {
        let tmp = TempDir::new().unwrap();
        let kb = KnowledgeStore::open(&tmp.path().join("eaa_knowledge.db")).unwrap();

        // 1. Ingest a local file first so we can verify TTL purge never touches local files.
        let local_dir = tmp.path().join("local");
        fs::create_dir_all(&local_dir).unwrap();
        fs::write(
            local_dir.join("handbook.md"),
            "## Reimbursement\nSubmit travel claims within 14 days.\n",
        )
        .unwrap();
        kb.index_dir(&local_dir).unwrap();

        // 2. Ingest two web research documents into ephemeral_research.
        let (doc_a_id, chunks_a) = kb
            .ingest_web_document(
                &WebDocumentInput {
                    workspace_id: EPHEMERAL_RESEARCH_WORKSPACE_ID.to_string(),
                    url: "https://example.org/rustls-audit?utm_source=test".to_string(),
                    canonical_url: "https://example.org/rustls-audit".to_string(),
                    title: "Rustls Memory Safety Audit 2026".to_string(),
                    domain: "example.org".to_string(),
                    markdown: "# Rustls Audit\n\n## TLS Verification\nRustls passed memory safety verification with zero OpenSSL dependencies.\n"
                        .to_string(),
                    fetched_at: Utc::now().to_rfc3339(),
                    ttl_hours: Some(24),
                    tag: None,
                },
                None,
            )
            .unwrap();
        assert_eq!(chunks_a, 1);

        let (doc_b_id, chunks_b) = kb
            .ingest_web_document(
                &WebDocumentInput {
                    workspace_id: EPHEMERAL_RESEARCH_WORKSPACE_ID.to_string(),
                    url: "https://news.example.com/expired-brief".to_string(),
                    canonical_url: "https://news.example.com/expired-brief".to_string(),
                    title: "Ephemeral Expired Brief".to_string(),
                    domain: "news.example.com".to_string(),
                    markdown: "## Expired Brief\nQuantum entanglement router benchmark from yesterday.\n"
                        .to_string(),
                    fetched_at: Utc::now().to_rfc3339(),
                    ttl_hours: Some(24),
                    tag: Some("WebResearch".to_string()),
                },
                None,
            )
            .unwrap();
        assert_eq!(chunks_b, 1);

        // 3. Hybrid RRF search returns source_type, source_url, and domain.
        let engine = kb.hybrid_search_engine();
        let hits = engine
            .search(
                "Rustls memory safety verification",
                &HybridSearchOptions::new(5).with_workspace(EPHEMERAL_RESEARCH_WORKSPACE_ID),
            )
            .unwrap();
        assert!(!hits.is_empty());
        assert_eq!(hits[0].doc_id, doc_a_id);
        assert_eq!(hits[0].source_type, "web_research");
        assert_eq!(
            hits[0].source_url.as_deref(),
            Some("https://example.org/rustls-audit?utm_source=test")
        );
        assert_eq!(hits[0].domain.as_deref(), Some("example.org"));

        // 4. Promote doc_a to a permanent user workspace -> clears expires_at and moves chunks_vec partition.
        kb.ensure_workspace("ws_saved", "Saved Research", None)
            .unwrap();
        assert!(kb.promote_web_document(&doc_a_id, "ws_saved").unwrap());

        let saved_docs = kb.list_documents(Some("ws_saved")).unwrap();
        assert_eq!(saved_docs.len(), 1);
        assert_eq!(saved_docs[0].source_type, "web_research");
        assert_eq!(saved_docs[0].expires_at, None);

        let saved_hits = engine
            .search(
                "Rustls memory safety",
                &HybridSearchOptions::new(5).with_workspace("ws_saved"),
            )
            .unwrap();
        assert_eq!(saved_hits.len(), 1);
        assert_eq!(saved_hits[0].doc_id, doc_a_id);
        assert_eq!(saved_hits[0].domain.as_deref(), Some("example.org"));

        // 5. Force doc_b to be expired in the past; search must exclude it even before purge,
        // and purge_expired_web_documents must delete doc_b while keeping doc_a and local handbook.
        let past = (Utc::now() - chrono::Duration::hours(2)).to_rfc3339();
        kb.with_conn(|conn| {
            conn.execute(
                "UPDATE documents SET expires_at = ?2 WHERE id = ?1",
                params![&doc_b_id, &past],
            )?;
            Ok(())
        })
        .unwrap();

        let pre_purge_expired = engine
            .search(
                "Quantum entanglement router",
                &HybridSearchOptions::new(5).with_workspace(EPHEMERAL_RESEARCH_WORKSPACE_ID),
            )
            .unwrap();
        assert!(pre_purge_expired.is_empty());

        let purged = kb.purge_expired_web_documents().unwrap();
        assert_eq!(purged, 1);

        // Promoted doc_a and local_file doc remain intact.
        assert_eq!(kb.list_documents(Some("ws_saved")).unwrap().len(), 1);
        assert_eq!(
            kb.list_documents(Some(DEFAULT_WORKSPACE_ID)).unwrap().len(),
            1
        );
        assert!(
            kb.list_documents(Some(EPHEMERAL_RESEARCH_WORKSPACE_ID))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn idempotent_schema_migration_upgrades_legacy_documents_table() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("legacy_kb.db");
        ensure_sqlite_vec_registered();

        // Create a pre-Phase-3 `documents` table without the 5 web_research columns.
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                r#"
                CREATE TABLE kb_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                CREATE TABLE workspaces (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    root_path TEXT,
                    description TEXT NOT NULL DEFAULT '',
                    tags_json TEXT NOT NULL DEFAULT '[]',
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                CREATE TABLE documents (
                    id TEXT PRIMARY KEY,
                    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
                    file_path TEXT NOT NULL,
                    rel_path TEXT,
                    file_name TEXT NOT NULL,
                    ext TEXT NOT NULL,
                    app_source TEXT NOT NULL,
                    blake3_hash TEXT NOT NULL,
                    size_bytes INTEGER NOT NULL,
                    mtime_secs INTEGER NOT NULL,
                    tag TEXT NOT NULL DEFAULT 'SOP',
                    index_status TEXT NOT NULL,
                    required_app TEXT,
                    error_message TEXT,
                    chunk_count INTEGER NOT NULL DEFAULT 0,
                    indexed_at TEXT,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL,
                    UNIQUE(workspace_id, file_path)
                );
                INSERT INTO workspaces (id, name, created_at, updated_at)
                VALUES ('default', 'Default', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
                INSERT INTO documents (
                    id, workspace_id, file_path, rel_path, file_name, ext, app_source,
                    blake3_hash, size_bytes, mtime_secs, tag, index_status, required_app,
                    error_message, chunk_count, indexed_at, created_at, updated_at
                ) VALUES (
                    'd1', 'default', 'C:\\docs\\old.md', NULL, 'old.md', 'md', 'native_text',
                    'abc', 10, 100, 'SOP', 'indexed', NULL, NULL, 0,
                    '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'
                );
                "#,
            )
            .unwrap();
        }

        // Opening via KnowledgeStore must run PRAGMA table_info + ALTER TABLE idempotently.
        let kb = KnowledgeStore::open(&db_path).unwrap();
        let docs = kb.list_documents(Some("default")).unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].source_type, "local_file");
        assert_eq!(docs[0].source_url, None);
        assert_eq!(docs[0].domain, None);
        assert_eq!(docs[0].fetched_at, None);
        assert_eq!(docs[0].expires_at, None);

        // Second open must succeed without duplicate-column errors.
        drop(kb);
        let kb2 = KnowledgeStore::open(&db_path).unwrap();
        assert_eq!(kb2.list_documents(Some("default")).unwrap().len(), 1);
    }

    #[test]
    fn embed_text_dim_matches_local_fallback_and_reembeds_legacy_chunks_on_open() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("reembed.db");

        // Create KB with a doc, then wipe `vector_space_version` and overwrite `chunks_vec`
        // with a bogus vector to simulate legacy `embed_text_dim` vectors.
        {
            let kb = KnowledgeStore::open(&db_path).unwrap();
            let docs_dir = tmp.path().join("docs");
            fs::create_dir_all(&docs_dir).unwrap();
            fs::write(
                docs_dir.join("policy.md"),
                "## Quy trinh Bao gia\nLap bao gia qua GridCraft va WordCraft.\n",
            )
            .unwrap();
            kb.index_dir(&docs_dir).unwrap();

            kb.with_conn(|conn| {
                let mut bogus = vec![0.0_f32; DEFAULT_EMBED_DIM];
                bogus[0] = 1.0;
                let bogus_blob = encode_vec_slice(&bogus);
                let (chunk_id, ws_id): (i64, String) = conn.query_row(
                    "SELECT chunk_id, workspace_id FROM chunks_vec LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                conn.execute("DELETE FROM chunks_vec WHERE chunk_id = ?1", params![chunk_id])?;
                conn.execute(
                    "INSERT INTO chunks_vec (chunk_id, workspace_id, embedding) VALUES (?1, ?2, ?3)",
                    params![chunk_id, ws_id, bogus_blob],
                )?;
                conn.execute(
                    "DELETE FROM kb_meta WHERE key = ?1",
                    params![VECTOR_SPACE_VERSION_KEY],
                )?;
                Ok(())
            })
            .unwrap();
        }

        // Re-opening must re-embed chunks into LocalFallbackEmbedder space and record version.
        let reopened = KnowledgeStore::open(&db_path).unwrap();
        let ver: Option<String> = reopened
            .with_conn(|conn| {
                Ok(conn
                    .query_row(
                        "SELECT value FROM kb_meta WHERE key = ?1",
                        params![VECTOR_SPACE_VERSION_KEY],
                        |r| r.get(0),
                    )
                    .optional()?)
            })
            .unwrap();
        assert_eq!(ver.as_deref(), Some(CURRENT_VECTOR_SPACE_VERSION));

        let expected = llm_gateway::LocalFallbackEmbedder::with_dim(DEFAULT_EMBED_DIM)
            .embed_one("Quy trinh Bao gia\nLap bao gia qua GridCraft va WordCraft.");
        let direct = embed_text_dim(
            "Quy trinh Bao gia\nLap bao gia qua GridCraft va WordCraft.",
            DEFAULT_EMBED_DIM,
        );
        assert_eq!(direct, expected);

        let stored_blob: Vec<u8> = reopened
            .with_conn(|conn| {
                Ok(conn.query_row("SELECT embedding FROM chunks_vec LIMIT 1", [], |r| r.get(0))?)
            })
            .unwrap();
        assert_eq!(stored_blob, encode_vec_slice(&expected));
    }

    #[test]
    fn hybrid_search_filters_expired_and_tag_before_topk_and_invalidates_on_epoch() {
        let tmp = TempDir::new().unwrap();
        let kb = KnowledgeStore::open(&tmp.path().join("filter_epoch.db")).unwrap();
        let engine = kb.hybrid_search_engine();

        // Insert 30 expired web docs with identical high-matching text so they would swamp
        // candidate_k if not filtered before top-K truncation.
        let past = (Utc::now() - chrono::Duration::hours(3)).to_rfc3339();
        for i in 0..30 {
            let url = format!("https://expired.example.com/item-{i}");
            let (doc_id, _) = kb
                .ingest_web_document(
                    &WebDocumentInput {
                        workspace_id: EPHEMERAL_RESEARCH_WORKSPACE_ID.to_string(),
                        url: url.clone(),
                        canonical_url: url,
                        title: format!("Expired Solar Price {i}"),
                        domain: "expired.example.com".to_string(),
                        markdown: "## Solar Market\nBrent crude oil and solar tariff benchmark 2026.\n"
                            .to_string(),
                        fetched_at: Utc::now().to_rfc3339(),
                        ttl_hours: Some(1),
                        tag: Some("WebResearch".to_string()),
                    },
                    None,
                )
                .unwrap();
            kb.with_conn(|conn| {
                conn.execute(
                    "UPDATE documents SET expires_at = ?2 WHERE id = ?1",
                    params![&doc_id, &past],
                )?;
                Ok(())
            })
            .unwrap();
        }

        // Prime cache when no valid Policy doc exists yet.
        let initial = engine
            .search(
                "solar tariff benchmark",
                &HybridSearchOptions::new(3).with_tag("Policy"),
            )
            .unwrap();
        assert!(initial.is_empty());

        // Add a valid permanent Policy doc on the SAME connection; epoch must invalidate cache.
        let policy_dir = tmp.path().join("policy");
        fs::create_dir_all(&policy_dir).unwrap();
        fs::write(
            policy_dir.join("solar.md"),
            "## Solar Tariff\nApproved solar tariff benchmark guideline.\n",
        )
        .unwrap();
        kb.index_dir_with_tag(&policy_dir, "Policy").unwrap();

        let hits = engine
            .search(
                "solar tariff benchmark",
                &HybridSearchOptions::new(3).with_tag("Policy"),
            )
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].tag, "Policy");
        assert!(hits[0].vec_rank.is_some());
    }
}
