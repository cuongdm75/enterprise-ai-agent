use std::sync::{Arc, Mutex};

use agent_knowledge::{
    DEFAULT_WORKSPACE_ID, EPHEMERAL_RESEARCH_WORKSPACE_ID, HybridSearchEngine, HybridSearchOptions,
    KnowledgeStore, WebDocumentInput,
};
use agent_llm::ChatRequest;
use async_trait::async_trait;
use llm_gateway::{
    GatewayBackend, GatewayRequestOptions, GatewayResult, LlmGateway, NormalizedChatResponse,
    ProviderKind, StreamEventCallback, UsageStats,
};
use research_agent::{
    DeepResearchOrchestrator, DeepResearchRequest, FetchPolicy, PdfExtractor, ReportExporter,
    ResearchDepth, ResearchProgressCallback, ResearchStage, Result as ResearchResult,
    SafeWebFetcher, SearchProviderConfig, SearchProviderKind, SearchRouter, SsrfPolicy,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn spawn_http_server<F>(handler: F) -> String
where
    F: Fn(String) -> (u16, &'static str, Vec<u8>) + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock TcpListener");
    let addr = listener.local_addr().expect("local addr");
    let handler = Arc::new(handler);

    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let (status, content_type, body) = handler(req);
                let reason = if status == 200 { "OK" } else { "Error" };
                let head = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(&body).await;
            });
        }
    });

    format!("http://{addr}")
}

