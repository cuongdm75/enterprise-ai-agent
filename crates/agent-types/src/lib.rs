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
    AwaitingInput,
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
            Self::AwaitingInput => "awaiting_input",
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
            "awaiting_input" => Some(Self::AwaitingInput),
            "verifying" => Some(Self::Verifying),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            "rolled_back" => Some(Self::RolledBack),
            _ => None,
        }
    }

    pub fn is_waiting_for_human(&self) -> bool {
        matches!(self, Self::WaitingApproval | Self::AwaitingInput)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClarificationInputType {
    Select,
    MultiSelect,
    Text,
    Number,
    Boolean,
    FilePath,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClarificationOption {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ClarificationValidation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClarificationQuestion {
    pub id: String,
    pub prompt: String,
    pub input_type: ClarificationInputType,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<ClarificationOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation: Option<ClarificationValidation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClarificationStatus {
    Pending,
    Answered,
    SkippedDefaults,
    Superseded,
}

impl ClarificationStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Answered => "answered",
            Self::SkippedDefaults => "skipped_defaults",
            Self::Superseded => "superseded",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "pending" => Some(Self::Pending),
            "answered" => Some(Self::Answered),
            "skipped_defaults" => Some(Self::SkippedDefaults),
            "superseded" => Some(Self::Superseded),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClarificationRecord {
    pub id: String,
    pub job_id: String,
    #[serde(default)]
    pub session_id: Option<String>,
    pub round_no: i64,
    pub status: ClarificationStatus,
    pub domain: String,
    pub reason: String,
    pub questions_json: String,
    #[serde(default)]
    pub answers_json: Option<String>,
    #[serde(default)]
    pub used_defaults: bool,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub answered_at: Option<DateTime<Utc>>,
}

impl ClarificationRecord {
    pub fn parse_questions(&self) -> serde_json::Result<Vec<ClarificationQuestion>> {
        serde_json::from_str(&self.questions_json)
    }

    pub fn parse_answers(&self) -> serde_json::Result<Option<Value>> {
        self.answers_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesignProjectPhase {
    #[default]
    Brief,
    Clarifying,
    Detail2d,
    Detail3d,
    Iterating,
    Finalized,
}

impl DesignProjectPhase {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Brief => "brief",
            Self::Clarifying => "clarifying",
            Self::Detail2d => "detail_2d",
            Self::Detail3d => "detail_3d",
            Self::Iterating => "iterating",
            Self::Finalized => "finalized",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "brief" => Some(Self::Brief),
            "clarifying" => Some(Self::Clarifying),
            "detail_2d" => Some(Self::Detail2d),
            "detail_3d" => Some(Self::Detail3d),
            "iterating" => Some(Self::Iterating),
            "finalized" => Some(Self::Finalized),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignProjectRecord {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub domain: String,
    pub root_path: String,
    pub phase: DesignProjectPhase,
    #[serde(default)]
    pub active_revision_id: Option<String>,
    #[serde(default)]
    pub latest_manifest_json: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignArtifactRef {
    pub kind: String,
    pub rel_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blake3: Option<String>,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignRevisionRecord {
    pub id: String,
    pub project_id: String,
    pub rev_no: i64,
    pub label: String,
    #[serde(default)]
    pub parent_rev_id: Option<String>,
    pub phase: DesignProjectPhase,
    #[serde(default)]
    pub job_id: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    pub instruction: String,
    pub manifest_json: String,
    pub artifacts_json: String,
    #[serde(default)]
    pub diff_summary_json: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesignRevisionFieldChange {
    pub path: String,
    pub before: Value,
    pub after: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignArtifactDelta {
    pub rel_path: String,
    pub kind: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_before: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_after: Option<u64>,
    pub blake3_changed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesignRevisionDiff {
    pub project_id: String,
    pub from_rev_no: i64,
    pub to_rev_no: i64,
    pub changed_fields: Vec<DesignRevisionFieldChange>,
    pub artifact_deltas: Vec<DesignArtifactDelta>,
    pub summary: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HitlLevel {
    SystemOnly,
    #[default]
    Balanced,
    Strict,
}

impl HitlLevel {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SystemOnly => "system_only",
            Self::Balanced => "balanced",
            Self::Strict => "strict",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "system_only" => Some(Self::SystemOnly),
            "balanced" => Some(Self::Balanced),
            "strict" => Some(Self::Strict),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalKind {
    SystemCommand,
    IntermediateCheckpoint,
    #[default]
    ExternalAction,
    DestructiveTool,
}

impl ApprovalKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SystemCommand => "system_command",
            Self::IntermediateCheckpoint => "intermediate_checkpoint",
            Self::ExternalAction => "external_action",
            Self::DestructiveTool => "destructive_tool",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "system_command" => Some(Self::SystemCommand),
            "intermediate_checkpoint" => Some(Self::IntermediateCheckpoint),
            "external_action" => Some(Self::ExternalAction),
            "destructive_tool" => Some(Self::DestructiveTool),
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

pub const DEFAULT_EAA_GITHUB_REPO: &str = "cuongdm75/enterprise-ai-agent";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EaaUpdateConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub auto_download: bool,
    #[serde(default = "default_eaa_check_interval_mins")]
    pub check_interval_mins: u64,
    #[serde(default = "default_eaa_github_repo")]
    pub github_repo: String,
    #[serde(default)]
    pub dismissed_version: Option<String>,
}

fn default_eaa_check_interval_mins() -> u64 {
    60
}

fn default_eaa_github_repo() -> String {
    DEFAULT_EAA_GITHUB_REPO.to_string()
}

impl Default for EaaUpdateConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_download: true,
            check_interval_mins: default_eaa_check_interval_mins(),
            github_repo: default_eaa_github_repo(),
            dismissed_version: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GatewayRouteConfig {
    pub id: String,
    pub provider: String,
    pub base_url: Option<String>,
    pub model: String,
    pub api_key_env: Option<String>,
    pub timeout_secs: Option<u64>,
    pub max_output_tokens: Option<u64>,
    pub extra_headers: BTreeMap<String, String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for GatewayRouteConfig {
    fn default() -> Self {
        Self {
            id: String::new(),
            provider: String::new(),
            base_url: None,
            model: String::new(),
            api_key_env: None,
            timeout_secs: None,
            max_output_tokens: None,
            extra_headers: BTreeMap::new(),
            enabled: true,
        }
    }
}

fn default_gateway_max_retries() -> u32 {
    2
}

fn default_gateway_base_delay_ms() -> u64 {
    300
}

fn default_gateway_max_delay_ms() -> u64 {
    5000
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GatewayRetryConfig {
    #[serde(default = "default_gateway_max_retries")]
    pub max_retries: u32,
    #[serde(default = "default_gateway_base_delay_ms")]
    pub base_delay_ms: u64,
    #[serde(default = "default_gateway_max_delay_ms")]
    pub max_delay_ms: u64,
}

impl Default for GatewayRetryConfig {
    fn default() -> Self {
        Self {
            max_retries: default_gateway_max_retries(),
            base_delay_ms: default_gateway_base_delay_ms(),
            max_delay_ms: default_gateway_max_delay_ms(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GatewayPricingOverride {
    pub input_per_million_usd: f64,
    pub output_per_million_usd: f64,
    pub cache_read_per_million_usd: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GatewayConfig {
    pub enabled: bool,
    pub primary_route: Option<String>,
    pub fallback_routes: Vec<String>,
    pub fallback_on_context_length: bool,
    pub retry: GatewayRetryConfig,
    pub routes: Vec<GatewayRouteConfig>,
    pub pricing: BTreeMap<String, GatewayPricingOverride>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub llm: LlmConfig,
    #[serde(default)]
    pub gateway: GatewayConfig,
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
    #[serde(default)]
    pub eaa_update: EaaUpdateConfig,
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
    /// Optional lightweight model (small API / local Ollama) used for background tasks
    /// such as title summarization and keyword extraction so slow WebAccount tabs are not consumed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_model: Option<String>,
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
            fast_model: None,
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

        if let Some(vm) = legacy_vision_model.map(str::trim).filter(|s| !s.is_empty())
            && !vm.eq_ignore_ascii_case(primary_model)
        {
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
    #[serde(default = "default_true")]
    pub dynamic_routing_enabled: bool,
    #[serde(default = "default_dynamic_tool_limit")]
    pub dynamic_tool_limit: usize,
    #[serde(default = "default_sticky_turn_window")]
    pub sticky_turn_window: usize,
    #[serde(default = "default_true")]
    pub enable_preflight_validation: bool,
    #[serde(default = "default_max_tool_result_tokens")]
    pub max_tool_result_tokens: usize,
    #[serde(default = "default_true")]
    pub enable_schema_minification: bool,
    #[serde(default = "default_true")]
    pub enable_semantic_routing_cache: bool,
    #[serde(default = "default_max_parallel_subagents")]
    pub max_parallel_subagents: usize,
    #[serde(default = "default_max_concurrent_api_calls")]
    pub max_concurrent_api_calls: usize,
    #[serde(default = "default_max_concurrent_local_calls")]
    pub max_concurrent_local_calls: usize,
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
    0.68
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
fn default_dynamic_tool_limit() -> usize {
    12
}
fn default_sticky_turn_window() -> usize {
    5
}
fn default_max_tool_result_tokens() -> usize {
    1_500
}
fn default_max_parallel_subagents() -> usize {
    4
}
fn default_max_concurrent_api_calls() -> usize {
    4
}
fn default_max_concurrent_local_calls() -> usize {
    2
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
            dynamic_routing_enabled: true,
            dynamic_tool_limit: default_dynamic_tool_limit(),
            sticky_turn_window: default_sticky_turn_window(),
            enable_preflight_validation: true,
            max_tool_result_tokens: default_max_tool_result_tokens(),
            enable_schema_minification: true,
            enable_semantic_routing_cache: true,
            max_parallel_subagents: default_max_parallel_subagents(),
            max_concurrent_api_calls: default_max_concurrent_api_calls(),
            max_concurrent_local_calls: default_max_concurrent_local_calls(),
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
    pub hitl_level: HitlLevel,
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
    pub system_db_path: PathBuf,
    pub knowledge_db_path: PathBuf,
    pub kb_backups_dir: PathBuf,
    pub snapshots_dir: PathBuf,
    pub traces_dir: PathBuf,
    pub scratch_dir: PathBuf,
    pub apps_dir: PathBuf,
    pub workspaces_dir: PathBuf,
    pub flows_dir: PathBuf,
    pub skills_dir: PathBuf,
    pub config_path: PathBuf,
    pub tools_index_path: PathBuf,
}

impl DataPaths {
    pub fn from_root(root: PathBuf) -> Self {
        let system_db_path = root.join("eaa_system.db");
        let knowledge_db_path = root.join("eaa_knowledge.db");
        let kb_backups_dir = root.join("backups").join("knowledge");
        Self {
            db_path: system_db_path.clone(),
            system_db_path,
            knowledge_db_path,
            kb_backups_dir,
            snapshots_dir: root.join("snapshots"),
            traces_dir: root.join("traces"),
            scratch_dir: root.join("scratch"),
            apps_dir: root.join("apps"),
            workspaces_dir: root.join("workspaces"),
            flows_dir: root.join("flows"),
            skills_dir: root.join("skills"),
            config_path: root.join("config.toml"),
            tools_index_path: root.join("tools_index.bin"),
            root,
        }
    }

    pub fn legacy_state_db_path(&self) -> PathBuf {
        self.root.join("state.db")
    }

    pub fn routing_cache_path(&self) -> PathBuf {
        self.root.join("routing_cache.bin")
    }

    pub fn subtools_index_path(&self) -> PathBuf {
        self.root.join("subtools_index.bin")
    }

    pub fn subtools_dir(&self) -> PathBuf {
        self.root.join("subtools")
    }

    pub fn tool_overrides_path(&self) -> PathBuf {
        self.root.join("tool_overrides.toml")
    }

    pub fn overrides_history_dir(&self) -> PathBuf {
        self.root.join("overrides_history")
    }

    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.root)?;
        std::fs::create_dir_all(&self.kb_backups_dir)?;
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
        assert!((def.compact_trigger_ratio - 0.68).abs() < f64::EPSILON);
        assert_eq!(def.compact_keep_recent_messages, 8);
        assert_eq!(def.max_tool_result_bytes, 8_192);
        assert_eq!(def.max_file_chunk_bytes, 16_384);
        assert_eq!(def.max_read_file_bytes, 33_554_432);
        assert_eq!(def.max_tokens_per_job, None);
        assert_eq!(def.max_tokens_per_agent, None);
        assert!(def.dynamic_routing_enabled);
        assert_eq!(def.dynamic_tool_limit, 12);
        assert_eq!(def.sticky_turn_window, 5);
        assert!(def.enable_preflight_validation);
        assert_eq!(def.max_tool_result_tokens, 1_500);
        assert!(def.enable_schema_minification);
        assert!(def.enable_semantic_routing_cache);
        assert_eq!(def.max_parallel_subagents, 4);
        assert_eq!(def.max_concurrent_api_calls, 4);
        assert_eq!(def.max_concurrent_local_calls, 2);

        let parsed: HarnessConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed.max_steps, 40);
        assert_eq!(parsed.max_active_tools, 96);
        assert_eq!(parsed.max_worker_tool_turns, 14);
        assert_eq!(parsed.context_window_tokens, 32_768);
        assert!((parsed.compact_trigger_ratio - 0.68).abs() < f64::EPSILON);
        assert_eq!(parsed.compact_keep_recent_messages, 8);
        assert_eq!(parsed.max_tool_result_bytes, 8_192);
        assert_eq!(parsed.max_file_chunk_bytes, 16_384);
        assert_eq!(parsed.max_read_file_bytes, 33_554_432);
        assert_eq!(parsed.max_tokens_per_job, None);
        assert_eq!(parsed.max_tokens_per_agent, None);
        assert!(parsed.dynamic_routing_enabled);
        assert_eq!(parsed.dynamic_tool_limit, 12);
        assert_eq!(parsed.sticky_turn_window, 5);
        assert!(parsed.enable_preflight_validation);
        assert_eq!(parsed.max_tool_result_tokens, 1_500);
        assert!(parsed.enable_schema_minification);
        assert!(parsed.enable_semantic_routing_cache);
        assert_eq!(parsed.max_parallel_subagents, 4);
        assert_eq!(parsed.max_concurrent_api_calls, 4);
        assert_eq!(parsed.max_concurrent_local_calls, 2);

        let paths = DataPaths::from_root(PathBuf::from("/tmp/agent-root"));
        assert_eq!(
            paths.tools_index_path,
            PathBuf::from("/tmp/agent-root").join("tools_index.bin")
        );
        assert_eq!(
            paths.routing_cache_path(),
            PathBuf::from("/tmp/agent-root").join("routing_cache.bin")
        );
        assert_eq!(
            paths.subtools_index_path(),
            PathBuf::from("/tmp/agent-root").join("subtools_index.bin")
        );
        assert_eq!(
            paths.tool_overrides_path(),
            PathBuf::from("/tmp/agent-root").join("tool_overrides.toml")
        );
        assert_eq!(
            paths.overrides_history_dir(),
            PathBuf::from("/tmp/agent-root").join("overrides_history")
        );
        assert_eq!(
            paths.system_db_path,
            PathBuf::from("/tmp/agent-root").join("eaa_system.db")
        );
        assert_eq!(paths.db_path, paths.system_db_path);
        assert_eq!(
            paths.knowledge_db_path,
            PathBuf::from("/tmp/agent-root").join("eaa_knowledge.db")
        );
        assert_eq!(
            paths.kb_backups_dir,
            PathBuf::from("/tmp/agent-root")
                .join("backups")
                .join("knowledge")
        );
        assert_eq!(
            paths.legacy_state_db_path(),
            PathBuf::from("/tmp/agent-root").join("state.db")
        );
    }

    #[test]
    fn data_paths_overrides_history_dir() {
        let paths = DataPaths::from_root(PathBuf::from("/tmp/eaa-data"));
        assert_eq!(
            paths.overrides_history_dir(),
            PathBuf::from("/tmp/eaa-data").join("overrides_history")
        );
    }

    #[test]
    fn data_paths_subtools_dir_matches_root_sibling() {
        let paths = DataPaths::from_root(PathBuf::from("/tmp/eaa-data"));
        assert_eq!(
            paths.subtools_dir(),
            PathBuf::from("/tmp/eaa-data").join("subtools")
        );
        assert_eq!(
            paths.subtools_dir().parent(),
            paths.subtools_index_path().parent()
        );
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
    fn eaa_update_config_defaults_and_serde_fallback() {
        let def = EaaUpdateConfig::default();
        assert!(def.enabled);
        assert!(def.auto_download);
        assert_eq!(def.check_interval_mins, 60);
        assert_eq!(def.github_repo, DEFAULT_EAA_GITHUB_REPO);
        assert_eq!(def.dismissed_version, None);

        let parsed: EaaUpdateConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed, def);

        let app: AppConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(app.eaa_update, def);

        let custom: EaaUpdateConfig = serde_json::from_str(
            r#"{"enabled":false,"check_interval_mins":120,"dismissed_version":"0.4.1"}"#,
        )
        .unwrap();
        assert!(!custom.enabled);
        assert!(custom.auto_download);
        assert_eq!(custom.check_interval_mins, 120);
        assert_eq!(custom.github_repo, DEFAULT_EAA_GITHUB_REPO);
        assert_eq!(custom.dismissed_version.as_deref(), Some("0.4.1"));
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

    #[test]
    fn gateway_config_defaults_and_serde_fallback() {
        let def = GatewayConfig::default();
        assert!(!def.enabled);
        assert_eq!(def.primary_route, None);
        assert!(def.fallback_routes.is_empty());
        assert!(!def.fallback_on_context_length);
        assert_eq!(def.retry.max_retries, 2);
        assert_eq!(def.retry.base_delay_ms, 300);
        assert_eq!(def.retry.max_delay_ms, 5000);
        assert!(def.routes.is_empty());
        assert!(def.pricing.is_empty());

        let app: AppConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(app.gateway, def);

        let route: GatewayRouteConfig = serde_json::from_str("{}").unwrap();
        assert!(route.enabled);
        assert_eq!(route, GatewayRouteConfig::default());

        let retry: GatewayRetryConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(retry, GatewayRetryConfig::default());

        let full: AppConfig = serde_json::from_str(
            r#"{
                "gateway": {
                    "enabled": true,
                    "primary_route": "anthropic-main",
                    "fallback_routes": ["openai-backup"],
                    "fallback_on_context_length": true,
                    "routes": [
                        { "id": "anthropic-main", "provider": "anthropic", "model": "claude-sonnet-4-20250514" }
                    ],
                    "pricing": {
                        "custom-model": { "input_per_million_usd": 1.5, "output_per_million_usd": 4.5 }
                    }
                }
            }"#,
        )
        .unwrap();
        assert!(full.gateway.enabled);
        assert_eq!(full.gateway.primary_route.as_deref(), Some("anthropic-main"));
        assert_eq!(full.gateway.fallback_routes, vec!["openai-backup"]);
        assert!(full.gateway.fallback_on_context_length);
        assert_eq!(full.gateway.routes.len(), 1);
        assert!(full.gateway.routes[0].enabled);
        assert_eq!(full.gateway.retry, GatewayRetryConfig::default());
        assert!((full.gateway.pricing["custom-model"].input_per_million_usd - 1.5).abs() < f64::EPSILON);
    }

    #[test]
    fn policy_config_hitl_level_and_approval_kind_defaults_and_serde() {
        let def = PolicyConfig::default();
        assert_eq!(def.hitl_level, HitlLevel::Balanced);

        // JSON serde fallback when hitl_level is omitted
        let parsed: PolicyConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed.hitl_level, HitlLevel::Balanced);

        let app: AppConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(app.policy.hitl_level, HitlLevel::Balanced);

        // Explicit HitlLevel variants + as_str / parse
        for (raw, expected) in [
            ("system_only", HitlLevel::SystemOnly),
            ("balanced", HitlLevel::Balanced),
            ("strict", HitlLevel::Strict),
        ] {
            assert_eq!(expected.as_str(), raw);
            assert_eq!(HitlLevel::parse(raw), Some(expected));
            let json_str = format!(r#"{{"hitl_level":"{raw}"}}"#);
            let cfg: PolicyConfig = serde_json::from_str(&json_str).unwrap();
            assert_eq!(cfg.hitl_level, expected);
            let roundtrip: HitlLevel =
                serde_json::from_str(&serde_json::to_string(&expected).unwrap()).unwrap();
            assert_eq!(roundtrip, expected);
        }
        assert_eq!(HitlLevel::parse("  STRICT "), Some(HitlLevel::Strict));
        assert_eq!(HitlLevel::parse("unknown"), None);

        // ApprovalKind default & serde roundtrip
        assert_eq!(ApprovalKind::default(), ApprovalKind::ExternalAction);
        for (raw, expected) in [
            ("system_command", ApprovalKind::SystemCommand),
            ("intermediate_checkpoint", ApprovalKind::IntermediateCheckpoint),
            ("external_action", ApprovalKind::ExternalAction),
            ("destructive_tool", ApprovalKind::DestructiveTool),
        ] {
            assert_eq!(expected.as_str(), raw);
            assert_eq!(ApprovalKind::parse(raw), Some(expected));
            let quoted = format!(r#""{raw}""#);
            let decoded: ApprovalKind = serde_json::from_str(&quoted).unwrap();
            assert_eq!(decoded, expected);
            let reencoded = serde_json::to_string(&decoded).unwrap();
            assert_eq!(reencoded, quoted);
        }
    }

    #[test]
    fn awaiting_input_clarification_and_design_project_types_roundtrip() {
        assert_eq!(JobStatus::AwaitingInput.as_str(), "awaiting_input");
        assert_eq!(
            JobStatus::parse("awaiting_input"),
            Some(JobStatus::AwaitingInput)
        );
        assert!(JobStatus::AwaitingInput.is_waiting_for_human());
        assert!(JobStatus::WaitingApproval.is_waiting_for_human());
        assert!(!JobStatus::Executing.is_waiting_for_human());
        assert_eq!(
            serde_json::to_string(&JobStatus::AwaitingInput).unwrap(),
            r#""awaiting_input""#
        );

        for (raw, status) in [
            ("pending", ClarificationStatus::Pending),
            ("answered", ClarificationStatus::Answered),
            ("skipped_defaults", ClarificationStatus::SkippedDefaults),
            ("superseded", ClarificationStatus::Superseded),
        ] {
            assert_eq!(status.as_str(), raw);
            assert_eq!(ClarificationStatus::parse(raw), Some(status));
        }

        let q = ClarificationQuestion {
            id: "floor_height_mm".to_string(),
            prompt: "Chiều cao mỗi tầng (mm)?".to_string(),
            input_type: ClarificationInputType::Select,
            required: true,
            options: vec![ClarificationOption {
                value: "3300".to_string(),
                label: "3.3m".to_string(),
            }],
            default: Some(serde_json::json!("3300")),
            validation: Some(ClarificationValidation {
                min: Some(2400.0),
                max: Some(6000.0),
                unit: Some("mm".to_string()),
                pattern: None,
            }),
        };
        let q_json = serde_json::to_string(&q).unwrap();
        let q_back: ClarificationQuestion = serde_json::from_str(&q_json).unwrap();
        assert_eq!(q_back, q);

        for (raw, phase) in [
            ("brief", DesignProjectPhase::Brief),
            ("clarifying", DesignProjectPhase::Clarifying),
            ("detail_2d", DesignProjectPhase::Detail2d),
            ("detail_3d", DesignProjectPhase::Detail3d),
            ("iterating", DesignProjectPhase::Iterating),
            ("finalized", DesignProjectPhase::Finalized),
        ] {
            assert_eq!(phase.as_str(), raw);
            assert_eq!(DesignProjectPhase::parse(raw), Some(phase));
        }
    }
}
