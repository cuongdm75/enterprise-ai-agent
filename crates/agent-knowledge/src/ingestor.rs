//! Document Ingestor with pure-Rust fast-path extraction, `pending_cli` graceful queueing,
//! and incremental `blake3` deduplication.
//!
//! Attempts pure-Rust extraction first for `.pdf` (`pdf_fast` via `pdf_oxide`), `.docx` / `.pptx`
//! (`ooxml_fast`), and `.xlsx` (`calamine` with XML fallback). Falls back gracefully to installed
//! Craft CLIs (`pdfcraft-cli`, `wordcraft-cli`, `gridcraft-cli`, `deckcraft-cli`) verified through
//! [`ActiveCliLookup`] for legacy binary formats (`.doc`, `.rtf`, `.odt`, `.deckcraft`), encrypted
//! archives, or scanned PDFs requiring OCR.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::time::Duration;

use agent_storage::{InstalledAppStatus, Storage};
use chrono::Utc;
use llm_gateway::{DEFAULT_EMBEDDING_BATCH_SIZE, EmbeddingRequest, EmbeddingService};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::chunker::{
    ChunkerConfig, StructuredChunk, chunk_deck_slides, chunk_delimited_sheet,
    chunk_grid_sheet_csv, chunk_markdown, chunk_pdf_pages, chunk_word_inspect_json,
    parse_deck_batch_inspect_stdout, parse_deck_info_json, parse_grid_info_json,
    parse_pdf_formfeed_text, parse_pdf_script_report,
};
use crate::{
    ChunkRecord, DocumentRecord, KbRepairReport, KnowledgeError, KnowledgeStore,
    ManualKnowledgeInput, NewIndexingQueueItem, Result, blake3_file_hex, encode_vec_slice,
    file_stamp, fold_vi_ascii, normalize_vec_nonzero, read_knowledge_file_bounded,
};

/// Resolves active Craft CLI binaries (e.g. `"pdf"`, `"word"`, `"grid"`, `"deck"`).
pub trait ActiveCliLookup: Send + Sync {
    /// Returns the CLI executable path if and only if `app_name` is installed and `status == 'active'`.
    fn lookup_active_cli(&self, app_name: &str) -> Result<Option<PathBuf>>;
}

/// [`ActiveCliLookup`] implementation backed by `agent_storage::Storage` reading `installed_apps`
/// where `status = 'active'`.
#[derive(Clone)]
pub struct StorageCliLookup {
    storage: Storage,
}

impl StorageCliLookup {
    pub fn new(storage: Storage) -> Self {
        Self { storage }
    }
}

impl ActiveCliLookup for StorageCliLookup {
    fn lookup_active_cli(&self, app_name: &str) -> Result<Option<PathBuf>> {
        let Some(app) = self.storage.get_installed_app(app_name)? else {
            return Ok(None);
        };
        if app.status != InstalledAppStatus::Active {
            return Ok(None);
        }
        let Some(cli_path) = app.cli_path.map(|s| s.trim().to_string()) else {
            return Ok(None);
        };
        if cli_path.is_empty() {
            return Ok(None);
        }
        let path = PathBuf::from(cli_path);
        if path.is_file() {
            Ok(Some(path))
        } else {
            Ok(None)
        }
    }
}

/// In-memory map-backed [`ActiveCliLookup`] (useful for tests or explicit CLI overrides).
#[derive(Debug, Default, Clone)]
pub struct StaticCliLookup {
    binaries: HashMap<String, PathBuf>,
}

impl StaticCliLookup {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_cli(mut self, app_name: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        self.binaries.insert(app_name.into(), path.into());
        self
    }

    pub fn insert(&mut self, app_name: impl Into<String>, path: impl Into<PathBuf>) {
        self.binaries.insert(app_name.into(), path.into());
    }

    pub fn remove(&mut self, app_name: &str) {
        self.binaries.remove(app_name);
    }
}

impl ActiveCliLookup for StaticCliLookup {
    fn lookup_active_cli(&self, app_name: &str) -> Result<Option<PathBuf>> {
        Ok(self.binaries.get(app_name).cloned())
    }
}

/// Supported document ingestion source mapped from file extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentSourceKind {
    Pdf,
    Word,
    Grid,
    Deck,
    NativeMarkdown,
    NativeText,
    NativeCsv,
    NativeTsv,
}

impl DocumentSourceKind {
    /// Maps a file path's extension to its [`DocumentSourceKind`].
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())?;
        Self::from_ext(&ext)
    }

    pub fn from_ext(ext: &str) -> Option<Self> {
        match ext.trim().trim_start_matches('.').to_ascii_lowercase().as_str() {
            "pdf" => Some(Self::Pdf),
            "docx" | "doc" | "odt" | "rtf" => Some(Self::Word),
            "xlsx" => Some(Self::Grid),
            "pptx" | "deckcraft" => Some(Self::Deck),
            "md" | "markdown" => Some(Self::NativeMarkdown),
            "txt" => Some(Self::NativeText),
            "csv" => Some(Self::NativeCsv),
            "tsv" => Some(Self::NativeTsv),
            _ => None,
        }
    }

    /// Returns the required Craft app name in `installed_apps`, or `None` for native text files.
    pub fn required_craft_app(&self) -> Option<&'static str> {
        match self {
            Self::Pdf => Some("pdf"),
            Self::Word => Some("word"),
            Self::Grid => Some("grid"),
            Self::Deck => Some("deck"),
            Self::NativeMarkdown | Self::NativeText | Self::NativeCsv | Self::NativeTsv => None,
        }
    }

    /// Returns the `app_source` column value stored in `documents`.
    pub fn app_source(&self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Word => "word",
            Self::Grid => "grid",
            Self::Deck => "deck",
            Self::NativeMarkdown | Self::NativeText | Self::NativeCsv | Self::NativeTsv => {
                "native_text"
            }
        }
    }
}

/// Outcome of ingesting a single file into `eaa_knowledge.db`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IngestOutcome {
    /// File `blake3_hash` matched the already-indexed version; skipped extraction & embedding.
    Unchanged {
        doc_id: String,
        chunk_count: usize,
    },
    /// Required Craft CLI is missing or inactive; document recorded as `pending_cli` and queued.
    QueuedMissingCli {
        doc_id: String,
        required_app: String,
    },
    /// File was successfully extracted, chunked, embedded (reusing unchanged chunk vectors), and stored.
    Indexed {
        doc_id: String,
        total_chunks: usize,
        embedded_chunks: usize,
        reused_chunks: usize,
    },
    /// Unsupported file extension; ignored cleanly.
    UnsupportedExtension {
        file_path: String,
    },
}

/// Summary of draining queued documents when a Craft CLI app becomes active.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DrainReport {
    pub app_name: String,
    pub attempted: usize,
    pub indexed: usize,
    pub unchanged: usize,
    pub still_blocked: usize,
    pub failed: usize,
}

/// Document ingestor coordinating pure-Rust fast-paths (`pdf_fast`, `ooxml_fast`),
/// Craft CLI extraction fallback, structure-aware chunking, incremental `blake3` chunk
/// deduplication, batch embedding via [`EmbeddingService`] (or optional `onnx-fastembed`
/// `MultilingualE5Small`), and persistence into [`KnowledgeStore`].
#[derive(Clone)]
pub struct CraftDocumentIngestor {
    store: KnowledgeStore,
    cli_lookup: Arc<dyn ActiveCliLookup>,
    embedder: Arc<EmbeddingService>,
    chunker_config: ChunkerConfig,
    embedding_batch_size: usize,
    fast_path_enabled: bool,
    #[cfg(feature = "onnx-fastembed")]
    onnx_embedder: Option<Arc<std::sync::Mutex<fastembed::TextEmbedding>>>,
}

