use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use agent_types::{AppConfig, DataPaths, McpServerConfig};
use anyhow::{Context, Result};
use craft_installer::{
    CraftInstaller, default_artcraft_mcp_args, is_artcraft_app_binary, resolve_cli_sibling,
    sha256_hex,
};

use crate::paths::default_mcp_servers;
use crate::roles::{CRAFT_APPS, app_call_timeout_secs};

pub fn effective_workspaces_dir(paths: &DataPaths, cfg: &AppConfig) -> PathBuf {
    cfg.setup
        .workspaces_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| paths.workspaces_dir.clone())
}

pub fn load_config(paths: &DataPaths) -> Result<AppConfig> {
    let existed = paths.config_path.exists();
    let mut cfg = if existed {
        let raw = fs::read_to_string(&paths.config_path)?;
        toml::from_str(&raw).context("failed to parse config.toml")?
    } else {
        let mut cfg = AppConfig::default();
        cfg.mcp.servers = default_mcp_servers(&paths.apps_dir);
        cfg
    };

    let ws_dir = effective_workspaces_dir(paths, &cfg);
    let changed = repair_mcp_servers_with_policy(
        &paths.apps_dir,
        &ws_dir,
        &cfg.policy.allowed_read_dirs,
        &mut cfg.mcp.servers,
    );
    if existed && changed {
        let _ = save_config(paths, &cfg);
    }
    Ok(cfg)
}

pub fn save_config(paths: &DataPaths, cfg: &AppConfig) -> Result<()> {
    paths.ensure_dirs()?;
    let raw = toml::to_string_pretty(cfg)?;
    fs::write(&paths.config_path, raw)?;
    Ok(())
}

fn expected_args_for_app(
    app: &str,
    binary_path: &Path,
    workspaces_dir: &Path,
    allowed_read_dirs: &[String],
) -> Vec<String> {
    let mut args =
        default_artcraft_mcp_args(app, binary_path, workspaces_dir, workspaces_dir);
    if matches!(app, "deck" | "fig") && is_artcraft_app_binary(app, binary_path) {
        let ws_key = fs::canonicalize(workspaces_dir)
            .unwrap_or_else(|_| workspaces_dir.to_path_buf())
            .to_string_lossy()
            .to_string();
        let mut seen = HashSet::new();
        seen.insert(ws_key);
        #[cfg(windows)]
        let mut seen_lower = {
            let mut s = HashSet::new();
            s.insert(
                fs::canonicalize(workspaces_dir)
                    .unwrap_or_else(|_| workspaces_dir.to_path_buf())
                    .to_string_lossy()
                    .to_ascii_lowercase(),
            );
            s
        };

        let mut extra_read_args = Vec::new();
        for raw_dir in allowed_read_dirs {
            let trimmed = raw_dir.trim();
            if trimmed.is_empty() {
                continue;
            }
            let p = Path::new(trimmed);
            if !p.is_dir() {
                continue;
            }
            let canon = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
            let dir_str = canon.to_string_lossy().to_string();
            #[cfg(windows)]
            {
                if !seen_lower.insert(dir_str.to_ascii_lowercase()) {
                    continue;
                }
            }
            #[cfg(not(windows))]
            {
                if !seen.insert(dir_str.clone()) {
                    continue;
                }
            }
            extra_read_args.push("--automation-read-root".to_string());
            extra_read_args.push(dir_str);
        }

        if !extra_read_args.is_empty() {
            if let Some(write_pos) = args.iter().position(|a| a == "--automation-write-root") {
                args.splice(write_pos..write_pos, extra_read_args);
            } else {
                args.extend(extra_read_args);
            }
        }
    }
    args
}

fn should_upgrade_artcraft_args(app: &str, args: &[String], expected_args: &[String]) -> bool {
    if args == expected_args {
        return false;
    }
    if app == "grid"
        && args
            .iter()
            .any(|a| a == "--automation-read-root" || a == "--automation-write-root")
    {
        return true;
    }
    if args == ["mcp".to_string()] && expected_args.len() > 1 {
        return true;
    }
    if matches!(app, "word" | "cad" | "deck" | "pdf" | "fig") {
        // Also upgrade when user changed workspaces_dir or allowed_read_dirs.
        return args.first().map(String::as_str) == Some("mcp")
            && args
                .iter()
                .any(|a| a == "--automation-read-root" || a == "--automation-write-root");
    }
    false
}

pub fn repair_mcp_servers(
    apps_dir: &Path,
    servers: &mut BTreeMap<String, McpServerConfig>,
) -> bool {
    let workspaces_dir = apps_dir.parent().unwrap_or(apps_dir).join("workspaces");
    repair_mcp_servers_with_policy(apps_dir, &workspaces_dir, &[], servers)
}

pub fn repair_mcp_servers_with_workspace(
    apps_dir: &Path,
    workspaces_dir: &Path,
    servers: &mut BTreeMap<String, McpServerConfig>,
) -> bool {
    repair_mcp_servers_with_policy(apps_dir, workspaces_dir, &[], servers)
}

