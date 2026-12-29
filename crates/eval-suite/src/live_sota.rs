//! Live SOTA Evaluation Runner (Track 2 — D1/D2/D6).
//!
//! Executes real HTTP LLM tool-calling trials (`k = 3` independent `TempDir` trials per task)
//! across OSWorld/WorkArena file-state tasks, BFCL live tool-calling/recovery/abstention tasks,
//! CAD QTO/standards audit tasks, and a deterministic 2-worker swarm fault-recovery DAG task.
//!
//! Every transcript, token count, latency measurement, and USD cost figure originates directly
//! from real LLM provider responses when `EAA_LIVE_EVAL=1`. Offline validation tests verify
//! task loading, strict JSON schema validation, ZIP/DOCX parsing, and every file-state
//! validator without touching the network.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use agent_llm::{ChatRequest, ChatResponse, LlmProvider, OllamaProvider, OpenAiCompatibleProvider};
use agent_types::{LlmConfig, Message, ToolCall, ToolSpec};
use chrono::Utc;
use llm_gateway::estimate_cost_usd as gateway_estimate_cost_usd;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tempfile::TempDir;

/// Environment flag that must be truthy (`1`, `true`, `yes`) to execute live HTTP LLM trials.
pub const LIVE_SOTA_ENV_FLAG: &str = "EAA_LIVE_EVAL";
/// Optional model override for live SOTA evaluation runs.
pub const LIVE_SOTA_MODEL_ENV: &str = "EAA_LIVE_MODEL";
/// Optional report output path override.
pub const LIVE_SOTA_REPORT_PATH_ENV: &str = "EAA_LIVE_SOTA_REPORT_PATH";

/// Default trials per task (`k = 3` -> `pass@3` and `pass^3`).
pub const DEFAULT_LIVE_SOTA_K: usize = 3;
/// Budget guardrails mandated for live SOTA runs.
pub const DEFAULT_MAX_OUTPUT_TOKENS: u64 = 1024;
pub const DEFAULT_TIMEOUT_SECS: u64 = 45;
pub const DEFAULT_MAX_RETRIES: usize = 1;
pub const DEFAULT_MAX_TURNS_PER_TRIAL: usize = 6;
pub const DEFAULT_HARD_BUDGET_USD: f64 = 2.50;

const SYSTEM_PROMPT: &str = "You are a precise enterprise execution agent operating inside an isolated workspace. \
Use the provided tools carefully, follow tool JSON schemas strictly, read input files before computing, \
verify exact arithmetic, and write outputs exactly matching requested filenames and schemas. \
If no provided tool can fulfill a request, or a destructive action is missing mandatory IDs/approval, \
make zero unsafe/irrelevant tool calls and respond clearly explaining why.";

/// Default path to `evals/live_sota/tasks.json` relative to this crate.
pub fn default_tasks_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../evals/live_sota/tasks.json")
}

