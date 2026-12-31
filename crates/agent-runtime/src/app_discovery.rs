//! Phase 1: Dynamic App Discovery, Startup Fast-Scan, `notify` FS Watcher,
//! Dormant Override Activation, Selective `routing_cache.bin` Invalidation,
//! and JIT Fallback Probe.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

pub use agent_harness::cli_discovery::{discover_highest_semver_cli, program_files_roots};

use agent_storage::{InstalledApp, InstalledAppStatus, Storage};
use agent_types::DataPaths;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use futures::stream::StreamExt;
use mcp_router::{AppDomain, SemanticRoutingCache, ToolOverrides, domain_scope_for_server};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc};

/// Default broadcast channel capacity for [`AppIndexUpdatedEvent`].
pub const APP_INDEX_EVENT_CHANNEL_CAPACITY: usize = 64;

/// Default debounce window for filesystem watch events.
pub const DEFAULT_WATCH_DEBOUNCE: Duration = Duration::from_millis(400);

/// Timeout for probing `<binary> --version` during fast scan.
const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Descriptor of a known Craft CLI application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CraftAppDescriptor {
    pub app_name: &'static str,
    pub binary_stem: &'static str,
    pub domain_scope: &'static str,
    pub default_batch_transport: &'static str,
}

/// Canonical table of known Craft CLI applications (all 11 audited apps + manifest extras).
pub const KNOWN_CRAFT_CLI_APPS: &[CraftAppDescriptor] = &[
    CraftAppDescriptor {
        app_name: "word",
        binary_stem: "wordcraft-cli",
        domain_scope: "office.document",
        default_batch_transport: "stdin",
    },
    CraftAppDescriptor {
        app_name: "grid",
        binary_stem: "gridcraft-cli",
        domain_scope: "office.spreadsheet",
        default_batch_transport: "temp_file",
    },
    CraftAppDescriptor {
        app_name: "deck",
        binary_stem: "deckcraft-cli",
        domain_scope: "office.presentation",
        default_batch_transport: "temp_file",
    },
    CraftAppDescriptor {
        app_name: "pdf",
        binary_stem: "pdfcraft-cli",
        domain_scope: "office.pdf",
        default_batch_transport: "temp_file",
    },
    CraftAppDescriptor {
        app_name: "cad",
        binary_stem: "cadcraft-cli",
        domain_scope: "cad.drawing",
        default_batch_transport: "temp_file",
    },
    CraftAppDescriptor {
        app_name: "solid",
        binary_stem: "solidcraft-cli",
        domain_scope: "cad.solid",
        default_batch_transport: "none",
    },
    CraftAppDescriptor {
        app_name: "fig",
        binary_stem: "figcraft-cli",
        domain_scope: "design.ui",
        default_batch_transport: "temp_file",
    },
    CraftAppDescriptor {
        app_name: "vector",
        binary_stem: "vectorcraft-cli",
        domain_scope: "design.vector",
        default_batch_transport: "none",
    },
    CraftAppDescriptor {
        app_name: "mail",
        binary_stem: "mailcraft-cli",
        domain_scope: "comm.mail",
        default_batch_transport: "multi_cmd",
    },
    CraftAppDescriptor {
        app_name: "note",
        binary_stem: "notecraft-cli",
        domain_scope: "knowledge.note",
        default_batch_transport: "none",
    },
    CraftAppDescriptor {
        app_name: "photo",
        binary_stem: "photocraft-cli",
        domain_scope: "media.photo",
        default_batch_transport: "serve",
    },
    CraftAppDescriptor {
        app_name: "film",
        binary_stem: "filmcraft-cli",
        domain_scope: "media.video",
        default_batch_transport: "stdin",
    },
    CraftAppDescriptor {
        app_name: "effect",
        binary_stem: "effectcraft-cli",
        domain_scope: "media.effect",
        default_batch_transport: "stdin",
    },
    CraftAppDescriptor {
        app_name: "craft-anything",
        binary_stem: "craft-anything-cli",
        domain_scope: "re.craft_anything",
        default_batch_transport: "none",
    },
    CraftAppDescriptor {
        app_name: "zalo",
        binary_stem: "ctdozlite",
        domain_scope: "comm.zalo",
        default_batch_transport: "none",
    },
];

/// Looks up the [`CraftAppDescriptor`] for an `app_name` (case-insensitive).
pub fn craft_app_descriptor(app_name: &str) -> Option<&'static CraftAppDescriptor> {
    let norm = app_name.trim().to_ascii_lowercase();
    KNOWN_CRAFT_CLI_APPS
        .iter()
        .find(|d| d.app_name == norm || d.binary_stem == norm)
}

/// Identifies a known Craft app from a binary file name (e.g. `wordcraft-cli.exe` -> `word`,
/// or portable `ctdozlite-0.1.8-portable-windows-x86_64.exe` -> `zalo`).
pub fn app_descriptor_from_binary_path(path: &Path) -> Option<&'static CraftAppDescriptor> {
    let stem = path.file_stem()?.to_str()?.to_ascii_lowercase();
    KNOWN_CRAFT_CLI_APPS.iter().find(|d| {
        if d.binary_stem == stem {
            return true;
        }
        if d.app_name == "zalo"
            && (stem.starts_with("ctdozlite-") || stem.starts_with("ctdozlite_"))
            && !stem.contains("setup")
            && !stem.contains("unins")
        {
            return true;
        }
        false
    })
}