pub fn repair_mcp_servers_with_policy(
    apps_dir: &Path,
    workspaces_dir: &Path,
    allowed_read_dirs: &[String],
    servers: &mut BTreeMap<String, McpServerConfig>,
) -> bool {
    let mut changed = false;
    let installer = CraftInstaller::new(apps_dir.to_path_buf());
    let _ = fs::create_dir_all(workspaces_dir);

    // Remove legacy non-business mock-craft-mcp entries from persisted configs.
    let before_len = servers.len();
    servers.retain(|_, entry| {
        if entry.is_business {
            return true;
        }
        let is_mock_stem = Path::new(&entry.command)
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|s| s.eq_ignore_ascii_case("mock-craft-mcp"))
            .unwrap_or(false);
        !is_mock_stem
    });
    if servers.len() != before_len {
        changed = true;
    }

    // Upgrade installed registry entries (GUI .exe -> *-cli.exe and automation roots -> workspaces_dir + allowed_read_dirs).
    if let Ok(mut reg) = installer.load_registry() {
        let mut reg_dirty = false;
        for (app, inst) in reg.apps.iter_mut() {
            let resolved = resolve_cli_sibling(&inst.binary_path);
            if resolved != inst.binary_path && resolved.is_file() {
                if let Ok(bytes) = fs::read(&resolved) {
                    inst.sha256 = sha256_hex(&bytes);
                }
                inst.binary_path = resolved;
                reg_dirty = true;
            }
            if is_artcraft_app_binary(app, &inst.binary_path) {
                let expected_args = expected_args_for_app(
                    app,
                    &inst.binary_path,
                    workspaces_dir,
                    allowed_read_dirs,
                );
                if should_upgrade_artcraft_args(app, &inst.mcp_args, &expected_args) {
                    inst.mcp_args = expected_args;
                    reg_dirty = true;
                }
            }
        }
        if reg_dirty {
            let _ = installer.save_registry(&reg);
        }
    }

    for &app in CRAFT_APPS {
        if let Some(existing) = servers.get(app)
            && existing.is_business
        {
            continue;
        }
        if let Ok(Some(mut installed)) = installer.resolve_mcp_command(app) {
            if let Some(secs) = app_call_timeout_secs(app)
                && installed.call_timeout_secs.is_none()
            {
                installed.call_timeout_secs = Some(secs);
            }
            let needs_update = match servers.get(app) {
                Some(cur) => {
                    cur.command != installed.command
                        || cur.args != installed.args
                        || cur.call_timeout_secs != installed.call_timeout_secs
                }
                None => true,
            };
            if needs_update {
                servers.insert(app.to_string(), installed);
                changed = true;
            }
            continue;
        }
        if let Some(entry) = servers.get_mut(app) {
            let resolved = resolve_cli_sibling(Path::new(&entry.command));
            let resolved_str = resolved.to_string_lossy().to_string();
            if resolved_str != entry.command && resolved.is_file() {
                entry.command = resolved_str;
                changed = true;
            }
            if is_artcraft_app_binary(app, &resolved) {
                let expected_args =
                    expected_args_for_app(app, &resolved, workspaces_dir, allowed_read_dirs);
                if should_upgrade_artcraft_args(app, &entry.args, &expected_args) {
                    entry.args = expected_args;
                    changed = true;
                }
            }
            if let Some(secs) = app_call_timeout_secs(app)
                && entry.call_timeout_secs.is_none()
            {
                entry.call_timeout_secs = Some(secs);
                changed = true;
            }
        }
    }

    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn repair_passes_existing_allowed_read_dirs_to_deck_and_fig_and_sets_timeouts() {
        let tmp = TempDir::new().unwrap();
        let apps_dir = tmp.path().join("apps");
        let ws_dir = tmp.path().join("workspaces");
        let extra_read = tmp.path().join("shared_inputs");
        let missing_read = tmp.path().join("does_not_exist");
        fs::create_dir_all(&apps_dir).unwrap();
        fs::create_dir_all(&ws_dir).unwrap();
        fs::create_dir_all(&extra_read).unwrap();

        let mut servers = BTreeMap::new();
        for (app, bin) in [
            ("deck", "deckcraft-cli.exe"),
            ("fig", "figcraft-cli.exe"),
            ("word", "wordcraft-cli.exe"),
            ("pdf", "pdfcraft-cli.exe"),
            ("grid", "gridcraft-cli.exe"),
        ] {
            let p = tmp.path().join(bin);
            fs::write(&p, b"cli").unwrap();
            let mut args = vec!["mcp".to_string()];
            if app == "grid" {
                // Simulate broken persisted grid entry with --automation-read-root
                args.push("--automation-read-root".to_string());
                args.push(ws_dir.to_string_lossy().to_string());
            }
            servers.insert(
                app.to_string(),
                McpServerConfig::stdio(p.to_string_lossy().to_string(), args),
            );
        }

        let allowed = vec![
            extra_read.to_string_lossy().to_string(),
            missing_read.to_string_lossy().to_string(),
            ws_dir.to_string_lossy().to_string(), // duplicate of ws_dir should not be repeated
        ];
        let changed =
            repair_mcp_servers_with_policy(&apps_dir, &ws_dir, &allowed, &mut servers);
        assert!(changed);

        let canon_extra = fs::canonicalize(&extra_read)
            .unwrap()
            .to_string_lossy()
            .to_string();
        let deck_args = &servers["deck"].args;
        assert_eq!(
            deck_args
                .iter()
                .filter(|a| a.as_str() == "--automation-read-root")
                .count(),
            2
        );
        assert!(deck_args.contains(&canon_extra));
        assert!(!deck_args.contains(&missing_read.to_string_lossy().to_string()));

        let fig_args = &servers["fig"].args;
        assert!(fig_args.contains(&"--headless".to_string()));
        assert_eq!(
            fig_args
                .iter()
                .filter(|a| a.as_str() == "--automation-read-root")
                .count(),
            2
        );
        assert!(fig_args.contains(&canon_extra));

        // grid must stay ["mcp"]
        assert_eq!(servers["grid"].args, vec!["mcp".to_string()]);

        // pdf, word, deck, and grid get 120s timeout
        assert_eq!(servers["pdf"].call_timeout_secs, Some(120));
        assert_eq!(servers["word"].call_timeout_secs, Some(120));
        assert_eq!(servers["deck"].call_timeout_secs, Some(120));
        assert_eq!(servers["grid"].call_timeout_secs, Some(120));
    }
}
