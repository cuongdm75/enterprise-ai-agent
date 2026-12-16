use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use agent_types::{McpSectionConfig, McpServerConfig};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Declarative application / MCP server configuration for `eaa sync-tools --config <apps.toml>`.
///
/// Supports:
/// - Top-level `[apps.<id>]` (or `[servers.<id>]` alias)
/// - Optional `overrides = "path/to/tool_overrides.toml"`
/// - Fallback `[mcp.servers.<id>]` so standard `config.toml` files also parse cleanly
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppsSyncConfig {
    #[serde(default)]
    pub overrides: Option<PathBuf>,
    #[serde(default, alias = "servers")]
    pub apps: BTreeMap<String, McpServerConfig>,
    #[serde(default)]
    pub mcp: Option<McpSectionConfig>,
}

impl AppsSyncConfig {
    /// Parses an [`AppsSyncConfig`] from TOML text and normalizes fallback sections.
    pub fn from_toml_str(raw: &str) -> Result<Self> {
        let mut cfg: Self =
            toml::from_str(raw).context("failed to parse apps sync config TOML")?;
        cfg.normalize_sections();
        Ok(cfg)
    }

    /// Loads an [`AppsSyncConfig`] from `path` and resolves relative paths against `path.parent()`.
    pub fn load_from_path(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read apps config from {}", path.display()))?;
        let mut cfg = Self::from_toml_str(&raw)
            .with_context(|| format!("invalid apps config TOML at {}", path.display()))?;
        let base_dir = path.parent().filter(|p| !p.as_os_str().is_empty());
        cfg.resolve_relative_paths(base_dir);
        Ok(cfg)
    }

    /// Returns all enabled server entries keyed by server ID.
    pub fn enabled_servers(&self) -> BTreeMap<String, McpServerConfig> {
        let source = if self.apps.is_empty() {
            self.mcp.as_ref().map(|m| &m.servers)
        } else {
            Some(&self.apps)
        };
        source
            .into_iter()
            .flat_map(|map| map.iter())
            .filter(|(_, srv)| srv.enabled)
            .map(|(id, srv)| (id.clone(), srv.clone()))
            .collect()
    }

    fn normalize_sections(&mut self) {
        if let Some(ref ov) = self.overrides
            && ov.to_string_lossy().trim().is_empty()
        {
            self.overrides = None;
        }
        if self.apps.is_empty()
            && let Some(mcp) = &self.mcp
        {
            for (id, srv) in &mcp.servers {
                self.apps.entry(id.clone()).or_insert_with(|| srv.clone());
            }
        }
    }

    fn resolve_relative_paths(&mut self, base_dir: Option<&Path>) {
        if let Some(ref ov) = self.overrides
            && ov.is_relative()
            && !ov.has_root()
        {
            self.overrides = Some(resolve_against_base(base_dir, ov));
        }

        for srv in self.apps.values_mut() {
            resolve_server_command(base_dir, srv);
        }
        if let Some(mcp) = &mut self.mcp {
            for srv in mcp.servers.values_mut() {
                resolve_server_command(base_dir, srv);
            }
        }
    }
}

fn looks_like_path_command(cmd: &str) -> bool {
    let trimmed = cmd.trim();
    !trimmed.is_empty()
        && (trimmed.contains('/') || trimmed.contains('\\') || trimmed.starts_with('.'))
}

fn resolve_server_command(base_dir: Option<&Path>, srv: &mut McpServerConfig) {
    let trimmed = srv.command.trim();
    if !looks_like_path_command(trimmed) {
        return;
    }
    let cmd_path = Path::new(trimmed);
    if cmd_path.is_absolute() || cmd_path.has_root() {
        return;
    }
    let resolved = resolve_against_base(base_dir, cmd_path);
    srv.command = resolved.to_string_lossy().to_string();
}

fn resolve_against_base(base_dir: Option<&Path>, rel: &Path) -> PathBuf {
    let Some(base) = base_dir.filter(|p| !p.as_os_str().is_empty()) else {
        return rel.to_path_buf();
    };
    lexical_join(base, rel)
}

fn lexical_join(base: &Path, rel: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in base.components() {
        push_component(&mut out, comp);
    }
    // Split on both `/` and `\` so TOML configs authored with `/` or `\` behave identically
    // across Windows and POSIX hosts.
    let rel_str = rel.to_string_lossy();
    for segment in rel_str.split(['/', '\\']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            if !matches!(
                out.components().next_back(),
                None | Some(Component::Prefix(_)) | Some(Component::RootDir)
            ) {
                if matches!(out.components().next_back(), Some(Component::ParentDir)) {
                    out.push("..");
                } else {
                    out.pop();
                }
            }
        } else {
            out.push(segment);
        }
    }
    if out.as_os_str().is_empty() {
        rel.to_path_buf()
    } else {
        out
    }
}

