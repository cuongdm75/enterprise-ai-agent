use std::sync::Arc;

use agent_knowledge::DEFAULT_WORKSPACE_ID;
use agent_runtime::{
    KB_INDEXING_UPDATED_EVENT, KbIndexingUpdatedEvent, ResearchProviderDto,
    SaveResearchProviderInput, WebReadUrlDocumentDto, WebReadUrlErrorDto, WebReadUrlsResultDto,
    research_service::ResearchConnectivityDiagnosticDto,
};
use research_agent::{
    ContradictionNote, DeepResearchReport, DeepResearchRequest, ResearchDepth,
    ResearchProgressCallback, SearchResponse, SearchResultItem, SearchTelemetry,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};

use crate::commands::{AppRuntime, err_str};
use crate::desktop_v2::SharedAppState;
use crate::state::{RESEARCH_PROGRESS_EVENT, ResearchProgressDto, ResearchSourceCardDto};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResultItemDto {
    pub url: String,
    pub canonical_url: String,
    pub title: String,
    pub snippet: String,
    pub content: Option<String>,
    pub domain: String,
    pub published_at: Option<String>,
    pub score: Option<f64>,
    pub provider: String,
}

impl From<SearchResultItem> for SearchResultItemDto {
    fn from(item: SearchResultItem) -> Self {
        Self {
            url: item.url,
            canonical_url: item.canonical_url,
            title: item.title,
            snippet: item.snippet,
            content: item.content,
            domain: item.domain,
            published_at: item.published_at,
            score: item.score,
            provider: item.provider.as_str().to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchTelemetryDto {
    pub provider: String,
    pub provider_id: String,
    pub query_count: usize,
    pub latency_ms: u64,
    pub result_count: usize,
    pub fallback_used: bool,
    pub deduped_count: usize,
}

impl From<SearchTelemetry> for SearchTelemetryDto {
    fn from(t: SearchTelemetry) -> Self {
        Self {
            provider: t.provider.as_str().to_string(),
            provider_id: t.provider_id,
            query_count: t.query_count,
            latency_ms: t.latency_ms,
            result_count: t.result_count,
            fallback_used: t.fallback_used,
            deduped_count: t.deduped_count,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResponseDto {
    pub results: Vec<SearchResultItemDto>,
    pub telemetry: SearchTelemetryDto,
    pub warnings: Vec<String>,
}

impl From<SearchResponse> for SearchResponseDto {
    fn from(resp: SearchResponse) -> Self {
        Self {
            results: resp
                .results
                .into_iter()
                .map(SearchResultItemDto::from)
                .collect(),
            telemetry: SearchTelemetryDto::from(resp.telemetry),
            warnings: resp.warnings,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebReadUrlsResponseDto {
    pub documents: Vec<WebReadUrlDocumentDto>,
    pub sources: Vec<ResearchSourceCardDto>,
    pub errors: Vec<WebReadUrlErrorDto>,
}

impl From<WebReadUrlsResultDto> for WebReadUrlsResponseDto {
    fn from(res: WebReadUrlsResultDto) -> Self {
        Self {
            documents: res.documents,
            sources: res
                .sources
                .into_iter()
                .map(ResearchSourceCardDto::from)
                .collect(),
            errors: res.errors,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContradictionNoteDto {
    pub claim: String,
    pub sources: Vec<String>,
    pub summary: String,
}

impl From<ContradictionNote> for ContradictionNoteDto {
    fn from(note: ContradictionNote) -> Self {
        Self {
            claim: note.claim,
            sources: note.sources,
            summary: note.summary,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeepResearchReportDto {
    pub topic: String,
    pub queries: Vec<String>,
    pub markdown_report: String,
    pub sources: Vec<ResearchSourceCardDto>,
    pub contradictions: Vec<ContradictionNoteDto>,
    pub chunks_indexed: usize,
    pub search_telemetry: SearchTelemetryDto,
    pub export_artifact_path: Option<String>,
}

impl From<DeepResearchReport> for DeepResearchReportDto {
    fn from(report: DeepResearchReport) -> Self {
        Self {
            topic: report.topic,
            queries: report.queries,
            markdown_report: report.markdown_report,
            sources: report
                .sources
                .into_iter()
                .map(ResearchSourceCardDto::from)
                .collect(),
            contradictions: report
                .contradictions
                .into_iter()
                .map(ContradictionNoteDto::from)
                .collect(),
            chunks_indexed: report.chunks_indexed,
            search_telemetry: SearchTelemetryDto::from(report.search_telemetry),
            export_artifact_path: report.export_artifact_path,
        }
    }
}

fn parse_research_depth(raw: Option<&str>) -> Result<ResearchDepth, String> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(ResearchDepth::Quick),
        Some(v) if v.eq_ignore_ascii_case("quick") => Ok(ResearchDepth::Quick),
        Some(v) if v.eq_ignore_ascii_case("deep") => Ok(ResearchDepth::Deep),
        Some(other) => Err(format!(
            "invalid research depth `{other}`; expected `quick` or `deep`"
        )),
    }
}

/// Runs federated web search across configured providers (`Tavily`, `Exa`, `Brave`, `SearXNG`, `DuckDuckGo`).
#[tauri::command]
pub async fn research_web_search(
    rt: State<'_, AppRuntime>,
    queries: Vec<String>,
    max_results: Option<u8>,
) -> Result<SearchResponseDto, String> {
    let cleaned_queries: Vec<String> = queries
        .into_iter()
        .map(|q| q.trim().to_string())
        .filter(|q| !q.is_empty())
        .collect();
    if cleaned_queries.is_empty() {
        return Err("queries must contain at least one non-empty query".to_string());
    }

    let limit = max_results.unwrap_or(5).clamp(1, 20);
    let resp = rt
        .web_search(cleaned_queries, limit)
        .await
        .map_err(err_str)?;

    Ok(SearchResponseDto::from(resp))
}

/// Safely fetches and extracts clean Markdown from URLs (SSRF-guarded) and indexes them into KB.
#[tauri::command]
pub async fn research_web_read_urls(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    urls: Vec<String>,
    save_to_workspace: Option<bool>,
    workspace_id: Option<String>,
) -> Result<WebReadUrlsResponseDto, String> {
    let cleaned_urls: Vec<String> = urls
        .into_iter()
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty())
        .collect();
    if cleaned_urls.is_empty() {
        return Err("urls must contain at least one non-empty URL".to_string());
    }

    let save = save_to_workspace.unwrap_or(false);
    let trimmed_ws = workspace_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let res = rt
        .web_read_urls(cleaned_urls, save, trimmed_ws.as_deref())
        .await
        .map_err(err_str)?;

    if save && !res.documents.is_empty() {
        let effective_ws = trimmed_ws.unwrap_or_else(|| DEFAULT_WORKSPACE_ID.to_string());
        let _ = app.emit(
            KB_INDEXING_UPDATED_EVENT,
            KbIndexingUpdatedEvent {
                workspace_id: Some(effective_ws),
                reason: "research_urls_saved".to_string(),
            },
        );
    }

    Ok(WebReadUrlsResponseDto::from(res))
}

/// Runs end-to-end Deep Research (`DecomposingQueries` -> `Searching` -> `Fetching` ->
/// `Indexing` -> `Synthesizing` -> `Exporting` -> `Completed`), emitting live `research-progress` events.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn research_deep_research(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
    state: State<'_, SharedAppState>,
    topic: String,
    depth: Option<String>,
    max_sources: Option<usize>,
    save_to_workspace: Option<bool>,
    workspace_id: Option<String>,
    ttl_hours: Option<u64>,
    export_format: Option<String>,
    allow_pdf_handoff: Option<bool>,
) -> Result<DeepResearchReportDto, String> {
    let trimmed_topic = topic.trim().to_string();
    if trimmed_topic.is_empty() {
        return Err("topic must not be empty".to_string());
    }

    let parsed_depth = parse_research_depth(depth.as_deref())?;
    let save = save_to_workspace.unwrap_or(false);
    let trimmed_ws = workspace_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let trimmed_export = export_format
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());

    let request = DeepResearchRequest {
        topic: trimmed_topic,
        depth: parsed_depth,
        max_sources: max_sources.unwrap_or(6).clamp(1, 25),
        save_to_workspace: save,
        workspace_id: trimmed_ws.clone(),
        ttl_hours,
        export_format: trimmed_export,
        allow_pdf_handoff: allow_pdf_handoff.unwrap_or(false),
    };

    let app_handle = app.clone();
    let on_progress: ResearchProgressCallback = Arc::new(move |update| {
        let dto = ResearchProgressDto::from(update);
        let _ = app_handle.emit(RESEARCH_PROGRESS_EVENT, &dto);
    });

    let active_route = state.active_route_id();
    let report = rt
        .deep_research_with_override(request, Some(on_progress), active_route.as_deref())
        .await
        .map_err(err_str)?;

    if save && !report.sources.is_empty() {
        let effective_ws = trimmed_ws.unwrap_or_else(|| DEFAULT_WORKSPACE_ID.to_string());
        let _ = app.emit(
            KB_INDEXING_UPDATED_EVENT,
            KbIndexingUpdatedEvent {
                workspace_id: Some(effective_ws),
                reason: "deep_research_saved".to_string(),
            },
        );
    }

    Ok(DeepResearchReportDto::from(report))
}

/// Lists configured web search providers without returning plaintext API keys.
#[tauri::command]
pub async fn research_list_providers(
    rt: State<'_, AppRuntime>,
) -> Result<Vec<ResearchProviderDto>, String> {
    let runtime = Arc::clone(rt.inner());
    tokio::task::spawn_blocking(move || runtime.list_research_providers().map_err(err_str))
        .await
        .map_err(|e| format!("research_list_providers join error: {e}"))?
}

/// Updates a web search provider configuration and optional Keychain API key.
#[tauri::command]
pub async fn research_save_provider(
    rt: State<'_, AppRuntime>,
    input: SaveResearchProviderInput,
) -> Result<ResearchProviderDto, String> {
    let runtime = Arc::clone(rt.inner());
    tokio::task::spawn_blocking(move || runtime.save_research_provider(input).map_err(err_str))
        .await
        .map_err(|e| format!("research_save_provider join error: {e}"))?
}

/// Diagnoses active research providers, `OLLAMA_API_KEY` presence (boolean only),
/// proxy env configuration, and optional bounded probe status without exposing secrets.
#[tauri::command]
pub async fn research_diagnose_connectivity(
    rt: State<'_, AppRuntime>,
    run_probe: Option<bool>,
) -> Result<ResearchConnectivityDiagnosticDto, String> {
    let service = rt.research_service();
    service
        .diagnose_research_connectivity(run_probe.unwrap_or(false))
        .await
        .map_err(err_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    use research_agent::{ResearchProgressUpdate, ResearchSourceCard, ResearchStage, SearchProviderKind};

    #[test]
    fn parse_research_depth_validates_inputs() {
        assert_eq!(parse_research_depth(None), Ok(ResearchDepth::Quick));
        assert_eq!(parse_research_depth(Some("quick")), Ok(ResearchDepth::Quick));
        assert_eq!(parse_research_depth(Some("DEEP")), Ok(ResearchDepth::Deep));
        assert!(parse_research_depth(Some("invalid")).is_err());
    }

    #[test]
    fn research_progress_and_report_serialize_camel_case() {
        let card = ResearchSourceCard {
            doc_id: "doc-1".to_string(),
            citation_index: 1,
            title: "Example Page".to_string(),
            domain: "example.com".to_string(),
            url: "https://example.com/article".to_string(),
            favicon_url: Some("https://example.com/favicon.ico".to_string()),
            snippet: "Example snippet".to_string(),
            saved_to_workspace: false,
            expires_at: Some("2026-12-17T00:00:00Z".to_string()),
        };

        let progress = ResearchProgressDto::from(ResearchProgressUpdate {
            job_id: "job-123".to_string(),
            stage: ResearchStage::Fetching,
            message: "Đang đọc 3 trang".to_string(),
            queries_done: 2,
            queries_total: 3,
            urls_fetched: 1,
            urls_total: 3,
            chunks_indexed: 0,
            contradictions: 0,
            sources: vec![card.clone()],
        });

        let progress_json = serde_json::to_value(&progress).expect("serialize progress");
        assert_eq!(progress_json["jobId"], "job-123");
        assert_eq!(progress_json["stage"], "fetching");
        assert_eq!(progress_json["queriesDone"], 2);
        assert_eq!(progress_json["urlsFetched"], 1);
        assert_eq!(progress_json["urlsTotal"], 3);
        assert_eq!(progress_json["sources"][0]["docId"], "doc-1");
        assert_eq!(progress_json["sources"][0]["citationIndex"], 1);
        assert_eq!(progress_json["sources"][0]["savedToWorkspace"], false);

        let report = DeepResearchReportDto::from(DeepResearchReport {
            topic: "Rust TLS".to_string(),
            queries: vec!["rustls vs openssl".to_string()],
            markdown_report: "Report [1]".to_string(),
            sources: vec![card],
            contradictions: vec![ContradictionNote {
                claim: "Claim A".to_string(),
                sources: vec!["example.com".to_string()],
                summary: "Summary".to_string(),
            }],
            chunks_indexed: 4,
            search_telemetry: SearchTelemetry {
                provider: SearchProviderKind::DuckDuckGoLite,
                provider_id: "duckduckgo".to_string(),
                query_count: 1,
                latency_ms: 42,
                result_count: 1,
                fallback_used: false,
                deduped_count: 0,
            },
            export_artifact_path: None,
        });

        let report_json = serde_json::to_value(&report).expect("serialize report");
        assert_eq!(report_json["markdownReport"], "Report [1]");
        assert_eq!(report_json["chunksIndexed"], 4);
        assert_eq!(report_json["searchTelemetry"]["providerId"], "duckduckgo");
        assert_eq!(report_json["searchTelemetry"]["fallbackUsed"], false);
        assert_eq!(report_json["sources"][0]["docId"], "doc-1");
    }
}
