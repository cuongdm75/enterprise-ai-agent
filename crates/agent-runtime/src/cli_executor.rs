//! Phase 4: High-Performance Pure-Rust `CliExecutor` with Preflight JSON Schema Validation,
//! Dual Concurrency Pools (`io_pool` / `cpu_pool`), Windows-Safe `FileLockHandoff`,
//! Temp-File & Stdin Batch Transports, Actionable `stderr` Diagnostics, and `PostExecDiffSummary`.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_mcp::{FileHandoffGuard, FileLockHandoff, McpSupervisor};
use anyhow::{Context, Result, anyhow};
use mcp_router::{PreflightValidator, ValidationOutcome};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;
use uuid::Uuid;

/// Default concurrency permits for lightweight I/O-bound CLI invocations.
pub const DEFAULT_IO_POOL_PERMITS: usize = 8;

/// Default concurrency permits for CPU-heavy CLI invocations (render, CAD, video, photo).
pub const DEFAULT_CPU_POOL_PERMITS: usize = 2;

/// Default per-command execution timeout.
pub const DEFAULT_CLI_EXEC_TIMEOUT: Duration = Duration::from_secs(120);

/// Maximum bytes hashed with streaming BLAKE3 for pre/post CLI file diff snapshots (64 MiB).
pub const MAX_SNAPSHOT_HASH_BYTES: u64 = 64 * 1024 * 1024;

/// Concurrency pool selection for [`CliExecutionRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliPoolKind {
    Io,
    Cpu,
}

/// Transport strategy used by [`CliExecutor`] to deliver commands/payloads to a Craft CLI binary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CliPayloadStrategy {
    /// Pass arguments directly on the command line (e.g. `convert`, `info`, `merge`, `split`).
    DirectArgs,
    /// Pipe payload directly to stdin (`word`: `run --script -`, `film`: `run -`).
    StdinPipe {
        payload: String,
    },
    /// Write payload to a scratch temp file (`extension`: `json`, `jsonl`, `txt`, `scr`)
    /// with RAII auto-cleanup, passing `[flag, <temp_path>]` (or bare `<temp_path>` if `flag` is `None`).
    TempFileBatch {
        extension: String,
        flag: Option<String>,
        payload: String,
    },
    /// Pass multiple commands via repeatable `--cmd` flags (`mail`).
    MultiCmd {
        flag: String,
        commands: Vec<String>,
    },
}

/// Request specification for [`CliExecutor::execute`].
#[derive(Debug, Clone)]
pub struct CliExecutionRequest {
    pub app_name: String,
    pub binary_path: PathBuf,
    pub base_args: Vec<String>,
    pub trailing_args: Vec<String>,
    pub strategy: CliPayloadStrategy,
    pub pool: CliPoolKind,
    pub working_dir: Option<PathBuf>,
    pub env_overrides: BTreeMap<String, String>,
    pub timeout: Duration,
    /// Files that will be created or mutated by this CLI invocation.
    /// Used for Windows-safe [`FileLockHandoff`] and [`PostExecDiffSummary`].
    pub mutated_files: Vec<PathBuf>,
    /// Optional preflight JSON Schema validation `(tool_name, schema, payload_value)`.
    pub preflight_validation: Option<(String, Value, Value)>,
}

impl CliExecutionRequest {
    /// Creates a [`CliExecutionRequest`] with sensible defaults for the given app and binary.
    pub fn new(app_name: impl Into<String>, binary_path: PathBuf) -> Self {
        let app = app_name.into();
        let pool = default_pool_for_app(&app);
        Self {
            app_name: app,
            binary_path,
            base_args: Vec::new(),
            trailing_args: Vec::new(),
            strategy: CliPayloadStrategy::DirectArgs,
            pool,
            working_dir: None,
            env_overrides: BTreeMap::new(),
            timeout: DEFAULT_CLI_EXEC_TIMEOUT,
            mutated_files: Vec::new(),
            preflight_validation: None,
        }
    }
}

/// Structured actionable diagnostic parsed from CLI `stderr` and exit code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionableCliError {
    pub exit_code: Option<i32>,
    pub category: String,
    pub summary: String,
    pub retry_hint: String,
    pub strict_report: Option<Value>,
}

/// Pre/post file state diff computed automatically after CLI execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDeltaEntry {
    pub path: PathBuf,
    pub existed_before: bool,
    pub exists_after: bool,
    pub pre_blake3: Option<String>,
    pub post_blake3: Option<String>,
    pub pre_size_bytes: u64,
    pub post_size_bytes: u64,
    pub size_delta_bytes: i64,
    pub content_changed: bool,
}

/// Compact post-execution diff summary returned to the LLM to avoid extra `read` turns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostExecDiffSummary {
    pub files: Vec<FileDeltaEntry>,
    pub summary_text: String,
}

/// Result returned by [`CliExecutor::execute`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliExecutionResult {
    pub app_name: String,
    pub success: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
    pub handoff_triggered: bool,
    pub diff_summary: PostExecDiffSummary,
    pub actionable_error: Option<ActionableCliError>,
}

