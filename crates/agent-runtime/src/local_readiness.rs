use std::collections::HashSet;
use std::time::Duration;

use agent_types::AppConfig;
use chrono::Utc;
use llm_gateway::is_web_model_alias;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_OLLAMA_URL: &str = "http://127.0.0.1:11434";
pub const DEFAULT_LLAMACPP_URL: &str = "http://127.0.0.1:8080";
pub const DEFAULT_VLLM_URL: &str = "http://127.0.0.1:8000";

pub const MIN_NUM_CTX_AGENT_LOOP: u32 = 8_192;
pub const MIN_NUM_CTX_SWARM: u32 = 16_384;
pub const DEFAULT_LOCAL_PROBE_TIMEOUT_MS: u64 = 1_800;
const MAX_OLLAMA_SHOW_PROBES: usize = 8;

pub const WEB_LLM_READY_NOTE_VI: &str =
    "Web LLM ($0) — Gemini Web, ChatGPT Web, Claude Web — hoạt động bình thường ngay lập tức, không cần cài Ollama.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GpuVendor {
    Intel,
    Amd,
    Nvidia,
    Apple,
    Other,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuInfo {
    pub name: String,
    pub vendor: GpuVendor,
    pub vram_mb: Option<u64>,
    pub vram_gb: Option<f64>,
    pub is_discrete: bool,
    pub is_unified_memory: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HardwareProfile {
    pub os: String,
    pub cpu_brand: String,
    pub logical_cores: usize,
    pub total_ram_mb: u64,
    pub available_ram_mb: Option<u64>,
    pub total_ram_gb: f64,
    pub available_ram_gb: Option<f64>,
    pub gpus: Vec<GpuInfo>,
    pub max_discrete_vram_mb: Option<u64>,
    pub has_discrete_gpu: bool,
}

impl HardwareProfile {
    pub fn from_raw(
        os: impl Into<String>,
        cpu_brand: impl Into<String>,
        logical_cores: usize,
        total_ram_mb: u64,
        available_ram_mb: Option<u64>,
        gpus: Vec<GpuInfo>,
    ) -> Self {
        let max_discrete_vram_mb = gpus
            .iter()
            .filter(|g| g.is_discrete)
            .filter_map(|g| g.vram_mb)
            .max();
        let has_discrete_gpu = gpus.iter().any(|g| g.is_discrete);
        Self {
            os: os.into(),
            cpu_brand: cpu_brand.into(),
            logical_cores: logical_cores.max(1),
            total_ram_mb,
            available_ram_mb,
            total_ram_gb: mb_to_gb_1dp(total_ram_mb),
            available_ram_gb: available_ram_mb.map(mb_to_gb_1dp),
            gpus,
            max_discrete_vram_mb,
            has_discrete_gpu,
        }
    }

    pub fn has_unified_high_memory(&self) -> bool {
        self.gpus.iter().any(|g| g.is_unified_memory) && self.total_ram_mb >= 48_000
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalRuntimeKind {
    Ollama,
    LlamaCpp,
    Vllm,
    OpenAiCompatible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalRuntimeStatusKind {
    Running,
    NotRunning,
    NotInstalled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalModelInfo {
    pub id: String,
    pub name: String,
    pub runtime: LocalRuntimeKind,
    pub size_bytes: Option<u64>,
    pub parameter_size: Option<String>,
    pub quantization: Option<String>,
    pub supports_native_tool_calling: bool,
    pub tool_calling_source: String,
    pub default_num_ctx: Option<u32>,
    pub supports_vision: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalRuntimeEndpointStatus {
    pub kind: LocalRuntimeKind,
    pub name: String,
    pub url: String,
    pub installed: Option<bool>,
    pub version: Option<String>,
    pub status: LocalRuntimeStatusKind,
    pub models: Vec<LocalModelInfo>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalReadinessPreset {
    pub id: String,
    pub label: String,
    pub recommended_default_mode: String,
    pub recommended_model_tier: String,
    pub recommended_vision_tier: Option<String>,
    pub recommended_num_ctx_min: u32,
    pub recommended_num_ctx_max: u32,
    pub recommended_web_models: Vec<String>,
    pub web_llm_note: String,
    pub rationale: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NumCtxWarning {
    pub scope: String,
    pub model: String,
    pub active_num_ctx: u32,
    pub recommended_min_ctx: u32,
    pub severity: String,
    pub message: String,
}

#[derive(Debug, Clone, Default)]
pub struct LocalReadinessProbeOptions {
    pub hardware: Option<HardwareProfile>,
    pub ollama_url: Option<String>,
    pub llamacpp_url: Option<String>,
    pub vllm_url: Option<String>,
    pub extra_local_urls: Vec<String>,
    pub check_ollama_cli: bool,
    pub timeout_ms: u64,
    pub active_provider: Option<String>,
    pub active_model: Option<String>,
    pub active_base_url: Option<String>,
    pub active_num_ctx: Option<u32>,
}

impl LocalReadinessProbeOptions {
    pub fn from_config(cfg: &AppConfig) -> Self {
        let mut extra_local_urls = Vec::new();
        let active_url = cfg.llm.base_url.trim();
        if is_local_loopback_url(active_url) {
            extra_local_urls.push(normalize_base_url(active_url));
        }
        for route in &cfg.gateway.routes {
            if !route.enabled {
                continue;
            }
            if let Some(url) = route.base_url.as_deref().map(str::trim)
                && is_local_loopback_url(url)
            {
                let norm = normalize_base_url(url);
                if !extra_local_urls.iter().any(|u| u.eq_ignore_ascii_case(&norm)) {
                    extra_local_urls.push(norm);
                }
            }
        }

        let ollama_url = if is_ollama_provider(&cfg.llm.provider)
            && is_local_loopback_url(&cfg.llm.base_url)
        {
            Some(normalize_base_url(&cfg.llm.base_url))
        } else {
            Some(DEFAULT_OLLAMA_URL.to_string())
        };

        Self {
            hardware: None,
            ollama_url,
            llamacpp_url: Some(DEFAULT_LLAMACPP_URL.to_string()),
            vllm_url: Some(DEFAULT_VLLM_URL.to_string()),
            extra_local_urls,
            check_ollama_cli: true,
            timeout_ms: DEFAULT_LOCAL_PROBE_TIMEOUT_MS,
            active_provider: Some(cfg.llm.provider.clone()),
            active_model: Some(cfg.llm.model.clone()),
            active_base_url: Some(cfg.llm.base_url.clone()),
            active_num_ctx: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalReadinessReport {
    pub checked_at: String,
    pub hardware: HardwareProfile,
    pub runtimes: Vec<LocalRuntimeEndpointStatus>,
    pub preset: LocalReadinessPreset,
    pub active_provider: String,
    pub active_model: String,
    pub is_active_local: bool,
    pub is_active_web_llm: bool,
    pub active_num_ctx: Option<u32>,
    pub num_ctx_warnings: Vec<NumCtxWarning>,
    pub any_local_runtime_running: bool,
    pub available_local_models_count: usize,
    pub web_llm_ready_note: String,
}

fn mb_to_gb_1dp(mb: u64) -> f64 {
    ((mb as f64 / 1024.0) * 10.0).round() / 10.0
}

fn normalize_base_url(raw: &str) -> String {
    raw.trim()
        .trim_end_matches('/')
        .trim_end_matches("/v1")
        .trim_end_matches("/api")
        .trim_end_matches('/')
        .to_string()
}

pub fn is_local_loopback_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let Some(rest) = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))
    else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let authority = authority.split('?').next().unwrap_or("");
    let authority = authority.split('#').next().unwrap_or("");
    // Strip optional userinfo@
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, hp)| hp)
        .unwrap_or(authority);
    let host = if host_port.starts_with('[') {
        host_port
            .split(']')
            .next()
            .unwrap_or("")
            .trim_start_matches('[')
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "0.0.0.0")
}

fn is_ollama_provider(provider: &str) -> bool {
    let p = provider.trim().to_ascii_lowercase();
    p == "ollama_local" || p == "local_bridge" || p == "ollama"
}

pub fn is_web_llm_active(provider: &str, model: &str) -> bool {
    let p = provider.trim().to_ascii_lowercase();
    if matches!(p.as_str(), "chatgpt_web" | "claude_web" | "gemini_web" | "web_account") {
        return true;
    }
    is_web_model_alias(model) || is_web_model_alias(provider)
}

pub fn is_local_model_active(provider: &str, model: &str, base_url: Option<&str>) -> bool {
    if is_web_llm_active(provider, model) {
        return false;
    }
    let p = provider.trim().to_ascii_lowercase();
    if matches!(
        p.as_str(),
        "scripted" | "ollama_cloud" | "openai" | "anthropic" | "gemini"
    ) {
        return base_url.is_some_and(|u| is_local_loopback_url(u) && p == "openai");
    }
    if matches!(p.as_str(), "ollama_local" | "local_bridge" | "llamacpp" | "vllm") {
        return true;
    }
    base_url.is_some_and(is_local_loopback_url)
}

pub fn detect_gpu_vendor(name: &str) -> GpuVendor {
    let lower = name.to_ascii_lowercase();
    if lower.contains("nvidia")
        || lower.contains("geforce")
        || lower.contains("rtx")
        || lower.contains("gtx")
        || lower.contains("quadro")
        || lower.contains("tesla")
    {
        GpuVendor::Nvidia
    } else if lower.contains("intel")
        || lower.contains("iris")
        || lower.contains("uhd")
        || lower.contains("arc ")
    {
        GpuVendor::Intel
    } else if lower.contains("amd")
        || lower.contains("radeon")
        || lower.contains("ati ")
    {
        GpuVendor::Amd
    } else if lower.contains("apple") || lower.contains("m1") || lower.contains("m2") || lower.contains("m3") || lower.contains("m4") {
        GpuVendor::Apple
    } else {
        GpuVendor::Other
    }
}

pub fn infer_gpu_is_discrete(vendor: GpuVendor, name: &str, vram_mb: Option<u64>) -> bool {
    let lower = name.to_ascii_lowercase();
    match vendor {
        GpuVendor::Nvidia => true,
        GpuVendor::Apple => false,
        GpuVendor::Intel => {
            // Intel Arc A-series / B-series desktop GPUs are discrete; Arc 130T/140T/140V, Iris, UHD are integrated.
            if lower.contains("iris")
                || lower.contains("uhd")
                || lower.contains("hd graphics")
                || lower.contains("arc 130")
                || lower.contains("arc 140")
                || lower.contains("arc graphics")
            {
                return false;
            }
            if lower.contains("arc a") || lower.contains("arc b") || lower.contains("arc pro") {
                return true;
            }
            false
        }
        GpuVendor::Amd => {
            if lower.contains("radeon(tm) graphics")
                || lower.contains("radeon graphics")
                || lower.contains("780m")
                || lower.contains("760m")
                || lower.contains("680m")
                || lower.contains("890m")
                || lower.contains("880m")
                || lower.contains("vega")
            {
                return false;
            }
            if lower.contains("rx ")
                || lower.contains("radeon pro")
                || lower.contains("instinct")
                || vram_mb.is_some_and(|v| v >= 6_000)
            {
                return true;
            }
            false
        }
        GpuVendor::Other => vram_mb.is_some_and(|v| v >= 8_000),
    }
}

pub fn recommend_preset(hw: &HardwareProfile) -> LocalReadinessPreset {
    let web_models = vec![
        "web/gemini-default".to_string(),
        "web/chatgpt-default".to_string(),
        "web/claude-default".to_string(),
    ];

    if hw.max_discrete_vram_mb.is_some_and(|v| v >= 24_000) || hw.has_unified_high_memory() {
        let memory_desc = if hw.has_unified_high_memory() {
            format!("{:.1} GB bộ nhớ hợp nhất", hw.total_ram_gb)
        } else {
            let vram_gb = hw
                .max_discrete_vram_mb
                .map(mb_to_gb_1dp)
                .unwrap_or(24.0);
            format!("{vram_gb:.1} GB VRAM rời")
        };
        return LocalReadinessPreset {
            id: "high_vram_moe_27b_35b".to_string(),
            label: "Máy mạnh (≥24 GB VRAM / ≥48 GB Unified) — Local 27B–35B MoE".to_string(),
            recommended_default_mode: "local_moe".to_string(),
            recommended_model_tier: "27B–35B MoE (Q4)".to_string(),
            recommended_vision_tier: Some("12B Vision (tùy chọn)".to_string()),
            recommended_num_ctx_min: 16_384,
            recommended_num_ctx_max: 32_768,
            recommended_web_models: web_models,
            web_llm_note: "Web LLM ($0) vẫn luôn sẵn sàng để kết hợp hoặc dự phòng khi cần."
                .to_string(),
            rationale: format!(
                "Phát hiện {memory_desc}: đủ chạy tốt model 27B–35B MoE ở num_ctx 16k–32k kèm model Vision 12B tùy chọn."
            ),
        };
    }

    if hw.max_discrete_vram_mb.is_some_and(|v| v >= 12_000) {
        let vram_gb = hw
            .max_discrete_vram_mb
            .map(mb_to_gb_1dp)
            .unwrap_or(12.0);
        return LocalReadinessPreset {
            id: "mid_vram_7b_14b".to_string(),
            label: "Máy tầm trung (12–23 GB VRAM) — Local 7B–14B Q4".to_string(),
            recommended_default_mode: "local_mid".to_string(),
            recommended_model_tier: "7B–14B Q4".to_string(),
            recommended_vision_tier: Some("7B–8B Vision (tùy chọn)".to_string()),
            recommended_num_ctx_min: 8_192,
            recommended_num_ctx_max: 16_384,
            recommended_web_models: web_models,
            web_llm_note: "Web LLM ($0) vẫn luôn sẵn sàng khi chạy tác vụ Swarm phức tạp hoặc cần suy luận dài."
                .to_string(),
            rationale: format!(
                "Phát hiện GPU rời {vram_gb:.1} GB VRAM: phù hợp chạy local 7B–14B Q4 với num_ctx 8k–16k."
            ),
        };
    }

    let gpu_desc = hw
        .gpus
        .first()
        .map(|g| {
            if let Some(v) = g.vram_gb {
                format!("{} ({v:.1} GB)", g.name)
            } else {
                g.name.clone()
            }
        })
        .unwrap_or_else(|| "GPU tích hợp / không xác định".to_string());

    LocalReadinessPreset {
        id: "web_llm_default_slm_optional".to_string(),
        label: "Khuyên dùng: Web LLM ($0) — không cần cài Ollama".to_string(),
        recommended_default_mode: "web_llm".to_string(),
        recommended_model_tier: "3B–8B Q4 (SLM cục bộ tùy chọn)".to_string(),
        recommended_vision_tier: None,
        recommended_num_ctx_min: 8_192,
        recommended_num_ctx_max: 12_288,
        recommended_web_models: web_models,
        web_llm_note: WEB_LLM_READY_NOTE_VI.to_string(),
        rationale: format!(
            "Cấu hình {:.1} GB RAM / {} phù hợp dùng Web LLM ($0) làm mặc định để đạt chất lượng cao và không tốn RAM; nếu muốn chạy offline có thể chọn SLM nhẹ 3B–8B Q4 (num_ctx 8k–12k).",
            hw.total_ram_gb, gpu_desc
        ),
    }
}

pub fn build_num_ctx_warnings(
    active_provider: &str,
    active_model: &str,
    active_base_url: Option<&str>,
    active_num_ctx: Option<u32>,
) -> Vec<NumCtxWarning> {
    if !is_local_model_active(active_provider, active_model, active_base_url) {
        return Vec::new();
    }
    let Some(num_ctx) = active_num_ctx else {
        return Vec::new();
    };
    let mut warnings = Vec::new();
    if num_ctx < MIN_NUM_CTX_AGENT_LOOP {
        warnings.push(NumCtxWarning {
            scope: "agent_loop".to_string(),
            model: active_model.to_string(),
            active_num_ctx: num_ctx,
            recommended_min_ctx: MIN_NUM_CTX_AGENT_LOOP,
            severity: "high".to_string(),
            message: format!(
                "Model cục bộ `{active_model}` đang dùng num_ctx={num_ctx} (< 8.192). Agent Loop có thể bị cắt ngữ cảnh hoặc lỗi gọi công cụ; hãy tăng num_ctx lên ≥ 8.192 hoặc chuyển sang Web LLM ($0)."
            ),
        });
    }
    if num_ctx < MIN_NUM_CTX_SWARM {
        warnings.push(NumCtxWarning {
            scope: "swarm".to_string(),
            model: active_model.to_string(),
            active_num_ctx: num_ctx,
            recommended_min_ctx: MIN_NUM_CTX_SWARM,
            severity: "medium".to_string(),
            message: format!(
                "Model cục bộ `{active_model}` đang dùng num_ctx={num_ctx} (< 16.384). Khi chạy Swarm đa tác tử, khuyến nghị num_ctx ≥ 16.384 hoặc dùng Web LLM ($0)."
            ),
        });
    }
    warnings
}

pub fn infer_native_tool_calling_heuristic(model_name: &str) -> bool {
    let lower = model_name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    const KNOWN_TOOL_FAMILIES: &[&str] = &[
        "qwen2.5",
        "qwen3",
        "qwen-2.5",
        "llama3.1",
        "llama3.2",
        "llama3.3",
        "llama-3.1",
        "llama-3.2",
        "llama-3.3",
        "llama4",
        "mistral",
        "mixtral",
        "devstral",
        "magistral",
        "command-r",
        "gemma3",
        "gemma4",
        "deepseek-v3",
        "deepseek-v4",
        "deepseek-r1",
        "glm-4",
        "glm-5",
        "kimi",
        "gpt-oss",
        "hermes",
        "phi-4",
        "phi4",
        "granite",
        "toolace",
        "xlam",
    ];
    KNOWN_TOOL_FAMILIES.iter().any(|fam| lower.contains(fam))
}

pub fn parse_ollama_num_ctx_from_parameters(parameters: &str) -> Option<u32> {
    for line in parameters.lines() {
        let trimmed = line.trim();
        let mut parts = trimmed.split_whitespace();
        let Some(key) = parts.next() else {
            continue;
        };
        if key.eq_ignore_ascii_case("num_ctx")
            && let Some(val_str) = parts.next()
            && let Ok(val) = val_str.parse::<u32>()
            && val > 0
        {
            return Some(val);
        }
    }
    None
}

pub fn detect_tool_calling_from_ollama_show(
    model_name: &str,
    show_json: &Value,
) -> (bool, String, bool, Option<u32>) {
    let mut supports_vision = agent_llm::infer_vision_support(model_name);
    let mut tool_calling: Option<(bool, String)> = None;

    if let Some(caps) = show_json.get("capabilities").and_then(|v| v.as_array()) {
        let cap_strs: Vec<String> = caps
            .iter()
            .filter_map(|c| c.as_str().map(|s| s.trim().to_ascii_lowercase()))
            .collect();
        if !cap_strs.is_empty() {
            let has_tools = cap_strs.iter().any(|c| c == "tools" || c == "tool_calling");
            let has_vision = cap_strs.iter().any(|c| c == "vision");
            supports_vision = has_vision;
            tool_calling = Some((has_tools, "ollama_capabilities".to_string()));
        }
    }

    if tool_calling.is_none()
        && let Some(template) = show_json.get("template").and_then(|v| v.as_str())
    {
        let t_lower = template.to_ascii_lowercase();
        let has_tools_template = t_lower.contains(".tools")
            || t_lower.contains("<tool_call>")
            || t_lower.contains("tool_calls")
            || t_lower.contains("<tools>")
            || t_lower.contains("function_call");
        if has_tools_template {
            tool_calling = Some((true, "ollama_template".to_string()));
        }
    }

    let (supports_native_tool_calling, tool_calling_source) = tool_calling.unwrap_or_else(|| {
        (
            infer_native_tool_calling_heuristic(model_name),
            "heuristic".to_string(),
        )
    });

    let default_num_ctx = show_json
        .get("parameters")
        .and_then(|v| v.as_str())
        .and_then(parse_ollama_num_ctx_from_parameters)
        .or_else(|| {
            show_json
                .get("options")
                .and_then(|o| o.get("num_ctx"))
                .and_then(|v| v.as_u64())
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&n| n > 0)
        })
        .or_else(|| {
            show_json
                .get("num_ctx")
                .and_then(|v| v.as_u64())
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&n| n > 0)
        });

    (
        supports_native_tool_calling,
        tool_calling_source,
        supports_vision,
        default_num_ctx,
    )
}

fn normalize_gpu_descriptor(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    let stripped = lower
        .replace("(r)", " ")
        .replace("(tm)", " ")
        .replace("(c)", " ");
    stripped
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn match_gpu_memory_entry<T: Copy>(
    gpu_name: &str,
    entries: &[(String, T)],
    score_of: impl Fn(T) -> u64,
) -> Option<T> {
    let norm_gpu = normalize_gpu_descriptor(gpu_name);
    if norm_gpu.is_empty() {
        return None;
    }

    // 1. Exact case-insensitive / trademark-normalized match (prefer largest memory entry).
    let exact = entries
        .iter()
        .filter(|(desc, _)| normalize_gpu_descriptor(desc) == norm_gpu)
        .max_by_key(|(_, val)| score_of(*val))
        .map(|(_, val)| *val);
    if exact.is_some() {
        return exact;
    }

    // 2. Trimmed prefix match in either direction (e.g. `Intel Arc 130T` vs `Intel Arc 130T GPU`
    //    or `Intel Arc 130T Graphics`), preferring the longest shared prefix then largest memory.
    entries
        .iter()
        .filter_map(|(desc, val)| {
            let norm_desc = normalize_gpu_descriptor(desc);
            if norm_desc.is_empty() {
                return None;
            }
            let prefix_len = if norm_desc.starts_with(&norm_gpu) {
                Some(norm_gpu.len())
            } else if norm_gpu.starts_with(&norm_desc) {
                Some(norm_desc.len())
            } else {
                // Also match when they share a substantial leading token prefix (e.g., "intel arc 130t").
                let gpu_tokens: Vec<&str> = norm_gpu.split_whitespace().collect();
                let desc_tokens: Vec<&str> = norm_desc.split_whitespace().collect();
                let common = gpu_tokens
                    .iter()
                    .zip(desc_tokens.iter())
                    .take_while(|(a, b)| a == b)
                    .count();
                if common >= 3
                    || (common >= 2
                        && (common == gpu_tokens.len() || common == desc_tokens.len()))
                {
                    Some(common * 8)
                } else {
                    None
                }
            };
            prefix_len.map(|plen| (plen, score_of(*val), *val))
        })
        .max_by_key(|(plen, mem, _)| (*plen, *mem))
        .map(|(_, _, val)| val)
}

pub fn parse_windows_hardware_json(raw: &str) -> Option<HardwareProfile> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let val: Value = serde_json::from_str(trimmed).ok()?;

    let cpu_brand = val
        .get("cpuName")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Unknown CPU")
        .to_string();

    let logical_cores = val
        .get("logicalCores")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .filter(|&n| n > 0)
        .unwrap_or_else(fallback_logical_cores);

    let total_ram_bytes = val.get("totalRamBytes").and_then(|v| v.as_u64()).unwrap_or(0);
    let total_ram_mb = total_ram_bytes / (1024 * 1024);

    let free_ram_kb = val.get("freeRamKb").and_then(|v| v.as_u64());
    let available_ram_mb = free_ram_kb.map(|kb| kb / 1024);

    let registry_entries: Vec<(String, u64)> = val
        .get("registryVramEntries")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let desc = item
                        .get("driverDesc")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())?;
                    let mem = item
                        .get("qwMemorySize")
                        .and_then(|v| v.as_u64())
                        .filter(|&b| b > 0)?;
                    Some((desc.to_string(), mem))
                })
                .collect()
        })
        .unwrap_or_default();

    let dxgi_entries: Vec<(String, (u64, u64))> = val
        .get("dxgiAdapters")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let desc = item
                        .get("description")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())?;
                    let dedicated = item
                        .get("dedicatedVideoMemory")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let shared = item
                        .get("sharedSystemMemory")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    if dedicated == 0 && shared == 0 {
                        return None;
                    }
                    Some((desc.to_string(), (dedicated, shared)))
                })
                .collect()
        })
        .unwrap_or_default();

    let mut gpus = Vec::new();
    if let Some(arr) = val.get("gpus").and_then(|v| v.as_array()) {
        for item in arr {
            let Some(name) = item
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let direct_qw = item
                .get("qwMemorySize")
                .and_then(|v| v.as_u64())
                .filter(|&b| b > 0);
            let matched_qw = match_gpu_memory_entry(name, &registry_entries, |b| b);
            let qw_bytes = match (direct_qw, matched_qw) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };

            let direct_dxgi_dedicated = item
                .get("dedicatedVideoMemory")
                .and_then(|v| v.as_u64())
                .filter(|&b| b > 0);
            let direct_dxgi_shared = item
                .get("sharedSystemMemory")
                .and_then(|v| v.as_u64())
                .filter(|&b| b > 0);
            let matched_dxgi =
                match_gpu_memory_entry(name, &dxgi_entries, |(ded, sh)| ded.max(sh));
            let dxgi_dedicated = direct_dxgi_dedicated
                .or_else(|| matched_dxgi.map(|(d, _)| d).filter(|&b| b > 0));
            let dxgi_shared =
                direct_dxgi_shared.or_else(|| matched_dxgi.map(|(_, s)| s).filter(|&b| b > 0));

            let adapter_ram = item
                .get("adapterRam")
                .and_then(|v| v.as_u64())
                .filter(|&b| b > 0);

            let dedicated_or_reg_bytes = dxgi_dedicated.or(qw_bytes).or(adapter_ram);
            let dedicated_or_reg_mb = dedicated_or_reg_bytes.map(|b| b / (1024 * 1024));
            let vendor = detect_gpu_vendor(name);
            let is_discrete = infer_gpu_is_discrete(vendor, name, dedicated_or_reg_mb);

            // Integrated GPUs (e.g. Intel Arc 130T iGPU) often report a 32-bit capped AdapterRAM
            // (2047 MB / 2.0 GB) or small dedicated carve-out (128 MB) while actually using
            // 64-bit DXGI SharedSystemMemory (e.g. 8 GB on 16 GB RAM). Never inflate discrete
            // GPUs with shared system memory.
            let vram_bytes = if is_discrete {
                dxgi_dedicated.or(qw_bytes).or(adapter_ram)
            } else {
                let best_reg_or_ded = match (qw_bytes, dxgi_dedicated) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
                match (best_reg_or_ded, dxgi_shared) {
                    (Some(reg), Some(shared)) => Some(reg.max(shared)),
                    (None, Some(shared)) => Some(shared),
                    (Some(reg), None) => Some(reg),
                    (None, None) => adapter_ram,
                }
            };
            let vram_mb = vram_bytes.map(|b| b / (1024 * 1024));
            gpus.push(GpuInfo {
                name: name.to_string(),
                vendor,
                vram_mb,
                vram_gb: vram_mb.map(mb_to_gb_1dp),
                is_discrete,
                is_unified_memory: vendor == GpuVendor::Apple,
            });
        }
    }

    Some(HardwareProfile::from_raw(
        "windows",
        cpu_brand,
        logical_cores,
        total_ram_mb,
        available_ram_mb,
        gpus,
    ))
}

