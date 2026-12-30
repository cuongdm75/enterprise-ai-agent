use agent_types::SwarmRun;
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{Result, Storage, parse_dt};

const CHAT_SESSION_COLS: &str =
    "id, job_id, workspace_id, title, model_route, status, created_at, updated_at";

const CHAT_LOG_COLS: &str = "id, session_id, turn_no, role, content, tool_name, \
    tool_args_json, tool_result_summary, is_error, latency_ms, created_at, \
    effective_provider, effective_model, requested_route, fallback_reason";

/// Runtime model attribution captured when an LLM executes a turn or step.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelAttribution {
    #[serde(default)]
    pub effective_provider: Option<String>,
    #[serde(default)]
    pub effective_model: Option<String>,
    #[serde(default)]
    pub requested_route: Option<String>,
    #[serde(default)]
    pub fallback_reason: Option<String>,
}

impl ModelAttribution {
    pub fn has_any(&self) -> bool {
        self.effective_provider.is_some()
            || self.effective_model.is_some()
            || self.requested_route.is_some()
            || self.fallback_reason.is_some()
    }
}

/// Persisted chat session metadata in `chat_sessions`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatSession {
    pub id: String,
    pub job_id: Option<String>,
    pub workspace_id: Option<String>,
    pub title: String,
    pub model_route: Option<String>,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Input payload for creating or updating a row in `chat_sessions`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NewChatSession {
    pub id: String,
    pub job_id: Option<String>,
    pub workspace_id: Option<String>,
    pub title: String,
    pub model_route: Option<String>,
    pub status: String,
}

impl NewChatSession {
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            job_id: None,
            workspace_id: None,
            title: title.into(),
            model_route: None,
            status: "active".to_string(),
        }
    }

    pub fn with_job_id(mut self, job_id: impl Into<String>) -> Self {
        self.job_id = Some(job_id.into());
        self
    }

    pub fn with_workspace_id(mut self, workspace_id: impl Into<String>) -> Self {
        self.workspace_id = Some(workspace_id.into());
        self
    }

    pub fn with_model_route(mut self, model_route: impl Into<String>) -> Self {
        self.model_route = Some(model_route.into());
        self
    }

    pub fn with_status(mut self, status: impl Into<String>) -> Self {
        self.status = status.into();
        self
    }
}

/// Persisted conversation or tool-call audit log entry in SQLite (`chat_logs`).
///
/// SQLite `chat_logs` stores conversation turns and MCP tool execution audit records
/// only; MCP tool schemas and discovery indexes are never stored in SQLite.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatLogEntry {
    pub id: i64,
    pub session_id: String,
    pub turn_no: i64,
    pub role: String,
    pub content: String,
    pub tool_name: Option<String>,
    pub tool_args_json: Option<String>,
    pub tool_result_summary: Option<String>,
    pub is_error: bool,
    pub latency_ms: i64,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub effective_provider: Option<String>,
    #[serde(default)]
    pub effective_model: Option<String>,
    #[serde(default)]
    pub requested_route: Option<String>,
    #[serde(default)]
    pub fallback_reason: Option<String>,
}

/// Input payload for appending a new record to `chat_logs`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NewChatLogEntry {
    pub session_id: String,
    pub turn_no: i64,
    pub role: String,
    pub content: String,
    pub tool_name: Option<String>,
    pub tool_args_json: Option<String>,
    pub tool_result_summary: Option<String>,
    pub is_error: bool,
    pub latency_ms: i64,
    #[serde(default)]
    pub effective_provider: Option<String>,
    #[serde(default)]
    pub effective_model: Option<String>,
    #[serde(default)]
    pub requested_route: Option<String>,
    #[serde(default)]
    pub fallback_reason: Option<String>,
}

impl NewChatLogEntry {
    /// Creates a plain conversation turn entry without tool metadata.
    pub fn message(
        session_id: impl Into<String>,
        turn_no: i64,
        role: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            turn_no,
            role: role.into(),
            content: content.into(),
            tool_name: None,
            tool_args_json: None,
            tool_result_summary: None,
            is_error: false,
            latency_ms: 0,
            effective_provider: None,
            effective_model: None,
            requested_route: None,
            fallback_reason: None,
        }
    }

    /// Creates a tool-call audit entry for `tool_name`.
    pub fn tool_call(
        session_id: impl Into<String>,
        turn_no: i64,
        role: impl Into<String>,
        content: impl Into<String>,
        tool_name: impl Into<String>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            turn_no,
            role: role.into(),
            content: content.into(),
            tool_name: Some(tool_name.into()),
            tool_args_json: None,
            tool_result_summary: None,
            is_error: false,
            latency_ms: 0,
            effective_provider: None,
            effective_model: None,
            requested_route: None,
            fallback_reason: None,
        }
    }

    pub fn with_model_attribution(mut self, attribution: ModelAttribution) -> Self {
        self.effective_provider = attribution.effective_provider;
        self.effective_model = attribution.effective_model;
        self.requested_route = attribution.requested_route;
        self.fallback_reason = attribution.fallback_reason;
        self
    }

    pub fn with_tool_args_json(mut self, args_json: impl Into<String>) -> Self {
        self.tool_args_json = Some(args_json.into());
        self
    }

    pub fn with_tool_result_summary(mut self, summary: impl Into<String>) -> Self {
        self.tool_result_summary = Some(summary.into());
        self
    }

    pub fn with_is_error(mut self, is_error: bool) -> Self {
        self.is_error = is_error;
        self
    }

    pub fn with_latency_ms(mut self, latency_ms: i64) -> Self {
        self.latency_ms = latency_ms;
        self
    }
}

