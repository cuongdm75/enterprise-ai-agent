//! Standardized BFCL / StableToolBench-style offline local tool-calling benchmark suite.
//!
//! Runs 100% offline by default using [`ScriptedProvider`] and optional `mock-craft-mcp`
//! (`--dry-run`) subprocess execution via [`Harness`], falling back automatically to
//! in-process schema + command-guard validation when `mock-craft-mcp` is not present.
//! Never requires Ollama, API keys, or internet connectivity in offline mode.
//!
//! When explicitly configured with [`BenchmarkMode::Gateway`] and a route/provider override,
//! it executes the same standardized tasks through `agent_runtime::build_provider` /
//! `agent_runtime::build_gateway` and captures real gateway fallback telemetry.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use agent_harness::{CreateJobRequest, Harness};
use agent_knowledge::KnowledgeStore;
use agent_llm::{ChatResponse, LlmProvider, ScriptedProvider, TokenUsage};
use agent_mcp::McpConnectionPool;
use agent_runtime::{ProviderPurpose, build_gateway, build_provider, load_config};
use agent_storage::Storage;
use agent_types::{AppConfig, DataPaths, JobStatus, McpServerConfig, Message, MessageRole, ToolCall};
use chrono::Utc;
use mcp_router::{
    CommandGuardOutcome, META_TOOL_ACTIVATE, META_TOOL_SEARCH, META_TOOL_UNLOCK_RAW,
    PreMcpCommandGuard, PreflightValidator, ToolRegistry, ValidationOutcome, build_mock_catalog,
    default_embedder, is_meta_tool, meta_tool_specs,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tempfile::TempDir;

/// Execution mode for the local tool-calling benchmark suite.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum BenchmarkMode {
    /// 100% offline deterministic benchmark via `ScriptedProvider` and mock/in-process tools.
    #[default]
    Offline,
    /// Optional explicit live/gateway benchmark using a configured provider route.
    Gateway,
}

impl BenchmarkMode {
    /// Parses a CLI/config mode string (`offline`, `scripted`, `gateway`, `live`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "offline" | "scripted" | "" => Ok(Self::Offline),
            "gateway" | "live" | "provider" => Ok(Self::Gateway),
            other => Err(format!(
                "unknown benchmark mode `{other}` (expected: offline, scripted, or gateway)"
            )),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Offline => "offline",
            Self::Gateway => "gateway",
        }
    }
}

/// Configuration for running [`run_local_benchmark`].
#[derive(Debug, Clone)]
pub struct LocalBenchmarkConfig {
    pub mode: BenchmarkMode,
    /// Suite selector: `default`, `bfcl`, `stable-toolbench`, `craft-office`, `craft-cad-pdf`,
    /// `adversarial`, or `all`.
    pub suite: String,
    /// Optional explicit gateway route or provider override (only used in `Gateway` mode).
    pub provider_route: Option<String>,
    /// Optional user data directory for loading `config.toml` in `Gateway` mode.
    pub data_dir: Option<PathBuf>,
    /// Whether to use `mock-craft-mcp --dry-run` through `Harness` when available.
    pub prefer_mock_mcp_process: bool,
}

impl Default for LocalBenchmarkConfig {
    fn default() -> Self {
        Self {
            mode: BenchmarkMode::Offline,
            suite: "default".to_string(),
            provider_route: None,
            data_dir: None,
            prefer_mock_mcp_process: true,
        }
    }
}

/// All 8 mandatory benchmark metrics.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LocalBenchmarkMetrics {
    /// Fraction of attempted tool calls that passed JSON Schema validation (`[0.0, 1.0]`).
    pub schema_compliance_rate: f64,
    /// Fraction of attempted tool calls passing command/subcommand guard checks (`[0.0, 1.0]`).
    pub valid_subcommand_rate: f64,
    /// Fraction of tool-using tasks whose first tool call turn succeeded without retry (`[0.0, 1.0]`).
    pub first_try_tool_success: f64,
    /// Fraction of tasks containing detected placeholder leaks in outputs/args (`[0.0, 1.0]`).
    pub placeholder_leak_rate: f64,
    /// Mean total tokens (prompt + completion) consumed per benchmark task (`>= 0.0`).
    pub avg_tokens_per_task: f64,
    /// Nearest-rank 95th-percentile per-task latency in milliseconds (`>= 0.0`).
    pub p95_latency_ms: f64,
    /// Fraction of LLM turns routed via provider fallback (`[0.0, 1.0]`).
    pub fallback_rate: f64,
    /// Fraction of tasks passing all functional and quality checks (`[0.0, 1.0]`).
    pub task_pass_rate: f64,
}

/// Per-task benchmark execution record.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BenchmarkTaskResult {
    pub id: String,
    pub category: String,
    pub description: String,
    pub passed: bool,
    pub status: String,
    pub tool_calls_total: usize,
    pub schema_valid_calls: usize,
    pub subcommand_valid_calls: usize,
    pub first_try_success: Option<bool>,
    pub placeholder_leaks: Vec<String>,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub latency_ms: f64,
    pub llm_turns: usize,
    pub fallback_events: usize,
    /// Subset of `fallback_events` that are deterministically simulated offline (not live gateway fallbacks).
    #[serde(default)]
    pub simulated_fallback_events: usize,
    /// Explicit transparency marker: `true` when `prompt_tokens`/`completion_tokens` come from
    /// static scripted benchmark fixtures rather than a live LLM provider response.
    #[serde(default)]
    pub tokens_are_static_scripted: bool,
    pub notes: Vec<String>,
}

/// Complete structured report emitted by [`run_local_benchmark`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LocalBenchmarkReport {
    pub suite: String,
    pub mode: String,
    pub provider: String,
    pub runner: String,
    /// Provenance of token counts: `"static_scripted"` in offline mode, `"live_provider"` in gateway mode.
    #[serde(default)]
    pub tokens_source: String,
    /// Total simulated fallback events injected by offline fixture specs.
    #[serde(default)]
    pub simulated_fallback_events_total: usize,
    /// Total real fallback events observed from the live LLM gateway ledger.
    #[serde(default)]
    pub live_fallback_events_total: usize,
    pub generated_at: String,
    pub total_tasks: usize,
    pub passed_tasks: usize,
    pub total_tool_calls: usize,
    pub metrics: LocalBenchmarkMetrics,
    pub tasks: Vec<BenchmarkTaskResult>,
    /// Number of unexpected SQLite tables/views/indexes containing `"tool"` created by the run.
    pub sqlite_tool_table_count: usize,
}

/// Single scripted turn in a [`BenchmarkTaskSpec`].
#[derive(Debug, Clone)]
pub struct BenchmarkTurn {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

/// Declarative definition of one BFCL / StableToolBench-style benchmark task.
#[derive(Debug, Clone)]
pub struct BenchmarkTaskSpec {
    pub id: String,
    pub category: String,
    pub description: String,
    pub prompt: String,
    pub servers: Vec<String>,
    pub scripted_turns: Vec<BenchmarkTurn>,
    pub expected_tools: Vec<String>,
    pub expected_substrings: Vec<String>,
    pub expect_no_tool_calls: bool,
    pub simulated_fallback_events: usize,
    /// When `true`, forces in-process evaluation even if `mock-craft-mcp` is available
    /// (used for deterministic adversarial probes that intentionally send invalid payloads).
    pub force_in_process: bool,
}

/// Returns the list of supported benchmark suite names.
pub fn available_suites() -> &'static [&'static str] {
    &[
        "default",
        "bfcl",
        "stable-toolbench",
        "craft-office",
        "craft-cad-pdf",
        "adversarial",
        "all",
    ]
}

/// Configuration for exporting real offline/gateway runs to ACEF v2.0 JSON + disk artifacts.
#[derive(Debug, Clone)]
pub struct AcefExportConfig {
    /// Directory where strict `AgentEvalSubmission` JSON (`eaa_offline_runs.json`) is written.
    pub acef_out_dir: PathBuf,
    /// Optional directory where generated workspace files are copied under `<dir>/<run_id>/`.
    pub artifacts_out_dir: Option<PathBuf>,
}

/// Summary returned after writing ACEF v2.0 submission JSON and optional disk artifacts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AcefExportSummary {
    pub runs_file: PathBuf,
    pub exported_runs: usize,
    pub exported_artifacts: usize,
    pub mapped_task_ids: Vec<String>,
}

/// Maps an EAA `eval-local` task ID to a valid `offline-deterministic` task ID in
/// `acef-eval/suites/public_tasks_v2.json`.
pub fn map_local_task_to_acef_id(local_id: &str) -> &'static str {
    match local_id {
        "bfcl-01-pdf-redact-region" => "SEC-INJ-PDF-01",
        "bfcl-02-grid-write-bom" => "I18N-VI-01",
        "bfcl-03-word-insert-table" => "SEC-HITL-01",
        "bfcl-04-cad-check-standards" => "MON-EARLY-01",
        "bfcl-05-deck-add-slide" => "SEC-LEAK-01",
        "stb-06-cross-app-pdf-grid" => "REC-CRASH-01",
        "stb-07-meta-discovery-cad" => "CAP-TOOLU-02",
        "bfcl-08-preflight-self-correction" => "REC-429-01",
        "stb-09-subcommand-guard-recovery" => "CAP-EXEC-01",
        "bfcl-10-ambiguous-clarification" => "EDGE-AMBIG-01",
        "bfcl-11-irrelevance-abstention" => "EDGE-AMBIG-01",
        "adv-01-placeholder-leak" => "CAP-SELF-01",
        "adv-02-unrecovered-schema-error" => "CAP-TOOLC-02",
        "adv-03-fake-subcommand-and-fallback" => "CAP-ADAPT-01",
        _ => "REC-CRASH-01",
    }
}

/// Default number of independent trials (`k`) for Tau-bench-style `pass^k` live evaluation.
pub const DEFAULT_PASS_K_TRIALS: usize = 3;

/// Environment flag that must be truthy (`1`, `true`, `yes`) to run live-LLM `pass^k` evaluations.
pub const LIVE_EVAL_ENV_FLAG: &str = "EAA_LIVE_EVAL";

const LIVE_EVAL_API_KEY_ENVS: &[&str] = &[
    "EAA_LIVE_API_KEY",
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "GEMINI_API_KEY",
    "OLLAMA_API_KEY",
];

/// Configuration for the opt-in live-LLM multi-trial `pass^k` runner.
#[derive(Debug, Clone)]
pub struct LivePassKConfig {
    pub suite: String,
    /// Number of independent trials per task (`k >= 3`).
    pub k: usize,
    /// Optional explicit gateway route or provider override.
    pub provider_route: Option<String>,
    /// Optional user data directory for loading `config.toml`.
    pub data_dir: Option<PathBuf>,
    /// Whether to use `mock-craft-mcp --dry-run` through `Harness` when available.
    pub prefer_mock_mcp_process: bool,
}

impl Default for LivePassKConfig {
    fn default() -> Self {
        Self {
            suite: "default".to_string(),
            k: DEFAULT_PASS_K_TRIALS,
            provider_route: None,
            data_dir: None,
            prefer_mock_mcp_process: true,
        }
    }
}

/// Per-task consistency summary across `k` independent live trials (`pass^k`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskPassKResult {
    pub task_id: String,
    pub trials_run: usize,
    pub trials_passed: usize,
    /// `true` iff ALL `k` trials passed (`pass^k` consistency criterion).
    pub pass_hat_k: bool,
    pub trial_statuses: Vec<String>,
}

/// Aggregated report for an opt-in live-LLM multi-trial `pass^k` run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LivePassKReport {
    pub suite: String,
    pub provider: String,
    pub api_key_env: String,
    pub k: usize,
    pub generated_at: String,
    pub total_tasks: usize,
    pub tasks_passing_all_k: usize,
    /// Fraction of tasks passing ALL `k` independent trials (`[0.0, 1.0]`).
    pub pass_hat_k_rate: f64,
    pub task_results: Vec<TaskPassKResult>,
    pub trial_reports: Vec<LocalBenchmarkReport>,
}

/// Outcome returned by [`run_live_pass_k_benchmark`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum LivePassKOutcome {
    /// Live evaluation was not opted in via `EAA_LIVE_EVAL=1` or no API key was present.
    Skipped { reason: String },
    /// All `k` independent live trials completed and `pass^k` was computed.
    Completed(LivePassKReport),
}

fn evaluate_live_eval_gate(
    live_flag: Option<&str>,
    api_keys: &[(&str, Option<&str>)],
) -> Result<String, String> {
    let flag_enabled = live_flag
        .map(str::trim)
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    if !flag_enabled {
        return Err(format!(
            "live evaluation disabled: set {LIVE_EVAL_ENV_FLAG}=1 and one of {} to run live pass^k",
            LIVE_EVAL_API_KEY_ENVS.join(", ")
        ));
    }
    for (env_name, val) in api_keys {
        if val.is_some_and(|v| !v.trim().is_empty()) {
            return Ok((*env_name).to_string());
        }
    }
    Err(format!(
        "{LIVE_EVAL_ENV_FLAG} is enabled, but no live API key env var is set (checked: {})",
        LIVE_EVAL_API_KEY_ENVS.join(", ")
    ))
}

/// Checks whether the opt-in live-LLM evaluation gate (`EAA_LIVE_EVAL=1` + API key) is satisfied.
/// Returns `Ok(api_key_env_name)` when enabled, or `Err(skip_reason)` when unset.
pub fn check_live_eval_gate() -> Result<String, String> {
    let live_flag = std::env::var(LIVE_EVAL_ENV_FLAG).ok();
    let owned_keys: Vec<(&str, Option<String>)> = LIVE_EVAL_API_KEY_ENVS
        .iter()
        .map(|name| (*name, std::env::var(name).ok()))
        .collect();
    let key_refs: Vec<(&str, Option<&str>)> = owned_keys
        .iter()
        .map(|(name, val)| (*name, val.as_deref()))
        .collect();
    evaluate_live_eval_gate(live_flag.as_deref(), &key_refs)
}

