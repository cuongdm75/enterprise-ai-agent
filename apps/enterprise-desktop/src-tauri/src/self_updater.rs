use std::cmp::Ordering;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::RwLock;
use std::time::{Duration, Instant};

use agent_runtime::AgentRuntime;
use agent_types::{DEFAULT_EAA_GITHUB_REPO, EaaUpdateConfig};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, State};
use tokio::io::AsyncWriteExt;

use crate::commands::AppRuntime;

pub const EAA_UPDATE_STATUS_EVENT: &str = "eaa-update-status";
const DEFAULT_CHANGELOG_MAX_ITEMS: usize = 8;
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(150);
const PROGRESS_EMIT_MIN_BYTES: u64 = 256 * 1024;
const HTTP_TIMEOUT: Duration = Duration::from_secs(300);
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EaaUpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub tag_name: String,
    pub release_name: String,
    pub release_url: String,
    pub published_at: Option<String>,
    pub changelog_items: Vec<String>,
    pub release_notes: String,
    pub asset_name: Option<String>,
    pub asset_download_url: Option<String>,
    pub asset_size_bytes: Option<u64>,
    pub sha256_expected: Option<String>,
    pub downloaded_path: Option<String>,
    pub update_available: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EaaUpdateEvent {
    pub phase: String,
    pub info: Option<EaaUpdateInfo>,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub error: Option<String>,
}

impl Default for EaaUpdateEvent {
    fn default() -> Self {
        Self {
            phase: "idle".to_string(),
            info: None,
            downloaded_bytes: 0,
            total_bytes: None,
            error: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EaaUpdateSettingsDto {
    pub enabled: bool,
    pub auto_download: bool,
    pub check_interval_mins: u64,
    pub github_repo: String,
    pub dismissed_version: Option<String>,
    pub current_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SaveEaaUpdateSettingsInput {
    pub enabled: bool,
    pub auto_download: bool,
    pub check_interval_mins: u64,
    pub github_repo: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct GitHubReleaseAsset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GitHubRelease {
    pub tag_name: String,
    #[serde(default)]
    pub name: Option<String>,
    pub html_url: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub assets: Vec<GitHubReleaseAsset>,
}

pub fn current_app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

fn normalize_version_str(raw: &str) -> String {
    raw.trim().trim_start_matches(['v', 'V']).trim().to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedSemver {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Option<String>,
}

fn parse_semver(raw: &str) -> ParsedSemver {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']).trim();
    let without_build = trimmed.split('+').next().unwrap_or("");
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) => {
            let p_trimmed = p.trim();
            (
                c,
                if p_trimmed.is_empty() {
                    None
                } else {
                    Some(p_trimmed.to_string())
                },
            )
        }
        None => (without_build, None),
    };

    let mut nums = core.split('.').map(|part| {
        let digits: String = part
            .trim()
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        digits.parse::<u64>().unwrap_or(0)
    });

    ParsedSemver {
        major: nums.next().unwrap_or(0),
        minor: nums.next().unwrap_or(0),
        patch: nums.next().unwrap_or(0),
        pre,
    }
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let a_parts: Vec<&str> = a.split('.').collect();
    let b_parts: Vec<&str> = b.split('.').collect();
    let max_len = a_parts.len().max(b_parts.len());

    for i in 0..max_len {
        match (a_parts.get(i), b_parts.get(i)) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ap), Some(bp)) => {
                let ord = match (ap.parse::<u64>(), bp.parse::<u64>()) {
                    (Ok(an), Ok(bn)) => an.cmp(&bn),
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
    Ordering::Equal
}

/// Compares `current` against `candidate` using SemVer ordering (`current.cmp(&candidate)`).
/// Returns `Ordering::Less` when `candidate` is newer than `current`.
pub fn compare_semver(current: &str, candidate: &str) -> Ordering {
    let cur = parse_semver(current);
    let cand = parse_semver(candidate);

    (cur.major, cur.minor, cur.patch)
        .cmp(&(cand.major, cand.minor, cand.patch))
        .then_with(|| match (&cur.pre, &cand.pre) {
            (None, None) => Ordering::Equal,
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some(a), Some(b)) => compare_prerelease(a, b),
        })
}

fn strip_bullet_prefix(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    for prefix in ["- ", "* ", "+ "] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return Some(rest.trim());
        }
    }
    // Match numbered lists like "1. foo" or "12) foo"
    let digit_count = trimmed.chars().take_while(|c| c.is_ascii_digit()).count();
    if digit_count > 0 {
        let after_digits = &trimmed[digit_count..];
        if let Some(rest) = after_digits
            .strip_prefix(". ")
            .or_else(|| after_digits.strip_prefix(") "))
        {
            return Some(rest.trim());
        }
    }
    None
}

fn is_skippable_changelog_line(trimmed: &str) -> bool {
    if trimmed.is_empty()
        || trimmed.starts_with('#')
        || trimmed.starts_with("<!--")
        || trimmed.starts_with("```")
        || trimmed == "---"
        || trimmed == "***"
        || trimmed == "___"
    {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("full changelog:")
        || lower.starts_with("**full changelog**")
        || lower.starts_with("checksums:")
        || lower.starts_with("sha256")
}

/// Extracts up to `max_items` concise changelog items from release markdown.
pub fn extract_lightweight_changelog(markdown: &str, max_items: usize) -> Vec<String> {
    if max_items == 0 {
        return Vec::new();
    }

    let mut items = Vec::new();
    let mut in_code_block = false;
    let mut fallback_lines = Vec::new();

    for raw_line in markdown.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            in_code_block = !in_code_block;
            continue;
        }
        if in_code_block || is_skippable_changelog_line(trimmed) {
            continue;
        }

        if let Some(bullet) = strip_bullet_prefix(trimmed) {
            let cleaned = bullet
                .strip_prefix("[ ] ")
                .or_else(|| bullet.strip_prefix("[x] "))
                .or_else(|| bullet.strip_prefix("[X] "))
                .unwrap_or(bullet)
                .trim();
            if !cleaned.is_empty() && !is_skippable_changelog_line(cleaned) {
                items.push(cleaned.to_string());
                if items.len() >= max_items {
                    return items;
                }
            }
        } else if !trimmed.starts_with('>') {
            fallback_lines.push(trimmed.to_string());
        }
    }

    if items.is_empty() {
        fallback_lines.truncate(max_items);
        return fallback_lines;
    }

    items
}

fn is_auxiliary_asset(name_lower: &str) -> bool {
    name_lower.contains("checksum")
        || name_lower.ends_with(".sha256")
        || name_lower.ends_with(".sig")
        || name_lower.ends_with(".asc")
        || name_lower.ends_with(".txt")
        || name_lower.ends_with(".json")
}

/// Selects the best installer asset for `target_os` (`"windows"`, `"macos"`, or `"linux"`).
pub fn select_platform_asset<'a>(
    assets: &'a [GitHubReleaseAsset],
    target_os: &str,
) -> Option<&'a GitHubReleaseAsset> {
    let candidates: Vec<&GitHubReleaseAsset> = assets
        .iter()
        .filter(|a| !is_auxiliary_asset(&a.name.to_ascii_lowercase()))
        .collect();

    match target_os.trim().to_ascii_lowercase().as_str() {
        "windows" => candidates
            .iter()
            .copied()
            .find(|a| {
                let n = a.name.to_ascii_lowercase();
                n.ends_with("-setup.exe") || n.ends_with("_setup.exe")
            })
            .or_else(|| {
                candidates
                    .iter()
                    .copied()
                    .find(|a| a.name.to_ascii_lowercase().ends_with(".exe"))
            })
            .or_else(|| {
                candidates
                    .iter()
                    .copied()
                    .find(|a| a.name.to_ascii_lowercase().ends_with(".msi"))
            }),
        "macos" | "darwin" => candidates
            .iter()
            .copied()
            .find(|a| a.name.to_ascii_lowercase().ends_with(".dmg"))
            .or_else(|| {
                candidates
                    .iter()
                    .copied()
                    .find(|a| a.name.to_ascii_lowercase().ends_with(".app.tar.gz"))
            }),
        "linux" => candidates
            .iter()
            .copied()
            .find(|a| a.name.to_ascii_lowercase().ends_with(".appimage"))
            .or_else(|| {
                candidates
                    .iter()
                    .copied()
                    .find(|a| a.name.to_ascii_lowercase().ends_with(".deb"))
            }),
        _ => None,
    }
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())
}

