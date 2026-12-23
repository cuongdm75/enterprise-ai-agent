use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use crate::{DEFAULT_GRACEFUL_DRAIN_TIMEOUT, McpSupervisor, now_epoch_ms};

/// Identifies which execution backend owns or last modified a canonical file path.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FileExecutionOwner {
    Mcp(String),
    Cli(String),
}

/// Ownership and handoff telemetry for a canonical file path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileOwnershipRecord {
    pub canonical_path: PathBuf,
    pub current_owner: Option<FileExecutionOwner>,
    pub last_owner: Option<FileExecutionOwner>,
    pub last_handoff_at_ms: Option<u64>,
    pub handoff_count: u64,
}

/// RAII guard serializing access to a canonical file path across CLI and MCP execution.
///
/// Dropping this guard clears `current_owner` (while preserving `last_owner` for
/// subsequent handoff detection) and releases the per-path async mutex.
pub struct FileHandoffGuard {
    key: String,
    canonical_path: PathBuf,
    owner: FileExecutionOwner,
    handoff_triggered: bool,
    shutdown_mcp_server: Option<String>,
    records: Arc<std::sync::Mutex<HashMap<String, FileOwnershipRecord>>>,
    _path_lock: OwnedMutexGuard<()>,
}

impl FileHandoffGuard {
    pub fn canonical_path(&self) -> &Path {
        &self.canonical_path
    }

    pub fn owner(&self) -> &FileExecutionOwner {
        &self.owner
    }

    /// Returns `true` if acquiring this guard switched ownership from a different execution owner.
    pub fn handoff_triggered(&self) -> bool {
        self.handoff_triggered
    }

    /// Returns the MCP `server_id` that was gracefully shut down during this handoff, if any.
    pub fn shutdown_mcp_server(&self) -> Option<&str> {
        self.shutdown_mcp_server.as_deref()
    }
}

impl Drop for FileHandoffGuard {
    fn drop(&mut self) {
        let mut guard = self.records.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rec) = guard.get_mut(&self.key)
            && rec.current_owner.as_ref() == Some(&self.owner)
        {
            rec.current_owner = None;
        }
    }
}

/// Windows-safe coordinator that serializes CLI <-> MCP access per canonical file path.
///
/// When an MCP server previously held or wrote a file and a CLI command requests that
/// file, `FileLockHandoff` serializes access on the canonical path and gracefully
/// drains/shuts down the conflicting MCP server before returning the guard so Windows
/// releases all OS file handles and avoids sharing violations (`ERROR_SHARING_VIOLATION`).
pub struct FileLockHandoff {
    locks: std::sync::Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    records: Arc<std::sync::Mutex<HashMap<String, FileOwnershipRecord>>>,
    drain_timeout: Duration,
}

impl Default for FileLockHandoff {
    fn default() -> Self {
        Self::new()
    }
}

impl FileLockHandoff {
    pub fn new() -> Self {
        Self {
            locks: std::sync::Mutex::new(HashMap::new()),
            records: Arc::new(std::sync::Mutex::new(HashMap::new())),
            drain_timeout: DEFAULT_GRACEFUL_DRAIN_TIMEOUT,
        }
    }

    pub fn with_drain_timeout(mut self, drain_timeout: Duration) -> Self {
        self.drain_timeout = drain_timeout;
        self
    }

    pub fn drain_timeout(&self) -> Duration {
        self.drain_timeout
    }

