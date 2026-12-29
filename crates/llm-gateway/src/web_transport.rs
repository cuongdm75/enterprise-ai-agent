use std::fmt;
use std::str::FromStr;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::types::GatewayResult;

pub const WEB_CHATGPT_MODEL_ALIAS: &str = "web/chatgpt-default";
pub const WEB_CLAUDE_MODEL_ALIAS: &str = "web/claude-default";
pub const WEB_GEMINI_MODEL_ALIAS: &str = "web/gemini-default";
pub const WEB_SUBSCRIPTION_COST_LABEL: &str = "Web Subscription";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum WebProviderKind {
    #[serde(rename = "chatgpt_web")]
    ChatGptWeb,
    #[serde(rename = "claude_web")]
    ClaudeWeb,
    #[serde(rename = "gemini_web")]
    GeminiWeb,
}

impl WebProviderKind {
    pub const ALL: [Self; 3] = [Self::ChatGptWeb, Self::ClaudeWeb, Self::GeminiWeb];

    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::ChatGptWeb => "chatgpt_web",
            Self::ClaudeWeb => "claude_web",
            Self::GeminiWeb => "gemini_web",
        }
    }

    pub const fn profile_dir_name(&self) -> &'static str {
        match self {
            Self::ChatGptWeb => "chatgpt",
            Self::ClaudeWeb => "claude",
            Self::GeminiWeb => "gemini",
        }
    }

    pub const fn model_alias(&self) -> &'static str {
        match self {
            Self::ChatGptWeb => WEB_CHATGPT_MODEL_ALIAS,
            Self::ClaudeWeb => WEB_CLAUDE_MODEL_ALIAS,
            Self::GeminiWeb => WEB_GEMINI_MODEL_ALIAS,
        }
    }

    pub const fn model_prefix(&self) -> &'static str {
        match self {
            Self::ChatGptWeb => "web/chatgpt/",
            Self::ClaudeWeb => "web/claude/",
            Self::GeminiWeb => "web/gemini/",
        }
    }

    /// Formats a model alias for a specific variant (e.g. `web/gemini/4-neon`).
    /// Falls back to the default alias when `variant` is empty or `"default"`.
    pub fn format_model_alias(&self, variant: &str) -> String {
        let trimmed = variant.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
            return self.model_alias().to_string();
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with(self.model_prefix()) || lower == self.model_alias() {
            return trimmed.to_string();
        }
        format!("{}{}", self.model_prefix(), trimmed)
    }

    /// Extracts the requested model variant from a `web/<provider>/<variant>` alias.
    /// Returns `None` for default aliases (`web/gemini-default`, `web/gemini`, `web/gemini/default`).
    pub fn extract_model_variant(model: &str) -> Option<String> {
        let trimmed = model.trim();
        let lower = trimmed.to_ascii_lowercase();
        for kind in Self::ALL {
            let prefix = kind.model_prefix();
            if lower.starts_with(prefix) {
                let variant = trimmed[prefix.len()..].trim();
                if !variant.is_empty() && !variant.eq_ignore_ascii_case("default") {
                    return Some(variant.to_string());
                }
                return None;
            }
        }
        None
    }

    pub const fn route_id(&self) -> &'static str {
        self.model_alias()
    }

    pub const fn display_label(&self) -> &'static str {
        match self {
            Self::ChatGptWeb => "ChatGPT",
            Self::ClaudeWeb => "Claude",
            Self::GeminiWeb => "Gemini",
        }
    }

    pub const fn login_url(&self) -> &'static str {
        match self {
            Self::ChatGptWeb => "https://chatgpt.com/",
            Self::ClaudeWeb => "https://claude.ai/",
            Self::GeminiWeb => "https://gemini.google.com/app",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        let lower = s.trim().to_ascii_lowercase();
        if let Some(kind) = Self::from_model_alias(&lower) {
            return Some(kind);
        }
        match lower.as_str() {
            "chatgpt_web" | "chat_gpt_web" | "chatgpt-web" | "chatgpt" => Some(Self::ChatGptWeb),
            "claude_web" | "claude-web" => Some(Self::ClaudeWeb),
            "gemini_web" | "gemini-web" => Some(Self::GeminiWeb),
            _ => None,
        }
    }

    pub fn from_model_alias(model: &str) -> Option<Self> {
        let lower = model.trim().to_ascii_lowercase();
        if lower == WEB_CHATGPT_MODEL_ALIAS
            || lower == "web/chatgpt"
            || lower.starts_with("web/chatgpt/")
        {
            Some(Self::ChatGptWeb)
        } else if lower == WEB_CLAUDE_MODEL_ALIAS
            || lower == "web/claude"
            || lower.starts_with("web/claude/")
        {
            Some(Self::ClaudeWeb)
        } else if lower == WEB_GEMINI_MODEL_ALIAS
            || lower == "web/gemini"
            || lower.starts_with("web/gemini/")
        {
            Some(Self::GeminiWeb)
        } else {
            None
        }
    }
}

