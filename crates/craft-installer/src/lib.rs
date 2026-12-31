use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{BufReader, BufWriter, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_types::McpServerConfig;
use chrono::{DateTime, Utc};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tar::Archive;
use thiserror::Error;
use zip::ZipArchive;

const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(10);
const SIDECAR_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// Maximum total uncompressed bytes permitted when extracting a single archive (1 GiB zip-bomb cap).
pub const MAX_EXTRACTED_ARCHIVE_BYTES: u64 = 1024 * 1024 * 1024;
/// Default font fallback chain for CADCraft MCP rendering and Vietnamese Unicode text.
pub const CADCRAFT_DEFAULT_FONT_FALLBACK: &str = "Arial,Segoe UI,Noto Sans,DejaVu Sans";
/// Default localhost TCP control port used when launching CADCraft GUI for live MCP sync.
pub const CADCRAFT_DEFAULT_CONTROL_PORT: u16 = 7979;
const REGISTRY_LOCK_TIMEOUT: Duration = Duration::from_secs(10);
static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);
static HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

fn shared_http_client() -> Result<&'static reqwest::Client> {
    if let Some(client) = HTTP_CLIENT.get() {
        return Ok(client);
    }
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .build()?;
    let _ = HTTP_CLIENT.set(client);
    Ok(HTTP_CLIENT.get().expect("HTTP_CLIENT initialized"))
}