/// RAII guard that deletes a temporary batch script file when dropped.
struct TempScriptGuard {
    path: PathBuf,
}

impl Drop for TempScriptGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[derive(Debug, Clone)]
struct PreFileSnapshot {
    path: PathBuf,
    existed: bool,
    blake3: Option<String>,
    size_bytes: u64,
}

/// Pure-Rust CLI execution engine with preflight validation, concurrency pools,
/// file-lock handoff, and post-execution diffing.
pub struct CliExecutor {
    scratch_dir: PathBuf,
    io_pool: Arc<Semaphore>,
    cpu_pool: Arc<Semaphore>,
    validator: Arc<PreflightValidator>,
    handoff: Arc<FileLockHandoff>,
}

impl CliExecutor {
    /// Creates a new [`CliExecutor`] using default pool sizes (`io=8`, `cpu=2`).
    pub fn new(scratch_dir: PathBuf, handoff: Arc<FileLockHandoff>) -> Self {
        Self::with_pools(
            scratch_dir,
            handoff,
            DEFAULT_IO_POOL_PERMITS,
            DEFAULT_CPU_POOL_PERMITS,
        )
    }

    /// Creates a new [`CliExecutor`] with custom concurrency pool limits.
    pub fn with_pools(
        scratch_dir: PathBuf,
        handoff: Arc<FileLockHandoff>,
        io_permits: usize,
        cpu_permits: usize,
    ) -> Self {
        Self {
            scratch_dir,
            io_pool: Arc::new(Semaphore::new(io_permits.max(1))),
            cpu_pool: Arc::new(Semaphore::new(cpu_permits.max(1))),
            validator: Arc::new(PreflightValidator::new()),
            handoff,
        }
    }

    /// Returns a reference to the shared [`PreflightValidator`].
    pub fn validator(&self) -> &Arc<PreflightValidator> {
        &self.validator
    }

    /// Returns a reference to the shared [`FileLockHandoff`].
    pub fn handoff(&self) -> &Arc<FileLockHandoff> {
        &self.handoff
    }

