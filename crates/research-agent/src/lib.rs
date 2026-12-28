pub mod error;
pub mod fetch;
pub mod http;
pub mod orchestrator;
pub mod search;
pub mod types;
pub mod url_utils;

pub use error::{ResearchError, ResearchErrorCategory, Result};
pub use fetch::{
    SafeWebFetcher, SsrfPolicy, extract_metadata, html_to_clean_markdown,
    validate_url_and_resolve,
};
pub use http::{
    DEFAULT_ACCEPT_LANGUAGE, DEFAULT_BROWSER_USER_AGENT, DEFAULT_HTML_ACCEPT, HttpClientOptions,
    build_client_builder, build_pooled_client, classify_error_chain_message,
    classify_reqwest_error, default_browser_headers, format_error_chain, format_reqwest_error,
    has_env_proxy_for_url, is_connect_or_reset_error, shared_http_client,
    shared_ipv4_http_client, sort_addrs_ipv4_first,
};
pub use orchestrator::{
    ContradictionNote, DeepResearchOrchestrator, DeepResearchReport, DeepResearchRequest,
    PdfExtractor, ReportExporter, ResearchDepth, ResearchProgressCallback,
    ResearchProgressUpdate, ResearchSourceCard, ResearchStage,
};
pub use search::{
    BraveSearchProvider, BrowserPageSnapshot, BrowserSearchEngine, DuckDuckGoLiteProvider,
    ExaProvider, HeadlessBrowserBackend, HiddenBrowserBackend, HiddenBrowserSearchProvider,
    SearchProvider, SearchRouter, SearchRouterBuilder, SearxngProvider, TavilyProvider,
    discover_headless_browser_binary, parse_bing_serp_html, parse_ddg_browser_html,
    parse_google_serp_html,
};
pub use types::*;
pub use url_utils::{
    DomainFilter, canonicalize_url, dedupe_search_results, domain_quality_score, extract_domain,
    rank_and_diversify_results, score_search_result, unwrap_url_input,
};
