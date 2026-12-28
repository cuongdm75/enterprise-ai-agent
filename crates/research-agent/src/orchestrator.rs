use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use agent_knowledge::{
    ChunkerConfig, DEFAULT_WORKSPACE_ID, EPHEMERAL_RESEARCH_WORKSPACE_ID, HybridCitationHit,
    HybridSearchEngine, HybridSearchOptions, KnowledgeStore, WebDocumentInput, chunk_markdown,
};
use agent_llm::ChatRequest;
use agent_types::Message;
use async_trait::async_trait;
use chrono::Utc;
use futures::stream::{self, StreamExt};
use llm_gateway::{EmbeddingRequest, EmbeddingService, GatewayRequestOptions, LlmGateway};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use tracing::warn;
use uuid::Uuid;

use crate::error::{ResearchError, Result};
use crate::fetch::SafeWebFetcher;
use crate::search::SearchRouter;
use crate::types::{
    ExtractedDocument, FetchedPayloadKind, SearchQuery, SearchResultItem, SearchTelemetry,
};
use crate::url_utils::{canonicalize_url, rank_and_diversify_results};

const QUICK_RESEARCH_DEADLINE: Duration = Duration::from_secs(90);
const DEEP_RESEARCH_DEADLINE: Duration = Duration::from_secs(180);
const RESEARCH_CONCURRENT_PREP: usize = 4;
const PREFETCHED_CONTENT_MIN_CHARS: usize = 300;
const QUICK_MAX_GAP_ITERATIONS: usize = 1;
const DEEP_MAX_GAP_ITERATIONS: usize = 2;
const MAX_FOLLOW_UP_QUERIES: usize = 3;
const GAP_ANALYSIS_LLM_TIMEOUT: Duration = Duration::from_secs(15);
const MIN_REMAINING_DEADLINE_FOR_FOLLOWUP: Duration = Duration::from_secs(10);
const QUICK_EVIDENCE_CHUNK_BUDGET: usize = 24;
const DEEP_EVIDENCE_CHUNK_BUDGET: usize = 32;
const SYNTHESIS_CHUNK_MAX_CHARS: usize = 1200;

/// Research depth mode controlling query fan-out and synthesis thoroughness.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResearchDepth {
    #[default]
    Quick,
    Deep,
}

/// Execution stages emitted via [`ResearchProgressCallback`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResearchStage {
    DecomposingQueries,
    Searching,
    Fetching,
    Indexing,
    Synthesizing,
    Exporting,
    Completed,
}

/// Live progress snapshot emitted during [`DeepResearchOrchestrator::run`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchProgressUpdate {
    pub job_id: String,
    pub stage: ResearchStage,
    pub message: String,
    pub queries_done: usize,
    pub queries_total: usize,
    pub urls_fetched: usize,
    pub urls_total: usize,
    pub chunks_indexed: usize,
    pub contradictions: usize,
    pub sources: Vec<ResearchSourceCard>,
}

pub type ResearchProgressCallback = Arc<dyn Fn(ResearchProgressUpdate) + Send + Sync>;

/// Citation-ready source card surfaced to the UI and persisted in `KnowledgeStore`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchSourceCard {
    pub doc_id: String,
    pub citation_index: usize,
    pub title: String,
    pub domain: String,
    pub url: String,
    pub favicon_url: Option<String>,
    pub snippet: String,
    pub saved_to_workspace: bool,
    pub expires_at: Option<String>,
}

/// Cross-source contradiction identified during synthesis.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContradictionNote {
    pub claim: String,
    pub sources: Vec<String>,
    pub summary: String,
}

/// Input parameters for [`DeepResearchOrchestrator::run`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeepResearchRequest {
    pub topic: String,
    #[serde(default)]
    pub depth: ResearchDepth,
    #[serde(default = "default_max_sources")]
    pub max_sources: usize,
    #[serde(default)]
    pub save_to_workspace: bool,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default = "default_ttl_hours")]
    pub ttl_hours: Option<u64>,
    #[serde(default)]
    pub export_format: Option<String>,
    #[serde(default)]
    pub allow_pdf_handoff: bool,
}

fn default_max_sources() -> usize {
    6
}

fn default_ttl_hours() -> Option<u64> {
    Some(24)
}

impl Default for DeepResearchRequest {
    fn default() -> Self {
        Self {
            topic: String::new(),
            depth: ResearchDepth::Quick,
            max_sources: default_max_sources(),
            save_to_workspace: false,
            workspace_id: None,
            ttl_hours: default_ttl_hours(),
            export_format: None,
            allow_pdf_handoff: false,
        }
    }
}

impl DeepResearchRequest {
    pub fn new(topic: impl Into<String>) -> Self {
        Self {
            topic: topic.into(),
            ..Self::default()
        }
    }

    /// Maximum number of iterative gap-analysis follow-up rounds for this request depth.
    pub fn max_iterations(&self) -> usize {
        match self.depth {
            ResearchDepth::Quick => QUICK_MAX_GAP_ITERATIONS,
            ResearchDepth::Deep => DEEP_MAX_GAP_ITERATIONS,
        }
    }

    /// Maximum number of evidence chunks passed to synthesis for this request depth.
    pub fn evidence_chunk_budget(&self) -> usize {
        match self.depth {
            ResearchDepth::Quick => QUICK_EVIDENCE_CHUNK_BUDGET,
            ResearchDepth::Deep => DEEP_EVIDENCE_CHUNK_BUDGET,
        }
    }

    /// Detected query language (`"vi"` or `"en"`) inferred from the topic text.
    pub fn detected_language(&self) -> &'static str {
        if is_vietnamese_query(&self.topic) {
            "vi"
        } else {
            "en"
        }
    }
}

/// Final synthesized output of a deep research run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeepResearchReport {
    pub topic: String,
    pub queries: Vec<String>,
    pub markdown_report: String,
    pub sources: Vec<ResearchSourceCard>,
    pub contradictions: Vec<ContradictionNote>,
    pub chunks_indexed: usize,
    pub search_telemetry: SearchTelemetry,
    pub export_artifact_path: Option<String>,
}

/// Runtime hook for extracting Markdown from fetched PDF attachments (e.g. via `pdfcraft-cli`).
#[async_trait]
pub trait PdfExtractor: Send + Sync {
    async fn extract_pdf_markdown(&self, pdf_bytes: &[u8], filename: &str) -> Result<String>;
}

/// Runtime hook for exporting synthesized reports (e.g. via `wordcraft-cli`, `gridcraft-cli`, `deckcraft-cli`).
#[async_trait]
pub trait ReportExporter: Send + Sync {
    async fn export_report(&self, format: &str, topic: &str, markdown: &str) -> Result<String>;
}

/// End-to-end orchestrator coordinating query decomposition, web search, safe
/// fetching, ephemeral Hybrid RAG indexing, iterative gap analysis, cross-source
/// verification, citation grounding, and export.
pub struct DeepResearchOrchestrator {
    search_router: Arc<SearchRouter>,
    fetcher: Arc<SafeWebFetcher>,
    knowledge_store: KnowledgeStore,
    gateway: Option<Arc<LlmGateway>>,
    embedder: Option<Arc<EmbeddingService>>,
    pdf_extractor: Option<Arc<dyn PdfExtractor>>,
    report_exporter: Option<Arc<dyn ReportExporter>>,
    overall_timeout: Option<Duration>,
}

