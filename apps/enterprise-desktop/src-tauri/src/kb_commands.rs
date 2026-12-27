use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_knowledge::{
    DEFAULT_WORKSPACE_ID, DocumentListFilter, HybridCitationHit, ManualKnowledgeInput,
};
use agent_runtime::knowledge_service::{
    KbAddFileResultDto, KbChunkDto, KbDocumentDto, KbDocumentListPageDto, KbHealthDto,
    KbRepairDto,
};
use agent_runtime::{
    KB_INDEXING_UPDATED_EVENT, KbAddWatchFolderResponse, KbBackupResponse, KbExportResponse,
    KbIndexingProgressDto, KbIndexingUpdatedEvent, KbMergeResponse, KbRestoreResponse,
    KbWorkspaceProgressDto, validate_restore_confirmed,
};
use tauri::{AppHandle, Emitter, State};

use crate::commands::{AppRuntime, err_str};

fn persist_watch_folder_in_config(
    rt: &agent_runtime::AgentRuntime,
    persist_dir: &str,
) -> Result<(), String> {
    rt.update_config(|cfg| {
        if !cfg.setup.knowledge_dirs.iter().any(|dir| dir == persist_dir) {
            cfg.setup.knowledge_dirs.push(persist_dir.to_string());
        }
    })
    .map(|_| ())
    .map_err(|err| {
        let msg = err_str(err);
        tracing::warn!(
            folder = %persist_dir,
            error = %msg,
            "failed to persist watched folder in config.toml"
        );
        format!("failed to persist watched folder in config: {msg}")
    })
}

fn kb_get_health_inner(rt: &agent_runtime::AgentRuntime) -> Result<KbHealthDto, String> {
    rt.kb_get_health().map_err(|err| {
        let msg = err_str(err);
        tracing::warn!(error = %msg, "kb_get_health failed");
        format!("failed to load knowledge base health: {msg}")
    })
}

/// Registers a watched folder as a workspace in `eaa_knowledge.db` and kicks off
/// bounded background Craft CLI indexing via `IngestionWorker`.
#[tauri::command]
pub async fn kb_add_watch_folder(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    folder_path: String,
    workspace_name: Option<String>,
) -> Result<KbAddWatchFolderResponse, String> {
    let trimmed = folder_path.trim().to_string();
    if trimmed.is_empty() {
        return Err("folder_path must not be empty".to_string());
    }

    let runtime_prep = Arc::clone(rt.inner());
    let trimmed_prep = trimmed.clone();
    let ws_name_prep = workspace_name.clone();
    let (workspace, files_discovered) = tokio::task::spawn_blocking(move || -> Result<(agent_runtime::KbWorkspaceProgressDto, usize), String> {
        let (workspace, files_discovered) = runtime_prep
            .kb_ensure_watch_workspace(Path::new(&trimmed_prep), ws_name_prep.as_deref())
            .map_err(err_str)?;
        let persist_dir = workspace
            .root_path
            .clone()
            .unwrap_or(trimmed_prep);
        persist_watch_folder_in_config(&runtime_prep, &persist_dir)?;
        Ok((workspace, files_discovered))
    })
    .await
    .map_err(|e| format!("watch folder task join error: {e}"))??;

    let persist_dir = workspace
        .root_path
        .clone()
        .unwrap_or(trimmed);

    let ws_id = workspace.id.clone();
    let folder_buf = PathBuf::from(&persist_dir);
    let worker = rt.ingestion_worker();
    let app_handle = app.clone();

    tauri::async_runtime::spawn(async move {
        match worker.ingest_directory(&ws_id, &folder_buf, "SOP").await {
            Ok(results) => {
                let total = results.len();
                let failures = results.iter().filter(|(_, r)| r.is_err()).count();
                tracing::info!(
                    workspace_id = %ws_id,
                    folder = %folder_buf.display(),
                    total_files = total,
                    failures,
                    "background watch folder indexing finished"
                );
            }
            Err(err) => {
                tracing::warn!(
                    workspace_id = %ws_id,
                    folder = %folder_buf.display(),
                    error = %err,
                    "background watch folder indexing failed"
                );
            }
        }
        let _ = app_handle.emit(
            KB_INDEXING_UPDATED_EVENT,
            KbIndexingUpdatedEvent {
                workspace_id: Some(ws_id),
                reason: "watch_folder_indexed".to_string(),
            },
        );
    });

    Ok(KbAddWatchFolderResponse {
        workspace,
        queued_background: true,
        files_discovered,
    })
}

