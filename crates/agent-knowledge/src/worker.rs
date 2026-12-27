//! Bounded background ingestion worker (`IngestionWorker`) with `tokio::sync::Semaphore`
//! concurrency and optional rate-limiting so document extraction & embedding never starve
//! the main/UI thread.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinHandle;

use crate::ingestor::{CraftDocumentIngestor, DocumentSourceKind, DrainReport, IngestOutcome};
use crate::{KnowledgeError, Result};

/// Configuration for [`IngestionWorker`].
#[derive(Debug, Clone)]
pub struct IngestionWorkerConfig {
    /// Maximum number of concurrent ingestion jobs (semaphore permits).
    pub max_concurrent_jobs: usize,
    /// Optional inter-job rate-limit delay after acquiring a permit.
    pub rate_limit_delay: Option<Duration>,
}

impl Default for IngestionWorkerConfig {
    fn default() -> Self {
        Self {
            max_concurrent_jobs: 2,
            rate_limit_delay: None,
        }
    }
}

/// A single file ingestion request submitted to [`IngestionWorker`].
#[derive(Debug, Clone)]
pub struct IngestionJob {
    pub workspace_id: String,
    pub file_path: PathBuf,
    pub tag: String,
}

impl IngestionJob {
    pub fn new(
        workspace_id: impl Into<String>,
        file_path: impl Into<PathBuf>,
        tag: impl Into<String>,
    ) -> Self {
        Self {
            workspace_id: workspace_id.into(),
            file_path: file_path.into(),
            tag: tag.into(),
        }
    }
}

/// Handle to send background jobs to a spawned [`IngestionWorker`] loop.
#[derive(Clone)]
pub struct IngestionHandle {
    tx: mpsc::Sender<IngestionJob>,
}

impl IngestionHandle {
    pub async fn enqueue(&self, job: IngestionJob) -> Result<()> {
        self.tx
            .send(job)
            .await
            .map_err(|_| KnowledgeError::CliExecution("ingestion worker channel closed".to_string()))
    }

    pub fn try_enqueue(&self, job: IngestionJob) -> Result<()> {
        self.tx
            .try_send(job)
            .map_err(|e| KnowledgeError::CliExecution(format!("ingestion worker queue full/closed: {e}")))
    }
}

/// Bounded asynchronous ingestion worker powered by [`tokio::sync::Semaphore`].
#[derive(Clone)]
pub struct IngestionWorker {
    ingestor: Arc<CraftDocumentIngestor>,
    semaphore: Arc<Semaphore>,
    rate_limit_delay: Option<Duration>,
}

impl IngestionWorker {
    pub fn new(ingestor: Arc<CraftDocumentIngestor>, config: IngestionWorkerConfig) -> Self {
        let permits = config.max_concurrent_jobs.max(1);
        Self {
            ingestor,
            semaphore: Arc::new(Semaphore::new(permits)),
            rate_limit_delay: config.rate_limit_delay,
        }
    }

    pub fn ingestor(&self) -> &Arc<CraftDocumentIngestor> {
        &self.ingestor
    }

    pub fn available_permits(&self) -> usize {
        self.semaphore.available_permits()
    }

    /// Runs a single [`IngestionJob`] under the bounded semaphore.
    pub async fn run_job(&self, job: IngestionJob) -> Result<IngestOutcome> {
        let _permit = self
            .semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| KnowledgeError::CliExecution("ingestion semaphore closed".to_string()))?;

        if let Some(delay) = self.rate_limit_delay
            && !delay.is_zero()
        {
            tokio::time::sleep(delay).await;
        }