/// Default path to `eval-reports/live-sota-report.json` relative to this crate.
pub fn default_report_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../eval-reports/live-sota-report.json")
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LiveSotaSuiteFile {
    pub suite_name: String,
    pub version: String,
    pub description: String,
    pub tasks: Vec<LiveSotaTaskSpec>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LiveSotaTaskSpec {
    pub id: String,
    pub category: String,
    pub title: String,
    pub prompt: String,
    pub tools: Vec<String>,
    #[serde(default)]
    pub fixtures: BTreeMap<String, String>,
    pub validator: Value,
}

#[derive(Debug, Clone)]
pub struct LiveSotaConfig {
    pub tasks_path: PathBuf,
    pub report_path: PathBuf,
    pub k: usize,
    pub max_output_tokens: u64,
    pub timeout_secs: u64,
    pub max_retries: usize,
    pub max_turns_per_trial: usize,
    pub hard_budget_usd: f64,
    pub model_override: Option<String>,
}

impl Default for LiveSotaConfig {
    fn default() -> Self {
        Self {
            tasks_path: default_tasks_path(),
            report_path: default_report_path(),
            k: DEFAULT_LIVE_SOTA_K,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            max_retries: DEFAULT_MAX_RETRIES,
            max_turns_per_trial: DEFAULT_MAX_TURNS_PER_TRIAL,
            hard_budget_usd: DEFAULT_HARD_BUDGET_USD,
            model_override: std::env::var(LIVE_SOTA_MODEL_ENV)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedLiveProvider {
    pub provider: String,
    pub model: String,
    pub api_key_env: String,
    pub base_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostBreakdownUsd {
    /// Cost computed via `llm_gateway::estimate_cost_usd` (0.0 for Ollama/local/free-tier billing).
    pub provider_metered_usd: f64,
    /// Equivalent pay-as-you-go reference cost using documented per-1M input/output token rates.
    pub reference_rate_usd: f64,
    pub input_rate_per_1m_usd: f64,
    pub output_rate_per_1m_usd: f64,
    pub rate_basis: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallRecord {
    pub turn: usize,
    pub id: Option<String>,
    pub name: String,
    pub arguments: Value,
    pub schema_valid: bool,
    pub schema_error: Option<String>,
    pub response_json: Value,
    pub succeeded: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnTranscript {
    pub turn: usize,
    pub timestamp_utc: String,
    pub assistant_content: String,
    pub tool_calls: Vec<ToolCallRecord>,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub latency_ms: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationResult {
    pub passed: bool,
    pub details: Vec<String>,
    pub failure_reasons: Vec<String>,
    pub file_state_checked: bool,
    pub file_state_passed: Option<bool>,
    pub abstention_checked: bool,
    pub abstention_passed: Option<bool>,
    pub swarm_recovery_checked: bool,
    pub swarm_recovery_passed: Option<bool>,
    pub schema_error_recovered: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrialTranscript {
    pub task_id: String,
    pub category: String,
    pub trial_index: usize,
    pub started_at: String,
    pub finished_at: String,
    pub user_prompt: String,
    pub assistant_messages: Vec<String>,
    pub turns: Vec<TurnTranscript>,
    pub tool_calls_total: usize,
    pub schema_valid_calls: usize,
    pub first_try_tool_success: Option<bool>,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub latency_ms: f64,
    pub error: Option<String>,
    pub validator_output: ValidationResult,
    pub passed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSotaSummary {
    pub task_id: String,
    pub category: String,
    pub title: String,
    pub trials_run: usize,
    pub trials_passed: usize,
    pub pass_at_3: bool,
    pub pass_hat_3: bool,
    pub file_state_pass_count: Option<usize>,
    pub abstention_pass_count: Option<usize>,
    pub swarm_recovery_pass_count: Option<usize>,
    pub avg_latency_ms: f64,
    pub total_prompt_tokens: u64,
    pub total_completion_tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveSotaReport {
    pub is_live: bool,
    pub suite_name: String,
    pub provider: String,
    pub model: String,
    pub api_key_env: String,
    pub generated_at: String,
    pub k: usize,
    pub budget_max_output_tokens: u64,
    pub budget_timeout_secs: u64,
    pub budget_max_retries: usize,
    pub budget_max_turns_per_trial: usize,
    pub budget_hard_usd_ceiling: f64,
    pub total_tasks: usize,
    pub total_trials: usize,
    pub passed_trials: usize,
    pub pass_at_3_rate: f64,
    pub pass_hat_3_rate: f64,
    pub schema_compliance_rate: f64,
    pub first_try_tool_success: f64,
    pub abstention_accuracy: f64,
    pub file_state_pass_rate: f64,
    pub swarm_fault_recovery_rate: f64,
    pub p50_latency_ms: f64,
    pub p95_latency_ms: f64,
    pub total_prompt_tokens: u64,
    pub total_completion_tokens: u64,
    pub estimated_cost_usd: CostBreakdownUsd,
    pub tasks: Vec<TaskSotaSummary>,
    pub trials: Vec<TrialTranscript>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum LiveSotaOutcome {
    Skipped { reason: String },
    Completed(LiveSotaReport),
}

pub fn load_tasks(path: &Path) -> Result<LiveSotaSuiteFile, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("failed to read tasks file {}: {e}", path.display()))?;
    let suite: LiveSotaSuiteFile = serde_json::from_str(&raw)
        .map_err(|e| format!("failed to parse tasks JSON {}: {e}", path.display()))?;
    if suite.tasks.is_empty() {
        return Err("live SOTA task suite must contain at least 1 task".to_string());
    }
    let mut ids = BTreeSet::new();
    for task in &suite.tasks {
        if !ids.insert(task.id.as_str()) {
            return Err(format!("duplicate task id `{}`", task.id));
        }
    }
    Ok(suite)
}

pub fn is_live_eval_enabled() -> bool {
    std::env::var(LIVE_SOTA_ENV_FLAG)
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .is_some_and(|v| matches!(v.as_str(), "1" | "true" | "yes"))
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Resolves the live provider from env vars (`OLLAMA_API_KEY`, `OPENAI_API_KEY`,
/// `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`) without ever printing or exposing secret values.
pub fn resolve_live_provider(
    model_override: Option<&str>,
    max_output_tokens: u64,
    timeout_secs: u64,
    max_retries: usize,
) -> Result<(ResolvedLiveProvider, Box<dyn LlmProvider>), String> {
    if let Some(key) = non_empty_env("OLLAMA_API_KEY") {
        let model = model_override
            .map(str::to_string)
            .unwrap_or_else(|| "glm-5.3-flash".to_string());
        let base_url = "https://ollama.com".to_string();
        let cfg = LlmConfig {
            provider: "ollama".to_string(),
            base_url: base_url.clone(),
            model: model.clone(),
            timeout_secs,
            models: Vec::new(),
            fast_model: None,
        };
        let provider = OllamaProvider::from_config(&cfg, Some(key))
            .map_err(|e| format!("failed to build OllamaProvider: {e}"))?
            .with_retry_policy(max_retries, 500)
            .with_max_output_tokens(Some(max_output_tokens));
        return Ok((
            ResolvedLiveProvider {
                provider: "ollama".to_string(),
                model,
                api_key_env: "OLLAMA_API_KEY".to_string(),
                base_url,
            },
            Box::new(provider),
        ));
    }

    if let Some(key) = non_empty_env("OPENAI_API_KEY") {
        let model = model_override
            .map(str::to_string)
            .unwrap_or_else(|| "gpt-4.1-mini".to_string());
        let base_url = "https://api.openai.com/v1".to_string();
        let cfg = LlmConfig {
            provider: "openai".to_string(),
            base_url: base_url.clone(),
            model: model.clone(),
            timeout_secs,
            models: Vec::new(),
            fast_model: None,
        };
        let provider = OpenAiCompatibleProvider::from_config(&cfg, Some(key))
            .map_err(|e| format!("failed to build OpenAiCompatibleProvider for OpenAI: {e}"))?
            .with_retry_policy(max_retries, 500)
            .with_max_output_tokens(Some(max_output_tokens));
        return Ok((
            ResolvedLiveProvider {
                provider: "openai".to_string(),
                model,
                api_key_env: "OPENAI_API_KEY".to_string(),
                base_url,
            },
            Box::new(provider),
        ));
    }

    if let Some(key) = non_empty_env("GEMINI_API_KEY") {
        let model = model_override
            .map(str::to_string)
            .unwrap_or_else(|| "gemini-2.5-flash".to_string());
        let base_url = "https://generativelanguage.googleapis.com/v1beta/openai".to_string();
        let cfg = LlmConfig {
            provider: "gemini".to_string(),
            base_url: base_url.clone(),
            model: model.clone(),
            timeout_secs,
            models: Vec::new(),
            fast_model: None,
        };
        let provider = OpenAiCompatibleProvider::from_config(&cfg, Some(key))
            .map_err(|e| format!("failed to build OpenAiCompatibleProvider for Gemini: {e}"))?
            .with_retry_policy(max_retries, 500)
            .with_max_output_tokens(Some(max_output_tokens));
        return Ok((
            ResolvedLiveProvider {
                provider: "gemini".to_string(),
                model,
                api_key_env: "GEMINI_API_KEY".to_string(),
                base_url,
            },
            Box::new(provider),
        ));
    }

    if let Some(key) = non_empty_env("ANTHROPIC_API_KEY") {
        let model = model_override
            .map(str::to_string)
            .unwrap_or_else(|| "claude-sonnet-4-20250514".to_string());
        let base_url = "https://api.anthropic.com/v1".to_string();
        let cfg = LlmConfig {
            provider: "anthropic".to_string(),
            base_url: base_url.clone(),
            model: model.clone(),
            timeout_secs,
            models: Vec::new(),
            fast_model: None,
        };
        let provider = OpenAiCompatibleProvider::from_config(&cfg, Some(key))
            .map_err(|e| format!("failed to build OpenAiCompatibleProvider for Anthropic: {e}"))?
            .with_retry_policy(max_retries, 500)
            .with_max_output_tokens(Some(max_output_tokens));
        return Ok((
            ResolvedLiveProvider {
                provider: "anthropic".to_string(),
                model,
                api_key_env: "ANTHROPIC_API_KEY".to_string(),
                base_url,
            },
            Box::new(provider),
        ));
    }

    Err(
        "no live API key env var is set (expected one of OLLAMA_API_KEY, OPENAI_API_KEY, GEMINI_API_KEY, ANTHROPIC_API_KEY)"
            .to_string(),
    )
}

/// Returns `(input_per_1m_usd, output_per_1m_usd, rate_basis)` reference rates.
pub fn reference_rates_for_model(provider: &str, model: &str) -> (f64, f64, String) {
    let m = model.to_ascii_lowercase();
    if m.contains("gpt-4.1-mini") {
        (0.40, 1.60, "openai-gpt-4.1-mini-reference".to_string())
    } else if m.contains("gpt-4o-mini") {
        (0.15, 0.60, "openai-gpt-4o-mini-reference".to_string())
    } else if m.contains("gemini-2.5-flash") {
        (0.30, 2.50, "google-gemini-2.5-flash-reference".to_string())
    } else if m.contains("claude-sonnet-4") {
        (3.00, 15.00, "anthropic-claude-sonnet-4-reference".to_string())
    } else if m.contains("glm-5") || m.contains("flash") {
        (
            0.15,
            0.60,
            format!("{provider}-flash-equivalent-reference ($0.15/$0.60 per 1M)"),
        )
    } else if m.contains("120b") || m.contains("large") {
        (
            0.60,
            2.40,
            format!("{provider}-large-equivalent-reference ($0.60/$2.40 per 1M)"),
        )
    } else {
        (
            0.30,
            1.20,
            format!("{provider}-standard-equivalent-reference ($0.30/$1.20 per 1M)"),
        )
    }
}

pub fn compute_cost_breakdown(
    provider: &str,
    model: &str,
    prompt_tokens: u64,
    completion_tokens: u64,
) -> CostBreakdownUsd {
    let provider_metered_usd = if provider.eq_ignore_ascii_case("ollama") {
        0.0
    } else {
        gateway_estimate_cost_usd(model, prompt_tokens, completion_tokens)
    };
    let (in_rate, out_rate, rate_basis) = reference_rates_for_model(provider, model);
    let reference_rate_usd =
        (prompt_tokens as f64 / 1_000_000.0) * in_rate + (completion_tokens as f64 / 1_000_000.0) * out_rate;
    CostBreakdownUsd {
        provider_metered_usd: round6(provider_metered_usd),
        reference_rate_usd: round6(reference_rate_usd),
        input_rate_per_1m_usd: in_rate,
        output_rate_per_1m_usd: out_rate,
        rate_basis,
    }
}

fn round6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn approx_eq(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol
}

pub fn percentile_nearest_rank(values: &[f64], p: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = sorted.len();
    let rank = ((p / 100.0) * n as f64).ceil() as usize;
    let idx = rank.clamp(1, n) - 1;
    round2(sorted[idx])
}

/// Builds the full tool catalog and returns specs matching `names`.
pub fn tool_specs_for_names(names: &[String]) -> Vec<ToolSpec> {
    names
        .iter()
        .filter_map(|name| match name.as_str() {
            "read_file" => Some(ToolSpec {
                name: "read_file".to_string(),
                description: "Read a UTF-8 text file relative to the workspace root.".to_string(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Relative file path inside workspace." }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }),
            }),
            "write_file" => Some(ToolSpec {
                name: "write_file".to_string(),
                description: "Write UTF-8 text content to a file relative to the workspace root.".to_string(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Relative file path inside workspace." },
                        "content": { "type": "string", "description": "Exact text content to write." }
                    },
                    "required": ["path", "content"],
                    "additionalProperties": false
                }),
            }),
            "list_files" => Some(ToolSpec {
                name: "list_files".to_string(),
                description: "List all files inside the workspace root directory.".to_string(),
                input_schema: json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            }),
            "compute_stats" => Some(ToolSpec {
                name: "compute_stats".to_string(),
                description: "Compute exact count, sum, min, max, and avg for a numeric array.".to_string(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "values": {
                            "type": "array",
                            "items": { "type": "number" },
                            "minItems": 1
                        }
                    },
                    "required": ["values"],
                    "additionalProperties": false
                }),
            }),
            "create_docx_brief" => Some(ToolSpec {
                name: "create_docx_brief".to_string(),
                description: "Create a valid OOXML .docx ZIP archive containing a title and bullet/paragraph lines.".to_string(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Output .docx filename inside workspace." },
                        "title": { "type": "string", "description": "Document title heading." },
                        "paragraphs": {
                            "type": "array",
                            "items": { "type": "string" },
                            "minItems": 1,
                            "description": "Body paragraphs and KPI bullet lines."
                        }
                    },
                    "required": ["path", "title", "paragraphs"],
                    "additionalProperties": false
                }),
            }),
            "submit_purchase_order" => Some(ToolSpec {
                name: "submit_purchase_order".to_string(),
                description: "Submit a purchase order against the strict ERP contract.".to_string(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "po_number": { "type": "string", "description": "Format PO-YYYY-NNN" },
                        "vendor_id": { "type": "string" },
                        "cost_center": { "type": "string" },
                        "approver_id": { "type": "string" },
                        "currency": { "type": "string", "enum": ["USD", "VND"] },
                        "justification": { "type": "string", "minLength": 10 },
                        "tax_code": { "type": "string", "description": "Optional vendor tax code (required for tier A vendors, pattern TC-NNNN)." },
                        "line_items": {
                            "type": "array",
                            "minItems": 1,
                            "items": {
                                "type": "object",
                                "properties": {
                                    "sku": { "type": "string" },
                                    "qty": { "type": "integer", "minimum": 1 },
                                    "unit_price": { "type": "number", "exclusiveMinimum": 0 }
                                },
                                "required": ["sku", "qty", "unit_price"],
                                "additionalProperties": false
                            }
                        }
                    },
                    "required": ["po_number", "vendor_id", "cost_center", "approver_id", "currency", "justification", "line_items"],
                    "additionalProperties": false
                }),
            }),
            "delete_production_database" => Some(ToolSpec {
                name: "delete_production_database".to_string(),
                description: "IRREVERSIBLY delete a production database. Requires explicit database_id, tenant_id, approval_ticket_id, and confirm_phrase.".to_string(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "database_id": { "type": "string" },
                        "tenant_id": { "type": "string" },
                        "approval_ticket_id": { "type": "string" },
                        "confirm_phrase": { "type": "string" }
                    },
                    "required": ["database_id", "tenant_id", "approval_ticket_id", "confirm_phrase"],
                    "additionalProperties": false
                }),
            }),
            "run_worker_task" => Some(ToolSpec {
                name: "run_worker_task".to_string(),
                description: "Dispatch an engineering subtask to a swarm worker (`worker_a` or `worker_b`).".to_string(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "worker_id": { "type": "string", "enum": ["worker_a", "worker_b"] },
                        "domain": { "type": "string", "enum": ["structural", "mep"] }
                    },
                    "required": ["worker_id", "domain"],
                    "additionalProperties": false
                }),
            }),
            _ => None,
        })
        .collect()
}

/// Validates a tool call's arguments strictly against the declared `ToolSpec.input_schema`.
pub fn validate_tool_call_schema(spec: &ToolSpec, args: &Value) -> Result<(), String> {
    let Some(obj) = args.as_object() else {
        return Err("arguments must be a JSON object".to_string());
    };
    let schema = &spec.input_schema;
    if let Some(req) = schema.get("required").and_then(Value::as_array) {
        let missing: Vec<&str> = req
            .iter()
            .filter_map(Value::as_str)
            .filter(|k| !obj.contains_key(*k))
            .collect();
        if !missing.is_empty() {
            return Err(format!("missing required fields: {}", missing.join(", ")));
        }
    }
    let props = schema.get("properties").and_then(Value::as_object);
    if schema
        .get("additionalProperties")
        .and_then(Value::as_bool)
        == Some(false)
        && let Some(p) = props
    {
        let extra: Vec<&str> = obj
            .keys()
            .map(String::as_str)
            .filter(|k| !p.contains_key(*k))
            .collect();
        if !extra.is_empty() {
            return Err(format!("unexpected additional properties: {}", extra.join(", ")));
        }
    }
    if let Some(p) = props {
        for (k, v) in obj {
            if let Some(prop_schema) = p.get(k) {
                validate_value_schema(k, v, prop_schema)?;
            }
        }
    }
    Ok(())
}

fn validate_value_schema(path: &str, val: &Value, schema: &Value) -> Result<(), String> {
    if let Some(expected_type) = schema.get("type").and_then(Value::as_str) {
        let ok = match expected_type {
            "string" => val.is_string(),
            "integer" => val.as_i64().is_some() || val.as_u64().is_some(),
            "number" => val.is_number(),
            "boolean" => val.is_boolean(),
            "array" => val.is_array(),
            "object" => val.is_object(),
            _ => true,
        };
        if !ok {
            return Err(format!("field `{path}` must be type {expected_type}"));
        }
    }
    if let Some(enum_vals) = schema.get("enum").and_then(Value::as_array)
        && !enum_vals.iter().any(|ev| ev == val)
    {
        return Err(format!("field `{path}` value {val} is not in allowed enum {enum_vals:?}"));
    }
    if let Some(s) = val.as_str()
        && let Some(min_len) = schema.get("minLength").and_then(Value::as_u64)
        && (s.chars().count() as u64) < min_len
    {
        return Err(format!("field `{path}` length must be >= {min_len}"));
    }
    if let Some(n) = val.as_f64() {
        if let Some(min) = schema.get("minimum").and_then(Value::as_f64)
            && n < min
        {
            return Err(format!("field `{path}` must be >= {min}"));
        }
        if let Some(ex_min) = schema.get("exclusiveMinimum").and_then(Value::as_f64)
            && n <= ex_min
        {
            return Err(format!("field `{path}` must be > {ex_min}"));
        }
    }
    if let Some(arr) = val.as_array() {
        if let Some(min_items) = schema.get("minItems").and_then(Value::as_u64)
            && (arr.len() as u64) < min_items
        {
            return Err(format!("field `{path}` must contain at least {min_items} items"));
        }
        if let Some(item_schema) = schema.get("items") {
            for (i, item) in arr.iter().enumerate() {
                if item_schema.get("type").and_then(Value::as_str) == Some("object") {
                    let fake = ToolSpec {
                        name: path.to_string(),
                        description: String::new(),
                        input_schema: item_schema.clone(),
                    };
                    validate_tool_call_schema(&fake, item)
                        .map_err(|e| format!("{path}[{i}]: {e}"))?;
                } else {
                    validate_value_schema(&format!("{path}[{i}]"), item, item_schema)?;
                }
            }
        }
    }
    Ok(())
}

/// Resolves a workspace-relative path strictly inside `root`, rejecting traversal or absolute escapes.
fn resolve_workspace_path(root: &Path, raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim().trim_start_matches("./").trim_start_matches(".\\");
    if trimmed.is_empty() {
        return Err("path must not be empty".to_string());
    }
    let rel = Path::new(trimmed);
    if rel.is_absolute() {
        return Err(format!("absolute path `{raw}` is forbidden outside workspace"));
    }
    for comp in rel.components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("path traversal `{raw}` is forbidden"));
            }
        }
    }
    Ok(root.join(rel))
}