fn asset_basename(raw: &str) -> &str {
    let trimmed = raw.trim().trim_start_matches('*');
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
        .trim()
}

/// Parses a `sha256sum`-compatible text file and returns the expected lowercase 64-hex SHA-256 for `asset_name`.
pub fn parse_sha256_for_asset(checksums_text: &str, asset_name: &str) -> Option<String> {
    let target = asset_basename(asset_name);
    if target.is_empty() {
        return None;
    }

    for line in checksums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        // Standard `sha256sum` format: `<64-hex>  <filename>` or `<64-hex> *<filename>`
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        if let (Some(first), Some(rest)) = (parts.next(), parts.next()) {
            let hash = first.trim();
            let file_token = asset_basename(rest);
            if is_valid_sha256_hex(hash) && file_token == target {
                return Some(hash.to_ascii_lowercase());
            }
        }

        // BSD format: `SHA256 (<filename>) = <64-hex>`
        if let Some(after_prefix) = trimmed.strip_prefix("SHA256 (")
            && let Some((file_part, hash_part)) = after_prefix.split_once(") = ")
        {
            let hash = hash_part.trim();
            if is_valid_sha256_hex(hash) && asset_basename(file_part) == target {
                return Some(hash.to_ascii_lowercase());
            }
        }
    }

    None
}

fn is_checksum_asset(asset: &GitHubReleaseAsset) -> bool {
    let lower = asset.name.to_ascii_lowercase();
    lower == "checksums-sha256.txt"
        || lower == "sha256sums.txt"
        || lower == "sha256sums"
        || (lower.contains("checksum") && lower.ends_with(".txt"))
}