impl Storage {
    /// Creates or updates a chat session in `chat_sessions`.
    pub fn upsert_chat_session(&self, session: &NewChatSession) -> Result<ChatSession> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let status = if session.status.trim().is_empty() {
            "active"
        } else {
            session.status.as_str()
        };
        let conn = self.lock_conn()?;
        conn.execute(
            r#"
            INSERT INTO chat_sessions (
                id, job_id, workspace_id, title, model_route, status, created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
            ON CONFLICT(id) DO UPDATE SET
                job_id = excluded.job_id,
                workspace_id = excluded.workspace_id,
                title = excluded.title,
                model_route = excluded.model_route,
                status = excluded.status,
                updated_at = excluded.updated_at
            "#,
            params![
                session.id,
                session.job_id,
                session.workspace_id,
                session.title,
                session.model_route,
                status,
                now_str,
                now_str,
            ],
        )?;
        let sql = format!("SELECT {CHAT_SESSION_COLS} FROM chat_sessions WHERE id = ?1");
        let stored = conn.query_row(&sql, params![session.id], row_to_chat_session)?;
        Ok(stored)
    }

    /// Fetches a single chat session by `session_id`.
    pub fn get_chat_session(&self, session_id: &str) -> Result<Option<ChatSession>> {
        let conn = self.lock_conn()?;
        let sql = format!("SELECT {CHAT_SESSION_COLS} FROM chat_sessions WHERE id = ?1");
        let row = conn
            .query_row(&sql, params![session_id], row_to_chat_session)
            .optional()?;
        Ok(row)
    }