fn push_component(out: &mut PathBuf, comp: Component<'_>) {
    match comp {
        Component::CurDir => {}
        Component::ParentDir => {
            if matches!(
                out.components().next_back(),
                Some(Component::Normal(_))
            ) {
                out.pop();
            } else {
                out.push("..");
            }
        }
        other => out.push(other.as_os_str()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_types::McpTransportKind;
    use tempfile::TempDir;

    #[test]
    fn parses_apps_table_and_filters_disabled_servers() {
        let toml = r#"
overrides = "tool_overrides.toml"

[apps.word]
transport = "stdio"
command = "mock-craft-mcp"
args = ["--app", "word"]
enabled = true

[apps.grid]
command = "mock-craft-mcp"
args = ["--app", "grid"]

[apps.disabled_app]
command = "mock-craft-mcp"
args = ["--app", "pdf"]
enabled = false
"#;

        let dir = TempDir::new().unwrap();
        let cfg_path = dir.path().join("apps.toml");
        fs::write(&cfg_path, toml).unwrap();

        let cfg = AppsSyncConfig::load_from_path(&cfg_path).unwrap();
        assert_eq!(
            cfg.overrides.as_deref(),
            Some(dir.path().join("tool_overrides.toml").as_path())
        );
        assert_eq!(cfg.apps.len(), 3);

        let enabled = cfg.enabled_servers();
        assert_eq!(enabled.len(), 2);
        assert!(enabled.contains_key("word"));
        assert!(enabled.contains_key("grid"));
        assert!(!enabled.contains_key("disabled_app"));
        assert_eq!(enabled["word"].transport, McpTransportKind::Stdio);
        // Bare command name stays untouched
        assert_eq!(enabled["word"].command, "mock-craft-mcp");
    }

    #[test]
    fn parses_servers_alias_and_mcp_servers_fallback() {
        let servers_alias_toml = r#"
[servers.cad]
command = "mock-craft-mcp"
args = ["--app", "cad"]
"#;
        let alias_cfg = AppsSyncConfig::from_toml_str(servers_alias_toml).unwrap();
        assert!(alias_cfg.apps.contains_key("cad"));
        assert_eq!(alias_cfg.enabled_servers().len(), 1);

        let standard_config_toml = r#"
[llm]
model = "gpt-oss:120b"

[mcp.servers.deck]
command = "mock-craft-mcp"
args = ["--app", "deck"]
enabled = true

[mcp.servers.pdf]
command = "mock-craft-mcp"
args = ["--app", "pdf"]
enabled = false
"#;
        let std_cfg = AppsSyncConfig::from_toml_str(standard_config_toml).unwrap();
        assert_eq!(std_cfg.apps.len(), 2);
        let enabled = std_cfg.enabled_servers();
        assert_eq!(enabled.len(), 1);
        assert!(enabled.contains_key("deck"));
        assert!(!enabled.contains_key("pdf"));
    }

    #[test]
    fn resolves_relative_paths_safely_and_preserves_bare_and_absolute_commands() {
        let dir = TempDir::new().unwrap();
        let sub = dir.path().join("configs");
        fs::create_dir_all(&sub).unwrap();
        let cfg_path = sub.join("apps.toml");

        let abs_example = dir.path().join("abs_bin").join("word-mcp.exe");
        let abs_toml_literal = abs_example.to_string_lossy().replace('\\', "\\\\");

        let toml = format!(
            r#"
overrides = "../overrides/custom.toml"

[apps.bare]
command = "mock-craft-mcp"
args = ["--app", "word"]

[apps.dot_slash]
command = "./bin/grid-mcp.exe"
args = ["--app", "grid"]

[apps.win_backslash]
command = ".\\tools\\cad-mcp.exe"
args = ["--app", "cad"]

[apps.nested_rel]
command = "local/pdf-mcp"
args = ["--app", "pdf"]

[apps.absolute]
command = "{abs_toml_literal}"
args = ["--app", "word"]
"#
        );
        fs::write(&cfg_path, toml).unwrap();

        let cfg = AppsSyncConfig::load_from_path(&cfg_path).unwrap();
        assert_eq!(
            cfg.overrides.as_deref(),
            Some(dir.path().join("overrides").join("custom.toml").as_path())
        );

        assert_eq!(cfg.apps["bare"].command, "mock-craft-mcp");
        assert_eq!(
            PathBuf::from(&cfg.apps["dot_slash"].command),
            sub.join("bin").join("grid-mcp.exe")
        );
        assert_eq!(
            PathBuf::from(&cfg.apps["win_backslash"].command),
            sub.join("tools").join("cad-mcp.exe")
        );
        assert_eq!(
            PathBuf::from(&cfg.apps["nested_rel"].command),
            sub.join("local").join("pdf-mcp")
        );
        assert_eq!(
            PathBuf::from(&cfg.apps["absolute"].command),
            abs_example
        );
    }

    #[test]
    fn invalid_toml_returns_error() {
        let err = AppsSyncConfig::from_toml_str("[apps.word\nbroken = [1, 2");
        assert!(err.is_err());
    }
}
