use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{Result, Storage, parse_dt};

const PIN_COLS: &str = "id, server_id, action_name, schema_hash, description_preview, status, approved_by, created_at, updated_at";
const AUDIT_COLS: &str =
    "id, job_id, event_kind, severity, server_id, action_name, summary, details_json, created_at";

/// Approval state for a pinned MCP action schema in `eaa_system.db`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpSchemaPinStatus {
    Approved,
    Quarantined,
    Revoked,
}

impl McpSchemaPinStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Quarantined => "quarantined",
            Self::Revoked => "revoked",
        }
    }

    pub fn from_db(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "quarantined" => Self::Quarantined,
            "revoked" => Self::Revoked,
            _ => Self::Approved,
        }
    }
}

/// Durable record of a pinned MCP server action schema hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSchemaPinRecord {
    pub id: String,
    pub server_id: String,
    pub action_name: String,
    pub schema_hash: String,
    pub description_preview: String,
    pub status: McpSchemaPinStatus,
    pub approved_by: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Input payload for upserting an MCP action schema pin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewMcpSchemaPin {
    pub id: Option<String>,
    pub server_id: String,
    pub action_name: String,
    pub schema_hash: String,
    pub description_preview: String,
    pub status: McpSchemaPinStatus,
    pub approved_by: Option<String>,
}

impl NewMcpSchemaPin {
    pub fn new(
        server_id: impl Into<String>,
        action_name: impl Into<String>,
        schema_hash: impl Into<String>,
    ) -> Self {
        Self {
            id: None,
            server_id: server_id.into(),
            action_name: action_name.into(),
            schema_hash: schema_hash.into(),
            description_preview: String::new(),
            status: McpSchemaPinStatus::Approved,
            approved_by: None,
        }
    }
}

/// Durable security audit event stored in `eaa_system.db` (`security_audit_events`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityAuditEvent {
    pub id: i64,
    pub job_id: Option<String>,
    pub event_kind: String,
    pub severity: String,
    pub server_id: Option<String>,
    pub action_name: Option<String>,
    pub summary: String,
    pub details_json: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// Input payload for recording a new security audit event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewSecurityAuditEvent {
    pub job_id: Option<String>,
    pub event_kind: String,
    pub severity: String,
    pub server_id: Option<String>,
    pub action_name: Option<String>,
    pub summary: String,
    pub details_json: Option<String>,
}

impl NewSecurityAuditEvent {
    pub fn new(event_kind: impl Into<String>, summary: impl Into<String>) -> Self {
        Self {
            job_id: None,
            event_kind: event_kind.into(),
            severity: "warn".to_string(),
            server_id: None,
            action_name: None,
            summary: summary.into(),
            details_json: None,
        }
    }
}

fn row_to_pin(row: &rusqlite::Row<'_>) -> rusqlite::Result<McpSchemaPinRecord> {
    let status_raw: String = row.get(5)?;
    let created_raw: String = row.get(7)?;
    let updated_raw: String = row.get(8)?;
    Ok(McpSchemaPinRecord {
        id: row.get(0)?,
        server_id: row.get(1)?,
        action_name: row.get(2)?,
        schema_hash: row.get(3)?,
        description_preview: row.get(4)?,
        status: McpSchemaPinStatus::from_db(&status_raw),
        approved_by: row.get(6)?,
        created_at: parse_dt(&created_raw),
        updated_at: parse_dt(&updated_raw),
    })
}

fn row_to_audit_event(row: &rusqlite::Row<'_>) -> rusqlite::Result<SecurityAuditEvent> {
    let created_raw: String = row.get(8)?;
    Ok(SecurityAuditEvent {
        id: row.get(0)?,
        job_id: row.get(1)?,
        event_kind: row.get(2)?,
        severity: row.get(3)?,
        server_id: row.get(4)?,
        action_name: row.get(5)?,
        summary: row.get(6)?,
        details_json: row.get(7)?,
        created_at: parse_dt(&created_raw),
    })
}