#[derive(Debug, Error)]
pub enum InstallerError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("manifest parse error: {0}")]
    ManifestParse(String),
    #[error("app `{0}` not found in manifest")]
    AppNotInManifest(String),
    #[error("no artifact defined in manifest for current OS `{0}`")]
    UnsupportedOs(String),
    #[error("sha256 checksum missing for `{app}` ({url}); refusing unverified install")]
    MissingChecksum { app: String, url: String },
    #[error("sha256 mismatch: expected {expected}, got {actual}")]
    ChecksumMismatch { expected: String, actual: String },
    #[error("invalid file:// url: {0}")]
    InvalidFileUrl(String),
    #[error("local binary not found: {0}")]
    BinaryNotFound(String),
    #[error("binary health check failed for `{path}`: {reason}")]
    HealthCheckFailed { path: String, reason: String },
    #[error("archive extraction error: {0}")]
    Archive(String),
    #[error("path traversal rejected in archive: {0}")]
    PathTraversal(String),
    #[error("release resolution failed for `{app}`: {reason}")]
    ResolveFailed { app: String, reason: String },
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, InstallerError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChecksumPolicy {
    /// Require a valid SHA-256 from the manifest entry or a sidecar `.sha256` / `SHA256SUMS`.
    #[default]
    RequireSha256,
    /// Verify SHA-256 whenever provided by manifest or sidecar; allow install if none is published.
    AllowUnverified,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinaryHealth {
    pub path: PathBuf,
    pub exists: bool,
    pub healthy: bool,
    pub version: Option<String>,
    pub supports_automation_roots: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OsArtifact {
    pub url: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub binary_name: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppManifestEntry {
    pub app: String,
    pub version: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub upstream_repo: Option<String>,
    #[serde(default)]
    pub asset_stem: Option<String>,
    #[serde(default)]
    pub mcp_args: Vec<String>,
    #[serde(default)]
    pub targets: BTreeMap<String, OsArtifact>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppManifest {
    #[serde(default)]
    pub apps: Vec<AppManifestEntry>,
    #[serde(default)]
    pub extra_apps: Vec<AppManifestEntry>,
}

impl AppManifest {
    pub fn find_entry(&self, app: &str) -> Option<&AppManifestEntry> {
        self.all_entries().find(|a| a.app == app)
    }

    pub fn all_entries(&self) -> impl Iterator<Item = &AppManifestEntry> {
        self.apps.iter().chain(self.extra_apps.iter())
    }

    pub fn parse_str(raw: &str) -> Result<Self> {
        let toml_err = match toml::from_str::<Self>(raw) {
            Ok(m) => return Ok(m),
            Err(e) => e,
        };
        let json_err = match serde_json::from_str::<Self>(raw) {
            Ok(m) => return Ok(m),
            Err(e) => e,
        };
        // Also support single AppManifestEntry
        let toml_entry_err = match toml::from_str::<AppManifestEntry>(raw) {
            Ok(entry) => {
                return Ok(Self {
                    apps: vec![entry],
                    extra_apps: Vec::new(),
                });
            }
            Err(e) => e,
        };
        let json_entry_err = match serde_json::from_str::<AppManifestEntry>(raw) {
            Ok(entry) => {
                return Ok(Self {
                    apps: vec![entry],
                    extra_apps: Vec::new(),
                });
            }
            Err(e) => e,
        };
        let trimmed = raw.trim_start();
        let detail = if trimmed.starts_with('{') {
            format!(
                "invalid JSON manifest ({json_err}; single-entry: {json_entry_err}); TOML fallback failed ({toml_err})"
            )
        } else {
            format!(
                "invalid TOML manifest ({toml_err}; single-entry: {toml_entry_err}); JSON fallback failed ({json_err})"
            )
        };
        Err(InstallerError::ManifestParse(detail))
    }

    pub fn from_file(path: &Path) -> Result<Self> {
        let content = fs::read_to_string(path)?;
        Self::parse_str(&content)
    }

    pub fn bundled() -> Result<Self> {
        Self::parse_str(include_str!("../craft-manifest.toml"))
    }

    pub async fn from_url(url: &str) -> Result<Self> {
        let bytes = fetch_bytes(url).await?;
        let content = String::from_utf8(bytes)
            .map_err(|e| InstallerError::ManifestParse(format!("non-UTF8 manifest: {e}")))?;
        Self::parse_str(&content)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedRelease {
    pub app: String,
    pub version: String,
    pub tag: String,
    pub repo: String,
    pub source_kind: String,
    pub asset_name: String,
    pub download_url: String,
    pub sha256: Option<String>,
    pub binary_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledApp {
    pub app: String,
    pub version: String,
    pub binary_path: PathBuf,
    #[serde(default)]
    pub gui_binary_path: Option<PathBuf>,
    pub mcp_args: Vec<String>,
    pub sha256: String,
    pub installed_at: DateTime<Utc>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub release_source: Option<String>,
    #[serde(default)]
    pub companion_repo: Option<String>,
    #[serde(default)]
    pub companion_version: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InstalledRegistry {
    pub apps: BTreeMap<String, InstalledApp>,
}

pub struct CraftInstaller {
    apps_dir: PathBuf,
}

impl CraftInstaller {
    pub fn new(apps_dir: PathBuf) -> Self {
        Self { apps_dir }
    }

    fn registry_path(&self) -> PathBuf {
        self.apps_dir.join("installed.json")
    }

    pub fn load_registry(&self) -> Result<InstalledRegistry> {
        let p = self.registry_path();
        if !p.exists() {
            return Ok(InstalledRegistry::default());
        }
        let raw = fs::read_to_string(&p)?;
        Ok(serde_json::from_str(&raw)?)
    }

    fn save_registry_unlocked(&self, reg: &InstalledRegistry) -> Result<()> {
        fs::create_dir_all(&self.apps_dir)?;
        let raw = serde_json::to_string_pretty(reg)?;
        let seq = STAGING_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
        let tmp_path = self
            .apps_dir
            .join(format!(".installed.{}.{seq}.tmp", std::process::id()));
        let write_res = (|| -> Result<()> {
            let mut file = fs::File::create(&tmp_path)?;
            file.write_all(raw.as_bytes())?;
            file.flush()?;
            let _ = file.sync_all();
            Ok(())
        })();
        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        if let Err(err) = rename_with_retry(&tmp_path, &self.registry_path()) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err.into());
        }
        Ok(())
    }

    pub fn save_registry(&self, reg: &InstalledRegistry) -> Result<()> {
        let _guard = acquire_registry_lock(&self.apps_dir)?;
        self.save_registry_unlocked(reg)
    }

    fn update_registry<F>(&self, f: F) -> Result<()>
    where
        F: FnOnce(&mut InstalledRegistry),
    {
        let _guard = acquire_registry_lock(&self.apps_dir)?;
        let mut reg = self.load_registry()?;
        f(&mut reg);
        self.save_registry_unlocked(&reg)
    }

    pub async fn install_from_manifest(
        &self,
        manifest: &AppManifest,
        app_name: &str,
    ) -> Result<InstalledApp> {
        self.install_from_manifest_with_policy(
            manifest,
            app_name,
            ChecksumPolicy::RequireSha256,
        )
        .await
    }

    pub async fn install_from_manifest_with_policy(
        &self,
        manifest: &AppManifest,
        app_name: &str,
        checksum_policy: ChecksumPolicy,
    ) -> Result<InstalledApp> {
        let entry = manifest
            .find_entry(app_name)
            .ok_or_else(|| InstallerError::AppNotInManifest(app_name.to_string()))?;

        let os_key = current_os_key();
        let artifact = entry
            .targets
            .get(os_key)
            .ok_or_else(|| InstallerError::UnsupportedOs(os_key.to_string()))?;

        let bin_name = artifact
            .binary_name
            .clone()
            .unwrap_or_else(|| default_cli_binary_name(&entry.app, entry.asset_stem.as_deref()));
        let url_file_name = artifact
            .url
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(&bin_name)
            .to_string();

        let manifest_sha = artifact.sha256.trim().to_ascii_lowercase();
        let resolved = ResolvedRelease {
            app: entry.app.clone(),
            version: entry.version.clone(),
            tag: format!("v{}", entry.version.trim_start_matches('v')),
            repo: entry
                .repo
                .clone()
                .or_else(|| entry.upstream_repo.clone())
                .unwrap_or_default(),
            source_kind: "manifest".to_string(),
            asset_name: url_file_name,
            download_url: artifact.url.clone(),
            sha256: (!manifest_sha.is_empty()).then_some(manifest_sha),
            binary_name: bin_name,
        };

        self.install_resolved_release(entry, &resolved, checksum_policy)
            .await
    }

    pub async fn install_latest_from_manifest(
        &self,
        manifest: &AppManifest,
        app_name: &str,
        checksum_policy: ChecksumPolicy,
    ) -> Result<(InstalledApp, ResolvedRelease)> {
        let entry = manifest
            .find_entry(app_name)
            .ok_or_else(|| InstallerError::AppNotInManifest(app_name.to_string()))?;
        let resolved = resolve_latest_release(entry).await?;
        let installed = self
            .install_resolved_release(entry, &resolved, checksum_policy)
            .await?;
        Ok((installed, resolved))
    }

    pub async fn install_resolved_release(
        &self,
        entry: &AppManifestEntry,
        resolved: &ResolvedRelease,
        checksum_policy: ChecksumPolicy,
    ) -> Result<InstalledApp> {
        let app_dir = self.apps_dir.join(&entry.app);
        fs::create_dir_all(&app_dir)?;
        let (download_guard, actual_sha) =
            download_to_temp_and_verify(entry, resolved, checksum_policy, &app_dir).await?;

        let mut final_staging = StagingDirGuard::new_in(&app_dir)?;
        {
            let resolved_clone = resolved.clone();
            let download_path = download_guard.path().to_path_buf();
            let staging_path = final_staging.path().to_path_buf();
            tokio::task::spawn_blocking(move || {
                extract_release_file_to_staging(&resolved_clone, &download_path, &staging_path)
            })
            .await
            .map_err(|e| InstallerError::Archive(format!("extract task join error: {e}")))??;
        }
        drop(download_guard);

        let mut rel_bin_path = find_installed_binary_rel(
            final_staging.path(),
            &entry.app,
            &resolved.binary_name,
        )
        .ok_or_else(|| {
            InstallerError::BinaryNotFound(format!(
                "{} in staged archive {}",
                resolved.binary_name, resolved.asset_name
            ))
        })?;

        let mut gui_rel = find_gui_binary_rel(final_staging.path(), &entry.app, &rel_bin_path);
        let mut companion_repo: Option<String> = None;
        let mut companion_version: Option<String> = None;

        // If the primary release only contains a CLI binary (e.g. a fork CLI-only release like
        // cuongdm75/pdfcraft) for a desktop Craft app, hydrate the full desktop package from
        // upstream/manifest as the base and overlay the primary files on top so both GUI + runtime
        // assets AND the fork's CLI/MCP binary are installed together.
        if gui_rel.is_none()
            && expects_gui_sibling(&entry.app)
            && let Some(companion) = resolve_companion_full_app_release(entry, resolved).await
        {
            match download_to_temp_and_verify(entry, &companion, checksum_policy, &app_dir).await {
                Ok((comp_download, _comp_sha)) => {
                    let comp_staging = StagingDirGuard::new_in(&app_dir)?;
                    {
                        let comp_clone = companion.clone();
                        let comp_dl_path = comp_download.path().to_path_buf();
                        let comp_st_path = comp_staging.path().to_path_buf();
                        tokio::task::spawn_blocking(move || {
                            extract_release_file_to_staging(
                                &comp_clone,
                                &comp_dl_path,
                                &comp_st_path,
                            )
                        })
                        .await
                        .map_err(|e| {
                            InstallerError::Archive(format!(
                                "companion extract task join error: {e}"
                            ))
                        })??;
                    }
                    drop(comp_download);
                    if find_gui_binary_rel(comp_staging.path(), &entry.app, &rel_bin_path).is_some()
                    {
                        copy_dir_overlay(final_staging.path(), comp_staging.path())?;
                        final_staging = comp_staging;
                        if let Some(updated_cli) = find_installed_binary_rel(
                            final_staging.path(),
                            &entry.app,
                            &resolved.binary_name,
                        ) {
                            rel_bin_path = updated_cli;
                        }
                        gui_rel =
                            find_gui_binary_rel(final_staging.path(), &entry.app, &rel_bin_path);
                        if !companion.repo.is_empty() {
                            companion_repo = Some(companion.repo);
                        }
                        companion_version = Some(companion.version);
                    }
                }
                Err(
                    err @ (InstallerError::ChecksumMismatch { .. }
                    | InstallerError::PathTraversal(_)),
                ) => return Err(err),
                Err(_) => {
                    // Transient network/unavailable companion: proceed with primary CLI install.
                }
            }
        }

        #[cfg(unix)]
        ensure_unix_executables(final_staging.path(), &rel_bin_path, &entry.app)?;

        let install_dir = app_dir.join(&resolved.version);
        atomic_replace_dir(final_staging.path(), &install_dir)?;
        final_staging.disarm();

        let bin_path = install_dir.join(&rel_bin_path);
        let gui_binary_path = gui_rel
            .map(|r| install_dir.join(r))
            .or_else(|| resolve_gui_sibling(&bin_path));
        let installed = InstalledApp {
            app: entry.app.clone(),
            version: resolved.version.clone(),
            binary_path: bin_path,
            gui_binary_path,
            mcp_args: entry.mcp_args.clone(),
            sha256: actual_sha,
            installed_at: Utc::now(),
            repo: (!resolved.repo.is_empty()).then(|| resolved.repo.clone()),
            release_source: Some(resolved.source_kind.clone()),
            companion_repo,
            companion_version,
        };

        self.update_registry(|reg| {
            reg.apps.insert(entry.app.clone(), installed.clone());
        })?;

        self.cleanup_old_versions(&entry.app, &resolved.version);

        Ok(installed)
    }

    pub fn cleanup_old_versions(&self, app_name: &str, keep_version: &str) {
        let app_dir = self.apps_dir.join(app_name);
        let Ok(entries) = fs::read_dir(&app_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name == keep_version || name.starts_with('.') {
                continue;
            }
            if let Err(err) = fs::remove_dir_all(&path) {
                tracing::warn!(
                    "failed to remove old version directory {}: {err}",
                    path.display()
                );
            }
        }
    }

    pub fn resolve_mcp_command(&self, app_name: &str) -> Result<Option<McpServerConfig>> {
        let reg = self.load_registry()?;
        Ok(reg.apps.get(app_name).and_then(|app| {
            if !app.binary_path.is_file() || app.mcp_args.is_empty() {
                return None;
            }
            let args = if app_name == "zalo"
                && app.mcp_args.iter().any(|a| a == "--mcp")
                && !has_data_dir_flag(&app.mcp_args)
            {
                zalo_mcp_args_for_binary(&app.binary_path, &self.apps_dir)
            } else {
                sanitize_artcraft_mcp_args(app_name, &app.mcp_args)
            };
            Some(McpServerConfig::stdio(
                app.binary_path.to_string_lossy().to_string(),
                args,
            ))
        }))
    }

    pub fn discover_local_binary(&self, app_name: &str) -> Option<PathBuf> {
        let (cli_candidates, fallback_candidates) = candidate_binary_names(app_name);
        let app_dir_name = artcraft_app_dir_name(app_name);
        let mut search_dirs: Vec<PathBuf> = Vec::new();
        let mut app_specific_dirs: Vec<PathBuf> = Vec::new();
        let mut version_dirs: Vec<PathBuf> = Vec::new();

        // Check installed apps subdirs first (sorted descending by semver so 0.10.0 > 0.9.0)
        let app_dir = self.apps_dir.join(app_name);
        if app_dir.is_dir()
            && let Ok(entries) = fs::read_dir(&app_dir)
        {
            version_dirs = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_dir()
                        && p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| !n.starts_with('.'))
                })
                .collect();
            version_dirs.sort_by(|a, b| compare_version_dirs_desc(a, b));
            search_dirs.extend(version_dirs.iter().cloned());
        }

        // For Zalo (`ctdozlite`), strongly prefer a portable version dir holding real session
        // data (`session.json` or non-empty `accounts/*_history.db`) over an empty newer dir
        // (e.g. `0.1.8` auto-updated in-place to `0.2.1` vs freshly downloaded empty `0.2.1`).
        if app_name == "zalo" {
            let expected_fallback = cli_candidates
                .first()
                .or_else(|| fallback_candidates.first())
                .cloned()
                .unwrap_or_default();
            let mut best_session: Option<(ZaloSessionScore, usize, PathBuf)> = None;
            for (rank, dir) in version_dirs.iter().enumerate() {
                let candidate = cli_candidates
                    .iter()
                    .chain(fallback_candidates.iter())
                    .map(|name| dir.join(name))
                    .find(|p| p.is_file())
                    .or_else(|| {
                        find_installed_binary_rel(dir, app_name, &expected_fallback)
                            .map(|rel| dir.join(rel))
                            .filter(|p| p.is_file())
                    });
                if let Some(bin_path) = candidate
                    && let Some(score) = zalo_session_score(dir)
                {
                    let is_better = match &best_session {
                        None => true,
                        Some((best_score, best_rank, _)) => {
                            score > *best_score || (score == *best_score && rank < *best_rank)
                        }
                    };
                    if is_better {
                        best_session = Some((score, rank, bin_path));
                    }
                }
            }
            if let Some((_, _, bin_path)) = best_session {
                return Some(bin_path);
            }
        }

        search_dirs.push(self.apps_dir.clone());

        if let Some(pf) = std::env::var_os("ProgramFiles") {
            let pf_path = PathBuf::from(pf);
            app_specific_dirs.push(pf_path.join("ArtCraft").join(app_dir_name));
            app_specific_dirs.push(pf_path.join(app_dir_name));
        } else if cfg!(windows) {
            let pf_path = PathBuf::from(r"C:\Program Files");
            app_specific_dirs.push(pf_path.join("ArtCraft").join(app_dir_name));
            app_specific_dirs.push(pf_path.join(app_dir_name));
        }
        if let Some(pf86) = std::env::var_os("ProgramFiles(x86)") {
            let pf86_path = PathBuf::from(pf86);
            app_specific_dirs.push(pf86_path.join("ArtCraft").join(app_dir_name));
            app_specific_dirs.push(pf86_path.join(app_dir_name));
        }
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            let base = PathBuf::from(local_app_data);
            app_specific_dirs.push(base.join("Programs").join("ArtCraft").join(app_dir_name));
            app_specific_dirs.push(base.join("Programs").join(app_dir_name));
            app_specific_dirs.push(base.join("ArtCraft").join(app_dir_name));
            app_specific_dirs.push(base.join(app_dir_name));
            search_dirs.push(base.join("ArtCraft").join("bin"));
            search_dirs.push(base.join("Craft").join("bin"));
            search_dirs.push(base.join("Programs").join("ArtCraft"));
        }
        if let Some(app_data) = std::env::var_os("APPDATA") {
            let base = PathBuf::from(app_data);
            app_specific_dirs.push(base.join("ArtCraft").join(app_dir_name));
            app_specific_dirs.push(base.join("Programs").join(app_dir_name));
            app_specific_dirs.push(base.join(app_dir_name));
        }
        search_dirs.extend(app_specific_dirs.iter().cloned());
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            let h = PathBuf::from(home);
            search_dirs.push(h.join(".local").join("bin"));
            search_dirs.push(h.join(".artcraft").join("bin"));
        }
        if let Some(path_var) = std::env::var_os("PATH") {
            search_dirs.extend(std::env::split_paths(&path_var));
        }

        // Prioritize CLI binaries across all search directories before GUI executables
        for name in &cli_candidates {
            for dir in &search_dirs {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        for name in &fallback_candidates {
            for dir in &search_dirs {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        // Fallback for versioned portable binaries (e.g., ctdozlite-0.1.6-portable-windows-x86_64.exe)
        // in managed version dirs and app-specific install directories (skip generic PATH dirs).
        let expected_fallback = cli_candidates
            .first()
            .or_else(|| fallback_candidates.first())
            .cloned()
            .unwrap_or_default();
        for dir in version_dirs.iter().chain(app_specific_dirs.iter()) {
            if let Some(rel) = find_installed_binary_rel(dir, app_name, &expected_fallback) {
                let candidate = dir.join(rel);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }

        // Best-effort Windows Uninstall Registry + Start Menu `.lnk` fallback (only when nothing
        // was found in managed/standard locations above).
        #[cfg(windows)]
        {
            let needles = [app_dir_name, app_name];
            let mut extra_targets = discover_windows_uninstall_dirs(&needles);
            extra_targets.extend(discover_start_menu_shortcut_targets(&needles));
            for target in extra_targets {
                if target.is_file() {
                    let target_name = target
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    let matches_exact = cli_candidates
                        .iter()
                        .chain(fallback_candidates.iter())
                        .any(|c| c.eq_ignore_ascii_case(&target_name));
                    let matches_prefix = !expected_fallback.is_empty()
                        && Path::new(&expected_fallback)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .is_some_and(|stem| {
                                let lower = stem.to_ascii_lowercase();
                                (target_name.starts_with(&format!("{lower}-"))
                                    || target_name.starts_with(&format!("{lower}_")))
                                    && target_name.ends_with(".exe")
                                    && !target_name.contains("setup")
                                    && !target_name.contains("unins")
                            });
                    if matches_exact || matches_prefix {
                        return Some(target);
                    }
                    if let Some(parent) = target.parent()
                        && let Some(rel) =
                            find_installed_binary_rel(parent, app_name, &expected_fallback)
                    {
                        let candidate = parent.join(rel);
                        if candidate.is_file() {
                            return Some(candidate);
                        }
                    }
                } else if target.is_dir() {
                    for name in cli_candidates.iter().chain(fallback_candidates.iter()) {
                        let candidate = target.join(name);
                        if candidate.is_file() {
                            return Some(candidate);
                        }
                    }
                    if let Some(rel) =
                        find_installed_binary_rel(&target, app_name, &expected_fallback)
                    {
                        let candidate = target.join(rel);
                        if candidate.is_file() {
                            return Some(candidate);
                        }
                    }
                }
            }
        }

        None
    }

    pub fn register_local_binary(
        &self,
        app_name: &str,
        binary_path: &Path,
        mcp_args: Vec<String>,
        version: Option<String>,
    ) -> Result<InstalledApp> {
        let resolved_path = resolve_cli_sibling(binary_path);
        if !resolved_path.is_file() {
            return Err(InstallerError::BinaryNotFound(
                resolved_path.display().to_string(),
            ));
        }
        let sha256 = sha256_file(&resolved_path)?;
        let app_lower = app_name.trim().to_ascii_lowercase();
        let should_probe_version =
            !mcp_args.is_empty() && !matches!(app_lower.as_str(), "skylark" | "zalo");
        let resolved_version = version
            .filter(|v| !v.trim().is_empty())
            .or_else(|| should_probe_version.then(|| probe_binary_version(&resolved_path)).flatten())
            .unwrap_or_else(|| "local".to_string());
        let gui_binary_path = resolve_gui_sibling(&resolved_path);
        let installed = InstalledApp {
            app: app_name.to_string(),
            version: resolved_version,
            binary_path: resolved_path,
            gui_binary_path,
            mcp_args,
            sha256,
            installed_at: Utc::now(),
            repo: None,
            release_source: Some("local".to_string()),
            companion_repo: None,
            companion_version: None,
        };
        self.update_registry(|reg| {
            reg.apps.insert(app_name.to_string(), installed.clone());
        })?;
        Ok(installed)
    }

    pub fn is_full_app_installed(&self, app_name: &str) -> bool {
        let Ok(reg) = self.load_registry() else {
            return false;
        };
        let Some(inst) = reg.apps.get(app_name) else {
            return false;
        };
        if !inst.binary_path.is_file() {
            return false;
        }
        if !expects_gui_sibling(app_name) {
            return true;
        }
        inst.gui_binary_path
            .as_ref()
            .is_some_and(|p| p.is_file())
            || resolve_gui_sibling(&inst.binary_path).is_some()
    }

    pub fn uninstall(&self, app_name: &str) -> Result<()> {
        self.update_registry(|reg| {
            reg.apps.remove(app_name);
        })?;
        let app_dir = self.apps_dir.join(app_name);
        if app_dir.exists()
            && let Err(err) = fs::remove_dir_all(&app_dir)
        {
            tracing::warn!(
                "failed to remove uninstalled app directory {}: {err}",
                app_dir.display()
            );
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct ZaloSessionScore {
    has_session_json: bool,
    newest_mtime_ns: u128,
    history_db_bytes: u64,
}

fn file_mtime_ns(meta: &fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn zalo_session_score(dir: &Path) -> Option<ZaloSessionScore> {
    if !dir.is_dir() {
        return None;
    }
    let session_path = dir.join("session.json");
    let (has_session_json, mut newest_mtime_ns) = match fs::metadata(&session_path) {
        Ok(meta) if meta.is_file() && meta.len() > 0 => (true, file_mtime_ns(&meta)),
        _ => (false, 0),
    };
    let mut history_db_bytes = 0u64;
    let accounts_dir = dir.join("accounts");
    if accounts_dir.is_dir()
        && let Ok(entries) = fs::read_dir(&accounts_dir)
    {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !name.to_ascii_lowercase().ends_with("_history.db") {
                continue;
            }
            if let Ok(meta) = fs::metadata(&path)
                && meta.is_file()
                && meta.len() > 0
            {
                if meta.len() > history_db_bytes {
                    history_db_bytes = meta.len();
                }
                let mt = file_mtime_ns(&meta);
                if mt > newest_mtime_ns {
                    newest_mtime_ns = mt;
                }
            }
        }
    }
    if has_session_json || history_db_bytes > 0 {
        Some(ZaloSessionScore {
            has_session_json,
            newest_mtime_ns,
            history_db_bytes,
        })
    } else {
        None
    }
}

/// Returns `true` when `dir` holds real Zalo (`ctdozlite`) session data (`session.json` or a
/// non-empty `accounts/*_history.db`).
pub fn has_zalo_session_data(dir: &Path) -> bool {
    zalo_session_score(dir).is_some()
}

/// Finds the preferred Zalo (`ctdozlite`) data directory containing real session data across
/// `binary_path.parent()` (if provided) and `<apps_dir>/zalo/*` (preferring `session.json`,
/// newest modified timestamp, and largest `accounts/*_history.db`).
pub fn find_preferred_zalo_data_dir(
    apps_dir: &Path,
    binary_path: Option<&Path>,
) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !candidates.iter().any(|existing| existing == &p) {
            candidates.push(p);
        }
    };
    if let Some(bin) = binary_path
        && let Some(parent) = bin.parent()
    {
        push_unique(parent.to_path_buf());
    }
    let zalo_root = apps_dir.join("zalo");
    if zalo_root.is_dir() {
        if let Ok(entries) = fs::read_dir(&zalo_root) {
            let mut subdirs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_dir()
                        && p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| !n.starts_with('.'))
                })
                .collect();
            subdirs.sort_by(|a, b| compare_version_dirs_desc(a, b));
            for d in subdirs {
                push_unique(d);
            }
        }
        push_unique(zalo_root);
    }

    let mut best: Option<(ZaloSessionScore, PathBuf)> = None;
    for dir in candidates {
        if let Some(score) = zalo_session_score(&dir)
            && best
                .as_ref()
                .is_none_or(|(best_score, _)| score > *best_score)
        {
            best = Some((score, dir));
        }
    }
    best.map(|(_, dir)| dir)
}

/// Returns `true` when `args` already contains `--data-dir <path>` or `--data-dir=<path>`.
pub fn has_data_dir_flag(args: &[String]) -> bool {
    has_non_empty_flag_value(args, "--data-dir")
}

/// Builds the MCP launch arguments for Zalo (`ctdozlite`), passing `--data-dir <preferred_dir>`
/// when real session data is discovered so `--mcp` never writes an empty `zalo_history.db` into
/// `%TEMP%`.
pub fn zalo_mcp_args_for_binary(binary_path: &Path, apps_dir: &Path) -> Vec<String> {
    if let Some(data_dir) = find_preferred_zalo_data_dir(apps_dir, Some(binary_path)) {
        vec![
            "--mcp".to_string(),
            "--data-dir".to_string(),
            data_dir.to_string_lossy().to_string(),
        ]
    } else {
        vec!["--mcp".to_string()]
    }
}

#[cfg(windows)]
fn parse_uninstall_registry_output(output: &str, needles: &[&str]) -> Vec<PathBuf> {
    let lowered: Vec<String> = needles
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if lowered.is_empty() {
        return Vec::new();
    }
    let mut results = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed
            .strip_prefix("InstallLocation")
            .or_else(|| trimmed.strip_prefix("DisplayIcon"))
        else {
            continue;
        };
        let parts: Vec<&str> = rest.split_whitespace().collect();
        if parts.len() < 2 {
            continue;
        }
        // `reg query` format: `<Name>    REG_SZ    <Value...>`
        let value_start = rest
            .find("REG_")
            .and_then(|idx| rest[idx..].find(char::is_whitespace).map(|w| idx + w))
            .map(|idx| rest[idx..].trim());
        let Some(raw_val) = value_start else {
            continue;
        };
        let cleaned = raw_val
            .trim()
            .trim_matches('"')
            .split(',')
            .next()
            .unwrap_or("")
            .trim()
            .trim_matches('"');
        if cleaned.is_empty() {
            continue;
        }
        let cleaned_lower = cleaned.to_ascii_lowercase();
        if lowered.iter().any(|n| cleaned_lower.contains(n.as_str())) {
            let pb = PathBuf::from(cleaned);
            if !results.contains(&pb) {
                results.push(pb);
            }
        }
    }
    results
}

#[cfg(windows)]
fn discover_windows_uninstall_dirs(needles: &[&str]) -> Vec<PathBuf> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let roots = [
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall",
        r"HKLM\Software\Microsoft\Windows\CurrentVersion\Uninstall",
        r"HKLM\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
    ];
    let mut out = Vec::new();
    for root in roots {
        let Ok(output) = Command::new("reg")
            .args(["query", root, "/s"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        for p in parse_uninstall_registry_output(&text, needles) {
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// Minimal MS-SHLLINK (`LocalBasePath`) parser for reading Windows `.lnk` target paths without
/// spawning PowerShell or COM automation.
#[cfg(windows)]
fn parse_lnk_local_base_path(bytes: &[u8]) -> Option<PathBuf> {
    // ShellLinkHeader is 76 bytes; header size at [0..4] must be 0x4C.
    if bytes.len() < 76 || u32::from_le_bytes(bytes[0..4].try_into().ok()?) != 0x4C {
        return None;
    }
    let link_flags = u32::from_le_bytes(bytes[20..24].try_into().ok()?);
    let has_id_list = (link_flags & 0x01) != 0;
    let has_link_info = (link_flags & 0x02) != 0;
    if !has_link_info {
        return None;
    }
    let mut offset = 76usize;
    if has_id_list {
        let id_list_size = u16::from_le_bytes(bytes.get(offset..offset + 2)?.try_into().ok()?) as usize;
        offset = offset.checked_add(2)?.checked_add(id_list_size)?;
    }
    let link_info_size = u32::from_le_bytes(bytes.get(offset..offset + 4)?.try_into().ok()?) as usize;
    let link_info_header_size =
        u32::from_le_bytes(bytes.get(offset + 4..offset + 8)?.try_into().ok()?) as usize;
    let link_info_flags =
        u32::from_le_bytes(bytes.get(offset + 8..offset + 12)?.try_into().ok()?) as u32;
    let end = offset.checked_add(link_info_size)?.min(bytes.len());
    // Bit 0: VolumeIDAndLocalBasePath
    if (link_info_flags & 0x01) == 0 || link_info_header_size < 0x1C {
        return None;
    }
    let local_base_offset =
        u32::from_le_bytes(bytes.get(offset + 16..offset + 20)?.try_into().ok()?) as usize;
    let str_start = offset.checked_add(local_base_offset)?;
    if str_start >= end {
        return None;
    }
    let slice = &bytes[str_start..end];
    let nul = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    let text = String::from_utf8_lossy(&slice[..nul]).trim().to_string();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

#[cfg(windows)]
fn discover_start_menu_shortcut_targets(needles: &[&str]) -> Vec<PathBuf> {
    let lowered: Vec<String> = needles
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if lowered.is_empty() {
        return Vec::new();
    }
    let mut roots = Vec::new();
    if let Some(app_data) = std::env::var_os("APPDATA") {
        roots.push(
            PathBuf::from(app_data)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    if let Some(prog_data) = std::env::var_os("ProgramData") {
        roots.push(
            PathBuf::from(prog_data)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    let mut targets = Vec::new();
    fn walk_lnk(dir: &Path, depth: usize, lowered: &[String], out: &mut Vec<PathBuf>) {
        if depth == 0 || !dir.is_dir() {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                walk_lnk(&p, depth - 1, lowered, out);
            } else if p
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
            {
                let name_lower = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if lowered.iter().any(|n| name_lower.contains(n.as_str()))
                    && let Ok(bytes) = fs::read(&p)
                    && let Some(target) = parse_lnk_local_base_path(&bytes)
                    && !out.contains(&target)
                {
                    out.push(target);
                }
            }
        }
    }
    for root in roots {
        walk_lnk(&root, 3, &lowered, &mut targets);
    }
    targets
}

pub fn artcraft_app_dir_name(app_name: &str) -> &'static str {
    match app_name {
        "word" => "WordCraft",
        "grid" => "GridCraft",
        "deck" => "DeckCraft",
        "pdf" => "PdfCraft",
        "mail" => "MailCraft",
        "note" => "NoteCraft",
        "cad" => "CADCraft",
        "solid" => "SolidCraft",
        "photo" => "PhotoCraft",
        "vector" => "VectorCraft",
        "fig" => "FigCraft",
        "film" => "FilmCraft",
        "light" => "LightCraft",
        "effect" => "EffectCraft",
        "ani" => "AniCraft",
        "design" => "DesignCraft",
        "sound" => "SoundCraft",
        "texture" => "TextureCraft",
        "material" => "MaterialCraft",
        "craft-anything" => "CraftAnything",
        "stencil" => "StencilCraft",
        "loop" => "LoopCraft",
        "skylark" => "Skylark",
        "zalo" => "ctdozlite",
        "craft" | "craft-ai-mcp" => "Launcher",
        _ => "ArtCraft",
    }
}

pub fn expects_gui_sibling(app_name: &str) -> bool {
    !matches!(
        app_name.trim().to_ascii_lowercase().as_str(),
        "craft" | "craft-ai-mcp" | "skylark" | "zalo"
    )
}

pub fn resolve_gui_sibling(cli_path: &Path) -> Option<PathBuf> {
    let stem = cli_path.file_stem().and_then(|s| s.to_str())?;
    if !stem.to_ascii_lowercase().ends_with("-cli") {
        return cli_path.is_file().then(|| cli_path.to_path_buf());
    }
    let base_stem = &stem[..stem.len() - 4];
    let parent = cli_path.parent()?;
    let gui_name = match cli_path.extension().and_then(|e| e.to_str()) {
        Some(ext) if !ext.is_empty() => format!("{base_stem}.{ext}"),
        _ => base_stem.to_string(),
    };
    let candidate = parent.join(&gui_name);
    if candidate.is_file() {
        return Some(candidate);
    }
    if let Ok(entries) = fs::read_dir(parent) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file()
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case(&gui_name))
            {
                return Some(path);
            }
        }
    }
    None
}

pub fn resolve_cli_sibling(binary_path: &Path) -> PathBuf {
    let Some(stem) = binary_path.file_stem().and_then(|s| s.to_str()) else {
        return binary_path.to_path_buf();
    };
    if stem.to_ascii_lowercase().ends_with("-cli") {
        return binary_path.to_path_buf();
    }
    let Some(parent) = binary_path.parent() else {
        return binary_path.to_path_buf();
    };
    let cli_name = match binary_path.extension().and_then(|e| e.to_str()) {
        Some(ext) if !ext.is_empty() => format!("{stem}-cli.{ext}"),
        _ => format!("{stem}-cli"),
    };
    let sibling = parent.join(cli_name);
    if sibling.is_file() {
        sibling
    } else {
        binary_path.to_path_buf()
    }
}

pub fn is_artcraft_app_binary(app_name: &str, binary_path: &Path) -> bool {
    let Some(stem) = binary_path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
    else {
        return false;
    };
    if stem.contains("mock") || stem.ends_with("-test") {
        return false;
    }
    let app = app_name.to_ascii_lowercase();
    if matches!(app.as_str(), "skylark" | "zalo") {
        return false;
    }
    if app == "craft" || app == "craft-ai-mcp" {
        return stem == "craft-ai-mcp";
    }
    stem.ends_with("-cli")
        || stem == format!("{app}craft")
        || stem == format!("artcraft-{app}")
        || stem == app
}

fn has_non_empty_flag_value(args: &[String], flag: &str) -> bool {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == flag {
            if let Some(val) = iter.next()
                && !val.trim().is_empty()
                && !val.starts_with("--")
            {
                return true;
            }
        } else if let Some(val) = arg.strip_prefix(&format!("{flag}="))
            && !val.trim().is_empty()
        {
            return true;
        }
    }
    false
}

/// Ensures app-specific MCP launch invariants (for example, `fig` never receives
/// `--headless` unless both `--automation-read-root` and `--automation-write-root` are set).
pub fn sanitize_artcraft_mcp_args(app_name: &str, args: &[String]) -> Vec<String> {
    if app_name == "fig"
        && args.iter().any(|a| a == "--headless")
        && (!has_non_empty_flag_value(args, "--automation-read-root")
            || !has_non_empty_flag_value(args, "--automation-write-root"))
    {
        return args
            .iter()
            .filter(|a| a.as_str() != "--headless")
            .cloned()
            .collect();
    }
    args.to_vec()
}

fn format_mcp_root_arg(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if raw.trim().is_empty() {
        return String::new();
    }
    let normalized = dunce::canonicalize(path)
        .unwrap_or_else(|_| dunce::simplified(path).to_path_buf());
    normalized.to_string_lossy().to_string()
}

fn paths_equal_platform(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

pub fn default_artcraft_mcp_args(
    app_name: &str,
    binary_path: &Path,
    read_root: &Path,
    write_root: &Path,
) -> Vec<String> {
    if app_name == "skylark" {
        return Vec::new();
    }
    if app_name == "zalo" {
        return vec!["--mcp".to_string()];
    }
    let stem_lower = binary_path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if app_name == "craft" || app_name == "craft-ai-mcp" || stem_lower == "craft-ai-mcp" {
        return vec!["--stdio".to_string()];
    }
    if !is_artcraft_app_binary(app_name, binary_path) {
        return vec!["mcp".to_string()];
    }
    let read_str = format_mcp_root_arg(read_root);
    let write_str = format_mcp_root_arg(write_root);
    let has_roots = !read_str.trim().is_empty() && !write_str.trim().is_empty();
    match app_name {
        "word" => {
            if has_roots {
                vec![
                    "mcp".to_string(),
                    "--headless".to_string(),
                    "--automation-read-root".to_string(),
                    read_str,
                    "--automation-write-root".to_string(),
                    write_str,
                ]
            } else {
                vec!["mcp".to_string()]
            }
        }
        "cad" => {
            if has_roots {
                vec![
                    "mcp".to_string(),
                    "--fontfallback".to_string(),
                    CADCRAFT_DEFAULT_FONT_FALLBACK.to_string(),
                    "--automation-read-root".to_string(),
                    read_str,
                    "--automation-write-root".to_string(),
                    write_str,
                ]
            } else {
                vec![
                    "mcp".to_string(),
                    "--fontfallback".to_string(),
                    CADCRAFT_DEFAULT_FONT_FALLBACK.to_string(),
                ]
            }
        }
        "deck" => {
            if has_roots {
                vec![
                    "mcp".to_string(),
                    "--automation-read-root".to_string(),
                    read_str,
                    "--automation-write-root".to_string(),
                    write_str,
                ]
            } else {
                vec!["mcp".to_string()]
            }
        }
        "pdf" => {
            if has_roots {
                vec![
                    "mcp".to_string(),
                    "--headless".to_string(),
                    "--compact".to_string(),
                    "--automation-read-root".to_string(),
                    read_str,
                    "--automation-write-root".to_string(),
                    write_str,
                ]
            } else {
                vec!["mcp".to_string(), "--compact".to_string()]
            }
        }
        "fig" => {
            if has_roots {
                vec![
                    "mcp".to_string(),
                    "--headless".to_string(),
                    "--automation-read-root".to_string(),
                    read_str,
                    "--automation-write-root".to_string(),
                    write_str,
                ]
            } else {
                vec!["mcp".to_string()]
            }
        }
        // photocraft-cli supports repeatable --automation-read-root and single --automation-write-root.
        "photo" => {
            if has_roots {
                vec![
                    "mcp".to_string(),
                    "--automation-read-root".to_string(),
                    read_str,
                    "--automation-write-root".to_string(),
                    write_str,
                ]
            } else {
                vec!["mcp".to_string()]
            }
        }
        // vectorcraft-cli 0.27.0+ accepts explicit --headless alongside automation roots.
        "vector" => {
            if has_roots {
                vec![
                    "mcp".to_string(),
                    "--headless".to_string(),
                    "--automation-read-root".to_string(),
                    read_str,
                    "--automation-write-root".to_string(),
                    write_str,
                ]
            } else {
                vec!["mcp".to_string(), "--headless".to_string()]
            }
        }
        // solidcraft-cli 0.74.0+ rejects --automation-read-root / --automation-write-root (rc=1)
        // and uses repeatable --allow-path <dir> for workspace & read-dir confinement.
        "solid" => {
            let mut args = vec!["mcp".to_string()];
            if !read_str.trim().is_empty() {
                args.push("--allow-path".to_string());
                args.push(read_str.clone());
            }
            if !write_str.trim().is_empty() && !paths_equal_platform(&read_str, &write_str) {
                args.push("--allow-path".to_string());
                args.push(write_str);
            }
            args
        }
        // gridcraft-cli rejects --automation-read-root / --automation-write-root (exits 1).
        "grid" => vec!["mcp".to_string()],
        // filmcraft-cli mcp runs headless by default and rejects --headless, --compact,
        // --automation-read-root, and --automation-write-root with exit code 2.
        "film" => vec!["mcp".to_string()],
        // effectcraft-cli mcp supports --headless and repeatable --automation-read-root /
        // --automation-write-root, but rejects --compact with exit code 2.
        "effect" => {
            if has_roots {
                vec![
                    "mcp".to_string(),
                    "--headless".to_string(),
                    "--automation-read-root".to_string(),
                    read_str,
                    "--automation-write-root".to_string(),
                    write_str,
                ]
            } else {
                vec!["mcp".to_string(), "--headless".to_string()]
            }
        }
        _ => {
            if has_roots && probe_mcp_supports_automation_roots(binary_path) {
                vec![
                    "mcp".to_string(),
                    "--automation-read-root".to_string(),
                    read_str,
                    "--automation-write-root".to_string(),
                    write_str,
                ]
            } else {
                vec!["mcp".to_string()]
            }
        }
    }
}

/// Variant of `default_artcraft_mcp_args` that also forwards additional `read_roots`
/// for apps supporting repeatable `--automation-read-root` or `--allow-path`.
pub fn default_artcraft_mcp_args_with_roots(
    app_name: &str,
    binary_path: &Path,
    read_roots: &[PathBuf],
    write_root: &Path,
) -> Vec<String> {
    let valid_reads: Vec<&PathBuf> = read_roots
        .iter()
        .filter(|p| !p.to_string_lossy().trim().is_empty())
        .collect();
    let primary_read = valid_reads
        .first()
        .map(|p| p.as_path())
        .unwrap_or(write_root);
    let mut args = default_artcraft_mcp_args(app_name, binary_path, primary_read, write_root);
    if args.iter().any(|a| a == "--allow-path") && valid_reads.len() > 1 {
        let mut existing: Vec<String> = args
            .windows(2)
            .filter_map(|w| (w[0] == "--allow-path").then(|| w[1].clone()))
            .collect();
        for dir in &valid_reads[1..] {
            let dir_str = format_mcp_root_arg(dir);
            if dir_str.trim().is_empty()
                || existing.iter().any(|e| paths_equal_platform(e, &dir_str))
            {
                continue;
            }
            existing.push(dir_str.clone());
            args.push("--allow-path".to_string());
            args.push(dir_str);
        }
    } else if args.iter().any(|a| a == "--automation-read-root") && valid_reads.len() > 1 {
        let mut existing: Vec<String> = args
            .windows(2)
            .filter_map(|w| (w[0] == "--automation-read-root").then(|| w[1].clone()))
            .collect();
        let mut extra = Vec::new();
        for dir in &valid_reads[1..] {
            let dir_str = format_mcp_root_arg(dir);
            if dir_str.trim().is_empty()
                || existing.iter().any(|e| paths_equal_platform(e, &dir_str))
            {
                continue;
            }
            existing.push(dir_str.clone());
            extra.push("--automation-read-root".to_string());
            extra.push(dir_str);
        }
        if !extra.is_empty() {
            if let Some(pos) = args.iter().position(|a| a == "--automation-write-root") {
                args.splice(pos..pos, extra);
            } else {
                args.extend(extra);
            }
        }
    }
    sanitize_artcraft_mcp_args(app_name, &args)
}

/// MCP launch arguments for attaching `cadcraft-cli mcp` to a live CADCraft GUI window
/// listening on `127.0.0.1:<control_port>`.
pub fn cadcraft_live_gui_mcp_args(control_port: u16) -> Vec<String> {
    vec![
        "mcp".to_string(),
        "--connect".to_string(),
        format!("127.0.0.1:{control_port}"),
        "--lazy".to_string(),
        "--fontfallback".to_string(),
        CADCRAFT_DEFAULT_FONT_FALLBACK.to_string(),
    ]
}

/// GUI launch arguments for `cadcraft.exe` (optionally exposing `--control <port>`).
pub fn cadcraft_gui_launch_args(control_port: Option<u16>) -> Vec<String> {
    match control_port {
        Some(port) => vec!["--control".to_string(), port.to_string()],
        None => Vec::new(),
    }
}

pub fn probe_binary_version(binary_path: &Path) -> Option<String> {
    let out = run_probe_command(binary_path, &["--version"], PROBE_TIMEOUT)?;
    if !out.success {
        return None;
    }
    extract_version_token(&out.combined_output)
}

pub fn probe_mcp_supports_automation_roots(binary_path: &Path) -> bool {
    if !binary_path.is_file() {
        return false;
    }
    let Some(out) = run_probe_command(binary_path, &["mcp", "--help"], PROBE_TIMEOUT) else {
        return false;
    };
    out.combined_output.contains("--automation-read-root")
        && out.combined_output.contains("--automation-write-root")
}

pub fn probe_binary_health(binary_path: &Path) -> BinaryHealth {
    if !binary_path.is_file() {
        return BinaryHealth {
            path: binary_path.to_path_buf(),
            exists: false,
            healthy: false,
            version: None,
            supports_automation_roots: false,
            detail: "binary does not exist".to_string(),
        };
    }
    let version = probe_binary_version(binary_path);
    let help = run_probe_command(binary_path, &["mcp", "--help"], PROBE_TIMEOUT);
    let supports_automation_roots = help
        .as_ref()
        .is_some_and(|h| h.combined_output.contains("--automation-read-root"));
    let healthy = version.is_some() || help.as_ref().is_some_and(|h| h.success);
    let detail = if healthy {
        version
            .as_ref()
            .map(|v| format!("ok (version {v})"))
            .unwrap_or_else(|| "ok".to_string())
    } else {
        "failed --version and `mcp --help` probe".to_string()
    };
    BinaryHealth {
        path: binary_path.to_path_buf(),
        exists: true,
        healthy,
        version,
        supports_automation_roots,
        detail,
    }
}

struct ProbeOutput {
    success: bool,
    combined_output: String,
}

fn drain_pipe_capped<R: Read>(mut reader: R, cap: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if out.len() < cap {
                    let take = (cap - out.len()).min(n);
                    out.extend_from_slice(&buf[..take]);
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    out
}

fn run_probe_command(binary_path: &Path, args: &[&str], timeout: Duration) -> Option<ProbeOutput> {
    if !binary_path.is_file() {
        return None;
    }
    let mut cmd = Command::new(binary_path);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().ok()?;
    const MAX_PROBE_PIPE_BYTES: usize = 2 * 1024 * 1024;
    let stdout_handle = child
        .stdout
        .take()
        .map(|out| std::thread::spawn(move || drain_pipe_capped(out, MAX_PROBE_PIPE_BYTES)));
    let stderr_handle = child
        .stderr
        .take()
        .map(|err| std::thread::spawn(move || drain_pipe_capped(err, MAX_PROBE_PIPE_BYTES)));
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let stdout_bytes = stdout_handle
                    .and_then(|h| h.join().ok())
                    .unwrap_or_default();
                let stderr_bytes = stderr_handle
                    .and_then(|h| h.join().ok())
                    .unwrap_or_default();
                let mut combined = String::from_utf8_lossy(&stdout_bytes).to_string();
                if !stderr_bytes.is_empty() {
                    if !combined.is_empty() {
                        combined.push('\n');
                    }
                    combined.push_str(&String::from_utf8_lossy(&stderr_bytes));
                }
                return Some(ProbeOutput {
                    success: status.success(),
                    combined_output: combined,
                });
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn extract_version_token(raw: &str) -> Option<String> {
    for tok in raw.split_whitespace() {
        let trimmed = tok.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '-');
        let stripped = trimmed.strip_prefix('v').unwrap_or(trimmed);
        if stripped.split('.').count() >= 2
            && stripped.chars().next().is_some_and(|c| c.is_ascii_digit())
        {
            return Some(stripped.to_string());
        }
    }
    None
}

fn parse_semver_tuple(name: &str) -> Option<(u64, u64, u64, String)> {
    let trimmed = name.trim().strip_prefix('v').unwrap_or(name.trim());
    let without_build = trimmed.split('+').next().unwrap_or(trimmed);
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) => (c, p.to_string()),
        None => (without_build, String::new()),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    Some((major, minor, patch, pre))
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => return Ordering::Equal,
        // Stable release (empty prerelease) beats any prerelease
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        (false, false) => {}
    }
    let mut a_parts = a.split('.');
    let mut b_parts = b.split('.');
    loop {
        match (a_parts.next(), b_parts.next()) {
            (None, None) => return Ordering::Equal,
            (Some(_), None) => return Ordering::Greater,
            (None, Some(_)) => return Ordering::Less,
            (Some(ap), Some(bp)) => {
                let ord = match (ap.parse::<u64>(), bp.parse::<u64>()) {
                    (Ok(an), Ok(bn)) => an.cmp(&bn),
                    // SemVer 2.0.0 §11.4.3: numeric identifiers have lower precedence than non-numeric
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => ap.cmp(bp),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

fn compare_version_dirs_desc(a: &Path, b: &Path) -> Ordering {
    let a_name = a.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let b_name = b.file_name().and_then(|n| n.to_str()).unwrap_or("");
    match (parse_semver_tuple(a_name), parse_semver_tuple(b_name)) {
        (Some((amaj, amin, apatch, apre)), Some((bmaj, bmin, bpatch, bpre))) => {
            (bmaj, bmin, bpatch)
                .cmp(&(amaj, amin, apatch))
                .then_with(|| compare_prerelease(&bpre, &apre))
        }
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => b.cmp(a),
    }
}

fn candidate_binary_names(app_name: &str) -> (Vec<String>, Vec<String>) {
    if app_name == "craft" || app_name == "craft-ai-mcp" {
        let bin = if cfg!(windows) {
            "craft-ai-mcp.exe".to_string()
        } else {
            "craft-ai-mcp".to_string()
        };
        return (vec![bin], Vec::new());
    }
    if app_name == "skylark" {
        let fb = if cfg!(windows) {
            vec![
                "Skylark.exe".to_string(),
                "skylark.exe".to_string(),
                "arke.exe".to_string(),
            ]
        } else {
            vec!["skylark".to_string(), "arke".to_string()]
        };
        return (Vec::new(), fb);
    }
    if app_name == "zalo" {
        let cli = if cfg!(windows) {
            vec!["ctdozlite.exe".to_string()]
        } else {
            vec!["ctdozlite".to_string()]
        };
        return (cli, Vec::new());
    }
    let craft_stem = if app_name.contains("craft") {
        app_name.to_string()
    } else {
        format!("{app_name}craft")
    };
    let cli_stems = [
        format!("{craft_stem}-cli"),
        format!("{app_name}-cli"),
        format!("artcraft-{app_name}-cli"),
    ];
    let fallback_stems = [craft_stem, format!("artcraft-{app_name}")];
    let format_names = |stems: &[String]| -> Vec<String> {
        stems
            .iter()
            .map(|stem| {
                if cfg!(windows) {
                    format!("{stem}.exe")
                } else {
                    stem.clone()
                }
            })
            .collect()
    };
    (format_names(&cli_stems), format_names(&fallback_stems))
}

pub fn current_os_key() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}

pub fn current_arch_key() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        std::env::consts::ARCH
    }
}

fn default_cli_binary_name(app_name: &str, asset_stem: Option<&str>) -> String {
    let stem = asset_stem
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if app_name.contains("craft") {
                app_name.to_ascii_lowercase()
            } else {
                format!("{}craft", app_name.to_ascii_lowercase())
            }
        });
    if cfg!(windows) {
        format!("{stem}-cli.exe")
    } else {
        format!("{stem}-cli")
    }
}

fn strip_version_prefix(s: &str) -> &str {
    let s = s.trim();
    if let Some(rest) = s.strip_prefix('v').or_else(|| s.strip_prefix('V'))
        && rest.chars().next().is_some_and(|c| c.is_ascii_digit())
    {
        return rest;
    }
    if let Some((_, rest)) = s.split_once("-v").or_else(|| s.split_once("-V"))
        && rest.chars().next().is_some_and(|c| c.is_ascii_digit())
    {
        return rest;
    }
    s
}

fn normalize_version_tag(app: &str, stem: &str, tag: &str) -> String {
    let t = tag.trim();
    for prefix in [
        format!("{stem}-v"),
        format!("{stem}-V"),
        format!("{stem}-"),
        format!("{app}-v"),
        format!("{app}-V"),
        format!("{app}-"),
    ] {
        if let Some(rest) = t.strip_prefix(&prefix) {
            return rest.trim_start_matches(['v', 'V']).to_string();
        }
    }
    strip_version_prefix(t).to_string()
}

pub fn is_newer_version(installed: &str, latest: &str) -> bool {
    let Some((lmaj, lmin, lpatch, lpre)) = parse_semver_tuple(strip_version_prefix(latest)) else {
        return false;
    };
    let installed_trimmed = installed.trim();
    if installed_trimmed.eq_ignore_ascii_case("local") {
        return true;
    }
    let Some((imaj, imin, ipatch, ipre)) = parse_semver_tuple(strip_version_prefix(installed_trimmed))
    else {
        return true;
    };
    match (lmaj, lmin, lpatch).cmp(&(imaj, imin, ipatch)) {
        Ordering::Greater => true,
        Ordering::Less => false,
        Ordering::Equal => compare_prerelease(&lpre, &ipre) == Ordering::Greater,
    }
}

fn is_cli_only_asset_name(name_lower: &str) -> bool {
    name_lower.contains("-cli-")
        || name_lower.contains("-cli.")
        || name_lower.contains("_cli_")
        || name_lower.contains("_cli.")
}

pub fn select_best_asset(
    stem: &str,
    filenames: &[String],
    os: &str,
    arch: &str,
) -> Option<String> {
    select_best_asset_inner(stem, filenames, os, arch, true)
}

pub fn select_best_full_app_asset(
    stem: &str,
    filenames: &[String],
    os: &str,
    arch: &str,
) -> Option<String> {
    select_best_asset_inner(stem, filenames, os, arch, false)
}

fn select_best_asset_inner(
    stem: &str,
    filenames: &[String],
    os: &str,
    arch: &str,
    allow_cli_only: bool,
) -> Option<String> {
    let stem_lower = stem.trim().to_ascii_lowercase();
    let os_lower = os.trim().to_ascii_lowercase();
    let arch_lower = arch.trim().to_ascii_lowercase();

    let is_excluded = |name_lower: &str| -> bool {
        let rest = name_lower
            .strip_prefix(&stem_lower)
            .unwrap_or(name_lower);
        let bad_ext = [
            ".asc",
            ".sig",
            ".zsync",
            ".sha256",
            ".sha512",
            ".msi",
            ".dmg",
            ".deb",
            ".rpm",
            ".flatpak",
            ".appimage",
            ".pkg.tar.zst",
            ".snap",
            ".oci-manifest.json",
        ];
        if bad_ext.iter().any(|ext| name_lower.ends_with(ext)) {
            return true;
        }
        let bad_tokens = ["symbols", "pdb", "policy", "server", "web", "setup"];
        bad_tokens.iter().any(|tok| {
            rest.contains(&format!("-{tok}-"))
                || rest.contains(&format!("-{tok}."))
                || rest.contains(&format!(".{tok}."))
                || rest.contains(&format!("_{tok}_"))
                || rest.contains(&format!("_{tok}."))
                || rest.starts_with(&format!("{tok}-"))
                || rest.ends_with(&format!("-{tok}"))
        })
    };

    let matches_stem = |name_lower: &str| -> bool {
        if stem_lower.is_empty() {
            return true;
        }
        let Some(after) = name_lower.strip_prefix(&stem_lower) else {
            return false;
        };
        after.is_empty()
            || after.starts_with('-')
            || after.starts_with('_')
            || after.starts_with('.')
    };

    let mut candidates: Vec<(&str, String)> = filenames
        .iter()
        .filter_map(|orig| {
            let lower = orig.to_ascii_lowercase();
            if !matches_stem(&lower) || is_excluded(&lower) {
                return None;
            }
            if !allow_cli_only && is_cli_only_asset_name(&lower) {
                return None;
            }
            Some((orig.as_str(), lower))
        })
        .collect();
    if candidates.is_empty() {
        return None;
    }

    // Prefer deterministic order: versioned names before unversioned if equal rank.
    candidates.sort_by(|a, b| a.1.cmp(&b.1));

    let is_arm = matches!(arch_lower.as_str(), "aarch64" | "arm64");

    match os_lower.as_str() {
        "windows" => {
            let arch_groups: Vec<&[&str]> = if is_arm {
                vec![&["arm64", "aarch64"], &["x64", "x86_64"]]
            } else {
                vec![&["x64", "x86_64"]]
            };
            for arch_toks in arch_groups {
                let has_arch = |l: &str| arch_toks.iter().any(|t| l.contains(t));
                // Tier 1: full portable app zip (non-CLI)
                if let Some((orig, _)) = candidates.iter().find(|(_, l)| {
                    !is_cli_only_asset_name(l)
                        && l.contains("windows")
                        && has_arch(l)
                        && l.ends_with(".zip")
                        && l.contains("portable")
                }) {
                    return Some((*orig).to_string());
                }
                // Tier 2: full non-CLI app zip (e.g. nightly or standard full-suite zip)
                if let Some((orig, _)) = candidates.iter().find(|(_, l)| {
                    !is_cli_only_asset_name(l)
                        && l.contains("windows")
                        && has_arch(l)
                        && l.ends_with(".zip")
                }) {
                    return Some((*orig).to_string());
                }
                // Tier 3: CLI-only zip fallback (only when allow_cli_only)
                if allow_cli_only
                    && let Some((orig, _)) = candidates.iter().find(|(_, l)| {
                        is_cli_only_asset_name(l)
                            && l.contains("windows")
                            && has_arch(l)
                            && l.ends_with(".zip")
                    })
                {
                    return Some((*orig).to_string());
                }
                // Tier 4: full standalone portable .exe
                if let Some((orig, _)) = candidates.iter().find(|(_, l)| {
                    !is_cli_only_asset_name(l)
                        && l.contains("windows")
                        && has_arch(l)
                        && l.ends_with(".exe")
                }) {
                    return Some((*orig).to_string());
                }
                // Tier 5: any matching .exe (only when allow_cli_only)
                if allow_cli_only
                    && let Some((orig, _)) = candidates.iter().find(|(_, l)| {
                        l.contains("windows") && has_arch(l) && l.ends_with(".exe")
                    })
                {
                    return Some((*orig).to_string());
                }
            }
            None
        }
        "macos" | "darwin" => {
            let arch_toks: &[&str] = if is_arm {
                &["aarch64", "arm64"]
            } else {
                &["x86_64", "x64"]
            };
            let has_arch = |l: &str| arch_toks.iter().any(|t| l.contains(t));
            // Tier 1: full non-CLI *-macos-universal.zip
            if let Some((orig, _)) = candidates.iter().find(|(_, l)| {
                !is_cli_only_asset_name(l) && l.ends_with("-macos-universal.zip")
            }) {
                return Some((*orig).to_string());
            }
            // Tier 2: full non-CLI *-macos-{arch}*.zip
            if let Some((orig, _)) = candidates.iter().find(|(_, l)| {
                !is_cli_only_asset_name(l)
                    && l.contains("macos")
                    && has_arch(l)
                    && l.ends_with(".zip")
            }) {
                return Some((*orig).to_string());
            }
            // Tier 3: *-cli-*-macos-universal.zip (when allow_cli_only)
            if allow_cli_only
                && let Some((orig, _)) = candidates.iter().find(|(_, l)| {
                    is_cli_only_asset_name(l) && l.ends_with("-macos-universal.zip")
                })
            {
                return Some((*orig).to_string());
            }
            // Tier 4: *-cli-*-macos-{arch}.zip (when allow_cli_only)
            if allow_cli_only
                && let Some((orig, _)) = candidates.iter().find(|(_, l)| {
                    is_cli_only_asset_name(l)
                        && l.contains("macos")
                        && has_arch(l)
                        && l.ends_with(".zip")
                })
            {
                return Some((*orig).to_string());
            }
            None
        }
        "linux" => {
            let arch_toks: &[&str] = if is_arm {
                &["aarch64", "arm64"]
            } else {
                &["x86_64", "amd64", "x64"]
            };
            let has_arch = |l: &str| arch_toks.iter().any(|t| l.contains(t));
            let is_tarball = |l: &str| l.ends_with(".tar.gz") || l.ends_with(".tgz");
            // Tier 1: *-linux-{arch}.tar.gz (non-cli, prefer non-legacy over legacy)
            if let Some((orig, _)) = candidates.iter().find(|(_, l)| {
                !is_cli_only_asset_name(l)
                    && !l.contains("legacy")
                    && l.contains("linux")
                    && has_arch(l)
                    && is_tarball(l)
            }) {
                return Some((*orig).to_string());
            }
            if let Some((orig, _)) = candidates.iter().find(|(_, l)| {
                !is_cli_only_asset_name(l)
                    && l.contains("linux")
                    && has_arch(l)
                    && is_tarball(l)
            }) {
                return Some((*orig).to_string());
            }
            // Tier 2: *-cli-*-linux-{arch}.tar.gz (only when allow_cli_only)
            if allow_cli_only
                && let Some((orig, _)) = candidates.iter().find(|(_, l)| {
                    is_cli_only_asset_name(l)
                        && l.contains("linux")
                        && has_arch(l)
                        && is_tarball(l)
                })
            {
                return Some((*orig).to_string());
            }
            None
        }
        _ => None,
    }
}

pub async fn resolve_latest_release(entry: &AppManifestEntry) -> Result<ResolvedRelease> {
    let stem = entry
        .asset_stem
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if entry.app.contains("craft") {
                entry.app.clone()
            } else {
                format!("{}craft", entry.app)
            }
        });
    let os_key = current_os_key();
    let arch_key = current_arch_key();
    let binary_name = entry
        .targets
        .get(os_key)
        .and_then(|t| t.binary_name.clone())
        .unwrap_or_else(|| default_cli_binary_name(&entry.app, Some(&stem)));

    let mut repos: Vec<(&str, &str)> = Vec::new();
    if let Some(fork) = entry.repo.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        repos.push((fork, "fork"));
    }
    if let Some(upstream) = entry
        .upstream_repo
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !repos.iter().any(|(r, _)| *r == upstream) {
            repos.push((upstream, "upstream"));
        }
    }

    let client = shared_http_client()?;

    let mut errors: Vec<String> = Vec::new();

    for (repo, source_kind) in repos {
        match resolve_repo_quota_free(client, repo, source_kind, entry, &stem, os_key, arch_key, &binary_name, true).await {
            Ok(Some(resolved)) => return Ok(resolved),
            Ok(None) => {
                // Fork/upstream has no releases at all (skip API call to preserve quota)
                continue;
            }
            Err(err) => {
                errors.push(format!("{repo} primary: {err}"));
                match resolve_repo_github_api(client, repo, source_kind, entry, &stem, os_key, arch_key, &binary_name, true).await {
                    Ok(Some(resolved)) => return Ok(resolved),
                    Ok(None) => {}
                    Err(api_err) => errors.push(format!("{repo} api: {api_err}")),
                }
            }
        }
    }

    // Final fallback: manifest entry targets
    if let Some(artifact) = entry.targets.get(os_key) {
        let asset_name = artifact
            .url
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(&binary_name)
            .to_string();
        let sha = artifact.sha256.trim().to_ascii_lowercase();
        let fallback_repo = entry
            .repo
            .clone()
            .or_else(|| entry.upstream_repo.clone())
            .unwrap_or_default();
        return Ok(ResolvedRelease {
            app: entry.app.clone(),
            version: entry.version.clone(),
            tag: format!("v{}", entry.version.trim_start_matches('v')),
            repo: fallback_repo,
            source_kind: "manifest".to_string(),
            asset_name,
            download_url: artifact.url.clone(),
            sha256: (!sha.is_empty()).then_some(sha),
            binary_name,
        });
    }

    Err(InstallerError::ResolveFailed {
        app: entry.app.clone(),
        reason: if errors.is_empty() {
            format!("no release or target found for OS `{os_key}`")
        } else {
            errors.join("; ")
        },
    })
}

async fn fetch_sha256sums_candidates(
    client: &reqwest::Client,
    base_url: &str,
    timeout: Duration,
) -> std::result::Result<Vec<(String, String)>, String> {
    let base = base_url.trim_end_matches('/');
    let mut last_err = String::new();
    for candidate in ["SHA256SUMS.txt", "SHA256SUMS", "sha256sums.txt"] {
        let sums_url = format!("{base}/{candidate}");
        match client
            .get(&sums_url)
            .timeout(timeout)
            .header(reqwest::header::USER_AGENT, "Enterprise-AI-Agent")
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                match resp.text().await {
                    Ok(txt) => {
                        let pairs = parse_sha256sums_pairs(&txt);
                        if !pairs.is_empty() {
                            return Ok(pairs);
                        }
                        last_err = format!("{candidate} contained no valid entries");
                    }
                    Err(e) => {
                        last_err = format!("read {candidate} failed: {e}");
                    }
                }
            }
            Ok(resp) => {
                last_err = format!("{candidate} HTTP {}", resp.status());
            }
            Err(e) => {
                last_err = format!("GET {candidate} failed: {e}");
            }
        }
    }
    Err(last_err)
}