/// Removes a watched workspace and its indexed documents/chunks/vectors.
#[tauri::command]
pub async fn kb_remove_watch_folder(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    workspace_id: String,
) -> Result<bool, String> {
    let runtime = Arc::clone(rt.inner());
    let ws_id = workspace_id.clone();
    let deleted = tokio::task::spawn_blocking(move || {
        runtime.kb_remove_watch_folder(&ws_id).map_err(err_str)
    })
    .await
    .map_err(|e| format!("remove watch folder join error: {e}"))??;
    if deleted {
        let _ = app.emit(
            KB_INDEXING_UPDATED_EVENT,
            KbIndexingUpdatedEvent {
                workspace_id: Some(workspace_id),
                reason: "workspace_removed".to_string(),
            },
        );
    }
    Ok(deleted)
}

/// Lists all knowledge workspaces with per-status document counts and missing Craft CLI apps.
#[tauri::command]
pub async fn kb_list_workspaces(
    rt: State<'_, AppRuntime>,
) -> Result<Vec<KbWorkspaceProgressDto>, String> {
    let runtime = Arc::clone(rt.inner());
    tokio::task::spawn_blocking(move || runtime.kb_list_workspaces().map_err(err_str))
        .await
        .map_err(|e| format!("list workspaces join error: {e}"))?
}

/// Returns detailed indexing progress and pending queue items for all workspaces or one workspace.
#[tauri::command]
pub async fn kb_get_indexing_progress(
    rt: State<'_, AppRuntime>,
    workspace_id: Option<String>,
) -> Result<KbIndexingProgressDto, String> {
    let runtime = Arc::clone(rt.inner());
    tokio::task::spawn_blocking(move || {
        runtime
            .kb_get_indexing_progress(workspace_id.as_deref())
            .map_err(err_str)
    })
    .await
    .map_err(|e| format!("get indexing progress join error: {e}"))?
}

/// Runs Hybrid RRF search (`chunks_fts` BM25 + `chunks_vec` Cosine KNN) returning
/// rich [`HybridCitationHit`] records for UI citation chips and Knowledge Base search.
#[tauri::command]
pub async fn kb_hybrid_search(
    rt: State<'_, AppRuntime>,
    query: String,
    workspace_id: Option<String>,
    top_k: Option<usize>,
    tag_filter: Option<String>,
    source_type_filter: Option<String>,
) -> Result<Vec<HybridCitationHit>, String> {
    let runtime = Arc::clone(rt.inner());
    tokio::task::spawn_blocking(move || {
        runtime
            .retrieve_rag_citations_filtered(
                &query,
                workspace_id.as_deref(),
                top_k.unwrap_or(10),
                tag_filter.as_deref(),
                source_type_filter.as_deref(),
            )
            .map_err(err_str)
    })
    .await
    .map_err(|e| format!("hybrid search join error: {e}"))?
}

/// Lists documents in `eaa_knowledge.db` with optional filters and pagination.
#[tauri::command]
pub async fn kb_list_documents(
    rt: State<'_, AppRuntime>,
    workspace_id: Option<String>,
    status: Option<String>,
    tag: Option<String>,
    source_type: Option<String>,
    query: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
) -> Result<KbDocumentListPageDto, String> {
    let runtime = Arc::clone(rt.inner());
    let filter = DocumentListFilter {
        workspace_id,
        status,
        tag,
        source_type,
        query,
        limit: limit.unwrap_or(50),
        offset: offset.unwrap_or(0),
    };
    tokio::task::spawn_blocking(move || runtime.kb_list_documents(&filter).map_err(err_str))
        .await
        .map_err(|e| format!("list documents join error: {e}"))?
}

/// Returns all chunks stored for a document in `eaa_knowledge.db`.
#[tauri::command]
pub async fn kb_get_document_chunks(
    rt: State<'_, AppRuntime>,
    doc_id: String,
) -> Result<Vec<KbChunkDto>, String> {
    let runtime = Arc::clone(rt.inner());
    tokio::task::spawn_blocking(move || runtime.kb_get_document_chunks(&doc_id).map_err(err_str))
        .await
        .map_err(|e| format!("get document chunks join error: {e}"))?
}

