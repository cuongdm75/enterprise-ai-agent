use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Result, Storage, parse_dt};

const CHECKPOINT_COLS: &str = "id, task_id, workspace_id, doc_ids_json, step_index, plan_json, \
    active_session_tools_json, temp_files_json, handoff_state_json, status, created_at, updated_at";

fn default_empty_json_array() -> String {
    "[]".to_string()
}

/// Structured multi-step plan persisted inside a task checkpoint's `plan_json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecutionPlan {
    pub task_summary: String,
    pub steps: Vec<String>,
    pub target_domains: Vec<String>,
}

/// Persisted checkpoint row in SQLite (`checkpoints`, with `task_checkpoints` compatibility view).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskCheckpoint {
    pub id: i64,
    pub task_id: String,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default = "default_empty_json_array")]
    pub doc_ids_json: String,
    pub step_index: i64,
    pub plan_json: Option<String>,
    pub active_session_tools_json: String,
    pub temp_files_json: String,
    pub handoff_state_json: Option<String>,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl TaskCheckpoint {
    /// Deserializes `doc_ids_json` into a list of knowledge document IDs.
    pub fn parse_doc_ids(&self) -> Result<Vec<String>> {
        Ok(serde_json::from_str(&self.doc_ids_json)?)
    }

    /// Deserializes `plan_json` into an [`ExecutionPlan`] if present.
    pub fn parse_plan(&self) -> Result<Option<ExecutionPlan>> {
        self.plan_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(Into::into)
    }

    /// Deserializes `active_session_tools_json` into a list of tool names.
    pub fn parse_active_session_tools(&self) -> Result<Vec<String>> {
        Ok(serde_json::from_str(&self.active_session_tools_json)?)
    }

    /// Deserializes `temp_files_json` into a list of temporary file paths.
    pub fn parse_temp_files(&self) -> Result<Vec<String>> {
        Ok(serde_json::from_str(&self.temp_files_json)?)
    }

    /// Deserializes `handoff_state_json` into a JSON [`Value`] if present.
    pub fn parse_handoff_state(&self) -> Result<Option<Value>> {
        self.handoff_state_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(Into::into)
    }
}

/// Input payload for saving a new checkpoint row in `checkpoints`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NewTaskCheckpoint {
    pub task_id: String,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default = "default_empty_json_array")]
    pub doc_ids_json: String,
    pub step_index: i64,
    pub plan_json: Option<String>,
    pub active_session_tools_json: String,
    pub temp_files_json: String,
    pub handoff_state_json: Option<String>,
    pub status: String,
}

impl NewTaskCheckpoint {
    /// Creates a new checkpoint payload with empty JSON arrays for doc IDs, session tools, and temp files.
    pub fn new(
        task_id: impl Into<String>,
        step_index: i64,
        status: impl Into<String>,
    ) -> Self {
        Self {
            task_id: task_id.into(),
            workspace_id: None,
            doc_ids_json: "[]".to_string(),
            step_index,
            plan_json: None,
            active_session_tools_json: "[]".to_string(),
            temp_files_json: "[]".to_string(),
            handoff_state_json: None,
            status: status.into(),
        }
    }

    /// Attaches a loose reference to a workspace in `eaa_knowledge.db`.
    pub fn with_workspace_id(mut self, workspace_id: impl Into<String>) -> Self {
        self.workspace_id = Some(workspace_id.into());
        self
    }

    /// Serializes and attaches loose document ID references as `doc_ids_json`.
    pub fn with_doc_ids(mut self, doc_ids: &[String]) -> Result<Self> {
        self.doc_ids_json = serde_json::to_string(doc_ids)?;
        Ok(self)
    }

    /// Attaches a raw `doc_ids_json` string.
    pub fn with_doc_ids_json(mut self, json: impl Into<String>) -> Self {
        self.doc_ids_json = json.into();
        self
    }

    /// Serializes and attaches an [`ExecutionPlan`] as `plan_json`.
    pub fn with_plan(mut self, plan: &ExecutionPlan) -> Result<Self> {
        self.plan_json = Some(serde_json::to_string(plan)?);
        Ok(self)
    }

    /// Attaches a raw `plan_json` string.
    pub fn with_plan_json(mut self, plan_json: impl Into<String>) -> Self {
        self.plan_json = Some(plan_json.into());
        self
    }