    fn path_mutex(&self, key: &str) -> Arc<AsyncMutex<()>> {
        let mut locks = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            locks
                .entry(key.to_string())
                .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
        )
    }

    /// Acquire exclusive handoff ownership of `path` for a mutating CLI invocation (`app_name`).
    ///
    /// If an MCP server previously owned or last wrote this canonical path, this method
    /// gracefully drains and shuts down that MCP server via `supervisor` before returning
    /// the guard so OS file handles are released.
    pub async fn acquire_for_cli(
        &self,
        path: &Path,
        app_name: &str,
        supervisor: &McpSupervisor,
    ) -> anyhow::Result<FileHandoffGuard> {
        self.acquire_for_cli_with_mode(path, app_name, supervisor, true)
            .await
    }

    /// Acquire a read-only CLI guard for `path` (`info`/`inspect`/`extract`) without killing
    /// any live MCP server that previously touched `path`.
    pub async fn acquire_for_cli_readonly(
        &self,
        path: &Path,
        app_name: &str,
    ) -> anyhow::Result<FileHandoffGuard> {
        let canonical_path = canonicalize_handoff_path(path);
        let key = path_lock_key(&canonical_path);
        let mutex = self.path_mutex(&key);
        let path_lock = mutex.lock_owned().await;

        let new_owner = FileExecutionOwner::Cli(app_name.to_string());
        {
            let mut guard = self.records.lock().unwrap_or_else(|e| e.into_inner());
            let entry = guard
                .entry(key.clone())
                .or_insert_with(|| FileOwnershipRecord {
                    canonical_path: canonical_path.clone(),
                    current_owner: None,
                    last_owner: None,
                    last_handoff_at_ms: None,
                    handoff_count: 0,
                });
            entry.canonical_path = canonical_path.clone();
            entry.current_owner = Some(new_owner.clone());
            // Preserve any prior MCP `last_owner` so a future mutating CLI call still triggers handoff.
            if entry.last_owner.is_none() {
                entry.last_owner = Some(new_owner.clone());
            }
        }

        Ok(FileHandoffGuard {
            key,
            canonical_path,
            owner: new_owner,
            handoff_triggered: false,
            shutdown_mcp_server: None,
            records: Arc::clone(&self.records),
            _path_lock: path_lock,
        })
    }

    /// Acquire handoff ownership of `path` for a CLI invocation (`app_name`).
    ///
    /// When `mutating` is `false` (read-only CLI commands such as `info`/`inspect`/`extract`),
    /// any live MCP server that previously owned `path` is left running to avoid cold-start
    /// respawn churn. When `mutating` is `true`, a conflicting MCP server is gracefully
    /// drained and shut down so Windows releases OS file handles.
    pub async fn acquire_for_cli_with_mode(
        &self,
        path: &Path,
        app_name: &str,
        supervisor: &McpSupervisor,
        mutating: bool,
    ) -> anyhow::Result<FileHandoffGuard> {
        if !mutating {
            return self.acquire_for_cli_readonly(path, app_name).await;
        }
        let canonical_path = canonicalize_handoff_path(path);
        let key = path_lock_key(&canonical_path);
        let mutex = self.path_mutex(&key);
        let path_lock = mutex.lock_owned().await;

        let new_owner = FileExecutionOwner::Cli(app_name.to_string());
        let prev_owner = {
            let guard = self.records.lock().unwrap_or_else(|e| e.into_inner());
            guard.get(&key).and_then(|rec| rec.last_owner.clone())
        };

        let mut handoff_triggered = false;
        let mut shutdown_mcp_server = None;

        match &prev_owner {
            Some(FileExecutionOwner::Mcp(prev_server_id)) => {
                handoff_triggered = true;
                let was_running = supervisor
                    .shutdown_server_with_options(prev_server_id, true, self.drain_timeout)
                    .await?;
                if was_running {
                    tracing::debug!(
                        server = %prev_server_id,
                        cli_app = %app_name,
                        path = %canonical_path.display(),
                        "shut down MCP server for CLI file-lock handoff"
                    );
                    shutdown_mcp_server = Some(prev_server_id.clone());
                }
            }
            Some(FileExecutionOwner::Cli(prev_app)) if prev_app != app_name => {
                handoff_triggered = true;
            }
            _ => {}
        }

        {
            let mut guard = self.records.lock().unwrap_or_else(|e| e.into_inner());
            let entry = guard
                .entry(key.clone())
                .or_insert_with(|| FileOwnershipRecord {
                    canonical_path: canonical_path.clone(),
                    current_owner: None,
                    last_owner: None,
                    last_handoff_at_ms: None,
                    handoff_count: 0,
                });
            entry.canonical_path = canonical_path.clone();
            entry.current_owner = Some(new_owner.clone());
            entry.last_owner = Some(new_owner.clone());
            if handoff_triggered {
                entry.last_handoff_at_ms = Some(now_epoch_ms());
                entry.handoff_count = entry.handoff_count.saturating_add(1);
            }
        }

        Ok(FileHandoffGuard {
            key,
            canonical_path,
            owner: new_owner,
            handoff_triggered,
            shutdown_mcp_server,
            records: Arc::clone(&self.records),
            _path_lock: path_lock,
        })
    }

    /// Acquire exclusive handoff ownership of `path` for an MCP server (`server_id`).
    ///
    /// Serializes against any in-progress CLI or MCP operation on the same canonical path
    /// and updates the tracked execution owner to `FileExecutionOwner::Mcp(server_id)`.
    pub async fn acquire_for_mcp(
        &self,
        path: &Path,
        server_id: &str,
    ) -> anyhow::Result<FileHandoffGuard> {
        let canonical_path = canonicalize_handoff_path(path);
        let key = path_lock_key(&canonical_path);
        let mutex = self.path_mutex(&key);
        let path_lock = mutex.lock_owned().await;

        let new_owner = FileExecutionOwner::Mcp(server_id.to_string());
        let prev_owner = {
            let guard = self.records.lock().unwrap_or_else(|e| e.into_inner());
            guard.get(&key).and_then(|rec| rec.last_owner.clone())
        };

        let handoff_triggered = prev_owner.as_ref().is_some_and(|prev| prev != &new_owner);

        {
            let mut guard = self.records.lock().unwrap_or_else(|e| e.into_inner());
            let entry = guard
                .entry(key.clone())
                .or_insert_with(|| FileOwnershipRecord {
                    canonical_path: canonical_path.clone(),
                    current_owner: None,
                    last_owner: None,
                    last_handoff_at_ms: None,
                    handoff_count: 0,
                });
            entry.canonical_path = canonical_path.clone();
            entry.current_owner = Some(new_owner.clone());
            entry.last_owner = Some(new_owner.clone());
            if handoff_triggered {
                entry.last_handoff_at_ms = Some(now_epoch_ms());
                entry.handoff_count = entry.handoff_count.saturating_add(1);
            }
        }

        Ok(FileHandoffGuard {
            key,
            canonical_path,
            owner: new_owner,
            handoff_triggered,
            shutdown_mcp_server: None,
            records: Arc::clone(&self.records),
            _path_lock: path_lock,
        })
    }

    /// Acquire exclusive handoff ownership of `path` for an MCP server (`server_id`),
    /// additionally shutting down a *different* conflicting MCP server if one previously owned `path`.
    pub async fn acquire_for_mcp_with_supervisor(
        &self,
        path: &Path,
        server_id: &str,
        supervisor: &McpSupervisor,
    ) -> anyhow::Result<FileHandoffGuard> {
        let canonical_path = canonicalize_handoff_path(path);
        let key = path_lock_key(&canonical_path);
        let mutex = self.path_mutex(&key);
        let path_lock = mutex.lock_owned().await;

        let new_owner = FileExecutionOwner::Mcp(server_id.to_string());
        let prev_owner = {
            let guard = self.records.lock().unwrap_or_else(|e| e.into_inner());
            guard.get(&key).and_then(|rec| rec.last_owner.clone())
        };

        let handoff_triggered = prev_owner.as_ref().is_some_and(|prev| prev != &new_owner);
        let mut shutdown_mcp_server = None;

        if let Some(FileExecutionOwner::Mcp(prev_server_id)) = &prev_owner
            && prev_server_id != server_id
        {
            let was_running = supervisor
                .shutdown_server_with_options(prev_server_id, true, self.drain_timeout)
                .await?;
            if was_running {
                tracing::debug!(
                    previous_server = %prev_server_id,
                    next_server = %server_id,
                    path = %canonical_path.display(),
                    "shut down conflicting MCP server for cross-MCP file-lock handoff"
                );
                shutdown_mcp_server = Some(prev_server_id.clone());
            }
        }

        {
            let mut guard = self.records.lock().unwrap_or_else(|e| e.into_inner());
            let entry = guard
                .entry(key.clone())
                .or_insert_with(|| FileOwnershipRecord {
                    canonical_path: canonical_path.clone(),
                    current_owner: None,
                    last_owner: None,
                    last_handoff_at_ms: None,
                    handoff_count: 0,
                });
            entry.canonical_path = canonical_path.clone();
            entry.current_owner = Some(new_owner.clone());
            entry.last_owner = Some(new_owner.clone());
            if handoff_triggered {
                entry.last_handoff_at_ms = Some(now_epoch_ms());
                entry.handoff_count = entry.handoff_count.saturating_add(1);
            }
        }

        Ok(FileHandoffGuard {
            key,
            canonical_path,
            owner: new_owner,
            handoff_triggered,
            shutdown_mcp_server,
            records: Arc::clone(&self.records),
            _path_lock: path_lock,
        })
    }

    /// Return the current ownership/handoff record for `path`, if tracked.
    pub fn ownership(&self, path: &Path) -> Option<FileOwnershipRecord> {
        let canonical = canonicalize_handoff_path(path);
        let key = path_lock_key(&canonical);
        let guard = self.records.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(&key).cloned()
    }

    /// Return all tracked file ownership records, sorted by canonical path.
    pub fn tracked_files(&self) -> Vec<FileOwnershipRecord> {
        let guard = self.records.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<FileOwnershipRecord> = guard.values().cloned().collect();
        out.sort_by(|a, b| a.canonical_path.cmp(&b.canonical_path));
        out
    }

    /// Remove tracking metadata for `path` if no execution owner currently holds its lock.
    pub fn forget_path(&self, path: &Path) -> bool {
        let canonical = canonicalize_handoff_path(path);
        let key = path_lock_key(&canonical);
        let mut guard = self.records.lock().unwrap_or_else(|e| e.into_inner());
        match guard.get(&key) {
            Some(rec) if rec.current_owner.is_none() => {
                guard.remove(&key);
                true
            }
            _ => false,
        }
    }
}

