use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Coarse structured error category for telemetry, retry policies, and UI diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResearchErrorCategory {
    InvalidInput,
    SsrfBlocked,
    Tls,
    Proxy,
    Timeout,
    RateLimited,
    Challenge,
    HttpStatus,
    Network,
    Decode,
    Parse,
    ProviderFailed,
    Io,
    Knowledge,
    Orchestration,
}

impl ResearchErrorCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidInput => "invalid_input",
            Self::SsrfBlocked => "ssrf_blocked",
            Self::Tls => "tls",
            Self::Proxy => "proxy",
            Self::Timeout => "timeout",
            Self::RateLimited => "rate_limited",
            Self::Challenge => "challenge",
            Self::HttpStatus => "http_status",
            Self::Network => "network",
            Self::Decode => "decode",
            Self::Parse => "parse",
            Self::ProviderFailed => "provider_failed",
            Self::Io => "io",
            Self::Knowledge => "knowledge",
            Self::Orchestration => "orchestration",
        }
    }
}

/// Unified error type for web search, SSRF validation, HTTP fetching, and extraction.
#[derive(Debug, Error)]
pub enum ResearchError {
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),

    #[error("invalid URL: {0}")]
    InvalidUrl(String),

    #[error("SSRF blocked for {url}: {reason}")]
    SsrfBlocked { url: String, reason: String },

    #[error("TLS error for {url}: {message}")]
    Tls { url: String, message: String },

    #[error("proxy error for {url}: {message}")]
    Proxy { url: String, message: String },

    #[error("anti-bot challenge ({kind}) from {provider} for {url}")]
    Challenge {
        provider: String,
        url: String,
        kind: String,
    },

    #[error("HTTP transport error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("HTTP status {status} from {url}")]
    HttpStatus { url: String, status: u16 },

    #[error("request timed out for {url}")]
    Timeout { url: String },

    #[error("response from {url} exceeded max size ({max_bytes} bytes)")]
    ResponseTooLarge { url: String, max_bytes: u64 },

    #[error("unsupported content type '{content_type}' from {url}")]
    UnsupportedContentType { url: String, content_type: String },

    #[error("parse error: {0}")]
    ParseError(String),

    #[error("search provider '{provider}' failed: {message}")]
    ProviderFailed { provider: String, message: String },

    #[error("all search providers failed: {}", .0.join("; "))]
    AllProvidersFailed(Vec<String>),

    #[error("rate limited for domain {domain}")]
    RateLimited { domain: String },

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("knowledge store error: {0}")]
    Knowledge(#[from] agent_knowledge::KnowledgeError),

    #[error("orchestration error: {0}")]
    Orchestration(String),
}

impl ResearchError {
    /// Converts a [`reqwest::Error`] into the most specific [`ResearchError`] variant while
    /// preserving the full `.source()` error chain for TLS, proxy, timeout, and network errors.
    pub fn from_reqwest(url: impl Into<String>, err: reqwest::Error) -> Self {
        let url_str = url.into();
        let chain = crate::http::format_error_chain(&err);
        match crate::http::classify_reqwest_error(&err) {
            ResearchErrorCategory::Tls => Self::Tls {
                url: url_str,
                message: chain,
            },
            ResearchErrorCategory::Proxy => Self::Proxy {
                url: url_str,
                message: chain,
            },
            ResearchErrorCategory::Timeout => Self::Timeout { url: url_str },
            _ => Self::Http(err),
        }
    }

    /// Returns a structured error category suitable for routing, telemetry, and UI feedback.
    pub fn category(&self) -> ResearchErrorCategory {
        match self {
            Self::InvalidConfig(_) | Self::InvalidUrl(_) | Self::UnsupportedContentType { .. } => {
                ResearchErrorCategory::InvalidInput
            }
            Self::SsrfBlocked { .. } => ResearchErrorCategory::SsrfBlocked,
            Self::Tls { .. } => ResearchErrorCategory::Tls,
            Self::Proxy { .. } => ResearchErrorCategory::Proxy,
            Self::Challenge { .. } => ResearchErrorCategory::Challenge,
            Self::Timeout { .. } => ResearchErrorCategory::Timeout,
            Self::RateLimited { .. } => ResearchErrorCategory::RateLimited,
            Self::Http(err) => crate::http::classify_reqwest_error(err),
            Self::HttpStatus { status, .. } => {
                if *status == 429 {
                    ResearchErrorCategory::RateLimited
                } else if *status == 407 {
                    ResearchErrorCategory::Proxy
                } else {
                    ResearchErrorCategory::HttpStatus
                }
            }
            Self::ResponseTooLarge { .. } | Self::ParseError(_) => ResearchErrorCategory::Parse,
            Self::ProviderFailed { message, .. } => {
                let lower = message.to_ascii_lowercase();
                if lower.contains("captcha")
                    || lower.contains("turnstile")
                    || lower.contains("anomaly-modal")
                    || lower.contains("anti-bot")
                    || lower.contains("challenge")
                    || lower.contains("http 202")
                {
                    ResearchErrorCategory::Challenge
                } else {
                    let classified = crate::http::classify_error_chain_message(&lower);
                    if classified == ResearchErrorCategory::Network
                        && !lower.contains("error sending request")
                        && !lower.contains("connection")
                        && !lower.contains("dns")
                        && !lower.contains("reset")
                    {
                        ResearchErrorCategory::ProviderFailed
                    } else {
                        classified
                    }
                }
            }
            Self::AllProvidersFailed(_) => ResearchErrorCategory::ProviderFailed,
            Self::Io(_) => ResearchErrorCategory::Io,
            Self::Knowledge(_) => ResearchErrorCategory::Knowledge,
            Self::Orchestration(_) => ResearchErrorCategory::Orchestration,
        }
    }

    /// Returns `true` when the error represents an anti-bot or CAPTCHA challenge.
    pub fn is_challenge(&self) -> bool {
        self.category() == ResearchErrorCategory::Challenge
    }

    /// Returns `true` when retrying on a fallback backend or after backoff may succeed.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self.category(),
            ResearchErrorCategory::Timeout
                | ResearchErrorCategory::RateLimited
                | ResearchErrorCategory::Network
        ) || matches!(self, Self::HttpStatus { status, .. } if *status >= 500 || *status == 408)
    }

    /// Formats this error with its full inner `.source()` chain when available.
    pub fn detailed_message(&self) -> String {
        match self {
            Self::Http(err) => format!(
                "HTTP transport error ({}): {}",
                self.category().as_str(),
                crate::http::format_error_chain(err)
            ),
            Self::Io(err) => format!("I/O error: {}", crate::http::format_error_chain(err)),
            Self::Knowledge(err) => {
                format!(
                    "knowledge store error: {}",
                    crate::http::format_error_chain(err)
                )
            }
            _ => self.to_string(),
        }
    }
}

pub type Result<T> = std::result::Result<T, ResearchError>;
