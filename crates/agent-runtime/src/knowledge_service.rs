use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use agent_knowledge::{
    BackupMode, BackupReport, ChunkRecord, DocumentRecord, DocumentSourceKind, ExportReport,
    IndexingQueueItem, IngestOutcome, KbHealthReport, KbRepairReport, KnowledgeStore, MergeReport,
    RestoreReport, WorkspaceRecord,
};
use anyhow::{Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};

pub const KB_INDEXING_UPDATED_EVENT: &str = "kb-indexing-updated";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KbWorkspaceProgressDto {
    pub id: String,
    pub name: String,
    pub root_path: Option<String>,
    pub description: String,
    pub created_at: String,
    pub updated_at: String,
    pub total_docs: usize,
    pub total_chunks: usize,
    pub indexed: usize,
    pub pending_cli: usize,
    pub indexing: usize,
    pub failed: usize,
    pub stale: usize,
    pub missing_cli_apps: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KbAddWatchFolderResponse {
    pub workspace: KbWorkspaceProgressDto,
    pub queued_background: bool,
    pub files_discovered: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KbIndexingQueueItemDto {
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

impl From<IndexingQueueItem> for KbIndexingQueueItemDto {
    fn from(item: IndexingQueueItem) -> Self {
        Self {
            id: item.id,
            doc_id: item.doc_id,
            workspace_id: item.workspace_id,
            file_path: item.file_path,
            required_app: item.required_app,
            reason: item.reason,
            status: item.status,
            retry_count: item.retry_count,
            last_error: item.last_error,
            enqueued_at: item.enqueued_at,
            updated_at: item.updated_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KbIndexingProgressDto {
    pub workspace_id: Option<String>,
    pub total_docs: usize,
    pub total_chunks: usize,
    pub indexed: usize,
    pub pending_cli: usize,
    pub indexing: usize,
    pub failed: usize,
    pub stale: usize,
    pub missing_cli_apps: Vec<String>,
    pub pending_queue: Vec<KbIndexingQueueItemDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KbBackupResponse {
    pub path: String,
    pub mode: String,
    pub size_bytes: u64,
    pub blake3_hash: String,
}

impl From<BackupReport> for KbBackupResponse {
    fn from(report: BackupReport) -> Self {
        let mode = match report.mode {
            BackupMode::Live => "live",
            BackupMode::Compacted => "compacted",
        };
        Self {
            path: report.path.to_string_lossy().to_string(),
            mode: mode.to_string(),
            size_bytes: report.size_bytes,
            blake3_hash: report.blake3_hash,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KbExportResponse {
    pub bundle_path: String,
    pub scope: String,
    pub workspace_ids: Vec<String>,
    pub doc_count: usize,
    pub chunk_count: usize,
    pub bundle_size_bytes: u64,
    pub sqlite_blake3: String,
    pub created_at: String,
}

impl From<ExportReport> for KbExportResponse {
    fn from(report: ExportReport) -> Self {
        Self {
            bundle_path: report.bundle_path.to_string_lossy().to_string(),
            scope: report.manifest.scope,
            workspace_ids: report.manifest.workspace_ids,
            doc_count: report.manifest.doc_count,
            chunk_count: report.manifest.chunk_count,
            bundle_size_bytes: report.bundle_size_bytes,
            sqlite_blake3: report.manifest.sqlite_blake3,
            created_at: report.manifest.created_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KbRestoreResponse {
    pub pre_restore_snapshot_path: String,
    pub workspaces_restored: usize,
    pub docs_restored: usize,
    pub chunks_restored: usize,
    pub embedder_mismatch_warning: Option<String>,
}

impl From<RestoreReport> for KbRestoreResponse {
    fn from(report: RestoreReport) -> Self {
        Self {
            pre_restore_snapshot_path: report.pre_restore_snapshot_path.to_string_lossy().to_string(),
            workspaces_restored: report.workspaces_restored,
            docs_restored: report.docs_restored,
            chunks_restored: report.chunks_restored,
            embedder_mismatch_warning: report.embedder_mismatch_warning,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KbMergeResponse {
    pub docs_inserted: usize,
    pub docs_skipped_dedup: usize,
    pub docs_updated: usize,
    pub chunks_inserted: usize,
    pub reembed_queued: usize,
    pub pre_merge_snapshot_path: String,
}

impl From<MergeReport> for KbMergeResponse {
    fn from(report: MergeReport) -> Self {
        Self {
            docs_inserted: report.docs_inserted,
            docs_skipped_dedup: report.docs_skipped_dedup,
            docs_updated: report.docs_updated,
            chunks_inserted: report.chunks_inserted,
            reembed_queued: report.reembed_queued,
            pre_merge_snapshot_path: report.pre_merge_snapshot_path.to_string_lossy().to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KbIndexingUpdatedEvent {
    pub workspace_id: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KbDocumentDto {
    pub id: String,
    pub workspace_id: String,
    pub file_path: String,
    pub rel_path: Option<String>,
    pub file_name: String,
    pub ext: String,
    pub app_source: String,
    pub blake3_hash: String,
    pub size_bytes: i64,
    pub mtime_secs: i64,
    pub tag: String,
    pub index_status: String,
    pub required_app: Option<String>,
    pub error_message: Option<String>,
    pub chunk_count: i64,
    pub indexed_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub source_type: String,
    pub source_url: Option<String>,
    pub domain: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KbDocumentListPageDto {
    pub items: Vec<KbDocumentDto>,
    pub total: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KbChunkDto {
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

impl From<ChunkRecord> for KbChunkDto {
    fn from(c: ChunkRecord) -> Self {
        Self {
            id: c.id,
            chunk_uid: c.chunk_uid,
            doc_id: c.doc_id,
            workspace_id: c.workspace_id,
            chunk_index: c.chunk_index,
            structural_path: c.structural_path,
            heading: c.heading,
            content: c.content,
            token_estimate: c.token_estimate,
            char_count: c.char_count,
            metadata_json: c.metadata_json,
            created_at: c.created_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KbHealthDto {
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

impl From<KbHealthReport> for KbHealthDto {
    fn from(r: KbHealthReport) -> Self {
        Self {
            total_workspaces: r.total_workspaces,
            total_documents: r.total_documents,
            indexed_documents: r.indexed_documents,
            failed_documents: r.failed_documents,
            pending_cli_documents: r.pending_cli_documents,
            total_chunks: r.total_chunks,
            total_vec_rows: r.total_vec_rows,
            total_fts_rows: r.total_fts_rows,
            orphan_vec_rows: r.orphan_vec_rows,
            embedder_id: r.embedder_id,
            embedder_dim: r.embedder_dim,
            healthy: r.healthy,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KbRepairDto {
    pub orphan_vecs_removed: usize,
    pub fts_rebuilt: bool,
    pub doc_counts_reconciled: usize,
}

impl From<KbRepairReport> for KbRepairDto {
    fn from(r: KbRepairReport) -> Self {
        Self {
            orphan_vecs_removed: r.orphan_vecs_removed,
            fts_rebuilt: r.fts_rebuilt,
            doc_counts_reconciled: r.doc_counts_reconciled,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KbAddFileResultDto {
    pub doc_id: String,
    pub status: String,
    pub total_chunks: usize,
    pub embedded_chunks: usize,
    pub reused_chunks: usize,
    pub required_app: Option<String>,
}

type DocExtraCols = (Option<String>, Option<String>, String, String);

/// Maximum number of `id` parameters bound in a single `WHERE id IN (...)` query.
/// Kept well below SQLite's default `SQLITE_MAX_VARIABLE_NUMBER` (999 / 32766).
const ENRICH_DOC_BATCH_SIZE: usize = 500;

/// Enriches a list of [`DocumentRecord`]s into [`KbDocumentDto`]s by fetching
/// `rel_path`, `error_message`, `created_at`, and `updated_at` from `documents`
/// using batched `WHERE id IN (...)` queries instead of N+1 per-row queries.
pub fn enrich_document_dtos(
    store: &KnowledgeStore,
    docs: Vec<DocumentRecord>,
) -> Result<Vec<KbDocumentDto>> {
    if docs.is_empty() {
        return Ok(Vec::new());
    }

    let mut unique_ids: Vec<&str> = Vec::with_capacity(docs.len());
    let mut seen = std::collections::HashSet::with_capacity(docs.len());
    for doc in &docs {
        if seen.insert(doc.id.as_str()) {
            unique_ids.push(doc.id.as_str());
        }
    }

    let extras_map: HashMap<String, DocExtraCols> = store.with_conn(|conn| {
        let mut map = HashMap::with_capacity(unique_ids.len());
        for chunk in unique_ids.chunks(ENRICH_DOC_BATCH_SIZE) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = format!(
                "SELECT id, rel_path, error_message, created_at, updated_at \
                 FROM documents WHERE id IN ({placeholders})"
            );
            let mut stmt = conn.prepare(&sql)?;
            for (idx, id) in chunk.iter().enumerate() {
                stmt.raw_bind_parameter(idx + 1, *id)?;
            }
            let mut rows = stmt.raw_query();
            while let Some(r) = rows.next()? {
                let id: String = r.get(0)?;
                let cols: DocExtraCols = (
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                );
                map.insert(id, cols);
            }
        }
        Ok(map)
    })?;

    Ok(docs
        .into_iter()
        .map(|doc| {
            let (rel_path, error_message, created_at, updated_at) = extras_map
                .get(&doc.id)
                .cloned()
                .unwrap_or_else(|| {
                    let ts = doc.indexed_at.clone().unwrap_or_default();
                    (None, None, ts.clone(), ts)
                });
            KbDocumentDto {
                id: doc.id,
                workspace_id: doc.workspace_id,
                file_path: doc.file_path,
                rel_path,
                file_name: doc.file_name,
                ext: doc.ext,
                app_source: doc.app_source,
                blake3_hash: doc.blake3_hash,
                size_bytes: doc.size_bytes,
                mtime_secs: doc.mtime_secs,
                tag: doc.tag,
                index_status: doc.index_status,
                required_app: doc.required_app,
                error_message,
                chunk_count: doc.chunk_count,
                indexed_at: doc.indexed_at,
                created_at,
                updated_at,
                source_type: doc.source_type,
                source_url: doc.source_url,
                domain: doc.domain,
            }
        })
        .collect())
}

pub fn enrich_document_dto(store: &KnowledgeStore, doc: DocumentRecord) -> Result<KbDocumentDto> {
    let mut items = enrich_document_dtos(store, vec![doc])?;
    items
        .pop()
        .ok_or_else(|| anyhow::anyhow!("failed to enrich document DTO"))
}

pub fn ingest_outcome_to_dto(outcome: IngestOutcome) -> KbAddFileResultDto {
    match outcome {
        IngestOutcome::Indexed {
            doc_id,
            total_chunks,
            embedded_chunks,
            reused_chunks,
        } => KbAddFileResultDto {
            doc_id,
            status: "indexed".to_string(),
            total_chunks,
            embedded_chunks,
            reused_chunks,
            required_app: None,
        },
        IngestOutcome::Unchanged {
            doc_id,
            chunk_count,
        } => KbAddFileResultDto {
            doc_id,
            status: "unchanged".to_string(),
            total_chunks: chunk_count,
            embedded_chunks: 0,
            reused_chunks: chunk_count,
            required_app: None,
        },
        IngestOutcome::QueuedMissingCli {
            doc_id,
            required_app,
        } => KbAddFileResultDto {
            doc_id,
            status: "pending_cli".to_string(),
            total_chunks: 0,
            embedded_chunks: 0,
            reused_chunks: 0,
            required_app: Some(required_app),
        },
        IngestOutcome::UnsupportedExtension { file_path } => KbAddFileResultDto {
            doc_id: file_path,
            status: "unsupported".to_string(),
            total_chunks: 0,
            embedded_chunks: 0,
            reused_chunks: 0,
            required_app: None,
        },
    }
}

/// Computes a deterministic, URL/SQL-safe workspace ID for a watched folder path.
pub fn workspace_id_for_folder(folder_path: &Path) -> String {
    let normalized = folder_path
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    let hash = blake3::hash(normalized.as_bytes()).to_hex();
    let short_hash = &hash[..10];
    let folder_stem = folder_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("workspace");
    let slug: String = folder_stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .chars()
        .take(24)
        .collect();
    if slug.is_empty() {
        format!("ws-{short_hash}")
    } else {
        format!("ws-{slug}-{short_hash}")
    }
}

/// Derives a display name for a watched folder when the caller didn't supply one.
pub fn default_workspace_name_for_folder(folder_path: &Path) -> String {
    folder_path
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| folder_path.to_string_lossy().to_string())
}

/// Counts supported knowledge files recursively under `dir` without failing on unreadable entries.
pub fn count_supported_files(dir: &Path) -> usize {
    if !dir.exists() {
        return 0;
    }
    if dir.is_file() {
        return usize::from(DocumentSourceKind::from_path(dir).is_some());
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            total += count_supported_files(&path);
        } else if DocumentSourceKind::from_path(&path).is_some() {
            total += 1;
        }
    }
    total
}

/// Aggregates per-status counts and missing CLI apps from a slice of [`DocumentRecord`]s.
fn summarize_documents(docs: &[DocumentRecord]) -> (usize, usize, usize, usize, usize, usize, Vec<String>) {
    let mut total_chunks = 0usize;
    let mut indexed = 0usize;
    let mut pending_cli = 0usize;
    let mut indexing = 0usize;
    let mut failed = 0usize;
    let mut stale = 0usize;
    let mut missing_apps = BTreeSet::new();

    for doc in docs {
        total_chunks += usize::try_from(doc.chunk_count).unwrap_or(0);
        match doc.index_status.as_str() {
            "indexed" => indexed += 1,
            "pending_cli" => {
                pending_cli += 1;
                if let Some(app) = doc.required_app.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    missing_apps.insert(app.to_string());
                }
            }
            "indexing" => indexing += 1,
            "failed" => failed += 1,
            "stale" => stale += 1,
            _ => {}
        }
    }

    (
        total_chunks,
        indexed,
        pending_cli,
        indexing,
        failed,
        stale,
        missing_apps.into_iter().collect(),
    )
}

pub fn build_workspace_progress(
    ws: &WorkspaceRecord,
    docs: &[DocumentRecord],
) -> KbWorkspaceProgressDto {
    let (total_chunks, indexed, pending_cli, indexing, failed, stale, missing_cli_apps) =
        summarize_documents(docs);
    KbWorkspaceProgressDto {
        id: ws.id.clone(),
        name: ws.name.clone(),
        root_path: ws.root_path.clone(),
        description: ws.description.clone(),
        created_at: ws.created_at.clone(),
        updated_at: ws.updated_at.clone(),
        total_docs: docs.len(),
        total_chunks,
        indexed,
        pending_cli,
        indexing,
        failed,
        stale,
        missing_cli_apps,
    }
}

pub fn build_indexing_progress(
    workspace_id: Option<String>,
    docs: &[DocumentRecord],
    queue: &[IndexingQueueItem],
) -> KbIndexingProgressDto {
    let (total_chunks, indexed, pending_cli, indexing, failed, stale, mut missing_apps_vec) =
        summarize_documents(docs);
    let mut missing_set: BTreeSet<String> = missing_apps_vec.drain(..).collect();

    let filtered_queue: Vec<KbIndexingQueueItemDto> = queue
        .iter()
        .filter(|q| {
            workspace_id
                .as_deref()
                .map(|ws| q.workspace_id == ws)
                .unwrap_or(true)
        })
        .map(|q| {
            if q.status == "blocked_missing_cli" && !q.required_app.trim().is_empty() {
                missing_set.insert(q.required_app.trim().to_string());
            }
            KbIndexingQueueItemDto::from(q.clone())
        })
        .collect();

    KbIndexingProgressDto {
        workspace_id,
        total_docs: docs.len(),
        total_chunks,
        indexed,
        pending_cli,
        indexing,
        failed,
        stale,
        missing_cli_apps: missing_set.into_iter().collect(),
        pending_queue: filtered_queue,
    }
}

pub fn default_manual_backup_path(backups_dir: &Path) -> PathBuf {
    let ts = Utc::now().format("%Y%m%d_%H%M%S");
    backups_dir.join(format!("manual_backup_{ts}.db"))
}

/// Human-in-the-loop server-side guard for destructive knowledge base restore.
pub fn validate_restore_confirmed(confirmed: bool) -> Result<()> {
    if !confirmed {
        bail!(
            "Restore aborted: explicit user confirmation (`confirmed: true`) is required before overwriting the knowledge database."
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_discovery::AppIndexUpdatedEvent;
    use crate::runtime::AgentRuntime;
    use agent_storage::{InstalledApp, InstalledAppStatus};
    use tempfile::TempDir;

    #[test]
    fn restore_guard_enforces_confirmed_true() {
        assert!(validate_restore_confirmed(false).is_err());
        assert!(validate_restore_confirmed(true).is_ok());
    }

    #[test]
    fn runtime_dual_db_kb_lifecycle_and_citations() {
        let dir = TempDir::new().expect("tempdir");
        let rt = AgentRuntime::open(Some(dir.path().to_path_buf())).expect("open runtime");

        assert!(rt.paths().system_db_path.is_file());
        assert!(rt.paths().knowledge_db_path.is_file());
        assert_ne!(rt.paths().system_db_path, rt.paths().knowledge_db_path);

        // Create a sample folder with a markdown SOP
        let docs_dir = dir.path().join("corp_sops");
        fs::create_dir_all(&docs_dir).expect("create docs dir");
        let sop_path = docs_dir.join("policy_q4.md");
        fs::write(
            &sop_path,
            "# Chính sách phê duyệt\n\n## Quy trình SOP-409\nMọi khoản chi vượt 50 triệu VNĐ phải được Giám đốc Tài chính phê duyệt trước khi giải ngân.\n",
        )
        .expect("write sop");

        let (ws_dto, discovered) = rt
            .kb_ensure_watch_workspace(&docs_dir, Some("Corp SOPs"))
            .expect("ensure watch workspace");
        assert_eq!(discovered, 1);
        assert_eq!(ws_dto.name, "Corp SOPs");

        // Ingest via runtime's shared IngestionWorker
        let tokio_rt = tokio::runtime::Runtime::new().expect("tokio rt");
        let outcomes = tokio_rt
            .block_on(rt.ingestion_worker().ingest_directory(&ws_dto.id, &docs_dir, "SOP"))
            .expect("ingest dir");
        assert_eq!(outcomes.len(), 1);
        assert!(outcomes[0].1.is_ok());

        // List workspaces & indexing progress
        let workspaces = rt.kb_list_workspaces().expect("list workspaces");
        let found_ws = workspaces
            .iter()
            .find(|w| w.id == ws_dto.id)
            .expect("workspace present");
        assert_eq!(found_ws.indexed, 1);
        assert_eq!(found_ws.pending_cli, 0);

        let progress = rt
            .kb_get_indexing_progress(Some(&ws_dto.id))
            .expect("indexing progress");
        assert_eq!(progress.indexed, 1);
        assert!(progress.total_chunks >= 1);

        // Hybrid RRF search returns structured HybridCitationHit
        let hits = rt
            .retrieve_rag_citations("SOP-409 phê duyệt 50 triệu", Some(&ws_dto.id), 5)
            .expect("hybrid search");
        assert!(!hits.is_empty());
        assert_eq!(hits[0].file_name, "policy_q4.md");
        assert!(!hits[0].structural_path.is_empty());
        assert!(hits[0].rrf_score > 0.0);

        // Backup (default path in kb_backups_dir)
        let backup = rt.kb_backup_db(None, true).expect("backup db");
        assert!(backup.path.is_file());
        assert!(backup.size_bytes > 0);

        // Export workspace to .eaa-kb
        let bundle_path = dir.path().join("corp_sops.eaa-kb");
        let exported = rt
            .kb_export_workspace(&bundle_path, Some(&ws_dto.id))
            .expect("export workspace");
        assert!(bundle_path.is_file());
        assert_eq!(exported.manifest.doc_count, 1);

        // Restore MUST reject confirmed = false
        assert!(rt.kb_restore_db(&bundle_path, false).is_err());

        // Remove workspace -> 0 hits
        let removed = rt
            .kb_remove_watch_folder(&ws_dto.id)
            .expect("remove workspace");
        assert!(removed);
        let after_wipe = rt
            .retrieve_rag_citations("SOP-409", None, 5)
            .expect("search after wipe");
        assert!(after_wipe.is_empty());

        // Restore with confirmed = true -> recovers doc + creates pre-restore snapshot
        let restored = rt
            .kb_restore_db(&bundle_path, true)
            .expect("restore confirmed");
        assert!(restored.pre_restore_snapshot_path.is_file());
        assert_eq!(restored.docs_restored, 1);

        let recovered_hits = rt
            .retrieve_rag_citations("SOP-409", Some(&ws_dto.id), 5)
            .expect("search after restore");
        assert!(!recovered_hits.is_empty());

        // Merge same bundle -> blake3_hash dedup skips already-present doc
        let merged = rt
            .kb_merge_bundle(&bundle_path, Some(&ws_dto.id))
            .expect("merge bundle");
        assert_eq!(merged.docs_inserted, 0);
        assert_eq!(merged.docs_skipped_dedup, 1);
    }

    #[test]
    fn app_index_updated_hot_reloads_fast_resolver() {
        let dir = TempDir::new().expect("tempdir");
        let rt = AgentRuntime::open(Some(dir.path().to_path_buf())).expect("open runtime");
        let before = rt.fast_tool_resolver().summary().expect("summary before");
        assert_eq!(before.active_apps, 1);

        // Register an active Craft app in eaa_system.db
        rt.storage()
            .upsert_installed_app(&InstalledApp {
                app_name: "word".to_string(),
                domain: "office".to_string(),
                cli_path: Some("C:/fake/wordcraft-cli.exe".to_string()),
                mcp_endpoint: None,
                version_hash: "v1".to_string(),
                status: InstalledAppStatus::Active,
                batch_transport: "none".to_string(),
                last_indexed_at: Some(Utc::now()),
                metadata_json: Some("{}".to_string()),
            })
            .expect("upsert installed app");

        let ev = AppIndexUpdatedEvent {
            reason: "test_activation".to_string(),
            added_apps: vec!["word".to_string()],
            updated_apps: vec![],
            removed_apps: vec![],
            activated_overrides: 0,
            invalidated_cache_entries: 0,
            affected_domains: vec!["office.document".to_string()],
            timestamp: Utc::now(),
        };
        let tokio_rt = tokio::runtime::Runtime::new().expect("tokio rt");
        tokio_rt.block_on(rt.handle_app_index_updated(&ev));

        let after = rt.fast_tool_resolver().summary().expect("summary after");
        assert_eq!(after.active_apps, before.active_apps + 1);
        assert!(after.generation > before.generation);
    }

    fn synthetic_doc_record(id: &str, indexed_at: Option<&str>) -> DocumentRecord {
        DocumentRecord {
            id: id.to_string(),
            workspace_id: agent_knowledge::DEFAULT_WORKSPACE_ID.to_string(),
            file_path: format!("manual://{id}"),
            file_name: format!("{id}.md"),
            ext: "md".to_string(),
            app_source: "manual".to_string(),
            blake3_hash: "0".repeat(64),
            size_bytes: 16,
            mtime_secs: 0,
            tag: "NOTE".to_string(),
            index_status: "indexed".to_string(),
            required_app: None,
            chunk_count: 1,
            indexed_at: indexed_at.map(str::to_string),
            source_type: "manual_note".to_string(),
            source_url: None,
            domain: None,
            fetched_at: None,
            expires_at: None,
        }
    }

    #[test]
    fn enrich_document_dtos_batch_parity_and_missing_fallback() {
        let dir = TempDir::new().expect("tempdir");
        let rt = AgentRuntime::open(Some(dir.path().to_path_buf())).expect("open runtime");
        let store = rt.knowledge_store();

        // Empty input returns empty Vec without querying.
        assert!(
            enrich_document_dtos(&store, Vec::new())
                .expect("empty enrich")
                .is_empty()
        );

        let note_a = rt
            .kb_add_manual_note(agent_knowledge::ManualKnowledgeInput {
                workspace_id: agent_knowledge::DEFAULT_WORKSPACE_ID.to_string(),
                title: "Note A".to_string(),
                content: "Content A for batch enrichment".to_string(),
                tag: "SOP".to_string(),
                source_kind: "manual_note".to_string(),
            })
            .expect("add note A");
        let note_b = rt
            .kb_add_manual_note(agent_knowledge::ManualKnowledgeInput {
                workspace_id: agent_knowledge::DEFAULT_WORKSPACE_ID.to_string(),
                title: "Note B".to_string(),
                content: "Content B for batch enrichment".to_string(),
                tag: "POLICY".to_string(),
                source_kind: "manual_note".to_string(),
            })
            .expect("add note B");

        // Set explicit extra columns so parity is verifiable against DB values.
        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE documents SET rel_path = ?1, error_message = ?2, created_at = ?3, updated_at = ?4 WHERE id = ?5",
                    [
                        "sub/note_a.md",
                        "warn: partial parse",
                        "2026-01-01T00:00:00Z",
                        "2026-01-02T00:00:00Z",
                        note_a.id.as_str(),
                    ],
                )?;
                conn.execute(
                    "UPDATE documents SET rel_path = ?1, error_message = NULL, created_at = ?2, updated_at = ?3 WHERE id = ?4",
                    [
                        "sub/note_b.md",
                        "2026-02-01T00:00:00Z",
                        "2026-02-02T00:00:00Z",
                        note_b.id.as_str(),
                    ],
                )?;
                Ok(())
            })
            .expect("update extra cols");

        let doc_a = synthetic_doc_record(&note_a.id, Some("2026-01-01T00:00:00Z"));
        let doc_b = synthetic_doc_record(&note_b.id, Some("2026-02-01T00:00:00Z"));
        let doc_missing = synthetic_doc_record("missing-doc-id", Some("2026-03-03T12:00:00Z"));

        // Include a duplicate ID to verify deduplicated IN (...) preserves all output rows & order.
        let enriched = enrich_document_dtos(
            &store,
            vec![doc_a.clone(), doc_missing, doc_b, doc_a],
        )
        .expect("batch enrich");

        assert_eq!(enriched.len(), 4);

        assert_eq!(enriched[0].id, note_a.id);
        assert_eq!(enriched[0].rel_path.as_deref(), Some("sub/note_a.md"));
        assert_eq!(
            enriched[0].error_message.as_deref(),
            Some("warn: partial parse")
        );
        assert_eq!(enriched[0].created_at, "2026-01-01T00:00:00Z");
        assert_eq!(enriched[0].updated_at, "2026-01-02T00:00:00Z");

        assert_eq!(enriched[1].id, "missing-doc-id");
        assert_eq!(enriched[1].rel_path, None);
        assert_eq!(enriched[1].error_message, None);
        assert_eq!(enriched[1].created_at, "2026-03-03T12:00:00Z");
        assert_eq!(enriched[1].updated_at, "2026-03-03T12:00:00Z");

        assert_eq!(enriched[2].id, note_b.id);
        assert_eq!(enriched[2].rel_path.as_deref(), Some("sub/note_b.md"));
        assert_eq!(enriched[2].error_message, None);
        assert_eq!(enriched[2].created_at, "2026-02-01T00:00:00Z");
        assert_eq!(enriched[2].updated_at, "2026-02-02T00:00:00Z");

        assert_eq!(enriched[3].id, note_a.id);
        assert_eq!(enriched[3].rel_path.as_deref(), Some("sub/note_a.md"));
    }

    #[test]
    fn enrich_document_dtos_handles_multi_batch_over_limit() {
        let dir = TempDir::new().expect("tempdir");
        let rt = AgentRuntime::open(Some(dir.path().to_path_buf())).expect("open runtime");
        let store = rt.knowledge_store();

        let first = rt
            .kb_add_manual_note(agent_knowledge::ManualKnowledgeInput {
                workspace_id: agent_knowledge::DEFAULT_WORKSPACE_ID.to_string(),
                title: "First".to_string(),
                content: "First batch doc".to_string(),
                tag: "NOTE".to_string(),
                source_kind: "manual_note".to_string(),
            })
            .expect("add first");
        let last = rt
            .kb_add_manual_note(agent_knowledge::ManualKnowledgeInput {
                workspace_id: agent_knowledge::DEFAULT_WORKSPACE_ID.to_string(),
                title: "Last".to_string(),
                content: "Second batch doc".to_string(),
                tag: "NOTE".to_string(),
                source_kind: "manual_note".to_string(),
            })
            .expect("add last");

        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE documents SET rel_path = 'batch1/first.md' WHERE id = ?1",
                    [first.id.as_str()],
                )?;
                conn.execute(
                    "UPDATE documents SET rel_path = 'batch2/last.md' WHERE id = ?1",
                    [last.id.as_str()],
                )?;
                Ok(())
            })
            .expect("set rel_path");

        let mut docs = Vec::with_capacity(ENRICH_DOC_BATCH_SIZE + 5);
        docs.push(synthetic_doc_record(&first.id, None));
        for i in 0..(ENRICH_DOC_BATCH_SIZE + 3) {
            docs.push(synthetic_doc_record(&format!("filler-{i}"), None));
        }
        docs.push(synthetic_doc_record(&last.id, None));

        let enriched = enrich_document_dtos(&store, docs).expect("multi-batch enrich");
        assert_eq!(enriched.len(), ENRICH_DOC_BATCH_SIZE + 5);
        assert_eq!(enriched[0].rel_path.as_deref(), Some("batch1/first.md"));
        assert_eq!(
            enriched.last().and_then(|d| d.rel_path.as_deref()),
            Some("batch2/last.md")
        );
    }

    #[test]
    fn enrich_document_dtos_propagates_db_errors() {
        let dir = TempDir::new().expect("tempdir");
        let rt = AgentRuntime::open(Some(dir.path().to_path_buf())).expect("open runtime");
        let store = rt.knowledge_store();

        store
            .with_conn(|conn| {
                conn.execute_batch("PRAGMA foreign_keys = OFF; DROP TABLE documents;")?;
                Ok(())
            })
            .expect("drop documents table");

        let err = enrich_document_dtos(
            &store,
            vec![synthetic_doc_record("any-doc", None)],
        )
        .expect_err("DB query error must propagate instead of being swallowed");
        assert!(
            err.to_string().contains("documents"),
            "unexpected error: {err}"
        );
    }
}