fn fallback_logical_cores() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}

fn fallback_hardware_profile() -> HardwareProfile {
    HardwareProfile::from_raw(
        std::env::consts::OS,
        "Unknown CPU",
        fallback_logical_cores(),
        0,
        None,
        Vec::new(),
    )
}

pub fn detect_hardware_profile() -> HardwareProfile {
    #[cfg(target_os = "windows")]
    {
        if let Some(hw) = detect_windows_hardware() {
            return hw;
        }
        fallback_hardware_profile()
    }
    #[cfg(target_os = "linux")]
    {
        detect_linux_hardware()
    }
    #[cfg(target_os = "macos")]
    {
        detect_macos_hardware()
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        fallback_hardware_profile()
    }
}

#[cfg(target_os = "windows")]
fn detect_windows_hardware() -> Option<HardwareProfile> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    // Pure local CIM + registry + DXGI query (for 64-bit VRAM & shared iGPU memory beyond AdapterRAM 4GB cap).
    let ps_script = r#"
$ErrorActionPreference = 'SilentlyContinue'
$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
$cs = Get-CimInstance Win32_ComputerSystem | Select-Object -First 1
$os = Get-CimInstance Win32_OperatingSystem | Select-Object -First 1
$regEntries = @()
$regRoot = 'HKLM:\SYSTEM\ControlSet001\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}'
Get-ChildItem $regRoot -ErrorAction SilentlyContinue | ForEach-Object {
  $p = Get-ItemProperty $_.PSPath -ErrorAction SilentlyContinue
  if ($p -and $p.DriverDesc) {
    $desc = $p.DriverDesc.ToString().Trim()
    $q = $p.'HardwareInformation.qwMemorySize'
    $val = [uint64]0
    if ($q -is [byte[]] -and $q.Length -ge 8) {
      $val = [System.BitConverter]::ToUInt64($q, 0)
    } elseif ($q -and ([uint64]$q -gt 0)) {
      $val = [uint64]$q
    }
    if ($val -eq 0) {
      $m = $p.'HardwareInformation.MemorySize'
      if ($m -is [byte[]] -and $m.Length -ge 4) {
        $val = [uint64][System.BitConverter]::ToUInt32($m, 0)
      } elseif ($m -and ([uint64]$m -gt 0)) {
        $val = [uint64]$m
      }
    }
    if ($val -gt 0) {
      $regEntries += [pscustomobject]@{ driverDesc = $desc; qwMemorySize = $val }
    }
  }
}
$dxgiAdapters = @()
try {
  Add-Type -TypeDefinition @"
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
public static class EaaDxgiProbe {
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct DXGI_ADAPTER_DESC1 {
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)]
        public string Description;
        public uint VendorId;
        public uint DeviceId;
        public uint SubSysId;
        public uint Revision;
        public UIntPtr DedicatedVideoMemory;
        public UIntPtr DedicatedSystemMemory;
        public UIntPtr SharedSystemMemory;
        public long AdapterLuid;
        public uint Flags;
    }
    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    delegate int EnumAdapters1Del(IntPtr factory, uint index, out IntPtr adapter);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    delegate int GetDesc1Del(IntPtr adapter, out DXGI_ADAPTER_DESC1 desc);
    [DllImport("dxgi.dll")]
    static extern int CreateDXGIFactory1(ref Guid riid, out IntPtr factory);
    public class AdapterMem {
        public string description;
        public ulong dedicatedVideoMemory;
        public ulong sharedSystemMemory;
    }
    public static AdapterMem[] Enumerate() {
        var list = new List<AdapterMem>();
        var iid = new Guid("770aae78-f26f-4dba-a829-253c83d1b387");
        IntPtr factory;
        if (CreateDXGIFactory1(ref iid, out factory) != 0 || factory == IntPtr.Zero) return list.ToArray();
        try {
            IntPtr vtbl = Marshal.ReadIntPtr(factory);
            var enumFn = Marshal.GetDelegateForFunctionPointer<EnumAdapters1Del>(Marshal.ReadIntPtr(vtbl, 12 * IntPtr.Size));
            for (uint i = 0; i < 16; i++) {
                IntPtr adapter;
                if (enumFn(factory, i, out adapter) != 0 || adapter == IntPtr.Zero) break;
                try {
                    IntPtr aVtbl = Marshal.ReadIntPtr(adapter);
                    var descFn = Marshal.GetDelegateForFunctionPointer<GetDesc1Del>(Marshal.ReadIntPtr(aVtbl, 10 * IntPtr.Size));
                    DXGI_ADAPTER_DESC1 d;
                    if (descFn(adapter, out d) == 0 && (d.Flags & 2u) == 0) {
                        list.Add(new AdapterMem {
                            description = (d.Description ?? "").Trim(),
                            dedicatedVideoMemory = d.DedicatedVideoMemory.ToUInt64(),
                            sharedSystemMemory = d.SharedSystemMemory.ToUInt64()
                        });
                    }
                } finally { Marshal.Release(adapter); }
            }
        } finally { Marshal.Release(factory); }
        return list.ToArray();
    }
}
"@ -ErrorAction SilentlyContinue
  $dxgiAdapters = @([EaaDxgiProbe]::Enumerate())
} catch { }
$gpus = @(Get-CimInstance Win32_VideoController | ForEach-Object {
  $n = if ($_.Name) { $_.Name.ToString().Trim() } else { '' }
  if ($n) {
    $nLower = $n.ToLowerInvariant()
    $qw = [uint64]0
    foreach ($e in $regEntries) {
      $dLower = $e.driverDesc.ToLowerInvariant()
      if ($dLower -eq $nLower -or $dLower.StartsWith($nLower) -or $nLower.StartsWith($dLower)) {
        if ($e.qwMemorySize -gt $qw) { $qw = $e.qwMemorySize }
      }
    }
    [pscustomobject]@{
      name = $n
      adapterRam = if ($_.AdapterRAM) { [uint64]$_.AdapterRAM } else { 0 }
      qwMemorySize = [uint64]$qw
    }
  }
})
$out = [pscustomobject]@{
  cpuName = if ($cpu -and $cpu.Name) { $cpu.Name.ToString().Trim() } else { '' }
  logicalCores = if ($cpu -and $cpu.NumberOfLogicalProcessors) { [int]$cpu.NumberOfLogicalProcessors } else { 0 }
  totalRamBytes = if ($cs -and $cs.TotalPhysicalMemory) { [uint64]$cs.TotalPhysicalMemory } else { 0 }
  freeRamKb = if ($os -and $os.FreePhysicalMemory) { [uint64]$os.FreePhysicalMemory } else { 0 }
  gpus = $gpus
  registryVramEntries = $regEntries
  dxgiAdapters = $dxgiAdapters
}
$out | ConvertTo-Json -Depth 4 -Compress
"#;

    let output = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", ps_script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_windows_hardware_json(&stdout)
}