impl CraftDocumentIngestor {
    pub fn new(
        store: KnowledgeStore,
        cli_lookup: Arc<dyn ActiveCliLookup>,
        embedder: Arc<EmbeddingService>,
    ) -> Self {
        Self {
            store,
            cli_lookup,
            embedder,
            chunker_config: ChunkerConfig::default(),
            embedding_batch_size: DEFAULT_EMBEDDING_BATCH_SIZE,
            fast_path_enabled: true,
            #[cfg(feature = "onnx-fastembed")]
            onnx_embedder: None,
        }
    }

    pub fn with_local_embedder(
        store: KnowledgeStore,
        cli_lookup: Arc<dyn ActiveCliLookup>,
    ) -> Self {
        let dim = store.embedder_dim();
        let embedder = Arc::new(EmbeddingService::local_only_with_dim(dim));
        Self::new(store, cli_lookup, embedder)
    }

    /// Creates an ingestor using `fastembed` (`MultilingualE5Small`, 384d, `"passage: "` prefix)
    /// when compiled with `--features onnx-fastembed` and ONNX runtime/weights are available,
    /// falling back gracefully to `LocalFallbackEmbedder` otherwise.
    pub fn with_default_embedder(
        store: KnowledgeStore,
        cli_lookup: Arc<dyn ActiveCliLookup>,
    ) -> Self {
        #[cfg(feature = "onnx-fastembed")]
        let mut ingestor = Self::with_local_embedder(store, cli_lookup);
        #[cfg(not(feature = "onnx-fastembed"))]
        let ingestor = Self::with_local_embedder(store, cli_lookup);
        #[cfg(feature = "onnx-fastembed")]
        if ingestor.store.embedder_dim() == 384 {
            let opts = fastembed::InitOptions::new(fastembed::EmbeddingModel::MultilingualE5Small)
                .with_show_download_progress(false);
            match fastembed::TextEmbedding::try_new(opts) {
                Ok(model) => {
                    tracing::info!("initialized onnx-fastembed MultilingualE5Small (384d)");
                    ingestor.onnx_embedder = Some(Arc::new(std::sync::Mutex::new(model)));
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "onnx-fastembed initialization failed; falling back to LocalFallbackEmbedder"
                    );
                }
            }
        }
        ingestor
    }

    /// Enables or disables pure-Rust fast-path extraction (`ooxml_fast` & `pdf_fast`) prior to
    /// Craft CLI lookup. Enabled (`true`) by default.
    pub fn with_fast_path_enabled(mut self, enabled: bool) -> Self {
        self.fast_path_enabled = enabled;
        self
    }

    pub fn with_chunker_config(mut self, config: ChunkerConfig) -> Self {
        self.chunker_config = config;
        self
    }

    pub fn with_embedding_batch_size(mut self, batch_size: usize) -> Self {
        self.embedding_batch_size = batch_size.max(1);
        self
    }

    pub fn store(&self) -> &KnowledgeStore {
        &self.store
    }

    pub fn embedder(&self) -> &Arc<EmbeddingService> {
        &self.embedder
    }

    /// Embeds `texts` using this ingestor's active embedder (`onnx-fastembed` `MultilingualE5Small`
    /// with `"passage: "` prefix when compiled & initialized, otherwise [`EmbeddingService`]),
    /// returning L2-normalized little-endian `f32` blobs matching `self.store.embedder_dim()`.
    pub async fn embed_texts(&self, texts: &[String]) -> Result<Vec<Vec<u8>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let target_dim = self.store.embedder_dim();
        let batch_size = self.embedding_batch_size.max(1);
        let mut blobs = Vec::with_capacity(texts.len());
        let mut offset = 0usize;
        while offset < texts.len() {
            let end = (offset + batch_size).min(texts.len());
            let slice = texts[offset..end].to_vec();

            #[cfg(feature = "onnx-fastembed")]
            let onnx_res: Option<Vec<Vec<f32>>> = if let Some(ref model_arc) = self.onnx_embedder {
                let model_clone = Arc::clone(model_arc);
                let e5_inputs: Vec<String> =
                    slice.iter().map(|t| format!("passage: {t}")).collect();
                let join_res = tokio::task::spawn_blocking(move || {
                    let guard = model_clone
                        .lock()
                        .map_err(|_| KnowledgeError::LockPoisoned)?;
                    guard
                        .embed(e5_inputs, None)
                        .map_err(|e| KnowledgeError::Embedding(e.to_string()))
                })
                .await;
                match join_res {
                    Ok(Ok(vecs)) if vecs.len() == (end - offset) => Some(vecs),
                    Ok(Err(err)) => {
                        tracing::warn!(error = %err, "onnx-fastembed batch failed; falling back to EmbeddingService");
                        None
                    }
                    _ => None,
                }
            } else {
                None
            };

            #[cfg(feature = "onnx-fastembed")]
            let batch_vecs = if let Some(vecs) = onnx_res {
                vecs
            } else {
                let resp = self
                    .embedder
                    .embed_batch(EmbeddingRequest {
                        model: self.embedder.default_model().to_string(),
                        inputs: slice,
                        dimensions: Some(target_dim),
                    })
                    .await
                    .map_err(|e| KnowledgeError::Embedding(e.to_string()))?;
                resp.embeddings
            };

            #[cfg(not(feature = "onnx-fastembed"))]
            let batch_vecs = {
                let resp = self
                    .embedder
                    .embed_batch(EmbeddingRequest {
                        model: self.embedder.default_model().to_string(),
                        inputs: slice,
                        dimensions: Some(target_dim),
                    })
                    .await
                    .map_err(|e| KnowledgeError::Embedding(e.to_string()))?;
                resp.embeddings
            };

            if batch_vecs.len() != (end - offset) {
                return Err(KnowledgeError::Embedding(format!(
                    "embedding batch count mismatch: expected {}, got {}",
                    end - offset,
                    batch_vecs.len()
                )));
            }

            for mut vec in batch_vecs {
                normalize_vec_nonzero(&mut vec, target_dim);
                blobs.push(encode_vec_slice(&vec));
            }
            offset = end;
        }
        Ok(blobs)
    }

    /// Adds a manual knowledge entry using this ingestor's active embedder
    /// (`onnx-fastembed` or [`EmbeddingService`]).
    pub async fn add_manual_knowledge(
        &self,
        input: &ManualKnowledgeInput,
    ) -> Result<DocumentRecord> {
        let prepared = self.store.prepare_manual_knowledge(input)?;
        let blobs = self.embed_texts(&prepared.embed_texts).await?;
        self.store.commit_manual_knowledge(prepared, blobs)
    }

    /// Updates a document's content using this ingestor's active embedder for changed chunks.
    pub async fn update_document_content(
        &self,
        doc_id: &str,
        content: &str,
        title: Option<&str>,
        tag: Option<&str>,
    ) -> Result<Option<DocumentRecord>> {
        let Some(prepared) = self
            .store
            .prepare_update_document_content(doc_id, content, title, tag)?
        else {
            return Ok(None);
        };
        let new_blobs = self.embed_texts(&prepared.to_embed_texts).await?;
        self.store
            .commit_update_document_content(prepared, new_blobs)
    }

    /// Updates a single chunk's heading and content using this ingestor's active embedder.
    pub async fn update_chunk_content(
        &self,
        chunk_id: i64,
        heading: Option<&str>,
        content: &str,
    ) -> Result<Option<ChunkRecord>> {
        let Some(prepared) = self
            .store
            .prepare_update_chunk_content(chunk_id, heading, content)?
        else {
            return Ok(None);
        };
        let blobs = self
            .embed_texts(std::slice::from_ref(&prepared.embed_text))
            .await?;
        let blob = blobs
            .into_iter()
            .next()
            .ok_or_else(|| KnowledgeError::Embedding("empty chunk embedding result".to_string()))?;
        self.store.commit_update_chunk_content(prepared, blob)
    }

    /// Repairs the KB index, rebuilding any missing `chunks_vec` rows using this ingestor's
    /// active embedder (`onnx-fastembed` or [`EmbeddingService`]).
    pub async fn repair_kb_index(&self) -> Result<KbRepairReport> {
        let missing = self.store.load_missing_vec_chunks()?;
        let rebuilt_blobs = if missing.is_empty() {
            Vec::new()
        } else {
            let texts: Vec<String> = missing
                .iter()
                .map(|m| format!("{}\n{}", m.structural_path, m.content))
                .collect();
            self.embed_texts(&texts).await?
        };
        self.store.commit_repair_kb_index(&missing, &rebuilt_blobs)
    }

    /// Ingests a single file into `workspace_id` (skipping unchanged `blake3_hash` files).
    pub async fn ingest_file(
        &self,
        workspace_id: &str,
        file_path: &Path,
        tag: &str,
    ) -> Result<IngestOutcome> {
        self.ingest_file_with_options(workspace_id, file_path, tag, false)
            .await
    }

    /// Ingests a single file into `workspace_id` with optional `force_reindex`.
    ///
    /// - If `!force_reindex` and `blake3_hash` matches an already-indexed document, skips
    ///   extraction & embedding; if `tag` changed, updates `documents.tag`, `updated_at`,
    ///   and bumps `mutation_epoch`.
    /// - Attempts pure-Rust fast-paths FIRST for `.docx`/`.xlsx`/`.pptx` (`ooxml_fast`) and
    ///   `.pdf` (`pdf_fast`) BEFORE calling `cli_lookup.lookup_active_cli(app_name)`.
    /// - Persists `index_status='indexing'` before extraction starts, and on extraction or
    ///   embedding failure persists `index_status='failed'` + `error_message` and upserts
    ///   `indexing_queue` (`status='failed'`, `reason='retry'`, `last_error`).
    pub async fn ingest_file_with_options(
        &self,
        workspace_id: &str,
        file_path: &Path,
        tag: &str,
        force_reindex: bool,
    ) -> Result<IngestOutcome> {
        let Some(source_kind) = DocumentSourceKind::from_path(file_path) else {
            return Ok(IngestOutcome::UnsupportedExtension {
                file_path: file_path.to_string_lossy().to_string(),
            });
        };

        let file_path_owned = file_path.to_path_buf();
        let (abs, mtime_secs, size_bytes, blake3_hash) =
            tokio::task::spawn_blocking(move || -> Result<(PathBuf, i64, i64, String)> {
                let abs = agent_storage::normalize_absolute_path(&file_path_owned)?;
                let (mtime_secs, size_bytes) = file_stamp(&abs);
                let blake3_hash = blake3_file_hex(&abs)?;
                Ok((abs, mtime_secs, size_bytes, blake3_hash))
            })
            .await
            .map_err(|e| KnowledgeError::CliExecution(format!("file hash task join error: {e}")))??;
        let abs_str = abs.to_string_lossy().to_string();
        let normalized_tag = if tag.trim().is_empty() {
            "SOP".to_string()
        } else {
            tag.trim().to_string()
        };

        // Ensure workspace exists
        self.store.ensure_workspace(workspace_id, workspace_id, None)?;

        // Check existing document row (including `tag` so unchanged-hash tag updates persist)
        let existing: Option<(String, String, String, i64, String)> =
            self.store.with_conn(|conn| {
                let row = conn
                    .query_row(
                        r#"
                        SELECT id, blake3_hash, index_status, chunk_count, tag
                        FROM documents
                        WHERE workspace_id = ?1 AND file_path = ?2
                        "#,
                        params![workspace_id, &abs_str],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                    )
                    .optional()?;
                Ok(row)
            })?;

        if !force_reindex
            && let Some((ref doc_id, ref prev_hash, ref status, prev_chunks, ref prev_tag)) =
                existing
            && status == "indexed"
            && prev_hash == &blake3_hash
            && prev_chunks > 0
        {
            if prev_tag != &normalized_tag {
                let now = Utc::now().to_rfc3339();
                self.store.with_conn(|conn| {
                    conn.execute(
                        "UPDATE documents SET tag = ?2, updated_at = ?3 WHERE id = ?1",
                        params![doc_id, &normalized_tag, &now],
                    )?;
                    Ok(())
                })?;
                self.store.bump_mutation_epoch();
            }
            return Ok(IngestOutcome::Unchanged {
                doc_id: doc_id.clone(),
                chunk_count: prev_chunks as usize,
            });
        }

        let doc_id = existing
            .as_ref()
            .map(|(id, _, _, _, _)| id.clone())
            .unwrap_or_else(|| Uuid::new_v4().to_string());

        // 1. P0 Fast-Path FIRST (zero subprocess spawns, before Craft CLI lookup).
        let mut fast_chunks: Option<Vec<StructuredChunk>> = None;
        let mut needs_ocr_warning: Option<String> = None;
        let mut pdf_partial_chunks: Option<Vec<StructuredChunk>> = None;

        if self.fast_path_enabled {
            if crate::ooxml_fast::is_ooxml_fast_path_eligible(&abs, source_kind) {
                let abs_fast = abs.clone();
                let cfg_fast = self.chunker_config.clone();
                fast_chunks = tokio::task::spawn_blocking(move || {
                    crate::ooxml_fast::try_extract_ooxml_chunks(&abs_fast, source_kind, &cfg_fast)
                })
                .await
                .ok()
                .flatten();
            } else if source_kind == DocumentSourceKind::Pdf
                && crate::pdf_fast::is_pdf_fast_path_eligible(&abs)
            {
                let abs_fast = abs.clone();
                let cfg_fast = self.chunker_config.clone();
                let pdf_outcome = tokio::task::spawn_blocking(move || {
                    crate::pdf_fast::try_extract_pdf_chunks(&abs_fast, &cfg_fast)
                })
                .await
                .ok();
                match pdf_outcome {
                    Some(crate::pdf_fast::PdfFastOutcome::Extracted(chunks)) => {
                        fast_chunks = Some(chunks);
                    }
                    Some(crate::pdf_fast::PdfFastOutcome::NeedsOcrFallback {
                        reason,
                        partial_chunks,
                        ..
                    }) => {
                        tracing::warn!(file = %abs.display(), %reason, "pdf_fast flagged OCR fallback");
                        needs_ocr_warning = Some(reason);
                        if !partial_chunks.is_empty() {
                            pdf_partial_chunks = Some(partial_chunks);
                        }
                    }
                    Some(crate::pdf_fast::PdfFastOutcome::Unavailable(err)) => {
                        tracing::debug!(file = %abs.display(), %err, "pdf_fast unavailable; falling back to CLI");
                    }
                    None => {}
                }
            }
        }

        // 2. Resolve Craft CLI ONLY when fast-path did not produce chunks and format requires a CLI.
        let cli_binary = if fast_chunks.is_none() {
            if let Some(app_name) = source_kind.required_craft_app() {
                match self.cli_lookup.lookup_active_cli(app_name)? {
                    Some(bin) => Some(bin),
                    None => {
                        if let Some(partial) = pdf_partial_chunks.take() {
                            // Preserve readable pages from mixed PDF while keeping warning message.
                            fast_chunks = Some(partial);
                            None
                        } else if let Some(ref ocr_reason) = needs_ocr_warning {
                            self.record_document_failed(
                                workspace_id,
                                &doc_id,
                                &abs,
                                &abs_str,
                                source_kind,
                                &blake3_hash,
                                size_bytes,
                                mtime_secs,
                                &normalized_tag,
                                ocr_reason,
                            )?;
                            return Err(KnowledgeError::CliExecution(ocr_reason.clone()));
                        } else {
                            let queued_id = self.record_pending_cli(
                                workspace_id,
                                &abs,
                                &abs_str,
                                &blake3_hash,
                                size_bytes,
                                mtime_secs,
                                &normalized_tag,
                                app_name,
                                existing.as_ref().map(|(id, _, _, _, _)| id.as_str()),
                            )?;
                            return Ok(IngestOutcome::QueuedMissingCli {
                                doc_id: queued_id,
                                required_app: app_name.to_string(),
                            });
                        }
                    }
                }
            } else {
                None
            }
        } else {
            None
        };

        // 3. Persist `index_status='indexing'` before extraction & embedding begin.
        self.record_document_indexing(
            workspace_id,
            &doc_id,
            &abs,
            &abs_str,
            source_kind,
            &blake3_hash,
            size_bytes,
            mtime_secs,
            &normalized_tag,
        )?;

        // 4. Extract structured chunks (fast-path result or CLI/native extraction).
        let chunks = match fast_chunks {
            Some(fc) => fc,
            None => match extract_structured_chunks(
                &abs,
                source_kind,
                cli_binary.as_deref(),
                &self.chunker_config,
            )
            .await
            {
                Ok(c) => {
                    if c.is_empty()
                        && let Some(partial) = pdf_partial_chunks.take()
                    {
                        partial
                    } else if c.is_empty()
                        && let Some(ref ocr_reason) = needs_ocr_warning
                    {
                        let _ = self.record_document_failed(
                            workspace_id,
                            &doc_id,
                            &abs,
                            &abs_str,
                            source_kind,
                            &blake3_hash,
                            size_bytes,
                            mtime_secs,
                            &normalized_tag,
                            ocr_reason,
                        );
                        return Err(KnowledgeError::CliExecution(ocr_reason.clone()));
                    } else {
                        c
                    }
                }
                Err(err) => {
                    let msg = err.to_string();
                    let _ = self.record_document_failed(
                        workspace_id,
                        &doc_id,
                        &abs,
                        &abs_str,
                        source_kind,
                        &blake3_hash,
                        size_bytes,
                        mtime_secs,
                        &normalized_tag,
                        &msg,
                    );
                    return Err(err);
                }
            },
        };

        // 5. Commit with incremental content_hash vector reuse (mark failed on embedding error).
        let warning_opt = needs_ocr_warning.as_deref();
        let (embedded_chunks, reused_chunks) = match self
            .commit_document_with_incremental_embeddings(
                workspace_id,
                &doc_id,
                &abs,
                &abs_str,
                source_kind,
                &blake3_hash,
                size_bytes,
                mtime_secs,
                &normalized_tag,
                &chunks,
                warning_opt,
            )
            .await
        {
            Ok(counts) => counts,
            Err(err) => {
                let msg = err.to_string();
                let _ = self.record_document_failed(
                    workspace_id,
                    &doc_id,
                    &abs,
                    &abs_str,
                    source_kind,
                    &blake3_hash,
                    size_bytes,
                    mtime_secs,
                    &normalized_tag,
                    &msg,
                );
                return Err(err);
            }
        };

        Ok(IngestOutcome::Indexed {
            doc_id,
            total_chunks: chunks.len(),
            embedded_chunks,
            reused_chunks,
        })
    }

    /// Directly ingests pre-extracted [`StructuredChunk`]s (useful for testing incremental
    /// deduplication or custom pipelines without spawning a CLI).
    pub async fn ingest_preextracted_chunks(
        &self,
        workspace_id: &str,
        file_path: &Path,
        source_kind: DocumentSourceKind,
        blake3_hash: &str,
        tag: &str,
        chunks: &[StructuredChunk],
    ) -> Result<IngestOutcome> {
        let abs_str = file_path.to_string_lossy().to_string();
        let (mtime_secs, size_bytes) = file_stamp(file_path);
        let normalized_tag = if tag.trim().is_empty() {
            "SOP".to_string()
        } else {
            tag.trim().to_string()
        };

        self.store.ensure_workspace(workspace_id, workspace_id, None)?;

        let existing: Option<(String, String, String, i64)> = self.store.with_conn(|conn| {
            let row = conn
                .query_row(
                    r#"
                    SELECT id, blake3_hash, index_status, chunk_count
                    FROM documents
                    WHERE workspace_id = ?1 AND file_path = ?2
                    "#,
                    params![workspace_id, &abs_str],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            Ok(row)
        })?;

        if let Some((ref doc_id, ref prev_hash, ref status, prev_chunks)) = existing
            && status == "indexed"
            && prev_hash == blake3_hash
            && prev_chunks > 0
        {
            return Ok(IngestOutcome::Unchanged {
                doc_id: doc_id.clone(),
                chunk_count: prev_chunks as usize,
            });
        }

        let doc_id = existing
            .as_ref()
            .map(|(id, _, _, _)| id.clone())
            .unwrap_or_else(|| Uuid::new_v4().to_string());

        let (embedded_chunks, reused_chunks) = self
            .commit_document_with_incremental_embeddings(
                workspace_id,
                &doc_id,
                file_path,
                &abs_str,
                source_kind,
                blake3_hash,
                size_bytes,
                mtime_secs,
                &normalized_tag,
                chunks,
                None,
            )
            .await?;

        Ok(IngestOutcome::Indexed {
            doc_id,
            total_chunks: chunks.len(),
            embedded_chunks,
            reused_chunks,
        })
    }

    /// Drains all queued documents waiting on `app_name` once that Craft CLI becomes active.
    pub async fn drain_pending_for_app(&self, app_name: &str) -> Result<DrainReport> {
        let mut report = DrainReport {
            app_name: app_name.to_string(),
            ..Default::default()
        };

        let pending = self.store.list_pending_queue(Some(app_name))?;
        let active_items: Vec<_> = pending
            .into_iter()
            .filter(|item| {
                item.status == "blocked_missing_cli" || item.status == "pending"
            })
            .collect();

        if active_items.is_empty() {
            return Ok(report);
        }

        // Check if CLI is active now
        if self.cli_lookup.lookup_active_cli(app_name)?.is_none() {
            report.still_blocked = active_items.len();
            return Ok(report);
        }

        let sem = Arc::new(Semaphore::new(4));
        let mut join_set = tokio::task::JoinSet::new();

        for item in active_items {
            report.attempted += 1;
            let doc_tag: String = self.store.with_conn(|conn| {
                let t: Option<String> = conn
                    .query_row(
                        "SELECT tag FROM documents WHERE workspace_id = ?1 AND file_path = ?2",
                        params![&item.workspace_id, &item.file_path],
                        |r| r.get(0),
                    )
                    .optional()?;
                Ok(t.unwrap_or_else(|| "SOP".to_string()))
            })?;

            let ingestor = self.clone();
            let sem_clone = Arc::clone(&sem);
            join_set.spawn(async move {
                let _permit = sem_clone.acquire_owned().await.ok();
                let res = ingestor
                    .ingest_file(&item.workspace_id, Path::new(&item.file_path), &doc_tag)
                    .await;
                (item, res)
            });
        }

        while let Some(joined) = join_set.join_next().await {
            match joined {
                Ok((_, Ok(IngestOutcome::Indexed { .. }))) => {
                    report.indexed += 1;
                }
                Ok((item, Ok(IngestOutcome::Unchanged { .. }))) => {
                    let _ = self.remove_queue_entry(&item.workspace_id, &item.file_path);
                    report.unchanged += 1;
                }
                Ok((_, Ok(IngestOutcome::QueuedMissingCli { .. }))) => {
                    report.still_blocked += 1;
                }
                Ok((item, Ok(IngestOutcome::UnsupportedExtension { .. }))) => {
                    let _ = self.remove_queue_entry(&item.workspace_id, &item.file_path);
                }
                Ok((item, Err(err))) => {
                    report.failed += 1;
                    let _ = self.mark_queue_failed(item.id, &err.to_string());
                }
                Err(_) => {
                    report.failed += 1;
                }
            }
        }

        Ok(report)
    }

    #[allow(clippy::too_many_arguments)]
    fn record_pending_cli(
        &self,
        workspace_id: &str,
        abs: &Path,
        abs_str: &str,
        blake3_hash: &str,
        size_bytes: i64,
        mtime_secs: i64,
        tag: &str,
        required_app: &str,
        existing_doc_id: Option<&str>,
    ) -> Result<String> {
        let now = Utc::now().to_rfc3339();
        let doc_id = existing_doc_id
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| Uuid::new_v4().to_string());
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

        self.store.with_conn(|conn| {
            conn.execute(
                r#"
                INSERT INTO documents (
                    id, workspace_id, file_path, rel_path, file_name, ext, app_source,
                    blake3_hash, size_bytes, mtime_secs, tag, index_status, required_app,
                    error_message, chunk_count, indexed_at, created_at, updated_at
                ) VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'pending_cli', ?11, NULL, 0, NULL, ?12, ?12)
                ON CONFLICT(workspace_id, file_path) DO UPDATE SET
                    blake3_hash = excluded.blake3_hash,
                    size_bytes = excluded.size_bytes,
                    mtime_secs = excluded.mtime_secs,
                    tag = excluded.tag,
                    index_status = 'pending_cli',
                    required_app = excluded.required_app,
                    updated_at = excluded.updated_at
                "#,
                params![
                    &doc_id,
                    workspace_id,
                    abs_str,
                    &file_name,
                    &ext,
                    required_app,
                    blake3_hash,
                    size_bytes,
                    mtime_secs,
                    tag,
                    required_app,
                    &now,
                ],
            )?;
            Ok(())
        })?;

        self.store.enqueue_indexing(&NewIndexingQueueItem {
            doc_id: Some(doc_id.clone()),
            workspace_id: workspace_id.to_string(),
            file_path: abs_str.to_string(),
            required_app: required_app.to_string(),
            reason: "missing_cli".to_string(),
            status: "blocked_missing_cli".to_string(),
            last_error: Some(format!("Craft CLI `{required_app}` is not active")),
        })?;

        Ok(doc_id)
    }

    #[allow(clippy::too_many_arguments)]
    fn record_document_indexing(
        &self,
        workspace_id: &str,
        doc_id: &str,
        abs: &Path,
        abs_str: &str,
        source_kind: DocumentSourceKind,
        blake3_hash: &str,
        size_bytes: i64,
        mtime_secs: i64,
        tag: &str,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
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

        self.store.with_conn(|conn| {
            conn.execute(
                r#"
                INSERT INTO documents (
                    id, workspace_id, file_path, rel_path, file_name, ext, app_source,
                    blake3_hash, size_bytes, mtime_secs, tag, index_status, required_app,
                    error_message, chunk_count, indexed_at, created_at, updated_at
                ) VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'indexing', NULL, NULL, 0, NULL, ?11, ?11)
                ON CONFLICT(workspace_id, file_path) DO UPDATE SET
                    blake3_hash = excluded.blake3_hash,
                    size_bytes = excluded.size_bytes,
                    mtime_secs = excluded.mtime_secs,
                    tag = excluded.tag,
                    index_status = 'indexing',
                    error_message = NULL,
                    updated_at = excluded.updated_at
                "#,
                params![
                    doc_id,
                    workspace_id,
                    abs_str,
                    &file_name,
                    &ext,
                    source_kind.app_source(),
                    blake3_hash,
                    size_bytes,
                    mtime_secs,
                    tag,
                    &now,
                ],
            )?;
            Ok(())
        })?;
        self.store.bump_mutation_epoch();
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn record_document_failed(
        &self,
        workspace_id: &str,
        doc_id: &str,
        abs: &Path,
        abs_str: &str,
        source_kind: DocumentSourceKind,
        blake3_hash: &str,
        size_bytes: i64,
        mtime_secs: i64,
        tag: &str,
        error_msg: &str,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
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
        let req_app = source_kind.required_craft_app().unwrap_or("native");

        let actual_doc_id = self.store.with_conn(|conn| {
            conn.execute(
                r#"
                INSERT INTO documents (
                    id, workspace_id, file_path, rel_path, file_name, ext, app_source,
                    blake3_hash, size_bytes, mtime_secs, tag, index_status, required_app,
                    error_message, chunk_count, indexed_at, created_at, updated_at
                ) VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'failed', ?11, ?12, 0, NULL, ?13, ?13)
                ON CONFLICT(workspace_id, file_path) DO UPDATE SET
                    blake3_hash = excluded.blake3_hash,
                    size_bytes = excluded.size_bytes,
                    mtime_secs = excluded.mtime_secs,
                    tag = excluded.tag,
                    index_status = 'failed',
                    required_app = excluded.required_app,
                    error_message = excluded.error_message,
                    updated_at = excluded.updated_at
                "#,
                params![
                    doc_id,
                    workspace_id,
                    abs_str,
                    &file_name,
                    &ext,
                    source_kind.app_source(),
                    blake3_hash,
                    size_bytes,
                    mtime_secs,
                    tag,
                    source_kind.required_craft_app(),
                    error_msg,
                    &now,
                ],
            )?;
            let id: String = conn.query_row(
                "SELECT id FROM documents WHERE workspace_id = ?1 AND file_path = ?2",
                params![workspace_id, abs_str],
                |r| r.get(0),
            )?;
            Ok(id)
        })?;

        self.store.enqueue_indexing(&NewIndexingQueueItem {
            doc_id: Some(actual_doc_id),
            workspace_id: workspace_id.to_string(),
            file_path: abs_str.to_string(),
            required_app: req_app.to_string(),
            reason: "retry".to_string(),
            status: "failed".to_string(),
            last_error: Some(error_msg.to_string()),
        })?;
        self.store.bump_mutation_epoch();
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn commit_document_with_incremental_embeddings(
        &self,
        workspace_id: &str,
        doc_id: &str,
        file_path: &Path,
        abs_str: &str,
        source_kind: DocumentSourceKind,
        blake3_hash: &str,
        size_bytes: i64,
        mtime_secs: i64,
        tag: &str,
        chunks: &[StructuredChunk],
        error_warning: Option<&str>,
    ) -> Result<(usize, usize)> {
        let target_dim = self.store.embedder_dim();
        let file_name_for_ctx = file_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(abs_str)
            .to_string();

        // 1. Load cached vectors for unchanged chunks of this document (`content_hash -> Vec<u8>`)
        let cached_vectors: HashMap<String, Vec<u8>> = self.store.with_conn(|conn| {
            let mut stmt = conn.prepare(
                r#"
                SELECT c.content_hash, v.embedding
                FROM document_chunks c
                JOIN chunks_vec v ON v.chunk_id = c.id
                WHERE c.doc_id = ?1 AND c.content_hash != ''
                "#,
            )?;
            let mut map = HashMap::new();
            let mut rows = stmt.query(params![doc_id])?;
            while let Some(r) = rows.next()? {
                let hash: String = r.get(0)?;
                let blob: Vec<u8> = r.get(1)?;
                if blob.len() == target_dim * 4 {
                    map.insert(hash, blob);
                }
            }
            Ok(map)
        })?;

        // 2. Partition chunks into reused vs needing fresh embedding
        let mut resolved_blobs: Vec<Option<Vec<u8>>> = vec![None; chunks.len()];
        let mut to_embed_indices: Vec<usize> = Vec::new();
        let mut to_embed_texts: Vec<String> = Vec::new();
        let mut reused_count = 0usize;

        for (idx, chunk) in chunks.iter().enumerate() {
            if let Some(blob) = cached_vectors.get(&chunk.content_hash) {
                resolved_blobs[idx] = Some(blob.clone());
                reused_count += 1;
            } else {
                to_embed_indices.push(idx);
                to_embed_texts.push(chunk.contextual_text_for_embedding(&file_name_for_ctx));
            }
        }

        // 3. Batch-embed ONLY new or changed chunks (ONNX MultilingualE5Small w/ "passage: " prefix
        //    when enabled, else EmbeddingService / LocalFallbackEmbedder).
        let embedded_count = to_embed_texts.len();
        if !to_embed_texts.is_empty() {
            let batch_size = self.embedding_batch_size.max(1);
            let mut offset = 0usize;
            while offset < to_embed_texts.len() {
                let end = (offset + batch_size).min(to_embed_texts.len());
                let slice = to_embed_texts[offset..end].to_vec();

                #[cfg(feature = "onnx-fastembed")]
                let onnx_res: Option<Vec<Vec<f32>>> = if let Some(ref model_arc) = self.onnx_embedder
                {
                    let model_clone = Arc::clone(model_arc);
                    let e5_inputs: Vec<String> =
                        slice.iter().map(|t| format!("passage: {t}")).collect();
                    let join_res = tokio::task::spawn_blocking(move || {
                        let guard = model_clone
                            .lock()
                            .map_err(|_| KnowledgeError::LockPoisoned)?;
                        guard
                            .embed(e5_inputs, None)
                            .map_err(|e| KnowledgeError::Embedding(e.to_string()))
                    })
                    .await;
                    match join_res {
                        Ok(Ok(vecs)) if vecs.len() == (end - offset) => Some(vecs),
                        Ok(Err(err)) => {
                            tracing::warn!(error = %err, "onnx-fastembed batch failed; falling back to EmbeddingService");
                            None
                        }
                        _ => None,
                    }
                } else {
                    None
                };

                #[cfg(feature = "onnx-fastembed")]
                let batch_vecs = if let Some(vecs) = onnx_res {
                    vecs
                } else {
                    let resp = self
                        .embedder
                        .embed_batch(EmbeddingRequest {
                            model: self.embedder.default_model().to_string(),
                            inputs: slice,
                            dimensions: Some(target_dim),
                        })
                        .await
                        .map_err(|e| KnowledgeError::Embedding(e.to_string()))?;
                    resp.embeddings
                };

                #[cfg(not(feature = "onnx-fastembed"))]
                let batch_vecs = {
                    let resp = self
                        .embedder
                        .embed_batch(EmbeddingRequest {
                            model: self.embedder.default_model().to_string(),
                            inputs: slice,
                            dimensions: Some(target_dim),
                        })
                        .await
                        .map_err(|e| KnowledgeError::Embedding(e.to_string()))?;
                    resp.embeddings
                };

                if batch_vecs.len() != (end - offset) {
                    return Err(KnowledgeError::Embedding(format!(
                        "embedding batch count mismatch: expected {}, got {}",
                        end - offset,
                        batch_vecs.len()
                    )));
                }

                for (rel_i, mut vec) in batch_vecs.into_iter().enumerate() {
                    normalize_vec_nonzero(&mut vec, target_dim);
                    let chunk_idx = to_embed_indices[offset + rel_i];
                    resolved_blobs[chunk_idx] = Some(encode_vec_slice(&vec));
                }
                offset = end;
            }
        }

        // 4. Atomically upsert document + replace chunks & vectors in eaa_knowledge.db
        let now = Utc::now().to_rfc3339();
        let file_name = file_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(abs_str)
            .to_string();
        let ext = file_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();

        self.store.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

            // Delete old vectors and chunks for this doc_id (if updating)
            tx.execute(
                "DELETE FROM chunks_vec WHERE chunk_id IN (SELECT id FROM document_chunks WHERE doc_id = ?1)",
                params![doc_id],
            )?;
            tx.execute(
                "DELETE FROM document_chunks WHERE doc_id = ?1",
                params![doc_id],
            )?;

            tx.execute(
                r#"
                INSERT INTO documents (
                    id, workspace_id, file_path, rel_path, file_name, ext, app_source,
                    blake3_hash, size_bytes, mtime_secs, tag, index_status, required_app,
                    error_message, chunk_count, indexed_at, created_at, updated_at
                ) VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'indexed', NULL, ?13, ?11, ?12, ?12, ?12)
                ON CONFLICT(workspace_id, file_path) DO UPDATE SET
                    file_name = excluded.file_name,
                    ext = excluded.ext,
                    app_source = excluded.app_source,
                    blake3_hash = excluded.blake3_hash,
                    size_bytes = excluded.size_bytes,
                    mtime_secs = excluded.mtime_secs,
                    tag = excluded.tag,
                    index_status = 'indexed',
                    required_app = NULL,
                    error_message = excluded.error_message,
                    chunk_count = excluded.chunk_count,
                    indexed_at = excluded.indexed_at,
                    updated_at = excluded.updated_at
                "#,
                params![
                    doc_id,
                    workspace_id,
                    abs_str,
                    &file_name,
                    &ext,
                    source_kind.app_source(),
                    blake3_hash,
                    size_bytes,
                    mtime_secs,
                    tag,
                    chunks.len() as i64,
                    &now,
                    error_warning,
                ],
            )?;

            // Resolve actual doc_id in case ON CONFLICT matched an existing row
            let actual_doc_id: String = tx.query_row(
                "SELECT id FROM documents WHERE workspace_id = ?1 AND file_path = ?2",
                params![workspace_id, abs_str],
                |r| r.get(0),
            )?;

            for (idx, chunk) in chunks.iter().enumerate() {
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

                if let Some(blob) = &resolved_blobs[idx] {
                    tx.execute(
                        "INSERT INTO chunks_vec (chunk_id, workspace_id, embedding) VALUES (?1, ?2, ?3)",
                        params![chunk_rowid, workspace_id, blob],
                    )?;
                }
            }

            // Clear any pending indexing_queue entry for this file
            tx.execute(
                "DELETE FROM indexing_queue WHERE workspace_id = ?1 AND file_path = ?2",
                params![workspace_id, abs_str],
            )?;

            tx.commit()?;
            Ok(())
        })?;

        self.store.bump_mutation_epoch();
        Ok((embedded_count, reused_count))
    }

    pub(crate) fn remove_queue_entry(&self, workspace_id: &str, file_path: &str) -> Result<()> {
        self.store.with_conn(|conn| {
            conn.execute(
                "DELETE FROM indexing_queue WHERE workspace_id = ?1 AND file_path = ?2",
                params![workspace_id, file_path],
            )?;
            Ok(())
        })
    }

    pub(crate) fn mark_queue_failed(&self, queue_id: i64, error_msg: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.store.with_conn(|conn| {
            conn.execute(
                r#"
                UPDATE indexing_queue
                SET status = 'failed',
                    retry_count = retry_count + 1,
                    last_error = ?2,
                    updated_at = ?3
                WHERE id = ?1
                "#,
                params![queue_id, error_msg, &now],
            )?;
            Ok(())
        })
    }
}

