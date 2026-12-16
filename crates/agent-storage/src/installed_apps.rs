use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{Result, Storage, StorageError, parse_dt};

const INSTALLED_APP_COLS: &str = "app_name, domain, cli_path, mcp_endpoint, version_hash, \
    batch_transport, last_indexed_at, status, metadata_json";

const COMMAND_INDEX_COLS: &str = "id, app_name, domain_scope, action_group, command_name, \
    execution_mode, summary, schema_json, batch_schema_json, updated_at";

const MCP_TOOL_COLS: &str = "full_name, app_name, tool_name, domain_scope, action_group, \
    execution_mode, read_only, schema_json, updated_at";

const ROUTING_TELEMETRY_COLS: &str = "id, ts, domain_scope, app_name, routing_tier, \
    execution_mode, used_fallback, latency_ms, est_tokens_saved, success, error_summary";

/// Lifecycle status of an installed Craft app in `installed_apps`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstalledAppStatus {
    #[default]
    Active,
    Missing,
    Dormant,
}

impl InstalledAppStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Missing => "missing",
            Self::Dormant => "dormant",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "active" => Some(Self::Active),
            "missing" => Some(Self::Missing),
            "dormant" => Some(Self::Dormant),
            _ => None,
        }
    }
}

/// Persisted row in `installed_apps`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledApp {
    pub app_name: String,
    pub domain: String,
    pub cli_path: Option<String>,
    pub mcp_endpoint: Option<String>,
    pub version_hash: String,
    pub batch_transport: String,
    pub last_indexed_at: Option<DateTime<Utc>>,
    pub status: InstalledAppStatus,
    pub metadata_json: Option<String>,
}

impl InstalledApp {
    /// Creates an active [`InstalledApp`] with `batch_transport = "none"` and optional fields unset.
    pub fn new(
        app_name: impl Into<String>,
        domain: impl Into<String>,
        version_hash: impl Into<String>,
    ) -> Self {
        Self {
            app_name: app_name.into(),
            domain: domain.into(),
            cli_path: None,
            mcp_endpoint: None,
            version_hash: version_hash.into(),
            batch_transport: "none".to_string(),
            last_indexed_at: None,
            status: InstalledAppStatus::Active,
            metadata_json: None,
        }
    }
}

/// Persisted CLI command index entry in `command_index`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandIndexEntry {
    pub id: String,
    pub app_name: String,
    pub domain_scope: String,
    pub action_group: String,
    pub command_name: String,
    pub execution_mode: String,
    pub summary: String,
    pub schema_json: Option<String>,
    pub batch_schema_json: Option<String>,
    pub updated_at: DateTime<Utc>,
}

/// Persisted MCP tool index entry in `mcp_tools`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpToolEntry {
    pub full_name: String,
    pub app_name: String,
    pub tool_name: String,
    pub domain_scope: String,
    pub action_group: String,
    pub execution_mode: String,
    pub read_only: bool,
    pub schema_json: Option<String>,
    pub updated_at: DateTime<Utc>,
}

/// Report returned by [`Storage::disable_app_tools`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisabledAppToolsCount {
    pub commands_removed: usize,
    pub mcp_tools_removed: usize,
}

/// Input payload for inserting a row into `routing_telemetry`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewRoutingTelemetry {
    pub ts: Option<DateTime<Utc>>,
    pub domain_scope: String,
    pub app_name: Option<String>,
    pub routing_tier: String,
    pub execution_mode: String,
    pub used_fallback: bool,
    pub latency_ms: i64,
    pub est_tokens_saved: i64,
    pub success: bool,
    pub error_summary: Option<String>,
}

/// Persisted row in `routing_telemetry`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingTelemetryEntry {
    pub id: i64,
    pub ts: DateTime<Utc>,
    pub domain_scope: String,
    pub app_name: Option<String>,
    pub routing_tier: String,
    pub execution_mode: String,
    pub used_fallback: bool,
    pub latency_ms: i64,
    pub est_tokens_saved: i64,
    pub success: bool,
    pub error_summary: Option<String>,
}

/// Aggregated routing telemetry metrics grouped by `(domain_scope, execution_mode)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutingTelemetryAggregate {
    pub domain_scope: String,
    pub execution_mode: String,
    pub total_calls: i64,
    pub success_calls: i64,
    pub fallback_calls: i64,
    pub avg_latency_ms: f64,
    pub total_est_tokens_saved: i64,
}