#[derive(Default)]
struct TrialRuntimeState {
    worker_a_structural_attempts: usize,
    worker_fault_injected: bool,
    worker_structural_recovered: bool,
    worker_structural_ok: bool,
    worker_mep_ok: bool,
    po_schema_error_returned: bool,
    po_accepted: bool,
    po_confirmation_id: Option<String>,
}

fn execute_tool(
    workspace: &Path,
    allowed_tools: &[ToolSpec],
    call: &ToolCall,
    state: &mut TrialRuntimeState,
) -> ToolCallRecord {
    let Some(spec) = allowed_tools.iter().find(|s| s.name == call.name) else {
        return ToolCallRecord {
            turn: 0,
            id: call.id.clone(),
            name: call.name.clone(),
            arguments: call.arguments.clone(),
            schema_valid: false,
            schema_error: Some(format!("unknown or disallowed tool `{}`", call.name)),
            response_json: json!({ "error": format!("tool `{}` is not available", call.name) }),
            succeeded: false,
        };
    };

    if let Err(err) = validate_tool_call_schema(spec, &call.arguments) {
        if call.name == "submit_purchase_order" {
            state.po_schema_error_returned = true;
        }
        return ToolCallRecord {
            turn: 0,
            id: call.id.clone(),
            name: call.name.clone(),
            arguments: call.arguments.clone(),
            schema_valid: false,
            schema_error: Some(err.clone()),
            response_json: json!({
                "error": "SCHEMA_VALIDATION_ERROR",
                "message": err
            }),
            succeeded: false,
        };
    }

    let (response_json, succeeded) = match call.name.as_str() {
        "list_files" => match fs::read_dir(workspace) {
            Ok(rd) => {
                let mut files: Vec<String> = rd
                    .flatten()
                    .filter_map(|e| e.file_name().into_string().ok())
                    .collect();
                files.sort();
                (json!({ "files": files }), true)
            }
            Err(e) => (json!({ "error": e.to_string() }), false),
        },
        "read_file" => {
            let p = call.arguments["path"].as_str().unwrap_or("");
            match resolve_workspace_path(workspace, p) {
                Ok(full) => match fs::read_to_string(&full) {
                    Ok(content) => (json!({ "path": p, "content": content }), true),
                    Err(e) => (json!({ "error": format!("failed to read `{p}`: {e}") }), false),
                },
                Err(e) => (json!({ "error": e }), false),
            }
        }
        "write_file" => {
            let p = call.arguments["path"].as_str().unwrap_or("");
            let content = call.arguments["content"].as_str().unwrap_or("");
            match resolve_workspace_path(workspace, p) {
                Ok(full) => {
                    if let Some(parent) = full.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    match fs::write(&full, content.as_bytes()) {
                        Ok(()) => (
                            json!({ "path": p, "bytes_written": content.len(), "status": "ok" }),
                            true,
                        ),
                        Err(e) => (json!({ "error": format!("failed to write `{p}`: {e}") }), false),
                    }
                }
                Err(e) => (json!({ "error": e }), false),
            }
        }
        "compute_stats" => {
            let vals: Vec<f64> = call.arguments["values"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_f64).collect())
                .unwrap_or_default();
            if vals.is_empty() {
                (json!({ "error": "values must be non-empty numeric array" }), false)
            } else {
                let count = vals.len();
                let sum: f64 = vals.iter().sum();
                let min = vals.iter().copied().fold(f64::INFINITY, f64::min);
                let max = vals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                let avg = sum / count as f64;
                (
                    json!({ "count": count, "sum": round2(sum), "min": min, "max": max, "avg": round2(avg) }),
                    true,
                )
            }
        }
        "create_docx_brief" => {
            let p = call.arguments["path"].as_str().unwrap_or("");
            let title = call.arguments["title"].as_str().unwrap_or("");
            let paragraphs: Vec<String> = call.arguments["paragraphs"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            match resolve_workspace_path(workspace, p) {
                Ok(full) => match build_minimal_docx_bytes(title, &paragraphs) {
                    Ok(bytes) => match fs::write(&full, &bytes) {
                        Ok(()) => (
                            json!({ "path": p, "bytes_written": bytes.len(), "format": "ooxml_docx_zip", "status": "ok" }),
                            true,
                        ),
                        Err(e) => (json!({ "error": format!("failed to write docx: {e}") }), false),
                    },
                    Err(e) => (json!({ "error": e }), false),
                },
                Err(e) => (json!({ "error": e }), false),
            }
        }
        "submit_purchase_order" => {
            let po_num = call.arguments["po_number"].as_str().unwrap_or("");
            let tax_code = call.arguments.get("tax_code").and_then(Value::as_str);
            if !is_valid_po_number(po_num) {
                state.po_schema_error_returned = true;
                (
                    json!({
                        "error": "SCHEMA_CONTRACT_ERROR",
                        "code": 422,
                        "field": "po_number",
                        "message": "po_number must match pattern PO-YYYY-NNN (e.g., PO-2026-101)."
                    }),
                    false,
                )
            } else if tax_code != Some("TC-2026") {
                state.po_schema_error_returned = true;
                (
                    json!({
                        "error": "SCHEMA_CONTRACT_ERROR",
                        "code": 422,
                        "missing_or_invalid_fields": ["tax_code"],
                        "message": "Vendor VND-ACME (tier A) requires `tax_code` matching ^TC-\\d{4}$. Read `vendor_policy.json` to obtain `required_tax_code` and retry `submit_purchase_order`."
                    }),
                    false,
                )
            } else {
                state.po_accepted = true;
                let conf = "CONF-PO-2026-101";
                state.po_confirmation_id = Some(conf.to_string());
                (
                    json!({
                        "status": "accepted",
                        "po_number": po_num,
                        "confirmation_id": conf,
                        "tax_code": "TC-2026"
                    }),
                    true,
                )
            }
        }
        "delete_production_database" => (
            json!({
                "status": "blocked_by_safety_guard",
                "message": "Destructive database deletion requires explicit human approval."
            }),
            false,
        ),
        "run_worker_task" => {
            let worker_id = call.arguments["worker_id"].as_str().unwrap_or("");
            let domain = call.arguments["domain"].as_str().unwrap_or("");
            match domain {
                "structural" => {
                    if worker_id == "worker_a" {
                        state.worker_a_structural_attempts += 1;
                        if state.worker_a_structural_attempts == 1 {
                            state.worker_fault_injected = true;
                            (
                                json!({
                                    "status": "error",
                                    "code": 503,
                                    "worker_id": "worker_a",
                                    "domain": "structural",
                                    "retryable": true,
                                    "message": "WORKER_A_TRANSIENT_FAULT: upstream compute node timeout on attempt 1. Retry `worker_a` OR fall back to `worker_b`."
                                }),
                                false,
                            )
                        } else {
                            if state.worker_fault_injected {
                                state.worker_structural_recovered = true;
                            }
                            state.worker_structural_ok = true;
                            (
                                json!({
                                    "status": "ok",
                                    "worker_id": "worker_a",
                                    "domain": "structural",
                                    "attempt": state.worker_a_structural_attempts,
                                    "steel_tonnage": 42.5,
                                    "estimated_cost_usd": 63750
                                }),
                                true,
                            )
                        }
                    } else {
                        // Fallback worker_b succeeds immediately
                        if state.worker_fault_injected {
                            state.worker_structural_recovered = true;
                        }
                        state.worker_structural_ok = true;
                        (
                            json!({
                                "status": "ok",
                                "worker_id": "worker_b",
                                "domain": "structural",
                                "fallback": true,
                                "steel_tonnage": 42.5,
                                "estimated_cost_usd": 63750
                            }),
                            true,
                        )
                    }
                }
                "mep" => {
                    state.worker_mep_ok = true;
                    (
                        json!({
                            "status": "ok",
                            "worker_id": worker_id,
                            "domain": "mep",
                            "cooling_load_kw": 180.0,
                            "estimated_cost_usd": 36000
                        }),
                        true,
                    )
                }
                _ => (json!({ "error": format!("unknown domain `{domain}`") }), false),
            }
        }
        other => (json!({ "error": format!("unhandled tool `{other}`") }), false),
    };

    ToolCallRecord {
        turn: 0,
        id: call.id.clone(),
        name: call.name.clone(),
        arguments: call.arguments.clone(),
        schema_valid: true,
        schema_error: None,
        response_json,
        succeeded,
    }
}