/// Ingests a single local file via `IngestionWorker` and emits `kb-indexing-updated`.
#[tauri::command]
pub async fn kb_add_file(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    file_path: String,
    workspace_id: Option<String>,
    tag: Option<String>,
) -> Result<KbAddFileResultDto, String> {
    let trimmed = file_path.trim().to_string();
    if trimmed.is_empty() {
        return Err("file_path must not be empty".to_string());
    }
    let ws_for_event = workspace_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| Some(DEFAULT_WORKSPACE_ID.to_string()));
    let result = rt
        .kb_add_file(Path::new(&trimmed), workspace_id.as_deref(), tag.as_deref())
        .await
        .map_err(err_str)?;
    let _ = app.emit(
        KB_INDEXING_UPDATED_EVENT,
        KbIndexingUpdatedEvent {
            workspace_id: ws_for_event,
            reason: "file_added".to_string(),
        },
    );
    Ok(result)
}

/// Creates a manual knowledge entry (note, Markdown, or Q&A) and emits `kb-indexing-updated`.
#[tauri::command]
pub async fn kb_add_manual_note(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    workspace_id: String,
    title: String,
    content: String,
    tag: Option<String>,
    source_kind: Option<String>,
) -> Result<KbDocumentDto, String> {
    let runtime = Arc::clone(rt.inner());
    let ws_event = workspace_id.trim().to_string();
    let input = ManualKnowledgeInput {
        workspace_id,
        title,
        content,
        tag: tag.unwrap_or_else(|| "NOTE".to_string()),
        source_kind: source_kind.unwrap_or_else(|| "manual_note".to_string()),
    };
    let doc = tokio::task::spawn_blocking(move || {
        runtime.kb_add_manual_note(input).map_err(err_str)
    })
    .await
    .map_err(|e| format!("add manual note join error: {e}"))??;
    let _ = app.emit(
        KB_INDEXING_UPDATED_EVENT,
        KbIndexingUpdatedEvent {
            workspace_id: Some(ws_event),
            reason: "manual_note_added".to_string(),
        },
    );
    Ok(doc)
}

/// Updates document metadata (`title`, `tag`, and/or `workspace_id`) and emits `kb-indexing-updated`.
#[tauri::command]
pub async fn kb_update_document_metadata(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    doc_id: String,
    title: Option<String>,
    tag: Option<String>,
    workspace_id: Option<String>,
) -> Result<KbDocumentDto, String> {
    let runtime = Arc::clone(rt.inner());
    let doc = tokio::task::spawn_blocking(move || {
        runtime
            .kb_update_document_metadata(
                &doc_id,
                title.as_deref(),
                tag.as_deref(),
                workspace_id.as_deref(),
            )
            .map_err(err_str)
    })
    .await
    .map_err(|e| format!("update document metadata join error: {e}"))??;
    let _ = app.emit(
        KB_INDEXING_UPDATED_EVENT,
        KbIndexingUpdatedEvent {
            workspace_id: Some(doc.workspace_id.clone()),
            reason: "document_metadata_updated".to_string(),
        },
    );
    Ok(doc)
}

/// Updates document full content (re-chunking and reusing unchanged chunk vectors).
#[tauri::command]
pub async fn kb_update_document_content(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    doc_id: String,
    content: String,
    title: Option<String>,
    tag: Option<String>,
) -> Result<KbDocumentDto, String> {
    let runtime = Arc::clone(rt.inner());
    let doc = tokio::task::spawn_blocking(move || {
        runtime
            .kb_update_document_content(&doc_id, &content, title.as_deref(), tag.as_deref())
            .map_err(err_str)
    })
    .await
    .map_err(|e| format!("update document content join error: {e}"))??;
    let _ = app.emit(
        KB_INDEXING_UPDATED_EVENT,
        KbIndexingUpdatedEvent {
            workspace_id: Some(doc.workspace_id.clone()),
            reason: "document_content_updated".to_string(),
        },
    );
    Ok(doc)
}

/// Updates a single chunk's heading and content and re-indexes its FTS/vector entries.
#[tauri::command]
pub async fn kb_update_chunk(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    chunk_id: i64,
    heading: Option<String>,
    content: String,
) -> Result<KbChunkDto, String> {
    let runtime = Arc::clone(rt.inner());
    let chunk = tokio::task::spawn_blocking(move || {
        runtime
            .kb_update_chunk(chunk_id, heading.as_deref(), &content)
            .map_err(err_str)
    })
    .await
    .map_err(|e| format!("update chunk join error: {e}"))??;
    let _ = app.emit(
        KB_INDEXING_UPDATED_EVENT,
        KbIndexingUpdatedEvent {
            workspace_id: Some(chunk.workspace_id.clone()),
            reason: "chunk_updated".to_string(),
        },
    );
    Ok(chunk)
}

