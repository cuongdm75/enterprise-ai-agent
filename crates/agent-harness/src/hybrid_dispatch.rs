//! Wave 2b: Hybrid Execution Dispatch, Scoped Turn Tool Selection, Pre-Exec Snapshotting,
//! Post-Exec File Diff Summary, Automatic CLI -> MCP Fallback, and SQLite Routing Telemetry.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use agent_mcp::{FileHandoffGuard, FileLockHandoff, McpCallResult, McpError, McpSupervisor};
use agent_storage::{CommandIndexEntry, InstalledApp, InstalledAppStatus, NewRoutingTelemetry, Storage};
use agent_types::ToolSpec;
use mcp_router::{
    ActionGroup, AppDomain, ExecutionMode, HybridRetriever, SCOPED_TURN_MAX_TOOLS,
    SCOPED_TURN_MIN_TOOLS, ScopedTurnRetrievalOptions, SemanticRoutingCache, StickyToolTracker,
    ToolRegistry, TurnToolSelection, compress_tool_specs_aggressive, domain_scope_for_server,
    select_scoped_turn_tools, select_turn_tools_with_cache_for_servers,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;
use uuid::Uuid;

/// Default concurrency permits for I/O-bound CLI invocations.
pub const DEFAULT_CLI_IO_PERMITS: usize = 8;

/// Default concurrency permits for CPU-heavy CLI invocations.
pub const DEFAULT_CLI_CPU_PERMITS: usize = 2;

/// Default CLI execution timeout.
pub const DEFAULT_CLI_TIMEOUT: Duration = Duration::from_secs(120);

/// Maximum file size hashed with BLAKE3 for post-exec diff summaries (64 MiB).
const MAX_DIFF_HASH_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum number of tools loaded when CLI Direct/Batch is preferred for the active domain.
const CLI_PREFERRED_SCOPED_CAP: usize = 6;

/// Hierarchical routing plan computed for a single LLM turn.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessRoutingPlan {
    pub routing_tier: String,
    pub domain_scope: Option<String>,
    pub app_name: Option<String>,
    pub action_group: ActionGroup,
    pub execution_mode: ExecutionMode,
    pub cli_preferred: bool,
    pub est_tokens_saved: i64,
    pub active_apps: Vec<String>,
}

/// Output of [`select_turn_tools_hybrid`].
#[derive(Debug, Clone)]
pub struct HybridTurnToolSelection {
    pub selection: TurnToolSelection,
    pub plan: HarnessRoutingPlan,
}

/// Pre-execution file state captured alongside `Storage::snapshot_file`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePreState {
    pub path: PathBuf,
    pub existed: bool,
    pub size_bytes: u64,
    pub blake3_hash: Option<String>,
}

/// Per-file delta computed after a mutating CLI or MCP call.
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

/// Compact post-execution diff summary appended to mutating tool output so the LLM can skip
/// redundant follow-up `read` calls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostExecDiffSummary {
    pub files: Vec<FileDeltaEntry>,
    pub summary_text: String,
}

/// TTL for cached `installed_apps` + `command_index` + binary `is_file()` probes.
const CLI_PLAN_CACHE_TTL: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
struct CachedAppCliInfo {
    fetched_at: Instant,
    entry: Option<CachedAppCliEntry>,
}

#[derive(Debug, Clone)]
struct CachedAppCliEntry {
    app: InstalledApp,
    binary_path: PathBuf,
    commands: Vec<CommandIndexEntry>,
}

/// Hybrid CLI/MCP dispatcher with dual semaphore pools and Windows-safe [`FileLockHandoff`].
#[derive(Clone)]
pub struct HybridExecutor {
    file_lock_handoff: Arc<FileLockHandoff>,
    io_pool: Arc<Semaphore>,
    cpu_pool: Arc<Semaphore>,
    timeout: Duration,
    cli_plan_cache: Arc<RwLock<HashMap<String, CachedAppCliInfo>>>,
}

impl Default for HybridExecutor {
    fn default() -> Self {
        Self::new(Arc::new(FileLockHandoff::new()))
    }
}