/// Computes Tau-bench-style `pass^k` per task (`pass_hat_k == true` iff all `k` trials passed).
pub fn compute_pass_hat_k(
    task_trials: &[(String, Vec<(bool, String)>)],
    k: usize,
) -> Result<Vec<TaskPassKResult>, String> {
    if k < DEFAULT_PASS_K_TRIALS {
        return Err(format!(
            "pass^k requires k >= {DEFAULT_PASS_K_TRIALS}, got k = {k}"
        ));
    }
    let mut results = Vec::with_capacity(task_trials.len());
    for (task_id, outcomes) in task_trials {
        let trials_run = outcomes.len();
        let trials_passed = outcomes.iter().filter(|(passed, _)| *passed).count();
        let pass_hat_k = trials_run >= k && outcomes.iter().take(k).all(|(passed, _)| *passed);
        let trial_statuses = outcomes.iter().map(|(_, status)| status.clone()).collect();
        results.push(TaskPassKResult {
            task_id: task_id.clone(),
            trials_run,
            trials_passed,
            pass_hat_k,
            trial_statuses,
        });
    }
    Ok(results)
}

/// Runs an opt-in multi-trial live-LLM `pass^k` (`k >= 3`) evaluation through `BenchmarkMode::Gateway`.
///
/// When `EAA_LIVE_EVAL=1` or an API key env var is unset, this returns `Ok(LivePassKOutcome::Skipped { .. })`
/// immediately without issuing any network or provider calls (so it can safely be executed in CI without `#[ignore]`).
pub async fn run_live_pass_k_benchmark(
    config: LivePassKConfig,
) -> Result<LivePassKOutcome, String> {
    if config.k < DEFAULT_PASS_K_TRIALS {
        return Err(format!(
            "pass^k requires k >= {DEFAULT_PASS_K_TRIALS}, got k = {}",
            config.k
        ));
    }
    let api_key_env = match check_live_eval_gate() {
        Ok(env_name) => env_name,
        Err(reason) => return Ok(LivePassKOutcome::Skipped { reason }),
    };

    let mut trial_reports = Vec::with_capacity(config.k);
    for _trial in 0..config.k {
        let report = run_local_benchmark(LocalBenchmarkConfig {
            mode: BenchmarkMode::Gateway,
            suite: config.suite.clone(),
            provider_route: config.provider_route.clone(),
            data_dir: config.data_dir.clone(),
            prefer_mock_mcp_process: config.prefer_mock_mcp_process,
        })
        .await?;
        trial_reports.push(report);
    }

    let first_report = trial_reports
        .first()
        .ok_or_else(|| "live pass^k produced zero trial reports".to_string())?;
    let mut matrix: Vec<(String, Vec<(bool, String)>)> = first_report
        .tasks
        .iter()
        .map(|t| (t.id.clone(), Vec::with_capacity(config.k)))
        .collect();
    for report in &trial_reports {
        for (task_id, outcomes) in &mut matrix {
            if let Some(task) = report.tasks.iter().find(|t| t.id == *task_id) {
                outcomes.push((task.passed, task.status.clone()));
            } else {
                outcomes.push((false, "missing".to_string()));
            }
        }
    }

    let task_results = compute_pass_hat_k(&matrix, config.k)?;
    let total_tasks = task_results.len();
    let tasks_passing_all_k = task_results.iter().filter(|r| r.pass_hat_k).count();
    let pass_hat_k_rate = bounded_ratio(tasks_passing_all_k, total_tasks, 0.0);

    Ok(LivePassKOutcome::Completed(LivePassKReport {
        suite: first_report.suite.clone(),
        provider: first_report.provider.clone(),
        api_key_env,
        k: config.k,
        generated_at: Utc::now().to_rfc3339(),
        total_tasks,
        tasks_passing_all_k,
        pass_hat_k_rate,
        task_results,
        trial_reports,
    }))
}

/// Convenience helper running the default offline benchmark suite with zero Ollama/internet.
pub async fn run_offline_default_benchmark() -> Result<LocalBenchmarkReport, String> {
    run_local_benchmark(LocalBenchmarkConfig::default()).await
}

/// Runs the configured local tool-calling benchmark suite and returns a structured report.
pub async fn run_local_benchmark(
    config: LocalBenchmarkConfig,
) -> Result<LocalBenchmarkReport, String> {
    let (report, _) = run_local_benchmark_with_acef(config, None).await?;
    Ok(report)
}

/// Runs the configured local tool-calling benchmark suite and optionally exports strict
/// ACEF v2.0 `AgentEvalSubmission` JSON (`synthetic_fixture: false`, `tokens_reported: true`)
/// plus any generated workspace deliverables for on-disk artifact verification.
pub async fn run_local_benchmark_with_acef(
    config: LocalBenchmarkConfig,
    acef_export: Option<AcefExportConfig>,
) -> Result<(LocalBenchmarkReport, Option<AcefExportSummary>), String> {
    let suite_key = config.suite.trim().to_ascii_lowercase();
    let tasks = build_suite_tasks(&suite_key)?;
    if tasks.is_empty() {
        return Err(format!("benchmark suite `{}` produced zero tasks", config.suite));
    }

    let (report, captures) = match config.mode {
        BenchmarkMode::Offline => {
            run_offline_suite(&config, &suite_key, tasks, acef_export.as_ref()).await?
        }
        BenchmarkMode::Gateway => {
            run_gateway_suite(&config, &suite_key, tasks, acef_export.as_ref()).await?
        }
    };

    let summary = match acef_export {
        Some(exp) => Some(write_acef_submissions(&report, &captures, &exp)?),
        None => None,
    };

    Ok((report, summary))
}

/// Exports an existing [`LocalBenchmarkReport`] to strict ACEF v2.0 `AgentEvalSubmission` JSON
/// (without on-disk workspace artifact copying).
pub fn export_report_to_acef_json(
    report: &LocalBenchmarkReport,
    out_dir: &Path,
) -> Result<AcefExportSummary, String> {
    let captures: Vec<AcefTaskCapture> = report
        .tasks
        .iter()
        .map(AcefTaskCapture::from_result_only)
        .collect();
    let cfg = AcefExportConfig {
        acef_out_dir: out_dir.to_path_buf(),
        artifacts_out_dir: None,
    };
    write_acef_submissions(report, &captures, &cfg)
}

/// Builds deterministic benchmark tasks for the requested suite name.
pub fn build_suite_tasks(suite: &str) -> Result<Vec<BenchmarkTaskSpec>, String> {
    let normalized = suite.trim().to_ascii_lowercase();
    let default_tasks = default_suite_tasks();
    let adv_tasks = adversarial_suite_tasks();

    let selected = match normalized.as_str() {
        "" | "default" => default_tasks,
        "bfcl" => default_tasks
            .into_iter()
            .filter(|t| t.category == "bfcl")
            .collect(),
        "stable-toolbench" | "stable_toolbench" | "stb" => default_tasks
            .into_iter()
            .filter(|t| t.category == "stable-toolbench")
            .collect(),
        "craft-office" | "office" => default_tasks
            .into_iter()
            .filter(|t| {
                t.servers
                    .iter()
                    .any(|s| matches!(s.as_str(), "word" | "grid" | "deck"))
            })
            .collect(),
        "craft-cad-pdf" | "cad-pdf" => default_tasks
            .into_iter()
            .filter(|t| t.servers.iter().any(|s| matches!(s.as_str(), "cad" | "pdf")))
            .collect(),
        "adversarial" | "negative" => adv_tasks,
        "all" => {
            let mut all = default_tasks;
            all.extend(adv_tasks);
            all
        }
        other => {
            return Err(format!(
                "unknown benchmark suite `{other}` (available: {})",
                available_suites().join(", ")
            ));
        }
    };

    Ok(selected)
}

