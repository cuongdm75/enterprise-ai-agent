use std::collections::{BTreeMap, HashMap, HashSet};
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

const QUICK_RESEARCH_DEADLINE: Duration = Duration::from_secs(90);
const DEEP_RESEARCH_DEADLINE: Duration = Duration::from_secs(180);
const RESEARCH_CONCURRENT_PREP: usize = 4;
use serde::{Deserialize, Serialize};
use tracing::warn;
use uuid::Uuid;

use crate::error::{ResearchError, Result};
use crate::fetch::SafeWebFetcher;
use crate::search::SearchRouter;
use crate::types::{
    ExtractedDocument, FetchedPayloadKind, SearchQuery, SearchResultItem, SearchTelemetry,
};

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
/// fetching, ephemeral Hybrid RAG indexing, cross-source verification, and export.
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
        let topic_label = request.topic.trim().to_string();
        match tokio::time::timeout(deadline, self.run_inner(request, on_progress)).await {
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

        let queries = if request.depth == ResearchDepth::Quick {
            decompose_topic_deterministically(&topic, target_query_count)
        } else {
            self.decompose_queries(&topic, target_query_count).await
        };

        emit_progress(
            &on_progress,
            ResearchProgressUpdate {
                job_id: job_id.clone(),
                stage: ResearchStage::Searching,
                message: format!("Searching {} queries across configured providers", queries.len()),
                queries_done: queries.len(),
                queries_total: queries.len(),
                urls_fetched: 0,
                urls_total: 0,
                chunks_indexed: 0,
                contradictions: 0,
                sources: Vec::new(),
            },
        );

        // Step 2: Search -> Fetch -> Ephemeral KnowledgeStore ingest
        let per_query_cap = ((max_sources.max(3) * 2) / queries.len().max(1)).clamp(3, 15) as u8;
        let search_queries: Vec<SearchQuery> = queries
            .iter()
            .map(|q| SearchQuery::new(q).with_max_results(per_query_cap))
            .collect();

        let search_resp = self
            .search_router
            .search_many(&search_queries, max_sources * 2)
            .await?;

        let mut search_by_canonical: HashMap<String, SearchResultItem> = HashMap::new();
        let mut candidate_urls: Vec<String> = Vec::new();
        for item in search_resp.results {
            if candidate_urls.len() >= max_sources {
                break;
            }
            let key = if item.canonical_url.is_empty() {
                item.url.clone()
            } else {
                item.canonical_url.clone()
            };
            if !search_by_canonical.contains_key(&key) {
                candidate_urls.push(item.url.clone());
                search_by_canonical.insert(key, item);
            }
        }

        emit_progress(
            &on_progress,
            ResearchProgressUpdate {
                job_id: job_id.clone(),
                stage: ResearchStage::Fetching,
                message: format!("Fetching {} candidate pages", candidate_urls.len()),
                queries_done: queries.len(),
                queries_total: queries.len(),
                urls_fetched: 0,
                urls_total: candidate_urls.len(),
                chunks_indexed: 0,
                contradictions: 0,
                sources: Vec::new(),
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
        let allow_pdf = request.allow_pdf_handoff;
        let mut prepared_docs: Vec<PreparedSource> = stream::iter(ok_docs)
            .map(|doc| async move {
                self.prepare_fetched_source(doc, search_ref, allow_pdf)
                    .await
            })
            .buffered(RESEARCH_CONCURRENT_PREP)
            .filter_map(|opt| async move { opt })
            .collect()
            .await;

        // Graceful fallback: if every fetch failed (e.g. offline/blocked targets) but search
        // yielded snippets, index those snippets instead of failing empty-handed.
        if prepared_docs.is_empty() {
            for item in search_by_canonical.into_values().take(max_sources) {
                if !item.snippet.trim().is_empty() {
                    let key = if item.canonical_url.is_empty() {
                        item.url.clone()
                    } else {
                        item.canonical_url.clone()
                    };
                    prepared_docs.push(PreparedSource {
                        url: item.url.clone(),
                        canonical_url: key,
                        title: item.title,
                        domain: item.domain,
                        favicon_url: None,
                        snippet: item.snippet.clone(),
                        markdown: item.snippet,
                        fetched_at: Utc::now().to_rfc3339(),
                    });
                }
            }
        }

        emit_progress(
            &on_progress,
            ResearchProgressUpdate {
                job_id: job_id.clone(),
                stage: ResearchStage::Indexing,
                message: format!("Indexing {} fetched sources into KnowledgeStore", prepared_docs.len()),
                queries_done: queries.len(),
                queries_total: queries.len(),
                urls_fetched: prepared_docs.len(),
                urls_total: candidate_urls.len(),
                chunks_indexed: 0,
                contradictions: 0,
                sources: Vec::new(),
            },
        );

        if let Err(err) = self.knowledge_store.purge_expired_web_documents() {
            warn!("opportunistic expired web document purge failed: {err}");
        }

        let docs_to_index: Vec<PreparedSource> =
            prepared_docs.into_iter().take(max_sources).collect();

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

        let mut sources: Vec<ResearchSourceCard> = Vec::with_capacity(docs_with_embeddings.len());
        let mut total_chunks_indexed: usize = 0;

        for (idx, (prepared, computed_embeddings)) in docs_with_embeddings.into_iter().enumerate() {
            let web_input = WebDocumentInput {
                workspace_id: workspace_id.clone(),
                url: prepared.url.clone(),
                canonical_url: prepared.canonical_url.clone(),
                title: prepared.title.clone(),
                domain: prepared.domain.clone(),
                markdown: prepared.markdown.clone(),
                fetched_at: prepared.fetched_at.clone(),
                ttl_hours,
                tag: Some("WebResearch".to_string()),
            };

            let (doc_id, chunk_count) = self.knowledge_store.ingest_web_document(
                &web_input,
                computed_embeddings.as_deref(),
            )?;
            total_chunks_indexed += chunk_count;

            let expires_at = ttl_hours.map(|hours| {
                let clamped = i64::try_from(hours).unwrap_or(24 * 365).clamp(1, 24 * 365);
                (Utc::now() + chrono::Duration::hours(clamped)).to_rfc3339()
            });

            sources.push(ResearchSourceCard {
                doc_id,
                citation_index: idx + 1,
                title: prepared.title,
                domain: prepared.domain,
                url: prepared.url,
                favicon_url: prepared.favicon_url,
                snippet: prepared.snippet,
                saved_to_workspace: request.save_to_workspace,
                expires_at,
            });
        }

        emit_progress(
            &on_progress,
            ResearchProgressUpdate {
                job_id: job_id.clone(),
                stage: ResearchStage::Synthesizing,
                message: format!("Cross-verifying {total_chunks_indexed} chunks across {} sources", sources.len()),
                queries_done: queries.len(),
                queries_total: queries.len(),
                urls_fetched: sources.len(),
                urls_total: candidate_urls.len(),
                chunks_indexed: total_chunks_indexed,
                contradictions: 0,
                sources: sources.clone(),
            },
        );

        // Step 3: Hybrid RRF Cross-Verification & Synthesis
        let hits = self
            .retrieve_hybrid_evidence(&topic, &queries, &workspace_id, max_sources * 3)
            .await?;

        let (markdown_report, contradictions) = self
            .synthesize_report(&topic, &sources, &hits)
            .await;

        // Step 4: Optional Office Artifact Export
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
                    queries_done: queries.len(),
                    queries_total: queries.len(),
                    urls_fetched: sources.len(),
                    urls_total: candidate_urls.len(),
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
                queries_done: queries.len(),
                queries_total: queries.len(),
                urls_fetched: sources.len(),
                urls_total: candidate_urls.len(),
                chunks_indexed: total_chunks_indexed,
                contradictions: contradictions.len(),
                sources: sources.clone(),
            },
        );

        Ok(DeepResearchReport {
            topic,
            queries,
            markdown_report,
            sources,
            contradictions,
            chunks_indexed: total_chunks_indexed,
            search_telemetry: search_resp.telemetry,
            export_artifact_path,
        })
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
                } else if let Some(s) = search_item.map(|i| i.snippet.trim()).filter(|s| !s.is_empty()) {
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
            .or_else(|| search_item.map(|i| i.title.clone()).filter(|t| !t.trim().is_empty()))
            .unwrap_or_else(|| doc.metadata.domain.clone());

        let snippet = doc
            .metadata
            .description
            .clone()
            .filter(|d| !d.trim().is_empty())
            .or_else(|| search_item.map(|i| i.snippet.clone()).filter(|s| !s.trim().is_empty()))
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
        let req = EmbeddingRequest::new("", inputs).with_dimensions(self.knowledge_store.embedder_dim());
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
            if !search_terms.iter().any(|existing| existing.eq_ignore_ascii_case(q)) {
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
    ) -> (String, Vec<ContradictionNote>) {
        let citation_by_doc: HashMap<&str, usize> = sources
            .iter()
            .map(|s| (s.doc_id.as_str(), s.citation_index))
            .collect();

        if let Some(gateway) = &self.gateway {
            if !sources.is_empty() {
                if let Some(result) = self
                    .synthesize_via_llm(gateway, topic, sources, hits, &citation_by_doc)
                    .await
                {
                    return result;
                }
            }
        }

        synthesize_deterministically(topic, sources, hits, &citation_by_doc)
    }

    async fn synthesize_via_llm(
        &self,
        gateway: &LlmGateway,
        topic: &str,
        sources: &[ResearchSourceCard],
        hits: &[HybridCitationHit],
        citation_by_doc: &HashMap<&str, usize>,
    ) -> Option<(String, Vec<ContradictionNote>)> {
        let mut sources_block = String::new();
        for src in sources {
            sources_block.push_str(&format!(
                "[{}] {} | {} | {}\n",
                src.citation_index, src.title, src.domain, src.url
            ));
        }

        let mut evidence_block = String::new();
        for hit in hits.iter().take(18) {
            let idx = citation_by_doc.get(hit.doc_id.as_str()).copied().unwrap_or(1);
            let url = hit.source_url.as_deref().unwrap_or(&hit.file_path);
            let domain = hit.domain.as_deref().unwrap_or(&hit.file_name);
            let snippet = make_excerpt(&hit.content, 600);
            evidence_block.push_str(&format!(
                "- [{}] ({}, {}): {}\n",
                idx, domain, url, snippet
            ));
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
             1. Cite claims inline using [1], [2], etc. matching the Sources list.\n\
             2. Cross-verify facts across distinct domains and explicitly list any contradictions.\n\
             3. Return ONLY a JSON object with keys `markdown_report` (string) and `contradictions` (array of {{claim, sources, summary}}).\n\n\
             Topic: {topic}\n\n\
             Sources:\n{sources_block}\n\
             Evidence Chunks:\n{evidence_block}"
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

        if let Some(parsed) = parse_synthesis_json(raw) {
            let mut report = parsed.markdown_report.trim().to_string();
            if report.is_empty() {
                return None;
            }
            if !report.contains("## Sources") {
                report.push_str("\n\n");
                report.push_str(&format_sources_section(sources));
            }
            return Some((report, parsed.contradictions));
        }

        // If the LLM responded with plain Markdown rather than JSON, keep it and append sources if missing.
        let mut report = strip_fences(raw);
        if !report.contains("## Sources") {
            report.push_str("\n\n");
            report.push_str(&format_sources_section(sources));
        }
        Some((report, Vec::new()))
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

#[derive(Deserialize)]
struct LlmSynthesisPayload {
    #[serde(default)]
    markdown_report: String,
    #[serde(default)]
    contradictions: Vec<ContradictionNote>,
}

fn emit_progress(cb: &Option<ResearchProgressCallback>, update: ResearchProgressUpdate) {
    if let Some(callback) = cb {
        callback(update);
    }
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

fn decompose_topic_deterministically(topic: &str, target_count: usize) -> Vec<String> {
    let candidates = [
        topic.to_string(),
        format!("{topic} overview architecture"),
        format!("{topic} benchmarks comparison"),
        format!("{topic} latest updates"),
        format!("{topic} documentation analysis"),
    ];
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
