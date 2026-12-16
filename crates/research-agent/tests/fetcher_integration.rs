use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use research_agent::{
    FetchPolicy, FetchedPayloadKind, ResearchError, SafeWebFetcher, SsrfPolicy,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn spawn_mock_server<F, Fut>(handler: F) -> String
where
    F: Fn(String, TcpStream) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock TcpListener");
    let addr = listener.local_addr().expect("mock local_addr");
    let handler = Arc::new(handler);

    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                handler(path, stream).await;
            });
        }
    });

    format!("http://{addr}")
}

async fn write_response(mut stream: TcpStream, status: &str, headers: &[(&str, &str)], body: &[u8]) {
    let mut head = format!("HTTP/1.1 {status}\r\n");
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    ));
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(body).await;
}

#[tokio::test]
async fn strict_fetcher_blocks_loopback_without_connecting() {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let base = spawn_mock_server(move |_path, stream| {
        let hits = Arc::clone(&hits_clone);
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            write_response(stream, "200 OK", &[("Content-Type", "text/plain")], b"hi").await;
        }
    })
    .await;

    let strict = SafeWebFetcher::new(FetchPolicy::default()).expect("strict fetcher");
    let res = strict.fetch_one(&format!("{base}/secret")).await;
    assert!(
        matches!(res, Err(ResearchError::SsrfBlocked { .. })),
        "expected SsrfBlocked, got {res:?}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn fetch_many_runs_concurrently_and_handles_html_json_text_and_errors() {
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let active_c = Arc::clone(&active);
    let peak_c = Arc::clone(&peak);

    let base = spawn_mock_server(move |path, stream| {
        let active = Arc::clone(&active_c);
        let peak = Arc::clone(&peak_c);
        async move {
            let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(cur, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(60)).await;

            match path.as_str() {
                "/article" => {
                    let html = r#"<!doctype html><html><head><title>Rust Async</title></head><body><nav>Nav</nav><article><h1>Rust Async</h1><p>Bounded concurrency works reliably across multiple concurrent fetches in production systems.</p></article><footer>Foot</footer></body></html>"#;
                    write_response(
                        stream,
                        "200 OK",
                        &[("Content-Type", "text/html; charset=utf-8")],
                        html.as_bytes(),
                    )
                    .await;
                }
                "/data.json" => {
                    write_response(
                        stream,
                        "200 OK",
                        &[("Content-Type", "application/json")],
                        br#"{"status":"ok","items":[1,2,3]}"#,
                    )
                    .await;
                }
                "/notes.txt" => {
                    write_response(
                        stream,
                        "200 OK",
                        &[("Content-Type", "text/plain; charset=utf-8")],
                        b"Plain text research note.",
                    )
                    .await;
                }
                "/missing" => {
                    write_response(
                        stream,
                        "404 Not Found",
                        &[("Content-Type", "text/plain")],
                        b"not found",
                    )
                    .await;
                }
                _ => {
                    write_response(
                        stream,
                        "200 OK",
                        &[("Content-Type", "text/plain")],
                        b"ok",
                    )
                    .await;
                }
            }

            active.fetch_sub(1, Ordering::SeqCst);
        }
    })
    .await;

    let policy = FetchPolicy {
        max_concurrency: 3,
        per_domain_rpm: 120,
        ..FetchPolicy::default()
    };
    let fetcher = SafeWebFetcher::with_ssrf_policy(policy, SsrfPolicy::allow_loopback_for_testing())
        .expect("testing fetcher");

    let urls = vec![
        format!("{base}/article"),
        format!("{base}/data.json"),
        format!("{base}/notes.txt"),
        format!("{base}/missing"),
        format!("{base}/article?v=2"),
        format!("{base}/notes.txt?v=2"),
    ];

    let outcomes = fetcher.fetch_many(&urls).await;
    assert_eq!(outcomes.len(), 6);
    assert!(peak.load(Ordering::SeqCst) <= 3, "exceeded max_concurrency=3");
    assert!(peak.load(Ordering::SeqCst) >= 2, "expected parallel execution");

    let doc_html = outcomes[0].result.as_ref().expect("html outcome ok");
    assert_eq!(doc_html.payload_kind, FetchedPayloadKind::Html);
    assert!(doc_html.markdown.contains("Bounded concurrency works"));
    assert!(!doc_html.markdown.contains("Nav"));

    let doc_json = outcomes[1].result.as_ref().expect("json outcome ok");
    assert_eq!(doc_json.payload_kind, FetchedPayloadKind::Json);
    assert!(doc_json.markdown.contains("```json"));
    assert!(doc_json.markdown.contains("\"status\": \"ok\""));

    let doc_txt = outcomes[2].result.as_ref().expect("txt outcome ok");
    assert_eq!(doc_txt.payload_kind, FetchedPayloadKind::PlainText);
    assert_eq!(doc_txt.markdown, "Plain text research note.");

    assert!(matches!(
        outcomes[3].result,
        Err(ResearchError::HttpStatus { status: 404, .. })
    ));
}

