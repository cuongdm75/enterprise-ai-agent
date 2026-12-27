use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use agent_types::{AppConfig, DataPaths, McpServerConfig};
use anyhow::{Context, Result};
use craft_installer::{
    CraftInstaller, default_artcraft_mcp_args, is_artcraft_app_binary, resolve_cli_sibling,
    resolve_gui_sibling, sha256_hex,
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

pub(crate) fn supports_multi_read_roots(app: &str) -> bool {
    // Note: pdfcraft-cli 0.23.1-vector.1 rejects repeated --automation-read-root (exits 1),
    // and filmcraft-cli 0.21.1 mcp rejects --headless/--compact/--automation-*-root (exits 2).
    // effectcraft-cli 0.27.0, photocraft-cli 0.24.6, and vectorcraft-cli 0.27.0 accept
    // repeatable --automation-read-root. solidcraft-cli 0.74.0 uses repeatable --allow-path.
    matches!(app, "cad" | "deck" | "fig" | "effect" | "photo" | "vector")
}

fn canonicalize_clean(path: &Path) -> PathBuf {
    dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn collect_extra_read_dirs(workspaces_dir: &Path, allowed_read_dirs: &[String]) -> Vec<String> {
    let ws_canon = canonicalize_clean(workspaces_dir);
    let ws_key = ws_canon.to_string_lossy().to_string();
    #[cfg(not(windows))]
    let mut seen = {
        let mut s = HashSet::new();
        s.insert(ws_key);
        s
    };
    #[cfg(windows)]
    let mut seen_lower = {
        let mut s = HashSet::new();
        s.insert(ws_key.to_ascii_lowercase());
        s
    };

    let mut dirs = Vec::new();
    for raw_dir in allowed_read_dirs {
        let trimmed = raw_dir.trim();
        if trimmed.is_empty() {
            continue;
        }
        let p = Path::new(trimmed);
        if !p.is_dir() {
            continue;
        }
        let canon = canonicalize_clean(p);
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
        dirs.push(dir_str);
    }
    dirs
}

fn expected_args_for_app(
    app: &str,
    binary_path: &Path,
    workspaces_dir: &Path,
    allowed_read_dirs: &[String],
) -> Vec<String> {
    let canon_ws = canonicalize_clean(workspaces_dir);
    let mut args = default_artcraft_mcp_args(app, binary_path, &canon_ws, &canon_ws);
    if !is_artcraft_app_binary(app, binary_path) {
        return args;
    }

    if app == "solid" {
        let ws_str = canon_ws.to_string_lossy().to_string();
        if !ws_str.trim().is_empty() {
            if !args.iter().any(|a| a == "--allow-path") {
                args = vec!["mcp".to_string(), "--allow-path".to_string(), ws_str];
            }
            for dir_str in collect_extra_read_dirs(&canon_ws, allowed_read_dirs) {
                args.push("--allow-path".to_string());
                args.push(dir_str);
            }
        }
        return args;
    }

    if app == "vector"
        && args.first().map(String::as_str) == Some("mcp")
        && args
            .iter()
            .any(|a| a == "--automation-read-root" || a == "--automation-write-root")
        && !args.iter().any(|a| a == "--headless")
    {
        args.insert(1, "--headless".to_string());
    }

    if supports_multi_read_roots(app) {
        let mut extra_read_args = Vec::new();
        for dir_str in collect_extra_read_dirs(&canon_ws, allowed_read_dirs) {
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
    if app == "solid"
        && args.first().map(String::as_str) == Some("mcp")
        && args.iter().any(|a| {
            matches!(
                a.as_str(),
                "--allow-path" | "--automation-read-root" | "--automation-write-root"
            )
        })
    {
        return true;
    }
    if app == "cad"
        && args.first().map(String::as_str) == Some("mcp")
        && !args
            .iter()
            .any(|a| a == "--fontfallback" || a.starts_with("--fontfallback="))
    {
        return true;
    }
    if app == "effect" && args.iter().any(|a| a == "--compact") {
        return true;
    }
    if app == "film"
        && args.iter().any(|a| {
            matches!(
                a.as_str(),
                "--headless" | "--compact" | "--automation-read-root" | "--automation-write-root"
            )
        })
    {
        return true;
    }
    if matches!(
        app,
        "word" | "cad" | "deck" | "pdf" | "fig" | "effect" | "photo" | "vector"
    ) {
        // Also upgrade when user changed workspaces_dir, allowed_read_dirs, or missing --headless on vector.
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

fn parse_allow_mock_flag(val: Option<&str>) -> bool {
    val.map(str::trim)
        .is_some_and(|s| s == "1" || s.eq_ignore_ascii_case("true"))
}

fn allow_mock_mcp_from_env() -> bool {
    let val = std::env::var("EAA_ALLOW_MOCK").ok();
    parse_allow_mock_flag(val.as_deref())
}

fn is_mock_craft_mcp_command(command: &str) -> bool {
    let file_name = command.rsplit(['/', '\\']).next().unwrap_or(command);
    Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("mock-craft-mcp"))
}

pub fn repair_mcp_servers_with_policy(
    apps_dir: &Path,
    workspaces_dir: &Path,
    allowed_read_dirs: &[String],
    servers: &mut BTreeMap<String, McpServerConfig>,
) -> bool {
    repair_mcp_servers_with_policy_and_mock(
        apps_dir,
        workspaces_dir,
        allowed_read_dirs,
        servers,
        allow_mock_mcp_from_env(),
    )
}

pub(crate) fn repair_mcp_servers_with_policy_and_mock(
    apps_dir: &Path,
    workspaces_dir: &Path,
    allowed_read_dirs: &[String],
    servers: &mut BTreeMap<String, McpServerConfig>,
    allow_mock: bool,
) -> bool {
    let mut changed = false;
    let installer = CraftInstaller::new(apps_dir.to_path_buf());
    let _ = fs::create_dir_all(workspaces_dir);

    // Remove legacy non-business mock-craft-mcp entries from persisted configs
    // unless explicitly opted in via `EAA_ALLOW_MOCK=1` (or `true`) for scripted CLI tests.
    if !allow_mock {
        let before_len = servers.len();
        servers.retain(|_, entry| {
            if entry.is_business {
                return true;
            }
            !is_mock_craft_mcp_command(&entry.command)
        });
        if servers.len() != before_len {
            changed = true;
        }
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
            let gui_missing = inst
                .gui_binary_path
                .as_ref()
                .map(|p| !p.is_file())
                .unwrap_or(true);
            if gui_missing
                && let Some(gui) = resolve_gui_sibling(&inst.binary_path)
                && gui.is_file()
            {
                inst.gui_binary_path = Some(gui);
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
            && (existing.is_business
                || (allow_mock && is_mock_craft_mcp_command(&existing.command)))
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

        let canon_extra = dunce::canonicalize(&extra_read)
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
        // pdfcraft-cli rejects repeated --automation-read-root, so keep only ws_dir.
        assert_eq!(
            servers["pdf"]
                .args
                .iter()
                .filter(|a| a.as_str() == "--automation-read-root")
                .count(),
            1
        );
    }

    #[test]
    fn repair_upgrades_cad_args_with_fontfallback_extra_roots_and_backfills_gui_path() {
        let tmp = TempDir::new().unwrap();
        let apps_dir = tmp.path().join("apps");
        let ws_dir = tmp.path().join("workspaces");
        let extra_read = tmp.path().join("external_dwg");
        let cad_dir = apps_dir.join("cad").join("0.22.1");
        fs::create_dir_all(&cad_dir).unwrap();
        fs::create_dir_all(&ws_dir).unwrap();
        fs::create_dir_all(&extra_read).unwrap();

        let cad_cli = cad_dir.join("cadcraft-cli.exe");
        let cad_gui = cad_dir.join("cadcraft.exe");
        fs::write(&cad_cli, b"cad-cli").unwrap();
        fs::write(&cad_gui, b"cad-gui").unwrap();

        let installer = CraftInstaller::new(apps_dir.clone());
        // Seed registry with legacy args (no --fontfallback) and gui_binary_path = None
        let mut reg = craft_installer::InstalledRegistry::default();
        reg.apps.insert(
            "cad".to_string(),
            craft_installer::InstalledApp {
                app: "cad".to_string(),
                version: "0.22.1".to_string(),
                binary_path: cad_cli.clone(),
                gui_binary_path: None,
                mcp_args: vec![
                    "mcp".to_string(),
                    "--automation-read-root".to_string(),
                    ws_dir.to_string_lossy().to_string(),
                    "--automation-write-root".to_string(),
                    ws_dir.to_string_lossy().to_string(),
                ],
                sha256: "abc".to_string(),
                installed_at: chrono::Utc::now(),
                repo: None,
                release_source: Some("upstream".to_string()),
                companion_repo: None,
                companion_version: None,
            },
        );
        installer.save_registry(&reg).unwrap();

        let mut servers = BTreeMap::new();
        let allowed = vec![extra_read.to_string_lossy().to_string()];
        let changed =
            repair_mcp_servers_with_policy(&apps_dir, &ws_dir, &allowed, &mut servers);
        assert!(changed);

        let canon_extra = dunce::canonicalize(&extra_read)
            .unwrap()
            .to_string_lossy()
            .to_string();
        let cad_args = &servers["cad"].args;
        assert!(cad_args.contains(&"--fontfallback".to_string()));
        assert!(
            cad_args.contains(&craft_installer::CADCRAFT_DEFAULT_FONT_FALLBACK.to_string())
        );
        assert_eq!(
            cad_args
                .iter()
                .filter(|a| a.as_str() == "--automation-read-root")
                .count(),
            2
        );
        assert!(cad_args.contains(&canon_extra));
        assert_eq!(servers["cad"].call_timeout_secs, Some(120));

        let reloaded = installer.load_registry().unwrap();
        assert_eq!(reloaded.apps["cad"].gui_binary_path, Some(cad_gui.clone()));

        // Also verify backfill when gui_binary_path points to a missing file
        let mut stale = reloaded;
        stale.apps.get_mut("cad").unwrap().gui_binary_path =
            Some(tmp.path().join("missing-cadcraft.exe"));
        installer.save_registry(&stale).unwrap();
        let _ = repair_mcp_servers_with_policy(&apps_dir, &ws_dir, &allowed, &mut servers);
        let reloaded2 = installer.load_registry().unwrap();
        assert_eq!(reloaded2.apps["cad"].gui_binary_path, Some(cad_gui));
    }

    #[test]
    fn repair_enforces_film_minimal_mcp_and_effect_multi_read_roots_without_compact() {
        let tmp = TempDir::new().unwrap();
        let apps_dir = tmp.path().join("apps");
        let ws_dir = tmp.path().join("workspaces");
        let extra_read = tmp.path().join("vfx_assets");
        fs::create_dir_all(&apps_dir).unwrap();
        fs::create_dir_all(&ws_dir).unwrap();
        fs::create_dir_all(&extra_read).unwrap();

        let film_cli = tmp.path().join("filmcraft-cli.exe");
        let effect_cli = tmp.path().join("effectcraft-cli.exe");
        fs::write(&film_cli, b"film-cli").unwrap();
        fs::write(&effect_cli, b"effect-cli").unwrap();

        let mut servers = BTreeMap::new();
        // Simulate invalid legacy film args that filmcraft-cli 0.21.1 rejects with exit 2.
        servers.insert(
            "film".to_string(),
            McpServerConfig::stdio(
                film_cli.to_string_lossy().to_string(),
                vec![
                    "mcp".to_string(),
                    "--headless".to_string(),
                    "--automation-read-root".to_string(),
                    ws_dir.to_string_lossy().to_string(),
                ],
            ),
        );
        // Simulate invalid legacy effect args containing --compact.
        servers.insert(
            "effect".to_string(),
            McpServerConfig::stdio(
                effect_cli.to_string_lossy().to_string(),
                vec![
                    "mcp".to_string(),
                    "--headless".to_string(),
                    "--compact".to_string(),
                    "--automation-read-root".to_string(),
                    ws_dir.to_string_lossy().to_string(),
                    "--automation-write-root".to_string(),
                    ws_dir.to_string_lossy().to_string(),
                ],
            ),
        );

        let allowed = vec![extra_read.to_string_lossy().to_string()];
        let changed =
            repair_mcp_servers_with_policy(&apps_dir, &ws_dir, &allowed, &mut servers);
        assert!(changed);

        assert_eq!(servers["film"].args, vec!["mcp".to_string()]);
        assert_eq!(servers["film"].call_timeout_secs, Some(120));

        let canon_extra = dunce::canonicalize(&extra_read)
            .unwrap()
            .to_string_lossy()
            .to_string();
        let effect_args = &servers["effect"].args;
        assert!(effect_args.contains(&"--headless".to_string()));
        assert!(!effect_args.contains(&"--compact".to_string()));
        assert_eq!(
            effect_args
                .iter()
                .filter(|a| a.as_str() == "--automation-read-root")
                .count(),
            2
        );
        assert!(effect_args.contains(&canon_extra));
        assert_eq!(servers["effect"].call_timeout_secs, Some(120));
    }

    #[test]
    fn repair_strips_mock_by_default_and_preserves_when_allow_mock_enabled() {
        assert!(!parse_allow_mock_flag(None));
        assert!(!parse_allow_mock_flag(Some("")));
        assert!(!parse_allow_mock_flag(Some("0")));
        assert!(!parse_allow_mock_flag(Some("false")));
        assert!(!parse_allow_mock_flag(Some("yes")));
        assert!(parse_allow_mock_flag(Some("1")));
        assert!(parse_allow_mock_flag(Some(" 1 ")));
        assert!(parse_allow_mock_flag(Some("true")));
        assert!(parse_allow_mock_flag(Some("TRUE")));

        let tmp = TempDir::new().unwrap();
        let apps_dir = tmp.path().join("apps");
        let ws_dir = tmp.path().join("workspaces");
        fs::create_dir_all(&apps_dir).unwrap();
        fs::create_dir_all(&ws_dir).unwrap();

        let make_servers = || {
            let mut servers = BTreeMap::new();
            servers.insert(
                "cad".to_string(),
                McpServerConfig::stdio(
                    "C:\\tools\\mock-craft-mcp.exe".to_string(),
                    vec!["--app".to_string(), "cad".to_string()],
                ),
            );
            let mut biz = McpServerConfig::stdio(
                "C:\\tools\\mock-craft-mcp.exe".to_string(),
                vec!["--app".to_string(), "jira".to_string()],
            );
            biz.is_business = true;
            servers.insert("jira".to_string(), biz);
            servers
        };

        let mut stripped = make_servers();
        let changed_off =
            repair_mcp_servers_with_policy_and_mock(&apps_dir, &ws_dir, &[], &mut stripped, false);
        assert!(changed_off);
        assert!(!stripped.contains_key("cad"));
        assert!(stripped.contains_key("jira"));

        let mut kept = make_servers();
        let changed_on =
            repair_mcp_servers_with_policy_and_mock(&apps_dir, &ws_dir, &[], &mut kept, true);
        assert!(!changed_on);
        assert!(kept.contains_key("cad"));
        assert!(kept.contains_key("jira"));
        assert_eq!(kept["cad"].args, vec!["--app".to_string(), "cad".to_string()]);
    }

    #[test]
    fn repair_configures_solid_allow_path_vector_headless_photo_multi_roots_without_verbatim_prefix()
    {
        assert!(supports_multi_read_roots("photo"));
        assert!(supports_multi_read_roots("vector"));
        assert!(!supports_multi_read_roots("pdf"));
        assert!(!supports_multi_read_roots("solid"));

        let tmp = TempDir::new().unwrap();
        let apps_dir = tmp.path().join("apps");
        let ws_dir = tmp.path().join("workspaces");
        let extra_read = tmp.path().join("shared_assets");
        fs::create_dir_all(&apps_dir).unwrap();
        fs::create_dir_all(&ws_dir).unwrap();
        fs::create_dir_all(&extra_read).unwrap();

        let solid_cli = tmp.path().join("solidcraft-cli.exe");
        let vector_cli = tmp.path().join("vectorcraft-cli.exe");
        let photo_cli = tmp.path().join("photocraft-cli.exe");
        fs::write(&solid_cli, b"solid-cli").unwrap();
        fs::write(&vector_cli, b"vector-cli").unwrap();
        fs::write(&photo_cli, b"photo-cli").unwrap();

        let mut servers = BTreeMap::new();
        // Legacy solid with bare ["mcp"] (blocks workspace .sc access).
        servers.insert(
            "solid".to_string(),
            McpServerConfig::stdio(
                solid_cli.to_string_lossy().to_string(),
                vec!["mcp".to_string()],
            ),
        );
        // Legacy vector with roots but missing explicit --headless.
        servers.insert(
            "vector".to_string(),
            McpServerConfig::stdio(
                vector_cli.to_string_lossy().to_string(),
                vec![
                    "mcp".to_string(),
                    "--automation-read-root".to_string(),
                    ws_dir.to_string_lossy().to_string(),
                    "--automation-write-root".to_string(),
                    ws_dir.to_string_lossy().to_string(),
                ],
            ),
        );
        // Legacy photo with bare ["mcp"].
        servers.insert(
            "photo".to_string(),
            McpServerConfig::stdio(
                photo_cli.to_string_lossy().to_string(),
                vec!["mcp".to_string()],
            ),
        );

        let allowed = vec![
            extra_read.to_string_lossy().to_string(),
            ws_dir.to_string_lossy().to_string(), // duplicate of ws_dir must be deduplicated
        ];
        let changed =
            repair_mcp_servers_with_policy(&apps_dir, &ws_dir, &allowed, &mut servers);
        assert!(changed);

        let canon_ws = dunce::canonicalize(&ws_dir)
            .unwrap()
            .to_string_lossy()
            .to_string();
        let canon_extra = dunce::canonicalize(&extra_read)
            .unwrap()
            .to_string_lossy()
            .to_string();

        // Solid: repeatable --allow-path for ws_dir + extra_read, never --automation-*-root.
        let solid_args = &servers["solid"].args;
        assert_eq!(
            solid_args,
            &vec![
                "mcp".to_string(),
                "--allow-path".to_string(),
                canon_ws.clone(),
                "--allow-path".to_string(),
                canon_extra.clone(),
            ]
        );
        assert!(!solid_args.iter().any(|a| a.starts_with(r"\\?\")));

        // Solid also upgrades from invalid legacy --automation-read-root.
        let mut solid_legacy = BTreeMap::new();
        solid_legacy.insert(
            "solid".to_string(),
            McpServerConfig::stdio(
                solid_cli.to_string_lossy().to_string(),
                vec![
                    "mcp".to_string(),
                    "--automation-read-root".to_string(),
                    ws_dir.to_string_lossy().to_string(),
                ],
            ),
        );
        assert!(repair_mcp_servers_with_policy(
            &apps_dir,
            &ws_dir,
            &allowed,
            &mut solid_legacy
        ));
        assert_eq!(&solid_legacy["solid"].args, solid_args);

        // Vector: explicit --headless + repeatable --automation-read-root + --automation-write-root.
        let vector_args = &servers["vector"].args;
        assert!(vector_args.contains(&"--headless".to_string()));
        assert_eq!(
            vector_args
                .iter()
                .filter(|a| a.as_str() == "--automation-read-root")
                .count(),
            2
        );
        assert!(vector_args.contains(&canon_extra));
        assert!(vector_args.contains(&"--automation-write-root".to_string()));
        assert!(!vector_args.iter().any(|a| a.starts_with(r"\\?\")));

        // Photo: repeatable --automation-read-root + --automation-write-root, zero \\?\ prefix.
        let photo_args = &servers["photo"].args;
        assert_eq!(
            photo_args
                .iter()
                .filter(|a| a.as_str() == "--automation-read-root")
                .count(),
            2
        );
        assert!(photo_args.contains(&canon_extra));
        assert!(photo_args.contains(&"--automation-write-root".to_string()));
        assert!(!photo_args.iter().any(|a| a.starts_with(r"\\?\")));
    }
}
