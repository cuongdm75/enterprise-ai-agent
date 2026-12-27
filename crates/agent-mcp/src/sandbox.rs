use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;

use agent_types::McpServerConfig;
use serde::{Deserialize, Serialize};
use tokio::process::{Child, Command};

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
    #[serde(default)]
    pub max_memory_bytes: Option<u64>,
    #[serde(default)]
    pub max_active_processes: Option<u32>,
}

pub fn default_env_allowlist() -> Vec<String> {
    BASELINE_ENV_ALLOWLIST
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            mode: SandboxMode::Standard,
            scrub_env: true,
            env_allowlist: default_env_allowlist(),
            enable_windows_job_object: true,
            strict_sandbox: false,
            max_memory_bytes: None,
            max_active_processes: None,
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
        || upper == "OLLAMA_API_KEY"
        || upper == "GITHUB_TOKEN"
        || upper == "DATABASE_URL"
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
    _windows_job: Option<win_job::WindowsJobGuard>,
}

#[derive(Debug, Clone, Default)]
pub struct SandboxRunner {
    config: SandboxConfig,
}

impl SandboxRunner {
    pub fn new(config: SandboxConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &SandboxConfig {
        &self.config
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
        let mut envs = BTreeMap::new();
        let clear_env = self.config.scrub_env;

        if self.config.scrub_env {
            // Strict allowlist: only explicitly allowlisted inherited vars pass through.
            for (k, v) in inherited_env {
                if self.is_allowlisted(k) {
                    envs.insert(k.clone(), v.clone());
                }
            }
        } else {
            envs.extend(inherited_env.iter().map(|(k, v)| (k.clone(), v.clone())));
        }

        // Explicit server env entries always override scrubbing (e.g., MOCK_* vars).
        for (k, v) in &cfg.env {
            envs.insert(k.clone(), v.clone());
        }

        match &self.config.mode {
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
        }
    }

    pub fn to_tokio_command(&self, cfg: &McpServerConfig) -> Command {
        let prepared = self.prepare_command(cfg);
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
        cmd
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
            let res = match child.raw_handle() {
                Some(raw) => win_job::attach_job_object(
                    raw,
                    self.config.max_memory_bytes,
                    self.config.max_active_processes,
                )
                .map(|job| ProcessSandboxGuard {
                    _windows_job: Some(job),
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
            let _ = child;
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
    fn allowlist_overrides_secret_scrubbing() {
        let mut config = SandboxConfig::default();
        config.env_allowlist.push("GITHUB_TOKEN".to_string());
        let runner = SandboxRunner::new(config);
        let cfg = McpServerConfig::stdio("mcp", vec![]);
        let prepared = runner.prepare_command_with_env(&cfg, &sample_inherited_env());
        assert_eq!(
            prepared.envs.get("GITHUB_TOKEN").map(String::as_str),
            Some("ghp_xxx")
        );
        assert!(!prepared.envs.contains_key("DATABASE_URL"));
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
}
