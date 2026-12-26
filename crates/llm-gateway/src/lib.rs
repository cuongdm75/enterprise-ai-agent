pub mod accounting;
pub mod embedding;
pub mod normalize;
pub mod providers;
pub mod router;
pub mod types;
pub mod web_provider;
pub mod web_tool_polyfill;
pub mod web_transport;

pub use accounting::{
    CallRecord, ModelPricing, PricingCatalog, ProviderUsageSummary, UsageLedger,
    UsageLedgerSnapshot, estimate_cost_usd,
};
pub use embedding::{
    DEFAULT_EMBEDDING_BATCH_SIZE, DEFAULT_LOCAL_EMBEDDING_DIM, EmbeddingMode, EmbeddingService,
    LOCAL_FALLBACK_MODEL_NAME, LocalFallbackEmbedder, cosine_similarity, fold_vietnamese_ascii,
    l2_normalize, l2_normalized,
};
pub use normalize::{
    DEFAULT_MAX_OUTPUT_TOKENS, MAX_REQUEST_PAYLOAD_BYTES, NdjsonParser, SseEvent, SseParser,
    check_payload_size, compact_json_schema, detect_image_media_type, extract_inline_tool_calls,
    is_local_url, normalize_tool_arguments, strip_code_fences, strip_trailing_commas,
    uses_max_completion_tokens,
};
pub use providers::{
    AnthropicProvider, GatewayBackend, GeminiProvider, LocalBridgeProtocol, LocalBridgeProvider,
    OpenAiGatewayProvider,
};
pub use router::{
    LlmGateway, LlmGatewayBuilder, RouteSummary, current_scoped_job_id, scope_job_id,
};
pub use types::{
    EmbeddingRequest, EmbeddingResponse, FallbackEventCallback, FallbackPolicy,
    GatewayChatResponse, GatewayError, GatewayFallbackEvent, GatewayProviderConfig,
    GatewayRequestOptions, GatewayResult, NormalizedChatResponse, ProviderKind, ResponseFormat,
    RetryPolicy, ServedRouteInfo, StreamEvent, StreamEventCallback, UsageStats,
};
pub use web_provider::{
    DEFAULT_WEB_CHUNK_IDLE_TIMEOUT_SECS, DEFAULT_WEB_FIRST_TOKEN_TIMEOUT_SECS,
    DEFAULT_WEB_PROVIDER_TIMEOUT_SECS, DEFAULT_WEB_QUEUE_WAIT_TIMEOUT_SECS, WebAccountProvider,
    compose_full_context_prompt, compose_incremental_prompt, compute_conversation_hash,
};
pub use web_tool_polyfill::{
    EAA_TOOL_CLOSE_TAG, EAA_TOOL_OPEN_TAG, StreamXmlToolParser, XmlParserEvent,
    build_tool_polyfill_system_prompt, format_tool_result_message,
};
pub use web_transport::{
    WEB_CHATGPT_MODEL_ALIAS, WEB_CLAUDE_MODEL_ALIAS, WEB_GEMINI_MODEL_ALIAS,
    WEB_SUBSCRIPTION_COST_LABEL, WebAccountInfo, WebDiscoveredModel, WebProviderKind,
    WebProviderStatus, WebSessionTransport, WebStreamEvent, estimate_tokens_local,
    is_web_model_alias,
};