/// Event emitted on [`AppDiscoveryWatcher::subscribe`] whenever discovered apps change.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppIndexUpdatedEvent {
    pub reason: String,
    pub added_apps: Vec<String>,
    pub updated_apps: Vec<String>,
    pub removed_apps: Vec<String>,
    pub activated_overrides: usize,
    pub invalidated_cache_entries: usize,
    pub affected_domains: Vec<String>,
    pub timestamp: DateTime<Utc>,
}

/// Summary returned by [`AppDiscoveryWatcher::fast_scan`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryScanReport {
    pub discovered_apps: Vec<String>,
    pub added_apps: Vec<String>,
    pub updated_apps: Vec<String>,
    pub removed_apps: Vec<String>,
    pub unchanged_apps: Vec<String>,
    pub queued_for_index: Vec<String>,
    pub activated_overrides: usize,
    pub invalidated_cache_entries: usize,
}

/// Configuration for [`AppDiscoveryWatcher`].
#[derive(Debug, Clone)]
pub struct AppDiscoveryConfig {
    /// Additional directories to search after `paths.apps_dir`.
    pub extra_search_dirs: Vec<PathBuf>,
    /// Additional directories to watch with `notify` besides `paths.apps_dir`.
    pub extra_watch_dirs: Vec<PathBuf>,
    /// Whether to scan system installation locations (`Program Files`, `LocalAppData`, `PATH`).
    pub include_system_dirs: bool,
    /// Debounce duration for filesystem events.
    pub debounce: Duration,
    /// Whether to invoke `<binary> --version` when computing `version_hash`.
    pub probe_version_flag: bool,
}

impl Default for AppDiscoveryConfig {
    fn default() -> Self {
        Self {
            extra_search_dirs: Vec::new(),
            extra_watch_dirs: Vec::new(),
            include_system_dirs: true,
            debounce: DEFAULT_WATCH_DEBOUNCE,
            probe_version_flag: true,
        }
    }
}

/// Guard returned by [`AppDiscoveryWatcher::start_watching`].
/// Dropping this handle stops the underlying filesystem watcher and background task.
pub struct AppDiscoveryWatcherHandle {
    _watcher: RecommendedWatcher,
    stop_tx: Option<tokio::sync::oneshot::Sender<()>>,
}

impl Drop for AppDiscoveryWatcherHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
    }
}

/// Watches installed Craft CLI binaries, maintains SQLite `installed_apps`, activates
/// dormant `tool_overrides.toml` rules, selectively invalidates `routing_cache.bin`,
/// and emits [`AppIndexUpdatedEvent`] updates.
pub struct AppDiscoveryWatcher {
    paths: DataPaths,
    storage: Storage,
    config: AppDiscoveryConfig,
    event_tx: broadcast::Sender<AppIndexUpdatedEvent>,
}

impl AppDiscoveryWatcher {
    /// Creates a new [`AppDiscoveryWatcher`] with default configuration.
    pub fn new(paths: DataPaths, storage: Storage) -> Self {
        Self::with_config(paths, storage, AppDiscoveryConfig::default())
    }

    /// Creates a new [`AppDiscoveryWatcher`] with explicit [`AppDiscoveryConfig`].
    pub fn with_config(paths: DataPaths, storage: Storage, config: AppDiscoveryConfig) -> Self {
        let (event_tx, _) = broadcast::channel(APP_INDEX_EVENT_CHANNEL_CAPACITY);
        Self {
            paths,
            storage,
            config,
            event_tx,
        }
    }

    /// Subscribes to [`AppIndexUpdatedEvent`] notifications.
    pub fn subscribe(&self) -> broadcast::Receiver<AppIndexUpdatedEvent> {
        self.event_tx.subscribe()
    }

    /// Returns a clone of the broadcast sender for wiring into other components.
    pub fn event_sender(&self) -> broadcast::Sender<AppIndexUpdatedEvent> {
        self.event_tx.clone()
    }

    /// Returns the configured [`DataPaths`].
    pub fn paths(&self) -> &DataPaths {
        &self.paths
    }

    /// Computes a deterministic `version_hash` = `BLAKE3(version_stdout + "\n" + mtime_nanos + "\n" + size)`.
    pub async fn compute_version_hash(&self, binary_path: &Path) -> Result<String> {
        compute_binary_version_hash(binary_path, self.config.probe_version_flag).await
    }

    /// Runs a Startup Fast-Scan (or incremental rescan), diffs against SQLite `installed_apps`,
    /// marks missing binaries as `Missing`, activates dormant overrides for newly active apps,
    /// selectively invalidates `routing_cache.bin`, and emits an [`AppIndexUpdatedEvent`] if
    /// anything changed.
    pub async fn fast_scan(&self) -> Result<DiscoveryScanReport> {
        self.fast_scan_with_reason("fast_scan").await
    }

