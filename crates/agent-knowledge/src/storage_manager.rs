use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, backup::Backup, params};
use serde::{Deserialize, Serialize};
use tempfile::TempDir;
use uuid::Uuid;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::{
    KB_SCHEMA_VERSION, KnowledgeError, Result, apply_knowledge_pragmas, apply_knowledge_schema,
    blake3_file_hex, ensure_sqlite_vec_registered, read_kb_meta,
    reembed_legacy_vectors_if_needed,
};

const BUNDLE_FORMAT_VERSION: u32 = 1;
const BACKUP_PAGES_PER_STEP: i32 = 128;
const BACKUP_STEP_SLEEP: Duration = Duration::from_millis(5);
const MANIFEST_ENTRY_NAME: &str = "manifest.json";
const SQLITE_ENTRY_NAME: &str = "knowledge.sqlite";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupMode {
    /// Incremental online hot backup via SQLite Backup API (non-blocking under WAL).
    Live,
    /// Single-file defragmented snapshot via `VACUUM INTO` (no `-wal`/`-shm` sidecars).
    Compacted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportScope {
    Full,
    Workspace(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictPolicy {
    KeepNewer,
    OverwriteTarget,
    KeepTarget,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BundleManifest {
    pub format_version: u32,
    pub scope: String,
    pub workspace_ids: Vec<String>,
    pub embedder_id: String,
    pub embedder_dim: usize,
    pub doc_count: usize,
    pub chunk_count: usize,
    pub sqlite_blake3: String,
    pub created_at: String,
    pub app_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupReport {
    pub path: PathBuf,
    pub mode: BackupMode,
    pub size_bytes: u64,
    pub blake3_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportReport {
    pub bundle_path: PathBuf,
    pub manifest: BundleManifest,
    pub bundle_size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreReport {
    pub pre_restore_snapshot_path: PathBuf,
    pub workspaces_restored: usize,
    pub docs_restored: usize,
    pub chunks_restored: usize,
    pub embedder_mismatch_warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeReport {
    pub docs_inserted: usize,
    pub docs_skipped_dedup: usize,
    pub docs_updated: usize,
    pub chunks_inserted: usize,
    pub reembed_queued: usize,
    pub pre_merge_snapshot_path: PathBuf,
}

#[derive(Clone)]
pub struct KnowledgeStorageManager {
    kb_path: PathBuf,
    backups_dir: PathBuf,
    conn: Arc<Mutex<Connection>>,
    mutation_epoch: Arc<AtomicU64>,
    embedder_dim: usize,
}

impl KnowledgeStorageManager {
    pub fn new(
        kb_path: PathBuf,
        backups_dir: PathBuf,
        conn: Arc<Mutex<Connection>>,
        mutation_epoch: Arc<AtomicU64>,
        embedder_dim: usize,
    ) -> Self {
        Self {
            kb_path,
            backups_dir,
            conn,
            mutation_epoch,
            embedder_dim,
        }
    }

    pub fn kb_path(&self) -> &Path {
        &self.kb_path
    }

    pub fn backups_dir(&self) -> &Path {
        &self.backups_dir
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.conn.lock().map_err(|_| KnowledgeError::LockPoisoned)
    }

    /// Performs an online backup of `eaa_knowledge.db` without blocking active readers.
    pub fn backup_online(&self, dest: &Path, mode: BackupMode) -> Result<BackupReport> {
        ensure_sqlite_vec_registered();
        if let Some(parent) = dest.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let parent_dir = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let temp_name = format!(
            ".kb_backup_{}_{}.tmp",
            Utc::now().format("%Y%m%d%H%M%S"),
            short_uuid()
        );
        let temp_path = parent_dir.join(temp_name);

        let backup_res: Result<()> = (|| {
            let src_conn = self.lock_conn()?;
            match mode {
                BackupMode::Live => {
                    let mut dst_conn = Connection::open(&temp_path)?;
                    let backup = Backup::new(&src_conn, &mut dst_conn)?;
                    backup.run_to_completion(BACKUP_PAGES_PER_STEP, BACKUP_STEP_SLEEP, None)?;
                    drop(backup);
                    drop(dst_conn);
                }
                BackupMode::Compacted => {
                    let temp_str = temp_path.to_string_lossy().to_string();
                    src_conn.execute("VACUUM INTO ?1", params![temp_str])?;
                }
            }
            Ok(())
        })();

        if let Err(err) = backup_res {
            let _ = fs::remove_file(&temp_path);
            return Err(err);
        }

        replace_file_atomic(&temp_path, dest)?;
        let size_bytes = fs::metadata(dest)?.len();
        let blake3_hash = blake3_file_hex(dest)?;

        Ok(BackupReport {
            path: dest.to_path_buf(),
            mode,
            size_bytes,
            blake3_hash,
        })
    }

    /// Exports a portable `.eaa-kb` ZIP bundle (full KB or single workspace) with pre-computed vectors.
    pub fn export_bundle(&self, dest_path: &Path, scope: ExportScope) -> Result<ExportReport> {
        ensure_sqlite_vec_registered();
        if let Some(parent) = dest_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let staging = TempDir::new()?;
        let staged_sqlite = staging.path().join(SQLITE_ENTRY_NAME);

        let (scope_label, workspace_ids, embedder_id, embedder_dim, doc_count, chunk_count) =
            match &scope {
                ExportScope::Full => {
                    {
                        let src_conn = self.lock_conn()?;
                        let staged_str = staged_sqlite.to_string_lossy().to_string();
                        src_conn.execute("VACUUM INTO ?1", params![staged_str])?;
                    }
                    // Drop FTS5 virtual table + triggers from bundle copy to save ~35% size,
                    // then VACUUM so bundle is compact while keeping all pre-computed chunks_vec.
                    let exp_conn = Connection::open(&staged_sqlite)?;
                    exp_conn.execute_batch(
                        r#"
                        DROP TRIGGER IF EXISTS trg_chunks_ai;
                        DROP TRIGGER IF EXISTS trg_chunks_ad;
                        DROP TRIGGER IF EXISTS trg_chunks_au;
                        DROP TABLE IF EXISTS chunks_fts;
                        VACUUM;
                        "#,
                    )?;
                    let (emb_id, emb_dim) = read_kb_meta(&exp_conn)?;
                    let ws_ids = query_workspace_ids(&exp_conn)?;
                    let docs = query_count(&exp_conn, "SELECT COUNT(*) FROM documents")?;
                    let chunks = query_count(&exp_conn, "SELECT COUNT(*) FROM document_chunks")?;
                    drop(exp_conn);
                    ("full".to_string(), ws_ids, emb_id, emb_dim, docs, chunks)
                }
                ExportScope::Workspace(ws_id) => {
                    type WorkspaceRow = (String, String, Option<String>, String, String, String, String);
                    type DocRow = (
                        String, String, String, Option<String>, String, String, String,
                        String, i64, i64, String, String, Option<String>,
                        Option<String>, i64, Option<String>, String, String,
                        Option<String>, Option<String>, Option<String>, Option<String>, Option<String>,
                    );
                    type ChunkRow = (
                        i64, String, String, String, i64, String,
                        String, String, String, String, String,
                        i64, i64, Option<String>, String,
                    );
                    type VecRow = (i64, String, Vec<u8>);
                    type QueueRow = (
                        Option<String>, String, String, String, String, String,
                        i64, Option<String>, String, String,
                    );

                    // Snapshot all workspace rows under a short read lock, then release the live DB lock
                    // before writing and VACUUMing the staged export file.
                    let (emb_id, emb_dim, meta_rows, ws_row, doc_rows_buf, chunk_rows_buf, vec_rows_buf, queue_rows_buf) = {
                        let src_conn = self.lock_conn()?;
                        let ws_exists: bool = src_conn
                            .query_row(
                                "SELECT 1 FROM workspaces WHERE id = ?1",
                                params![ws_id],
                                |_| Ok(true),
                            )
                            .optional()?
                            .unwrap_or(false);
                        if !ws_exists {
                            return Err(KnowledgeError::WorkspaceNotFound(ws_id.clone()));
                        }
                        let (emb_id, emb_dim) = read_kb_meta(&src_conn)?;

                        let mut meta_rows: Vec<(String, String)> = Vec::new();
                        {
                            let mut stmt = src_conn.prepare("SELECT key, value FROM kb_meta")?;
                            let rows = stmt.query_map([], |r| {
                                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                            })?;
                            for row in rows {
                                meta_rows.push(row?);
                            }
                        }

                        let ws_row: WorkspaceRow = src_conn.query_row(
                            "SELECT id, name, root_path, description, tags_json, created_at, updated_at FROM workspaces WHERE id = ?1",
                            params![ws_id],
                            |r| {
                                Ok((
                                    r.get(0)?,
                                    r.get(1)?,
                                    r.get(2)?,
                                    r.get(3)?,
                                    r.get(4)?,
                                    r.get(5)?,
                                    r.get(6)?,
                                ))
                            },
                        )?;

                        let mut doc_rows_buf: Vec<DocRow> = Vec::new();
                        {
                            let mut stmt = src_conn.prepare(
                                r#"
                                SELECT id, workspace_id, file_path, rel_path, file_name, ext, app_source,
                                       blake3_hash, size_bytes, mtime_secs, tag, index_status, required_app,
                                       error_message, chunk_count, indexed_at, created_at, updated_at,
                                       source_type, source_url, domain, fetched_at, expires_at
                                FROM documents
                                WHERE workspace_id = ?1
                                "#,
                            )?;
                            let mut rows = stmt.query(params![ws_id])?;
                            while let Some(r) = rows.next()? {
                                doc_rows_buf.push((
                                    r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?,
                                    r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?, r.get(11)?, r.get(12)?,
                                    r.get(13)?, r.get(14)?, r.get(15)?, r.get(16)?, r.get(17)?,
                                    r.get(18)?, r.get(19)?, r.get(20)?, r.get(21)?, r.get(22)?,
                                ));
                            }
                        }

                        let mut chunk_rows_buf: Vec<ChunkRow> = Vec::new();
                        {
                            let mut stmt = src_conn.prepare(
                                r#"
                                SELECT id, chunk_uid, doc_id, workspace_id, chunk_index, structural_path,
                                       heading, content, content_hash, folded_heading, folded_content,
                                       token_estimate, char_count, metadata_json, created_at
                                FROM document_chunks
                                WHERE workspace_id = ?1
                                ORDER BY id ASC
                                "#,
                            )?;
                            let mut rows = stmt.query(params![ws_id])?;
                            while let Some(r) = rows.next()? {
                                chunk_rows_buf.push((
                                    r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?,
                                    r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?,
                                    r.get(11)?, r.get(12)?, r.get(13)?, r.get(14)?,
                                ));
                            }
                        }

                        let mut vec_rows_buf: Vec<VecRow> = Vec::new();
                        {
                            let mut stmt = src_conn.prepare(
                                "SELECT chunk_id, workspace_id, embedding FROM chunks_vec WHERE workspace_id = ?1",
                            )?;
                            let mut rows = stmt.query(params![ws_id])?;
                            while let Some(r) = rows.next()? {
                                vec_rows_buf.push((r.get(0)?, r.get(1)?, r.get(2)?));
                            }
                        }

                        let mut queue_rows_buf: Vec<QueueRow> = Vec::new();
                        {
                            let mut stmt = src_conn.prepare(
                                r#"
                                SELECT doc_id, workspace_id, file_path, required_app, reason, status,
                                       retry_count, last_error, enqueued_at, updated_at
                                FROM indexing_queue
                                WHERE workspace_id = ?1
                                "#,
                            )?;
                            let mut rows = stmt.query(params![ws_id])?;
                            while let Some(r) = rows.next()? {
                                queue_rows_buf.push((
                                    r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?,
                                    r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?,
                                ));
                            }
                        }

                        (
                            emb_id,
                            emb_dim,
                            meta_rows,
                            ws_row,
                            doc_rows_buf,
                            chunk_rows_buf,
                            vec_rows_buf,
                            queue_rows_buf,
                        )
                    };

                    let exp_conn = Connection::open(&staged_sqlite)?;
                    apply_knowledge_schema(&exp_conn, emb_dim, false)?;

                    for (k, v) in meta_rows {
                        exp_conn.execute(
                            "INSERT OR REPLACE INTO kb_meta (key, value) VALUES (?1, ?2)",
                            params![k, v],
                        )?;
                    }

                    exp_conn.execute(
                        "INSERT OR REPLACE INTO workspaces (id, name, root_path, description, tags_json, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![ws_row.0, ws_row.1, ws_row.2, ws_row.3, ws_row.4, ws_row.5, ws_row.6],
                    )?;

                    let doc_count = doc_rows_buf.len();
                    for doc in doc_rows_buf {
                        exp_conn.execute(
                            r#"
                            INSERT INTO documents (
                                id, workspace_id, file_path, rel_path, file_name, ext, app_source,
                                blake3_hash, size_bytes, mtime_secs, tag, index_status, required_app,
                                error_message, chunk_count, indexed_at, created_at, updated_at,
                                source_type, source_url, domain, fetched_at, expires_at
                            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23)
                            "#,
                            params![
                                doc.0, doc.1, doc.2, doc.3, doc.4, doc.5, doc.6,
                                doc.7, doc.8, doc.9, doc.10, doc.11, doc.12,
                                doc.13, doc.14, doc.15, doc.16, doc.17,
                                doc.18.unwrap_or_else(crate::default_source_type),
                                doc.19, doc.20, doc.21, doc.22,
                            ],
                        )?;
                    }

                    let chunk_count = chunk_rows_buf.len();
                    for ch in chunk_rows_buf {
                        exp_conn.execute(
                            r#"
                            INSERT INTO document_chunks (
                                id, chunk_uid, doc_id, workspace_id, chunk_index, structural_path,
                                heading, content, content_hash, folded_heading, folded_content,
                                token_estimate, char_count, metadata_json, created_at
                            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
                            "#,
                            params![
                                ch.0, ch.1, ch.2, ch.3, ch.4, ch.5,
                                ch.6, ch.7, ch.8, ch.9, ch.10,
                                ch.11, ch.12, ch.13, ch.14,
                            ],
                        )?;
                    }

                    for v in vec_rows_buf {
                        exp_conn.execute(
                            "INSERT INTO chunks_vec (chunk_id, workspace_id, embedding) VALUES (?1, ?2, ?3)",
                            params![v.0, v.1, v.2],
                        )?;
                    }

                    for q in queue_rows_buf {
                        exp_conn.execute(
                            r#"
                            INSERT INTO indexing_queue (
                                doc_id, workspace_id, file_path, required_app, reason, status,
                                retry_count, last_error, enqueued_at, updated_at
                            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                            "#,
                            params![q.0, q.1, q.2, q.3, q.4, q.5, q.6, q.7, q.8, q.9],
                        )?;
                    }

                    exp_conn.execute_batch("VACUUM;")?;
                    drop(exp_conn);
                    (
                        format!("workspace:{ws_id}"),
                        vec![ws_id.clone()],
                        emb_id,
                        emb_dim,
                        doc_count,
                        chunk_count,
                    )
                }
            };

        let sqlite_blake3 = blake3_file_hex(&staged_sqlite)?;
        let manifest = BundleManifest {
            format_version: BUNDLE_FORMAT_VERSION,
            scope: scope_label,
            workspace_ids,
            embedder_id,
            embedder_dim,
            doc_count,
            chunk_count,
            sqlite_blake3,
            created_at: Utc::now().to_rfc3339(),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
        };

        // Write ZIP atomically (.tmp -> sync_all -> rename)
        let parent_dir = dest_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let tmp_zip_path = parent_dir.join(format!(
            ".eaa_kb_export_{}_{}.tmp",
            Utc::now().format("%Y%m%d%H%M%S"),
            short_uuid()
        ));

        let write_res: Result<()> = (|| {
            let file = File::create(&tmp_zip_path)?;
            let mut zip = ZipWriter::new(file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

            let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
            zip.start_file(MANIFEST_ENTRY_NAME, opts)?;
            zip.write_all(&manifest_bytes)?;

            zip.start_file(SQLITE_ENTRY_NAME, opts)?;
            let mut sqlite_file = BufReader::new(File::open(&staged_sqlite)?);
            let mut buf = [0u8; 64 * 1024];
            loop {
                let n = sqlite_file.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                zip.write_all(&buf[..n])?;
            }

            let finished_file = zip.finish()?;
            finished_file.sync_all()?;
            Ok(())
        })();

        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp_zip_path);
            return Err(err);
        }

        replace_file_atomic(&tmp_zip_path, dest_path)?;
        let bundle_size_bytes = fs::metadata(dest_path)?.len();

        Ok(ExportReport {
            bundle_path: dest_path.to_path_buf(),
            manifest,
            bundle_size_bytes,
        })
    }

    /// Restores a verified `.eaa-kb` bundle into the live `eaa_knowledge.db` connection.
    ///
    /// Always creates a mandatory pre-restore auto-snapshot in `backups_dir` first;
    /// if the snapshot fails, restore is aborted immediately before touching the live DB.
    pub fn restore_bundle(&self, bundle_path: &Path) -> Result<RestoreReport> {
        ensure_sqlite_vec_registered();
        let (staging_dir, manifest, extracted_sqlite) = extract_and_verify_bundle(bundle_path)?;

        let (local_embedder_id, local_embedder_dim) = {
            let conn = self.lock_conn()?;
            read_kb_meta(&conn)?
        };

        let embedder_mismatch_warning = if local_embedder_id != manifest.embedder_id
            || local_embedder_dim != manifest.embedder_dim
        {
            Some(format!(
                "bundle embedder ({}:{}) differs from local ({}:{})",
                manifest.embedder_id, manifest.embedder_dim, local_embedder_id, local_embedder_dim
            ))
        } else {
            None
        };

        // Mandatory pre-restore auto-snapshot. Abort immediately on failure.
        let snapshot_path = self.create_auto_snapshot("pre_restore")?;

        // Windows-safe live restore via rusqlite::backup::Backup into the active Connection.
        let (workspaces_restored, docs_restored, chunks_restored) = {
            let src_conn = Connection::open_with_flags(
                &extracted_sqlite,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            let mut dst_conn = self.lock_conn()?;
            {
                let backup = Backup::new(&src_conn, &mut dst_conn)?;
                backup.run_to_completion(BACKUP_PAGES_PER_STEP, BACKUP_STEP_SLEEP, None)?;
            }
            drop(src_conn);

            apply_knowledge_pragmas(&dst_conn)?;
            let target_dim = manifest.embedder_dim.max(self.embedder_dim);
            apply_knowledge_schema(&dst_conn, target_dim, true)?;
            let _ = reembed_legacy_vectors_if_needed(&mut dst_conn, target_dim)?;
            dst_conn.execute_batch(
                r#"
                PRAGMA wal_checkpoint(TRUNCATE);
                INSERT INTO chunks_fts(chunks_fts) VALUES('rebuild');
                "#,
            )?;

            let ws = query_count(&dst_conn, "SELECT COUNT(*) FROM workspaces")?;
            let docs = query_count(&dst_conn, "SELECT COUNT(*) FROM documents")?;
            let chunks = query_count(&dst_conn, "SELECT COUNT(*) FROM document_chunks")?;
            (ws, docs, chunks)
        };

        self.mutation_epoch.fetch_add(1, Ordering::AcqRel);
        drop(staging_dir);

        Ok(RestoreReport {
            pre_restore_snapshot_path: snapshot_path,
            workspaces_restored,
            docs_restored,
            chunks_restored,
            embedder_mismatch_warning,
        })
    }

    /// Merges a verified `.eaa-kb` bundle into the live KB with `blake3_hash` deduplication.
    ///
    /// Copies pre-computed `chunks_vec` vectors directly when embedder ID & dimension match
    /// (zero re-embedding); otherwise enqueues `reason = 'reembed'` in `indexing_queue`.
    pub fn merge_bundle(
        &self,
        bundle_path: &Path,
        target_workspace_id: Option<&str>,
        conflict_policy: ConflictPolicy,
    ) -> Result<MergeReport> {
        ensure_sqlite_vec_registered();
        let (staging_dir, manifest, extracted_sqlite) = extract_and_verify_bundle(bundle_path)?;

        // Mandatory pre-merge auto-snapshot. Abort immediately on failure.
        let snapshot_path = self.create_auto_snapshot("pre_merge")?;

        let src_conn = Connection::open_with_flags(
            &extracted_sqlite,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;

        let mut dst_conn = self.lock_conn()?;
        let (local_embedder_id, local_embedder_dim) = read_kb_meta(&dst_conn)?;
        let embedder_matches = local_embedder_id == manifest.embedder_id
            && local_embedder_dim == manifest.embedder_dim;

        let tx = dst_conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = Utc::now().to_rfc3339();

        // Upsert workspaces
        if let Some(target_ws) = target_workspace_id {
            tx.execute(
                r#"
                INSERT OR IGNORE INTO workspaces (id, name, root_path, description, tags_json, created_at, updated_at)
                VALUES (?1, ?2, NULL, '', '[]', ?3, ?3)
                "#,
                params![target_ws, target_ws, now],
            )?;
        } else {
            let mut ws_stmt = src_conn.prepare(
                "SELECT id, name, root_path, description, tags_json, created_at, updated_at FROM workspaces",
            )?;
            let mut ws_rows = ws_stmt.query([])?;
            while let Some(r) = ws_rows.next()? {
                let ws_id: String = r.get(0)?;
                let ws_name: String = r.get(1)?;
                let ws_root: Option<String> = r.get(2)?;
                let ws_desc: String = r.get(3)?;
                let ws_tags: String = r.get(4)?;
                let ws_created: String = r.get(5)?;
                let ws_updated: String = r.get(6)?;
                // Avoid UNIQUE root_path collision if another workspace already owns root_path
                let safe_root = if let Some(ref rp) = ws_root {
                    let taken: bool = tx
                        .query_row(
                            "SELECT 1 FROM workspaces WHERE root_path = ?1 AND id != ?2",
                            params![rp, &ws_id],
                            |_| Ok(true),
                        )
                        .optional()?
                        .unwrap_or(false);
                    if taken { None } else { ws_root }
                } else {
                    None
                };
                tx.execute(
                    r#"
                    INSERT OR IGNORE INTO workspaces (id, name, root_path, description, tags_json, created_at, updated_at)
                    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                    "#,
                    params![
                        ws_id, ws_name, safe_root, ws_desc, ws_tags, ws_created, ws_updated
                    ],
                )?;
            }
        }

        let mut docs_inserted = 0usize;
        let mut docs_skipped_dedup = 0usize;
        let mut docs_updated = 0usize;
        let mut chunks_inserted = 0usize;
        let mut reembed_queued = 0usize;

        let src_doc_cols: HashSet<String> = {
            let mut col_stmt = src_conn.prepare("PRAGMA table_info(documents)")?;
            let cols = col_stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(|r| r.ok())
                .collect();
            cols
        };
        let src_source_type_expr = if src_doc_cols.contains("source_type") {
            "COALESCE(source_type, 'local_file')"
        } else {
            "'local_file'"
        };
        let src_source_url_expr = if src_doc_cols.contains("source_url") {
            "source_url"
        } else {
            "NULL"
        };
        let src_domain_expr = if src_doc_cols.contains("domain") {
            "domain"
        } else {
            "NULL"
        };
        let src_fetched_at_expr = if src_doc_cols.contains("fetched_at") {
            "fetched_at"
        } else {
            "NULL"
        };
        let src_expires_at_expr = if src_doc_cols.contains("expires_at") {
            "expires_at"
        } else {
            "NULL"
        };
        let select_docs_sql = format!(
            r#"
            SELECT id, workspace_id, file_path, rel_path, file_name, ext, app_source,
                   blake3_hash, size_bytes, mtime_secs, tag, index_status, required_app,
                   error_message, chunk_count, indexed_at, created_at, updated_at,
                   {src_source_type_expr}, {src_source_url_expr}, {src_domain_expr},
                   {src_fetched_at_expr}, {src_expires_at_expr}
            FROM documents
            "#
        );

        let mut doc_stmt = src_conn.prepare(&select_docs_sql)?;
        let mut doc_rows = doc_stmt.query([])?;

        while let Some(r) = doc_rows.next()? {
            let src_doc_id: String = r.get(0)?;
            let src_ws_id: String = r.get(1)?;
            let file_path: String = r.get(2)?;
            let rel_path: Option<String> = r.get(3)?;
            let file_name: String = r.get(4)?;
            let ext: String = r.get(5)?;
            let app_source: String = r.get(6)?;
            let blake3_hash: String = r.get(7)?;
            let size_bytes: i64 = r.get(8)?;
            let mtime_secs: i64 = r.get(9)?;
            let tag: String = r.get(10)?;
            let index_status: String = r.get(11)?;
            let required_app: Option<String> = r.get(12)?;
            let error_message: Option<String> = r.get(13)?;
            let chunk_count: i64 = r.get(14)?;
            let indexed_at: Option<String> = r.get(15)?;
            let created_at: String = r.get(16)?;
            let updated_at: String = r.get(17)?;
            let source_type: String = r.get(18)?;
            let source_url: Option<String> = r.get(19)?;
            let domain: Option<String> = r.get(20)?;
            let fetched_at: Option<String> = r.get(21)?;
            let expires_at: Option<String> = r.get(22)?;

            let dest_ws_id = target_workspace_id
                .map(ToOwned::to_owned)
                .unwrap_or(src_ws_id);

            // 1. Content deduplication by (workspace_id, blake3_hash)
            let hash_exists: bool = tx
                .query_row(
                    "SELECT 1 FROM documents WHERE workspace_id = ?1 AND blake3_hash = ?2 LIMIT 1",
                    params![&dest_ws_id, &blake3_hash],
                    |_| Ok(true),
                )
                .optional()?
                .unwrap_or(false);
            if hash_exists {
                docs_skipped_dedup += 1;
                continue;
            }

            // 2. Check path collision in destination workspace
            let existing_at_path: Option<(String, i64, String)> = tx
                .query_row(
                    "SELECT id, mtime_secs, updated_at FROM documents WHERE workspace_id = ?1 AND file_path = ?2",
                    params![&dest_ws_id, &file_path],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;

            let is_update = if let Some((old_doc_id, old_mtime, old_updated)) = existing_at_path {
                let should_overwrite = match conflict_policy {
                    ConflictPolicy::KeepTarget => false,
                    ConflictPolicy::OverwriteTarget => true,
                    ConflictPolicy::KeepNewer => {
                        mtime_secs > old_mtime
                            || (mtime_secs == old_mtime && updated_at > old_updated)
                    }
                };
                if !should_overwrite {
                    continue;
                }
                // Remove old vectors first (virtual table doesn't cascade), then document row
                tx.execute(
                    "DELETE FROM chunks_vec WHERE chunk_id IN (SELECT id FROM document_chunks WHERE doc_id = ?1)",
                    params![&old_doc_id],
                )?;
                tx.execute("DELETE FROM documents WHERE id = ?1", params![&old_doc_id])?;
                true
            } else {
                false
            };

            // Avoid PK collision if src_doc_id already exists in another workspace
            let id_collision: bool = tx
                .query_row(
                    "SELECT 1 FROM documents WHERE id = ?1",
                    params![&src_doc_id],
                    |_| Ok(true),
                )
                .optional()?
                .unwrap_or(false);
            let dest_doc_id = if id_collision {
                Uuid::new_v4().to_string()
            } else {
                src_doc_id.clone()
            };

            tx.execute(
                r#"
                INSERT INTO documents (
                    id, workspace_id, file_path, rel_path, file_name, ext, app_source,
                    blake3_hash, size_bytes, mtime_secs, tag, index_status, required_app,
                    error_message, chunk_count, indexed_at, created_at, updated_at,
                    source_type, source_url, domain, fetched_at, expires_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23)
                "#,
                params![
                    &dest_doc_id,
                    &dest_ws_id,
                    &file_path,
                    &rel_path,
                    &file_name,
                    &ext,
                    &app_source,
                    &blake3_hash,
                    size_bytes,
                    mtime_secs,
                    &tag,
                    &index_status,
                    &required_app,
                    &error_message,
                    chunk_count,
                    &indexed_at,
                    &created_at,
                    &updated_at,
                    &source_type,
                    &source_url,
                    &domain,
                    &fetched_at,
                    &expires_at,
                ],
            )?;

            // Copy chunks + pre-computed vectors (or enqueue reembed on mismatch)
            let mut chunk_stmt = src_conn.prepare(
                r#"
                SELECT id, chunk_uid, chunk_index, structural_path, heading, content,
                       content_hash, folded_heading, folded_content, token_estimate,
                       char_count, metadata_json, created_at
                FROM document_chunks
                WHERE doc_id = ?1
                ORDER BY chunk_index ASC, id ASC
                "#,
            )?;
            let mut chunk_rows = chunk_stmt.query(params![&src_doc_id])?;
            let mut doc_needs_reembed = !embedder_matches;

            while let Some(cr) = chunk_rows.next()? {
                let src_chunk_id: i64 = cr.get(0)?;
                let src_chunk_uid: String = cr.get(1)?;
                let chunk_index: i64 = cr.get(2)?;
                let structural_path: String = cr.get(3)?;
                let heading: String = cr.get(4)?;
                let content: String = cr.get(5)?;
                let content_hash: String = cr.get(6)?;
                let folded_heading: String = cr.get(7)?;
                let folded_content: String = cr.get(8)?;
                let token_estimate: i64 = cr.get(9)?;
                let char_count: i64 = cr.get(10)?;
                let metadata_json: Option<String> = cr.get(11)?;
                let chunk_created_at: String = cr.get(12)?;

                let uid_collision: bool = tx
                    .query_row(
                        "SELECT 1 FROM document_chunks WHERE chunk_uid = ?1",
                        params![&src_chunk_uid],
                        |_| Ok(true),
                    )
                    .optional()?
                    .unwrap_or(false);
                let dest_chunk_uid = if uid_collision {
                    Uuid::new_v4().to_string()
                } else {
                    src_chunk_uid
                };

                tx.execute(
                    r#"
                    INSERT INTO document_chunks (
                        chunk_uid, doc_id, workspace_id, chunk_index, structural_path,
                        heading, content, content_hash, folded_heading, folded_content,
                        token_estimate, char_count, metadata_json, created_at
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
                    "#,
                    params![
                        &dest_chunk_uid,
                        &dest_doc_id,
                        &dest_ws_id,
                        chunk_index,
                        &structural_path,
                        &heading,
                        &content,
                        &content_hash,
                        &folded_heading,
                        &folded_content,
                        token_estimate,
                        char_count,
                        &metadata_json,
                        &chunk_created_at,
                    ],
                )?;
                let new_chunk_id = tx.last_insert_rowid();
                chunks_inserted += 1;

                if embedder_matches {
                    let vec_blob: Option<Vec<u8>> = src_conn
                        .query_row(
                            "SELECT embedding FROM chunks_vec WHERE chunk_id = ?1",
                            params![src_chunk_id],
                            |vr| vr.get(0),
                        )
                        .optional()?;
                    if let Some(blob) = vec_blob {
                        tx.execute(
                            "INSERT INTO chunks_vec (chunk_id, workspace_id, embedding) VALUES (?1, ?2, ?3)",
                            params![new_chunk_id, &dest_ws_id, blob],
                        )?;
                    } else {
                        doc_needs_reembed = true;
                    }
                }
            }

            if doc_needs_reembed {
                tx.execute(
                    r#"
                    INSERT OR REPLACE INTO indexing_queue (
                        doc_id, workspace_id, file_path, required_app, reason, status,
                        retry_count, last_error, enqueued_at, updated_at
                    ) VALUES (?1, ?2, ?3, ?4, 'reembed', 'pending', 0, NULL, ?5, ?5)
                    "#,
                    params![&dest_doc_id, &dest_ws_id, &file_path, &app_source, &now],
                )?;
                reembed_queued += 1;
            }

            if is_update {
                docs_updated += 1;
            } else {
                docs_inserted += 1;
            }
        }

        drop(doc_rows);
        drop(doc_stmt);
        tx.commit()?;
        let _ = dst_conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()));
        drop(dst_conn);
        self.mutation_epoch.fetch_add(1, Ordering::AcqRel);
        drop(src_conn);
        drop(staging_dir);

        Ok(MergeReport {
            docs_inserted,
            docs_skipped_dedup,
            docs_updated,
            chunks_inserted,
            reembed_queued,
            pre_merge_snapshot_path: snapshot_path,
        })
    }

    fn create_auto_snapshot(&self, prefix: &str) -> Result<PathBuf> {
        fs::create_dir_all(&self.backups_dir).map_err(|e| {
            KnowledgeError::SnapshotFailed(format!(
                "failed to create backups_dir `{}`: {e}",
                self.backups_dir.display()
            ))
        })?;
        let filename = format!(
            "{prefix}_{}_{}.db",
            Utc::now().format("%Y%m%d_%H%M%S"),
            short_uuid()
        );
        let snapshot_path = self.backups_dir.join(filename);
        self.backup_online(&snapshot_path, BackupMode::Live)
            .map_err(|e| {
                KnowledgeError::SnapshotFailed(format!(
                    "failed to write mandatory pre-operation snapshot `{}`: {e}",
                    snapshot_path.display()
                ))
            })?;
        Ok(snapshot_path)
    }
}

fn extract_and_verify_bundle(bundle_path: &Path) -> Result<(TempDir, BundleManifest, PathBuf)> {
    let file = File::open(bundle_path)?;
    let mut archive = ZipArchive::new(file)?;

    let staging_dir = TempDir::new()?;

    // Extract manifest.json
    let manifest: BundleManifest = {
        let mut entry = archive.by_name(MANIFEST_ENTRY_NAME).map_err(|e| {
            KnowledgeError::InvalidBundle(format!("missing `{MANIFEST_ENTRY_NAME}`: {e}"))
        })?;
        let mut raw = Vec::new();
        entry.read_to_end(&mut raw)?;
        serde_json::from_slice(&raw)?
    };

    if manifest.format_version != BUNDLE_FORMAT_VERSION {
        return Err(KnowledgeError::InvalidBundle(format!(
            "unsupported bundle format_version: {} (expected {})",
            manifest.format_version, BUNDLE_FORMAT_VERSION
        )));
    }

    // Extract knowledge.sqlite
    let extracted_sqlite = staging_dir.path().join(SQLITE_ENTRY_NAME);
    {
        let mut entry = archive.by_name(SQLITE_ENTRY_NAME).map_err(|e| {
            KnowledgeError::InvalidBundle(format!("missing `{SQLITE_ENTRY_NAME}`: {e}"))
        })?;
        let mut out = File::create(&extracted_sqlite)?;
        std::io::copy(&mut entry, &mut out)?;
        out.sync_all()?;
    }

    // Verify blake3 checksum
    let actual_blake3 = blake3_file_hex(&extracted_sqlite)?;
    if actual_blake3 != manifest.sqlite_blake3 {
        return Err(KnowledgeError::IntegrityCheckFailed(format!(
            "sqlite blake3 mismatch: expected {}, got {}",
            manifest.sqlite_blake3, actual_blake3
        )));
    }

    // Verify SQLite integrity_check + schema_version
    let check_conn = Connection::open_with_flags(
        &extracted_sqlite,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let integrity: String = check_conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    if integrity != "ok" {
        return Err(KnowledgeError::IntegrityCheckFailed(format!(
            "PRAGMA integrity_check failed: {integrity}"
        )));
    }

    let schema_version: Option<String> = check_conn
        .query_row(
            "SELECT value FROM kb_meta WHERE key = 'schema_version'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    if schema_version.as_deref() != Some(KB_SCHEMA_VERSION) {
        return Err(KnowledgeError::InvalidBundle(format!(
            "incompatible kb_meta schema_version: {:?} (expected {})",
            schema_version, KB_SCHEMA_VERSION
        )));
    }

    // Verify required core tables exist
    let mut table_stmt =
        check_conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?;
    let tables: HashSet<String> = table_stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .filter_map(|r| r.ok())
        .collect();
    for required in ["kb_meta", "workspaces", "documents", "document_chunks", "chunks_vec"] {
        if !tables.contains(required) {
            return Err(KnowledgeError::InvalidBundle(format!(
                "bundle sqlite missing required table `{required}`"
            )));
        }
    }
    drop(table_stmt);
    drop(check_conn);

    Ok((staging_dir, manifest, extracted_sqlite))
}

fn query_workspace_ids(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT id FROM workspaces ORDER BY id ASC")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    let mut ids = Vec::new();
    for r in rows {
        ids.push(r?);
    }
    Ok(ids)
}

fn query_count(conn: &Connection, sql: &str) -> Result<usize> {
    let count: i64 = conn.query_row(sql, [], |r| r.get(0))?;
    Ok(count.max(0) as usize)
}

fn short_uuid() -> String {
    let raw = Uuid::new_v4().simple().to_string();
    raw.chars().take(8).collect()
}

fn replace_file_atomic(tmp_path: &Path, dest_path: &Path) -> Result<()> {
    match fs::rename(tmp_path, dest_path) {
        Ok(()) => Ok(()),
        Err(first_err) => {
            // On Windows, fs::rename fails if dest_path already exists.
            if dest_path.exists() {
                fs::remove_file(dest_path)?;
                fs::rename(tmp_path, dest_path)?;
                Ok(())
            } else {
                Err(first_err.into())
            }
        }
    }
}