    /// Serializes and attaches active session tool names as `active_session_tools_json`.
    pub fn with_active_session_tools(mut self, tools: &[String]) -> Result<Self> {
        self.active_session_tools_json = serde_json::to_string(tools)?;
        Ok(self)
    }

    /// Attaches a raw `active_session_tools_json` string.
    pub fn with_active_session_tools_json(mut self, json: impl Into<String>) -> Self {
        self.active_session_tools_json = json.into();
        self
    }

    /// Serializes and attaches temporary file paths as `temp_files_json`.
    pub fn with_temp_files(mut self, files: &[String]) -> Result<Self> {
        self.temp_files_json = serde_json::to_string(files)?;
        Ok(self)
    }

    /// Attaches a raw `temp_files_json` string.
    pub fn with_temp_files_json(mut self, json: impl Into<String>) -> Self {
        self.temp_files_json = json.into();
        self
    }

    /// Serializes and attaches a JSON handoff state as `handoff_state_json`.
    pub fn with_handoff_state(mut self, state: &Value) -> Result<Self> {
        self.handoff_state_json = Some(serde_json::to_string(state)?);
        Ok(self)
    }

    /// Attaches a raw `handoff_state_json` string.
    pub fn with_handoff_state_json(mut self, json: impl Into<String>) -> Self {
        self.handoff_state_json = Some(json.into());
        self
    }
}

impl Storage {
    /// Inserts a checkpoint snapshot into `checkpoints` and returns the stored row.
    pub fn save_task_checkpoint(&self, entry: &NewTaskCheckpoint) -> Result<TaskCheckpoint> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let doc_ids_json = if entry.doc_ids_json.trim().is_empty() {
            "[]".to_string()
        } else {
            entry.doc_ids_json.clone()
        };
        let conn = self.lock_conn()?;
        conn.execute(
            r#"
            INSERT INTO checkpoints (
                task_id, workspace_id, doc_ids_json, step_index, plan_json,
                active_session_tools_json, temp_files_json, handoff_state_json,
                status, created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
            "#,
            params![
                entry.task_id,
                entry.workspace_id,
                doc_ids_json,
                entry.step_index,
                entry.plan_json,
                entry.active_session_tools_json,
                entry.temp_files_json,
                entry.handoff_state_json,
                entry.status,
                now_str,
                now_str,
            ],
        )?;
        let id = conn.last_insert_rowid();
        Ok(TaskCheckpoint {
            id,
            task_id: entry.task_id.clone(),
            workspace_id: entry.workspace_id.clone(),
            doc_ids_json,
            step_index: entry.step_index,
            plan_json: entry.plan_json.clone(),
            active_session_tools_json: entry.active_session_tools_json.clone(),
            temp_files_json: entry.temp_files_json.clone(),
            handoff_state_json: entry.handoff_state_json.clone(),
            status: entry.status.clone(),
            created_at: now,
            updated_at: now,
        })
    }

    /// Persists a swarm handoff checkpoint for `job_id` wrapping [`Self::save_task_checkpoint`].
    pub fn save_swarm_handoff_checkpoint(
        &self,
        job_id: &str,
        step_index: i64,
        status: &str,
        artifacts: &[String],
        handoff_json: &serde_json::Value,
    ) -> Result<TaskCheckpoint> {
        let entry = NewTaskCheckpoint::new(job_id, step_index, status)
            .with_temp_files(artifacts)?
            .with_handoff_state(handoff_json)?;
        self.save_task_checkpoint(&entry)
    }

