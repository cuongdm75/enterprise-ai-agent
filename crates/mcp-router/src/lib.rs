//! Dynamic MCP Tool Router, Bincode Indexer, Hybrid Semantic + BM25 Retriever,
//! Sticky Tool Window, Discovery Meta-Tools, and Preflight JSON Schema Validator.
//!
//! Architecture highlights:
//! - **Zero-DB Tool Index**: Tool schemas, metadata, and embeddings live in an
//!   atomic bincode file (`tools_index.bin`) with hot/cold separation so cold
//!   JSON schemas are never parsed until selected for an active LLM turn.
//! - **Sub-2ms Hybrid Retrieval**: `0.7 * cosine + 0.3 * bm25_exact_norm` over
//!   Vietnamese-folded text, domain aliases, and technical tags.
//! - **Meta-Tool Discovery + Sticky Window**: Pins 2 discovery meta-tools and
//!   caps each LLM turn at 10–15 tools (meta-tools + sticky/unlocked + top-K).
//! - **Preflight Validation**: Compiles & caches `jsonschema` validators per tool
//!   and produces actionable error feedback before hitting MCP processes.

pub mod catalog_fixtures;
pub mod command_guard;
pub mod craft_catalog;
pub mod diagnostics;
pub mod domain;
pub mod embedder;
pub mod error;
pub mod fast_resolver;
pub mod meta_tools;
pub mod minify;
pub mod optimization_pack;
pub mod overrides;
pub mod registry;
pub mod retriever;
pub mod routing_cache;
pub mod sticky;
pub mod subdomain;
pub mod subtool_index;
pub mod validator;

pub use catalog_fixtures::build_mock_catalog;
pub use command_guard::{
    CommandGuardOutcome, CommandGuardViolation, MAX_SUGGESTIONS, PreMcpCommandGuard,
};
pub use craft_catalog::{
    bundled_craft_overrides, bundled_craft_tools, bundled_craft_tools_for_servers,
};
pub use diagnostics::{
    AppStatusDiagnostic, DomainRoutingTelemetryRow, HybridRoutingReport, RoutingDiagnosticReport,
    RoutingDiagnosticRow, SubtoolDiagnosticReport, SubtoolDiagnosticRow, diagnose_routing,
    diagnose_subtools, format_diagnostic_table, format_hybrid_routing_report,
    format_subtool_diagnostic_table,
};
pub use domain::{ActionGroup, AppDomain, ExecutionMode, domain_scope_for_server};
pub use embedder::{
    DEFAULT_EMBED_DIM, Embedder, LocalHashEmbedder, cosine_similarity, default_embedder,
    fold_vietnamese_ascii,
};
#[cfg(feature = "onnx-fastembed")]
pub use embedder::FastEmbedder;
pub use error::{Result, RouterError};
pub use fast_resolver::{
    BatchTransport, DEFAULT_MAX_TOOLS, ExecutionHint, ExecutionPath, FastResolutionResult,
    FastToolResolver, HotAppEntry, HotReloadSummary, HotToolEntry, HotToolRegistry,
    HotToolSourceKind, MAX_MAX_TOOLS, MIN_MAX_TOOLS, PersistedToolVector, ResolveRequest,
    ResolvedTool, STDIN_PIPE_MAX_BYTES, select_execution_path,
};
pub use meta_tools::{
    ActivateAppDomainArgs, MAX_META_TOOL_OUTPUT_BYTES, META_TOOL_ACTIVATE, META_TOOL_SEARCH,
    META_TOOL_UNLOCK_RAW, MetaToolOutput, SearchAvailableToolsArgs, SubtoolMatchSummary,
    UnlockRawCraftToolsArgs, UnlockedToolSummary, enforce_meta_tool_output_budget,
    execute_meta_tool, execute_meta_tool_with_subtools,
    execute_meta_tool_with_subtools_for_servers, is_meta_tool, meta_tool_specs,
};
pub use minify::{
    MAX_AGGRESSIVE_TOOL_DESC_CHARS, MAX_MINIFIED_DESCRIPTION_CHARS, SchemaCompressionStats,
    compress_json_schema_aggressive, compress_tool_spec_aggressive, compress_tool_specs_aggressive,
    minify_json_schema, minify_tool_spec, minify_tool_specs,
};
pub use optimization_pack::{
    EmbedderCompatibility, MANIFEST_ENTRY_NAME, MAX_ARCHIVE_ENTRY_BYTES, MergeMode,
    OPTIMIZATION_PACK_FORMAT_VERSION, OPTIMIZATION_PACK_MAGIC, OVERRIDES_ENTRY_NAME,
    OptimizationPack, OptimizationPackDiff, OptimizationPackManifest, PortableRoutingHint,
    PortableRoutingMetadata, ROUTING_HINTS_ENTRY_NAME, ToolDiffKind, ToolOverrideDiffItem,
    compute_pack_diff, embedder_fingerprint, embedder_fingerprint_from_parts, merge_tool_overrides,
    sha256_hex,
};
pub use overrides::{
    ToolExposureTier, ToolOverride, ToolOverrides, default_exposure_tier_for_server,
};
pub use registry::{
    INDEX_MAGIC, INDEX_VERSION, StoredToolAnnotations, SyncResult, ToolIndexEntry, ToolIndexer,
    ToolRegistry, ToolSchemaPayload, extract_required_fields, extract_tags, make_namespaced,
    normalize_input_schema, split_namespaced,
};
pub use retriever::{
    HybridRetriever, RetrieveOptions, RetrievedTool, RoutingConfidence, assess_routing_confidence,
};
pub use routing_cache::{
    DEFAULT_CACHE_CAPACITY, DEFAULT_CACHE_SIMILARITY, ROUTING_CACHE_MAGIC, ROUTING_CACHE_VERSION,
    RoutingCacheEntry, SemanticRoutingCache,
};
pub use sticky::{
    SCOPED_TURN_MAX_TOOLS, SCOPED_TURN_MIN_TOOLS, ScopedTurnRetrievalOptions, StickyToolTracker,
    TurnToolSelection, select_scoped_turn_tools, select_turn_tools, select_turn_tools_with_cache,
    select_turn_tools_with_cache_for_servers, select_turn_tools_with_minification,
};
pub use subdomain::{
    GENERAL_SUBDOMAIN, SubdomainSummary, SubtoolSubdomain, all_subdomains, classify_subdomain,
    find_subdomain, normalize_subdomain_filter, subdomains_for_domain,
};
pub use subtool_index::{
    RetrievedSubtool, SUBTOOL_INDEX_MAGIC, SUBTOOL_INDEX_VERSION, SUBTOOL_MANIFEST_MAGIC,
    SUBTOOL_SHARD_MAGIC, SubtoolDomainShard, SubtoolEntry, SubtoolEntryV1, SubtoolIndex,
    SubtoolIndexV1, SubtoolKind, SubtoolSearchOptions, SubtoolSeed, SubtoolShardInfo,
    SubtoolShardManifest, bundled_craft_seeds, bundled_craft_subtools,
    bundled_craft_subtools_for_servers, format_relevant_subtools_block, read_sharded_manifest,
};
pub use validator::{
    PreflightValidator, ValidationFeedback, ValidationOutcome, format_mcp_execution_error,
};