    /// Executes a [`CliExecutionRequest`] with preflight schema validation, semaphore pooling,
    /// optional Windows-safe MCP -> CLI file-lock handoff, and post-execution BLAKE3 diffing.
    pub async fn execute(
        &self,
        req: &CliExecutionRequest,
        mcp_supervisor: Option<&McpSupervisor>,
    ) -> Result<CliExecutionResult> {
        // 1. Preflight JSON Schema validation before spawning any process.
        if let Some((tool_name, schema, payload_val)) = &req.preflight_validation {
            match self
                .validator
                .validate(tool_name, schema, payload_val)
                .map_err(|e| anyhow!("preflight schema compilation failed: {e}"))?
            {
                ValidationOutcome::Valid => {}
                ValidationOutcome::Invalid(feedback) => {
                    return Ok(CliExecutionResult {
                        app_name: req.app_name.clone(),
                        success: false,
                        exit_code: None,
                        stdout: String::new(),
                        stderr: feedback.to_error_message(),
                        duration_ms: 0,
                        handoff_triggered: false,
                        diff_summary: PostExecDiffSummary {
                            files: Vec::new(),
                            summary_text: "No files modified (preflight validation failed)."
                                .to_string(),
                        },
                        actionable_error: Some(ActionableCliError {
                            exit_code: None,
                            category: "preflight_schema_validation".to_string(),
                            summary: feedback.to_error_message(),
                            retry_hint: feedback.retry_hint,
                            strict_report: None,
                        }),
                    });
                }
            }
        }

        // 2. Acquire concurrency pool permit (`io_pool` vs `cpu_pool`).
        let pool_sem = match req.pool {
            CliPoolKind::Io => Arc::clone(&self.io_pool),
            CliPoolKind::Cpu => Arc::clone(&self.cpu_pool),
        };
        let _pool_permit = pool_sem
            .acquire_owned()
            .await
            .context("CLI execution semaphore closed")?;

        // 3. Acquire Windows-safe FileLockHandoff guards for all mutated files.
        let mut handoff_guards: Vec<FileHandoffGuard> = Vec::new();
        let mut handoff_triggered = false;
        if let Some(supervisor) = mcp_supervisor {
            // Sort paths deterministically to prevent deadlock across concurrent multi-file jobs.
            let mut sorted_paths = req.mutated_files.clone();
            sorted_paths.sort();
            sorted_paths.dedup();
            for path in &sorted_paths {
                let guard = self
                    .handoff
                    .acquire_for_cli(path, &req.app_name, supervisor)
                    .await
                    .with_context(|| {
                        format!(
                            "failed to acquire CLI file handoff for {}",
                            path.display()
                        )
                    })?;
                if guard.handoff_triggered() {
                    handoff_triggered = true;
                }
                handoff_guards.push(guard);
            }
        }

        // 4. Snapshot pre-execution BLAKE3 & byte size off the async executor thread.
        let mutated_for_snap = req.mutated_files.clone();
        let pre_snapshots: Vec<PreFileSnapshot> = tokio::task::spawn_blocking(move || {
            mutated_for_snap
                .iter()
                .map(|p| snapshot_file_state(p))
                .collect()
        })
        .await
        .context("pre-exec snapshot task join error")?;

        // 5. Build command arguments and prepare StdinPipe or TempFileBatch.
        let mut args = req.base_args.clone();
        let mut stdin_bytes: Option<Vec<u8>> = None;
        let mut _temp_guard: Option<TempScriptGuard> = None;

        match &req.strategy {
            CliPayloadStrategy::DirectArgs => {}
            CliPayloadStrategy::StdinPipe { payload } => {
                stdin_bytes = Some(payload.as_bytes().to_vec());
            }
            CliPayloadStrategy::TempFileBatch {
                extension,
                flag,
                payload,
            } => {
                let scratch_dir = self.scratch_dir.clone();
                let app_name = req.app_name.clone();
                let ext_clean = extension.trim().trim_start_matches('.');
                let ext = if ext_clean.is_empty() {
                    "txt".to_string()
                } else {
                    ext_clean.to_string()
                };
                let payload_bytes = payload.as_bytes().to_vec();
                let temp_path = tokio::task::spawn_blocking(move || -> Result<PathBuf> {
                    fs::create_dir_all(&scratch_dir).with_context(|| {
                        format!(
                            "failed to create CLI scratch dir {}",
                            scratch_dir.display()
                        )
                    })?;
                    let path = scratch_dir.join(format!(
                        "batch_{}_{}.{}",
                        app_name,
                        Uuid::new_v4().simple(),
                        ext
                    ));
                    fs::write(&path, &payload_bytes).with_context(|| {
                        format!("failed to write temp batch script {}", path.display())
                    })?;
                    Ok(path)
                })
                .await
                .context("temp batch file write task join error")??;
                if let Some(f) = flag
                    && !f.trim().is_empty()
                {
                    args.push(f.clone());
                }
                args.push(temp_path.to_string_lossy().to_string());
                _temp_guard = Some(TempScriptGuard { path: temp_path });
            }
            CliPayloadStrategy::MultiCmd { flag, commands } => {
                let flag_name = if flag.trim().is_empty() {
                    "--cmd"
                } else {
                    flag.as_str()
                };
                for c in commands {
                    args.push(flag_name.to_string());
                    args.push(c.clone());
                }
            }
        }
        args.extend(req.trailing_args.iter().cloned());

        // 6. Spawn process with timeout and optional stdin pipe.
        let start = Instant::now();
        let mut cmd = tokio::process::Command::new(&req.binary_path);
        cmd.args(&args)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        if stdin_bytes.is_some() {
            cmd.stdin(std::process::Stdio::piped());
        } else {
            cmd.stdin(std::process::Stdio::null());
        }
        if let Some(cwd) = resolve_spawn_working_dir(
            &req.app_name,
            &self.scratch_dir,
            req.working_dir.as_deref(),
        ) {
            if requires_isolated_cwd(&req.app_name) {
                let cwd_to_create = cwd.clone();
                tokio::task::spawn_blocking(move || fs::create_dir_all(&cwd_to_create))
                    .await
                    .context("isolated CLI working dir task join error")?
                    .with_context(|| {
                        format!(
                            "failed to create isolated CLI working dir {}",
                            cwd.display()
                        )
                    })?;
            }
            cmd.current_dir(&cwd);
        }
        for (k, v) in &req.env_overrides {
            cmd.env(k, v);
        }
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd.spawn().with_context(|| {
            format!(
                "failed to spawn CLI binary {} for app `{}`",
                req.binary_path.display(),
                req.app_name
            )
        })?;

        let mut stdin_task = stdin_bytes.and_then(|bytes| {
            child.stdin.take().map(|mut stdin| {
                tokio::spawn(async move {
                    let res = stdin.write_all(&bytes).await;
                    let _ = stdin.shutdown().await;
                    res
                })
            })
        });

        let output_res = tokio::time::timeout(req.timeout, async {
            let out = child.wait_with_output().await;
            let stdin_res = if out.is_ok() {
                if let Some(handle) = stdin_task.as_mut() {
                    match handle.await {
                        Ok(r) => Some(r),
                        Err(join_err) => {
                            tracing::debug!("CLI stdin writer task join error: {join_err}");
                            None
                        }
                    }
                } else {
                    None
                }
            } else {
                None
            };
            (out, stdin_res)
        })
        .await;

        let should_abort_stdin = matches!(&output_res, Err(_) | Ok((Err(_), _)));
        if should_abort_stdin
            && let Some(handle) = stdin_task
        {
            handle.abort();
        }
        let duration_ms = start.elapsed().as_millis() as u64;

        // Release handoff guards only after process finishes (and before returning).
        drop(handoff_guards);
        drop(_temp_guard);

        let (success, exit_code, stdout, stderr, timed_out) = match output_res {
            Ok((Ok(out), stdin_res)) => {
                if let Some(Err(write_err)) = stdin_res
                    && !is_broken_pipe_error(&write_err)
                {
                    if out.status.success() {
                        return Err(write_err).context("failed to write payload to CLI stdin");
                    }
                    tracing::debug!(
                        app = %req.app_name,
                        error = %write_err,
                        "ignoring CLI stdin write error after non-zero exit {:?}",
                        out.status.code()
                    );
                }
                (
                    out.status.success(),
                    out.status.code(),
                    String::from_utf8_lossy(&out.stdout).to_string(),
                    String::from_utf8_lossy(&out.stderr).to_string(),
                    false,
                )
            }
            Ok((Err(err), _)) => {
                return Err(err).context("failed waiting for CLI child process");
            }
            Err(_) => (
                false,
                None,
                String::new(),
                format!(
                    "CLI execution timed out after {}s for app `{}`",
                    req.timeout.as_secs(),
                    req.app_name
                ),
                true,
            ),
        };

        // 7. Compute PostExecDiffSummary (BLAKE3 delta, size delta, structural summary) off-thread.
        let diff_summary =
            tokio::task::spawn_blocking(move || build_post_exec_diff_summary(&pre_snapshots))
                .await
                .context("post-exec diff task join error")?;

        // 8. Parse actionable stderr diagnostics if command failed.
        let actionable_error = if !success {
            Some(parse_actionable_stderr(
                &req.app_name,
                exit_code,
                &stderr,
                timed_out,
            ))
        } else {
            None
        };

        Ok(CliExecutionResult {
            app_name: req.app_name.clone(),
            success,
            exit_code,
            stdout,
            stderr,
            duration_ms,
            handoff_triggered,
            diff_summary,
            actionable_error,
        })
    }
}

