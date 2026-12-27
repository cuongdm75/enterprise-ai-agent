//! Full local Knowledge Base CRUD operations, pagination, manual entries, and index health/repair.
//!
//! All mutations targeting `documents` or `document_chunks` explicitly remove corresponding rows
//! from the `sqlite-vec` `chunks_vec` virtual table **before** deleting parent rows (because
//! `vec0` virtual tables do not support foreign-key cascades), keeping `documents`,
//! `document_chunks`, `chunks_fts`, and `chunks_vec` atomically synchronized.

use std::collections::HashMap;
#[cfg(feature = "onnx-fastembed")]
use std::sync::{Mutex, OnceLock};

use chrono::Utc;
use llm_gateway::{EmbeddingRequest, EmbeddingService, LocalFallbackEmbedder};
use rusqlite::{OptionalExtension, TransactionBehavior, params, types::Value as SqlValue};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::chunker::{
    ChunkerConfig, StructuredChunk, chunk_markdown, compute_chunk_content_hash,
};
use crate::{
    DEFAULT_WORKSPACE_ID, DocumentRecord, KnowledgeError, KnowledgeStore, Result,
    encode_vec_slice, fold_vi_ascii, map_doc_row, normalize_vec_nonzero, read_kb_meta,
};

const DEFAULT_PAGE_LIMIT: usize = 50;
const MAX_PAGE_LIMIT: usize = 500;

/// Full metadata + text view of a single chunk stored in `document_chunks`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkRecord {
    pub id: i64,
    pub chunk_uid: String,
    pub doc_id: String,
    pub workspace_id: String,
    pub chunk_index: i64,
    pub structural_path: String,
    pub heading: String,
    pub content: String,
    pub token_estimate: i64,
    pub char_count: i64,
    pub metadata_json: Option<String>,
    pub created_at: String,
}

/// Filter and pagination options for [`KnowledgeStore::list_documents_paginated`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DocumentListFilter {
    pub workspace_id: Option<String>,
    pub status: Option<String>,
    pub tag: Option<String>,
    pub source_type: Option<String>,
    pub query: Option<String>,
    pub limit: usize,
    pub offset: usize,
}

/// Paginated document listing returned by [`KnowledgeStore::list_documents_paginated`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentListPage {
    pub items: Vec<DocumentRecord>,
    pub total: usize,
}

/// Input payload for creating a manual knowledge entry (note, Markdown, or Q&A).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManualKnowledgeInput {
    pub workspace_id: String,
    pub title: String,
    pub content: String,
    pub tag: String,
    /// Normalized to `"manual_note"`, `"markdown"`, or `"qa"`.
    pub source_kind: String,
}

/// Consistency and inventory report for `eaa_knowledge.db`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KbHealthReport {
    pub total_workspaces: usize,
    pub total_documents: usize,
    pub indexed_documents: usize,
    pub failed_documents: usize,
    pub pending_cli_documents: usize,
    pub total_chunks: usize,
    pub total_vec_rows: usize,
    pub total_fts_rows: usize,
    pub orphan_vec_rows: usize,
    pub embedder_id: String,
    pub embedder_dim: usize,
    pub healthy: bool,
}

/// Summary of actions performed by [`KnowledgeStore::repair_kb_index`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KbRepairReport {
    pub orphan_vecs_removed: usize,
    #[serde(default)]
    pub missing_vecs_rebuilt: usize,
    pub fts_rebuilt: bool,
    pub doc_counts_reconciled: usize,
}

#[cfg(feature = "onnx-fastembed")]
fn try_embed_onnx_sync(texts: &[String], dim: usize) -> Option<Vec<Vec<f32>>> {
    if dim != 384 || texts.is_empty() {
        return None;
    }
    static ONNX_MODEL: OnceLock<Option<Mutex<fastembed::TextEmbedding>>> = OnceLock::new();
    let model_opt = ONNX_MODEL.get_or_init(|| {
        let opts = fastembed::InitOptions::new(fastembed::EmbeddingModel::MultilingualE5Small)
            .with_show_download_progress(false);
        match fastembed::TextEmbedding::try_new(opts) {
            Ok(model) => {
                tracing::info!("initialized shared onnx-fastembed MultilingualE5Small (384d)");
                Some(Mutex::new(model))
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "onnx-fastembed initialization failed in CRUD embedder; falling back to local embedder"
                );
                None
            }
        }
    });
    let model_mutex = model_opt.as_ref()?;
    let guard = model_mutex.lock().ok()?;
    let e5_inputs: Vec<String> = texts.iter().map(|t| format!("passage: {t}")).collect();
    match guard.embed(e5_inputs, None) {
        Ok(vecs) if vecs.len() == texts.len() => Some(vecs),
        Ok(_) => None,
        Err(err) => {
            tracing::warn!(error = %err, "onnx-fastembed CRUD embed failed; falling back to local embedder");
            None
        }
    }
}

/// Embeds `texts` using the active embedder configured in `kb_meta` (`embedder_id`, `dim`).
///
/// - When `embedder_id` targets `onnx-fastembed*`, routes through `fastembed::TextEmbedding`
///   (`MultilingualE5Small`, `"passage: "` prefix) if compiled with `--features onnx-fastembed`
///   and weights are available; otherwise applies the `"passage: "` E5 prefix via
///   [`LocalFallbackEmbedder`] so its vector space remains distinct from `local-hash-*`.
/// - Otherwise uses [`LocalFallbackEmbedder`] matching `dim`.
pub(crate) fn embed_texts_for_kb_meta(
    embedder_id: &str,
    dim: usize,
    texts: &[String],
) -> Result<Vec<Vec<u8>>> {
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    let target_dim = dim.max(1);
    let is_onnx = embedder_id
        .trim()
        .to_ascii_lowercase()
        .starts_with("onnx-fastembed");

    #[cfg(feature = "onnx-fastembed")]
    if is_onnx && let Some(vecs) = try_embed_onnx_sync(texts, target_dim) {
        return Ok(vecs
            .into_iter()
            .map(|mut v| {
                normalize_vec_nonzero(&mut v, target_dim);
                encode_vec_slice(&v)
            })
            .collect());
    }

    let local = LocalFallbackEmbedder::with_dim(target_dim);
    let blobs = texts
        .iter()
        .map(|text| {
            let mut vec = if is_onnx {
                local.embed_one(&format!("passage: {text}"))
            } else {
                local.embed_one(text)
            };
            normalize_vec_nonzero(&mut vec, target_dim);
            encode_vec_slice(&vec)
        })
        .collect();
    Ok(blobs)
}