struct MockGatewayBackend {
    calls: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl GatewayBackend for MockGatewayBackend {
    fn id(&self) -> &str {
        "mock-llm"
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompatible
    }

    fn model_name(&self) -> &str {
        "mock-research-model"
    }

    async fn chat_normalized(
        &self,
        req: ChatRequest,
        _opts: &GatewayRequestOptions,
    ) -> GatewayResult<NormalizedChatResponse> {
        let user_prompt = req
            .messages
            .iter()
            .rev()
            .find(|m| matches!(m.role, agent_types::MessageRole::User))
            .map(|m| m.content.clone())
            .unwrap_or_default();

        self.calls
            .lock()
            .expect("lock calls")
            .push(user_prompt.clone());

        let content = if user_prompt.contains("Decompose the research topic") {
            serde_json::json!([
                "rust async runtime benchmarks",
                "tokio vs smol architecture",
                "rust runtime memory footprint"
            ])
            .to_string()
        } else {
            assert!(
                user_prompt.contains("[1]") && user_prompt.contains("[2]"),
                "synthesis prompt should include indexed evidence chunks: {user_prompt}"
            );
            serde_json::json!({
                "contradictions": [
                    {
                        "claim": "Peak HTTP throughput benchmark",
                        "sources": ["[1] 127.0.0.1", "[2] localhost"],
                        "summary": "Article 1 reports 120k req/s under multi-thread pool whereas Article 2 reports 95k req/s single-threaded."
                    }
                ],
                "markdown_report": "# Rust Async Runtimes\n\nTokio delivers high multi-threaded throughput [1], while Smol prioritizes minimal binary footprint [2].\n"
            })
            .to_string()
        };

        Ok(NormalizedChatResponse {
            content,
            tool_calls: Vec::new(),
            usage: UsageStats {
                prompt_tokens: 100,
                completion_tokens: 60,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            },
            finish_reason: Some("stop".to_string()),
            model: self.model_name().to_string(),
        })
    }

    async fn chat_stream_normalized(
        &self,
        req: ChatRequest,
        opts: &GatewayRequestOptions,
        _on_event: Option<StreamEventCallback>,
    ) -> GatewayResult<NormalizedChatResponse> {
        self.chat_normalized(req, opts).await
    }
}

struct MockPdfExtractor;

#[async_trait]
impl PdfExtractor for MockPdfExtractor {
    async fn extract_pdf_markdown(&self, pdf_bytes: &[u8], filename: &str) -> ResearchResult<String> {
        Ok(format!(
            "# Extracted PDF ({filename})\n\nDecoded {} bytes of PDF whitepaper content on hybrid retrieval.",
            pdf_bytes.len()
        ))
    }
}

struct MockReportExporter;

#[async_trait]
impl ReportExporter for MockReportExporter {
    async fn export_report(&self, format: &str, topic: &str, markdown: &str) -> ResearchResult<String> {
        assert!(!markdown.is_empty());
        Ok(format!("/tmp/{}.{format}", topic.replace(' ', "_").to_lowercase()))
    }
}

#[tokio::test]
async fn deep_research_e2e_runs_rag_citations_promote_and_ttl_purge() {
    let article_one_base = spawn_http_server(|_req| {
        let html = r#"<!doctype html>
        <html>
          <head>
            <title>Tokio Multi-Threaded Benchmarks</title>
            <meta name="description" content="Tokio throughput analysis">
          </head>
          <body>
            <nav>Navigation noise</nav>
            <main>
              <article>
                <h1>Tokio Multi-Threaded Benchmarks</h1>
                <p>Tokio reaches 120k requests per second in multi-threaded HTTP workloads with work-stealing scheduling.</p>
              </article>
            </main>
          </body>
        </html>"#;
        (200, "text/html; charset=utf-8", html.as_bytes().to_vec())
    })
    .await;

    let article_two_base = spawn_http_server(|_req| {
        let html = r#"<!doctype html>
        <html>
          <head>
            <title>Smol Lightweight Runtime Review</title>
            <meta name="description" content="Smol footprint and single-thread metrics">
          </head>
          <body>
            <main>
              <article>
                <h1>Smol Lightweight Runtime Review</h1>
                <p>Smol achieves 95k requests per second with minimal compile time and small binary footprint.</p>
              </article>
            </main>
          </body>
        </html>"#;
        (200, "text/html; charset=utf-8", html.as_bytes().to_vec())
    })
    .await;

    let article_two_localhost = article_two_base.replace("127.0.0.1", "localhost");
    let u1 = format!("{article_one_base}/tokio-bench?utm_source=test");
    let u2 = format!("{article_two_localhost}/smol-review");

    let search_base = spawn_http_server(move |_req| {
        let body = serde_json::json!({
            "results": [
                {
                    "title": "Tokio Multi-Threaded Benchmarks",
                    "url": u1,
                    "content": "Tokio reaches 120k req/s."
                },
                {
                    "title": "Smol Lightweight Runtime Review",
                    "url": u2,
                    "content": "Smol achieves 95k req/s."
                }
            ]
        })
        .to_string();
        (200, "application/json", body.into_bytes())
    })
    .await;

    let search_router = Arc::new(
        SearchRouter::builder()
            .add_provider(
                SearchProviderConfig::new("mock-searx", SearchProviderKind::Searxng)
                    .with_endpoint(search_base),
            )
            .build()
            .expect("build search router"),
    );

    let fetcher = Arc::new(
        SafeWebFetcher::with_ssrf_policy(
            FetchPolicy::default(),
            SsrfPolicy::allow_loopback_for_testing(),
        )
        .expect("build fetcher"),
    );

    let store = KnowledgeStore::open_in_memory().expect("open knowledge store");
    let llm_calls = Arc::new(Mutex::new(Vec::new()));
    let gateway = Arc::new(
        LlmGateway::builder()
            .add_backend(
                Arc::new(MockGatewayBackend {
                    calls: Arc::clone(&llm_calls),
                }),
                None,
            )
            .build()
            .expect("build gateway"),
    );

    let orchestrator = DeepResearchOrchestrator::new(search_router, fetcher, store.clone())
        .with_gateway(gateway);

    let stages = Arc::new(Mutex::new(Vec::new()));
    let stages_clone = Arc::clone(&stages);
    let progress_cb: ResearchProgressCallback = Arc::new(move |update| {
        stages_clone.lock().expect("lock stages").push(update.stage);
    });

    let mut req = DeepResearchRequest::new("Rust async runtime comparison");
    req.depth = ResearchDepth::Quick;
    req.max_sources = 4;

    let report = orchestrator
        .run(req, Some(progress_cb))
        .await
        .expect("deep research succeeds");

    assert_eq!(report.queries.len(), 3);
    assert_eq!(report.sources.len(), 2);
    assert!(report.chunks_indexed >= 2);
    assert!(report.markdown_report.contains("[1]"));
    assert!(report.markdown_report.contains("[2]"));
    assert!(report.markdown_report.contains("## Sources"));
    assert_eq!(report.contradictions.len(), 1);
    assert_eq!(report.search_telemetry.query_count, 3);

    let recorded_stages = stages.lock().expect("lock stages");
    assert_eq!(
        recorded_stages.first().copied(),
        Some(ResearchStage::DecomposingQueries)
    );
    assert_eq!(
        recorded_stages.last().copied(),
        Some(ResearchStage::Completed)
    );
    assert!(recorded_stages.contains(&ResearchStage::Searching));
    assert!(recorded_stages.contains(&ResearchStage::Fetching));
    assert!(recorded_stages.contains(&ResearchStage::Indexing));
    assert!(recorded_stages.contains(&ResearchStage::Synthesizing));

    // Verify Hybrid RAG search returns web_research citation metadata.
    let hybrid = HybridSearchEngine::new(store.clone());
    let hits = hybrid
        .search(
            "Tokio requests per second",
            &HybridSearchOptions::new(5).with_workspace(EPHEMERAL_RESEARCH_WORKSPACE_ID),
        )
        .expect("hybrid search");
    assert!(!hits.is_empty());
    assert!(hits.iter().any(|h| h.source_type == "web_research" && h.source_url.is_some()));

    // Promote first source to default workspace; second remains ephemeral.
    let promoted = store
        .promote_web_document(&report.sources[0].doc_id, DEFAULT_WORKSPACE_ID)
        .expect("promote web doc");
    assert!(promoted);

    let default_docs = store
        .list_documents(Some(DEFAULT_WORKSPACE_ID))
        .expect("list default docs");
    let promoted_doc = default_docs
        .iter()
        .find(|d| d.id == report.sources[0].doc_id)
        .expect("promoted doc in default workspace");
    assert!(promoted_doc.expires_at.is_none());

    // Simulate an already-expired ephemeral web document and verify TTL purge leaves promoted doc intact.
    let (expired_id, _) = store
        .ingest_web_document(
            &WebDocumentInput {
                workspace_id: EPHEMERAL_RESEARCH_WORKSPACE_ID.to_string(),
                url: "https://expired.example.com/old".to_string(),
                canonical_url: "https://expired.example.com/old".to_string(),
                title: "Expired Doc".to_string(),
                domain: "expired.example.com".to_string(),
                markdown: "Old stale research content".to_string(),
                fetched_at: "2020-01-01T00:00:00Z".to_string(),
                ttl_hours: Some(1),
                tag: None,
            },
            None,
        )
        .expect("ingest expired candidate");
    store
        .with_conn(|conn| {
            conn.execute(
                "UPDATE documents SET expires_at = '2020-01-02T00:00:00Z' WHERE id = ?1",
                [&expired_id],
            )?;
            Ok(())
        })
        .expect("backdate expires_at");

    let purged = store.purge_expired_web_documents().expect("purge expired");
    assert_eq!(purged, 1);

    let remaining_default = store
        .list_documents(Some(DEFAULT_WORKSPACE_ID))
        .expect("list default docs after purge");
    assert!(remaining_default.iter().any(|d| d.id == report.sources[0].doc_id));
}

#[tokio::test]
async fn deep_research_pdf_handoff_and_report_export_hooks() {
    let pdf_server = spawn_http_server(|_req| {
        (
            200,
            "application/pdf",
            b"%PDF-1.4\n%mock pdf bytes for hybrid search test\n".to_vec(),
        )
    })
    .await;

    let pdf_url = format!("{pdf_server}/whitepaper.pdf");
    let search_server = spawn_http_server(move |_req| {
        let body = serde_json::json!({
            "results": [
                {
                    "title": "Hybrid Search PDF Whitepaper",
                    "url": pdf_url,
                    "content": "PDF report on hybrid search"
                }
            ]
        })
        .to_string();
        (200, "application/json", body.into_bytes())
    })
    .await;

    let search_router = Arc::new(
        SearchRouter::builder()
            .add_provider(
                SearchProviderConfig::new("mock-searx", SearchProviderKind::Searxng)
                    .with_endpoint(search_server),
            )
            .build()
            .expect("build router"),
    );

    let mut policy = FetchPolicy::default();
    policy.allow_pdf_handoff = true;
    let fetcher = Arc::new(
        SafeWebFetcher::with_ssrf_policy(policy, SsrfPolicy::allow_loopback_for_testing())
            .expect("build fetcher"),
    );

    let store = KnowledgeStore::open_in_memory().expect("open store");
    let orchestrator = DeepResearchOrchestrator::new(search_router, fetcher, store)
        .with_pdf_extractor(Arc::new(MockPdfExtractor))
        .with_report_exporter(Arc::new(MockReportExporter));

    let mut req = DeepResearchRequest::new("Hybrid Search Architecture");
    req.allow_pdf_handoff = true;
    req.export_format = Some("docx".to_string());
    req.save_to_workspace = true;
    req.workspace_id = Some(DEFAULT_WORKSPACE_ID.to_string());

    let report = orchestrator.run(req, None).await.expect("run succeeds");
    assert_eq!(report.sources.len(), 1);
    assert!(report.sources[0].saved_to_workspace);
    assert!(report.sources[0].expires_at.is_none());
    assert!(report.markdown_report.contains("Extracted PDF (whitepaper.pdf)"));
    assert_eq!(
        report.export_artifact_path.as_deref(),
        Some("/tmp/hybrid_search_architecture.docx")
    );
}