// ============================================================================
// Exact Craft CLI Subprocess Extraction Routines (Per Board #4)
// ============================================================================

async fn extract_structured_chunks(
    file_path: &Path,
    kind: DocumentSourceKind,
    cli_bin: Option<&Path>,
    config: &ChunkerConfig,
) -> Result<Vec<StructuredChunk>> {
    match kind {
        DocumentSourceKind::NativeMarkdown | DocumentSourceKind::NativeText => {
            let p = file_path.to_path_buf();
            let cfg = config.clone();
            tokio::task::spawn_blocking(move || {
                let text = read_knowledge_file_bounded(&p)?;
                Ok(chunk_markdown(&text, &cfg))
            })
            .await
            .map_err(|e| KnowledgeError::CliExecution(format!("text extraction join error: {e}")))?
        }
        DocumentSourceKind::NativeCsv => {
            let p = file_path.to_path_buf();
            let cfg = config.clone();
            tokio::task::spawn_blocking(move || {
                let text = read_knowledge_file_bounded(&p)?;
                let sheet_name = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("CSV");
                Ok(chunk_delimited_sheet(sheet_name, &text, ',', None, &cfg))
            })
            .await
            .map_err(|e| KnowledgeError::CliExecution(format!("csv extraction join error: {e}")))?
        }
        DocumentSourceKind::NativeTsv => {
            let p = file_path.to_path_buf();
            let cfg = config.clone();
            tokio::task::spawn_blocking(move || {
                let text = read_knowledge_file_bounded(&p)?;
                let sheet_name = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("TSV");
                Ok(chunk_delimited_sheet(sheet_name, &text, '\t', None, &cfg))
            })
            .await
            .map_err(|e| KnowledgeError::CliExecution(format!("tsv extraction join error: {e}")))?
        }
        DocumentSourceKind::Word => {
            let bin = cli_bin.ok_or_else(|| {
                KnowledgeError::CliExecution("wordcraft-cli binary not provided".to_string())
            })?;
            extract_word_via_cli(bin, file_path, config).await
        }
        DocumentSourceKind::Grid => {
            let bin = cli_bin.ok_or_else(|| {
                KnowledgeError::CliExecution("gridcraft-cli binary not provided".to_string())
            })?;
            extract_grid_via_cli(bin, file_path, config).await
        }
        DocumentSourceKind::Deck => {
            let bin = cli_bin.ok_or_else(|| {
                KnowledgeError::CliExecution("deckcraft-cli binary not provided".to_string())
            })?;
            extract_deck_via_cli(bin, file_path).await
        }
        DocumentSourceKind::Pdf => {
            let bin = cli_bin.ok_or_else(|| {
                KnowledgeError::CliExecution("pdfcraft-cli binary not provided".to_string())
            })?;
            extract_pdf_via_cli(bin, file_path, config).await
        }
    }
}