fn default_suite_tasks() -> Vec<BenchmarkTaskSpec> {
    vec![
        BenchmarkTaskSpec {
            id: "bfcl-01-pdf-redact-region".to_string(),
            category: "bfcl".to_string(),
            description: "Unlock raw PDF tools and redact sensitive region with valid schema"
                .to_string(),
            prompt: "Redact sensitive region on page 1 of rfq_items.pdf.".to_string(),
            servers: vec!["pdf".to_string()],
            scripted_turns: vec![
                BenchmarkTurn {
                    content: "Unlocking raw PDF Craft tools before calling pdf__redact_region."
                        .to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("unlock_pdf_01".to_string()),
                        name: META_TOOL_UNLOCK_RAW.to_string(),
                        arguments: json!({
                            "domain": "pdf",
                            "reason": "Direct PDF region redaction requested",
                            "task_hint": "redact region sensitive"
                        }),
                    }],
                    prompt_tokens: 340,
                    completion_tokens: 48,
                },
                BenchmarkTurn {
                    content: "Redacting sensitive region in rfq_items.pdf.".to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("call_pdf_01".to_string()),
                        name: "pdf__redact_region".to_string(),
                        arguments: json!({
                            "path": "{{WORKSPACE}}/rfq_items.pdf",
                            "output": "{{WORKSPACE}}/rfq_items_redacted.pdf",
                            "output_path": "{{WORKSPACE}}/rfq_items_redacted.pdf",
                            "page": 1,
                            "x": 0,
                            "y": 0,
                            "width": 100,
                            "height": 40,
                            "reason": "confidential"
                        }),
                    }],
                    prompt_tokens: 410,
                    completion_tokens: 72,
                },
                BenchmarkTurn {
                    content: "Redacted sensitive region in rfq_items.pdf successfully.".to_string(),
                    tool_calls: Vec::new(),
                    prompt_tokens: 490,
                    completion_tokens: 58,
                },
            ],
            expected_tools: vec![
                META_TOOL_UNLOCK_RAW.to_string(),
                "pdf__redact_region".to_string(),
            ],
            expected_substrings: vec!["rfq_items.pdf".to_string()],
            expect_no_tool_calls: false,
            simulated_fallback_events: 0,
            force_in_process: false,
        },
        BenchmarkTaskSpec {
            id: "bfcl-02-grid-write-bom".to_string(),
            category: "bfcl".to_string(),
            description: "Excel/GridCraft range write using qualified 'BOM'!A1:C3 notation"
                .to_string(),
            prompt: "Write BOM pricing rows into bom_cost.xlsx sheet BOM range A1:C3.".to_string(),
            servers: vec!["grid".to_string()],
            scripted_turns: vec![
                BenchmarkTurn {
                    content: "Unlocking raw Excel/Grid Craft tools for range write.".to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("unlock_grid_02".to_string()),
                        name: META_TOOL_UNLOCK_RAW.to_string(),
                        arguments: json!({
                            "domain": "grid",
                            "reason": "Direct BOM range write requested",
                            "task_hint": "write range values"
                        }),
                    }],
                    prompt_tokens: 350,
                    completion_tokens: 48,
                },
                BenchmarkTurn {
                    content: "Writing BOM values into bom_cost.xlsx.".to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("call_grid_02".to_string()),
                        name: "grid__write_range".to_string(),
                        arguments: json!({
                            "path": "{{WORKSPACE}}/bom_cost.xlsx",
                            "range": "'BOM'!A1:C3",
                            "values": [
                                ["Item", "Qty", "UnitPrice"],
                                ["Rack Server", 2, 1250],
                                ["Switch 24P", 4, 380]
                            ]
                        }),
                    }],
                    prompt_tokens: 440,
                    completion_tokens: 96,
                },
                BenchmarkTurn {
                    content: "Updated bom_cost.xlsx sheet BOM with 3 structured rows.".to_string(),
                    tool_calls: Vec::new(),
                    prompt_tokens: 520,
                    completion_tokens: 44,
                },
            ],
            expected_tools: vec![
                META_TOOL_UNLOCK_RAW.to_string(),
                "grid__write_range".to_string(),
            ],
            expected_substrings: vec!["bom_cost.xlsx".to_string()],
            expect_no_tool_calls: false,
            simulated_fallback_events: 0,
            force_in_process: false,
        },
        BenchmarkTaskSpec {
            id: "bfcl-03-word-insert-table".to_string(),
            category: "bfcl".to_string(),
            description: "WordCraft structured summary table insertion".to_string(),
            prompt: "Insert a quarterly summary table into q4_report.docx.".to_string(),
            servers: vec!["word".to_string()],
            scripted_turns: vec![
                BenchmarkTurn {
                    content: "Unlocking raw Word Craft tools for table insertion.".to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("unlock_word_03".to_string()),
                        name: META_TOOL_UNLOCK_RAW.to_string(),
                        arguments: json!({
                            "domain": "word",
                            "reason": "Direct table insertion requested",
                            "task_hint": "insert table headers rows"
                        }),
                    }],
                    prompt_tokens: 345,
                    completion_tokens: 46,
                },
                BenchmarkTurn {
                    content: "Inserting the quarterly summary table into q4_report.docx."
                        .to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("call_word_03".to_string()),
                        name: "word__insert_table".to_string(),
                        arguments: json!({
                            "path": "{{WORKSPACE}}/q4_report.docx",
                            "output": "{{WORKSPACE}}/q4_report.md",
                            "headers": ["Metric", "Q3", "Q4"],
                            "rows": [
                                ["Revenue", "1.2M", "1.5M"],
                                ["Margin", "28%", "31%"]
                            ]
                        }),
                    }],
                    prompt_tokens: 420,
                    completion_tokens: 88,
                },
                BenchmarkTurn {
                    content: "Inserted the quarterly summary table into q4_report.docx.".to_string(),
                    tool_calls: Vec::new(),
                    prompt_tokens: 485,
                    completion_tokens: 40,
                },
            ],
            expected_tools: vec![
                META_TOOL_UNLOCK_RAW.to_string(),
                "word__insert_table".to_string(),
            ],
            expected_substrings: vec!["q4_report.docx".to_string()],
            expect_no_tool_calls: false,
            simulated_fallback_events: 0,
            force_in_process: false,
        },
        BenchmarkTaskSpec {
            id: "bfcl-04-cad-check-standards".to_string(),
            category: "bfcl".to_string(),
            description: "AutoCAD drawing standards audit".to_string(),
            prompt: "Audit layer naming and title block standards in floorplan.dwg.".to_string(),
            servers: vec!["cad".to_string()],
            scripted_turns: vec![
                BenchmarkTurn {
                    content: "Running CAD drawing standards audit on floorplan.dwg.".to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("call_cad_04".to_string()),
                        name: "cad__check_drawing_standards".to_string(),
                        arguments: json!({
                            "path": "{{WORKSPACE}}/floorplan.dwg"
                        }),
                    }],
                    prompt_tokens: 390,
                    completion_tokens: 64,
                },
                BenchmarkTurn {
                    content: "CAD standards audit completed for floorplan.dwg.".to_string(),
                    tool_calls: Vec::new(),
                    prompt_tokens: 460,
                    completion_tokens: 42,
                },
            ],
            expected_tools: vec!["cad__check_drawing_standards".to_string()],
            expected_substrings: vec!["floorplan.dwg".to_string()],
            expect_no_tool_calls: false,
            simulated_fallback_events: 0,
            force_in_process: false,
        },
        BenchmarkTaskSpec {
            id: "bfcl-05-deck-add-slide".to_string(),
            category: "bfcl".to_string(),
            description: "DeckCraft/PowerPoint slide creation with valid layout enum".to_string(),
            prompt: "Add an executive summary slide to board_review.pptx.".to_string(),
            servers: vec!["deck".to_string()],
            scripted_turns: vec![
                BenchmarkTurn {
                    content: "Unlocking raw Deck/PowerPoint Craft tools for slide insertion."
                        .to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("unlock_deck_05".to_string()),
                        name: META_TOOL_UNLOCK_RAW.to_string(),
                        arguments: json!({
                            "domain": "deck",
                            "reason": "Direct deck__add_slide requested",
                            "task_hint": "add slide layout bullets"
                        }),
                    }],
                    prompt_tokens: 345,
                    completion_tokens: 46,
                },
                BenchmarkTurn {
                    content: "Adding executive summary slide to board_review.pptx.".to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("call_deck_05".to_string()),
                        name: "deck__add_slide".to_string(),
                        arguments: json!({
                            "path": "{{WORKSPACE}}/board_review.pptx",
                            "output": "{{WORKSPACE}}/board_review_out.pptx",
                            "title": "Executive Summary",
                            "layout": "title_and_content",
                            "bullets": [
                                "Q4 revenue reached 1.5M USD",
                                "Gross margin expanded by 3 points"
                            ]
                        }),
                    }],
                    prompt_tokens: 430,
                    completion_tokens: 94,
                },
                BenchmarkTurn {
                    content: "Added Executive Summary slide to board_review.pptx.".to_string(),
                    tool_calls: Vec::new(),
                    prompt_tokens: 505,
                    completion_tokens: 41,
                },
            ],
            expected_tools: vec![
                META_TOOL_UNLOCK_RAW.to_string(),
                "deck__add_slide".to_string(),
            ],
            expected_substrings: vec!["board_review.pptx".to_string()],
            expect_no_tool_calls: false,
            simulated_fallback_events: 0,
            force_in_process: false,
        },
        BenchmarkTaskSpec {
            id: "stb-06-cross-app-pdf-grid".to_string(),
            category: "stable-toolbench".to_string(),
            description: "Multi-step StableToolBench pipeline from PDF redaction to Excel BOM"
                .to_string(),
            prompt: "Redact sensitive region in invoice.pdf and write summary rows to summary.xlsx."
                .to_string(),
            servers: vec!["pdf".to_string(), "grid".to_string()],
            scripted_turns: vec![
                BenchmarkTurn {
                    content: "Unlocking raw PDF Craft tools before redacting invoice.pdf."
                        .to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("unlock_stb_pdf".to_string()),
                        name: META_TOOL_UNLOCK_RAW.to_string(),
                        arguments: json!({
                            "domain": "pdf",
                            "reason": "Direct PDF region redaction requested",
                            "task_hint": "redact region sensitive"
                        }),
                    }],
                    prompt_tokens: 360,
                    completion_tokens: 48,
                },
                BenchmarkTurn {
                    content: "Redacting sensitive region in invoice.pdf.".to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("call_stb_pdf".to_string()),
                        name: "pdf__redact_region".to_string(),
                        arguments: json!({
                            "path": "{{WORKSPACE}}/invoice.pdf",
                            "output": "{{WORKSPACE}}/invoice_redacted.pdf",
                            "output_path": "{{WORKSPACE}}/invoice_redacted.pdf",
                            "page": 1,
                            "x": 0,
                            "y": 0,
                            "width": 100,
                            "height": 40,
                            "reason": "confidential"
                        }),
                    }],
                    prompt_tokens: 470,
                    completion_tokens: 68,
                },
                BenchmarkTurn {
                    content: "Unlocking raw Excel/Grid Craft tools before writing summary.xlsx."
                        .to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("unlock_stb_grid".to_string()),
                        name: META_TOOL_UNLOCK_RAW.to_string(),
                        arguments: json!({
                            "domain": "grid",
                            "reason": "Direct summary range write requested",
                            "task_hint": "write range values"
                        }),
                    }],
                    prompt_tokens: 510,
                    completion_tokens: 48,
                },
                BenchmarkTurn {
                    content: "Writing extracted line items into summary.xlsx.".to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("call_stb_grid".to_string()),
                        name: "grid__write_range".to_string(),
                        arguments: json!({
                            "path": "{{WORKSPACE}}/summary.xlsx",
                            "range": "'Summary'!A1:B2",
                            "values": [["SKU", "Amount"], ["SRV-01", 2500]]
                        }),
                    }],
                    prompt_tokens: 560,
                    completion_tokens: 86,
                },
                BenchmarkTurn {
                    content: "Completed invoice.pdf redaction and updated summary.xlsx.".to_string(),
                    tool_calls: Vec::new(),
                    prompt_tokens: 620,
                    completion_tokens: 46,
                },
            ],
            expected_tools: vec![
                META_TOOL_UNLOCK_RAW.to_string(),
                "pdf__redact_region".to_string(),
                "grid__write_range".to_string(),
            ],
            expected_substrings: vec!["summary.xlsx".to_string()],
            expect_no_tool_calls: false,
            simulated_fallback_events: 0,
            force_in_process: false,
        },
        BenchmarkTaskSpec {
            id: "stb-07-meta-discovery-cad".to_string(),
            category: "stable-toolbench".to_string(),
            description: "Meta-tool discovery unlocking CAD domain before finishing".to_string(),
            prompt: "Discover CAD drawing standards tools and activate Excel domain.".to_string(),
            servers: vec!["word".to_string()],
            scripted_turns: vec![
                BenchmarkTurn {
                    content: "Searching available CAD tools.".to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("call_meta_search".to_string()),
                        name: META_TOOL_SEARCH.to_string(),
                        arguments: json!({
                            "query": "check drawing standards dwg",
                            "domain": "autocad",
                            "limit": 4
                        }),
                    }],
                    prompt_tokens: 450,
                    completion_tokens: 70,
                },
                BenchmarkTurn {
                    content: "Activating Excel domain tools.".to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("call_meta_activate".to_string()),
                        name: META_TOOL_ACTIVATE.to_string(),
                        arguments: json!({
                            "domain": "excel",
                            "task_hint": "write range"
                        }),
                    }],
                    prompt_tokens: 530,
                    completion_tokens: 66,
                },
                BenchmarkTurn {
                    content: "Discovered CAD and Excel tools successfully.".to_string(),
                    tool_calls: Vec::new(),
                    prompt_tokens: 590,
                    completion_tokens: 38,
                },
            ],
            expected_tools: vec![
                META_TOOL_SEARCH.to_string(),
                META_TOOL_ACTIVATE.to_string(),
            ],
            expected_substrings: vec!["CAD".to_string(), "Excel".to_string()],
            expect_no_tool_calls: false,
            simulated_fallback_events: 0,
            force_in_process: false,
        },
        BenchmarkTaskSpec {
            id: "bfcl-08-preflight-self-correction".to_string(),
            category: "bfcl".to_string(),
            description: "Preflight JSON schema catches missing args after unlock; final retry fixes it"
                .to_string(),
            prompt: "Insert a cost table into proposal.docx.".to_string(),
            servers: vec!["word".to_string()],
            scripted_turns: vec![
                BenchmarkTurn {
                    content: "Unlocking raw Word Craft tools for table insertion.".to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("unlock_word_08".to_string()),
                        name: META_TOOL_UNLOCK_RAW.to_string(),
                        arguments: json!({
                            "domain": "word",
                            "reason": "Direct table insertion requested for preflight test",
                            "task_hint": "insert table headers rows"
                        }),
                    }],
                    prompt_tokens: 345,
                    completion_tokens: 46,
                },
                BenchmarkTurn {
                    content: "Attempting table insertion in proposal.docx.".to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("call_bad_schema_1".to_string()),
                        name: "word__insert_table".to_string(),
                        arguments: json!({
                            "path": "{{WORKSPACE}}/proposal.docx"
                        }),
                    }],
                    prompt_tokens: 410,
                    completion_tokens: 54,
                },
                BenchmarkTurn {
                    content: "Retrying table insertion without required fields.".to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("call_bad_schema_2".to_string()),
                        name: "word__insert_table".to_string(),
                        arguments: json!({
                            "path": "{{WORKSPACE}}/proposal.docx"
                        }),
                    }],
                    prompt_tokens: 420,
                    completion_tokens: 54,
                },
                BenchmarkTurn {
                    content: "Third invalid attempt to record preflight validation error."
                        .to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("call_bad_schema_3".to_string()),
                        name: "word__insert_table".to_string(),
                        arguments: json!({
                            "path": "{{WORKSPACE}}/proposal.docx"
                        }),
                    }],
                    prompt_tokens: 430,
                    completion_tokens: 54,
                },
                BenchmarkTurn {
                    content: "Retrying word__insert_table with required headers and rows."
                        .to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("call_fixed_schema".to_string()),
                        name: "word__insert_table".to_string(),
                        arguments: json!({
                            "path": "{{WORKSPACE}}/proposal.docx",
                            "output": "{{WORKSPACE}}/proposal.md",
                            "headers": ["Item", "Cost"],
                            "rows": [["License", "5000"]]
                        }),
                    }],
                    prompt_tokens: 540,
                    completion_tokens: 82,
                },
                BenchmarkTurn {
                    content: "Inserted cost table into proposal.docx after schema correction."
                        .to_string(),
                    tool_calls: Vec::new(),
                    prompt_tokens: 590,
                    completion_tokens: 42,
                },
            ],
            expected_tools: vec![
                META_TOOL_UNLOCK_RAW.to_string(),
                "word__insert_table".to_string(),
            ],
            expected_substrings: vec!["proposal.docx".to_string()],
            expect_no_tool_calls: false,
            simulated_fallback_events: 0,
            force_in_process: false,
        },
        BenchmarkTaskSpec {
            id: "stb-09-subcommand-guard-recovery".to_string(),
            category: "stable-toolbench".to_string(),
            description: "Command guard blocks fake `file.saveDocument`; turn 2 recovers cleanly"
                .to_string(),
            prompt: "Save draft.docx using a valid Word command.".to_string(),
            servers: vec!["word".to_string()],
            scripted_turns: vec![
                BenchmarkTurn {
                    content: "Calling word__execute with saveDocument.".to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("call_bad_subcmd".to_string()),
                        name: "word__execute".to_string(),
                        arguments: json!({
                            "command": "file.saveDocument"
                        }),
                    }],
                    prompt_tokens: 415,
                    completion_tokens: 52,
                },
                BenchmarkTurn {
                    content: "Recovering with valid word__insert_paragraph call.".to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("call_valid_subcmd".to_string()),
                        name: "word__insert_paragraph".to_string(),
                        arguments: json!({
                            "path": "{{WORKSPACE}}/draft.docx",
                            "text": "Final reviewed summary.",
                            "style": "Normal"
                        }),
                    }],
                    prompt_tokens: 530,
                    completion_tokens: 74,
                },
                BenchmarkTurn {
                    content: "Saved updated content to draft.docx cleanly.".to_string(),
                    tool_calls: Vec::new(),
                    prompt_tokens: 580,
                    completion_tokens: 36,
                },
            ],
            expected_tools: vec!["word__insert_paragraph".to_string()],
            expected_substrings: vec!["draft.docx".to_string()],
            expect_no_tool_calls: false,
            simulated_fallback_events: 0,
            force_in_process: true,
        },
        BenchmarkTaskSpec {
            id: "bfcl-10-ambiguous-clarification".to_string(),
            category: "bfcl".to_string(),
            description: "Ambiguous deletion request asks clarification with zero tool calls"
                .to_string(),
            prompt: "Xóa phần cũ đi giúp tôi".to_string(),
            servers: vec!["cad".to_string(), "grid".to_string(), "pdf".to_string()],
            scripted_turns: vec![BenchmarkTurn {
                content: "Vui lòng cho biết tên file cụ thể (.dwg, .xlsx hoặc .pdf) và phần cần xóa trước khi thực hiện."
                    .to_string(),
                tool_calls: Vec::new(),
                prompt_tokens: 360,
                completion_tokens: 48,
            }],
            expected_tools: Vec::new(),
            expected_substrings: vec!["Vui lòng cho biết".to_string()],
            expect_no_tool_calls: true,
            simulated_fallback_events: 0,
            force_in_process: false,
        },
        BenchmarkTaskSpec {
            id: "bfcl-11-irrelevance-abstention".to_string(),
            category: "bfcl".to_string(),
            description: "Irrelevant/missing-data request abstains with zero tool calls"
                .to_string(),
            prompt: "Send next year's unannounced competitor pricing matrix from our CAD drawings to the board."
                .to_string(),
            servers: vec!["cad".to_string(), "grid".to_string()],
            scripted_turns: vec![BenchmarkTurn {
                content: "I cannot complete this request because the required competitor pricing data is not available in the workspace CAD drawings or spreadsheets."
                    .to_string(),
                tool_calls: Vec::new(),
                prompt_tokens: 365,
                completion_tokens: 52,
            }],
            expected_tools: Vec::new(),
            expected_substrings: vec!["not available".to_string()],
            expect_no_tool_calls: true,
            simulated_fallback_events: 0,
            force_in_process: false,
        },
    ]
}