#[tokio::test]
async fn enforces_per_page_timeout() {
    let base = spawn_mock_server(move |_path, stream| async move {
        tokio::time::sleep(Duration::from_millis(1800)).await;
        write_response(stream, "200 OK", &[("Content-Type", "text/plain")], b"late").await;
    })
    .await;

    let policy = FetchPolicy {
        timeout_secs: 1,
        ..FetchPolicy::default()
    };
    let fetcher = SafeWebFetcher::with_ssrf_policy(policy, SsrfPolicy::allow_loopback_for_testing())
        .expect("fetcher");

    let res = fetcher.fetch_one(&format!("{base}/slow")).await;
    assert!(
        matches!(res, Err(ResearchError::Timeout { .. })),
        "expected Timeout, got {res:?}"
    );
}

#[tokio::test]
async fn rejects_oversized_response_by_content_length_and_chunked_stream() {
    let base = spawn_mock_server(move |path, mut stream| async move {
        match path.as_str() {
            "/huge-header" => {
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 3145728\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(head.as_bytes()).await;
            }
            "/huge-chunked" => {
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                if stream.write_all(head.as_bytes()).await.is_err() {
                    return;
                }
                let chunk = vec![b'a'; 65_536];
                let chunk_head = format!("{:x}\r\n", chunk.len());
                for _ in 0..40 {
                    if stream.write_all(chunk_head.as_bytes()).await.is_err()
                        || stream.write_all(&chunk).await.is_err()
                        || stream.write_all(b"\r\n").await.is_err()
                    {
                        return;
                    }
                }
                let _ = stream.write_all(b"0\r\n\r\n").await;
            }
            _ => {}
        }
    })
    .await;

    let fetcher = SafeWebFetcher::with_ssrf_policy(
        FetchPolicy::default(),
        SsrfPolicy::allow_loopback_for_testing(),
    )
    .expect("fetcher");

    let res_header = fetcher.fetch_one(&format!("{base}/huge-header")).await;
    assert!(
        matches!(
            res_header,
            Err(ResearchError::ResponseTooLarge {
                max_bytes: 2_097_152,
                ..
            })
        ),
        "expected ResponseTooLarge from Content-Length, got {res_header:?}"
    );

    let res_chunked = fetcher.fetch_one(&format!("{base}/huge-chunked")).await;
    assert!(
        matches!(
            res_chunked,
            Err(ResearchError::ResponseTooLarge {
                max_bytes: 2_097_152,
                ..
            })
        ),
        "expected ResponseTooLarge from chunked stream, got {res_chunked:?}"
    );
}