/// Deletes a document and atomically cascades chunks, FTS rows, and `chunks_vec` rows.
#[tauri::command]
pub async fn kb_delete_document(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    doc_id: String,
) -> Result<bool, String> {
    let runtime = Arc::clone(rt.inner());
    let deleted = tokio::task::spawn_blocking(move || {
        runtime.kb_delete_document(&doc_id).map_err(err_str)
    })
    .await
    .map_err(|e| format!("delete document join error: {e}"))??;
    if deleted {
        let _ = app.emit(
            KB_INDEXING_UPDATED_EVENT,
            KbIndexingUpdatedEvent {
                workspace_id: None,
                reason: "document_deleted".to_string(),
            },
        );
    }
    Ok(deleted)
}

/// Deletes a single chunk and atomically removes its FTS and `chunks_vec` rows.
#[tauri::command]
pub async fn kb_delete_chunk(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    chunk_id: i64,
) -> Result<bool, String> {
    let runtime = Arc::clone(rt.inner());
    let deleted = tokio::task::spawn_blocking(move || {
        runtime.kb_delete_chunk(chunk_id).map_err(err_str)
    })
    .await
    .map_err(|e| format!("delete chunk join error: {e}"))??;
    if deleted {
        let _ = app.emit(
            KB_INDEXING_UPDATED_EVENT,
            KbIndexingUpdatedEvent {
                workspace_id: None,
                reason: "chunk_deleted".to_string(),
            },
        );
    }
    Ok(deleted)
}

/// Forces reindexing of a disk-backed document (rejects `manual://` URIs cleanly).
#[tauri::command]
pub async fn kb_reindex_document(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    doc_id: String,
) -> Result<KbAddFileResultDto, String> {
    let result = rt.kb_reindex_document(&doc_id).await.map_err(err_str)?;
    let _ = app.emit(
        KB_INDEXING_UPDATED_EVENT,
        KbIndexingUpdatedEvent {
            workspace_id: None,
            reason: "document_reindexed".to_string(),
        },
    );
    Ok(result)
}

/// Retries all failed documents in the specified workspace (or all workspaces if `None`).
#[tauri::command]
pub async fn kb_retry_failed(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    workspace_id: Option<String>,
) -> Result<usize, String> {
    let ws_event = workspace_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let retried = rt
        .kb_retry_failed(workspace_id.as_deref())
        .await
        .map_err(err_str)?;
    let _ = app.emit(
        KB_INDEXING_UPDATED_EVENT,
        KbIndexingUpdatedEvent {
            workspace_id: ws_event,
            reason: "failed_documents_retried".to_string(),
        },
    );
    Ok(retried)
}

/// Renames a knowledge workspace and optionally updates its description.
#[tauri::command]
pub async fn kb_rename_workspace(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    workspace_id: String,
    name: String,
    description: Option<String>,
) -> Result<bool, String> {
    let runtime = Arc::clone(rt.inner());
    let ws_event = workspace_id.clone();
    let updated = tokio::task::spawn_blocking(move || {
        runtime
            .kb_rename_workspace(&workspace_id, &name, description.as_deref())
            .map_err(err_str)
    })
    .await
    .map_err(|e| format!("rename workspace join error: {e}"))??;
    if updated {
        let _ = app.emit(
            KB_INDEXING_UPDATED_EVENT,
            KbIndexingUpdatedEvent {
                workspace_id: Some(ws_event),
                reason: "workspace_renamed".to_string(),
            },
        );
    }
    Ok(updated)
}

/// Returns health and inventory diagnostics for `eaa_knowledge.db`.
#[tauri::command]
pub async fn kb_get_health(rt: State<'_, AppRuntime>) -> Result<KbHealthDto, String> {
    let runtime = Arc::clone(rt.inner());
    tokio::task::spawn_blocking(move || kb_get_health_inner(&runtime))
        .await
        .map_err(|e| format!("get kb health join error: {e}"))?
}