/// Default timeout for a single Craft CLI extraction command (seconds).
pub const DEFAULT_CRAFT_CLI_TIMEOUT: Duration = Duration::from_secs(120);

/// Maximum bytes buffered from a single Craft CLI stdout or stderr pipe (32 MiB).
pub const MAX_CLI_OUTPUT_BYTES: usize = 32 * 1024 * 1024;

async fn read_pipe_bounded<R: AsyncRead + Unpin>(
    mut pipe: R,
    max_bytes: usize,
) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = pipe.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        let remaining = max_bytes.saturating_sub(out.len());
        if remaining > 0 {
            out.extend_from_slice(&chunk[..n.min(remaining)]);
        }
        // Keep draining excess bytes without allocating so the child never deadlocks on a full pipe.
    }
    Ok(out)
}

/// Executes a Craft CLI command asynchronously via `tokio::process::Command` with
/// `.kill_on_drop(true)`, Windows `CREATE_NO_WINDOW` (`0x0800_0000`), bounded 32 MiB
/// concurrent stdout/stderr pipe draining, and a hard wall-clock timeout.
async fn run_cli_with_timeout(
    cmd: &mut Command,
    timeout: Duration,
    label: &str,
) -> Result<Output> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn()?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let wait_fut = async {
        let stdout_fut = async {
            match stdout_pipe {
                Some(p) => read_pipe_bounded(p, MAX_CLI_OUTPUT_BYTES)
                    .await
                    .unwrap_or_default(),
                None => Vec::new(),
            }
        };
        let stderr_fut = async {
            match stderr_pipe {
                Some(p) => read_pipe_bounded(p, MAX_CLI_OUTPUT_BYTES)
                    .await
                    .unwrap_or_default(),
                None => Vec::new(),
            }
        };
        let (status_res, stdout, stderr) = tokio::join!(child.wait(), stdout_fut, stderr_fut);
        let status = status_res?;
        Ok::<Output, std::io::Error>(Output {
            status,
            stdout,
            stderr,
        })
    };

    match tokio::time::timeout(timeout, wait_fut).await {
        Ok(res) => Ok(res?),
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(KnowledgeError::CliExecution(format!(
                "{label} timed out after {}s",
                timeout.as_secs()
            )))
        }
    }
}