/// Canonicalize `path` in a Windows-safe way (avoiding `\\?\` prefixes via `dunce` and
/// resolving the nearest existing ancestor when the target file does not exist yet).
pub fn canonicalize_handoff_path(path: &Path) -> PathBuf {
    if let Ok(canon) = dunce::canonicalize(path) {
        return canon;
    }

    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    };

    let normalized = normalize_lexical(&abs);

    // Walk up until an existing ancestor is found, canonicalize it, and re-append tail.
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = normalized.as_path();
    while !cursor.exists() {
        match (cursor.file_name(), cursor.parent()) {
            (Some(name), Some(parent)) => {
                tail.push(name.to_os_string());
                cursor = parent;
            }
            _ => return normalized,
        }
    }

    let mut base = dunce::canonicalize(cursor).unwrap_or_else(|_| cursor.to_path_buf());
    for part in tail.into_iter().rev() {
        base.push(part);
    }
    base
}

fn normalize_lexical(path: &Path) -> PathBuf {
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

fn path_lock_key(canonical: &Path) -> String {
    let raw = canonical.to_string_lossy();
    #[cfg(windows)]
    {
        let mut normalized = raw.replace('/', "\\");
        while normalized.len() > 3 && normalized.ends_with('\\') {
            normalized.pop();
        }
        normalized.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        raw.into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use agent_types::McpServerConfig;
    use async_trait::async_trait;
    use serde_json::Value;

    use crate::{McpCallResult, McpToolInfo, McpTransport, Result as McpResult};

    struct AliveMockTransport {
        alive: AtomicBool,
    }

    #[async_trait]
    impl McpTransport for AliveMockTransport {
        async fn list_tools(&self) -> McpResult<Vec<McpToolInfo>> {
            Ok(Vec::new())
        }
        async fn call_tool(&self, _name: &str, _arguments: Value) -> McpResult<McpCallResult> {
            Ok(McpCallResult::default())
        }
        async fn is_alive(&self) -> bool {
            self.alive.load(Ordering::SeqCst)
        }
        async fn shutdown(&self) -> McpResult<()> {
            self.alive.store(false, Ordering::SeqCst);
            Ok(())
        }
    }

    #[tokio::test]
    async fn readonly_cli_handoff_does_not_kill_live_mcp_server() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let target = tmp.path().join("report.docx");
        std::fs::write(&target, b"hello").expect("write");

        let mut configs = BTreeMap::new();
        configs.insert(
            "word".to_string(),
            McpServerConfig::stdio("mock-word".to_string(), Vec::new()),
        );
        let sup = McpSupervisor::new(configs, Duration::from_secs(5), 32);
        let transport = Arc::new(AliveMockTransport {
            alive: AtomicBool::new(true),
        });
        let tr_clone = Arc::clone(&transport);
        sup.register_mock_transport_factory("word", move || Arc::clone(&tr_clone) as Arc<dyn McpTransport>)
            .await;
        // Spawn mock MCP server via call_tool
        let _ = sup.call_tool("word__noop", Value::Null).await.expect("spawn");
        assert!(sup.is_server_running("word").await);

        let handoff = FileLockHandoff::new();
        // 1. MCP acquires ownership of `report.docx`
        let mcp_guard = handoff.acquire_for_mcp(&target, "word").await.expect("mcp");
        drop(mcp_guard);

        // 2. Read-only CLI call (`mutating: false`) must NOT shut down the live MCP server
        let ro_guard = handoff
            .acquire_for_cli_with_mode(&target, "word", &sup, false)
            .await
            .expect("readonly cli");
        assert!(!ro_guard.handoff_triggered());
        assert!(ro_guard.shutdown_mcp_server().is_none());
        assert!(sup.is_server_running("word").await);
        drop(ro_guard);

        // 3. Subsequent mutating CLI call (`mutating: true`) MUST still trigger handoff and shut down MCP
        let rw_guard = handoff
            .acquire_for_cli(&target, "word", &sup)
            .await
            .expect("mutating cli");
        assert!(rw_guard.handoff_triggered());
        assert_eq!(rw_guard.shutdown_mcp_server(), Some("word"));
        assert!(!sup.is_server_running("word").await);
    }
}