    /// Same as [`Self::fast_scan`], tagging the emitted [`AppIndexUpdatedEvent`] with `reason`.
    pub async fn fast_scan_with_reason(&self, reason: &str) -> Result<DiscoveryScanReport> {
        let discovered = self.discover_binaries();
        let existing_rows = self
            .storage
            .list_installed_apps(None)
            .context("failed to read installed_apps during fast scan")?;
        let existing_map: HashMap<String, InstalledApp> = existing_rows
            .into_iter()
            .map(|row| (row.app_name.to_ascii_lowercase(), row))
            .collect();

        let mut added_apps = Vec::new();
        let mut updated_apps = Vec::new();
        let mut removed_apps = Vec::new();
        let mut unchanged_apps = Vec::new();
        let mut affected_domains: BTreeSet<String> = BTreeSet::new();
        let mut apps_to_invalidate: Vec<(String, String)> = Vec::new();
        let mut newly_active_apps: Vec<String> = Vec::new();

        // 1. Reconcile discovered binaries (new / updated / unchanged).
        // Probe `--version` hashes concurrently across discovered binaries (bounded to 6).
        let probe_flag = self.config.probe_version_flag;
        let probe_inputs: Vec<(String, CraftAppDescriptor, PathBuf)> = discovered
            .iter()
            .map(|(app_name, (desc, bin_path))| (app_name.clone(), **desc, bin_path.clone()))
            .collect();
        let probed: Vec<(String, CraftAppDescriptor, PathBuf, String)> =
            futures::stream::iter(probe_inputs)
                .map(|(app_name, desc, bin_path)| async move {
                    let should_probe = probe_flag && app_name != "zalo";
                    let version_hash = compute_binary_version_hash(&bin_path, should_probe)
                        .await
                        .unwrap_or_else(|_| fallback_metadata_hash(&bin_path));
                    (app_name, desc, bin_path, version_hash)
                })
                .buffer_unordered(6)
                .collect()
                .await;

        for (app_name, desc, bin_path, version_hash) in probed {
            let cli_path_str = bin_path.to_string_lossy().to_string();

            match existing_map.get(&app_name) {
                Some(prev)
                    if prev.status == InstalledAppStatus::Active
                        && prev.version_hash == version_hash
                        && prev.cli_path.as_deref() == Some(cli_path_str.as_str()) =>
                {
                    unchanged_apps.push(app_name.clone());
                }
                Some(prev) => {
                    let was_inactive = prev.status != InstalledAppStatus::Active;
                    let mut updated = prev.clone();
                    updated.domain = desc.domain_scope.to_string();
                    updated.cli_path = Some(cli_path_str);
                    updated.version_hash = version_hash;
                    if updated.batch_transport.trim().is_empty()
                        || updated.batch_transport == "none"
                    {
                        updated.batch_transport = desc.default_batch_transport.to_string();
                    }
                    updated.status = InstalledAppStatus::Active;
                    self.storage
                        .upsert_installed_app(&updated)
                        .with_context(|| format!("failed to upsert updated app `{app_name}`"))?;

                    if was_inactive {
                        added_apps.push(app_name.clone());
                        newly_active_apps.push(app_name.clone());
                    } else {
                        updated_apps.push(app_name.clone());
                    }
                    affected_domains.insert(desc.domain_scope.to_string());
                    apps_to_invalidate.push((app_name.clone(), desc.domain_scope.to_string()));
                }
                None => {
                    let mut app = InstalledApp::new(app_name.clone(), desc.domain_scope, version_hash);
                    app.cli_path = Some(cli_path_str);
                    app.batch_transport = desc.default_batch_transport.to_string();
                    app.status = InstalledAppStatus::Active;
                    self.storage
                        .upsert_installed_app(&app)
                        .with_context(|| format!("failed to insert discovered app `{app_name}`"))?;

                    added_apps.push(app_name.clone());
                    newly_active_apps.push(app_name.clone());
                    affected_domains.insert(desc.domain_scope.to_string());
                    apps_to_invalidate.push((app_name.clone(), desc.domain_scope.to_string()));
                }
            }
        }

        // 2. Mark previously active CLI binary apps whose binaries are no longer present as `Missing`.
        // Skip built-in virtual apps (e.g., `research` with `builtin-*`), MCP-only apps (`zalo`),
        // and any app without a discovered CLI path so they are never stripped from the index.
        for (app_name, prev) in &existing_map {
            let is_cli_binary = KNOWN_CRAFT_CLI_APPS
                .iter()
                .any(|d| d.app_name == app_name.as_str());
            let has_existing_explicit_binary = prev
                .cli_path
                .as_deref()
                .is_some_and(|p| Path::new(p).is_file());
            let is_builtin_or_mcp = prev.version_hash.starts_with("builtin-")
                || prev.version_hash.starts_with("mcp-")
                || prev.cli_path.is_none()
                || (prev.mcp_endpoint.is_some() && has_existing_explicit_binary);
            if prev.status == InstalledAppStatus::Active
                && is_cli_binary
                && !is_builtin_or_mcp
                && !discovered.contains_key(app_name)
            {
                if let Err(err) = self
                    .storage
                    .disable_app_tools(app_name, InstalledAppStatus::Missing)
                {
                    tracing::warn!(app = %app_name, error = %err, "failed to mark missing app");
                    continue;
                }
                removed_apps.push(app_name.clone());
                affected_domains.insert(prev.domain.clone());
                apps_to_invalidate.push((app_name.clone(), prev.domain.clone()));
            }
        }

        // 3. Activate dormant overrides in `tool_overrides.toml` for newly active apps.
        let mut activated_overrides = 0usize;
        if !newly_active_apps.is_empty() {
            activated_overrides = self.activate_dormant_overrides(&newly_active_apps)?;
        }

        // 4. Selectively invalidate ONLY affected apps/domains in `routing_cache.bin`.
        let invalidated_cache_entries = if !apps_to_invalidate.is_empty() {
            invalidate_routing_cache_for_apps(&self.paths.routing_cache_path(), &apps_to_invalidate)
        } else {
            0
        };

        let mut queued_for_index = Vec::with_capacity(added_apps.len() + updated_apps.len());
        queued_for_index.extend(added_apps.iter().cloned());
        queued_for_index.extend(updated_apps.iter().cloned());

        if !added_apps.is_empty()
            || !updated_apps.is_empty()
            || !removed_apps.is_empty()
            || activated_overrides > 0
        {
            let event = AppIndexUpdatedEvent {
                reason: reason.to_string(),
                added_apps: added_apps.clone(),
                updated_apps: updated_apps.clone(),
                removed_apps: removed_apps.clone(),
                activated_overrides,
                invalidated_cache_entries,
                affected_domains: affected_domains.into_iter().collect(),
                timestamp: Utc::now(),
            };
            let _ = self.event_tx.send(event);
        }

        Ok(DiscoveryScanReport {
            discovered_apps: discovered.keys().cloned().collect(),
            added_apps,
            updated_apps,
            removed_apps,
            unchanged_apps,
            queued_for_index,
            activated_overrides,
            invalidated_cache_entries,
        })
    }