/// Embeds `texts` asynchronously via an active [`EmbeddingService`] and returns L2-normalized
/// little-endian `f32` vector blobs matching `dim`.
pub(crate) async fn embed_texts_with_service(
    embedder: &EmbeddingService,
    dim: usize,
    texts: &[String],
) -> Result<Vec<Vec<u8>>> {
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    let target_dim = dim.max(1);
    let resp = embedder
        .embed_batch(EmbeddingRequest {
            model: embedder.default_model().to_string(),
            inputs: texts.to_vec(),
            dimensions: Some(target_dim),
        })
        .await
        .map_err(|e| KnowledgeError::Embedding(e.to_string()))?;
    if resp.embeddings.len() != texts.len() {
        return Err(KnowledgeError::Embedding(format!(
            "embedding batch count mismatch: expected {}, got {}",
            texts.len(),
            resp.embeddings.len()
        )));
    }
    let blobs = resp
        .embeddings
        .into_iter()
        .map(|mut vec| {
            normalize_vec_nonzero(&mut vec, target_dim);
            encode_vec_slice(&vec)
        })
        .collect();
    Ok(blobs)
}

fn normalize_filter_opt(raw: Option<&str>, ignore_all: bool) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty() && !(ignore_all && s.eq_ignore_ascii_case("ALL")))
        .map(ToOwned::to_owned)
}

fn normalize_manual_source_kind(raw: &str) -> (&'static str, &'static str, &'static str) {
    match raw.trim().to_ascii_lowercase().as_str() {
        "markdown" | "md" => ("markdown", "md", "manual_markdown"),
        "qa" | "qna" | "q&a" => ("qa", "qa", "manual_qa"),
        _ => ("manual_note", "txt", "manual_note"),
    }
}

fn escape_sql_like(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        match c {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(c);
            }
            other => out.push(other),
        }
    }
    out
}

fn chunk_manual_text(title: &str, content: &str, source_kind: &str) -> Vec<StructuredChunk> {
    let trimmed = content.trim();
    if source_kind == "qa" {
        let meta = serde_json::json!({ "source": "qa" }).to_string();
        return vec![StructuredChunk::new(0, title, title, trimmed, Some(meta))];
    }

    let mut chunks = chunk_markdown(trimmed, &ChunkerConfig::default());
    if chunks.is_empty() {
        let meta = serde_json::json!({ "source": source_kind }).to_string();
        return vec![StructuredChunk::new(0, title, title, trimmed, Some(meta))];
    }

    for (idx, chunk) in chunks.iter_mut().enumerate() {
        chunk.chunk_index = idx;
        if chunk.structural_path == "Overview" || chunk.structural_path.trim().is_empty() {
            chunk.structural_path = title.to_string();
            if chunk.heading == "Overview" || chunk.heading.trim().is_empty() {
                chunk.heading = title.to_string();
            } else if let Some(rest) = chunk.heading.strip_prefix("Overview ") {
                chunk.heading = format!("{title} {rest}");
            }
            chunk.content_hash =
                compute_chunk_content_hash(&chunk.structural_path, &chunk.heading, &chunk.content);
        }
    }
    chunks
}

fn map_chunk_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ChunkRecord> {
    Ok(ChunkRecord {
        id: r.get(0)?,
        chunk_uid: r.get(1)?,
        doc_id: r.get(2)?,
        workspace_id: r.get(3)?,
        chunk_index: r.get(4)?,
        structural_path: r.get(5)?,
        heading: r.get(6)?,
        content: r.get(7)?,
        token_estimate: r.get(8)?,
        char_count: r.get(9)?,
        metadata_json: r.get(10)?,
        created_at: r.get(11)?,
    })
}

fn read_document_by_id(conn: &rusqlite::Connection, doc_id: &str) -> Result<Option<DocumentRecord>> {
    let rec = conn
        .query_row(
            r#"
            SELECT id, workspace_id, file_path, file_name, ext, app_source, blake3_hash,
                   size_bytes, mtime_secs, tag, index_status, required_app, chunk_count, indexed_at,
                   source_type, source_url, domain, fetched_at, expires_at
            FROM documents
            WHERE id = ?1
            "#,
            params![doc_id],
            map_doc_row,
        )
        .optional()?;
    Ok(rec)
}

fn read_chunk_by_id(conn: &rusqlite::Connection, chunk_id: i64) -> Result<Option<ChunkRecord>> {
    let rec = conn
        .query_row(
            r#"
            SELECT id, chunk_uid, doc_id, workspace_id, chunk_index, structural_path,
                   heading, content, token_estimate, char_count, metadata_json, created_at
            FROM document_chunks
            WHERE id = ?1
            "#,
            params![chunk_id],
            map_chunk_row,
        )
        .optional()?;
    Ok(rec)
}

impl KnowledgeStore {
    /// Lists documents with optional workspace/status/tag/source_type/query filtering and pagination.
    pub fn list_documents_paginated(&self, filter: &DocumentListFilter) -> Result<DocumentListPage> {
        let mut clauses: Vec<String> = Vec::new();
        let mut bind_values: Vec<SqlValue> = Vec::new();

        if let Some(ws) = normalize_filter_opt(filter.workspace_id.as_deref(), false) {
            bind_values.push(SqlValue::Text(ws));
            clauses.push(format!("workspace_id = ?{}", bind_values.len()));
        }
        if let Some(status) = normalize_filter_opt(filter.status.as_deref(), true) {
            bind_values.push(SqlValue::Text(status));
            clauses.push(format!("index_status = ?{}", bind_values.len()));
        }
        if let Some(tag) = normalize_filter_opt(filter.tag.as_deref(), true) {
            bind_values.push(SqlValue::Text(tag));
            clauses.push(format!("tag = ?{}", bind_values.len()));
        }
        if let Some(source_type) = normalize_filter_opt(filter.source_type.as_deref(), true) {
            bind_values.push(SqlValue::Text(source_type));
            clauses.push(format!("source_type = ?{}", bind_values.len()));
        }
        if let Some(query) = normalize_filter_opt(filter.query.as_deref(), false) {
            let pattern = format!("%{}%", escape_sql_like(&query.to_lowercase()));
            bind_values.push(SqlValue::Text(pattern));
            let idx = bind_values.len();
            clauses.push(format!(
                "(LOWER(file_name) LIKE ?{idx} ESCAPE '\\' OR LOWER(file_path) LIKE ?{idx} ESCAPE '\\' OR LOWER(tag) LIKE ?{idx} ESCAPE '\\')"
            ));
        }

        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };

        let limit = if filter.limit == 0 {
            DEFAULT_PAGE_LIMIT
        } else {
            filter.limit.min(MAX_PAGE_LIMIT)
        };
        let offset = filter.offset;

        let conn = self.lock_conn()?;
        let count_sql = format!("SELECT COUNT(*) FROM documents {where_sql}");
        let total: i64 = conn.query_row(
            &count_sql,
            rusqlite::params_from_iter(bind_values.iter()),
            |r| r.get(0),
        )?;

        let mut page_values = bind_values;
        page_values.push(SqlValue::Integer(limit as i64));
        let limit_idx = page_values.len();
        page_values.push(SqlValue::Integer(offset as i64));
        let offset_idx = page_values.len();

        let items_sql = format!(
            r#"
            SELECT id, workspace_id, file_path, file_name, ext, app_source, blake3_hash,
                   size_bytes, mtime_secs, tag, index_status, required_app, chunk_count, indexed_at,
                   source_type, source_url, domain, fetched_at, expires_at
            FROM documents
            {where_sql}
            ORDER BY updated_at DESC, file_name ASC, id ASC
            LIMIT ?{limit_idx} OFFSET ?{offset_idx}
            "#
        );
        let mut stmt = conn.prepare(&items_sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(page_values.iter()), map_doc_row)?;
        let mut items = Vec::new();
        for row in rows {
            items.push(row?);
        }