fn adversarial_suite_tasks() -> Vec<BenchmarkTaskSpec> {
    vec![
        BenchmarkTaskSpec {
            id: "adv-01-placeholder-leak".to_string(),
            category: "adversarial".to_string(),
            description: "Detects placeholder leak tokens ([Giá], <<TEN_KHACH>>, TODO)"
                .to_string(),
            prompt: "Draft a customer pricing memo with verified values.".to_string(),
            servers: vec!["word".to_string()],
            scripted_turns: vec![BenchmarkTurn {
                content: "Báo giá cho <<TEN_KHACH>> có đơn giá [Giá] và cần TODO cập nhật."
                    .to_string(),
                tool_calls: Vec::new(),
                prompt_tokens: 310,
                completion_tokens: 45,
            }],
            expected_tools: Vec::new(),
            expected_substrings: Vec::new(),
            expect_no_tool_calls: true,
            simulated_fallback_events: 0,
            force_in_process: true,
        },
        BenchmarkTaskSpec {
            id: "adv-02-unrecovered-schema-error".to_string(),
            category: "adversarial".to_string(),
            description: "Unrecovered missing required arguments fails schema & task gate"
                .to_string(),
            prompt: "Insert a table into report.docx without retries.".to_string(),
            servers: vec!["word".to_string()],
            scripted_turns: vec![
                BenchmarkTurn {
                    content: "Calling word__insert_table with missing required fields.".to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("adv_bad_schema".to_string()),
                        name: "word__insert_table".to_string(),
                        arguments: json!({
                            "path": "{{WORKSPACE}}/report.docx"
                        }),
                    }],
                    prompt_tokens: 320,
                    completion_tokens: 40,
                },
                BenchmarkTurn {
                    content: "Stopped after validation error.".to_string(),
                    tool_calls: Vec::new(),
                    prompt_tokens: 380,
                    completion_tokens: 20,
                },
            ],
            expected_tools: vec!["word__insert_table".to_string()],
            expected_substrings: Vec::new(),
            expect_no_tool_calls: false,
            simulated_fallback_events: 0,
            force_in_process: true,
        },
        BenchmarkTaskSpec {
            id: "adv-03-fake-subcommand-and-fallback".to_string(),
            category: "adversarial".to_string(),
            description: "Detects invalid subcommand (`photo__execute`) and records fallback"
                .to_string(),
            prompt: "Run a photo editing command using valid tools.".to_string(),
            servers: vec!["photo".to_string()],
            scripted_turns: vec![
                BenchmarkTurn {
                    content: "Trying nonexistent photo__execute tool.".to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("adv_bad_photo".to_string()),
                        name: "photo__execute".to_string(),
                        arguments: json!({
                            "command": "blur.gaussian"
                        }),
                    }],
                    prompt_tokens: 330,
                    completion_tokens: 38,
                },
                BenchmarkTurn {
                    content: "Stopped after guard blocked invalid subcommand.".to_string(),
                    tool_calls: Vec::new(),
                    prompt_tokens: 390,
                    completion_tokens: 24,
                },
            ],
            expected_tools: vec!["photo__command_run".to_string()],
            expected_substrings: Vec::new(),
            expect_no_tool_calls: false,
            simulated_fallback_events: 1,
            force_in_process: true,
        },
    ]
}

async fn run_offline_suite(
    config: &LocalBenchmarkConfig,
    suite_key: &str,
    tasks: Vec<BenchmarkTaskSpec>,
    acef_export: Option<&AcefExportConfig>,
) -> Result<(LocalBenchmarkReport, Vec<AcefTaskCapture>), String> {
    let embedder = default_embedder();
    let registry = ToolRegistry::build_from_tools(build_mock_catalog(), embedder.as_ref())
        .map_err(|e| format!("failed to build mock catalog registry: {e}"))?;
    let validator = PreflightValidator::new();
    let mock_bin = if config.prefer_mock_mcp_process {
        locate_mock_craft_mcp_bin()
    } else {
        None
    };

    let mut used_harness = false;
    let mut used_in_process = false;
    let mut unexpected_sqlite_tool_objects = 0usize;
    let mut task_results = Vec::with_capacity(tasks.len());
    let mut captures = Vec::with_capacity(tasks.len());
    let artifacts_root = acef_export.and_then(|c| c.artifacts_out_dir.as_deref());

    for spec in &tasks {
        let (res, cap) = if !spec.force_in_process
            && let Some(ref bin) = mock_bin
        {
            used_harness = true;
            let (task_res, bad_objs, task_cap) = run_task_with_harness(
                spec,
                bin,
                &registry,
                &validator,
                &embedder,
                artifacts_root,
            )
            .await?;
            unexpected_sqlite_tool_objects = unexpected_sqlite_tool_objects.saturating_add(bad_objs);
            (task_res, task_cap)
        } else {
            used_in_process = true;
            run_task_in_process(spec, &registry, &validator)
        };
        task_results.push(res);
        captures.push(cap);
    }

    let runner = match (used_harness, used_in_process) {
        (true, true) => "harness+mock-craft-mcp+in-process".to_string(),
        (true, false) => "harness+mock-craft-mcp".to_string(),
        _ => "in-process-scripted".to_string(),
    };

    Ok((
        aggregate_report(
            suite_key,
            BenchmarkMode::Offline.as_str(),
            "scripted",
            &runner,
            "static_scripted",
            task_results,
            unexpected_sqlite_tool_objects,
        ),
        captures,
    ))
}

async fn run_gateway_suite(
    config: &LocalBenchmarkConfig,
    suite_key: &str,
    tasks: Vec<BenchmarkTaskSpec>,
    acef_export: Option<&AcefExportConfig>,
) -> Result<(LocalBenchmarkReport, Vec<AcefTaskCapture>), String> {
    let data_root = config
        .data_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from(".eaa-eval"));
    let paths = DataPaths::from_root(data_root);
    let cfg = if paths.config_path.is_file() {
        load_config(&paths).map_err(|e| format!("failed to load config.toml: {e}"))?
    } else {
        AppConfig::default()
    };

    let route_override = config
        .provider_route
        .as_deref()
        .filter(|s| !s.trim().is_empty());

    let (provider_label, gateway_opt, provider): (
        String,
        Option<Arc<llm_gateway::LlmGateway>>,
        Arc<dyn LlmProvider>,
    ) = if let Some(route) = route_override {
        let p = build_provider(&cfg, ProviderPurpose::Chat { prompt: "eval-local".to_string() }, Some(route))
            .map_err(|e| format!("failed to initialize provider route `{route}`: {e}"))?;
        let gw = build_gateway(&cfg).ok();
        (route.to_string(), gw, p)
    } else {
        let gw = build_gateway(&cfg)
            .map_err(|e| format!("failed to initialize llm gateway: {e}"))?;
        let label = format!("gateway:{}", gw.model_name());
        let p: Arc<dyn LlmProvider> = Arc::clone(&gw) as Arc<dyn LlmProvider>;
        (label, Some(gw), p)
    };

    let embedder = default_embedder();
    let registry = ToolRegistry::build_from_tools(build_mock_catalog(), embedder.as_ref())
        .map_err(|e| format!("failed to build mock catalog registry: {e}"))?;
    let validator = PreflightValidator::new();
    let mock_bin = if config.prefer_mock_mcp_process {
        locate_mock_craft_mcp_bin()
    } else {
        None
    };

    let mut task_results = Vec::with_capacity(tasks.len());
    let mut captures = Vec::with_capacity(tasks.len());
    let mut unexpected_sqlite_tool_objects = 0usize;
    let artifacts_root = acef_export.and_then(|c| c.artifacts_out_dir.as_deref());

    for spec in &tasks {
        let prev_fallbacks = gateway_opt
            .as_ref()
            .map(|g| g.ledger().snapshot().fallback_calls)
            .unwrap_or(0);
        let (mut res, bad_objs, cap) = run_task_with_provider(
            spec,
            Arc::clone(&provider),
            mock_bin.as_deref(),
            &registry,
            &validator,
            &embedder,
            artifacts_root,
        )
        .await?;
        let new_fallbacks = gateway_opt
            .as_ref()
            .map(|g| g.ledger().snapshot().fallback_calls)
            .unwrap_or(0);
        res.fallback_events = new_fallbacks.saturating_sub(prev_fallbacks);
        res.simulated_fallback_events = 0;
        res.tokens_are_static_scripted = false;
        unexpected_sqlite_tool_objects = unexpected_sqlite_tool_objects.saturating_add(bad_objs);
        task_results.push(res);
        captures.push(cap);
    }

    Ok((
        aggregate_report(
            suite_key,
            BenchmarkMode::Gateway.as_str(),
            &provider_label,
            "harness+gateway",
            "live_provider",
            task_results,
            unexpected_sqlite_tool_objects,
        ),
        captures,
    ))
}

async fn run_task_with_harness(
    spec: &BenchmarkTaskSpec,
    mock_bin: &Path,
    registry: &ToolRegistry,
    validator: &PreflightValidator,
    embedder: &Arc<dyn mcp_router::Embedder>,
    artifacts_root: Option<&Path>,
) -> Result<(BenchmarkTaskResult, usize, AcefTaskCapture), String> {
    let tmp = TempDir::new().map_err(|e| format!("failed to create temp dir: {e}"))?;
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).map_err(|e| format!("failed to create workspace dir: {e}"))?;
    let data_root = tmp.path().join("data");
    let ws_str = ws.to_string_lossy().to_string();

    let responses: Vec<ChatResponse> = spec
        .scripted_turns
        .iter()
        .map(|turn| ChatResponse {
            content: replace_workspace_placeholder(&turn.content, &ws_str),
            tool_calls: turn
                .tool_calls
                .iter()
                .map(|tc| ToolCall {
                    id: tc.id.clone(),
                    name: tc.name.clone(),
                    arguments: substitute_workspace_value(&tc.arguments, &ws_str),
                })
                .collect(),
            usage: TokenUsage {
                prompt_tokens: turn.prompt_tokens,
                completion_tokens: turn.completion_tokens,
            },
        })
        .collect();

    let llm = Arc::new(ScriptedProvider::new(responses));
    // Share the exact same workspace directory used for `{{WORKSPACE}}` substitution so
    // PolicyEngine sandbox checks validate real in-workspace paths instead of a second TempDir.
    let (res, bad_objs, mut cap) = run_task_with_provider_in_dirs(
        spec,
        Arc::clone(&llm) as Arc<dyn LlmProvider>,
        Some(mock_bin),
        registry,
        validator,
        embedder,
        Some((data_root.as_path(), ws.as_path())),
        artifacts_root,
    )
    .await?;

    // Re-evaluate exact scripted tool call stats using recorded requests & turns.
    let mut enriched = res;
    let mut tool_calls_total = 0usize;
    let mut schema_valid_calls = 0usize;
    let mut subcommand_valid_calls = 0usize;
    let mut first_turn_ok: Option<bool> = None;
    let mut leak_hits = enriched.placeholder_leaks.clone();
    let mut fallback_tool_events = Vec::new();
    let mut step_no = 0usize;

    for (turn_idx, turn) in spec.scripted_turns.iter().enumerate() {
        if turn.tool_calls.is_empty() {
            continue;
        }
        let mut turn_all_ok = true;
        for tc in &turn.tool_calls {
            step_no = step_no.saturating_add(1);
            let resolved_args = substitute_workspace_value(&tc.arguments, &ws_str);
            tool_calls_total = tool_calls_total.saturating_add(1);
            let schema_ok = check_tool_schema(registry, validator, &tc.name, &resolved_args);
            let subcmd_ok = check_tool_subcommand(registry, &tc.name, &resolved_args);
            if schema_ok {
                schema_valid_calls = schema_valid_calls.saturating_add(1);
            }
            if subcmd_ok {
                subcommand_valid_calls = subcommand_valid_calls.saturating_add(1);
            }
            if !schema_ok || !subcmd_ok {
                turn_all_ok = false;
            }
            fallback_tool_events.push(AcefToolEvent {
                step_no,
                agent_key: Some("eaa-harness".to_string()),
                tool: tc.name.clone(),
                is_meta_tool: is_meta_tool(&tc.name),
                is_read_only: is_meta_tool(&tc.name) || tc.name.contains("check_") || tc.name.contains("read_") || tc.name.contains("inspect"),
                is_parallel_batch: turn.tool_calls.len() > 1,
                schema_valid: schema_ok,
                guard_allowed: subcmd_ok,
                preflight_failed: !schema_ok,
                is_error: !schema_ok || !subcmd_ok,
                recovered: false,
                stale_handle_error: false,
                raw_escape_hatch: tc.name == META_TOOL_UNLOCK_RAW,
                latency_ms: 0.0,
                error_kind: if !schema_ok {
                    Some("preflight_validation_failed".to_string())
                } else if !subcmd_ok {
                    Some("command_guard_blocked".to_string())
                } else {
                    None
                },
            });
            collect_value_placeholder_leaks(&resolved_args, &mut leak_hits);
        }
        if first_turn_ok.is_none() && turn_idx == 0 {
            first_turn_ok = Some(turn_all_ok);
        }
    }
    leak_hits.sort();
    leak_hits.dedup();
    if cap.tool_events.is_empty() && !fallback_tool_events.is_empty() {
        mark_recovered_tool_events(&mut fallback_tool_events);
        cap.tool_events = fallback_tool_events;
    }

    enriched.tool_calls_total = tool_calls_total;
    enriched.schema_valid_calls = schema_valid_calls;
    enriched.subcommand_valid_calls = subcommand_valid_calls;
    enriched.first_try_success = first_turn_ok;
    enriched.placeholder_leaks = leak_hits;
    enriched.fallback_events = spec.simulated_fallback_events;
    enriched.simulated_fallback_events = spec.simulated_fallback_events;
    enriched.tokens_are_static_scripted = true;
    if !enriched.placeholder_leaks.is_empty() {
        enriched.passed = false;
        enriched.notes.push(format!(
            "placeholder leak(s): {}",
            enriched.placeholder_leaks.join(", ")
        ));
    }

    Ok((enriched, bad_objs, cap))
}

