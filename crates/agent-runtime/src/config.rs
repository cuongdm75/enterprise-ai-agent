use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use agent_types::{AppConfig, DataPaths, McpServerConfig};
use anyhow::{Context, Result};
use craft_installer::CraftInstaller;

use crate::paths::{default_mcp_servers, resolve_mock_craft_mcp};
use crate::roles::{MOCK_SUPPORTED_APPS, is_heavy_app};

pub fn load_config(paths: &DataPaths) -> Result<AppConfig> {
    let mut cfg = if paths.config_path.exists() {
        let raw = fs::read_to_string(&paths.config_path)?;
        toml::from_str(&raw).context("failed to parse config.toml")?
    } else {
        let mut cfg = AppConfig::default();
        cfg.mcp.servers = default_mcp_servers(&paths.apps_dir);
        cfg
    };

    repair_mcp_servers(&paths.apps_dir, &mut cfg.mcp.servers);
    Ok(cfg)
}

pub fn save_config(paths: &DataPaths, cfg: &AppConfig) -> Result<()> {
    paths.ensure_dirs()?;
    let raw = toml::to_string_pretty(cfg)?;
    fs::write(&paths.config_path, raw)?;
    Ok(())
}

pub fn repair_mcp_servers(apps_dir: &Path, servers: &mut BTreeMap<String, McpServerConfig>) {
    let installer = CraftInstaller::new(apps_dir.to_path_buf());
    let mock_cmd = resolve_mock_craft_mcp();

    for &app in MOCK_SUPPORTED_APPS {
        let is_core = matches!(app, "pdf" | "grid" | "word" | "mail");
        if let Some(existing) = servers.get(app)
            && existing.is_business
        {
            continue;
        }
        if let Ok(Some(mut installed)) = installer.resolve_mcp_command(app) {
            if is_heavy_app(app) && installed.call_timeout_secs.is_none() {
                installed.call_timeout_secs = Some(120);
            }
            servers.insert(app.to_string(), installed);
            continue;
        }
        match servers.get_mut(app) {
            None if is_core => {
                servers.insert(
                    app.to_string(),
                    McpServerConfig::stdio(
                        mock_cmd.clone(),
                        vec!["--app".to_string(), app.to_string()],
                    ),
                );
            }
            None => {}
            Some(entry) => {
                let cmd_path = Path::new(&entry.command);
                let is_mock_stem = cmd_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(|s| s.eq_ignore_ascii_case("mock-craft-mcp"))
                    .unwrap_or(false);
                let missing_abs = cmd_path.is_absolute() && !cmd_path.exists();
                if is_mock_stem || missing_abs {
                    entry.command = mock_cmd.clone();
                }
                if is_heavy_app(app) && entry.call_timeout_secs.is_none() {
                    entry.call_timeout_secs = Some(120);
                }
            }
        }
    }
}
