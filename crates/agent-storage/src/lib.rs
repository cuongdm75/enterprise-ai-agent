pub mod chat_logs;
pub mod clarifications;
pub mod design_projects;
pub mod installed_apps;
pub mod research_providers;
pub mod routing_proposals;
pub mod secrets;
pub mod security_pins;
pub mod swarm_store;
pub mod task_checkpoints;
pub mod tool_embeddings;
pub mod web_provider_accounts;

pub use chat_logs::{ChatLogEntry, ChatSession, ModelAttribution, NewChatLogEntry, NewChatSession};
pub use clarifications::NewClarification;
pub use design_projects::{NewDesignProject, NewDesignRevision};
pub use installed_apps::{
    CommandIndexEntry, DisabledAppToolsCount, InstalledApp, InstalledAppStatus, McpToolEntry,
    NewRoutingTelemetry, RoutingTelemetryAggregate, RoutingTelemetryEntry,
};
pub use research_providers::ResearchProviderRecord;
pub use routing_proposals::{
    FrictionSignalKind, NewRoutingProposal, RoutingProposal, RoutingProposalStatus,
};
pub use security_pins::{
    McpSchemaPinRecord, McpSchemaPinStatus, NewMcpSchemaPin, NewSecurityAuditEvent,
    SecurityAuditEvent,
};
pub use task_checkpoints::{ExecutionPlan, NewTaskCheckpoint, TaskCheckpoint};
pub use tool_embeddings::{
    ToolEmbedding, ToolEmbeddingSourceKind, f32_slice_to_le_bytes, le_bytes_to_f32_vec,
};
pub use web_provider_accounts::WebProviderAccountRecord;

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_types::{
    Approval, ApprovalDecision, Job, JobStatus, SnapshotRecord, Step, SwarmAgentNode, TaskRecord,
};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, backup::Backup, params};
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
    #[error("swarm not found: {0}")]
    SwarmNotFound(String),
    #[error("skill proposal not found: {0}")]
    ProposalNotFound(String),
    #[error("installed app not found: {0}")]
    InstalledAppNotFound(String),
    #[error("clarification not found: {0}")]
    ClarificationNotFound(String),
    #[error("design project not found: {0}")]
    DesignProjectNotFound(String),
    #[error("design revision not found: {0}")]
    DesignRevisionNotFound(String),
    #[error("sqlite mutex poisoned")]
    LockPoisoned,
}

pub type Result<T> = std::result::Result<T, StorageError>;

const MAX_SNAPSHOT_FILE_BYTES: u64 = 64 * 1024 * 1024;
const SNAPSHOT_STREAM_BUF_BYTES: usize = 64 * 1024;

/// Batched records fetched in a single SQLite connection lock for `job_detail`.
#[derive(Debug, Clone)]
pub struct JobDetailRecords {
    pub job: Job,
    pub steps: Vec<Step>,
    pub approvals: Vec<Approval>,
    pub tasks: Vec<TaskRecord>,
    pub snapshots: Vec<SnapshotRecord>,
    pub swarm_agents: Vec<SwarmAgentNode>,
}

/// Summary returned by [`Storage::migrate_legacy_state_db`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyMigrationReport {
    pub migrated: bool,
    pub backup_path: Option<PathBuf>,
    pub dropped_knowledge_tables: Vec<String>,
}

const SYSTEM_DB_FILENAME: &str = "eaa_system.db";
const LEGACY_STATE_DB_FILENAME: &str = "state.db";
const LEGACY_BACKUP_FILENAME: &str = "state.db.pre_split.bak";
const LEGACY_KNOWLEDGE_TABLES: [&str; 4] = [
    "knowledge_embeddings",
    "knowledge_fts",
    "knowledge_chunks",
    "knowledge_files",
];

fn apply_system_pragmas(conn: &Connection) -> Result<()> {
    // `auto_vacuum` must be set before any page is written (including journal_mode=WAL init)
    // so brand-new databases actually adopt INCREMENTAL mode.
    conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "cache_size", -16000)?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "busy_timeout", 5000)?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    conn.pragma_update(None, "wal_autocheckpoint", 256)?;
    Ok(())
}

struct WalCheckpointGuard(Arc<Mutex<Connection>>);

impl Drop for WalCheckpointGuard {
    fn drop(&mut self) {
        if let Ok(conn) = self.0.lock() {
            let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        }
    }
}

fn backup_sqlite_file(src_path: &Path, dst_path: &Path) -> Result<()> {
    if let Some(parent) = dst_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let src_conn = Connection::open(src_path)?;
    let mut dst_conn = Connection::open(dst_path)?;
    let backup = Backup::new(&src_conn, &mut dst_conn)?;
    backup.run_to_completion(128, Duration::from_millis(5), None)?;
    Ok(())
}

#[derive(Clone)]
pub struct Storage {
    conn: Arc<Mutex<Connection>>,
    _wal_guard: Arc<WalCheckpointGuard>,
    snapshots_dir: PathBuf,
}