    /// Returns the latest checkpoint for `task_id` ordered by `(step_index DESC, id DESC)`.
    pub fn get_latest_task_checkpoint(&self, task_id: &str) -> Result<Option<TaskCheckpoint>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {CHECKPOINT_COLS} FROM checkpoints \
             WHERE task_id = ?1 \
             ORDER BY step_index DESC, id DESC \
             LIMIT 1"
        );
        let row = conn
            .query_row(&sql, params![task_id], row_to_task_checkpoint)
            .optional()?;
        Ok(row)
    }

    /// Lists all checkpoints for `task_id` ordered by `(step_index ASC, id ASC)`.
    pub fn list_task_checkpoints(&self, task_id: &str) -> Result<Vec<TaskCheckpoint>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {CHECKPOINT_COLS} FROM checkpoints \
             WHERE task_id = ?1 \
             ORDER BY step_index ASC, id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![task_id], row_to_task_checkpoint)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Returns the latest checkpoint per `task_id`, ordered by `(updated_at DESC, id DESC)`.
    pub fn list_latest_task_checkpoints(&self) -> Result<Vec<TaskCheckpoint>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT tc.id, tc.task_id, tc.workspace_id, tc.doc_ids_json, tc.step_index, tc.plan_json, \
             tc.active_session_tools_json, tc.temp_files_json, tc.handoff_state_json, \
             tc.status, tc.created_at, tc.updated_at \
             FROM checkpoints tc \
             WHERE NOT EXISTS ( \
                 SELECT 1 FROM checkpoints newer \
                 WHERE newer.task_id = tc.task_id \
                   AND (newer.step_index > tc.step_index \
                        OR (newer.step_index = tc.step_index AND newer.id > tc.id)) \
             ) \
             ORDER BY tc.updated_at DESC, tc.id DESC",
        )?;
        let rows = stmt.query_map([], row_to_task_checkpoint)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Deletes all checkpoints for `task_id` and returns the number of deleted rows.
    pub fn delete_task_checkpoints(&self, task_id: &str) -> Result<usize> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "DELETE FROM checkpoints WHERE task_id = ?1",
            params![task_id],
        )?;
        Ok(affected)
    }
}

