use std::collections::BTreeMap;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub mod skill;
pub mod swarm;

pub use skill::*;
pub use swarm::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Office,
    Engineer,
    Designer,
    Manager,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Queued,
    Planning,
    Executing,
    Paused,
    WaitingApproval,
    Verifying,
    Completed,
    Failed,
    Cancelled,
    RolledBack,
}

impl JobStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Planning => "planning",
            Self::Executing => "executing",
            Self::Paused => "paused",
            Self::WaitingApproval => "waiting_approval",
            Self::Verifying => "verifying",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::RolledBack => "rolled_back",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "queued" => Some(Self::Queued),
            "planning" => Some(Self::Planning),
            "executing" => Some(Self::Executing),
            "paused" => Some(Self::Paused),
            "waiting_approval" => Some(Self::WaitingApproval),
            "verifying" => Some(Self::Verifying),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            "rolled_back" => Some(Self::RolledBack),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum PermissionTier {
    ReadOnly,
    DraftWrite,
    ExternalSideEffect,
    Disabled,
}

impl PermissionTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ReadOnly => "ReadOnly",
            Self::DraftWrite => "DraftWrite",
            Self::ExternalSideEffect => "ExternalSideEffect",
            Self::Disabled => "Disabled",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub title: String,
    pub source: String,
    pub flow_id: Option<String>,
    pub workspace: String,
    pub input_path: Option<String>,
    pub status: JobStatus,
    pub tainted: bool,
    pub messages_json: String,
    pub active_servers_json: String,
    pub step_count: i64,
    pub verify_attempts: i64,
    pub token_in: i64,
    pub token_out: i64,
    pub cost_usd: f64,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Step {
    pub id: String,
    pub job_id: String,
    pub step_no: i64,
    pub phase: String,
    pub tool_name: Option<String>,
    pub args_json: Option<String>,
    pub result_ref: Option<String>,
    pub status: String,
    pub latency_ms: i64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    Pending,
    Approved,
    Rejected,
}

impl ApprovalDecision {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "pending" => Some(Self::Pending),
            "approved" => Some(Self::Approved),
            "rejected" => Some(Self::Rejected),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Approval {
    pub id: String,
    pub job_id: String,
    pub step_id: String,
    pub tool_name: String,
    pub args_json: String,
    pub summary: String,
    pub decision: ApprovalDecision,
    pub reviewer_note: Option<String>,
    pub created_at: DateTime<Utc>,
    pub decided_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotRecord {
    pub id: String,
    pub job_id: String,
    pub file_path: String,
    pub existed: bool,
    pub blake3_hash: Option<String>,
    pub compressed_size: i64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRecord {
    pub id: String,
    pub job_id: String,
    pub assignee: String,
    pub title: String,
    pub attachment_paths_json: String,
    pub status: String,
    pub due_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub priority: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default = "Utc::now")]
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: Option<String>,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageRole {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: MessageRole,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
}

impl Message {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: MessageRole::System,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_name: None,
            tool_call_id: None,
            images: Vec::new(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: MessageRole::User,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_name: None,
            tool_call_id: None,
            images: Vec::new(),
        }
    }

    pub fn user_with_images(content: impl Into<String>, images: Vec<String>) -> Self {
        Self {
            role: MessageRole::User,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_name: None,
            tool_call_id: None,
            images,
        }
    }

    pub fn assistant(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: MessageRole::Assistant,
            content: content.into(),
            tool_calls,
            tool_name: None,
            tool_call_id: None,
            images: Vec::new(),
        }
    }