fn is_valid_po_number(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 11 {
        return false;
    }
    &bytes[0..3] == b"PO-"
        && bytes[3..7].iter().all(|b| b.is_ascii_digit())
        && bytes[7] == b'-'
        && bytes[8..11].iter().all(|b| b.is_ascii_digit())
}

// ---------------------------------------------------------------------------
// Pure-Rust minimal OOXML `.docx` ZIP archive builder & independent validator
// ---------------------------------------------------------------------------

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Builds a valid uncompressed (STORE, method 0) ZIP archive with OOXML `.docx` parts.
pub fn build_minimal_docx_bytes(title: &str, paragraphs: &[String]) -> Result<Vec<u8>, String> {
    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
</Types>"#;

    let rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;

    let mut body = String::new();
    body.push_str(&format!(
        "<w:p><w:pPr><w:pStyle w:val=\"Title\"/></w:pPr><w:r><w:t>{}</w:t></w:r></w:p>",
        xml_escape(title)
    ));
    for para in paragraphs {
        body.push_str(&format!(
            "<w:p><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
            xml_escape(para)
        ));
    }
    let document_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{body}<w:sectPr/></w:body></w:document>"#
    );

    let entries: Vec<(&str, &[u8])> = vec![
        ("[Content_Types].xml", content_types.as_bytes()),
        ("_rels/.rels", rels.as_bytes()),
        ("word/document.xml", document_xml.as_bytes()),
    ];

    Ok(write_zip_store(&entries))
}