    /// Fetches all `chat_sessions.id` rows linked to `job_id` (`id = ?1 OR job_id = ?1`)
    /// without scanning unrelated sessions or running swarm backfill.
    pub fn list_chat_session_ids_by_job(&self, job_id: &str) -> Result<Vec<String>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare_cached(
            "SELECT id FROM chat_sessions WHERE id = ?1 OR job_id = ?1",
        )?;
        let rows = stmt.query_map(params![job_id], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Fetches a chat session linked to `job_id` (matching either `id` or `job_id`).
    pub fn get_chat_session_by_job(&self, job_id: &str) -> Result<Option<ChatSession>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {CHAT_SESSION_COLS} FROM chat_sessions WHERE id = ?1 OR job_id = ?1 LIMIT 1"
        );
        let row = conn
            .query_row(&sql, params![job_id], row_to_chat_session)
            .optional()?;
        Ok(row)
    }

    /// Fetches (lazily creating/linking if needed) the chat session for `swarm_id`.
    pub fn get_chat_session_by_swarm(&self, swarm_id: &str) -> Result<Option<ChatSession>> {
        let conn = self.lock_conn()?;
        let job_id: Option<String> = conn
            .query_row(
                "SELECT job_id FROM swarm_runs WHERE id = ?1",
                params![swarm_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(jid) = job_id else {
            return Ok(None);
        };
        let session_key = if jid.trim().is_empty() { swarm_id } else { jid.as_str() };
        let sql = format!(
            "SELECT {CHAT_SESSION_COLS} FROM chat_sessions WHERE id = ?1 OR job_id = ?1 LIMIT 1"
        );
        if let Some(existing) = conn
            .query_row(&sql, params![session_key], row_to_chat_session)
            .optional()?
        {
            return Ok(Some(existing));
        }
        let _ = backfill_swarm_chat_sessions_conn(&conn)?;
        let row = conn
            .query_row(&sql, params![session_key], row_to_chat_session)
            .optional()?;
        Ok(row)
    }

    /// Ensures a `chat_sessions` row exists and is linked for the given `SwarmRun`.
    pub fn ensure_swarm_chat_session(&self, run: &SwarmRun) -> Result<ChatSession> {
        let conn = self.lock_conn()?;
        ensure_swarm_chat_session_conn(&conn, run)
    }

    /// Backfills `chat_sessions` (and missing initial `chat_logs` entries) for any
    /// `swarm_runs` rows that do not yet have a linked chat session.
    /// Returns the number of newly created or newly linked sessions.
    pub fn backfill_swarm_chat_sessions(&self) -> Result<usize> {
        let conn = self.lock_conn()?;
        backfill_swarm_chat_sessions_conn(&conn)
    }

    /// Lists chat sessions, optionally filtered by `workspace_id`, newest first.
    /// When `workspace_id` is `None`, lazily backfills any unlinked `swarm_runs`.
    pub fn list_chat_sessions(&self, workspace_id: Option<&str>) -> Result<Vec<ChatSession>> {
        let conn = self.lock_conn()?;
        if workspace_id.is_none() {
            let _ = backfill_swarm_chat_sessions_conn(&conn)?;
        }
        let mut out = Vec::new();
        match workspace_id {
            Some(ws) => {
                let sql = format!(
                    "SELECT {CHAT_SESSION_COLS} FROM chat_sessions \
                     WHERE workspace_id = ?1 ORDER BY updated_at DESC, id ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![ws], row_to_chat_session)?;
                for row in rows {
                    out.push(row?);
                }
            }
            None => {
                let sql = format!(
                    "SELECT {CHAT_SESSION_COLS} FROM chat_sessions ORDER BY updated_at DESC, id ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map([], row_to_chat_session)?;
                for row in rows {
                    out.push(row?);
                }
            }
        }
        Ok(out)
    }

    /// Deletes a chat session (cascading to its `chat_logs` rows). Returns `true` if deleted.
    pub fn delete_chat_session(&self, session_id: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "DELETE FROM chat_sessions WHERE id = ?1",
            params![session_id],
        )?;
        Ok(affected > 0)
    }

    /// Appends a conversation or tool-call audit entry to `chat_logs` and returns the stored row.
    /// Automatically ensures a parent `chat_sessions` row exists for `entry.session_id` inside a single transaction.
    pub fn append_chat_log(&self, entry: &NewChatLogEntry) -> Result<ChatLogEntry> {
        let created_at = Utc::now();
        let created_str = created_at.to_rfc3339();
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        tx.execute(
            r#"
            INSERT OR IGNORE INTO chat_sessions (
                id, job_id, title, status, created_at, updated_at
            ) VALUES (
                ?1,
                CASE WHEN EXISTS (SELECT 1 FROM jobs WHERE id = ?1) THEN ?1 ELSE NULL END,
                COALESCE((SELECT title FROM jobs WHERE id = ?1), ?1),
                'active',
                ?2,
                ?2
            )
            "#,
            params![entry.session_id, created_str],
        )?;
        tx.execute(
            r#"
            UPDATE chat_sessions
            SET updated_at = ?2,
                job_id = COALESCE(
                    job_id,
                    CASE WHEN EXISTS (SELECT 1 FROM jobs WHERE id = ?1) THEN ?1 ELSE NULL END
                ),
                title = CASE
                    WHEN title = id THEN COALESCE((SELECT title FROM jobs WHERE id = ?1), title)
                    ELSE title
                END
            WHERE id = ?1
            "#,
            params![entry.session_id, created_str],
        )?;
        tx.execute(
            r#"
            INSERT INTO chat_logs (
                session_id, turn_no, role, content, tool_name,
                tool_args_json, tool_result_summary, is_error, latency_ms, created_at,
                effective_provider, effective_model, requested_route, fallback_reason
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
            "#,
            params![
                entry.session_id,
                entry.turn_no,
                entry.role,
                entry.content,
                entry.tool_name,
                entry.tool_args_json,
                entry.tool_result_summary,
                if entry.is_error { 1 } else { 0 },
                entry.latency_ms,
                created_str,
                entry.effective_provider,
                entry.effective_model,
                entry.requested_route,
                entry.fallback_reason,
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(ChatLogEntry {
            id,
            session_id: entry.session_id.clone(),
            turn_no: entry.turn_no,
            role: entry.role.clone(),
            content: entry.content.clone(),
            tool_name: entry.tool_name.clone(),
            tool_args_json: entry.tool_args_json.clone(),
            tool_result_summary: entry.tool_result_summary.clone(),
            is_error: entry.is_error,
            latency_ms: entry.latency_ms,
            created_at,
            effective_provider: entry.effective_provider.clone(),
            effective_model: entry.effective_model.clone(),
            requested_route: entry.requested_route.clone(),
            fallback_reason: entry.fallback_reason.clone(),
        })
    }

    /// Lists all `chat_logs` entries for `session_id` in strict chronological insertion order (`id ASC`).
    pub fn list_chat_logs(&self, session_id: &str) -> Result<Vec<ChatLogEntry>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {CHAT_LOG_COLS} FROM chat_logs WHERE session_id = ?1 ORDER BY id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![session_id], row_to_chat_log)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Lists only tool-call audit entries (`tool_name IS NOT NULL`) for `session_id` in strict chronological insertion order (`id ASC`).
    pub fn list_tool_audit_logs(&self, session_id: &str) -> Result<Vec<ChatLogEntry>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {CHAT_LOG_COLS} FROM chat_logs \
             WHERE session_id = ?1 AND tool_name IS NOT NULL \
             ORDER BY id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![session_id], row_to_chat_log)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Backfills missing runtime model attribution on assistant rows in `chat_logs`
    /// for `session_id` and returns the number of updated rows.
    pub fn backfill_chat_logs_attribution(
        &self,
        session_id: &str,
        attribution: &ModelAttribution,
    ) -> Result<usize> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            r#"
            UPDATE chat_logs
            SET effective_provider = ?2,
                effective_model = ?3,
                requested_route = ?4,
                fallback_reason = ?5
            WHERE session_id = ?1
              AND role = 'assistant'
              AND effective_provider IS NULL
              AND effective_model IS NULL
              AND requested_route IS NULL
              AND fallback_reason IS NULL
            "#,
            params![
                session_id,
                attribution.effective_provider,
                attribution.effective_model,
                attribution.requested_route,
                attribution.fallback_reason,
            ],
        )?;
        Ok(affected)
    }

    /// Deletes all `chat_logs` entries for `session_id` and returns the number of deleted rows.
    pub fn delete_chat_logs(&self, session_id: &str) -> Result<usize> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "DELETE FROM chat_logs WHERE session_id = ?1",
            params![session_id],
        )?;
        Ok(affected)
    }
}