impl Storage {
    /// Inserts or updates an installed app without triggering `ON DELETE CASCADE` on child tables.
    pub fn upsert_installed_app(&self, app: &InstalledApp) -> Result<()> {
        let conn = self.lock_conn()?;
        let batch_transport = if app.batch_transport.trim().is_empty() {
            "none"
        } else {
            app.batch_transport.as_str()
        };
        let last_indexed_at = app.last_indexed_at.map(|dt| dt.to_rfc3339());
        conn.execute(
            r#"
            INSERT INTO installed_apps (
                app_name, domain, cli_path, mcp_endpoint, version_hash,
                batch_transport, last_indexed_at, status, metadata_json
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            ON CONFLICT(app_name) DO UPDATE SET
                domain = excluded.domain,
                cli_path = excluded.cli_path,
                mcp_endpoint = excluded.mcp_endpoint,
                version_hash = excluded.version_hash,
                batch_transport = excluded.batch_transport,
                last_indexed_at = excluded.last_indexed_at,
                status = excluded.status,
                metadata_json = excluded.metadata_json
            "#,
            params![
                app.app_name,
                app.domain,
                app.cli_path,
                app.mcp_endpoint,
                app.version_hash,
                batch_transport,
                last_indexed_at,
                app.status.as_str(),
                app.metadata_json,
            ],
        )?;
        Ok(())
    }

    /// Fetches a single installed app by `app_name`.
    pub fn get_installed_app(&self, app_name: &str) -> Result<Option<InstalledApp>> {
        let conn = self.lock_conn()?;
        let sql = format!("SELECT {INSTALLED_APP_COLS} FROM installed_apps WHERE app_name = ?1");
        let row = conn
            .query_row(&sql, params![app_name], row_to_installed_app)
            .optional()?;
        Ok(row)
    }

    /// Lists installed apps optionally filtered by `status_filter`, ordered by `app_name ASC`.
    pub fn list_installed_apps(
        &self,
        status_filter: Option<InstalledAppStatus>,
    ) -> Result<Vec<InstalledApp>> {
        let conn = self.lock_conn()?;
        let mut out = Vec::new();
        match status_filter {
            Some(status) => {
                let sql = format!(
                    "SELECT {INSTALLED_APP_COLS} FROM installed_apps \
                     WHERE status = ?1 ORDER BY app_name ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![status.as_str()], row_to_installed_app)?;
                for row in rows {
                    out.push(row?);
                }
            }
            None => {
                let sql = format!(
                    "SELECT {INSTALLED_APP_COLS} FROM installed_apps ORDER BY app_name ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map([], row_to_installed_app)?;
                for row in rows {
                    out.push(row?);
                }
            }
        }
        Ok(out)
    }

    /// Updates the lifecycle status of `app_name` in `installed_apps`.
    pub fn set_installed_app_status(
        &self,
        app_name: &str,
        status: InstalledAppStatus,
    ) -> Result<()> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE installed_apps SET status = ?2 WHERE app_name = ?1",
            params![app_name, status.as_str()],
        )?;
        if affected == 0 {
            return Err(StorageError::InstalledAppNotFound(app_name.to_string()));
        }
        Ok(())
    }

    /// Deletes an installed app (cascading to `command_index` and `mcp_tools`).
    /// Returns `true` if a row was deleted.
    pub fn delete_installed_app(&self, app_name: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "DELETE FROM installed_apps WHERE app_name = ?1",
            params![app_name],
        )?;
        Ok(affected > 0)
    }

    /// Atomically replaces all `command_index` rows for `app_name` inside a transaction.
    /// Returns the number of inserted commands.
    pub fn replace_app_commands(
        &self,
        app_name: &str,
        commands: &[CommandIndexEntry],
    ) -> Result<usize> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        ensure_installed_app_exists(&tx, app_name)?;

        tx.execute(
            "DELETE FROM command_index WHERE app_name = ?1",
            params![app_name],
        )?;

        {
            let mut stmt = tx.prepare(
                r#"
                INSERT INTO command_index (
                    id, app_name, domain_scope, action_group, command_name,
                    execution_mode, summary, schema_json, batch_schema_json, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                "#,
            )?;
            for cmd in commands {
                stmt.execute(params![
                    cmd.id,
                    app_name,
                    cmd.domain_scope,
                    cmd.action_group,
                    cmd.command_name,
                    cmd.execution_mode,
                    cmd.summary,
                    cmd.schema_json,
                    cmd.batch_schema_json,
                    cmd.updated_at.to_rfc3339(),
                ])?;
            }
        }

        tx.commit()?;
        Ok(commands.len())
    }