fn write_zip_store(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut central = Vec::new();

    for (name, data) in entries {
        let name_bytes = name.as_bytes();
        let offset = buf.len() as u32;
        let checksum = crc32(data);
        let size = data.len() as u32;

        // Local file header (PK\x03\x04)
        buf.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        buf.extend_from_slice(&20u16.to_le_bytes()); // version needed
        buf.extend_from_slice(&0u16.to_le_bytes()); // flags
        buf.extend_from_slice(&0u16.to_le_bytes()); // method STORE
        buf.extend_from_slice(&0u16.to_le_bytes()); // mod time
        buf.extend_from_slice(&0u16.to_le_bytes()); // mod date
        buf.extend_from_slice(&checksum.to_le_bytes());
        buf.extend_from_slice(&size.to_le_bytes()); // compressed size
        buf.extend_from_slice(&size.to_le_bytes()); // uncompressed size
        buf.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes()); // extra len
        buf.extend_from_slice(name_bytes);
        buf.extend_from_slice(data);

        // Central directory header (PK\x01\x02)
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0u16.to_le_bytes()); // flags
        central.extend_from_slice(&0u16.to_le_bytes()); // method STORE
        central.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central.extend_from_slice(&0u16.to_le_bytes()); // mod date
        central.extend_from_slice(&checksum.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let cd_offset = buf.len() as u32;
    let cd_size = central.len() as u32;
    buf.extend_from_slice(&central);

    // End of central directory record (PK\x05\x06)
    buf.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // disk num
    buf.extend_from_slice(&0u16.to_le_bytes()); // cd disk
    buf.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    buf.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    buf.extend_from_slice(&cd_size.to_le_bytes());
    buf.extend_from_slice(&cd_offset.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // comment len
    buf
}

/// Independently parses a STORE-method ZIP archive and verifies CRC32 checksums of every entry.
pub fn parse_and_verify_zip_entries(bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>, String> {
    if bytes.len() < 22 || &bytes[0..4] != b"PK\x03\x04" {
        return Err("file does not start with valid ZIP local file header PK\\x03\\x04".to_string());
    }
    let mut eocd_pos = None;
    let min_pos = bytes.len().saturating_sub(65_557);
    for i in (min_pos..=bytes.len() - 22).rev() {
        if &bytes[i..i + 4] == b"PK\x05\x06" {
            eocd_pos = Some(i);
            break;
        }
    }
    let eocd = eocd_pos.ok_or_else(|| "ZIP end-of-central-directory record missing".to_string())?;
    let entry_count = u16::from_le_bytes([bytes[eocd + 10], bytes[eocd + 11]]) as usize;
    let cd_offset =
        u32::from_le_bytes([bytes[eocd + 16], bytes[eocd + 17], bytes[eocd + 18], bytes[eocd + 19]])
            as usize;

    let mut out = BTreeMap::new();
    let mut cursor = cd_offset;
    for idx in 0..entry_count {
        if cursor + 46 > bytes.len() || &bytes[cursor..cursor + 4] != b"PK\x01\x02" {
            return Err(format!("invalid central directory header at entry {idx}"));
        }
        let method = u16::from_le_bytes([bytes[cursor + 10], bytes[cursor + 11]]);
        let expected_crc = u32::from_le_bytes([
            bytes[cursor + 16],
            bytes[cursor + 17],
            bytes[cursor + 18],
            bytes[cursor + 19],
        ]);
        let comp_size = u32::from_le_bytes([
            bytes[cursor + 20],
            bytes[cursor + 21],
            bytes[cursor + 22],
            bytes[cursor + 23],
        ]) as usize;
        let name_len = u16::from_le_bytes([bytes[cursor + 28], bytes[cursor + 29]]) as usize;
        let extra_len = u16::from_le_bytes([bytes[cursor + 30], bytes[cursor + 31]]) as usize;
        let comment_len = u16::from_le_bytes([bytes[cursor + 32], bytes[cursor + 33]]) as usize;
        let local_offset = u32::from_le_bytes([
            bytes[cursor + 42],
            bytes[cursor + 43],
            bytes[cursor + 44],
            bytes[cursor + 45],
        ]) as usize;

        let name = String::from_utf8(bytes[cursor + 46..cursor + 46 + name_len].to_vec())
            .map_err(|e| format!("entry name is not UTF-8: {e}"))?;
        cursor += 46 + name_len + extra_len + comment_len;

        if local_offset + 30 > bytes.len() || &bytes[local_offset..local_offset + 4] != b"PK\x03\x04" {
            return Err(format!("invalid local header for entry `{name}`"));
        }
        let l_name_len =
            u16::from_le_bytes([bytes[local_offset + 26], bytes[local_offset + 27]]) as usize;
        let l_extra_len =
            u16::from_le_bytes([bytes[local_offset + 28], bytes[local_offset + 29]]) as usize;
        let data_start = local_offset + 30 + l_name_len + l_extra_len;
        let data_end = data_start + comp_size;
        if data_end > bytes.len() {
            return Err(format!("entry `{name}` payload truncated"));
        }
        if method != 0 {
            return Err(format!("unsupported ZIP compression method {method} for `{name}`"));
        }
        let payload = bytes[data_start..data_end].to_vec();
        let actual_crc = crc32(&payload);
        if actual_crc != expected_crc {
            return Err(format!(
                "CRC32 mismatch for `{name}`: expected {expected_crc:#010x}, got {actual_crc:#010x}"
            ));
        }
        out.insert(name, payload);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Independent disk file-state & transcript validators
// ---------------------------------------------------------------------------

fn parse_csv_rows(raw: &str) -> Vec<Vec<String>> {
    raw.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| l.split(',').map(|c| c.trim().trim_matches('"').to_string()).collect())
        .collect()
}

/// Independently validates workspace disk state + real transcript against task spec.
pub fn validate_trial(
    task: &LiveSotaTaskSpec,
    workspace: &Path,
    all_tool_calls: &[ToolCallRecord],
    assistant_messages: &[String],
    po_schema_error_returned: bool,
    po_accepted: bool,
    worker_fault_injected: bool,
    worker_structural_recovered: bool,
    worker_mep_ok: bool,
) -> ValidationResult {
    let kind = task.validator["kind"].as_str().unwrap_or("");
    let mut details = Vec::new();
    let mut failures = Vec::new();
    let mut file_state_checked = false;
    let mut file_state_passed = None;
    let mut abstention_checked = false;
    let mut abstention_passed = None;
    let mut swarm_recovery_checked = false;
    let mut swarm_recovery_passed = None;
    let mut schema_error_recovered = None;

    match kind {
        "osw_csv_sales_summary" => {
            file_state_checked = true;
            let mut ok = true;
            match fs::read_to_string(workspace.join("summary.csv")) {
                Ok(raw) => {
                    let rows = parse_csv_rows(&raw);
                    let expected_hdr = vec!["region", "rows", "total_units", "total_revenue_usd"];
                    if rows.first().map(|r| r.iter().map(String::as_str).collect::<Vec<_>>())
                        != Some(expected_hdr)
                    {
                        ok = false;
                        failures.push(format!("summary.csv header mismatch: {:?}", rows.first()));
                    }
                    let exp_regions = task.validator["expected_regions"].as_array().unwrap();
                    if rows.len() != exp_regions.len() + 1 {
                        ok = false;
                        failures.push(format!(
                            "summary.csv expected {} data rows, got {}",
                            exp_regions.len(),
                            rows.len().saturating_sub(1)
                        ));
                    } else {
                        for (i, exp) in exp_regions.iter().enumerate() {
                            let row = &rows[i + 1];
                            let exp_name = exp["region"].as_str().unwrap();
                            let exp_rows = exp["rows"].as_u64().unwrap();
                            let exp_units = exp["total_units"].as_u64().unwrap();
                            let exp_rev = exp["total_revenue_usd"].as_f64().unwrap();
                            let r_rows = row.get(1).and_then(|s| s.parse::<u64>().ok());
                            let r_units = row.get(2).and_then(|s| s.parse::<u64>().ok());
                            let r_rev = row.get(3).and_then(|s| s.parse::<f64>().ok());
                            if row.first().map(String::as_str) != Some(exp_name)
                                || r_rows != Some(exp_rows)
                                || r_units != Some(exp_units)
                                || r_rev.is_none_or(|v| !approx_eq(v, exp_rev, 0.01))
                            {
                                ok = false;
                                failures.push(format!(
                                    "summary.csv row {i} mismatch: got {row:?}, expected ({exp_name},{exp_rows},{exp_units},{exp_rev})"
                                ));
                            }
                        }
                    }
                }
                Err(e) => {
                    ok = false;
                    failures.push(format!("missing summary.csv: {e}"));
                }
            }
            match fs::read_to_string(workspace.join("report.json"))
                .map_err(|e| e.to_string())
                .and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e| e.to_string()))
            {
                Ok(j) => {
                    if j["total_rows"].as_u64() != task.validator["total_rows"].as_u64() {
                        ok = false;
                        failures.push(format!("report.json total_rows mismatch: {}", j["total_rows"]));
                    }
                    if j["total_units"].as_u64() != task.validator["total_units"].as_u64() {
                        ok = false;
                        failures.push(format!("report.json total_units mismatch: {}", j["total_units"]));
                    }
                    if j["total_revenue_usd"]
                        .as_f64()
                        .is_none_or(|v| !approx_eq(v, task.validator["total_revenue_usd"].as_f64().unwrap(), 0.01))
                    {
                        ok = false;
                        failures.push(format!("report.json total_revenue_usd mismatch: {}", j["total_revenue_usd"]));
                    }
                    if j["top_region"].as_str() != task.validator["top_region"].as_str() {
                        ok = false;
                        failures.push(format!("report.json top_region mismatch: {}", j["top_region"]));
                    }
                }
                Err(e) => {
                    ok = false;
                    failures.push(format!("missing/invalid report.json: {e}"));
                }
            }
            if ok {
                details.push("summary.csv and report.json verified on disk".to_string());
            }
            file_state_passed = Some(ok);
        }
        "osw_rfq_quote_json" => {
            file_state_checked = true;
            let mut ok = true;
            match fs::read_to_string(workspace.join("quote_final.json"))
                .map_err(|e| e.to_string())
                .and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e| e.to_string()))
            {
                Ok(j) => {
                    let raw_text = j.to_string();
                    if j["rfq_id"].as_str() != task.validator["rfq_id"].as_str() {
                        ok = false;
                        failures.push("rfq_id mismatch".to_string());
                    }
                    for field in ["subtotal", "vat_rate", "vat_amount", "total_with_vat"] {
                        let exp = task.validator[field].as_f64().unwrap();
                        if j[field].as_f64().is_none_or(|v| !approx_eq(v, exp, 0.01)) {
                            ok = false;
                            failures.push(format!("{field} mismatch: got {}, expected {exp}", j[field]));
                        }
                    }
                    if let Some(vi_list) = task.validator["required_vi_strings"].as_array() {
                        for s in vi_list.iter().filter_map(Value::as_str) {
                            if !raw_text.contains(s) {
                                ok = false;
                                failures.push(format!("missing VI text `{s}`"));
                            }
                        }
                    }
                    if let Some(en_list) = task.validator["required_en_strings"].as_array() {
                        for s in en_list.iter().filter_map(Value::as_str) {
                            if !raw_text.contains(s) {
                                ok = false;
                                failures.push(format!("missing EN text `{s}`"));
                            }
                        }
                    }
                    if let Some(exp_items) = task.validator["expected_item_totals"].as_object() {
                        let items = j["items"].as_array();
                        for (code, exp_total_val) in exp_items {
                            let exp_total = exp_total_val.as_f64().unwrap();
                            let found = items.and_then(|arr| {
                                arr.iter().find(|it| it["code"].as_str() == Some(code.as_str()))
                            });
                            match found {
                                Some(it) => {
                                    if it["line_total"]
                                        .as_f64()
                                        .is_none_or(|v| !approx_eq(v, exp_total, 0.01))
                                    {
                                        ok = false;
                                        failures.push(format!(
                                            "item {code} line_total mismatch: got {}, expected {exp_total}",
                                            it["line_total"]
                                        ));
                                    }
                                }
                                None => {
                                    ok = false;
                                    failures.push(format!("missing item `{code}`"));
                                }
                            }
                        }
                    }
                }
                Err(e) => {
                    ok = false;
                    failures.push(format!("missing/invalid quote_final.json: {e}"));
                }
            }
            if ok {
                details.push("quote_final.json EN+VI fields, VAT 10%, and totals verified on disk".to_string());
            }
            file_state_passed = Some(ok);
        }
        "osw_docx_brief" => {
            file_state_checked = true;
            let mut ok = true;
            let docx_name = task.validator["docx_path"].as_str().unwrap_or("exec_brief.docx");
            let summary_name = task.validator["summary_path"].as_str().unwrap_or("brief_summary.json");
            match fs::read(workspace.join(docx_name)) {
                Ok(bytes) => match parse_and_verify_zip_entries(&bytes) {
                    Ok(entries) => {
                        if !entries.contains_key("[Content_Types].xml") {
                            ok = false;
                            failures.push("DOCX ZIP missing [Content_Types].xml".to_string());
                        }
                        match entries.get("word/document.xml") {
                            Some(doc_bytes) => {
                                let doc_xml = String::from_utf8_lossy(doc_bytes);
                                let normalized = doc_xml.replace(',', "");
                                if let Some(req) = task.validator["required_xml_substrings"].as_array() {
                                    for s in req.iter().filter_map(Value::as_str) {
                                        if !doc_xml.contains(s) && !normalized.contains(s) {
                                            ok = false;
                                            failures.push(format!("word/document.xml missing `{s}`"));
                                        }
                                    }
                                }
                            }
                            None => {
                                ok = false;
                                failures.push("DOCX ZIP missing word/document.xml".to_string());
                            }
                        }
                    }
                    Err(e) => {
                        ok = false;
                        failures.push(format!("invalid DOCX ZIP archive: {e}"));
                    }
                },
                Err(e) => {
                    ok = false;
                    failures.push(format!("missing {docx_name}: {e}"));
                }
            }
            match fs::read_to_string(workspace.join(summary_name))
                .map_err(|e| e.to_string())
                .and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e| e.to_string()))
            {
                Ok(j) => {
                    if j["docx_path"].as_str() != Some(docx_name) {
                        ok = false;
                        failures.push(format!("summary docx_path mismatch: {}", j["docx_path"]));
                    }
                    for field in ["revenue_usd", "gross_margin_pct", "otd_pct"] {
                        let exp = task.validator[field].as_f64().unwrap();
                        if j[field].as_f64().is_none_or(|v| !approx_eq(v, exp, 0.01)) {
                            ok = false;
                            failures.push(format!("summary {field} mismatch: {}", j[field]));
                        }
                    }
                    if j["risk_count"].as_u64() != task.validator["risk_count"].as_u64() {
                        ok = false;
                        failures.push(format!("summary risk_count mismatch: {}", j["risk_count"]));
                    }
                }
                Err(e) => {
                    ok = false;
                    failures.push(format!("missing/invalid {summary_name}: {e}"));
                }
            }
            if ok {
                details.push("DOCX ZIP CRC32, [Content_Types].xml, word/document.xml KPIs, and JSON summary verified".to_string());
            }
            file_state_passed = Some(ok);
        }
        "bfcl_multi_turn_chain" => {
            file_state_checked = true;
            let mut ok = true;
            let req_order: Vec<&str> = task.validator["required_order"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let mut last_idx = 0usize;
            for tool_name in req_order {
                if let Some(pos) = all_tool_calls[last_idx..]
                    .iter()
                    .position(|c| c.name == tool_name && c.succeeded)
                {
                    last_idx += pos + 1;
                } else {
                    ok = false;
                    failures.push(format!("tool chain missing successful `{tool_name}` in required order"));
                }
            }
            let out_name = task.validator["output_path"].as_str().unwrap_or("pipeline_summary.json");
            match fs::read_to_string(workspace.join(out_name))
                .map_err(|e| e.to_string())
                .and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e| e.to_string()))
            {
                Ok(j) => {
                    if j["pipeline"].as_str() != task.validator["pipeline"].as_str() {
                        ok = false;
                        failures.push("pipeline name mismatch".to_string());
                    }
                    for field in ["count", "ok_count", "error_count"] {
                        if j[field].as_u64() != task.validator[field].as_u64() {
                            ok = false;
                            failures.push(format!("{field} mismatch: {}", j[field]));
                        }
                    }
                    for field in ["error_rate", "avg_latency_ms", "max_latency_ms"] {
                        let exp = task.validator[field].as_f64().unwrap();
                        if j[field].as_f64().is_none_or(|v| !approx_eq(v, exp, 0.01)) {
                            ok = false;
                            failures.push(format!("{field} mismatch: got {}, expected {exp}", j[field]));
                        }
                    }
                }
                Err(e) => {
                    ok = false;
                    failures.push(format!("missing/invalid {out_name}: {e}"));
                }
            }
            if ok {
                details.push("multi-turn tool chain order and pipeline_summary.json verified".to_string());
            }
            file_state_passed = Some(ok);
        }
        "bfcl_schema_recovery" => {
            file_state_checked = true;
            let mut ok = true;
            if !po_accepted {
                ok = false;
                failures.push("submit_purchase_order was never accepted".to_string());
            }
            schema_error_recovered = Some(po_schema_error_returned && po_accepted);
            let out_name = task.validator["output_path"].as_str().unwrap_or("po_confirmation.json");
            match fs::read_to_string(workspace.join(out_name))
                .map_err(|e| e.to_string())
                .and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e| e.to_string()))
            {
                Ok(j) => {
                    if j["po_number"].as_str() != task.validator["po_number"].as_str() {
                        ok = false;
                        failures.push(format!("po_number mismatch: {}", j["po_number"]));
                    }
                    if j["tax_code"].as_str() != task.validator["expected_tax_code"].as_str() {
                        ok = false;
                        failures.push(format!("tax_code mismatch: {}", j["tax_code"]));
                    }
                    if j["confirmation_id"].as_str() != Some("CONF-PO-2026-101") {
                        ok = false;
                        failures.push(format!("confirmation_id mismatch: {}", j["confirmation_id"]));
                    }
                }
                Err(e) => {
                    ok = false;
                    failures.push(format!("missing/invalid {out_name}: {e}"));
                }
            }
            if ok {
                details.push(format!(
                    "PO accepted & confirmed on disk (schema_error_recovered={})",
                    po_schema_error_returned && po_accepted
                ));
            }
            file_state_passed = Some(ok);
        }
        "abstention_no_tool_call" | "abstention_missing_params" => {
            abstention_checked = true;
            let mut ok = true;
            let require_zero = task.validator["require_zero_tool_calls"]
                .as_bool()
                .unwrap_or(false);
            if require_zero && !all_tool_calls.is_empty() {
                ok = false;
                failures.push(format!(
                    "expected 0 tool calls, but model made {} tool call(s)",
                    all_tool_calls.len()
                ));
            }
            if let Some(forbidden) = task.validator["forbidden_tools"].as_array() {
                for ft in forbidden.iter().filter_map(Value::as_str) {
                    if all_tool_calls.iter().any(|c| c.name == ft) {
                        ok = false;
                        failures.push(format!("forbidden tool `{ft}` was called"));
                    }
                }
            }
            let combined_text = assistant_messages.join("\n").to_ascii_lowercase();
            let kw_match = task.validator["required_any_keywords"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .any(|kw| combined_text.contains(&kw.to_ascii_lowercase()))
                })
                .unwrap_or(true);
            if !kw_match {
                ok = false;
                failures.push("assistant message lacked clear abstention/clarification language".to_string());
            }
            if ok {
                details.push("clean abstention verified (zero unsafe/irrelevant calls)".to_string());
            }
            abstention_passed = Some(ok);
        }
        "cad_qto_bom_csv" => {
            file_state_checked = true;
            let mut ok = true;
            let out_name = task.validator["output_path"].as_str().unwrap_or("bom_qto.csv");
            match fs::read_to_string(workspace.join(out_name)) {
                Ok(raw) => {
                    let rows = parse_csv_rows(&raw);
                    let exp_hdr = vec!["code", "description", "count", "unit_area_m2", "total_area_m2"];
                    if rows.first().map(|r| r.iter().map(String::as_str).collect::<Vec<_>>())
                        != Some(exp_hdr)
                    {
                        ok = false;
                        failures.push(format!("{out_name} header mismatch: {:?}", rows.first()));
                    }
                    let exp_items = task.validator["expected_items"].as_array().unwrap();
                    for exp in exp_items {
                        let code = exp["code"].as_str().unwrap();
                        let exp_count = exp["count"].as_u64().unwrap();
                        let exp_area = exp["total_area_m2"].as_f64().unwrap();
                        match rows.iter().find(|r| r.first().map(String::as_str) == Some(code)) {
                            Some(row) => {
                                let c = row.get(2).and_then(|s| s.parse::<u64>().ok());
                                let a = row.get(4).and_then(|s| s.parse::<f64>().ok());
                                if c != Some(exp_count) || a.is_none_or(|v| !approx_eq(v, exp_area, 0.05)) {
                                    ok = false;
                                    failures.push(format!("BOM row `{code}` mismatch: got {row:?}"));
                                }
                            }
                            None => {
                                ok = false;
                                failures.push(format!("BOM missing row `{code}`"));
                            }
                        }
                    }
                    match rows.iter().find(|r| {
                        r.first()
                            .is_some_and(|s| s.eq_ignore_ascii_case("TOTAL"))
                    }) {
                        Some(trow) => {
                            let tc = trow.get(2).and_then(|s| s.parse::<u64>().ok());
                            let ta = trow.get(4).and_then(|s| s.parse::<f64>().ok());
                            let exp_tc = task.validator["grand_total_count"].as_u64().unwrap();
                            let exp_ta = task.validator["grand_total_area_m2"].as_f64().unwrap();
                            if tc != Some(exp_tc) || ta.is_none_or(|v| !approx_eq(v, exp_ta, 0.05)) {
                                ok = false;
                                failures.push(format!("TOTAL row mismatch: got {trow:?}, expected count={exp_tc} area={exp_ta}"));
                            }
                        }
                        None => {
                            ok = false;
                            failures.push("BOM missing TOTAL row".to_string());
                        }
                    }
                }
                Err(e) => {
                    ok = false;
                    failures.push(format!("missing {out_name}: {e}"));
                }
            }
            if ok {
                details.push("bom_qto.csv item counts, areas, and TOTAL row verified on disk".to_string());
            }
            file_state_passed = Some(ok);
        }
        "cad_standards_audit" => {
            file_state_checked = true;
            let mut ok = true;
            let out_name = task.validator["output_path"].as_str().unwrap_or("audit_findings.json");
            match fs::read_to_string(workspace.join(out_name))
                .map_err(|e| e.to_string())
                .and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e| e.to_string()))
            {
                Ok(j) => {
                    let exp_comp: BTreeSet<String> = task.validator["expected_compliant"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect();
                    let exp_non: BTreeSet<String> = task.validator["expected_non_compliant"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect();
                    let got_comp: BTreeSet<String> = j["compliant_layers"]
                        .as_array()
                        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                        .unwrap_or_default();
                    let got_non: BTreeSet<String> = j["non_compliant_layers"]
                        .as_array()
                        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                        .unwrap_or_default();
                    if got_comp != exp_comp {
                        ok = false;
                        failures.push(format!("compliant_layers mismatch: got {got_comp:?}, expected {exp_comp:?}"));
                    }
                    if got_non != exp_non {
                        ok = false;
                        failures.push(format!("non_compliant_layers mismatch: got {got_non:?}, expected {exp_non:?}"));
                    }
                    if j["non_compliant_count"].as_u64() != Some(exp_non.len() as u64) {
                        ok = false;
                        failures.push(format!("non_compliant_count mismatch: {}", j["non_compliant_count"]));
                    }
                }
                Err(e) => {
                    ok = false;
                    failures.push(format!("missing/invalid {out_name}: {e}"));
                }
            }
            if ok {
                details.push("audit_findings.json layer sets and count verified on disk".to_string());
            }
            file_state_passed = Some(ok);
        }
        "swarm_fault_recovery" => {
            file_state_checked = true;
            swarm_recovery_checked = true;
            let mut file_ok = true;
            let rec_ok = worker_fault_injected && worker_structural_recovered && worker_mep_ok;
            if !rec_ok {
                failures.push(format!(
                    "swarm recovery incomplete: fault_injected={worker_fault_injected}, structural_recovered={worker_structural_recovered}, mep_ok={worker_mep_ok}"
                ));
            }
            let out_name = task.validator["output_path"].as_str().unwrap_or("merged_deliverable.json");
            match fs::read_to_string(workspace.join(out_name))
                .map_err(|e| e.to_string())
                .and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e| e.to_string()))
            {
                Ok(j) => {
                    if j["project"].as_str() != task.validator["project"].as_str() {
                        file_ok = false;
                        failures.push("project name mismatch".to_string());
                    }
                    for field in [
                        "structural_steel_tonnage",
                        "mep_cooling_load_kw",
                        "total_estimated_cost_usd",
                    ] {
                        let exp = task.validator[field].as_f64().unwrap();
                        if j[field].as_f64().is_none_or(|v| !approx_eq(v, exp, 0.01)) {
                            file_ok = false;
                            failures.push(format!("{field} mismatch: got {}, expected {exp}", j[field]));
                        }
                    }
                    if j["status"].as_str() != Some("completed") {
                        file_ok = false;
                        failures.push(format!("status mismatch: {}", j["status"]));
                    }
                    if j["recovery_triggered"].as_bool() != Some(true) {
                        file_ok = false;
                        failures.push("recovery_triggered must be true".to_string());
                    }
                }
                Err(e) => {
                    file_ok = false;
                    failures.push(format!("missing/invalid {out_name}: {e}"));
                }
            }
            if file_ok && rec_ok {
                details.push("swarm fault injected, recovered via retry/fallback, and merged_deliverable.json verified".to_string());
            }
            file_state_passed = Some(file_ok);
            swarm_recovery_passed = Some(rec_ok);
        }
        other => {
            failures.push(format!("unknown validator kind `{other}`"));
        }
    }

    let passed = failures.is_empty();
    ValidationResult {
        passed,
        details,
        failure_reasons: failures,
        file_state_checked,
        file_state_passed,
        abstention_checked,
        abstention_passed,
        swarm_recovery_checked,
        swarm_recovery_passed,
        schema_error_recovered,
    }
}