fn validate_github_repo(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() {
        return Ok(DEFAULT_EAA_GITHUB_REPO.to_string());
    }
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() != 2
        || parts[0].is_empty()
        || parts[1].is_empty()
        || parts.iter().any(|p| {
            p.chars()
                .any(|c| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
        })
    {
        return Err(format!(
            "Invalid GitHub repository '{trimmed}'. Expected 'owner/repo' format."
        ));
    }
    Ok(format!("{}/{}", parts[0], parts[1]))
}

fn sanitize_filename(name: &str) -> Result<String, String> {
    let base = Path::new(name)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .ok_or_else(|| format!("Invalid release asset filename: {name}"))?;
    Ok(base.to_string())
}

fn sanitize_version_dir(version: &str) -> String {
    let cleaned: String = normalize_version_str(version)
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "latest".to_string()
    } else {
        cleaned
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn compute_file_sha256(path: &Path) -> Result<String, String> {
    let mut file =
        fs::File::open(path).map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_encode(&hasher.finalize()))
}

fn existing_verified_download(
    updates_dir: &Path,
    latest_version: &str,
    asset_name: Option<&str>,
    asset_size: Option<u64>,
    sha256_expected: Option<&str>,
) -> Option<PathBuf> {
    let name = sanitize_filename(asset_name?).ok()?;
    let candidate = updates_dir
        .join(sanitize_version_dir(latest_version))
        .join(name);
    if !candidate.is_file() {
        return None;
    }
    if let Some(expected_sha) = sha256_expected {
        let actual = compute_file_sha256(&candidate).ok()?;
        if actual.eq_ignore_ascii_case(expected_sha) {
            return Some(candidate);
        }
        return None;
    }
    if let Some(expected_size) = asset_size {
        let meta = fs::metadata(&candidate).ok()?;
        if meta.len() == expected_size {
            return Some(candidate);
        }
        return None;
    }
    Some(candidate)
}

pub fn build_windows_update_script(
    installer_path: &Path,
    pid: u32,
    fallback_exe: Option<&Path>,
) -> Result<String, String> {
    let installer = installer_path.to_string_lossy();
    if installer.contains('"') || installer.contains('\n') || installer.contains('\r') {
        return Err("Installer path contains unsupported characters".to_string());
    }

    let fallback = fallback_exe
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    if fallback.contains('"') || fallback.contains('\n') || fallback.contains('\r') {
        return Err("Executable path contains unsupported characters".to_string());
    }

    let mut script = String::new();
    script.push_str("@echo off\r\n");
    script.push_str("setlocal\r\n");
    script.push_str(&format!("set \"INSTALLER={installer}\"\r\n"));
    script.push_str(
        "set \"APP_EXE=%LOCALAPPDATA%\\Enterprise AI Agent\\enterprise-desktop.exe\"\r\n",
    );
    script.push_str(&format!("set \"FALLBACK_EXE={fallback}\"\r\n"));
    script.push_str("for /L %%i in (1,1,15) do (\r\n");
    script.push_str(&format!(
        "  tasklist /FI \"PID eq {pid}\" 2>nul | find \"{pid}\" >nul\r\n"
    ));
    script.push_str("  if errorlevel 1 goto :run_installer\r\n");
    script.push_str("  ping -n 2 127.0.0.1 >nul\r\n");
    script.push_str(")\r\n");
    script.push_str(":run_installer\r\n");
    script.push_str("\"%INSTALLER%\" /S\r\n");
    script.push_str("if errorlevel 1 (\r\n");
    script.push_str("  start \"\" \"%INSTALLER%\"\r\n");
    script.push_str("  exit /b 1\r\n");
    script.push_str(")\r\n");
    script.push_str("if exist \"%APP_EXE%\" (\r\n");
    script.push_str("  start \"\" \"%APP_EXE%\"\r\n");
    script.push_str(") else if not \"%FALLBACK_EXE%\"==\"\" if exist \"%FALLBACK_EXE%\" (\r\n");
    script.push_str("  start \"\" \"%FALLBACK_EXE%\"\r\n");
    script.push_str(")\r\n");
    script.push_str("exit /b 0\r\n");
    Ok(script)
}

pub struct EaaSelfUpdater {
    client: reqwest::Client,
    state: RwLock<EaaUpdateEvent>,
    check_lock: tokio::sync::Mutex<()>,
    download_lock: tokio::sync::Mutex<()>,
    current_version: String,
    updates_dir: PathBuf,
}

impl Default for EaaSelfUpdater {
    fn default() -> Self {
        Self::new()
    }
}

impl EaaSelfUpdater {
    pub fn new() -> Self {
        let current_version = current_app_version();
        let user_agent = format!("enterprise-ai-agent/{current_version}");
        let client = reqwest::Client::builder()
            .user_agent(user_agent)
            .connect_timeout(HTTP_CONNECT_TIMEOUT)
            .timeout(HTTP_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Self {
            client,
            state: RwLock::new(EaaUpdateEvent::default()),
            check_lock: tokio::sync::Mutex::new(()),
            download_lock: tokio::sync::Mutex::new(()),
            current_version,
            updates_dir: std::env::temp_dir().join("eaa-updates"),
        }
    }

    pub fn current_status(&self) -> EaaUpdateEvent {
        self.state
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| EaaUpdateEvent::default())
    }

    fn set_and_emit(&self, app: Option<&AppHandle>, event: EaaUpdateEvent) -> EaaUpdateEvent {
        if let Ok(mut guard) = self.state.write() {
            *guard = event.clone();
        }
        if let Some(app_handle) = app {
            let _ = app_handle.emit(EAA_UPDATE_STATUS_EVENT, &event);
        }
        event
    }

    async fn fetch_latest_release(
        &self,
        repo: &str,
    ) -> Result<Option<GitHubRelease>, String> {
        let url = format!("https://api.github.com/repos/{repo}/releases/latest");
        let resp = self
            .client
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|e| format!("Failed to reach GitHub Releases: {e}"))?;

        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            // Distinguish "repo has 0 published releases" from "repo not found".
            let list_url = format!("https://api.github.com/repos/{repo}/releases?per_page=1");
            if let Ok(list_resp) = self
                .client
                .get(&list_url)
                .header("Accept", "application/vnd.github+json")
                .send()
                .await
                && list_resp.status().is_success()
            {
                return Ok(None);
            }
            return Err(format!("GitHub releases not found for '{repo}' (HTTP 404)"));
        }

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            let detail = body.chars().take(200).collect::<String>();
            return Err(format!("GitHub API returned {status}: {detail}"));
        }

        let release: GitHubRelease = resp
            .json()
            .await
            .map_err(|e| format!("Failed to parse GitHub release JSON: {e}"))?;
        Ok(Some(release))
    }

    async fn fetch_expected_sha256(
        &self,
        release: &GitHubRelease,
        asset_name: Option<&str>,
    ) -> Option<String> {
        let target_name = asset_name?;
        let checksum_asset = release.assets.iter().find(|a| is_checksum_asset(a))?;
        let resp = self
            .client
            .get(&checksum_asset.browser_download_url)
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let text = resp.text().await.ok()?;
        parse_sha256_for_asset(&text, target_name)
    }

    pub async fn check_for_updates(
        &self,
        app: &AppHandle,
        rt: &AgentRuntime,
        force: bool,
    ) -> Result<EaaUpdateEvent, String> {
        let _guard = self.check_lock.lock().await;

        let current_snapshot = self.current_status();
        if !force
            && matches!(
                current_snapshot.phase.as_str(),
                "downloading" | "installing" | "ready_to_install"
            )
        {
            return Ok(current_snapshot);
        }

        let cfg = rt.config_snapshot().eaa_update;
        let repo = match validate_github_repo(&cfg.github_repo) {
            Ok(r) => r,
            Err(err) => {
                if force {
                    self.set_and_emit(
                        Some(app),
                        EaaUpdateEvent {
                            phase: "error".to_string(),
                            info: current_snapshot.info,
                            downloaded_bytes: 0,
                            total_bytes: None,
                            error: Some(err.clone()),
                        },
                    );
                }
                return Err(err);
            }
        };

        self.set_and_emit(
            Some(app),
            EaaUpdateEvent {
                phase: "checking".to_string(),
                info: current_snapshot.info.clone(),
                downloaded_bytes: 0,
                total_bytes: None,
                error: None,
            },
        );

        let release = match self.fetch_latest_release(&repo).await {
            Ok(Some(rel)) => rel,
            Ok(None) => {
                let info = EaaUpdateInfo {
                    current_version: self.current_version.clone(),
                    latest_version: self.current_version.clone(),
                    tag_name: format!("v{}", self.current_version),
                    release_name: format!("Enterprise AI Agent v{}", self.current_version),
                    release_url: format!("https://github.com/{repo}/releases"),
                    published_at: None,
                    changelog_items: Vec::new(),
                    release_notes: String::new(),
                    asset_name: None,
                    asset_download_url: None,
                    asset_size_bytes: None,
                    sha256_expected: None,
                    downloaded_path: None,
                    update_available: false,
                };
                return Ok(self.set_and_emit(
                    Some(app),
                    EaaUpdateEvent {
                        phase: "up_to_date".to_string(),
                        info: Some(info),
                        downloaded_bytes: 0,
                        total_bytes: None,
                        error: None,
                    },
                ));
            }
            Err(err) => {
                let next_phase = if force { "error" } else { "idle" };
                self.set_and_emit(
                    Some(app),
                    EaaUpdateEvent {
                        phase: next_phase.to_string(),
                        info: current_snapshot.info,
                        downloaded_bytes: 0,
                        total_bytes: None,
                        error: if force { Some(err.clone()) } else { None },
                    },
                );
                return Err(err);
            }
        };

        let latest_version = normalize_version_str(&release.tag_name);
        let update_available =
            compare_semver(&self.current_version, &latest_version) == Ordering::Less;

        let asset = select_platform_asset(&release.assets, std::env::consts::OS);
        let asset_name = asset.map(|a| a.name.clone());
        let asset_download_url = asset.map(|a| a.browser_download_url.clone());
        let asset_size_bytes = asset.map(|a| a.size);
        let sha256_expected = self
            .fetch_expected_sha256(&release, asset_name.as_deref())
            .await;

        let release_notes = release.body.clone().unwrap_or_default();
        let changelog_items =
            extract_lightweight_changelog(&release_notes, DEFAULT_CHANGELOG_MAX_ITEMS);
        let release_name = release
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| release.tag_name.clone());

        let downloaded_path = if update_available {
            existing_verified_download(
                &self.updates_dir,
                &latest_version,
                asset_name.as_deref(),
                asset_size_bytes,
                sha256_expected.as_deref(),
            )
            .map(|p| p.to_string_lossy().to_string())
        } else {
            None
        };

        let info = EaaUpdateInfo {
            current_version: self.current_version.clone(),
            latest_version: latest_version.clone(),
            tag_name: release.tag_name,
            release_name,
            release_url: release.html_url,
            published_at: release.published_at,
            changelog_items,
            release_notes,
            asset_name,
            asset_download_url,
            asset_size_bytes,
            sha256_expected,
            downloaded_path: downloaded_path.clone(),
            update_available,
        };

        let is_dismissed = cfg
            .dismissed_version
            .as_deref()
            .map(normalize_version_str)
            .is_some_and(|d| !d.is_empty() && d == latest_version);

        let phase = if !update_available {
            "up_to_date"
        } else if !force && is_dismissed {
            "idle"
        } else if downloaded_path.is_some() {
            "ready_to_install"
        } else {
            "available"
        };

        let total_bytes = if phase == "ready_to_install" {
            info.asset_size_bytes
        } else {
            None
        };
        let downloaded_bytes = total_bytes.unwrap_or(0);

        let event = self.set_and_emit(
            Some(app),
            EaaUpdateEvent {
                phase: phase.to_string(),
                info: Some(info),
                downloaded_bytes,
                total_bytes,
                error: None,
            },
        );
        Ok(event)
    }

    pub async fn download_update(&self, app: &AppHandle) -> Result<EaaUpdateEvent, String> {
        let _guard = self.download_lock.lock().await;

        let snapshot = self.current_status();
        let mut info = snapshot.info.clone().ok_or_else(|| {
            let msg = "No update metadata available. Check for updates first.".to_string();
            self.set_and_emit(
                Some(app),
                EaaUpdateEvent {
                    phase: "error".to_string(),
                    info: None,
                    downloaded_bytes: 0,
                    total_bytes: None,
                    error: Some(msg.clone()),
                },
            );
            msg
        })?;

        if !info.update_available {
            return Ok(self.set_and_emit(
                Some(app),
                EaaUpdateEvent {
                    phase: "up_to_date".to_string(),
                    info: Some(info),
                    downloaded_bytes: 0,
                    total_bytes: None,
                    error: None,
                },
            ));
        }

        if let Some(existing) = existing_verified_download(
            &self.updates_dir,
            &info.latest_version,
            info.asset_name.as_deref(),
            info.asset_size_bytes,
            info.sha256_expected.as_deref(),
        ) {
            let size = fs::metadata(&existing).map(|m| m.len()).unwrap_or(0);
            info.downloaded_path = Some(existing.to_string_lossy().to_string());
            return Ok(self.set_and_emit(
                Some(app),
                EaaUpdateEvent {
                    phase: "ready_to_install".to_string(),
                    info: Some(info),
                    downloaded_bytes: size,
                    total_bytes: Some(size),
                    error: None,
                },
            ));
        }

        let (download_url, raw_asset_name) = match (
            info.asset_download_url.clone(),
            info.asset_name.clone(),
        ) {
            (Some(url), Some(name)) => (url, name),
            _ => {
                let msg = format!(
                    "No installer asset available for {} in release {}",
                    std::env::consts::OS,
                    info.tag_name
                );
                self.set_and_emit(
                    Some(app),
                    EaaUpdateEvent {
                        phase: "error".to_string(),
                        info: Some(info),
                        downloaded_bytes: 0,
                        total_bytes: None,
                        error: Some(msg.clone()),
                    },
                );
                return Err(msg);
            }
        };

        let asset_name = sanitize_filename(&raw_asset_name)?;
        let version_dir = self
            .updates_dir
            .join(sanitize_version_dir(&info.latest_version));
        fs::create_dir_all(&version_dir).map_err(|e| {
            let msg = format!(
                "Failed to create update directory {}: {e}",
                version_dir.display()
            );
            self.set_and_emit(
                Some(app),
                EaaUpdateEvent {
                    phase: "error".to_string(),
                    info: Some(info.clone()),
                    downloaded_bytes: 0,
                    total_bytes: None,
                    error: Some(msg.clone()),
                },
            );
            msg
        })?;

        let dest_path = version_dir.join(&asset_name);
        let part_path = version_dir.join(format!("{asset_name}.part"));

        let mut resp = match self.client.get(&download_url).send().await {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("Failed to start update download: {e}");
                self.set_and_emit(
                    Some(app),
                    EaaUpdateEvent {
                        phase: "error".to_string(),
                        info: Some(info),
                        downloaded_bytes: 0,
                        total_bytes: None,
                        error: Some(msg.clone()),
                    },
                );
                return Err(msg);
            }
        };

        if !resp.status().is_success() {
            let msg = format!("Update download failed with HTTP {}", resp.status());
            self.set_and_emit(
                Some(app),
                EaaUpdateEvent {
                    phase: "error".to_string(),
                    info: Some(info),
                    downloaded_bytes: 0,
                    total_bytes: None,
                    error: Some(msg.clone()),
                },
            );
            return Err(msg);
        }

        let total_bytes = resp.content_length().or(info.asset_size_bytes);
        self.set_and_emit(
            Some(app),
            EaaUpdateEvent {
                phase: "downloading".to_string(),
                info: Some(info.clone()),
                downloaded_bytes: 0,
                total_bytes,
                error: None,
            },
        );

        let mut file = tokio::fs::File::create(&part_path).await.map_err(|e| {
            let msg = format!("Failed to create {}: {e}", part_path.display());
            self.set_and_emit(
                Some(app),
                EaaUpdateEvent {
                    phase: "error".to_string(),
                    info: Some(info.clone()),
                    downloaded_bytes: 0,
                    total_bytes,
                    error: Some(msg.clone()),
                },
            );
            msg
        })?;

        let mut hasher = Sha256::new();
        let mut downloaded_bytes: u64 = 0;
        let mut last_emitted_bytes: u64 = 0;
        let mut last_emit = Instant::now();

        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    if let Err(e) = file.write_all(&chunk).await {
                        let _ = tokio::fs::remove_file(&part_path).await;
                        let msg = format!("Failed writing update chunk: {e}");
                        self.set_and_emit(
                            Some(app),
                            EaaUpdateEvent {
                                phase: "error".to_string(),
                                info: Some(info),
                                downloaded_bytes,
                                total_bytes,
                                error: Some(msg.clone()),
                            },
                        );
                        return Err(msg);
                    }
                    hasher.update(&chunk);
                    downloaded_bytes += chunk.len() as u64;

                    let should_emit = last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL
                        || downloaded_bytes.saturating_sub(last_emitted_bytes)
                            >= PROGRESS_EMIT_MIN_BYTES
                        || total_bytes.is_some_and(|t| downloaded_bytes >= t);
                    if should_emit {
                        last_emit = Instant::now();
                        last_emitted_bytes = downloaded_bytes;
                        self.set_and_emit(
                            Some(app),
                            EaaUpdateEvent {
                                phase: "downloading".to_string(),
                                info: Some(info.clone()),
                                downloaded_bytes,
                                total_bytes,
                                error: None,
                            },
                        );
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    let _ = tokio::fs::remove_file(&part_path).await;
                    let msg = format!("Update download stream interrupted: {e}");
                    self.set_and_emit(
                        Some(app),
                        EaaUpdateEvent {
                            phase: "error".to_string(),
                            info: Some(info),
                            downloaded_bytes,
                            total_bytes,
                            error: Some(msg.clone()),
                        },
                    );
                    return Err(msg);
                }
            }
        }

        if let Err(e) = file.flush().await {
            let _ = tokio::fs::remove_file(&part_path).await;
            let msg = format!("Failed flushing downloaded installer: {e}");
            self.set_and_emit(
                Some(app),
                EaaUpdateEvent {
                    phase: "error".to_string(),
                    info: Some(info),
                    downloaded_bytes,
                    total_bytes,
                    error: Some(msg.clone()),
                },
            );
            return Err(msg);
        }
        drop(file);

        let actual_sha = hex_encode(&hasher.finalize());
        if let Some(expected_sha) = &info.sha256_expected
            && !actual_sha.eq_ignore_ascii_case(expected_sha)
        {
            let _ = fs::remove_file(&part_path);
            let msg = format!(
                "SHA-256 verification failed for {}: expected {expected_sha}, got {actual_sha}",
                asset_name
            );
            self.set_and_emit(
                Some(app),
                EaaUpdateEvent {
                    phase: "error".to_string(),
                    info: Some(info),
                    downloaded_bytes,
                    total_bytes,
                    error: Some(msg.clone()),
                },
            );
            return Err(msg);
        }

        if dest_path.exists() {
            let _ = fs::remove_file(&dest_path);
        }
        fs::rename(&part_path, &dest_path).map_err(|e| {
            let _ = fs::remove_file(&part_path);
            let msg = format!("Failed to finalize downloaded installer: {e}");
            self.set_and_emit(
                Some(app),
                EaaUpdateEvent {
                    phase: "error".to_string(),
                    info: Some(info.clone()),
                    downloaded_bytes,
                    total_bytes,
                    error: Some(msg.clone()),
                },
            );
            msg
        })?;

        info.downloaded_path = Some(dest_path.to_string_lossy().to_string());
        let event = self.set_and_emit(
            Some(app),
            EaaUpdateEvent {
                phase: "ready_to_install".to_string(),
                info: Some(info),
                downloaded_bytes,
                total_bytes: total_bytes.or(Some(downloaded_bytes)),
                error: None,
            },
        );
        Ok(event)
    }

    pub fn install_downloaded_update(&self, app: &AppHandle) -> Result<String, String> {
        let snapshot = self.current_status();
        let info = snapshot
            .info
            .clone()
            .ok_or_else(|| "No downloaded update found.".to_string())?;
        let downloaded_str = info
            .downloaded_path
            .clone()
            .ok_or_else(|| "Update has not been downloaded yet.".to_string())?;
        let downloaded_path = PathBuf::from(&downloaded_str);
        if !downloaded_path.is_file() {
            let msg = format!("Downloaded installer not found at {}", downloaded_path.display());
            self.set_and_emit(
                Some(app),
                EaaUpdateEvent {
                    phase: "error".to_string(),
                    info: Some(info),
                    downloaded_bytes: snapshot.downloaded_bytes,
                    total_bytes: snapshot.total_bytes,
                    error: Some(msg.clone()),
                },
            );
            return Err(msg);
        }

        self.set_and_emit(
            Some(app),
            EaaUpdateEvent {
                phase: "installing".to_string(),
                info: Some(info.clone()),
                downloaded_bytes: snapshot.downloaded_bytes,
                total_bytes: snapshot.total_bytes,
                error: None,
            },
        );

        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;

            fs::create_dir_all(&self.updates_dir).map_err(|e| {
                format!(
                    "Failed to prepare Windows updater dir {}: {e}",
                    self.updates_dir.display()
                )
            })?;
            let script_path = self.updates_dir.join("apply_eaa_update.cmd");
            let current_exe = std::env::current_exe().ok();
            let script_body = build_windows_update_script(
                &downloaded_path,
                std::process::id(),
                current_exe.as_deref(),
            )?;

            let mut f = fs::File::create(&script_path)
                .map_err(|e| format!("Failed to write {}: {e}", script_path.display()))?;
            f.write_all(script_body.as_bytes())
                .map_err(|e| format!("Failed writing {}: {e}", script_path.display()))?;
            drop(f);

            Command::new("cmd")
                .args(["/C", &script_path.to_string_lossy()])
                .creation_flags(CREATE_NO_WINDOW)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("Failed to launch Windows update script: {e}"))?;

            let app_to_exit = app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(150)).await;
                app_to_exit.exit(0);
            });

            return Ok("Installing update and restarting Enterprise AI Agent...".to_string());
        }

        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::PermissionsExt;

            if let Some(appimage_var) = std::env::var_os("APPIMAGE") {
                let target_appimage = PathBuf::from(appimage_var);
                if target_appimage.is_file() {
                    let mut perms = fs::metadata(&downloaded_path)
                        .map_err(|e| format!("Failed reading downloaded file metadata: {e}"))?
                        .permissions();
                    perms.set_mode(0o755);
                    fs::set_permissions(&downloaded_path, perms)
                        .map_err(|e| format!("Failed setting executable permission: {e}"))?;

                    if fs::rename(&downloaded_path, &target_appimage).is_err() {
                        let parent = target_appimage
                            .parent()
                            .ok_or_else(|| "Invalid APPIMAGE parent directory".to_string())?;
                        let file_name = target_appimage
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("enterprise-desktop.AppImage");
                        let staged = parent.join(format!(".{file_name}.new"));
                        fs::copy(&downloaded_path, &staged)
                            .map_err(|e| format!("Failed copying AppImage update: {e}"))?;
                        let mut staged_perms = fs::metadata(&staged)
                            .map_err(|e| format!("Failed reading staged metadata: {e}"))?
                            .permissions();
                        staged_perms.set_mode(0o755);
                        fs::set_permissions(&staged, staged_perms)
                            .map_err(|e| format!("Failed setting staged permissions: {e}"))?;
                        fs::rename(&staged, &target_appimage)
                            .map_err(|e| format!("Failed replacing AppImage atomically: {e}"))?;
                    }

                    Command::new(&target_appimage)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .map_err(|e| format!("Failed launching updated AppImage: {e}"))?;

                    let app_to_exit = app.clone();
                    tauri::async_runtime::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(150)).await;
                        app_to_exit.exit(0);
                    });

                    return Ok("Updated AppImage and restarting...".to_string());
                }
            }

            let open_target = if downloaded_path.exists() {
                downloaded_path.clone()
            } else {
                downloaded_path
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| downloaded_path.clone())
            };
            if Command::new("xdg-open")
                .arg(&open_target)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .is_err()
                && let Some(parent) = downloaded_path.parent()
            {
                Command::new("xdg-open")
                    .arg(parent)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .map_err(|e| format!("Failed to open update with xdg-open: {e}"))?;
            }

            return Ok(format!(
                "Opened downloaded package at {}",
                downloaded_path.display()
            ));
        }

        #[cfg(target_os = "macos")]
        {
            Command::new("open")
                .arg(&downloaded_path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("Failed to mount DMG with open: {e}"))?;

            return Ok(format!(
                "Mounted update image at {}",
                downloaded_path.display()
            ));
        }

        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
        {
            Err(format!(
                "Self-update install is unsupported on OS {}",
                std::env::consts::OS
            ))
        }
    }

    pub fn dismiss_version(
        &self,
        app: Option<&AppHandle>,
        rt: &AgentRuntime,
        version: String,
    ) -> Result<EaaUpdateSettingsDto, String> {
        let normalized = normalize_version_str(&version);
        let updated = rt
            .update_config(|cfg| {
                cfg.eaa_update.dismissed_version = if normalized.is_empty() {
                    None
                } else {
                    Some(normalized.clone())
                };
            })
            .map_err(|e| e.to_string())?;

        let snapshot = self.current_status();
        if !normalized.is_empty()
            && snapshot
                .info
                .as_ref()
                .is_some_and(|i| normalize_version_str(&i.latest_version) == normalized)
            && matches!(
                snapshot.phase.as_str(),
                "available" | "ready_to_install" | "error"
            )
        {
            self.set_and_emit(
                app,
                EaaUpdateEvent {
                    phase: "idle".to_string(),
                    info: snapshot.info,
                    downloaded_bytes: 0,
                    total_bytes: None,
                    error: None,
                },
            );
        }

        Ok(settings_dto_from_config(&updated.eaa_update))
    }

    pub fn get_settings(rt: &AgentRuntime) -> EaaUpdateSettingsDto {
        let cfg = rt.config_snapshot();
        settings_dto_from_config(&cfg.eaa_update)
    }

    pub fn save_settings(
        rt: &AgentRuntime,
        input: SaveEaaUpdateSettingsInput,
    ) -> Result<EaaUpdateSettingsDto, String> {
        let repo = validate_github_repo(&input.github_repo)?;
        let updated = rt
            .update_config(|cfg| {
                cfg.eaa_update.enabled = input.enabled;
                cfg.eaa_update.auto_download = input.auto_download;
                cfg.eaa_update.check_interval_mins = input.check_interval_mins;
                cfg.eaa_update.github_repo = repo;
            })
            .map_err(|e| e.to_string())?;

        Ok(settings_dto_from_config(&updated.eaa_update))
    }
}

