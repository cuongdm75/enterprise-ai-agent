use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;
#[cfg(windows)]
use std::time::Instant;

use agent_mcp::{
    DEFAULT_MAX_ACTIVE_PROCESSES, DEFAULT_MAX_MEMORY_BYTES, McpError, McpProcessAuditKind,
    McpTransport, SandboxConfig, SandboxRunner, StdioMcpClient, canonicalize_safe,
};
use agent_types::McpServerConfig;
use tempfile::TempDir;
#[cfg(windows)]
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

static ENV_TEST_LOCK: Mutex<()> = Mutex::new(());

struct EnvRestoreGuard {
    saved: Vec<(String, Option<String>)>,
}

impl EnvRestoreGuard {
    fn set_temp_vars(vars: &[(&str, &str)]) -> Self {
        let mut saved = Vec::with_capacity(vars.len());
        for (k, v) in vars {
            saved.push(((*k).to_string(), std::env::var(k).ok()));
            // SAFETY: callers hold ENV_TEST_LOCK while mutating process environment in tests.
            unsafe {
                std::env::set_var(k, v);
            }
        }
        Self { saved }
    }
}

impl Drop for EnvRestoreGuard {
    fn drop(&mut self) {
        for (k, prev) in self.saved.drain(..) {
            // SAFETY: callers hold ENV_TEST_LOCK until this guard is dropped.
            unsafe {
                match prev {
                    Some(v) => std::env::set_var(&k, v),
                    None => std::env::remove_var(&k),
                }
            }
        }
    }
}

#[cfg(windows)]
fn system_shell_path() -> String {
    std::env::var("ComSpec").unwrap_or_else(|_| {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        format!(r"{root}\System32\cmd.exe")
    })
}

#[cfg(windows)]
fn powershell_path() -> String {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    format!(r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe")
}

fn mock_craft_bin() -> PathBuf {
    static BIN: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    BIN.get_or_init(|| {
        let exe_name = if cfg!(windows) {
            "mock-craft-mcp.exe"
        } else {
            "mock-craft-mcp"
        };
        let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("crates dir")
            .parent()
            .expect("workspace root")
            .to_path_buf();
        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace_root.join("target"));
        let candidate = target_dir.join("debug").join(exe_name);
        if !candidate.exists() {
            let status = Command::new("cargo")
                .args(["build", "-j", "1", "-p", "mock-craft-mcp"])
                .current_dir(&workspace_root)
                .status()
                .expect("build mock-craft-mcp");
            assert!(status.success(), "cargo build -p mock-craft-mcp failed");
        }
        assert!(
            candidate.exists(),
            "mock-craft-mcp binary missing at {}",
            candidate.display()
        );
        candidate
    })
    .clone()
}

#[cfg(windows)]
fn is_pid_alive(pid: u32) -> bool {
    use std::ffi::c_void;

    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(
            dw_desired_access: u32,
            b_inherit_handle: i32,
            dw_process_id: u32,
        ) -> *mut c_void;
        fn GetExitCodeProcess(h_process: *mut c_void, lp_exit_code: *mut u32) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut exit_code: u32 = 0;
        let ok = GetExitCodeProcess(handle, &raw mut exit_code);
        let _ = CloseHandle(handle);
        ok != 0 && exit_code == STILL_ACTIVE
    }
}

fn parse_env_output_keys_and_map(output: &str) -> std::collections::BTreeMap<String, String> {
    let mut map = std::collections::BTreeMap::new();
    for line in output.lines() {
        let trimmed = line.trim_end_matches('\r');
        if let Some((k, v)) = trimmed.split_once('=') {
            map.insert(k.to_ascii_uppercase(), v.to_string());
        }
    }
    map
}