#[cfg(target_os = "linux")]
fn detect_linux_hardware() -> HardwareProfile {
    let cpu_brand = std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("model name"))
                .and_then(|r| r.split_once(':'))
                .map(|(_, v)| v.trim().to_string())
        })
        .unwrap_or_else(|| "Unknown CPU".to_string());

    let (mut total_ram_mb, mut available_ram_mb) = (0u64, None);
    if let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") {
        for line in meminfo.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                if let Some(kb) = rest.split_whitespace().next().and_then(|v| v.parse::<u64>().ok()) {
                    total_ram_mb = kb / 1024;
                }
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                if let Some(kb) = rest.split_whitespace().next().and_then(|v| v.parse::<u64>().ok()) {
                    available_ram_mb = Some(kb / 1024);
                }
            }
        }
    }

    HardwareProfile::from_raw(
        "linux",
        cpu_brand,
        fallback_logical_cores(),
        total_ram_mb,
        available_ram_mb,
        Vec::new(),
    )
}

#[cfg(target_os = "macos")]
fn detect_macos_hardware() -> HardwareProfile {
    let cpu_brand = std::process::Command::new("sysctl")
        .args(["-n", "machdep.cpu.brand_string"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Apple Silicon / macOS".to_string());

    let total_ram_mb = std::process::Command::new("sysctl")
        .args(["-n", "hw.memsize"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u64>().ok())
        .map(|b| b / (1024 * 1024))
        .unwrap_or(0);

    let gpus = if cpu_brand.to_ascii_lowercase().contains("apple") {
        vec![GpuInfo {
            name: cpu_brand.clone(),
            vendor: GpuVendor::Apple,
            vram_mb: Some(total_ram_mb),
            vram_gb: Some(mb_to_gb_1dp(total_ram_mb)),
            is_discrete: false,
            is_unified_memory: true,
        }]
    } else {
        Vec::new()
    };

    HardwareProfile::from_raw(
        "macos",
        cpu_brand,
        fallback_logical_cores(),
        total_ram_mb,
        None,
        gpus,
    )
}

fn check_ollama_cli_version() -> (bool, Option<String>) {
    let mut cmd = std::process::Command::new("ollama");
    cmd.arg("--version");
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    match cmd.output() {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let raw = if !stdout.is_empty() { stdout } else { stderr };
            let version = (!raw.is_empty()).then_some(raw);
            (true, version)
        }
        Ok(_) => (true, None),
        Err(_) => (false, None),
    }
}

fn build_local_http_client(timeout_ms: u64) -> Option<reqwest::Client> {
    let clamped_ms = timeout_ms.clamp(250, 2_500);
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_millis(clamped_ms.min(1_200)))
        .timeout(Duration::from_millis(clamped_ms))
        .build()
        .ok()
}

async fn probe_ollama_endpoint(
    client: &reqwest::Client,
    base_url: &str,
    check_cli: bool,
    active_model: Option<&str>,
) -> LocalRuntimeEndpointStatus {
    let base = normalize_base_url(base_url);
    let (cli_installed, cli_version) = if check_cli {
        match tokio::task::spawn_blocking(check_ollama_cli_version).await {
            Ok((inst, ver)) => (Some(inst), ver),
            Err(_) => (None, None),
        }
    } else {
        (None, None)
    };

    if !is_local_loopback_url(&base) {
        return LocalRuntimeEndpointStatus {
            kind: LocalRuntimeKind::Ollama,
            name: "Ollama".to_string(),
            url: base,
            installed: cli_installed,
            version: cli_version,
            status: if cli_installed == Some(false) {
                LocalRuntimeStatusKind::NotInstalled
            } else {
                LocalRuntimeStatusKind::NotRunning
            },
            models: Vec::new(),
            note: Some("Bỏ qua endpoint không phải loopback để không gọi ra internet.".to_string()),
        };
    }

    let tags_url = format!("{base}/api/tags");
    let resp = match client.get(&tags_url).send().await {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            return LocalRuntimeEndpointStatus {
                kind: LocalRuntimeKind::Ollama,
                name: "Ollama".to_string(),
                url: base,
                installed: cli_installed,
                version: cli_version,
                status: if cli_installed == Some(false) {
                    LocalRuntimeStatusKind::NotInstalled
                } else {
                    LocalRuntimeStatusKind::NotRunning
                },
                models: Vec::new(),
                note: Some(format!("HTTP {} khi kiểm tra /api/tags", r.status().as_u16())),
            };
        }
        Err(_) => {
            let status = if cli_installed == Some(false) {
                LocalRuntimeStatusKind::NotInstalled
            } else {
                LocalRuntimeStatusKind::NotRunning
            };
            let note = if status == LocalRuntimeStatusKind::NotInstalled {
                "Chưa cài Ollama (không bắt buộc — Web LLM $0 hoạt động bình thường)."
            } else {
                "Ollama chưa chạy (không bắt buộc — Web LLM $0 hoạt động bình thường)."
            };
            return LocalRuntimeEndpointStatus {
                kind: LocalRuntimeKind::Ollama,
                name: "Ollama".to_string(),
                url: base,
                installed: cli_installed,
                version: cli_version,
                status,
                models: Vec::new(),
                note: Some(note.to_string()),
            };
        }
    };

    let body: Value = match resp.json().await {
        Ok(v) => v,
        Err(_) => Value::Null,
    };

    let mut raw_models = body
        .get("models")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    // Prioritize the currently active model so its /api/show metadata is always fetched first.
    if let Some(target) = active_model.map(str::trim).filter(|s| !s.is_empty()) {
        raw_models.sort_by_key(|item| {
            let name = item
                .get("name")
                .or_else(|| item.get("model"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if name.eq_ignore_ascii_case(target) {
                0
            } else {
                1
            }
        });
    }

    let mut models = Vec::new();
    let show_url = format!("{base}/api/show");
    for (idx, item) in raw_models.iter().enumerate() {
        let Some(name) = item
            .get("name")
            .or_else(|| item.get("model"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let size_bytes = item.get("size").and_then(|v| v.as_u64());
        let details = item.get("details");
        let parameter_size = details
            .and_then(|d| d.get("parameter_size"))
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let quantization = details
            .and_then(|d| d.get("quantization_level"))
            .and_then(|v| v.as_str())
            .map(str::to_string);

        let (supports_native_tool_calling, tool_calling_source, supports_vision, default_num_ctx) =
            if idx < MAX_OLLAMA_SHOW_PROBES {
                match client
                    .post(&show_url)
                    .json(&serde_json::json!({ "model": name }))
                    .send()
                    .await
                {
                    Ok(show_resp) if show_resp.status().is_success() => {
                        match show_resp.json::<Value>().await {
                            Ok(show_json) => {
                                detect_tool_calling_from_ollama_show(name, &show_json)
                            }
                            Err(_) => (
                                infer_native_tool_calling_heuristic(name),
                                "heuristic".to_string(),
                                agent_llm::infer_vision_support(name),
                                None,
                            ),
                        }
                    }
                    _ => (
                        infer_native_tool_calling_heuristic(name),
                        "heuristic".to_string(),
                        agent_llm::infer_vision_support(name),
                        None,
                    ),
                }
            } else {
                (
                    infer_native_tool_calling_heuristic(name),
                    "heuristic".to_string(),
                    agent_llm::infer_vision_support(name),
                    None,
                )
            };

        models.push(LocalModelInfo {
            id: name.to_string(),
            name: name.to_string(),
            runtime: LocalRuntimeKind::Ollama,
            size_bytes,
            parameter_size,
            quantization,
            supports_native_tool_calling,
            tool_calling_source,
            default_num_ctx,
            supports_vision,
        });
    }

    let note = if models.is_empty() {
        Some("Ollama đang chạy nhưng chưa tải model cục bộ nào.".to_string())
    } else {
        Some(format!("Đang chạy với {} model cục bộ.", models.len()))
    };

    LocalRuntimeEndpointStatus {
        kind: LocalRuntimeKind::Ollama,
        name: "Ollama".to_string(),
        url: base,
        installed: Some(true),
        version: cli_version,
        status: LocalRuntimeStatusKind::Running,
        models,
        note,
    }
}

async fn probe_openai_compatible_endpoint(
    client: &reqwest::Client,
    kind: LocalRuntimeKind,
    display_name: &str,
    base_url: &str,
) -> LocalRuntimeEndpointStatus {
    let base = normalize_base_url(base_url);
    if !is_local_loopback_url(&base) {
        return LocalRuntimeEndpointStatus {
            kind,
            name: display_name.to_string(),
            url: base,
            installed: None,
            version: None,
            status: LocalRuntimeStatusKind::NotRunning,
            models: Vec::new(),
            note: Some("Bỏ qua endpoint không phải loopback để không gọi ra internet.".to_string()),
        };
    }

    let models_url = format!("{base}/v1/models");
    let resp = match client.get(&models_url).send().await {
        Ok(r) if r.status().is_success() => r,
        _ => {
            return LocalRuntimeEndpointStatus {
                kind,
                name: display_name.to_string(),
                url: base,
                installed: None,
                version: None,
                status: LocalRuntimeStatusKind::NotRunning,
                models: Vec::new(),
                note: Some(format!("{display_name} chưa chạy (tùy chọn).")),
            };
        }
    };

    let body: Value = match resp.json().await {
        Ok(v) => v,
        Err(_) => Value::Null,
    };

    let mut models = Vec::new();
    if let Some(arr) = body.get("data").and_then(|v| v.as_array()) {
        for item in arr {
            let Some(id) = item
                .get("id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let explicit_tools = item.get("supports_tools").and_then(|v| v.as_bool());
            let (supports_native_tool_calling, tool_calling_source) = match explicit_tools {
                Some(b) => (b, "endpoint_metadata".to_string()),
                None => (
                    infer_native_tool_calling_heuristic(id),
                    "heuristic".to_string(),
                ),
            };
            let default_num_ctx = item
                .get("n_ctx")
                .or_else(|| item.get("num_ctx"))
                .or_else(|| item.get("max_model_len"))
                .or_else(|| item.get("context_length"))
                .and_then(|v| v.as_u64())
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&n| n > 0);
            let supports_vision = item
                .get("supports_vision")
                .and_then(|v| v.as_bool())
                .unwrap_or_else(|| agent_llm::infer_vision_support(id));

            models.push(LocalModelInfo {
                id: id.to_string(),
                name: id.to_string(),
                runtime: kind,
                size_bytes: None,
                parameter_size: None,
                quantization: None,
                supports_native_tool_calling,
                tool_calling_source,
                default_num_ctx,
                supports_vision,
            });
        }
    }

    LocalRuntimeEndpointStatus {
        kind,
        name: display_name.to_string(),
        url: base,
        installed: Some(true),
        version: None,
        status: LocalRuntimeStatusKind::Running,
        note: Some(format!("Đang chạy ({} model).", models.len())),
        models,
    }
}

pub async fn probe_local_readiness_with_options(
    options: LocalReadinessProbeOptions,
) -> LocalReadinessReport {
    let hardware = match options.hardware {
        Some(hw) => hw,
        None => tokio::task::spawn_blocking(detect_hardware_profile)
            .await
            .unwrap_or_else(|_| fallback_hardware_profile()),
    };

    let active_provider = options.active_provider.unwrap_or_default();
    let active_model = options.active_model.unwrap_or_default();
    let active_base_url = options.active_base_url.as_deref();
    let is_active_web_llm = is_web_llm_active(&active_provider, &active_model);
    let is_active_local = is_local_model_active(&active_provider, &active_model, active_base_url);

    let client = build_local_http_client(if options.timeout_ms == 0 {
        DEFAULT_LOCAL_PROBE_TIMEOUT_MS
    } else {
        options.timeout_ms
    });

    let mut seen_urls: HashSet<String> = HashSet::new();
    let mut runtimes = Vec::new();

    if let Some(ref client) = client {
        let mut futures_list = Vec::new();

        if let Some(ref ollama_url) = options.ollama_url {
            let norm = normalize_base_url(ollama_url);
            if !norm.is_empty() && seen_urls.insert(norm.to_ascii_lowercase()) {
                let c = client.clone();
                let active_m = active_model.clone();
                let check_cli = options.check_ollama_cli;
                futures_list.push(tokio::spawn(async move {
                    probe_ollama_endpoint(
                        &c,
                        &norm,
                        check_cli,
                        (!active_m.is_empty()).then_some(active_m.as_str()),
                    )
                    .await
                }));
            }
        }

        if let Some(ref llamacpp_url) = options.llamacpp_url {
            let norm = normalize_base_url(llamacpp_url);
            if !norm.is_empty() && seen_urls.insert(norm.to_ascii_lowercase()) {
                let c = client.clone();
                futures_list.push(tokio::spawn(async move {
                    probe_openai_compatible_endpoint(
                        &c,
                        LocalRuntimeKind::LlamaCpp,
                        "llama.cpp",
                        &norm,
                    )
                    .await
                }));
            }
        }

        if let Some(ref vllm_url) = options.vllm_url {
            let norm = normalize_base_url(vllm_url);
            if !norm.is_empty() && seen_urls.insert(norm.to_ascii_lowercase()) {
                let c = client.clone();
                futures_list.push(tokio::spawn(async move {
                    probe_openai_compatible_endpoint(&c, LocalRuntimeKind::Vllm, "vLLM", &norm)
                        .await
                }));
            }
        }

        for extra_url in &options.extra_local_urls {
            let norm = normalize_base_url(extra_url);
            if !norm.is_empty()
                && is_local_loopback_url(&norm)
                && seen_urls.insert(norm.to_ascii_lowercase())
            {
                let c = client.clone();
                futures_list.push(tokio::spawn(async move {
                    probe_openai_compatible_endpoint(
                        &c,
                        LocalRuntimeKind::OpenAiCompatible,
                        "Local OpenAI-compatible",
                        &norm,
                    )
                    .await
                }));
            }
        }

        for handle in futures_list {
            if let Ok(rt_status) = handle.await {
                runtimes.push(rt_status);
            }
        }
    }

    // Resolve active_num_ctx: explicit override first, otherwise match live probed local model.
    let active_num_ctx = options.active_num_ctx.or_else(|| {
        if !is_active_local || active_model.trim().is_empty() {
            return None;
        }
        runtimes
            .iter()
            .flat_map(|r| r.models.iter())
            .find(|m| {
                m.id.eq_ignore_ascii_case(active_model.trim())
                    || m.name.eq_ignore_ascii_case(active_model.trim())
            })
            .and_then(|m| m.default_num_ctx)
    });

    let num_ctx_warnings = build_num_ctx_warnings(
        &active_provider,
        &active_model,
        active_base_url,
        active_num_ctx,
    );
    let preset = recommend_preset(&hardware);
    let any_local_runtime_running = runtimes
        .iter()
        .any(|r| r.status == LocalRuntimeStatusKind::Running);
    let available_local_models_count = runtimes.iter().map(|r| r.models.len()).sum();

    LocalReadinessReport {
        checked_at: Utc::now().to_rfc3339(),
        hardware,
        runtimes,
        preset,
        active_provider,
        active_model,
        is_active_local,
        is_active_web_llm,
        active_num_ctx,
        num_ctx_warnings,
        any_local_runtime_running,
        available_local_models_count,
        web_llm_ready_note: WEB_LLM_READY_NOTE_VI.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_mock_http(
        handler: impl Fn(&str, &str) -> (u16, String) + Send + Sync + 'static,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("local_addr");
        let handler = std::sync::Arc::new(handler);
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let h = std::sync::Arc::clone(&handler);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
                    let Ok(n) = socket.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let path = first_line.split_whitespace().nth(1).unwrap_or("/");
                    let body = req.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
                    let (code, resp_body) = h(path, body);
                    let status_text = if code == 200 { "OK" } else { "Not Found" };
                    let http = format!(
                        "HTTP/1.1 {code} {status_text}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = socket.write_all(http.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn laptop_15gb_intel_arc_130t_without_ollama_recommends_web_llm_default() {
        let hw = HardwareProfile::from_raw(
            "windows",
            "Intel(R) Core(TM) Ultra 5 225H",
            14,
            15_770, // ~15.4 GB
            Some(8_200),
            vec![GpuInfo {
                name: "Intel(R) Arc(TM) 130T GPU".to_string(),
                vendor: GpuVendor::Intel,
                vram_mb: Some(8_192),
                vram_gb: Some(8.0),
                is_discrete: false,
                is_unified_memory: false,
            }],
        );
        // Reserve an unreachable local port by binding then dropping immediately.
        let closed_port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            l.local_addr().expect("addr").port()
        };
        let dead_url = format!("http://127.0.0.1:{closed_port}");

        let report = probe_local_readiness_with_options(LocalReadinessProbeOptions {
            hardware: Some(hw),
            ollama_url: Some(dead_url.clone()),
            llamacpp_url: Some(dead_url.clone()),
            vllm_url: Some(dead_url),
            extra_local_urls: Vec::new(),
            check_ollama_cli: false,
            timeout_ms: 400,
            active_provider: Some("gemini_web".to_string()),
            active_model: Some("web/gemini-default".to_string()),
            active_base_url: None,
            active_num_ctx: Some(4096), // Must be ignored when Web LLM ($0) is active!
        })
        .await;

        assert_eq!(report.preset.recommended_default_mode, "web_llm");
        assert_eq!(report.preset.recommended_num_ctx_min, 8_192);
        assert_eq!(report.preset.recommended_num_ctx_max, 12_288);
        assert!(report.is_active_web_llm);
        assert!(!report.is_active_local);
        assert!(!report.any_local_runtime_running);
        assert_eq!(report.available_local_models_count, 0);
        assert!(
            report.num_ctx_warnings.is_empty(),
            "Web LLM ($0) must never emit local num_ctx warnings"
        );
        assert!(report.web_llm_ready_note.contains("Web LLM ($0)"));
        assert!(report.preset.web_llm_note.contains("không cần cài Ollama"));
    }

    #[tokio::test]
    async fn discrete_gpu_24gb_recommends_27b_35b_moe_16k_32k() {
        let hw = HardwareProfile::from_raw(
            "windows",
            "AMD Ryzen 9 9950X",
            32,
            65_536,
            Some(50_000),
            vec![GpuInfo {
                name: "NVIDIA GeForce RTX 4090".to_string(),
                vendor: GpuVendor::Nvidia,
                vram_mb: Some(24_576),
                vram_gb: Some(24.0),
                is_discrete: true,
                is_unified_memory: false,
            }],
        );
        let report = probe_local_readiness_with_options(LocalReadinessProbeOptions {
            hardware: Some(hw),
            ollama_url: None,
            llamacpp_url: None,
            vllm_url: None,
            extra_local_urls: Vec::new(),
            check_ollama_cli: false,
            timeout_ms: 400,
            active_provider: Some("gemini_web".to_string()),
            active_model: Some("web/gemini-default".to_string()),
            active_base_url: None,
            active_num_ctx: None,
        })
        .await;

        assert!(report.preset.recommended_model_tier.contains("27B–35B MoE"));
        assert_eq!(report.preset.recommended_num_ctx_min, 16_384);
        assert_eq!(report.preset.recommended_num_ctx_max, 32_768);
        assert!(report.preset.recommended_vision_tier.is_some());
        assert!(report.preset.web_llm_note.contains("Web LLM ($0)"));
    }

    #[tokio::test]
    async fn mock_ollama_and_openai_endpoints_detect_models_tools_and_num_ctx_warnings() {
        let (ollama_url, ollama_handle) = spawn_mock_http(|path, body| match path {
            "/api/tags" => (
                200,
                serde_json::json!({
                    "models": [
                        {
                            "name": "custom-agent:7b",
                            "size": 4_500_000_000u64,
                            "details": {
                                "parameter_size": "7.6B",
                                "quantization_level": "Q4_K_M"
                            }
                        },
                        {
                            "name": "qwen2.5:14b",
                            "size": 9_000_000_000u64,
                            "details": {
                                "parameter_size": "14.8B",
                                "quantization_level": "Q4_K_M"
                            }
                        }
                    ]
                })
                .to_string(),
            ),
            "/api/show" => {
                if body.contains("custom-agent:7b") {
                    (
                        200,
                        serde_json::json!({
                            "template": "{{ if .Tools }}<tools>{{ range .Tools }}{{ . }}{{ end }}</tools>{{ end }}",
                            "parameters": "temperature 0.2\nnum_ctx 4096\n"
                        })
                        .to_string(),
                    )
                } else {
                    (
                        200,
                        serde_json::json!({
                            "capabilities": ["completion", "tools"],
                            "parameters": "num_ctx 12288\n"
                        })
                        .to_string(),
                    )
                }
            }
            _ => (404, "{}".to_string()),
        })
        .await;

        let (openai_url, openai_handle) = spawn_mock_http(|path, _| match path {
            "/v1/models" => (
                200,
                serde_json::json!({
                    "data": [
                        { "id": "llama-3.2-3b-instruct-q4", "n_ctx": 8192 }
                    ]
                })
                .to_string(),
            ),
            _ => (404, "{}".to_string()),
        })
        .await;

        // Case 1: num_ctx = 4096 -> emits both agent_loop (< 8192) and swarm (< 16384) warnings.
        let report_low = probe_local_readiness_with_options(LocalReadinessProbeOptions {
            hardware: Some(HardwareProfile::from_raw(
                "windows",
                "Test CPU",
                8,
                16_384,
                Some(8_192),
                Vec::new(),
            )),
            ollama_url: Some(ollama_url.clone()),
            llamacpp_url: Some(openai_url.clone()),
            vllm_url: None,
            extra_local_urls: Vec::new(),
            check_ollama_cli: false,
            timeout_ms: 1_500,
            active_provider: Some("ollama_local".to_string()),
            active_model: Some("custom-agent:7b".to_string()),
            active_base_url: Some(ollama_url.clone()),
            active_num_ctx: None,
        })
        .await;

        assert!(report_low.any_local_runtime_running);
        assert_eq!(report_low.available_local_models_count, 3);
        let ollama = report_low
            .runtimes
            .iter()
            .find(|r| r.kind == LocalRuntimeKind::Ollama)
            .expect("ollama runtime");
        assert_eq!(ollama.status, LocalRuntimeStatusKind::Running);
        let custom = ollama
            .models
            .iter()
            .find(|m| m.id == "custom-agent:7b")
            .expect("custom-agent:7b");
        assert!(custom.supports_native_tool_calling);
        assert_eq!(custom.tool_calling_source, "ollama_template");
        assert_eq!(custom.default_num_ctx, Some(4096));

        let qwen = ollama
            .models
            .iter()
            .find(|m| m.id == "qwen2.5:14b")
            .expect("qwen2.5:14b");
        assert!(qwen.supports_native_tool_calling);
        assert_eq!(qwen.tool_calling_source, "ollama_capabilities");
        assert_eq!(qwen.default_num_ctx, Some(12_288));

        let llama = report_low
            .runtimes
            .iter()
            .find(|r| r.kind == LocalRuntimeKind::LlamaCpp)
            .expect("llamacpp runtime");
        assert_eq!(llama.status, LocalRuntimeStatusKind::Running);
        assert_eq!(llama.models.len(), 1);
        assert_eq!(llama.models[0].default_num_ctx, Some(8_192));

        assert_eq!(report_low.active_num_ctx, Some(4096));
        assert!(
            report_low
                .num_ctx_warnings
                .iter()
                .any(|w| w.scope == "agent_loop" && w.recommended_min_ctx == 8_192)
        );
        assert!(
            report_low
                .num_ctx_warnings
                .iter()
                .any(|w| w.scope == "swarm" && w.recommended_min_ctx == 16_384)
        );

        // Case 2: num_ctx = 12,288 -> ONLY swarm warning (< 16,384), NO agent_loop warning.
        let report_mid = probe_local_readiness_with_options(LocalReadinessProbeOptions {
            hardware: Some(HardwareProfile::from_raw(
                "windows",
                "Test CPU",
                8,
                16_384,
                Some(8_192),
                Vec::new(),
            )),
            ollama_url: Some(ollama_url.clone()),
            llamacpp_url: None,
            vllm_url: None,
            extra_local_urls: Vec::new(),
            check_ollama_cli: false,
            timeout_ms: 1_500,
            active_provider: Some("ollama_local".to_string()),
            active_model: Some("qwen2.5:14b".to_string()),
            active_base_url: Some(ollama_url),
            active_num_ctx: None,
        })
        .await;

        assert_eq!(report_mid.active_num_ctx, Some(12_288));
        assert_eq!(report_mid.num_ctx_warnings.len(), 1);
        assert_eq!(report_mid.num_ctx_warnings[0].scope, "swarm");

        ollama_handle.abort();
        openai_handle.abort();
    }

    #[test]
    fn loopback_guard_rejects_external_urls() {
        assert!(is_local_loopback_url("http://127.0.0.1:11434"));
        assert!(is_local_loopback_url("http://localhost:8080/v1"));
        assert!(is_local_loopback_url("http://[::1]:8000"));
        assert!(!is_local_loopback_url("https://ollama.com"));
        assert!(!is_local_loopback_url("https://api.openai.com/v1"));
        assert!(!is_local_loopback_url("http://example.com:11434"));
    }

    #[test]
    fn parse_windows_hardware_json_handles_64bit_vram() {
        let json = r#"{
            "cpuName": "Intel(R) Core(TM) Ultra 5 225H",
            "logicalCores": 14,
            "totalRamBytes": 16536043520,
            "freeRamKb": 8388608,
            "gpus": [{
                "name": "Intel(R) Arc(TM) 130T GPU",
                "adapterRam": 2147483648,
                "qwMemorySize": 8589934592
            }]
        }"#;
        let hw = parse_windows_hardware_json(json).expect("parse windows hw");
        assert_eq!(hw.logical_cores, 14);
        assert!((hw.total_ram_gb - 15.4).abs() < 0.2);
        assert_eq!(hw.gpus.len(), 1);
        assert_eq!(hw.gpus[0].vendor, GpuVendor::Intel);
        assert_eq!(hw.gpus[0].vram_mb, Some(8_192));
        assert!(!hw.gpus[0].is_discrete);
    }

    #[test]
    fn parse_windows_hardware_json_matches_driver_desc_case_insensitively_and_by_prefix() {
        // Simulates S17-06 where Win32_VideoController.Name (`Intel(R) Arc(TM) 130T GPU`)
        // differs in casing/suffix from registry DriverDesc (`intel arc 130t graphics`),
        // causing exact lookup to miss and fall back to 32-bit AdapterRAM (2.0 GB).
        let json = r#"{
            "cpuName": "Intel(R) Core(TM) Ultra 5 225H",
            "logicalCores": 14,
            "totalRamBytes": 17179869184,
            "freeRamKb": 8388608,
            "gpus": [{
                "name": "Intel(R) Arc(TM) 130T GPU",
                "adapterRam": 2147483648,
                "qwMemorySize": 0
            }],
            "registryVramEntries": [{
                "driverDesc": "  intel arc 130t graphics  ",
                "qwMemorySize": 8589934592
            }]
        }"#;
        let hw = parse_windows_hardware_json(json).expect("parse windows hw");
        assert_eq!(hw.gpus.len(), 1);
        assert_eq!(hw.gpus[0].vendor, GpuVendor::Intel);
        assert_eq!(hw.gpus[0].vram_mb, Some(8_192));
        assert_eq!(hw.gpus[0].vram_gb, Some(8.0));
        assert!(!hw.gpus[0].is_discrete);
    }

    #[test]
    fn parse_windows_hardware_json_uses_dxgi_shared_memory_for_igpu_without_inflating_discrete() {
        let json = r#"{
            "cpuName": "Intel(R) Core(TM) Ultra 5 225H",
            "logicalCores": 14,
            "totalRamBytes": 17179869184,
            "freeRamKb": 8388608,
            "gpus": [
                {
                    "name": "Intel(R) Arc(TM) 130T GPU",
                    "adapterRam": 2147483648,
                    "qwMemorySize": 0
                },
                {
                    "name": "NVIDIA GeForce RTX 4070",
                    "adapterRam": 4293918720,
                    "qwMemorySize": 0
                }
            ],
            "dxgiAdapters": [
                {
                    "description": "Intel(R) Arc(TM) 130T",
                    "dedicatedVideoMemory": 134217728,
                    "sharedSystemMemory": 8589934592
                },
                {
                    "description": "nvidia geforce rtx 4070",
                    "dedicatedVideoMemory": 12884901888,
                    "sharedSystemMemory": 17179869184
                }
            ]
        }"#;
        let hw = parse_windows_hardware_json(json).expect("parse windows hw");
        assert_eq!(hw.gpus.len(), 2);

        // Intel Arc 130T iGPU picks up 8 GB DXGI SharedSystemMemory instead of 2.0 GB AdapterRAM.
        assert_eq!(hw.gpus[0].vendor, GpuVendor::Intel);
        assert_eq!(hw.gpus[0].vram_mb, Some(8_192));
        assert_eq!(hw.gpus[0].vram_gb, Some(8.0));
        assert!(!hw.gpus[0].is_discrete);

        // Discrete RTX 4070 uses 12 GB DedicatedVideoMemory and is NOT inflated to 16 GB shared.
        assert_eq!(hw.gpus[1].vendor, GpuVendor::Nvidia);
        assert_eq!(hw.gpus[1].vram_mb, Some(12_288));
        assert_eq!(hw.gpus[1].vram_gb, Some(12.0));
        assert!(hw.gpus[1].is_discrete);
    }
}