impl HybridExecutor {
    pub fn new(file_lock_handoff: Arc<FileLockHandoff>) -> Self {
        Self {
            file_lock_handoff,
            io_pool: Arc::new(Semaphore::new(DEFAULT_CLI_IO_PERMITS)),
            cpu_pool: Arc::new(Semaphore::new(DEFAULT_CLI_CPU_PERMITS)),
            timeout: DEFAULT_CLI_TIMEOUT,
            cli_plan_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Invalidates cached CLI dispatch metadata (e.g. after app discovery refresh).
    pub fn invalidate_cli_plan_cache(&self) {
        if let Ok(mut guard) = self.cli_plan_cache.write() {
            guard.clear();
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn file_lock_handoff(&self) -> &Arc<FileLockHandoff> {
        &self.file_lock_handoff
    }

    /// Dispatches a non-builtin tool call through the Hybrid CLI -> MCP fallback pipeline:
    /// 1. Snapshots every mutated file via `storage.snapshot_file(job_id, path)` before execution.
    /// 2. When eligible for CLI execution (active installed app with valid `cli_path` and
    ///    supported direct/batch command), acquires [`FileLockHandoff::acquire_for_cli`],
    ///    executes the CLI binary, appends a concise [`PostExecDiffSummary`], and records
    ///    [`NewRoutingTelemetry`].
    /// 3. If CLI execution fails or reports an unsupported flag/subcommand, seamlessly falls
    ///    back to `mcp.call_tool(tool_name, normalized_args)` and records fallback telemetry
    ///    (`used_fallback = true`).
    /// 4. For direct MCP calls, acquires [`FileLockHandoff::acquire_for_mcp`], executes via
    ///    `mcp.call_tool`, appends [`PostExecDiffSummary`] for mutating calls, and records
    ///    telemetry.
    #[allow(clippy::too_many_arguments)]
    pub async fn dispatch_tool(
        &self,
        storage: &Storage,
        mcp: &McpSupervisor,
        scratch_dir: &Path,
        workspace: Option<&Path>,
        job_id: &str,
        tool_name: &str,
        normalized_args: &Value,
        is_read_only: bool,
    ) -> std::result::Result<McpCallResult, McpError> {
        let started = Instant::now();
        let is_mutating = !is_read_only;

        let candidate_paths = extract_candidate_file_paths(normalized_args, workspace);
        let mutated_paths = if is_mutating {
            candidate_paths.clone()
        } else {
            Vec::new()
        };

        // Ensure every file-mutating CLI or MCP call snapshots target paths before mutation.
        let pre_states = if is_mutating && !mutated_paths.is_empty() {
            let storage_bg = storage.clone();
            let job_id_bg = job_id.to_string();
            let paths_bg = mutated_paths.clone();
            tokio::task::spawn_blocking(move || {
                snapshot_and_capture_pre_state(&storage_bg, &job_id_bg, &paths_bg)
            })
            .await
            .unwrap_or_default()
        } else {
            Vec::new()
        };

        if let Some(plan) =
            self.resolve_cli_dispatch_plan_cached(storage, tool_name, normalized_args)
        {
            let cli_paths = if is_mutating {
                mutated_paths.as_slice()
            } else {
                candidate_paths.as_slice()
            };
            let cli_outcome = self
                .execute_cli_plan(&plan, scratch_dir, workspace, cli_paths, is_read_only, mcp)
                .await;

            match cli_outcome {
                Ok(stdout_text) => {
                    let latency_ms = started.elapsed().as_millis() as i64;
                    let mut final_text = stdout_text;
                    if is_mutating && !pre_states.is_empty() {
                        let pre_bg = pre_states.clone();
                        let diff = tokio::task::spawn_blocking(move || compute_post_exec_diff(&pre_bg))
                            .await
                            .unwrap_or_else(|_| PostExecDiffSummary {
                                files: Vec::new(),
                                summary_text: String::new(),
                            });
                        if !diff.summary_text.is_empty() {
                            if !final_text.is_empty() {
                                final_text.push_str("\n\n");
                            }
                            final_text.push_str(&diff.summary_text);
                        }
                    }

                    record_telemetry_best_effort(
                        storage,
                        NewRoutingTelemetry {
                            ts: None,
                            domain_scope: plan.domain_scope.clone(),
                            app_name: Some(plan.app_name.clone()),
                            routing_tier: plan.routing_tier.to_string(),
                            execution_mode: plan.execution_mode.canonical_name().to_string(),
                            used_fallback: false,
                            latency_ms,
                            est_tokens_saved: plan.est_tokens_saved,
                            success: true,
                            error_summary: None,
                        },
                    );

                    return Ok(McpCallResult {
                        text: final_text,
                        structured: None,
                        is_error: false,
                        images: Vec::new(),
                    });
                }
                Err(cli_err) => {
                    tracing::warn!(
                        tool = %tool_name,
                        app = %plan.app_name,
                        error = %cli_err,
                        "CLI execution failed; falling back seamlessly to MCP"
                    );

                    let _mcp_guards = self
                        .acquire_mcp_guards(&mutated_paths, &plan.app_name)
                        .await;
                    let mcp_res = mcp.call_tool(tool_name, normalized_args.clone()).await;
                    drop(_mcp_guards);

                    let latency_ms = started.elapsed().as_millis() as i64;
                    match mcp_res {
                        Ok(mut res) => {
                            if is_mutating && !res.is_error && !pre_states.is_empty() {
                                let pre_bg = pre_states.clone();
                                let diff = tokio::task::spawn_blocking(move || {
                                    compute_post_exec_diff(&pre_bg)
                                })
                                .await
                                .unwrap_or_else(|_| PostExecDiffSummary {
                                    files: Vec::new(),
                                    summary_text: String::new(),
                                });
                                if !diff.summary_text.is_empty() {
                                    if !res.text.is_empty() {
                                        res.text.push_str("\n\n");
                                    }
                                    res.text.push_str(&diff.summary_text);
                                }
                            }
                            record_telemetry_best_effort(
                                storage,
                                NewRoutingTelemetry {
                                    ts: None,
                                    domain_scope: plan.domain_scope.clone(),
                                    app_name: Some(plan.app_name.clone()),
                                    routing_tier: "tier3_fallback".to_string(),
                                    execution_mode: ExecutionMode::McpStateful
                                        .canonical_name()
                                        .to_string(),
                                    used_fallback: true,
                                    latency_ms,
                                    est_tokens_saved: 0,
                                    success: !res.is_error,
                                    error_summary: Some(truncate_summary(&cli_err, 240)),
                                },
                            );
                            return Ok(res);
                        }
                        Err(mcp_err) => {
                            record_telemetry_best_effort(
                                storage,
                                NewRoutingTelemetry {
                                    ts: None,
                                    domain_scope: plan.domain_scope.clone(),
                                    app_name: Some(plan.app_name.clone()),
                                    routing_tier: "tier3_fallback".to_string(),
                                    execution_mode: ExecutionMode::McpStateful
                                        .canonical_name()
                                        .to_string(),
                                    used_fallback: true,
                                    latency_ms,
                                    est_tokens_saved: 0,
                                    success: false,
                                    error_summary: Some(truncate_summary(
                                        &format!("cli: {cli_err}; mcp: {mcp_err}"),
                                        240,
                                    )),
                                },
                            );
                            return Err(mcp_err);
                        }
                    }
                }
            }
        }

        // Direct MCP execution path (non-CLI-eligible or stateful MCP tool).
        let app_prefix = tool_name
            .split_once("__")
            .map(|(srv, _)| srv.to_ascii_lowercase());
        let domain_scope = app_prefix
            .as_deref()
            .and_then(domain_scope_for_server)
            .unwrap_or("general")
            .to_string();

        let _mcp_guards = if let Some(ref srv) = app_prefix {
            self.acquire_mcp_guards(&mutated_paths, srv).await
        } else {
            Vec::new()
        };

        let mcp_res = mcp.call_tool(tool_name, normalized_args.clone()).await;
        drop(_mcp_guards);

        let latency_ms = started.elapsed().as_millis() as i64;
        match mcp_res {
            Ok(mut res) => {
                if is_mutating && !res.is_error && !pre_states.is_empty() {
                    let pre_bg = pre_states;
                    let diff = tokio::task::spawn_blocking(move || compute_post_exec_diff(&pre_bg))
                        .await
                        .unwrap_or_else(|_| PostExecDiffSummary {
                            files: Vec::new(),
                            summary_text: String::new(),
                        });
                    if !diff.summary_text.is_empty() {
                        if !res.text.is_empty() {
                            res.text.push_str("\n\n");
                        }
                        res.text.push_str(&diff.summary_text);
                    }
                }
                record_telemetry_best_effort(
                    storage,
                    NewRoutingTelemetry {
                        ts: None,
                        domain_scope,
                        app_name: app_prefix,
                        routing_tier: "tier2_intent_complexity".to_string(),
                        execution_mode: ExecutionMode::McpStateful.canonical_name().to_string(),
                        used_fallback: false,
                        latency_ms,
                        est_tokens_saved: 0,
                        success: !res.is_error,
                        error_summary: if res.is_error {
                            Some(truncate_summary(&res.text, 240))
                        } else {
                            None
                        },
                    },
                );
                Ok(res)
            }
            Err(mcp_err) => {
                record_telemetry_best_effort(
                    storage,
                    NewRoutingTelemetry {
                        ts: None,
                        domain_scope,
                        app_name: app_prefix,
                        routing_tier: "tier2_intent_complexity".to_string(),
                        execution_mode: ExecutionMode::McpStateful.canonical_name().to_string(),
                        used_fallback: false,
                        latency_ms,
                        est_tokens_saved: 0,
                        success: false,
                        error_summary: Some(truncate_summary(&mcp_err.to_string(), 240)),
                    },
                );
                Err(mcp_err)
            }
        }
    }

    async fn acquire_mcp_guards(
        &self,
        paths: &[PathBuf],
        server_id: &str,
    ) -> Vec<FileHandoffGuard> {
        let mut guards = Vec::with_capacity(paths.len());
        for p in paths {
            match self.file_lock_handoff.acquire_for_mcp(p, server_id).await {
                Ok(g) => guards.push(g),
                Err(err) => {
                    tracing::warn!(
                        path = %p.display(),
                        server = %server_id,
                        error = %err,
                        "failed to acquire MCP file handoff guard"
                    );
                }
            }
        }
        guards
    }

    fn resolve_cli_dispatch_plan_cached(
        &self,
        storage: &Storage,
        tool_name: &str,
        args: &Value,
    ) -> Option<CliDispatchPlan> {
        let (raw_app, raw_action) = tool_name.split_once("__")?;
        let app_name = raw_app.trim().to_ascii_lowercase();
        let action_name = raw_action.trim().to_ascii_lowercase();
        if app_name.is_empty() || action_name.is_empty() {
            return None;
        }
        if is_policy_blocked_cli_action(&app_name, &action_name) {
            return None;
        }

        let cached_entry = {
            let now = Instant::now();
            let hit = self
                .cli_plan_cache
                .read()
                .ok()
                .and_then(|guard| {
                    guard.get(&app_name).and_then(|c| {
                        if now.duration_since(c.fetched_at) < CLI_PLAN_CACHE_TTL {
                            Some(c.entry.clone())
                        } else {
                            None
                        }
                    })
                });
            if let Some(entry) = hit {
                entry
            } else {
                let fresh = load_app_cli_entry(storage, &app_name);
                if let Ok(mut guard) = self.cli_plan_cache.write() {
                    guard.insert(
                        app_name.clone(),
                        CachedAppCliInfo {
                            fetched_at: now,
                            entry: fresh.clone(),
                        },
                    );
                }
                fresh
            }
        }?;

        build_cli_dispatch_plan_from_entry(&cached_entry, &app_name, &action_name, args)
    }

    async fn execute_cli_plan(
        &self,
        plan: &CliDispatchPlan,
        scratch_dir: &Path,
        workspace: Option<&Path>,
        target_paths: &[PathBuf],
        is_read_only: bool,
        mcp: &McpSupervisor,
    ) -> std::result::Result<String, String> {
        // Acquire concurrency permit from I/O or CPU pool.
        let pool = if plan.is_cpu_heavy {
            &self.cpu_pool
        } else {
            &self.io_pool
        };
        let _permit = pool
            .acquire()
            .await
            .map_err(|e| format!("cli concurrency pool closed: {e}"))?;

        // Acquire Windows-safe CLI file-lock handoff guards:
        // - Read-only CLI actions (`info`/`inspect`/`extract`) use `acquire_for_cli_readonly`
        //   so live MCP servers are NOT killed.
        // - Mutating CLI actions drain conflicting MCP servers via `acquire_for_cli`.
        let readonly_handoff = is_read_only || is_readonly_cli_action(&plan.action_name);
        let mut handoff_guards = Vec::with_capacity(target_paths.len());
        for p in target_paths {
            let guard = if readonly_handoff {
                self.file_lock_handoff
                    .acquire_for_cli_readonly(p, &plan.app_name)
                    .await
            } else {
                self.file_lock_handoff
                    .acquire_for_cli(p, &plan.app_name, mcp)
                    .await
            }
            .map_err(|e| format!("file lock handoff failed for {}: {e}", p.display()))?;
            handoff_guards.push(guard);
        }

        // Materialize optional temp-file batch payload with RAII cleanup.
        let mut temp_file_guard: Option<TempBatchFile> = None;
        let mut final_args = plan.args.clone();
        if let Some((ref ext, ref flag, ref payload)) = plan.temp_file_payload {
            let tmp = TempBatchFile::create(scratch_dir, &plan.app_name, ext, payload)
                .map_err(|e| format!("failed to write temp batch file: {e}"))?;
            if let Some(f) = flag {
                final_args.push(f.clone());
            }
            final_args.push(tmp.path().to_string_lossy().to_string());
            temp_file_guard = Some(tmp);
        }

        let mut cmd = tokio::process::Command::new(&plan.binary_path);
        cmd.args(&final_args)
            .kill_on_drop(true)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .stdin(if plan.stdin_payload.is_some() {
                std::process::Stdio::piped()
            } else {
                std::process::Stdio::null()
            });
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        if let Some(ws) = workspace {
            cmd.current_dir(ws);
        }

        let mut child = cmd.spawn().map_err(|e| {
            format!(
                "failed to spawn CLI `{}`: {e}",
                plan.binary_path.display()
            )
        })?;

        if let Some(ref stdin_text) = plan.stdin_payload
            && let Some(mut stdin) = child.stdin.take()
        {
            stdin
                .write_all(stdin_text.as_bytes())
                .await
                .map_err(|e| format!("failed writing CLI stdin payload: {e}"))?;
            let _ = stdin.shutdown().await;
        }

        let output = match tokio::time::timeout(self.timeout, child.wait_with_output()).await {
            Ok(Ok(out)) => out,
            Ok(Err(e)) => {
                drop(temp_file_guard);
                drop(handoff_guards);
                return Err(format!("CLI wait error: {e}"));
            }
            Err(_) => {
                drop(temp_file_guard);
                drop(handoff_guards);
                return Err(format!(
                    "CLI `{}` timed out after {}s",
                    plan.app_name,
                    self.timeout.as_secs()
                ));
            }
        };

        drop(temp_file_guard);
        drop(handoff_guards);

        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();

        if !output.status.success() {
            let code = output.status.code().unwrap_or(-1);
            let detail = if !stderr.is_empty() {
                stderr
            } else if !stdout.is_empty() {
                stdout
            } else {
                format!("exit code {code}")
            };
            return Err(format!("exit code {code}: {detail}"));
        }

        if is_unsupported_flag_error(&stderr) {
            return Err(format!("unsupported CLI flag/command: {stderr}"));
        }

        if stdout.is_empty() && !stderr.is_empty() {
            Ok(stderr)
        } else if stdout.is_empty() {
            Ok(format!("CLI `{}` completed successfully.", plan.app_name))
        } else {
            Ok(stdout)
        }
    }
}

/// Computes the hierarchical routing plan for the current turn from SQLite `installed_apps`,
/// query keywords, and domain/server hints.
pub fn plan_turn_routing(
    storage: &Storage,
    query: &str,
    domain_hints: &[AppDomain],
    allowed_servers: &[String],
) -> HarnessRoutingPlan {
    let installed_active = storage
        .list_installed_apps(Some(InstalledAppStatus::Active))
        .unwrap_or_default();
    let active_apps: Vec<String> = installed_active
        .iter()
        .map(|a| a.app_name.clone())
        .collect();

    let action_group = ActionGroup::infer_from_query(query).unwrap_or(ActionGroup::Inspect);

    let domain_scope: Option<String> = if domain_hints.len() == 1 {
        Some(domain_hints[0].domain_scope().to_string())
    } else if allowed_servers.len() == 1 {
        domain_scope_for_server(&allowed_servers[0]).map(str::to_string)
    } else if allowed_servers.is_empty() {
        AppDomain::infer_from_query(query)
            .into_iter()
            .next()
            .map(|d| d.domain_scope().to_string())
    } else {
        None
    };

    let matched_app: Option<&InstalledApp> = domain_scope.as_deref().and_then(|scope| {
        installed_active
            .iter()
            .find(|a| a.domain.eq_ignore_ascii_case(scope))
    });

    let app_name = matched_app
        .map(|a| a.app_name.clone())
        .or_else(|| {
            if allowed_servers.len() == 1 {
                Some(allowed_servers[0].to_ascii_lowercase())
            } else {
                None
            }
        });

    let has_cli = matched_app
        .and_then(|a| a.cli_path.as_deref())
        .is_some_and(|p| !p.trim().is_empty());

    let lower = query.to_lowercase();
    let interactive_mcp = contains_any(
        &lower,
        &[
            "select_text",
            "type_text",
            "ui_inspect",
            "ui_click",
            "ui_drag",
            "caret",
            "undo",
            "redo",
            "render_preview",
            "design_context",
            "wait_for_changes",
            "core_person_ask",
        ],
    );
    let mail_hitl = app_name
        .as_deref()
        .is_some_and(|a| a.eq_ignore_ascii_case("mail"))
        && contains_any(
            &lower,
            &["send", "gửi", "reply", "trả lời", "forward", "delete", "xóa", "account"],
        );
    let note_stateful = app_name
        .as_deref()
        .is_some_and(|a| a.eq_ignore_ascii_case("note"))
        && !contains_any(&lower, &["import", "tree", "search", "check"]);
    let one_shot_cli = contains_any(
        &lower,
        &[
            "convert",
            "chuyển đổi",
            "merge",
            "gộp",
            "combine",
            "split",
            "tách",
            "extract",
            "trích xuất",
            "render",
            "export",
            "xuất",
            "validate",
            "audit",
            "inspect",
            "info",
            "batch",
            "hàng loạt",
            "triage",
            "probe",
            "report",
            "diff",
        ],
    );

    let is_stateful_design_app = matches!(
        app_name.as_deref(),
        Some("cad" | "solid" | "vector")
    );
    let pure_cad_cli_query = is_stateful_design_app
        && contains_any(&lower, &["convert", "chuyển đổi", "info", "commands"])
        && !contains_any(
            &lower,
            &[
                "draw", "vẽ", "draft", "create", "tạo", "edit", "sửa", "modify", "move",
                "dời", "đổi", "render", "script", "floor", "nhà", "phòng", "3d", "extrude",
            ],
        );

    let (routing_tier, execution_mode, cli_preferred, est_tokens_saved) =
        if mail_hitl
            || note_stateful
            || interactive_mcp
            || !has_cli
            || (is_stateful_design_app && !pure_cad_cli_query)
        {
            (
                "tier2_intent_complexity".to_string(),
                ExecutionMode::McpStateful,
                false,
                0,
            )
        } else if one_shot_cli {
            let mode = match matched_app.map(|a| a.batch_transport.as_str()) {
                Some("stdin" | "temp_file" | "multi_cmd") => ExecutionMode::CliBatch,
                _ => ExecutionMode::CliDirect,
            };
            let saved = estimated_cli_tokens_saved(app_name.as_deref().unwrap_or(""));
            ("tier1_deterministic".to_string(), mode, true, saved)
        } else {
            let is_heavy_schema = matches!(
                app_name.as_deref(),
                Some("fig" | "photo" | "effect" | "craft-anything" | "grid" | "pdf" | "deck" | "word")
            );
            if is_heavy_schema {
                let saved = estimated_cli_tokens_saved(app_name.as_deref().unwrap_or(""));
                (
                    "tier2_intent_complexity".to_string(),
                    ExecutionMode::Hybrid,
                    true,
                    saved / 2,
                )
            } else {
                (
                    "tier2_intent_complexity".to_string(),
                    ExecutionMode::McpStateful,
                    false,
                    0,
                )
            }
        };

    HarnessRoutingPlan {
        routing_tier,
        domain_scope,
        app_name,
        action_group,
        execution_mode,
        cli_preferred,
        est_tokens_saved,
        active_apps,
    }
}

/// Selects 5-10 domain/action-group scoped tools for an LLM turn using
/// [`mcp_router::select_scoped_turn_tools`] and aggressive schema compression, skipping heavy MCP
/// schemas when CLI Direct/Batch is preferred.
#[allow(clippy::too_many_arguments)]
pub fn select_turn_tools_hybrid(
    storage: &Storage,
    registry: &ToolRegistry,
    retriever: &HybridRetriever,
    tracker: &StickyToolTracker,
    query: &str,
    domain_hints: &[AppDomain],
    allowed_servers: &[String],
    dynamic_cap: usize,
    aggressive_minify: bool,
    cache: Option<&mut SemanticRoutingCache>,
) -> mcp_router::Result<HybridTurnToolSelection> {
    let plan = plan_turn_routing(storage, query, domain_hints, allowed_servers);

    if allowed_servers.is_empty() {
        return Ok(HybridTurnToolSelection {
            selection: TurnToolSelection {
                tools: Vec::new(),
                meta_tool_count: 0,
                sticky_count: 0,
                retrieved_count: 0,
            },
            plan,
        });
    }

    // Intersect allowed_servers with active installed apps when installed_apps is populated
    // and overlaps allowed_servers (preserves allowed_servers when DB has no rows yet).
    let effective_servers: Vec<String> = if !plan.active_apps.is_empty() {
        let active_set: HashSet<String> = plan
            .active_apps
            .iter()
            .map(|a| a.to_ascii_lowercase())
            .collect();
        let intersected: Vec<String> = allowed_servers
            .iter()
            .filter(|s| active_set.contains(&s.to_ascii_lowercase()))
            .cloned()
            .collect();
        if intersected.is_empty() {
            allowed_servers.to_vec()
        } else {
            intersected
        }
    } else {
        allowed_servers.to_vec()
    };

    // Single-domain scoped selection via Phase 3 `select_scoped_turn_tools` (5-10 tools).
    // Skip for CAD/3D/vector when `dynamic_cap > SCOPED_TURN_MAX_TOOLS` so expanded
    // 14-20 tool budgets are not silently clamped back down to 10.
    let preserve_expanded_design_cap = dynamic_cap > SCOPED_TURN_MAX_TOOLS
        && (matches!(
            plan.app_name.as_deref(),
            Some("cad" | "solid" | "vector")
        ) || allowed_servers
            .iter()
            .any(|s| matches!(s.to_ascii_lowercase().as_str(), "cad" | "solid" | "vector")));
    if !preserve_expanded_design_cap
        && domain_hints.len() <= 1
        && let Some(ref scope) = plan.domain_scope
    {
        let max_tools = if plan.cli_preferred {
            CLI_PREFERRED_SCOPED_CAP.min(dynamic_cap).max(SCOPED_TURN_MIN_TOOLS)
        } else {
            dynamic_cap.clamp(SCOPED_TURN_MIN_TOOLS, SCOPED_TURN_MAX_TOOLS)
        };
        let opts = ScopedTurnRetrievalOptions {
            domain_scope: Some(scope.as_str()),
            action_group: Some(plan.action_group),
            active_apps: Some(&effective_servers),
            max_tools,
            aggressive_minify: aggressive_minify || plan.cli_preferred,
        };
        let mut cache_opt = cache;
        let mut scoped = select_scoped_turn_tools(
            registry,
            retriever,
            tracker,
            query,
            &opts,
            cache_opt.as_deref_mut(),
        )?;
        // Preserve cross-domain sticky/unlocked tools (e.g. unlocked via `search_available_tools`
        // or restored from checkpoint) as long as their server is allowed in `effective_servers`.
        preserve_unlocked_sticky_tools(
            &mut scoped,
            registry,
            tracker,
            &effective_servers,
            max_tools,
            opts.aggressive_minify,
        )?;
        // If scoped selection found domain tools beyond meta-tools, use it directly.
        if scoped.retrieved_count > 0 || scoped.sticky_count > 0 {
            return Ok(HybridTurnToolSelection {
                selection: scoped,
                plan,
            });
        }

        // Fallback to multi-domain selector if registry entries lack domain_scope metadata.
        let mut fallback = select_turn_tools_with_cache_for_servers(
            registry,
            retriever,
            tracker,
            query,
            domain_hints,
            Some(&effective_servers),
            max_tools,
            cache_opt,
            false,
        )?;
        if aggressive_minify || plan.cli_preferred {
            fallback.tools = compress_tool_specs_aggressive(&fallback.tools);
        }
        return Ok(HybridTurnToolSelection {
            selection: fallback,
            plan,
        });
    }

    // Multi-domain fallback path with aggressive schema compression.
    let cap = if plan.cli_preferred {
        CLI_PREFERRED_SCOPED_CAP.min(dynamic_cap).max(SCOPED_TURN_MIN_TOOLS)
    } else {
        dynamic_cap
    };
    let mut selection = select_turn_tools_with_cache_for_servers(
        registry,
        retriever,
        tracker,
        query,
        domain_hints,
        Some(&effective_servers),
        cap,
        cache,
        false,
    )?;
    if aggressive_minify || plan.cli_preferred {
        selection.tools = compress_tool_specs_aggressive(&selection.tools);
    }
    Ok(HybridTurnToolSelection { selection, plan })
}

/// Applies aggressive schema compression to a final tool list when enabled.
pub fn compress_turn_tools(tools: Vec<ToolSpec>, aggressive: bool) -> Vec<ToolSpec> {
    if aggressive {
        compress_tool_specs_aggressive(&tools)
    } else {
        tools
    }
}

fn preserve_unlocked_sticky_tools(
    selection: &mut TurnToolSelection,
    registry: &ToolRegistry,
    tracker: &StickyToolTracker,
    allowed_servers: &[String],
    max_tools: usize,
    aggressive_minify: bool,
) -> mcp_router::Result<()> {
    let allowed_set: HashSet<String> = allowed_servers
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let mut existing: HashSet<String> = selection.tools.iter().map(|t| t.name.clone()).collect();
    let mut missing_sticky = Vec::new();

    for full_name in tracker.active_tools() {
        if existing.contains(&full_name) {
            continue;
        }
        let Some(idx) = registry.index_of(&full_name) else {
            continue;
        };
        let server_ok = registry
            .entries
            .get(idx)
            .is_some_and(|e| allowed_set.contains(&e.server_id.to_ascii_lowercase()));
        if !server_ok {
            continue;
        }
        let spec = registry.to_tool_spec(idx)?;
        let spec = if aggressive_minify {
            mcp_router::compress_tool_spec_aggressive(&spec)
        } else {
            mcp_router::minify_tool_spec(&spec)
        };
        existing.insert(spec.name.clone());
        missing_sticky.push(spec);
    }

    if missing_sticky.is_empty() {
        return Ok(());
    }

    let insert_at = (selection.meta_tool_count + selection.sticky_count).min(selection.tools.len());
    let added_count = missing_sticky.len();
    for (offset, spec) in missing_sticky.into_iter().enumerate() {
        selection.tools.insert(insert_at + offset, spec);
    }
    selection.sticky_count += added_count;
    let cap = max_tools.max(selection.meta_tool_count + selection.sticky_count);
    selection.tools.truncate(cap);
    selection.retrieved_count = selection
        .tools
        .len()
        .saturating_sub(selection.meta_tool_count + selection.sticky_count);
    Ok(())
}

/// Extracts candidate file paths referenced in tool arguments for pre-exec snapshotting,
/// Windows file-lock handoff, and post-exec diff summaries.
pub fn extract_candidate_file_paths(args: &Value, workspace: Option<&Path>) -> Vec<PathBuf> {
    let mut raw = Vec::new();
    collect_path_strings(args, 0, &mut raw);

    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for s in raw {
        let trimmed = s.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("http://")
            || trimmed.starts_with("https://")
            || trimmed == "-"
        {
            continue;
        }
        let pb = PathBuf::from(trimmed);
        let resolved = if pb.is_absolute() {
            pb
        } else if let Some(ws) = workspace {
            ws.join(pb)
        } else {
            pb
        };
        if resolved.is_dir() {
            continue;
        }
        // Only treat files inside the job workspace as mutated targets (never snapshot external
        // read-only input files outside the workspace, which would pollute rollback/verification).
        if let Some(ws) = workspace
            && !is_path_within_workspace(&resolved, ws)
        {
            continue;
        }
        let key = resolved.to_string_lossy().to_ascii_lowercase();
        if seen.insert(key) {
            out.push(resolved);
        }
    }
    out
}

/// Calls `Storage::snapshot_file` for each path and records its pre-execution size + BLAKE3 hash.
pub fn snapshot_and_capture_pre_state(
    storage: &Storage,
    job_id: &str,
    paths: &[PathBuf],
) -> Vec<FilePreState> {
    let mut states = Vec::with_capacity(paths.len());
    for p in paths {
        if p.is_dir() {
            continue;
        }
        if let Err(err) = storage.snapshot_file(job_id, p) {
            tracing::warn!(
                job_id = %job_id,
                path = %p.display(),
                error = %err,
                "pre-exec snapshot_file failed"
            );
        }
        let (existed, size_bytes, blake3_hash) = inspect_file_state(p);
        states.push(FilePreState {
            path: p.clone(),
            existed,
            size_bytes,
            blake3_hash,
        });
    }
    states
}

/// Computes a concise post-execution file diff summary (size + BLAKE3 delta) against `pre_states`.
pub fn compute_post_exec_diff(pre_states: &[FilePreState]) -> PostExecDiffSummary {
    let mut deltas = Vec::with_capacity(pre_states.len());
    let mut lines = Vec::new();

    for pre in pre_states {
        let (exists_after, post_size_bytes, post_blake3) = inspect_file_state(&pre.path);
        let size_delta_bytes = post_size_bytes as i64 - pre.size_bytes as i64;
        let content_changed = pre.existed != exists_after
            || pre.size_bytes != post_size_bytes
            || pre.blake3_hash != post_blake3;

        let display_name = pre
            .path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| pre.path.to_string_lossy().to_string());

        if content_changed {
            let line = match (pre.existed, exists_after) {
                (false, true) => format!(
                    "- {display_name}: created ({post_size_bytes}B, blake3:{})",
                    short_hash(post_blake3.as_deref())
                ),
                (true, false) => format!(
                    "- {display_name}: deleted (was {}B, blake3:{})",
                    pre.size_bytes,
                    short_hash(pre.blake3_hash.as_deref())
                ),
                (true, true) => {
                    let sign = if size_delta_bytes >= 0 { "+" } else { "" };
                    format!(
                        "- {display_name}: modified ({}B -> {post_size_bytes}B, {sign}{size_delta_bytes}B, blake3:{} -> {})",
                        pre.size_bytes,
                        short_hash(pre.blake3_hash.as_deref()),
                        short_hash(post_blake3.as_deref()),
                    )
                }
                (false, false) => String::new(),
            };
            if !line.is_empty() {
                lines.push(line);
            }
        }

        deltas.push(FileDeltaEntry {
            path: pre.path.clone(),
            existed_before: pre.existed,
            exists_after,
            pre_blake3: pre.blake3_hash.clone(),
            post_blake3,
            pre_size_bytes: pre.size_bytes,
            post_size_bytes,
            size_delta_bytes,
            content_changed,
        });
    }

    let summary_text = if lines.is_empty() {
        String::new()
    } else {
        format!("[Post-Exec File Diff]\n{}", lines.join("\n"))
    };

    PostExecDiffSummary {
        files: deltas,
        summary_text,
    }
}

/// Internal CLI execution plan derived from `installed_apps`, `command_index`, and tool args.
#[derive(Debug, Clone)]
struct CliDispatchPlan {
    app_name: String,
    action_name: String,
    domain_scope: String,
    binary_path: PathBuf,
    args: Vec<String>,
    stdin_payload: Option<String>,
    temp_file_payload: Option<(String, Option<String>, String)>,
    execution_mode: ExecutionMode,
    routing_tier: &'static str,
    est_tokens_saved: i64,
    is_cpu_heavy: bool,
}

fn is_policy_blocked_cli_action(app_name: &str, action_name: &str) -> bool {
    // - MailCraft destructive/external actions MUST use MCP HITL flow.
    if app_name == "mail"
        && matches!(
            action_name,
            "send_message" | "send" | "reply" | "forward" | "delete_message" | "delete" | "accounts"
        )
    {
        return true;
    }
    // - NoteCraft stateful page editing prefers MCP.
    if app_name == "note"
        && matches!(
            action_name,
            "read_page" | "write_page" | "create_page" | "update_page" | "delete_page"
        )
    {
        return true;
    }
    // - CADCraft / SolidCraft / VectorCraft interactive/stateful actions MUST stay on MCP.
    //   Only explicitly verified standalone CLI subcommands are permitted.
    if !is_allowed_cli_action(app_name, action_name) {
        return true;
    }
    false
}

/// Per-app CLI allowlist for drafting/3D backends whose stateful/interactive MCP tools
/// do NOT have matching standalone CLI subcommands (prevents exit-2 `unrecognized subcommand`
/// churn on e.g. `cadcraft-cli script` / `cadcraft-cli render`).
fn is_allowed_cli_action(app_name: &str, action_name: &str) -> bool {
    match app_name {
        "cad" => matches!(action_name, "info" | "convert" | "commands"),
        "solid" => matches!(action_name, "info" | "commands" | "gpu"),
        "vector" => matches!(action_name, "info" | "convert" | "commands" | "thumbnail"),
        _ => true,
    }
}

fn is_readonly_cli_action(action_name: &str) -> bool {
    matches!(
        action_name,
        "info"
            | "inspect"
            | "validate"
            | "check"
            | "audit"
            | "extract"
            | "text"
            | "vectors"
            | "cat"
            | "diff"
            | "probe"
            | "triage"
            | "report"
    )
}

fn load_app_cli_entry(storage: &Storage, app_name: &str) -> Option<CachedAppCliEntry> {
    let app = storage.get_installed_app(app_name).ok()??;
    if app.status != InstalledAppStatus::Active {
        return None;
    }
    let cli_path_str = app.cli_path.as_deref()?.trim();
    if cli_path_str.is_empty() {
        return None;
    }
    let binary_path = PathBuf::from(cli_path_str);
    if !binary_path.is_file() {
        return None;
    }
    let commands = storage.list_app_commands(Some(app_name)).unwrap_or_default();
    Some(CachedAppCliEntry {
        app,
        binary_path,
        commands,
    })
}

fn build_cli_dispatch_plan_from_entry(
    entry: &CachedAppCliEntry,
    app_name: &str,
    action_name: &str,
    args: &Value,
) -> Option<CliDispatchPlan> {
    if is_policy_blocked_cli_action(app_name, action_name) {
        return None;
    }

    let indexed_cmd = entry.commands.iter().find(|c| {
        let norm_cmd = c.command_name.to_ascii_lowercase().replace('-', "_");
        (norm_cmd == action_name || c.command_name.eq_ignore_ascii_case(action_name))
            && matches!(
                c.execution_mode.as_str(),
                "cli_direct" | "cli_batch" | "hybrid"
            )
    });

    let is_known_cli_action = matches!(
        action_name,
        "info"
            | "inspect"
            | "convert"
            | "render"
            | "validate"
            | "check"
            | "audit"
            | "merge"
            | "combine"
            | "split"
            | "extract"
            | "text"
            | "vectors"
            | "export"
            | "export_dxf"
            | "cat"
            | "eval"
            | "diff"
            | "probe"
            | "triage"
            | "report"
            | "batch"
            | "batch_execute"
            | "run"
            | "run_script"
            | "run_batch"
    );

    if indexed_cmd.is_none() && !is_known_cli_action {
        return None;
    }

    let subcommand = indexed_cmd
        .map(|c| c.command_name.clone())
        .unwrap_or_else(|| action_name.replace('_', "-"));

    let (cli_args, stdin_payload, temp_file_payload, execution_mode) =
        build_cli_invocation(&entry.app, &subcommand, args)?;

    let routing_tier = if matches!(execution_mode, ExecutionMode::CliDirect | ExecutionMode::CliBatch) {
        "tier1_deterministic"
    } else {
        "tier2_intent_complexity"
    };

    let is_cpu_heavy = matches!(app_name, "cad" | "film" | "effect" | "photo" | "pdf")
        || matches!(action_name, "render" | "convert" | "export");

    Some(CliDispatchPlan {
        domain_scope: entry.app.domain.clone(),
        est_tokens_saved: estimated_cli_tokens_saved(app_name),
        app_name: app_name.to_string(),
        action_name: action_name.to_string(),
        binary_path: entry.binary_path.clone(),
        args: cli_args,
        stdin_payload,
        temp_file_payload,
        execution_mode,
        routing_tier,
        is_cpu_heavy,
    })
}

#[allow(dead_code)]
fn resolve_cli_dispatch_plan(
    storage: &Storage,
    tool_name: &str,
    args: &Value,
) -> Option<CliDispatchPlan> {
    let (raw_app, raw_action) = tool_name.split_once("__")?;
    let app_name = raw_app.trim().to_ascii_lowercase();
    let action_name = raw_action.trim().to_ascii_lowercase();
    if app_name.is_empty() || action_name.is_empty() {
        return None;
    }
    if is_policy_blocked_cli_action(&app_name, &action_name) {
        return None;
    }
    let entry = load_app_cli_entry(storage, &app_name)?;
    build_cli_dispatch_plan_from_entry(&entry, &app_name, &action_name, args)
}

#[allow(clippy::type_complexity)]
fn build_cli_invocation(
    app: &InstalledApp,
    subcommand: &str,
    args: &Value,
) -> Option<(
    Vec<String>,
    Option<String>,
    Option<(String, Option<String>, String)>,
    ExecutionMode,
)> {
    let obj = args.as_object();

    // Explicit `cli_args` array override (used by direct CLI tool specs & tests).
    if let Some(explicit) = obj.and_then(|m| m.get("cli_args")).and_then(Value::as_array) {
        let mut out = Vec::with_capacity(explicit.len());
        for v in explicit {
            if let Some(s) = v.as_str() {
                out.push(s.to_string());
            } else {
                out.push(v.to_string());
            }
        }
        let stdin_payload = obj
            .and_then(|m| m.get("stdin"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let mode = if stdin_payload.is_some() {
            ExecutionMode::CliBatch
        } else {
            ExecutionMode::CliDirect
        };
        return Some((out, stdin_payload, None, mode));
    }

    // Batch script payload handling for `run`, `run-script`, `run-batch`, `batch`, `batch-execute`.
    let batch_payload = obj.and_then(|m| {
        m.get("script")
            .or_else(|| m.get("commands"))
            .or_else(|| m.get("operations"))
            .or_else(|| m.get("actions"))
    });

    if let Some(payload_val) = batch_payload {
        let payload_str = if let Some(s) = payload_val.as_str() {
            s.to_string()
        } else {
            serde_json::to_string(payload_val).ok()?
        };

        let mut cli_args = vec!["run".to_string()];
        append_scalar_flags(obj, &mut cli_args, &["script", "commands", "operations", "actions"]);

        match app.batch_transport.as_str() {
            "stdin" => {
                if app.app_name.eq_ignore_ascii_case("word") {
                    cli_args.push("--script".to_string());
                    cli_args.push("-".to_string());
                } else if app.app_name.eq_ignore_ascii_case("effect") {
                    cli_args.push("--commands".to_string());
                    cli_args.push("-".to_string());
                } else {
                    cli_args.push("-".to_string());
                }
                return Some((cli_args, Some(payload_str), None, ExecutionMode::CliBatch));
            }
            "temp_file" => {
                let (ext, flag) = match app.app_name.to_ascii_lowercase().as_str() {
                    "grid" => ("jsonl".to_string(), Some("--script".to_string())),
                    "deck" => ("txt".to_string(), Some("--cmd-file".to_string())),
                    "pdf" => ("json".to_string(), Some("--script".to_string())),
                    "cad" => ("scr".to_string(), Some("--script-file".to_string())),
                    "fig" => ("jsonl".to_string(), None),
                    "film" => ("jsonl".to_string(), None),
                    "effect" => ("json".to_string(), Some("--commands".to_string())),
                    _ => ("json".to_string(), Some("--script".to_string())),
                };
                return Some((
                    cli_args,
                    None,
                    Some((ext, flag, payload_str)),
                    ExecutionMode::CliBatch,
                ));
            }
            _ => {}
        }
    }

    // Standard CLI direct subcommand invocation: `<subcommand> --flag value ...`
    let mut cli_args = vec![subcommand.to_string()];
    append_scalar_flags(obj, &mut cli_args, &[]);
    Some((cli_args, None, None, ExecutionMode::CliDirect))
}

fn append_scalar_flags(
    obj: Option<&serde_json::Map<String, Value>>,
    out: &mut Vec<String>,
    skip_keys: &[&str],
) {
    let Some(map) = obj else {
        return;
    };
    for (k, v) in map {
        if skip_keys.contains(&k.as_str()) {
            continue;
        }
        let flag = format!("--{}", k.replace('_', "-"));
        match v {
            Value::Null => {}
            Value::Bool(true) => out.push(flag),
            Value::Bool(false) => {}
            Value::String(s) if !s.is_empty() => {
                out.push(flag);
                out.push(s.clone());
            }
            Value::Number(n) => {
                out.push(flag);
                out.push(n.to_string());
            }
            Value::Array(items) => {
                for item in items {
                    if let Some(s) = item.as_str() {
                        out.push(flag.clone());
                        out.push(s.to_string());
                    }
                }
            }
            _ => {}
        }
    }
}

fn is_unsupported_flag_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    contains_any(
        &lower,
        &[
            "unexpected argument",
            "unrecognized subcommand",
            "unknown flag",
            "unknown option",
            "unknown command",
            "not a valid subcommand",
            "found argument",
        ],
    )
}

fn collect_path_strings(value: &Value, depth: usize, out: &mut Vec<String>) {
    if depth > 2 {
        return;
    }
    const PATH_KEYS: &[&str] = &[
        "path",
        "file",
        "file_path",
        "filepath",
        "output",
        "output_path",
        "out",
        "out_path",
        "save",
        "save_path",
        "target",
        "target_path",
        "dest",
        "destination",
        "doc_path",
        "workbook",
        "project",
        "files",
        "paths",
        "outputs",
    ];

    match value {
        Value::Object(map) => {
            for (k, v) in map {
                let kl = k.to_ascii_lowercase();
                if PATH_KEYS.contains(&kl.as_str()) {
                    match v {
                        Value::String(s) => out.push(s.clone()),
                        Value::Array(arr) => {
                            for item in arr {
                                if let Some(s) = item.as_str() {
                                    out.push(s.to_string());
                                }
                            }
                        }
                        _ => {}
                    }
                } else if v.is_object() || v.is_array() {
                    collect_path_strings(v, depth + 1, out);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                if item.is_object() {
                    collect_path_strings(item, depth + 1, out);
                }
            }
        }
        _ => {}
    }
}

fn is_path_within_workspace(path: &Path, workspace: &Path) -> bool {
    let norm_ws = agent_storage::normalize_absolute_path(workspace)
        .unwrap_or_else(|_| workspace.to_path_buf());
    let norm_p = agent_storage::normalize_absolute_path(path).unwrap_or_else(|_| path.to_path_buf());
    let ws_str = norm_ws
        .to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase();
    let p_str = norm_p
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();
    p_str == ws_str
        || p_str
            .strip_prefix(&ws_str)
            .is_some_and(|rest| rest.starts_with('\\'))
}

fn inspect_file_state(path: &Path) -> (bool, u64, Option<String>) {
    let Ok(meta) = fs::metadata(path) else {
        return (false, 0, None);
    };
    if !meta.is_file() {
        return (false, 0, None);
    }
    let size = meta.len();
    let hash = if size <= MAX_DIFF_HASH_BYTES {
        fs::File::open(path).ok().and_then(|mut f| {
            let mut hasher = blake3::Hasher::new();
            hasher.update_reader(&mut f).ok()?;
            Some(hasher.finalize().to_hex().to_string())
        })
    } else {
        None
    };
    (true, size, hash)
}

fn short_hash(hash: Option<&str>) -> &str {
    match hash {
        Some(h) if h.len() >= 10 => &h[..10],
        Some(h) => h,
        None => "n/a",
    }
}

fn truncate_summary(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut out: String = trimmed.chars().take(max_chars).collect();
        out.push_str("...");
        out
    }
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

/// Estimated prompt tokens saved when offloading a heavy-schema Craft app to CLI Direct/Batch.
pub fn estimated_cli_tokens_saved(app_name: &str) -> i64 {
    match app_name.trim().to_ascii_lowercase().as_str() {
        "fig" => 12_100,
        "craft-anything" | "craft_anything" => 10_600,
        "effect" => 7_500,
        "photo" => 6_600,
        "grid" => 5_500,
        "deck" => 4_250,
        "pdf" => 4_200,
        "word" => 2_950,
        "mail" => 2_875,
        "film" => 2_750,
        "cad" => 1_500,
        "note" => 1_100,
        _ => 1_500,
    }
}

fn record_telemetry_best_effort(storage: &Storage, entry: NewRoutingTelemetry) {
    if let Err(err) = storage.insert_routing_telemetry(&entry) {
        tracing::warn!(
            domain_scope = %entry.domain_scope,
            app = ?entry.app_name,
            error = %err,
            "failed to record routing_telemetry row"
        );
    }
}

/// RAII temp file for CLI batch payloads, automatically removed on drop.
struct TempBatchFile {
    path: PathBuf,
}

impl TempBatchFile {
    fn create(scratch_dir: &Path, app_name: &str, ext: &str, content: &str) -> std::io::Result<Self> {
        fs::create_dir_all(scratch_dir)?;
        let clean_ext = ext.trim_start_matches('.');
        let filename = format!(
            "cli_batch_{}_{}.{}",
            app_name.replace(|c: char| !c.is_ascii_alphanumeric(), "_"),
            Uuid::new_v4().simple(),
            if clean_ext.is_empty() { "tmp" } else { clean_ext }
        );
        let path = scratch_dir.join(filename);
        fs::write(&path, content)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempBatchFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_storage::{CommandIndexEntry, Storage};
    use agent_types::{Job, JobStatus};
    use chrono::Utc;
    use serde_json::json;
    use std::collections::BTreeMap;

    fn test_storage(dir: &Path) -> Storage {
        Storage::open(&dir.join("state.db"), &dir.join("snapshots")).expect("open test storage")
    }

    fn create_test_job(storage: &Storage, job_id: &str, workspace: &Path) {
        let now = Utc::now();
        storage
            .create_job(&Job {
                id: job_id.to_string(),
                title: "hybrid test".to_string(),
                source: "test".to_string(),
                flow_id: None,
                workspace: workspace.to_string_lossy().to_string(),
                input_path: None,
                status: JobStatus::Executing,
                tainted: false,
                messages_json: "[]".to_string(),
                active_servers_json: "[]".to_string(),
                step_count: 0,
                verify_attempts: 0,
                token_in: 0,
                token_out: 0,
                cost_usd: 0.0,
                last_error: None,
                created_at: now,
                updated_at: now,
            })
            .expect("create job");
    }

    fn create_mock_cli_script(dir: &Path, name: &str, succeed: bool, mutate_arg: bool) -> PathBuf {
        #[cfg(windows)]
        {
            let path = dir.join(format!("{name}.cmd"));
            let body = if succeed && mutate_arg {
                "@echo off\r\nrem mutates the file passed after --output\r\nset OUTFILE=\r\n:loop\r\nif \"%~1\"==\"\" goto done\r\nif \"%~1\"==\"--output\" (\r\n  set OUTFILE=%~2\r\n  shift\r\n)\r\nshift\r\ngoto loop\r\n:done\r\nif not \"%OUTFILE%\"==\"\" echo updated-by-cli>\"%OUTFILE%\"\r\necho CLI_OK_OUTPUT\r\nexit /b 0\r\n"
            } else if succeed {
                "@echo off\r\necho CLI_OK_OUTPUT\r\nexit /b 0\r\n"
            } else {
                "@echo off\r\necho error: unexpected argument '--bad-flag' found 1>&2\r\nexit /b 2\r\n"
            };
            fs::write(&path, body).expect("write mock cmd");
            path
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.join(format!("{name}.sh"));
            let body = if succeed && mutate_arg {
                "#!/bin/sh\nOUT=\"\"\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"--output\" ]; then OUT=\"$2\"; shift; fi\n  shift\ndone\nif [ -n \"$OUT\" ]; then echo updated-by-cli > \"$OUT\"; fi\necho CLI_OK_OUTPUT\nexit 0\n"
            } else if succeed {
                "#!/bin/sh\necho CLI_OK_OUTPUT\nexit 0\n"
            } else {
                "#!/bin/sh\necho \"error: unexpected argument '--bad-flag' found\" >&2\nexit 2\n"
            };
            fs::write(&path, body).expect("write mock sh");
            let mut perms = fs::metadata(&path).expect("meta").permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&path, perms).expect("chmod");
            path
        }
    }

    #[tokio::test]
    async fn cli_dispatch_snapshots_file_computes_diff_and_records_telemetry() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let storage = test_storage(tmp.path());
        let workspace = tmp.path().join("ws");
        let scratch = tmp.path().join("scratch");
        fs::create_dir_all(&workspace).expect("ws dir");
        fs::create_dir_all(&scratch).expect("scratch dir");
        create_test_job(&storage, "job-cli-1", &workspace);

        let target = workspace.join("report.docx");
        fs::write(&target, b"original-content").expect("seed target");

        let cli_bin = create_mock_cli_script(tmp.path(), "wordcraft-cli", true, true);
        let mut app = InstalledApp::new("word", "office.document", "v1");
        app.cli_path = Some(cli_bin.to_string_lossy().to_string());
        app.batch_transport = "stdin".to_string();
        storage.upsert_installed_app(&app).expect("upsert word");
        storage
            .replace_app_commands(
                "word",
                &[CommandIndexEntry {
                    id: "word::convert".to_string(),
                    app_name: "word".to_string(),
                    domain_scope: "office.document".to_string(),
                    action_group: "convert_export".to_string(),
                    command_name: "convert".to_string(),
                    execution_mode: "cli_direct".to_string(),
                    summary: "Convert document".to_string(),
                    schema_json: None,
                    batch_schema_json: None,
                    updated_at: Utc::now(),
                }],
            )
            .expect("replace commands");

        let mcp = McpSupervisor::new(BTreeMap::new(), Duration::from_secs(30), 10);
        let executor = HybridExecutor::default();

        let args = json!({
            "output": target.to_string_lossy().to_string()
        });
        let res = executor
            .dispatch_tool(
                &storage,
                &mcp,
                &scratch,
                Some(&workspace),
                "job-cli-1",
                "word__convert",
                &args,
                false,
            )
            .await
            .expect("cli dispatch should succeed");

        assert!(!res.is_error);
        assert!(res.text.contains("CLI_OK_OUTPUT"), "stdout missing: {}", res.text);
        assert!(
            res.text.contains("[Post-Exec File Diff]"),
            "post-exec diff missing: {}",
            res.text
        );
        assert!(
            res.text.contains("report.docx: modified"),
            "modified delta missing: {}",
            res.text
        );

        // Snapshot was persisted in SQLite for Tauri rollback compatibility.
        let snaps = storage.list_snapshots("job-cli-1").expect("list snapshots");
        assert_eq!(snaps.len(), 1);
        assert!(snaps[0].existed);

        // Routing telemetry was persisted with used_fallback = false and est_tokens_saved > 0.
        let telemetry = storage
            .list_routing_telemetry(Some("office.document"), 10)
            .expect("list telemetry");
        assert_eq!(telemetry.len(), 1);
        assert!(!telemetry[0].used_fallback);
        assert!(telemetry[0].success);
        assert_eq!(telemetry[0].execution_mode, "cli_direct");
        assert!(telemetry[0].est_tokens_saved > 0);
    }

    #[tokio::test]
    async fn cli_failure_triggers_automatic_mcp_fallback_and_records_telemetry() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let storage = test_storage(tmp.path());
        let workspace = tmp.path().join("ws");
        let scratch = tmp.path().join("scratch");
        fs::create_dir_all(&workspace).expect("ws dir");
        fs::create_dir_all(&scratch).expect("scratch dir");
        create_test_job(&storage, "job-fb-1", &workspace);

        // Mock CLI that always fails with an unsupported-flag error.
        let cli_bin = create_mock_cli_script(tmp.path(), "pdfcraft-cli-fail", false, false);
        let mut app = InstalledApp::new("pdf", "office.pdf", "v1");
        app.cli_path = Some(cli_bin.to_string_lossy().to_string());
        app.batch_transport = "temp_file".to_string();
        storage.upsert_installed_app(&app).expect("upsert pdf");

        // Supervisor has no `pdf` server configured -> fallback call_tool returns ServerNotFound,
        // proving fallback was invoked and telemetry recorded `used_fallback = true`.
        let mcp = McpSupervisor::new(BTreeMap::new(), Duration::from_secs(30), 10);
        let executor = HybridExecutor::default();

        let res = executor
            .dispatch_tool(
                &storage,
                &mcp,
                &scratch,
                Some(&workspace),
                "job-fb-1",
                "pdf__convert",
                &json!({ "input": "doc.pdf" }),
                true,
            )
            .await;

        assert!(res.is_err(), "expected MCP fallback error when server unconfigured");

        let telemetry = storage
            .list_routing_telemetry(Some("office.pdf"), 10)
            .expect("list telemetry");
        assert_eq!(telemetry.len(), 1);
        assert!(telemetry[0].used_fallback);
        assert_eq!(telemetry[0].routing_tier, "tier3_fallback");
        assert_eq!(telemetry[0].execution_mode, "mcp_stateful");
        assert!(!telemetry[0].success);
        assert!(
            telemetry[0]
                .error_summary
                .as_deref()
                .is_some_and(|s| s.contains("unexpected argument"))
        );
    }

    #[test]
    fn scoped_turn_selection_caps_tools_and_prefers_cli_for_active_heavy_app() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let storage = test_storage(tmp.path());

        let cli_bin = create_mock_cli_script(tmp.path(), "gridcraft-cli", true, false);
        let mut app = InstalledApp::new("grid", "office.spreadsheet", "v1");
        app.cli_path = Some(cli_bin.to_string_lossy().to_string());
        app.batch_transport = "temp_file".to_string();
        storage.upsert_installed_app(&app).expect("upsert grid");

        let embedder = mcp_router::default_embedder();
        let registry = Arc::new(
            ToolRegistry::build_from_tools(
                mcp_router::build_mock_catalog(),
                embedder.as_ref(),
            )
            .expect("build registry"),
        );
        let retriever = HybridRetriever::new(Arc::clone(&registry), embedder);
        let tracker = StickyToolTracker::new(5);

        let hybrid = select_turn_tools_hybrid(
            &storage,
            &registry,
            &retriever,
            &tracker,
            "Export and convert the Excel spreadsheet to CSV",
            &[AppDomain::Excel],
            &["grid".to_string()],
            12,
            true,
            None,
        )
        .expect("select_turn_tools_hybrid");

        assert!(hybrid.plan.cli_preferred);
        assert_eq!(hybrid.plan.routing_tier, "tier1_deterministic");
        assert_eq!(hybrid.plan.domain_scope.as_deref(), Some("office.spreadsheet"));
        assert!(hybrid.plan.est_tokens_saved > 0);
        assert!(
            hybrid.selection.tools.len() <= CLI_PREFERRED_SCOPED_CAP,
            "expected <= {} tools when CLI preferred, got {}",
            CLI_PREFERRED_SCOPED_CAP,
            hybrid.selection.tools.len()
        );
    }

    #[test]
    fn mailcraft_hitl_and_notecraft_stay_on_mcp_stateful() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let storage = test_storage(tmp.path());

        let mail_bin = create_mock_cli_script(tmp.path(), "mailcraft-cli", true, false);
        let mut mail = InstalledApp::new("mail", "comm.mail", "v1");
        mail.cli_path = Some(mail_bin.to_string_lossy().to_string());
        storage.upsert_installed_app(&mail).expect("upsert mail");

        // Mail send_message must NOT resolve to CLI dispatch.
        assert!(
            resolve_cli_dispatch_plan(&storage, "mail__send_message", &json!({"to": "a@b.com"}))
                .is_none()
        );

        let plan = plan_turn_routing(
            &storage,
            "Send an email reply to the vendor",
            &[AppDomain::Mail],
            &["mail".to_string()],
        );
        assert!(!plan.cli_preferred);
        assert_eq!(plan.execution_mode, ExecutionMode::McpStateful);
    }

    #[test]
    fn effect_and_film_stdin_batch_invocations_match_verified_cli_flags() {
        let mut effect = InstalledApp::new("effect", "media.effect", "0.27.0");
        effect.batch_transport = "stdin".to_string();
        let (ec_args, ec_stdin, ec_tmp, ec_mode) =
            build_cli_invocation(&effect, "run", &json!({ "commands": [{"command":"comp.new","params":{}}] }))
                .expect("effect batch");
        assert_eq!(ec_args, vec!["run", "--commands", "-"]);
        assert!(ec_stdin.is_some());
        assert!(ec_tmp.is_none());
        assert_eq!(ec_mode, ExecutionMode::CliBatch);
        assert_eq!(estimated_cli_tokens_saved("effect"), 7_500);

        let mut film = InstalledApp::new("film", "media.video", "0.21.1");
        film.batch_transport = "stdin".to_string();
        let (fc_args, fc_stdin, fc_tmp, fc_mode) =
            build_cli_invocation(&film, "run", &json!({ "commands": "{\"id\":\"file.newProject\"}" }))
                .expect("film batch");
        assert_eq!(fc_args, vec!["run", "-"]);
        assert!(fc_stdin.is_some());
        assert!(fc_tmp.is_none());
        assert_eq!(fc_mode, ExecutionMode::CliBatch);
        assert_eq!(estimated_cli_tokens_saved("film"), 2_750);
    }

    #[test]
    fn cad_solid_vector_interactive_tools_stay_on_mcp_even_when_indexed() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let storage = test_storage(tmp.path());

        for (app_name, domain, bin_name, stale_cmds) in [
            ("cad", "engineering.cad", "cadcraft-cli", vec!["execute", "script", "render", "save", "new_drawing", "command_line", "info", "convert"]),
            ("solid", "engineering.solid", "solidcraft-cli", vec!["run_script", "batch", "call_command", "screenshot", "measure", "commands", "gpu"]),
            ("vector", "design.vector", "vectorcraft-cli", vec!["draw_path", "draw_shape", "render_preview", "export", "save_file", "info", "convert"]),
        ] {
            let bin = create_mock_cli_script(tmp.path(), bin_name, true, false);
            let mut app = InstalledApp::new(app_name, domain, "v1");
            app.cli_path = Some(bin.to_string_lossy().to_string());
            app.batch_transport = "temp_file".to_string();
            storage.upsert_installed_app(&app).expect("upsert app");
            let entries: Vec<CommandIndexEntry> = stale_cmds
                .into_iter()
                .map(|cmd| CommandIndexEntry {
                    id: format!("{app_name}::{cmd}"),
                    app_name: app_name.to_string(),
                    domain_scope: domain.to_string(),
                    action_group: "edit".to_string(),
                    command_name: cmd.to_string(),
                    execution_mode: "cli_direct".to_string(),
                    summary: cmd.to_string(),
                    schema_json: None,
                    batch_schema_json: None,
                    updated_at: Utc::now(),
                })
                .collect();
            storage.replace_app_commands(app_name, &entries).expect("replace cmds");
        }

        // Interactive / stateful actions MUST NOT resolve to CLI dispatch.
        for blocked in [
            "cad__execute",
            "cad__script",
            "cad__render",
            "cad__save",
            "cad__new_drawing",
            "cad__command_line",
            "solid__run_script",
            "solid__batch",
            "solid__call_command",
            "solid__screenshot",
            "solid__measure",
            "vector__draw_path",
            "vector__draw_shape",
            "vector__render_preview",
            "vector__export",
            "vector__save_file",
        ] {
            assert!(
                resolve_cli_dispatch_plan(&storage, blocked, &json!({})).is_none(),
                "{blocked} must stay on MCP stateful, not CLI"
            );
        }

        // Explicitly verified standalone CLI commands MUST still resolve.
        for allowed in [
            "cad__info",
            "cad__convert",
            "solid__commands",
            "solid__gpu",
            "vector__info",
            "vector__convert",
        ] {
            assert!(
                resolve_cli_dispatch_plan(&storage, allowed, &json!({})).is_some(),
                "{allowed} should remain allowed via CLI"
            );
        }

        // Drafting queries for CAD must keep `cli_preferred = false` so MCP tool window isn't capped to 6.
        let plan = plan_turn_routing(
            &storage,
            "vẽ mặt bằng nhà 2 tầng 8x24m và render xuất dxf",
            &[AppDomain::AutoCad],
            &["cad".to_string()],
        );
        assert!(!plan.cli_preferred);
        assert_eq!(plan.execution_mode, ExecutionMode::McpStateful);
    }
}