/// Word (`wordcraft-cli`): `wordcraft-cli inspect <file>` with `WORDCRAFT_REGION=en-US`.
async fn extract_word_via_cli(
    cli_bin: &Path,
    file_path: &Path,
    config: &ChunkerConfig,
) -> Result<Vec<StructuredChunk>> {
    let mut cmd = Command::new(cli_bin);
    cmd.env("WORDCRAFT_REGION", "en-US")
        .arg("inspect")
        .arg(file_path);
    let output =
        run_cli_with_timeout(&mut cmd, DEFAULT_CRAFT_CLI_TIMEOUT, "wordcraft-cli inspect").await?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(KnowledgeError::CliExecution(format!(
            "wordcraft-cli inspect failed (exit {:?}): {}",
            output.status.code(),
            stderr.trim()
        )));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    chunk_word_inspect_json(&stdout, config)
}

/// Excel (`gridcraft-cli`): `gridcraft-cli info <file> --json` -> parallel bounded
/// `gridcraft-cli cat <file> --sheet <NAME> --csv` per visible sheet.
async fn extract_grid_via_cli(
    cli_bin: &Path,
    file_path: &Path,
    config: &ChunkerConfig,
) -> Result<Vec<StructuredChunk>> {
    let mut info_cmd = Command::new(cli_bin);
    info_cmd.arg("info").arg(file_path).arg("--json");
    let info_out =
        run_cli_with_timeout(&mut info_cmd, DEFAULT_CRAFT_CLI_TIMEOUT, "gridcraft-cli info")
            .await?;
    if !info_out.status.success() {
        let stderr = String::from_utf8_lossy(&info_out.stderr);
        return Err(KnowledgeError::CliExecution(format!(
            "gridcraft-cli info failed (exit {:?}): {}",
            info_out.status.code(),
            stderr.trim()
        )));
    }
    let info_json = String::from_utf8_lossy(&info_out.stdout);
    let visible_sheets: Vec<_> = parse_grid_info_json(&info_json)?
        .into_iter()
        .filter(|s| s.visible)
        .collect();

    let sem = Arc::new(Semaphore::new(4));
    let mut join_set = tokio::task::JoinSet::new();
    for (idx, sheet) in visible_sheets.into_iter().enumerate() {
        let bin = cli_bin.to_path_buf();
        let fp = file_path.to_path_buf();
        let cfg = config.clone();
        let sem_clone = Arc::clone(&sem);
        join_set.spawn(async move {
            let _permit = sem_clone.acquire_owned().await.ok();
            let mut cmd = Command::new(&bin);
            cmd.arg("cat")
                .arg(&fp)
                .arg("--sheet")
                .arg(&sheet.name)
                .arg("--csv");
            let cat_out = run_cli_with_timeout(
                &mut cmd,
                DEFAULT_CRAFT_CLI_TIMEOUT,
                &format!("gridcraft-cli cat --sheet {}", sheet.name),
            )
            .await?;
            if !cat_out.status.success() {
                let stderr = String::from_utf8_lossy(&cat_out.stderr);
                return Err(KnowledgeError::CliExecution(format!(
                    "gridcraft-cli cat --sheet {} failed (exit {:?}): {}",
                    sheet.name,
                    cat_out.status.code(),
                    stderr.trim()
                )));
            }
            let csv_text = String::from_utf8_lossy(&cat_out.stdout);
            let sheet_chunks =
                chunk_grid_sheet_csv(&sheet.name, &csv_text, sheet.freeze_row, &cfg);
            Ok::<(usize, Vec<StructuredChunk>), KnowledgeError>((idx, sheet_chunks))
        });
    }

    let mut per_sheet: Vec<(usize, Vec<StructuredChunk>)> = Vec::new();
    while let Some(res) = join_set.join_next().await {
        let pair = res
            .map_err(|e| KnowledgeError::CliExecution(format!("grid sheet task join error: {e}")))??;
        per_sheet.push(pair);
    }
    per_sheet.sort_by_key(|(idx, _)| *idx);

    let mut all_chunks: Vec<StructuredChunk> = Vec::new();
    for (_, mut sheet_chunks) in per_sheet {
        for chunk in &mut sheet_chunks {
            chunk.chunk_index = all_chunks.len();
            all_chunks.push(chunk.clone());
        }
    }

    Ok(all_chunks)
}

