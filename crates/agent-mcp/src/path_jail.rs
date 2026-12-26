use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};

use thiserror::Error;

const MAX_SYMLINK_DEPTH: usize = 32;

#[derive(Debug, Error)]
pub enum PathJailError {
    #[error("invalid path: {0}")]
    InvalidPath(String),
    #[error("path contains NUL byte: {0}")]
    NullByte(String),
    #[error("path traversal blocked: {0}")]
    TraversalBlocked(String),
    #[error("symlink or reparse point escape blocked: {0}")]
    SymlinkEscape(String),
    #[error("path `{}` is outside allowed roots", path.display())]
    OutsideJail { path: PathBuf, roots: Vec<PathBuf> },
    #[error("path I/O error: {0}")]
    Io(#[from] io::Error),
}

impl From<PathJailError> for crate::McpError {
    fn from(err: PathJailError) -> Self {
        crate::McpError::PathViolation(err.to_string())
    }
}

/// Strips Windows verbatim prefixes (`\\?\UNC\...` -> `\\...`, `\\?\C:\...` -> `C:\...`).
pub fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if raw.len() >= 8
        && (raw.starts_with(r"\\?\") || raw.starts_with("//?/"))
        && raw[4..8].eq_ignore_ascii_case("unc\\")
    {
        return PathBuf::from(format!(r"\\{}", &raw[8..]));
    }
    if raw.len() >= 8
        && (raw.starts_with(r"\\?\") || raw.starts_with("//?/"))
        && raw[4..8].eq_ignore_ascii_case("unc/")
    {
        return PathBuf::from(format!("//{}", &raw[8..]));
    }
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    if let Some(rest) = raw.strip_prefix("//?/") {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

fn contains_nul_byte(path: &Path) -> bool {
    path.as_os_str().as_encoded_bytes().contains(&0)
}

fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn canonicalize_safe_inner(path: &Path, depth: usize) -> io::Result<(PathBuf, bool)> {
    if depth > MAX_SYMLINK_DEPTH {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "too many levels of symbolic links",
        ));
    }
    if contains_nul_byte(path) {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "path contains NUL byte",
        ));
    }
    if path.as_os_str().is_empty() {
        return Err(io::Error::new(ErrorKind::InvalidInput, "path is empty"));
    }

    let cleaned = strip_windows_verbatim_prefix(path);

    // Fast path for existing non-symlink targets.
    if let Ok(meta) = fs::symlink_metadata(&cleaned) {
        if is_symlink_or_reparse(&meta) {
            if let Ok(canon) = dunce::canonicalize(&cleaned) {
                return Ok((strip_windows_verbatim_prefix(&canon), true));
            }
            let target = fs::read_link(&cleaned)?;
            let target_abs = if target.is_absolute() {
                strip_windows_verbatim_prefix(&target)
            } else {
                let parent = cleaned
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| PathBuf::from("."));
                let (canon_parent, _) = canonicalize_safe_inner(&parent, depth + 1)?;
                canon_parent.join(target)
            };
            let (resolved, _) = canonicalize_safe_inner(&target_abs, depth + 1)?;
            return Ok((resolved, true));
        }

        if let Ok(canon) = dunce::canonicalize(&cleaned) {
            return Ok((strip_windows_verbatim_prefix(&canon), false));
        }
    }

    let abs = if cleaned.is_absolute() {
        cleaned
    } else {
        std::env::current_dir()?.join(&cleaned)
    };

    // Walk component-by-component so symlinks in existing ancestors are expanded
    // BEFORE `..` is popped, matching real OS resolution and preventing symlink escapes.
    let mut resolved = PathBuf::new();
    let mut hit_symlink = false;
    let mut prefix_len = 0usize;

    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => {
                resolved.push(p.as_os_str());
                prefix_len = resolved.components().count();
            }
            Component::RootDir => {
                resolved.push(comp.as_os_str());
                prefix_len = resolved.components().count();
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if resolved.components().count() > prefix_len {
                    resolved.pop();
                }
            }
            Component::Normal(part) => {
                let candidate = resolved.join(part);
                match fs::symlink_metadata(&candidate) {
                    Ok(meta) if is_symlink_or_reparse(&meta) => {
                        hit_symlink = true;
                        let (next, _) = canonicalize_safe_inner(&candidate, depth + 1)?;
                        resolved = next;
                        prefix_len = resolved
                            .components()
                            .take_while(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
                            .count();
                    }
                    Ok(_) => match dunce::canonicalize(&candidate) {
                        Ok(canon) => {
                            resolved = strip_windows_verbatim_prefix(&canon);
                            prefix_len = resolved
                                .components()
                                .take_while(|c| {
                                    matches!(c, Component::Prefix(_) | Component::RootDir)
                                })
                                .count();
                        }
                        Err(_) => {
                            resolved = candidate;
                        }
                    },
                    Err(_) => {
                        resolved = candidate;
                    }
                }
            }
        }
    }

