use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use agent_types::McpServerConfig;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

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
    #[error("sha256 mismatch: expected {expected}, got {actual}")]
    ChecksumMismatch { expected: String, actual: String },
    #[error("invalid file:// url: {0}")]
    InvalidFileUrl(String),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, InstallerError>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OsArtifact {
    pub url: String,
    pub sha256: String,
    #[serde(default)]
    pub binary_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppManifestEntry {
    pub app: String,
    pub version: String,
    #[serde(default)]
    pub mcp_args: Vec<String>,
    pub targets: BTreeMap<String, OsArtifact>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppManifest {
    pub apps: Vec<AppManifestEntry>,
}

impl AppManifest {
    pub fn parse_str(raw: &str) -> Result<Self> {
        if let Ok(m) = toml::from_str::<Self>(raw) {
            return Ok(m);
        }
        if let Ok(m) = serde_json::from_str::<Self>(raw) {
            return Ok(m);
        }
        // Also support single AppManifestEntry
        if let Ok(entry) = toml::from_str::<AppManifestEntry>(raw) {
            return Ok(Self { apps: vec![entry] });
        }
        if let Ok(entry) = serde_json::from_str::<AppManifestEntry>(raw) {
            return Ok(Self { apps: vec![entry] });
        }
        Err(InstallerError::ManifestParse(
            "expected TOML or JSON manifest".to_string(),
        ))
    }

    pub fn from_file(path: &Path) -> Result<Self> {
        let content = fs::read_to_string(path)?;
        Self::parse_str(&content)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledApp {
    pub app: String,
    pub version: String,
    pub binary_path: PathBuf,
    pub mcp_args: Vec<String>,
    pub sha256: String,
    pub installed_at: DateTime<Utc>,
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

    fn save_registry(&self, reg: &InstalledRegistry) -> Result<()> {
        fs::create_dir_all(&self.apps_dir)?;
        let raw = serde_json::to_string_pretty(reg)?;
        fs::write(self.registry_path(), raw)?;
        Ok(())
    }

    pub async fn install_from_manifest(
        &self,
        manifest: &AppManifest,
        app_name: &str,
    ) -> Result<InstalledApp> {
        let entry = manifest
            .apps
            .iter()
            .find(|a| a.app == app_name)
            .ok_or_else(|| InstallerError::AppNotInManifest(app_name.to_string()))?;

        let os_key = current_os_key();
        let artifact = entry
            .targets
            .get(os_key)
            .ok_or_else(|| InstallerError::UnsupportedOs(os_key.to_string()))?;

        let bytes = fetch_bytes(&artifact.url).await?;
        let actual_sha = sha256_hex(&bytes);
        let expected_sha = artifact.sha256.trim().to_ascii_lowercase();
        if actual_sha != expected_sha {
            return Err(InstallerError::ChecksumMismatch {
                expected: expected_sha,
                actual: actual_sha,
            });
        }

        let install_dir = self.apps_dir.join(&entry.app).join(&entry.version);
        fs::create_dir_all(&install_dir)?;

        let default_bin = if cfg!(windows) {
            format!("{}-cli.exe", entry.app)
        } else {
            format!("{}-cli", entry.app)
        };
        let bin_name = artifact.binary_name.as_deref().unwrap_or(&default_bin);
        let bin_path = install_dir.join(bin_name);
        fs::write(&bin_path, &bytes)?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&bin_path)?.permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&bin_path, perms)?;
        }

        let installed = InstalledApp {
            app: entry.app.clone(),
            version: entry.version.clone(),
            binary_path: bin_path,
            mcp_args: entry.mcp_args.clone(),
            sha256: actual_sha,
            installed_at: Utc::now(),
        };

        let mut reg = self.load_registry()?;
        reg.apps.insert(entry.app.clone(), installed.clone());
        self.save_registry(&reg)?;

        Ok(installed)
    }

    pub fn resolve_mcp_command(&self, app_name: &str) -> Result<Option<McpServerConfig>> {
        let reg = self.load_registry()?;
        Ok(reg.apps.get(app_name).map(|app| McpServerConfig {
            command: app.binary_path.to_string_lossy().to_string(),
            args: app.mcp_args.clone(),
            env: BTreeMap::new(),
        }))
    }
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

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

async fn fetch_bytes(url: &str) -> Result<Vec<u8>> {
    if let Some(rest) = url.strip_prefix("file://") {
        let path_str = if cfg!(windows) {
            // Handle file:///C:/... or file://C:/...
            let trimmed = rest.trim_start_matches('/');
            if trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':' {
                trimmed.to_string()
            } else {
                rest.to_string()
            }
        } else {
            rest.to_string()
        };
        let p = PathBuf::from(path_str);
        if !p.exists() {
            return Err(InstallerError::InvalidFileUrl(url.to_string()));
        }
        return Ok(fs::read(p)?);
    }

    let resp = reqwest::get(url).await?.error_for_status()?;
    Ok(resp.bytes().await?.to_vec())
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
            }],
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
            }],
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
}
