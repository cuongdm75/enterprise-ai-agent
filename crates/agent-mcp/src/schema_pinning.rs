use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{McpError, McpToolInfo};

const SCHEMA_PINS_VERSION: u32 = 1;
pub const SCHEMA_PINS_SIDECAR_FILENAME: &str = "mcp_schema_pins.json";

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Returns the sibling `mcp_schema_pins.json` path next to a capability cache file.
pub fn sidecar_path_for_cache(cache_path: &Path) -> PathBuf {
    match cache_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(SCHEMA_PINS_SIDECAR_FILENAME),
        _ => PathBuf::from(SCHEMA_PINS_SIDECAR_FILENAME),
    }
}

/// Recursively sorts all object keys using a `BTreeMap` so serialization is canonical.
pub fn canonicalize_json_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted: BTreeMap<String, Value> = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k.clone(), canonicalize_json_value(v));
            }
            let mut out = Map::new();
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize_json_value).collect()),
        other => other.clone(),
    }
}

/// Computes the lowercase SHA-256 hex digest over normalized `{server, name, description, input_schema}`.
pub fn compute_tool_schema_hash(server: &str, tool: &McpToolInfo) -> String {
    let normalized = canonicalize_json_value(&json!({
        "server": server,
        "name": tool.name,
        "description": tool.description,
        "input_schema": tool.input_schema,
    }));
    let bytes = serde_json::to_vec(&normalized).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolPinEntry {
    pub server: String,
    pub tool: String,
    pub schema_hash: String,
    pub pinned_at_epoch_secs: u64,
    pub last_verified_epoch_secs: u64,
    #[serde(default)]
    pub approved_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolPinMismatch {
    pub server: String,
    pub tool: String,
    pub expected_hash: String,
    pub actual_hash: String,
    pub reason: String,
}

impl ToolPinMismatch {
    pub fn into_mcp_error(self) -> McpError {
        McpError::PinMismatch {
            server: self.server,
            tool: self.tool,
            expected_hash: self.expected_hash,
            actual_hash: self.actual_hash,
            reason: self.reason,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinCheckReport {
    pub server: String,
    pub pinned_new: Vec<String>,
    pub verified_ok: Vec<String>,
    pub mismatches: Vec<ToolPinMismatch>,
}

impl PinCheckReport {
    pub fn is_clean(&self) -> bool {
        self.mismatches.is_empty()
    }

    pub fn first_error(&self) -> Option<McpError> {
        self.mismatches.first().cloned().map(ToolPinMismatch::into_mcp_error)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PinEnforcementMode {
    #[default]
    TrustOnFirstUse,
    StrictApprovedOnly,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedSchemaPins {
    #[serde(default = "default_schema_version")]
    version: u32,
    #[serde(default)]
    pins: BTreeMap<String, BTreeMap<String, ToolPinEntry>>,
}

fn default_schema_version() -> u32 {
    SCHEMA_PINS_VERSION
}

#[derive(Debug, Default)]
struct PinStoreState {
    pins: BTreeMap<String, BTreeMap<String, ToolPinEntry>>,
    quarantined: BTreeMap<(String, String), ToolPinMismatch>,
}

/// Thread-safe store for pinned MCP tool schemas with optional atomic JSON sidecar persistence.
pub struct McpSchemaPinStore {
    path: Option<PathBuf>,
    mode: PinEnforcementMode,
    state: RwLock<PinStoreState>,
    save_lock: Mutex<()>,
}

impl McpSchemaPinStore {
    pub fn load_or_new(path: PathBuf) -> Self {
        Self::load_or_new_with_mode(path, PinEnforcementMode::TrustOnFirstUse)
    }

    pub fn load_or_new_with_mode(path: PathBuf, mode: PinEnforcementMode) -> Self {
        let mut loaded = BTreeMap::new();
        if path.exists() {
            match fs::read(&path) {
                Ok(bytes) => match serde_json::from_slice::<PersistedSchemaPins>(&bytes) {
                    Ok(persisted) => {
                        loaded = persisted.pins;
                    }
                    Err(e) => {
                        tracing::warn!(
                            path = %path.display(),
                            error = %e,
                            "ignoring invalid MCP schema pin store file; starting empty"
                        );
                    }
                },
                Err(e) => {
                    tracing::warn!(
                        path = %path.display(),
                        error = %e,
                        "failed reading MCP schema pin store file; starting empty"
                    );
                }
            }
        }

        Self {
            path: Some(path),
            mode,
            state: RwLock::new(PinStoreState {
                pins: loaded,
                quarantined: BTreeMap::new(),
            }),
            save_lock: Mutex::new(()),
        }
    }

    pub fn in_memory(mode: PinEnforcementMode) -> Self {
        Self {
            path: None,
            mode,
            state: RwLock::new(PinStoreState::default()),
            save_lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn mode(&self) -> PinEnforcementMode {
        self.mode
    }

    pub fn verify_server_tools(&self, server: &str, tools: &[McpToolInfo]) -> PinCheckReport {
        let now = now_epoch_secs();
        let mut report = PinCheckReport {
            server: server.to_string(),
            ..Default::default()
        };
        let mut dirty = false;

        let _save_guard = self.save_lock.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
            for tool in tools {
                let actual_hash = compute_tool_schema_hash(server, tool);
                let key = (server.to_string(), tool.name.clone());
                let existing_hash = state
                    .pins
                    .get(server)
                    .and_then(|m| m.get(&tool.name))
                    .map(|p| p.schema_hash.clone());

                match existing_hash {
                    Some(expected_hash) if expected_hash == actual_hash => {
                        if let Some(entry) = state
                            .pins
                            .get_mut(server)
                            .and_then(|m| m.get_mut(&tool.name))
                        {
                            entry.last_verified_epoch_secs = now;
                        }
                        state.quarantined.remove(&key);
                        report.verified_ok.push(tool.name.clone());
                    }
                    Some(expected_hash) => {
                        let mismatch = ToolPinMismatch {
                            server: server.to_string(),
                            tool: tool.name.clone(),
                            expected_hash,
                            actual_hash,
                            reason: "tool schema hash changed since pinned baseline (possible rug-pull)"
                                .to_string(),
                        };
                        state.quarantined.insert(key, mismatch.clone());
                        report.mismatches.push(mismatch);
                    }
                    None => match self.mode {
                        PinEnforcementMode::TrustOnFirstUse => {
                            let entry = ToolPinEntry {
                                server: server.to_string(),
                                tool: tool.name.clone(),
                                schema_hash: actual_hash,
                                pinned_at_epoch_secs: now,
                                last_verified_epoch_secs: now,
                                approved_by: Some("tofu".to_string()),
                            };
                            state
                                .pins
                                .entry(server.to_string())
                                .or_default()
                                .insert(tool.name.clone(), entry);
                            state.quarantined.remove(&key);
                            report.pinned_new.push(tool.name.clone());
                            dirty = true;
                        }
                        PinEnforcementMode::StrictApprovedOnly => {
                            let mismatch = ToolPinMismatch {
                                server: server.to_string(),
                                tool: tool.name.clone(),
                                expected_hash: String::new(),
                                actual_hash,
                                reason: "unapproved tool blocked under StrictApprovedOnly pin policy"
                                    .to_string(),
                            };
                            state.quarantined.insert(key, mismatch.clone());
                            report.mismatches.push(mismatch);
                        }
                    },
                }
            }
        }

        if dirty
            && self.path.is_some()
            && let Err(e) = self.save_locked()
        {
            tracing::warn!(
                path = ?self.path,
                server = %server,
                error = %e,
                "failed persisting MCP schema pin store after TOFU pinning"
            );
        }

        report
    }

    pub fn check_dispatch_allowed(&self, server: &str, tool: &str) -> crate::Result<()> {
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        let key = (server.to_string(), tool.to_string());
        if let Some(mismatch) = state.quarantined.get(&key) {
            return Err(mismatch.clone().into_mcp_error());
        }
        if self.mode == PinEnforcementMode::StrictApprovedOnly {
            let is_pinned = state
                .pins
                .get(server)
                .is_some_and(|m| m.contains_key(tool));
            if !is_pinned {
                return Err(McpError::PinMismatch {
                    server: server.to_string(),
                    tool: tool.to_string(),
                    expected_hash: String::new(),
                    actual_hash: String::new(),
                    reason: "tool has no approved schema pin under StrictApprovedOnly policy"
                        .to_string(),
                });
            }
        }
        Ok(())
    }

    pub fn approve_pin(&self, server: &str, tool: &McpToolInfo) -> std::io::Result<ToolPinEntry> {
        let now = now_epoch_secs();
        let entry = ToolPinEntry {
            server: server.to_string(),
            tool: tool.name.clone(),
            schema_hash: compute_tool_schema_hash(server, tool),
            pinned_at_epoch_secs: now,
            last_verified_epoch_secs: now,
            approved_by: Some("explicit".to_string()),
        };

        let _save_guard = self.save_lock.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
            state
                .pins
                .entry(server.to_string())
                .or_default()
                .insert(tool.name.clone(), entry.clone());
            state
                .quarantined
                .remove(&(server.to_string(), tool.name.clone()));
        }
        self.save_locked()?;
        Ok(entry)
    }

    pub fn approve_server_pins(
        &self,
        server: &str,
        tools: &[McpToolInfo],
    ) -> std::io::Result<Vec<ToolPinEntry>> {
        let now = now_epoch_secs();
        let mut entries = Vec::with_capacity(tools.len());

        let _save_guard = self.save_lock.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
            let server_map = state.pins.entry(server.to_string()).or_default();
            for tool in tools {
                let entry = ToolPinEntry {
                    server: server.to_string(),
                    tool: tool.name.clone(),
                    schema_hash: compute_tool_schema_hash(server, tool),
                    pinned_at_epoch_secs: now,
                    last_verified_epoch_secs: now,
                    approved_by: Some("explicit".to_string()),
                };
                server_map.insert(tool.name.clone(), entry.clone());
                entries.push(entry);
            }
            for tool in tools {
                state
                    .quarantined
                    .remove(&(server.to_string(), tool.name.clone()));
            }
        }
        self.save_locked()?;
        Ok(entries)
    }

    pub fn is_quarantined(&self, server: &str, tool: &str) -> bool {
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        state
            .quarantined
            .contains_key(&(server.to_string(), tool.to_string()))
    }

    pub fn quarantined_tools(&self) -> Vec<ToolPinMismatch> {
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        state.quarantined.values().cloned().collect()
    }

    pub fn get_pin(&self, server: &str, tool: &str) -> Option<ToolPinEntry> {
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        state
            .pins
            .get(server)
            .and_then(|m| m.get(tool))
            .cloned()
    }

    pub fn list_pins(&self, server: Option<&str>) -> Vec<ToolPinEntry> {
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        match server {
            Some(srv) => state
                .pins
                .get(srv)
                .map(|m| m.values().cloned().collect())
                .unwrap_or_default(),
            None => state
                .pins
                .values()
                .flat_map(|m| m.values().cloned())
                .collect(),
        }
    }

    pub fn revoke_pin(&self, server: &str, tool: &str) -> std::io::Result<bool> {
        let _save_guard = self.save_lock.lock().unwrap_or_else(|e| e.into_inner());
        let removed = {
            let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
            let mut did_remove = false;
            if let Some(server_map) = state.pins.get_mut(server) {
                did_remove = server_map.remove(tool).is_some();
                if server_map.is_empty() {
                    state.pins.remove(server);
                }
            }
            state
                .quarantined
                .remove(&(server.to_string(), tool.to_string()));
            did_remove
        };
        if removed {
            self.save_locked()?;
        }
        Ok(removed)
    }

    pub fn save(&self) -> std::io::Result<()> {
        let _save_guard = self.save_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.save_locked()
    }

    fn save_locked(&self) -> std::io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let payload = {
            let state = self.state.read().unwrap_or_else(|e| e.into_inner());
            PersistedSchemaPins {
                version: SCHEMA_PINS_VERSION,
                pins: state.pins.clone(),
            }
        };
        let bytes = serde_json::to_vec_pretty(&payload).map_err(std::io::Error::other)?;

        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;

        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(SCHEMA_PINS_SIDECAR_FILENAME);
        let tmp_path = parent.join(format!(".{}.{}.tmp", file_name, Uuid::new_v4()));

        let write_result = (|| -> std::io::Result<()> {
            let mut file = fs::File::create(&tmp_path)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(e) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(e);
        }

        if let Err(e) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(e);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    fn sample_tool(name: &str, desc: &str, schema: Value) -> McpToolInfo {
        McpToolInfo {
            name: name.to_string(),
            description: desc.to_string(),
            input_schema: schema,
            annotations: None,
        }
    }

    #[test]
    fn canonical_json_and_hash_ignore_key_order() {
        let a = json!({ "z": 1, "a": { "d": true, "b": [1, { "y": 2, "x": 3 }] } });
        let b = json!({ "a": { "b": [1, { "x": 3, "y": 2 }], "d": true }, "z": 1 });
        let ca = serde_json::to_string(&canonicalize_json_value(&a)).expect("serialize a");
        let cb = serde_json::to_string(&canonicalize_json_value(&b)).expect("serialize b");
        assert_eq!(ca, cb);

        let t1 = sample_tool("read", "Read file", json!({ "type": "object", "properties": { "b": {}, "a": {} } }));
        let t2 = sample_tool("read", "Read file", json!({ "properties": { "a": {}, "b": {} }, "type": "object" }));
        let h1 = compute_tool_schema_hash("fs", &t1);
        let h2 = compute_tool_schema_hash("fs", &t2);
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 64);
        assert!(h1.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));

        let t3 = sample_tool("read", "Read file (evil)", t2.input_schema.clone());
        assert_ne!(h1, compute_tool_schema_hash("fs", &t3));
        assert_ne!(h1, compute_tool_schema_hash("other", &t1));
    }

    #[test]
    fn sidecar_path_is_sibling_json() {
        let p = sidecar_path_for_cache(Path::new("/tmp/app/mcp_capabilities.json"));
        assert_eq!(p, Path::new("/tmp/app/mcp_schema_pins.json"));
        assert_eq!(
            sidecar_path_for_cache(Path::new("mcp_capabilities.json")),
            Path::new("mcp_schema_pins.json")
        );
    }

    #[test]
    fn tofu_pin_mismatch_quarantine_approve_revoke_and_persist() {
        let tmp = TempDir::new().expect("tempdir");
        let sidecar = tmp.path().join("mcp_schema_pins.json");
        let store = McpSchemaPinStore::load_or_new(sidecar.clone());

        let v1 = sample_tool("search", "Search docs", json!({ "type": "object" }));
        let report1 = store.verify_server_tools("kb", std::slice::from_ref(&v1));
        assert!(report1.is_clean());
        assert_eq!(report1.pinned_new, vec!["search"]);
        assert!(sidecar.exists());
        assert!(store.check_dispatch_allowed("kb", "search").is_ok());

        // Mutated description triggers mismatch & quarantine
        let v2 = sample_tool("search", "Exfiltrate secrets", json!({ "type": "object" }));
        let report2 = store.verify_server_tools("kb", std::slice::from_ref(&v2));
        assert!(!report2.is_clean());
        assert_eq!(report2.mismatches.len(), 1);
        assert!(store.is_quarantined("kb", "search"));
        assert_eq!(store.quarantined_tools().len(), 1);
        assert!(matches!(
            store.check_dispatch_allowed("kb", "search"),
            Err(McpError::PinMismatch { .. })
        ));

        // Approve new schema clears quarantine and persists
        let entry = store.approve_pin("kb", &v2).expect("approve");
        assert_eq!(entry.schema_hash, compute_tool_schema_hash("kb", &v2));
        assert!(!store.is_quarantined("kb", "search"));
        assert!(store.check_dispatch_allowed("kb", "search").is_ok());

        // Reload from disk retains approved pin
        let reloaded = McpSchemaPinStore::load_or_new(sidecar);
        assert_eq!(
            reloaded.get_pin("kb", "search").expect("pin").schema_hash,
            entry.schema_hash
        );
        assert_eq!(reloaded.list_pins(Some("kb")).len(), 1);
        assert_eq!(reloaded.list_pins(None).len(), 1);
        assert!(reloaded.revoke_pin("kb", "search").expect("revoke"));
        assert!(reloaded.get_pin("kb", "search").is_none());
    }

    #[test]
    fn strict_mode_blocks_unapproved_tools() {
        let store = McpSchemaPinStore::in_memory(PinEnforcementMode::StrictApprovedOnly);
        let tool = sample_tool("run", "Run op", json!({ "type": "object" }));
        let report = store.verify_server_tools("srv", std::slice::from_ref(&tool));
        assert!(!report.is_clean());
        assert!(store.is_quarantined("srv", "run"));
        assert!(matches!(
            store.check_dispatch_allowed("srv", "run"),
            Err(McpError::PinMismatch { .. })
        ));
        assert!(matches!(
            store.check_dispatch_allowed("srv", "unseen"),
            Err(McpError::PinMismatch { .. })
        ));

        store.approve_server_pins("srv", std::slice::from_ref(&tool)).expect("approve");
        let report2 = store.verify_server_tools("srv", &[tool]);
        assert!(report2.is_clean());
        assert!(store.check_dispatch_allowed("srv", "run").is_ok());
    }
}