#[tokio::test]
async fn real_child_cannot_read_parent_secrets_but_reads_allowlist_and_explicit_env() {
    let _env_lock = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let synthetic_secrets = [
        ("EAA_LIVE_API_KEY", "synth-eaa-live-val-101"),
        ("OPENAI_API_KEY", "synth-openai-val-102"),
        ("OLLAMA_API_KEY", "synth-ollama-val-103"),
        ("TEST_HOST_SECRET", "synth-host-secret-104"),
        ("EAA_SECRET_SIGNING", "synth-eaa-secret-105"),
        ("DEEPSEEK_API_KEY", "synth-deepseek-val-106"),
        ("OPENROUTER_API_KEY", "synth-openrouter-val-107"),
        ("GROQ_API_KEY", "synth-groq-val-108"),
        ("XAI_API_KEY", "synth-xai-val-109"),
    ];
    let _restore = EnvRestoreGuard::set_temp_vars(&synthetic_secrets);

    #[cfg(windows)]
    let (shell, shell_args) = (
        system_shell_path(),
        vec!["/C".to_string(), "set".to_string()],
    );
    #[cfg(not(windows))]
    let (shell, shell_args) = ("sh".to_string(), vec!["-c".to_string(), "env".to_string()]);

    let mut cfg = McpServerConfig::stdio(shell, shell_args);
    cfg.env
        .insert("MCP_EXPLICIT_VAR".to_string(), "explicit-ok-42".to_string());

    // 1. Default allowlist + defense-in-depth (intentionally add sensitive keys to allowlist).
    let mut polluted_config = SandboxConfig::default();
    polluted_config
        .env_allowlist
        .push("EAA_LIVE_API_KEY".to_string());
    polluted_config
        .env_allowlist
        .push("OPENAI_API_KEY".to_string());
    polluted_config
        .env_allowlist
        .push("OLLAMA_API_KEY".to_string());
    polluted_config
        .env_allowlist
        .push("TEST_HOST_SECRET".to_string());

    let runner = SandboxRunner::new(polluted_config);
    let out = runner
        .to_tokio_command(&cfg)
        .output()
        .await
        .expect("spawn env dump child");
    assert!(out.status.success(), "env dump child exited non-zero");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let env_map = parse_env_output_keys_and_map(&stdout);

    for (key, val) in &synthetic_secrets {
        assert!(
            !env_map.contains_key(&key.to_ascii_uppercase()),
            "parent secret key {key} leaked into child environment"
        );
        assert!(
            !stdout.contains(val),
            "parent secret value for {key} leaked into child output"
        );
    }

    assert!(env_map.contains_key("PATH"), "child must inherit PATH");
    #[cfg(windows)]
    assert!(
        env_map.contains_key("SYSTEMROOT"),
        "child must inherit SYSTEMROOT"
    );
    assert_eq!(
        env_map.get("MCP_EXPLICIT_VAR").map(String::as_str),
        Some("explicit-ok-42")
    );

    // 2. Minimal Windows allowlist.
    #[cfg(windows)]
    {
        let min_runner = SandboxRunner::new(SandboxConfig {
            env_allowlist: SandboxConfig::minimal_windows_allowlist(),
            ..Default::default()
        });
        let min_out = min_runner
            .to_tokio_command(&cfg)
            .output()
            .await
            .expect("spawn minimal allowlist child");
        assert!(min_out.status.success());
        let min_stdout = String::from_utf8_lossy(&min_out.stdout);
        let min_map = parse_env_output_keys_and_map(&min_stdout);
        assert!(min_map.contains_key("PATH"));
        assert!(min_map.contains_key("SYSTEMROOT"));
        assert!(!min_map.contains_key("EAA_LIVE_API_KEY"));
        assert!(!min_map.contains_key("TEST_HOST_SECRET"));
        assert!(!min_map.contains_key("USERPROFILE"));
        assert_eq!(
            min_map.get("MCP_EXPLICIT_VAR").map(String::as_str),
            Some("explicit-ok-42")
        );
    }
}