impl DeepResearchOrchestrator {
    pub fn new(
        search_router: Arc<SearchRouter>,
        fetcher: Arc<SafeWebFetcher>,
        knowledge_store: KnowledgeStore,
    ) -> Self {
        Self {
            search_router,
            fetcher,
            knowledge_store,
            gateway: None,
            embedder: None,
            pdf_extractor: None,
            report_exporter: None,
            overall_timeout: None,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.overall_timeout = Some(timeout);
        self
    }

    pub fn with_gateway(mut self, gateway: Arc<LlmGateway>) -> Self {
        self.gateway = Some(gateway);
        self
    }

    pub fn with_embedder(mut self, embedder: Arc<EmbeddingService>) -> Self {
        self.embedder = Some(embedder);
        self
    }

    pub fn with_pdf_extractor(mut self, extractor: Arc<dyn PdfExtractor>) -> Self {
        self.pdf_extractor = Some(extractor);
        self
    }

    pub fn with_report_exporter(mut self, exporter: Arc<dyn ReportExporter>) -> Self {
        self.report_exporter = Some(exporter);
        self
    }

    pub async fn run(
        &self,
        request: DeepResearchRequest,
        on_progress: Option<ResearchProgressCallback>,
    ) -> Result<DeepResearchReport> {
        let deadline = self.overall_timeout.unwrap_or(match request.depth {
            ResearchDepth::Quick => QUICK_RESEARCH_DEADLINE,
            ResearchDepth::Deep => DEEP_RESEARCH_DEADLINE,
        });
        let deadline_at = Instant::now() + deadline;
        let topic_label = request.topic.trim().to_string();
        match tokio::time::timeout(deadline, self.run_inner(request, deadline_at, on_progress))
            .await
        {
            Ok(res) => res,
            Err(_) => {
                warn!(
                    topic = %topic_label,
                    timeout_secs = deadline.as_secs(),
                    "deep research exceeded overall deadline"
                );
                Err(ResearchError::Timeout {
                    url: format!(
                        "deep_research({topic_label}) exceeded {}s deadline",
                        deadline.as_secs()
                    ),
                })
            }
        }
    }

    async fn run_inner(
        &self,
        request: DeepResearchRequest,
        deadline_at: Instant,
        on_progress: Option<ResearchProgressCallback>,
    ) -> Result<DeepResearchReport> {
        let topic = request.topic.trim().to_string();
        if topic.is_empty() {
            return Err(ResearchError::InvalidConfig(
                "research topic must not be empty".to_string(),
            ));
        }

        let job_id = Uuid::new_v4().to_string();
        let target_query_count = match request.depth {
            ResearchDepth::Quick => 3,
            ResearchDepth::Deep => 5,
        };
        let max_sources = request.max_sources.max(1);
        let max_iterations = request.max_iterations();
        let evidence_budget = request.evidence_chunk_budget();
        let is_vn = is_vietnamese_query(&topic);
        let language_code = if is_vn { "vi" } else { "en" };

        let workspace_id = if request.save_to_workspace {
            request
                .workspace_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(DEFAULT_WORKSPACE_ID)
                .to_string()
        } else {
            EPHEMERAL_RESEARCH_WORKSPACE_ID.to_string()
        };
        let ttl_hours = if request.save_to_workspace {
            None
        } else {
            Some(request.ttl_hours.unwrap_or(24).max(1))
        };

        // Step 1: Query Decomposition
        emit_progress(
            &on_progress,
            ResearchProgressUpdate {
                job_id: job_id.clone(),
                stage: ResearchStage::DecomposingQueries,
                message: format!("Decomposing research topic into {target_query_count} queries"),
                queries_done: 0,
                queries_total: target_query_count,
                urls_fetched: 0,
                urls_total: 0,
                chunks_indexed: 0,
                contradictions: 0,
                sources: Vec::new(),
            },
        );

        let initial_queries = if request.depth == ResearchDepth::Quick {
            decompose_topic_deterministically(&topic, target_query_count)
        } else {
            self.decompose_queries(&topic, target_query_count).await
        };

        if let Err(err) = self.knowledge_store.purge_expired_web_documents() {
            warn!("opportunistic expired web document purge failed: {err}");
        }

        let mut all_queries = initial_queries.clone();
        let mut seen_canonical: HashSet<String> = HashSet::new();
        let mut sources: Vec<ResearchSourceCard> = Vec::new();
        let mut total_chunks_indexed: usize = 0;
        let mut total_urls_attempted: usize = 0;

        emit_progress(
            &on_progress,
            ResearchProgressUpdate {
                job_id: job_id.clone(),
                stage: ResearchStage::Searching,
                message: format!(
                    "Searching {} queries across configured providers",
                    initial_queries.len()
                ),
                queries_done: initial_queries.len(),
                queries_total: initial_queries.len(),
                urls_fetched: 0,
                urls_total: 0,
                chunks_indexed: 0,
                contradictions: 0,
                sources: Vec::new(),
            },
        );

        // Step 2: Round 1 Search -> Rank & Diversify -> Fast-path / Fetch -> Index
        let per_query_cap =
            ((max_sources.max(3) * 2) / initial_queries.len().max(1)).clamp(3, 15) as u8;
        let search_queries: Vec<SearchQuery> = initial_queries
            .iter()
            .map(|q| {
                SearchQuery::new(q)
                    .with_max_results(per_query_cap)
                    .with_language(language_code)
            })
            .collect();

        let search_resp = self
            .search_router
            .search_many(&search_queries, max_sources * 2)
            .await?;
        let mut merged_telemetry = search_resp.telemetry;

        let round_stats = self
            .process_search_results(
                search_resp.results,
                max_sources,
                &mut seen_canonical,
                request.allow_pdf_handoff,
                &workspace_id,
                ttl_hours,
                request.save_to_workspace,
                &mut sources,
                &mut total_chunks_indexed,
                &on_progress,
                &job_id,
                all_queries.len(),
                &mut total_urls_attempted,
                true,
            )
            .await?;

        let _ = round_stats;

        // Step 3: Retrieve hybrid evidence (Round 1)
        let mut hits = self
            .retrieve_hybrid_evidence(&topic, &all_queries, &workspace_id, evidence_budget)
            .await?;

        // Step 4: Iterative Gap-Analysis Loop (Quick: 1 iteration, Deep: 2 iterations)
        let mut gap_contradictions: Vec<ContradictionNote> = Vec::new();
        for iteration in 0..max_iterations {
            let remaining_sources = max_sources.saturating_sub(sources.len());
            if remaining_sources == 0 {
                break;
            }
            let remaining_time = deadline_at.saturating_duration_since(Instant::now());
            if remaining_time < MIN_REMAINING_DEADLINE_FOR_FOLLOWUP {
                warn!(
                    iteration,
                    remaining_secs = remaining_time.as_secs(),
                    "skipping gap-analysis iteration due to approaching deadline"
                );
                break;
            }

            let analysis = self
                .analyze_evidence_gaps(
                    &topic,
                    &all_queries,
                    &sources,
                    &hits,
                    max_sources,
                    is_vn,
                    remaining_time,
                )
                .await;

            for note in analysis.contradictions {
                if !gap_contradictions
                    .iter()
                    .any(|existing| existing.claim.eq_ignore_ascii_case(&note.claim))
                {
                    gap_contradictions.push(note);
                }
            }

            let follow_ups =
                dedupe_follow_up_queries(analysis.follow_up_queries, &all_queries, MAX_FOLLOW_UP_QUERIES);
            if follow_ups.is_empty() {
                break;
            }

            let follow_up_total = all_queries.len() + follow_ups.len();
            emit_progress(
                &on_progress,
                ResearchProgressUpdate {
                    job_id: job_id.clone(),
                    stage: ResearchStage::Searching,
                    message: format!(
                        "Gap analysis round {}: searching {} follow-up queries",
                        iteration + 1,
                        follow_ups.len()
                    ),
                    queries_done: all_queries.len(),
                    queries_total: follow_up_total,
                    urls_fetched: sources.len(),
                    urls_total: total_urls_attempted,
                    chunks_indexed: total_chunks_indexed,
                    contradictions: gap_contradictions.len(),
                    sources: sources.clone(),
                },
            );

            let follow_cap =
                ((remaining_sources.max(3) * 2) / follow_ups.len().max(1)).clamp(3, 12) as u8;
            let follow_queries: Vec<SearchQuery> = follow_ups
                .iter()
                .map(|q| {
                    SearchQuery::new(q)
                        .with_max_results(follow_cap)
                        .with_language(language_code)
                })
                .collect();

            let follow_resp = match self
                .search_router
                .search_many(&follow_queries, remaining_sources * 2 + 4)
                .await
            {
                Ok(resp) => resp,
                Err(err) => {
                    warn!(
                        iteration,
                        "follow-up search failed during gap analysis; proceeding with existing evidence: {err}"
                    );
                    break;
                }
            };

            merge_telemetry(&mut merged_telemetry, &follow_resp.telemetry);
            all_queries.extend(follow_ups);

            let added = self
                .process_search_results(
                    follow_resp.results,
                    remaining_sources,
                    &mut seen_canonical,
                    request.allow_pdf_handoff,
                    &workspace_id,
                    ttl_hours,
                    request.save_to_workspace,
                    &mut sources,
                    &mut total_chunks_indexed,
                    &on_progress,
                    &job_id,
                    all_queries.len(),
                    &mut total_urls_attempted,
                    false,
                )
                .await?;

            if added == 0 {
                break;
            }

            hits = self
                .retrieve_hybrid_evidence(&topic, &all_queries, &workspace_id, evidence_budget)
                .await?;
        }

        emit_progress(
            &on_progress,
            ResearchProgressUpdate {
                job_id: job_id.clone(),
                stage: ResearchStage::Synthesizing,
                message: format!(
                    "Cross-verifying {total_chunks_indexed} chunks across {} sources",
                    sources.len()
                ),
                queries_done: all_queries.len(),
                queries_total: all_queries.len(),
                urls_fetched: sources.len(),
                urls_total: total_urls_attempted,
                chunks_indexed: total_chunks_indexed,
                contradictions: gap_contradictions.len(),
                sources: sources.clone(),
            },
        );

        // Step 5: Synthesis with Grounded Citation Validation
        let (markdown_report, mut contradictions) = self
            .synthesize_report(&topic, &sources, &hits, evidence_budget)
            .await;

        for note in gap_contradictions {
            if !contradictions
                .iter()
                .any(|existing| existing.claim.eq_ignore_ascii_case(&note.claim))
            {
                contradictions.push(note);
            }
        }

        // Step 6: Optional Office Artifact Export
        let export_artifact_path = if let Some(fmt) = request
            .export_format
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            emit_progress(
                &on_progress,
                ResearchProgressUpdate {
                    job_id: job_id.clone(),
                    stage: ResearchStage::Exporting,
                    message: format!("Exporting research report as {fmt}"),
                    queries_done: all_queries.len(),
                    queries_total: all_queries.len(),
                    urls_fetched: sources.len(),
                    urls_total: total_urls_attempted,
                    chunks_indexed: total_chunks_indexed,
                    contradictions: contradictions.len(),
                    sources: sources.clone(),
                },
            );

            let exporter = self.report_exporter.as_ref().ok_or_else(|| {
                ResearchError::InvalidConfig(format!(
                    "export_format '{fmt}' requested but no ReportExporter is configured"
                ))
            })?;
            Some(exporter.export_report(fmt, &topic, &markdown_report).await?)
        } else {
            None
        };

        emit_progress(
            &on_progress,
            ResearchProgressUpdate {
                job_id,
                stage: ResearchStage::Completed,
                message: "Deep research completed".to_string(),
                queries_done: all_queries.len(),
                queries_total: all_queries.len(),
                urls_fetched: sources.len(),
                urls_total: total_urls_attempted,
                chunks_indexed: total_chunks_indexed,
                contradictions: contradictions.len(),
                sources: sources.clone(),
            },
        );

        Ok(DeepResearchReport {
            topic,
            queries: all_queries,
            markdown_report,
            sources,
            contradictions,
            chunks_indexed: total_chunks_indexed,
            search_telemetry: merged_telemetry,
            export_artifact_path,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn process_search_results(
        &self,
        raw_results: Vec<SearchResultItem>,
        source_budget: usize,
        seen_canonical: &mut HashSet<String>,
        allow_pdf_handoff: bool,
        workspace_id: &str,
        ttl_hours: Option<u64>,
        save_to_workspace: bool,
        sources: &mut Vec<ResearchSourceCard>,
        total_chunks_indexed: &mut usize,
        on_progress: &Option<ResearchProgressCallback>,
        job_id: &str,
        queries_done: usize,
        total_urls_attempted: &mut usize,
        allow_snippet_fallback: bool,
    ) -> Result<usize> {
        if source_budget == 0 || raw_results.is_empty() {
            return Ok(0);
        }

        // Filter out already-seen canonical URLs before ranking & diversifying.
        let unseen: Vec<SearchResultItem> = raw_results
            .into_iter()
            .filter(|item| {
                let key = canonical_key_for_item(item);
                !key.is_empty() && !seen_canonical.contains(&key)
            })
            .collect();

        if unseen.is_empty() {
            return Ok(0);
        }

        // Rank & diversify candidate URLs across domains before selecting fetch targets.
        let max_per_domain = if source_budget <= 2 { 1 } else { 2 };
        let selected = rank_and_diversify_results(unseen, max_per_domain, source_budget);

        let mut search_by_canonical: HashMap<String, SearchResultItem> = HashMap::new();
        let mut prefetched_docs: Vec<PreparedSource> = Vec::new();
        let mut candidate_urls: Vec<String> = Vec::new();

        for item in selected {
            let key = canonical_key_for_item(&item);
            if key.is_empty() || !seen_canonical.insert(key.clone()) {
                continue;
            }
            if is_substantial_prefetched_content(item.content.as_deref()) {
                if let Some(prepared) = build_prefetched_source(&item, &key) {
                    prefetched_docs.push(prepared);
                    search_by_canonical.insert(key, item);
                    continue;
                }
            }
            candidate_urls.push(item.url.clone());
            search_by_canonical.insert(key, item);
        }

        *total_urls_attempted += prefetched_docs.len() + candidate_urls.len();

        let mut prepared_docs: Vec<PreparedSource> = prefetched_docs;

        if !candidate_urls.is_empty() {
            emit_progress(
                on_progress,
                ResearchProgressUpdate {
                    job_id: job_id.to_string(),
                    stage: ResearchStage::Fetching,
                    message: format!(
                        "Fetching {} candidate pages ({} pre-fetched fast-path)",
                        candidate_urls.len(),
                        prepared_docs.len()
                    ),
                    queries_done,
                    queries_total: queries_done,
                    urls_fetched: sources.len() + prepared_docs.len(),
                    urls_total: *total_urls_attempted,
                    chunks_indexed: *total_chunks_indexed,
                    contradictions: 0,
                    sources: sources.clone(),
                },
            );

            let outcomes = self.fetcher.fetch_many(&candidate_urls).await;
            let ok_docs: Vec<ExtractedDocument> = outcomes
                .into_iter()
                .filter_map(|outcome| match outcome.result {
                    Ok(doc) => Some(doc),
                    Err(err) => {
                        warn!(url = %outcome.url, "fetch failed during deep research: {err}");
                        None
                    }
                })
                .collect();

            let search_ref = &search_by_canonical;
            let fetched_prepared: Vec<PreparedSource> = stream::iter(ok_docs)
                .map(|doc| async move {
                    self.prepare_fetched_source(doc, search_ref, allow_pdf_handoff)
                        .await
                })
                .buffered(RESEARCH_CONCURRENT_PREP)
                .filter_map(|opt| async move { opt })
                .collect()
                .await;

            prepared_docs.extend(fetched_prepared);
        }

        // Graceful fallback: if nothing was fast-pathed or fetched on round 1, index search snippets.
        if allow_snippet_fallback && sources.is_empty() && prepared_docs.is_empty() {
            for (key, item) in search_by_canonical.into_iter().take(source_budget) {
                let fallback_text = item
                    .content
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(item.snippet.trim())
                    .to_string();
                if !fallback_text.is_empty() {
                    let snippet = if item.snippet.trim().is_empty() {
                        make_excerpt(&fallback_text, 240)
                    } else {
                        item.snippet
                    };
                    prepared_docs.push(PreparedSource {
                        url: item.url.clone(),
                        canonical_url: key,
                        title: item.title,
                        domain: item.domain,
                        favicon_url: None,
                        snippet,
                        markdown: fallback_text,
                        fetched_at: Utc::now().to_rfc3339(),
                    });
                }
            }
        }

        if prepared_docs.is_empty() {
            return Ok(0);
        }

        emit_progress(
            on_progress,
            ResearchProgressUpdate {
                job_id: job_id.to_string(),
                stage: ResearchStage::Indexing,
                message: format!(
                    "Indexing {} sources into KnowledgeStore",
                    prepared_docs.len()
                ),
                queries_done,
                queries_total: queries_done,
                urls_fetched: sources.len() + prepared_docs.len(),
                urls_total: *total_urls_attempted,
                chunks_indexed: *total_chunks_indexed,
                contradictions: 0,
                sources: sources.clone(),
            },
        );

        let docs_to_index: Vec<PreparedSource> =
            prepared_docs.into_iter().take(source_budget).collect();

        // Compute chunk embeddings concurrently before writing to SQLite KnowledgeStore.
        let docs_with_embeddings: Vec<(PreparedSource, Option<Vec<Vec<f32>>>)> =
            stream::iter(docs_to_index)
                .map(|prepared| async move {
                    let computed = self.compute_chunk_embeddings(&prepared.markdown).await;
                    (prepared, computed)
                })
                .buffered(RESEARCH_CONCURRENT_PREP)
                .collect()
                .await;

        let mut added = 0usize;
        for (prepared, computed_embeddings) in docs_with_embeddings {
            let web_input = WebDocumentInput {
                workspace_id: workspace_id.to_string(),
                url: prepared.url.clone(),
                canonical_url: prepared.canonical_url.clone(),
                title: prepared.title.clone(),
                domain: prepared.domain.clone(),
                markdown: prepared.markdown.clone(),
                fetched_at: prepared.fetched_at.clone(),
                ttl_hours,
                tag: Some("WebResearch".to_string()),
            };

            let (doc_id, chunk_count) = self
                .knowledge_store
                .ingest_web_document(&web_input, computed_embeddings.as_deref())?;
            *total_chunks_indexed += chunk_count;

            let expires_at = ttl_hours.map(|hours| {
                let clamped = i64::try_from(hours).unwrap_or(24 * 365).clamp(1, 24 * 365);
                (Utc::now() + chrono::Duration::hours(clamped)).to_rfc3339()
            });

            let citation_index = sources.len() + 1;
            sources.push(ResearchSourceCard {
                doc_id,
                citation_index,
                title: prepared.title,
                domain: prepared.domain,
                url: prepared.url,
                favicon_url: prepared.favicon_url,
                snippet: prepared.snippet,
                saved_to_workspace: save_to_workspace,
                expires_at,
            });
            added += 1;
        }

        Ok(added)
    }

    #[allow(clippy::too_many_arguments)]
    async fn analyze_evidence_gaps(
        &self,
        topic: &str,
        existing_queries: &[String],
        sources: &[ResearchSourceCard],
        hits: &[HybridCitationHit],
        max_sources: usize,
        is_vn: bool,
        remaining_time: Duration,
    ) -> GapAnalysis {
        if let Some(gateway) = &self.gateway {
            let llm_timeout = GAP_ANALYSIS_LLM_TIMEOUT
                .min(remaining_time.saturating_sub(Duration::from_secs(3)));
            if !llm_timeout.is_zero() {
                if let Some(analysis) = self
                    .analyze_gaps_via_llm(gateway, topic, existing_queries, sources, hits, llm_timeout)
                    .await
                {
                    return analysis;
                }
            }
        }

        analyze_gaps_deterministically(topic, existing_queries, sources, hits, max_sources, is_vn)
    }

    async fn analyze_gaps_via_llm(
        &self,
        gateway: &LlmGateway,
        topic: &str,
        existing_queries: &[String],
        sources: &[ResearchSourceCard],
        hits: &[HybridCitationHit],
        timeout: Duration,
    ) -> Option<GapAnalysis> {
        let mut sources_summary = String::new();
        for src in sources {
            sources_summary.push_str(&format!(
                "- [{}] {} ({}): {}\n",
                src.citation_index,
                src.title,
                src.domain,
                make_excerpt(&src.snippet, 180)
            ));
        }

        let citation_by_doc: HashMap<&str, usize> = sources
            .iter()
            .map(|s| (s.doc_id.as_str(), s.citation_index))
            .collect();

        let mut evidence_summary = String::new();
        for hit in hits.iter().take(10) {
            let idx = citation_by_doc.get(hit.doc_id.as_str()).copied().unwrap_or(1);
            evidence_summary.push_str(&format!(
                "- [{}] {}\n",
                idx,
                make_excerpt(&hit.content, 240)
            ));
        }

        let prompt = format!(
            "Review the retrieved research evidence below and identify missing facets, outdated/missing dates, missing numbers, or contradictions.\n\
             Preserve the topic language. Return ONLY a JSON object with keys:\n\
             - `follow_up_queries`: array of 0 to {MAX_FOLLOW_UP_QUERIES} targeted search query strings not already run (empty array if coverage is sufficient)\n\
             - `gaps`: array of short strings describing missing facts\n\
             - `contradictions`: array of {{claim, sources, summary}}\n\n\
             Topic: {topic}\n\n\
             Queries Already Run:\n{}\n\n\
             Current Sources:\n{sources_summary}\n\
             Top Evidence Excerpts:\n{evidence_summary}",
            existing_queries
                .iter()
                .map(|q| format!("- {q}"))
                .collect::<Vec<_>>()
                .join("\n")
        );

        let req = ChatRequest {
            messages: vec![
                Message::system("You analyze research evidence coverage and output follow-up queries as strict JSON."),
                Message::user(prompt),
            ],
            tools: Vec::new(),
        };

        let resp = match tokio::time::timeout(
            timeout,
            gateway.chat_gateway(req, GatewayRequestOptions::default()),
        )
        .await
        {
            Ok(Ok(r)) => r,
            Ok(Err(err)) => {
                warn!("gap analysis LLM call failed; falling back to heuristic: {err}");
                return None;
            }
            Err(_) => {
                warn!("gap analysis LLM call timed out; falling back to heuristic");
                return None;
            }
        };

        parse_gap_analysis_json(&resp.response.content)
    }

    async fn decompose_queries(&self, topic: &str, target_count: usize) -> Vec<String> {
        if let Some(gateway) = &self.gateway {
            let prompt = format!(
                "Decompose the research topic below into {target_count} distinct, focused web search queries (3 to 5 queries).\n\
                 Preserve the user's language. Return ONLY a JSON array of strings with no explanation.\n\n\
                 Topic: {topic}"
            );
            let req = ChatRequest {
                messages: vec![
                    Message::system("You generate concise, non-overlapping web search queries as a JSON array of strings."),
                    Message::user(prompt),
                ],
                tools: Vec::new(),
            };
            match gateway
                .chat_gateway(req, GatewayRequestOptions::default())
                .await
            {
                Ok(resp) => {
                    let parsed = parse_json_string_array(&resp.response.content, target_count);
                    if !parsed.is_empty() {
                        return parsed;
                    }
                }
                Err(err) => {
                    warn!("query decomposition LLM call failed; using deterministic fallback: {err}");
                }
            }
        }

        decompose_topic_deterministically(topic, target_count)
    }

    async fn prepare_fetched_source(
        &self,
        doc: ExtractedDocument,
        search_by_canonical: &HashMap<String, SearchResultItem>,
        allow_pdf_handoff: bool,
    ) -> Option<PreparedSource> {
        let search_item = search_by_canonical
            .get(&doc.canonical_url)
            .or_else(|| search_by_canonical.get(&doc.url));

        let markdown = match doc.payload_kind {
            FetchedPayloadKind::PdfAttachment => {
                if !allow_pdf_handoff {
                    return None;
                }
                let pdf_bytes = doc.pdf_bytes.as_deref()?;
                let extractor = self.pdf_extractor.as_ref()?;
                let filename = doc
                    .final_url
                    .rsplit('/')
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("document.pdf");
                match extractor.extract_pdf_markdown(pdf_bytes, filename).await {
                    Ok(md) if !md.trim().is_empty() => md,
                    Ok(_) => return None,
                    Err(err) => {
                        warn!(url = %doc.final_url, "PDF extractor failed: {err}");
                        return None;
                    }
                }
            }
            _ => {
                if !doc.markdown.trim().is_empty() {
                    doc.markdown.clone()
                } else if let Some(c) = search_item
                    .and_then(|i| i.content.as_deref())
                    .map(str::trim)
                    .filter(|c| !c.is_empty())
                {
                    c.to_string()
                } else if let Some(s) = search_item
                    .map(|i| i.snippet.trim())
                    .filter(|s| !s.is_empty())
                {
                    s.to_string()
                } else {
                    return None;
                }
            }
        };

        let title = doc
            .metadata
            .title
            .clone()
            .filter(|t| !t.trim().is_empty())
            .or_else(|| {
                search_item
                    .map(|i| i.title.clone())
                    .filter(|t| !t.trim().is_empty())
            })
            .unwrap_or_else(|| doc.metadata.domain.clone());

        let snippet = doc
            .metadata
            .description
            .clone()
            .filter(|d| !d.trim().is_empty())
            .or_else(|| {
                search_item
                    .map(|i| i.snippet.clone())
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| make_excerpt(&markdown, 240));

        let canonical_url = if doc.canonical_url.is_empty() {
            doc.final_url.clone()
        } else {
            doc.canonical_url.clone()
        };

        Some(PreparedSource {
            url: doc.final_url,
            canonical_url,
            title,
            domain: doc.metadata.domain,
            favicon_url: doc.metadata.favicon_url,
            snippet,
            markdown,
            fetched_at: doc.fetched_at,
        })
    }

    async fn compute_chunk_embeddings(&self, markdown: &str) -> Option<Vec<Vec<f32>>> {
        let embedder = self.embedder.as_ref()?;
        let chunks = chunk_markdown(markdown, &ChunkerConfig::default());
        if chunks.is_empty() {
            return None;
        }
        let inputs: Vec<String> = chunks
            .iter()
            .map(|c| format!("{}\n{}", c.structural_path, c.content))
            .collect();
        let req = EmbeddingRequest::new("", inputs)
            .with_dimensions(self.knowledge_store.embedder_dim());
        match embedder.embed_batch(req).await {
            Ok(resp) if resp.embeddings.len() == chunks.len() => Some(resp.embeddings),
            Ok(resp) => {
                warn!(
                    expected = chunks.len(),
                    got = resp.embeddings.len(),
                    "embedding count mismatch; falling back to LocalFallbackEmbedder"
                );
                None
            }
            Err(err) => {
                warn!("embedding service failed; falling back to LocalFallbackEmbedder: {err}");
                None
            }
        }
    }

    async fn retrieve_hybrid_evidence(
        &self,
        topic: &str,
        queries: &[String],
        workspace_id: &str,
        top_k: usize,
    ) -> Result<Vec<HybridCitationHit>> {
        let engine = HybridSearchEngine::new(self.knowledge_store.clone());
        let opts = HybridSearchOptions::new(top_k.max(4)).with_workspace(workspace_id);

        let mut search_terms = Vec::with_capacity(1 + queries.len());
        search_terms.push(topic.to_string());
        for q in queries {
            if !search_terms
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(q))
            {
                search_terms.push(q.clone());
            }
        }

        let mut merged_by_chunk: HashMap<i64, HybridCitationHit> = HashMap::new();
        for term in search_terms {
            let hits = if let Some(embedder) = &self.embedder {
                match engine.search_with_embedder(&term, &opts, embedder).await {
                    Ok(h) => h,
                    Err(err) => {
                        warn!("hybrid search_with_embedder failed; using local fallback: {err}");
                        engine.search(&term, &opts)?
                    }
                }
            } else {
                engine.search(&term, &opts)?
            };

            for hit in hits {
                match merged_by_chunk.get_mut(&hit.chunk_id) {
                    Some(existing) => {
                        if hit.rrf_score > existing.rrf_score {
                            *existing = hit;
                        }
                    }
                    None => {
                        merged_by_chunk.insert(hit.chunk_id, hit);
                    }
                }
            }
        }

        let mut ranked: Vec<HybridCitationHit> = merged_by_chunk.into_values().collect();
        ranked.sort_by(|a, b| {
            b.rrf_score
                .partial_cmp(&a.rrf_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        ranked.truncate(top_k.max(4));
        Ok(ranked)
    }

    async fn synthesize_report(
        &self,
        topic: &str,
        sources: &[ResearchSourceCard],
        hits: &[HybridCitationHit],
        evidence_budget: usize,
    ) -> (String, Vec<ContradictionNote>) {
        let citation_by_doc: HashMap<&str, usize> = sources
            .iter()
            .map(|s| (s.doc_id.as_str(), s.citation_index))
            .collect();

        if let Some(gateway) = &self.gateway {
            if !sources.is_empty() {
                if let Some(result) = self
                    .synthesize_via_llm(
                        gateway,
                        topic,
                        sources,
                        hits,
                        &citation_by_doc,
                        evidence_budget,
                    )
                    .await
                {
                    return result;
                }
            }
        }

        let (raw_report, contradictions) =
            synthesize_deterministically(topic, sources, hits, &citation_by_doc);
        let validated = validate_and_ground_citations(&raw_report, sources, contradictions);
        (validated.markdown_report, validated.contradictions)
    }

    async fn synthesize_via_llm(
        &self,
        gateway: &LlmGateway,
        topic: &str,
        sources: &[ResearchSourceCard],
        hits: &[HybridCitationHit],
        citation_by_doc: &HashMap<&str, usize>,
        evidence_budget: usize,
    ) -> Option<(String, Vec<ContradictionNote>)> {
        let mut sources_block = String::new();
        for src in sources {
            sources_block.push_str(&format!(
                "[{}] {} | {} | {}\n",
                src.citation_index, src.title, src.domain, src.url
            ));
        }

        let mut evidence_block = String::new();
        for hit in hits.iter().take(evidence_budget.clamp(24, 32)) {
            let idx = citation_by_doc.get(hit.doc_id.as_str()).copied().unwrap_or(1);
            let url = hit.source_url.as_deref().unwrap_or(&hit.file_path);
            let domain = hit.domain.as_deref().unwrap_or(&hit.file_name);
            let snippet = make_excerpt(&hit.content, SYNTHESIS_CHUNK_MAX_CHARS);
            evidence_block.push_str(&format!("- [{}] ({}, {}): {}\n", idx, domain, url, snippet));
        }
        if evidence_block.is_empty() {
            for src in sources {
                evidence_block.push_str(&format!(
                    "- [{}] ({}, {}): {}\n",
                    src.citation_index, src.domain, src.url, src.snippet
                ));
            }
        }

        let prompt = format!(
            "Synthesize a rigorous, evidence-grounded Markdown research report on the topic below.\n\
             Rules:\n\
             1. Cite claims inline using ONLY [1]..[{}] matching the Sources list; never fabricate citation numbers.\n\
             2. Preserve the user's language.\n\
             3. Cross-verify facts across distinct domains and explicitly list any contradictions.\n\
             4. Return ONLY a JSON object with keys `markdown_report` (string) and `contradictions` (array of {{claim, sources, summary}}).\n\n\
             Topic: {topic}\n\n\
             Sources:\n{sources_block}\n\
             Evidence Chunks:\n{evidence_block}",
            sources.len()
        );

        let req = ChatRequest {
            messages: vec![
                Message::system("You are an enterprise research analyst producing cited Markdown reports and structured contradiction checks in JSON."),
                Message::user(prompt),
            ],
            tools: Vec::new(),
        };

        let resp = match gateway
            .chat_gateway(req, GatewayRequestOptions::default())
            .await
        {
            Ok(r) => r,
            Err(err) => {
                warn!("synthesis LLM call failed; using deterministic synthesis: {err}");
                return None;
            }
        };

        let raw = resp.response.content.trim();
        if raw.is_empty() {
            return None;
        }

        let (raw_report, contradictions) = if let Some(parsed) = parse_synthesis_json(raw) {
            let report = parsed.markdown_report.trim().to_string();
            if report.is_empty() {
                return None;
            }
            (report, parsed.contradictions)
        } else {
            (strip_fences(raw), Vec::new())
        };

        let validated = validate_and_ground_citations(&raw_report, sources, contradictions);
        if !validated.invalid_citations.is_empty() {
            warn!(
                invalid = ?validated.invalid_citations,
                source_count = sources.len(),
                "stripped out-of-range inline citations from synthesized report"
            );
        }

        Some((validated.markdown_report, validated.contradictions))
    }
}

struct PreparedSource {
    url: String,
    canonical_url: String,
    title: String,
    domain: String,
    favicon_url: Option<String>,
    snippet: String,
    markdown: String,
    fetched_at: String,
}

#[derive(Debug, Default, Deserialize)]
struct GapAnalysis {
    #[serde(default)]
    follow_up_queries: Vec<String>,
    #[serde(default)]
    #[allow(dead_code)]
    gaps: Vec<String>,
    #[serde(default)]
    contradictions: Vec<ContradictionNote>,
}

#[derive(Deserialize)]
struct LlmSynthesisPayload {
    #[serde(default)]
    markdown_report: String,
    #[serde(default)]
    contradictions: Vec<ContradictionNote>,
}

#[derive(Debug, PartialEq, Eq)]
struct ValidatedReport {
    markdown_report: String,
    contradictions: Vec<ContradictionNote>,
    cited_indices: BTreeSet<usize>,
    invalid_citations: BTreeSet<usize>,
}

fn emit_progress(cb: &Option<ResearchProgressCallback>, update: ResearchProgressUpdate) {
    if let Some(callback) = cb {
        callback(update);
    }
}

fn merge_telemetry(base: &mut SearchTelemetry, extra: &SearchTelemetry) {
    base.query_count += extra.query_count;
    base.latency_ms += extra.latency_ms;
    base.result_count += extra.result_count;
    base.deduped_count += extra.deduped_count;
    base.fallback_used |= extra.fallback_used;
}

fn canonical_key_for_item(item: &SearchResultItem) -> String {
    let raw = if !item.canonical_url.trim().is_empty() {
        item.canonical_url.trim()
    } else {
        item.url.trim()
    };
    if raw.is_empty() {
        return String::new();
    }
    canonicalize_url(raw).unwrap_or_else(|_| raw.to_string())
}

fn is_substantial_prefetched_content(content: Option<&str>) -> bool {
    let Some(text) = content.map(str::trim) else {
        return false;
    };
    if text.chars().count() < PREFETCHED_CONTENT_MIN_CHARS {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    const CHALLENGE_MARKERS: &[&str] = &[
        "cf-turnstile",
        "anomaly-modal",
        "verify you are human",
        "enablejs",
        "just a moment...",
        "access denied",
        "g-recaptcha",
    ];
    !CHALLENGE_MARKERS.iter().any(|m| lower.contains(m))
}

fn build_prefetched_source(item: &SearchResultItem, canonical_key: &str) -> Option<PreparedSource> {
    let content = item.content.as_deref()?.trim();
    if content.is_empty() {
        return None;
    }
    let title = if item.title.trim().is_empty() {
        item.domain.clone()
    } else {
        item.title.trim().to_string()
    };
    let snippet = if item.snippet.trim().is_empty() {
        make_excerpt(content, 240)
    } else {
        item.snippet.trim().to_string()
    };
    Some(PreparedSource {
        url: item.url.clone(),
        canonical_url: canonical_key.to_string(),
        title,
        domain: item.domain.clone(),
        favicon_url: None,
        snippet,
        markdown: content.to_string(),
        fetched_at: Utc::now().to_rfc3339(),
    })
}

fn strip_fences(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let without_lang = rest
            .split_once('\n')
            .map(|(_, body)| body)
            .unwrap_or(rest);
        return without_lang
            .trim()
            .strip_suffix("```")
            .unwrap_or(without_lang)
            .trim()
            .to_string();
    }
    trimmed.to_string()
}

fn parse_json_string_array(raw: &str, max_items: usize) -> Vec<String> {
    let cleaned = strip_fences(raw);
    let candidate = if let (Some(start), Some(end)) = (cleaned.find('['), cleaned.rfind(']')) {
        if start <= end {
            &cleaned[start..=end]
        } else {
            cleaned.as_str()
        }
    } else {
        cleaned.as_str()
    };

    let Ok(values) = serde_json::from_str::<Vec<String>>(candidate) else {
        return Vec::new();
    };

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in values {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if seen.insert(lower) {
            out.push(trimmed.to_string());
        }
        if out.len() >= max_items.clamp(1, 5) {
            break;
        }
    }
    out
}

fn parse_gap_analysis_json(raw: &str) -> Option<GapAnalysis> {
    let cleaned = strip_fences(raw);
    let slice = if let (Some(start), Some(end)) = (cleaned.find('{'), cleaned.rfind('}')) {
        if start <= end {
            &cleaned[start..=end]
        } else {
            cleaned.as_str()
        }
    } else {
        cleaned.as_str()
    };
    serde_json::from_str::<GapAnalysis>(slice).ok()
}

fn parse_synthesis_json(raw: &str) -> Option<LlmSynthesisPayload> {
    let cleaned = strip_fences(raw);
    let slice = if let (Some(start), Some(end)) = (cleaned.find('{'), cleaned.rfind('}')) {
        if start <= end {
            &cleaned[start..=end]
        } else {
            cleaned.as_str()
        }
    } else {
        cleaned.as_str()
    };
    serde_json::from_str::<LlmSynthesisPayload>(slice).ok()
}

/// Detects whether a query is written in Vietnamese via distinctive Vietnamese
/// diacritics or multiple common unaccented Vietnamese keywords.
pub(crate) fn is_vietnamese_query(text: &str) -> bool {
    const VN_UNIQUE_CHARS: &str = "ăĂâÂđĐêÊôÔơƠưƯàÀáÁảẢãÃạẠằẰắẮẳẲẵẴặẶầẦấẤẩẨẫẪậẬèÈéÉẻẺẽẼẹẸềỀếẾểỂễỄệỆìÌíÍỉỈĩĨịỊòÒóÓỏỎõÕọỌồỒốỐổỔỗỖộỘờỜớỚởỞỡỠợỢùÙúÚủỦũŨụỤừỪứỨửỬữỮựỰỳỲýÝỷỶỹỸỵỴ";
    const VN_COMMON_WORDS: &[&str] = &[
        "viet", "ngan", "hang", "suat", "vang", "hom", "nay", "cua", "trong", "nguoi", "ngay",
        "thang", "nhieu", "nhat", "truong", "chung", "khoan", "phieu", "doanh", "nghiep",
        "chinh", "sach", "phan", "tich", "sanh", "huong", "dan", "bao", "moi", "tuc", "ty",
        "dong", "bat", "san", "kinh", "gia", "lai",
    ];

    // Strong signal: any uniquely Vietnamese letter/tone combination.
    const VN_DEFINITIVE_CHARS: &str = "ăĂđĐơƠưƯảẢạẠằẰắẮẳẲẵẴặẶầẦấẤẩẨẫẪậẬẻẺẽẼẹẸềỀếẾểỂễỄệỆỉỈĩĨịỊỏỎọỌồỒốỐổỔỗỖộỘờỜớỚởỞỡỠợỢủỦũŨụỤừỪứỨửỬữỮựỰỷỶỹỸỵỴ";
    if text.chars().any(|c| VN_DEFINITIVE_CHARS.contains(c)) {
        return true;
    }

    let accented_count = text.chars().filter(|c| VN_UNIQUE_CHARS.contains(*c)).count();
    if accented_count >= 2 {
        return true;
    }

    let mut word_hits = 0usize;
    for token in text.split(|c: char| !c.is_alphanumeric()) {
        if token.is_empty() {
            continue;
        }
        let lower = token.to_lowercase();
        if VN_COMMON_WORDS.contains(&lower.as_str()) {
            word_hits += 1;
            if word_hits >= 2 {
                return true;
            }
        }
    }
    false
}

fn decompose_topic_deterministically(topic: &str, target_count: usize) -> Vec<String> {
    let candidates: Vec<String> = if is_vietnamese_query(topic) {
        vec![
            topic.to_string(),
            format!("{topic} tổng quan phân tích"),
            format!("{topic} mới nhất số liệu"),
            format!("{topic} so sánh đánh giá"),
            format!("{topic} báo cáo chính thức"),
        ]
    } else {
        vec![
            topic.to_string(),
            format!("{topic} overview analysis"),
            format!("{topic} latest data updates"),
            format!("{topic} comparison benchmarks"),
            format!("{topic} official report source"),
        ]
    };

    let mut out: Vec<String> = Vec::with_capacity(target_count);
    for c in candidates {
        if out.len() >= target_count {
            break;
        }
        if !out.iter().any(|existing| existing.eq_ignore_ascii_case(&c)) {
            out.push(c);
        }
    }
    out
}

fn dedupe_follow_up_queries(
    candidates: Vec<String>,
    existing: &[String],
    max_items: usize,
) -> Vec<String> {
    let mut seen: HashSet<String> = existing
        .iter()
        .map(|q| q.trim().to_lowercase())
        .collect();
    let mut out = Vec::new();
    for item in candidates {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = trimmed.to_lowercase();
        if seen.insert(key) {
            out.push(trimmed.to_string());
            if out.len() >= max_items {
                break;
            }
        }
    }
    out
}

fn analyze_gaps_deterministically(
    topic: &str,
    existing_queries: &[String],
    sources: &[ResearchSourceCard],
    hits: &[HybridCitationHit],
    max_sources: usize,
    is_vn: bool,
) -> GapAnalysis {
    let unique_domains: HashSet<&str> = sources.iter().map(|s| s.domain.as_str()).collect();
    let desired_min_domains = max_sources.min(3);

    let combined_evidence: String = hits
        .iter()
        .take(16)
        .map(|h| h.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    let has_recent_year = combined_evidence.contains("2025")
        || combined_evidence.contains("2026")
        || combined_evidence.contains("2024");
    let digit_count = combined_evidence
        .chars()
        .filter(|c| c.is_ascii_digit())
        .count();
    let has_quantitative_data = digit_count >= 6;

    let mut gaps = Vec::new();
    let mut follow_up_queries = Vec::new();

    if unique_domains.len() < desired_min_domains {
        gaps.push("Limited domain diversity across retrieved sources".to_string());
        follow_up_queries.push(if is_vn {
            format!("{topic} nguồn chính thức báo cáo")
        } else {
            format!("{topic} primary source official report")
        });
    }

    if !has_recent_year {
        gaps.push("Missing recent dates or publication timeline".to_string());
        follow_up_queries.push(if is_vn {
            format!("{topic} cập nhật mới nhất 2026")
        } else {
            format!("{topic} latest update 2026")
        });
    }

    if !has_quantitative_data {
        gaps.push("Missing concrete figures, metrics, or benchmarks".to_string());
        follow_up_queries.push(if is_vn {
            format!("{topic} số liệu thống kê cụ thể")
        } else {
            format!("{topic} statistics figures data")
        });
    }

    let follow_up_queries =
        dedupe_follow_up_queries(follow_up_queries, existing_queries, MAX_FOLLOW_UP_QUERIES);

    GapAnalysis {
        follow_up_queries,
        gaps,
        contradictions: Vec::new(),
    }
}

fn make_excerpt(text: &str, max_chars: usize) -> String {
    let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let mut truncated: String = collapsed.chars().take(max_chars).collect();
        truncated.push_str("...");
        truncated
    }
}

fn format_sources_section(sources: &[ResearchSourceCard]) -> String {
    let mut out = String::from("## Sources\n");
    for src in sources {
        out.push_str(&format!(
            "- [{}] [{}]({}) — `{}`\n",
            src.citation_index, src.title, src.url, src.domain
        ));
    }
    out
}

/// Validates every inline `[n]` citation in a Markdown report against `1..=sources.len()`.
/// Out-of-range citation tokens are stripped and flagged, contradictions are preserved with
/// out-of-range `[n]` refs cleaned, and `## Sources` is rebuilt to match cited sources cleanly.
fn validate_and_ground_citations(
    raw_report: &str,
    sources: &[ResearchSourceCard],
    contradictions: Vec<ContradictionNote>,
) -> ValidatedReport {
    let max_idx = sources.len();
    let body_without_sources = strip_sources_section(raw_report);

    let mut cited_indices: BTreeSet<usize> = BTreeSet::new();
    let mut invalid_citations: BTreeSet<usize> = BTreeSet::new();
    let mut cleaned_lines: Vec<String> = Vec::with_capacity(body_without_sources.lines().count());
    let mut in_code_fence = false;

    for line in body_without_sources.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_code_fence = !in_code_fence;
            cleaned_lines.push(line.to_string());
            continue;
        }
        if in_code_fence {
            cleaned_lines.push(line.to_string());
            continue;
        }
        cleaned_lines.push(sanitize_inline_citations(
            line,
            max_idx,
            &mut cited_indices,
            &mut invalid_citations,
        ));
    }

    let mut body = cleaned_lines.join("\n").trim().to_string();

    if !invalid_citations.is_empty() {
        let flagged = invalid_citations
            .iter()
            .map(|n| format!("[{n}]"))
            .collect::<Vec<_>>()
            .join(", ");
        body.push_str(&format!(
            "\n\n> Citation check: removed ungrounded out-of-range reference(s): {flagged}."
        ));
    }

    // Ensure `## Sources` lists the cited sources cleanly (or all sources if no inline tags matched).
    let sources_to_list: Vec<ResearchSourceCard> = if cited_indices.is_empty() {
        sources.to_vec()
    } else {
        sources
            .iter()
            .filter(|s| cited_indices.contains(&s.citation_index))
            .cloned()
            .collect()
    };

    if !sources_to_list.is_empty() {
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str(&format_sources_section(&sources_to_list));
    }

    let cleaned_contradictions: Vec<ContradictionNote> = contradictions
        .into_iter()
        .filter(|c| !c.claim.trim().is_empty() || !c.summary.trim().is_empty())
        .map(|mut note| {
            note.sources = note
                .sources
                .into_iter()
                .filter_map(|s| {
                    let mut dummy_cited = BTreeSet::new();
                    let mut dummy_invalid = BTreeSet::new();
                    let cleaned = sanitize_inline_citations(
                        &s,
                        max_idx,
                        &mut dummy_cited,
                        &mut dummy_invalid,
                    );
                    if !dummy_invalid.is_empty() && cleaned.trim().is_empty() {
                        None
                    } else {
                        Some(cleaned)
                    }
                })
                .collect();
            note
        })
        .collect();

    ValidatedReport {
        markdown_report: body,
        contradictions: cleaned_contradictions,
        cited_indices,
        invalid_citations,
    }
}

fn strip_sources_section(report: &str) -> &str {
    let mut offset = 0usize;
    let mut cut_at: Option<usize> = None;
    let mut in_fence = false;

    for line in report.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
        } else if !in_fence {
            let lower = trimmed.to_ascii_lowercase();
            if lower == "## sources" || lower == "## nguồn tham khảo" {
                cut_at = Some(offset);
            }
        }
        offset += line.len();
    }

    match cut_at {
        Some(idx) => report[..idx].trim_end(),
        None => report.trim_end(),
    }
}

fn sanitize_inline_citations(
    line: &str,
    max_idx: usize,
    cited_indices: &mut BTreeSet<usize>,
    invalid_citations: &mut BTreeSet<usize>,
) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0usize;
    let mut in_inline_code = false;

    while i < bytes.len() {
        let ch = line[i..].chars().next().unwrap();
        if ch == '`' {
            in_inline_code = !in_inline_code;
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if !in_inline_code && ch == '[' {
            if let Some(close_rel) = line[i + 1..].find(']') {
                let inner = &line[i + 1..i + 1 + close_rel];
                let after_idx = i + 1 + close_rel + 1;
                let followed_by_paren = line[after_idx..].starts_with('(');

                if !followed_by_paren && is_citation_bracket_list(inner) {
                    let mut kept: Vec<usize> = Vec::new();
                    for part in inner.split(',') {
                        if let Ok(num) = part.trim().parse::<usize>() {
                            if num >= 1 && num <= max_idx {
                                cited_indices.insert(num);
                                kept.push(num);
                            } else {
                                invalid_citations.insert(num);
                            }
                        }
                    }

                    if !kept.is_empty() {
                        let rendered = kept
                            .iter()
                            .map(|n| format!("[{n}]"))
                            .collect::<String>();
                        out.push_str(&rendered);
                    } else {
                        // Trim a single preceding space when removing a standalone citation token
                        // so prose like "claim [99]." becomes "claim." cleanly.
                        let next_char = line[after_idx..].chars().next();
                        let remove_leading_space = out.ends_with(' ')
                            && matches!(
                                next_char,
                                Some('.' | ',' | ';' | ':' | '!' | '?' | ')' | ' ') | None
                            );
                        if remove_leading_space {
                            out.pop();
                        }
                    }

                    i = after_idx;
                    continue;
                }
            }
        }

        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn is_citation_bracket_list(inner: &str) -> bool {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return false;
    }
    trimmed
        .split(',')
        .all(|part| !part.trim().is_empty() && part.trim().chars().all(|c| c.is_ascii_digit()))
}

fn synthesize_deterministically(
    topic: &str,
    sources: &[ResearchSourceCard],
    hits: &[HybridCitationHit],
    citation_by_doc: &HashMap<&str, usize>,
) -> (String, Vec<ContradictionNote>) {
    let mut report = format!("# Research Report: {topic}\n\n## Key Findings\n");

    let mut cited_hits: BTreeMap<usize, Vec<&HybridCitationHit>> = BTreeMap::new();
    for hit in hits {
        if let Some(&idx) = citation_by_doc.get(hit.doc_id.as_str()) {
            cited_hits.entry(idx).or_default().push(hit);
        }
    }

    if cited_hits.is_empty() {
        for src in sources {
            report.push_str(&format!(
                "- {} [{}] ({})\n",
                src.snippet, src.citation_index, src.title
            ));
        }
    } else {
        for src in sources {
            if let Some(doc_hits) = cited_hits.get(&src.citation_index) {
                for hit in doc_hits.iter().take(2) {
                    let excerpt = make_excerpt(&hit.content, 280);
                    let heading = hit.heading.trim();
                    if !heading.is_empty()
                        && !heading.eq_ignore_ascii_case("document")
                        && !excerpt.starts_with(heading)
                    {
                        report.push_str(&format!(
                            "- **{heading}**: {excerpt} [{}]\n",
                            src.citation_index
                        ));
                    } else {
                        report.push_str(&format!("- {excerpt} [{}]\n", src.citation_index));
                    }
                }
            } else {
                report.push_str(&format!("- {} [{}]\n", src.snippet, src.citation_index));
            }
        }
    }

    let unique_domains: HashSet<&str> = sources.iter().map(|s| s.domain.as_str()).collect();
    report.push_str(&format!(
        "\n## Cross-Source Verification\nVerified {} indexed evidence chunks across {} sources ({} distinct domains).\n\n",
        hits.len(),
        sources.len(),
        unique_domains.len()
    ));
    report.push_str(&format_sources_section(sources));

    (report, Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::{SearchProvider, SearchRouterBuilder};
    use crate::types::{FetchPolicy, SearchProviderKind};
    use crate::fetch::SsrfPolicy;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct SequenceMockProvider {
        round_calls: Arc<AtomicUsize>,
        initial_batch: Vec<SearchResultItem>,
        followup_batch: Vec<SearchResultItem>,
    }

    #[async_trait]
    impl SearchProvider for SequenceMockProvider {
        fn id(&self) -> &str {
            "mock-seq"
        }

        fn kind(&self) -> SearchProviderKind {
            SearchProviderKind::OllamaWebSearch
        }

        async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchResultItem>> {
            self.round_calls.fetch_add(1, Ordering::SeqCst);
            let q = query.query.to_lowercase();
            let is_followup = q.contains("primary source")
                || q.contains("latest update 2026")
                || q.contains("statistics figures data")
                || q.contains("nguồn chính thức")
                || q.contains("cập nhật mới nhất 2026")
                || q.contains("số liệu thống kê");
            if is_followup && !self.followup_batch.is_empty() {
                Ok(self.followup_batch.clone())
            } else {
                Ok(self.initial_batch.clone())
            }
        }
    }

    fn mk_source(idx: usize, title: &str, domain: &str, url: &str) -> ResearchSourceCard {
        ResearchSourceCard {
            doc_id: format!("doc-{idx}"),
            citation_index: idx,
            title: title.to_string(),
            domain: domain.to_string(),
            url: url.to_string(),
            favicon_url: None,
            snippet: format!("Snippet for {title}"),
            saved_to_workspace: false,
            expires_at: None,
        }
    }

    #[test]
    fn vietnamese_and_english_query_decomposition() {
        let vn_queries = decompose_topic_deterministically("Giá vàng SJC hôm nay", 5);
        assert_eq!(vn_queries.len(), 5);
        assert_eq!(vn_queries[0], "Giá vàng SJC hôm nay");
        for q in &vn_queries[1..] {
            assert!(
                !q.contains("official documentation specs")
                    && !q.contains("overview analysis")
                    && !q.contains("benchmarks comparison"),
                "VN query must not use English suffixes: {q}"
            );
        }
        assert!(is_vietnamese_query("lai suat ngan hang viet nam"));
        assert!(!is_vietnamese_query("Rust async runtime comparison"));

        let en_queries = decompose_topic_deterministically("Rust async runtime comparison", 4);
        assert_eq!(en_queries.len(), 4);
        assert_eq!(en_queries[0], "Rust async runtime comparison");
        assert!(en_queries.iter().any(|q| q.contains("overview analysis")));
        assert!(en_queries.iter().any(|q| q.contains("comparison benchmarks")));
    }

    #[test]
    fn invalid_citation_stripping_and_sources_sync() {
        let sources = vec![
            mk_source(1, "Source One", "example.com", "https://example.com/1"),
            mk_source(2, "Source Two", "reuters.com", "https://reuters.com/2"),
        ];
        let contradictions = vec![ContradictionNote {
            claim: "Rate estimate".to_string(),
            sources: vec!["[1] example.com".to_string(), "[99]".to_string()],
            summary: "Different estimates reported.".to_string(),
        }];

        let raw = "# Report\n\nValid claim [1]. Hallucinated ref [99]. Mixed [2, 42] and `[99]` in code.\n\nSee [docs](https://example.com/docs).\n\n## Sources\n- [99] Ghost\n";
        let validated = validate_and_ground_citations(raw, &sources, contradictions);

        assert!(!validated.markdown_report.contains("ref [99]"));
        assert!(validated.markdown_report.contains("Valid claim [1]."));
        assert!(validated.markdown_report.contains("Hallucinated ref."));
        assert!(validated.markdown_report.contains("Mixed [2]"));
        assert!(validated.markdown_report.contains("`[99]`"));
        assert!(validated.markdown_report.contains("[docs](https://example.com/docs)"));
        assert!(validated.markdown_report.contains("[99]")); // flagged in warning note
        assert!(validated.markdown_report.contains("removed ungrounded"));
        assert_eq!(validated.invalid_citations, BTreeSet::from([42, 99]));
        assert_eq!(validated.cited_indices, BTreeSet::from([1, 2]));
        assert!(validated.markdown_report.contains("## Sources\n- [1] [Source One]"));
        assert!(validated.markdown_report.contains("- [2] [Source Two]"));
        assert!(!validated.markdown_report.contains("Ghost"));
        assert_eq!(validated.contradictions.len(), 1);
        assert_eq!(validated.contradictions[0].sources, vec!["[1] example.com"]);
    }

    #[tokio::test]
    async fn prefetched_content_fast_path_skips_redundant_http_fetch() {
        let rich_body = "Official central bank statement detailing monetary policy stance, reserve requirements, liquidity operations, and inflation expectations for 2026. The committee maintained its benchmark target rate while signaling data-dependent adjustments across upcoming quarters based on employment and CPI prints. Market analysts highlighted stable yield curve dynamics and strong Treasury auction demand.";
        assert!(rich_body.len() >= PREFETCHED_CONTENT_MIN_CHARS);

        // Unreachable local port ensures the test would fail or fall back if HTTP fetch were required.
        let item = SearchResultItem {
            url: "http://127.0.0.1:1/never-fetched".to_string(),
            canonical_url: "http://127.0.0.1:1/never-fetched".to_string(),
            title: "Central Bank 2026 Policy".to_string(),
            snippet: "Benchmark rate held steady.".to_string(),
            content: Some(rich_body.to_string()),
            domain: "centralbank.gov".to_string(),
            published_at: Some("2026-12-01".to_string()),
            score: Some(0.95),
            provider: SearchProviderKind::OllamaWebSearch,
        };

        let router = Arc::new(
            SearchRouterBuilder::new()
                .add_backend(Arc::new(SequenceMockProvider {
                    round_calls: Arc::new(AtomicUsize::new(0)),
                    initial_batch: vec![item],
                    followup_batch: Vec::new(),
                }))
                .build()
                .expect("build router"),
        );

        let fetcher = Arc::new(
            SafeWebFetcher::with_ssrf_policy(
                FetchPolicy::default(),
                SsrfPolicy::allow_loopback_for_testing(),
            )
            .expect("build fetcher"),
        );
        let store = KnowledgeStore::open_in_memory().expect("open store");
        let orchestrator = DeepResearchOrchestrator::new(router, fetcher, store.clone());

        let mut req = DeepResearchRequest::new("Central bank policy 2026");
        req.max_sources = 1;
        let report = orchestrator.run(req, None).await.expect("run succeeds");

        assert_eq!(report.sources.len(), 1);
        assert!(report.chunks_indexed >= 1);
        assert!(report.markdown_report.contains("liquidity operations"));
        assert!(report.markdown_report.contains("## Sources"));
    }

    #[tokio::test]
    async fn iterative_gap_loop_fetches_new_canonical_urls_in_followup_round() {
        let round1_body = "Initial qualitative overview discussing platform adoption trends and developer ergonomics without any year or numeric metrics whatsoever. Teams value simplicity, clear documentation, and composable workflows when integrating enterprise systems across multiple business units. Analysts note strong qualitative enthusiasm during pilot phases while awaiting audited production evidence.";
        let round2_body = "Official 2026 benchmark report showing 145,000 requests per second throughput, 99.95% uptime SLA, and 38% lower memory footprint compared to prior deployments across audited production clusters. Independent verification conducted in December 2026 confirmed sustained latency under heavy concurrent workloads across three geographic regions with zero data loss incidents.";
        assert!(round1_body.len() >= PREFETCHED_CONTENT_MIN_CHARS);
        assert!(round2_body.len() >= PREFETCHED_CONTENT_MIN_CHARS);

        let calls = Arc::new(AtomicUsize::new(0));
        let provider = Arc::new(SequenceMockProvider {
            round_calls: Arc::clone(&calls),
            initial_batch: vec![SearchResultItem {
                url: "https://blog.example.com/overview".to_string(),
                canonical_url: "https://blog.example.com/overview".to_string(),
                title: "Initial Overview".to_string(),
                snippet: "Qualitative overview.".to_string(),
                content: Some(round1_body.to_string()),
                domain: "blog.example.com".to_string(),
                published_at: None,
                score: Some(0.8),
                provider: SearchProviderKind::OllamaWebSearch,
            }],
            followup_batch: vec![
                // Duplicate of round 1 URL — must NOT be re-indexed.
                SearchResultItem {
                    url: "https://blog.example.com/overview?utm_source=dup".to_string(),
                    canonical_url: "https://blog.example.com/overview".to_string(),
                    title: "Initial Overview Dup".to_string(),
                    snippet: "Dup.".to_string(),
                    content: Some(round1_body.to_string()),
                    domain: "blog.example.com".to_string(),
                    published_at: None,
                    score: Some(0.8),
                    provider: SearchProviderKind::OllamaWebSearch,
                },
                // New canonical URL from a different domain.
                SearchResultItem {
                    url: "https://reuters.com/2026-benchmarks".to_string(),
                    canonical_url: "https://reuters.com/2026-benchmarks".to_string(),
                    title: "2026 Official Benchmarks".to_string(),
                    snippet: "2026 throughput metrics.".to_string(),
                    content: Some(round2_body.to_string()),
                    domain: "reuters.com".to_string(),
                    published_at: Some("2026-12-10".to_string()),
                    score: Some(0.92),
                    provider: SearchProviderKind::OllamaWebSearch,
                },
            ],
        });

        let router = Arc::new(
            SearchRouterBuilder::new()
                .add_backend(provider)
                .build()
                .expect("build router"),
        );
        let fetcher = Arc::new(
            SafeWebFetcher::with_ssrf_policy(
                FetchPolicy::default(),
                SsrfPolicy::allow_loopback_for_testing(),
            )
            .expect("build fetcher"),
        );
        let store = KnowledgeStore::open_in_memory().expect("open store");
        let orchestrator = DeepResearchOrchestrator::new(router, fetcher, store);

        let mut req = DeepResearchRequest::new("Enterprise platform adoption");
        req.depth = ResearchDepth::Quick;
        req.max_sources = 4;

        let report = orchestrator.run(req, None).await.expect("run succeeds");

        assert!(
            report.queries.len() > 3,
            "expected follow-up gap-analysis queries, got: {:?}",
            report.queries
        );
        assert_eq!(report.sources.len(), 2, "must index only unique canonical URLs");
        assert!(report.sources.iter().any(|s| s.domain == "blog.example.com"));
        assert!(report.sources.iter().any(|s| s.domain == "reuters.com"));
        assert!(report.markdown_report.contains("[1]"));
        assert!(report.markdown_report.contains("[2]"));
        assert!(report.markdown_report.contains("145,000 requests per second"));
    }
}
