//! Shared Craft CLI discovery utilities (BFU-22).
//!
//! Provides semver-aware version directory selection (skipping hidden/staging
//! directories such as `.staging-*`) and environment-driven Windows Program Files
//! root resolution, reused across `doc_tools`, `cad_qto`, `visual_verifier`, and
//! `agent_runtime::app_discovery`.

use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};

/// A single dot-separated prerelease identifier, comparing numeric parts
/// numerically (`alpha.10 > alpha.2`) per SemVer 2.0.0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrereleasePart {
    Numeric(u64),
    Alpha(String),
}

impl Ord for PrereleasePart {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::Alpha(_)) => Ordering::Less,
            (Self::Alpha(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::Alpha(a), Self::Alpha(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PrereleasePart {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Parsed semver comparison key for versioned app directories (e.g. `0.10.0`,
/// `v0.23.1-vector.1`, `1.2.3-alpha.10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemverDirKey {
    /// Numeric core tuple (e.g. `[0, 10, 0]`).
    pub core: Vec<u64>,
    /// `true` when the version has no `-prerelease` suffix (stable > prerelease).
    pub is_release: bool,
    /// Parsed prerelease identifiers (numeric parts compared numerically).
    pub prerelease: Vec<PrereleasePart>,
    /// Original directory name for deterministic tie-breaking.
    pub raw: String,
}

impl Ord for SemverDirKey {
    fn cmp(&self, other: &Self) -> Ordering {
        let self_has_ver = !self.core.is_empty();
        let other_has_ver = !other.core.is_empty();
        if let ord @ (Ordering::Less | Ordering::Greater) = self_has_ver.cmp(&other_has_ver) {
            return ord;
        }

        let max_len = self.core.len().max(other.core.len());
        for i in 0..max_len {
            let a = self.core.get(i).copied().unwrap_or(0);
            let b = other.core.get(i).copied().unwrap_or(0);
            if let ord @ (Ordering::Less | Ordering::Greater) = a.cmp(&b) {
                return ord;
            }
        }

        if let ord @ (Ordering::Less | Ordering::Greater) = self.is_release.cmp(&other.is_release) {
            return ord;
        }

        if let ord @ (Ordering::Less | Ordering::Greater) = self.prerelease.cmp(&other.prerelease) {
            return ord;
        }

        self.raw.cmp(&other.raw)
    }
}

impl PartialOrd for SemverDirKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Parses a version directory name (e.g. `0.10.0`, `v0.23.1-vector.1`) into a
/// [`SemverDirKey`] for semver-aware ordering.
pub fn parse_semver_dir_key(name: &str) -> SemverDirKey {
    let trimmed = name.trim().trim_start_matches(['v', 'V']);
    let without_build = trimmed.split('+').next().unwrap_or(trimmed);
    let (core_str, pre_opt) = match without_build.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (without_build, None),
    };

    let core: Vec<u64> = core_str
        .split('.')
        .filter_map(|part| part.parse::<u64>().ok())
        .collect();

    let prerelease: Vec<PrereleasePart> = pre_opt
        .filter(|pre| !pre.is_empty())
        .map(|pre| {
            pre.split('.')
                .map(|part| match part.parse::<u64>() {
                    Ok(n) => PrereleasePart::Numeric(n),
                    Err(_) => PrereleasePart::Alpha(part.to_string()),
                })
                .collect()
        })
        .unwrap_or_default();

    SemverDirKey {
        core,
        is_release: prerelease.is_empty(),
        prerelease,
        raw: name.to_string(),
    }
}

/// Finds a CLI binary directly inside `dir` by exact filename or executable stem.
///
/// On Windows, when `binary_name_or_stem` does not already end with `.exe`,
/// `<stem>.exe` is checked before the bare `<stem>` name.
pub fn find_binary_in_dir(dir: &Path, binary_name_or_stem: &str) -> Option<PathBuf> {
    let trimmed = binary_name_or_stem.trim();
    if trimmed.is_empty() {
        return None;
    }

    #[cfg(windows)]
    {
        if !trimmed.to_ascii_lowercase().ends_with(".exe") {
            let with_exe = dir.join(format!("{trimmed}.exe"));
            if with_exe.is_file() {
                return Some(with_exe);
            }
        }
        let exact = dir.join(trimmed);
        if exact.is_file() {
            return Some(exact);
        }
        None
    }

    #[cfg(not(windows))]
    {
        let exact = dir.join(trimmed);
        if exact.is_file() {
            return Some(exact);
        }
        if !trimmed.to_ascii_lowercase().ends_with(".exe") {
            let with_exe = dir.join(format!("{trimmed}.exe"));
            if with_exe.is_file() {
                return Some(with_exe);
            }
        }
        None
    }
}

/// Discovers the highest-semver CLI binary under `<app_root>/<version>/<binary>`.
///
/// - Skips all dot-prefixed subdirectories (e.g. `.staging-*`, `.tmp`).
/// - Compares version directory names by parsed semver tuple (`0.10.0 > 0.9.0`,
///   stable > prerelease, numeric prerelease parts compared numerically) rather
///   than filesystem mtime or lexicographical string order.
/// - Falls back to a direct binary at `<app_root>/<binary>` if no versioned
///   subdirectory contains the binary.
pub fn discover_highest_semver_cli(app_root: &Path, binary_name_or_stem: &str) -> Option<PathBuf> {
    if !app_root.is_dir() {
        return None;
    }

    let mut best: Option<(SemverDirKey, PathBuf)> = None;
    if let Ok(entries) = fs::read_dir(app_root) {
        for entry in entries.flatten() {
            let dir_path = entry.path();
            if !dir_path.is_dir() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let Some(bin_path) = find_binary_in_dir(&dir_path, binary_name_or_stem) else {
                continue;
            };
            let key = parse_semver_dir_key(&name);
            if best
                .as_ref()
                .is_none_or(|(best_key, _)| key > *best_key)
            {
                best = Some((key, bin_path));
            }
        }
    }

    if let Some((_, path)) = best {
        return Some(path);
    }

    find_binary_in_dir(app_root, binary_name_or_stem)
}

/// Returns Windows Program Files roots from `ProgramFiles` and `ProgramFiles(x86)`
/// environment variables (deduplicated case-insensitively, with a `C:\Program Files`
/// fallback only when neither env var is set). Returns an empty list on non-Windows.
pub fn program_files_roots() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let mut roots: Vec<PathBuf> = Vec::new();
        for var in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(val) = std::env::var_os(var) {
                let s = val.to_string_lossy();
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    let candidate = PathBuf::from(trimmed);
                    if !roots.iter().any(|r| {
                        r.to_string_lossy()
                            .eq_ignore_ascii_case(&candidate.to_string_lossy())
                    }) {
                        roots.push(candidate);
                    }
                }
            }
        }
        if roots.is_empty() {
            roots.push(PathBuf::from(r"C:\Program Files"));
        }
        roots
    }

    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_bin_name(stem: &str) -> String {
        if cfg!(windows) {
            format!("{stem}.exe")
        } else {
            stem.to_string()
        }
    }

    #[test]
    fn discover_highest_semver_cli_picks_0_10_0_over_0_9_0_and_newer_staging() {
        let tmp = tempfile::tempdir().unwrap();
        let app_root = tmp.path().join("pdf");
        let bin = test_bin_name("pdfcraft-cli");

        // Create 0.10.0 first, then 0.9.0, then .staging-99.0.0 last (newest mtime).
        for ver in ["0.10.0", "0.9.0", ".staging-99.0.0"] {
            let dir = app_root.join(ver);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(&bin), format!("stub-{ver}")).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(15));
        }

        // Works with both bare stem and full executable filename.
        let found_stem = discover_highest_semver_cli(&app_root, "pdfcraft-cli").unwrap();
        assert_eq!(found_stem, app_root.join("0.10.0").join(&bin));

        let found_exe = discover_highest_semver_cli(&app_root, &bin).unwrap();
        assert_eq!(found_exe, app_root.join("0.10.0").join(&bin));
    }

    #[test]
    fn semver_dir_key_orders_release_prerelease_and_numeric_parts() {
        assert!(parse_semver_dir_key("0.10.0") > parse_semver_dir_key("0.9.0"));
        assert!(parse_semver_dir_key("0.10.0") > parse_semver_dir_key("0.10.0-rc.1"));
        assert!(parse_semver_dir_key("0.10.0-alpha.10") > parse_semver_dir_key("0.10.0-alpha.2"));
        assert!(parse_semver_dir_key("0.23.1-vector.1") > parse_semver_dir_key("0.22.1"));
        assert!(parse_semver_dir_key("v1.0.0") > parse_semver_dir_key("0.99.9"));
        assert!(parse_semver_dir_key("0.1.0") > parse_semver_dir_key("latest"));
    }

    #[test]
    fn discover_highest_semver_cli_falls_back_to_direct_binary() {
        let tmp = tempfile::tempdir().unwrap();
        let app_root = tmp.path().join("cad");
        fs::create_dir_all(&app_root).unwrap();
        let bin = test_bin_name("cadcraft-cli");
        let direct = app_root.join(&bin);
        fs::write(&direct, b"direct").unwrap();

        assert_eq!(
            discover_highest_semver_cli(&app_root, "cadcraft-cli"),
            Some(direct)
        );
    }

    #[test]
    fn program_files_roots_reads_env_on_windows() {
        let roots = program_files_roots();
        #[cfg(windows)]
        assert!(
            !roots.is_empty(),
            "program_files_roots should return at least one root on Windows"
        );
        #[cfg(not(windows))]
        assert!(roots.is_empty());
    }
}