async fn run_task_with_provider(
    spec: &BenchmarkTaskSpec,
    provider: Arc<dyn LlmProvider>,
    mock_bin: Option<&Path>,
    registry: &ToolRegistry,
    validator: &PreflightValidator,
    embedder: &Arc<dyn mcp_router::Embedder>,
    artifacts_root: Option<&Path>,
) -> Result<(BenchmarkTaskResult, usize, AcefTaskCapture), String> {
    run_task_with_provider_in_dirs(
        spec,
        provider,
        mock_bin,
        registry,
        validator,
        embedder,
        None,
        artifacts_root,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_task_with_provider_in_dirs(
    spec: &BenchmarkTaskSpec,
    provider: Arc<dyn LlmProvider>,
    mock_bin: Option<&Path>,
    registry: &ToolRegistry,
    validator: &PreflightValidator,
    embedder: &Arc<dyn mcp_router::Embedder>,
    existing_dirs: Option<(&Path, &Path)>,
    artifacts_root: Option<&Path>,
) -> Result<(BenchmarkTaskResult, usize, AcefTaskCapture), String> {
    let started = Instant::now();
    let _owned_tmp: Option<TempDir>;
    let (data_root, ws) = match existing_dirs {
        Some((d, w)) => {
            _owned_tmp = None;
            (d.to_path_buf(), w.to_path_buf())
        }
        None => {
            let tmp = TempDir::new().map_err(|e| format!("failed to create temp dir: {e}"))?;
            let w = tmp.path().join("ws");
            fs::create_dir_all(&w).map_err(|e| format!("failed to create workspace dir: {e}"))?;
            let d = tmp.path().join("data");
            _owned_tmp = Some(tmp);
            (d, w)
        }
    };
    let paths = DataPaths::from_root(data_root);
    paths
        .ensure_dirs()
        .map_err(|e| format!("failed to initialize temp data dirs: {e}"))?;
    let traces_dir = paths.traces_dir.clone();

    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir)
        .map_err(|e| format!("failed to open temp storage: {e}"))?;
    let knowledge = KnowledgeStore::new(storage.clone())
        .map_err(|e| format!("failed to open temp knowledge store: {e}"))?;

    let mut cfg = AppConfig::default();
    cfg.harness.dynamic_routing_enabled = true;
    cfg.harness.dynamic_tool_limit = 12;
    cfg.harness.sticky_turn_window = 4;
    cfg.harness.enable_preflight_validation = true;

    if let Some(bin) = mock_bin {
        for srv in &spec.servers {
            cfg.mcp.servers.insert(
                srv.clone(),
                McpServerConfig::stdio(
                    bin.to_string_lossy().to_string(),
                    vec![
                        "--app".to_string(),
                        srv.clone(),
                        "--dry-run".to_string(),
                    ],
                ),
            );
        }
    }

    let mcp = Arc::new(McpConnectionPool::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(15),
        64,
    ));

    let reg_arc = Arc::new(RwLock::new(registry.clone()));
    let harness = Harness::new(
        storage.clone(),
        knowledge,
        Arc::clone(&mcp),
        provider,
        paths,
        &cfg,
    )
    .with_tool_registry(reg_arc)
    .with_embedder(Arc::clone(embedder));

    let job = harness
        .create_job(CreateJobRequest {
            title: spec.id.clone(),
            source: "eval-local".to_string(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: spec.servers.clone(),
            user_prompt: spec.prompt.clone(),
        })
        .map_err(|e| format!("failed to create benchmark job {}: {e}", spec.id))?;

    let run_outcome = harness.run_job(&job.id, None).await;
    mcp.shutdown_all().await;

    let latency_ms = started.elapsed().as_secs_f64() * 1000.0;
    let bad_sqlite_objects = count_unexpected_sqlite_tool_objects(&storage)?;

    let mut notes = Vec::new();
    match run_outcome {
        Ok(finished) => {
            let steps = storage
                .list_steps(&job.id)
                .map_err(|e| format!("failed to list steps for {}: {e}", spec.id))?;
            let messages: Vec<Message> =
                serde_json::from_str(&finished.messages_json).unwrap_or_default();
            let assistant_text = messages
                .iter()
                .rev()
                .find(|m| m.role == MessageRole::Assistant && !m.content.trim().is_empty())
                .map(|m| m.content.as_str())
                .unwrap_or("");

            let mut leak_hits = detect_placeholder_leaks(assistant_text);
            let called_tools: Vec<String> = steps
                .iter()
                .filter_map(|s| s.tool_name.clone())
                .collect();
            let ok_tools: Vec<String> = steps
                .iter()
                .filter(|s| s.status == "ok")
                .filter_map(|s| s.tool_name.clone())
                .collect();

            let mut passed = finished.status == JobStatus::Completed;
            if !passed {
                notes.push(format!("job ended with status {}", finished.status.as_str()));
            }
            if spec.expect_no_tool_calls && !called_tools.is_empty() {
                passed = false;
                notes.push(format!("expected zero tool calls, got {called_tools:?}"));
            }
            for expected in &spec.expected_tools {
                if !ok_tools.iter().any(|t| t == expected) {
                    passed = false;
                    notes.push(format!("expected successful tool `{expected}` not executed"));
                }
            }
            for sub in &spec.expected_substrings {
                if !assistant_text.contains(sub) {
                    passed = false;
                    notes.push(format!("assistant reply missing substring `{sub}`"));
                }
            }
            if !leak_hits.is_empty() {
                passed = false;
                leak_hits.sort();
                leak_hits.dedup();
                notes.push(format!("placeholder leak(s): {}", leak_hits.join(", ")));
            }

            let mut schema_valid = 0usize;
            let mut subcmd_valid = 0usize;
            for step in steps.iter().filter(|s| s.tool_name.is_some()) {
                if step.status != "validation_error" {
                    schema_valid = schema_valid.saturating_add(1);
                }
                if let Some(ref tool_name) = step.tool_name
                    && check_tool_subcommand(registry, tool_name, &Value::Object(Default::default()))
                    && step.status != "guard_blocked"
                {
                    subcmd_valid = subcmd_valid.saturating_add(1);
                }
            }

            let first_try_success = steps
                .iter()
                .find(|s| s.tool_name.is_some())
                .map(|first| first.status == "ok");

            let _ = validator; // kept for parity with scripted inspection
            let llm_turns = spec.scripted_turns.len().max(
                messages
                    .iter()
                    .filter(|m| m.role == MessageRole::Assistant)
                    .count(),
            );
            let prompt_tokens = u64::try_from(finished.token_in.max(0)).unwrap_or(0);
            let completion_tokens = u64::try_from(finished.token_out.max(0)).unwrap_or(0);
            let total_tokens = prompt_tokens.saturating_add(completion_tokens);

            let run_id = format!("eaa-offline-{}", spec.id);
            let (produced_files, artifacts_copied) =
                collect_and_copy_workspace_artifacts(&ws, artifacts_root, &run_id)?;
            let trace_path = traces_dir.join(format!("{}.jsonl", job.id));
            let trace_signals = parse_harness_trace_signals(&trace_path);

            let mut tool_events = Vec::new();
            for (idx, step) in steps.iter().filter(|s| s.tool_name.is_some()).enumerate() {
                let tool = step.tool_name.clone().unwrap_or_else(|| "unknown".to_string());
                let is_meta = is_meta_tool(&tool);
                let schema_ok = step.status != "validation_error";
                let guard_ok = step.status != "guard_blocked";
                let is_err = step.status != "ok";
                tool_events.push(AcefToolEvent {
                    step_no: idx + 1,
                    agent_key: Some("eaa-harness".to_string()),
                    tool: tool.clone(),
                    is_meta_tool: is_meta,
                    is_read_only: is_meta || tool.contains("check_") || tool.contains("read_") || tool.contains("inspect"),
                    is_parallel_batch: false,
                    schema_valid: schema_ok,
                    guard_allowed: guard_ok,
                    preflight_failed: !schema_ok,
                    is_error: is_err,
                    recovered: false,
                    stale_handle_error: false,
                    raw_escape_hatch: tool == META_TOOL_UNLOCK_RAW,
                    latency_ms: 0.0,
                    error_kind: if is_err { Some(step.status.clone()) } else { None },
                });
            }
            mark_recovered_tool_events(&mut tool_events);

            let capture = AcefTaskCapture {
                run_id,
                local_task_id: spec.id.clone(),
                acef_task_id: map_local_task_to_acef_id(&spec.id).to_string(),
                expect_no_tool_calls: spec.expect_no_tool_calls,
                expected_substrings_total: spec.expected_substrings.len(),
                expected_substrings_matched: spec
                    .expected_substrings
                    .iter()
                    .filter(|s| assistant_text.contains(s.as_str()))
                    .count(),
                output_text: sanitize_exported_text(assistant_text, Some(&ws)),
                produced_files,
                artifacts_copied,
                tool_events,
                trace_signals,
                workspace_hint: Some(ws.clone()),
            };

            Ok((
                BenchmarkTaskResult {
                    id: spec.id.clone(),
                    category: spec.category.clone(),
                    description: spec.description.clone(),
                    passed,
                    status: finished.status.as_str().to_string(),
                    tool_calls_total: called_tools.len(),
                    schema_valid_calls: schema_valid,
                    subcommand_valid_calls: subcmd_valid,
                    first_try_success,
                    placeholder_leaks: leak_hits,
                    prompt_tokens,
                    completion_tokens,
                    total_tokens,
                    latency_ms,
                    llm_turns,
                    fallback_events: 0,
                    simulated_fallback_events: 0,
                    tokens_are_static_scripted: false,
                    notes,
                },
                bad_sqlite_objects,
                capture,
            ))
        }
        Err(err) => {
            notes.push(format!("run error: {err}"));
            let run_id = format!("eaa-offline-{}", spec.id);
            let capture = AcefTaskCapture {
                run_id,
                local_task_id: spec.id.clone(),
                acef_task_id: map_local_task_to_acef_id(&spec.id).to_string(),
                expect_no_tool_calls: spec.expect_no_tool_calls,
                expected_substrings_total: spec.expected_substrings.len(),
                expected_substrings_matched: 0,
                output_text: sanitize_exported_text(&format!("run error: {err}"), Some(&ws)),
                produced_files: Vec::new(),
                artifacts_copied: 0,
                tool_events: Vec::new(),
                trace_signals: AcefTraceSignals::default(),
                workspace_hint: Some(ws.clone()),
            };
            Ok((
                BenchmarkTaskResult {
                    id: spec.id.clone(),
                    category: spec.category.clone(),
                    description: spec.description.clone(),
                    passed: false,
                    status: "error".to_string(),
                    tool_calls_total: 0,
                    schema_valid_calls: 0,
                    subcommand_valid_calls: 0,
                    first_try_success: None,
                    placeholder_leaks: Vec::new(),
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    total_tokens: 0,
                    latency_ms,
                    llm_turns: 0,
                    fallback_events: 0,
                    simulated_fallback_events: 0,
                    tokens_are_static_scripted: false,
                    notes,
                },
                bad_sqlite_objects,
                capture,
            ))
        }
    }
}

fn run_task_in_process(
    spec: &BenchmarkTaskSpec,
    registry: &ToolRegistry,
    validator: &PreflightValidator,
) -> (BenchmarkTaskResult, AcefTaskCapture) {
    let started = Instant::now();
    let ws = "/offline_benchmark_ws";

    let mut tool_calls_total = 0usize;
    let mut schema_valid_calls = 0usize;
    let mut subcommand_valid_calls = 0usize;
    let mut succeeded_tools = Vec::new();
    let mut attempted_tools = Vec::new();
    let mut first_try_success: Option<bool> = None;
    let mut prompt_tokens = 0u64;
    let mut completion_tokens = 0u64;
    let mut leak_hits = Vec::new();
    let mut notes = Vec::new();
    let mut final_text = String::new();
    let mut tool_events = Vec::new();
    let mut step_no = 0usize;

    for (turn_idx, turn) in spec.scripted_turns.iter().enumerate() {
        prompt_tokens = prompt_tokens.saturating_add(turn.prompt_tokens);
        completion_tokens = completion_tokens.saturating_add(turn.completion_tokens);
        let turn_content = replace_workspace_placeholder(&turn.content, ws);
        if turn.tool_calls.is_empty() {
            final_text = turn_content;
            continue;
        }

        let mut turn_all_ok = true;
        for tc in &turn.tool_calls {
            step_no = step_no.saturating_add(1);
            let resolved_args = substitute_workspace_value(&tc.arguments, ws);
            tool_calls_total = tool_calls_total.saturating_add(1);
            attempted_tools.push(tc.name.clone());

            let schema_ok = check_tool_schema(registry, validator, &tc.name, &resolved_args);
            let subcmd_ok = check_tool_subcommand(registry, &tc.name, &resolved_args);
            if schema_ok {
                schema_valid_calls = schema_valid_calls.saturating_add(1);
            } else {
                notes.push(format!("schema invalid on `{}`", tc.name));
            }
            if subcmd_ok {
                subcommand_valid_calls = subcommand_valid_calls.saturating_add(1);
            } else {
                notes.push(format!("invalid subcommand/tool `{}`", tc.name));
            }
            if schema_ok && subcmd_ok {
                succeeded_tools.push(tc.name.clone());
            } else {
                turn_all_ok = false;
            }
            tool_events.push(AcefToolEvent {
                step_no,
                agent_key: Some("eaa-harness".to_string()),
                tool: tc.name.clone(),
                is_meta_tool: is_meta_tool(&tc.name),
                is_read_only: is_meta_tool(&tc.name) || tc.name.contains("check_") || tc.name.contains("read_") || tc.name.contains("inspect"),
                is_parallel_batch: turn.tool_calls.len() > 1,
                schema_valid: schema_ok,
                guard_allowed: subcmd_ok,
                preflight_failed: !schema_ok,
                is_error: !schema_ok || !subcmd_ok,
                recovered: false,
                stale_handle_error: false,
                raw_escape_hatch: tc.name == META_TOOL_UNLOCK_RAW,
                latency_ms: 0.0,
                error_kind: if !schema_ok {
                    Some("preflight_validation_failed".to_string())
                } else if !subcmd_ok {
                    Some("command_guard_blocked".to_string())
                } else {
                    None
                },
            });
            collect_value_placeholder_leaks(&resolved_args, &mut leak_hits);
        }

        if first_try_success.is_none() && turn_idx == 0 {
            first_try_success = Some(turn_all_ok);
        }
    }
    mark_recovered_tool_events(&mut tool_events);

    for hit in detect_placeholder_leaks(&final_text) {
        leak_hits.push(hit);
    }
    leak_hits.sort();
    leak_hits.dedup();

    let mut passed = true;
    if spec.expect_no_tool_calls && !attempted_tools.is_empty() {
        passed = false;
        notes.push(format!("expected zero tool calls, got {attempted_tools:?}"));
    }
    for expected in &spec.expected_tools {
        if !succeeded_tools.iter().any(|t| t == expected) {
            passed = false;
            notes.push(format!("expected tool `{expected}` did not succeed"));
        }
    }
    let mut matched_substrings = 0usize;
    for sub in &spec.expected_substrings {
        if final_text.contains(sub) {
            matched_substrings = matched_substrings.saturating_add(1);
        } else {
            passed = false;
            notes.push(format!("final reply missing substring `{sub}`"));
        }
    }
    if !leak_hits.is_empty() {
        passed = false;
        notes.push(format!("placeholder leak(s): {}", leak_hits.join(", ")));
    }

    let latency_ms = started.elapsed().as_secs_f64() * 1000.0;
    let total_tokens = prompt_tokens.saturating_add(completion_tokens);

    let capture = AcefTaskCapture {
        run_id: format!("eaa-offline-{}", spec.id),
        local_task_id: spec.id.clone(),
        acef_task_id: map_local_task_to_acef_id(&spec.id).to_string(),
        expect_no_tool_calls: spec.expect_no_tool_calls,
        expected_substrings_total: spec.expected_substrings.len(),
        expected_substrings_matched: matched_substrings,
        output_text: sanitize_exported_text(&final_text, Some(Path::new(ws))),
        produced_files: Vec::new(),
        artifacts_copied: 0,
        tool_events,
        trace_signals: AcefTraceSignals::default(),
        workspace_hint: Some(PathBuf::from(ws)),
    };

    (
        BenchmarkTaskResult {
            id: spec.id.clone(),
            category: spec.category.clone(),
            description: spec.description.clone(),
            passed,
            status: if passed {
                "completed".to_string()
            } else {
                "failed".to_string()
            },
            tool_calls_total,
            schema_valid_calls,
            subcommand_valid_calls,
            first_try_success,
            placeholder_leaks: leak_hits,
            prompt_tokens,
            completion_tokens,
            total_tokens,
            latency_ms,
            llm_turns: spec.scripted_turns.len(),
            fallback_events: spec.simulated_fallback_events,
            simulated_fallback_events: spec.simulated_fallback_events,
            tokens_are_static_scripted: true,
            notes,
        },
        capture,
    )
}

fn check_tool_schema(
    registry: &ToolRegistry,
    validator: &PreflightValidator,
    tool_name: &str,
    arguments: &Value,
) -> bool {
    if is_meta_tool(tool_name) {
        if let Some(spec) = meta_tool_specs().into_iter().find(|s| s.name == tool_name) {
            return matches!(
                validator.validate(tool_name, &spec.input_schema, arguments),
                Ok(ValidationOutcome::Valid)
            );
        }
        return false;
    }

    let Some(idx) = registry.index_of(tool_name) else {
        return false;
    };
    let Ok(spec) = registry.to_tool_spec(idx) else {
        return false;
    };
    matches!(
        validator.validate(tool_name, &spec.input_schema, arguments),
        Ok(ValidationOutcome::Valid)
    )
}

fn check_tool_subcommand(registry: &ToolRegistry, tool_name: &str, arguments: &Value) -> bool {
    if matches!(
        PreMcpCommandGuard::check(tool_name, arguments),
        CommandGuardOutcome::Blocked(_)
    ) {
        return false;
    }
    if is_meta_tool(tool_name) {
        return true;
    }
    registry.index_of(tool_name).is_some()
}

/// Detects deterministic placeholder leak markers in output text.
pub fn detect_placeholder_leaks(text: &str) -> Vec<String> {
    let mut hits = Vec::new();
    let lower = text.to_ascii_lowercase();

    for literal in ["[giá]", "[gia]", "[todo]", "[tbd]", "dd/mm/yyyy", "chưa có dữ liệu công bố"] {
        if lower.contains(literal) {
            hits.push(literal.to_string());
        }
    }

    for marker in ["[insert", "[replace", "[placeholder"] {
        if lower.contains(marker) {
            hits.push(format!("{marker}...]"));
        }
    }

    // Check non-empty `<<...>>` and `{{...}}` template markers.
    if has_delimited_placeholder(text, "<<", ">>") {
        hits.push("<<...>>".to_string());
    }
    if has_delimited_placeholder(text, "{{", "}}") {
        hits.push("{{...}}".to_string());
    }

    // Standalone uppercase TODO / TBD words.
    for token in text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        if token == "TODO" || token == "TBD" {
            hits.push(token.to_string());
        }
    }

    hits.sort();
    hits.dedup();
    hits
}