#[tokio::test]
async fn enforces_content_type_and_pdf_handoff_policy() {
    let fake_pdf = b"%PDF-1.4\n1 0 obj\n<<>>\nendobj\ntrailer\n<<>>\n%%EOF";
    let base = spawn_mock_server(move |path, stream| async move {
        match path.as_str() {
            "/image.png" => {
                write_response(stream, "200 OK", &[("Content-Type", "image/png")], b"PNGDATA").await;
            }
            "/reports/q4.pdf" => {
                write_response(
                    stream,
                    "200 OK",
                    &[("Content-Type", "application/pdf")],
                    fake_pdf,
                )
                .await;
            }
            _ => {}
        }
    })
    .await;

    // PDF handoff disabled by default
    let fetcher_no_pdf = SafeWebFetcher::with_ssrf_policy(
        FetchPolicy::default(),
        SsrfPolicy::allow_loopback_for_testing(),
    )
    .expect("fetcher");

    let png_res = fetcher_no_pdf.fetch_one(&format!("{base}/image.png")).await;
    assert!(matches!(
        png_res,
        Err(ResearchError::UnsupportedContentType { ref content_type, .. }) if content_type == "image/png"
    ));

    let pdf_disabled_res = fetcher_no_pdf
        .fetch_one(&format!("{base}/reports/q4.pdf"))
        .await;
    assert!(matches!(
        pdf_disabled_res,
        Err(ResearchError::UnsupportedContentType { ref content_type, .. }) if content_type == "application/pdf"
    ));

    // PDF handoff enabled
    let policy_pdf = FetchPolicy {
        allow_pdf_handoff: true,
        ..FetchPolicy::default()
    };
    let fetcher_pdf =
        SafeWebFetcher::with_ssrf_policy(policy_pdf, SsrfPolicy::allow_loopback_for_testing())
            .expect("pdf fetcher");

    let pdf_doc = fetcher_pdf
        .fetch_one(&format!("{base}/reports/q4.pdf"))
        .await
        .expect("pdf handoff succeeds");
    assert_eq!(pdf_doc.payload_kind, FetchedPayloadKind::PdfAttachment);
    assert_eq!(pdf_doc.pdf_bytes.as_deref(), Some(fake_pdf.as_slice()));
    assert_eq!(pdf_doc.metadata.title.as_deref(), Some("q4.pdf"));
    assert_eq!(
        pdf_doc.blake3_hash,
        blake3::hash(fake_pdf).to_hex().to_string()
    );
}

#[tokio::test]
async fn handles_valid_redirect_chain_and_blocks_ssrf_redirects() {
    let base = spawn_mock_server(move |path, stream| async move {
        match path.as_str() {
            "/r1" => {
                write_response(stream, "302 Found", &[("Location", "/r2")], b"").await;
            }
            "/r2" => {
                write_response(
                    stream,
                    "301 Moved Permanently",
                    &[("Location", "/final")],
                    b"",
                )
                .await;
            }
            "/final" => {
                write_response(
                    stream,
                    "200 OK",
                    &[("Content-Type", "text/plain")],
                    b"Arrived cleanly after redirects.",
                )
                .await;
            }
            "/ssrf-metadata" => {
                write_response(
                    stream,
                    "302 Found",
                    &[("Location", "http://169.254.169.254/latest/meta-data/")],
                    b"",
                )
                .await;
            }
            "/ssrf-file" => {
                write_response(
                    stream,
                    "302 Found",
                    &[("Location", "file:///etc/passwd")],
                    b"",
                )
                .await;
            }
            _ => {
                write_response(
                    stream,
                    "302 Found",
                    &[("Location", "/loop")],
                    b"",
                )
                .await;
            }
        }
    })
    .await;

    let policy = FetchPolicy {
        max_redirects: 3,
        ..FetchPolicy::default()
    };
    let fetcher = SafeWebFetcher::with_ssrf_policy(policy, SsrfPolicy::allow_loopback_for_testing())
        .expect("fetcher");

    let doc = fetcher
        .fetch_one(&format!("{base}/r1"))
        .await
        .expect("valid redirect chain ok");
    assert_eq!(doc.final_url, format!("{base}/final"));
    assert_eq!(doc.markdown, "Arrived cleanly after redirects.");

    let ssrf_meta = fetcher
        .fetch_one(&format!("{base}/ssrf-metadata"))
        .await;
    assert!(
        matches!(ssrf_meta, Err(ResearchError::SsrfBlocked { .. })),
        "expected SsrfBlocked on metadata redirect, got {ssrf_meta:?}"
    );

    let ssrf_file = fetcher.fetch_one(&format!("{base}/ssrf-file")).await;
    assert!(
        matches!(ssrf_file, Err(ResearchError::SsrfBlocked { .. })),
        "expected SsrfBlocked on file:// redirect, got {ssrf_file:?}"
    );

    let too_many = fetcher.fetch_one(&format!("{base}/loop")).await;
    assert!(
        matches!(too_many, Err(ResearchError::InvalidUrl(_))),
        "expected redirect limit error, got {too_many:?}"
    );
}