    Ok((strip_windows_verbatim_prefix(&resolved), hit_symlink))
}

/// Canonicalizes `path` safely:
/// - rejects NUL bytes
/// - strips Windows verbatim prefixes (`\\?\`, `\\?\UNC\`)
/// - resolves existing paths via `dunce::canonicalize`
/// - resolves dangling symlinks via `symlink_metadata` + `read_link` + ancestor canonicalization
/// - resolves non-existent paths component-by-component without allowing `..` or symlinks to bypass resolution
pub fn canonicalize_safe(path: &Path) -> io::Result<PathBuf> {
    canonicalize_safe_inner(path, 0).map(|(p, _)| p)
}

fn path_is_within_root(target: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    {
        let root_comps: Vec<String> = root
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
            .collect();
        let target_comps: Vec<String> = target
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
            .collect();
        if target_comps.len() < root_comps.len() {
            return false;
        }
        root_comps
            .iter()
            .zip(target_comps.iter())
            .all(|(r, t)| r == t)
    }
    #[cfg(not(windows))]
    {
        target.starts_with(root)
    }
}

/// Restricts file paths to a set of canonicalized allowed root directories.
#[derive(Debug, Clone)]
pub struct PathJail {
    allowed_roots: Vec<PathBuf>,
}

impl PathJail {
    pub fn new(roots: impl IntoIterator<Item = PathBuf>) -> Result<Self, PathJailError> {
        let mut allowed_roots = Vec::new();
        for root in roots {
            if contains_nul_byte(&root) {
                return Err(PathJailError::NullByte(root.to_string_lossy().into_owned()));
            }
            if root.as_os_str().is_empty() {
                return Err(PathJailError::InvalidPath("allowed root is empty".to_string()));
            }
            let canon = canonicalize_safe(&root)?;
            allowed_roots.push(canon);
        }
        if allowed_roots.is_empty() {
            return Err(PathJailError::InvalidPath(
                "at least one allowed root is required".to_string(),
            ));
        }
        Ok(Self { allowed_roots })
    }

    pub fn with_workspace_and_inputs(
        workspace: impl AsRef<Path>,
        inputs: impl IntoIterator<Item = PathBuf>,
    ) -> Result<Self, PathJailError> {
        let mut all = Vec::new();
        all.push(workspace.as_ref().to_path_buf());
        all.extend(inputs);
        Self::new(all)
    }

    pub fn allowed_roots(&self) -> &[PathBuf] {
        &self.allowed_roots
    }

