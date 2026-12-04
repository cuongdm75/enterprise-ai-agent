pub mod secrets;

use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use agent_types::{Approval, ApprovalDecision, Job, JobStatus, SnapshotRecord, Step, TaskRecord};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("job not found: {0}")]
    JobNotFound(String),
    #[error("approval not found: {0}")]
    ApprovalNotFound(String),
    #[error("task not found: {0}")]
    TaskNotFound(String),
    #[error("snapshot file missing for hash: {0}")]
    SnapshotBlobMissing(String),
}

pub type Result<T> = std::result::Result<T, StorageError>;

#[derive(Clone)]
pub struct Storage {
    conn: Arc<Mutex<Connection>>,
    snapshots_dir: PathBuf,
}

impl Storage {
    pub fn open(db_path: &Path, snapshots_dir: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::create_dir_all(snapshots_dir)?;

        let conn = Connection::open(db_path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;

        let storage = Self {
            conn: Arc::new(Mutex::new(conn)),
            snapshots_dir: snapshots_dir.to_path_buf(),
        };
        storage.migrate()?;
        Ok(storage)
    }

    pub fn snapshots_dir(&self) -> &Path {
        &self.snapshots_dir
    }

    pub fn with_conn<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Connection) -> Result<T>,
    {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        f(&conn)
    }

