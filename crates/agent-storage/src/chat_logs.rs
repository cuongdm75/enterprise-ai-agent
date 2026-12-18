use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{Result, Storage, parse_dt};

const CHAT_SESSION_COLS: &str =
    "id, job_id, workspace_id, title, model_route, status, created_at, updated_at";

const CHAT_LOG_COLS: &str = "id, session_id, turn_no, role, content, tool_name, \
    tool_args_json, tool_result_summary, is_error, latency_ms, created_at";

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
        }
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

    /// Lists chat sessions, optionally filtered by `workspace_id`, newest first.
    pub fn list_chat_sessions(&self, workspace_id: Option<&str>) -> Result<Vec<ChatSession>> {
        let conn = self.lock_conn()?;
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
                id, title, status, created_at, updated_at
            ) VALUES (?1, ?1, 'active', ?2, ?2)
            "#,
            params![entry.session_id, created_str],
        )?;
        tx.execute(
            "UPDATE chat_sessions SET updated_at = ?2 WHERE id = ?1",
            params![entry.session_id, created_str],
        )?;
        tx.execute(
            r#"
            INSERT INTO chat_logs (
                session_id, turn_no, role, content, tool_name,
                tool_args_json, tool_result_summary, is_error, latency_ms, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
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
}