#[allow(clippy::too_many_arguments)]
async fn resolve_repo_quota_free(
    client: &reqwest::Client,
    repo: &str,
    source_kind: &str,
    entry: &AppManifestEntry,
    stem: &str,
    os_key: &str,
    arch_key: &str,
    binary_name: &str,
    allow_cli_only: bool,
) -> std::result::Result<Option<ResolvedRelease>, String> {
    let latest_url = format!("https://github.com/{repo}/releases/latest");
    let resp = client
        .get(&latest_url)
        .timeout(RESOLVE_TIMEOUT)
        .header(reqwest::header::USER_AGENT, "Enterprise-AI-Agent")
        .send()
        .await
        .map_err(|e| format!("GET releases/latest failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("releases/latest HTTP {}", resp.status()));
    }
    let final_path = resp.url().path().to_string();
    let tag = match final_path.rsplit_once("/releases/tag/") {
        Some((_, t)) if !t.trim_end_matches('/').is_empty() => {
            t.trim_end_matches('/').to_string()
        }
        _ => {
            // Check whether /releases page lists any tag (e.g. prerelease-only repo).
            let body = resp.text().await.unwrap_or_default();
            if body.contains("/releases/tag/") {
                return Err("no stable /releases/latest tag (prerelease candidate)".to_string());
            }
            return Ok(None);
        }
    };

    let download_base = format!("https://github.com/{repo}/releases/download/{tag}");
    let pairs = fetch_sha256sums_candidates(client, &download_base, RESOLVE_TIMEOUT).await?;
    let filenames: Vec<String> = pairs.iter().map(|(_, f)| f.clone()).collect();
    let Some(asset_name) =
        select_best_asset_inner(stem, &filenames, os_key, arch_key, allow_cli_only)
    else {
        return Err(format!("no matching asset for {os_key}/{arch_key}"));
    };
    let sha256 = pairs
        .iter()
        .find(|(_, f)| f == &asset_name)
        .map(|(h, _)| h.clone());

    Ok(Some(ResolvedRelease {
        app: entry.app.clone(),
        version: normalize_version_tag(&entry.app, stem, &tag),
        tag: tag.clone(),
        repo: repo.to_string(),
        source_kind: source_kind.to_string(),
        download_url: format!("https://github.com/{repo}/releases/download/{tag}/{asset_name}"),
        asset_name,
        sha256,
        binary_name: binary_name.to_string(),
    }))
}

#[derive(Deserialize)]
struct GhReleaseItem {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhReleaseAsset>,
}

#[derive(Deserialize)]
struct GhReleaseAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

#[allow(clippy::too_many_arguments)]
async fn resolve_repo_github_api(
    client: &reqwest::Client,
    repo: &str,
    source_kind: &str,
    entry: &AppManifestEntry,
    stem: &str,
    os_key: &str,
    arch_key: &str,
    binary_name: &str,
    allow_cli_only: bool,
) -> std::result::Result<Option<ResolvedRelease>, String> {
    let api_url = format!("https://api.github.com/repos/{repo}/releases?per_page=25");
    let mut req = client
        .get(&api_url)
        .timeout(RESOLVE_TIMEOUT)
        .header(reqwest::header::USER_AGENT, "Enterprise-AI-Agent")
        .header(reqwest::header::ACCEPT, "application/vnd.github+json");
    if let Ok(token) = std::env::var("GITHUB_TOKEN")
        && !token.trim().is_empty()
    {
        req = req.bearer_auth(token.trim());
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("GitHub API request failed: {e}"))?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(format!("GitHub API HTTP {}", resp.status()));
    }
    let mut releases: Vec<GhReleaseItem> = resp
        .json()
        .await
        .map_err(|e| format!("GitHub API JSON parse failed: {e}"))?;
    releases.sort_by_key(|r| r.prerelease);
    for rel in releases {
        if rel.draft || rel.assets.is_empty() {
            continue;
        }
        let names: Vec<String> = rel.assets.iter().map(|a| a.name.clone()).collect();
        let Some(asset_name) =
            select_best_asset_inner(stem, &names, os_key, arch_key, allow_cli_only)
        else {
            continue;
        };
        let Some(asset) = rel.assets.iter().find(|a| a.name == asset_name) else {
            continue;
        };
        let mut sha256 = asset
            .digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| is_sha256_hex(h));

        if sha256.is_none()
            && let Some(sums_asset) = rel.assets.iter().find(|a| {
                a.name.eq_ignore_ascii_case("SHA256SUMS.txt")
                    || a.name.eq_ignore_ascii_case("SHA256SUMS")
            })
            && let Ok(r) = client
                .get(&sums_asset.browser_download_url)
                .timeout(RESOLVE_TIMEOUT)
                .header(reqwest::header::USER_AGENT, "Enterprise-AI-Agent")
                .send()
                .await
            && r.status().is_success()
            && let Ok(txt) = r.text().await
        {
            sha256 = parse_sha256_sidecar(&txt, &[&asset.name]);
        }

        return Ok(Some(ResolvedRelease {
            app: entry.app.clone(),
            version: normalize_version_tag(&entry.app, stem, &rel.tag_name),
            tag: rel.tag_name,
            repo: repo.to_string(),
            source_kind: source_kind.to_string(),
            asset_name: asset.name.clone(),
            download_url: asset.browser_download_url.clone(),
            sha256,
            binary_name: binary_name.to_string(),
        }));
    }
    Ok(None)
}