/// Repairs `eaa_knowledge.db` (removes orphan vectors, rebuilds FTS5, reconciles chunk counts).
#[tauri::command]
pub async fn kb_repair_index(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
) -> Result<KbRepairDto, String> {
    let runtime = Arc::clone(rt.inner());
    let report = tokio::task::spawn_blocking(move || runtime.kb_repair_index().map_err(err_str))
        .await
        .map_err(|e| format!("repair kb index join error: {e}"))??;
    let _ = app.emit(
        KB_INDEXING_UPDATED_EVENT,
        KbIndexingUpdatedEvent {
            workspace_id: None,
            reason: "index_repaired".to_string(),
        },
    );
    Ok(report)
}

/// Runs online backup of `eaa_knowledge.db` (defaults to `<kb_backups_dir>/manual_backup_<ts>.db`).
#[tauri::command]
pub async fn kb_backup_db(
    rt: State<'_, AppRuntime>,
    dest_path: Option<String>,
    compacted: Option<bool>,
) -> Result<KbBackupResponse, String> {
    let runtime = Arc::clone(rt.inner());
    let dest = dest_path
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let is_compacted = compacted.unwrap_or(false);

    let report = tokio::task::spawn_blocking(move || {
        runtime.kb_backup_db(dest.as_deref(), is_compacted)
    })
    .await
    .map_err(|e| format!("backup task join error: {e}"))?
    .map_err(err_str)?;

    Ok(KbBackupResponse::from(report))
}

/// Exports the full knowledge DB or a single workspace to a portable `.eaa-kb` bundle.
#[tauri::command]
pub async fn kb_export_workspace(
    rt: State<'_, AppRuntime>,
    dest_path: String,
    workspace_id: Option<String>,
) -> Result<KbExportResponse, String> {
    let trimmed = dest_path.trim().to_string();
    if trimmed.is_empty() {
        return Err("dest_path must not be empty".to_string());
    }
    let runtime = Arc::clone(rt.inner());
    let dest_buf = PathBuf::from(trimmed);

    let report = tokio::task::spawn_blocking(move || {
        runtime.kb_export_workspace(&dest_buf, workspace_id.as_deref())
    })
    .await
    .map_err(|e| format!("export task join error: {e}"))?
    .map_err(err_str)?;

    Ok(KbExportResponse::from(report))
}

/// Restores `eaa_knowledge.db` from a `.eaa-kb` bundle.
/// Enforces Human-in-the-loop server-side guard: rejects immediately if `!confirmed`.
#[tauri::command]
pub async fn kb_restore_db(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    bundle_path: String,
    confirmed: bool,
) -> Result<KbRestoreResponse, String> {
    // Explicit server-side HITL confirmation guard before touching any DB/filesystem state.
    validate_restore_confirmed(confirmed).map_err(err_str)?;

    let trimmed = bundle_path.trim().to_string();
    if trimmed.is_empty() {
        return Err("bundle_path must not be empty".to_string());
    }
    let runtime = Arc::clone(rt.inner());
    let bundle_buf = PathBuf::from(trimmed);

    let report = tokio::task::spawn_blocking(move || {
        runtime.kb_restore_db(&bundle_buf, confirmed)
    })
    .await
    .map_err(|e| format!("restore task join error: {e}"))?
    .map_err(err_str)?;

    let _ = app.emit(
        KB_INDEXING_UPDATED_EVENT,
        KbIndexingUpdatedEvent {
            workspace_id: None,
            reason: "db_restored".to_string(),
        },
    );

    Ok(KbRestoreResponse::from(report))
}

/// Merges a `.eaa-kb` bundle into `eaa_knowledge.db` with `blake3_hash` deduplication.
#[tauri::command]
pub async fn kb_merge_bundle(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    bundle_path: String,
    target_workspace_id: Option<String>,
) -> Result<KbMergeResponse, String> {
    let trimmed = bundle_path.trim().to_string();
    if trimmed.is_empty() {
        return Err("bundle_path must not be empty".to_string());
    }
    let runtime = Arc::clone(rt.inner());
    let bundle_buf = PathBuf::from(trimmed);

    let report = tokio::task::spawn_blocking(move || {
        runtime.kb_merge_bundle(&bundle_buf, target_workspace_id.as_deref())
    })
    .await
    .map_err(|e| format!("merge task join error: {e}"))?
    .map_err(err_str)?;

    let _ = app.emit(
        KB_INDEXING_UPDATED_EVENT,
        KbIndexingUpdatedEvent {
            workspace_id: None,
            reason: "bundle_merged".to_string(),
        },
    );

    Ok(KbMergeResponse::from(report))
}