fn row_to_task_checkpoint(r: &rusqlite::Row<'_>) -> rusqlite::Result<TaskCheckpoint> {
    let created_str: String = r.get(10)?;
    let updated_str: String = r.get(11)?;
    Ok(TaskCheckpoint {
        id: r.get(0)?,
        task_id: r.get(1)?,
        workspace_id: r.get(2)?,
        doc_ids_json: r.get(3)?,
        step_index: r.get(4)?,
        plan_json: r.get(5)?,
        active_session_tools_json: r.get(6)?,
        temp_files_json: r.get(7)?,
        handoff_state_json: r.get(8)?,
        status: r.get(9)?,
        created_at: parse_dt(&created_str),
        updated_at: parse_dt(&updated_str),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::StorageError;
    use tempfile::TempDir;

    #[test]
    fn task_checkpoints_save_latest_list_delete_and_json_roundtrip() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::open(
            &tmp.path().join("checkpoints.db"),
            &tmp.path().join("snaps"),
        )
        .unwrap();

        assert_eq!(storage.get_latest_task_checkpoint("task-1").unwrap(), None);
        assert!(storage.list_task_checkpoints("task-1").unwrap().is_empty());

        let plan = ExecutionPlan {
            task_summary: "Reconcile Q4 vendor invoices".to_string(),
            steps: vec![
                "Extract invoice tables from PDF".to_string(),
                "Compare totals against PO spreadsheet".to_string(),
                "Write discrepancy summary".to_string(),
            ],
            target_domains: vec!["pdf".to_string(), "grid".to_string()],
        };
        let tools = vec![
            "pdf__extract_tables".to_string(),
            "grid__read_range".to_string(),
        ];
        let temp_files = vec!["scratch/parsed_invoices.json".to_string()];
        let handoff_step1 = serde_json::json!({
            "cursor": 1,
            "extracted_rows": 14,
            "verified": false
        });

        let cp1 = storage
            .save_task_checkpoint(
                &NewTaskCheckpoint::new("task-1", 1, "running")
                    .with_plan(&plan)
                    .unwrap()
                    .with_active_session_tools(&tools)
                    .unwrap()
                    .with_temp_files(&temp_files)
                    .unwrap()
                    .with_handoff_state(&handoff_step1)
                    .unwrap(),
            )
            .unwrap();
        assert!(cp1.id > 0);
        assert_eq!(cp1.parse_plan().unwrap(), Some(plan.clone()));
        assert_eq!(cp1.parse_active_session_tools().unwrap(), tools);
        assert_eq!(cp1.parse_temp_files().unwrap(), temp_files);
        assert_eq!(cp1.parse_handoff_state().unwrap(), Some(handoff_step1.clone()));

        // Insert step 2 twice to verify tie-breaking on id DESC for same step_index.
        let cp2a = storage
            .save_task_checkpoint(
                &NewTaskCheckpoint::new("task-1", 2, "running")
                    .with_plan(&plan)
                    .unwrap()
                    .with_handoff_state(&serde_json::json!({ "cursor": 2, "attempt": 1 }))
                    .unwrap(),
            )
            .unwrap();
        let handoff_step2b = serde_json::json!({ "cursor": 2, "attempt": 2 });
        let cp2b = storage
            .save_task_checkpoint(
                &NewTaskCheckpoint::new("task-1", 2, "paused")
                    .with_plan(&plan)
                    .unwrap()
                    .with_handoff_state(&handoff_step2b)
                    .unwrap(),
            )
            .unwrap();

        // Insert an earlier step_index (0) later in wall-clock time; latest must still pick step 2 (cp2b).
        let cp0 = storage
            .save_task_checkpoint(&NewTaskCheckpoint::new("task-1", 0, "seeded"))
            .unwrap();

        // Separate task must remain isolated.
        storage
            .save_task_checkpoint(&NewTaskCheckpoint::new("task-2", 99, "completed"))
            .unwrap();

        let latest = storage.get_latest_task_checkpoint("task-1").unwrap().unwrap();
        assert_eq!(latest.id, cp2b.id);
        assert_eq!(latest.step_index, 2);
        assert_eq!(latest.status, "paused");
        assert_eq!(latest.parse_plan().unwrap(), Some(plan));
        assert_eq!(latest.parse_handoff_state().unwrap(), Some(handoff_step2b));

        let listed = storage.list_task_checkpoints("task-1").unwrap();
        assert_eq!(
            listed.iter().map(|c| c.id).collect::<Vec<_>>(),
            vec![cp0.id, cp1.id, cp2a.id, cp2b.id]
        );
        assert_eq!(listed[1].parse_handoff_state().unwrap(), Some(handoff_step1));

        let deleted = storage.delete_task_checkpoints("task-1").unwrap();
        assert_eq!(deleted, 4);
        assert_eq!(storage.get_latest_task_checkpoint("task-1").unwrap(), None);
        assert!(storage.list_task_checkpoints("task-1").unwrap().is_empty());
        assert_eq!(storage.list_task_checkpoints("task-2").unwrap().len(), 1);

        // Verify schema + index exist and zero sqlite_master object names contain "tool".
        let master_items: Vec<(String, String)> = storage
            .with_conn(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT type, name FROM sqlite_master WHERE type IN ('table', 'view', 'index')",
                )?;
                let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
                let mut items = Vec::new();
                for row in rows {
                    items.push(row?);
                }
                Ok(items)
            })
            .unwrap();
        assert!(
            master_items
                .iter()
                .any(|(t, n)| t == "table" && n == "checkpoints")
        );
        assert!(
            master_items
                .iter()
                .any(|(t, n)| t == "index" && n == "idx_checkpoints_task")
        );
        assert!(
            master_items
                .iter()
                .any(|(t, n)| t == "view" && n == "task_checkpoints")
        );
        // Verify legacy SQL compatibility through `task_checkpoints` view.
        storage
            .with_conn(|conn| {
                conn.execute("DELETE FROM task_checkpoints WHERE task_id = ?1", ["task-2"])?;
                Ok(())
            })
            .unwrap();
        assert!(storage.list_task_checkpoints("task-2").unwrap().is_empty());

        for (_, name) in &master_items {
            let lower = name.to_ascii_lowercase();
            let is_expected_tool_table = lower == "mcp_tools"
                || lower.starts_with("idx_mcp_tools_")
                || lower.starts_with("sqlite_autoindex_mcp_tools_")
                || lower == "tool_embeddings"
                || lower.starts_with("idx_tool_embeddings_")
                || lower.starts_with("sqlite_autoindex_tool_embeddings_");
            assert!(
                !lower.contains("tool") || is_expected_tool_table,
                "unexpected tool-index object in sqlite_master: {name}"
            );
        }
    }

    #[test]
    fn poisoned_mutex_returns_storage_error_lock_poisoned() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::open(
            &tmp.path().join("poison_cp.db"),
            &tmp.path().join("snaps"),
        )
        .unwrap();

        let poisoned_storage = storage.clone();
        let handle = std::thread::spawn(move || {
            let _guard = poisoned_storage.conn.lock().unwrap();
            panic!("intentional panic to poison mutex");
        });
        assert!(handle.join().is_err());

        let err = storage
            .save_task_checkpoint(&NewTaskCheckpoint::new("t", 1, "running"))
            .unwrap_err();
        assert!(matches!(err, StorageError::LockPoisoned));
        assert!(matches!(
            storage.get_latest_task_checkpoint("t"),
            Err(StorageError::LockPoisoned)
        ));
        assert!(matches!(
            storage.list_task_checkpoints("t"),
            Err(StorageError::LockPoisoned)
        ));
        assert!(matches!(
            storage.list_latest_task_checkpoints(),
            Err(StorageError::LockPoisoned)
        ));
        assert!(matches!(
            storage.delete_task_checkpoints("t"),
            Err(StorageError::LockPoisoned)
        ));
    }

    #[test]
    fn list_latest_task_checkpoints_returns_only_latest_per_task_across_tasks() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::open(
            &tmp.path().join("latest_cp.db"),
            &tmp.path().join("snaps"),
        )
        .unwrap();

        assert!(storage.list_latest_task_checkpoints().unwrap().is_empty());

        let _t1_s1 = storage
            .save_task_checkpoint(&NewTaskCheckpoint::new("task-a", 1, "running"))
            .unwrap();
        let t1_s2 = storage
            .save_task_checkpoint(&NewTaskCheckpoint::new("task-a", 2, "paused"))
            .unwrap();
        // Earlier step inserted later should not override higher step_index.
        let _t1_s0 = storage
            .save_task_checkpoint(&NewTaskCheckpoint::new("task-a", 0, "seeded"))
            .unwrap();

        let _t2_s1a = storage
            .save_task_checkpoint(&NewTaskCheckpoint::new("task-b", 1, "running"))
            .unwrap();
        let t2_s1b = storage
            .save_task_checkpoint(&NewTaskCheckpoint::new("task-b", 1, "failed"))
            .unwrap();

        let t3_s1 = storage
            .save_task_checkpoint(&NewTaskCheckpoint::new("task-c", 3, "completed"))
            .unwrap();

        let latest = storage.list_latest_task_checkpoints().unwrap();
        assert_eq!(latest.len(), 3);
        let by_task: std::collections::HashMap<String, TaskCheckpoint> = latest
            .into_iter()
            .map(|cp| (cp.task_id.clone(), cp))
            .collect();
        assert_eq!(by_task["task-a"].id, t1_s2.id);
        assert_eq!(by_task["task-a"].status, "paused");
        assert_eq!(by_task["task-b"].id, t2_s1b.id);
        assert_eq!(by_task["task-b"].status, "failed");
        assert_eq!(by_task["task-c"].id, t3_s1.id);
    }

    #[test]
    fn save_swarm_handoff_checkpoint_roundtrips_with_get_latest() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::open(
            &tmp.path().join("swarm_handoff_cp.db"),
            &tmp.path().join("snaps"),
        )
        .unwrap();

        let artifacts = vec![
            "outputs/draft.docx".to_string(),
            "outputs/summary.xlsx".to_string(),
        ];
        let handoff = serde_json::json!({
            "jobId": "job-sw-1",
            "swarmId": "sw-1",
            "sessionTurn": 2,
            "round": 1,
            "waveIndex": 1,
            "goal": "Finalize audit report",
            "completedSubtasks": ["collect", "analyze"],
            "pendingSubtasks": ["review"],
            "verifiedArtifacts": artifacts,
            "unresolvedFindings": [],
            "evaluationScore": 91,
            "summary": "Ready for final review"
        });

        let saved = storage
            .save_swarm_handoff_checkpoint("job-sw-1", 3, "handoff", &artifacts, &handoff)
            .unwrap();
        assert!(saved.id > 0);
        assert_eq!(saved.task_id, "job-sw-1");
        assert_eq!(saved.step_index, 3);
        assert_eq!(saved.status, "handoff");

        let latest = storage
            .get_latest_task_checkpoint("job-sw-1")
            .unwrap()
            .expect("expected saved checkpoint");
        assert_eq!(latest.id, saved.id);
        assert_eq!(latest.task_id, "job-sw-1");
        assert_eq!(latest.step_index, 3);
        assert_eq!(latest.status, "handoff");
        assert_eq!(latest.parse_temp_files().unwrap(), artifacts);
        assert_eq!(latest.parse_handoff_state().unwrap(), Some(handoff));
    }
}