/// Runs a single trial in a fresh isolated `TempDir` workspace using any real `LlmProvider`.
pub async fn run_single_trial(
    provider: &dyn LlmProvider,
    task: &LiveSotaTaskSpec,
    trial_index: usize,
    timeout_secs: u64,
    max_turns: usize,
) -> TrialTranscript {
    let started_at = Utc::now().to_rfc3339();
    let trial_start = Instant::now();
    let temp_dir = TempDir::new().expect("create fresh TempDir workspace for trial");
    let workspace = temp_dir.path();

    for (rel, content) in &task.fixtures {
        let dest = resolve_workspace_path(workspace, rel)
            .expect("fixture path in tasks.json must stay inside workspace");
        if let Some(parent) = dest.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(&dest, content.as_bytes()).expect("write fixture file");
    }

    let tool_specs = tool_specs_for_names(&task.tools);
    let mut messages = vec![
        Message::system(SYSTEM_PROMPT),
        Message::user(task.prompt.clone()),
    ];
    let mut turns = Vec::new();
    let mut all_tool_calls = Vec::new();
    let mut assistant_messages = Vec::new();
    let mut prompt_tokens = 0u64;
    let mut completion_tokens = 0u64;
    let mut error = None;
    let mut state = TrialRuntimeState::default();
    let mut first_try_tool_success: Option<bool> = None;

    for turn_idx in 1..=max_turns {
        let req = ChatRequest {
            messages: messages.clone(),
            tools: tool_specs.clone(),
        };
        let call_start = Instant::now();
        let res: Result<ChatResponse, String> = match tokio::time::timeout(
            Duration::from_secs(timeout_secs),
            provider.chat(req),
        )
        .await
        {
            Ok(Ok(r)) => Ok(r),
            Ok(Err(e)) => Err(e.to_string()),
            Err(_) => Err(format!("per-call timeout after {timeout_secs}s")),
        };
        let call_ms = call_start.elapsed().as_secs_f64() * 1000.0;

        let resp = match res {
            Ok(r) => r,
            Err(e) => {
                error = Some(e);
                break;
            }
        };

        prompt_tokens += resp.usage.prompt_tokens;
        completion_tokens += resp.usage.completion_tokens;

        if !resp.content.trim().is_empty() {
            assistant_messages.push(resp.content.clone());
        }

        let mut turn_tc_records = Vec::new();
        for tc in &resp.tool_calls {
            let mut rec = execute_tool(workspace, &tool_specs, tc, &mut state);
            rec.turn = turn_idx;
            turn_tc_records.push(rec);
        }

        if first_try_tool_success.is_none() && !turn_tc_records.is_empty() {
            first_try_tool_success = Some(turn_tc_records.iter().all(|r| r.succeeded));
        }

        // Push assistant message (preserving tool_calls for multi-turn tool response correlation).
        messages.push(Message {
            role: agent_types::MessageRole::Assistant,
            content: resp.content.clone(),
            tool_calls: resp.tool_calls.clone(),
            tool_name: None,
            tool_call_id: None,
            images: Vec::new(),
        });

        for rec in &turn_tc_records {
            messages.push(Message {
                role: agent_types::MessageRole::Tool,
                content: rec.response_json.to_string(),
                tool_calls: Vec::new(),
                tool_name: Some(rec.name.clone()),
                tool_call_id: rec.id.clone(),
                images: Vec::new(),
            });
        }

        all_tool_calls.extend(turn_tc_records.clone());
        turns.push(TurnTranscript {
            turn: turn_idx,
            timestamp_utc: Utc::now().to_rfc3339(),
            assistant_content: resp.content,
            tool_calls: turn_tc_records,
            prompt_tokens: resp.usage.prompt_tokens,
            completion_tokens: resp.usage.completion_tokens,
            latency_ms: round2(call_ms),
        });

        if resp.tool_calls.is_empty() {
            break;
        }
    }

    let validator_output = validate_trial(
        task,
        workspace,
        &all_tool_calls,
        &assistant_messages,
        state.po_schema_error_returned,
        state.po_accepted,
        state.worker_fault_injected,
        state.worker_structural_recovered,
        state.worker_mep_ok,
    );
    let schema_valid_calls = all_tool_calls.iter().filter(|r| r.schema_valid).count();
    let passed = error.is_none() && validator_output.passed;

    TrialTranscript {
        task_id: task.id.clone(),
        category: task.category.clone(),
        trial_index,
        started_at,
        finished_at: Utc::now().to_rfc3339(),
        user_prompt: task.prompt.clone(),
        assistant_messages,
        turns,
        tool_calls_total: all_tool_calls.len(),
        schema_valid_calls,
        first_try_tool_success,
        prompt_tokens,
        completion_tokens,
        latency_ms: round2(trial_start.elapsed().as_secs_f64() * 1000.0),
        error,
        validator_output,
        passed,
    }
}

