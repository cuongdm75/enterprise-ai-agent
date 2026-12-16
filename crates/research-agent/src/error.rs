use thiserror::Error;

/// Unified error type for web search, SSRF validation, HTTP fetching, and extraction.
#[derive(Debug, Error)]
pub enum ResearchError {
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),

    #[error("invalid URL: {0}")]
    InvalidUrl(String),

    #[error("SSRF blocked for {url}: {reason}")]
    SsrfBlocked { url: String, reason: String },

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

pub type Result<T> = std::result::Result<T, ResearchError>;