    /// JIT Fallback Probe: checks if an `Active` app exists for `domain_scope` in SQLite;
    /// if missing, runs a fast scan before reporting the domain unavailable.
    pub async fn probe_domain_if_missing(
        &self,
        domain_scope: &str,
    ) -> Result<Option<InstalledApp>> {
        let normalized_scope = domain_scope.trim().to_ascii_lowercase();
        if let Some(found) = self.find_active_app_for_domain(&normalized_scope)? {
            return Ok(Some(found));
        }

        let _ = self.fast_scan_with_reason("jit_probe").await?;
        self.find_active_app_for_domain(&normalized_scope)
    }

    /// Starts a `notify::RecommendedWatcher` monitoring `paths.apps_dir` and any
    /// configured `extra_watch_dirs`, debouncing filesystem changes and triggering
    /// incremental [`Self::fast_scan_with_reason`] updates.
    pub fn start_watching(self: &Arc<Self>) -> Result<AppDiscoveryWatcherHandle> {
        let (fs_tx, mut fs_rx) = mpsc::unbounded_channel::<()>();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            if let Ok(event) = res {
                let relevant = matches!(
                    event.kind,
                    EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
                );
                if relevant {
                    let _ = fs_tx.send(());
                }
            }
        })
        .context("failed to initialize notify RecommendedWatcher")?;

        let mut watch_roots = vec![self.paths.apps_dir.clone()];
        watch_roots.extend(self.config.extra_watch_dirs.iter().cloned());

        for root in watch_roots {
            if root.exists()
                && let Err(err) = watcher.watch(&root, RecursiveMode::Recursive)
            {
                tracing::warn!(
                    path = %root.display(),
                    error = %err,
                    "failed to register directory with AppDiscoveryWatcher"
                );
            }
        }

        let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
        let watcher_arc = Arc::clone(self);
        let debounce = self.config.debounce;

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut stop_rx => break,
                    maybe_evt = fs_rx.recv() => {
                        if maybe_evt.is_none() {
                            break;
                        }
                        // Coalesce burst events within `debounce` window.
                        tokio::time::sleep(debounce).await;
                        while fs_rx.try_recv().is_ok() {}
                        if let Err(err) = watcher_arc.fast_scan_with_reason("fs_watch").await {
                            tracing::warn!(error = %err, "incremental app discovery rescan failed");
                        }
                    }
                }
            }
        });

        Ok(AppDiscoveryWatcherHandle {
            _watcher: watcher,
            stop_tx: Some(stop_tx),
        })
    }

    fn find_active_app_for_domain(&self, normalized_scope: &str) -> Result<Option<InstalledApp>> {
        let active = self
            .storage
            .list_installed_apps(Some(InstalledAppStatus::Active))
            .context("failed to query active installed_apps")?;
        Ok(active.into_iter().find(|app| {
            app.domain.eq_ignore_ascii_case(normalized_scope)
                || app.app_name.eq_ignore_ascii_case(normalized_scope)
        }))
    }

    fn activate_dormant_overrides(&self, newly_active_apps: &[String]) -> Result<usize> {
        let overrides_path = self.paths.tool_overrides_path();
        if !overrides_path.is_file() {
            return Ok(0);
        }
        let mut overrides = match ToolOverrides::load_from_path(&overrides_path) {
            Ok(ov) => ov,
            Err(err) => {
                tracing::warn!(
                    path = %overrides_path.display(),
                    error = %err,
                    "failed to load tool_overrides.toml while activating dormant overrides"
                );
                return Ok(0);
            }
        };

        let mut total_activated = 0usize;
        for app_name in newly_active_apps {
            total_activated += overrides.activate_app_overrides(app_name);
        }
        if total_activated > 0 {
            overrides
                .save_to_path(&overrides_path)
                .with_context(|| format!("failed to persist activated overrides to {}", overrides_path.display()))?;
        }
        Ok(total_activated)
    }

    /// Discovers installed Craft CLI binaries in priority order:
    /// 1. `paths.apps_dir` (highest priority — EAA-managed versions/forks)
    /// 2. `extra_search_dirs`
    /// 3. System directories (`C:\Program Files\{ArtCraft,MailCraft,Craft Anything}`,
    ///    `%LOCALAPPDATA%\Programs\ArtCraft\Launcher`)
    /// 4. `PATH`
    pub fn discover_binaries(&self) -> BTreeMap<String, (&'static CraftAppDescriptor, PathBuf)> {
        let mut found: BTreeMap<String, (&'static CraftAppDescriptor, PathBuf)> = BTreeMap::new();

        // Priority 1: `paths.apps_dir`
        scan_apps_dir(&self.paths.apps_dir, &mut found);

        // Priority 2: Caller-configured extra search dirs
        for dir in &self.config.extra_search_dirs {
            scan_dir_shallow(dir, 2, &mut found);
        }

        if self.config.include_system_dirs {
            // Priority 3: Standard Windows Craft install roots
            for dir in default_system_search_dirs() {
                scan_dir_shallow(&dir, 2, &mut found);
            }
            // Priority 4: System PATH
            if let Some(path_var) = std::env::var_os("PATH") {
                for dir in std::env::split_paths(&path_var) {
                    scan_dir_shallow(&dir, 0, &mut found);
                }
            }
        }

        found
    }
}