        self.ingestor
            .ingest_file(&job.workspace_id, &job.file_path, &job.tag)
            .await
    }

    /// Forces re-extraction and re-indexing of `file_path` even if its `blake3_hash` is unchanged.
    pub async fn reindex_file(
        &self,
        workspace_id: &str,
        file_path: &Path,
        tag: &str,
    ) -> Result<IngestOutcome> {
        let _permit = self
            .semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| KnowledgeError::CliExecution("ingestion semaphore closed".to_string()))?;

        if let Some(delay) = self.rate_limit_delay
            && !delay.is_zero()
        {
            tokio::time::sleep(delay).await;
        }

        self.ingestor
            .ingest_file_with_options(workspace_id, file_path, tag, true)
            .await
    }

    /// Retries all documents in `workspace_id` currently marked `index_status = 'failed'`.
    pub async fn retry_failed_in_workspace(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<(PathBuf, Result<IngestOutcome>)>> {
        let failed_docs: Vec<(String, String)> = self.ingestor.store().with_conn(|conn| {
            use rusqlite::params;
            let mut stmt = conn.prepare(
                "SELECT file_path, tag FROM documents WHERE workspace_id = ?1 AND index_status = 'failed' ORDER BY file_path ASC",
            )?;
            let rows = stmt.query_map(params![workspace_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })?;

        let mut handles = Vec::with_capacity(failed_docs.len());
        for (fp, tag) in failed_docs {
            let path = PathBuf::from(&fp);
            let ws = workspace_id.to_string();
            let worker = self.clone();
            let handle = tokio::spawn(async move {
                worker.reindex_file(&ws, Path::new(&fp), &tag).await
            });
            handles.push((path, handle));
        }

        let mut results = Vec::with_capacity(handles.len());
        for (path, handle) in handles {
            let outcome = match handle.await {
                Ok(res) => res,
                Err(join_err) => Err(KnowledgeError::CliExecution(format!(
                    "retry task failed: {join_err}"
                ))),
            };
            results.push((path, outcome));
        }
        Ok(results)
    }

    /// Spawns a single [`IngestionJob`] onto the Tokio runtime off the caller's thread.
    pub fn submit_file(&self, job: IngestionJob) -> JoinHandle<Result<IngestOutcome>> {
        let worker = self.clone();
        tokio::spawn(async move { worker.run_job(job).await })
    }

    /// Runs a batch of [`IngestionJob`]s concurrently, strictly bounded by the semaphore.
    pub async fn ingest_batch(
        &self,
        jobs: Vec<IngestionJob>,
    ) -> Vec<(PathBuf, Result<IngestOutcome>)> {
        let mut handles = Vec::with_capacity(jobs.len());
        for job in jobs {
            let path = job.file_path.clone();
            let handle = self.submit_file(job);
            handles.push((path, handle));
        }

        let mut results = Vec::with_capacity(handles.len());
        for (path, handle) in handles {
            let outcome = match handle.await {
                Ok(res) => res,
                Err(join_err) => Err(KnowledgeError::CliExecution(format!(
                    "worker task failed: {join_err}"
                ))),
            };
            results.push((path, outcome));
        }
        results
    }

    /// Recursively discovers all supported files (Office, PDF, Markdown, CSV/TSV, TXT) in `dir`
    /// and ingests them concurrently under the semaphore.
    pub async fn ingest_directory(
        &self,
        workspace_id: &str,
        dir: &Path,
        tag: &str,
    ) -> Result<Vec<(PathBuf, Result<IngestOutcome>)>> {
        let dir_owned = dir.to_path_buf();
        let files = tokio::task::spawn_blocking(move || {
            let mut collected = Vec::new();
            collect_supported_files(&dir_owned, &mut collected)?;
            Ok::<_, std::io::Error>(collected)
        })
        .await
        .map_err(|e| KnowledgeError::CliExecution(format!("dir scan join error: {e}")))??;

        let jobs: Vec<IngestionJob> = files
            .into_iter()
            .map(|p| IngestionJob::new(workspace_id, p, tag))
            .collect();
        Ok(self.ingest_batch(jobs).await)
    }

    /// Drains all `pending_cli` / queued documents for `app_name` concurrently via
    /// [`Self::ingest_batch`] under the worker's bounded semaphore.
    pub async fn drain_pending_for_app(&self, app_name: &str) -> Result<DrainReport> {
        let mut report = DrainReport {
            app_name: app_name.to_string(),
            ..Default::default()
        };

        let pending = self.ingestor.store().list_pending_queue(Some(app_name))?;
        let active_items: Vec<_> = pending
            .into_iter()
            .filter(|item| item.status == "blocked_missing_cli" || item.status == "pending")
            .collect();

        if active_items.is_empty() {
            return Ok(report);
        }

        let mut jobs = Vec::with_capacity(active_items.len());
        for item in &active_items {
            let doc_tag: String = self.ingestor.store().with_conn(|conn| {
                use rusqlite::{OptionalExtension, params};
                let t: Option<String> = conn
                    .query_row(
                        "SELECT tag FROM documents WHERE workspace_id = ?1 AND file_path = ?2",
                        params![&item.workspace_id, &item.file_path],
                        |r| r.get(0),
                    )
                    .optional()?;
                Ok(t.unwrap_or_else(|| "SOP".to_string()))
            })?;
            jobs.push(IngestionJob::new(&item.workspace_id, &item.file_path, doc_tag));
        }

        report.attempted = active_items.len();
        let outcomes = self.ingest_batch(jobs).await;

        for (item, (_, res)) in active_items.into_iter().zip(outcomes.into_iter()) {
            match res {
                Ok(IngestOutcome::Indexed { .. }) => {
                    report.indexed += 1;
                }
                Ok(IngestOutcome::Unchanged { .. }) => {
                    let _ = self
                        .ingestor
                        .remove_queue_entry(&item.workspace_id, &item.file_path);
                    report.unchanged += 1;
                }
                Ok(IngestOutcome::QueuedMissingCli { .. }) => {
                    report.still_blocked += 1;
                }
                Ok(IngestOutcome::UnsupportedExtension { .. }) => {
                    let _ = self
                        .ingestor
                        .remove_queue_entry(&item.workspace_id, &item.file_path);
                }
                Err(err) => {
                    report.failed += 1;
                    let _ = self
                        .ingestor
                        .mark_queue_failed(item.id, &err.to_string());
                }
            }
        }

        Ok(report)
    }

    /// Spawns a persistent background worker loop consuming jobs from a bounded `mpsc` channel.
    ///
    /// Acquires the semaphore permit **before** spawning each task so in-flight task count is
    /// strictly bounded to `max_concurrent_jobs` and backpressure propagates to senders.
    pub fn spawn_background_channel(
        &self,
        channel_capacity: usize,
    ) -> (IngestionHandle, JoinHandle<()>) {
        let (tx, mut rx) = mpsc::channel::<IngestionJob>(channel_capacity.max(1));
        let worker = self.clone();
        let loop_handle = tokio::spawn(async move {
            while let Some(job) = rx.recv().await {
                let Ok(permit) = worker.semaphore.clone().acquire_owned().await else {
                    break;
                };
                let w = worker.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    if let Some(delay) = w.rate_limit_delay
                        && !delay.is_zero()
                    {
                        tokio::time::sleep(delay).await;
                    }
                    if let Err(err) = w
                        .ingestor
                        .ingest_file(&job.workspace_id, &job.file_path, &job.tag)
                        .await
                    {
                        tracing::warn!(
                            file = %job.file_path.display(),
                            workspace = %job.workspace_id,
                            error = %err,
                            "background ingestion job failed"
                        );
                    }
                });
            }
        });
        (IngestionHandle { tx }, loop_handle)
    }
}

fn collect_supported_files(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    if dir.is_file() {
        if DocumentSourceKind::from_path(dir).is_some() {
            out.push(dir.to_path_buf());
        }
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_supported_files(&path, out)?;
        } else if DocumentSourceKind::from_path(&path).is_some() {
            out.push(path);
        }
    }
    Ok(())
}