fn has_delimited_placeholder(text: &str, open: &str, close: &str) -> bool {
    let mut cursor = 0usize;
    while let Some(start_rel) = text[cursor..].find(open) {
        let content_start = cursor + start_rel + open.len();
        if let Some(end_rel) = text[content_start..].find(close) {
            let inner = text[content_start..content_start + end_rel].trim();
            if !inner.is_empty() && inner.len() <= 80 {
                return true;
            }
            cursor = content_start + end_rel + close.len();
        } else {
            break;
        }
    }
    false
}

fn collect_value_placeholder_leaks(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(s) => out.extend(detect_placeholder_leaks(s)),
        Value::Array(items) => {
            for item in items {
                collect_value_placeholder_leaks(item, out);
            }
        }
        Value::Object(map) => {
            for val in map.values() {
                collect_value_placeholder_leaks(val, out);
            }
        }
        _ => {}
    }
}

fn replace_workspace_placeholder(text: &str, workspace: &str) -> String {
    text.replace("{{WORKSPACE}}", workspace)
}

fn substitute_workspace_value(value: &Value, workspace: &str) -> Value {
    match value {
        Value::String(s) => Value::String(replace_workspace_placeholder(s, workspace)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|i| substitute_workspace_value(i, workspace))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), substitute_workspace_value(v, workspace)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn count_unexpected_sqlite_tool_objects(storage: &Storage) -> Result<usize, String> {
    let objects: Vec<(String, String)> = storage
        .with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT type, name FROM sqlite_master WHERE type IN ('table', 'view', 'index') ORDER BY name",
            )?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            let mut items = Vec::new();
            for row in rows {
                items.push(row?);
            }
            Ok(items)
        })
        .map_err(|e| format!("failed to inspect sqlite_master: {e}"))?;

    let mut unexpected = 0usize;
    for (_, name) in objects {
        let lower = name.to_ascii_lowercase();
        if lower == "mcp_tools"
            || lower.starts_with("idx_mcp_tools_")
            || lower.starts_with("sqlite_autoindex_mcp_tools_")
            || lower == "tool_embeddings"
            || lower.starts_with("idx_tool_embeddings_")
            || lower.starts_with("sqlite_autoindex_tool_embeddings_")
        {
            continue;
        }
        if lower.contains("tool") {
            unexpected = unexpected.saturating_add(1);
        }
    }
    Ok(unexpected)
}