struct RegistryLockGuard {
    lock_file: fs::File,
}

impl Drop for RegistryLockGuard {
    fn drop(&mut self) {
        if let Err(err) = self.lock_file.unlock() {
            tracing::warn!("failed to unlock registry lock file: {err}");
        }
    }
}

fn acquire_registry_lock(apps_dir: &Path) -> Result<RegistryLockGuard> {
    fs::create_dir_all(apps_dir)?;
    let lock_path = apps_dir.join("installed.json.lock");
    let lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    let deadline = Instant::now() + REGISTRY_LOCK_TIMEOUT;
    loop {
        match lock_file.try_lock() {
            Ok(()) => {
                return Ok(RegistryLockGuard { lock_file });
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Err(InstallerError::Io(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!("timed out waiting for registry lock {}", lock_path.display()),
                    )));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(std::fs::TryLockError::Error(err)) => return Err(err.into()),
        }
    }
}

struct TempDownloadGuard {
    path: PathBuf,
}

impl TempDownloadGuard {
    fn new_in(parent: &Path) -> Result<Self> {
        fs::create_dir_all(parent)?;
        let seq = STAGING_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = parent.join(format!(".download-{}-{ts}-{seq}.tmp", std::process::id()));
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDownloadGuard {
    fn drop(&mut self) {
        if self.path.exists()
            && let Err(err) = fs::remove_file(&self.path)
        {
            tracing::warn!(
                "failed to clean up temp download {}: {err}",
                self.path.display()
            );
        }
    }
}

fn resolve_file_url_path(url: &str) -> Result<PathBuf> {
    let rest = url
        .strip_prefix("file://")
        .ok_or_else(|| InstallerError::InvalidFileUrl(url.to_string()))?;
    let decoded = percent_decode(rest);
    let path_str = if cfg!(windows) {
        let trimmed = decoded.trim_start_matches('/');
        if trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':' {
            trimmed.to_string()
        } else {
            decoded
        }
    } else {
        decoded
    };
    let p = PathBuf::from(path_str);
    if !p.exists() {
        return Err(InstallerError::InvalidFileUrl(url.to_string()));
    }
    Ok(p)
}

async fn stream_url_to_file_and_hash(url: &str, dest_path: &Path, timeout: Duration) -> Result<String> {
    if url.starts_with("file://") {
        let src_path = resolve_file_url_path(url)?;
        let dest = dest_path.to_path_buf();
        return tokio::task::spawn_blocking(move || -> Result<String> {
            let mut src = BufReader::with_capacity(64 * 1024, fs::File::open(&src_path)?);
            let mut dst = BufWriter::with_capacity(64 * 1024, fs::File::create(&dest)?);
            let mut hasher = Sha256::new();
            let mut buf = [0u8; 64 * 1024];
            loop {
                let n = src.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                dst.write_all(&buf[..n])?;
            }
            dst.flush()?;
            let digest = hasher.finalize();
            Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
        })
        .await
        .map_err(|e| InstallerError::Archive(format!("file stream join error: {e}")))?;
    }

    let client = shared_http_client()?;
    let mut resp = client
        .get(url)
        .timeout(timeout)
        .send()
        .await?
        .error_for_status()?;
    let mut out = BufWriter::with_capacity(64 * 1024, fs::File::create(dest_path)?);
    let mut hasher = Sha256::new();
    while let Some(chunk) = resp.chunk().await? {
        hasher.update(&chunk);
        out.write_all(&chunk)?;
    }
    out.flush()?;
    let digest = hasher.finalize();
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

async fn download_to_temp_and_verify(
    entry: &AppManifestEntry,
    resolved: &ResolvedRelease,
    checksum_policy: ChecksumPolicy,
    parent_dir: &Path,
) -> Result<(TempDownloadGuard, String)> {
    // Resolve expected SHA-256 (manifest/resolved digest or sidecar) before downloading
    // so missing checksums fail immediately under RequireSha256 without fetching large archives.
    let expected_sha = match resolved
        .sha256
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
    {
        Some(sha) => Some(sha),
        None => {
            fetch_sidecar_sha256(
                &resolved.download_url,
                &[&resolved.asset_name, &resolved.binary_name],
            )
            .await
        }
    };

    if expected_sha.is_none() && checksum_policy == ChecksumPolicy::RequireSha256 {
        return Err(InstallerError::MissingChecksum {
            app: entry.app.clone(),
            url: resolved.download_url.clone(),
        });
    }

    let guard = TempDownloadGuard::new_in(parent_dir)?;
    let actual_sha =
        stream_url_to_file_and_hash(&resolved.download_url, guard.path(), DOWNLOAD_TIMEOUT).await?;

    if let Some(exp) = expected_sha
        && actual_sha != exp
    {
        return Err(InstallerError::ChecksumMismatch {
            expected: exp,
            actual: actual_sha,
        });
    }

    Ok((guard, actual_sha))
}

fn extract_release_file_to_staging(
    resolved: &ResolvedRelease,
    archive_path: &Path,
    staging_dir: &Path,
) -> Result<()> {
    let mut file = fs::File::open(archive_path)?;
    let mut magic = [0u8; 8];
    let n = file.read(&mut magic)?;
    file.seek(SeekFrom::Start(0))?;
    match detect_archive_kind(&resolved.asset_name, &resolved.download_url, &magic[..n]) {
        ArchiveKind::Zip => {
            extract_zip_reader_to_dir(file, staging_dir, MAX_EXTRACTED_ARCHIVE_BYTES)?
        }
        ArchiveKind::TarGz => extract_tar_gz_reader_to_dir(
            BufReader::new(file),
            staging_dir,
            MAX_EXTRACTED_ARCHIVE_BYTES,
        )?,
        ArchiveKind::RawBinary => {
            let raw_bin = staging_dir.join(&resolved.binary_name);
            if let Some(parent) = raw_bin.parent() {
                fs::create_dir_all(parent)?;
            }
            drop(file);
            if let Err(rename_err) = fs::rename(archive_path, &raw_bin) {
                tracing::debug!(
                    "raw binary rename {} -> {} failed ({rename_err}); falling back to copy",
                    archive_path.display(),
                    raw_bin.display()
                );
                fs::copy(archive_path, &raw_bin)?;
            }
        }
    }
    flatten_single_top_dir(staging_dir)?;
    Ok(())
}

async fn resolve_companion_full_app_release(
    entry: &AppManifestEntry,
    primary: &ResolvedRelease,
) -> Option<ResolvedRelease> {
    let stem = entry
        .asset_stem
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if entry.app.contains("craft") {
                entry.app.clone()
            } else {
                format!("{}craft", entry.app)
            }
        });
    let os_key = current_os_key();
    let arch_key = current_arch_key();
    let binary_name = entry
        .targets
        .get(os_key)
        .and_then(|t| t.binary_name.clone())
        .unwrap_or_else(|| default_cli_binary_name(&entry.app, Some(&stem)));

    if let Some(upstream) = entry
        .upstream_repo
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != primary.repo)
        && let Ok(client) = shared_http_client()
    {
        match resolve_repo_quota_free(
            client,
            upstream,
            "upstream",
            entry,
            &stem,
            os_key,
            arch_key,
            &binary_name,
            false,
        )
        .await
        {
            Ok(Some(resolved)) => return Some(resolved),
            Ok(None) => {}
            Err(_) => {
                if let Ok(Some(resolved)) = resolve_repo_github_api(
                    &client,
                    upstream,
                    "upstream",
                    entry,
                    &stem,
                    os_key,
                    arch_key,
                    &binary_name,
                    false,
                )
                .await
                {
                    return Some(resolved);
                }
            }
        }
    }

    if let Some(artifact) = entry.targets.get(os_key)
        && artifact.url != primary.download_url
    {
        let asset_name = artifact
            .url
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(&binary_name)
            .to_string();
        if !is_cli_only_asset_name(&asset_name.to_ascii_lowercase()) {
            let sha = artifact.sha256.trim().to_ascii_lowercase();
            let fallback_repo = entry
                .upstream_repo
                .clone()
                .or_else(|| entry.repo.clone())
                .unwrap_or_default();
            return Some(ResolvedRelease {
                app: entry.app.clone(),
                version: entry.version.clone(),
                tag: format!("v{}", entry.version.trim_start_matches('v')),
                repo: fallback_repo,
                source_kind: "manifest".to_string(),
                asset_name,
                download_url: artifact.url.clone(),
                sha256: (!sha.is_empty()).then_some(sha),
                binary_name,
            });
        }
    }

    None
}

fn find_gui_binary_rel(staging_dir: &Path, app_name: &str, cli_rel: &Path) -> Option<PathBuf> {
    let cli_abs = staging_dir.join(cli_rel);
    if let Some(gui_abs) = resolve_gui_sibling(&cli_abs)
        && let Ok(rel) = gui_abs.strip_prefix(staging_dir)
    {
        return Some(rel.to_path_buf());
    }

    let mut all_files = Vec::new();
    collect_files_relative(staging_dir, staging_dir, &mut all_files);
    let (_cli_candidates, fallback_candidates) = candidate_binary_names(app_name);
    for cand in &fallback_candidates {
        if let Some(found) = all_files.iter().find(|rel| {
            rel.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(cand))
        }) {
            return Some(found.clone());
        }
    }
    None
}

fn copy_dir_overlay(src_dir: &Path, dst_dir: &Path) -> Result<()> {
    let mut files = Vec::new();
    collect_files_relative(src_dir, src_dir, &mut files);
    for rel in files {
        let src = src_dir.join(&rel);
        let dst = dst_dir.join(&rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&src, &dst)?;
        #[cfg(unix)]
        {
            if let Ok(meta) = fs::metadata(&src) {
                let _ = fs::set_permissions(&dst, meta.permissions());
            }
        }
    }
    Ok(())
}