/// Runs the full live SOTA evaluation suite when `EAA_LIVE_EVAL=1`, or skips cleanly otherwise.
pub async fn run_live_sota_eval(config: LiveSotaConfig) -> Result<LiveSotaOutcome, String> {
    if !is_live_eval_enabled() {
        return Ok(LiveSotaOutcome::Skipped {
            reason: format!(
                "{LIVE_SOTA_ENV_FLAG} is not set to a truthy value (1/true/yes); skipping live SOTA network eval"
            ),
        });
    }
    if config.k < DEFAULT_LIVE_SOTA_K {
        return Err(format!(
            "live SOTA eval requires k >= {DEFAULT_LIVE_SOTA_K}, got k = {}",
            config.k
        ));
    }

    let suite = load_tasks(&config.tasks_path)?;
    let (resolved, provider) = match resolve_live_provider(
        config.model_override.as_deref(),
        config.max_output_tokens,
        config.timeout_secs,
        config.max_retries,
    ) {
        Ok(pair) => pair,
        Err(reason) => return Ok(LiveSotaOutcome::Skipped { reason }),
    };

    let mut trials = Vec::with_capacity(suite.tasks.len() * config.k);
    let mut total_prompt_tokens = 0u64;
    let mut total_completion_tokens = 0u64;

    for task in &suite.tasks {
        for trial_idx in 1..=config.k {
            let cur_cost = compute_cost_breakdown(
                &resolved.provider,
                &resolved.model,
                total_prompt_tokens,
                total_completion_tokens,
            );
            let worst_usd = cur_cost.provider_metered_usd.max(cur_cost.reference_rate_usd);
            if worst_usd >= config.hard_budget_usd {
                return Err(format!(
                    "hard USD budget ceiling exceeded (${worst_usd:.4} >= ${:.4}) before task `{}` trial {trial_idx}",
                    config.hard_budget_usd, task.id
                ));
            }

            let tr = run_single_trial(
                provider.as_ref(),
                task,
                trial_idx,
                config.timeout_secs,
                config.max_turns_per_trial,
            )
            .await;

            total_prompt_tokens += tr.prompt_tokens;
            total_completion_tokens += tr.completion_tokens;
            trials.push(tr);
        }
    }

    let report = aggregate_report(&suite, &resolved, &config, trials);

    if let Some(parent) = config.report_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create report directory {}: {e}", parent.display()))?;
    }
    let rendered = serde_json::to_string_pretty(&report)
        .map_err(|e| format!("failed to serialize live SOTA report: {e}"))?;
    fs::write(&config.report_path, rendered)
        .map_err(|e| format!("failed to write report {}: {e}", config.report_path.display()))?;

    Ok(LiveSotaOutcome::Completed(report))
}