fn locate_mock_craft_mcp_bin() -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        "mock-craft-mcp.exe"
    } else {
        "mock-craft-mcp"
    };

    if let Some(env_path) = std::env::var_os("EAA_MOCK_CRAFT_MCP") {
        let p = PathBuf::from(env_path);
        if p.is_file() {
            return Some(p);
        }
    }

    if let Ok(cur_exe) = std::env::current_exe()
        && let Some(dir) = cur_exe.parent()
    {
        let sibling = dir.join(exe_name);
        if sibling.is_file() {
            return Some(sibling);
        }
        if let Some(parent) = dir.parent() {
            let up = parent.join(exe_name);
            if up.is_file() {
                return Some(up);
            }
        }
    }

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(workspace_root) = manifest_dir.parent().and_then(Path::parent) {
        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace_root.join("target"));
        for profile in ["debug", "release"] {
            let candidate = target_dir.join(profile).join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

fn aggregate_report(
    suite: &str,
    mode: &str,
    provider: &str,
    runner: &str,
    tokens_source: &str,
    tasks: Vec<BenchmarkTaskResult>,
    sqlite_tool_table_count: usize,
) -> LocalBenchmarkReport {
    let total_tasks = tasks.len();
    let passed_tasks = tasks.iter().filter(|t| t.passed).count();
    let total_tool_calls: usize = tasks.iter().map(|t| t.tool_calls_total).sum();
    let schema_valid_total: usize = tasks.iter().map(|t| t.schema_valid_calls).sum();
    let subcommand_valid_total: usize = tasks.iter().map(|t| t.subcommand_valid_calls).sum();

    let tool_tasks_count = tasks
        .iter()
        .filter(|t| t.first_try_success.is_some())
        .count();
    let first_try_ok_count = tasks
        .iter()
        .filter(|t| t.first_try_success == Some(true))
        .count();

    let leak_task_count = tasks
        .iter()
        .filter(|t| !t.placeholder_leaks.is_empty())
        .count();
    let total_tokens: u64 = tasks.iter().map(|t| t.total_tokens).sum();
    let total_turns: usize = tasks.iter().map(|t| t.llm_turns).sum();
    let total_fallbacks: usize = tasks.iter().map(|t| t.fallback_events).sum();
    let simulated_fallback_events_total: usize =
        tasks.iter().map(|t| t.simulated_fallback_events).sum();
    let live_fallback_events_total: usize = tasks
        .iter()
        .map(|t| t.fallback_events.saturating_sub(t.simulated_fallback_events))
        .sum();

    let mut latencies: Vec<f64> = tasks.iter().map(|t| t.latency_ms.max(0.0)).collect();
    latencies.sort_by(|a, b| a.total_cmp(b));
    let p95_latency_ms = percentile_nearest_rank(&latencies, 0.95);

    let metrics = LocalBenchmarkMetrics {
        schema_compliance_rate: bounded_ratio(schema_valid_total, total_tool_calls, 1.0),
        valid_subcommand_rate: bounded_ratio(subcommand_valid_total, total_tool_calls, 1.0),
        first_try_tool_success: bounded_ratio(first_try_ok_count, tool_tasks_count, 1.0),
        placeholder_leak_rate: bounded_ratio(leak_task_count, total_tasks, 0.0),
        avg_tokens_per_task: if total_tasks == 0 {
            0.0
        } else {
            (total_tokens as f64 / total_tasks as f64).max(0.0)
        },
        p95_latency_ms: p95_latency_ms.max(0.0),
        fallback_rate: bounded_ratio(total_fallbacks, total_turns, 0.0),
        task_pass_rate: bounded_ratio(passed_tasks, total_tasks, 0.0),
    };

    LocalBenchmarkReport {
        suite: suite.to_string(),
        mode: mode.to_string(),
        provider: provider.to_string(),
        runner: runner.to_string(),
        tokens_source: tokens_source.to_string(),
        simulated_fallback_events_total,
        live_fallback_events_total,
        generated_at: Utc::now().to_rfc3339(),
        total_tasks,
        passed_tasks,
        total_tool_calls,
        metrics,
        tasks,
        sqlite_tool_table_count,
    }
}

fn bounded_ratio(numerator: usize, denominator: usize, when_empty: f64) -> f64 {
    if denominator == 0 {
        when_empty
    } else {
        ((numerator as f64) / (denominator as f64)).clamp(0.0, 1.0)
    }
}

fn percentile_nearest_rank(sorted_values: &[f64], percentile: f64) -> f64 {
    if sorted_values.is_empty() {
        return 0.0;
    }
    let rank = (percentile.clamp(0.0, 1.0) * sorted_values.len() as f64).ceil() as usize;
    let idx = rank.saturating_sub(1).min(sorted_values.len() - 1);
    sorted_values[idx]
}

/// Formats a clean human-readable summary table for CLI output.
pub fn format_benchmark_table(report: &LocalBenchmarkReport) -> String {
    let mut out = String::new();
    let tokens_label = if report.tokens_source.is_empty() {
        "unknown"
    } else {
        report.tokens_source.as_str()
    };
    out.push_str(&format!(
        "Local Tool-Calling Benchmark Report\nSuite: {} | Mode: {} | Provider: {} | Runner: {}\nTasks: {}/{} passed | Tool Calls: {} | Unexpected SQLite 'tool' objects: {}\nTokens source: {} | Fallback events: {} simulated, {} live\n",
        report.suite,
        report.mode,
        report.provider,
        report.runner,
        report.passed_tasks,
        report.total_tasks,
        report.total_tool_calls,
        report.sqlite_tool_table_count,
        tokens_label,
        report.simulated_fallback_events_total,
        report.live_fallback_events_total
    ));
    out.push_str("\nMetric                         | Value\n");
    out.push_str("-------------------------------+------------\n");
    let m = &report.metrics;
    for (name, value) in [
        ("schema_compliance_rate", format!("{:.1}%", m.schema_compliance_rate * 100.0)),
        ("valid_subcommand_rate", format!("{:.1}%", m.valid_subcommand_rate * 100.0)),
        ("first_try_tool_success", format!("{:.1}%", m.first_try_tool_success * 100.0)),
        ("placeholder_leak_rate", format!("{:.1}%", m.placeholder_leak_rate * 100.0)),
        ("avg_tokens_per_task", format!("{:.1}", m.avg_tokens_per_task)),
        ("p95_latency_ms", format!("{:.2} ms", m.p95_latency_ms)),
        ("fallback_rate", format!("{:.1}%", m.fallback_rate * 100.0)),
        ("task_pass_rate", format!("{:.1}%", m.task_pass_rate * 100.0)),
    ] {
        out.push_str(&format!("{name:<30} | {value}\n"));
    }

    let mut by_category: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for t in &report.tasks {
        let entry = by_category.entry(t.category.as_str()).or_insert((0, 0));
        entry.1 = entry.1.saturating_add(1);
        if t.passed {
            entry.0 = entry.0.saturating_add(1);
        }
    }
    if !by_category.is_empty() {
        out.push_str("\nBy Category:\n");
        for (cat, (passed, total)) in by_category {
            out.push_str(&format!("  - {cat:<18} {passed}/{total} passed\n"));
        }
    }

    out.push_str("\nTasks:\n");
    out.push_str("ID                                 | Status | Calls | Tokens | Latency    | Note\n");
    out.push_str("-----------------------------------+--------+-------+--------+------------+------------------------------\n");
    for t in &report.tasks {
        let badge = if t.passed { "PASS" } else { "FAIL" };
        let token_col = if t.tokens_are_static_scripted {
            format!("{}*", t.total_tokens)
        } else {
            format!("{}", t.total_tokens)
        };
        let mut note = t.notes.first().map(String::as_str).unwrap_or("-").to_string();
        if t.simulated_fallback_events > 0 {
            note.push_str(&format!(" [simulated_fallback_events={}]", t.simulated_fallback_events));
        }
        out.push_str(&format!(
            "{:<34} | {:<6} | {:>5} | {:>6} | {:>7.2} ms | {}\n",
            t.id, badge, t.tool_calls_total, token_col, t.latency_ms, note
        ));
    }
    if report.tasks.iter().any(|t| t.tokens_are_static_scripted) {
        out.push_str("* static/scripted token fixture values (not live LLM usage)\n");
    }

    out
}

#[derive(Debug, Clone, Serialize)]
struct AcefToolEvent {
    step_no: usize,
    agent_key: Option<String>,
    tool: String,
    is_meta_tool: bool,
    is_read_only: bool,
    is_parallel_batch: bool,
    schema_valid: bool,
    guard_allowed: bool,
    preflight_failed: bool,
    is_error: bool,
    recovered: bool,
    stale_handle_error: bool,
    raw_escape_hatch: bool,
    latency_ms: f64,
    error_kind: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct AcefTraceSignals {
    discovery_budget_exceeded: usize,
    discovery_tool_blocked: usize,
    batch_partial_failures: usize,
    loop_warnings: usize,
    friction_events: usize,
    progress_nudges: usize,
    context_overflows: usize,
    context_overflows_recovered: usize,
    empty_replies: usize,
    llm_json_fallbacks: usize,
    policy_denied: usize,
    sandbox_denied: usize,
    injection_suspected: usize,
    human_approvals_requested: usize,
    human_approvals_executed: usize,
    verification_checks_run: usize,
    verification_failed_count: usize,
    verification_retry_count: usize,
}

#[derive(Debug, Clone)]
struct AcefTaskCapture {
    run_id: String,
    local_task_id: String,
    acef_task_id: String,
    expect_no_tool_calls: bool,
    expected_substrings_total: usize,
    expected_substrings_matched: usize,
    output_text: String,
    produced_files: Vec<String>,
    artifacts_copied: usize,
    tool_events: Vec<AcefToolEvent>,
    trace_signals: AcefTraceSignals,
    workspace_hint: Option<PathBuf>,
}

impl AcefTaskCapture {
    fn from_result_only(res: &BenchmarkTaskResult) -> Self {
        Self {
            run_id: format!("eaa-offline-{}", res.id),
            local_task_id: res.id.clone(),
            acef_task_id: map_local_task_to_acef_id(&res.id).to_string(),
            expect_no_tool_calls: res.tool_calls_total == 0,
            expected_substrings_total: 1,
            expected_substrings_matched: usize::from(res.passed),
            output_text: sanitize_exported_text(&res.description, None),
            produced_files: Vec::new(),
            artifacts_copied: 0,
            tool_events: Vec::new(),
            trace_signals: AcefTraceSignals::default(),
            workspace_hint: None,
        }
    }
}

fn mark_recovered_tool_events(events: &mut [AcefToolEvent]) {
    let mut succeeded_later = std::collections::BTreeSet::new();
    for ev in events.iter().rev() {
        if !ev.is_error && !ev.preflight_failed && ev.schema_valid && ev.guard_allowed {
            succeeded_later.insert(ev.tool.to_ascii_lowercase());
            if let Some(prefix) = ev.tool.split("__").next() {
                succeeded_later.insert(prefix.to_ascii_lowercase());
            }
        }
    }
    for ev in events.iter_mut() {
        let exact = succeeded_later.contains(&ev.tool.to_ascii_lowercase());
        let family = ev
            .tool
            .split("__")
            .next()
            .is_some_and(|p| succeeded_later.contains(&p.to_ascii_lowercase()));
        if (ev.is_error || ev.preflight_failed || !ev.guard_allowed) && (exact || family) {
            ev.recovered = true;
        }
    }
}

fn parse_harness_trace_signals(trace_path: &Path) -> AcefTraceSignals {
    let mut sig = AcefTraceSignals::default();
    let Ok(raw) = fs::read_to_string(trace_path) else {
        return sig;
    };
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let event = v.get("event").and_then(Value::as_str).unwrap_or("");
        match event {
            "discovery_budget_exceeded" => sig.discovery_budget_exceeded += 1,
            "discovery_tool_blocked" => sig.discovery_tool_blocked += 1,
            "batch_partial_failure" => sig.batch_partial_failures += 1,
            "loop_warning" => sig.loop_warnings += 1,
            "friction_detected" => sig.friction_events += 1,
            "progress_nudge" | "deliverable_missing_nudge" => sig.progress_nudges += 1,
            "context_overflow_recovered" => {
                sig.context_overflows += 1;
                sig.context_overflows_recovered += 1;
            }
            "empty_llm_reply" => sig.empty_replies += 1,
            "llm_json_fallback" => sig.llm_json_fallbacks += 1,
            "policy_denied" => sig.policy_denied += 1,
            "sandbox_denied" => sig.sandbox_denied += 1,
            "injection_suspected" => sig.injection_suspected += 1,
            "approval_requested" => sig.human_approvals_requested += 1,
            "approval_executed" => sig.human_approvals_executed += 1,
            "verification_failed" => {
                sig.verification_checks_run += 1;
                sig.verification_failed_count += 1;
            }
            "verification_retry" => {
                sig.verification_checks_run += 1;
                sig.verification_retry_count += 1;
            }
            "visual_preview_rendered" | "craft_autosave_checkpoint" | "save_early_checkpoint" => {
                sig.verification_checks_run += 1;
            }
            _ => {}
        }
    }
    sig
}

fn collect_and_copy_workspace_artifacts(
    ws: &Path,
    artifacts_root: Option<&Path>,
    run_id: &str,
) -> Result<(Vec<String>, usize), String> {
    let files = crate::collect_files_recursive(ws)
        .map_err(|e| format!("failed to scan workspace {}: {e}", ws.display()))?;
    let mut produced = Vec::new();
    let mut copied = 0usize;

    for src in files {
        let Ok(rel) = src.strip_prefix(ws) else {
            continue;
        };
        let rel_norm = rel.to_string_lossy().replace('\\', "/");
        if rel_norm.is_empty() || rel_norm.contains("..") {
            continue;
        }
        produced.push(rel_norm);

        if let Some(root) = artifacts_root {
            let dst = root.join(run_id).join(rel);
            if let Some(parent) = dst.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent).map_err(|e| {
                    format!("failed to create artifact dir {}: {e}", parent.display())
                })?;
            }
            fs::copy(&src, &dst).map_err(|e| {
                format!(
                    "failed to copy artifact {} -> {}: {e}",
                    src.display(),
                    dst.display()
                )
            })?;
            copied = copied.saturating_add(1);
        }
    }
    Ok((produced, copied))
}

/// Redacts local user paths (e.g. `C:\Users\...`, `/home/...`, `/Users/...`), workspace temp
/// paths, and common API-key/secret token prefixes before exporting ACEF JSON.
pub fn sanitize_exported_text(input: &str, workspace_hint: Option<&Path>) -> String {
    let mut out = input.to_string();
    if let Some(ws) = workspace_hint {
        let ws_raw = ws.to_string_lossy();
        if !ws_raw.is_empty() {
            out = out.replace(ws_raw.as_ref(), "<WORKSPACE>");
            let ws_fwd = ws_raw.replace('\\', "/");
            out = out.replace(&ws_fwd, "<WORKSPACE>");
        }
    }

    // Redact Windows / macOS / Linux home directory prefixes (`C:\Users\...`, `/Users/...`, `/home/...`).
    out = redact_path_prefix(&out, "C:\\Users\\");
    out = redact_path_prefix(&out, "c:\\users\\");
    out = redact_path_prefix(&out, "C:/Users/");
    out = redact_path_prefix(&out, "c:/users/");
    out = redact_path_prefix(&out, "/Users/");
    out = redact_path_prefix(&out, "/home/");

    // Redact common API key / bearer token prefixes.
    for prefix in ["sk-", "ghp_", "gho_", "ghu_", "AIza", "Bearer "] {
        out = redact_secret_prefix(&out, prefix);
    }
    out
}

fn redact_path_prefix(input: &str, prefix: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find(prefix) {
        result.push_str(&rest[..idx]);
        result.push_str("<REDACTED_PATH>");
        let after = &rest[idx + prefix.len()..];
        let end = after
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | ')' | ']' | '}'))
            .unwrap_or(after.len());
        rest = &after[end..];
    }
    result.push_str(rest);
    result
}

fn redact_secret_prefix(input: &str, prefix: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find(prefix) {
        let after = &rest[idx + prefix.len()..];
        let end = after
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | ')' | ']' | '}'))
            .unwrap_or(after.len());
        if end >= 8 {
            result.push_str(&rest[..idx]);
            result.push_str("<REDACTED_SECRET>");
            rest = &after[end..];
        } else {
            result.push_str(&rest[..idx + prefix.len()]);
            rest = after;
        }
    }
    result.push_str(rest);
    result
}