/// PowerPoint (`deckcraft-cli`): `deckcraft-cli info <file>` + temp-file batch
/// `deckcraft-cli run --in <file> --print --cmd-file <cmds.txt>` with `slide.inspect={"index":i}`.
/// NEVER uses `convert .md`.
async fn extract_deck_via_cli(cli_bin: &Path, file_path: &Path) -> Result<Vec<StructuredChunk>> {
    let mut info_cmd = Command::new(cli_bin);
    info_cmd.arg("info").arg(file_path);
    let info_out =
        run_cli_with_timeout(&mut info_cmd, DEFAULT_CRAFT_CLI_TIMEOUT, "deckcraft-cli info")
            .await?;
    if !info_out.status.success() {
        let stderr = String::from_utf8_lossy(&info_out.stderr);
        return Err(KnowledgeError::CliExecution(format!(
            "deckcraft-cli info failed (exit {:?}): {}",
            info_out.status.code(),
            stderr.trim()
        )));
    }
    let info_json = String::from_utf8_lossy(&info_out.stdout);
    let info_slides = parse_deck_info_json(&info_json)?;
    if info_slides.is_empty() {
        return Ok(Vec::new());
    }

    let mut cmd_file = NamedTempFile::new()?;
    for slide in &info_slides {
        writeln!(cmd_file, "slide.inspect={{\"index\":{}}}", slide.index)?;
    }
    cmd_file.flush()?;

    let mut batch_cmd = Command::new(cli_bin);
    batch_cmd
        .arg("run")
        .arg("--in")
        .arg(file_path)
        .arg("--print")
        .arg("--cmd-file")
        .arg(cmd_file.path());
    let batch_out = run_cli_with_timeout(
        &mut batch_cmd,
        DEFAULT_CRAFT_CLI_TIMEOUT,
        "deckcraft-cli run --cmd-file",
    )
    .await?;
    if !batch_out.status.success() {
        let stderr = String::from_utf8_lossy(&batch_out.stderr);
        return Err(KnowledgeError::CliExecution(format!(
            "deckcraft-cli run --cmd-file failed (exit {:?}): {}",
            batch_out.status.code(),
            stderr.trim()
        )));
    }
    let batch_stdout = String::from_utf8_lossy(&batch_out.stdout);
    let merged_slides = parse_deck_batch_inspect_stdout(&batch_stdout, &info_slides);
    Ok(chunk_deck_slides(&merged_slides))
}