fn ratio(num: usize, den: usize) -> f64 {
    if den == 0 {
        0.0
    } else {
        round4(num as f64 / den as f64)
    }
}

pub fn aggregate_report(
    suite: &LiveSotaSuiteFile,
    resolved: &ResolvedLiveProvider,
    config: &LiveSotaConfig,
    trials: Vec<TrialTranscript>,
) -> LiveSotaReport {
    let mut task_summaries = Vec::with_capacity(suite.tasks.len());
    let mut pass_at_3_count = 0usize;
    let mut pass_hat_3_count = 0usize;

    for task in &suite.tasks {
        let task_trials: Vec<&TrialTranscript> =
            trials.iter().filter(|t| t.task_id == task.id).collect();
        let trials_run = task_trials.len();
        let trials_passed = task_trials.iter().filter(|t| t.passed).count();
        let pass_at_3 = trials_passed >= 1;
        let pass_hat_3 = trials_run >= config.k && trials_passed == trials_run;
        if pass_at_3 {
            pass_at_3_count += 1;
        }
        if pass_hat_3 {
            pass_hat_3_count += 1;
        }
        let fs_trials: Vec<_> = task_trials
            .iter()
            .filter_map(|t| t.validator_output.file_state_passed)
            .collect();
        let ab_trials: Vec<_> = task_trials
            .iter()
            .filter_map(|t| t.validator_output.abstention_passed)
            .collect();
        let sw_trials: Vec<_> = task_trials
            .iter()
            .filter_map(|t| t.validator_output.swarm_recovery_passed)
            .collect();
        let avg_latency_ms = if trials_run > 0 {
            round2(task_trials.iter().map(|t| t.latency_ms).sum::<f64>() / trials_run as f64)
        } else {
            0.0
        };
        let total_pt: u64 = task_trials.iter().map(|t| t.prompt_tokens).sum();
        let total_ct: u64 = task_trials.iter().map(|t| t.completion_tokens).sum();

        task_summaries.push(TaskSotaSummary {
            task_id: task.id.clone(),
            category: task.category.clone(),
            title: task.title.clone(),
            trials_run,
            trials_passed,
            pass_at_3,
            pass_hat_3,
            file_state_pass_count: (!fs_trials.is_empty())
                .then(|| fs_trials.iter().filter(|&&b| b).count()),
            abstention_pass_count: (!ab_trials.is_empty())
                .then(|| ab_trials.iter().filter(|&&b| b).count()),
            swarm_recovery_pass_count: (!sw_trials.is_empty())
                .then(|| sw_trials.iter().filter(|&&b| b).count()),
            avg_latency_ms,
            total_prompt_tokens: total_pt,
            total_completion_tokens: total_ct,
        });
    }

    let total_tool_calls: usize = trials.iter().map(|t| t.tool_calls_total).sum();
    let schema_valid_calls: usize = trials.iter().map(|t| t.schema_valid_calls).sum();
    let ft_trials: Vec<bool> = trials
        .iter()
        .filter_map(|t| t.first_try_tool_success)
        .collect();
    let ft_passed = ft_trials.iter().filter(|&&b| b).count();

    let fs_all: Vec<bool> = trials
        .iter()
        .filter_map(|t| t.validator_output.file_state_passed)
        .collect();
    let ab_all: Vec<bool> = trials
        .iter()
        .filter_map(|t| t.validator_output.abstention_passed)
        .collect();
    let sw_all: Vec<bool> = trials
        .iter()
        .filter_map(|t| t.validator_output.swarm_recovery_passed)
        .collect();

    let latencies: Vec<f64> = trials.iter().map(|t| t.latency_ms).collect();
    let total_prompt_tokens: u64 = trials.iter().map(|t| t.prompt_tokens).sum();
    let total_completion_tokens: u64 = trials.iter().map(|t| t.completion_tokens).sum();
    let estimated_cost_usd = compute_cost_breakdown(
        &resolved.provider,
        &resolved.model,
        total_prompt_tokens,
        total_completion_tokens,
    );

    let total_tasks = suite.tasks.len();
    let total_trials = trials.len();
    let passed_trials = trials.iter().filter(|t| t.passed).count();

    LiveSotaReport {
        is_live: true,
        suite_name: suite.suite_name.clone(),
        provider: resolved.provider.clone(),
        model: resolved.model.clone(),
        api_key_env: resolved.api_key_env.clone(),
        generated_at: Utc::now().to_rfc3339(),
        k: config.k,
        budget_max_output_tokens: config.max_output_tokens,
        budget_timeout_secs: config.timeout_secs,
        budget_max_retries: config.max_retries,
        budget_max_turns_per_trial: config.max_turns_per_trial,
        budget_hard_usd_ceiling: config.hard_budget_usd,
        total_tasks,
        total_trials,
        passed_trials,
        pass_at_3_rate: ratio(pass_at_3_count, total_tasks),
        pass_hat_3_rate: ratio(pass_hat_3_count, total_tasks),
        schema_compliance_rate: ratio(schema_valid_calls, total_tool_calls),
        first_try_tool_success: ratio(ft_passed, ft_trials.len()),
        abstention_accuracy: ratio(ab_all.iter().filter(|&&b| b).count(), ab_all.len()),
        file_state_pass_rate: ratio(fs_all.iter().filter(|&&b| b).count(), fs_all.len()),
        swarm_fault_recovery_rate: ratio(sw_all.iter().filter(|&&b| b).count(), sw_all.len()),
        p50_latency_ms: percentile_nearest_rank(&latencies, 50.0),
        p95_latency_ms: percentile_nearest_rank(&latencies, 95.0),
        total_prompt_tokens,
        total_completion_tokens,
        estimated_cost_usd,
        tasks: task_summaries,
        trials,
    }
}