/// Returns `true` for apps (`zalo`, `mail`) that drop lockfiles (such as `ctdozlite.lock`
/// or `.lock`) in their process current working directory and therefore must always be
/// spawned in an isolated scratch directory instead of the workspace or repo root.
pub fn requires_isolated_cwd(app_name: &str) -> bool {
    matches!(app_name.trim().to_ascii_lowercase().as_str(), "zalo" | "mail")
}

/// Computes the effective `current_dir` for spawning a Craft CLI process.
/// For `zalo` and `mail`, always returns an isolated directory under `scratch_dir` so
/// lockfiles never pollute the user workspace or repository root.
pub fn resolve_spawn_working_dir(
    app_name: &str,
    scratch_dir: &Path,
    requested: Option<&Path>,
) -> Option<PathBuf> {
    if requires_isolated_cwd(app_name) {
        let norm = app_name.trim().to_ascii_lowercase();
        return Some(scratch_dir.join("isolated_cwd").join(norm));
    }
    requested.map(Path::to_path_buf)
}

/// Returns the default [`CliPoolKind`] for a Craft app.
pub fn default_pool_for_app(app_name: &str) -> CliPoolKind {
    match app_name.trim().to_ascii_lowercase().as_str() {
        "cad" | "solid" | "photo" | "vector" | "fig" | "film" | "effect" => CliPoolKind::Cpu,
        _ => CliPoolKind::Io,
    }
}