impl fmt::Display for WebProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for WebProviderKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| format!("unknown web provider `{s}`"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebProviderStatus {
    #[default]
    Disconnected,
    LoggingIn,
    Connected,
    RequiresAttention,
}

impl WebProviderStatus {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Disconnected => "disconnected",
            Self::LoggingIn => "logging_in",
            Self::Connected => "connected",
            Self::RequiresAttention => "requires_attention",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "disconnected" => Some(Self::Disconnected),
            "logging_in" | "logging-in" | "loggingin" => Some(Self::LoggingIn),
            "connected" => Some(Self::Connected),
            "requires_attention" | "requires-attention" | "requiresattention" => {
                Some(Self::RequiresAttention)
            }
            _ => None,
        }
    }
}

impl fmt::Display for WebProviderStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebAccountInfo {
    pub provider: WebProviderKind,
    pub status: WebProviderStatus,
    pub display_name: Option<String>,
    pub last_verified_at: Option<i64>,
}

impl WebAccountInfo {
    pub fn disconnected(provider: WebProviderKind) -> Self {
        Self {
            provider,
            status: WebProviderStatus::Disconnected,
            display_name: None,
            last_verified_at: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebDiscoveredModel {
    pub id: String,
    pub label: String,
    pub model_alias: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(default)]
    pub is_active: bool,
    #[serde(default)]
    pub discovered: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WebStreamEvent {
    Delta(String),
    /// Authoritative full-response snapshot emitted when a cumulative web provider (e.g. Gemini)
    /// rewrites an earlier prefix mid-stream (such as auto-linking/unlinking a partial URL).
    /// Receivers must reset their incremental accumulator/parser and rebuild from this snapshot.
    Replace(String),
    /// Non-content keepalive emitted while a web model is thinking/generating before
    /// the next visible text delta arrives.
    Heartbeat,
    Done,
    RateLimited { retry_after_secs: Option<u64> },
    AuthRequired,
    Error(String),
}

/// Pure-Rust transport abstraction decoupling `llm-gateway` from Tauri / WebView UI.
///
/// The Tauri desktop backend implements this trait (`TauriWebSessionTransport`) and injects it
/// into `AgentRuntime` / `LlmGateway`, while standalone tests use `MockWebSessionTransport`.
#[async_trait]
pub trait WebSessionTransport: Send + Sync {
    async fn send_prompt(
        &self,
        provider: WebProviderKind,
        request_id: &str,
        prompt: &str,
        is_new_chat: bool,
    ) -> GatewayResult<mpsc::Receiver<WebStreamEvent>>;

    /// Sends a prompt with an optional target model variant (e.g. `"4-neon"`, `"2.5-pro"`,
    /// `"gpt-5"`, `"opus-4"`). Default implementation delegates to [`Self::send_prompt`] so
    /// existing mock transports stay source-compatible.
    async fn send_prompt_with_model(
        &self,
        provider: WebProviderKind,
        request_id: &str,
        prompt: &str,
        is_new_chat: bool,
        _model_variant: Option<&str>,
    ) -> GatewayResult<mpsc::Receiver<WebStreamEvent>> {
        self.send_prompt(provider, request_id, prompt, is_new_chat)
            .await
    }

    /// Attempts to recover/reload the underlying WebView session after a recoverable
    /// pre-first-token error. Returns `true` if the session was recovered and the caller
    /// may safely retry once with a fresh chat.
    async fn recover_session(&self, _provider: WebProviderKind, _reason: &str) -> bool {
        false
    }

    async fn check_status(&self, provider: WebProviderKind) -> WebAccountInfo;
}

/// Returns true if `model` refers to one of the registered `web/*` subscription aliases.
pub fn is_web_model_alias(model: &str) -> bool {
    WebProviderKind::from_model_alias(model).is_some()
}

/// Incremental local token counter matching [`estimate_tokens_local`] without
/// buffering the entire streamed output in memory.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct LocalTokenCounter {
    ascii_chars: u64,
    non_ascii_chars: u64,
    has_non_whitespace: bool,
}

impl LocalTokenCounter {
    pub(crate) fn push_str(&mut self, text: &str) {
        for ch in text.chars() {
            if !ch.is_whitespace() {
                self.has_non_whitespace = true;
            }
            if ch.is_ascii() {
                self.ascii_chars += 1;
            } else {
                self.non_ascii_chars += 1;
            }
        }
    }

    pub(crate) fn finish(&self) -> u64 {
        if !self.has_non_whitespace {
            return 0;
        }
        (self.ascii_chars.div_ceil(4) + self.non_ascii_chars.div_ceil(2)).max(1)
    }
}

/// Local tokenizer approximation for web-subscription calls where the remote web UI
/// does not return exact API token counts.
///
/// Uses ~4 chars/token for ASCII/Latin text and ~2 chars/token for non-ASCII (e.g., CJK/Vietnamese
/// multi-byte scripts), always returning at least 1 for non-empty input.
pub fn estimate_tokens_local(text: &str) -> u64 {
    let mut counter = LocalTokenCounter::default();
    counter.push_str(text);
    counter.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_provider_kind_serde_and_aliases() {
        for kind in WebProviderKind::ALL {
            let json = serde_json::to_string(&kind).unwrap();
            let roundtrip: WebProviderKind = serde_json::from_str(&json).unwrap();
            assert_eq!(roundtrip, kind);
            assert_eq!(WebProviderKind::parse(kind.as_str()), Some(kind));
            assert_eq!(WebProviderKind::parse(kind.model_alias()), Some(kind));
            assert_eq!(WebProviderKind::from_model_alias(kind.model_alias()), Some(kind));
            assert!(is_web_model_alias(kind.model_alias()));
        }
        assert_eq!(
            serde_json::to_string(&WebProviderKind::ChatGptWeb).unwrap(),
            "\"chatgpt_web\""
        );
        assert_eq!(
            serde_json::to_string(&WebProviderKind::ClaudeWeb).unwrap(),
            "\"claude_web\""
        );
        assert_eq!(
            serde_json::to_string(&WebProviderKind::GeminiWeb).unwrap(),
            "\"gemini_web\""
        );
        assert_eq!(WebProviderKind::ChatGptWeb.model_alias(), "web/chatgpt-default");
        assert_eq!(WebProviderKind::ClaudeWeb.model_alias(), "web/claude-default");
        assert_eq!(WebProviderKind::GeminiWeb.model_alias(), "web/gemini-default");
        assert!(!is_web_model_alias("gpt-4o"));

        // Model variant aliases for Gemini, ChatGPT, and Claude Web
        assert_eq!(
            WebProviderKind::parse("web/gemini/4-neon"),
            Some(WebProviderKind::GeminiWeb)
        );
        assert_eq!(
            WebProviderKind::parse("web/gemini/4-hydrogen"),
            Some(WebProviderKind::GeminiWeb)
        );
        assert_eq!(
            WebProviderKind::parse("web/gemini/4-carbon"),
            Some(WebProviderKind::GeminiWeb)
        );
        assert_eq!(
            WebProviderKind::parse("web/chatgpt/gpt-5"),
            Some(WebProviderKind::ChatGptWeb)
        );
        assert_eq!(
            WebProviderKind::parse("web/claude/opus-4"),
            Some(WebProviderKind::ClaudeWeb)
        );
        assert!(is_web_model_alias("web/gemini/4-neon"));
        assert_eq!(
            WebProviderKind::extract_model_variant("web/gemini/4-neon").as_deref(),
            Some("4-neon")
        );
        assert_eq!(
            WebProviderKind::extract_model_variant("web/gemini-default"),
            None
        );
        assert_eq!(
            WebProviderKind::GeminiWeb.format_model_alias("4-neon"),
            "web/gemini/4-neon"
        );
        assert_eq!(
            WebProviderKind::GeminiWeb.format_model_alias("default"),
            "web/gemini-default"
        );
    }

    #[test]
    fn web_provider_status_serde() {
        let cases = [
            (WebProviderStatus::Disconnected, "\"disconnected\""),
            (WebProviderStatus::LoggingIn, "\"logging_in\""),
            (WebProviderStatus::Connected, "\"connected\""),
            (WebProviderStatus::RequiresAttention, "\"requires_attention\""),
        ];
        for (status, expected) in cases {
            assert_eq!(serde_json::to_string(&status).unwrap(), expected);
            assert_eq!(WebProviderStatus::parse(status.as_str()), Some(status));
        }
    }

    #[test]
    fn local_token_estimator_handles_ascii_and_unicode() {
        assert_eq!(estimate_tokens_local(""), 0);
        assert_eq!(estimate_tokens_local("   "), 0);
        assert_eq!(estimate_tokens_local("hello world!"), 3);
        let vn = estimate_tokens_local("Xin chào thế giới");
        assert!(vn >= 5);

        let mut streamed = LocalTokenCounter::default();
        streamed.push_str("Xin chào ");
        streamed.push_str("thế giới");
        assert_eq!(streamed.finish(), vn);
    }
}
