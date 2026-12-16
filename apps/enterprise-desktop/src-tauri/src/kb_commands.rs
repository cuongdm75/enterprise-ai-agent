use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_knowledge::{DEFAULT_WORKSPACE_ID, HybridCitationHit};
use agent_runtime::{
    KB_INDEXING_UPDATED_EVENT, KbAddWatchFolderResponse, KbBackupResponse, KbExportResponse,
    KbIndexingProgressDto, KbIndexingUpdatedEvent, KbMergeResponse, KbRestoreResponse,
    KbWorkspaceProgressDto, validate_restore_confirmed,
};
use tauri::{AppHandle, Emitter, State};

use crate::commands::{AppRuntime, err_str};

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
        let _ = runtime_prep.update_config(|cfg| {
            if !cfg.setup.knowledge_dirs.contains(&persist_dir) {
                cfg.setup.knowledge_dirs.push(persist_dir.clone());
            }
        });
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
) -> Result<Vec<HybridCitationHit>, String> {
    let runtime = Arc::clone(rt.inner());
    tokio::task::spawn_blocking(move || {
        runtime
            .retrieve_rag_citations(&query, workspace_id.as_deref(), top_k.unwrap_or(10))
            .map_err(err_str)
    })
    .await
    .map_err(|e| format!("hybrid search join error: {e}"))?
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

    #[test]
    fn restore_guard_rejects_unconfirmed() {
        let res = validate_restore_confirmed(false);
        assert!(res.is_err());
        let ok = validate_restore_confirmed(true);
        assert!(ok.is_ok());
    }
}
