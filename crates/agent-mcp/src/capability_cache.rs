use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use agent_types::{McpServerConfig, McpTransportKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{McpToolAnnotations, McpToolInfo};

const CACHE_SCHEMA_VERSION: u32 = 1;
const MAX_COMPACT_PARAM_CHARS: usize = 160;
pub const MAX_DIGEST_CHARS_PER_SERVER: usize = 400;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedServerCapabilities {
    pub server: String,
    pub fingerprint: String,
    #[serde(default)]
    pub cached_at_epoch_secs: u64,
    #[serde(default)]
    pub tools: Vec<McpToolInfo>,
    #[serde(default)]
    pub commands: BTreeMap<String, String>,
    #[serde(default)]
    pub server_instructions: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedCapabilityCache {
    #[serde(default = "default_schema_version")]
    version: u32,
    #[serde(default)]
    servers: BTreeMap<String, CachedServerCapabilities>,
}

fn default_schema_version() -> u32 {
    CACHE_SCHEMA_VERSION
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    if max_chars <= 3 {
        return text.chars().take(max_chars).collect();
    }
    let mut out: String = text.chars().take(max_chars - 3).collect();
    out.push_str("...");
    out
}

/// Computes a deterministic fingerprint for an [`McpServerConfig`].
///
/// - For `Stdio` servers: hashes executable path, file size, mtime seconds, and args.
/// - For `StreamableHttp` / `Sse` servers: hashes transport kind and URL.
pub fn server_fingerprint(cfg: &McpServerConfig) -> String {
    let mut hasher = Sha256::new();
    let kind = match cfg.transport {
        McpTransportKind::Stdio => "stdio",
        McpTransportKind::StreamableHttp => "streamable_http",
        McpTransportKind::Sse => "sse",
    };
    hasher.update(kind.as_bytes());
    hasher.update(b"\0");

    match cfg.transport {
        McpTransportKind::Stdio => {
            hasher.update((cfg.command.len() as u64).to_le_bytes());
            hasher.update(cfg.command.as_bytes());
            if let Ok(meta) = fs::metadata(&cfg.command) {
                hasher.update([1u8]);
                hasher.update(meta.len().to_le_bytes());
                let mtime_secs = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                hasher.update(mtime_secs.to_le_bytes());
            } else {
                hasher.update([0u8]);
                hasher.update(0u64.to_le_bytes());
                hasher.update(0u64.to_le_bytes());
            }
            hasher.update((cfg.args.len() as u64).to_le_bytes());
            for arg in &cfg.args {
                hasher.update((arg.len() as u64).to_le_bytes());
                hasher.update(arg.as_bytes());
            }
        }
        McpTransportKind::StreamableHttp | McpTransportKind::Sse => {
            let url = cfg.url.as_deref().unwrap_or("");
            hasher.update((url.len() as u64).to_le_bytes());
            hasher.update(url.as_bytes());
        }
    }

    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    format!("{kind}:{hex}")
}

/// Parses JSON arrays or `{ "commands": [...] }` from `list_commands` / `command_list`
/// responses into a compact `command_id -> compact_params` map.
pub fn extract_compact_commands_from_text(raw_text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let trimmed = raw_text.trim();
    if trimmed.is_empty() {
        return out;
    }

    let parsed: Option<Value> = serde_json::from_str::<Value>(trimmed).ok().or_else(|| {
        trimmed
            .split_once("\n[structuredContent]: ")
            .and_then(|(head, tail)| {
                serde_json::from_str::<Value>(tail.trim())
                    .ok()
                    .or_else(|| serde_json::from_str::<Value>(head.trim()).ok())
            })
    });

    let Some(val) = parsed else {
        return out;
    };

    let items: &[Value] = match &val {
        Value::Array(arr) => arr.as_slice(),
        Value::Object(map) => match map
            .get("commands")
            .or_else(|| map.get("functions"))
            .and_then(|v| v.as_array())
        {
            Some(arr) => arr.as_slice(),
            None => return out,
        },
        _ => return out,
    };

    for item in items {
        match item {
            Value::String(s) => {
                let id = s.trim();
                if !id.is_empty() {
                    out.insert(id.to_string(), String::new());
                }
            }
            Value::Object(obj) => {
                let id = obj
                    .get("id")
                    .or_else(|| obj.get("name"))
                    .or_else(|| obj.get("command"))
                    .or_else(|| obj.get("function"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let Some(id) = id else {
                    continue;
                };
                let params_val = obj
                    .get("params")
                    .or_else(|| obj.get("parameters"))
                    .or_else(|| obj.get("args"))
                    .or_else(|| obj.get("inputSchema"));
                let compact_params = match params_val {
                    None | Some(Value::Null) => String::new(),
                    Some(Value::String(s)) => {
                        let single = s.split_whitespace().collect::<Vec<_>>().join(" ");
                        truncate_chars(&single, MAX_COMPACT_PARAM_CHARS)
                    }
                    Some(Value::Object(m)) if m.is_empty() => String::new(),
                    Some(Value::Array(a)) if a.is_empty() => String::new(),
                    Some(other) => {
                        let raw = serde_json::to_string(other).unwrap_or_default();
                        let single = raw.split_whitespace().collect::<Vec<_>>().join(" ");
                        truncate_chars(&single, MAX_COMPACT_PARAM_CHARS)
                    }
                };
                out.insert(id.to_string(), compact_params);
            }
            _ => {}
        }
    }

    out
}

fn extract_command_group(cmd_id: &str) -> String {
    let trimmed = cmd_id.trim();
    if trimmed.is_empty() {
        return "general".to_string();
    }

    if let Some(idx) = trimmed.find(['.', ':', '/', '\\'])
        && idx > 0
    {
        return trimmed[..idx].to_ascii_lowercase();
    }

    if let Some(idx) = trimmed.find(['_', '-'])
        && idx > 0
    {
        return trimmed[..idx].to_ascii_lowercase();
    }

    let bytes = trimmed.as_bytes();
    for i in 1..bytes.len() {
        if bytes[i - 1].is_ascii_lowercase() && bytes[i].is_ascii_uppercase() {
            return trimmed[..i].to_ascii_lowercase();
        }
    }

    let alpha_len = trimmed
        .bytes()
        .take_while(|b| b.is_ascii_alphabetic())
        .count();
    if alpha_len > 0 && alpha_len < trimmed.len() && trimmed[alpha_len..].bytes().all(|b| b.is_ascii_digit()) {
        return trimmed[..alpha_len].to_ascii_lowercase();
    }

    trimmed.to_ascii_lowercase()
}

fn summarize_command_groups(commands: &BTreeMap<String, String>) -> Vec<(String, usize, Option<&str>)> {
    let mut counts: BTreeMap<String, (usize, Option<&str>)> = BTreeMap::new();
    for id in commands.keys() {
        let group = extract_command_group(id);
        let entry = counts.entry(group).or_insert((0, None));
        entry.0 += 1;
        if entry.1.is_none() {
            entry.1 = Some(id.as_str());
        }
    }
    let mut ranked: Vec<(String, usize, Option<&str>)> = counts
        .into_iter()
        .map(|(group, (count, sample))| (group, count, sample))
        .collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked
}

fn format_bounded_list(
    prefix: &str,
    items: &[String],
    max_chars: usize,
    overflow_noun: &str,
) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let prefix_chars = prefix.chars().count();
    if prefix_chars >= max_chars {
        return truncate_chars(prefix.trim_end(), max_chars);
    }

    let full = format!("{prefix}{}", items.join(", "));
    if full.chars().count() <= max_chars {
        return full;
    }

    let mut chosen = Vec::new();
    let mut used = prefix_chars;
    for (idx, item) in items.iter().enumerate() {
        let sep_len = if chosen.is_empty() { 0 } else { 2 };
        let item_len = item.chars().count();
        let remaining = items.len().saturating_sub(idx + 1);
        let suffix_reserve = if remaining > 0 {
            format!(", +{remaining} {overflow_noun}").chars().count()
        } else {
            0
        };
        if used + sep_len + item_len + suffix_reserve <= max_chars {
            used += sep_len + item_len;
            chosen.push(item.as_str());
        } else {
            break;
        }
    }

    let omitted = items.len().saturating_sub(chosen.len());
    if chosen.is_empty() {
        return truncate_chars(&full, max_chars);
    }
    let mut out = format!("{prefix}{}", chosen.join(", "));
    if omitted > 0 {
        let suffix = format!(", +{omitted} {overflow_noun}");
        if out.chars().count() + suffix.chars().count() <= max_chars {
            out.push_str(&suffix);
        }
    }
    truncate_chars(&out, max_chars)
}

pub struct McpCapabilityCache {
    path: PathBuf,
    entries: RwLock<BTreeMap<String, CachedServerCapabilities>>,
    save_lock: Mutex<()>,
}

impl McpCapabilityCache {
    pub fn load_or_new(path: PathBuf) -> Self {
        let mut loaded = BTreeMap::new();
        if path.exists() {
            match fs::read(&path) {
                Ok(bytes) => match serde_json::from_slice::<PersistedCapabilityCache>(&bytes) {
                    Ok(persisted) => {
                        loaded = persisted.servers;
                    }
                    Err(e) => {
                        tracing::warn!(
                            path = %path.display(),
                            error = %e,
                            "ignoring invalid MCP capability cache file; starting empty"
                        );
                    }
                },
                Err(e) => {
                    tracing::warn!(
                        path = %path.display(),
                        error = %e,
                        "failed reading MCP capability cache file; starting empty"
                    );
                }
            }
        }

        Self {
            path,
            entries: RwLock::new(loaded),
            save_lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    pub fn is_fresh(&self, server: &str, fingerprint: &str) -> bool {
        let guard = self.entries.read().unwrap_or_else(|e| e.into_inner());
        guard
            .get(server)
            .is_some_and(|entry| entry.fingerprint == fingerprint)
    }

    pub fn get_if_fresh(&self, server: &str, fingerprint: &str) -> Option<CachedServerCapabilities> {
        let guard = self.entries.read().unwrap_or_else(|e| e.into_inner());
        guard
            .get(server)
            .filter(|entry| entry.fingerprint == fingerprint)
            .cloned()
    }

    pub fn get_tools_if_fresh(&self, server: &str, fingerprint: &str) -> Option<Vec<McpToolInfo>> {
        let guard = self.entries.read().unwrap_or_else(|e| e.into_inner());
        guard
            .get(server)
            .filter(|entry| entry.fingerprint == fingerprint)
            .map(|entry| entry.tools.clone())
    }

    pub fn get_instructions_if_fresh(&self, server: &str, fingerprint: &str) -> Option<String> {
        let guard = self.entries.read().unwrap_or_else(|e| e.into_inner());
        guard
            .get(server)
            .filter(|entry| entry.fingerprint == fingerprint)
            .and_then(|entry| entry.server_instructions.clone())
    }

    pub fn get_tool_annotations_if_fresh(
        &self,
        server: &str,
        fingerprint: &str,
        raw_tool: &str,
    ) -> Option<McpToolAnnotations> {
        let guard = self.entries.read().unwrap_or_else(|e| e.into_inner());
        guard
            .get(server)
            .filter(|entry| entry.fingerprint == fingerprint)
            .and_then(|entry| entry.tools.iter().find(|t| t.name == raw_tool))
            .and_then(|t| t.annotations.clone())
    }

    pub fn get_any(&self, server: &str) -> Option<CachedServerCapabilities> {
        let guard = self.entries.read().unwrap_or_else(|e| e.into_inner());
        guard.get(server).cloned()
    }

    pub fn upsert_capabilities(
        &self,
        server: &str,
        fingerprint: String,
        tools: Vec<McpToolInfo>,
        commands: BTreeMap<String, String>,
        instructions: Option<String>,
    ) -> CachedServerCapabilities {
        let _save_guard = self.save_lock.lock().unwrap_or_else(|e| e.into_inner());
        let entry = {
            let mut guard = self.entries.write().unwrap_or_else(|e| e.into_inner());
            let (mut merged_commands, merged_instructions) = match guard.get(server) {
                Some(existing) if existing.fingerprint == fingerprint => (
                    existing.commands.clone(),
                    instructions.or_else(|| existing.server_instructions.clone()),
                ),
                _ => (BTreeMap::new(), instructions),
            };
            merged_commands.extend(commands);
            let updated = CachedServerCapabilities {
                server: server.to_string(),
                fingerprint,
                cached_at_epoch_secs: now_epoch_secs(),
                tools,
                commands: merged_commands,
                server_instructions: merged_instructions,
            };
            guard.insert(server.to_string(), updated.clone());
            updated
        };
        if let Err(e) = self.save_locked() {
            tracing::warn!(
                path = %self.path.display(),
                server = %server,
                error = %e,
                "failed persisting MCP capability cache after upsert_capabilities"
            );
        }
        entry
    }

    pub fn upsert_tools(
        &self,
        server: &str,
        fingerprint: String,
        tools: Vec<McpToolInfo>,
        instructions: Option<String>,
    ) {
        let _save_guard = self.save_lock.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut guard = self.entries.write().unwrap_or_else(|e| e.into_inner());
            let (commands, merged_instructions) = match guard.get(server) {
                Some(existing) if existing.fingerprint == fingerprint => (
                    existing.commands.clone(),
                    instructions.or_else(|| existing.server_instructions.clone()),
                ),
                _ => (BTreeMap::new(), instructions),
            };
            guard.insert(
                server.to_string(),
                CachedServerCapabilities {
                    server: server.to_string(),
                    fingerprint,
                    cached_at_epoch_secs: now_epoch_secs(),
                    tools,
                    commands,
                    server_instructions: merged_instructions,
                },
            );
        }
        if let Err(e) = self.save_locked() {
            tracing::warn!(
                path = %self.path.display(),
                server = %server,
                error = %e,
                "failed persisting MCP capability cache after upsert_tools"
            );
        }
    }

    pub fn merge_commands(
        &self,
        server: &str,
        fingerprint: String,
        commands: BTreeMap<String, String>,
    ) -> usize {
        let _save_guard = self.save_lock.lock().unwrap_or_else(|e| e.into_inner());
        let total_commands = {
            let mut guard = self.entries.write().unwrap_or_else(|e| e.into_inner());
            let entry = guard.entry(server.to_string()).or_insert_with(|| {
                CachedServerCapabilities {
                    server: server.to_string(),
                    fingerprint: fingerprint.clone(),
                    cached_at_epoch_secs: now_epoch_secs(),
                    tools: Vec::new(),
                    commands: BTreeMap::new(),
                    server_instructions: None,
                }
            });
            if entry.fingerprint != fingerprint {
                entry.fingerprint = fingerprint;
                entry.tools.clear();
                entry.commands.clear();
                entry.server_instructions = None;
            }
            entry.cached_at_epoch_secs = now_epoch_secs();
            for (k, v) in commands {
                entry.commands.insert(k, v);
            }
            entry.commands.len()
        };
        if let Err(e) = self.save_locked() {
            tracing::warn!(
                path = %self.path.display(),
                server = %server,
                error = %e,
                "failed persisting MCP capability cache after merge_commands"
            );
        }
        total_commands
    }

    pub fn invalidate(&self, server: &str) {
        let _save_guard = self.save_lock.lock().unwrap_or_else(|e| e.into_inner());
        let removed = {
            let mut guard = self.entries.write().unwrap_or_else(|e| e.into_inner());
            guard.remove(server).is_some()
        };
        if removed && let Err(e) = self.save_locked() {
            tracing::warn!(
                path = %self.path.display(),
                server = %server,
                error = %e,
                "failed persisting MCP capability cache after invalidate"
            );
        }
    }

    pub fn format_compact_digest(
        &self,
        servers: &[String],
        max_chars_per_server: usize,
    ) -> String {
        if max_chars_per_server == 0 || servers.is_empty() {
            return String::new();
        }
        let effective_max = max_chars_per_server.min(MAX_DIGEST_CHARS_PER_SERVER);
        let guard = self.entries.read().unwrap_or_else(|e| e.into_inner());
        let mut sections = Vec::new();
        for server in servers {
            let Some(entry) = guard.get(server) else {
                continue;
            };
            if entry.tools.is_empty() && entry.commands.is_empty() {
                continue;
            }

            let tool_names: Vec<String> = entry.tools.iter().map(|t| t.name.clone()).collect();
            let tools_prefix = if !tool_names.is_empty() {
                format!("[{server}] tools({}): ", tool_names.len())
            } else {
                format!("[{server}]")
            };
            let full_tools_line = if tool_names.is_empty() {
                tools_prefix.clone()
            } else {
                format!("{tools_prefix}{}", tool_names.join(", "))
            };

            let groups_prefix = if !entry.commands.is_empty() {
                format!("  commands({}) groups: ", entry.commands.len())
            } else {
                String::new()
            };
            let group_items: Vec<String> = if !entry.commands.is_empty() {
                let total_cmds = entry.commands.len();
                summarize_command_groups(&entry.commands)
                    .into_iter()
                    .map(|(group, count, sample)| {
                        if total_cmds <= 4 && count == 1 {
                            if let Some(sample_id) = sample {
                                format!("{group}(1: {sample_id})")
                            } else {
                                format!("{group}(1)")
                            }
                        } else {
                            format!("{group}({count})")
                        }
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let full_groups_line = if group_items.is_empty() {
                String::new()
            } else {
                format!("{groups_prefix}{}", group_items.join(", "))
            };

            let section = if group_items.is_empty() {
                if tool_names.is_empty() {
                    truncate_chars(&full_tools_line, effective_max)
                } else {
                    format_bounded_list(&tools_prefix, &tool_names, effective_max, "more")
                }
            } else {
                let avail = effective_max.saturating_sub(1);
                let full_tools_len = full_tools_line.chars().count();
                let full_groups_len = full_groups_line.chars().count();
                let (tools_budget, groups_budget) =
                    if full_tools_len + 1 + full_groups_len <= effective_max {
                        (full_tools_len, full_groups_len)
                    } else {
                        let half = avail / 2;
                        if full_tools_len <= half {
                            (full_tools_len, avail.saturating_sub(full_tools_len))
                        } else if full_groups_len <= half {
                            (avail.saturating_sub(full_groups_len), full_groups_len)
                        } else {
                            (avail.saturating_sub(half), half)
                        }
                    };

                let tools_line = if tool_names.is_empty() {
                    truncate_chars(&full_tools_line, tools_budget)
                } else {
                    format_bounded_list(&tools_prefix, &tool_names, tools_budget, "more")
                };
                let groups_line =
                    format_bounded_list(&groups_prefix, &group_items, groups_budget, "groups");

                let combined = if groups_line.is_empty() {
                    tools_line
                } else {
                    format!("{tools_line}\n{groups_line}")
                };
                truncate_chars(&combined, effective_max)
            };

            if !section.is_empty() {
                sections.push(section);
            }
        }
        sections.join("\n")
    }

    /// Atomically persists the capability cache to disk using a temp file + rename.
    pub fn save(&self) -> std::io::Result<()> {
        let _save_guard = self.save_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.save_locked()
    }

    fn save_locked(&self) -> std::io::Result<()> {
        let payload = {
            let guard = self.entries.read().unwrap_or_else(|e| e.into_inner());
            PersistedCapabilityCache {
                version: CACHE_SCHEMA_VERSION,
                servers: guard.clone(),
            }
        };
        let bytes = serde_json::to_vec_pretty(&payload).map_err(std::io::Error::other)?;

        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        fs::create_dir_all(parent)?;

        let file_name = self
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("mcp_capabilities.json");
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

        if let Err(e) = fs::rename(&tmp_path, &self.path) {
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

    fn sample_tool(name: &str) -> McpToolInfo {
        McpToolInfo {
            name: name.to_string(),
            description: format!("Run {name}"),
            input_schema: json!({ "type": "object" }),
            annotations: None,
        }
    }

    #[test]
    fn persistence_round_trip_preserves_tools_commands_and_instructions() {
        let tmp = TempDir::new().unwrap();
        let cache_path = tmp.path().join("cache").join("mcp_capabilities.json");

        let cache = McpCapabilityCache::load_or_new(cache_path.clone());
        assert!(cache.get_any("word").is_none());

        cache.upsert_tools(
            "word",
            "fp-word-v1".to_string(),
            vec![sample_tool("new_document"), sample_tool("list_commands")],
            Some("Use batch for multi-edit.".to_string()),
        );
        let mut cmds = BTreeMap::new();
        cmds.insert("para.style".to_string(), "{\"style\":\"string\"}".to_string());
        cmds.insert("format.bold".to_string(), String::new());
        let total = cache.merge_commands("word", "fp-word-v1".to_string(), cmds);
        assert_eq!(total, 2);

        // Reload from disk into a fresh McpCapabilityCache instance.
        let reloaded = McpCapabilityCache::load_or_new(cache_path);
        let entry = reloaded.get_if_fresh("word", "fp-word-v1").unwrap();
        assert_eq!(entry.server, "word");
        assert_eq!(entry.tools.len(), 2);
        assert_eq!(entry.commands.len(), 2);
        assert_eq!(
            entry.commands.get("para.style").map(String::as_str),
            Some("{\"style\":\"string\"}")
        );
        assert_eq!(
            entry.server_instructions.as_deref(),
            Some("Use batch for multi-edit.")
        );
        assert!(reloaded.get_if_fresh("word", "fp-word-v2").is_none());

        let digest = reloaded.format_compact_digest(&["word".to_string()], 500);
        assert!(digest.chars().count() <= MAX_DIGEST_CHARS_PER_SERVER);
        assert!(digest.contains("[word] tools(2): new_document, list_commands"));
        assert!(digest.contains("commands(2) groups:"));
        assert!(digest.contains("format(1"));
        assert!(digest.contains("para(1"));
        assert!(!digest.contains("{\"style\":\"string\"}"));

        reloaded.invalidate("word");
        let after_invalidate = McpCapabilityCache::load_or_new(tmp.path().join("cache").join("mcp_capabilities.json"));
        assert!(after_invalidate.get_any("word").is_none());
    }

    #[test]
    fn load_or_new_handles_corrupt_json_gracefully() {
        let tmp = TempDir::new().unwrap();
        let cache_path = tmp.path().join("mcp_capabilities.json");
        fs::write(&cache_path, "{ not valid json").unwrap();

        let cache = McpCapabilityCache::load_or_new(cache_path.clone());
        assert!(cache.get_any("word").is_none());
        cache.save().unwrap();
        assert!(cache_path.exists());
    }

    #[test]
    fn server_fingerprint_changes_on_binary_size_args_and_http_config() {
        let tmp = TempDir::new().unwrap();
        let bin = tmp.path().join("fake-mcp.exe");
        fs::write(&bin, b"v1").unwrap();

        let cfg1 = McpServerConfig::stdio(
            bin.to_string_lossy().to_string(),
            vec!["--app".to_string(), "word".to_string()],
        );
        let fp1 = server_fingerprint(&cfg1);
        assert_eq!(fp1, server_fingerprint(&cfg1));

        // Args change invalidates fingerprint.
        let cfg_args = McpServerConfig::stdio(
            bin.to_string_lossy().to_string(),
            vec!["--app".to_string(), "grid".to_string()],
        );
        assert_ne!(fp1, server_fingerprint(&cfg_args));

        // Executable file size/content change invalidates fingerprint.
        fs::write(&bin, b"v2-longer-binary").unwrap();
        assert_ne!(fp1, server_fingerprint(&cfg1));

        // HTTP URL & transport kind invalidation.
        let http1 = McpServerConfig::http("https://mcp.example.com/v1", agent_types::McpAuthKind::None);
        let mut http2 = http1.clone();
        http2.url = Some("https://mcp.example.com/v2".to_string());
        let mut sse = http1.clone();
        sse.transport = McpTransportKind::Sse;

        assert_ne!(server_fingerprint(&http1), server_fingerprint(&http2));
        assert_ne!(server_fingerprint(&http1), server_fingerprint(&sse));
    }

    #[test]
    fn extract_compact_commands_parses_arrays_and_wrapped_objects() {
        let wrapped = json!({
            "total": 3,
            "commands": [
                {
                    "id": "para.style",
                    "label": "Apply paragraph style",
                    "location": "Home",
                    "mutates": true,
                    "params": { "style": "string" }
                },
                {
                    "name": "format.bold",
                    "params": {}
                },
                "file.exportPdf"
            ]
        })
        .to_string();

        let cmds = extract_compact_commands_from_text(&wrapped);
        assert_eq!(cmds.len(), 3);
        assert_eq!(cmds.get("para.style").unwrap(), "{\"style\":\"string\"}");
        assert_eq!(cmds.get("format.bold").unwrap(), "");
        assert_eq!(cmds.get("file.exportPdf").unwrap(), "");

        let raw_array = json!([
            { "command": "doc_info", "parameters": "doc: string" },
            "text_extract"
        ])
        .to_string();
        let arr_cmds = extract_compact_commands_from_text(&raw_array);
        assert_eq!(arr_cmds.len(), 2);
        assert_eq!(arr_cmds.get("doc_info").unwrap(), "doc: string");
        assert_eq!(arr_cmds.get("text_extract").unwrap(), "");

        assert!(extract_compact_commands_from_text("plain non-json text").is_empty());

        let funcs = json!({
            "functions": [
                { "name": "SUMIF", "params": { "range": "string" } },
                "VLOOKUP"
            ]
        })
        .to_string();
        let func_cmds = extract_compact_commands_from_text(&funcs);
        assert_eq!(func_cmds.len(), 2);
        assert!(func_cmds.contains_key("SUMIF"));
        assert!(func_cmds.contains_key("VLOOKUP"));
    }

    #[test]
    fn format_compact_digest_groups_commands_and_caps_at_400_chars_per_server() {
        let tmp = TempDir::new().unwrap();
        let cache = McpCapabilityCache::load_or_new(tmp.path().join("caps.json"));

        let tools: Vec<McpToolInfo> = (0..20)
            .map(|i| sample_tool(&format!("word_tool_action_{i:02}")))
            .collect();
        cache.upsert_tools("word", "fp1".to_string(), tools, None);

        let mut cmds = BTreeMap::new();
        for i in 0..80 {
            cmds.insert(format!("alpha.rawCommand_{i:03}"), "{\"x\":1}".to_string());
        }
        for i in 0..120 {
            cmds.insert(format!("para.styleAction_{i:03}"), String::new());
        }
        for i in 0..50 {
            cmds.insert(format!("table_cell_op_{i:03}"), String::new());
        }
        for i in 0..30 {
            cmds.insert(format!("formatFont_{i:03}"), String::new());
        }
        cache.merge_commands("word", "fp1".to_string(), cmds);

        // Even when caller asks for 900 chars/server, digest stays <= 400 chars/server
        // and summarizes groups by count instead of dumping raw alphabetical `alpha.*` commands.
        let digest = cache.format_compact_digest(&["word".to_string()], 900);
        assert!(
            digest.chars().count() <= MAX_DIGEST_CHARS_PER_SERVER,
            "digest exceeded 400 chars ({}):\n{}",
            digest.chars().count(),
            digest
        );
        assert!(digest.contains("[word] tools(20):"));
        assert!(digest.contains("commands(280) groups:"));
        assert!(digest.contains("para(120)"));
        assert!(digest.contains("alpha(80)"));
        assert!(digest.contains("table(50)"));
        assert!(!digest.contains("alpha.rawCommand_000"));
        assert!(!digest.contains("alpha.rawCommand_001"));
        assert!(!digest.contains("para.styleAction_000"));
        assert!(!digest.contains("{\"x\":1}"));

        // Multi-server budget applies <= 400 chars per active server independently.
        cache.upsert_tools("grid", "fp2".to_string(), vec![sample_tool("evaluate_formula")], None);
        let mut grid_cmds = BTreeMap::new();
        for i in 0..40 {
            grid_cmds.insert(format!("cell.edit_{i:02}"), String::new());
        }
        for i in 0..25 {
            grid_cmds.insert(format!("chart.series_{i:02}"), String::new());
        }
        cache.merge_commands("grid", "fp2".to_string(), grid_cmds);

        let multi = cache.format_compact_digest(&["word".to_string(), "grid".to_string()], 900);
        let sections: Vec<&str> = multi.split("\n[").collect();
        assert_eq!(sections.len(), 2);
        assert!(multi.contains("[grid] tools(1): evaluate_formula"));
        assert!(multi.contains("commands(65) groups: cell(40), chart(25)"));
        assert!(!multi.contains("cell.edit_00"));
        assert!(cache.format_compact_digest(&["word".to_string()], 0).is_empty());
    }
}