fn derive_swarm_session_title(prompt: &str, goal: &str) -> String {
    let source = if !prompt.trim().is_empty() {
        prompt
    } else {
        goal
    };
    let preview: String = source
        .lines()
        .next()
        .unwrap_or("Swarm Execution")
        .trim()
        .chars()
        .take(72)
        .collect();
    if preview.is_empty() {
        "Swarm Execution".to_string()
    } else if preview.starts_with("Swarm:") {
        preview
    } else {
        format!("Swarm: {preview}")
    }
}

pub(crate) fn ensure_swarm_chat_session_conn(
    conn: &Connection,
    run: &SwarmRun,
) -> Result<ChatSession> {
    let session_id = if run.job_id.trim().is_empty() {
        run.id.as_str()
    } else {
        run.job_id.as_str()
    };
    let job_title: Option<String> = conn
        .query_row(
            "SELECT title FROM jobs WHERE id = ?1",
            params![session_id],
            |r| r.get(0),
        )
        .optional()?;
    let job_id_fk: Option<&str> = job_title.as_ref().map(|_| session_id);
    let fallback_title = derive_swarm_session_title(&run.user_prompt, &run.goal);
    let title = job_title
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or(fallback_title.as_str());
    let created_str = run.created_at.to_rfc3339();
    let updated_str = run.updated_at.to_rfc3339();

    conn.execute(
        r#"
        INSERT INTO chat_sessions (
            id, job_id, workspace_id, title, model_route, status, created_at, updated_at
        ) VALUES (?1, ?2, NULL, ?3, NULL, 'active', ?4, ?5)
        ON CONFLICT(id) DO UPDATE SET
            job_id = COALESCE(chat_sessions.job_id, excluded.job_id),
            title = CASE
                WHEN chat_sessions.title = chat_sessions.id THEN excluded.title
                ELSE chat_sessions.title
            END,
            updated_at = CASE
                WHEN excluded.updated_at > chat_sessions.updated_at THEN excluded.updated_at
                ELSE chat_sessions.updated_at
            END
        "#,
        params![session_id, job_id_fk, title, created_str, updated_str],
    )?;

    let sql = format!("SELECT {CHAT_SESSION_COLS} FROM chat_sessions WHERE id = ?1");
    let stored = conn.query_row(&sql, params![session_id], row_to_chat_session)?;
    Ok(stored)
}

