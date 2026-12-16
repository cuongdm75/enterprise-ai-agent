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
    BraveSearchProvider, DuckDuckGoLiteProvider, ExaProvider, SearchProvider, SearchRouter,
    SearchRouterBuilder, SearxngProvider, TavilyProvider,
};
pub use types::*;
pub use url_utils::{
    DomainFilter, canonicalize_url, dedupe_search_results, extract_domain,
};