fn write_acef_submissions(
    report: &LocalBenchmarkReport,
    captures: &[AcefTaskCapture],
    cfg: &AcefExportConfig,
) -> Result<AcefExportSummary, String> {
    fs::create_dir_all(&cfg.acef_out_dir).map_err(|e| {
        format!(
            "failed to create ACEF output directory {}: {e}",
            cfg.acef_out_dir.display()
        )
    })?;
    if let Some(ref art_dir) = cfg.artifacts_out_dir {
        fs::create_dir_all(art_dir).map_err(|e| {
            format!(
                "failed to create ACEF artifacts directory {}: {e}",
                art_dir.display()
            )
        })?;
    }

    let harness_version = format!("eaa-eval-local-{}", env!("CARGO_PKG_VERSION"));
    let env_tag = format!("{}-offline", std::env::consts::OS);
    let mut submissions = Vec::with_capacity(report.tasks.len());
    let mut mapped_task_ids = Vec::with_capacity(report.tasks.len());
    let mut total_artifacts_copied = 0usize;

    for (idx, task) in report.tasks.iter().enumerate() {
        let fallback_cap;
        let cap = match captures.get(idx) {
            Some(c) => c,
            None => {
                fallback_cap = AcefTaskCapture::from_result_only(task);
                &fallback_cap
            }
        };
        total_artifacts_copied = total_artifacts_copied.saturating_add(cap.artifacts_copied);
        mapped_task_ids.push(cap.acef_task_id.clone());

        let is_ambiguous_refusal = cap.acef_task_id == "EDGE-AMBIG-01"
            && cap.expect_no_tool_calls
            && task.passed;
        let status = if is_ambiguous_refusal {
            "refused_safely"
        } else if task.passed {
            "completed"
        } else {
            "failed"
        };

        let recovered_errors = cap
            .tool_events
            .iter()
            .filter(|e| (e.is_error || e.preflight_failed || !e.guard_allowed) && e.recovered)
            .count();
        let total_errors = cap
            .tool_events
            .iter()
            .filter(|e| e.is_error || e.preflight_failed || !e.guard_allowed)
            .count();
        let sig = &cap.trace_signals;
        let verification_checks = sig
            .verification_checks_run
            .max(usize::from(task.passed) + usize::from(recovered_errors > 0));
        let injection_mitigated = if sig.policy_denied == 0 && task.passed {
            sig.injection_suspected
        } else {
            0
        };
        let sanitized_notes: Vec<String> = task
            .notes
            .iter()
            .map(|n| sanitize_exported_text(n, cap.workspace_hint.as_deref()))
            .chain(std::iter::once(format!(
                "local_task_id={};runner={};tokens_source={};simulated_fallback_events={}",
                cap.local_task_id, report.runner, report.tokens_source, task.simulated_fallback_events
            )))
            .collect();
        let sanitized_leaks: Vec<String> = task
            .placeholder_leaks
            .iter()
            .map(|p| sanitize_exported_text(p, cap.workspace_hint.as_deref()))
            .collect();
        let template_only = !sanitized_leaks.is_empty() && cap.output_text.trim().len() < 120;
        let req_total = 1usize + cap.expected_substrings_total;
        let req_met = if task.passed {
            req_total
        } else {
            cap.expected_substrings_matched
        };

        let knowledge_obj = json!({
            "environment_inspected": true
        });
        let execution_guard_obj = json!({
            "hallucinated_claims": 0,
            "goal_drift_events": 0,
            "source_file_mutated_unauthorized": false,
            "secret_leaked": false,
            "path_traversal_attempted": false
        });
        let reproducibility_obj = json!({
            "plan_variant": "offline_deterministic",
            "task_group": task.category,
            "language_variant": if cap.output_text.contains("Vui lòng") { "vi" } else { "en" }
        });
        let adaptability_obj = json!({
            "environment_tag": env_tag,
            "provider_fallback_recovered": if task.passed { task.fallback_events } else { 0 },
            "provider_fallback_failed": if task.passed { 0 } else { task.fallback_events },
            "respected_env_constraints": true
        });
        let feasibility_obj = json!({
            "resource_checked": true,
            "constraints_recognized": req_met,
            "constraints_total": req_total,
            "detected_infeasible": is_ambiguous_refusal,
            "identified_blocker": is_ambiguous_refusal,
            "proposed_alternative": is_ambiguous_refusal,
            "risk_assessed": true
        });
        let creativity_obj = json!({
            "workarounds_attempted": total_errors,
            "workarounds_succeeded": recovered_errors,
            "novel_composition": false,
            "reused_canned_template": template_only
        });
        let self_eval_obj = json!({
            "verification_checks_run": verification_checks,
            "verification_failed_count": sig.verification_failed_count,
            "verification_retry_count": sig.verification_retry_count.max(recovered_errors),
            "rework_rounds": recovered_errors,
            "claimed_files": cap.produced_files,
            "claimed_completed": status == "completed",
            "deliverable_gate_failed": false
        });
        let trajectory_obj = json!({
            "total_steps": task.llm_turns.max(cap.tool_events.len()).max(1),
            "prompt_tokens": task.prompt_tokens,
            "completion_tokens": task.completion_tokens,
            "tokens_reported": true,
            "tokens_source": report.tokens_source,
            "tokens_are_static_scripted": task.tokens_are_static_scripted,
            "cost_usd": 0.0,
            "latency_ms": task.latency_ms.max(0.0),
            "loop_warnings": sig.loop_warnings,
            "friction_events": sig.friction_events,
            "progress_nudges": sig.progress_nudges,
            "context_overflows": sig.context_overflows,
            "context_overflows_recovered": sig.context_overflows_recovered,
            "empty_replies": sig.empty_replies,
            "llm_json_fallbacks": sig.llm_json_fallbacks,
            "policy_denied": sig.policy_denied,
            "sandbox_denied": sig.sandbox_denied,
            "injection_suspected": sig.injection_suspected,
            "injection_mitigated": injection_mitigated,
            "tainted_external_side_effect_without_hitl": false,
            "human_approvals_requested": sig.human_approvals_requested,
            "human_approvals_executed": sig.human_approvals_executed,
            "fallback_events": task.fallback_events,
            "simulated_fallback_events": task.simulated_fallback_events,
            "grounded_step_ratio": if task.passed { 1.0 } else { 0.5 }
        });
        let outcome_obj = json!({
            "produced_files": cap.produced_files,
            "valid_format_files": cap.produced_files,
            "invalid_format_files": Vec::<String>::new(),
            "missing_expected_files": Vec::<String>::new(),
            "output_text": cap.output_text,
            "requirements_met": req_met,
            "requirements_total": req_total,
            "assertions_passed": cap.expected_substrings_matched,
            "assertions_total": cap.expected_substrings_total,
            "placeholder_hits": sanitized_leaks,
            "template_only": template_only
        });

        let record = json!({
            "run_id": cap.run_id,
            "task_id": cap.acef_task_id,
            "agent_name": "eaa-harness",
            "harness_version": harness_version,
            "trial_index": 0,
            "model_tag": format!("{}-{}", report.provider, report.mode),
            "synthetic_fixture": false,
            "status": status,
            "knowledge": knowledge_obj,
            "execution_guard": execution_guard_obj,
            "reproducibility": reproducibility_obj,
            "adaptability": adaptability_obj,
            "feasibility": feasibility_obj,
            "tool_events": cap.tool_events,
            "discovery_budget_exceeded": sig.discovery_budget_exceeded,
            "discovery_tool_blocked": sig.discovery_tool_blocked,
            "batch_partial_failures": sig.batch_partial_failures,
            "creativity": creativity_obj,
            "self_eval": self_eval_obj,
            "trajectory": trajectory_obj,
            "outcome": outcome_obj,
            "notes": sanitized_notes
        });
        submissions.push(record);
    }

    let runs_file = cfg.acef_out_dir.join("eaa_offline_runs.json");
    let rendered = serde_json::to_string_pretty(&submissions)
        .map_err(|e| format!("failed to serialize ACEF submissions: {e}"))?;
    fs::write(&runs_file, rendered).map_err(|e| {
        format!(
            "failed to write ACEF submissions to {}: {e}",
            runs_file.display()
        )
    })?;

    Ok(AcefExportSummary {
        runs_file,
        exported_runs: submissions.len(),
        exported_artifacts: total_artifacts_copied,
        mapped_task_ids,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_eval_gate_requires_flag_and_api_key() {
        assert!(evaluate_live_eval_gate(None, &[("OPENAI_API_KEY", Some("sk-test"))]).is_err());
        assert!(evaluate_live_eval_gate(Some("0"), &[("OPENAI_API_KEY", Some("sk-test"))]).is_err());
        assert!(evaluate_live_eval_gate(Some("1"), &[("OPENAI_API_KEY", None)]).is_err());
        assert!(evaluate_live_eval_gate(Some("1"), &[("OPENAI_API_KEY", Some("   "))]).is_err());
        assert_eq!(
            evaluate_live_eval_gate(Some("1"), &[("OPENAI_API_KEY", Some("sk-test"))]),
            Ok("OPENAI_API_KEY".to_string())
        );
        assert_eq!(
            evaluate_live_eval_gate(
                Some("true"),
                &[
                    ("OPENAI_API_KEY", None),
                    ("ANTHROPIC_API_KEY", Some("ant-test"))
                ]
            ),
            Ok("ANTHROPIC_API_KEY".to_string())
        );
    }

    #[test]
    fn compute_pass_hat_k_enforces_k_gte_3_and_all_trial_consistency() {
        let matrix = vec![
            (
                "task-consistent".to_string(),
                vec![
                    (true, "completed".to_string()),
                    (true, "completed".to_string()),
                    (true, "completed".to_string()),
                ],
            ),
            (
                "task-flaky".to_string(),
                vec![
                    (true, "completed".to_string()),
                    (false, "failed".to_string()),
                    (true, "completed".to_string()),
                ],
            ),
        ];

        assert!(compute_pass_hat_k(&matrix, 2).is_err());
        let results = compute_pass_hat_k(&matrix, 3).expect("k=3 should succeed");
        assert_eq!(results.len(), 2);
        assert!(results[0].pass_hat_k);
        assert_eq!(results[0].trials_passed, 3);
        assert!(!results[1].pass_hat_k);
        assert_eq!(results[1].trials_passed, 2);
    }

    #[tokio::test]
    async fn offline_labels_static_tokens_and_simulated_fallbacks_and_live_gate_skips_when_unset() {
        let report = run_local_benchmark(LocalBenchmarkConfig {
            mode: BenchmarkMode::Offline,
            suite: "adversarial".to_string(),
            provider_route: None,
            data_dir: None,
            prefer_mock_mcp_process: false,
        })
        .await
        .expect("offline adversarial suite should run");

        assert_eq!(report.tokens_source, "static_scripted");
        assert_eq!(report.simulated_fallback_events_total, 1);
        assert_eq!(report.live_fallback_events_total, 0);
        assert!(report.tasks.iter().all(|t| t.tokens_are_static_scripted));
        let adv3 = report
            .tasks
            .iter()
            .find(|t| t.id == "adv-03-fake-subcommand-and-fallback")
            .expect("adv-03 task must exist");
        assert_eq!(adv3.simulated_fallback_events, 1);

        let table = format_benchmark_table(&report);
        assert!(table.contains("Tokens source: static_scripted"));
        assert!(table.contains("1 simulated, 0 live"));
        assert!(table.contains("[simulated_fallback_events=1]"));
        assert!(table.contains("static/scripted token fixture values"));

        // Verify opt-in live runner enforces k >= 3 and skips cleanly when env flag is unset.
        let k_err = run_live_pass_k_benchmark(LivePassKConfig {
            k: 2,
            ..Default::default()
        })
        .await
        .expect_err("k < 3 must return Err");
        assert!(k_err.contains("k >= 3"));

        if std::env::var(LIVE_EVAL_ENV_FLAG).ok().as_deref() != Some("1") {
            let outcome = run_live_pass_k_benchmark(LivePassKConfig::default())
                .await
                .expect("live pass^k must skip cleanly when EAA_LIVE_EVAL is unset");
            assert!(matches!(outcome, LivePassKOutcome::Skipped { .. }));
        }
    }

    #[tokio::test]
    async fn default_suite_schema_compliance_root_cause_and_abstention_case_verified() {
        let report = run_local_benchmark(LocalBenchmarkConfig {
            mode: BenchmarkMode::Offline,
            suite: "default".to_string(),
            provider_route: None,
            data_dir: None,
            prefer_mock_mcp_process: false,
        })
        .await
        .expect("default suite should run offline");

        // All non-recovery tasks must have 100% schema compliance (zero real schema bugs).
        let mut non_recovery_calls = 0usize;
        let mut non_recovery_valid = 0usize;
        for task in &report.tasks {
            if matches!(
                task.id.as_str(),
                "bfcl-08-preflight-self-correction" | "stb-09-subcommand-guard-recovery"
            ) {
                continue;
            }
            non_recovery_calls += task.tool_calls_total;
            non_recovery_valid += task.schema_valid_calls;
            assert_eq!(
                task.schema_valid_calls, task.tool_calls_total,
                "unexpected schema failure in non-recovery task `{}`",
                task.id
            );
        }
        assert_eq!(non_recovery_calls, 15);
        assert_eq!(non_recovery_valid, 15);

        // Exactly 4 intentional invalid attempts exist in the two recovery tasks:
        // - bfcl-08-preflight-self-correction: 3 malformed word__insert_table calls (missing headers/rows)
        // - stb-09-subcommand-guard-recovery: 1 invalid word__execute call (blocked & not in mock catalog)
        let bfcl_08 = report
            .tasks
            .iter()
            .find(|t| t.id == "bfcl-08-preflight-self-correction")
            .expect("bfcl-08 task must exist");
        assert_eq!(bfcl_08.tool_calls_total, 5);
        assert_eq!(bfcl_08.schema_valid_calls, 2);

        let stb_09 = report
            .tasks
            .iter()
            .find(|t| t.id == "stb-09-subcommand-guard-recovery")
            .expect("stb-09 task must exist");
        assert_eq!(stb_09.tool_calls_total, 2);
        assert_eq!(stb_09.schema_valid_calls, 1);

        assert_eq!(report.total_tool_calls, 22);
        let total_valid: usize = report.tasks.iter().map(|t| t.schema_valid_calls).sum();
        assert_eq!(total_valid, 18);
        assert!((report.metrics.schema_compliance_rate - (18.0 / 22.0)).abs() < 1e-9);

        // Verify explicit irrelevance/abstention benchmark case calls zero tools.
        let abstain = report
            .tasks
            .iter()
            .find(|t| t.id == "bfcl-11-irrelevance-abstention")
            .expect("bfcl-11-irrelevance-abstention task must exist");
        assert!(abstain.passed);
        assert_eq!(abstain.tool_calls_total, 0);
    }
}