    /// Resolves `path` (relative paths against `allowed_roots[0]`) and verifies containment.
    pub fn resolve_and_check(&self, path: &Path) -> Result<PathBuf, PathJailError> {
        if contains_nul_byte(path) {
            return Err(PathJailError::NullByte(path.to_string_lossy().into_owned()));
        }
        if path.as_os_str().is_empty() {
            return Err(PathJailError::InvalidPath("path is empty".to_string()));
        }

        let cleaned = strip_windows_verbatim_prefix(path);
        let has_parent_dir = cleaned
            .components()
            .any(|c| matches!(c, Component::ParentDir));

        let candidate = if cleaned.is_absolute() {
            cleaned
        } else {
            self.allowed_roots[0].join(&cleaned)
        };

        let (resolved, hit_symlink) = canonicalize_safe_inner(&candidate, 0)?;

        if self
            .allowed_roots
            .iter()
            .any(|root| path_is_within_root(&resolved, root))
        {
            return Ok(resolved);
        }

        if hit_symlink {
            return Err(PathJailError::SymlinkEscape(
                resolved.to_string_lossy().into_owned(),
            ));
        }
        if has_parent_dir {
            return Err(PathJailError::TraversalBlocked(
                path.to_string_lossy().into_owned(),
            ));
        }
        Err(PathJailError::OutsideJail {
            path: resolved,
            roots: self.allowed_roots.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn strip_verbatim_handles_drive_and_unc() {
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"\\?\C:\Users\demo\doc.docx")),
            PathBuf::from(r"C:\Users\demo\doc.docx")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"\\?\UNC\server\share\file.xlsx")),
            PathBuf::from(r"\\server\share\file.xlsx")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"C:\normal\path.txt")),
            PathBuf::from(r"C:\normal\path.txt")
        );
    }

    #[test]
    fn canonicalize_safe_rejects_nul_and_handles_missing_paths() {
        let err = canonicalize_safe(Path::new("bad\0path")).expect_err("must reject NUL");
        assert_eq!(err.kind(), ErrorKind::InvalidInput);

        let tmp = TempDir::new().expect("tempdir");
        let missing = tmp.path().join("nested").join("dir").join("file.docx");
        let canon = canonicalize_safe(&missing).expect("canonicalize missing");
        let root_canon = canonicalize_safe(tmp.path()).expect("canonicalize root");
        assert!(path_is_within_root(&canon, &root_canon));
        assert!(canon.ends_with("file.docx"));
    }

    #[test]
    fn path_jail_allows_inside_and_blocks_traversal_and_outside() {
        let tmp = TempDir::new().expect("tempdir");
        let ws = tmp.path().join("ws");
        let inputs = tmp.path().join("inputs");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&ws).expect("ws");
        fs::create_dir_all(&inputs).expect("inputs");
        fs::create_dir_all(&outside).expect("outside");

        let jail = PathJail::with_workspace_and_inputs(&ws, [inputs.clone()]).expect("jail");
        assert_eq!(jail.allowed_roots().len(), 2);

        // Relative inside workspace
        let ok_rel = jail.resolve_and_check(Path::new("sub/report.docx")).expect("rel");
        assert!(path_is_within_root(&ok_rel, &jail.allowed_roots()[0]));

        // Explicit input file
        let in_file = inputs.join("data.xlsx");
        fs::write(&in_file, b"ok").expect("write");
        assert!(jail.resolve_and_check(&in_file).is_ok());

        // Traversal via ..
        let err = jail
            .resolve_and_check(Path::new("../outside/secret.txt"))
            .expect_err("must block traversal");
        assert!(matches!(err, PathJailError::TraversalBlocked(_)));

        // Traversal through non-existent parent dir
        let err2 = jail
            .resolve_and_check(Path::new("nonexistent/../../outside/secret.txt"))
            .expect_err("must block nested traversal");
        assert!(matches!(err2, PathJailError::TraversalBlocked(_)));

        // Direct outside path
        let err3 = jail
            .resolve_and_check(&outside.join("secret.txt"))
            .expect_err("must block outside");
        assert!(matches!(err3, PathJailError::OutsideJail { .. }));

        // NUL byte
        let err4 = jail
            .resolve_and_check(Path::new("report\0.docx"))
            .expect_err("must block NUL");
        assert!(matches!(err4, PathJailError::NullByte(_)));

        // Sibling prefix confusion: ws2 must NOT match ws
        let ws2 = tmp.path().join("ws2");
        fs::create_dir_all(&ws2).expect("ws2");
        let err5 = jail
            .resolve_and_check(&ws2.join("evil.docx"))
            .expect_err("must reject sibling prefix");
        assert!(matches!(err5, PathJailError::OutsideJail { .. }));
    }
}