#[cfg(windows)]
#[tokio::test]
async fn windows_job_object_terminates_child_and_grandchild_on_guard_drop() {
    let tmp = TempDir::new().expect("tempdir");
    let ws = canonicalize_safe(tmp.path()).expect("canon tempdir");

    let runner = SandboxRunner::new(SandboxConfig {
        strict_sandbox: true,
        enable_windows_job_object: true,
        max_memory_bytes: Some(512 * 1024 * 1024),
        max_active_processes: Some(8),
        allowed_workspace_root: Some(ws.clone()),
        ..Default::default()
    });

    let script = concat!(
        "$null = [Console]::In.ReadLine(); ",
        "$ping = Join-Path $env:SystemRoot 'System32\\ping.exe'; ",
        "$gc = Start-Process -FilePath $ping -ArgumentList '-n','60','127.0.0.1' -PassThru -WindowStyle Hidden; ",
        "Write-Output $gc.Id; ",
        "[Console]::Out.Flush(); ",
        "Start-Sleep -Seconds 60"
    );
    let cfg = McpServerConfig::stdio(
        powershell_path(),
        vec![
            "-NoProfile".to_string(),
            "-NonInteractive".to_string(),
            "-Command".to_string(),
            script.to_string(),
        ],
    );

    let cwd = runner
        .resolve_and_validate_working_dir("job-test", &cfg)
        .expect("validate cwd");
    let mut cmd = runner.to_tokio_command(&cfg);
    cmd.current_dir(&cwd);
    // Disable tokio kill_on_drop so termination MUST come from the Windows Job Object.
    cmd.kill_on_drop(false);

    let mut child = cmd.spawn().expect("spawn powershell child");
    let child_pid = child.id().expect("child pid");
    let guard = runner
        .try_attach_child_process_with_context(&child, "job-test", &cfg.command, Some(cwd))
        .expect("strict_sandbox Job Object attach must succeed")
        .expect("Windows Job Object guard must be returned");
    assert!(guard.is_windows_job_attached());
    assert_eq!(guard.pid(), Some(child_pid));

    // Handshake: tell child to spawn grandchild only AFTER Job Object is attached.
    let mut stdin = child.stdin.take().expect("child stdin");
    stdin.write_all(b"GO\n").await.expect("write handshake");
    stdin.flush().await.expect("flush handshake");

    let stdout = child.stdout.take().expect("child stdout");
    let mut lines = BufReader::new(stdout).lines();
    let gc_line = tokio::time::timeout(Duration::from_secs(15), lines.next_line())
        .await
        .expect("timed out waiting for grandchild PID")
        .expect("read grandchild PID line")
        .expect("grandchild PID stdout closed unexpectedly");
    let grandchild_pid: u32 = gc_line
        .trim()
        .parse()
        .unwrap_or_else(|e| panic!("invalid grandchild PID `{gc_line}`: {e}"));

    assert!(is_pid_alive(child_pid), "child PID {child_pid} must be alive");
    assert!(
        is_pid_alive(grandchild_pid),
        "grandchild PID {grandchild_pid} must be alive"
    );

    // Drop ProcessSandboxGuard WITHOUT calling child.kill() while `child` stays alive.
    let drop_started = Instant::now();
    drop(guard);

    let deadline = drop_started + Duration::from_secs(5);
    loop {
        let child_alive = is_pid_alive(child_pid);
        let gc_alive = is_pid_alive(grandchild_pid);
        if !child_alive && !gc_alive {
            break;
        }
        if Instant::now() >= deadline {
            // Reap in case of failure so we don't leak test processes.
            let _ = child.kill().await;
            panic!(
                "Windows Job Object failed to terminate process tree on guard drop: child_alive={child_alive} (pid={child_pid}), grandchild_alive={gc_alive} (pid={grandchild_pid})"
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let termination_elapsed = drop_started.elapsed();
    assert!(
        termination_elapsed < Duration::from_secs(5),
        "process tree must terminate quickly on Job Object close (not after 60s sleep), took {termination_elapsed:?}"
    );

    // Reap the already-terminated child handle. Note: Windows closes a JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
    // job via TerminateJobObject with exit code 0 by default, so we assert fast termination (<< 60s sleep)
    // and that both child and grandchild PIDs are dead.
    let status = tokio::time::timeout(Duration::from_secs(2), child.wait())
        .await
        .expect("terminated child handle must reap immediately")
        .expect("wait on child");
    assert!(
        status.code().is_some(),
        "job-terminated child must have an OS exit code"
    );

    let events = runner.audit_log().snapshot();
    assert!(
        events.iter().any(|e| {
            e.kind == McpProcessAuditKind::JobClosed
                && e.server_name == "job-test"
                && e.pid == Some(child_pid)
                && e.windows_job_attached
        }),
        "audit log must record JobClosed for pid {child_pid}, got {events:?}"
    );
}

#[tokio::test]
async fn workspace_current_dir_lock_enforced_and_outside_root_denied() {
    let tmp = TempDir::new().expect("tempdir");
    let ws = tmp.path().join("workspace_root");
    let sub_work = ws.join("sub_work");
    let outside = tmp.path().join("outside_dir");
    std::fs::create_dir_all(&sub_work).expect("create sub_work");
    std::fs::create_dir_all(&outside).expect("create outside");

    let ws_canon = canonicalize_safe(&ws).expect("canon ws");
    let sub_canon = canonicalize_safe(&sub_work).expect("canon sub_work");

    #[cfg(windows)]
    let (shell, shell_args) = (
        system_shell_path(),
        vec!["/C".to_string(), "cd".to_string()],
    );
    #[cfg(not(windows))]
    let (shell, shell_args) = ("pwd".to_string(), vec![]);
    let cfg = McpServerConfig::stdio(shell.clone(), shell_args);

    // 1. Valid absolute working_dir inside allowed_workspace_root.
    let runner_abs = SandboxRunner::new(SandboxConfig {
        allowed_workspace_root: Some(ws.clone()),
        working_dir: Some(sub_work.clone()),
        ..Default::default()
    });
    let resolved_abs = runner_abs
        .resolve_and_validate_working_dir("cwd-abs", &cfg)
        .expect("sub_work inside workspace must be allowed");
    let mut cmd = runner_abs.to_tokio_command(&cfg);
    cmd.current_dir(&resolved_abs);
    let out = cmd.output().await.expect("spawn cwd print child");
    assert!(out.status.success());
    let printed = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let printed_canon = canonicalize_safe(Path::new(&printed)).expect("canon printed cwd");
    assert_eq!(printed_canon, sub_canon);

    // 2. Valid relative working_dir inside allowed_workspace_root.
    let runner_rel = SandboxRunner::new(SandboxConfig {
        allowed_workspace_root: Some(ws.clone()),
        working_dir: Some(PathBuf::from("sub_work")),
        ..Default::default()
    });
    let resolved_rel = runner_rel
        .resolve_and_validate_working_dir("cwd-rel", &cfg)
        .expect("relative sub_work must resolve inside workspace");
    assert_eq!(resolved_rel, sub_canon);

    // 3. Traversal outside allowed_workspace_root fails BEFORE spawn and records SpawnDenied.
    let runner_trav = SandboxRunner::new(SandboxConfig {
        allowed_workspace_root: Some(ws_canon.clone()),
        working_dir: Some(PathBuf::from("../outside_dir")),
        ..Default::default()
    });
    let trav_err = match StdioMcpClient::spawn_with_sandbox(
        "trav-server",
        &cfg,
        Duration::from_secs(5),
        &runner_trav,
    )
    .await
    {
        Ok(_) => panic!("traversal working_dir must be denied"),
        Err(err) => err,
    };
    assert!(
        matches!(trav_err, McpError::PathViolation(_)),
        "expected PathViolation, got {trav_err:?}"
    );
    let trav_events = runner_trav.audit_log().snapshot();
    assert_eq!(trav_events.len(), 1);
    assert_eq!(trav_events[0].kind, McpProcessAuditKind::SpawnDenied);
    assert_eq!(trav_events[0].server_name, "trav-server");
    assert!(trav_events[0].pid.is_none());

    // 4. Direct outside working_dir fails BEFORE spawn and records SpawnDenied.
    let runner_out = SandboxRunner::new(SandboxConfig {
        allowed_workspace_root: Some(ws_canon),
        working_dir: Some(outside),
        ..Default::default()
    });
    let out_err = match StdioMcpClient::spawn_with_sandbox(
        "outside-server",
        &cfg,
        Duration::from_secs(5),
        &runner_out,
    )
    .await
    {
        Ok(_) => panic!("outside working_dir must be denied"),
        Err(err) => err,
    };
    assert!(
        matches!(out_err, McpError::PathViolation(_)),
        "expected PathViolation, got {out_err:?}"
    );
    let out_events = runner_out.audit_log().snapshot();
    assert_eq!(out_events.len(), 1);
    assert_eq!(out_events[0].kind, McpProcessAuditKind::SpawnDenied);
    assert_eq!(out_events[0].server_name, "outside-server");
}

#[tokio::test]
async fn audit_log_records_spawned_terminated_and_job_closed() {
    let tmp = TempDir::new().expect("tempdir");
    let ws_canon = canonicalize_safe(tmp.path()).expect("canon ws");
    let bin = mock_craft_bin();
    let word_cfg = McpServerConfig::stdio(
        bin.to_string_lossy().to_string(),
        vec![
            "--app".to_string(),
            "word".to_string(),
            "--dry-run".to_string(),
        ],
    );

    let runner = SandboxRunner::new(SandboxConfig {
        strict_sandbox: true,
        allowed_workspace_root: Some(ws_canon.clone()),
        ..Default::default()
    });
    let audit = runner.audit_log();

    let client = StdioMcpClient::spawn_with_sandbox(
        "word",
        &word_cfg,
        Duration::from_secs(10),
        &runner,
    )
    .await
    .expect("spawn sandboxed mock-craft-mcp");

    let tools = client.list_tools().await.expect("list_tools");
    assert!(!tools.is_empty());

    let spawned_pid = client.process_id().await.expect("real child PID");
    assert!(spawned_pid > 0);

    let mid_events = audit.snapshot();
    let spawned_ev = mid_events
        .iter()
        .find(|e| e.kind == McpProcessAuditKind::Spawned)
        .expect("Spawned audit event must exist");
    assert_eq!(spawned_ev.server_name, "word");
    assert_eq!(spawned_ev.pid, Some(spawned_pid));
    assert_eq!(spawned_ev.working_dir.as_deref(), Some(ws_canon.as_path()));
    assert_eq!(spawned_ev.max_memory_bytes, Some(DEFAULT_MAX_MEMORY_BYTES));
    assert_eq!(
        spawned_ev.max_active_processes,
        Some(DEFAULT_MAX_ACTIVE_PROCESSES)
    );
    #[cfg(windows)]
    assert!(
        spawned_ev.windows_job_attached,
        "Windows Job Object must be attached"
    );

    client.shutdown().await.expect("shutdown");
    drop(client);

    let final_events = audit.snapshot();
    assert!(
        final_events.iter().any(|e| {
            e.kind == McpProcessAuditKind::Terminated
                && e.server_name == "word"
                && e.pid == Some(spawned_pid)
        }),
        "Terminated event missing in {final_events:?}"
    );
    #[cfg(windows)]
    assert!(
        final_events.iter().any(|e| {
            e.kind == McpProcessAuditKind::JobClosed
                && e.server_name == "word"
                && e.pid == Some(spawned_pid)
                && e.windows_job_attached
        }),
        "JobClosed event missing in {final_events:?}"
    );
}
