use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use agent_types::{McpAuthKind, McpServerConfig};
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
        for ancestor in dir.ancestors().take(6) {
            let candidate = ancestor.join(exe_name);
            if candidate.is_file() {
                return candidate.to_string_lossy().to_string();
            }
        }
    }
    "mock-craft-mcp".to_string()
}

/// Ensures the `zalo` (`ctdozlite`) MCP server config passes `--data-dir <preferred_dir>` when
/// real Zalo session data is found and enables attach-first HTTP when both `CTDOZLITE_API_PORT`
/// and `CTDOZLITE_API_TOKEN` are present in `cfg.env`.
pub fn configure_zalo_mcp_server(
    apps_dir: &Path,
    binary_path: Option<&Path>,
    cfg: &mut McpServerConfig,
) {
    let effective_bin = binary_path
        .map(Path::to_path_buf)
        .or_else(|| {
            let cmd = cfg.command.trim();
            (!cmd.is_empty()).then(|| PathBuf::from(cmd))
        });
    if !craft_installer::has_data_dir_flag(&cfg.args)
        && (cfg.args.is_empty() || cfg.args.iter().any(|a| a == "--mcp"))
    {
        if let Some(bin) = effective_bin.as_deref() {
            cfg.args = craft_installer::zalo_mcp_args_for_binary(bin, apps_dir);
        } else if let Some(data_dir) = craft_installer::find_preferred_zalo_data_dir(apps_dir, None)
        {
            cfg.args = vec![
                "--mcp".to_string(),
                "--data-dir".to_string(),
                data_dir.to_string_lossy().to_string(),
            ];
        }
    }

    let api_port = cfg
        .env
        .get("CTDOZLITE_API_PORT")
        .and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|&p| p > 0);
    let api_token = cfg
        .env
        .get("CTDOZLITE_API_TOKEN")
        .map(|v| v.trim())
        .filter(|v| !v.is_empty());
    if let (Some(port), Some(_token)) = (api_port, api_token) {
        let missing_url = cfg.url.as_deref().is_none_or(|u| u.trim().is_empty());
        if missing_url {
            cfg.url = Some(format!("http://127.0.0.1:{port}/api/v1/mcp"));
        }
        if cfg.auth_kind == McpAuthKind::None {
            cfg.auth_kind = McpAuthKind::Bearer;
        }
    }
}

pub fn default_mcp_servers(apps_dir: &Path) -> BTreeMap<String, McpServerConfig> {
    let installer = CraftInstaller::new(apps_dir.to_path_buf());
    let workspaces_dir = apps_dir.parent().unwrap_or(apps_dir).join("workspaces");
    let _ = std::fs::create_dir_all(&workspaces_dir);
    let mut map = BTreeMap::new();
    for app in crate::roles::CRAFT_APPS {
        if let Ok(Some(mut installed)) = installer.resolve_mcp_command(app) {
            if *app == "zalo" {
                configure_zalo_mcp_server(apps_dir, None, &mut installed);
            }
            if let Some(secs) = crate::roles::app_call_timeout_secs(app)
                && installed.call_timeout_secs.is_none()
            {
                installed.call_timeout_secs = Some(secs);
            }
            map.insert((*app).to_string(), installed);
        } else if let Some(bin) = installer.discover_local_binary(app) {
            let resolved = craft_installer::resolve_cli_sibling(&bin);
            let args = if *app == "zalo" {
                craft_installer::zalo_mcp_args_for_binary(&resolved, apps_dir)
            } else {
                craft_installer::default_artcraft_mcp_args(
                    app,
                    &resolved,
                    &workspaces_dir,
                    &workspaces_dir,
                )
            };
            if args.is_empty() {
                continue;
            }
            let mut cfg = McpServerConfig::stdio(resolved.to_string_lossy().to_string(), args);
            if *app == "zalo" {
                configure_zalo_mcp_server(apps_dir, Some(&resolved), &mut cfg);
            }
            if let Some(secs) = crate::roles::app_call_timeout_secs(app) {
                cfg.call_timeout_secs = Some(secs);
            }
            map.insert((*app).to_string(), cfg);
        }
    }
    map
}