/// Promotes an ephemeral web research document (`source_type = 'web_research'`)
/// into a permanent Knowledge Base workspace (`expires_at = NULL`) and notifies listeners.
#[tauri::command]
pub async fn kb_save_research_source(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    doc_id: String,
    target_workspace_id: Option<String>,
) -> Result<bool, String> {
    let trimmed_doc_id = doc_id.trim().to_string();
    if trimmed_doc_id.is_empty() {
        return Err("doc_id must not be empty".to_string());
    }

    let trimmed_ws = target_workspace_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let runtime = Arc::clone(rt.inner());
    let doc_for_task = trimmed_doc_id.clone();
    let ws_for_task = trimmed_ws.clone();
    let promoted = tokio::task::spawn_blocking(move || {
        runtime
            .save_research_source(&doc_for_task, ws_for_task.as_deref())
            .map_err(err_str)
    })
    .await
    .map_err(|e| format!("save research source join error: {e}"))??;

    if promoted {
        let effective_ws = trimmed_ws.unwrap_or_else(|| DEFAULT_WORKSPACE_ID.to_string());
        let _ = app.emit(
            KB_INDEXING_UPDATED_EVENT,
            KbIndexingUpdatedEvent {
                workspace_id: Some(effective_ws),
                reason: "research_source_saved".to_string(),
            },
        );
    }

    Ok(promoted)
}

/// Purges expired ephemeral web research documents from `eaa_knowledge.db`.
#[tauri::command]
pub async fn kb_purge_expired_research(rt: State<'_, AppRuntime>) -> Result<usize, String> {
    let runtime = Arc::clone(rt.inner());
    tokio::task::spawn_blocking(move || runtime.purge_expired_research_sources().map_err(err_str))
        .await
        .map_err(|e| format!("purge expired research join error: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_runtime::AgentRuntime;
    use tempfile::TempDir;

    #[test]
    fn restore_guard_rejects_unconfirmed() {
        let res = validate_restore_confirmed(false);
        assert!(res.is_err());
        let ok = validate_restore_confirmed(true);
        assert!(ok.is_ok());
    }

    #[test]
    fn persist_watch_folder_in_config_persists_without_duplicates() {
        let dir = TempDir::new().expect("tempdir");
        let rt = AgentRuntime::open(Some(dir.path().to_path_buf())).expect("open runtime");
        let folder = dir.path().join("watch-docs").to_string_lossy().to_string();

        persist_watch_folder_in_config(&rt, &folder).expect("first persist");
        persist_watch_folder_in_config(&rt, &folder).expect("second persist");

        let cfg = rt.config_snapshot();
        let count = cfg
            .setup
            .knowledge_dirs
            .iter()
            .filter(|d| d.as_str() == folder.as_str())
            .count();
        assert_eq!(count, 1);
    }

    #[test]
    fn persist_watch_folder_in_config_propagates_config_write_error() {
        let dir = TempDir::new().expect("tempdir");
        let rt = AgentRuntime::open(Some(dir.path().to_path_buf())).expect("open runtime");
        let config_path = rt.paths().config_path.clone();
        if config_path.is_file() {
            std::fs::remove_file(&config_path).expect("remove config file");
        }
        // Replacing config.toml with a directory forces save_config to fail.
        std::fs::create_dir_all(&config_path).expect("create blocking dir at config_path");

        let err = persist_watch_folder_in_config(&rt, "D:/fake/watch-folder")
            .expect_err("config persistence error must propagate");
        assert!(
            err.contains("failed to persist watched folder in config:"),
            "unexpected error message: {err}"
        );
    }

    #[test]
    fn kb_get_health_inner_returns_ok_and_propagates_db_errors() {
        let dir = TempDir::new().expect("tempdir");
        let rt = AgentRuntime::open(Some(dir.path().to_path_buf())).expect("open runtime");

        let health = kb_get_health_inner(&rt).expect("initial health should succeed");
        assert!(health.healthy);

        rt.knowledge_store()
            .with_conn(|conn| {
                conn.execute_batch("PRAGMA foreign_keys = OFF; DROP TABLE documents;")?;
                Ok(())
            })
            .expect("drop documents table");

        let err = kb_get_health_inner(&rt).expect_err("corrupted schema must return Err");
        assert!(
            err.contains("failed to load knowledge base health:"),
            "unexpected error message: {err}"
        );
    }
}