/// Parses CLI `stderr` and exit codes into structured, LLM-actionable error feedback
/// (including `wordcraft-cli` `--strict` exit code 3 JSON diagnostics).
pub fn parse_actionable_stderr(
    app_name: &str,
    exit_code: Option<i32>,
    stderr: &str,
    timed_out: bool,
) -> ActionableCliError {
    if timed_out {
        return ActionableCliError {
            exit_code,
            category: "timeout".to_string(),
            summary: stderr.trim().to_string(),
            retry_hint: "Split the batch into smaller chunks or increase timeout.".to_string(),
            strict_report: None,
        };
    }

    let trimmed = stderr.trim();
    let lower = trimmed.to_ascii_lowercase();

    // WordCraft `--strict` exit code 3 emits a JSON report on stderr for missing glyphs/broken images.
    if app_name.eq_ignore_ascii_case("word") && exit_code == Some(3) {
        let strict_report = serde_json::from_str::<Value>(trimmed).ok();
        return ActionableCliError {
            exit_code,
            category: "word_strict_render_failure".to_string(),
            summary: format!(
                "WordCraft --strict validation failed (exit 3): {}",
                truncate_str(trimmed, 300)
            ),
            retry_hint: "Fix missing fonts/glyphs or broken embedded images reported in strict_report, or retry without `--strict` if fallback rendering is acceptable.".to_string(),
            strict_report,
        };
    }

    if lower.contains("os error 2")
        || lower.contains("cannot find the file")
        || lower.contains("no such file or directory")
    {
        return ActionableCliError {
            exit_code,
            category: "file_not_found".to_string(),
            summary: truncate_str(trimmed, 300),
            retry_hint: "Verify the input file path exists and use TempFileBatch instead of `-` for CLIs that do not accept stdin.".to_string(),
            strict_report: None,
        };
    }

    if lower.contains("sharing violation")
        || lower.contains("used by another process")
        || lower.contains("os error 32")
        || lower.contains("permission denied")
    {
        return ActionableCliError {
            exit_code,
            category: "file_lock_or_permission".to_string(),
            summary: truncate_str(trimmed, 300),
            retry_hint: "Close or drain any MCP server / GUI holding the target file lock before retrying.".to_string(),
            strict_report: None,
        };
    }

    // FilmCraft / EffectCraft unknown CLI or MCP option (exit 2).
    if exit_code == Some(2)
        && (lower.contains("unknown mcp option")
            || lower.contains("unknown option")
            || lower.contains("unknown subcommand"))
    {
        let hint = if app_name.eq_ignore_ascii_case("film") {
            "`filmcraft-cli mcp` rejects --headless, --compact, --automation-read-root, and --automation-write-root; pass only [\"mcp\"] (or --bridge/--demo/--data-dir/--project)."
        } else if app_name.eq_ignore_ascii_case("effect") {
            "`effectcraft-cli mcp` rejects --compact and `describe`; use --headless with --automation-read-root/--automation-write-root, or MCP `describe_command`."
        } else if app_name.eq_ignore_ascii_case("note") || app_name.eq_ignore_ascii_case("zalo") {
            "Do not probe `note` or `zalo` with `--help`; use MCP tools or documented subcommands instead."
        } else {
            "Remove unsupported CLI/MCP flags and check `<binary> --help` for valid options."
        };
        return ActionableCliError {
            exit_code,
            category: "unsupported_cli_flag".to_string(),
            summary: truncate_str(trimmed, 300),
            retry_hint: hint.to_string(),
            strict_report: None,
        };
    }

    // FilmCraft / EffectCraft offline media or missing footage/effects (exit 1).
    if (lower.contains("offline") && lower.contains("media"))
        || lower.contains("--allow-offline")
        || lower.contains("missing footage")
        || lower.contains("missing effect")
        || lower.contains("--allow-missing")
    {
        return ActionableCliError {
            exit_code,
            category: "offline_or_missing_media".to_string(),
            summary: truncate_str(trimmed, 300),
            retry_hint: if app_name.eq_ignore_ascii_case("film") {
                "Relink offline media (`media.relink` / `media.autoRelink`) or pass `--allow-offline` to render/export with offline placeholders."
            } else {
                "Relink missing footage/effects or pass `--allow-missing` / `--allow-missing-effects` explicitly."
            }
            .to_string(),
            strict_report: None,
        };
    }

    // EffectCraft `script.run` disabled when confined by automation roots.
    if lower.contains("script.run")
        && lower.contains("not available")
        && lower.contains("confined")
    {
        return ActionableCliError {
            exit_code,
            category: "sandbox_script_disabled".to_string(),
            summary: truncate_str(trimmed, 300),
            retry_hint: "`script.run` is disabled under `--automation-read-root`/`--automation-write-root`; use structured commands (`execute_command`, `batch`, `set_property`, `add_keyframe`, `add_effect`).".to_string(),
            strict_report: None,
        };
    }

    // Windows EffectCraft non-fatal cleanup directory warning during render.
    if lower.contains(".effectcraft-cleanup-")
        || (app_name.eq_ignore_ascii_case("effect")
            && lower.contains("could not retire")
            && lower.contains("access is denied"))
    {
        return ActionableCliError {
            exit_code,
            category: "non_fatal_cleanup_warning".to_string(),
            summary: truncate_str(trimmed, 300),
            retry_hint: "Windows `.effectcraft-cleanup-*` retire warning is non-fatal; check the rendered output files directly and filter image sequences by extension (e.g. `*.png`).".to_string(),
            strict_report: None,
        };
    }

    if lower.contains("json") && (lower.contains("parse") || lower.contains("expected") || lower.contains("invalid")) {
        return ActionableCliError {
            exit_code,
            category: "malformed_batch_payload".to_string(),
            summary: truncate_str(trimmed, 300),
            retry_hint: "Validate the JSON/JSONL batch payload syntax and required command fields before retrying.".to_string(),
            strict_report: None,
        };
    }

    ActionableCliError {
        exit_code,
        category: "cli_execution_error".to_string(),
        summary: if trimmed.is_empty() {
            format!("CLI `{app_name}` exited with code {:?}", exit_code)
        } else {
            truncate_str(trimmed, 300)
        },
        retry_hint: "Inspect the CLI error message and adjust command flags or fall back to MCP stateful mode.".to_string(),
        strict_report: None,
    }
}

fn snapshot_file_state(path: &Path) -> PreFileSnapshot {
    let Ok(meta) = fs::metadata(path) else {
        return PreFileSnapshot {
            path: path.to_path_buf(),
            existed: false,
            blake3: None,
            size_bytes: 0,
        };
    };
    if !meta.is_file() {
        return PreFileSnapshot {
            path: path.to_path_buf(),
            existed: false,
            blake3: None,
            size_bytes: 0,
        };
    }
    let size_bytes = meta.len();
    if size_bytes > MAX_SNAPSHOT_HASH_BYTES {
        return PreFileSnapshot {
            path: path.to_path_buf(),
            existed: true,
            blake3: None,
            size_bytes,
        };
    }
    let blake3 = stream_blake3_capped(path, MAX_SNAPSHOT_HASH_BYTES);
    PreFileSnapshot {
        path: path.to_path_buf(),
        existed: true,
        blake3,
        size_bytes,
    }
}

