use std::collections::BTreeMap;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
        }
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
}

fn default_max_steps() -> usize {
    25
}
fn default_max_active_tools() -> usize {
    40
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
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PolicyConfig {
    #[serde(default)]
    pub tool_tiers: BTreeMap<String, PermissionTier>,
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
        Ok(())
    }
}
