use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use agent_types::McpServerConfig;
use serde::{Deserialize, Serialize};
use tokio::process::{Child, Command};

pub const DEFAULT_MAX_MEMORY_BYTES: u64 = 1024 * 1024 * 1024;
pub const DEFAULT_MAX_ACTIVE_PROCESSES: u32 = 32;

const MINIMAL_WINDOWS_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "PATHEXT",
    "SYSTEMROOT",
    "WINDIR",
    "COMSPEC",
    "TEMP",
    "TMP",
    "SYSTEMDRIVE",
];

const BASELINE_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "PATHEXT",
    "SYSTEMROOT",
    "WINDIR",
    "COMSPEC",
    "TEMP",
    "TMP",
    "TMPDIR",
    "HOME",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "COMMONPROGRAMFILES",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "TZ",
    "USER",
    "USERNAME",
    "LOGNAME",
    "SHELL",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "OS",
    "COMPUTERNAME",
    "XDG_RUNTIME_DIR",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_DATA_DIRS",
    "XDG_CONFIG_DIRS",
    "SYSTEMDRIVE",
    "COMMONPROGRAMFILES(X86)",
    "COMMONPROGRAMW6432",
    "PROGRAMW6432",
    "ALLUSERSPROFILE",
    "PUBLIC",
    "LC_COLLATE",
    "LC_MESSAGES",
    "LC_MONETARY",
    "LC_NUMERIC",
    "LC_TIME",
    "FONTCONFIG_PATH",
    "FONTCONFIG_FILE",
    "FONTCONFIG_SYSROOT",
];

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SandboxMode {
    #[default]
    Standard,
    Bubblewrap {
        #[serde(default)]
        ro_binds: Vec<PathBuf>,
        #[serde(default)]
        rw_binds: Vec<PathBuf>,
        #[serde(default)]
        share_net: bool,
    },
    Docker {
        image: String,
        #[serde(default)]
        workspace_mount: Option<PathBuf>,
        #[serde(default = "default_true")]
        network_none: bool,
        #[serde(default = "default_true")]
        read_only_rootfs: bool,
        #[serde(default)]
        memory_mb: Option<u64>,
        #[serde(default)]
        cpus: Option<f64>,
    },
}

fn default_true() -> bool {
    true
}

pub fn default_max_memory_bytes() -> Option<u64> {
    Some(DEFAULT_MAX_MEMORY_BYTES)
}

pub fn default_max_active_processes() -> Option<u32> {
    Some(DEFAULT_MAX_ACTIVE_PROCESSES)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SandboxConfig {
    #[serde(default)]
    pub mode: SandboxMode,
    #[serde(default = "default_true")]
    pub scrub_env: bool,
    #[serde(default = "default_env_allowlist")]
    pub env_allowlist: Vec<String>,
    #[serde(default = "default_true")]
    pub enable_windows_job_object: bool,
    /// When `true`, failure to attach an OS-level process sandbox (such as a Windows
    /// Job Object) returns an error instead of continuing unsandboxed.
    #[serde(default)]
    pub strict_sandbox: bool,
    #[serde(default = "default_max_memory_bytes")]
    pub max_memory_bytes: Option<u64>,
    #[serde(default = "default_max_active_processes")]
    pub max_active_processes: Option<u32>,
    /// Optional workspace root that constrains the child process `current_dir` via `PathJail`.
    #[serde(default)]
    pub allowed_workspace_root: Option<PathBuf>,
    /// Optional explicit working directory for the child process. When `allowed_workspace_root`
    /// is set, this path must resolve strictly inside that root.
    #[serde(default)]
    pub working_dir: Option<PathBuf>,
}

pub fn default_env_allowlist() -> Vec<String> {
    BASELINE_ENV_ALLOWLIST
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

impl SandboxConfig {
    /// Returns a minimal Windows runtime environment allowlist containing only core OS variables
    /// required to spawn subprocesses without leaking user profile or API credential variables.
    pub fn minimal_windows_allowlist() -> Vec<String> {
        MINIMAL_WINDOWS_ENV_ALLOWLIST
            .iter()
            .map(|s| (*s).to_string())
            .collect()
    }

    /// Resolves and validates the working directory for spawning `server_name`.
    ///
    /// - When `allowed_workspace_root` is set, uses [`crate::PathJail`] to guarantee the resolved
    ///   directory stays strictly inside that root (rejecting traversal, symlink escapes, and
    ///   outside paths with [`crate::McpError::PathViolation`]).
    /// - When `allowed_workspace_root` is `None` and `working_dir` is `Some`, safely canonicalizes
    ///   the directory (rejecting NUL bytes and Windows drive-relative paths).
    /// - When neither is configured, returns an isolated per-server scratch directory under the
    ///   system temp dir.
    pub fn resolve_and_validate_working_dir(
        &self,
        server_name: &str,
        cfg: &McpServerConfig,
    ) -> crate::Result<PathBuf> {
        let sanitize = |name: &str| {
            let s: String = name
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                        c.to_ascii_lowercase()
                    } else {
                        '_'
                    }
                })
                .collect();
            if s.is_empty() {
                "server".to_string()
            } else {
                s
            }
        };

        match (&self.allowed_workspace_root, &self.working_dir) {
            (Some(root), Some(wd)) => {
                let jail = crate::PathJail::new([root.clone()])?;
                Ok(jail.resolve_and_check(wd)?)
            }
            (Some(root), None) => {
                let jail = crate::PathJail::new([root.clone()])?;
                let root_canon = jail.allowed_roots()[0].clone();
                if crate::requires_isolated_cwd(server_name, cfg) {
                    let sub = root_canon.join(".mcp-cwd").join(sanitize(server_name));
                    Ok(jail.resolve_and_check(&sub)?)
                } else {
                    Ok(root_canon)
                }
            }
            (None, Some(wd)) => crate::path_jail::canonicalize_safe(wd)
                .map_err(|e| crate::McpError::PathViolation(e.to_string())),
            (None, None) => Ok(crate::isolated_server_cwd(server_name)),
        }
    }
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            mode: SandboxMode::Standard,
            scrub_env: true,
            env_allowlist: default_env_allowlist(),
            enable_windows_job_object: true,
            strict_sandbox: false,
            max_memory_bytes: default_max_memory_bytes(),
            max_active_processes: default_max_active_processes(),
            allowed_workspace_root: None,
            working_dir: None,
        }
    }
}