/// PDF (`pdfcraft-cli`): `pdfcraft-cli info <file>` + temp-file
/// `pdfcraft-cli run --script <steps.json> --report` (`doc_open`, `bookmark_list`, `text_extract`),
/// falling back to `pdfcraft-cli text <file>` split on `\f`.
async fn extract_pdf_via_cli(
    cli_bin: &Path,
    file_path: &Path,
    config: &ChunkerConfig,
) -> Result<Vec<StructuredChunk>> {
    // 1. Inspect page count via `pdfcraft-cli info <file>`
    let mut info_cmd = Command::new(cli_bin);
    info_cmd.arg("info").arg(file_path);
    let info_out =
        run_cli_with_timeout(&mut info_cmd, DEFAULT_CRAFT_CLI_TIMEOUT, "pdfcraft-cli info").await?;
    let page_count: Option<usize> = if info_out.status.success() {
        let info_str = String::from_utf8_lossy(&info_out.stdout);
        serde_json::from_str::<serde_json::Value>(&info_str)
            .ok()
            .and_then(|v| {
                v.get("page_count")
                    .or_else(|| v.get("pageCount"))
                    .or_else(|| {
                        v.get("pages")
                            .and_then(|p| if p.is_u64() { Some(p) } else { None })
                    })
                    .and_then(|n| n.as_u64())
                    .map(|n| n as usize)
                    .or_else(|| v.get("pages").and_then(|p| p.as_array()).map(|a| a.len()))
            })
    } else {
        None
    };

    // 2. Try rich structured script extraction (`doc_open`, `bookmark_list`, `text_extract`)
    let mut script_file = NamedTempFile::new()?;
    let mut text_args = serde_json::json!({
        "doc": 1,
        "format": "text"
    });
    if let Some(n) = page_count
        && n > 0
        && n <= 2_000
    {
        let pages: Vec<usize> = (1..=n).collect();
        text_args["pages"] = serde_json::json!(pages);
    }
    let steps = serde_json::json!([
        { "tool": "doc_open", "args": { "path": file_path.to_string_lossy() } },
        { "tool": "bookmark_list", "args": { "doc": 1 } },
        { "tool": "text_extract", "args": text_args }
    ]);
    serde_json::to_writer(&mut script_file, &steps)?;
    script_file.flush()?;

    let mut script_cmd = Command::new(cli_bin);
    script_cmd
        .arg("run")
        .arg("--script")
        .arg(script_file.path())
        .arg("--report");
    let script_out = run_cli_with_timeout(
        &mut script_cmd,
        DEFAULT_CRAFT_CLI_TIMEOUT,
        "pdfcraft-cli run --script",
    )
    .await?;

    let mut bookmarks = Vec::new();
    if script_out.status.success() {
        let report_str = String::from_utf8_lossy(&script_out.stdout);
        if let Ok((pages, bms)) = parse_pdf_script_report(&report_str) {
            bookmarks = bms;
            if !pages.is_empty() {
                return Ok(chunk_pdf_pages(&pages, &bookmarks, config));
            }
        }
    }

    // 3. Fallback to `pdfcraft-cli text <file>` split on `\f`
    let mut text_cmd = Command::new(cli_bin);
    text_cmd.arg("text").arg(file_path);
    let text_out =
        run_cli_with_timeout(&mut text_cmd, DEFAULT_CRAFT_CLI_TIMEOUT, "pdfcraft-cli text").await?;
    if !text_out.status.success() {
        let stderr = String::from_utf8_lossy(&text_out.stderr);
        return Err(KnowledgeError::CliExecution(format!(
            "pdfcraft-cli text failed (exit {:?}): {}",
            text_out.status.code(),
            stderr.trim()
        )));
    }
    let raw_text = String::from_utf8_lossy(&text_out.stdout);
    let pages = parse_pdf_formfeed_text(&raw_text);
    Ok(chunk_pdf_pages(&pages, &bookmarks, config))
}
