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
    let workspaces_dir = apps_dir.parent().unwrap_or(apps_dir).join("workspaces");
    let _ = std::fs::create_dir_all(&workspaces_dir);
    let mut map = BTreeMap::new();
    for app in crate::roles::CRAFT_APPS {
        if let Ok(Some(mut installed)) = installer.resolve_mcp_command(app) {
            if let Some(secs) = crate::roles::app_call_timeout_secs(app)
                && installed.call_timeout_secs.is_none()
            {
                installed.call_timeout_secs = Some(secs);
            }
            map.insert((*app).to_string(), installed);
        } else if let Some(bin) = installer.discover_local_binary(app) {
            let resolved = craft_installer::resolve_cli_sibling(&bin);
            let args = craft_installer::default_artcraft_mcp_args(
                app,
                &resolved,
                &workspaces_dir,
                &workspaces_dir,
            );
            if args.is_empty() {
                continue;
            }
            let mut cfg = McpServerConfig::stdio(resolved.to_string_lossy().to_string(), args);
            if let Some(secs) = crate::roles::app_call_timeout_secs(app) {
                cfg.call_timeout_secs = Some(secs);
            }
            map.insert((*app).to_string(), cfg);
        }
    }
    map
}