fn settings_dto_from_config(cfg: &EaaUpdateConfig) -> EaaUpdateSettingsDto {
    EaaUpdateSettingsDto {
        enabled: cfg.enabled,
        auto_download: cfg.auto_download,
        check_interval_mins: cfg.check_interval_mins,
        github_repo: cfg.github_repo.clone(),
        dismissed_version: cfg.dismissed_version.clone(),
        current_version: current_app_version(),
    }
}

#[tauri::command]
pub fn eaa_get_update_status(
    updater: State<'_, std::sync::Arc<EaaSelfUpdater>>,
) -> Result<EaaUpdateEvent, String> {
    Ok(updater.current_status())
}

#[tauri::command]
pub async fn eaa_check_for_updates(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    updater: State<'_, std::sync::Arc<EaaSelfUpdater>>,
    force: bool,
) -> Result<EaaUpdateEvent, String> {
    updater.check_for_updates(&app, rt.inner(), force).await
}

#[tauri::command]
pub async fn eaa_download_update(
    app: AppHandle,
    updater: State<'_, std::sync::Arc<EaaSelfUpdater>>,
) -> Result<EaaUpdateEvent, String> {
    updater.download_update(&app).await
}

#[tauri::command]
pub fn eaa_install_update(
    app: AppHandle,
    updater: State<'_, std::sync::Arc<EaaSelfUpdater>>,
) -> Result<String, String> {
    updater.install_downloaded_update(&app)
}