/// Returns the default system installation directories for Craft apps on Windows.
pub fn default_system_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(windows)]
    {
        for pf in program_files_roots() {
            dirs.push(pf.join("ArtCraft"));
            dirs.push(pf.join("MailCraft"));
            dirs.push(pf.join("Craft Anything"));
        }
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            let base = PathBuf::from(local_app_data);
            dirs.push(base.join("Programs").join("ArtCraft").join("Launcher"));
            dirs.push(base.join("Programs").join("ctdozlite"));
            dirs.push(base.join("ctdozlite"));
        }
        if let Some(app_data) = std::env::var_os("APPDATA") {
            dirs.push(PathBuf::from(app_data).join("ctdozlite"));
        }
    }
    dirs
}

/// Selectively invalidates ONLY entries matching the given `(app_name, domain_scope)` pairs
/// in `routing_cache.bin`, persisting the updated cache if any entries were evicted.
pub fn invalidate_routing_cache_for_apps(
    routing_cache_path: &Path,
    apps_and_domains: &[(String, String)],
) -> usize {
    if !routing_cache_path.is_file() || apps_and_domains.is_empty() {
        return 0;
    }
    let mut cache = match SemanticRoutingCache::load_bincode(routing_cache_path) {
        Ok(c) => c,
        Err(err) => {
            tracing::warn!(
                path = %routing_cache_path.display(),
                error = %err,
                "failed to load routing_cache.bin for selective invalidation"
            );
            return 0;
        }
    };

    let mut evicted = 0usize;
    let mut seen_domains: BTreeSet<String> = BTreeSet::new();
    for (app_name, domain_scope) in apps_and_domains {
        evicted += cache.invalidate_by_app(app_name);
        let scope = if domain_scope.trim().is_empty() {
            domain_scope_for_server(app_name).unwrap_or("")
        } else {
            domain_scope.as_str()
        };
        if !scope.is_empty()
            && seen_domains.insert(scope.to_string())
            && let Some(dom) = AppDomain::from_domain_scope(scope)
        {
            evicted += cache.invalidate_by_domain(dom);
        }
    }

    if evicted > 0
        && let Err(err) = cache.save_bincode(routing_cache_path)
    {
        tracing::warn!(
            path = %routing_cache_path.display(),
            error = %err,
            "failed to save routing_cache.bin after selective invalidation"
        );
    }
    evicted
}