/// Validates and normalizes a host path for Docker `--mount type=bind,source=...,target=/workspace`.
///
/// Strips Windows verbatim prefixes (`\\?\`) and rejects empty paths, NUL bytes, newlines,
/// and commas (which would inject extra CSV options into Docker `--mount`).
pub fn validate_docker_mount_path(ws: &std::path::Path) -> std::result::Result<String, String> {
    if ws.as_os_str().is_empty() {
        return Err("Docker workspace mount path is empty".to_string());
    }
    if ws.as_os_str().as_encoded_bytes().contains(&0) {
        return Err("Docker workspace mount path contains NUL byte".to_string());
    }
    let cleaned = crate::path_jail::strip_windows_verbatim_prefix(ws);
    if crate::path_jail::is_windows_drive_relative_path(&cleaned) {
        return Err(format!(
            "Docker workspace mount path cannot be Windows drive-relative: {}",
            ws.display()
        ));
    }
    let text = cleaned.to_string_lossy().into_owned();
    if text.trim().is_empty() {
        return Err("Docker workspace mount path is blank".to_string());
    }
    if text.contains('\n') || text.contains('\r') {
        return Err("Docker workspace mount path contains newline control characters".to_string());
    }
    if text.contains(',') {
        return Err(format!(
            "Docker workspace mount path contains comma `,` which is unsafe for `--mount` CSV syntax: {text}"
        ));
    }
    Ok(text)
}