fn parse_sha256sums_pairs(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in raw.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        if let Some(rest) = line.strip_prefix("SHA256 (")
            && let Some((fname, hash_part)) = rest.split_once(") = ")
        {
            let h = hash_part.trim();
            if is_sha256_hex(h) {
                let clean_name = fname.trim().trim_start_matches("./").to_string();
                out.push((h.to_ascii_lowercase(), clean_name));
            }
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        if let (Some(hash), Some(rest)) = (parts.next(), parts.next()) {
            let h = hash.trim();
            let fname = rest.trim().trim_start_matches('*').trim_start_matches("./");
            if is_sha256_hex(h) && !fname.is_empty() {
                out.push((h.to_ascii_lowercase(), fname.to_string()));
            }
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArchiveKind {
    Zip,
    TarGz,
    RawBinary,
}

fn detect_archive_kind(asset_name: &str, url: &str, bytes: &[u8]) -> ArchiveKind {
    for name in [asset_name, url] {
        let base = name
            .split(['?', '#'])
            .next()
            .unwrap_or(name)
            .to_ascii_lowercase();
        if base.ends_with(".zip") {
            return ArchiveKind::Zip;
        }
        if base.ends_with(".tar.gz") || base.ends_with(".tgz") {
            return ArchiveKind::TarGz;
        }
    }
    if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") {
        return ArchiveKind::Zip;
    }
    if bytes.starts_with(&[0x1f, 0x8b]) {
        return ArchiveKind::TarGz;
    }
    ArchiveKind::RawBinary
}

struct StagingDirGuard {
    path: PathBuf,
    armed: bool,
}

impl StagingDirGuard {
    fn new_in(parent: &Path) -> Result<Self> {
        let seq = STAGING_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = parent.join(format!(".staging-{}-{ts}-{seq}", std::process::id()));
        fs::create_dir_all(&dir)?;
        Ok(Self {
            path: dir,
            armed: true,
        })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for StagingDirGuard {
    fn drop(&mut self) {
        if self.armed
            && self.path.exists()
            && let Err(err) = fs::remove_dir_all(&self.path)
        {
            tracing::warn!(
                "failed to clean up staging directory {}: {err}",
                self.path.display()
            );
        }
    }
}

fn is_windows_reserved_name(seg: &str) -> bool {
    let trimmed = seg.trim_end_matches([' ', '.']);
    let stem = trimmed.split('.').next().unwrap_or(trimmed);
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn sanitize_archive_rel_path(raw: &str) -> Result<Option<PathBuf>> {
    if raw.contains('\0') {
        return Err(InstallerError::PathTraversal(raw.to_string()));
    }
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(InstallerError::PathTraversal(raw.to_string()));
    }
    let mut rel = PathBuf::new();
    for seg in normalized.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        // Reject parent traversal, colons on ANY segment (drive letters + NTFS ADS),
        // and Windows reserved device names (CON, NUL, COM1..9, LPT1..9).
        if seg == ".." || seg.contains(':') || is_windows_reserved_name(seg) {
            return Err(InstallerError::PathTraversal(raw.to_string()));
        }
        rel.push(seg);
    }
    if rel.as_os_str().is_empty() {
        return Ok(None);
    }
    // Double check using std::path::Path components
    for comp in rel.components() {
        match comp {
            Component::Normal(_) => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(InstallerError::PathTraversal(raw.to_string()));
            }
            Component::CurDir => {}
        }
    }
    Ok(Some(rel))
}

fn validate_link_target(entry_rel: &Path, target_raw: &str, from_archive_root: bool) -> Result<()> {
    if target_raw.is_empty() || target_raw.contains('\0') {
        return Err(InstallerError::PathTraversal(target_raw.to_string()));
    }
    let normalized = target_raw.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(InstallerError::PathTraversal(target_raw.to_string()));
    }
    let mut depth: usize = if from_archive_root {
        0
    } else {
        entry_rel
            .parent()
            .map(|p| p.components().filter(|c| matches!(c, Component::Normal(_))).count())
            .unwrap_or(0)
    };
    for seg in normalized.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg.contains(':') || is_windows_reserved_name(seg) {
            return Err(InstallerError::PathTraversal(target_raw.to_string()));
        }
        if seg == ".." {
            if depth == 0 {
                return Err(InstallerError::PathTraversal(target_raw.to_string()));
            }
            depth -= 1;
        } else {
            depth += 1;
        }
    }
    Ok(())
}

fn copy_with_total_limit<R: Read>(
    reader: &mut R,
    out_file: &mut fs::File,
    total_extracted: &mut u64,
    max_bytes: u64,
) -> Result<()> {
    let remaining = max_bytes.saturating_sub(*total_extracted);
    let mut limited = reader.take(remaining.saturating_add(1));
    let copied = std::io::copy(&mut limited, out_file)?;
    *total_extracted = total_extracted.saturating_add(copied);
    if *total_extracted > max_bytes {
        return Err(InstallerError::Archive(format!(
            "archive exceeds maximum extracted size limit ({max_bytes} bytes)"
        )));
    }
    Ok(())
}

#[cfg_attr(not(test), allow(dead_code))]
fn extract_zip_to_dir(bytes: &[u8], dest: &Path) -> Result<()> {
    extract_zip_reader_to_dir(Cursor::new(bytes), dest, MAX_EXTRACTED_ARCHIVE_BYTES)
}

fn extract_zip_reader_to_dir<R: Read + Seek>(
    reader: R,
    dest: &Path,
    max_bytes: u64,
) -> Result<()> {
    let mut archive = ZipArchive::new(reader)
        .map_err(|e| InstallerError::Archive(format!("invalid zip archive: {e}")))?;
    let mut total_extracted: u64 = 0;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| InstallerError::Archive(format!("zip entry error: {e}")))?;
        let raw_name = entry.name().to_string();
        let Some(rel) = sanitize_archive_rel_path(&raw_name)? else {
            continue;
        };
        let out_path = dest.join(&rel);
        if entry.is_symlink() {
            let mut target = String::new();
            entry
                .read_to_string(&mut target)
                .map_err(|e| InstallerError::Archive(format!("zip symlink read error: {e}")))?;
            validate_link_target(&rel, target.trim(), false)?;
            #[cfg(unix)]
            {
                if let Some(parent) = out_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                if out_path.exists() {
                    let _ = fs::remove_file(&out_path);
                }
                std::os::unix::fs::symlink(target.trim(), &out_path)?;
            }
            continue;
        }
        if entry.is_dir() || raw_name.ends_with('/') || raw_name.ends_with('\\') {
            fs::create_dir_all(&out_path)?;
            continue;
        }
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out_file = fs::File::create(&out_path)?;
        copy_with_total_limit(&mut entry, &mut out_file, &mut total_extracted, max_bytes)?;
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode()
            && (mode & 0o111) != 0
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&out_path)?.permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&out_path, perms)?;
        }
    }
    Ok(())
}

#[allow(dead_code)]
fn extract_tar_gz_to_dir(bytes: &[u8], dest: &Path) -> Result<()> {
    extract_tar_gz_reader_to_dir(Cursor::new(bytes), dest, MAX_EXTRACTED_ARCHIVE_BYTES)
}

fn extract_tar_gz_reader_to_dir<R: Read>(reader: R, dest: &Path, max_bytes: u64) -> Result<()> {
    let gz = GzDecoder::new(reader);
    let mut archive = Archive::new(gz);
    let entries = archive
        .entries()
        .map_err(|e| InstallerError::Archive(format!("invalid tar.gz archive: {e}")))?;
    let mut total_extracted: u64 = 0;
    for entry_res in entries {
        let mut entry = entry_res
            .map_err(|e| InstallerError::Archive(format!("tar entry error: {e}")))?;
        let entry_type = entry.header().entry_type();
        let raw_path = entry
            .path()
            .map_err(|e| InstallerError::Archive(format!("tar path error: {e}")))?
            .to_string_lossy()
            .into_owned();
        let Some(rel) = sanitize_archive_rel_path(&raw_path)? else {
            continue;
        };
        let out_path = dest.join(&rel);

        if entry_type.is_symlink() || entry_type.is_hard_link() {
            let link_target = entry
                .link_name()
                .map_err(|e| InstallerError::Archive(format!("tar link error: {e}")))?
                .ok_or_else(|| InstallerError::PathTraversal(raw_path.clone()))?
                .to_string_lossy()
                .into_owned();
            validate_link_target(&rel, &link_target, entry_type.is_hard_link())?;
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            if entry_type.is_hard_link() {
                let Some(target_rel) = sanitize_archive_rel_path(&link_target)? else {
                    return Err(InstallerError::PathTraversal(link_target));
                };
                let target_abs = dest.join(target_rel);
                if target_abs.exists() {
                    if out_path.exists() {
                        let _ = fs::remove_file(&out_path);
                    }
                    fs::hard_link(&target_abs, &out_path)?;
                }
            } else {
                #[cfg(unix)]
                {
                    if out_path.exists() {
                        let _ = fs::remove_file(&out_path);
                    }
                    std::os::unix::fs::symlink(&link_target, &out_path)?;
                }
            }
            continue;
        }

        if entry_type.is_dir() {
            fs::create_dir_all(&out_path)?;
            continue;
        }
        if entry_type.is_file() {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out_file = fs::File::create(&out_path)?;
            copy_with_total_limit(&mut entry, &mut out_file, &mut total_extracted, max_bytes)?;
            #[cfg(unix)]
            if let Ok(mode) = entry.header().mode()
                && (mode & 0o111) != 0
            {
                use std::os::unix::fs::PermissionsExt;
                let mut perms = fs::metadata(&out_path)?.permissions();
                perms.set_mode(0o755);
                fs::set_permissions(&out_path, perms)?;
            }
        }
    }
    Ok(())
}

fn flatten_single_top_dir(staging_dir: &Path) -> Result<()> {
    let entries: Vec<PathBuf> = fs::read_dir(staging_dir)?
        .filter_map(|e| e.ok().map(|de| de.path()))
        .collect();
    if entries.len() != 1 || !entries[0].is_dir() {
        return Ok(());
    }
    let top_dir = &entries[0];
    let top_name = top_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if top_name.ends_with(".app") {
        return Ok(());
    }
    // Move top_dir aside first in case a child has the same name as top_dir
    let temp_top = staging_dir.join(format!(".flatten-{}", std::process::id()));
    fs::rename(top_dir, &temp_top)?;
    for child in fs::read_dir(&temp_top)? {
        let child = child?;
        let dest = staging_dir.join(child.file_name());
        fs::rename(child.path(), dest)?;
    }
    fs::remove_dir_all(&temp_top)?;
    Ok(())
}

fn collect_files_relative(root: &Path, current: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(current) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_files_relative(root, &path, out);
        } else if path.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(rel.to_path_buf());
        }
    }
}

fn find_installed_binary_rel(
    staging_dir: &Path,
    app_name: &str,
    expected_bin_name: &str,
) -> Option<PathBuf> {
    let direct = staging_dir.join(expected_bin_name);
    if direct.is_file() {
        return Some(PathBuf::from(expected_bin_name));
    }

    let mut all_files = Vec::new();
    collect_files_relative(staging_dir, staging_dir, &mut all_files);

    // 1. Exact or case-insensitive match on expected_bin_name anywhere in staging_dir
    if let Some(found) = all_files.iter().find(|rel| {
        rel.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case(expected_bin_name))
    }) {
        return Some(found.clone());
    }

    // 2. Candidate CLI names, then fallback candidate names
    let (cli_candidates, fallback_candidates) = candidate_binary_names(app_name);
    for cand in cli_candidates.iter().chain(fallback_candidates.iter()) {
        if let Some(found) = all_files.iter().find(|rel| {
            rel.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(cand))
        }) {
            return Some(found.clone());
        }
    }

    // 3. Versioned portable binary prefix match (e.g. ctdozlite-0.1.6-portable-windows-x86_64.exe)
    let mut stems: Vec<String> = Vec::new();
    for cand in std::iter::once(expected_bin_name)
        .chain(cli_candidates.iter().map(String::as_str))
        .chain(fallback_candidates.iter().map(String::as_str))
    {
        if cand.is_empty() {
            continue;
        }
        let stem = Path::new(cand)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(cand)
            .to_ascii_lowercase();
        if !stem.is_empty() && !stems.contains(&stem) {
            stems.push(stem);
        }
    }
    let non_bin_exts = [
        ".md", ".txt", ".json", ".sh", ".asc", ".sig", ".sha256", ".yml", ".yaml", ".toml",
    ];
    for stem in &stems {
        let dash_prefix = format!("{stem}-");
        let underscore_prefix = format!("{stem}_");
        if let Some(found) = all_files.iter().find(|rel| {
            let Some(name_lower) = rel
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.to_ascii_lowercase())
            else {
                return false;
            };
            if !(name_lower.starts_with(&dash_prefix) || name_lower.starts_with(&underscore_prefix)) {
                return false;
            }
            if name_lower.contains("setup") || name_lower.contains("unins") {
                return false;
            }
            if cfg!(windows) {
                name_lower.ends_with(".exe")
            } else {
                !non_bin_exts.iter().any(|ext| name_lower.ends_with(ext))
            }
        }) {
            return Some(found.clone());
        }
    }

    None
}

#[cfg(unix)]
fn ensure_unix_executables(staging_dir: &Path, cli_rel: &Path, app_name: &str) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut all_files = Vec::new();
    collect_files_relative(staging_dir, staging_dir, &mut all_files);
    let (cli_cands, fb_cands) = candidate_binary_names(app_name);
    for rel in all_files {
        let name = rel
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        let is_exec_candidate = rel == cli_rel
            || cli_cands.iter().any(|c| c.eq_ignore_ascii_case(name))
            || fb_cands.iter().any(|c| c.eq_ignore_ascii_case(name))
            || (!name.contains('.') && !name.is_empty())
            || name.ends_with(".sh");
        if is_exec_candidate {
            let abs = staging_dir.join(&rel);
            let mut perms = fs::metadata(&abs)?.permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&abs, perms)?;
        }
    }
    Ok(())
}

fn is_windows_sharing_or_access_error(err: &std::io::Error) -> bool {
    matches!(err.raw_os_error(), Some(5) | Some(32))
        || err.kind() == std::io::ErrorKind::PermissionDenied
}

fn format_rename_error(src: &Path, dst: &Path, err: std::io::Error) -> std::io::Error {
    if is_windows_sharing_or_access_error(&err) {
        let code_note = match err.raw_os_error() {
            Some(32) => "sharing violation (os error 32)",
            Some(5) => "access denied (os error 5)",
            _ => "file in use or access denied",
        };
        std::io::Error::new(
            err.kind(),
            format!(
                "failed to replace `{}` from `{}` due to {code_note}; close any running instances of the app and retry ({err})",
                dst.display(),
                src.display()
            ),
        )
    } else {
        err
    }
}

fn rename_with_retry_config(
    src: &Path,
    dst: &Path,
    max_attempts: u32,
    base_delay: Duration,
) -> std::io::Result<()> {
    let attempts = max_attempts.max(1);
    for attempt in 0..attempts {
        match fs::rename(src, dst) {
            Ok(()) => return Ok(()),
            Err(err) => {
                if attempt + 1 < attempts && is_windows_sharing_or_access_error(&err) {
                    let delay = base_delay.saturating_mul(1u32 << attempt.min(4));
                    std::thread::sleep(delay);
                    continue;
                }
                return Err(format_rename_error(src, dst, err));
            }
        }
    }
    unreachable!("attempts >= 1")
}

fn rename_with_retry(src: &Path, dst: &Path) -> std::io::Result<()> {
    rename_with_retry_config(src, dst, 5, Duration::from_millis(50))
}