    /// Lists indexed CLI commands, optionally filtered to a single `app_name`.
    pub fn list_app_commands(&self, app_name: Option<&str>) -> Result<Vec<CommandIndexEntry>> {
        let conn = self.lock_conn()?;
        let mut out = Vec::new();
        match app_name {
            Some(app) => {
                let sql = format!(
                    "SELECT {COMMAND_INDEX_COLS} FROM command_index \
                     WHERE app_name = ?1 ORDER BY command_name ASC, id ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![app], row_to_command_index)?;
                for row in rows {
                    out.push(row?);
                }
            }
            None => {
                let sql = format!(
                    "SELECT {COMMAND_INDEX_COLS} FROM command_index \
                     ORDER BY app_name ASC, command_name ASC, id ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map([], row_to_command_index)?;
                for row in rows {
                    out.push(row?);
                }
            }
        }
        Ok(out)
    }

    /// Lists indexed CLI commands belonging to `active` apps for a given `domain_scope` and
    /// optional `action_group`.
    pub fn list_active_commands_by_scope(
        &self,
        domain_scope: &str,
        action_group: Option<&str>,
    ) -> Result<Vec<CommandIndexEntry>> {
        let conn = self.lock_conn()?;
        let mut out = Vec::new();
        match action_group {
            Some(group) => {
                let mut stmt = conn.prepare(
                    r#"
                    SELECT c.id, c.app_name, c.domain_scope, c.action_group, c.command_name,
                           c.execution_mode, c.summary, c.schema_json, c.batch_schema_json, c.updated_at
                    FROM command_index c
                    INNER JOIN installed_apps a ON a.app_name = c.app_name
                    WHERE a.status = 'active'
                      AND c.domain_scope = ?1
                      AND c.action_group = ?2
                    ORDER BY c.app_name ASC, c.command_name ASC, c.id ASC
                    "#,
                )?;
                let rows = stmt.query_map(params![domain_scope, group], row_to_command_index)?;
                for row in rows {
                    out.push(row?);
                }
            }
            None => {
                let mut stmt = conn.prepare(
                    r#"
                    SELECT c.id, c.app_name, c.domain_scope, c.action_group, c.command_name,
                           c.execution_mode, c.summary, c.schema_json, c.batch_schema_json, c.updated_at
                    FROM command_index c
                    INNER JOIN installed_apps a ON a.app_name = c.app_name
                    WHERE a.status = 'active'
                      AND c.domain_scope = ?1
                    ORDER BY c.app_name ASC, c.command_name ASC, c.id ASC
                    "#,
                )?;
                let rows = stmt.query_map(params![domain_scope], row_to_command_index)?;
                for row in rows {
                    out.push(row?);
                }
            }
        }
        Ok(out)
    }

    /// Atomically replaces all `mcp_tools` rows for `app_name` inside a transaction.
    /// Returns the number of inserted MCP tools.
    pub fn replace_app_mcp_tools(
        &self,
        app_name: &str,
        tools: &[McpToolEntry],
    ) -> Result<usize> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        ensure_installed_app_exists(&tx, app_name)?;

        tx.execute(
            "DELETE FROM mcp_tools WHERE app_name = ?1",
            params![app_name],
        )?;

        {
            let mut stmt = tx.prepare(
                r#"
                INSERT INTO mcp_tools (
                    full_name, app_name, tool_name, domain_scope, action_group,
                    execution_mode, read_only, schema_json, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                "#,
            )?;
            for tool in tools {
                stmt.execute(params![
                    tool.full_name,
                    app_name,
                    tool.tool_name,
                    tool.domain_scope,
                    tool.action_group,
                    tool.execution_mode,
                    if tool.read_only { 1 } else { 0 },
                    tool.schema_json,
                    tool.updated_at.to_rfc3339(),
                ])?;
            }
        }

        tx.commit()?;
        Ok(tools.len())
    }

    /// Lists indexed MCP tools, optionally filtered to a single `app_name`.
    pub fn list_app_mcp_tools(&self, app_name: Option<&str>) -> Result<Vec<McpToolEntry>> {
        let conn = self.lock_conn()?;
        let mut out = Vec::new();
        match app_name {
            Some(app) => {
                let sql = format!(
                    "SELECT {MCP_TOOL_COLS} FROM mcp_tools \
                     WHERE app_name = ?1 ORDER BY full_name ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![app], row_to_mcp_tool)?;
                for row in rows {
                    out.push(row?);
                }
            }
            None => {
                let sql = format!(
                    "SELECT {MCP_TOOL_COLS} FROM mcp_tools ORDER BY app_name ASC, full_name ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map([], row_to_mcp_tool)?;
                for row in rows {
                    out.push(row?);
                }
            }
        }
        Ok(out)
    }

    /// Lists indexed MCP tools belonging to `active` apps for a given `domain_scope` and
    /// optional `action_group`.
    pub fn list_active_mcp_tools_by_scope(
        &self,
        domain_scope: &str,
        action_group: Option<&str>,
    ) -> Result<Vec<McpToolEntry>> {
        let conn = self.lock_conn()?;
        let mut out = Vec::new();
        match action_group {
            Some(group) => {
                let mut stmt = conn.prepare(
                    r#"
                    SELECT t.full_name, t.app_name, t.tool_name, t.domain_scope, t.action_group,
                           t.execution_mode, t.read_only, t.schema_json, t.updated_at
                    FROM mcp_tools t
                    INNER JOIN installed_apps a ON a.app_name = t.app_name
                    WHERE a.status = 'active'
                      AND t.domain_scope = ?1
                      AND t.action_group = ?2
                    ORDER BY t.app_name ASC, t.full_name ASC
                    "#,
                )?;
                let rows = stmt.query_map(params![domain_scope, group], row_to_mcp_tool)?;
                for row in rows {
                    out.push(row?);
                }
            }
            None => {
                let mut stmt = conn.prepare(
                    r#"
                    SELECT t.full_name, t.app_name, t.tool_name, t.domain_scope, t.action_group,
                           t.execution_mode, t.read_only, t.schema_json, t.updated_at
                    FROM mcp_tools t
                    INNER JOIN installed_apps a ON a.app_name = t.app_name
                    WHERE a.status = 'active'
                      AND t.domain_scope = ?1
                    ORDER BY t.app_name ASC, t.full_name ASC
                    "#,
                )?;
                let rows = stmt.query_map(params![domain_scope], row_to_mcp_tool)?;
                for row in rows {
                    out.push(row?);
                }
            }
        }
        Ok(out)
    }

    /// Atomically transitions `app_name` to `status` (typically [`InstalledAppStatus::Missing`]
    /// or [`InstalledAppStatus::Dormant`]) and purges all indexed `command_index` and `mcp_tools`
    /// rows for that app inside a single transaction.
    pub fn disable_app_tools(
        &self,
        app_name: &str,
        status: InstalledAppStatus,
    ) -> Result<DisabledAppToolsCount> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;

        let updated = tx.execute(
            "UPDATE installed_apps SET status = ?2 WHERE app_name = ?1",
            params![app_name, status.as_str()],
        )?;
        if updated == 0 {
            return Err(StorageError::InstalledAppNotFound(app_name.to_string()));
        }

        let commands_removed = tx.execute(
            "DELETE FROM command_index WHERE app_name = ?1",
            params![app_name],
        )?;
        let mcp_tools_removed = tx.execute(
            "DELETE FROM mcp_tools WHERE app_name = ?1",
            params![app_name],
        )?;
        tx.execute(
            "DELETE FROM tool_embeddings WHERE app_name = ?1",
            params![app_name],
        )?;

        tx.commit()?;
        Ok(DisabledAppToolsCount {
            commands_removed,
            mcp_tools_removed,
        })
    }

    /// Inserts a routing telemetry event into `routing_telemetry` and returns the stored row.
    pub fn insert_routing_telemetry(
        &self,
        entry: &NewRoutingTelemetry,
    ) -> Result<RoutingTelemetryEntry> {
        let conn = self.lock_conn()?;
        let ts = entry.ts.unwrap_or_else(Utc::now);
        let ts_str = ts.to_rfc3339();
        conn.execute(
            r#"
            INSERT INTO routing_telemetry (
                ts, domain_scope, app_name, routing_tier, execution_mode,
                used_fallback, latency_ms, est_tokens_saved, success, error_summary
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            "#,
            params![
                ts_str,
                entry.domain_scope,
                entry.app_name,
                entry.routing_tier,
                entry.execution_mode,
                if entry.used_fallback { 1 } else { 0 },
                entry.latency_ms,
                entry.est_tokens_saved,
                if entry.success { 1 } else { 0 },
                entry.error_summary,
            ],
        )?;
        let id = conn.last_insert_rowid();
        Ok(RoutingTelemetryEntry {
            id,
            ts,
            domain_scope: entry.domain_scope.clone(),
            app_name: entry.app_name.clone(),
            routing_tier: entry.routing_tier.clone(),
            execution_mode: entry.execution_mode.clone(),
            used_fallback: entry.used_fallback,
            latency_ms: entry.latency_ms,
            est_tokens_saved: entry.est_tokens_saved,
            success: entry.success,
            error_summary: entry.error_summary.clone(),
        })
    }

    /// Lists recent `routing_telemetry` rows, optionally filtered by `domain_scope`, newest first.
    pub fn list_routing_telemetry(
        &self,
        domain_scope: Option<&str>,
        limit: usize,
    ) -> Result<Vec<RoutingTelemetryEntry>> {
        let conn = self.lock_conn()?;
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut out = Vec::new();
        match domain_scope {
            Some(scope) => {
                let sql = format!(
                    "SELECT {ROUTING_TELEMETRY_COLS} FROM routing_telemetry \
                     WHERE domain_scope = ?1 ORDER BY ts DESC, id DESC LIMIT ?2"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![scope, limit_i64], row_to_routing_telemetry)?;
                for row in rows {
                    out.push(row?);
                }
            }
            None => {
                let sql = format!(
                    "SELECT {ROUTING_TELEMETRY_COLS} FROM routing_telemetry \
                     ORDER BY ts DESC, id DESC LIMIT ?1"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![limit_i64], row_to_routing_telemetry)?;
                for row in rows {
                    out.push(row?);
                }
            }
        }
        Ok(out)
    }

    /// Aggregates `routing_telemetry` by `(domain_scope, execution_mode)` with optional
    /// `domain_scope` and `since` filters.
    pub fn aggregate_routing_telemetry(
        &self,
        domain_scope: Option<&str>,
        since: Option<DateTime<Utc>>,
    ) -> Result<Vec<RoutingTelemetryAggregate>> {
        let conn = self.lock_conn()?;
        let since_str = since.map(|dt| dt.to_rfc3339());
        let mut out = Vec::new();

        match (domain_scope, since_str.as_deref()) {
            (Some(scope), Some(since_ts)) => {
                let mut stmt = conn.prepare(
                    r#"
                    SELECT domain_scope, execution_mode,
                           COUNT(*) AS total_calls,
                           COALESCE(SUM(CASE WHEN success != 0 THEN 1 ELSE 0 END), 0) AS success_calls,
                           COALESCE(SUM(CASE WHEN used_fallback != 0 THEN 1 ELSE 0 END), 0) AS fallback_calls,
                           COALESCE(AVG(CAST(latency_ms AS REAL)), 0.0) AS avg_latency_ms,
                           COALESCE(SUM(est_tokens_saved), 0) AS total_est_tokens_saved
                    FROM routing_telemetry
                    WHERE domain_scope = ?1 AND ts >= ?2
                    GROUP BY domain_scope, execution_mode
                    ORDER BY domain_scope ASC, execution_mode ASC
                    "#,
                )?;
                let rows =
                    stmt.query_map(params![scope, since_ts], row_to_routing_telemetry_agg)?;
                for row in rows {
                    out.push(row?);
                }
            }
            (Some(scope), None) => {
                let mut stmt = conn.prepare(
                    r#"
                    SELECT domain_scope, execution_mode,
                           COUNT(*) AS total_calls,
                           COALESCE(SUM(CASE WHEN success != 0 THEN 1 ELSE 0 END), 0) AS success_calls,
                           COALESCE(SUM(CASE WHEN used_fallback != 0 THEN 1 ELSE 0 END), 0) AS fallback_calls,
                           COALESCE(AVG(CAST(latency_ms AS REAL)), 0.0) AS avg_latency_ms,
                           COALESCE(SUM(est_tokens_saved), 0) AS total_est_tokens_saved
                    FROM routing_telemetry
                    WHERE domain_scope = ?1
                    GROUP BY domain_scope, execution_mode
                    ORDER BY domain_scope ASC, execution_mode ASC
                    "#,
                )?;
                let rows = stmt.query_map(params![scope], row_to_routing_telemetry_agg)?;
                for row in rows {
                    out.push(row?);
                }
            }
            (None, Some(since_ts)) => {
                let mut stmt = conn.prepare(
                    r#"
                    SELECT domain_scope, execution_mode,
                           COUNT(*) AS total_calls,
                           COALESCE(SUM(CASE WHEN success != 0 THEN 1 ELSE 0 END), 0) AS success_calls,
                           COALESCE(SUM(CASE WHEN used_fallback != 0 THEN 1 ELSE 0 END), 0) AS fallback_calls,
                           COALESCE(AVG(CAST(latency_ms AS REAL)), 0.0) AS avg_latency_ms,
                           COALESCE(SUM(est_tokens_saved), 0) AS total_est_tokens_saved
                    FROM routing_telemetry
                    WHERE ts >= ?1
                    GROUP BY domain_scope, execution_mode
                    ORDER BY domain_scope ASC, execution_mode ASC
                    "#,
                )?;
                let rows = stmt.query_map(params![since_ts], row_to_routing_telemetry_agg)?;
                for row in rows {
                    out.push(row?);
                }
            }
            (None, None) => {
                let mut stmt = conn.prepare(
                    r#"
                    SELECT domain_scope, execution_mode,
                           COUNT(*) AS total_calls,
                           COALESCE(SUM(CASE WHEN success != 0 THEN 1 ELSE 0 END), 0) AS success_calls,
                           COALESCE(SUM(CASE WHEN used_fallback != 0 THEN 1 ELSE 0 END), 0) AS fallback_calls,
                           COALESCE(AVG(CAST(latency_ms AS REAL)), 0.0) AS avg_latency_ms,
                           COALESCE(SUM(est_tokens_saved), 0) AS total_est_tokens_saved
                    FROM routing_telemetry
                    GROUP BY domain_scope, execution_mode
                    ORDER BY domain_scope ASC, execution_mode ASC
                    "#,
                )?;
                let rows = stmt.query_map([], row_to_routing_telemetry_agg)?;
                for row in rows {
                    out.push(row?);
                }
            }
        }
        Ok(out)
    }
}

fn ensure_installed_app_exists(conn: &Connection, app_name: &str) -> Result<()> {
    let found: Option<String> = conn
        .query_row(
            "SELECT app_name FROM installed_apps WHERE app_name = ?1",
            params![app_name],
            |r| r.get(0),
        )
        .optional()?;
    if found.is_none() {
        return Err(StorageError::InstalledAppNotFound(app_name.to_string()));
    }
    Ok(())
}

fn row_to_installed_app(r: &rusqlite::Row<'_>) -> rusqlite::Result<InstalledApp> {
    let last_indexed_str: Option<String> = r.get(6)?;
    let status_str: String = r.get(7)?;
    let status = InstalledAppStatus::parse(&status_str).unwrap_or_else(|| {
        tracing::warn!(status = %status_str, "unknown installed_app status in DB; defaulting to dormant");
        InstalledAppStatus::Dormant
    });
    Ok(InstalledApp {
        app_name: r.get(0)?,
        domain: r.get(1)?,
        cli_path: r.get(2)?,
        mcp_endpoint: r.get(3)?,
        version_hash: r.get(4)?,
        batch_transport: r.get(5)?,
        last_indexed_at: last_indexed_str.as_deref().map(parse_dt),
        status,
        metadata_json: r.get(8)?,
    })
}

fn row_to_command_index(r: &rusqlite::Row<'_>) -> rusqlite::Result<CommandIndexEntry> {
    let updated_str: String = r.get(9)?;
    Ok(CommandIndexEntry {
        id: r.get(0)?,
        app_name: r.get(1)?,
        domain_scope: r.get(2)?,
        action_group: r.get(3)?,
        command_name: r.get(4)?,
        execution_mode: r.get(5)?,
        summary: r.get(6)?,
        schema_json: r.get(7)?,
        batch_schema_json: r.get(8)?,
        updated_at: parse_dt(&updated_str),
    })
}

fn row_to_mcp_tool(r: &rusqlite::Row<'_>) -> rusqlite::Result<McpToolEntry> {
    let read_only_int: i64 = r.get(6)?;
    let updated_str: String = r.get(8)?;
    Ok(McpToolEntry {
        full_name: r.get(0)?,
        app_name: r.get(1)?,
        tool_name: r.get(2)?,
        domain_scope: r.get(3)?,
        action_group: r.get(4)?,
        execution_mode: r.get(5)?,
        read_only: read_only_int != 0,
        schema_json: r.get(7)?,
        updated_at: parse_dt(&updated_str),
    })
}

fn row_to_routing_telemetry(r: &rusqlite::Row<'_>) -> rusqlite::Result<RoutingTelemetryEntry> {
    let ts_str: String = r.get(1)?;
    let used_fallback_int: i64 = r.get(6)?;
    let success_int: i64 = r.get(9)?;
    Ok(RoutingTelemetryEntry {
        id: r.get(0)?,
        ts: parse_dt(&ts_str),
        domain_scope: r.get(2)?,
        app_name: r.get(3)?,
        routing_tier: r.get(4)?,
        execution_mode: r.get(5)?,
        used_fallback: used_fallback_int != 0,
        latency_ms: r.get(7)?,
        est_tokens_saved: r.get(8)?,
        success: success_int != 0,
        error_summary: r.get(10)?,
    })
}

fn row_to_routing_telemetry_agg(
    r: &rusqlite::Row<'_>,
) -> rusqlite::Result<RoutingTelemetryAggregate> {
    Ok(RoutingTelemetryAggregate {
        domain_scope: r.get(0)?,
        execution_mode: r.get(1)?,
        total_calls: r.get(2)?,
        success_calls: r.get(3)?,
        fallback_calls: r.get(4)?,
        avg_latency_ms: r.get(5)?,
        total_est_tokens_saved: r.get(6)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use tempfile::TempDir;

    fn open_test_storage() -> (TempDir, Storage) {
        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("installed_apps.db"), &tmp.path().join("snaps"))
                .unwrap();
        (tmp, storage)
    }

    fn sample_app(app_name: &str, domain: &str) -> InstalledApp {
        InstalledApp {
            app_name: app_name.to_string(),
            domain: domain.to_string(),
            cli_path: Some(format!("C:\\craft\\{app_name}.exe")),
            mcp_endpoint: Some(format!("stdio://{app_name}-mcp")),
            version_hash: "v1-abc123".to_string(),
            batch_transport: "stdin".to_string(),
            last_indexed_at: Some(Utc::now()),
            status: InstalledAppStatus::Active,
            metadata_json: Some("{\"vendor\":\"craft\"}".to_string()),
        }
    }

    fn sample_command(id: &str, app_name: &str, scope: &str, group: &str) -> CommandIndexEntry {
        CommandIndexEntry {
            id: id.to_string(),
            app_name: app_name.to_string(),
            domain_scope: scope.to_string(),
            action_group: group.to_string(),
            command_name: format!("cmd_{id}"),
            execution_mode: "cli_batch".to_string(),
            summary: format!("Summary for {id}"),
            schema_json: Some("{\"type\":\"object\"}".to_string()),
            batch_schema_json: Some("{\"type\":\"array\"}".to_string()),
            updated_at: Utc::now(),
        }
    }

    fn sample_mcp_tool(full_name: &str, app_name: &str, scope: &str, group: &str) -> McpToolEntry {
        McpToolEntry {
            full_name: full_name.to_string(),
            app_name: app_name.to_string(),
            tool_name: full_name.split("__").last().unwrap_or(full_name).to_string(),
            domain_scope: scope.to_string(),
            action_group: group.to_string(),
            execution_mode: "mcp_stateful".to_string(),
            read_only: false,
            schema_json: Some("{\"type\":\"object\"}".to_string()),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn installed_app_status_roundtrip_and_check_constraint() {
        assert_eq!(InstalledAppStatus::Active.as_str(), "active");
        assert_eq!(InstalledAppStatus::Missing.as_str(), "missing");
        assert_eq!(InstalledAppStatus::Dormant.as_str(), "dormant");
        assert_eq!(
            InstalledAppStatus::parse("ACTIVE"),
            Some(InstalledAppStatus::Active)
        );
        assert_eq!(
            InstalledAppStatus::parse("missing"),
            Some(InstalledAppStatus::Missing)
        );
        assert_eq!(
            InstalledAppStatus::parse("dormant"),
            Some(InstalledAppStatus::Dormant)
        );
        assert_eq!(InstalledAppStatus::parse("invalid"), None);

        let (_tmp, storage) = open_test_storage();
        // Verify SQLite CHECK constraint rejects invalid status strings.
        let res = storage.with_conn(|conn| {
            conn.execute(
                "INSERT INTO installed_apps (app_name, domain, version_hash, status) \
                 VALUES ('bad', 'office', 'h1', 'bogus')",
                [],
            )?;
            Ok(())
        });
        assert!(matches!(res, Err(StorageError::Sqlite(_))));
    }

    #[test]
    fn installed_apps_crud_upsert_preserves_children_and_cascade_delete() {
        let (_tmp, storage) = open_test_storage();

        assert_eq!(storage.get_installed_app("word").unwrap(), None);
        assert!(storage.list_installed_apps(None).unwrap().is_empty());

        let word = sample_app("word", "office.document");
        let grid = sample_app("grid", "office.spreadsheet");
        storage.upsert_installed_app(&word).unwrap();
        storage.upsert_installed_app(&grid).unwrap();

        let fetched = storage.get_installed_app("word").unwrap().unwrap();
        assert_eq!(fetched.app_name, "word");
        assert_eq!(fetched.domain, "office.document");
        assert_eq!(fetched.batch_transport, "stdin");
        assert_eq!(fetched.status, InstalledAppStatus::Active);

        // Attach commands and MCP tools to `word`.
        storage
            .replace_app_commands(
                "word",
                &[sample_command("w1", "word", "office.document", "write_data")],
            )
            .unwrap();
        storage
            .replace_app_mcp_tools(
                "word",
                &[sample_mcp_tool(
                    "word__read_doc",
                    "word",
                    "office.document",
                    "inspect",
                )],
            )
            .unwrap();

        // Upsert `word` with new version_hash — must NOT cascade-delete child rows.
        let mut word_v2 = word.clone();
        word_v2.version_hash = "v2-def456".to_string();
        word_v2.batch_transport = "temp_file".to_string();
        storage.upsert_installed_app(&word_v2).unwrap();

        let fetched_v2 = storage.get_installed_app("word").unwrap().unwrap();
        assert_eq!(fetched_v2.version_hash, "v2-def456");
        assert_eq!(fetched_v2.batch_transport, "temp_file");
        assert_eq!(storage.list_app_commands(Some("word")).unwrap().len(), 1);
        assert_eq!(storage.list_app_mcp_tools(Some("word")).unwrap().len(), 1);

        // Status transitions and filtering.
        storage
            .set_installed_app_status("grid", InstalledAppStatus::Dormant)
            .unwrap();
        assert_eq!(
            storage
                .list_installed_apps(Some(InstalledAppStatus::Active))
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            storage
                .list_installed_apps(Some(InstalledAppStatus::Dormant))
                .unwrap()
                .len(),
            1
        );
        assert!(matches!(
            storage.set_installed_app_status("nonexistent", InstalledAppStatus::Missing),
            Err(StorageError::InstalledAppNotFound(_))
        ));

        // Delete `word` -> cascades to command_index and mcp_tools.
        assert!(storage.delete_installed_app("word").unwrap());
        assert!(!storage.delete_installed_app("word").unwrap());
        assert!(storage.list_app_commands(Some("word")).unwrap().is_empty());
        assert!(storage.list_app_mcp_tools(Some("word")).unwrap().is_empty());
    }

    #[test]
    fn atomic_replace_commands_mcp_tools_scope_filter_and_disable() {
        let (_tmp, storage) = open_test_storage();

        // Replacing on missing app returns InstalledAppNotFound.
        assert!(matches!(
            storage.replace_app_commands("ghost", &[]),
            Err(StorageError::InstalledAppNotFound(_))
        ));
        assert!(matches!(
            storage.replace_app_mcp_tools("ghost", &[]),
            Err(StorageError::InstalledAppNotFound(_))
        ));

        storage
            .upsert_installed_app(&sample_app("word", "office.document"))
            .unwrap();
        storage
            .upsert_installed_app(&sample_app("pdf", "office.pdf"))
            .unwrap();

        let inserted_cmds = storage
            .replace_app_commands(
                "word",
                &[
                    sample_command("w1", "word", "office.document", "inspect"),
                    sample_command("w2", "word", "office.document", "write_data"),
                ],
            )
            .unwrap();
        assert_eq!(inserted_cmds, 2);
        storage
            .replace_app_commands(
                "pdf",
                &[sample_command("p1", "pdf", "office.pdf", "inspect")],
            )
            .unwrap();

        // Replace `word` commands atomically: old w1/w2 vanish, only w3 remains; pdf untouched.
        storage
            .replace_app_commands(
                "word",
                &[sample_command("w3", "word", "office.document", "style_layout")],
            )
            .unwrap();
        let word_cmds = storage.list_app_commands(Some("word")).unwrap();
        assert_eq!(word_cmds.len(), 1);
        assert_eq!(word_cmds[0].id, "w3");
        assert_eq!(storage.list_app_commands(Some("pdf")).unwrap().len(), 1);

        // Atomic rollback check: duplicate primary key in batch fails and preserves previous state.
        let dup_err = storage.replace_app_commands(
            "word",
            &[
                sample_command("dup", "word", "office.document", "inspect"),
                sample_command("dup", "word", "office.document", "inspect"),
            ],
        );
        assert!(matches!(dup_err, Err(StorageError::Sqlite(_))));
        let word_cmds_after_rollback = storage.list_app_commands(Some("word")).unwrap();
        assert_eq!(word_cmds_after_rollback.len(), 1);
        assert_eq!(word_cmds_after_rollback[0].id, "w3");

        // Replace MCP tools for word & pdf.
        let mut t1 = sample_mcp_tool("word__inspect", "word", "office.document", "inspect");
        t1.read_only = true;
        let t2 = sample_mcp_tool("word__edit", "word", "office.document", "write_data");
        assert_eq!(
            storage.replace_app_mcp_tools("word", &[t1, t2]).unwrap(),
            2
        );
        let word_tools = storage.list_app_mcp_tools(Some("word")).unwrap();
        assert_eq!(word_tools.len(), 2);
        assert!(word_tools.iter().any(|t| t.full_name == "word__inspect" && t.read_only));

        // Scope + action_group filtering on active apps.
        assert_eq!(
            storage
                .list_active_commands_by_scope("office.document", None)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            storage
                .list_active_commands_by_scope("office.document", Some("style_layout"))
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            storage
                .list_active_commands_by_scope("office.document", Some("inspect"))
                .unwrap()
                .len(),
            0
        );
        assert_eq!(
            storage
                .list_active_mcp_tools_by_scope("office.document", Some("inspect"))
                .unwrap()
                .len(),
            1
        );

        // disable_app_tools atomically marks app missing and deletes commands + mcp_tools.
        let report = storage
            .disable_app_tools("word", InstalledAppStatus::Missing)
            .unwrap();
        assert_eq!(report.commands_removed, 1);
        assert_eq!(report.mcp_tools_removed, 2);
        assert_eq!(
            storage.get_installed_app("word").unwrap().unwrap().status,
            InstalledAppStatus::Missing
        );
        assert!(storage.list_app_commands(Some("word")).unwrap().is_empty());
        assert!(storage.list_app_mcp_tools(Some("word")).unwrap().is_empty());
        assert!(
            storage
                .list_active_commands_by_scope("office.document", None)
                .unwrap()
                .is_empty()
        );
        // pdf remains intact.
        assert_eq!(storage.list_app_commands(Some("pdf")).unwrap().len(), 1);

        assert!(matches!(
            storage.disable_app_tools("nonexistent", InstalledAppStatus::Dormant),
            Err(StorageError::InstalledAppNotFound(_))
        ));
    }

    #[test]
    fn routing_telemetry_insert_list_and_aggregate() {
        let (_tmp, storage) = open_test_storage();
        let t0 = Utc::now() - Duration::minutes(10);
        let t1 = Utc::now() - Duration::minutes(5);
        let t2 = Utc::now();

        let e1 = storage
            .insert_routing_telemetry(&NewRoutingTelemetry {
                ts: Some(t0),
                domain_scope: "office.spreadsheet".to_string(),
                app_name: Some("grid".to_string()),
                routing_tier: "tier1_cli_batch".to_string(),
                execution_mode: "cli_batch".to_string(),
                used_fallback: false,
                latency_ms: 120,
                est_tokens_saved: 4500,
                success: true,
                error_summary: None,
            })
            .unwrap();
        assert!(e1.id > 0);

        storage
            .insert_routing_telemetry(&NewRoutingTelemetry {
                ts: Some(t1),
                domain_scope: "office.spreadsheet".to_string(),
                app_name: Some("grid".to_string()),
                routing_tier: "tier1_cli_batch".to_string(),
                execution_mode: "cli_batch".to_string(),
                used_fallback: true,
                latency_ms: 280,
                est_tokens_saved: 1500,
                success: false,
                error_summary: Some("lock timeout".to_string()),
            })
            .unwrap();

        storage
            .insert_routing_telemetry(&NewRoutingTelemetry {
                ts: Some(t2),
                domain_scope: "office.document".to_string(),
                app_name: Some("word".to_string()),
                routing_tier: "tier2_mcp".to_string(),
                execution_mode: "mcp_stateful".to_string(),
                used_fallback: false,
                latency_ms: 50,
                est_tokens_saved: 0,
                success: true,
                error_summary: None,
            })
            .unwrap();

        let all_entries = storage.list_routing_telemetry(None, 10).unwrap();
        assert_eq!(all_entries.len(), 3);
        assert_eq!(all_entries[0].domain_scope, "office.document");

        let grid_entries = storage
            .list_routing_telemetry(Some("office.spreadsheet"), 1)
            .unwrap();
        assert_eq!(grid_entries.len(), 1);
        assert!(grid_entries[0].used_fallback);
        assert!(!grid_entries[0].success);

        let aggs = storage.aggregate_routing_telemetry(None, None).unwrap();
        assert_eq!(aggs.len(), 2);

        let doc_agg = &aggs[0];
        assert_eq!(doc_agg.domain_scope, "office.document");
        assert_eq!(doc_agg.execution_mode, "mcp_stateful");
        assert_eq!(doc_agg.total_calls, 1);
        assert_eq!(doc_agg.success_calls, 1);
        assert_eq!(doc_agg.fallback_calls, 0);
        assert!((doc_agg.avg_latency_ms - 50.0).abs() < 1e-6);
        assert_eq!(doc_agg.total_est_tokens_saved, 0);

        let grid_agg = &aggs[1];
        assert_eq!(grid_agg.domain_scope, "office.spreadsheet");
        assert_eq!(grid_agg.execution_mode, "cli_batch");
        assert_eq!(grid_agg.total_calls, 2);
        assert_eq!(grid_agg.success_calls, 1);
        assert_eq!(grid_agg.fallback_calls, 1);
        assert!((grid_agg.avg_latency_ms - 200.0).abs() < 1e-6);
        assert_eq!(grid_agg.total_est_tokens_saved, 6000);

        // Filter by domain_scope + since (excludes t0).
        let filtered = storage
            .aggregate_routing_telemetry(
                Some("office.spreadsheet"),
                Some(t0 + Duration::seconds(30)),
            )
            .unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].total_calls, 1);
        assert_eq!(filtered[0].total_est_tokens_saved, 1500);
    }

    #[test]
    fn poisoned_mutex_returns_lock_poisoned() {
        let (_tmp, storage) = open_test_storage();
        let poisoned = storage.clone();
        let handle = std::thread::spawn(move || {
            let _guard = poisoned.conn.lock().unwrap();
            panic!("intentional panic to poison mutex");
        });
        assert!(handle.join().is_err());

        let app = sample_app("word", "office.document");
        assert!(matches!(
            storage.upsert_installed_app(&app),
            Err(StorageError::LockPoisoned)
        ));
        assert!(matches!(
            storage.get_installed_app("word"),
            Err(StorageError::LockPoisoned)
        ));
        assert!(matches!(
            storage.list_installed_apps(None),
            Err(StorageError::LockPoisoned)
        ));
        assert!(matches!(
            storage.set_installed_app_status("word", InstalledAppStatus::Dormant),
            Err(StorageError::LockPoisoned)
        ));
        assert!(matches!(
            storage.replace_app_commands("word", &[]),
            Err(StorageError::LockPoisoned)
        ));
        assert!(matches!(
            storage.replace_app_mcp_tools("word", &[]),
            Err(StorageError::LockPoisoned)
        ));
        assert!(matches!(
            storage.disable_app_tools("word", InstalledAppStatus::Missing),
            Err(StorageError::LockPoisoned)
        ));
        assert!(matches!(
            storage.aggregate_routing_telemetry(None, None),
            Err(StorageError::LockPoisoned)
        ));
    }
}