/// Idempotently backfills `chat_sessions` (and missing initial `chat_logs` turns)
/// for all `swarm_runs` rows that do not yet have a linked session.
pub(crate) fn backfill_swarm_chat_sessions_conn(conn: &Connection) -> Result<usize> {
    // 1. Link any existing `chat_sessions` whose `id` matches a `jobs.id` but has `job_id IS NULL`.
    let linked_existing = conn.execute(
        r#"
        UPDATE chat_sessions
        SET job_id = id,
            title = CASE
                WHEN title = id THEN COALESCE((SELECT j.title FROM jobs j WHERE j.id = chat_sessions.id), title)
                ELSE title
            END
        WHERE job_id IS NULL
          AND EXISTS (SELECT 1 FROM jobs j WHERE j.id = chat_sessions.id)
        "#,
        [],
    )?;

    // 2. Find swarm runs grouped by session key (`job_id` or fallback `id`) lacking a chat_sessions row.
    struct MissingSwarmSession {
        session_id: String,
        has_job: bool,
        title: String,
        created_at: String,
        updated_at: String,
    }

    let missing: Vec<MissingSwarmSession> = {
        let mut stmt = conn.prepare_cached(
            r#"
            SELECT
                CASE WHEN trim(sr.job_id) != '' THEN sr.job_id ELSE sr.id END AS session_key,
                EXISTS (SELECT 1 FROM jobs j WHERE j.id = sr.job_id) AS has_job,
                (SELECT j.title FROM jobs j WHERE j.id = sr.job_id) AS job_title,
                sr.user_prompt,
                sr.goal,
                MIN(sr.created_at) AS min_created,
                MAX(sr.updated_at) AS max_updated
            FROM swarm_runs sr
            WHERE NOT EXISTS (
                SELECT 1 FROM chat_sessions cs
                WHERE cs.id = (CASE WHEN trim(sr.job_id) != '' THEN sr.job_id ELSE sr.id END)
                   OR (trim(sr.job_id) != '' AND cs.job_id = sr.job_id)
            )
            GROUP BY session_key
            "#,
        )?;
        let rows = stmt.query_map([], |r| {
            let session_id: String = r.get(0)?;
            let has_job: bool = r.get::<_, i64>(1)? != 0;
            let job_title: Option<String> = r.get(2)?;
            let user_prompt: String = r.get(3)?;
            let goal: String = r.get(4)?;
            let created_at: String = r.get(5)?;
            let updated_at: String = r.get(6)?;
            let title = job_title
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| derive_swarm_session_title(&user_prompt, &goal));
            Ok(MissingSwarmSession {
                session_id,
                has_job,
                title,
                created_at,
                updated_at,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        out
    };

    let mut inserted = 0usize;
    for item in &missing {
        let job_id_fk = if item.has_job {
            Some(item.session_id.as_str())
        } else {
            None
        };
        let affected = conn.execute(
            r#"
            INSERT OR IGNORE INTO chat_sessions (
                id, job_id, workspace_id, title, model_route, status, created_at, updated_at
            ) VALUES (?1, ?2, NULL, ?3, NULL, 'active', ?4, ?5)
            "#,
            params![
                item.session_id,
                job_id_fk,
                item.title,
                item.created_at,
                item.updated_at,
            ],
        )?;
        if affected > 0 {
            inserted += 1;
        }

        // Seed initial `chat_logs` entries for backfilled swarm sessions that have no logs yet,
        // so reopening and sending follow-up messages never hides turn 1.
        let existing_logs: i64 = conn.query_row(
            "SELECT COUNT(*) FROM chat_logs WHERE session_id = ?1",
            params![item.session_id],
            |r| r.get(0),
        )?;
        if existing_logs == 0 {
            let mut run_stmt = conn.prepare_cached(
                r#"
                SELECT user_prompt, final_output, created_at, updated_at
                FROM swarm_runs
                WHERE (CASE WHEN trim(job_id) != '' THEN job_id ELSE id END) = ?1
                ORDER BY created_at ASC, rowid ASC
                "#,
            )?;
            let runs: Vec<(String, Option<String>, String, String)> = run_stmt
                .query_map(params![item.session_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?
                .filter_map(|r| r.ok())
                .collect();
            let mut insert_log = conn.prepare_cached(
                r#"
                INSERT INTO chat_logs (
                    session_id, turn_no, role, content, tool_name,
                    tool_args_json, tool_result_summary, is_error, latency_ms, created_at
                ) VALUES (?1, ?2, ?3, ?4, NULL, NULL, NULL, 0, 0, ?5)
                "#,
            )?;
            for (idx, (prompt, final_output, created_at, updated_at)) in runs.into_iter().enumerate() {
                let turn_no = (idx as i64) + 1;
                if !prompt.trim().is_empty() {
                    insert_log.execute(params![
                        item.session_id,
                        turn_no,
                        "user",
                        prompt,
                        created_at,
                    ])?;
                }
                if let Some(output) = final_output.filter(|s| !s.trim().is_empty()) {
                    insert_log.execute(params![
                        item.session_id,
                        turn_no,
                        "assistant",
                        output,
                        updated_at,
                    ])?;
                }
            }
        }
    }

    Ok(inserted + linked_existing)
}

fn row_to_chat_session(r: &rusqlite::Row<'_>) -> rusqlite::Result<ChatSession> {
    let created_str: String = r.get(6)?;
    let updated_str: String = r.get(7)?;
    Ok(ChatSession {
        id: r.get(0)?,
        job_id: r.get(1)?,
        workspace_id: r.get(2)?,
        title: r.get(3)?,
        model_route: r.get(4)?,
        status: r.get(5)?,
        created_at: parse_dt(&created_str),
        updated_at: parse_dt(&updated_str),
    })
}

fn row_to_chat_log(r: &rusqlite::Row<'_>) -> rusqlite::Result<ChatLogEntry> {
    let is_error_int: i64 = r.get(8)?;
    let created_str: String = r.get(10)?;
    Ok(ChatLogEntry {
        id: r.get(0)?,
        session_id: r.get(1)?,
        turn_no: r.get(2)?,
        role: r.get(3)?,
        content: r.get(4)?,
        tool_name: r.get(5)?,
        tool_args_json: r.get(6)?,
        tool_result_summary: r.get(7)?,
        is_error: is_error_int != 0,
        latency_ms: r.get(9)?,
        created_at: parse_dt(&created_str),
        effective_provider: r.get(11)?,
        effective_model: r.get(12)?,
        requested_route: r.get(13)?,
        fallback_reason: r.get(14)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::StorageError;
    use tempfile::TempDir;

    #[test]
    fn chat_logs_append_list_tool_audit_filter_and_delete() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::open(
            &tmp.path().join("chat_logs.db"),
            &tmp.path().join("snaps"),
        )
        .unwrap();

        let u1 = storage
            .append_chat_log(&NewChatLogEntry::message(
                "sess-1",
                1,
                "user",
                "Summarize quarterly report",
            ))
            .unwrap();
        assert!(u1.id > 0);
        assert_eq!(u1.tool_name, None);
        assert!(!u1.is_error);

        let t1 = storage
            .append_chat_log(
                &NewChatLogEntry::tool_call(
                    "sess-1",
                    1,
                    "tool",
                    "Executed word.read_document",
                    "word.read_document",
                )
                .with_tool_args_json(r#"{"path":"q4.docx"}"#)
                .with_tool_result_summary("Read 4 paragraphs")
                .with_latency_ms(42),
            )
            .unwrap();

        let t2 = storage
            .append_chat_log(
                &NewChatLogEntry::tool_call(
                    "sess-1",
                    2,
                    "tool",
                    "Executed grid.write_range",
                    "grid.write_range",
                )
                .with_tool_args_json(r#"{"range":"A1:B2"}"#)
                .with_tool_result_summary("Permission denied")
                .with_is_error(true)
                .with_latency_ms(17),
            )
            .unwrap();

        let a1 = storage
            .append_chat_log(&NewChatLogEntry::message(
                "sess-1",
                2,
                "assistant",
                "Here is your summary.",
            ))
            .unwrap();

        // Separate session must remain isolated.
        storage
            .append_chat_log(&NewChatLogEntry::message(
                "sess-2",
                1,
                "user",
                "Other session",
            ))
            .unwrap();

        let all_s1 = storage.list_chat_logs("sess-1").unwrap();
        assert_eq!(all_s1.len(), 4);
        assert_eq!(
            all_s1.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![u1.id, t1.id, t2.id, a1.id]
        );
        assert_eq!(all_s1[0].role, "user");
        assert_eq!(all_s1[3].role, "assistant");

        let audits = storage.list_tool_audit_logs("sess-1").unwrap();
        assert_eq!(audits.len(), 2);
        assert_eq!(audits[0].tool_name.as_deref(), Some("word.read_document"));
        assert_eq!(
            audits[0].tool_args_json.as_deref(),
            Some(r#"{"path":"q4.docx"}"#)
        );
        assert_eq!(
            audits[0].tool_result_summary.as_deref(),
            Some("Read 4 paragraphs")
        );
        assert!(!audits[0].is_error);
        assert_eq!(audits[0].latency_ms, 42);

        assert_eq!(audits[1].tool_name.as_deref(), Some("grid.write_range"));
        assert!(audits[1].is_error);
        assert_eq!(audits[1].latency_ms, 17);

        let deleted = storage.delete_chat_logs("sess-1").unwrap();
        assert_eq!(deleted, 4);
        assert!(storage.list_chat_logs("sess-1").unwrap().is_empty());
        assert!(storage.list_tool_audit_logs("sess-1").unwrap().is_empty());
        assert_eq!(storage.list_chat_logs("sess-2").unwrap().len(), 1);

        // Verify chat_logs schema + index exist and zero tool-index tables exist in sqlite_master.
        let master_items: Vec<(String, String)> = storage
            .with_conn(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT type, name FROM sqlite_master WHERE type IN ('table', 'index')",
                )?;
                let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
                let mut items = Vec::new();
                for row in rows {
                    items.push(row?);
                }
                Ok(items)
            })
            .unwrap();
        assert!(master_items.iter().any(|(t, n)| t == "table" && n == "chat_sessions"));
        assert!(master_items.iter().any(|(t, n)| t == "table" && n == "chat_logs"));
        assert!(master_items.iter().any(|(t, n)| t == "index" && n == "idx_chat_logs_session"));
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
    fn chat_sessions_crud_and_cascade_delete_logs() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::open(
            &tmp.path().join("chat_sessions.db"),
            &tmp.path().join("snaps"),
        )
        .unwrap();

        let sess = storage
            .upsert_chat_session(
                &NewChatSession::new("sess-ws", "Quarterly Review")
                    .with_workspace_id("ws-finance")
                    .with_model_route("openai-main"),
            )
            .unwrap();
        assert_eq!(sess.workspace_id.as_deref(), Some("ws-finance"));
        assert_eq!(sess.model_route.as_deref(), Some("openai-main"));

        storage
            .append_chat_log(&NewChatLogEntry::message("sess-ws", 1, "user", "Hello"))
            .unwrap();
        assert_eq!(storage.list_chat_logs("sess-ws").unwrap().len(), 1);

        let ws_sessions = storage.list_chat_sessions(Some("ws-finance")).unwrap();
        assert_eq!(ws_sessions.len(), 1);
        assert_eq!(ws_sessions[0].id, "sess-ws");

        // Deleting chat_session cascades to chat_logs.
        assert!(storage.delete_chat_session("sess-ws").unwrap());
        assert_eq!(storage.get_chat_session("sess-ws").unwrap(), None);
        assert!(storage.list_chat_logs("sess-ws").unwrap().is_empty());
    }

    #[test]
    fn list_chat_logs_preserves_chronological_insertion_order_when_turn_no_resets() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::open(
            &tmp.path().join("chat_order.db"),
            &tmp.path().join("snaps"),
        )
        .unwrap();

        // Simulate Turn 1 with retries/multi-step pushing turn_no up to 3.
        let m1 = storage
            .append_chat_log(&NewChatLogEntry::message("sess-order", 1, "user", "First question"))
            .unwrap();
        let m2 = storage
            .append_chat_log(&NewChatLogEntry::message("sess-order", 3, "assistant", "First answer"))
            .unwrap();
        // Simulate Turn 2 after context compaction or retry where turn_no resets to 1 or 2.
        let m3 = storage
            .append_chat_log(&NewChatLogEntry::message("sess-order", 2, "user", "Second question"))
            .unwrap();
        let m4 = storage
            .append_chat_log(&NewChatLogEntry::message("sess-order", 2, "assistant", "Second answer"))
            .unwrap();
        let m5 = storage
            .append_chat_log(&NewChatLogEntry::message("sess-order", 1, "user", "Third question"))
            .unwrap();

        let logs = storage.list_chat_logs("sess-order").unwrap();
        assert_eq!(
            logs.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![m1.id, m2.id, m3.id, m4.id, m5.id]
        );
        assert_eq!(
            logs.iter().map(|e| e.content.as_str()).collect::<Vec<_>>(),
            vec![
                "First question",
                "First answer",
                "Second question",
                "Second answer",
                "Third question",
            ]
        );
    }

    #[test]
    fn poisoned_mutex_returns_storage_error_lock_poisoned() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::open(
            &tmp.path().join("poison.db"),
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
            .append_chat_log(&NewChatLogEntry::message("s", 1, "user", "hi"))
            .unwrap_err();
        assert!(matches!(err, StorageError::LockPoisoned));

        assert!(matches!(
            storage.list_chat_logs("s"),
            Err(StorageError::LockPoisoned)
        ));
        assert!(matches!(
            storage.list_tool_audit_logs("s"),
            Err(StorageError::LockPoisoned)
        ));
        assert!(matches!(
            storage.delete_chat_logs("s"),
            Err(StorageError::LockPoisoned)
        ));
    }

    #[test]
    fn swarm_run_creates_linked_chat_session_syncs_rename_and_cleans_delete() {
        use agent_types::{Job, JobStatus, SwarmStatus};

        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("swarm_sess.db"), &tmp.path().join("snaps")).unwrap();

        let now = Utc::now();
        let job = Job {
            id: "job-sw-1".to_string(),
            title: "Swarm: Phân tích thị trường".to_string(),
            source: "swarm".to_string(),
            flow_id: None,
            workspace: tmp.path().to_string_lossy().to_string(),
            input_path: None,
            status: JobStatus::Completed,
            tainted: false,
            messages_json: r#"[{"role":"user","content":"Phân tích thị trường"}]"#.to_string(),
            active_servers_json: "[]".to_string(),
            step_count: 0,
            verify_attempts: 0,
            token_in: 0,
            token_out: 0,
            cost_usd: 0.0,
            last_error: None,
            created_at: now,
            updated_at: now,
        };
        storage.create_job(&job).unwrap();

        let run = SwarmRun {
            id: "sw-run-1".to_string(),
            job_id: "job-sw-1".to_string(),
            user_prompt: "Phân tích thị trường".to_string(),
            goal: "Phân tích thị trường".to_string(),
            status: SwarmStatus::Analyzing,
            plan: None,
            selected_skills: Vec::new(),
            rework_round: 0,
            max_rework_rounds: 2,
            evaluation_score: None,
            evaluation_summary: None,
            final_output: None,
            token_in: 0,
            token_out: 0,
            created_at: now,
            updated_at: now,
        };
        storage.create_swarm_run(&run).unwrap();

        let by_job = storage.get_chat_session_by_job("job-sw-1").unwrap().unwrap();
        assert_eq!(by_job.id, "job-sw-1");
        assert_eq!(by_job.job_id.as_deref(), Some("job-sw-1"));
        assert_eq!(by_job.title, "Swarm: Phân tích thị trường");

        let by_swarm = storage.get_chat_session_by_swarm("sw-run-1").unwrap().unwrap();
        assert_eq!(by_swarm.id, "job-sw-1");

        let sessions = storage.list_chat_sessions(None).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "job-sw-1");

        let chat_jobs = storage.list_chat_jobs().unwrap();
        assert_eq!(chat_jobs.len(), 1);
        assert_eq!(chat_jobs[0].id, "job-sw-1");

        // Rename job synchronizes chat_sessions title.
        storage.rename_job("job-sw-1", "Báo cáo thị trường Q4").unwrap();
        let renamed = storage.get_chat_session_by_job("job-sw-1").unwrap().unwrap();
        assert_eq!(renamed.title, "Báo cáo thị trường Q4");

        // Deleting conversation records removes job, swarm_run, chat_session, and does not resurrect.
        storage.delete_conversation_records("job-sw-1").unwrap();
        assert!(storage.get_chat_session_by_job("job-sw-1").unwrap().is_none());
        assert!(storage.list_swarm_runs().unwrap().is_empty());
        assert_eq!(storage.backfill_swarm_chat_sessions().unwrap(), 0);
        assert!(storage.list_chat_sessions(None).unwrap().is_empty());
    }

    #[test]
    fn backfill_existing_swarm_runs_without_chat_sessions_on_migration_and_lazy_list() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("legacy_swarm.db");
        let snaps_dir = tmp.path().join("snaps");

        // Step 1: Open once to create schema, then insert legacy swarm_runs WITHOUT chat_sessions/chat_logs.
        {
            let storage = Storage::open(&db_path, &snaps_dir).unwrap();
            storage
                .with_conn(|conn| {
                    conn.execute_batch(
                        r#"
                        INSERT INTO jobs (
                            id, title, source, flow_id, workspace, input_path, status, tainted,
                            messages_json, active_servers_json, step_count, verify_attempts,
                            token_in, token_out, cost_usd, last_error, created_at, updated_at
                        ) VALUES (
                            'legacy-sw-job-1', 'Swarm: Giá dầu & vàng', 'swarm', NULL, '/ws/sw1', NULL,
                            'completed', 0,
                            '[{"role":"user","content":"Phân tích giá dầu"},{"role":"assistant","content":"Báo cáo giá dầu hoàn tất"}]',
                            '[]', 0, 0, 100, 50, 0.0, NULL,
                            '2026-12-20T10:00:00Z', '2026-12-20T10:15:00Z'
                        );
                        INSERT INTO swarm_runs (
                            id, job_id, user_prompt, goal, status, plan_json, selected_skills_json,
                            rework_round, max_rework_rounds, evaluation_score, evaluation_summary,
                            final_output, token_in, token_out, created_at, updated_at
                        ) VALUES (
                            'legacy-sw-run-1', 'legacy-sw-job-1', 'Phân tích giá dầu', 'Phân tích giá dầu',
                            'completed', NULL, '[]', 0, 2, 90, 'Good', 'Báo cáo giá dầu hoàn tất',
                            100, 50, '2026-12-20T10:00:00Z', '2026-12-20T10:15:00Z'
                        );
                        -- Orphan swarm_run with no matching jobs row (still must not violate FK).
                        INSERT INTO swarm_runs (
                            id, job_id, user_prompt, goal, status, plan_json, selected_skills_json,
                            rework_round, max_rework_rounds, evaluation_score, evaluation_summary,
                            final_output, token_in, token_out, created_at, updated_at
                        ) VALUES (
                            'orphan-sw-run-2', 'orphan-sw-job-2', 'Orphan prompt', 'Orphan goal',
                            'failed', NULL, '[]', 0, 2, NULL, NULL, NULL,
                            10, 5, '2026-12-19T08:00:00Z', '2026-12-19T08:05:00Z'
                        );
                        "#,
                    )?;
                    Ok(())
                })
                .unwrap();
        }

        // Step 2: Re-open Storage -> migrate_conn automatically backfills both swarm_runs.
        let storage = Storage::open(&db_path, &snaps_dir).unwrap();
        let sess1 = storage
            .get_chat_session_by_job("legacy-sw-job-1")
            .unwrap()
            .expect("legacy swarm job must have backfilled chat_session");
        assert_eq!(sess1.id, "legacy-sw-job-1");
        assert_eq!(sess1.job_id.as_deref(), Some("legacy-sw-job-1"));
        assert_eq!(sess1.title, "Swarm: Giá dầu & vàng");

        let logs1 = storage.list_chat_logs("legacy-sw-job-1").unwrap();
        assert_eq!(logs1.len(), 2);
        assert_eq!(logs1[0].role, "user");
        assert_eq!(logs1[0].content, "Phân tích giá dầu");
        assert_eq!(logs1[1].role, "assistant");
        assert_eq!(logs1[1].content, "Báo cáo giá dầu hoàn tất");

        let sess2 = storage
            .get_chat_session_by_swarm("orphan-sw-run-2")
            .unwrap()
            .expect("orphan swarm run must also have a chat_session");
        assert_eq!(sess2.id, "orphan-sw-job-2");
        assert_eq!(sess2.job_id, None);
        assert_eq!(sess2.title, "Swarm: Orphan prompt");

        // Step 3: Insert another raw swarm_run without reopening -> list_chat_sessions lazily links it.
        storage
            .with_conn(|conn| {
                conn.execute(
                    r#"
                    INSERT INTO swarm_runs (
                        id, job_id, user_prompt, goal, status, plan_json, selected_skills_json,
                        rework_round, max_rework_rounds, evaluation_score, evaluation_summary,
                        final_output, token_in, token_out, created_at, updated_at
                    ) VALUES (
                        'lazy-sw-run-3', 'lazy-sw-job-3', 'Lazy backfill prompt', 'Lazy goal',
                        'completed', NULL, '[]', 0, 2, 85, NULL, 'Lazy output',
                        20, 10, '2026-12-21T09:00:00Z', '2026-12-21T09:10:00Z'
                    )
                    "#,
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        let all_sessions = storage.list_chat_sessions(None).unwrap();
        assert_eq!(all_sessions.len(), 3);
        assert_eq!(all_sessions[0].id, "lazy-sw-job-3");
        assert_eq!(all_sessions[1].id, "legacy-sw-job-1");
        assert_eq!(all_sessions[2].id, "orphan-sw-job-2");

        // Idempotent second call creates 0 new rows.
        assert_eq!(storage.backfill_swarm_chat_sessions().unwrap(), 0);
    }
}