impl Storage {
    /// Inserts or updates a durable MCP action schema pin keyed by `(server_id, action_name)`.
    pub fn upsert_mcp_schema_pin(&self, pin: &NewMcpSchemaPin) -> Result<McpSchemaPinRecord> {
        let server_id = pin.server_id.trim();
        let action_name = pin.action_name.trim();
        let schema_hash = pin.schema_hash.trim();
        let approved_by = pin
            .approved_by
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let id = pin
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let now_str = Utc::now().to_rfc3339();

        let conn = self.lock_conn()?;
        conn.execute(
            r#"
            INSERT INTO mcp_schema_pins (
                id, server_id, action_name, schema_hash, description_preview,
                status, approved_by, created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
            ON CONFLICT(server_id, action_name) DO UPDATE SET
                schema_hash = excluded.schema_hash,
                description_preview = excluded.description_preview,
                status = excluded.status,
                approved_by = COALESCE(excluded.approved_by, mcp_schema_pins.approved_by),
                updated_at = excluded.updated_at
            "#,
            params![
                id,
                server_id,
                action_name,
                schema_hash,
                pin.description_preview,
                pin.status.as_str(),
                approved_by,
                now_str,
            ],
        )?;

        let sql = format!(
            "SELECT {PIN_COLS} FROM mcp_schema_pins WHERE server_id = ?1 AND action_name = ?2"
        );
        let record = conn.query_row(&sql, params![server_id, action_name], row_to_pin)?;
        Ok(record)
    }

    /// Fetches a single MCP action schema pin by `(server_id, action_name)`.
    pub fn get_mcp_schema_pin(
        &self,
        server_id: &str,
        action_name: &str,
    ) -> Result<Option<McpSchemaPinRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {PIN_COLS} FROM mcp_schema_pins WHERE server_id = ?1 AND action_name = ?2"
        );
        let record = conn
            .query_row(
                &sql,
                params![server_id.trim(), action_name.trim()],
                row_to_pin,
            )
            .optional()?;
        Ok(record)
    }

    /// Lists MCP action schema pins, optionally filtered by `server_id` and/or `status`.
    pub fn list_mcp_schema_pins(
        &self,
        server_id: Option<&str>,
        status: Option<McpSchemaPinStatus>,
    ) -> Result<Vec<McpSchemaPinRecord>> {
        let conn = self.lock_conn()?;
        let server_filter = server_id.map(str::trim).filter(|s| !s.is_empty());
        let mut out = Vec::new();
        match (server_filter, status) {
            (Some(srv), Some(st)) => {
                let sql = format!(
                    "SELECT {PIN_COLS} FROM mcp_schema_pins \
                     WHERE server_id = ?1 AND status = ?2 \
                     ORDER BY server_id ASC, action_name ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![srv, st.as_str()], row_to_pin)?;
                for row in rows {
                    out.push(row?);
                }
            }
            (Some(srv), None) => {
                let sql = format!(
                    "SELECT {PIN_COLS} FROM mcp_schema_pins \
                     WHERE server_id = ?1 \
                     ORDER BY server_id ASC, action_name ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![srv], row_to_pin)?;
                for row in rows {
                    out.push(row?);
                }
            }
            (None, Some(st)) => {
                let sql = format!(
                    "SELECT {PIN_COLS} FROM mcp_schema_pins \
                     WHERE status = ?1 \
                     ORDER BY server_id ASC, action_name ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![st.as_str()], row_to_pin)?;
                for row in rows {
                    out.push(row?);
                }
            }
            (None, None) => {
                let sql = format!(
                    "SELECT {PIN_COLS} FROM mcp_schema_pins \
                     ORDER BY server_id ASC, action_name ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map([], row_to_pin)?;
                for row in rows {
                    out.push(row?);
                }
            }
        }
        Ok(out)
    }

    /// Deletes an MCP action schema pin by `(server_id, action_name)`. Returns `true` if a row was removed.
    pub fn delete_mcp_schema_pin(&self, server_id: &str, action_name: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "DELETE FROM mcp_schema_pins WHERE server_id = ?1 AND action_name = ?2",
            params![server_id.trim(), action_name.trim()],
        )?;
        Ok(affected > 0)
    }

    /// Appends a durable security audit event to `security_audit_events`.
    pub fn record_security_audit_event(
        &self,
        event: &NewSecurityAuditEvent,
    ) -> Result<SecurityAuditEvent> {
        let severity = match event.severity.trim().to_ascii_lowercase().as_str() {
            "info" => "info",
            "critical" => "critical",
            "error" => "error",
            _ => "warn",
        };
        let now_str = Utc::now().to_rfc3339();
        let job_id = event
            .job_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let server_id = event
            .server_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let action_name = event
            .action_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let conn = self.lock_conn()?;
        conn.execute(
            r#"
            INSERT INTO security_audit_events (
                job_id, event_kind, severity, server_id, action_name,
                summary, details_json, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
            "#,
            params![
                job_id,
                event.event_kind.trim(),
                severity,
                server_id,
                action_name,
                event.summary,
                event.details_json,
                now_str,
            ],
        )?;
        let row_id = conn.last_insert_rowid();
        let sql = format!("SELECT {AUDIT_COLS} FROM security_audit_events WHERE id = ?1");
        let saved = conn.query_row(&sql, params![row_id], row_to_audit_event)?;
        Ok(saved)
    }

    /// Lists recent security audit events, optionally filtered by `job_id`, newest first.
    pub fn list_security_audit_events(
        &self,
        job_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SecurityAuditEvent>> {
        let cap = limit.clamp(1, 1000) as i64;
        let conn = self.lock_conn()?;
        let job_filter = job_id.map(str::trim).filter(|s| !s.is_empty());
        let mut out = Vec::new();
        if let Some(jid) = job_filter {
            let sql = format!(
                "SELECT {AUDIT_COLS} FROM security_audit_events \
                 WHERE job_id = ?1 \
                 ORDER BY id DESC LIMIT ?2"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![jid, cap], row_to_audit_event)?;
            for row in rows {
                out.push(row?);
            }
        } else {
            let sql = format!(
                "SELECT {AUDIT_COLS} FROM security_audit_events \
                 ORDER BY id DESC LIMIT ?1"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![cap], row_to_audit_event)?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn mcp_schema_pins_and_security_audit_events_crud_roundtrip() {
        let tmp = tempdir().unwrap();
        let storage = Storage::open(
            &tmp.path().join("eaa_system.db"),
            &tmp.path().join("snapshots"),
        )
        .unwrap();

        assert!(storage.list_mcp_schema_pins(None, None).unwrap().is_empty());
        assert!(storage.get_mcp_schema_pin("jira", "create_issue").unwrap().is_none());

        let mut pin = NewMcpSchemaPin::new("jira", "create_issue", "sha256:abc123");
        pin.description_preview = "Create a Jira issue".to_string();
        pin.approved_by = Some("admin".to_string());
        let inserted = storage.upsert_mcp_schema_pin(&pin).unwrap();
        assert_eq!(inserted.server_id, "jira");
        assert_eq!(inserted.action_name, "create_issue");
        assert_eq!(inserted.schema_hash, "sha256:abc123");
        assert_eq!(inserted.status, McpSchemaPinStatus::Approved);
        assert_eq!(inserted.approved_by.as_deref(), Some("admin"));

        // Conflict update quarantines and preserves approved_by when omitted
        let mut updated_pin = NewMcpSchemaPin::new("jira", "create_issue", "sha256:def456");
        updated_pin.description_preview = "Modified description".to_string();
        updated_pin.status = McpSchemaPinStatus::Quarantined;
        let updated = storage.upsert_mcp_schema_pin(&updated_pin).unwrap();
        assert_eq!(updated.schema_hash, "sha256:def456");
        assert_eq!(updated.status, McpSchemaPinStatus::Quarantined);
        assert_eq!(updated.approved_by.as_deref(), Some("admin"));

        let mut second = NewMcpSchemaPin::new("slack", "post_message", "sha256:999");
        second.status = McpSchemaPinStatus::Revoked;
        storage.upsert_mcp_schema_pin(&second).unwrap();

        assert_eq!(storage.list_mcp_schema_pins(None, None).unwrap().len(), 2);
        assert_eq!(
            storage.list_mcp_schema_pins(Some("jira"), None).unwrap().len(),
            1
        );
        assert_eq!(
            storage
                .list_mcp_schema_pins(None, Some(McpSchemaPinStatus::Quarantined))
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            storage
                .list_mcp_schema_pins(Some("slack"), Some(McpSchemaPinStatus::Revoked))
                .unwrap()
                .len(),
            1
        );
        assert!(storage.get_mcp_schema_pin("jira", "create_issue").unwrap().is_some());

        assert!(storage.delete_mcp_schema_pin("jira", "create_issue").unwrap());
        assert!(!storage.delete_mcp_schema_pin("jira", "create_issue").unwrap());
        assert!(storage.get_mcp_schema_pin("jira", "create_issue").unwrap().is_none());

        // Security audit events CRUD
        let mut ev1 = NewSecurityAuditEvent::new("ssrf_blocked", "Blocked metadata IP fetch");
        ev1.job_id = Some("job-1".to_string());
        ev1.severity = "critical".to_string();
        ev1.server_id = Some("research".to_string());
        ev1.action_name = Some("web_read_urls".to_string());
        ev1.details_json = Some(r#"{"url":"http://169.254.169.254/latest/meta-data/"}"#.to_string());
        let saved1 = storage.record_security_audit_event(&ev1).unwrap();
        assert_eq!(saved1.severity, "critical");
        assert_eq!(saved1.job_id.as_deref(), Some("job-1"));

        let mut ev2 = NewSecurityAuditEvent::new("schema_drift", "Quarantined changed schema");
        ev2.job_id = Some("job-2".to_string());
        let saved2 = storage.record_security_audit_event(&ev2).unwrap();
        assert_eq!(saved2.severity, "warn");
        assert!(saved2.id > saved1.id);

        let all = storage.list_security_audit_events(None, 10).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].id, saved2.id);
        assert_eq!(all[1].id, saved1.id);

        let j1 = storage.list_security_audit_events(Some("job-1"), 10).unwrap();
        assert_eq!(j1.len(), 1);
        assert_eq!(j1[0].event_kind, "ssrf_blocked");
    }

    #[test]
    fn security_tables_and_indexes_contain_zero_tool_substring() {
        let tmp = tempdir().unwrap();
        let storage = Storage::open(
            &tmp.path().join("eaa_system.db"),
            &tmp.path().join("snapshots"),
        )
        .unwrap();

        let objects: Vec<(String, String)> = storage
            .with_conn(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT type, name FROM sqlite_master \
                     WHERE name LIKE '%mcp_schema_pins%' OR name LIKE '%security_audit_events%' \
                     ORDER BY name",
                )?;
                let rows =
                    stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
                let mut items = Vec::new();
                for row in rows {
                    items.push(row?);
                }
                Ok(items)
            })
            .unwrap();

        assert!(objects.iter().any(|(t, n)| t == "table" && n == "mcp_schema_pins"));
        assert!(objects.iter().any(|(t, n)| t == "index" && n == "idx_mcp_schema_pins_server"));
        assert!(objects.iter().any(|(t, n)| t == "table" && n == "security_audit_events"));
        assert!(objects.iter().any(|(t, n)| t == "index" && n == "idx_security_audit_events_created"));
        assert!(objects.iter().any(|(t, n)| t == "index" && n == "idx_security_audit_events_job"));

        for (obj_type, name) in &objects {
            assert!(
                !name.to_ascii_lowercase().contains("tool"),
                "new sqlite_master {obj_type} `{name}` must not contain substring 'tool'"
            );
        }
    }
}