/// Returns `true` if `key` matches a secret/credential environment variable pattern.
pub fn is_sensitive_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    upper.ends_with("_API_KEY")
        || upper == "API_KEY"
        || upper == "EAA_API_KEY"
        || upper == "EAA_LIVE_API_KEY"
        || upper.starts_with("EAA_SECRET")
        || upper.starts_with("EAA_TOKEN")
        || upper.contains("_SECRET")
        || upper == "SECRET"
        || upper.contains("_TOKEN")
        || upper == "TOKEN"
        || upper.contains("_PASSWORD")
        || upper == "PASSWORD"
        || upper.contains("_CREDENTIAL")
        || upper == "CREDENTIAL"
        || upper.starts_with("AWS_")
        || upper.starts_with("OPENAI_")
        || upper.starts_with("ANTHROPIC_")
        || upper.starts_with("GEMINI_")
        || upper.starts_with("DEEPSEEK_")
        || upper.starts_with("OPENROUTER_")
        || upper.starts_with("GROQ_")
        || upper.starts_with("XAI_")
        || upper == "OLLAMA_API_KEY"
        || upper == "GITHUB_TOKEN"
        || upper == "DATABASE_URL"
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpProcessAuditKind {
    Spawned,
    SpawnDenied,
    SpawnFailed,
    Terminated,
    JobClosed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpProcessAuditEvent {
    pub timestamp_ms: u64,
    pub kind: McpProcessAuditKind,
    pub server_name: String,
    pub command: String,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub working_dir: Option<PathBuf>,
    pub windows_job_attached: bool,
    #[serde(default)]
    pub max_memory_bytes: Option<u64>,
    #[serde(default)]
    pub max_active_processes: Option<u32>,
    #[serde(default)]
    pub scrubbed_env_count: usize,
    #[serde(default)]
    pub reason: Option<String>,
}

pub const DEFAULT_MAX_AUDIT_EVENTS: usize = 1_000;

/// Thread-safe bounded ring-buffer audit log for MCP subprocess sandbox lifecycle events.
#[derive(Debug, Clone)]
pub struct McpSandboxAuditLog {
    events: Arc<Mutex<VecDeque<McpProcessAuditEvent>>>,
    max_events: usize,
}

impl Default for McpSandboxAuditLog {
    fn default() -> Self {
        Self::with_max_events(DEFAULT_MAX_AUDIT_EVENTS)
    }
}

impl McpSandboxAuditLog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_max_events(max_events: usize) -> Self {
        Self {
            events: Arc::new(Mutex::new(VecDeque::with_capacity(
                max_events.min(DEFAULT_MAX_AUDIT_EVENTS),
            ))),
            max_events,
        }
    }

    pub fn max_events(&self) -> usize {
        self.max_events
    }

    pub fn record(&self, event: McpProcessAuditEvent) {
        tracing::info!(
            target: "mcp_sandbox_audit",
            kind = ?event.kind,
            server = %event.server_name,
            command = %event.command,
            pid = ?event.pid,
            working_dir = ?event.working_dir.as_deref().map(|p| p.display().to_string()),
            windows_job_attached = event.windows_job_attached,
            max_memory_bytes = ?event.max_memory_bytes,
            max_active_processes = ?event.max_active_processes,
            scrubbed_env_count = event.scrubbed_env_count,
            reason = ?event.reason,
            "mcp sandbox process lifecycle event"
        );
        if self.max_events == 0 {
            return;
        }
        let mut guard = self.events.lock().unwrap_or_else(|e| e.into_inner());
        while guard.len() >= self.max_events {
            guard.pop_front();
        }
        guard.push_back(event);
    }

    pub fn snapshot(&self) -> Vec<McpProcessAuditEvent> {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    pub fn len(&self) -> usize {
        self.events.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&self) {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedCommand {
    pub program: String,
    pub args: Vec<String>,
    pub envs: BTreeMap<String, String>,
    pub clear_env: bool,
}

#[cfg(windows)]
mod win_job {
    use std::ffi::c_void;

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
    const JOB_OBJECT_LIMIT_ACTIVE_PROCESS: u32 = 0x0000_0008;
    const JOB_OBJECT_LIMIT_JOB_MEMORY: u32 = 0x0000_0200;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(lp_job_attributes: *const c_void, lp_name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            h_job: *mut c_void,
            job_object_information_class: u32,
            lp_job_information: *const c_void,
            cb_job_information_length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(h_job: *mut c_void, h_process: *mut c_void) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    pub struct WindowsJobGuard {
        handle: *mut c_void,
    }

    // Kernel Job Object handles are safe to send across threads and close from another thread.
    unsafe impl Send for WindowsJobGuard {}
    unsafe impl Sync for WindowsJobGuard {}

    impl Drop for WindowsJobGuard {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                unsafe {
                    let _ = CloseHandle(self.handle);
                }
                self.handle = std::ptr::null_mut();
            }
        }
    }

    pub fn attach_job_object(
        raw_process_handle: *mut c_void,
        max_memory_bytes: Option<u64>,
        max_active_processes: Option<u32>,
    ) -> std::io::Result<WindowsJobGuard> {
        if raw_process_handle.is_null() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "child process handle is null",
            ));
        }
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                let err = std::io::Error::last_os_error();
                return Err(std::io::Error::new(
                    err.kind(),
                    format!("CreateJobObjectW returned null: {err}"),
                ));
            }

            let mut info = JobObjectExtendedLimitInformation::default();
            let mut flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

            if let Some(mem) = max_memory_bytes
                && mem > 0
            {
                flags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
                info.job_memory_limit = usize::try_from(mem).unwrap_or(usize::MAX);
            }
            if let Some(procs) = max_active_processes
                && procs > 0
            {
                flags |= JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
                info.basic_limit_information.active_process_limit = procs;
            }
            info.basic_limit_information.limit_flags = flags;

            let ok_set = SetInformationJobObject(
                job,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                (&raw const info).cast::<c_void>(),
                std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
            );
            if ok_set == 0 {
                let err = std::io::Error::last_os_error();
                let _ = CloseHandle(job);
                return Err(std::io::Error::new(
                    err.kind(),
                    format!("SetInformationJobObject failed: {err}"),
                ));
            }

            let ok_assign = AssignProcessToJobObject(job, raw_process_handle);
            if ok_assign == 0 {
                let err = std::io::Error::last_os_error();
                let _ = CloseHandle(job);
                return Err(std::io::Error::new(
                    err.kind(),
                    format!("AssignProcessToJobObject failed: {err}"),
                ));
            }

            Ok(WindowsJobGuard { handle: job })
        }
    }
}

/// Keeps OS-level sandbox resources (such as a Windows Job Object) alive for the child lifetime.
pub struct ProcessSandboxGuard {
    #[cfg(windows)]
    windows_job: Option<win_job::WindowsJobGuard>,
    audit_log: Option<McpSandboxAuditLog>,
    server_name: String,
    command: String,
    pid: Option<u32>,
    working_dir: Option<PathBuf>,
    windows_job_attached: bool,
    max_memory_bytes: Option<u64>,
    max_active_processes: Option<u32>,
}

impl ProcessSandboxGuard {
    pub fn is_windows_job_attached(&self) -> bool {
        self.windows_job_attached
    }

    pub fn pid(&self) -> Option<u32> {
        self.pid
    }
}

