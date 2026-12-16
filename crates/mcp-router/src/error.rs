//! Error types for the `mcp-router` crate.

use thiserror::Error;

/// Unified error type returned by `mcp-router` operations.
#[derive(Debug, Error)]
pub enum RouterError {
    /// Underlying filesystem or I/O error.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON serialization or deserialization error.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    /// TOML deserialization error.
    #[error("toml error: {0}")]
    Toml(#[from] toml::de::Error),

    /// TOML serialization error.
    #[error("toml serialization error: {0}")]
    TomlSer(#[from] toml::ser::Error),

    /// Binary index serialization or deserialization error.
    #[error("bincode error: {0}")]
    Bincode(#[from] bincode::Error),

    /// Error propagated from `agent-mcp` transport or supervisor.
    #[error("mcp supervisor error: {0}")]
    Mcp(#[from] agent_mcp::McpError),

    /// Error propagated from `agent-storage` (`eaa_system.db`).
    #[error("storage error: {0}")]
    Storage(#[from] agent_storage::StorageError),

    /// An internal synchronization lock was poisoned.
    #[error("lock poisoned: {0}")]
    LockPoisoned(String),

    /// Corrupt, incompatible, or unrecognized `tools_index.bin` file.
    #[error("invalid tool index format: {0}")]
    InvalidIndexFormat(String),

    /// Failed to compile a tool's JSON Schema for preflight validation.
    #[error("failed to compile JSON Schema for `{tool}`: {detail}")]
    SchemaCompile { tool: String, detail: String },

    /// Embedding backend error (local or ONNX runtime).
    #[error("embedder error: {0}")]
    Embedder(String),

    /// Invalid arguments passed to a meta-tool.
    #[error("invalid arguments for meta-tool `{tool}`: {detail}")]
    InvalidMetaToolArgs { tool: String, detail: String },

    /// Attempted to execute an unrecognized meta-tool name.
    #[error("unknown meta-tool `{0}`")]
    UnknownMetaTool(String),

    /// Referenced a tool full name that does not exist in the registry.
    #[error("unknown tool `{0}`")]
    UnknownTool(String),

    /// Invalid, corrupted, or tampered `.eaa-opt` optimization pack.
    #[error("optimization pack error: {0}")]
    OptimizationPack(String),

    /// ZIP archive compression or decompression error.
    #[error("zip error: {0}")]
    Zip(#[from] zip::result::ZipError),
}

/// Convenience result alias for `mcp-router`.
pub type Result<T> = std::result::Result<T, RouterError>;