fn atomic_replace_dir(staging_dir: &Path, install_dir: &Path) -> Result<()> {
    if !install_dir.exists() {
        if let Some(parent) = install_dir.parent() {
            fs::create_dir_all(parent)?;
        }
        rename_with_retry(staging_dir, install_dir)?;
        return Ok(());
    }

    let parent = install_dir.parent().unwrap_or(install_dir);
    let backup = parent.join(format!(
        ".backup-{}-{}",
        std::process::id(),
        STAGING_SEQ.fetch_add(1, AtomicOrdering::Relaxed)
    ));
    rename_with_retry(install_dir, &backup)?;
    if let Err(err) = rename_with_retry(staging_dir, install_dir) {
        if let Err(restore_err) = rename_with_retry(&backup, install_dir) {
            tracing::warn!(
                "failed to restore backup {} -> {}: {restore_err}",
                backup.display(),
                install_dir.display()
            );
        }
        return Err(err.into());
    }
    if let Err(err) = fs::remove_dir_all(&backup) {
        tracing::warn!(
            "failed to remove install backup directory {}: {err}",
            backup.display()
        );
    }
    Ok(())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut reader = BufReader::with_capacity(64 * 1024, fs::File::open(path)?);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

async fn fetch_bytes(url: &str) -> Result<Vec<u8>> {
    fetch_bytes_with_timeout(url, DOWNLOAD_TIMEOUT).await
}

async fn fetch_bytes_with_timeout(url: &str, timeout: Duration) -> Result<Vec<u8>> {
    if url.starts_with("file://") {
        let p = resolve_file_url_path(url)?;
        return Ok(fs::read(p)?);
    }

    let client = shared_http_client()?;
    let resp = client
        .get(url)
        .timeout(timeout)
        .send()
        .await?
        .error_for_status()?;
    Ok(resp.bytes().await?.to_vec())
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

async fn fetch_sidecar_sha256(artifact_url: &str, candidate_names: &[&str]) -> Option<String> {
    let mut candidates = vec![format!("{artifact_url}.sha256")];
    if let Some((base, _)) = artifact_url.rsplit_once('/') {
        candidates.push(format!("{base}/SHA256SUMS.txt"));
        candidates.push(format!("{base}/SHA256SUMS"));
        candidates.push(format!("{base}/sha256sums.txt"));
    }
    for url in candidates {
        if let Ok(bytes) = fetch_bytes_with_timeout(&url, SIDECAR_TIMEOUT).await
            && let Ok(text) = std::str::from_utf8(&bytes)
            && let Some(hash) = parse_sha256_sidecar(text, candidate_names)
        {
            return Some(hash);
        }
    }
    None
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn parse_sha256_sidecar(raw: &str, candidate_names: &[&str]) -> Option<String> {
    let non_empty: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    if non_empty.is_empty() {
        return None;
    }

    // Single bare hash in `<artifact>.sha256`
    if non_empty.len() == 1 && is_sha256_hex(non_empty[0]) {
        return Some(non_empty[0].to_ascii_lowercase());
    }

    for line in &non_empty {
        // BSD style: `SHA256 (filename) = <hex>`
        if let Some(rest) = line.strip_prefix("SHA256 (")
            && let Some((fname, hash_part)) = rest.split_once(") = ")
        {
            let h = hash_part.trim();
            if is_sha256_hex(h)
                && candidate_names
                    .iter()
                    .any(|n| fname == *n || fname.ends_with(&format!("/{n}")))
            {
                return Some(h.to_ascii_lowercase());
            }
        }
        // GNU sha256sum style: `<hex>  <filename>` or `<hex> *<filename>`
        let mut parts = line.splitn(2, char::is_whitespace);
        if let (Some(hash), Some(rest)) = (parts.next(), parts.next()) {
            let h = hash.trim();
            let fname = rest.trim().trim_start_matches('*');
            if is_sha256_hex(h)
                && (non_empty.len() == 1
                    || candidate_names
                        .iter()
                        .any(|n| fname == *n || fname.ends_with(&format!("/{n}"))))
            {
                return Some(h.to_ascii_lowercase());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn make_file_url(path: &Path) -> String {
        let s = path.to_string_lossy().replace('\\', "/");
        if s.starts_with('/') {
            format!("file://{s}")
        } else {
            format!("file:///{s}")
        }
    }

    #[tokio::test]
    async fn rejects_bad_sha256_and_installs_valid_artifact() {
        let tmp = TempDir::new().unwrap();
        let apps_dir = tmp.path().join("apps");
        let payload_path = tmp.path().join("wordcraft-bin.dat");
        let payload = b"fake-craft-binary-bytes-v1";
        fs::write(&payload_path, payload).unwrap();

        let good_sha = sha256_hex(payload);
        let url = make_file_url(&payload_path);
        let os = current_os_key();

        let mut targets = BTreeMap::new();
        targets.insert(
            os.to_string(),
            OsArtifact {
                url: url.clone(),
                sha256: "0000000000000000000000000000000000000000000000000000000000000000"
                    .to_string(),
                binary_name: Some("wordcraft-cli.exe".to_string()),
            },
        );

        let bad_manifest = AppManifest {
            apps: vec![AppManifestEntry {
                app: "wordcraft".to_string(),
                version: "0.1.0".to_string(),
                mcp_args: vec!["mcp".to_string()],
                targets,
                ..Default::default()
            }],
            ..Default::default()
        };

        let installer = CraftInstaller::new(apps_dir.clone());
        let err = installer
            .install_from_manifest(&bad_manifest, "wordcraft")
            .await
            .unwrap_err();
        assert!(matches!(err, InstallerError::ChecksumMismatch { .. }));

        let mut good_targets = BTreeMap::new();
        good_targets.insert(
            os.to_string(),
            OsArtifact {
                url,
                sha256: good_sha.clone(),
                binary_name: Some("wordcraft-cli.exe".to_string()),
            },
        );
        let good_manifest = AppManifest {
            apps: vec![AppManifestEntry {
                app: "wordcraft".to_string(),
                version: "0.1.0".to_string(),
                mcp_args: vec!["mcp".to_string()],
                targets: good_targets,
                ..Default::default()
            }],
            ..Default::default()
        };

        let installed = installer
            .install_from_manifest(&good_manifest, "wordcraft")
            .await
            .unwrap();
        assert!(installed.binary_path.exists());
        assert_eq!(installed.sha256, good_sha);

        let cmd = installer.resolve_mcp_command("wordcraft").unwrap().unwrap();
        assert_eq!(cmd.args, vec!["mcp".to_string()]);
    }

    #[test]
    fn bundled_manifest_parses_all_14_apps() {
        let manifest = AppManifest::bundled().unwrap();
        assert_eq!(manifest.apps.len(), 14);
        assert_eq!(manifest.extra_apps.len(), 10);
        for app in [
            "word", "grid", "deck", "pdf", "mail", "note", "cad", "solid", "photo", "vector",
            "fig", "film",
        ] {
            let entry = manifest.apps.iter().find(|a| a.app == app).unwrap();
            assert!(entry.targets.contains_key(current_os_key()));
            assert!(entry.repo.as_deref().is_some_and(|r| r.starts_with("cuongdm75/")));
            assert!(entry.upstream_repo.is_some());
            assert!(entry.asset_stem.is_some());
        }
        let skylark = manifest.find_entry("skylark").unwrap();
        assert_eq!(skylark.repo.as_deref(), Some("cuongdm75/Skylark"));
        assert!(skylark.mcp_args.is_empty());
        assert_eq!(
            skylark
                .targets
                .get("windows")
                .and_then(|t| t.binary_name.as_deref()),
            Some("Skylark.exe")
        );

        let zalo = manifest.find_entry("zalo").unwrap();
        assert_eq!(zalo.repo.as_deref(), Some("cuongdm75/ctdozlite"));
        assert_eq!(zalo.upstream_repo.as_deref(), Some("ctdoteam1110/ctdozlite"));
        assert_eq!(zalo.mcp_args, vec!["--mcp".to_string()]);
        assert!(zalo.targets.contains_key("windows"));
        assert!(zalo.targets.contains_key("linux"));

        for extra in [
            "light",
            "effect",
            "ani",
            "design",
            "sound",
            "texture",
            "material",
            "craft-anything",
            "stencil",
            "loop",
        ] {
            let entry = manifest.find_entry(extra).unwrap();
            assert!(entry.repo.as_deref().is_some_and(|r| r.starts_with("cuongdm75/")));
            assert!(
                entry
                    .upstream_repo
                    .as_deref()
                    .is_some_and(|r| r.starts_with("storytold/"))
            );
        }
        assert_eq!(manifest.all_entries().count(), 24);
    }

    #[test]
    fn register_local_binary_and_uninstall_roundtrip() {
        let tmp = TempDir::new().unwrap();
        let apps_dir = tmp.path().join("apps");
        let bin = tmp.path().join("wordcraft-cli.exe");
        fs::write(&bin, b"real-binary").unwrap();

        let installer = CraftInstaller::new(apps_dir);
        let inst = installer
            .register_local_binary("word", &bin, vec!["mcp".to_string()], None)
            .unwrap();
        assert_eq!(inst.version, "local");
        assert!(installer.resolve_mcp_command("word").unwrap().is_some());

        installer.uninstall("word").unwrap();
        assert!(installer.resolve_mcp_command("word").unwrap().is_none());
    }

    #[test]
    fn resolve_cli_sibling_and_default_artcraft_mcp_args() {
        let tmp = TempDir::new().unwrap();
        let gui_bin = tmp.path().join("wordcraft.exe");
        let cli_bin = tmp.path().join("wordcraft-cli.exe");
        fs::write(&gui_bin, b"gui").unwrap();
        fs::write(&cli_bin, b"cli").unwrap();

        assert_eq!(resolve_cli_sibling(&gui_bin), cli_bin);

        let root = tmp.path().join("ws");
        assert_eq!(
            default_artcraft_mcp_args("word", &cli_bin, &root, &root),
            vec![
                "mcp".to_string(),
                "--headless".to_string(),
                "--automation-read-root".to_string(),
                root.to_string_lossy().to_string(),
                "--automation-write-root".to_string(),
                root.to_string_lossy().to_string(),
            ]
        );
        assert_eq!(
            default_artcraft_mcp_args("pdf", &tmp.path().join("pdfcraft-cli.exe"), &root, &root),
            vec![
                "mcp".to_string(),
                "--headless".to_string(),
                "--compact".to_string(),
                "--automation-read-root".to_string(),
                root.to_string_lossy().to_string(),
                "--automation-write-root".to_string(),
                root.to_string_lossy().to_string(),
            ]
        );
        assert_eq!(
            default_artcraft_mcp_args("fig", &tmp.path().join("figcraft-cli.exe"), &root, &root),
            vec![
                "mcp".to_string(),
                "--headless".to_string(),
                "--automation-read-root".to_string(),
                root.to_string_lossy().to_string(),
                "--automation-write-root".to_string(),
                root.to_string_lossy().to_string(),
            ]
        );
        assert_eq!(
            default_artcraft_mcp_args("grid", &tmp.path().join("gridcraft-cli.exe"), &root, &root),
            vec!["mcp".to_string()]
        );
        assert_eq!(
            default_artcraft_mcp_args("film", &tmp.path().join("filmcraft-cli.exe"), &root, &root),
            vec!["mcp".to_string()]
        );
        assert_eq!(
            default_artcraft_mcp_args(
                "effect",
                &tmp.path().join("effectcraft-cli.exe"),
                &root,
                &root
            ),
            vec![
                "mcp".to_string(),
                "--headless".to_string(),
                "--automation-read-root".to_string(),
                root.to_string_lossy().to_string(),
                "--automation-write-root".to_string(),
                root.to_string_lossy().to_string(),
            ]
        );
        assert_eq!(
            default_artcraft_mcp_args(
                "effect",
                &tmp.path().join("effectcraft-cli.exe"),
                Path::new(""),
                Path::new("")
            ),
            vec!["mcp".to_string(), "--headless".to_string()]
        );
        assert_eq!(
            default_artcraft_mcp_args("cad", &tmp.path().join("cadcraft-cli.exe"), &root, &root),
            vec![
                "mcp".to_string(),
                "--fontfallback".to_string(),
                CADCRAFT_DEFAULT_FONT_FALLBACK.to_string(),
                "--automation-read-root".to_string(),
                root.to_string_lossy().to_string(),
                "--automation-write-root".to_string(),
                root.to_string_lossy().to_string(),
            ]
        );
        assert_eq!(
            default_artcraft_mcp_args(
                "cad",
                &tmp.path().join("cadcraft-cli.exe"),
                Path::new(""),
                Path::new("")
            ),
            vec![
                "mcp".to_string(),
                "--fontfallback".to_string(),
                CADCRAFT_DEFAULT_FONT_FALLBACK.to_string(),
            ]
        );
        assert_eq!(
            default_artcraft_mcp_args("deck", &tmp.path().join("deckcraft-cli.exe"), &root, &root),
            vec![
                "mcp".to_string(),
                "--automation-read-root".to_string(),
                root.to_string_lossy().to_string(),
                "--automation-write-root".to_string(),
                root.to_string_lossy().to_string(),
            ]
        );
        assert_eq!(
            cadcraft_live_gui_mcp_args(CADCRAFT_DEFAULT_CONTROL_PORT),
            vec![
                "mcp".to_string(),
                "--connect".to_string(),
                format!("127.0.0.1:{CADCRAFT_DEFAULT_CONTROL_PORT}"),
                "--lazy".to_string(),
                "--fontfallback".to_string(),
                CADCRAFT_DEFAULT_FONT_FALLBACK.to_string(),
            ]
        );
        assert_eq!(
            cadcraft_gui_launch_args(Some(CADCRAFT_DEFAULT_CONTROL_PORT)),
            vec!["--control".to_string(), CADCRAFT_DEFAULT_CONTROL_PORT.to_string()]
        );
        assert!(cadcraft_gui_launch_args(None).is_empty());

        let cad_gui = tmp.path().join("cadcraft.exe");
        let cad_cli = tmp.path().join("cadcraft-cli.exe");
        fs::write(&cad_gui, b"cad-gui").unwrap();
        fs::write(&cad_cli, b"cad-cli").unwrap();
        assert_eq!(resolve_gui_sibling(&cad_cli), Some(cad_gui));
        assert_eq!(
            find_gui_binary_rel(tmp.path(), "cad", Path::new("cadcraft-cli.exe")),
            Some(PathBuf::from("cadcraft.exe"))
        );

        // Non-`-cli` ArtCraft binaries also receive root confinement args (except grid & mocks).
        let non_cli_word = tmp.path().join("wordcraft.exe");
        assert_eq!(
            default_artcraft_mcp_args("word", &non_cli_word, &root, &root),
            vec![
                "mcp".to_string(),
                "--headless".to_string(),
                "--automation-read-root".to_string(),
                root.to_string_lossy().to_string(),
                "--automation-write-root".to_string(),
                root.to_string_lossy().to_string(),
            ]
        );
        assert_eq!(
            default_artcraft_mcp_args("word", &tmp.path().join("mock-craft-mcp.exe"), &root, &root),
            vec!["mcp".to_string()]
        );
        assert_eq!(
            default_artcraft_mcp_args("craft", &tmp.path().join("craft-ai-mcp.exe"), &root, &root),
            vec!["--stdio".to_string()]
        );
    }

    #[test]
    fn discover_local_binary_prefers_newer_version_and_supports_craft_bridge() {
        let tmp = TempDir::new().unwrap();
        let apps_dir = tmp.path().join("apps");
        let old_dir = apps_dir.join("word").join("0.19.0");
        let new_dir = apps_dir.join("word").join("0.20.1");
        fs::create_dir_all(&old_dir).unwrap();
        fs::create_dir_all(&new_dir).unwrap();
        let bin_name = if cfg!(windows) {
            "wordcraft-cli.exe"
        } else {
            "wordcraft-cli"
        };
        fs::write(old_dir.join(bin_name), b"old").unwrap();
        fs::write(new_dir.join(bin_name), b"new").unwrap();

        let installer = CraftInstaller::new(apps_dir.clone());
        assert_eq!(
            installer.discover_local_binary("word"),
            Some(new_dir.join(bin_name))
        );

        let craft_dir = apps_dir.join("craft").join("0.1.0");
        fs::create_dir_all(&craft_dir).unwrap();
        let craft_bin = if cfg!(windows) {
            "craft-ai-mcp.exe"
        } else {
            "craft-ai-mcp"
        };
        fs::write(craft_dir.join(craft_bin), b"bridge").unwrap();
        assert_eq!(
            installer.discover_local_binary("craft"),
            Some(craft_dir.join(craft_bin))
        );
    }

    #[tokio::test]
    async fn require_sha256_enforces_checksum_and_supports_sidecar_sha256sums() {
        let tmp = TempDir::new().unwrap();
        let apps_dir = tmp.path().join("apps");
        let dist_dir = tmp.path().join("dist with spaces");
        fs::create_dir_all(&dist_dir).unwrap();

        let payload_path = dist_dir.join("gridcraft-cli-windows.exe");
        let payload = b"gridcraft-cli-payload";
        fs::write(&payload_path, payload).unwrap();

        let url = make_file_url(&payload_path).replace(' ', "%20");
        let os = current_os_key();

        let mut targets = BTreeMap::new();
        targets.insert(
            os.to_string(),
            OsArtifact {
                url: url.clone(),
                sha256: String::new(),
                binary_name: Some("gridcraft-cli.exe".to_string()),
            },
        );
        let manifest = AppManifest {
            apps: vec![AppManifestEntry {
                app: "grid".to_string(),
                version: "0.2.0".to_string(),
                mcp_args: vec!["mcp".to_string()],
                targets,
                ..Default::default()
            }],
            ..Default::default()
        };

        let installer = CraftInstaller::new(apps_dir);

        // No sha256 and no sidecar -> RequireSha256 must fail
        let err = installer
            .install_from_manifest_with_policy(&manifest, "grid", ChecksumPolicy::RequireSha256)
            .await
            .unwrap_err();
        assert!(matches!(err, InstallerError::MissingChecksum { .. }));

        // Publish bad SHA256SUMS sidecar -> must reject mismatch even without manifest sha256
        let sums_path = dist_dir.join("SHA256SUMS");
        fs::write(
            &sums_path,
            "0000000000000000000000000000000000000000000000000000000000000000  gridcraft-cli-windows.exe\n",
        )
        .unwrap();
        let mismatch = installer
            .install_from_manifest(&manifest, "grid")
            .await
            .unwrap_err();
        assert!(matches!(mismatch, InstallerError::ChecksumMismatch { .. }));

        // Publish valid SHA256SUMS sidecar -> RequireSha256 succeeds!
        let good_sha = sha256_hex(payload);
        fs::write(
            &sums_path,
            format!("{good_sha}  gridcraft-cli-windows.exe\n"),
        )
        .unwrap();
        let installed = installer
            .install_from_manifest_with_policy(&manifest, "grid", ChecksumPolicy::RequireSha256)
            .await
            .unwrap();
        assert_eq!(installed.sha256, good_sha);
        assert!(installer.resolve_mcp_command("grid").unwrap().is_some());

        // Deleting binary makes resolve_mcp_command return None instead of stale broken path
        fs::remove_file(&installed.binary_path).unwrap();
        assert!(installer.resolve_mcp_command("grid").unwrap().is_none());
    }

    #[tokio::test]
    async fn install_from_manifest_defaults_to_require_sha256_before_download() {
        let tmp = TempDir::new().unwrap();
        let apps_dir = tmp.path().join("apps");
        let missing_archive = tmp.path().join("missing-archive.zip");
        let os = current_os_key();

        let mut targets = BTreeMap::new();
        targets.insert(
            os.to_string(),
            OsArtifact {
                url: make_file_url(&missing_archive),
                sha256: String::new(),
                binary_name: Some("gridcraft-cli.exe".to_string()),
            },
        );
        let manifest = AppManifest {
            apps: vec![AppManifestEntry {
                app: "grid".to_string(),
                version: "0.20.0".to_string(),
                mcp_args: vec!["mcp".to_string()],
                targets,
                ..Default::default()
            }],
            ..Default::default()
        };

        let installer = CraftInstaller::new(apps_dir.clone());
        let err = installer
            .install_from_manifest(&manifest, "grid")
            .await
            .unwrap_err();
        // Fails with MissingChecksum rather than InvalidFileUrl, proving no download was attempted.
        assert!(matches!(err, InstallerError::MissingChecksum { .. }));
        assert_eq!(fs::read_dir(apps_dir.join("grid")).unwrap().count(), 0);
    }

    #[test]
    fn discover_local_binary_sorts_semver_numerically_and_adds_extra_roots() {
        let tmp = TempDir::new().unwrap();
        let apps_dir = tmp.path().join("apps");
        let v9 = apps_dir.join("word").join("0.9.0");
        let v10 = apps_dir.join("word").join("0.10.0");
        fs::create_dir_all(&v9).unwrap();
        fs::create_dir_all(&v10).unwrap();
        let bin_name = if cfg!(windows) {
            "wordcraft-cli.exe"
        } else {
            "wordcraft-cli"
        };
        fs::write(v9.join(bin_name), b"v9").unwrap();
        fs::write(v10.join(bin_name), b"v10").unwrap();

        let installer = CraftInstaller::new(apps_dir);
        assert_eq!(
            installer.discover_local_binary("word"),
            Some(v10.join(bin_name))
        );

        let r1 = tmp.path().join("ws");
        let r2 = tmp.path().join("shared");
        let args = default_artcraft_mcp_args_with_roots(
            "word",
            &v10.join(bin_name),
            &[r1.clone(), r2.clone()],
            &r1,
        );
        assert_eq!(
            args.iter().filter(|a| a.as_str() == "--automation-read-root").count(),
            2
        );
        assert!(args.contains(&r2.to_string_lossy().to_string()));

        let film_bin = tmp.path().join("filmcraft-cli.exe");
        fs::write(&film_bin, b"film").unwrap();
        assert_eq!(
            default_artcraft_mcp_args_with_roots("film", &film_bin, &[r1.clone(), r2.clone()], &r1),
            vec!["mcp".to_string()]
        );

        let effect_bin = tmp.path().join("effectcraft-cli.exe");
        fs::write(&effect_bin, b"effect").unwrap();
        let effect_args = default_artcraft_mcp_args_with_roots(
            "effect",
            &effect_bin,
            &[r1.clone(), r2.clone()],
            &r1,
        );
        assert_eq!(
            effect_args,
            vec![
                "mcp".to_string(),
                "--headless".to_string(),
                "--automation-read-root".to_string(),
                r1.to_string_lossy().to_string(),
                "--automation-read-root".to_string(),
                r2.to_string_lossy().to_string(),
                "--automation-write-root".to_string(),
                r1.to_string_lossy().to_string(),
            ]
        );
        assert!(!effect_args.iter().any(|a| a == "--compact"));
    }

    #[tokio::test]
    async fn zip_extraction_flattens_nested_dir_preserves_siblings_and_rejects_zip_slip() {
        use std::io::Write;
        let tmp = TempDir::new().unwrap();
        let apps_dir = tmp.path().join("apps");
        let zip_path = tmp.path().join("wordcraft-0.20.1-windows-x64-portable.zip");

        let mut buf = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zw.start_file("wordcraft-0.20.1-windows-x64-portable/wordcraft-cli.exe", opts)
                .unwrap();
            zw.write_all(b"cli-binary-bytes").unwrap();
            zw.start_file("wordcraft-0.20.1-windows-x64-portable/wordcraft.exe", opts)
                .unwrap();
            zw.write_all(b"gui-binary-bytes").unwrap();
            zw.finish().unwrap();
        }
        let zip_bytes = buf.into_inner();
        fs::write(&zip_path, &zip_bytes).unwrap();
        let good_sha = sha256_hex(&zip_bytes);

        let entry = AppManifestEntry {
            app: "word".to_string(),
            version: "0.20.1".to_string(),
            repo: Some("cuongdm75/wordcraft".to_string()),
            upstream_repo: Some("storytold/wordcraft".to_string()),
            asset_stem: Some("wordcraft".to_string()),
            mcp_args: vec!["mcp".to_string()],
            ..Default::default()
        };
        let resolved = ResolvedRelease {
            app: "word".to_string(),
            version: "0.20.1".to_string(),
            tag: "v0.20.1".to_string(),
            repo: "storytold/wordcraft".to_string(),
            source_kind: "upstream".to_string(),
            asset_name: "wordcraft-0.20.1-windows-x64-portable.zip".to_string(),
            download_url: make_file_url(&zip_path),
            sha256: Some(good_sha.clone()),
            binary_name: "wordcraft-cli.exe".to_string(),
        };

        let installer = CraftInstaller::new(apps_dir.clone());
        // Seed an old version dir to verify cleanup_old_versions removes it
        let old_dir = apps_dir.join("word").join("0.19.0");
        fs::create_dir_all(&old_dir).unwrap();
        fs::write(old_dir.join("wordcraft-cli.exe"), b"old").unwrap();

        let installed = installer
            .install_resolved_release(&entry, &resolved, ChecksumPolicy::RequireSha256)
            .await
            .unwrap();
        assert_eq!(installed.version, "0.20.1");
        assert_eq!(installed.sha256, good_sha);
        assert_eq!(installed.repo.as_deref(), Some("storytold/wordcraft"));
        assert_eq!(installed.release_source.as_deref(), Some("upstream"));
        assert_eq!(
            installed.binary_path,
            apps_dir.join("word").join("0.20.1").join("wordcraft-cli.exe")
        );
        assert!(installed.binary_path.is_file());
        // Sibling GUI executable must sit next to CLI binary after flattening
        let gui_sibling = resolve_gui_sibling(&installed.binary_path).unwrap();
        assert_eq!(
            gui_sibling,
            apps_dir.join("word").join("0.20.1").join("wordcraft.exe")
        );
        assert!(!old_dir.exists(), "old version should be cleaned up");

        // Now test zip-slip rejection
        let bad_zip_path = tmp.path().join("evil.zip");
        let mut bad_buf = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut bad_buf);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("../escaped.exe", opts).unwrap();
            zw.write_all(b"evil").unwrap();
            zw.finish().unwrap();
        }
        let bad_bytes = bad_buf.into_inner();
        fs::write(&bad_zip_path, &bad_bytes).unwrap();
        let bad_resolved = ResolvedRelease {
            download_url: make_file_url(&bad_zip_path),
            sha256: Some(sha256_hex(&bad_bytes)),
            ..resolved
        };
        let err = installer
            .install_resolved_release(&entry, &bad_resolved, ChecksumPolicy::RequireSha256)
            .await
            .unwrap_err();
        assert!(matches!(err, InstallerError::PathTraversal(_)));
        assert!(!tmp.path().join("apps").join("escaped.exe").exists());
    }

    #[tokio::test]
    async fn tar_gz_extraction_and_path_traversal_rejection() {
        use flate2::Compression;
        use flate2::write::GzEncoder;

        let tmp = TempDir::new().unwrap();
        let apps_dir = tmp.path().join("apps");
        let tgz_path = tmp.path().join("wordcraft-0.20.1-linux-x86_64.tar.gz");

        let mut tar_gz_bytes = Vec::new();
        {
            let enc = GzEncoder::new(&mut tar_gz_bytes, Compression::default());
            let mut builder = tar::Builder::new(enc);
            let cli_data = b"#!/bin/sh\necho cli\n";
            let mut header = tar::Header::new_gnu();
            header.set_size(cli_data.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(
                    &mut header,
                    "wordcraft-0.20.1-linux-x86_64/wordcraft-cli",
                    &cli_data[..],
                )
                .unwrap();

            let gui_data = b"gui-bin";
            let mut gui_header = tar::Header::new_gnu();
            gui_header.set_size(gui_data.len() as u64);
            gui_header.set_mode(0o755);
            gui_header.set_cksum();
            builder
                .append_data(
                    &mut gui_header,
                    "wordcraft-0.20.1-linux-x86_64/wordcraft",
                    &gui_data[..],
                )
                .unwrap();

            builder.into_inner().unwrap().finish().unwrap();
        }
        fs::write(&tgz_path, &tar_gz_bytes).unwrap();

        let entry = AppManifestEntry {
            app: "word".to_string(),
            version: "0.20.1".to_string(),
            mcp_args: vec!["mcp".to_string()],
            ..Default::default()
        };
        let resolved = ResolvedRelease {
            app: "word".to_string(),
            version: "0.20.1".to_string(),
            tag: "v0.20.1".to_string(),
            repo: "storytold/wordcraft".to_string(),
            source_kind: "upstream".to_string(),
            asset_name: "wordcraft-0.20.1-linux-x86_64.tar.gz".to_string(),
            download_url: make_file_url(&tgz_path),
            sha256: Some(sha256_hex(&tar_gz_bytes)),
            binary_name: "wordcraft-cli".to_string(),
        };

        let installer = CraftInstaller::new(apps_dir.clone());
        let installed = installer
            .install_resolved_release(&entry, &resolved, ChecksumPolicy::RequireSha256)
            .await
            .unwrap();
        assert_eq!(
            installed.binary_path,
            apps_dir.join("word").join("0.20.1").join("wordcraft-cli")
        );
        assert!(installed.binary_path.is_file());
        assert!(
            apps_dir
                .join("word")
                .join("0.20.1")
                .join("wordcraft")
                .is_file()
        );

        // Escaping symlink in tar.gz must be rejected
        assert!(matches!(
            validate_link_target(Path::new("sub/link"), "../../outside", false),
            Err(InstallerError::PathTraversal(_))
        ));
        assert!(validate_link_target(Path::new("sub/link"), "../wordcraft-cli", false).is_ok());
    }

    #[test]
    fn select_best_asset_picks_expected_platform_packages() {
        let word_files = vec![
            "wordcraft-0.20.1-windows-x64.msi".to_string(),
            "wordcraft-0.20.1-windows-x64-symbols.zip".to_string(),
            "wordcraft-0.20.1-windows-x64-portable.zip".to_string(),
            "wordcraft-cli-0.20.1-macos-universal.zip".to_string(),
            "wordcraft-0.20.1-macos-universal.dmg".to_string(),
            "wordcraft-0.20.1-linux-x86_64.tar.gz".to_string(),
            "wordcraft-0.20.1-linux-x86_64.tar.gz.asc".to_string(),
            "wordcraft-server-0.20.1-linux-x86_64.tar.gz".to_string(),
        ];
        assert_eq!(
            select_best_asset("wordcraft", &word_files, "windows", "x86_64").as_deref(),
            Some("wordcraft-0.20.1-windows-x64-portable.zip")
        );
        assert_eq!(
            select_best_asset("wordcraft", &word_files, "macos", "aarch64").as_deref(),
            Some("wordcraft-cli-0.20.1-macos-universal.zip")
        );
        assert_eq!(
            select_best_asset("wordcraft", &word_files, "linux", "x86_64").as_deref(),
            Some("wordcraft-0.20.1-linux-x86_64.tar.gz")
        );

        // Case-insensitive NoteCraft & SolidCraft + Linux server exclusion
        let note_files = vec![
            "NoteCraft-0.0.30-macos-aarch64.dmg".to_string(),
            "NoteCraft-cli-0.0.30-macos-aarch64.zip".to_string(),
            "NoteCraft-cli-0.0.30-macos-x86_64.zip".to_string(),
            "notecraft-0.0.30-windows-x64-portable.zip".to_string(),
        ];
        assert_eq!(
            select_best_asset("notecraft", &note_files, "macos", "aarch64").as_deref(),
            Some("NoteCraft-cli-0.0.30-macos-aarch64.zip")
        );
        assert_eq!(
            select_best_asset("notecraft", &note_files, "windows", "x64").as_deref(),
            Some("notecraft-0.0.30-windows-x64-portable.zip")
        );

        let solid_files = vec![
            "SolidCraft-0.56.0-windows-x64.exe".to_string(),
            "solidcraft-cli-0.56.0-windows-x64.zip".to_string(),
            "solidcraft-0.56.0-windows-x64-portable.zip".to_string(),
            "solidcraft-cli-0.56.0-linux-x86_64.tar.gz".to_string(),
            "solidcraft-0.56.0-linux-x86_64.tar.gz".to_string(),
        ];
        assert_eq!(
            select_best_asset("solidcraft", &solid_files, "windows", "x86_64").as_deref(),
            Some("solidcraft-0.56.0-windows-x64-portable.zip")
        );
        assert_eq!(
            select_best_asset("solidcraft", &solid_files, "linux", "x86_64").as_deref(),
            Some("solidcraft-0.56.0-linux-x86_64.tar.gz")
        );

        let fig_files = vec![
            "figcraft-server-0.19.0-linux-x86_64.tar.gz".to_string(),
            "figcraft-0.19.0-linux-x86_64.tar.gz".to_string(),
        ];
        assert_eq!(
            select_best_asset("figcraft", &fig_files, "linux", "x86_64").as_deref(),
            Some("figcraft-0.19.0-linux-x86_64.tar.gz")
        );

        let skylark_files = vec![
            "Skylark-0.0.1-windows-x64-setup.exe".to_string(),
            "Skylark-0.0.1-windows-x64-portable.zip".to_string(),
            "Skylark-0.0.1-windows-x64-portable.zip.sha256".to_string(),
        ];
        assert_eq!(
            select_best_asset("skylark", &skylark_files, "windows", "x86_64").as_deref(),
            Some("Skylark-0.0.1-windows-x64-portable.zip")
        );

        let ctdoz_files = vec![
            "ctdozlite-0.1.6-setup-windows-x86_64.exe".to_string(),
            "ctdozlite-0.1.6-portable-windows-x86_64.exe".to_string(),
            "ctdozlite-0.1.6-portable-windows-x86_64.zip".to_string(),
            "ctdozlite-0.1.6-linux-x86_64-legacy-glibc2.31.tar.gz".to_string(),
            "ctdozlite-0.1.6-linux-x86_64.tar.gz".to_string(),
        ];
        assert_eq!(
            select_best_asset("ctdozlite", &ctdoz_files, "windows", "x86_64").as_deref(),
            Some("ctdozlite-0.1.6-portable-windows-x86_64.zip")
        );
        assert_eq!(
            select_best_asset("ctdozlite", &ctdoz_files, "linux", "x86_64").as_deref(),
            Some("ctdozlite-0.1.6-linux-x86_64.tar.gz")
        );
    }

    #[tokio::test]
    async fn skylark_and_ctdozlite_zip_install_and_mcp_resolution() {
        use std::io::Write;
        let tmp = TempDir::new().unwrap();
        let apps_dir = tmp.path().join("apps");

        // 1. Skylark zip containing Skylark.exe + rclone.exe (GUI-only, empty mcp_args)
        let skylark_zip = tmp.path().join("Skylark-0.0.1-windows-x64-portable.zip");
        let mut sbuf = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut sbuf);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("Skylark.exe", opts).unwrap();
            zw.write_all(b"skylark-gui-bin").unwrap();
            zw.start_file("rclone.exe", opts).unwrap();
            zw.write_all(b"rclone-helper-bin").unwrap();
            zw.finish().unwrap();
        }
        let sbytes = sbuf.into_inner();
        fs::write(&skylark_zip, &sbytes).unwrap();
        let skylark_entry = AppManifestEntry {
            app: "skylark".to_string(),
            version: "0.0.1".to_string(),
            display_name: Some("Skylark".to_string()),
            repo: Some("cuongdm75/Skylark".to_string()),
            asset_stem: Some("skylark".to_string()),
            mcp_args: Vec::new(),
            ..Default::default()
        };
        let skylark_rel = ResolvedRelease {
            app: "skylark".to_string(),
            version: "0.0.1".to_string(),
            tag: "v0.0.1".to_string(),
            repo: "cuongdm75/Skylark".to_string(),
            source_kind: "fork".to_string(),
            asset_name: "Skylark-0.0.1-windows-x64-portable.zip".to_string(),
            download_url: make_file_url(&skylark_zip),
            sha256: Some(sha256_hex(&sbytes)),
            binary_name: "Skylark.exe".to_string(),
        };

        let installer = CraftInstaller::new(apps_dir.clone());
        let s_inst = installer
            .install_resolved_release(&skylark_entry, &skylark_rel, ChecksumPolicy::RequireSha256)
            .await
            .unwrap();
        assert_eq!(
            s_inst.binary_path,
            apps_dir.join("skylark").join("0.0.1").join("Skylark.exe")
        );
        assert!(installer.resolve_mcp_command("skylark").unwrap().is_none());
        let root = tmp.path().join("ws");
        assert!(default_artcraft_mcp_args("skylark", &s_inst.binary_path, &root, &root).is_empty());

        // 2. ctdozlite zip containing versioned portable executable
        let zalo_zip = tmp.path().join("ctdozlite-0.1.6-portable-windows-x86_64.zip");
        let mut zbuf = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut zbuf);
            let opts = zip::write::SimpleFileOptions::default();
            let bin_in_zip = if cfg!(windows) {
                "ctdozlite-0.1.6-portable-windows-x86_64.exe"
            } else {
                "ctdozlite-0.1.6-linux-x86_64"
            };
            zw.start_file(bin_in_zip, opts).unwrap();
            zw.write_all(b"ctdozlite-bin").unwrap();
            zw.start_file("README.md", opts).unwrap();
            zw.write_all(b"# readme").unwrap();
            zw.finish().unwrap();
        }
        let zbytes = zbuf.into_inner();
        fs::write(&zalo_zip, &zbytes).unwrap();
        let zalo_entry = AppManifestEntry {
            app: "zalo".to_string(),
            version: "0.1.6".to_string(),
            display_name: Some("Zalo Lite".to_string()),
            repo: Some("cuongdm75/ctdozlite".to_string()),
            upstream_repo: Some("ctdoteam1110/ctdozlite".to_string()),
            asset_stem: Some("ctdozlite".to_string()),
            mcp_args: vec!["--mcp".to_string()],
            ..Default::default()
        };
        let zalo_rel = ResolvedRelease {
            app: "zalo".to_string(),
            version: "0.1.6".to_string(),
            tag: "v0.1.6".to_string(),
            repo: "ctdoteam1110/ctdozlite".to_string(),
            source_kind: "upstream".to_string(),
            asset_name: "ctdozlite-0.1.6-portable-windows-x86_64.zip".to_string(),
            download_url: make_file_url(&zalo_zip),
            sha256: Some(sha256_hex(&zbytes)),
            binary_name: if cfg!(windows) {
                "ctdozlite.exe".to_string()
            } else {
                "ctdozlite".to_string()
            },
        };
        let z_inst = installer
            .install_resolved_release(&zalo_entry, &zalo_rel, ChecksumPolicy::RequireSha256)
            .await
            .unwrap();
        assert!(z_inst.binary_path.is_file());
        let cmd = installer.resolve_mcp_command("zalo").unwrap().unwrap();
        assert_eq!(cmd.args, vec!["--mcp".to_string()]);
        assert_eq!(resolve_gui_sibling(&z_inst.binary_path), Some(z_inst.binary_path.clone()));
    }

    #[test]
    fn is_newer_version_handles_prefixes_prereleases_and_local() {
        assert!(is_newer_version("0.19.0", "0.20.1"));
        assert!(is_newer_version("0.20.1", "v0.20.2"));
        assert!(is_newer_version("v0.20.1", "wordcraft-v0.21.0"));
        assert!(is_newer_version("local", "0.0.1"));
        assert!(is_newer_version("0.20.1-rc1", "0.20.1"));
        assert!(!is_newer_version("0.20.1", "v0.20.1"));
        assert!(!is_newer_version("0.20.1", "0.20.1-rc1"));
        assert!(!is_newer_version("0.21.0", "0.20.1"));
        assert!(!is_newer_version("0.20.1", "local"));
    }

    #[tokio::test]
    async fn resolve_latest_release_falls_back_to_manifest_targets_and_installs() {
        let tmp = TempDir::new().unwrap();
        let apps_dir = tmp.path().join("apps");
        let bin_path = tmp.path().join("customcraft-cli.exe");
        let payload = b"custom-manifest-fallback-bin";
        fs::write(&bin_path, payload).unwrap();
        let sha = sha256_hex(payload);

        let mut targets = BTreeMap::new();
        targets.insert(
            current_os_key().to_string(),
            OsArtifact {
                url: make_file_url(&bin_path),
                sha256: sha.clone(),
                binary_name: Some("customcraft-cli.exe".to_string()),
            },
        );
        let manifest = AppManifest {
            apps: vec![AppManifestEntry {
                app: "custom".to_string(),
                version: "1.2.3".to_string(),
                display_name: Some("CustomCraft".to_string()),
                repo: None,
                upstream_repo: None,
                asset_stem: Some("customcraft".to_string()),
                mcp_args: vec!["mcp".to_string()],
                targets,
            }],
            extra_apps: Vec::new(),
        };

        let installer = CraftInstaller::new(apps_dir);
        let (installed, resolved) = installer
            .install_latest_from_manifest(&manifest, "custom", ChecksumPolicy::RequireSha256)
            .await
            .unwrap();
        assert_eq!(resolved.source_kind, "manifest");
        assert_eq!(resolved.version, "1.2.3");
        assert_eq!(installed.version, "1.2.3");
        assert_eq!(installed.sha256, sha);
        assert_eq!(installed.release_source.as_deref(), Some("manifest"));
        assert!(installed.binary_path.is_file());
    }

    #[test]
    fn bundled_manifest_cad_windows_sha256_is_valid_64_hex_and_fig_never_headless_without_roots() {
        let manifest = AppManifest::bundled().unwrap();
        let cad = manifest.find_entry("cad").unwrap();
        let cad_win = cad.targets.get("windows").unwrap();
        assert_eq!(
            cad_win.sha256,
            "feb51315b88eb119a99de760734ce3dc9a10c611a5fbf7670eaeefaf6fa28bdf"
        );
        for entry in manifest.all_entries() {
            for (os, target) in &entry.targets {
                if !target.sha256.trim().is_empty() {
                    assert_eq!(
                        target.sha256.trim().len(),
                        64,
                        "invalid sha256 length for {} ({os})",
                        entry.app
                    );
                    assert!(
                        target.sha256.trim().chars().all(|c| c.is_ascii_hexdigit()),
                        "non-hex sha256 for {} ({os})",
                        entry.app
                    );
                }
            }
        }

        let tmp = TempDir::new().unwrap();
        let fig_bin = tmp.path().join("figcraft-cli.exe");
        fs::write(&fig_bin, b"fig").unwrap();
        let empty = Path::new("");
        let root = tmp.path().join("ws");

        let no_read = default_artcraft_mcp_args("fig", &fig_bin, empty, &root);
        assert!(!no_read.iter().any(|a| a == "--headless"));
        let no_write = default_artcraft_mcp_args("fig", &fig_bin, &root, empty);
        assert!(!no_write.iter().any(|a| a == "--headless"));

        let stripped = sanitize_artcraft_mcp_args(
            "fig",
            &["mcp".to_string(), "--headless".to_string()],
        );
        assert_eq!(stripped, vec!["mcp".to_string()]);

        let installer = CraftInstaller::new(tmp.path().join("apps"));
        installer
            .register_local_binary(
                "fig",
                &fig_bin,
                vec!["mcp".to_string(), "--headless".to_string()],
                Some("0.20.0".to_string()),
            )
            .unwrap();
        let resolved_missing_roots = installer.resolve_mcp_command("fig").unwrap().unwrap();
        assert!(!resolved_missing_roots.args.iter().any(|a| a == "--headless"));

        installer
            .register_local_binary(
                "fig",
                &fig_bin,
                vec![
                    "mcp".to_string(),
                    "--headless".to_string(),
                    "--automation-read-root".to_string(),
                    root.to_string_lossy().to_string(),
                    "--automation-write-root".to_string(),
                    root.to_string_lossy().to_string(),
                ],
                Some("0.20.0".to_string()),
            )
            .unwrap();
        let resolved_with_roots = installer.resolve_mcp_command("fig").unwrap().unwrap();
        assert!(resolved_with_roots.args.iter().any(|a| a == "--headless"));
    }

    #[test]
    fn select_best_asset_prefers_full_app_over_cli_and_excludes_pdb() {
        // Windows: full non-CLI zip beats CLI-only zip; .pdb.zip is always excluded.
        let solid_files = vec![
            "solidcraft-0.66.0-windows-x64.pdb.zip".to_string(),
            "solidcraft-cli-0.66.0-windows-x64.zip".to_string(),
            "solidcraft-0.66.0-windows-x64.zip".to_string(),
        ];
        assert_eq!(
            select_best_asset("solidcraft", &solid_files, "windows", "x86_64").as_deref(),
            Some("solidcraft-0.66.0-windows-x64.zip")
        );

        let pdb_and_cli_only = vec![
            "solidcraft-0.66.0-windows-x64.pdb.zip".to_string(),
            "solidcraft-cli-0.66.0-windows-x64.zip".to_string(),
        ];
        assert_eq!(
            select_best_asset("solidcraft", &pdb_and_cli_only, "windows", "x86_64").as_deref(),
            Some("solidcraft-cli-0.66.0-windows-x64.zip")
        );
        assert_eq!(
            select_best_full_app_asset("solidcraft", &pdb_and_cli_only, "windows", "x86_64"),
            None,
            "full-app selector must reject both .pdb.zip and -cli- zip"
        );

        // macOS: full non-CLI zip beats -cli- zip when both exist.
        let mac_both = vec![
            "stencilcraft-cli-0.1.0-macos-aarch64.zip".to_string(),
            "stencilcraft-0.1.0-nightly-macos-aarch64-nightly.zip".to_string(),
        ];
        assert_eq!(
            select_best_asset("stencilcraft", &mac_both, "macos", "aarch64").as_deref(),
            Some("stencilcraft-0.1.0-nightly-macos-aarch64-nightly.zip")
        );

        // Linux: full tarball beats -cli- tarball for pdfcraft.
        let pdf_linux = vec![
            "pdfcraft-cli-0.23.2-linux-x86_64.tar.gz".to_string(),
            "pdfcraft-0.23.2-linux-x86_64.tar.gz".to_string(),
        ];
        assert_eq!(
            select_best_asset("pdfcraft", &pdf_linux, "linux", "x86_64").as_deref(),
            Some("pdfcraft-0.23.2-linux-x86_64.tar.gz")
        );
        assert_eq!(
            select_best_full_app_asset(
                "pdfcraft",
                &["pdfcraft-cli-0.23.2-linux-x86_64.tar.gz".to_string()],
                "linux",
                "x86_64"
            ),
            None
        );
    }

    #[tokio::test]
    async fn pdfcraft_fork_cli_only_hydrates_full_app_from_companion_preserving_fork_cli() {
        use std::io::Write;
        let tmp = TempDir::new().unwrap();
        let apps_dir = tmp.path().join("apps");

        let cli_name = if cfg!(windows) {
            "pdfcraft-cli.exe"
        } else {
            "pdfcraft-cli"
        };
        let gui_name = if cfg!(windows) {
            "pdfcraft.exe"
        } else {
            "pdfcraft"
        };

        // 1. Fork CLI-only archive (mirrors cuongdm75/pdfcraft v0.23.1-vector.1)
        let fork_zip = tmp.path().join("pdfcraft-0.23.1-vector.1-windows-x86_64.zip");
        let mut fbuf = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut fbuf);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file(cli_name, opts).unwrap();
            zw.write_all(b"fork-pdfcraft-cli-224-tools-vectors-dxf").unwrap();
            zw.finish().unwrap();
        }
        let fork_bytes = fbuf.into_inner();
        fs::write(&fork_zip, &fork_bytes).unwrap();
        let fork_sha = sha256_hex(&fork_bytes);

        // 2. Companion full-app portable archive (mirrors storytold/pdfcraft v0.23.2)
        let full_zip = tmp.path().join("pdfcraft-0.23.2-windows-x64-portable.zip");
        let mut ubuf = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut ubuf);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file(format!("pdfcraft-0.23.2/{gui_name}"), opts).unwrap();
            zw.write_all(b"upstream-pdfcraft-gui-desktop").unwrap();
            zw.start_file(format!("pdfcraft-0.23.2/{cli_name}"), opts).unwrap();
            zw.write_all(b"upstream-pdfcraft-cli-217-tools").unwrap();
            zw.start_file("pdfcraft-0.23.2/models/ocr.bin", opts).unwrap();
            zw.write_all(b"ocr-model-weights").unwrap();
            zw.finish().unwrap();
        }
        let full_bytes = ubuf.into_inner();
        fs::write(&full_zip, &full_bytes).unwrap();
        let full_sha = sha256_hex(&full_bytes);

        let mut targets = BTreeMap::new();
        targets.insert(
            current_os_key().to_string(),
            OsArtifact {
                url: make_file_url(&full_zip),
                sha256: full_sha.clone(),
                binary_name: Some(cli_name.to_string()),
            },
        );
        let entry = AppManifestEntry {
            app: "pdf".to_string(),
            version: "0.23.2".to_string(),
            display_name: Some("PdfCraft".to_string()),
            repo: Some("cuongdm75/pdfcraft".to_string()),
            upstream_repo: None,
            asset_stem: Some("pdfcraft".to_string()),
            mcp_args: vec!["mcp".to_string()],
            targets,
        };
        let fork_resolved = ResolvedRelease {
            app: "pdf".to_string(),
            version: "0.23.1-vector.1".to_string(),
            tag: "v0.23.1-vector.1".to_string(),
            repo: "cuongdm75/pdfcraft".to_string(),
            source_kind: "fork".to_string(),
            asset_name: "pdfcraft-0.23.1-vector.1-windows-x86_64.zip".to_string(),
            download_url: make_file_url(&fork_zip),
            sha256: Some(fork_sha.clone()),
            binary_name: cli_name.to_string(),
        };

        let installer = CraftInstaller::new(apps_dir.clone());
        let installed = installer
            .install_resolved_release(&entry, &fork_resolved, ChecksumPolicy::RequireSha256)
            .await
            .unwrap();

        let install_dir = apps_dir.join("pdf").join("0.23.1-vector.1");
        assert_eq!(installed.version, "0.23.1-vector.1");
        assert_eq!(installed.release_source.as_deref(), Some("fork"));
        assert_eq!(installed.companion_version.as_deref(), Some("0.23.2"));
        assert_eq!(installed.binary_path, install_dir.join(cli_name));
        assert_eq!(installed.gui_binary_path, Some(install_dir.join(gui_name)));
        // Fork CLI binary must be preserved on top of companion full-app base
        assert_eq!(
            fs::read(&installed.binary_path).unwrap(),
            b"fork-pdfcraft-cli-224-tools-vectors-dxf"
        );
        // Full desktop GUI binary and OCR models from companion must be installed alongside CLI
        assert_eq!(
            fs::read(install_dir.join(gui_name)).unwrap(),
            b"upstream-pdfcraft-gui-desktop"
        );
        assert_eq!(
            fs::read(install_dir.join("models").join("ocr.bin")).unwrap(),
            b"ocr-model-weights"
        );
        assert_eq!(
            resolve_gui_sibling(&installed.binary_path),
            Some(install_dir.join(gui_name))
        );
        assert!(installer.is_full_app_installed("pdf"));

        // Tampered companion SHA-256 must fail with ChecksumMismatch
        let mut bad_entry = entry.clone();
        bad_entry.targets.get_mut(current_os_key()).unwrap().sha256 =
            "0000000000000000000000000000000000000000000000000000000000000000".to_string();
        let err = installer
            .install_resolved_release(&bad_entry, &fork_resolved, ChecksumPolicy::RequireSha256)
            .await
            .unwrap_err();
        assert!(matches!(err, InstallerError::ChecksumMismatch { .. }));
    }

    #[test]
    fn bundled_manifest_all_24_craft_apps_target_full_packages_and_gui_expectations() {
        let manifest = AppManifest::bundled().unwrap();
        assert_eq!(manifest.all_entries().count(), 24);

        for entry in manifest.all_entries() {
            if entry.app == "skylark" {
                assert!(!expects_gui_sibling(&entry.app));
                let win = entry.targets.get("windows").unwrap();
                assert!(win.url.contains("portable.zip"));
                continue;
            }
            if entry.app == "zalo" {
                assert!(!expects_gui_sibling(&entry.app));
                assert!(entry.targets.contains_key("windows"));
                assert!(entry.targets.contains_key("linux"));
                continue;
            }

            // All 22 ArtCraft suite apps expect a GUI desktop sibling and must have full-app
            // Windows & Linux packages (never CLI-only) in the bundled manifest.
            assert!(
                expects_gui_sibling(&entry.app),
                "{} should expect GUI sibling",
                entry.app
            );
            for os in ["windows", "linux"] {
                let target = entry.targets.get(os).unwrap_or_else(|| {
                    panic!("missing {os} target for bundled app `{}`", entry.app)
                });
                let asset = target
                    .url
                    .rsplit('/')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                assert!(
                    !is_cli_only_asset_name(&asset),
                    "bundled {os} target for `{}` must be full app, got CLI-only `{asset}`",
                    entry.app
                );
                assert_eq!(
                    target.sha256.len(),
                    64,
                    "missing verified sha256 for `{}` ({os})",
                    entry.app
                );
            }
            assert!(
                entry.targets.contains_key("macos"),
                "missing macos target for bundled app `{}`",
                entry.app
            );
        }
    }

    #[test]
    fn bfu19_bfu21_solid_vector_photo_args_and_strip_verbatim_prefix() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        let extra = tmp.path().join("extra");
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&extra).unwrap();

        // std::fs::canonicalize emits `\\?\` on Windows; format_mcp_root_arg must strip it via dunce.
        let canon_ws = fs::canonicalize(&ws).unwrap();
        let canon_extra = fs::canonicalize(&extra).unwrap();
        let expected_ws = dunce::canonicalize(&ws)
            .unwrap()
            .to_string_lossy()
            .to_string();
        let expected_extra = dunce::canonicalize(&extra)
            .unwrap()
            .to_string_lossy()
            .to_string();
        assert!(!expected_ws.starts_with(r"\\?\"));
        assert!(!expected_extra.starts_with(r"\\?\"));

        // BFU-19: solid uses repeatable --allow-path (no --automation-*-root)
        let solid_bin = tmp.path().join("solidcraft-cli.exe");
        let solid_single = default_artcraft_mcp_args("solid", &solid_bin, &canon_ws, &canon_ws);
        assert_eq!(
            solid_single,
            vec![
                "mcp".to_string(),
                "--allow-path".to_string(),
                expected_ws.clone(),
            ]
        );
        let solid_multi = default_artcraft_mcp_args_with_roots(
            "solid",
            &solid_bin,
            &[canon_ws.clone(), canon_extra.clone()],
            &canon_ws,
        );
        assert_eq!(
            solid_multi,
            vec![
                "mcp".to_string(),
                "--allow-path".to_string(),
                expected_ws.clone(),
                "--allow-path".to_string(),
                expected_extra.clone(),
            ]
        );
        assert_eq!(
            default_artcraft_mcp_args("solid", &solid_bin, Path::new(""), Path::new("")),
            vec!["mcp".to_string()]
        );

        // BFU-19: vector passes explicit --headless along with roots
        let vector_bin = tmp.path().join("vectorcraft-cli.exe");
        let vector_args = default_artcraft_mcp_args_with_roots(
            "vector",
            &vector_bin,
            &[canon_ws.clone(), canon_extra.clone()],
            &canon_ws,
        );
        assert_eq!(
            vector_args,
            vec![
                "mcp".to_string(),
                "--headless".to_string(),
                "--automation-read-root".to_string(),
                expected_ws.clone(),
                "--automation-read-root".to_string(),
                expected_extra.clone(),
                "--automation-write-root".to_string(),
                expected_ws.clone(),
            ]
        );
        assert_eq!(
            default_artcraft_mcp_args("vector", &vector_bin, Path::new(""), Path::new("")),
            vec!["mcp".to_string(), "--headless".to_string()]
        );

        // BFU-21: photo supports repeatable --automation-read-root and single --automation-write-root
        let photo_bin = tmp.path().join("photocraft-cli.exe");
        let photo_args = default_artcraft_mcp_args_with_roots(
            "photo",
            &photo_bin,
            &[canon_ws.clone(), canon_extra.clone()],
            &canon_ws,
        );
        assert_eq!(
            photo_args,
            vec![
                "mcp".to_string(),
                "--automation-read-root".to_string(),
                expected_ws.clone(),
                "--automation-read-root".to_string(),
                expected_extra.clone(),
                "--automation-write-root".to_string(),
                expected_ws.clone(),
            ]
        );
        assert_eq!(
            default_artcraft_mcp_args("photo", &photo_bin, Path::new(""), Path::new("")),
            vec!["mcp".to_string()]
        );

        // Verify zero `\\?\` prefixes across all multi-root apps
        for (app, bin_name) in [
            ("cad", "cadcraft-cli.exe"),
            ("deck", "deckcraft-cli.exe"),
            ("fig", "figcraft-cli.exe"),
            ("effect", "effectcraft-cli.exe"),
            ("photo", "photocraft-cli.exe"),
            ("vector", "vectorcraft-cli.exe"),
            ("solid", "solidcraft-cli.exe"),
        ] {
            let args = default_artcraft_mcp_args_with_roots(
                app,
                &tmp.path().join(bin_name),
                &[canon_ws.clone(), canon_extra.clone()],
                &canon_ws,
            );
            for arg in &args {
                assert!(
                    !arg.starts_with(r"\\?\"),
                    "verbatim prefix leaked for {app}: {arg}"
                );
            }
        }
    }

    #[test]
    fn bfu20_deck_and_fallback_empty_root_return_bare_mcp() {
        let tmp = TempDir::new().unwrap();
        let deck_bin = tmp.path().join("deckcraft-cli.exe");
        let root = tmp.path().join("ws");
        let empty = Path::new("");

        assert_eq!(
            default_artcraft_mcp_args("deck", &deck_bin, empty, empty),
            vec!["mcp".to_string()]
        );
        assert_eq!(
            default_artcraft_mcp_args("deck", &deck_bin, empty, &root),
            vec!["mcp".to_string()]
        );
        assert_eq!(
            default_artcraft_mcp_args("deck", &deck_bin, &root, empty),
            vec!["mcp".to_string()]
        );
    }

    #[test]
    fn bfu20_probe_command_handles_verbose_output_without_pipe_deadlock() {
        #[cfg(windows)]
        let (bin, args): (PathBuf, Vec<&str>) = {
            let sys_root =
                std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
            let ps = PathBuf::from(sys_root)
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe");
            (
                ps,
                vec![
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "[Console]::Write('A' * 131072); [Console]::WriteLine('--automation-read-root')",
                ],
            )
        };
        #[cfg(not(windows))]
        let (bin, args): (PathBuf, Vec<&str>) = (
            PathBuf::from("/bin/sh"),
            vec![
                "-c",
                "dd if=/dev/zero bs=1024 count=128 2>/dev/null | tr '\\0' 'A'; echo --automation-read-root",
            ],
        );

        let out = run_probe_command(&bin, &args, Duration::from_secs(10))
            .expect("verbose probe should complete without pipe deadlock");
        assert!(out.success);
        assert!(out.combined_output.len() >= 131_072);
        assert!(out.combined_output.contains("--automation-read-root"));
    }

    #[test]
    fn bfu20_concurrent_register_local_binary_preserves_all_entries() {
        let tmp = TempDir::new().unwrap();
        let apps_dir = tmp.path().join("apps");
        let count = 8usize;
        let mut bins = Vec::new();
        let mut expected_shas = Vec::new();
        for i in 0..count {
            let bin_path = tmp.path().join(format!("app{i}craft-cli.exe"));
            let payload = format!("binary-payload-for-app-{i}-{}", "x".repeat(4096));
            fs::write(&bin_path, payload.as_bytes()).unwrap();
            expected_shas.push(sha256_hex(payload.as_bytes()));
            bins.push((format!("app{i}"), bin_path));
        }

        let mut handles = Vec::new();
        for (app_name, bin_path) in bins {
            let dir = apps_dir.clone();
            handles.push(std::thread::spawn(move || {
                let installer = CraftInstaller::new(dir);
                installer
                    .register_local_binary(
                        &app_name,
                        &bin_path,
                        vec!["mcp".to_string()],
                        Some("1.0.0".to_string()),
                    )
                    .unwrap();
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        let installer = CraftInstaller::new(apps_dir);
        let reg = installer.load_registry().unwrap();
        assert_eq!(reg.apps.len(), count);
        for (i, expected_sha) in expected_shas.iter().enumerate() {
            let entry = reg.apps.get(&format!("app{i}")).unwrap();
            assert_eq!(&entry.sha256, expected_sha);
        }
    }

    #[tokio::test]
    async fn bfu20_sha256sums_fallback_and_timeout() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let good_hash = "a".repeat(64);
        let body = format!("{good_hash}  wordcraft-0.22.0-windows-x64-portable.zip\n");

        // 1. Server returns 404 for SHA256SUMS.txt and 200 for SHA256SUMS
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let body_clone = body.clone();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut req_buf = [0u8; 1024];
                let n = sock.read(&mut req_buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&req_buf[..n]);
                if req.starts_with("GET /SHA256SUMS.txt ") {
                    let _ = sock
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                } else {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body_clone.len(),
                        body_clone
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            }
        });

        let client = shared_http_client().unwrap();
        let pairs = fetch_sha256sums_candidates(
            client,
            &format!("http://{addr}"),
            Duration::from_secs(3),
        )
        .await
        .expect("should fall back from 404 SHA256SUMS.txt to SHA256SUMS");
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].0, good_hash);
        assert_eq!(pairs[0].1, "wordcraft-0.22.0-windows-x64-portable.zip");
        let _ = server.await;

        // 2. Stalling server triggers timeout cleanly
        let stall_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stall_addr = stall_listener.local_addr().unwrap();
        let stall_server = tokio::spawn(async move {
            let mut held = Vec::new();
            for _ in 0..3 {
                if let Ok((sock, _)) = stall_listener.accept().await {
                    held.push(sock);
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
            drop(held);
        });
        let started = Instant::now();
        let err = fetch_sha256sums_candidates(
            client,
            &format!("http://{stall_addr}"),
            Duration::from_millis(150),
        )
        .await
        .unwrap_err();
        assert!(!err.is_empty());
        assert!(started.elapsed() < Duration::from_secs(3));
        stall_server.abort();
    }

    #[test]
    fn bfu20_rejects_ntfs_ads_reserved_names_and_formats_sharing_violation() {
        // NTFS Alternate Data Streams on nested segments must be rejected
        assert!(matches!(
            sanitize_archive_rel_path("dir/a.exe:ads"),
            Err(InstallerError::PathTraversal(_))
        ));
        assert!(matches!(
            sanitize_archive_rel_path("sub/file.txt:Zone.Identifier"),
            Err(InstallerError::PathTraversal(_))
        ));
        assert!(matches!(
            validate_link_target(Path::new("sub/link"), "target/file:ads", false),
            Err(InstallerError::PathTraversal(_))
        ));

        // Windows reserved device names must be rejected
        for bad in ["CON", "NUL.txt", "dir/aux.json", "sub/COM1.exe", "LPT9"] {
            assert!(
                matches!(
                    sanitize_archive_rel_path(bad),
                    Err(InstallerError::PathTraversal(_))
                ),
                "expected PathTraversal for reserved name `{bad}`"
            );
        }

        // Zip extraction rejects ADS entry
        let tmp = TempDir::new().unwrap();
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("dir/a.exe:ads", opts).unwrap();
            zw.write_all(b"evil-ads").unwrap();
            zw.finish().unwrap();
        }
        let err = extract_zip_to_dir(&buf.into_inner(), tmp.path()).unwrap_err();
        assert!(matches!(err, InstallerError::PathTraversal(_)));

        // Actionable error text on Windows sharing violation (os error 32) and access denied (5)
        let err32 = format_rename_error(
            Path::new("staging"),
            Path::new("install"),
            std::io::Error::from_raw_os_error(32),
        );
        let msg32 = err32.to_string();
        assert!(msg32.contains("sharing violation") || msg32.contains("os error 32"));
        assert!(msg32.contains("close any running instances"));

        let err5 = format_rename_error(
            Path::new("staging"),
            Path::new("install"),
            std::io::Error::from_raw_os_error(5),
        );
        let msg5 = err5.to_string();
        assert!(msg5.contains("access denied") || msg5.contains("os error 5"));
        assert!(msg5.contains("close any running instances"));
    }

    #[test]
    fn bfu24_manifest_parse_errors_prerelease_numeric_lock_and_raw_rename() {
        // 1. Preserve TOML & JSON parse error details
        let toml_err = AppManifest::parse_str("[[apps]\nbroken = [").unwrap_err();
        let toml_msg = toml_err.to_string();
        assert!(
            toml_msg.contains("invalid TOML manifest") && !toml_msg.ends_with("expected TOML or JSON manifest"),
            "unexpected TOML error: {toml_msg}"
        );
        let json_err = AppManifest::parse_str("{\"apps\": [}").unwrap_err();
        let json_msg = json_err.to_string();
        assert!(
            json_msg.contains("invalid JSON manifest") && !json_msg.ends_with("expected TOML or JSON manifest"),
            "unexpected JSON error: {json_msg}"
        );

        // 2. Numeric prerelease comparison: alpha.10 > alpha.2
        assert!(is_newer_version("1.0.0-alpha.2", "1.0.0-alpha.10"));
        assert!(!is_newer_version("1.0.0-alpha.10", "1.0.0-alpha.2"));
        assert!(is_newer_version("0.23.1-vector.2", "0.23.1-vector.10"));
        assert!(!is_newer_version("0.23.1-vector.10", "0.23.1-vector.2"));
        assert_eq!(
            compare_version_dirs_desc(Path::new("1.0.0-alpha.10"), Path::new("1.0.0-alpha.2")),
            Ordering::Less
        );
        assert_eq!(
            compare_version_dirs_desc(Path::new("1.0.0"), Path::new("1.0.0-alpha.10")),
            Ordering::Less
        );

        // 3. OS file lock mutual exclusion
        let tmp = TempDir::new().unwrap();
        let apps_dir = tmp.path().join("apps");
        let guard = acquire_registry_lock(&apps_dir).unwrap();
        let probe_file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(apps_dir.join("installed.json.lock"))
            .unwrap();
        assert!(matches!(
            probe_file.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        drop(guard);
        probe_file.try_lock().expect("lock should be released after guard drops");
        probe_file.unlock().unwrap();

        // 4. Raw binary extraction renames archive_path into staging_dir (zero-copy move)
        let dl_path = tmp.path().join(".download-raw.tmp");
        let staging_dir = tmp.path().join("staging");
        fs::create_dir_all(&staging_dir).unwrap();
        fs::write(&dl_path, b"raw-binary-bytes").unwrap();
        let resolved = ResolvedRelease {
            app: "custom".to_string(),
            version: "1.0.0".to_string(),
            tag: "v1.0.0".to_string(),
            repo: String::new(),
            source_kind: "manifest".to_string(),
            asset_name: "custom-cli.exe".to_string(),
            download_url: make_file_url(&dl_path),
            sha256: None,
            binary_name: "custom-cli.exe".to_string(),
        };
        extract_release_file_to_staging(&resolved, &dl_path, &staging_dir).unwrap();
        assert!(!dl_path.exists(), "raw binary should be moved via rename");
        assert_eq!(
            fs::read(staging_dir.join("custom-cli.exe")).unwrap(),
            b"raw-binary-bytes"
        );
    }

    #[test]
    fn zalo_prefers_session_bearing_dir_over_empty_newer_version() {
        let tmp = TempDir::new().unwrap();
        let apps_dir = tmp.path().join("apps");
        let v018 = apps_dir.join("zalo").join("0.1.8");
        let v021 = apps_dir.join("zalo").join("0.2.1");
        fs::create_dir_all(v018.join("accounts")).unwrap();
        fs::create_dir_all(&v021).unwrap();

        let bin_018 = v018.join("ctdozlite-0.1.8-portable-windows-x86_64.exe");
        let bin_021 = v021.join("ctdozlite-0.2.1-portable-windows-x86_64.exe");
        fs::write(&bin_018, b"ctdoz-018").unwrap();
        fs::write(&bin_021, b"ctdoz-021").unwrap();

        // 0.1.8 holds real session.json + non-empty accounts/*_history.db
        fs::write(v018.join("session.json"), br#"{"uid":"123"}"#).unwrap();
        fs::write(v018.join("accounts").join("123_history.db"), b"sqlite-data").unwrap();

        // 0.2.1 only has a 0-byte zalo_history.db and no session.json/accounts
        fs::write(v021.join("zalo_history.db"), b"").unwrap();

        assert!(has_zalo_session_data(&v018));
        assert!(!has_zalo_session_data(&v021));

        let installer = CraftInstaller::new(apps_dir.clone());
        let discovered = installer.discover_local_binary("zalo").unwrap();
        assert_eq!(discovered, bin_018);

        let preferred_dir = find_preferred_zalo_data_dir(&apps_dir, Some(&bin_021)).unwrap();
        assert_eq!(preferred_dir, v018);

        let args = zalo_mcp_args_for_binary(&bin_021, &apps_dir);
        assert_eq!(
            args,
            vec![
                "--mcp".to_string(),
                "--data-dir".to_string(),
                v018.to_string_lossy().to_string(),
            ]
        );
    }

    #[test]
    fn zalo_mcp_args_omits_data_dir_when_no_session_exists() {
        let tmp = TempDir::new().unwrap();
        let apps_dir = tmp.path().join("apps");
        let v021 = apps_dir.join("zalo").join("0.2.1");
        fs::create_dir_all(&v021).unwrap();
        let bin_021 = v021.join("ctdozlite-0.2.1-portable-windows-x86_64.exe");
        fs::write(&bin_021, b"ctdoz-021").unwrap();
        fs::write(v021.join("zalo_history.db"), b"").unwrap();

        assert!(!has_zalo_session_data(&v021));
        assert_eq!(
            zalo_mcp_args_for_binary(&bin_021, &apps_dir),
            vec!["--mcp".to_string()]
        );
    }

    #[test]
    fn register_local_binary_skips_version_probe_for_zalo() {
        let tmp = TempDir::new().unwrap();
        let apps_dir = tmp.path().join("apps");
        let bin = tmp.path().join("ctdozlite.exe");
        // Not a valid executable; if register_local_binary attempted to spawn `--version` it
        // would stall/fail or return something other than "local" on a real probe binary.
        #[cfg(windows)]
        {
            fs::write(&bin, b"@echo off\r\necho 9.9.9\r\n").unwrap();
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::write(&bin, b"#!/bin/sh\necho 9.9.9\n").unwrap();
            let mut perms = fs::metadata(&bin).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&bin, perms).unwrap();
        }
        let installer = CraftInstaller::new(apps_dir);
        let inst = installer
            .register_local_binary("zalo", &bin, vec!["--mcp".to_string()], None)
            .unwrap();
        assert_eq!(
            inst.version, "local",
            "zalo must never be spawned with --version during register_local_binary"
        );
    }

    #[cfg(windows)]
    #[test]
    fn parse_uninstall_registry_output_matches_target_app() {
        let sample = r#"
HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Uninstall\ctdozlite
    DisplayName    REG_SZ    Zalo Lite
    InstallLocation    REG_SZ    "C:\Apps\ctdozlite"
    DisplayIcon    REG_SZ    C:\Apps\ctdozlite\ctdozlite.exe,0

HKEY_LOCAL_MACHINE\Software\Microsoft\Windows\CurrentVersion\Uninstall\OtherApp
    DisplayName    REG_SZ    Other
    InstallLocation    REG_SZ    C:\Program Files\Other
"#;
        let found = parse_uninstall_registry_output(sample, &["ctdozlite", "zalo"]);
        assert_eq!(
            found,
            vec![
                PathBuf::from(r"C:\Apps\ctdozlite"),
                PathBuf::from(r"C:\Apps\ctdozlite\ctdozlite.exe"),
            ]
        );
    }
}