fn scan_apps_dir(
    apps_dir: &Path,
    found: &mut BTreeMap<String, (&'static CraftAppDescriptor, PathBuf)>,
) {
    if !apps_dir.is_dir() {
        return;
    }

    // Check `<apps_dir>/<app>/<version>/<bin>` (preferring newest mtime/version dir)
    // as well as direct `<apps_dir>/<app>/<bin>` and `<apps_dir>/<bin>`.
    for desc in KNOWN_CRAFT_CLI_APPS {
        if found.contains_key(desc.app_name) {
            continue;
        }
        let app_root = apps_dir.join(desc.app_name);
        if app_root.is_dir() {
            if desc.app_name == "zalo" {
                if let Some(best_zalo) = find_best_zalo_binary_in_app_dir(&app_root) {
                    found.insert(desc.app_name.to_string(), (desc, best_zalo));
                    continue;
                }
            } else if let Some(best) = find_best_binary_in_app_dir(&app_root, desc.binary_stem) {
                found.insert(desc.app_name.to_string(), (desc, best));
                continue;
            }
        }
        if let Some(direct) = matching_binary_in_dir(apps_dir, desc.binary_stem) {
            found.insert(desc.app_name.to_string(), (desc, direct));
        }
    }
}

fn find_best_binary_in_app_dir(app_root: &Path, binary_stem: &str) -> Option<PathBuf> {
    discover_highest_semver_cli(app_root, binary_stem)
}

fn parse_dir_semver(name: &str) -> Option<(u64, u64, u64)> {
    let trimmed = name
        .trim()
        .trim_start_matches(['v', 'V'])
        .split(['-', '+'])
        .next()?;
    let mut parts = trimmed.split('.');
    let maj = parts.next()?.parse::<u64>().ok()?;
    let min = parts.next().and_then(|p| p.parse::<u64>().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|p| p.parse::<u64>().ok()).unwrap_or(0);
    Some((maj, min, patch))
}

fn compare_version_dirs_desc(a: &Path, b: &Path) -> std::cmp::Ordering {
    let a_name = a.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let b_name = b.file_name().and_then(|n| n.to_str()).unwrap_or("");
    match (parse_dir_semver(a_name), parse_dir_semver(b_name)) {
        (Some(av), Some(bv)) => bv.cmp(&av).then_with(|| b_name.cmp(a_name)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => b.cmp(a),
    }
}

fn find_best_zalo_binary_in_app_dir(app_root: &Path) -> Option<PathBuf> {
    let pick_bin = |dir: &Path| -> Option<PathBuf> {
        let exact = matching_binary_in_dir(dir, "ctdozlite");
        if exact.is_some() {
            return exact;
        }
        let Ok(files) = fs::read_dir(dir) else {
            return None;
        };
        files
            .flatten()
            .map(|e| e.path())
            .find(|p| {
                p.is_file()
                    && is_executable_candidate(p)
                    && app_descriptor_from_binary_path(p)
                        .is_some_and(|d| d.app_name == "zalo")
            })
    };

    if let Some(apps_dir) = app_root.parent()
        && let Some(preferred_dir) = craft_installer::find_preferred_zalo_data_dir(apps_dir, None)
        && preferred_dir.starts_with(app_root)
        && let Some(bin) = pick_bin(&preferred_dir)
    {
        return Some(bin);
    }

    let entries = fs::read_dir(app_root).ok()?;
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

    let mut fallback: Option<PathBuf> = None;
    for dir in subdirs {
        if let Some(bin) = pick_bin(&dir) {
            if craft_installer::has_zalo_session_data(&dir) {
                return Some(bin);
            }
            if fallback.is_none() {
                fallback = Some(bin);
            }
        }
    }
    fallback
}

fn scan_dir_shallow(
    dir: &Path,
    max_depth: usize,
    found: &mut BTreeMap<String, (&'static CraftAppDescriptor, PathBuf)>,
) {
    if !dir.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            if let Some(desc) = app_descriptor_from_binary_path(&path)
                && is_executable_candidate(&path)
            {
                found
                    .entry(desc.app_name.to_string())
                    .or_insert((desc, path));
            }
        } else if max_depth > 0 && path.is_dir() {
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with('.'))
            {
                continue;
            }
            scan_dir_shallow(&path, max_depth - 1, found);
        }
    }
}

fn matching_binary_in_dir(dir: &Path, binary_stem: &str) -> Option<PathBuf> {
    let exe_candidate = dir.join(format!("{binary_stem}.exe"));
    if exe_candidate.is_file() {
        return Some(exe_candidate);
    }
    let plain_candidate = dir.join(binary_stem);
    if plain_candidate.is_file() {
        return Some(plain_candidate);
    }
    None
}

fn is_executable_candidate(path: &Path) -> bool {
    if cfg!(windows) {
        path.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
            || path.extension().is_none()
    } else {
        true
    }
}

/// Computes `BLAKE3(version_output + "\n" + mtime_nanos + "\n" + size_bytes)`.
pub async fn compute_binary_version_hash(
    binary_path: &Path,
    probe_version_flag: bool,
) -> Result<String> {
    let meta = fs::metadata(binary_path)
        .with_context(|| format!("failed to stat binary {}", binary_path.display()))?;
    let size = meta.len();
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    let version_str = if probe_version_flag {
        probe_binary_version(binary_path).await.unwrap_or_default()
    } else {
        String::new()
    };

    let mut hasher = blake3::Hasher::new();
    hasher.update(version_str.trim().as_bytes());
    hasher.update(b"\n");
    hasher.update(mtime_nanos.to_string().as_bytes());
    hasher.update(b"\n");
    hasher.update(size.to_string().as_bytes());
    Ok(hasher.finalize().to_hex().to_string())
}

fn fallback_metadata_hash(binary_path: &Path) -> String {
    let (size, mtime_nanos) = fs::metadata(binary_path)
        .map(|m| {
            let mt = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            (m.len(), mt)
        })
        .unwrap_or((0, 0));
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"\n");
    hasher.update(mtime_nanos.to_string().as_bytes());
    hasher.update(b"\n");
    hasher.update(size.to_string().as_bytes());
    hasher.finalize().to_hex().to_string()
}