    pub fn tool_result(
        tool_name: impl Into<String>,
        tool_call_id: Option<String>,
        content: impl Into<String>,
    ) -> Self {
        Self {
            role: MessageRole::Tool,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_name: Some(tool_name.into()),
            tool_call_id,
            images: Vec::new(),
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTransportKind {
    #[default]
    Stdio,
    StreamableHttp,
    Sse,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpAuthKind {
    #[default]
    None,
    ApiKey,
    Bearer,
    OAuth2Pkce,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthConfig {
    pub auth_url: String,
    pub token_url: String,
    pub client_id: String,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub redirect_uri: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    #[serde(default)]
    pub transport: McpTransportKind,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub auth_kind: McpAuthKind,
    #[serde(default)]
    pub auth_header: Option<String>,
    #[serde(default)]
    pub secret_key: Option<String>,
    #[serde(default)]
    pub oauth: Option<OAuthConfig>,
    #[serde(default)]
    pub is_business: bool,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_timeout_secs: Option<u64>,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            transport: McpTransportKind::Stdio,
            command: String::new(),
            args: Vec::new(),
            env: BTreeMap::new(),
            url: None,
            auth_kind: McpAuthKind::None,
            auth_header: None,
            secret_key: None,
            oauth: None,
            is_business: false,
            display_name: None,
            enabled: true,
            call_timeout_secs: None,
        }
    }
}

impl McpServerConfig {
    pub fn stdio(command: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            transport: McpTransportKind::Stdio,
            command: command.into(),
            args,
            ..Default::default()
        }
    }

    pub fn http(url: impl Into<String>, auth_kind: McpAuthKind) -> Self {
        Self {
            transport: McpTransportKind::StreamableHttp,
            url: Some(url.into()),
            auth_kind,
            is_business: true,
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowNodeKind {
    Trigger,
    Knowledge,
    CraftAction,
    BusinessMcpAction,
    LogicAi,
    HumanGate,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlowNode {
    pub id: String,
    pub kind: FlowNodeKind,
    pub label: String,
    pub x: f64,
    pub y: f64,
    #[serde(default)]
    pub config: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlowEdge {
    pub id: String,
    pub source: String,
    pub target: String,
    #[serde(default)]
    pub condition: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlowGraph {
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub tainted_input: bool,
    pub nodes: Vec<FlowNode>,
    pub edges: Vec<FlowEdge>,
    #[serde(default)]
    pub tool_tiers: BTreeMap<String, PermissionTier>,
    #[serde(default)]
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlowStepSpec {
    pub id: String,
    pub description: String,
    pub server: String,
    pub expected_output: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlowDefinition {
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub tainted_input: bool,
    pub servers: Vec<String>,
    #[serde(default)]
    pub tool_tiers: BTreeMap<String, PermissionTier>,
    #[serde(default)]
    pub steps: Vec<FlowStepSpec>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SetupConfig {
    #[serde(default)]
    pub completed: bool,
    #[serde(default)]
    pub roles: Vec<Role>,
    #[serde(default)]
    pub knowledge_dirs: Vec<String>,
    #[serde(default)]
    pub workspaces_dir: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRule {
    pub id: String,
    pub name: String,
    pub scope: String,
    pub enabled: bool,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MailConfig {
    #[serde(default = "default_mail_poll_secs")]
    pub poll_secs: u64,
}

fn default_mail_poll_secs() -> u64 {
    60
}

impl Default for MailConfig {
    fn default() -> Self {
        Self {
            poll_secs: default_mail_poll_secs(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CraftConfig {
    #[serde(default)]
    pub manifest_url: Option<String>,
    #[serde(default = "default_true")]
    pub auto_update_on_startup: bool,
}

impl Default for CraftConfig {
    fn default() -> Self {
        Self {
            manifest_url: None,
            auto_update_on_startup: true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub llm: LlmConfig,
    #[serde(default)]
    pub harness: HarnessConfig,
    #[serde(default)]
    pub policy: PolicyConfig,
    #[serde(default)]
    pub mcp: McpSectionConfig,
    #[serde(default)]
    pub setup: SetupConfig,
    #[serde(default)]
    pub mail: MailConfig,
    #[serde(default)]
    pub craft: CraftConfig,
}

pub const MAX_LLM_MODEL_PROFILES: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmModelProfile {
    pub id: String,
    pub label: String,
    pub model: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub strengths: String,
    #[serde(default)]
    pub supports_vision: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmConfig {
    #[serde(default = "default_provider")]
    pub provider: String,
    #[serde(default = "default_ollama_base_url")]
    pub base_url: String,
    #[serde(default = "default_ollama_model")]
    pub model: String,
    #[serde(default = "default_llm_timeout")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub models: Vec<LlmModelProfile>,
}

fn default_provider() -> String {
    "ollama".to_string()
}
fn default_ollama_base_url() -> String {
    "https://ollama.com".to_string()
}
fn default_ollama_model() -> String {
    "gpt-oss:120b".to_string()
}
fn default_llm_timeout() -> u64 {
    120
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            provider: default_provider(),
            base_url: default_ollama_base_url(),
            model: default_ollama_model(),
            timeout_secs: default_llm_timeout(),
            models: Vec::new(),
        }
    }
}

impl LlmConfig {
    /// Normalizes a list of model profiles: trims strings, drops entries with an
    /// empty `model`, assigns fallback `id`/`role`/`label`, deduplicates `id`s,
    /// and caps at [`MAX_LLM_MODEL_PROFILES`].
    pub fn normalize_profiles(profiles: Vec<LlmModelProfile>) -> Vec<LlmModelProfile> {
        let mut out = Vec::with_capacity(MAX_LLM_MODEL_PROFILES);
        let mut seen_ids = std::collections::HashSet::new();

        for profile in profiles {
            if out.len() >= MAX_LLM_MODEL_PROFILES {
                break;
            }

            let model = profile.model.trim().to_string();
            if model.is_empty() {
                continue;
            }

            let slot = out.len();
            let raw_id = profile.id.trim().to_string();
            let base_id = if raw_id.is_empty() {
                if slot == 0 {
                    "primary".to_string()
                } else {
                    format!("model-{}", slot + 1)
                }
            } else {
                raw_id
            };

            let mut id = base_id.clone();
            let mut suffix = 2usize;
            while !seen_ids.insert(id.to_lowercase()) {
                id = format!("{base_id}-{suffix}");
                suffix += 1;
            }

            let label = {
                let trimmed = profile.label.trim();
                if trimmed.is_empty() {
                    model.clone()
                } else {
                    trimmed.to_string()
                }
            };

            let role = {
                let trimmed = profile.role.trim();
                if trimmed.is_empty() {
                    if slot == 0 {
                        "reasoning".to_string()
                    } else {
                        "general".to_string()
                    }
                } else {
                    trimmed.to_string()
                }
            };

            let provider = profile
                .provider
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let base_url = profile
                .base_url
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let strengths = profile.strengths.trim().to_string();

            out.push(LlmModelProfile {
                id,
                label,
                model,
                provider,
                base_url,
                role,
                strengths,
                supports_vision: profile.supports_vision,
            });
        }

        out
    }

    /// Returns the active normalized model profiles, synthesizing legacy
    /// `primary` (and optional `vision`) profiles when `self.models` is empty.
    pub fn effective_profiles(&self, legacy_vision_model: Option<&str>) -> Vec<LlmModelProfile> {
        if !self.models.is_empty() {
            return Self::normalize_profiles(self.models.clone());
        }

        let mut synthesized = Vec::new();
        let primary_model = self.model.trim();
        if !primary_model.is_empty() {
            synthesized.push(LlmModelProfile {
                id: "primary".to_string(),
                label: "Model chính (Suy luận sâu)".to_string(),
                model: primary_model.to_string(),
                provider: None,
                base_url: None,
                role: "reasoning".to_string(),
                strengths: "Suy luận sâu, lập kế hoạch, tổng hợp và gọi công cụ phức tạp"
                    .to_string(),
                supports_vision: false,
            });
        }

        if let Some(vm) = legacy_vision_model.map(str::trim).filter(|s| !s.is_empty()) {
            if !vm.eq_ignore_ascii_case(primary_model) {
                synthesized.push(LlmModelProfile {
                    id: "vision".to_string(),
                    label: "Vision Model (Đọc ảnh & Bản vẽ)".to_string(),
                    model: vm.to_string(),
                    provider: None,
                    base_url: None,
                    role: "vision".to_string(),
                    strengths: "Đọc hình ảnh, bản vẽ PDF/CAD, OCR trực quan, kiểm chứng giao diện"
                        .to_string(),
                    supports_vision: true,
                });
            }
        }

        synthesized
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessConfig {
    #[serde(default = "default_max_steps")]
    pub max_steps: usize,
    #[serde(default = "default_max_active_tools")]
    pub max_active_tools: usize,
    #[serde(default = "default_max_verify_retries")]
    pub max_verify_retries: usize,
    #[serde(default = "default_loop_threshold")]
    pub loop_repeat_threshold: usize,
    #[serde(default = "default_mcp_timeout")]
    pub mcp_call_timeout_secs: u64,
    #[serde(default = "default_mcp_idle")]
    pub mcp_idle_shutdown_secs: u64,
    #[serde(default = "default_true")]
    pub enable_visual_verifier: bool,
    #[serde(default)]
    pub vision_model: Option<String>,
    #[serde(default = "default_max_worker_tool_turns")]
    pub max_worker_tool_turns: usize,
    #[serde(default = "default_context_window_tokens")]
    pub context_window_tokens: usize,
    #[serde(default = "default_compact_trigger_ratio")]
    pub compact_trigger_ratio: f64,
    #[serde(default = "default_compact_keep_recent_messages")]
    pub compact_keep_recent_messages: usize,
    #[serde(default = "default_max_tool_result_bytes")]
    pub max_tool_result_bytes: usize,
    #[serde(default = "default_max_file_chunk_bytes")]
    pub max_file_chunk_bytes: usize,
    #[serde(default = "default_max_read_file_bytes")]
    pub max_read_file_bytes: usize,
    #[serde(default = "default_max_tokens_per_job")]
    pub max_tokens_per_job: Option<u64>,
    #[serde(default = "default_max_tokens_per_agent")]
    pub max_tokens_per_agent: Option<u64>,
}

fn default_max_steps() -> usize {
    40
}
fn default_max_active_tools() -> usize {
    96
}
fn default_max_verify_retries() -> usize {
    2
}
fn default_loop_threshold() -> usize {
    3
}
fn default_mcp_timeout() -> u64 {
    30
}
fn default_mcp_idle() -> u64 {
    300
}
fn default_max_worker_tool_turns() -> usize {
    14
}
fn default_context_window_tokens() -> usize {
    32_768
}
fn default_compact_trigger_ratio() -> f64 {
    0.72
}
fn default_compact_keep_recent_messages() -> usize {
    8
}
fn default_max_tool_result_bytes() -> usize {
    8_192
}
fn default_max_file_chunk_bytes() -> usize {
    16_384
}
fn default_max_read_file_bytes() -> usize {
    33_554_432
}
fn default_max_tokens_per_job() -> Option<u64> {
    None
}
fn default_max_tokens_per_agent() -> Option<u64> {
    None
}

impl Default for HarnessConfig {
    fn default() -> Self {
        Self {
            max_steps: default_max_steps(),
            max_active_tools: default_max_active_tools(),
            max_verify_retries: default_max_verify_retries(),
            loop_repeat_threshold: default_loop_threshold(),
            mcp_call_timeout_secs: default_mcp_timeout(),
            mcp_idle_shutdown_secs: default_mcp_idle(),
            enable_visual_verifier: true,
            vision_model: None,
            max_worker_tool_turns: default_max_worker_tool_turns(),
            context_window_tokens: default_context_window_tokens(),
            compact_trigger_ratio: default_compact_trigger_ratio(),
            compact_keep_recent_messages: default_compact_keep_recent_messages(),
            max_tool_result_bytes: default_max_tool_result_bytes(),
            max_file_chunk_bytes: default_max_file_chunk_bytes(),
            max_read_file_bytes: default_max_read_file_bytes(),
            max_tokens_per_job: default_max_tokens_per_job(),
            max_tokens_per_agent: default_max_tokens_per_agent(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgentTokenUsage {
    pub agent_key: String,
    pub name: String,
    pub role: String,
    pub token_in: i64,
    pub token_out: i64,
    pub total_tokens: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PolicyConfig {
    #[serde(default)]
    pub tool_tiers: BTreeMap<String, PermissionTier>,
    #[serde(default)]
    pub allow_external_read: bool,
    #[serde(default)]
    pub allowed_read_dirs: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct McpSectionConfig {
    #[serde(default)]
    pub servers: BTreeMap<String, McpServerConfig>,
}

#[derive(Debug, Clone)]
pub struct DataPaths {
    pub root: PathBuf,
    pub db_path: PathBuf,
    pub snapshots_dir: PathBuf,
    pub traces_dir: PathBuf,
    pub scratch_dir: PathBuf,
    pub apps_dir: PathBuf,
    pub workspaces_dir: PathBuf,
    pub flows_dir: PathBuf,
    pub skills_dir: PathBuf,
    pub config_path: PathBuf,
}

impl DataPaths {
    pub fn from_root(root: PathBuf) -> Self {
        Self {
            db_path: root.join("state.db"),
            snapshots_dir: root.join("snapshots"),
            traces_dir: root.join("traces"),
            scratch_dir: root.join("scratch"),
            apps_dir: root.join("apps"),
            workspaces_dir: root.join("workspaces"),
            flows_dir: root.join("flows"),
            skills_dir: root.join("skills"),
            config_path: root.join("config.toml"),
            root,
        }
    }

    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.root)?;
        std::fs::create_dir_all(&self.snapshots_dir)?;
        std::fs::create_dir_all(&self.traces_dir)?;
        std::fs::create_dir_all(&self.scratch_dir)?;
        std::fs::create_dir_all(&self.apps_dir)?;
        std::fs::create_dir_all(&self.workspaces_dir)?;
        std::fs::create_dir_all(&self.flows_dir)?;
        std::fs::create_dir_all(&self.skills_dir)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harness_config_defaults_and_serde_fallback() {
        let def = HarnessConfig::default();
        assert_eq!(def.max_steps, 40);
        assert_eq!(def.max_active_tools, 96);
        assert_eq!(def.max_worker_tool_turns, 14);
        assert_eq!(def.max_verify_retries, 2);
        assert_eq!(def.loop_repeat_threshold, 3);
        assert_eq!(def.context_window_tokens, 32_768);
        assert!((def.compact_trigger_ratio - 0.72).abs() < f64::EPSILON);
        assert_eq!(def.compact_keep_recent_messages, 8);
        assert_eq!(def.max_tool_result_bytes, 8_192);
        assert_eq!(def.max_file_chunk_bytes, 16_384);
        assert_eq!(def.max_read_file_bytes, 33_554_432);
        assert_eq!(def.max_tokens_per_job, None);
        assert_eq!(def.max_tokens_per_agent, None);

        let parsed: HarnessConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed.max_steps, 40);
        assert_eq!(parsed.max_active_tools, 96);
        assert_eq!(parsed.max_worker_tool_turns, 14);
        assert_eq!(parsed.context_window_tokens, 32_768);
        assert!((parsed.compact_trigger_ratio - 0.72).abs() < f64::EPSILON);
        assert_eq!(parsed.compact_keep_recent_messages, 8);
        assert_eq!(parsed.max_tool_result_bytes, 8_192);
        assert_eq!(parsed.max_file_chunk_bytes, 16_384);
        assert_eq!(parsed.max_read_file_bytes, 33_554_432);
        assert_eq!(parsed.max_tokens_per_job, None);
        assert_eq!(parsed.max_tokens_per_agent, None);
    }

    #[test]
    fn craft_config_defaults_and_serde_fallback() {
        let def = CraftConfig::default();
        assert_eq!(def.manifest_url, None);
        assert!(def.auto_update_on_startup);

        let parsed: CraftConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed.manifest_url, None);
        assert!(parsed.auto_update_on_startup);

        let disabled: CraftConfig =
            serde_json::from_str(r#"{"auto_update_on_startup":false}"#).unwrap();
        assert!(!disabled.auto_update_on_startup);
    }

    #[test]
    fn llm_config_effective_profiles_legacy_fallback_and_dedup() {
        let cfg = LlmConfig {
            model: "  gpt-oss:120b  ".to_string(),
            ..Default::default()
        };

        let profiles = cfg.effective_profiles(Some("  qwen3-vl:8b "));
        assert_eq!(profiles.len(), 2);
        assert_eq!(profiles[0].id, "primary");
        assert_eq!(profiles[0].label, "Model chính (Suy luận sâu)");
        assert_eq!(profiles[0].model, "gpt-oss:120b");
        assert_eq!(profiles[0].role, "reasoning");
        assert!(!profiles[0].supports_vision);
        assert_eq!(profiles[0].provider, None);
        assert_eq!(profiles[0].base_url, None);

        assert_eq!(profiles[1].id, "vision");
        assert_eq!(profiles[1].label, "Vision Model (Đọc ảnh & Bản vẽ)");
        assert_eq!(profiles[1].model, "qwen3-vl:8b");
        assert_eq!(profiles[1].role, "vision");
        assert!(profiles[1].supports_vision);

        // Case-insensitive match with primary suppresses duplicate legacy vision slot.
        let same_vision = cfg.effective_profiles(Some("GPT-OSS:120B"));
        assert_eq!(same_vision.len(), 1);
        assert_eq!(same_vision[0].id, "primary");

        // Empty legacy vision also yields only primary.
        let no_vision = cfg.effective_profiles(Some("   "));
        assert_eq!(no_vision.len(), 1);
    }

    #[test]
    fn llm_config_effective_profiles_normalizes_and_caps_at_three() {
        let cfg = LlmConfig {
            models: vec![
                LlmModelProfile {
                    id: "  ".to_string(),
                    label: "  ".to_string(),
                    model: "   ".to_string(), // dropped
                    provider: None,
                    base_url: None,
                    role: "".to_string(),
                    strengths: "".to_string(),
                    supports_vision: false,
                },
                LlmModelProfile {
                    id: "  ".to_string(),
                    label: "  ".to_string(),
                    model: "  deepseek-r1:70b ".to_string(),
                    provider: Some("  ".to_string()),
                    base_url: Some(" https://ollama.com ".to_string()),
                    role: "  ".to_string(),
                    strengths: "  deep reasoning ".to_string(),
                    supports_vision: false,
                },
                LlmModelProfile {
                    id: "primary".to_string(), // collides with slot 0 fallback "primary"
                    label: "Fast".to_string(),
                    model: "qwen2.5:7b".to_string(),
                    provider: Some("ollama".to_string()),
                    base_url: None,
                    role: " ".to_string(),
                    strengths: "".to_string(),
                    supports_vision: false,
                },
                LlmModelProfile {
                    id: "".to_string(),
                    label: "Vision".to_string(),
                    model: "qwen3-vl:32b".to_string(),
                    provider: None,
                    base_url: None,
                    role: "vision".to_string(),
                    strengths: "ocr".to_string(),
                    supports_vision: true,
                },
                LlmModelProfile {
                    id: "extra".to_string(),
                    label: "Extra 4th".to_string(),
                    model: "should-be-dropped".to_string(),
                    provider: None,
                    base_url: None,
                    role: "coding".to_string(),
                    strengths: "".to_string(),
                    supports_vision: false,
                },
            ],
            ..Default::default()
        };

        let profiles = cfg.effective_profiles(Some("ignored-legacy-vision"));
        assert_eq!(profiles.len(), MAX_LLM_MODEL_PROFILES);

        assert_eq!(profiles[0].id, "primary");
        assert_eq!(profiles[0].label, "deepseek-r1:70b");
        assert_eq!(profiles[0].model, "deepseek-r1:70b");
        assert_eq!(profiles[0].provider, None);
        assert_eq!(profiles[0].base_url.as_deref(), Some("https://ollama.com"));
        assert_eq!(profiles[0].role, "reasoning");
        assert_eq!(profiles[0].strengths, "deep reasoning");

        assert_eq!(profiles[1].id, "primary-2");
        assert_eq!(profiles[1].label, "Fast");
        assert_eq!(profiles[1].role, "general");

        assert_eq!(profiles[2].id, "model-3");
        assert_eq!(profiles[2].role, "vision");
        assert!(profiles[2].supports_vision);
    }
}
