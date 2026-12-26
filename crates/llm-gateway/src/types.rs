use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use agent_llm::{ChatResponse, LlmError, TokenUsage};
use agent_types::ToolCall;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::accounting::ModelPricing;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    OpenAiCompatible,
    Anthropic,
    Gemini,
    LocalBridge,
    Ollama,
    WebAccount,
}

impl ProviderKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "openai_compatible",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::LocalBridge => "local_bridge",
            Self::Ollama => "ollama",
            Self::WebAccount => "web_account",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        if crate::web_transport::WebProviderKind::parse(s).is_some() {
            return Some(Self::WebAccount);
        }
        match s.trim().to_ascii_lowercase().as_str() {
            "openai"
            | "openai_compatible"
            | "openai-compatible"
            | "openrouter"
            | "vllm"
            | "lmstudio" => Some(Self::OpenAiCompatible),
            "anthropic" | "claude" => Some(Self::Anthropic),
            "gemini" | "google" | "google_gemini" => Some(Self::Gemini),
            "local_bridge" | "local-bridge" | "bridge" => Some(Self::LocalBridge),
            "ollama" => Some(Self::Ollama),
            "web_account"
            | "web-account"
            | "web" => Some(Self::WebAccount),
            _ => None,
        }
    }
}

impl fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Error)]
pub enum GatewayError {
    #[error("http request error: {}", agent_llm::format_reqwest_error(.0))]
    Http(#[from] reqwest::Error),
    #[error("provider `{provider}` api error ({status}): {body}")]
    Api {
        provider: String,
        status: u16,
        body: String,
    },
    #[error("json parse error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("missing API key for provider `{provider}`")]
    MissingApiKey { provider: String },
    #[error("request payload too large ({size_bytes} bytes > {max_bytes} bytes)")]
    PayloadTooLarge { size_bytes: usize, max_bytes: usize },
    #[error("all gateway providers failed: {}", attempts.join("; "))]
    NoHealthyProvider { attempts: Vec<String> },
    #[error("provider `{0}` not found")]
    ProviderNotFound(String),
    #[error("invalid gateway configuration: {0}")]
    InvalidConfig(String),
    #[error("provider `{provider}` does not support operation `{operation}`")]
    UnsupportedOperation { provider: String, operation: String },
    #[error("provider `{provider}` rate limited: {message}")]
    RateLimited {
        provider: String,
        retry_after_secs: Option<u64>,
        message: String,
    },
    #[error("provider `{provider}` authentication required: {message}")]
    AuthenticationRequired { provider: String, message: String },
    #[error("provider `{provider}` timed out after {timeout_secs}s")]
    Timeout { provider: String, timeout_secs: u64 },
    #[error("provider `{provider}` timed out after {timeout_secs}s ({phase})")]
    TimeoutDetail {
        provider: String,
        timeout_secs: u64,
        phase: String,
    },
    #[error("upstream llm error: {0}")]
    Upstream(#[from] LlmError),
}

impl From<GatewayError> for LlmError {
    fn from(err: GatewayError) -> Self {
        match err {
            GatewayError::Http(e) => LlmError::Http(e),
            GatewayError::Api { status, body, .. } => LlmError::Api { status, body },
            GatewayError::Json(e) => LlmError::Json(e),
            GatewayError::MissingApiKey { provider } => LlmError::MissingProviderApiKey(provider),
            GatewayError::PayloadTooLarge {
                size_bytes,
                max_bytes,
            } => LlmError::PayloadTooLarge {
                size_bytes,
                max_bytes,
            },
            GatewayError::Upstream(e) => e,
            other @ GatewayError::RateLimited { .. } => LlmError::Api {
                status: 429,
                body: other.to_string(),
            },
            other @ GatewayError::AuthenticationRequired { .. } => LlmError::Api {
                status: 401,
                body: other.to_string(),
            },
            other @ (GatewayError::Timeout { .. } | GatewayError::TimeoutDetail { .. }) => {
                LlmError::Api {
                    status: 408,
                    body: other.to_string(),
                }
            }
            other @ GatewayError::NoHealthyProvider { .. } => LlmError::Api {
                status: 503,
                body: other.to_string(),
            },
            other @ (GatewayError::ProviderNotFound(_) | GatewayError::InvalidConfig(_)) => {
                LlmError::Api {
                    status: 400,
                    body: other.to_string(),
                }
            }
            other @ GatewayError::UnsupportedOperation { .. } => LlmError::Api {
                status: 501,
                body: other.to_string(),
            },
        }
    }
}

pub type GatewayResult<T> = std::result::Result<T, GatewayError>;

fn default_timeout_secs() -> u64 {
    120
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayProviderConfig {
    pub id: String,
    pub kind: ProviderKind,
    pub base_url: String,
    pub model: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub max_output_tokens: Option<u64>,
    #[serde(default)]
    pub extra_headers: BTreeMap<String, String>,
    #[serde(default)]
    pub pricing: Option<ModelPricing>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl GatewayProviderConfig {
    pub fn new(
        id: impl Into<String>,
        kind: ProviderKind,
        base_url: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            kind,
            base_url: base_url.into(),
            model: model.into(),
            api_key: None,
            timeout_secs: default_timeout_secs(),
            max_output_tokens: None,
            extra_headers: BTreeMap::new(),
            pricing: None,
            enabled: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryPolicy {
    pub max_retries: usize,
    pub base_delay_ms: u64,
    pub max_delay_ms: u64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 2,
            base_delay_ms: 300,
            max_delay_ms: 5_000,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FallbackPolicy {
    pub fallback_on_rate_limit: bool,
    pub fallback_on_server_error: bool,
    pub fallback_on_timeout: bool,
    pub fallback_on_transport_error: bool,
    pub fallback_on_context_length: bool,
    #[serde(default = "default_true")]
    pub fallback_on_auth_required: bool,
}

impl Default for FallbackPolicy {
    fn default() -> Self {
        Self {
            fallback_on_rate_limit: true,
            fallback_on_server_error: true,
            fallback_on_timeout: true,
            fallback_on_transport_error: true,
            fallback_on_context_length: false,
            fallback_on_auth_required: true,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageStats {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
}

impl UsageStats {
    pub fn to_token_usage(&self) -> TokenUsage {
        TokenUsage {
            prompt_tokens: self.prompt_tokens,
            completion_tokens: self.completion_tokens,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StreamEvent {
    TextDelta(String),
    ToolCallDelta {
        index: usize,
        id: Option<String>,
        name: Option<String>,
        arguments_delta: String,
    },
    Usage(UsageStats),
    Done {
        finish_reason: Option<String>,
    },
}

pub type StreamEventCallback = Arc<dyn Fn(StreamEvent) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayFallbackEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    pub from_route_id: String,
    pub from_provider_kind: ProviderKind,
    pub from_model: String,
    pub to_route_id: String,
    pub to_provider_kind: ProviderKind,
    pub to_model: String,
    pub reason: String,
    pub circuit_opened: bool,
    pub latency_ms: u64,
    pub timestamp: String,
}

pub type FallbackEventCallback = Arc<dyn Fn(GatewayFallbackEvent) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServedRouteInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    pub route_id: String,
    #[serde(default)]
    pub requested_route: String,
    #[serde(default)]
    pub effective_provider: String,
    pub provider_kind: ProviderKind,
    pub model: String,
    pub fallback_used: bool,
    pub fallback_reason: Option<String>,
    pub latency_ms: u64,
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NormalizedChatResponse {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: UsageStats,
    pub finish_reason: Option<String>,
    pub model: String,
}

#[derive(Debug, Clone)]
pub struct GatewayChatResponse {
    pub response: ChatResponse,
    pub usage: UsageStats,
    pub provider_id: String,
    pub provider_kind: ProviderKind,
    pub model: String,
    pub effective_provider: String,
    pub effective_model: String,
    pub requested_route: String,
    pub fallback_reason: Option<String>,
    pub finish_reason: Option<String>,
    pub cost_usd: f64,
    pub cost_label: Option<String>,
    pub latency_ms: u64,
    pub attempts: usize,
    pub fallback_used: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResponseFormat {
    JsonObject,
    JsonSchema {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        schema: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        strict: Option<bool>,
    },
}

impl ResponseFormat {
    /// Serializes this format for OpenAI-compatible APIs (OpenAI, vLLM, llama.cpp, LM Studio).
    pub fn to_openai_value(&self) -> serde_json::Value {
        match self {
            Self::JsonObject => serde_json::json!({ "type": "json_object" }),
            Self::JsonSchema {
                name,
                description,
                schema,
                strict,
            } => {
                let mut json_schema = serde_json::Map::new();
                json_schema.insert("name".to_string(), serde_json::Value::String(name.clone()));
                if let Some(desc) = description {
                    json_schema.insert(
                        "description".to_string(),
                        serde_json::Value::String(desc.clone()),
                    );
                }
                json_schema.insert("schema".to_string(), schema.clone());
                if let Some(is_strict) = strict {
                    json_schema.insert("strict".to_string(), serde_json::Value::Bool(*is_strict));
                }
                serde_json::json!({
                    "type": "json_schema",
                    "json_schema": serde_json::Value::Object(json_schema),
                })
            }
        }
    }

    /// Serializes this format for Ollama native `/api/chat` (`"format": "json"` or `"format": <schema>`).
    pub fn to_ollama_value(&self) -> serde_json::Value {
        match self {
            Self::JsonObject => serde_json::Value::String("json".to_string()),
            Self::JsonSchema { schema, .. } => schema.clone(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GatewayRequestOptions {
    pub provider_id: Option<String>,
    pub model_override: Option<String>,
    pub max_output_tokens: Option<u64>,
    pub temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_format: Option<ResponseFormat>,
}

impl GatewayRequestOptions {
    pub fn with_json_object(mut self) -> Self {
        self.response_format = Some(ResponseFormat::JsonObject);
        self
    }

    pub fn with_json_schema(mut self, name: impl Into<String>, schema: serde_json::Value) -> Self {
        self.response_format = Some(ResponseFormat::JsonSchema {
            name: name.into(),
            description: None,
            schema,
            strict: None,
        });
        self
    }

    pub fn with_json_schema_detailed(
        mut self,
        name: impl Into<String>,
        description: Option<String>,
        schema: serde_json::Value,
        strict: Option<bool>,
    ) -> Self {
        self.response_format = Some(ResponseFormat::JsonSchema {
            name: name.into(),
            description,
            schema,
            strict,
        });
        self
    }

    pub fn with_response_format(mut self, response_format: ResponseFormat) -> Self {
        self.response_format = Some(response_format);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddingRequest {
    #[serde(default)]
    pub model: String,
    pub inputs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<usize>,
}

impl EmbeddingRequest {
    pub fn new(model: impl Into<String>, inputs: Vec<String>) -> Self {
        Self {
            model: model.into(),
            inputs,
            dimensions: None,
        }
    }

    pub fn with_dimensions(mut self, dimensions: usize) -> Self {
        self.dimensions = Some(dimensions);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EmbeddingResponse {
    pub embeddings: Vec<Vec<f32>>,
    pub dim: usize,
    pub model: String,
    pub usage: UsageStats,
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_llm::{is_context_length_error, is_image_unsupported_error};

    #[test]
    fn provider_kind_parses_all_aliases_and_roundtrips() {
        let cases = [
            ("openai", ProviderKind::OpenAiCompatible),
            ("openai_compatible", ProviderKind::OpenAiCompatible),
            ("openai-compatible", ProviderKind::OpenAiCompatible),
            ("openrouter", ProviderKind::OpenAiCompatible),
            ("vllm", ProviderKind::OpenAiCompatible),
            ("lmstudio", ProviderKind::OpenAiCompatible),
            ("anthropic", ProviderKind::Anthropic),
            ("claude", ProviderKind::Anthropic),
            ("gemini", ProviderKind::Gemini),
            ("google", ProviderKind::Gemini),
            ("google_gemini", ProviderKind::Gemini),
            ("local_bridge", ProviderKind::LocalBridge),
            ("local-bridge", ProviderKind::LocalBridge),
            ("bridge", ProviderKind::LocalBridge),
            ("ollama", ProviderKind::Ollama),
            ("web_account", ProviderKind::WebAccount),
            ("gemini_web", ProviderKind::WebAccount),
            ("chatgpt_web", ProviderKind::WebAccount),
            ("claude_web", ProviderKind::WebAccount),
            ("web/gemini-default", ProviderKind::WebAccount),
            ("web/gemini/4-neon", ProviderKind::WebAccount),
            ("web/gemini/pro", ProviderKind::WebAccount),
            ("web/chatgpt/gpt-5", ProviderKind::WebAccount),
            ("web/claude/opus-4", ProviderKind::WebAccount),
        ];
        for (alias, expected) in cases {
            assert_eq!(ProviderKind::parse(alias), Some(expected), "alias={alias}");
        }
        assert_eq!(ProviderKind::parse("unknown"), None);
    }

    #[test]
    fn gateway_error_converts_to_llm_error_preserving_classifiers() {
        let img_err = GatewayError::Api {
            provider: "openai".into(),
            status: 400,
            body: "this model does not support image input".into(),
        };
        let llm_img: LlmError = img_err.into();
        assert!(is_image_unsupported_error(&llm_img));

        let ctx_err = GatewayError::PayloadTooLarge {
            size_bytes: 9_000_000,
            max_bytes: 8_000_000,
        };
        let llm_ctx: LlmError = ctx_err.into();
        assert!(is_context_length_error(&llm_ctx));

        let missing = GatewayError::MissingApiKey {
            provider: "anthropic".into(),
        };
        let llm_missing: LlmError = missing.into();
        assert!(matches!(llm_missing, LlmError::MissingProviderApiKey(p) if p == "anthropic"));
    }

    #[test]
    fn response_format_backward_compat_and_builders() {
        assert!(GatewayRequestOptions::default().response_format.is_none());

        let old_json = r#"{"provider_id":"local","model_override":null,"max_output_tokens":512,"temperature":0.1}"#;
        let parsed: GatewayRequestOptions = serde_json::from_str(old_json).unwrap();
        assert!(parsed.response_format.is_none());
        let reserialized = serde_json::to_value(&parsed).unwrap();
        assert!(reserialized.get("response_format").is_none());

        let json_obj_opts = GatewayRequestOptions::default().with_json_object();
        let rf = json_obj_opts.response_format.as_ref().unwrap();
        assert_eq!(rf.to_openai_value(), serde_json::json!({ "type": "json_object" }));
        assert_eq!(rf.to_ollama_value(), serde_json::json!("json"));
        let roundtrip: GatewayRequestOptions =
            serde_json::from_str(&serde_json::to_string(&json_obj_opts).unwrap()).unwrap();
        assert_eq!(roundtrip.response_format, Some(ResponseFormat::JsonObject));

        let schema = serde_json::json!({
            "type": "object",
            "properties": { "ok": { "type": "boolean" } },
            "required": ["ok"],
            "additionalProperties": false
        });
        let minimal_schema_opts =
            GatewayRequestOptions::default().with_json_schema("status", schema.clone());
        let min_rf = minimal_schema_opts.response_format.as_ref().unwrap();
        assert_eq!(
            min_rf.to_openai_value(),
            serde_json::json!({
                "type": "json_schema",
                "json_schema": {
                    "name": "status",
                    "schema": schema
                }
            })
        );
        assert_eq!(min_rf.to_ollama_value(), schema);

        let detailed_opts = GatewayRequestOptions::default().with_json_schema_detailed(
            "status",
            Some("Status payload".to_string()),
            schema.clone(),
            Some(true),
        );
        let det_rf = detailed_opts.response_format.as_ref().unwrap();
        assert_eq!(
            det_rf.to_openai_value(),
            serde_json::json!({
                "type": "json_schema",
                "json_schema": {
                    "name": "status",
                    "description": "Status payload",
                    "schema": schema,
                    "strict": true
                }
            })
        );
        assert_eq!(det_rf.to_ollama_value(), schema);
        let det_roundtrip: ResponseFormat =
            serde_json::from_str(&serde_json::to_string(det_rf).unwrap()).unwrap();
        assert_eq!(&det_roundtrip, det_rf);
    }
}