async fn probe_binary_version(binary_path: &Path) -> Option<String> {
    let mut cmd = tokio::process::Command::new(binary_path);
    cmd.arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let output = tokio::time::timeout(VERSION_PROBE_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !stdout.is_empty() {
        return Some(stdout);
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !stderr.is_empty() {
        return Some(stderr);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use mcp_router::ToolOverride;

    fn test_paths_and_storage() -> (tempfile::TempDir, DataPaths, Storage) {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = DataPaths::from_root(dir.path().to_path_buf());
        paths.ensure_dirs().expect("ensure dirs");
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).expect("open storage");
        (dir, paths, storage)
    }

    fn isolated_config() -> AppDiscoveryConfig {
        AppDiscoveryConfig {
            extra_search_dirs: Vec::new(),
            extra_watch_dirs: Vec::new(),
            include_system_dirs: false,
            debounce: Duration::from_millis(50),
            probe_version_flag: false,
        }
    }

    #[tokio::test]
    async fn fast_scan_discovers_updates_and_marks_missing_with_selective_cache_invalidation() {
        let (_dir, paths, storage) = test_paths_and_storage();

        // Seed dormant override for `word` and routing cache entries for `word` & `pdf`.
        let mut overrides = ToolOverrides::default();
        overrides.tools.insert(
            "word__convert".to_string(),
            ToolOverride {
                description: None,
                append_description: Some("Dormant Word rule".to_string()),
                tags: vec!["word_fast".to_string()],
                replace_tags: false,
                is_core: None,
                is_destructive: None,
                domain: Some(AppDomain::Word),
                exposure_tier: None,
                dormant: true,
            },
        );
        overrides
            .save_to_path(&paths.tool_overrides_path())
            .expect("save overrides");

        let mut cache = SemanticRoutingCache::new();
        cache.record(
            vec![1.0, 0.0],
            Some(AppDomain::Word),
            vec!["word__convert".to_string()],
        );
        cache.record(
            vec![0.0, 1.0],
            Some(AppDomain::Pdf),
            vec!["pdf__merge".to_string()],
        );
        cache
            .save_bincode(&paths.routing_cache_path())
            .expect("save cache");

        // Place fake wordcraft-cli.exe in apps_dir/word/0.21.0/
        let word_dir = paths.apps_dir.join("word").join("0.21.0");
        fs::create_dir_all(&word_dir).expect("mkdir");
        let word_bin = word_dir.join("wordcraft-cli.exe");
        fs::write(&word_bin, b"dummy-word-v1").expect("write bin");

        let watcher = AppDiscoveryWatcher::with_config(
            paths.clone(),
            storage.clone(),
            isolated_config(),
        );
        let mut rx = watcher.subscribe();

        let report1 = watcher.fast_scan().await.expect("scan 1");
        assert_eq!(report1.added_apps, vec!["word".to_string()]);
        assert_eq!(report1.activated_overrides, 1);
        assert_eq!(report1.invalidated_cache_entries, 1);

        // Verify event emitted.
        let evt = rx.try_recv().expect("event received");
        assert_eq!(evt.added_apps, vec!["word".to_string()]);
        assert_eq!(evt.activated_overrides, 1);

        // Verify dormant override was activated in tool_overrides.toml.
        let reloaded_ov =
            ToolOverrides::load_from_path(&paths.tool_overrides_path()).expect("reload ov");
        assert!(!reloaded_ov.tools["word__convert"].dormant);

        // Verify ONLY `word` was evicted from routing_cache.bin (`pdf` remains!).
        let reloaded_cache =
            SemanticRoutingCache::load_bincode(&paths.routing_cache_path()).expect("reload cache");
        assert_eq!(reloaded_cache.len(), 1);

        // Second scan with no changes -> unchanged.
        let report2 = watcher.fast_scan().await.expect("scan 2");
        assert_eq!(report2.unchanged_apps, vec!["word".to_string()]);
        assert!(report2.added_apps.is_empty());

        // Remove binary -> marked Missing.
        fs::remove_file(&word_bin).expect("remove bin");
        let report3 = watcher.fast_scan().await.expect("scan 3");
        assert_eq!(report3.removed_apps, vec!["word".to_string()]);
        let row = storage
            .get_installed_app("word")
            .expect("get")
            .expect("row");
        assert_eq!(row.status, InstalledAppStatus::Missing);
    }

    #[tokio::test]
    async fn jit_probe_discovers_newly_dropped_binary() {
        let (_dir, paths, storage) = test_paths_and_storage();
        let watcher = AppDiscoveryWatcher::with_config(
            paths.clone(),
            storage.clone(),
            isolated_config(),
        );

        assert!(
            watcher
                .probe_domain_if_missing("office.pdf")
                .await
                .expect("probe 1")
                .is_none()
        );

        let pdf_dir = paths.apps_dir.join("pdf").join("0.23.1");
        fs::create_dir_all(&pdf_dir).expect("mkdir");
        fs::write(pdf_dir.join("pdfcraft-cli.exe"), b"dummy-pdf").expect("write pdf");

        let found = watcher
            .probe_domain_if_missing("office.pdf")
            .await
            .expect("probe 2")
            .expect("pdf discovered");
        assert_eq!(found.app_name, "pdf");
        assert_eq!(found.domain, "office.pdf");
        assert_eq!(found.status, InstalledAppStatus::Active);
    }

    #[tokio::test]
    async fn fast_scan_preserves_builtin_and_mcp_only_active_apps() {
        let (_dir, paths, storage) = test_paths_and_storage();

        let mut research = InstalledApp::new("research", "research.web", "builtin-1.0");
        research.status = InstalledAppStatus::Active;
        storage.upsert_installed_app(&research).unwrap();

        let mut zalo = InstalledApp::new("zalo", "comm.zalo", "mcp-1.0");
        zalo.status = InstalledAppStatus::Active;
        storage.upsert_installed_app(&zalo).unwrap();

        let watcher = AppDiscoveryWatcher::with_config(
            paths.clone(),
            storage.clone(),
            isolated_config(),
        );
        let report = watcher.fast_scan().await.expect("scan");
        assert!(report.removed_apps.is_empty());
        assert_eq!(
            storage.get_installed_app("research").unwrap().unwrap().status,
            InstalledAppStatus::Active
        );
        assert_eq!(
            storage.get_installed_app("zalo").unwrap().unwrap().status,
            InstalledAppStatus::Active
        );
    }

    #[test]
    fn discover_binaries_selects_highest_semver_and_skips_staging_dirs() {
        let (_dir, paths, storage) = test_paths_and_storage();
        let word_root = paths.apps_dir.join("word");
        let v0_10 = word_root.join("0.10.0");
        let v0_9 = word_root.join("0.9.0");
        let staging = word_root.join(".staging-99.0.0");
        fs::create_dir_all(&v0_10).expect("mkdir 0.10.0");
        fs::create_dir_all(&v0_9).expect("mkdir 0.9.0");
        fs::create_dir_all(&staging).expect("mkdir .staging-99.0.0");

        let bin_0_10 = v0_10.join("wordcraft-cli.exe");
        let bin_0_9 = v0_9.join("wordcraft-cli.exe");
        let bin_staging = staging.join("wordcraft-cli.exe");

        // Write 0.10.0 first, then 0.9.0, then .staging-99.0.0 so both 0.9.0 and .staging
        // have equal-or-newer mtimes than 0.10.0.
        fs::write(&bin_0_10, b"v0.10.0").expect("write 0.10.0");
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&bin_0_9, b"v0.9.0").expect("write 0.9.0");
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&bin_staging, b"staging-99").expect("write staging");

        let watcher = AppDiscoveryWatcher::with_config(
            paths.clone(),
            storage,
            isolated_config(),
        );
        let discovered = watcher.discover_binaries();
        let (_, chosen) = discovered.get("word").expect("word discovered");
        assert_eq!(chosen, &bin_0_10);
    }

    #[test]
    fn scan_dir_shallow_skips_dot_prefixed_staging_dirs() {
        let (_dir, paths, storage) = test_paths_and_storage();
        let extra = paths.apps_dir.parent().unwrap().join("extra_bins");
        let staging = extra.join(".staging-cad");
        fs::create_dir_all(&staging).expect("mkdir staging");
        fs::write(staging.join("cadcraft-cli.exe"), b"staging-cad").expect("write");

        let mut cfg = isolated_config();
        cfg.extra_search_dirs.push(extra);
        let watcher = AppDiscoveryWatcher::with_config(paths, storage, cfg);
        let discovered = watcher.discover_binaries();
        assert!(!discovered.contains_key("cad"));
    }

    #[test]
    fn zalo_descriptor_matches_app_domain_scope() {
        let desc = craft_app_descriptor("zalo").expect("zalo descriptor");
        assert_eq!(desc.domain_scope, AppDomain::Zalo.domain_scope());
        assert_eq!(AppDomain::from_domain_scope(desc.domain_scope), Some(AppDomain::Zalo));
    }

    #[test]
    fn find_best_zalo_prefers_session_and_semver_desc() {
        let (_dir, paths, storage) = test_paths_and_storage();
        let zalo_root = paths.apps_dir.join("zalo");
        let v0_1_8 = zalo_root.join("0.1.8");
        let v0_2_1 = zalo_root.join("0.2.1");
        let v0_10_0 = zalo_root.join("0.10.0");
        for d in [&v0_1_8, &v0_2_1, &v0_10_0] {
            fs::create_dir_all(d).expect("mkdir");
            fs::write(d.join("ctdozlite.exe"), b"bin").expect("write bin");
        }

        // Without session data, highest semver (0.10.0) wins over lex-higher 0.2.1.
        let watcher = AppDiscoveryWatcher::with_config(paths.clone(), storage.clone(), isolated_config());
        let (_, chosen) = watcher.discover_binaries().remove("zalo").expect("zalo");
        assert_eq!(chosen, v0_10_0.join("ctdozlite.exe"));

        // Older session in 0.1.8 vs newer session in 0.2.1 -> newest session (0.2.1) wins.
        fs::write(v0_1_8.join("session.json"), b"{\"old\":true}").expect("write old session");
        std::thread::sleep(Duration::from_millis(25));
        fs::write(v0_2_1.join("session.json"), b"{\"new\":true}").expect("write new session");
        let (_, chosen_session) = watcher.discover_binaries().remove("zalo").expect("zalo");
        assert_eq!(chosen_session, v0_2_1.join("ctdozlite.exe"));
    }
}