fn stream_blake3_capped(path: &Path, max_bytes: u64) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut reader = file.take(max_bytes);
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(hasher.finalize().to_hex().to_string())
}

fn build_post_exec_diff_summary(pre_snapshots: &[PreFileSnapshot]) -> PostExecDiffSummary {
    let mut files = Vec::with_capacity(pre_snapshots.len());
    let mut lines = Vec::new();

    for pre in pre_snapshots {
        let post = snapshot_file_state(&pre.path);
        let size_delta = post.size_bytes as i64 - pre.size_bytes as i64;
        let content_changed = pre.existed != post.exists_after_flag()
            || pre.blake3 != post.blake3
            || size_delta != 0;

        let action_word = if !pre.existed && post.existed {
            "created"
        } else if pre.existed && !post.existed {
            "deleted"
        } else if content_changed {
            "modified"
        } else {
            "unchanged"
        };

        let short_hash = post
            .blake3
            .as_deref()
            .map(|h| &h[..h.len().min(12)])
            .unwrap_or("-");
        lines.push(format!(
            "{}: {} ({} -> {} B, delta {:+} B, blake3:{})",
            pre.path.display(),
            action_word,
            pre.size_bytes,
            post.size_bytes,
            size_delta,
            short_hash
        ));

        files.push(FileDeltaEntry {
            path: pre.path.clone(),
            existed_before: pre.existed,
            exists_after: post.existed,
            pre_blake3: pre.blake3.clone(),
            post_blake3: post.blake3,
            pre_size_bytes: pre.size_bytes,
            post_size_bytes: post.size_bytes,
            size_delta_bytes: size_delta,
            content_changed,
        });
    }

    let summary_text = if lines.is_empty() {
        "No tracked output files.".to_string()
    } else {
        lines.join("\n")
    };

    PostExecDiffSummary {
        files,
        summary_text,
    }
}

impl PreFileSnapshot {
    fn exists_after_flag(&self) -> bool {
        self.existed
    }
}

