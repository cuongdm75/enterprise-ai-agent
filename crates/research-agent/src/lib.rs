pub mod error;
pub mod fetch;
pub mod orchestrator;
pub mod search;
pub mod types;
pub mod url_utils;

pub use error::{ResearchError, Result};
pub use fetch::{
    SafeWebFetcher, SsrfPolicy, extract_metadata, html_to_clean_markdown,
    validate_url_and_resolve,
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
    DomainFilter, canonicalize_url, dedupe_search_results, extract_domain,
};