impl Drop for ProcessSandboxGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        let had_job = self.windows_job.take().is_some();
        #[cfg(not(windows))]
        let had_job = false;

        if (had_job || self.windows_job_attached)
            && let Some(audit_log) = &self.audit_log
        {
            audit_log.record(McpProcessAuditEvent {
                timestamp_ms: crate::now_epoch_ms(),
                kind: McpProcessAuditKind::JobClosed,
                server_name: self.server_name.clone(),
                command: self.command.clone(),
                pid: self.pid,
                working_dir: self.working_dir.clone(),
                windows_job_attached: self.windows_job_attached,
                max_memory_bytes: self.max_memory_bytes,
                max_active_processes: self.max_active_processes,
                scrubbed_env_count: 0,
                reason: Some("process sandbox guard dropped".to_string()),
            });
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SandboxRunner {
    config: SandboxConfig,
    audit_log: McpSandboxAuditLog,
}

impl SandboxRunner {
    pub fn new(config: SandboxConfig) -> Self {
        Self {
            config,
            audit_log: McpSandboxAuditLog::new(),
        }
    }

    pub fn with_audit_log(mut self, audit_log: McpSandboxAuditLog) -> Self {
        self.audit_log = audit_log;
        self
    }

    pub fn config(&self) -> &SandboxConfig {
        &self.config
    }

    pub fn audit_log(&self) -> McpSandboxAuditLog {
        self.audit_log.clone()
    }

    pub fn record_audit(&self, event: McpProcessAuditEvent) {
        self.audit_log.record(event);
    }

    pub fn resolve_and_validate_working_dir(
        &self,
        server_name: &str,
        cfg: &McpServerConfig,
    ) -> crate::Result<PathBuf> {
        self.config.resolve_and_validate_working_dir(server_name, cfg)
    }

    fn is_allowlisted(&self, key: &str) -> bool {
        self.config
            .env_allowlist
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(key))
    }

    pub fn prepare_command(&self, cfg: &McpServerConfig) -> PreparedCommand {
        let inherited: BTreeMap<String, String> = std::env::vars().collect();
        self.prepare_command_with_env(cfg, &inherited)
    }

    /// Pure command builder suitable for deterministic unit tests.
    pub fn prepare_command_with_env(
        &self,
        cfg: &McpServerConfig,
        inherited_env: &BTreeMap<String, String>,
    ) -> PreparedCommand {
        self.prepare_command_with_env_and_stats(cfg, inherited_env).0
    }

    /// Pure command builder that also returns the count of inherited env keys dropped.
    pub fn prepare_command_with_env_and_stats(
        &self,
        cfg: &McpServerConfig,
        inherited_env: &BTreeMap<String, String>,
    ) -> (PreparedCommand, usize) {
        let mut envs = BTreeMap::new();
        let clear_env = self.config.scrub_env;
        let mut kept_from_inherited = 0usize;

        if self.config.scrub_env {
            // Strict allowlist + defense-in-depth: NEVER inherit sensitive secret keys from the
            // parent environment, even if mistakenly listed in `env_allowlist`.
            for (k, v) in inherited_env {
                if self.is_allowlisted(k) && !is_sensitive_env_key(k) {
                    envs.insert(k.clone(), v.clone());
                    kept_from_inherited += 1;
                }
            }
        } else {
            // Defense-in-depth: even when `scrub_env` is disabled, never inherit sensitive keys.
            for (k, v) in inherited_env {
                if !is_sensitive_env_key(k) {
                    envs.insert(k.clone(), v.clone());
                    kept_from_inherited += 1;
                }
            }
        }

        let scrubbed_env_count = inherited_env.len().saturating_sub(kept_from_inherited);

        // Explicit server env entries always override scrubbing (e.g., MOCK_* vars).
        for (k, v) in &cfg.env {
            envs.insert(k.clone(), v.clone());
        }

        let prepared = match &self.config.mode {
            SandboxMode::Standard => PreparedCommand {
                program: cfg.command.clone(),
                args: cfg.args.clone(),
                envs,
                clear_env,
            },
            SandboxMode::Bubblewrap {
                ro_binds,
                rw_binds,
                share_net,
            } => {
                let mut args = vec!["--die-with-parent".to_string(), "--unshare-all".to_string()];
                if *share_net {
                    args.push("--share-net".to_string());
                }
                args.extend([
                    "--proc".to_string(),
                    "/proc".to_string(),
                    "--dev".to_string(),
                    "/dev".to_string(),
                    "--tmpfs".to_string(),
                    "/tmp".to_string(),
                ]);
                for p in ro_binds {
                    let s = p.to_string_lossy().into_owned();
                    args.push("--ro-bind".to_string());
                    args.push(s.clone());
                    args.push(s);
                }
                for p in rw_binds {
                    let s = p.to_string_lossy().into_owned();
                    args.push("--bind".to_string());
                    args.push(s.clone());
                    args.push(s);
                }
                args.push("--".to_string());
                args.push(cfg.command.clone());
                args.extend(cfg.args.iter().cloned());
                PreparedCommand {
                    program: "bwrap".to_string(),
                    args,
                    envs,
                    clear_env,
                }
            }
            SandboxMode::Docker {
                image,
                workspace_mount,
                network_none,
                read_only_rootfs,
                memory_mb,
                cpus,
            } => {
                let mut args = vec!["run".to_string(), "--rm".to_string(), "-i".to_string()];
                if *network_none {
                    args.push("--network".to_string());
                    args.push("none".to_string());
                }
                if *read_only_rootfs {
                    args.push("--read-only".to_string());
                }
                if let Some(mem) = memory_mb {
                    args.push("--memory".to_string());
                    args.push(format!("{mem}m"));
                }
                if let Some(c) = cpus {
                    args.push("--cpus".to_string());
                    args.push(format!("{c}"));
                }
                if let Some(ws) = workspace_mount {
                    match validate_docker_mount_path(ws) {
                        Ok(clean_ws) => {
                            args.push("--mount".to_string());
                            args.push(format!("type=bind,source={clean_ws},target=/workspace"));
                            args.push("-w".to_string());
                            args.push("/workspace".to_string());
                        }
                        Err(reason) => {
                            tracing::warn!(
                                path = %ws.display(),
                                reason = %reason,
                                "skipping invalid Docker workspace mount path"
                            );
                        }
                    }
                }
                // Forward only explicit cfg.env entries into the container so host OS vars don't break Linux images.
                for (k, v) in &cfg.env {
                    args.push("-e".to_string());
                    args.push(format!("{k}={v}"));
                }
                args.push(image.clone());
                args.push(cfg.command.clone());
                args.extend(cfg.args.iter().cloned());
                PreparedCommand {
                    program: "docker".to_string(),
                    args,
                    envs,
                    clear_env,
                }
            }
        };
        (prepared, scrubbed_env_count)
    }

    pub fn to_tokio_command(&self, cfg: &McpServerConfig) -> Command {
        self.to_tokio_command_with_stats(cfg).0
    }

    pub fn to_tokio_command_with_stats(&self, cfg: &McpServerConfig) -> (Command, usize) {
        let inherited: BTreeMap<String, String> = std::env::vars().collect();
        let (prepared, scrubbed_env_count) =
            self.prepare_command_with_env_and_stats(cfg, &inherited);
        let mut cmd = Command::new(&prepared.program);
        cmd.args(&prepared.args);
        if prepared.clear_env {
            cmd.env_clear();
        }
        cmd.envs(&prepared.envs)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        (cmd, scrubbed_env_count)
    }

    #[cfg(any(windows, test))]
    fn handle_attach_result(
        &self,
        res: std::io::Result<ProcessSandboxGuard>,
    ) -> std::io::Result<Option<ProcessSandboxGuard>> {
        match res {
            Ok(guard) => Ok(Some(guard)),
            Err(err) if self.config.strict_sandbox => {
                tracing::error!(
                    error = %err,
                    "strict_sandbox is enabled and OS process sandbox attachment failed"
                );
                Err(err)
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "OS process sandbox attachment failed; continuing without Job Object (strict_sandbox=false)"
                );
                Ok(None)
            }
        }
    }

    /// Attaches OS-level process sandboxing (Windows Job Object) to `child`.
    ///
    /// When `SandboxConfig::strict_sandbox` is `true`, failures return `Err` so the caller
    /// can terminate the child process instead of running unsandboxed.
    pub fn try_attach_child_process(
        &self,
        child: &Child,
    ) -> std::io::Result<Option<ProcessSandboxGuard>> {
        self.try_attach_child_process_with_context(child, "unknown", "", None)
    }

    /// Attaches OS-level process sandboxing (Windows Job Object) to `child` and captures
    /// lifecycle metadata so `JobClosed` is recorded accurately when the guard drops.
    pub fn try_attach_child_process_with_context(
        &self,
        child: &Child,
        server_name: &str,
        command: &str,
        working_dir: Option<PathBuf>,
    ) -> std::io::Result<Option<ProcessSandboxGuard>> {
        #[cfg(windows)]
        {
            if !self.config.enable_windows_job_object {
                if self.config.strict_sandbox {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Unsupported,
                        "strict_sandbox requires enable_windows_job_object=true on Windows",
                    ));
                }
                return Ok(None);
            }
            let pid = child.id();
            let res = match child.raw_handle() {
                Some(raw) => win_job::attach_job_object(
                    raw,
                    self.config.max_memory_bytes,
                    self.config.max_active_processes,
                )
                .map(|job| ProcessSandboxGuard {
                    windows_job: Some(job),
                    audit_log: Some(self.audit_log.clone()),
                    server_name: server_name.to_string(),
                    command: command.to_string(),
                    pid,
                    working_dir,
                    windows_job_attached: true,
                    max_memory_bytes: self.config.max_memory_bytes,
                    max_active_processes: self.config.max_active_processes,
                }),
                None => Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "child process has no raw Windows handle",
                )),
            };
            self.handle_attach_result(res)
        }
        #[cfg(not(windows))]
        {
            let _ = (child, server_name, command, working_dir);
            Ok(None)
        }
    }

    pub fn attach_child_process(&self, child: &Child) -> Option<ProcessSandboxGuard> {
        self.try_attach_child_process(child).ok().flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_inherited_env() -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        map.insert("PATH".to_string(), "/usr/bin".to_string());
        map.insert("TEMP".to_string(), "/tmp".to_string());
        map.insert(
            "LOCALAPPDATA".to_string(),
            "C:\\Users\\demo\\AppData\\Local".to_string(),
        );
        map.insert("OPENAI_API_KEY".to_string(), "sk-secret".to_string());
        map.insert("ANTHROPIC_API_KEY".to_string(), "sk-ant".to_string());
        map.insert("GEMINI_API_KEY".to_string(), "gm-key".to_string());
        map.insert("OLLAMA_API_KEY".to_string(), "ol-key".to_string());
        map.insert("GITHUB_TOKEN".to_string(), "ghp_xxx".to_string());
        map.insert("AWS_ACCESS_KEY_ID".to_string(), "AKIA".to_string());
        map.insert("DATABASE_URL".to_string(), "postgres://x".to_string());
        map.insert("CUSTOM_PASSWORD".to_string(), "pw".to_string());
        map.insert("APP_CREDENTIAL_FILE".to_string(), "creds.json".to_string());
        map.insert("MY_SAFE_FLAG".to_string(), "1".to_string());
        map
    }

    #[test]
    fn env_scrubbing_uses_strict_allowlist_and_keeps_explicit_env() {
        let runner = SandboxRunner::default();
        let mut cfg = McpServerConfig::stdio("mock-mcp", vec!["--dry-run".to_string()]);
        cfg.env
            .insert("MOCK_MODE".to_string(), "deterministic".to_string());
        cfg.env
            .insert("OPENAI_API_KEY".to_string(), "explicit-override".to_string());

        let prepared = runner.prepare_command_with_env(&cfg, &sample_inherited_env());
        assert!(prepared.clear_env);
        assert_eq!(prepared.envs.get("PATH").map(String::as_str), Some("/usr/bin"));
        assert_eq!(
            prepared.envs.get("LOCALAPPDATA").map(String::as_str),
            Some("C:\\Users\\demo\\AppData\\Local")
        );
        assert_eq!(
            prepared.envs.get("MOCK_MODE").map(String::as_str),
            Some("deterministic")
        );
        assert_eq!(
            prepared.envs.get("OPENAI_API_KEY").map(String::as_str),
            Some("explicit-override")
        );
        for dropped in [
            "ANTHROPIC_API_KEY",
            "GEMINI_API_KEY",
            "OLLAMA_API_KEY",
            "GITHUB_TOKEN",
            "AWS_ACCESS_KEY_ID",
            "DATABASE_URL",
            "CUSTOM_PASSWORD",
            "APP_CREDENTIAL_FILE",
            "MY_SAFE_FLAG",
        ] {
            assert!(!prepared.envs.contains_key(dropped), "{dropped} must be scrubbed");
        }
    }

    #[test]
    fn env_scrubbing_blocks_all_canary_secrets_while_preserving_runtime_and_cfg_env() {
        let canaries = [
            "OPENROUTER_KEY",
            "DEEPSEEK_KEY",
            "DB_PASS",
            "SESSION_COOKIE",
            "MY_AUTH_HEADER",
            "REDIS_URL",
            "MONGO_URL",
            "SENTRY_DSN",
            "SIDCC",
        ];
        let mut inherited = BTreeMap::new();
        inherited.insert("PATH".to_string(), "C:\\Windows\\System32".to_string());
        inherited.insert(
            "LOCALAPPDATA".to_string(),
            "C:\\Users\\demo\\AppData\\Local".to_string(),
        );
        for key in canaries {
            inherited.insert(key.to_string(), format!("canary-{key}"));
        }

        let mut cfg = McpServerConfig::stdio("dummy-mcp", vec![]);
        cfg.env
            .insert("EXPLICIT_SERVER_VAR".to_string(), "allowed".to_string());

        let prepared = SandboxRunner::default().prepare_command_with_env(&cfg, &inherited);
        assert!(prepared.clear_env);
        assert_eq!(
            prepared.envs.get("PATH").map(String::as_str),
            Some("C:\\Windows\\System32")
        );
        assert_eq!(
            prepared.envs.get("LOCALAPPDATA").map(String::as_str),
            Some("C:\\Users\\demo\\AppData\\Local")
        );
        assert_eq!(
            prepared.envs.get("EXPLICIT_SERVER_VAR").map(String::as_str),
            Some("allowed")
        );
        for key in canaries {
            assert!(
                !prepared.envs.contains_key(key),
                "canary env var {key} must be scrubbed under strict allowlist"
            );
        }
    }

    #[test]
    fn sensitive_env_keys_never_inherited_even_if_allowlisted() {
        let mut config = SandboxConfig::default();
        config.env_allowlist.push("GITHUB_TOKEN".to_string());
        config.env_allowlist.push("EAA_LIVE_API_KEY".to_string());
        config.env_allowlist.push("DEEPSEEK_API_KEY".to_string());
        config.env_allowlist.push("OPENROUTER_API_KEY".to_string());
        config.env_allowlist.push("GROQ_API_KEY".to_string());
        config.env_allowlist.push("XAI_API_KEY".to_string());
        config.env_allowlist.push("EAA_SECRET_SIGNING".to_string());
        config.env_allowlist.push("EAA_TOKEN_INTERNAL".to_string());

        let mut inherited = sample_inherited_env();
        for key in [
            "EAA_LIVE_API_KEY",
            "EAA_API_KEY",
            "EAA_SECRET_SIGNING",
            "EAA_TOKEN_INTERNAL",
            "DEEPSEEK_API_KEY",
            "OPENROUTER_API_KEY",
            "GROQ_API_KEY",
            "XAI_API_KEY",
        ] {
            inherited.insert(key.to_string(), "synthetic-secret".to_string());
            assert!(is_sensitive_env_key(key), "{key} must be classified sensitive");
        }

        let runner = SandboxRunner::new(config);
        let mut cfg = McpServerConfig::stdio("mcp", vec![]);
        cfg.env
            .insert("MCP_EXPLICIT_TOKEN".to_string(), "explicit-ok".to_string());
        let (prepared, scrubbed_count) =
            runner.prepare_command_with_env_and_stats(&cfg, &inherited);
        assert!(scrubbed_count >= 8);
        for blocked in [
            "GITHUB_TOKEN",
            "DATABASE_URL",
            "EAA_LIVE_API_KEY",
            "EAA_API_KEY",
            "EAA_SECRET_SIGNING",
            "EAA_TOKEN_INTERNAL",
            "DEEPSEEK_API_KEY",
            "OPENROUTER_API_KEY",
            "GROQ_API_KEY",
            "XAI_API_KEY",
        ] {
            assert!(
                !prepared.envs.contains_key(blocked),
                "sensitive key {blocked} must never be inherited even when allowlisted"
            );
        }
        assert_eq!(
            prepared.envs.get("MCP_EXPLICIT_TOKEN").map(String::as_str),
            Some("explicit-ok")
        );

        // Even with scrub_env=false, sensitive parent env keys must never leak.
        let unscrubbed = SandboxRunner::new(SandboxConfig {
            scrub_env: false,
            ..Default::default()
        });
        let prepared_unscrubbed = unscrubbed.prepare_command_with_env(&cfg, &inherited);
        assert!(!prepared_unscrubbed.envs.contains_key("EAA_LIVE_API_KEY"));
        assert!(!prepared_unscrubbed.envs.contains_key("OPENAI_API_KEY"));
        assert_eq!(
            prepared_unscrubbed.envs.get("MY_SAFE_FLAG").map(String::as_str),
            Some("1")
        );
    }

    #[test]
    fn baseline_and_minimal_windows_allowlists_contain_no_sensitive_keys() {
        for key in default_env_allowlist() {
            assert!(
                !is_sensitive_env_key(&key),
                "baseline allowlist entry {key} must not match sensitive key rules"
            );
        }
        let minimal = SandboxConfig::minimal_windows_allowlist();
        assert_eq!(
            minimal,
            vec![
                "PATH",
                "PATHEXT",
                "SYSTEMROOT",
                "WINDIR",
                "COMSPEC",
                "TEMP",
                "TMP",
                "SYSTEMDRIVE",
            ]
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>()
        );
        for key in &minimal {
            assert!(!is_sensitive_env_key(key));
        }
    }

    #[test]
    fn default_sandbox_config_sets_safe_job_limits() {
        let cfg = SandboxConfig::default();
        assert!(cfg.enable_windows_job_object);
        assert_eq!(cfg.max_memory_bytes, Some(DEFAULT_MAX_MEMORY_BYTES));
        assert_eq!(cfg.max_active_processes, Some(DEFAULT_MAX_ACTIVE_PROCESSES));
    }

    #[test]
    fn bubblewrap_and_docker_prepare_expected_args() {
        let bwrap_runner = SandboxRunner::new(SandboxConfig {
            mode: SandboxMode::Bubblewrap {
                ro_binds: vec![PathBuf::from("/usr")],
                rw_binds: vec![PathBuf::from("/work")],
                share_net: false,
            },
            ..Default::default()
        });
        let cfg = McpServerConfig::stdio("tool-bin", vec!["--flag".to_string()]);
        let bwrap = bwrap_runner.prepare_command_with_env(&cfg, &BTreeMap::new());
        assert_eq!(bwrap.program, "bwrap");
        assert!(bwrap.args.contains(&"--unshare-all".to_string()));
        assert!(!bwrap.args.contains(&"--share-net".to_string()));
        assert!(bwrap.args.windows(3).any(|w| w == ["--ro-bind", "/usr", "/usr"]));
        assert!(bwrap.args.windows(3).any(|w| w == ["--bind", "/work", "/work"]));
        assert!(bwrap.args.ends_with(&["--".to_string(), "tool-bin".to_string(), "--flag".to_string()]));

        let mut docker_cfg = McpServerConfig::stdio("srv", vec!["--stdio".to_string()]);
        docker_cfg
            .env
            .insert("MOCK_APP".to_string(), "word".to_string());
        let docker_runner = SandboxRunner::new(SandboxConfig {
            mode: SandboxMode::Docker {
                image: "ghcr.io/example/mcp:latest".to_string(),
                workspace_mount: Some(PathBuf::from("/host/ws")),
                network_none: true,
                read_only_rootfs: true,
                memory_mb: Some(512),
                cpus: Some(1.5),
            },
            ..Default::default()
        });
        let docker = docker_runner.prepare_command_with_env(&docker_cfg, &sample_inherited_env());
        assert_eq!(docker.program, "docker");
        assert!(docker.args.windows(2).any(|w| w == ["--network", "none"]));
        assert!(docker.args.contains(&"--read-only".to_string()));
        assert!(docker.args.windows(2).any(|w| w == ["--memory", "512m"]));
        assert!(docker.args.windows(2).any(|w| w == ["--cpus", "1.5"]));
        assert!(docker.args.windows(2).any(|w| {
            w == ["--mount", "type=bind,source=/host/ws,target=/workspace"]
        }));
        assert!(docker.args.windows(2).any(|w| w == ["-e", "MOCK_APP=word"]));
        assert!(docker.args.ends_with(&[
            "ghcr.io/example/mcp:latest".to_string(),
            "srv".to_string(),
            "--stdio".to_string()
        ]));
    }

    #[test]
    fn docker_mount_validation_uses_mount_syntax_and_rejects_unsafe_paths() {
        // Windows drive path with colon and verbatim prefix are normalized cleanly for `--mount`.
        assert_eq!(
            validate_docker_mount_path(std::path::Path::new(r"\\?\C:\Users\demo\ws")).unwrap(),
            r"C:\Users\demo\ws"
        );
        // Unix path containing a colon works safely with `--mount` (would break `-v`).
        assert_eq!(
            validate_docker_mount_path(std::path::Path::new("/tmp/proj:v1/ws")).unwrap(),
            "/tmp/proj:v1/ws"
        );

        // Reject empty, NUL, newline, comma (CSV option injection), and drive-relative paths.
        for bad in [
            "",
            "   ",
            "/tmp/ws,readonly=false",
            "/tmp/ws\n--privileged",
            "/tmp/bad\0ws",
            "C:relative_ws",
        ] {
            assert!(
                validate_docker_mount_path(std::path::Path::new(bad)).is_err(),
                "expected `{bad}` to be rejected"
            );
        }

        // Malformed mount path is omitted rather than injected into Docker CLI args.
        let cfg = McpServerConfig::stdio("srv", vec![]);
        let runner = SandboxRunner::new(SandboxConfig {
            mode: SandboxMode::Docker {
                image: "alpine:3".to_string(),
                workspace_mount: Some(PathBuf::from("/tmp/evil,readonly=false")),
                network_none: true,
                read_only_rootfs: true,
                memory_mb: None,
                cpus: None,
            },
            ..Default::default()
        });
        let prepared = runner.prepare_command_with_env(&cfg, &BTreeMap::new());
        assert!(!prepared.args.contains(&"--mount".to_string()));
        assert!(!prepared.args.contains(&"-v".to_string()));
    }

    #[test]
    fn strict_sandbox_flag_defaults_false_and_enforces_attach_errors() {
        let default_cfg = SandboxConfig::default();
        assert!(!default_cfg.strict_sandbox);
        assert!(default_cfg.enable_windows_job_object);

        let permissive = SandboxRunner::new(default_cfg);
        let err = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "job attach failed");
        let permissive_res = permissive
            .handle_attach_result(Err(err))
            .expect("permissive mode must not error");
        assert!(permissive_res.is_none());

        let strict = SandboxRunner::new(SandboxConfig {
            strict_sandbox: true,
            ..Default::default()
        });
        let strict_err = strict
            .handle_attach_result(Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "job attach failed",
            )))
            .err()
            .expect("strict_sandbox must propagate attach error");
        assert_eq!(strict_err.kind(), std::io::ErrorKind::PermissionDenied);

        #[cfg(windows)]
        {
            let null_err = win_job::attach_job_object(std::ptr::null_mut(), None, None)
                .err()
                .expect("null handle must fail");
            assert_eq!(null_err.kind(), std::io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn sandbox_audit_log_ring_buffer_caps_and_keeps_newest() {
        let log = McpSandboxAuditLog::with_max_events(3);
        assert_eq!(log.max_events(), 3);
        for i in 0..5 {
            log.record(McpProcessAuditEvent {
                timestamp_ms: i,
                kind: McpProcessAuditKind::Spawned,
                server_name: format!("srv-{i}"),
                command: "cmd".to_string(),
                pid: Some(i as u32),
                working_dir: None,
                windows_job_attached: false,
                max_memory_bytes: None,
                max_active_processes: None,
                scrubbed_env_count: 0,
                reason: None,
            });
        }
        let snap = log.snapshot();
        assert_eq!(snap.len(), 3);
        let names: Vec<&str> = snap.iter().map(|e| e.server_name.as_str()).collect();
        assert_eq!(names, vec!["srv-2", "srv-3", "srv-4"]);

        let zero_log = McpSandboxAuditLog::with_max_events(0);
        zero_log.record(McpProcessAuditEvent {
            timestamp_ms: 99,
            kind: McpProcessAuditKind::Terminated,
            server_name: "srv-zero".to_string(),
            command: "cmd".to_string(),
            pid: None,
            working_dir: None,
            windows_job_attached: false,
            max_memory_bytes: None,
            max_active_processes: None,
            scrubbed_env_count: 0,
            reason: None,
        });
        assert!(zero_log.is_empty());
    }
}