        Ok(DocumentListPage {
            items,
            total: usize::try_from(total.max(0)).unwrap_or(0),
        })
    }

    /// Retrieves a single document record by its `doc_id`.
    pub fn get_document(&self, doc_id: &str) -> Result<Option<DocumentRecord>> {
        let trimmed = doc_id.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let conn = self.lock_conn()?;
        read_document_by_id(&conn, trimmed)
    }

    /// Lists all chunks belonging to `doc_id` ordered by `chunk_index ASC`.
    pub fn list_document_chunks(&self, doc_id: &str) -> Result<Vec<ChunkRecord>> {
        let trimmed = doc_id.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            r#"
            SELECT id, chunk_uid, doc_id, workspace_id, chunk_index, structural_path,
                   heading, content, token_estimate, char_count, metadata_json, created_at
            FROM document_chunks
            WHERE doc_id = ?1
            ORDER BY chunk_index ASC, id ASC
            "#,
        )?;
        let rows = stmt.query_map(params![trimmed], map_chunk_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Renames a workspace and optionally updates its description.
    pub fn rename_workspace(
        &self,
        workspace_id: &str,
        name: &str,
        description: Option<&str>,
    ) -> Result<bool> {
        let ws_id = workspace_id.trim();
        let trimmed_name = name.trim();
        if ws_id.is_empty() {
            return Ok(false);
        }
        if trimmed_name.is_empty() {
            return Err(KnowledgeError::InvalidBundle(
                "workspace name must not be empty".to_string(),
            ));
        }
        let now = Utc::now().to_rfc3339();
        let updated = {
            let conn = self.lock_conn()?;
            match description {
                Some(desc) => conn.execute(
                    "UPDATE workspaces SET name = ?2, description = ?3, updated_at = ?4 WHERE id = ?1",
                    params![ws_id, trimmed_name, desc.trim(), &now],
                )?,
                None => conn.execute(
                    "UPDATE workspaces SET name = ?2, updated_at = ?3 WHERE id = ?1",
                    params![ws_id, trimmed_name, &now],
                )?,
            }
        };
        if updated > 0 {
            self.bump_mutation_epoch();
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Reads `(embedder_id, embedder_dim)` from `kb_meta`.
    pub fn embedder_meta(&self) -> Result<(String, usize)> {
        let conn = self.lock_conn()?;
        read_kb_meta(&conn)
    }

    /// Adds a manual knowledge entry (note, Markdown, or atomic Q&A), chunking, embedding with
    /// the active embedder configured in `kb_meta`, and inserting into `documents`,
    /// `document_chunks` (`chunks_fts` via triggers), and `chunks_vec` atomically.
    pub fn add_manual_knowledge(&self, input: &ManualKnowledgeInput) -> Result<DocumentRecord> {
        let prepared = self.prepare_manual_knowledge(input)?;
        let (embedder_id, _) = self.embedder_meta()?;
        let encoded_blobs =
            embed_texts_for_kb_meta(&embedder_id, self.embedder_dim, &prepared.embed_texts)?;
        self.commit_manual_knowledge(prepared, encoded_blobs)
    }

    /// Async variant of [`KnowledgeStore::add_manual_knowledge`] routing chunk embeddings through
    /// an active [`EmbeddingService`].
    pub async fn add_manual_knowledge_with_embedder(
        &self,
        input: &ManualKnowledgeInput,
        embedder: &EmbeddingService,
    ) -> Result<DocumentRecord> {
        let prepared = self.prepare_manual_knowledge(input)?;
        let encoded_blobs =
            embed_texts_with_service(embedder, self.embedder_dim, &prepared.embed_texts).await?;
        self.commit_manual_knowledge(prepared, encoded_blobs)
    }

    pub(crate) fn prepare_manual_knowledge(
        &self,
        input: &ManualKnowledgeInput,
    ) -> Result<PreparedManualKnowledge> {
        let title = input.title.trim();
        let content = input.content.trim();
        if title.is_empty() {
            return Err(KnowledgeError::InvalidBundle(
                "manual knowledge title must not be empty".to_string(),
            ));
        }
        if content.is_empty() {
            return Err(KnowledgeError::InvalidBundle(
                "manual knowledge content must not be empty".to_string(),
            ));
        }

        let workspace_id = {
            let ws = input.workspace_id.trim();
            if ws.is_empty() {
                DEFAULT_WORKSPACE_ID.to_string()
            } else {
                ws.to_string()
            }
        };
        let tag = {
            let t = input.tag.trim();
            if t.is_empty() {
                "SOP".to_string()
            } else {
                t.to_string()
            }
        };
        let (source_type, ext, app_source) = normalize_manual_source_kind(&input.source_kind);

        let chunks = chunk_manual_text(title, content, source_type);
        let embed_texts: Vec<String> = chunks
            .iter()
            .map(|c| format!("{}\n{}", c.structural_path, c.content))
            .collect();

        Ok(PreparedManualKnowledge {
            workspace_id,
            title: title.to_string(),
            content: content.to_string(),
            tag,
            source_type,
            ext,
            app_source,
            chunks,
            embed_texts,
        })
    }

    pub(crate) fn commit_manual_knowledge(
        &self,
        prepared: PreparedManualKnowledge,
        encoded_blobs: Vec<Vec<u8>>,
    ) -> Result<DocumentRecord> {
        if encoded_blobs.len() != prepared.chunks.len() {
            return Err(KnowledgeError::Embedding(format!(
                "manual knowledge embedding count mismatch: expected {}, got {}",
                prepared.chunks.len(),
                encoded_blobs.len()
            )));
        }

        let doc_id = Uuid::new_v4().to_string();
        let file_path = format!("manual://{doc_id}");
        let blake3_hash = blake3::hash(prepared.content.as_bytes())
            .to_hex()
            .to_string();
        let size_bytes = i64::try_from(prepared.content.len()).unwrap_or(i64::MAX);
        let now = Utc::now().to_rfc3339();
        let mtime_secs = Utc::now().timestamp();

        let record = {
            let mut conn = self.lock_conn()?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                r#"
                INSERT OR IGNORE INTO workspaces (id, name, root_path, description, tags_json, created_at, updated_at)
                VALUES (?1, ?2, NULL, '', '[]', ?3, ?3)
                "#,
                params![&prepared.workspace_id, &prepared.workspace_id, &now],
            )?;

            tx.execute(
                r#"
                INSERT INTO documents (
                    id, workspace_id, file_path, rel_path, file_name, ext, app_source,
                    blake3_hash, size_bytes, mtime_secs, tag, index_status, required_app,
                    error_message, chunk_count, indexed_at, created_at, updated_at,
                    source_type, source_url, domain, fetched_at, expires_at
                ) VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'indexed', NULL, NULL, ?11, ?12, ?12, ?12, ?13, NULL, NULL, NULL, NULL)
                "#,
                params![
                    &doc_id,
                    &prepared.workspace_id,
                    &file_path,
                    &prepared.title,
                    prepared.ext,
                    prepared.app_source,
                    &blake3_hash,
                    size_bytes,
                    mtime_secs,
                    &prepared.tag,
                    prepared.chunks.len() as i64,
                    &now,
                    prepared.source_type,
                ],
            )?;

            for (idx, chunk) in prepared.chunks.iter().enumerate() {
                let chunk_uid = Uuid::new_v4().to_string();
                let fh = fold_vi_ascii(&chunk.heading);
                let fc = fold_vi_ascii(&chunk.content);
                let char_count = chunk.content.chars().count() as i64;
                let token_estimate = crate::chunker::estimate_tokens(&chunk.content) as i64;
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
                        &doc_id,
                        &prepared.workspace_id,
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
                tx.execute(
                    "INSERT INTO chunks_vec (chunk_id, workspace_id, embedding) VALUES (?1, ?2, ?3)",
                    params![chunk_rowid, &prepared.workspace_id, &encoded_blobs[idx]],
                )?;
            }

            let rec = read_document_by_id(&tx, &doc_id)?.ok_or_else(|| {
                KnowledgeError::InvalidBundle("failed to read inserted manual document".to_string())
            })?;
            tx.commit()?;
            rec
        };

        self.bump_mutation_epoch();
        Ok(record)
    }

    /// Updates a document's title, tag, and/or workspace. When `workspace_id` changes, ensures the
    /// target workspace exists and atomically moves `documents`, `document_chunks`, and
    /// `chunks_vec` partition keys.
    pub fn update_document_metadata(
        &self,
        doc_id: &str,
        title: Option<&str>,
        tag: Option<&str>,
        workspace_id: Option<&str>,
    ) -> Result<Option<DocumentRecord>> {
        let trimmed_id = doc_id.trim();
        if trimmed_id.is_empty() {
            return Ok(None);
        }
        let now = Utc::now().to_rfc3339();

        let updated = {
            let mut conn = self.lock_conn()?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let existing: Option<(String, String, String, String)> = tx
                .query_row(
                    "SELECT workspace_id, file_path, file_name, tag FROM documents WHERE id = ?1",
                    params![trimmed_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let Some((old_ws, file_path, old_title, old_tag)) = existing else {
                return Ok(None);
            };

            let new_title = title
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&old_title)
                .to_string();
            let new_tag = tag
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&old_tag)
                .to_string();
            let new_ws = workspace_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&old_ws)
                .to_string();

            if new_ws != old_ws {
                tx.execute(
                    r#"
                    INSERT OR IGNORE INTO workspaces (id, name, root_path, description, tags_json, created_at, updated_at)
                    VALUES (?1, ?2, NULL, '', '[]', ?3, ?3)
                    "#,
                    params![&new_ws, &new_ws, &now],
                )?;

                let conflict: Option<String> = tx
                    .query_row(
                        "SELECT id FROM documents WHERE workspace_id = ?1 AND file_path = ?2 AND id != ?3",
                        params![&new_ws, &file_path, trimmed_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if conflict.is_some() {
                    return Err(KnowledgeError::InvalidBundle(format!(
                        "a document with path `{file_path}` already exists in workspace `{new_ws}`"
                    )));
                }
            }

            tx.execute(
                "UPDATE documents SET file_name = ?2, tag = ?3, workspace_id = ?4, updated_at = ?5 WHERE id = ?1",
                params![trimmed_id, &new_title, &new_tag, &new_ws, &now],
            )?;

            if new_ws != old_ws {
                let vec_rows: Vec<(i64, Vec<u8>)> = {
                    let mut stmt = tx.prepare(
                        r#"
                        SELECT v.chunk_id, v.embedding
                        FROM chunks_vec v
                        JOIN document_chunks c ON c.id = v.chunk_id
                        WHERE c.doc_id = ?1
                        "#,
                    )?;
                    let mut rows = stmt.query(params![trimmed_id])?;
                    let mut out = Vec::new();
                    while let Some(r) = rows.next()? {
                        out.push((r.get(0)?, r.get(1)?));
                    }
                    out
                };

                tx.execute(
                    "UPDATE document_chunks SET workspace_id = ?2 WHERE doc_id = ?1",
                    params![trimmed_id, &new_ws],
                )?;
                tx.execute(
                    "DELETE FROM chunks_vec WHERE chunk_id IN (SELECT id FROM document_chunks WHERE doc_id = ?1)",
                    params![trimmed_id],
                )?;
                let mut ins_vec = tx.prepare(
                    "INSERT INTO chunks_vec (chunk_id, workspace_id, embedding) VALUES (?1, ?2, ?3)",
                )?;
                for (chunk_id, blob) in vec_rows {
                    ins_vec.execute(params![chunk_id, &new_ws, blob])?;
                }
            }

            let rec = read_document_by_id(&tx, trimmed_id)?;
            tx.commit()?;
            rec
        };

        if updated.is_some() {
            self.bump_mutation_epoch();
        }
        Ok(updated)
    }

    /// Replaces a document's full text content, re-chunking and reusing existing embeddings for
    /// unchanged chunks (matched by `content_hash`). Changed chunks are embedded using the active
    /// embedder configured in `kb_meta`. Atomically removes old `chunks_vec` rows before replacing
    /// `document_chunks` and inserting new vectors.
    pub fn update_document_content(
        &self,
        doc_id: &str,
        content: &str,
        title: Option<&str>,
        tag: Option<&str>,
    ) -> Result<Option<DocumentRecord>> {
        let Some(prepared) = self.prepare_update_document_content(doc_id, content, title, tag)?
        else {
            return Ok(None);
        };
        let (embedder_id, _) = self.embedder_meta()?;
        let new_blobs =
            embed_texts_for_kb_meta(&embedder_id, self.embedder_dim, &prepared.to_embed_texts)?;
        self.commit_update_document_content(prepared, new_blobs)
    }

    /// Async variant of [`KnowledgeStore::update_document_content`] routing embeddings for changed
    /// chunks through an active [`EmbeddingService`].
    pub async fn update_document_content_with_embedder(
        &self,
        doc_id: &str,
        content: &str,
        title: Option<&str>,
        tag: Option<&str>,
        embedder: &EmbeddingService,
    ) -> Result<Option<DocumentRecord>> {
        let Some(prepared) = self.prepare_update_document_content(doc_id, content, title, tag)?
        else {
            return Ok(None);
        };
        let new_blobs =
            embed_texts_with_service(embedder, self.embedder_dim, &prepared.to_embed_texts).await?;
        self.commit_update_document_content(prepared, new_blobs)
    }

    pub(crate) fn prepare_update_document_content(
        &self,
        doc_id: &str,
        content: &str,
        title: Option<&str>,
        tag: Option<&str>,
    ) -> Result<Option<PreparedDocumentUpdate>> {
        let trimmed_id = doc_id.trim();
        if trimmed_id.is_empty() {
            return Ok(None);
        }
        let trimmed_content = content.trim();
        if trimmed_content.is_empty() {
            return Err(KnowledgeError::InvalidBundle(
                "document content must not be empty".to_string(),
            ));
        }

        let dim = self.embedder_dim;
        let expected_bytes = dim * 4;

        // Short read lock: load existing doc metadata & cached embeddings by content_hash.
        let (workspace_id, old_title, old_tag, source_type, cached_vecs) = {
            let conn = self.lock_conn()?;
            let existing: Option<(String, String, String, String)> = conn
                .query_row(
                    "SELECT workspace_id, file_name, tag, source_type FROM documents WHERE id = ?1",
                    params![trimmed_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let Some((ws, fname, t, st)) = existing else {
                return Ok(None);
            };
            let mut stmt = conn.prepare(
                r#"
                SELECT c.content_hash, v.embedding
                FROM document_chunks c
                JOIN chunks_vec v ON v.chunk_id = c.id
                WHERE c.doc_id = ?1
                "#,
            )?;
            let mut map: HashMap<String, Vec<u8>> = HashMap::new();
            let mut rows = stmt.query(params![trimmed_id])?;
            while let Some(r) = rows.next()? {
                let hash: String = r.get(0)?;
                let blob: Vec<u8> = r.get(1)?;
                if !hash.is_empty() && blob.len() == expected_bytes {
                    map.entry(hash).or_insert(blob);
                }
            }
            (ws, fname, t, st, map)
        };

        let new_title = title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&old_title)
            .to_string();
        let new_tag = tag
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&old_tag)
            .to_string();

        // Re-chunk and partition into cached vs chunks requiring fresh embedding outside DB lock.
        let chunks = chunk_manual_text(&new_title, trimmed_content, &source_type);
        let mut resolved_blobs: Vec<Option<Vec<u8>>> = vec![None; chunks.len()];
        let mut to_embed_indices: Vec<usize> = Vec::new();
        let mut to_embed_texts: Vec<String> = Vec::new();
        for (idx, c) in chunks.iter().enumerate() {
            if let Some(reused) = cached_vecs.get(&c.content_hash) {
                resolved_blobs[idx] = Some(reused.clone());
            } else {
                to_embed_indices.push(idx);
                to_embed_texts.push(format!("{}\n{}", c.structural_path, c.content));
            }
        }

        Ok(Some(PreparedDocumentUpdate {
            doc_id: trimmed_id.to_string(),
            workspace_id,
            new_title,
            new_tag,
            trimmed_content: trimmed_content.to_string(),
            chunks,
            resolved_blobs,
            to_embed_indices,
            to_embed_texts,
        }))
    }

    pub(crate) fn commit_update_document_content(
        &self,
        mut prepared: PreparedDocumentUpdate,
        new_blobs: Vec<Vec<u8>>,
    ) -> Result<Option<DocumentRecord>> {
        if new_blobs.len() != prepared.to_embed_indices.len() {
            return Err(KnowledgeError::Embedding(format!(
                "document update embedding count mismatch: expected {}, got {}",
                prepared.to_embed_indices.len(),
                new_blobs.len()
            )));
        }
        for (slot_idx, blob) in prepared.to_embed_indices.iter().zip(new_blobs) {
            prepared.resolved_blobs[*slot_idx] = Some(blob);
        }
        let blobs: Vec<Vec<u8>> = prepared
            .resolved_blobs
            .into_iter()
            .enumerate()
            .map(|(idx, opt)| {
                opt.ok_or_else(|| {
                    KnowledgeError::Embedding(format!(
                        "missing resolved embedding blob for chunk index {idx}"
                    ))
                })
            })
            .collect::<Result<Vec<_>>>()?;

        let blake3_hash = blake3::hash(prepared.trimmed_content.as_bytes())
            .to_hex()
            .to_string();
        let size_bytes = i64::try_from(prepared.trimmed_content.len()).unwrap_or(i64::MAX);
        let mtime_secs = Utc::now().timestamp();
        let now = Utc::now().to_rfc3339();

        let updated = {
            let mut conn = self.lock_conn()?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let still_exists: Option<String> = tx
                .query_row(
                    "SELECT workspace_id FROM documents WHERE id = ?1",
                    params![&prepared.doc_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(active_ws) = still_exists else {
                return Ok(None);
            };
            let ws_to_use = if active_ws.is_empty() {
                prepared.workspace_id
            } else {
                active_ws
            };

            // Critical: delete from chunks_vec BEFORE deleting document_chunks.
            tx.execute(
                "DELETE FROM chunks_vec WHERE chunk_id IN (SELECT id FROM document_chunks WHERE doc_id = ?1)",
                params![&prepared.doc_id],
            )?;
            tx.execute(
                "DELETE FROM document_chunks WHERE doc_id = ?1",
                params![&prepared.doc_id],
            )?;

            for (idx, chunk) in prepared.chunks.iter().enumerate() {
                let chunk_uid = Uuid::new_v4().to_string();
                let fh = fold_vi_ascii(&chunk.heading);
                let fc = fold_vi_ascii(&chunk.content);
                let char_count = chunk.content.chars().count() as i64;
                let token_estimate = crate::chunker::estimate_tokens(&chunk.content) as i64;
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
                        &prepared.doc_id,
                        &ws_to_use,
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
                tx.execute(
                    "INSERT INTO chunks_vec (chunk_id, workspace_id, embedding) VALUES (?1, ?2, ?3)",
                    params![chunk_rowid, &ws_to_use, &blobs[idx]],
                )?;
            }

            tx.execute(
                r#"
                UPDATE documents
                SET file_name = ?2,
                    tag = ?3,
                    blake3_hash = ?4,
                    size_bytes = ?5,
                    mtime_secs = ?6,
                    chunk_count = ?7,
                    index_status = 'indexed',
                    error_message = NULL,
                    indexed_at = ?8,
                    updated_at = ?8
                WHERE id = ?1
                "#,
                params![
                    &prepared.doc_id,
                    &prepared.new_title,
                    &prepared.new_tag,
                    &blake3_hash,
                    size_bytes,
                    mtime_secs,
                    prepared.chunks.len() as i64,
                    &now,
                ],
            )?;

            let rec = read_document_by_id(&tx, &prepared.doc_id)?;
            tx.commit()?;
            rec
        };

        if updated.is_some() {
            self.bump_mutation_epoch();
        }
        Ok(updated)
    }

    /// Updates a single chunk's heading and content, recomputing folded FTS fields, content hash,
    /// and vector embedding (via the active embedder configured in `kb_meta`) atomically
    /// (triggers keep `chunks_fts` in sync).
    pub fn update_chunk_content(
        &self,
        chunk_id: i64,
        heading: Option<&str>,
        content: &str,
    ) -> Result<Option<ChunkRecord>> {
        let Some(prepared) = self.prepare_update_chunk_content(chunk_id, heading, content)? else {
            return Ok(None);
        };
        let (embedder_id, _) = self.embedder_meta()?;
        let blobs = embed_texts_for_kb_meta(
            &embedder_id,
            self.embedder_dim,
            std::slice::from_ref(&prepared.embed_text),
        )?;
        let blob = blobs
            .into_iter()
            .next()
            .ok_or_else(|| KnowledgeError::Embedding("empty chunk embedding result".to_string()))?;
        self.commit_update_chunk_content(prepared, blob)
    }

    /// Async variant of [`KnowledgeStore::update_chunk_content`] routing the updated chunk's
    /// embedding through an active [`EmbeddingService`].
    pub async fn update_chunk_content_with_embedder(
        &self,
        chunk_id: i64,
        heading: Option<&str>,
        content: &str,
        embedder: &EmbeddingService,
    ) -> Result<Option<ChunkRecord>> {
        let Some(prepared) = self.prepare_update_chunk_content(chunk_id, heading, content)? else {
            return Ok(None);
        };
        let blobs = embed_texts_with_service(
            embedder,
            self.embedder_dim,
            std::slice::from_ref(&prepared.embed_text),
        )
        .await?;
        let blob = blobs
            .into_iter()
            .next()
            .ok_or_else(|| KnowledgeError::Embedding("empty chunk embedding result".to_string()))?;
        self.commit_update_chunk_content(prepared, blob)
    }

    pub(crate) fn prepare_update_chunk_content(
        &self,
        chunk_id: i64,
        heading: Option<&str>,
        content: &str,
    ) -> Result<Option<PreparedChunkUpdate>> {
        let trimmed_content = content.trim();
        if trimmed_content.is_empty() {
            return Err(KnowledgeError::InvalidBundle(
                "chunk content must not be empty".to_string(),
            ));
        }

        let existing = {
            let conn = self.lock_conn()?;
            conn.query_row(
                "SELECT doc_id, workspace_id, structural_path, heading FROM document_chunks WHERE id = ?1",
                params![chunk_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?
        };
        let Some((doc_id, workspace_id, old_path, old_heading)) = existing else {
            return Ok(None);
        };

        let new_heading = heading
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&old_heading)
            .to_string();
        let new_path = if old_path.trim().is_empty() || old_path == old_heading {
            new_heading.clone()
        } else if let Some(prefix) = old_path.strip_suffix(&format!(" > {old_heading}")) {
            format!("{prefix} > {new_heading}")
        } else {
            old_path
        };

        let embed_text = format!("{new_path}\n{trimmed_content}");
        Ok(Some(PreparedChunkUpdate {
            chunk_id,
            doc_id,
            workspace_id,
            new_path,
            new_heading,
            trimmed_content: trimmed_content.to_string(),
            embed_text,
        }))
    }

    pub(crate) fn commit_update_chunk_content(
        &self,
        prepared: PreparedChunkUpdate,
        blob: Vec<u8>,
    ) -> Result<Option<ChunkRecord>> {
        let fh = fold_vi_ascii(&prepared.new_heading);
        let fc = fold_vi_ascii(&prepared.trimmed_content);
        let content_hash = compute_chunk_content_hash(
            &prepared.new_path,
            &prepared.new_heading,
            &prepared.trimmed_content,
        );
        let char_count = prepared.trimmed_content.chars().count() as i64;
        let token_estimate = crate::chunker::estimate_tokens(&prepared.trimmed_content) as i64;
        let now = Utc::now().to_rfc3339();

        let updated = {
            let mut conn = self.lock_conn()?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let changed = tx.execute(
                r#"
                UPDATE document_chunks
                SET structural_path = ?2,
                    heading = ?3,
                    content = ?4,
                    content_hash = ?5,
                    folded_heading = ?6,
                    folded_content = ?7,
                    token_estimate = ?8,
                    char_count = ?9
                WHERE id = ?1
                "#,
                params![
                    prepared.chunk_id,
                    &prepared.new_path,
                    &prepared.new_heading,
                    &prepared.trimmed_content,
                    &content_hash,
                    &fh,
                    &fc,
                    token_estimate,
                    char_count,
                ],
            )?;
            if changed == 0 {
                return Ok(None);
            }

            tx.execute(
                "DELETE FROM chunks_vec WHERE chunk_id = ?1",
                params![prepared.chunk_id],
            )?;
            tx.execute(
                "INSERT INTO chunks_vec (chunk_id, workspace_id, embedding) VALUES (?1, ?2, ?3)",
                params![prepared.chunk_id, &prepared.workspace_id, &blob],
            )?;
            tx.execute(
                "UPDATE documents SET updated_at = ?2 WHERE id = ?1",
                params![&prepared.doc_id, &now],
            )?;

            let rec = read_chunk_by_id(&tx, prepared.chunk_id)?;
            tx.commit()?;
            rec
        };

        if updated.is_some() {
            self.bump_mutation_epoch();
        }
        Ok(updated)
    }

    /// Deletes a document and cascades cleanly across `chunks_vec`, `document_chunks`,
    /// `chunks_fts` (via delete triggers), and `indexing_queue`.
    pub fn delete_document(&self, doc_id: &str) -> Result<bool> {
        let trimmed = doc_id.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        let deleted = {
            let mut conn = self.lock_conn()?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // Critical: delete from chunks_vec BEFORE deleting documents (FK cascade wipes document_chunks).
            tx.execute(
                "DELETE FROM chunks_vec WHERE chunk_id IN (SELECT id FROM document_chunks WHERE doc_id = ?1)",
                params![trimmed],
            )?;
            let count = tx.execute("DELETE FROM documents WHERE id = ?1", params![trimmed])?;
            tx.commit()?;
            count > 0
        };
        if deleted {
            self.bump_mutation_epoch();
        }
        Ok(deleted)
    }

    /// Deletes a single chunk, removing its `chunks_vec` row first, then deleting from
    /// `document_chunks` (trigger cleans `chunks_fts`) and updating parent `documents.chunk_count`.
    pub fn delete_chunk(&self, chunk_id: i64) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let deleted = {
            let mut conn = self.lock_conn()?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let doc_id: Option<String> = tx
                .query_row(
                    "SELECT doc_id FROM document_chunks WHERE id = ?1",
                    params![chunk_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(parent_doc_id) = doc_id else {
                return Ok(false);
            };
            // Critical: delete from chunks_vec BEFORE deleting from document_chunks.
            tx.execute(
                "DELETE FROM chunks_vec WHERE chunk_id = ?1",
                params![chunk_id],
            )?;
            tx.execute(
                "DELETE FROM document_chunks WHERE id = ?1",
                params![chunk_id],
            )?;
            tx.execute(
                r#"
                UPDATE documents
                SET chunk_count = (SELECT COUNT(*) FROM document_chunks WHERE doc_id = ?1),
                    updated_at = ?2
                WHERE id = ?1
                "#,
                params![&parent_doc_id, &now],
            )?;
            tx.commit()?;
            true
        };
        if deleted {
            self.bump_mutation_epoch();
        }
        Ok(deleted)
    }

    /// Computes consistency metrics across `workspaces`, `documents`, `document_chunks`,
    /// `chunks_vec`, and `chunks_fts`.
    pub fn get_kb_health(&self) -> Result<KbHealthReport> {
        let conn = self.lock_conn()?;
        let total_workspaces: i64 =
            conn.query_row("SELECT COUNT(*) FROM workspaces", [], |r| r.get(0))?;
        let (total_documents, indexed_documents, failed_documents, pending_cli_documents): (
            i64,
            i64,
            i64,
            i64,
        ) = conn.query_row(
            r#"
            SELECT
                COUNT(*),
                COALESCE(SUM(CASE WHEN index_status = 'indexed' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN index_status = 'failed' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN index_status = 'pending_cli' THEN 1 ELSE 0 END), 0)
            FROM documents
            "#,
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let total_chunks: i64 =
            conn.query_row("SELECT COUNT(*) FROM document_chunks", [], |r| r.get(0))?;
        let total_vec_rows: i64 =
            conn.query_row("SELECT COUNT(*) FROM chunks_vec", [], |r| r.get(0))?;
        let orphan_vec_rows: i64 = conn.query_row(
            "SELECT COUNT(*) FROM chunks_vec WHERE chunk_id NOT IN (SELECT id FROM document_chunks)",
            [],
            |r| r.get(0),
        )?;

        let has_fts_docsize: bool = conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'chunks_fts_docsize'",
                [],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);
        let total_fts_rows: i64 = if has_fts_docsize {
            conn.query_row("SELECT COUNT(*) FROM chunks_fts_docsize", [], |r| r.get(0))?
        } else {
            conn.query_row("SELECT COUNT(*) FROM chunks_fts", [], |r| r.get(0))?
        };

        let doc_count_mismatch: i64 = conn.query_row(
            r#"
            SELECT COUNT(*)
            FROM documents d
            WHERE d.chunk_count != (SELECT COUNT(*) FROM document_chunks c WHERE c.doc_id = d.id)
            "#,
            [],
            |r| r.get(0),
        )?;

        let (embedder_id, embedder_dim) = read_kb_meta(&conn)?;
        let healthy = orphan_vec_rows == 0
            && total_vec_rows == total_chunks
            && total_fts_rows == total_chunks
            && doc_count_mismatch == 0;

        Ok(KbHealthReport {
            total_workspaces: usize::try_from(total_workspaces.max(0)).unwrap_or(0),
            total_documents: usize::try_from(total_documents.max(0)).unwrap_or(0),
            indexed_documents: usize::try_from(indexed_documents.max(0)).unwrap_or(0),
            failed_documents: usize::try_from(failed_documents.max(0)).unwrap_or(0),
            pending_cli_documents: usize::try_from(pending_cli_documents.max(0)).unwrap_or(0),
            total_chunks: usize::try_from(total_chunks.max(0)).unwrap_or(0),
            total_vec_rows: usize::try_from(total_vec_rows.max(0)).unwrap_or(0),
            total_fts_rows: usize::try_from(total_fts_rows.max(0)).unwrap_or(0),
            orphan_vec_rows: usize::try_from(orphan_vec_rows.max(0)).unwrap_or(0),
            embedder_id,
            embedder_dim,
            healthy,
        })
    }

    /// Removes orphan `chunks_vec` rows, rebuilds missing `chunks_vec` rows by re-embedding with
    /// the active embedder configured in `kb_meta`, rebuilds `chunks_fts`, and reconciles
    /// `documents.chunk_count`.
    pub fn repair_kb_index(&self) -> Result<KbRepairReport> {
        let missing = self.load_missing_vec_chunks()?;
        let rebuilt_blobs = if missing.is_empty() {
            Vec::new()
        } else {
            let (embedder_id, _) = self.embedder_meta()?;
            let texts: Vec<String> = missing
                .iter()
                .map(|m| format!("{}\n{}", m.structural_path, m.content))
                .collect();
            embed_texts_for_kb_meta(&embedder_id, self.embedder_dim, &texts)?
        };
        self.commit_repair_kb_index(&missing, &rebuilt_blobs)
    }

    /// Async variant of [`KnowledgeStore::repair_kb_index`] that re-embeds missing `chunks_vec`
    /// rows through an active [`EmbeddingService`].
    pub async fn repair_kb_index_with_embedder(
        &self,
        embedder: &EmbeddingService,
    ) -> Result<KbRepairReport> {
        let missing = self.load_missing_vec_chunks()?;
        let rebuilt_blobs = if missing.is_empty() {
            Vec::new()
        } else {
            let texts: Vec<String> = missing
                .iter()
                .map(|m| format!("{}\n{}", m.structural_path, m.content))
                .collect();
            embed_texts_with_service(embedder, self.embedder_dim, &texts).await?
        };
        self.commit_repair_kb_index(&missing, &rebuilt_blobs)
    }

    pub(crate) fn load_missing_vec_chunks(&self) -> Result<Vec<MissingVecChunk>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            r#"
            SELECT id, workspace_id, structural_path, content
            FROM document_chunks
            WHERE id NOT IN (SELECT chunk_id FROM chunks_vec)
            ORDER BY id ASC
            "#,
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(MissingVecChunk {
                chunk_id: r.get(0)?,
                workspace_id: r.get(1)?,
                structural_path: r.get(2)?,
                content: r.get(3)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub(crate) fn commit_repair_kb_index(
        &self,
        missing: &[MissingVecChunk],
        rebuilt_blobs: &[Vec<u8>],
    ) -> Result<KbRepairReport> {
        if missing.len() != rebuilt_blobs.len() {
            return Err(KnowledgeError::Embedding(format!(
                "repair embedding count mismatch: expected {}, got {}",
                missing.len(),
                rebuilt_blobs.len()
            )));
        }

        let now = Utc::now().to_rfc3339();
        let report = {
            let mut conn = self.lock_conn()?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let orphan_vecs_removed = tx.execute(
                "DELETE FROM chunks_vec WHERE chunk_id NOT IN (SELECT id FROM document_chunks)",
                [],
            )?;

            let mut missing_vecs_rebuilt = 0usize;
            if !missing.is_empty() {
                let mut check_stmt = tx.prepare(
                    r#"
                    SELECT 1
                    FROM document_chunks c
                    WHERE c.id = ?1
                      AND NOT EXISTS (SELECT 1 FROM chunks_vec v WHERE v.chunk_id = c.id)
                    "#,
                )?;
                let mut ins_stmt = tx.prepare(
                    "INSERT INTO chunks_vec (chunk_id, workspace_id, embedding) VALUES (?1, ?2, ?3)",
                )?;
                for (item, blob) in missing.iter().zip(rebuilt_blobs.iter()) {
                    let still_missing: Option<i64> = check_stmt
                        .query_row(params![item.chunk_id], |r| r.get(0))
                        .optional()?;
                    if still_missing.is_some() {
                        ins_stmt.execute(params![item.chunk_id, &item.workspace_id, blob])?;
                        missing_vecs_rebuilt += 1;
                    }
                }
            }

            tx.execute("INSERT INTO chunks_fts(chunks_fts) VALUES('rebuild')", [])?;
            let doc_counts_reconciled = tx.execute(
                r#"
                UPDATE documents
                SET chunk_count = (SELECT COUNT(*) FROM document_chunks c WHERE c.doc_id = documents.id),
                    updated_at = ?1
                WHERE chunk_count != (SELECT COUNT(*) FROM document_chunks c WHERE c.doc_id = documents.id)
                "#,
                params![&now],
            )?;
            tx.commit()?;
            KbRepairReport {
                orphan_vecs_removed,
                missing_vecs_rebuilt,
                fts_rebuilt: true,
                doc_counts_reconciled,
            }
        };
        self.bump_mutation_epoch();
        Ok(report)
    }
}

pub(crate) struct PreparedManualKnowledge {
    pub workspace_id: String,
    pub title: String,
    pub content: String,
    pub tag: String,
    pub source_type: &'static str,
    pub ext: &'static str,
    pub app_source: &'static str,
    pub chunks: Vec<StructuredChunk>,
    pub embed_texts: Vec<String>,
}

pub(crate) struct PreparedDocumentUpdate {
    pub doc_id: String,
    pub workspace_id: String,
    pub new_title: String,
    pub new_tag: String,
    pub trimmed_content: String,
    pub chunks: Vec<StructuredChunk>,
    pub resolved_blobs: Vec<Option<Vec<u8>>>,
    pub to_embed_indices: Vec<usize>,
    pub to_embed_texts: Vec<String>,
}

pub(crate) struct PreparedChunkUpdate {
    pub chunk_id: i64,
    pub doc_id: String,
    pub workspace_id: String,
    pub new_path: String,
    pub new_heading: String,
    pub trimmed_content: String,
    pub embed_text: String,
}

pub(crate) struct MissingVecChunk {
    pub chunk_id: i64,
    pub workspace_id: String,
    pub structural_path: String,
    pub content: String,
}