#[tauri::command]
pub fn eaa_dismiss_update_version(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    updater: State<'_, std::sync::Arc<EaaSelfUpdater>>,
    version: String,
) -> Result<EaaUpdateSettingsDto, String> {
    updater.dismiss_version(Some(&app), rt.inner(), version)
}

#[tauri::command]
pub fn eaa_get_update_settings(
    rt: State<'_, AppRuntime>,
) -> Result<EaaUpdateSettingsDto, String> {
    Ok(EaaSelfUpdater::get_settings(rt.inner()))
}

#[tauri::command]
pub fn eaa_save_update_settings(
    rt: State<'_, AppRuntime>,
    input: SaveEaaUpdateSettingsInput,
) -> Result<EaaUpdateSettingsDto, String> {
    EaaSelfUpdater::save_settings(rt.inner(), input)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn compare_semver_handles_prefixes_and_prereleases() {
        assert_eq!(compare_semver("0.4.0", "v0.4.1"), Ordering::Less);
        assert_eq!(compare_semver("v0.4.1", "0.4.1"), Ordering::Equal);
        assert_eq!(compare_semver("0.10.0", "0.9.9"), Ordering::Greater);
        assert_eq!(compare_semver("0.4.0", "0.10.0"), Ordering::Less);
        assert_eq!(compare_semver("1.0.0-rc.1", "1.0.0"), Ordering::Less);
        assert_eq!(compare_semver("1.0.0", "1.0.0-rc.1"), Ordering::Greater);
        assert_eq!(compare_semver("1.0.0-rc.2", "1.0.0-rc.10"), Ordering::Less);
        assert_eq!(compare_semver("0.4.0+build1", "0.4.0+build2"), Ordering::Equal);
    }

    #[test]
    fn extract_lightweight_changelog_parses_bullets_and_caps() {
        let md = r#"
## What's Changed
- feat: add automatic self-updater (#12)
* fix(desktop): improve sidebar version badge (#13)
1. docs: update release guide
- [x] chore: verify sha256 checksums

```bash
echo "ignore code blocks"
- ignore list inside code
```

**Full Changelog**: https://github.com/cuongdm75/enterprise-ai-agent/compare/v0.4.0...v0.4.1
- fifth item
- sixth item
"#;
        let items = extract_lightweight_changelog(md, 4);
        assert_eq!(
            items,
            vec![
                "feat: add automatic self-updater (#12)",
                "fix(desktop): improve sidebar version badge (#13)",
                "docs: update release guide",
                "chore: verify sha256 checksums",
            ]
        );
        assert!(extract_lightweight_changelog(md, 0).is_empty());

        let plain = "Bug fixes and stability improvements.\nPerformance optimizations.";
        assert_eq!(
            extract_lightweight_changelog(plain, 6),
            vec![
                "Bug fixes and stability improvements.",
                "Performance optimizations.",
            ]
        );
    }

    #[test]
    fn select_platform_asset_picks_correct_installer_per_os() {
        let assets = vec![
            GitHubReleaseAsset {
                name: "checksums-sha256.txt".to_string(),
                browser_download_url: "https://example.com/checksums-sha256.txt".to_string(),
                size: 512,
            },
            GitHubReleaseAsset {
                name: "Enterprise.AI.Agent_0.4.1_x64-setup.exe".to_string(),
                browser_download_url: "https://example.com/win.exe".to_string(),
                size: 40_000_000,
            },
            GitHubReleaseAsset {
                name: "Enterprise.AI.Agent_0.4.1_aarch64.dmg".to_string(),
                browser_download_url: "https://example.com/mac.dmg".to_string(),
                size: 50_000_000,
            },
            GitHubReleaseAsset {
                name: "Enterprise.AI.Agent_0.4.1_amd64.AppImage".to_string(),
                browser_download_url: "https://example.com/linux.AppImage".to_string(),
                size: 60_000_000,
            },
        ];

        assert_eq!(
            select_platform_asset(&assets, "windows").map(|a| a.name.as_str()),
            Some("Enterprise.AI.Agent_0.4.1_x64-setup.exe")
        );
        assert_eq!(
            select_platform_asset(&assets, "macos").map(|a| a.name.as_str()),
            Some("Enterprise.AI.Agent_0.4.1_aarch64.dmg")
        );
        assert_eq!(
            select_platform_asset(&assets, "linux").map(|a| a.name.as_str()),
            Some("Enterprise.AI.Agent_0.4.1_amd64.AppImage")
        );
        assert_eq!(select_platform_asset(&assets, "freebsd"), None);
    }

    #[test]
    fn parse_sha256_for_asset_supports_standard_and_prefixed_formats() {
        let hash_win = "a".repeat(64);
        let hash_linux = "B".repeat(64);
        let checksums = format!(
            "# generated by sha256sum\n\
             {hash_win}  Enterprise.AI.Agent_0.4.1_x64-setup.exe\n\
             {hash_linux} *./Enterprise.AI.Agent_0.4.1_amd64.AppImage\n"
        );

        assert_eq!(
            parse_sha256_for_asset(&checksums, "Enterprise.AI.Agent_0.4.1_x64-setup.exe"),
            Some(hash_win)
        );
        assert_eq!(
            parse_sha256_for_asset(&checksums, "Enterprise.AI.Agent_0.4.1_amd64.AppImage"),
            Some("b".repeat(64))
        );
        assert_eq!(parse_sha256_for_asset(&checksums, "missing.dmg"), None);
        assert_eq!(
            parse_sha256_for_asset("not-a-valid-hash  foo.exe", "foo.exe"),
            None
        );
    }

    #[test]
    fn windows_update_script_contains_pid_wait_silent_flag_and_relaunch() {
        let script = build_windows_update_script(
            Path::new(r"C:\Users\demo\AppData\Local\Temp\eaa-updates\0.4.1\setup.exe"),
            4242,
            Some(Path::new(r"C:\Program Files\EAA\enterprise-desktop.exe")),
        )
        .expect("build windows script");

        assert!(script.contains("PID eq 4242"));
        assert!(script.contains("\"%INSTALLER%\" /S"));
        assert!(script.contains("%LOCALAPPDATA%\\Enterprise AI Agent\\enterprise-desktop.exe"));
        assert!(script.contains("start \"\" \"%INSTALLER%\""));
    }

    #[test]
    fn settings_roundtrip_and_dismiss_version_persist_in_runtime() {
        let tmp = tempdir().expect("tempdir");
        let rt = AgentRuntime::open(Some(tmp.path().to_path_buf())).expect("open runtime");
        let updater = EaaSelfUpdater::new();

        let initial = EaaSelfUpdater::get_settings(&rt);
        assert!(initial.enabled);
        assert!(initial.auto_download);
        assert_eq!(initial.check_interval_mins, 60);
        assert_eq!(initial.github_repo, DEFAULT_EAA_GITHUB_REPO);
        assert_eq!(initial.dismissed_version, None);
        assert_eq!(initial.current_version, current_app_version());

        let saved = EaaSelfUpdater::save_settings(
            &rt,
            SaveEaaUpdateSettingsInput {
                enabled: false,
                auto_download: false,
                check_interval_mins: 30,
                github_repo: "custom-org/custom-repo".to_string(),
            },
        )
        .expect("save settings");
        assert!(!saved.enabled);
        assert!(!saved.auto_download);
        assert_eq!(saved.check_interval_mins, 30);
        assert_eq!(saved.github_repo, "custom-org/custom-repo");

        let dismissed = updater
            .dismiss_version(None, &rt, "v0.4.1".to_string())
            .expect("dismiss version");
        assert_eq!(dismissed.dismissed_version.as_deref(), Some("0.4.1"));

        let reloaded = EaaSelfUpdater::get_settings(&rt);
        assert_eq!(reloaded.dismissed_version.as_deref(), Some("0.4.1"));
        assert_eq!(reloaded.github_repo, "custom-org/custom-repo");

        assert!(
            EaaSelfUpdater::save_settings(
                &rt,
                SaveEaaUpdateSettingsInput {
                    enabled: true,
                    auto_download: true,
                    check_interval_mins: 60,
                    github_repo: "invalid-repo-no-slash".to_string(),
                },
            )
            .is_err()
        );
    }

    #[test]
    fn existing_verified_download_checks_sha256() {
        let tmp = tempdir().expect("tempdir");
        let ver_dir = tmp.path().join("0.4.1");
        fs::create_dir_all(&ver_dir).unwrap();
        let file_path = ver_dir.join("app.exe");
        let payload = b"installer-binary-bytes";
        fs::write(&file_path, payload).unwrap();

        let expected = hex_encode(&Sha256::digest(payload));
        assert_eq!(
            existing_verified_download(
                tmp.path(),
                "0.4.1",
                Some("app.exe"),
                Some(payload.len() as u64),
                Some(&expected)
            ),
            Some(file_path.clone())
        );
        assert_eq!(
            existing_verified_download(
                tmp.path(),
                "0.4.1",
                Some("app.exe"),
                Some(payload.len() as u64),
                Some(&"0".repeat(64))
            ),
            None
        );
    }
}