fn is_broken_pipe_error(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::BrokenPipe
        || (cfg!(windows) && matches!(err.raw_os_error(), Some(109 | 232)))
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let prefix: String = s.chars().take(max_chars).collect();
        format!("{prefix}...")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_word_strict_exit_code_3_and_file_not_found() {
        let strict_json = r#"{"missing_glyphs":["U+2603"],"broken_images":1}"#;
        let err = parse_actionable_stderr("word", Some(3), strict_json, false);
        assert_eq!(err.category, "word_strict_render_failure");
        assert!(err.strict_report.is_some());

        let missing = parse_actionable_stderr(
            "grid",
            Some(1),
            "gridcraft-cli: -: The system cannot find the file specified. (os error 2)",
            false,
        );
        assert_eq!(missing.category, "file_not_found");

        let film_flag = parse_actionable_stderr(
            "film",
            Some(2),
            "filmcraft-cli: unknown mcp option '--headless'",
            false,
        );
        assert_eq!(film_flag.category, "unsupported_cli_flag");
        assert!(film_flag.retry_hint.contains("--headless"));

        let effect_compact = parse_actionable_stderr(
            "effect",
            Some(2),
            "effectcraft-cli: unknown option '--compact'",
            false,
        );
        assert_eq!(effect_compact.category, "unsupported_cli_flag");
        assert!(effect_compact.retry_hint.contains("--compact"));

        let offline = parse_actionable_stderr(
            "film",
            Some(1),
            "export failed: offline media detected (use --allow-offline)",
            false,
        );
        assert_eq!(offline.category, "offline_or_missing_media");

        let sandbox_script = parse_actionable_stderr(
            "effect",
            Some(1),
            "`script.run` is not available while file access is confined (--automation-read-root/--automation-write-root)",
            false,
        );
        assert_eq!(sandbox_script.category, "sandbox_script_disabled");

        let cleanup_warn = parse_actionable_stderr(
            "effect",
            Some(0),
            "WARN [render-queue] effectcraft_export::out::storage: Could not retire out\\.effectcraft-cleanup-123456: Access is denied. (os error 5)",
            false,
        );
        assert_eq!(cleanup_warn.category, "non_fatal_cleanup_warning");
        assert_eq!(default_pool_for_app("effect"), CliPoolKind::Cpu);
    }

    #[tokio::test]
    async fn preflight_validation_blocks_invalid_batch_payload_before_spawn() {
        let dir = tempfile::tempdir().expect("tempdir");
        let exec = CliExecutor::new(
            dir.path().join("scratch"),
            Arc::new(FileLockHandoff::new()),
        );
        let mut req = CliExecutionRequest::new("pdf", PathBuf::from("nonexistent-pdfcraft-cli"));
        req.preflight_validation = Some((
            "pdf__merge".to_string(),
            json!({
                "type": "object",
                "required": ["inputs", "output"],
                "properties": {
                    "inputs": { "type": "array" },
                    "output": { "type": "string" }
                }
            }),
            json!({ "output": "merged.pdf" }),
        ));

        let res = exec.execute(&req, None).await.expect("execute");
        assert!(!res.success);
        assert_eq!(
            res.actionable_error.as_ref().map(|e| e.category.as_str()),
            Some("preflight_schema_validation")
        );
    }

    #[tokio::test]
    async fn executes_temp_file_batch_with_auto_cleanup_and_post_exec_diff() {
        let dir = tempfile::tempdir().expect("tempdir");
        let scratch = dir.path().join("scratch");
        let out_file = dir.path().join("result.txt");
        let exec = CliExecutor::new(scratch.clone(), Arc::new(FileLockHandoff::new()));

        #[cfg(windows)]
        let mut req = {
            let mut r = CliExecutionRequest::new("grid", PathBuf::from("cmd"));
            // Copy temp batch script file into `out_file` via cmd /C copy /Y <temp_file> <out_file>
            r.base_args = vec!["/C".into(), "copy".into(), "/Y".into()];
            r.trailing_args = vec![out_file.to_string_lossy().to_string()];
            r.strategy = CliPayloadStrategy::TempFileBatch {
                extension: "jsonl".into(),
                flag: None,
                payload: "{\"command\":\"sheet.set\",\"params\":{\"cell\":\"A1\",\"value\":42}}\n"
                    .into(),
            };
            r
        };
        #[cfg(not(windows))]
        let mut req = {
            let mut r = CliExecutionRequest::new("grid", PathBuf::from("cp"));
            r.trailing_args = vec![out_file.to_string_lossy().to_string()];
            r.strategy = CliPayloadStrategy::TempFileBatch {
                extension: "jsonl".into(),
                flag: None,
                payload: "{\"command\":\"sheet.set\",\"params\":{\"cell\":\"A1\",\"value\":42}}\n"
                    .into(),
            };
            r
        };

        req.mutated_files = vec![out_file.clone()];

        let res = exec.execute(&req, None).await.expect("execute");
        assert!(res.success, "stderr: {}", res.stderr);
        assert_eq!(res.diff_summary.files.len(), 1);
        assert!(!res.diff_summary.files[0].existed_before);
        assert!(res.diff_summary.files[0].exists_after);
        assert!(res.diff_summary.files[0].content_changed);
        assert!(res.diff_summary.files[0].post_blake3.is_some());

        // Scratch temp file should have been auto-cleaned up.
        let remaining: Vec<_> = fs::read_dir(&scratch)
            .expect("read scratch")
            .flatten()
            .collect();
        assert!(remaining.is_empty());
    }

    #[test]
    fn snapshot_file_state_streams_blake3_and_respects_cap() {
        let dir = tempfile::tempdir().expect("tempdir");
        let f = dir.path().join("sample.bin");
        let payload = vec![0x5Au8; 200_000];
        fs::write(&f, &payload).expect("write");

        let snap = snapshot_file_state(&f);
        assert!(snap.existed);
        assert_eq!(snap.size_bytes, payload.len() as u64);
        assert_eq!(
            snap.blake3.as_deref(),
            Some(blake3::hash(&payload).to_hex().as_str())
        );

        // Verify streaming helper respects explicit cap
        let capped = stream_blake3_capped(&f, 1024).expect("capped hash");
        assert_eq!(capped, blake3::hash(&payload[..1024]).to_hex().as_str());
    }

    #[tokio::test]
    async fn stdin_pipe_large_payload_echoes_without_deadlock() {
        let dir = tempfile::tempdir().expect("tempdir");
        let exec = CliExecutor::new(
            dir.path().join("scratch"),
            Arc::new(FileLockHandoff::new()),
        );
        let payload: String = (0..4096)
            .map(|i| {
                format!(
                    "row-{i:05}-abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrstuvwxyz\n"
                )
            })
            .collect();
        assert!(payload.len() >= 256 * 1024);

        #[cfg(windows)]
        let mut req = {
            let mut r = CliExecutionRequest::new("word", PathBuf::from("powershell"));
            r.base_args = vec![
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-Command".into(),
                "[Console]::OpenStandardInput().CopyTo([Console]::OpenStandardOutput())".into(),
            ];
            r
        };
        #[cfg(not(windows))]
        let mut req = CliExecutionRequest::new("word", PathBuf::from("cat"));

        req.strategy = CliPayloadStrategy::StdinPipe {
            payload: payload.clone(),
        };
        req.timeout = Duration::from_secs(15);

        let res = exec.execute(&req, None).await.expect("execute");
        assert!(res.success, "stderr: {}", res.stderr);
        assert_eq!(res.stdout.len(), payload.len());
        assert_eq!(res.stdout, payload);
    }

    #[tokio::test]
    async fn stdin_pipe_early_exit_preserves_stderr_and_actionable_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let exec = CliExecutor::new(
            dir.path().join("scratch"),
            Arc::new(FileLockHandoff::new()),
        );
        let large_payload = "x".repeat(300_000);

        #[cfg(windows)]
        let mut req = {
            let mut r = CliExecutionRequest::new("word", PathBuf::from("powershell"));
            r.base_args = vec![
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-Command".into(),
                "[Console]::Error.WriteLine('early-exit-detail'); exit 7".into(),
            ];
            r
        };
        #[cfg(not(windows))]
        let mut req = {
            let mut r = CliExecutionRequest::new("word", PathBuf::from("sh"));
            r.base_args = vec!["-c".into(), "echo early-exit-detail >&2; exit 7".into()];
            r
        };

        req.strategy = CliPayloadStrategy::StdinPipe {
            payload: large_payload,
        };
        req.timeout = Duration::from_secs(15);

        let res = exec.execute(&req, None).await.expect("execute");
        assert!(!res.success);
        assert_eq!(res.exit_code, Some(7));
        assert!(
            res.stderr.contains("early-exit-detail"),
            "expected stderr to be preserved, got: {}",
            res.stderr
        );
        let err = res.actionable_error.expect("actionable_error");
        assert_eq!(err.exit_code, Some(7));
        assert!(
            err.summary.contains("early-exit-detail"),
            "expected actionable error summary to include stderr, got: {}",
            err.summary
        );
    }

    #[tokio::test]
    async fn stdin_pipe_timeout_fires_cleanly_when_child_does_not_read() {
        let dir = tempfile::tempdir().expect("tempdir");
        let exec = CliExecutor::new(
            dir.path().join("scratch"),
            Arc::new(FileLockHandoff::new()),
        );
        let large_payload = "y".repeat(512 * 1024);

        #[cfg(windows)]
        let mut req = {
            let mut r = CliExecutionRequest::new("word", PathBuf::from("powershell"));
            r.base_args = vec![
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-Command".into(),
                "Start-Sleep -Seconds 10".into(),
            ];
            r
        };
        #[cfg(not(windows))]
        let mut req = {
            let mut r = CliExecutionRequest::new("word", PathBuf::from("sh"));
            r.base_args = vec!["-c".into(), "sleep 10".into()];
            r
        };

        req.strategy = CliPayloadStrategy::StdinPipe {
            payload: large_payload,
        };
        req.timeout = Duration::from_millis(500);

        let res = exec.execute(&req, None).await.expect("execute");
        assert!(!res.success);
        assert_eq!(res.exit_code, None);
        assert!(
            res.duration_ms < 5_000,
            "expected timeout well before 10s sleep, got {}ms",
            res.duration_ms
        );
        let err = res.actionable_error.expect("actionable_error");
        assert_eq!(err.category, "timeout");
    }

    #[test]
    fn resolve_spawn_working_dir_isolates_zalo_and_mail_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let scratch = dir.path().join("scratch");
        let workspace = dir.path().join("workspace");

        assert!(requires_isolated_cwd("zalo"));
        assert!(requires_isolated_cwd("MAIL"));
        assert!(!requires_isolated_cwd("word"));

        let zalo_cwd = resolve_spawn_working_dir("zalo", &scratch, Some(&workspace)).unwrap();
        assert_eq!(zalo_cwd, scratch.join("isolated_cwd").join("zalo"));
        assert_ne!(zalo_cwd, workspace);

        let mail_cwd = resolve_spawn_working_dir("mail", &scratch, None).unwrap();
        assert_eq!(mail_cwd, scratch.join("isolated_cwd").join("mail"));

        let word_cwd = resolve_spawn_working_dir("word", &scratch, Some(&workspace));
        assert_eq!(word_cwd.as_deref(), Some(workspace.as_path()));
        assert_eq!(resolve_spawn_working_dir("word", &scratch, None), None);
    }

    #[tokio::test]
    async fn zalo_execution_uses_isolated_cwd_and_never_drops_lockfile_in_workspace() {
        let dir = tempfile::tempdir().expect("tempdir");
        let scratch = dir.path().join("scratch");
        let workspace = dir.path().join("workspace");
        fs::create_dir_all(&workspace).expect("mkdir workspace");

        let exec = CliExecutor::new(scratch.clone(), Arc::new(FileLockHandoff::new()));

        #[cfg(windows)]
        let mut req = {
            let mut r = CliExecutionRequest::new("zalo", PathBuf::from("powershell"));
            r.base_args = vec![
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-Command".into(),
                "New-Item -ItemType File -Path 'ctdozlite.lock' -Force | Out-Null; (Get-Location).Path".into(),
            ];
            r
        };
        #[cfg(not(windows))]
        let mut req = {
            let mut r = CliExecutionRequest::new("zalo", PathBuf::from("sh"));
            r.base_args = vec!["-c".into(), "touch ctdozlite.lock && pwd".into()];
            r
        };

        req.working_dir = Some(workspace.clone());
        req.timeout = Duration::from_secs(15);

        let res = exec.execute(&req, None).await.expect("execute");
        assert!(res.success, "stderr: {}", res.stderr);
        assert!(
            !workspace.join("ctdozlite.lock").exists(),
            "lockfile must never be created in workspace"
        );
        assert!(
            scratch
                .join("isolated_cwd")
                .join("zalo")
                .join("ctdozlite.lock")
                .exists(),
            "lockfile should be confined to isolated scratch cwd"
        );
    }
}