impl Storage {
    pub fn open(db_path: &Path, snapshots_dir: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent)?;
            if db_path.file_name() == Some(OsStr::new(SYSTEM_DB_FILENAME)) && !db_path.exists() {
                let legacy_path = parent.join(LEGACY_STATE_DB_FILENAME);
                if legacy_path.is_file() {
                    Self::migrate_legacy_state_db(&legacy_path, db_path)?;
                }
            }
        }
        fs::create_dir_all(snapshots_dir)?;

        let conn = Connection::open(db_path)?;
        apply_system_pragmas(&conn)?;

        let conn_arc = Arc::new(Mutex::new(conn));
        let storage = Self {
            _wal_guard: Arc::new(WalCheckpointGuard(Arc::clone(&conn_arc))),
            conn: conn_arc,
            snapshots_dir: snapshots_dir.to_path_buf(),
        };
        storage.migrate()?;
        Ok(storage)
    }

    /// One-time migration from legacy monolithic `state.db` to `eaa_system.db`.
    ///
    /// 1. Creates `state.db.pre_split.bak` via `rusqlite::backup::Backup` if not already present.
    /// 2. Copies `state.db` to a staging file via `rusqlite::backup::Backup`.
    /// 3. Drops legacy `knowledge_*` tables from the staged system DB and runs `eaa_system.db` DDL migrations.
    /// 4. Atomically renames the staged DB to `system_db_path`.
    ///
    /// Leaves `legacy_db_path` intact so `KnowledgeStore` can migrate `knowledge_*` tables into `eaa_knowledge.db`.
    pub fn migrate_legacy_state_db(
        legacy_db_path: &Path,
        system_db_path: &Path,
    ) -> Result<LegacyMigrationReport> {
        if system_db_path.exists() || !legacy_db_path.is_file() {
            return Ok(LegacyMigrationReport {
                migrated: false,
                backup_path: None,
                dropped_knowledge_tables: Vec::new(),
            });
        }

        if let Some(parent) = system_db_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let backup_path = legacy_db_path.with_file_name(LEGACY_BACKUP_FILENAME);
        if !backup_path.exists() {
            backup_sqlite_file(legacy_db_path, &backup_path)?;
        }

        let tmp_name = format!(
            ".{}.migrating.{}.tmp",
            system_db_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(SYSTEM_DB_FILENAME),
            Uuid::new_v4()
        );
        let tmp_path = system_db_path.with_file_name(tmp_name);
        let cleanup_tmp = |path: &Path| {
            let _ = fs::remove_file(path);
            let _ = fs::remove_file(format!("{}-wal", path.display()));
            let _ = fs::remove_file(format!("{}-shm", path.display()));
        };

        if let Err(err) = backup_sqlite_file(legacy_db_path, &tmp_path) {
            cleanup_tmp(&tmp_path);
            return Err(err);
        }

        let mut dropped_knowledge_tables = Vec::new();
        let stage_result: Result<()> = (|| {
            let conn = Connection::open(&tmp_path)?;
            conn.pragma_update(None, "journal_mode", "WAL")?;
            conn.pragma_update(None, "synchronous", "NORMAL")?;
            conn.pragma_update(None, "cache_size", -16000)?;
            conn.pragma_update(None, "busy_timeout", 5000)?;
            conn.pragma_update(None, "temp_store", "MEMORY")?;
            // Temporarily disable FK checks while dropping legacy knowledge_* tables.
            conn.pragma_update(None, "foreign_keys", "OFF")?;

            for tbl in LEGACY_KNOWLEDGE_TABLES {
                let exists: Option<String> = conn
                    .query_row(
                        "SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?1",
                        params![tbl],
                        |r| r.get(0),
                    )
                    .optional()?;
                if exists.is_some() {
                    conn.execute(&format!("DROP TABLE IF EXISTS {tbl}"), [])?;
                    dropped_knowledge_tables.push(tbl.to_string());
                }
            }

            conn.pragma_update(None, "foreign_keys", "ON")?;
            Self::migrate_conn(&conn)?;
            let _: (i64, i64, i64) =
                conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?;
            Ok(())
        })();

        if let Err(err) = stage_result {
            cleanup_tmp(&tmp_path);
            return Err(err);
        }

        // Remove any lingering sidecars before atomic rename on Windows.
        let _ = fs::remove_file(format!("{}-wal", tmp_path.display()));
        let _ = fs::remove_file(format!("{}-shm", tmp_path.display()));

        if let Err(err) = fs::rename(&tmp_path, system_db_path) {
            cleanup_tmp(&tmp_path);
            return Err(err.into());
        }

        Ok(LegacyMigrationReport {
            migrated: true,
            backup_path: Some(backup_path),
            dropped_knowledge_tables,
        })
    }

    pub fn snapshots_dir(&self) -> &Path {
        &self.snapshots_dir
    }

    pub(crate) fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.conn.lock().map_err(|_| StorageError::LockPoisoned)
    }

    pub fn with_conn<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Connection) -> Result<T>,
    {
        let conn = self.lock_conn()?;
        f(&conn)
    }

    /// Runs a WAL checkpoint (`PASSIVE` or `TRUNCATE`) on the system database.
    pub fn checkpoint_wal(&self, truncate: bool) -> Result<()> {
        let conn = self.lock_conn()?;
        let sql = if truncate {
            "PRAGMA wal_checkpoint(TRUNCATE)"
        } else {
            "PRAGMA wal_checkpoint(PASSIVE)"
        };
        let _: (i64, i64, i64) = conn.query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(())
    }

    /// Reclaims free pages when `auto_vacuum = INCREMENTAL` is active on the database.
    pub fn incremental_vacuum(&self, max_pages: Option<i64>) -> Result<()> {
        let conn = self.lock_conn()?;
        let sql = match max_pages {
            Some(pages) if pages > 0 => format!("PRAGMA incremental_vacuum({pages})"),
            _ => "PRAGMA incremental_vacuum".to_string(),
        };
        conn.execute_batch(&sql)?;
        Ok(())
    }

    /// Deletes unreferenced `<blake3>.zst` blobs from `snapshots_dir` and returns the removed count.
    pub fn gc_orphan_snapshots(&self) -> Result<usize> {
        let referenced: HashSet<String> = {
            let conn = self.lock_conn()?;
            let mut stmt = conn.prepare_cached(
                "SELECT DISTINCT blake3_hash FROM snapshots WHERE blake3_hash IS NOT NULL",
            )?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            let mut set = HashSet::new();
            for row in rows {
                let h = row?;
                if !h.is_empty() {
                    set.insert(h);
                }
            }
            set
        };

        let mut removed = 0usize;
        let Ok(entries) = fs::read_dir(&self.snapshots_dir) else {
            return Ok(0);
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if file_name.ends_with(".tmp") {
                continue;
            }
            if let Some(stem) = file_name.strip_suffix(".zst")
                && !referenced.contains(stem)
                && fs::remove_file(&path).is_ok()
            {
                removed += 1;
            }
        }
        Ok(removed)
    }

    fn migrate(&self) -> Result<()> {
        let conn = self.lock_conn()?;
        Self::migrate_conn(&conn)
    }

    fn migrate_conn(conn: &Connection) -> Result<()> {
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
                created_at TEXT NOT NULL,
                effective_provider TEXT,
                effective_model TEXT,
                requested_route TEXT,
                fallback_reason TEXT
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
            CREATE INDEX IF NOT EXISTS idx_approvals_job_decision ON approvals(job_id, decision, created_at);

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
            CREATE INDEX IF NOT EXISTS idx_tasks_job ON tasks(job_id);
            CREATE INDEX IF NOT EXISTS idx_tasks_job_status ON tasks(job_id, status);
            CREATE INDEX IF NOT EXISTS idx_jobs_source_updated ON jobs(source, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_jobs_created_at ON jobs(created_at DESC);

            CREATE TABLE IF NOT EXISTS mail_seen (
                message_id TEXT PRIMARY KEY,
                job_id TEXT NOT NULL,
                seen_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS swarm_runs (
                id TEXT PRIMARY KEY,
                job_id TEXT NOT NULL,
                user_prompt TEXT NOT NULL,
                goal TEXT NOT NULL,
                status TEXT NOT NULL,
                plan_json TEXT,
                selected_skills_json TEXT NOT NULL,
                rework_round INTEGER NOT NULL DEFAULT 0,
                max_rework_rounds INTEGER NOT NULL DEFAULT 2,
                evaluation_score INTEGER,
                evaluation_summary TEXT,
                final_output TEXT,
                token_in INTEGER NOT NULL DEFAULT 0,
                token_out INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_swarm_runs_job ON swarm_runs(job_id);
            CREATE INDEX IF NOT EXISTS idx_swarm_runs_created ON swarm_runs(created_at DESC);

            CREATE TABLE IF NOT EXISTS swarm_agents (
                id TEXT PRIMARY KEY,
                swarm_id TEXT NOT NULL REFERENCES swarm_runs(id) ON DELETE CASCADE,
                agent_key TEXT NOT NULL,
                name TEXT NOT NULL,
                role TEXT NOT NULL,
                status TEXT NOT NULL,
                assigned_skills_json TEXT NOT NULL,
                servers_json TEXT NOT NULL,
                depends_on_json TEXT NOT NULL,
                objective TEXT NOT NULL,
                attempt INTEGER NOT NULL DEFAULT 1,
                output_summary TEXT,
                artifacts_json TEXT NOT NULL,
                error TEXT,
                token_in INTEGER NOT NULL DEFAULT 0,
                token_out INTEGER NOT NULL DEFAULT 0,
                started_at TEXT,
                finished_at TEXT,
                model TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_swarm_agents_swarm ON swarm_agents(swarm_id);

            CREATE TABLE IF NOT EXISTS swarm_messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                swarm_id TEXT NOT NULL REFERENCES swarm_runs(id) ON DELETE CASCADE,
                from_agent TEXT NOT NULL,
                to_agent TEXT NOT NULL,
                kind TEXT NOT NULL,
                content TEXT NOT NULL,
                metadata_json TEXT,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_swarm_messages_swarm ON swarm_messages(swarm_id, id);

            CREATE TABLE IF NOT EXISTS skill_proposals (
                id TEXT PRIMARY KEY,
                swarm_id TEXT NOT NULL REFERENCES swarm_runs(id) ON DELETE CASCADE,
                skill_name TEXT NOT NULL,
                is_new_skill INTEGER NOT NULL DEFAULT 0,
                title TEXT NOT NULL,
                rationale TEXT NOT NULL,
                diff_summary TEXT NOT NULL,
                proposed_content TEXT NOT NULL,
                status TEXT NOT NULL,
                created_at TEXT NOT NULL,
                decided_at TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_skill_proposals_swarm ON skill_proposals(swarm_id);
            CREATE INDEX IF NOT EXISTS idx_skill_proposals_status ON skill_proposals(status);

            CREATE TABLE IF NOT EXISTS chat_sessions (
                id TEXT PRIMARY KEY,
                job_id TEXT REFERENCES jobs(id) ON DELETE SET NULL,
                workspace_id TEXT,
                title TEXT NOT NULL,
                model_route TEXT,
                status TEXT NOT NULL DEFAULT 'active',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_chat_sessions_workspace ON chat_sessions(workspace_id, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_chat_sessions_job ON chat_sessions(job_id);

            CREATE TABLE IF NOT EXISTS chat_logs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,
                turn_no INTEGER NOT NULL,
                role TEXT NOT NULL,
                content TEXT NOT NULL,
                tool_name TEXT,
                tool_args_json TEXT,
                tool_result_summary TEXT,
                is_error INTEGER NOT NULL DEFAULT 0,
                latency_ms INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                effective_provider TEXT,
                effective_model TEXT,
                requested_route TEXT,
                fallback_reason TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_chat_logs_session ON chat_logs(session_id, turn_no, id);

            CREATE TABLE IF NOT EXISTS checkpoints (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                task_id TEXT NOT NULL,
                workspace_id TEXT,
                doc_ids_json TEXT NOT NULL DEFAULT '[]',
                step_index INTEGER NOT NULL,
                plan_json TEXT,
                active_session_tools_json TEXT NOT NULL DEFAULT '[]',
                temp_files_json TEXT NOT NULL DEFAULT '[]',
                handoff_state_json TEXT,
                status TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_checkpoints_task ON checkpoints(task_id, step_index DESC, id DESC);

            CREATE TABLE IF NOT EXISTS routing_proposals (
                proposal_id TEXT PRIMARY KEY,
                job_id TEXT,
                signal_kind TEXT NOT NULL DEFAULT 'retrieval_miss',
                user_intent_sample TEXT NOT NULL,
                target_tool_full_name TEXT NOT NULL,
                human_readable_summary TEXT NOT NULL,
                proposed_tags_json TEXT NOT NULL DEFAULT '[]',
                proposed_append_description TEXT NOT NULL DEFAULT '',
                confidence REAL NOT NULL DEFAULT 0.0,
                status TEXT NOT NULL DEFAULT 'pending',
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_routing_proposals_status ON routing_proposals(status, created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_routing_proposals_job ON routing_proposals(job_id);

            CREATE TABLE IF NOT EXISTS installed_apps (
                app_name TEXT PRIMARY KEY,
                domain TEXT NOT NULL,
                cli_path TEXT,
                mcp_endpoint TEXT,
                version_hash TEXT NOT NULL,
                batch_transport TEXT NOT NULL DEFAULT 'none',
                last_indexed_at TEXT,
                status TEXT NOT NULL CHECK (status IN ('active', 'missing', 'dormant')),
                metadata_json TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_installed_apps_status ON installed_apps(status);
            CREATE INDEX IF NOT EXISTS idx_installed_apps_domain ON installed_apps(domain);

            CREATE TABLE IF NOT EXISTS command_index (
                id TEXT PRIMARY KEY,
                app_name TEXT NOT NULL REFERENCES installed_apps(app_name) ON DELETE CASCADE,
                domain_scope TEXT NOT NULL,
                action_group TEXT NOT NULL,
                command_name TEXT NOT NULL,
                execution_mode TEXT NOT NULL,
                summary TEXT NOT NULL,
                schema_json TEXT,
                batch_schema_json TEXT,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_command_index_app ON command_index(app_name);
            CREATE INDEX IF NOT EXISTS idx_command_index_domain_action ON command_index(domain_scope, action_group);

            CREATE TABLE IF NOT EXISTS mcp_tools (
                full_name TEXT PRIMARY KEY,
                app_name TEXT NOT NULL REFERENCES installed_apps(app_name) ON DELETE CASCADE,
                tool_name TEXT NOT NULL,
                domain_scope TEXT NOT NULL,
                action_group TEXT NOT NULL,
                execution_mode TEXT NOT NULL,
                read_only INTEGER NOT NULL DEFAULT 0,
                schema_json TEXT,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_mcp_tools_app ON mcp_tools(app_name);
            CREATE INDEX IF NOT EXISTS idx_mcp_tools_domain_action ON mcp_tools(domain_scope, action_group);

            CREATE TABLE IF NOT EXISTS tool_embeddings (
                tool_key TEXT PRIMARY KEY,
                source_kind TEXT NOT NULL CHECK (source_kind IN ('mcp_tool', 'cli_command')),
                app_name TEXT NOT NULL REFERENCES installed_apps(app_name) ON DELETE CASCADE,
                domain_scope TEXT NOT NULL,
                embedder_id TEXT NOT NULL,
                dim INTEGER NOT NULL,
                vec BLOB NOT NULL,
                text_hash TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_tool_embeddings_app ON tool_embeddings(app_name);
            CREATE INDEX IF NOT EXISTS idx_tool_embeddings_scope ON tool_embeddings(domain_scope, embedder_id);

            CREATE TABLE IF NOT EXISTS routing_telemetry (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                ts TEXT NOT NULL,
                domain_scope TEXT NOT NULL,
                app_name TEXT,
                routing_tier TEXT NOT NULL,
                execution_mode TEXT NOT NULL,
                used_fallback INTEGER NOT NULL DEFAULT 0,
                latency_ms INTEGER NOT NULL,
                est_tokens_saved INTEGER NOT NULL DEFAULT 0,
                success INTEGER NOT NULL DEFAULT 1,
                error_summary TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_routing_telemetry_domain_mode ON routing_telemetry(domain_scope, execution_mode);
            CREATE INDEX IF NOT EXISTS idx_routing_telemetry_ts ON routing_telemetry(ts DESC);

            CREATE TABLE IF NOT EXISTS research_providers (
                provider_id TEXT PRIMARY KEY,
                enabled INTEGER NOT NULL DEFAULT 0,
                endpoint_url TEXT,
                priority INTEGER NOT NULL DEFAULT 100,
                default_ttl_hours INTEGER NOT NULL DEFAULT 24,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_research_providers_priority ON research_providers(priority ASC, provider_id ASC);

            CREATE TABLE IF NOT EXISTS web_provider_accounts (
                provider TEXT PRIMARY KEY,
                status TEXT NOT NULL DEFAULT 'disconnected',
                display_name TEXT,
                last_verified_at INTEGER,
                last_account_url TEXT,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS mcp_schema_pins (
                id TEXT PRIMARY KEY,
                server_id TEXT NOT NULL,
                action_name TEXT NOT NULL,
                schema_hash TEXT NOT NULL,
                description_preview TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'approved',
                approved_by TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                UNIQUE(server_id, action_name)
            );
            CREATE INDEX IF NOT EXISTS idx_mcp_schema_pins_server ON mcp_schema_pins(server_id, status);

            CREATE TABLE IF NOT EXISTS security_audit_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                job_id TEXT,
                event_kind TEXT NOT NULL,
                severity TEXT NOT NULL DEFAULT 'warn',
                server_id TEXT,
                action_name TEXT,
                summary TEXT NOT NULL,
                details_json TEXT,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_security_audit_events_created ON security_audit_events(created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_security_audit_events_job ON security_audit_events(job_id, created_at DESC);

            CREATE TABLE IF NOT EXISTS clarifications (
                id TEXT PRIMARY KEY,
                job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
                session_id TEXT,
                round_no INTEGER NOT NULL,
                status TEXT NOT NULL,
                domain TEXT NOT NULL,
                reason TEXT NOT NULL,
                questions_json TEXT NOT NULL,
                answers_json TEXT,
                used_defaults INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                answered_at TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_clarifications_job_status ON clarifications(job_id, status, created_at DESC);

            CREATE TABLE IF NOT EXISTS design_projects (
                id TEXT PRIMARY KEY,
                slug TEXT NOT NULL UNIQUE,
                name TEXT NOT NULL,
                domain TEXT NOT NULL,
                root_path TEXT NOT NULL,
                phase TEXT NOT NULL DEFAULT 'brief',
                active_revision_id TEXT,
                latest_manifest_json TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_design_projects_updated ON design_projects(updated_at DESC);

            CREATE TABLE IF NOT EXISTS design_revisions (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL REFERENCES design_projects(id) ON DELETE CASCADE,
                rev_no INTEGER NOT NULL,
                label TEXT NOT NULL,
                parent_rev_id TEXT,
                phase TEXT NOT NULL,
                job_id TEXT REFERENCES jobs(id) ON DELETE SET NULL,
                session_id TEXT,
                instruction TEXT NOT NULL,
                manifest_json TEXT NOT NULL,
                artifacts_json TEXT NOT NULL,
                diff_summary_json TEXT,
                created_at TEXT NOT NULL,
                UNIQUE(project_id, rev_no)
            );
            CREATE INDEX IF NOT EXISTS idx_design_revisions_project ON design_revisions(project_id, rev_no DESC);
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

        // Migrate legacy `swarm_agents` table if `model` column is missing.
        let mut swarm_stmt = conn.prepare("PRAGMA table_info(swarm_agents)")?;
        let swarm_cols: HashSet<String> = swarm_stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .filter_map(|r| r.ok())
            .collect();
        drop(swarm_stmt);

        if !swarm_cols.contains("model") {
            conn.execute("ALTER TABLE swarm_agents ADD COLUMN model TEXT", [])?;
        }

        // Migrate legacy `web_provider_accounts` table if `last_account_url` column is missing.
        let mut web_acct_stmt = conn.prepare("PRAGMA table_info(web_provider_accounts)")?;
        let web_acct_cols: HashSet<String> = web_acct_stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .filter_map(|r| r.ok())
            .collect();
        drop(web_acct_stmt);

        if !web_acct_cols.contains("last_account_url") {
            conn.execute(
                "ALTER TABLE web_provider_accounts ADD COLUMN last_account_url TEXT",
                [],
            )?;
        }

        // Migrate legacy `job_steps` and `chat_logs` tables if model attribution columns are missing.
        for tbl in ["job_steps", "chat_logs"] {
            let mut col_stmt = conn.prepare(&format!("PRAGMA table_info({tbl})"))?;
            let cols: HashSet<String> = col_stmt
                .query_map([], |row| row.get::<_, String>(1))?
                .filter_map(|r| r.ok())
                .collect();
            drop(col_stmt);
            for col in [
                "effective_provider",
                "effective_model",
                "requested_route",
                "fallback_reason",
            ] {
                if !cols.contains(col) {
                    conn.execute(&format!("ALTER TABLE {tbl} ADD COLUMN {col} TEXT"), [])?;
                }
            }
        }

        // Migrate legacy `jobs` and `chat_sessions` tables if nullable `project_id` is missing.
        for tbl in ["jobs", "chat_sessions"] {
            let mut col_stmt = conn.prepare(&format!("PRAGMA table_info({tbl})"))?;
            let cols: HashSet<String> = col_stmt
                .query_map([], |row| row.get::<_, String>(1))?
                .filter_map(|r| r.ok())
                .collect();
            drop(col_stmt);
            if !cols.contains("project_id") {
                conn.execute(
                    &format!(
                        "ALTER TABLE {tbl} ADD COLUMN project_id TEXT REFERENCES design_projects(id) ON DELETE SET NULL"
                    ),
                    [],
                )?;
            }
        }
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_jobs_project ON jobs(project_id)",
            [],
        )?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_chat_sessions_project ON chat_sessions(project_id)",
            [],
        )?;

        // Backfill `chat_sessions` for any legacy `chat_logs` rows imported from `state.db`.
        conn.execute(
            r#"
            INSERT OR IGNORE INTO chat_sessions (id, title, status, created_at, updated_at)
            SELECT session_id, session_id, 'active', MIN(created_at), MAX(created_at)
            FROM chat_logs
            GROUP BY session_id
            "#,
            [],
        )?;

        // Backfill `chat_sessions` (and missing initial `chat_logs`) for any existing `swarm_runs`.
        let _ = chat_logs::backfill_swarm_chat_sessions_conn(conn)?;

        // Migrate legacy `task_checkpoints` table -> `checkpoints` and install compatibility view.
        let legacy_tc_type: Option<String> = conn
            .query_row(
                "SELECT type FROM sqlite_master WHERE name = 'task_checkpoints'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if legacy_tc_type.as_deref() == Some("table") {
            conn.execute_batch(
                r#"
                INSERT INTO checkpoints (
                    id, task_id, workspace_id, doc_ids_json, step_index, plan_json,
                    active_session_tools_json, temp_files_json, handoff_state_json,
                    status, created_at, updated_at
                )
                SELECT
                    id, task_id, NULL, '[]', step_index, plan_json,
                    COALESCE(active_session_tools_json, '[]'),
                    COALESCE(temp_files_json, '[]'),
                    handoff_state_json, status, created_at, updated_at
                FROM task_checkpoints
                WHERE id NOT IN (SELECT id FROM checkpoints);
                DROP TABLE task_checkpoints;
                "#,
            )?;
        }

        conn.execute_batch(
            r#"
            CREATE VIEW IF NOT EXISTS task_checkpoints AS
            SELECT
                id, task_id, step_index, plan_json,
                active_session_tools_json, temp_files_json, handoff_state_json,
                status, created_at, updated_at
            FROM checkpoints;

            CREATE TRIGGER IF NOT EXISTS trg_task_checkpoints_insert
            INSTEAD OF INSERT ON task_checkpoints
            BEGIN
                INSERT INTO checkpoints (
                    task_id, workspace_id, doc_ids_json, step_index, plan_json,
                    active_session_tools_json, temp_files_json, handoff_state_json,
                    status, created_at, updated_at
                ) VALUES (
                    NEW.task_id, NULL, '[]', NEW.step_index, NEW.plan_json,
                    COALESCE(NEW.active_session_tools_json, '[]'),
                    COALESCE(NEW.temp_files_json, '[]'),
                    NEW.handoff_state_json,
                    NEW.status, NEW.created_at, NEW.updated_at
                );
            END;

            CREATE TRIGGER IF NOT EXISTS trg_task_checkpoints_delete
            INSTEAD OF DELETE ON task_checkpoints
            BEGIN
                DELETE FROM checkpoints WHERE id = OLD.id;
            END;
            "#,
        )?;

        research_providers::seed_default_research_providers(conn)?;
        web_provider_accounts::seed_default_web_provider_accounts(conn)?;

        Ok(())
    }

    pub fn create_job(&self, job: &Job) -> Result<()> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare_cached(
            r#"
            INSERT INTO jobs (
                id, title, source, flow_id, workspace, input_path, status, tainted,
                messages_json, active_servers_json, step_count, verify_attempts,
                token_in, token_out, cost_usd, last_error, created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
            "#,
        )?;
        stmt.execute(params![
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
        ])?;
        Ok(())
    }

    pub fn update_job(&self, job: &Job) -> Result<()> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare_cached(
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
                updated_at = ?13,
                input_path = ?14
            WHERE id = ?1
            "#,
        )?;
        let affected = stmt.execute(params![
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
            job.input_path,
        ])?;
        if affected == 0 {
            return Err(StorageError::JobNotFound(job.id.clone()));
        }
        Ok(())
    }

    pub fn get_job(&self, job_id: &str) -> Result<Job> {
        let conn = self.lock_conn()?;
        query_job_conn(&conn, job_id)
    }

    /// Fetches all records needed for `AgentRuntime::job_detail` in a single SQLite
    /// connection lock using cached prepared statements.
    pub fn get_job_detail_records(&self, job_id: &str) -> Result<JobDetailRecords> {
        let conn = self.lock_conn()?;
        let job = query_job_conn(&conn, job_id)?;
        let steps = query_steps_conn(&conn, job_id)?;
        let approvals = query_approvals_conn(&conn, job_id)?;
        let tasks = query_tasks_conn(&conn, job_id)?;
        let snapshots = query_snapshots_conn(&conn, job_id)?;
        let swarm_agents = swarm_store::query_swarm_agents_by_job(&conn, job_id).unwrap_or_default();
        Ok(JobDetailRecords {
            job,
            steps,
            approvals,
            tasks,
            snapshots,
            swarm_agents,
        })
    }

    pub fn list_jobs(&self) -> Result<Vec<Job>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare_cached(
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

    /// Lightweight job listing excluding `messages_json` and batching task/approval metadata
    /// in a single indexed SQL query (avoids loading multi-MB transcripts on UI list refreshes).
    pub fn list_job_summaries(&self) -> Result<Vec<JobSummary>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare_cached(
            r#"
            SELECT j.id, j.title, j.source, j.flow_id, j.workspace, j.input_path, j.status, j.tainted,
                   j.active_servers_json, j.step_count, j.verify_attempts,
                   j.token_in, j.token_out, j.cost_usd, j.last_error, j.created_at, j.updated_at,
                   (SELECT COUNT(*) FROM tasks t WHERE t.job_id = j.id) AS task_count,
                   (SELECT COUNT(*) FROM tasks t WHERE t.job_id = j.id AND t.status = 'assigned') AS assigned_task_count,
                   (SELECT a.summary FROM approvals a WHERE a.job_id = j.id AND a.decision = 'pending' ORDER BY a.created_at ASC LIMIT 1) AS pending_approval_summary
            FROM jobs j
            ORDER BY j.created_at DESC
            "#,
        )?;
        let rows = stmt.query_map([], row_to_job_summary)?;
        let mut summaries = Vec::new();
        for row in rows {
            summaries.push(row?);
        }
        Ok(summaries)
    }

    pub fn list_chat_jobs(&self) -> Result<Vec<Job>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare_cached(
            r#"
            SELECT id, title, source, flow_id, workspace, input_path, status, tainted,
                   messages_json, active_servers_json, step_count, verify_attempts,
                   token_in, token_out, cost_usd, last_error, created_at, updated_at
            FROM jobs WHERE source IN ('chat', 'swarm') ORDER BY updated_at DESC
            "#,
        )?;
        let rows = stmt.query_map([], row_to_job)?;
        let mut jobs = Vec::new();
        for row in rows {
            jobs.push(row?);
        }
        Ok(jobs)
    }

    pub fn rename_job(&self, job_id: &str, title: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        let now = Utc::now().to_rfc3339();
        let mut stmt =
            conn.prepare_cached("UPDATE jobs SET title = ?2, updated_at = ?3 WHERE id = ?1")?;
        let affected = stmt.execute(params![job_id, title, &now])?;
        if affected == 0 {
            return Err(StorageError::JobNotFound(job_id.to_string()));
        }
        let _ = conn.execute(
            "UPDATE chat_sessions SET title = ?2, updated_at = ?3 WHERE id = ?1 OR job_id = ?1",
            params![job_id, title, &now],
        );
        Ok(())
    }

    pub fn add_job_tokens(&self, job_id: &str, delta_in: i64, delta_out: i64) -> Result<()> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare_cached(
            "UPDATE jobs SET token_in = token_in + ?2, token_out = token_out + ?3, updated_at = ?4 WHERE id = ?1",
        )?;
        let affected = stmt.execute(params![job_id, delta_in, delta_out, Utc::now().to_rfc3339()])?;
        if affected == 0 {
            return Err(StorageError::JobNotFound(job_id.to_string()));
        }
        Ok(())
    }

    pub fn add_job_cost(&self, job_id: &str, delta_cost_usd: f64) -> Result<()> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare_cached(
            "UPDATE jobs SET cost_usd = cost_usd + ?2, updated_at = ?3 WHERE id = ?1",
        )?;
        let affected = stmt.execute(params![job_id, delta_cost_usd, Utc::now().to_rfc3339()])?;
        if affected == 0 {
            return Err(StorageError::JobNotFound(job_id.to_string()));
        }
        Ok(())
    }

    /// Fetches completed jobs without errors in chunks for streaming export, pushing
    /// status filtering and optional `LIMIT`/`OFFSET` into SQLite.
    pub fn list_completed_jobs_page(&self, offset: usize, limit: usize) -> Result<Vec<Job>> {
        let conn = self.lock_conn()?;
        let limit_i64 = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
        let offset_i64 = i64::try_from(offset).unwrap_or(i64::MAX);
        let mut stmt = conn.prepare_cached(
            r#"
            SELECT id, title, source, flow_id, workspace, input_path, status, tainted,
                   messages_json, active_servers_json, step_count, verify_attempts,
                   token_in, token_out, cost_usd, last_error, created_at, updated_at
            FROM jobs
            WHERE status = 'completed' AND last_error IS NULL
            ORDER BY created_at DESC, rowid DESC
            LIMIT ?1 OFFSET ?2
            "#,
        )?;
        let rows = stmt.query_map(params![limit_i64, offset_i64], row_to_job)?;
        let mut jobs = Vec::new();
        for row in rows {
            jobs.push(row?);
        }
        Ok(jobs)
    }

    /// Counts jobs that are not completed or have `last_error` set (optionally excluding swarm job IDs).
    pub fn count_failed_or_incomplete_jobs(&self, exclude_swarm_jobs: bool) -> Result<usize> {
        let conn = self.lock_conn()?;
        let count: i64 = if exclude_swarm_jobs {
            conn.query_row(
                r#"
                SELECT COUNT(*) FROM jobs j
                WHERE (j.status != 'completed' OR j.last_error IS NOT NULL)
                  AND NOT EXISTS (SELECT 1 FROM swarm_runs sr WHERE sr.job_id = j.id)
                "#,
                [],
                |r| r.get(0),
            )?
        } else {
            conn.query_row(
                "SELECT COUNT(*) FROM jobs WHERE status != 'completed' OR last_error IS NOT NULL",
                [],
                |r| r.get(0),
            )?
        };
        Ok(count.max(0) as usize)
    }

    pub fn delete_job(&self, job_id: &str) -> Result<()> {
        self.delete_conversation_records(job_id)
    }

    /// Atomically deletes a conversation job along with its linked `swarm_runs`
    /// (cascading to `swarm_agents`, `swarm_messages`, `skill_proposals`),
    /// `chat_sessions`, `chat_logs`, `checkpoints`, and `routing_proposals`.
    pub fn delete_conversation_records(&self, job_id: &str) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM swarm_runs WHERE job_id = ?1", params![job_id])?;
        tx.execute("DELETE FROM chat_logs WHERE session_id = ?1", params![job_id])?;
        tx.execute(
            "DELETE FROM chat_sessions WHERE id = ?1 OR job_id = ?1",
            params![job_id],
        )?;
        tx.execute("DELETE FROM checkpoints WHERE task_id = ?1", params![job_id])?;
        tx.execute("DELETE FROM routing_proposals WHERE job_id = ?1", params![job_id])?;
        let affected = tx.execute("DELETE FROM jobs WHERE id = ?1", params![job_id])?;
        if affected == 0 {
            return Err(StorageError::JobNotFound(job_id.to_string()));
        }
        tx.commit()?;
        Ok(())
    }

    pub fn recover_orphaned_jobs(&self) -> Result<usize> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            r#"
            UPDATE jobs
            SET status = 'failed',
                last_error = COALESCE(last_error, 'Phiên chạy trước bị gián đoạn khi đóng ứng dụng.'),
                updated_at = ?1
            WHERE status IN ('planning', 'executing', 'verifying')
            "#,
            params![Utc::now().to_rfc3339()],
        )?;
        Ok(affected)
    }

    pub fn insert_step(&self, step: &Step) -> Result<()> {
        self.insert_step_with_attribution(step, None)
    }

    pub fn insert_step_with_attribution(
        &self,
        step: &Step,
        attribution: Option<&ModelAttribution>,
    ) -> Result<()> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare_cached(
            r#"
            INSERT INTO job_steps (
                id, job_id, step_no, phase, tool_name, args_json, result_ref, status, latency_ms, created_at,
                effective_provider, effective_model, requested_route, fallback_reason
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
            "#,
        )?;
        stmt.execute(params![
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
            attribution.and_then(|a| a.effective_provider.as_deref()),
            attribution.and_then(|a| a.effective_model.as_deref()),
            attribution.and_then(|a| a.requested_route.as_deref()),
            attribution.and_then(|a| a.fallback_reason.as_deref()),
        ])?;
        Ok(())
    }

    pub fn list_step_attributions(&self, job_id: &str) -> Result<Vec<(String, ModelAttribution)>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare_cached(
            r#"
            SELECT id, effective_provider, effective_model, requested_route, fallback_reason
            FROM job_steps
            WHERE job_id = ?1
            ORDER BY step_no ASC, rowid ASC
            "#,
        )?;
        let rows = stmt.query_map(params![job_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                ModelAttribution {
                    effective_provider: r.get(1)?,
                    effective_model: r.get(2)?,
                    requested_route: r.get(3)?,
                    fallback_reason: r.get(4)?,
                },
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn backfill_job_steps_attribution(
        &self,
        job_id: &str,
        attribution: &ModelAttribution,
    ) -> Result<usize> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            r#"
            UPDATE job_steps
            SET effective_provider = ?2,
                effective_model = ?3,
                requested_route = ?4,
                fallback_reason = ?5
            WHERE job_id = ?1
              AND effective_provider IS NULL
              AND effective_model IS NULL
              AND requested_route IS NULL
              AND fallback_reason IS NULL
            "#,
            params![
                job_id,
                attribution.effective_provider,
                attribution.effective_model,
                attribution.requested_route,
                attribution.fallback_reason,
            ],
        )?;
        Ok(affected)
    }

    pub fn list_steps(&self, job_id: &str) -> Result<Vec<Step>> {
        let conn = self.lock_conn()?;
        query_steps_conn(&conn, job_id)
    }

    pub fn create_approval(&self, approval: &Approval) -> Result<()> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare_cached(
            r#"
            INSERT INTO approvals (
                id, job_id, step_id, tool_name, args_json, summary, decision, reviewer_note, created_at, decided_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            "#,
        )?;
        stmt.execute(params![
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
        ])?;
        Ok(())
    }

    pub fn get_pending_approval(&self, job_id: &str) -> Result<Option<Approval>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare_cached(
            r#"
            SELECT id, job_id, step_id, tool_name, args_json, summary, decision, reviewer_note, created_at, decided_at
            FROM approvals WHERE job_id = ?1 AND decision = 'pending'
            ORDER BY created_at DESC LIMIT 1
            "#,
        )?;
        stmt.query_row(params![job_id], row_to_approval)
            .optional()
            .map_err(StorageError::from)
    }

    pub fn list_approvals(&self, job_id: &str) -> Result<Vec<Approval>> {
        let conn = self.lock_conn()?;
        query_approvals_conn(&conn, job_id)
    }

    pub fn decide_approval(
        &self,
        approval_id: &str,
        decision: ApprovalDecision,
        note: Option<String>,
    ) -> Result<()> {
        let conn = self.lock_conn()?;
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
        let conn = self.lock_conn()?;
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
        let conn = self.lock_conn()?;
        query_tasks_conn(&conn, job_id)
    }

    pub fn list_all_tasks(&self) -> Result<Vec<TaskRecord>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare_cached(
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
        let conn = self.lock_conn()?;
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
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE tasks SET status = ?3 WHERE job_id = ?1 AND status = ?2",
            params![job_id, from_status, to_status],
        )?;
        Ok(affected)
    }

    pub fn is_mail_seen(&self, message_id: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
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
        let conn = self.lock_conn()?;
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
            let meta = fs::metadata(&canonical)?;
            if meta.len() > MAX_SNAPSHOT_FILE_BYTES {
                tracing::warn!(
                    job_id = %job_id,
                    file_path = %canonical_str,
                    size_bytes = meta.len(),
                    max_bytes = MAX_SNAPSHOT_FILE_BYTES,
                    "skipping snapshot compression for file exceeding 64 MiB limit"
                );
                (true, None, 0)
            } else {
                let mut file = fs::File::open(&canonical)?;
                let mut hasher = blake3::Hasher::new();
                let mut buf = [0u8; SNAPSHOT_STREAM_BUF_BYTES];
                loop {
                    let n = file.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    hasher.update(&buf[..n]);
                }
                let hash = hasher.finalize().to_hex().to_string();
                let blob_path = self.snapshots_dir.join(format!("{hash}.zst"));
                let csize = if blob_path.exists() {
                    fs::metadata(&blob_path)?.len() as i64
                } else {
                    encode_snapshot_blob_atomic(&mut file, &self.snapshots_dir, &hash, &blob_path)?
                };
                (true, Some(hash), csize)
            }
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

        let conn = self.lock_conn()?;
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
        let conn = self.lock_conn()?;
        query_snapshots_conn(&conn, job_id)
    }

    /// Restore all files touched by `job_id` in reverse order of snapshot creation,
    /// returning each file to its original byte state (or deleting newly created files)
    /// using atomic temp-file decode + rename per file.
    /// Restores all eligible files even if an oversized (>64 MiB) snapshot lacks a blob.
    pub fn restore_job(&self, job_id: &str) -> Result<Vec<String>> {
        let _ = self.get_job(job_id)?;
        let snaps = self.list_snapshots(job_id)?;
        let mut restored = Vec::new();
        let mut first_missing: Option<StorageError> = None;

        for snap in snaps {
            let target = PathBuf::from(&snap.file_path);
            if snap.existed {
                let Some(hash) = snap.blake3_hash else {
                    tracing::warn!(
                        job_id = %job_id,
                        file_path = %snap.file_path,
                        "skipping restore of oversized snapshot without compressed blob"
                    );
                    if first_missing.is_none() {
                        first_missing =
                            Some(StorageError::SnapshotBlobMissing("<none>".to_string()));
                    }
                    continue;
                };
                let blob_path = self.snapshots_dir.join(format!("{hash}.zst"));
                if !blob_path.exists() {
                    tracing::warn!(
                        job_id = %job_id,
                        file_path = %snap.file_path,
                        hash = %hash,
                        "snapshot blob missing during restore"
                    );
                    if first_missing.is_none() {
                        first_missing = Some(StorageError::SnapshotBlobMissing(hash));
                    }
                    continue;
                }
                decode_snapshot_blob_atomic(&blob_path, &target)?;
            } else if target.exists() {
                fs::remove_file(&target)?;
            }
            restored.push(snap.file_path);
        }

        if let Some(err) = first_missing {
            return Err(err);
        }

        let conn = self.lock_conn()?;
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

    /// Best-effort rollback that returns `(restored_paths, skipped_warnings)` without failing
    /// when a job also touched an oversized (>64 MiB) file whose snapshot blob was skipped.
    pub fn restore_job_best_effort(&self, job_id: &str) -> Result<(Vec<String>, Vec<String>)> {
        let _ = self.get_job(job_id)?;
        let snaps = self.list_snapshots(job_id)?;
        let mut restored = Vec::new();
        let mut warnings = Vec::new();

        for snap in snaps {
            let target = PathBuf::from(&snap.file_path);
            if snap.existed {
                let Some(hash) = snap.blake3_hash else {
                    warnings.push(format!(
                        "Bỏ qua khôi phục `{}` (vượt giới hạn snapshot 64 MiB)",
                        snap.file_path
                    ));
                    continue;
                };
                let blob_path = self.snapshots_dir.join(format!("{hash}.zst"));
                if !blob_path.exists() {
                    warnings.push(format!(
                        "Thiếu dữ liệu snapshot `{hash}` cho `{}`",
                        snap.file_path
                    ));
                    continue;
                }
                decode_snapshot_blob_atomic(&blob_path, &target)?;
            } else if target.exists() {
                fs::remove_file(&target)?;
            }
            restored.push(snap.file_path);
        }

        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE jobs SET status = ?2, updated_at = ?3 WHERE id = ?1",
            params![
                job_id,
                JobStatus::RolledBack.as_str(),
                Utc::now().to_rfc3339()
            ],
        )?;
        Ok((restored, warnings))
    }
}

/// Decodes a zstd-compressed snapshot blob into a sibling temporary file in the target's
/// directory and atomically renames it over `target`, preventing mid-stream corruption.
fn decode_snapshot_blob_atomic(blob_path: &Path, target: &Path) -> Result<()> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("restored");
    let tmp_path = parent.join(format!(".{file_name}.restore.{}.tmp", Uuid::new_v4()));

    let decode_res = (|| -> Result<()> {
        let blob_file = fs::File::open(blob_path)?;
        let mut reader = BufReader::with_capacity(SNAPSHOT_STREAM_BUF_BYTES, blob_file);
        let out_file = fs::File::create(&tmp_path)?;
        let mut writer = BufWriter::with_capacity(SNAPSHOT_STREAM_BUF_BYTES, out_file);
        zstd::stream::copy_decode(&mut reader, &mut writer)?;
        writer.flush()?;
        if let Ok(inner) = writer.into_inner() {
            let _ = inner.sync_all();
        }
        Ok(())
    })();

    if let Err(err) = decode_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    Ok(())
}

fn encode_snapshot_blob_atomic(
    file: &mut fs::File,
    snapshots_dir: &Path,
    hash: &str,
    blob_path: &Path,
) -> Result<i64> {
    file.seek(SeekFrom::Start(0))?;
    let tmp_path = snapshots_dir.join(format!(".{hash}.{}.tmp", Uuid::new_v4()));
    let res = (|| -> Result<i64> {
        let mut reader = BufReader::with_capacity(SNAPSHOT_STREAM_BUF_BYTES, file);
        let out = fs::File::create(&tmp_path)?;
        let mut writer = BufWriter::with_capacity(SNAPSHOT_STREAM_BUF_BYTES, out);
        zstd::stream::copy_encode(&mut reader, &mut writer, 3)?;
        writer.flush()?;
        drop(writer);
        let csize = fs::metadata(&tmp_path)?.len() as i64;
        match fs::rename(&tmp_path, blob_path) {
            Ok(()) => Ok(csize),
            Err(err) if blob_path.exists() => {
                let _ = fs::remove_file(&tmp_path);
                let _ = err;
                Ok(fs::metadata(blob_path)?.len() as i64)
            }
            Err(err) => Err(err.into()),
        }
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    res
}

fn query_job_conn(conn: &Connection, job_id: &str) -> Result<Job> {
    let mut stmt = conn.prepare_cached(
        r#"
        SELECT id, title, source, flow_id, workspace, input_path, status, tainted,
               messages_json, active_servers_json, step_count, verify_attempts,
               token_in, token_out, cost_usd, last_error, created_at, updated_at
        FROM jobs WHERE id = ?1
        "#,
    )?;
    stmt.query_row(params![job_id], row_to_job)
        .optional()?
        .ok_or_else(|| StorageError::JobNotFound(job_id.to_string()))
}

fn query_steps_conn(conn: &Connection, job_id: &str) -> Result<Vec<Step>> {
    let mut stmt = conn.prepare_cached(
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

fn query_approvals_conn(conn: &Connection, job_id: &str) -> Result<Vec<Approval>> {
    let mut stmt = conn.prepare_cached(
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

fn query_tasks_conn(conn: &Connection, job_id: &str) -> Result<Vec<TaskRecord>> {
    let mut stmt = conn.prepare_cached(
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

fn query_snapshots_conn(conn: &Connection, job_id: &str) -> Result<Vec<SnapshotRecord>> {
    let mut stmt = conn.prepare_cached(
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

pub(crate) fn parse_dt(s: &str) -> DateTime<Utc> {
    match DateTime::parse_from_rfc3339(s) {
        Ok(d) => d.with_timezone(&Utc),
        Err(err) => {
            tracing::warn!(raw = %s, error = %err, "failed to parse RFC3339 timestamp; falling back to Utc::now()");
            Utc::now()
        }
    }
}

/// Lightweight projection of a `jobs` row excluding the potentially multi-MB `messages_json`,
/// with batched task counts and pending approval summary for fast UI list rendering.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct JobSummary {
    pub id: String,
    pub title: String,
    pub source: String,
    pub flow_id: Option<String>,
    pub workspace: String,
    pub input_path: Option<String>,
    pub status: JobStatus,
    pub tainted: bool,
    pub active_servers_json: String,
    pub step_count: i64,
    pub verify_attempts: i64,
    pub token_in: i64,
    pub token_out: i64,
    pub cost_usd: f64,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub task_count: usize,
    pub assigned_task_count: usize,
    pub pending_approval_summary: Option<String>,
}

impl JobSummary {
    /// Converts this summary into a lightweight `Job` shell with an empty `messages_json` (`"[]"`).
    pub fn into_job_shell(self) -> Job {
        Job {
            id: self.id,
            title: self.title,
            source: self.source,
            flow_id: self.flow_id,
            workspace: self.workspace,
            input_path: self.input_path,
            status: self.status,
            tainted: self.tainted,
            messages_json: "[]".to_string(),
            active_servers_json: self.active_servers_json,
            step_count: self.step_count,
            verify_attempts: self.verify_attempts,
            token_in: self.token_in,
            token_out: self.token_out,
            cost_usd: self.cost_usd,
            last_error: self.last_error,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

fn row_to_job_summary(r: &rusqlite::Row<'_>) -> rusqlite::Result<JobSummary> {
    let status_str: String = r.get(6)?;
    let tainted_int: i64 = r.get(7)?;
    let created_str: String = r.get(15)?;
    let updated_str: String = r.get(16)?;
    let task_count: i64 = r.get(17)?;
    let assigned_task_count: i64 = r.get(18)?;
    let status = JobStatus::parse(&status_str).unwrap_or_else(|| {
        tracing::warn!(status = %status_str, "unknown job status in DB; defaulting to Failed");
        JobStatus::Failed
    });
    Ok(JobSummary {
        id: r.get(0)?,
        title: r.get(1)?,
        source: r.get(2)?,
        flow_id: r.get(3)?,
        workspace: r.get(4)?,
        input_path: r.get(5)?,
        status,
        tainted: tainted_int != 0,
        active_servers_json: r.get(8)?,
        step_count: r.get(9)?,
        verify_attempts: r.get(10)?,
        token_in: r.get(11)?,
        token_out: r.get(12)?,
        cost_usd: r.get(13)?,
        last_error: r.get(14)?,
        created_at: parse_dt(&created_str),
        updated_at: parse_dt(&updated_str),
        task_count: task_count.max(0) as usize,
        assigned_task_count: assigned_task_count.max(0) as usize,
        pending_approval_summary: r.get(19)?,
    })
}

fn row_to_job(r: &rusqlite::Row<'_>) -> rusqlite::Result<Job> {
    let status_str: String = r.get(6)?;
    let tainted_int: i64 = r.get(7)?;
    let created_str: String = r.get(16)?;
    let updated_str: String = r.get(17)?;
    let status = JobStatus::parse(&status_str).unwrap_or_else(|| {
        tracing::warn!(status = %status_str, "unknown job status in DB; defaulting to Failed");
        JobStatus::Failed
    });
    Ok(Job {
        id: r.get(0)?,
        title: r.get(1)?,
        source: r.get(2)?,
        flow_id: r.get(3)?,
        workspace: r.get(4)?,
        input_path: r.get(5)?,
        status,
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

    #[test]
    fn list_rename_and_delete_chat_jobs() {
        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("chat.db"), &tmp.path().join("snaps")).unwrap();

        let mut chat1 = sample_job("chat-1", tmp.path());
        chat1.source = "chat".to_string();
        chat1.title = "First chat".to_string();
        storage.create_job(&chat1).unwrap();

        let flow_job = sample_job("flow-1", tmp.path());
        storage.create_job(&flow_job).unwrap();

        let chats = storage.list_chat_jobs().unwrap();
        assert_eq!(chats.len(), 1);
        assert_eq!(chats[0].id, "chat-1");

        storage.rename_job("chat-1", "Renamed chat").unwrap();
        let reloaded = storage.get_job("chat-1").unwrap();
        assert_eq!(reloaded.title, "Renamed chat");

        storage.delete_job("chat-1").unwrap();
        assert!(storage.list_chat_jobs().unwrap().is_empty());
    }

    #[test]
    fn recover_orphaned_jobs_marks_stuck_jobs_failed_only() {
        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("recover.db"), &tmp.path().join("snaps")).unwrap();

        let mut executing = sample_job("exec-1", tmp.path());
        executing.status = JobStatus::Executing;
        storage.create_job(&executing).unwrap();

        let mut completed = sample_job("done-1", tmp.path());
        completed.status = JobStatus::Completed;
        storage.create_job(&completed).unwrap();

        let mut waiting = sample_job("wait-1", tmp.path());
        waiting.status = JobStatus::WaitingApproval;
        storage.create_job(&waiting).unwrap();

        let recovered = storage.recover_orphaned_jobs().unwrap();
        assert_eq!(recovered, 1);
        assert_eq!(storage.get_job("exec-1").unwrap().status, JobStatus::Failed);
        assert_eq!(
            storage.get_job("done-1").unwrap().status,
            JobStatus::Completed
        );
        assert_eq!(
            storage.get_job("wait-1").unwrap().status,
            JobStatus::WaitingApproval
        );
    }

    fn sample_swarm_run(id: &str, job_id: &str, status: agent_types::SwarmStatus) -> agent_types::SwarmRun {
        let now = Utc::now();
        agent_types::SwarmRun {
            id: id.to_string(),
            job_id: job_id.to_string(),
            user_prompt: "Analyze Q4 sales and draft report".to_string(),
            goal: "Produce Q4 sales executive report".to_string(),
            status,
            plan: Some(agent_types::SwarmPlan {
                goal: "Produce Q4 sales executive report".to_string(),
                analysis: "Split into data extraction and report drafting".to_string(),
                selected_skills: vec!["excel-analysis".to_string()],
                tasks: vec![agent_types::SwarmPlanTask {
                    agent_key: "analyst".to_string(),
                    name: "Data Analyst".to_string(),
                    objective: "Extract Q4 metrics".to_string(),
                    assigned_skills: vec!["excel-analysis".to_string()],
                    servers: vec!["filesystem".to_string()],
                    depends_on: vec![],
                    expected_outputs: vec!["metrics.json".to_string()],
                    model: None,
                    write_scope: Vec::new(),
                    concurrency_hint: None,
                }],
            }),
            selected_skills: vec!["excel-analysis".to_string()],
            rework_round: 0,
            max_rework_rounds: 2,
            evaluation_score: None,
            evaluation_summary: None,
            final_output: None,
            token_in: 120,
            token_out: 45,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn swarm_run_crud_and_lookup_by_job() {
        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("swarm.db"), &tmp.path().join("snaps")).unwrap();

        let mut run = sample_swarm_run("swarm-1", "job-s1", agent_types::SwarmStatus::Planning);
        storage.create_swarm_run(&run).unwrap();

        let fetched = storage.get_swarm_run("swarm-1").unwrap();
        assert_eq!(fetched.goal, run.goal);
        assert_eq!(fetched.status, agent_types::SwarmStatus::Planning);
        assert_eq!(fetched.selected_skills, vec!["excel-analysis".to_string()]);
        assert_eq!(fetched.plan.as_ref().unwrap().tasks.len(), 1);

        let by_job = storage.get_swarm_run_by_job("job-s1").unwrap().unwrap();
        assert_eq!(by_job.id, "swarm-1");
        assert!(storage.get_swarm_run_by_job("missing-job").unwrap().is_none());

        run.status = agent_types::SwarmStatus::Completed;
        run.rework_round = 1;
        run.evaluation_score = Some(92);
        run.evaluation_summary = Some("High quality output".to_string());
        run.final_output = Some("Done".to_string());
        run.token_in = 500;
        run.token_out = 250;
        storage.update_swarm_run(&run).unwrap();

        let runs = storage.list_swarm_runs().unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, agent_types::SwarmStatus::Completed);
        assert_eq!(runs[0].evaluation_score, Some(92));
        assert_eq!(runs[0].rework_round, 1);

        assert!(matches!(
            storage.get_swarm_run("no-such-swarm"),
            Err(StorageError::SwarmNotFound(_))
        ));
        let mut missing_run = run.clone();
        missing_run.id = "no-such-swarm".to_string();
        assert!(matches!(
            storage.update_swarm_run(&missing_run),
            Err(StorageError::SwarmNotFound(_))
        ));
    }

    #[test]
    fn swarm_agents_messages_proposals_and_detail() {
        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("swarm_detail.db"), &tmp.path().join("snaps")).unwrap();

        let run = sample_swarm_run("swarm-d1", "job-d1", agent_types::SwarmStatus::Executing);
        storage.create_swarm_run(&run).unwrap();

        let now = Utc::now();
        let mut agent = agent_types::SwarmAgentNode {
            id: "swarm-d1:analyst".to_string(),
            swarm_id: "swarm-d1".to_string(),
            agent_key: "analyst".to_string(),
            name: "Data Analyst".to_string(),
            role: agent_types::SwarmAgentRole::Subagent,
            status: agent_types::SwarmAgentStatus::Running,
            model: None,
            assigned_skills: vec!["excel-analysis".to_string()],
            servers: vec!["filesystem".to_string()],
            depends_on: vec![],
            objective: "Extract metrics".to_string(),
            attempt: 1,
            output_summary: None,
            artifacts: vec![],
            error: None,
            token_in: 100,
            token_out: 20,
            started_at: Some(now),
            finished_at: None,
        };
        storage.upsert_swarm_agent(&agent).unwrap();

        agent.status = agent_types::SwarmAgentStatus::Completed;
        agent.output_summary = Some("Extracted 12 rows".to_string());
        agent.artifacts = vec!["metrics.json".to_string()];
        agent.finished_at = Some(Utc::now());
        storage.upsert_swarm_agent(&agent).unwrap();

        let agents = storage.list_swarm_agents("swarm-d1").unwrap();
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].status, agent_types::SwarmAgentStatus::Completed);
        assert_eq!(agents[0].artifacts, vec!["metrics.json".to_string()]);

        let m1 = storage
            .append_swarm_message(
                "swarm-d1",
                "orchestrator",
                "analyst",
                agent_types::SwarmMessageKind::Dispatch,
                "Start extraction",
                Some(&serde_json::json!({ "wave": 1 })),
            )
            .unwrap();
        let m2 = storage
            .append_swarm_message(
                "swarm-d1",
                "analyst",
                "orchestrator",
                agent_types::SwarmMessageKind::Result,
                "Finished extraction",
                None,
            )
            .unwrap();
        assert!(m2.id > m1.id);

        let proposal = agent_types::SkillImprovementProposal {
            id: "prop-1".to_string(),
            swarm_id: "swarm-d1".to_string(),
            skill_name: "excel-analysis".to_string(),
            is_new_skill: false,
            title: "Clarify currency normalization".to_string(),
            rationale: "Avoid mixed VND/USD columns".to_string(),
            diff_summary: "+ Normalize currency column before summing".to_string(),
            proposed_content: "---\nname: excel-analysis\n---\nBody".to_string(),
            status: "pending".to_string(),
            created_at: now,
            decided_at: None,
        };
        storage.create_skill_proposal(&proposal).unwrap();
        storage
            .update_skill_proposal_status("prop-1", "applied")
            .unwrap();

        let loaded_prop = storage.get_skill_proposal("prop-1").unwrap();
        assert_eq!(loaded_prop.status, "applied");
        assert!(loaded_prop.decided_at.is_some());
        assert_eq!(storage.list_skill_proposals(None).unwrap().len(), 1);
        assert!(matches!(
            storage.update_skill_proposal_status("missing-prop", "dismissed"),
            Err(StorageError::ProposalNotFound(_))
        ));

        let detail = storage.get_swarm_detail("swarm-d1").unwrap();
        assert_eq!(detail.run.id, "swarm-d1");
        assert_eq!(detail.agents.len(), 1);
        assert_eq!(detail.messages.len(), 2);
        assert_eq!(detail.messages[0].metadata, Some(serde_json::json!({ "wave": 1 })));
        assert_eq!(detail.proposals.len(), 1);
        assert_eq!(detail.proposals[0].status, "applied");
    }

    #[test]
    fn recover_orphaned_swarms_marks_active_swarms_failed_only() {
        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("recover_swarm.db"), &tmp.path().join("snaps"))
                .unwrap();

        storage
            .create_swarm_run(&sample_swarm_run(
                "sw-exec",
                "j1",
                agent_types::SwarmStatus::Executing,
            ))
            .unwrap();
        storage
            .create_swarm_run(&sample_swarm_run(
                "sw-rework",
                "j2",
                agent_types::SwarmStatus::Reworking,
            ))
            .unwrap();
        storage
            .create_swarm_run(&sample_swarm_run(
                "sw-done",
                "j3",
                agent_types::SwarmStatus::Completed,
            ))
            .unwrap();
        storage
            .create_swarm_run(&sample_swarm_run(
                "sw-cancel",
                "j4",
                agent_types::SwarmStatus::Cancelled,
            ))
            .unwrap();

        storage
            .upsert_swarm_agent(&agent_types::SwarmAgentNode {
                id: "sw-exec:w1".to_string(),
                swarm_id: "sw-exec".to_string(),
                agent_key: "w1".to_string(),
                name: "Worker 1".to_string(),
                role: agent_types::SwarmAgentRole::Subagent,
                status: agent_types::SwarmAgentStatus::Running,
                model: None,
                assigned_skills: vec![],
                servers: vec![],
                depends_on: vec![],
                objective: "Work".to_string(),
                attempt: 1,
                output_summary: None,
                artifacts: vec![],
                error: None,
                token_in: 0,
                token_out: 0,
                started_at: Some(Utc::now()),
                finished_at: None,
            })
            .unwrap();

        let recovered = storage.recover_orphaned_swarms().unwrap();
        assert_eq!(recovered, 2);
        assert_eq!(
            storage.get_swarm_run("sw-exec").unwrap().status,
            agent_types::SwarmStatus::Failed
        );
        assert_eq!(
            storage.get_swarm_run("sw-rework").unwrap().status,
            agent_types::SwarmStatus::Failed
        );
        assert_eq!(
            storage.get_swarm_run("sw-done").unwrap().status,
            agent_types::SwarmStatus::Completed
        );
        assert_eq!(
            storage.get_swarm_run("sw-cancel").unwrap().status,
            agent_types::SwarmStatus::Cancelled
        );
        let agents = storage.list_swarm_agents("sw-exec").unwrap();
        assert_eq!(agents[0].status, agent_types::SwarmAgentStatus::Failed);
    }

    #[test]
    fn add_job_tokens_increments_atomically_and_errors_when_missing() {
        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("tok.db"), &tmp.path().join("snaps")).unwrap();

        let mut job = sample_job("job-tok", tmp.path());
        job.token_in = 10;
        job.token_out = 5;
        storage.create_job(&job).unwrap();

        storage.add_job_tokens("job-tok", 120, 45).unwrap();
        storage.add_job_tokens("job-tok", 80, 15).unwrap();

        let loaded = storage.get_job("job-tok").unwrap();
        assert_eq!(loaded.token_in, 210);
        assert_eq!(loaded.token_out, 65);

        assert!(matches!(
            storage.add_job_tokens("missing-job", 1, 2),
            Err(StorageError::JobNotFound(_))
        ));
    }

    #[test]
    fn add_job_cost_increments_atomically_and_errors_when_missing() {
        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("cost.db"), &tmp.path().join("snaps")).unwrap();

        let mut job = sample_job("job-cost", tmp.path());
        job.cost_usd = 0.25;
        storage.create_job(&job).unwrap();

        storage.add_job_cost("job-cost", 0.15).unwrap();
        storage.add_job_cost("job-cost", 0.10).unwrap();

        let loaded = storage.get_job("job-cost").unwrap();
        assert!((loaded.cost_usd - 0.50).abs() < 1e-9);

        assert!(matches!(
            storage.add_job_cost("missing-job", 0.05),
            Err(StorageError::JobNotFound(_))
        ));
    }

    #[test]
    fn streaming_snapshot_and_restore_handles_multichunk_and_oversized_files() {
        let tmp = TempDir::new().unwrap();
        let snaps_dir = tmp.path().join("snaps");
        let storage = Storage::open(&tmp.path().join("stream_snap.db"), &snaps_dir).unwrap();
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();

        let job = sample_job("job-stream", &ws);
        storage.create_job(&job).unwrap();

        // Multi-chunk file (> 4 * 64 KiB) to exercise streaming hashing and compression.
        let large_file = ws.join("large.bin");
        let original: Vec<u8> = (0..(300 * 1024)).map(|i| (i % 251) as u8).collect();
        fs::write(&large_file, &original).unwrap();

        let rec = storage.snapshot_file("job-stream", &large_file).unwrap();
        assert!(rec.existed);
        let expected_hash = blake3::hash(&original).to_hex().to_string();
        assert_eq!(rec.blake3_hash.as_deref(), Some(expected_hash.as_str()));
        assert!(rec.compressed_size > 0);
        assert!(snaps_dir.join(format!("{expected_hash}.zst")).exists());

        // Ensure no leftover .tmp files remain in snapshots_dir.
        let tmp_files: Vec<_> = fs::read_dir(&snaps_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(tmp_files.is_empty());

        fs::write(&large_file, b"corrupted").unwrap();
        storage.restore_job("job-stream").unwrap();
        assert_eq!(fs::read(&large_file).unwrap(), original);

        // Oversized file (> 64 MiB) records existed=true, blake3_hash=None, compressed_size=0 without OOM.
        let huge_job = sample_job("job-huge", &ws);
        storage.create_job(&huge_job).unwrap();
        let huge_file = ws.join("huge.bin");
        let f = fs::File::create(&huge_file).unwrap();
        f.set_len(MAX_SNAPSHOT_FILE_BYTES + 1).unwrap();
        drop(f);

        let huge_rec = storage.snapshot_file("job-huge", &huge_file).unwrap();
        assert!(huge_rec.existed);
        assert_eq!(huge_rec.blake3_hash, None);
        assert_eq!(huge_rec.compressed_size, 0);
        assert!(matches!(
            storage.restore_job("job-huge"),
            Err(StorageError::SnapshotBlobMissing(_))
        ));

        // Mixed job: normal file + oversized file (> 64 MiB) -> normal file IS still restored!
        let mixed_job = sample_job("job-mixed", &ws);
        storage.create_job(&mixed_job).unwrap();
        let small_file = ws.join("notes.txt");
        fs::write(&small_file, b"important original text").unwrap();
        storage.snapshot_file("job-mixed", &small_file).unwrap();
        storage.snapshot_file("job-mixed", &huge_file).unwrap();
        fs::write(&small_file, b"overwritten text").unwrap();

        assert!(matches!(
            storage.restore_job("job-mixed"),
            Err(StorageError::SnapshotBlobMissing(_))
        ));
        assert_eq!(
            fs::read(&small_file).unwrap(),
            b"important original text",
            "normal file must still be restored even when job also had an oversized snapshot"
        );

        fs::write(&small_file, b"overwritten again").unwrap();
        let (restored, warnings) = storage.restore_job_best_effort("job-mixed").unwrap();
        assert_eq!(restored.len(), 1);
        assert_eq!(warnings.len(), 1);
        assert_eq!(fs::read(&small_file).unwrap(), b"important original text");
        assert_eq!(
            storage.get_job("job-mixed").unwrap().status,
            JobStatus::RolledBack
        );
    }

    #[test]
    fn system_db_applies_required_pragmas() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::open(
            &tmp.path().join("eaa_system.db"),
            &tmp.path().join("snaps"),
        )
        .unwrap();

        storage
            .with_conn(|conn| {
                let journal_mode: String =
                    conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
                let synchronous: i64 = conn.query_row("PRAGMA synchronous", [], |r| r.get(0))?;
                let cache_size: i64 = conn.query_row("PRAGMA cache_size", [], |r| r.get(0))?;
                let foreign_keys: i64 = conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?;
                let busy_timeout: i64 = conn.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?;
                let temp_store: i64 = conn.query_row("PRAGMA temp_store", [], |r| r.get(0))?;

                assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
                assert_eq!(synchronous, 1); // NORMAL
                assert_eq!(cache_size, -16000);
                assert_eq!(foreign_keys, 1); // ON
                assert_eq!(busy_timeout, 5000);
                assert_eq!(temp_store, 2); // MEMORY
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn migrates_legacy_state_db_to_eaa_system_db_with_backup_and_drops_knowledge_tables() {
        let tmp = TempDir::new().unwrap();
        let legacy_path = tmp.path().join("state.db");
        let system_path = tmp.path().join("eaa_system.db");
        let snaps_dir = tmp.path().join("snaps");
        fs::create_dir_all(&snaps_dir).unwrap();

        // Seed a realistic legacy monolithic state.db containing operational + knowledge_* tables.
        {
            let conn = Connection::open(&legacy_path).unwrap();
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
                INSERT INTO jobs VALUES (
                    'legacy-job-1', 'Legacy Job', 'desktop', NULL, '/ws', NULL, 'completed', 0,
                    '[]', '[]', 2, 0, 10, 5, 0.01, NULL, '2026-01-01T00:00:00Z', '2026-01-01T00:01:00Z'
                );

                CREATE TABLE chat_logs (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    session_id TEXT NOT NULL,
                    turn_no INTEGER NOT NULL,
                    role TEXT NOT NULL,
                    content TEXT NOT NULL,
                    tool_name TEXT,
                    tool_args_json TEXT,
                    tool_result_summary TEXT,
                    is_error INTEGER NOT NULL DEFAULT 0,
                    latency_ms INTEGER NOT NULL DEFAULT 0,
                    created_at TEXT NOT NULL
                );
                INSERT INTO chat_logs (session_id, turn_no, role, content, created_at)
                VALUES ('legacy-sess-1', 1, 'user', 'Hello legacy', '2026-01-01T00:00:00Z');

                CREATE TABLE task_checkpoints (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    task_id TEXT NOT NULL,
                    step_index INTEGER NOT NULL,
                    plan_json TEXT,
                    active_session_tools_json TEXT NOT NULL,
                    temp_files_json TEXT NOT NULL,
                    handoff_state_json TEXT,
                    status TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                INSERT INTO task_checkpoints (
                    task_id, step_index, active_session_tools_json, temp_files_json, status, created_at, updated_at
                ) VALUES (
                    'legacy-job-1', 3, '["word__read"]', '[]', 'paused', '2026-01-01T00:00:00Z', '2026-01-01T00:01:00Z'
                );

                CREATE TABLE knowledge_chunks (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    file_path TEXT NOT NULL,
                    heading TEXT NOT NULL,
                    content TEXT NOT NULL,
                    tag TEXT NOT NULL
                );
                INSERT INTO knowledge_chunks (file_path, heading, content, tag)
                VALUES ('sop.md', 'Intro', 'Legacy SOP chunk', 'SOP');

                CREATE VIRTUAL TABLE knowledge_fts USING fts5(
                    chunk_id UNINDEXED, file_path UNINDEXED, heading, content, folded_heading, folded_content
                );
                CREATE TABLE knowledge_embeddings (
                    chunk_id INTEGER PRIMARY KEY,
                    dim INTEGER NOT NULL,
                    vec BLOB NOT NULL
                );
                CREATE TABLE knowledge_files (
                    file_path TEXT PRIMARY KEY,
                    tag TEXT NOT NULL,
                    mtime_secs INTEGER NOT NULL,
                    size_bytes INTEGER NOT NULL
                );
                INSERT INTO knowledge_files VALUES ('sop.md', 'SOP', 1700000000, 128);
                "#,
            )
            .unwrap();
        }

        // Opening eaa_system.db automatically triggers one-time migration from sibling state.db.
        let storage = Storage::open(&system_path, &snaps_dir).unwrap();

        // 1. Pre-split backup exists and still has legacy knowledge tables intact.
        let bak_path = tmp.path().join("state.db.pre_split.bak");
        assert!(bak_path.is_file(), "state.db.pre_split.bak must be created");
        assert!(
            legacy_path.is_file(),
            "state.db must remain intact for KnowledgeStore migration"
        );
        {
            let bak_conn = Connection::open(&bak_path).unwrap();
            let count: i64 = bak_conn
                .query_row("SELECT COUNT(*) FROM knowledge_chunks", [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 1);
        }

        // 2. Operational rows migrated cleanly into eaa_system.db.
        let job = storage.get_job("legacy-job-1").unwrap();
        assert_eq!(job.title, "Legacy Job");

        let sess = storage.get_chat_session("legacy-sess-1").unwrap().unwrap();
        assert_eq!(sess.status, "active");
        assert_eq!(storage.list_chat_logs("legacy-sess-1").unwrap().len(), 1);

        let cp = storage
            .get_latest_task_checkpoint("legacy-job-1")
            .unwrap()
            .unwrap();
        assert_eq!(cp.step_index, 3);
        assert_eq!(cp.status, "paused");

        // 3. All 4 legacy knowledge_* tables are dropped from eaa_system.db.
        storage
            .with_conn(|conn| {
                for tbl in LEGACY_KNOWLEDGE_TABLES {
                    let exists: Option<String> = conn
                        .query_row(
                            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?1",
                            params![tbl],
                            |r| r.get(0),
                        )
                        .optional()?;
                    assert!(
                        exists.is_none(),
                        "legacy knowledge table {tbl} should be dropped from eaa_system.db"
                    );
                }
                Ok(())
            })
            .unwrap();

        // 4. Subsequent migration call is a no-op (idempotent).
        let report = Storage::migrate_legacy_state_db(&legacy_path, &system_path).unwrap();
        assert!(!report.migrated);
    }

    #[test]
    fn model_attribution_legacy_migration_roundtrip_and_no_new_tool_objects() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("attr_legacy.db");
        let snaps_dir = tmp.path().join("snaps");

        // Create legacy job_steps and chat_logs WITHOUT model attribution columns.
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
                INSERT INTO jobs VALUES (
                    'j-legacy', 'Legacy', 'chat', NULL, '.', NULL, 'completed', 0, '[]', '[]',
                    1, 0, 0, 0, 0.0, NULL, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'
                );
                CREATE TABLE job_steps (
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
                INSERT INTO job_steps VALUES (
                    's-old', 'j-legacy', 1, 'execute', 'file__read', '{}', 'ok', 'ok', 10, '2026-01-01T00:00:00Z'
                );
                CREATE TABLE chat_sessions (
                    id TEXT PRIMARY KEY,
                    job_id TEXT REFERENCES jobs(id) ON DELETE SET NULL,
                    workspace_id TEXT,
                    title TEXT NOT NULL,
                    model_route TEXT,
                    status TEXT NOT NULL DEFAULT 'active',
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                INSERT INTO chat_sessions VALUES (
                    'j-legacy', 'j-legacy', NULL, 'Legacy', NULL, 'active', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'
                );
                CREATE TABLE chat_logs (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    session_id TEXT NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,
                    turn_no INTEGER NOT NULL,
                    role TEXT NOT NULL,
                    content TEXT NOT NULL,
                    tool_name TEXT,
                    tool_args_json TEXT,
                    tool_result_summary TEXT,
                    is_error INTEGER NOT NULL DEFAULT 0,
                    latency_ms INTEGER NOT NULL DEFAULT 0,
                    created_at TEXT NOT NULL
                );
                INSERT INTO chat_logs (
                    session_id, turn_no, role, content, is_error, latency_ms, created_at
                ) VALUES (
                    'j-legacy', 1, 'assistant', 'legacy reply', 0, 5, '2026-01-01T00:00:00Z'
                );
                "#,
            )
            .unwrap();
        }

        let storage = Storage::open(&db_path, &snaps_dir).unwrap();
        // Re-opening must be idempotent.
        drop(storage);
        let storage = Storage::open(&db_path, &snaps_dir).unwrap();

        let existing_logs = storage.list_chat_logs("j-legacy").unwrap();
        assert_eq!(existing_logs.len(), 1);
        assert_eq!(existing_logs[0].effective_provider, None);
        assert_eq!(existing_logs[0].effective_model, None);
        assert_eq!(existing_logs[0].requested_route, None);
        assert_eq!(existing_logs[0].fallback_reason, None);

        let fb_attr = ModelAttribution {
            effective_provider: Some("ollama-fallback".to_string()),
            effective_model: Some("gpt-oss:120b".to_string()),
            requested_route: Some("web/gemini-default".to_string()),
            fallback_reason: Some("timeout after 30s".to_string()),
        };

        // Insert a new step with explicit attribution and verify backfill does not overwrite it.
        let primary_attr = ModelAttribution {
            effective_provider: Some("web/gemini-default".to_string()),
            effective_model: Some("gemini-2.5-pro".to_string()),
            requested_route: Some("web/gemini-default".to_string()),
            fallback_reason: None,
        };
        let s_new = Step {
            id: "s-new".to_string(),
            job_id: "j-legacy".to_string(),
            step_no: 2,
            phase: "execute".to_string(),
            tool_name: None,
            args_json: None,
            result_ref: Some("done".to_string()),
            status: "ok".to_string(),
            latency_ms: 25,
            created_at: Utc::now(),
        };
        storage
            .insert_step_with_attribution(&s_new, Some(&primary_attr))
            .unwrap();

        let backfilled_steps = storage
            .backfill_job_steps_attribution("j-legacy", &fb_attr)
            .unwrap();
        assert_eq!(backfilled_steps, 1);
        let step_attrs = storage.list_step_attributions("j-legacy").unwrap();
        assert_eq!(step_attrs.len(), 2);
        assert_eq!(step_attrs[0].0, "s-old");
        assert_eq!(step_attrs[0].1, fb_attr);
        assert_eq!(step_attrs[1].0, "s-new");
        assert_eq!(step_attrs[1].1, primary_attr);

        // Chat log roundtrip with builder + backfill.
        let backfilled_logs = storage
            .backfill_chat_logs_attribution("j-legacy", &fb_attr)
            .unwrap();
        assert_eq!(backfilled_logs, 1);

        let inserted = storage
            .append_chat_log(
                &NewChatLogEntry::message("j-legacy", 2, "assistant", "primary reply")
                    .with_model_attribution(primary_attr.clone()),
            )
            .unwrap();
        assert_eq!(inserted.effective_model.as_deref(), Some("gemini-2.5-pro"));
        let all_logs = storage.list_chat_logs("j-legacy").unwrap();
        assert_eq!(all_logs.len(), 2);
        assert_eq!(
            all_logs[0].effective_provider.as_deref(),
            Some("ollama-fallback")
        );
        assert_eq!(all_logs[0].effective_model.as_deref(), Some("gpt-oss:120b"));
        assert_eq!(
            all_logs[0].requested_route.as_deref(),
            Some("web/gemini-default")
        );
        assert_eq!(
            all_logs[0].fallback_reason.as_deref(),
            Some("timeout after 30s")
        );
        assert_eq!(
            all_logs[1].effective_provider.as_deref(),
            Some("web/gemini-default")
        );
        assert_eq!(all_logs[1].fallback_reason, None);

        // Verify zero newly introduced "tool" tables or indexes in sqlite_master.
        // (Only pre-existing legacy tables `mcp_tools` and `tool_embeddings` may exist.)
        storage
            .with_conn(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT type, name FROM sqlite_master WHERE type IN ('table', 'index') AND lower(name) LIKE '%tool%' ORDER BY name",
                )?;
                let found: Vec<(String, String)> = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .filter_map(|r| r.ok())
                    .collect();
                for (_kind, name) in &found {
                    let allowed_preexisting = name == "mcp_tools"
                        || name == "tool_embeddings"
                        || name.starts_with("idx_mcp_tools_")
                        || name.starts_with("idx_tool_embeddings_")
                        || name.starts_with("sqlite_autoindex_mcp_tools_")
                        || name.starts_with("sqlite_autoindex_tool_embeddings_");
                    assert!(
                        allowed_preexisting,
                        "unexpected sqlite object containing 'tool': {name}"
                    );
                }
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn targeted_helpers_delete_job_and_gc_orphan_snapshots_work() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("eaa_system.db");
        let snaps_dir = tmp.path().join("snaps");
        let storage = Storage::open(&db_path, &snaps_dir).unwrap();

        // auto_vacuum=INCREMENTAL is enabled on newly created DBs and callable.
        let auto_vac: i64 = storage
            .with_conn(|c| {
                c.query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
                    .map_err(Into::into)
            })
            .unwrap();
        assert_eq!(auto_vac, 2, "expected INCREMENTAL auto_vacuum (2)");
        storage.incremental_vacuum(Some(10)).unwrap();

        // Create two jobs: one completed, one failed.
        let now = Utc::now();
        let make_job = |id: &str, status: JobStatus, err: Option<&str>| Job {
            id: id.to_string(),
            title: format!("Job {id}"),
            source: "chat".to_string(),
            flow_id: None,
            workspace: tmp.path().to_string_lossy().to_string(),
            input_path: None,
            status,
            tainted: false,
            messages_json: "[]".to_string(),
            active_servers_json: "[]".to_string(),
            step_count: 1,
            verify_attempts: 0,
            token_in: 0,
            token_out: 0,
            cost_usd: 0.0,
            last_error: err.map(str::to_string),
            created_at: now,
            updated_at: now,
        };
        storage
            .create_job(&make_job("j-ok", JobStatus::Completed, None))
            .unwrap();
        storage
            .create_job(&make_job("j-fail", JobStatus::Failed, Some("boom")))
            .unwrap();

        assert_eq!(storage.list_completed_jobs_page(0, 10).unwrap().len(), 1);
        assert_eq!(storage.count_failed_or_incomplete_jobs(false).unwrap(), 1);

        // Chat session ID lookup by job_id returns linked session IDs without full scan.
        storage
            .upsert_chat_session(&NewChatSession::new("sess-alt", "Alt").with_job_id("j-ok"))
            .unwrap();
        let sids = storage.list_chat_session_ids_by_job("j-ok").unwrap();
        assert_eq!(sids, vec!["sess-alt".to_string()]);

        // Design project revision targeted helpers.
        let proj = storage
            .create_design_project(&NewDesignProject::new(
                "proj-wave2",
                "Wave 2",
                "cad.draft",
                tmp.path().to_string_lossy(),
            ))
            .unwrap();
        assert_eq!(storage.count_project_revisions(&proj.id).unwrap(), 0);
        assert!(storage.get_latest_project_revision(&proj.id).unwrap().is_none());
        storage
            .append_design_revision(&NewDesignRevision::new(
                &proj.id,
                "v1",
                agent_types::DesignProjectPhase::Detail2d,
                "first",
                "{}",
                "[]",
            ))
            .unwrap();
        let rev2 = storage
            .append_design_revision(&NewDesignRevision::new(
                &proj.id,
                "v2",
                agent_types::DesignProjectPhase::Detail3d,
                "second",
                r#"{"v":2}"#,
                "[]",
            ))
            .unwrap();
        assert_eq!(storage.count_project_revisions(&proj.id).unwrap(), 2);
        assert_eq!(
            storage
                .get_latest_project_revision(&proj.id)
                .unwrap()
                .unwrap()
                .id,
            rev2.id
        );

        // Snapshot + orphan GC.
        let target = tmp.path().join("doc.txt");
        fs::write(&target, b"snapshot payload").unwrap();
        let snap = storage.snapshot_file("j-ok", &target).unwrap();
        let kept_hash = snap.blake3_hash.unwrap();
        let orphan_path = snaps_dir.join("deadbeefdeadbeef.zst");
        let tmp_path = snaps_dir.join(".inflight.tmp");
        fs::write(&orphan_path, b"orphan").unwrap();
        fs::write(&tmp_path, b"inflight").unwrap();

        assert_eq!(storage.gc_orphan_snapshots().unwrap(), 1);
        assert!(snaps_dir.join(format!("{kept_hash}.zst")).exists());
        assert!(!orphan_path.exists());
        assert!(tmp_path.exists());

        // Add linked chat_logs, checkpoint, and routing proposal to j-ok, then delete_job.
        storage
            .append_chat_log(&NewChatLogEntry::message("j-ok", 1, "user", "hi"))
            .unwrap();
        storage
            .save_task_checkpoint(&NewTaskCheckpoint::new("j-ok", 1, "active"))
            .unwrap();
        storage
            .insert_routing_proposal(&NewRoutingProposal::new(
                FrictionSignalKind::RetrievalMiss,
                "sample",
                "word__open",
                "sum",
            ))
            .unwrap();
        storage.delete_job("j-ok").unwrap();
        assert!(storage.list_chat_logs("j-ok").unwrap().is_empty());
        assert!(storage.list_task_checkpoints("j-ok").unwrap().is_empty());
        assert!(storage.list_chat_session_ids_by_job("j-ok").unwrap().is_empty());

        // Now the referenced snapshot blob is orphaned and GC removes it.
        assert_eq!(storage.gc_orphan_snapshots().unwrap(), 1);
        assert!(!snaps_dir.join(format!("{kept_hash}.zst")).exists());
    }
}
