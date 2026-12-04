use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use agent_types::McpServerConfig;
use anyhow::{Context, Result};
use craft_installer::CraftInstaller;
use directories::ProjectDirs;

pub fn resolve_data_dir(override_dir: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(d) = override_dir {
        return Ok(d);
    }
    let proj = ProjectDirs::from("", "", "EnterpriseAIAgent")
        .context("failed to determine user-space ProjectDirs")?;
    Ok(proj.data_local_dir().to_path_buf())
}

pub fn resolve_mock_craft_mcp() -> String {
    let exe_name = if cfg!(windows) {
        "mock-craft-mcp.exe"
    } else {
        "mock-craft-mcp"
    };
    if let Ok(cur) = std::env::current_exe()
        && let Some(dir) = cur.parent()
    {
        let sibling = dir.join(exe_name);
        if sibling.exists() {
            return sibling.to_string_lossy().to_string();
        }
        // When running under `cargo test` in `target/debug/deps/`, check parent `target/debug/`.
        if let Some(parent_dir) = dir.parent() {
            let parent_sibling = parent_dir.join(exe_name);
            if parent_sibling.exists() {
                return parent_sibling.to_string_lossy().to_string();
            }
        }
    }
    "mock-craft-mcp".to_string()
}

pub fn default_mcp_servers(apps_dir: &Path) -> BTreeMap<String, McpServerConfig> {
    let installer = CraftInstaller::new(apps_dir.to_path_buf());
    let mock_cmd = resolve_mock_craft_mcp();
    let mut map = BTreeMap::new();
    for app in ["pdf", "grid", "word", "mail"] {
        if let Ok(Some(installed)) = installer.resolve_mcp_command(app) {
            map.insert(app.to_string(), installed);
        } else {
            map.insert(
                app.to_string(),
                McpServerConfig {
                    command: mock_cmd.clone(),
                    args: vec!["--app".to_string(), app.to_string()],
                    env: BTreeMap::new(),
                },
            );
        }
    }
    map
}