    fn migrate(&self) -> Result<()> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS jobs (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                source TEXT NOT NULL,
                flow_id TEXT,
                workspace TEXT NOT NULL,
                input_path TEXT,
                status TEXT NOT NULL,
                tainted INTEGER NOT NULL DEFAULT 0,
                messages_json TEXT NOT NULL,
                active_servers_json TEXT NOT NULL,
                step_count INTEGER NOT NULL DEFAULT 0,
                verify_attempts INTEGER NOT NULL DEFAULT 0,
                token_in INTEGER NOT NULL DEFAULT 0,
                token_out INTEGER NOT NULL DEFAULT 0,
                cost_usd REAL NOT NULL DEFAULT 0.0,
                last_error TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS job_steps (
                id TEXT PRIMARY KEY,
                job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
                step_no INTEGER NOT NULL,
                phase TEXT NOT NULL,
                tool_name TEXT,
                args_json TEXT,
                result_ref TEXT,
                status TEXT NOT NULL,
                latency_ms INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_job_steps_job ON job_steps(job_id, step_no);

            CREATE TABLE IF NOT EXISTS approvals (
                id TEXT PRIMARY KEY,
                job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
                step_id TEXT NOT NULL,
                tool_name TEXT NOT NULL,
                args_json TEXT NOT NULL,
                summary TEXT NOT NULL,
                decision TEXT NOT NULL,
                reviewer_note TEXT,
                created_at TEXT NOT NULL,
                decided_at TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_approvals_job ON approvals(job_id);

            CREATE TABLE IF NOT EXISTS snapshots (
                id TEXT PRIMARY KEY,
                job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
                file_path TEXT NOT NULL,
                existed INTEGER NOT NULL,
                blake3_hash TEXT,
                compressed_size INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_snapshots_job ON snapshots(job_id);

            CREATE TABLE IF NOT EXISTS tasks (
                id TEXT PRIMARY KEY,
                job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
                assignee TEXT NOT NULL,
                title TEXT NOT NULL,
                attachment_paths_json TEXT NOT NULL,
                status TEXT NOT NULL,
                due_at TEXT,
                priority TEXT,
                summary TEXT,
                created_at TEXT
            );

            CREATE TABLE IF NOT EXISTS mail_seen (
                message_id TEXT PRIMARY KEY,
                job_id TEXT NOT NULL,
                seen_at TEXT NOT NULL
            );
            "#,
        )?;

        // Migrate legacy M1 `tasks` table if columns are missing.
        let mut stmt = conn.prepare("PRAGMA table_info(tasks)")?;
        let existing_cols: HashSet<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .filter_map(|r| r.ok())
            .collect();
        drop(stmt);

        if !existing_cols.contains("priority") {
            conn.execute("ALTER TABLE tasks ADD COLUMN priority TEXT", [])?;
        }
        if !existing_cols.contains("summary") {
            conn.execute("ALTER TABLE tasks ADD COLUMN summary TEXT", [])?;
        }
        if !existing_cols.contains("created_at") {
            conn.execute("ALTER TABLE tasks ADD COLUMN created_at TEXT", [])?;
        }

        Ok(())
    }

    pub fn create_job(&self, job: &Job) -> Result<()> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        conn.execute(
            r#"
            INSERT INTO jobs (
                id, title, source, flow_id, workspace, input_path, status, tainted,
                messages_json, active_servers_json, step_count, verify_attempts,
                token_in, token_out, cost_usd, last_error, created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
            "#,
            params![
                job.id,
                job.title,
                job.source,
                job.flow_id,
                job.workspace,
                job.input_path,
                job.status.as_str(),
                if job.tainted { 1 } else { 0 },
                job.messages_json,
                job.active_servers_json,
                job.step_count,
                job.verify_attempts,
                job.token_in,
                job.token_out,
                job.cost_usd,
                job.last_error,
                job.created_at.to_rfc3339(),
                job.updated_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn update_job(&self, job: &Job) -> Result<()> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        let affected = conn.execute(
            r#"
            UPDATE jobs SET
                title = ?2,
                status = ?3,
                tainted = ?4,
                messages_json = ?5,
                active_servers_json = ?6,
                step_count = ?7,
                verify_attempts = ?8,
                token_in = ?9,
                token_out = ?10,
                cost_usd = ?11,
                last_error = ?12,
                updated_at = ?13
            WHERE id = ?1
            "#,
            params![
                job.id,
                job.title,
                job.status.as_str(),
                if job.tainted { 1 } else { 0 },
                job.messages_json,
                job.active_servers_json,
                job.step_count,
                job.verify_attempts,
                job.token_in,
                job.token_out,
                job.cost_usd,
                job.last_error,
                Utc::now().to_rfc3339(),
            ],
        )?;
        if affected == 0 {
            return Err(StorageError::JobNotFound(job.id.clone()));
        }
        Ok(())
    }

    pub fn get_job(&self, job_id: &str) -> Result<Job> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        conn.query_row(
            r#"
            SELECT id, title, source, flow_id, workspace, input_path, status, tainted,
                   messages_json, active_servers_json, step_count, verify_attempts,
                   token_in, token_out, cost_usd, last_error, created_at, updated_at
            FROM jobs WHERE id = ?1
            "#,
            params![job_id],
            row_to_job,
        )
        .optional()?
        .ok_or_else(|| StorageError::JobNotFound(job_id.to_string()))
    }

    pub fn list_jobs(&self) -> Result<Vec<Job>> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        let mut stmt = conn.prepare(
            r#"
            SELECT id, title, source, flow_id, workspace, input_path, status, tainted,
                   messages_json, active_servers_json, step_count, verify_attempts,
                   token_in, token_out, cost_usd, last_error, created_at, updated_at
            FROM jobs ORDER BY created_at DESC
            "#,
        )?;
        let rows = stmt.query_map([], row_to_job)?;
        let mut jobs = Vec::new();
        for row in rows {
            jobs.push(row?);
        }
        Ok(jobs)
    }

    pub fn insert_step(&self, step: &Step) -> Result<()> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        conn.execute(
            r#"
            INSERT INTO job_steps (
                id, job_id, step_no, phase, tool_name, args_json, result_ref, status, latency_ms, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            "#,
            params![
                step.id,
                step.job_id,
                step.step_no,
                step.phase,
                step.tool_name,
                step.args_json,
                step.result_ref,
                step.status,
                step.latency_ms,
                step.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn list_steps(&self, job_id: &str) -> Result<Vec<Step>> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        let mut stmt = conn.prepare(
            r#"
            SELECT id, job_id, step_no, phase, tool_name, args_json, result_ref, status, latency_ms, created_at
            FROM job_steps WHERE job_id = ?1 ORDER BY step_no ASC, rowid ASC
            "#,
        )?;
        let rows = stmt.query_map(params![job_id], |r| {
            let created_str: String = r.get(9)?;
            Ok(Step {
                id: r.get(0)?,
                job_id: r.get(1)?,
                step_no: r.get(2)?,
                phase: r.get(3)?,
                tool_name: r.get(4)?,
                args_json: r.get(5)?,
                result_ref: r.get(6)?,
                status: r.get(7)?,
                latency_ms: r.get(8)?,
                created_at: parse_dt(&created_str),
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn create_approval(&self, approval: &Approval) -> Result<()> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        conn.execute(
            r#"
            INSERT INTO approvals (
                id, job_id, step_id, tool_name, args_json, summary, decision, reviewer_note, created_at, decided_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            "#,
            params![
                approval.id,
                approval.job_id,
                approval.step_id,
                approval.tool_name,
                approval.args_json,
                approval.summary,
                approval.decision.as_str(),
                approval.reviewer_note,
                approval.created_at.to_rfc3339(),
                approval.decided_at.map(|d| d.to_rfc3339()),
            ],
        )?;
        Ok(())
    }

    pub fn get_pending_approval(&self, job_id: &str) -> Result<Option<Approval>> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        conn.query_row(
            r#"
            SELECT id, job_id, step_id, tool_name, args_json, summary, decision, reviewer_note, created_at, decided_at
            FROM approvals WHERE job_id = ?1 AND decision = 'pending'
            ORDER BY created_at DESC LIMIT 1
            "#,
            params![job_id],
            row_to_approval,
        )
        .optional()
        .map_err(StorageError::from)
    }

    pub fn list_approvals(&self, job_id: &str) -> Result<Vec<Approval>> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        let mut stmt = conn.prepare(
            r#"
            SELECT id, job_id, step_id, tool_name, args_json, summary, decision, reviewer_note, created_at, decided_at
            FROM approvals WHERE job_id = ?1 ORDER BY created_at ASC
            "#,
        )?;
        let rows = stmt.query_map(params![job_id], row_to_approval)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn decide_approval(
        &self,
        approval_id: &str,
        decision: ApprovalDecision,
        note: Option<String>,
    ) -> Result<()> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        let affected = conn.execute(
            r#"
            UPDATE approvals SET decision = ?2, reviewer_note = ?3, decided_at = ?4 WHERE id = ?1
            "#,
            params![
                approval_id,
                decision.as_str(),
                note,
                Utc::now().to_rfc3339(),
            ],
        )?;
        if affected == 0 {
            return Err(StorageError::ApprovalNotFound(approval_id.to_string()));
        }
        Ok(())
    }

    pub fn insert_task(&self, task: &TaskRecord) -> Result<()> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        conn.execute(
            r#"
            INSERT INTO tasks (id, job_id, assignee, title, attachment_paths_json, status, due_at, priority, summary, created_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            "#,
            params![
                task.id,
                task.job_id,
                task.assignee,
                task.title,
                task.attachment_paths_json,
                task.status,
                task.due_at.map(|d| d.to_rfc3339()),
                task.priority,
                task.summary,
                task.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn list_tasks(&self, job_id: &str) -> Result<Vec<TaskRecord>> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        let mut stmt = conn.prepare(
            r#"
            SELECT id, job_id, assignee, title, attachment_paths_json, status, due_at, priority, summary, created_at
            FROM tasks WHERE job_id = ?1 ORDER BY rowid ASC
            "#,
        )?;
        let rows = stmt.query_map(params![job_id], row_to_task)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn list_all_tasks(&self) -> Result<Vec<TaskRecord>> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        let mut stmt = conn.prepare(
            r#"
            SELECT id, job_id, assignee, title, attachment_paths_json, status, due_at, priority, summary, created_at
            FROM tasks ORDER BY COALESCE(created_at, '') DESC, rowid DESC
            "#,
        )?;
        let rows = stmt.query_map([], row_to_task)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn update_task_assignee(&self, task_id: &str, assignee: &str) -> Result<()> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        let affected = conn.execute(
            "UPDATE tasks SET assignee = ?2 WHERE id = ?1",
            params![task_id, assignee],
        )?;
        if affected == 0 {
            return Err(StorageError::TaskNotFound(task_id.to_string()));
        }
        Ok(())
    }

    pub fn set_task_status_for_job(
        &self,
        job_id: &str,
        from_status: &str,
        to_status: &str,
    ) -> Result<usize> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        let affected = conn.execute(
            "UPDATE tasks SET status = ?3 WHERE job_id = ?1 AND status = ?2",
            params![job_id, from_status, to_status],
        )?;
        Ok(affected)
    }

    pub fn is_mail_seen(&self, message_id: &str) -> Result<bool> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        let found: Option<String> = conn
            .query_row(
                "SELECT message_id FROM mail_seen WHERE message_id = ?1",
                params![message_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    pub fn mark_mail_seen(&self, message_id: &str, job_id: &str) -> Result<()> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        conn.execute(
            "INSERT OR IGNORE INTO mail_seen (message_id, job_id, seen_at) VALUES (?1, ?2, ?3)",
            params![message_id, job_id, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    /// Snapshot `file_path` prior to modification for `job_id`.
    /// Canonicalizes existing paths or normalizes non-existent paths to an absolute path.
    pub fn snapshot_file(&self, job_id: &str, file_path: &Path) -> Result<SnapshotRecord> {
        let canonical = normalize_absolute_path(file_path)?;
        let canonical_str = canonical.to_string_lossy().to_string();

        let (existed, blake3_hash, compressed_size) = if canonical.exists() {
            let bytes = fs::read(&canonical)?;
            let hash = blake3::hash(&bytes).to_hex().to_string();
            let blob_path = self.snapshots_dir.join(format!("{hash}.zst"));
            let compressed = zstd::encode_all(bytes.as_slice(), 3)?;
            let csize = compressed.len() as i64;
            if !blob_path.exists() {
                fs::write(&blob_path, &compressed)?;
            }
            (true, Some(hash), csize)
        } else {
            (false, None, 0)
        };

        let rec = SnapshotRecord {
            id: Uuid::new_v4().to_string(),
            job_id: job_id.to_string(),
            file_path: canonical_str,
            existed,
            blake3_hash,
            compressed_size,
            created_at: Utc::now(),
        };

        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        conn.execute(
            r#"
            INSERT INTO snapshots (id, job_id, file_path, existed, blake3_hash, compressed_size, created_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
            "#,
            params![
                rec.id,
                rec.job_id,
                rec.file_path,
                if rec.existed { 1 } else { 0 },
                rec.blake3_hash,
                rec.compressed_size,
                rec.created_at.to_rfc3339(),
            ],
        )?;
        Ok(rec)
    }

    pub fn list_snapshots(&self, job_id: &str) -> Result<Vec<SnapshotRecord>> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        let mut stmt = conn.prepare(
            r#"
            SELECT id, job_id, file_path, existed, blake3_hash, compressed_size, created_at
            FROM snapshots WHERE job_id = ?1 ORDER BY rowid DESC
            "#,
        )?;
        let rows = stmt.query_map(params![job_id], |r| {
            let existed_int: i64 = r.get(3)?;
            let created_str: String = r.get(6)?;
            Ok(SnapshotRecord {
                id: r.get(0)?,
                job_id: r.get(1)?,
                file_path: r.get(2)?,
                existed: existed_int != 0,
                blake3_hash: r.get(4)?,
                compressed_size: r.get(5)?,
                created_at: parse_dt(&created_str),
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Restore all files touched by `job_id` in reverse order of snapshot creation,
    /// returning each file to its original byte state (or deleting newly created files).
    pub fn restore_job(&self, job_id: &str) -> Result<Vec<String>> {
        let _ = self.get_job(job_id)?;
        let snaps = self.list_snapshots(job_id)?;
        let mut restored = Vec::new();

        for snap in snaps {
            let target = PathBuf::from(&snap.file_path);
            if snap.existed {
                let hash = snap
                    .blake3_hash
                    .ok_or_else(|| StorageError::SnapshotBlobMissing("<none>".to_string()))?;
                let blob_path = self.snapshots_dir.join(format!("{hash}.zst"));
                if !blob_path.exists() {
                    return Err(StorageError::SnapshotBlobMissing(hash));
                }
                let compressed = fs::read(&blob_path)?;
                let raw = zstd::decode_all(compressed.as_slice())?;
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(&target, &raw)?;
            } else if target.exists() {
                fs::remove_file(&target)?;
            }
            restored.push(snap.file_path);
        }

        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        conn.execute(
            "UPDATE jobs SET status = ?2, updated_at = ?3 WHERE id = ?1",
            params![
                job_id,
                JobStatus::RolledBack.as_str(),
                Utc::now().to_rfc3339()
            ],
        )?;
        Ok(restored)
    }
}

pub fn normalize_absolute_path(path: &Path) -> std::io::Result<PathBuf> {
    if path.exists() {
        return dunce::canonicalize(path);
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };

    // Walk up until an existing ancestor is found, canonicalize it, then append remaining parts.
    let mut missing_parts = Vec::new();
    let mut cur = abs.as_path();
    while !cur.exists() {
        if let Some(name) = cur.file_name() {
            missing_parts.push(name.to_os_string());
        } else {
            break;
        }
        match cur.parent() {
            Some(p) => cur = p,
            None => break,
        }
    }

    let mut base = if cur.exists() {
        dunce::canonicalize(cur)?
    } else {
        clean_lexical(&abs)
    };
    for part in missing_parts.into_iter().rev() {
        base.push(part);
    }
    Ok(clean_lexical(&base))
}

fn clean_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn parse_dt(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

fn row_to_job(r: &rusqlite::Row<'_>) -> rusqlite::Result<Job> {
    let status_str: String = r.get(6)?;
    let tainted_int: i64 = r.get(7)?;
    let created_str: String = r.get(16)?;
    let updated_str: String = r.get(17)?;
    Ok(Job {
        id: r.get(0)?,
        title: r.get(1)?,
        source: r.get(2)?,
        flow_id: r.get(3)?,
        workspace: r.get(4)?,
        input_path: r.get(5)?,
        status: JobStatus::parse(&status_str).unwrap_or(JobStatus::Failed),
        tainted: tainted_int != 0,
        messages_json: r.get(8)?,
        active_servers_json: r.get(9)?,
        step_count: r.get(10)?,
        verify_attempts: r.get(11)?,
        token_in: r.get(12)?,
        token_out: r.get(13)?,
        cost_usd: r.get(14)?,
        last_error: r.get(15)?,
        created_at: parse_dt(&created_str),
        updated_at: parse_dt(&updated_str),
    })
}

fn row_to_approval(r: &rusqlite::Row<'_>) -> rusqlite::Result<Approval> {
    let dec_str: String = r.get(6)?;
    let created_str: String = r.get(8)?;
    let decided_str: Option<String> = r.get(9)?;
    Ok(Approval {
        id: r.get(0)?,
        job_id: r.get(1)?,
        step_id: r.get(2)?,
        tool_name: r.get(3)?,
        args_json: r.get(4)?,
        summary: r.get(5)?,
        decision: ApprovalDecision::parse(&dec_str).unwrap_or(ApprovalDecision::Pending),
        reviewer_note: r.get(7)?,
        created_at: parse_dt(&created_str),
        decided_at: decided_str.as_deref().map(parse_dt),
    })
}

fn row_to_task(r: &rusqlite::Row<'_>) -> rusqlite::Result<TaskRecord> {
    let due_str: Option<String> = r.get(6)?;
    let created_str: Option<String> = r.get(9)?;
    Ok(TaskRecord {
        id: r.get(0)?,
        job_id: r.get(1)?,
        assignee: r.get(2)?,
        title: r.get(3)?,
        attachment_paths_json: r.get(4)?,
        status: r.get(5)?,
        due_at: due_str.as_deref().and_then(|s| {
            DateTime::parse_from_rfc3339(s)
                .ok()
                .map(|d| d.with_timezone(&Utc))
        }),
        priority: r.get(7)?,
        summary: r.get(8)?,
        created_at: created_str
            .as_deref()
            .map(parse_dt)
            .unwrap_or_else(Utc::now),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sample_job(id: &str, ws: &Path) -> Job {
        let now = Utc::now();
        Job {
            id: id.to_string(),
            title: "Test job".to_string(),
            source: "cli".to_string(),
            flow_id: Some("pdf-grid-word".to_string()),
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            status: JobStatus::Queued,
            tainted: false,
            messages_json: "[]".to_string(),
            active_servers_json: "[]".to_string(),
            step_count: 0,
            verify_attempts: 0,
            token_in: 0,
            token_out: 0,
            cost_usd: 0.0,
            last_error: None,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn snapshot_modify_and_rollback_exact_bytes() {
        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("state.db"), &tmp.path().join("snapshots")).unwrap();
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();

        let job = sample_job("job-1", &ws);
        storage.create_job(&job).unwrap();

        let existing = ws.join("report.md");
        let original_bytes = b"Original report content\r\nLine 2\x00binary";
        fs::write(&existing, original_bytes).unwrap();

        let new_file = ws.join("created.csv");
        assert!(!new_file.exists());

        storage.snapshot_file("job-1", &existing).unwrap();
        storage.snapshot_file("job-1", &new_file).unwrap();

        // Simulate edits across multiple writes
        fs::write(&existing, b"Modified first").unwrap();
        storage.snapshot_file("job-1", &existing).unwrap();
        fs::write(&existing, b"Modified second").unwrap();
        fs::write(&new_file, b"col1,col2\n1,2\n").unwrap();

        storage.restore_job("job-1").unwrap();

        assert_eq!(fs::read(&existing).unwrap(), original_bytes);
        assert!(!new_file.exists());
        assert_eq!(
            storage.get_job("job-1").unwrap().status,
            JobStatus::RolledBack
        );
    }

    #[test]
    fn migrates_legacy_tasks_table_and_tracks_mail_seen() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("legacy.db");
        let snaps = tmp.path().join("snaps");
        fs::create_dir_all(&snaps).unwrap();

        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                r#"
                CREATE TABLE jobs (
                    id TEXT PRIMARY KEY,
                    title TEXT NOT NULL,
                    source TEXT NOT NULL,
                    flow_id TEXT,
                    workspace TEXT NOT NULL,
                    input_path TEXT,
                    status TEXT NOT NULL,
                    tainted INTEGER NOT NULL DEFAULT 0,
                    messages_json TEXT NOT NULL,
                    active_servers_json TEXT NOT NULL,
                    step_count INTEGER NOT NULL DEFAULT 0,
                    verify_attempts INTEGER NOT NULL DEFAULT 0,
                    token_in INTEGER NOT NULL DEFAULT 0,
                    token_out INTEGER NOT NULL DEFAULT 0,
                    cost_usd REAL NOT NULL DEFAULT 0.0,
                    last_error TEXT,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                CREATE TABLE tasks (
                    id TEXT PRIMARY KEY,
                    job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
                    assignee TEXT NOT NULL,
                    title TEXT NOT NULL,
                    attachment_paths_json TEXT NOT NULL,
                    status TEXT NOT NULL,
                    due_at TEXT
                );
                "#,
            )
            .unwrap();
        }

        let storage = Storage::open(&db_path, &snaps).unwrap();
        let job = sample_job("job-mig", tmp.path());
        storage.create_job(&job).unwrap();

        let task = TaskRecord {
            id: "task-1".to_string(),
            job_id: "job-mig".to_string(),
            assignee: "Phòng Kinh doanh".to_string(),
            title: "Báo giá".to_string(),
            attachment_paths_json: "[]".to_string(),
            status: "proposed".to_string(),
            due_at: None,
            priority: Some("high".to_string()),
            summary: Some("Xử lý báo giá".to_string()),
            created_at: Utc::now(),
        };
        storage.insert_task(&task).unwrap();
        let tasks = storage.list_tasks("job-mig").unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].priority.as_deref(), Some("high"));

        assert!(!storage.is_mail_seen("msg-1").unwrap());
        storage.mark_mail_seen("msg-1", "job-mig").unwrap();
        assert!(storage.is_mail_seen("msg-1").unwrap());
    }
}
