use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use agent_llm::{ChatRequest, ChatResponse, ScriptedProvider, TokenUsage};
use agent_types::Message;
use async_trait::async_trait;
use llm_gateway::providers::openai::{build_openai_payload, build_openai_payload_with_options};
use llm_gateway::{
    GatewayBackend, GatewayProviderConfig, GatewayRequestOptions, LlmGateway, LocalBridgeProtocol,
    LocalBridgeProvider, ProviderKind, ResponseFormat, RetryPolicy, StreamEventCallback,
    WEB_GEMINI_MODEL_ALIAS, WebAccountInfo, WebProviderKind, WebProviderStatus,
    WebSessionTransport, WebStreamEvent,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
struct RecordedHttpRequest {
    path: String,
    body: Value,
}

#[derive(Debug, Clone)]
struct MockHttpResponse {
    content_type: &'static str,
    body: Vec<u8>,
}

impl MockHttpResponse {
    fn json(payload: &Value) -> Self {
        Self {
            content_type: "application/json",
            body: serde_json::to_vec(payload).unwrap(),
        }
    }

    fn sse(body: impl Into<String>) -> Self {
        Self {
            content_type: "text/event-stream",
            body: body.into().into_bytes(),
        }
    }

    fn ndjson(body: impl Into<String>) -> Self {
        Self {
            content_type: "application/x-ndjson",
            body: body.into().into_bytes(),
        }
    }
}

struct MockHttpServer {
    base_url: String,
    requests: Arc<Mutex<Vec<RecordedHttpRequest>>>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for MockHttpServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl MockHttpServer {
    fn requests(&self) -> Vec<RecordedHttpRequest> {
        self.requests.lock().unwrap().clone()
    }
}

async fn spawn_mock_server(responses: Vec<MockHttpResponse>) -> MockHttpServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");
    let queue = Arc::new(Mutex::new(VecDeque::from(responses)));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let requests_ref = Arc::clone(&requests);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let queue = Arc::clone(&queue);
            let requests_ref = Arc::clone(&requests_ref);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let header_end = loop {
                    let n = match stream.read(&mut tmp).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos;
                    }
                };

                let header_text = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let mut lines = header_text.split("\r\n");
                let request_line = lines.next().unwrap_or("");
                let path = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_string();

                let mut content_length = 0usize;
                for line in lines {
                    if let Some((k, v)) = line.split_once(':')
                        && k.trim().eq_ignore_ascii_case("content-length")
                    {
                        content_length = v.trim().parse::<usize>().unwrap_or(0);
                    }
                }

                let body_start = header_end + 4;
                while buf.len() < body_start + content_length {
                    let n = match stream.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                }
                let body_end = (body_start + content_length).min(buf.len());
                let parsed_body: Value =
                    serde_json::from_slice(&buf[body_start..body_end]).unwrap_or(Value::Null);

                requests_ref.lock().unwrap().push(RecordedHttpRequest {
                    path,
                    body: parsed_body,
                });

                let resp = queue.lock().unwrap().pop_front().unwrap_or_else(|| {
                    MockHttpResponse::json(&json!({"error": "no mock response queued"}))
                });

                let raw_header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    resp.content_type,
                    resp.body.len()
                );
                let _ = stream.write_all(raw_header.as_bytes()).await;
                let _ = stream.write_all(&resp.body).await;
                let _ = stream.flush().await;
                let _ = stream.shutdown().await;
            });
        }
    });

    MockHttpServer {
        base_url,
        requests,
        handle,
    }
}

fn sample_request() -> ChatRequest {
    ChatRequest {
        messages: vec![Message::user("Return structured JSON")],
        tools: Vec::new(),
    }
}

fn sample_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "summary": { "type": "string" },
            "score": { "type": "integer" }
        },
        "required": ["summary", "score"],
        "additionalProperties": false
    })
}

fn openai_json_resp(content: &str) -> MockHttpResponse {
    MockHttpResponse::json(&json!({
        "id": "chatcmpl-1",
        "model": "gpt-4o-mini",
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": content },
            "finish_reason": "stop"
        }],
        "usage": { "prompt_tokens": 10, "completion_tokens": 8 }
    }))
}

fn openai_sse_resp(content: &str) -> MockHttpResponse {
    let chunk = json!({
        "id": "chatcmpl-2",
        "model": "gpt-4o-mini",
        "choices": [{
            "index": 0,
            "delta": { "content": content },
            "finish_reason": "stop"
        }]
    });
    let usage = json!({
        "id": "chatcmpl-2",
        "model": "gpt-4o-mini",
        "choices": [],
        "usage": { "prompt_tokens": 10, "completion_tokens": 8 }
    });
    MockHttpResponse::sse(format!("data: {chunk}\n\ndata: {usage}\n\ndata: [DONE]\n\n"))
}

fn ollama_json_resp(content: &str) -> MockHttpResponse {
    MockHttpResponse::json(&json!({
        "model": "qwen3:8b",
        "message": { "role": "assistant", "content": content },
        "done": true,
        "done_reason": "stop",
        "prompt_eval_count": 12,
        "eval_count": 6
    }))
}

fn ollama_ndjson_resp(content: &str) -> MockHttpResponse {
    let line = json!({
        "model": "qwen3:8b",
        "message": { "role": "assistant", "content": content },
        "done": true,
        "done_reason": "stop",
        "prompt_eval_count": 12,
        "eval_count": 6
    });
    MockHttpResponse::ndjson(format!("{line}\n"))
}

struct DummyWebTransport;

#[async_trait]
impl WebSessionTransport for DummyWebTransport {
    async fn send_prompt(
        &self,
        _provider: WebProviderKind,
        _request_id: &str,
        _prompt: &str,
        _is_new_chat: bool,
    ) -> llm_gateway::GatewayResult<mpsc::Receiver<WebStreamEvent>> {
        let (tx, rx) = mpsc::channel(8);
        tokio::spawn(async move {
            let _ = tx
                .send(WebStreamEvent::Delta(r#"{"summary":"ok","score":1}"#.into()))
                .await;
            let _ = tx.send(WebStreamEvent::Done).await;
        });
        Ok(rx)
    }

    async fn check_status(&self, provider: WebProviderKind) -> WebAccountInfo {
        WebAccountInfo {
            provider,
            status: WebProviderStatus::Connected,
            display_name: Some("user@example.com".into()),
            last_verified_at: Some(1_735_000_000),
        }
    }
}

#[test]
fn openai_payload_builder_preserves_legacy_when_none() {
    let msgs = vec![Message::user("hello")];
    let legacy = build_openai_payload("gpt-4o", &msgs, &[], Some(256), Some(0.2), false);
    let with_none =
        build_openai_payload_with_options("gpt-4o", &msgs, &[], Some(256), Some(0.2), false, None);
    assert_eq!(legacy, with_none);
    assert!(legacy.get("response_format").is_none());

    let schema = sample_schema();
    let rf = ResponseFormat::JsonSchema {
        name: "eval_result".to_string(),
        description: Some("Structured evaluation".to_string()),
        schema: schema.clone(),
        strict: Some(true),
    };
    let with_schema = build_openai_payload_with_options(
        "gpt-4o",
        &msgs,
        &[],
        Some(256),
        Some(0.2),
        true,
        Some(&rf),
    );
    assert_eq!(
        with_schema["response_format"],
        json!({
            "type": "json_schema",
            "json_schema": {
                "name": "eval_result",
                "description": "Structured evaluation",
                "schema": schema,
                "strict": true
            }
        })
    );
}

#[tokio::test]
async fn ollama_native_sends_format_for_non_stream_and_stream_and_omits_when_none() {
    let payload_str = r#"{"summary":"ok","score":9}"#;
    let server = spawn_mock_server(vec![
        ollama_json_resp(payload_str),
        ollama_ndjson_resp(payload_str),
        ollama_json_resp(payload_str),
        ollama_ndjson_resp(payload_str),
        ollama_json_resp(payload_str),
        ollama_ndjson_resp(payload_str),
    ])
    .await;

    let provider = LocalBridgeProvider::from_config(
        GatewayProviderConfig::new(
            "ollama-local",
            ProviderKind::Ollama,
            server.base_url.clone(),
            "qwen3:8b",
        ),
        RetryPolicy::default(),
    )
    .unwrap();

    let schema = sample_schema();
    let none_opts = GatewayRequestOptions::default();
    let json_opts = GatewayRequestOptions::default().with_json_object();
    let schema_opts = GatewayRequestOptions::default().with_json_schema("eval_result", schema.clone());

    provider
        .chat_normalized(sample_request(), &none_opts)
        .await
        .unwrap();
    provider
        .chat_stream_normalized(sample_request(), &none_opts, None)
        .await
        .unwrap();
    provider
        .chat_normalized(sample_request(), &json_opts)
        .await
        .unwrap();
    provider
        .chat_stream_normalized(sample_request(), &json_opts, None)
        .await
        .unwrap();
    provider
        .chat_normalized(sample_request(), &schema_opts)
        .await
        .unwrap();
    provider
        .chat_stream_normalized(sample_request(), &schema_opts, None)
        .await
        .unwrap();

    let reqs = server.requests();
    assert_eq!(reqs.len(), 6);
    for r in &reqs {
        assert_eq!(r.path, "/api/chat");
    }

    // Legacy None: omit "format" completely.
    assert!(reqs[0].body.get("format").is_none());
    assert!(reqs[1].body.get("format").is_none());

    // JsonObject: "format": "json".
    assert_eq!(reqs[2].body["format"], json!("json"));
    assert_eq!(reqs[3].body["format"], json!("json"));

    // JsonSchema: "format": <schema>.
    assert_eq!(reqs[4].body["format"], schema);
    assert_eq!(reqs[5].body["format"], schema);
}

#[tokio::test]
async fn openai_and_local_bridge_openai_compatible_emit_response_format() {
    let payload_str = r#"{"summary":"ok","score":10}"#;
    let server = spawn_mock_server(vec![
        // OpenAiGatewayProvider (3 non-stream + 3 stream)
        openai_json_resp(payload_str),
        openai_sse_resp(payload_str),
        openai_json_resp(payload_str),
        openai_sse_resp(payload_str),
        openai_json_resp(payload_str),
        openai_sse_resp(payload_str),
        // LocalBridgeProtocol::OpenAiCompatible (3 non-stream + 3 stream)
        openai_json_resp(payload_str),
        openai_sse_resp(payload_str),
        openai_json_resp(payload_str),
        openai_sse_resp(payload_str),
        openai_json_resp(payload_str),
        openai_sse_resp(payload_str),
    ])
    .await;

    let schema = sample_schema();
    let none_opts = GatewayRequestOptions::default();
    let json_opts = GatewayRequestOptions::default().with_json_object();
    let schema_opts = GatewayRequestOptions::default().with_json_schema_detailed(
        "eval_result",
        Some("Eval schema".to_string()),
        schema.clone(),
        Some(true),
    );

    let gw = LlmGateway::builder()
        .add_provider(GatewayProviderConfig::new(
            "openai-mock",
            ProviderKind::OpenAiCompatible,
            format!("{}/v1", server.base_url),
            "gpt-4o-mini",
        ))
        .primary_route("openai-mock")
        .build()
        .unwrap();

    let noop_cb: StreamEventCallback = Arc::new(|_| {});
    for opts in [&none_opts, &json_opts, &schema_opts] {
        gw.chat_gateway(sample_request(), opts.clone()).await.unwrap();
        gw.chat_stream_gateway(sample_request(), opts.clone(), Some(Arc::clone(&noop_cb)))
            .await
            .unwrap();
    }

    let bridge = LocalBridgeProvider::from_config(
        GatewayProviderConfig::new(
            "vllm-local",
            ProviderKind::LocalBridge,
            format!("{}/v1", server.base_url),
            "qwen2.5-coder",
        ),
        RetryPolicy::default(),
    )
    .unwrap()
    .with_protocol(LocalBridgeProtocol::OpenAiCompatible);

    for opts in [&none_opts, &json_opts, &schema_opts] {
        bridge.chat_normalized(sample_request(), opts).await.unwrap();
        bridge
            .chat_stream_normalized(sample_request(), opts, None)
            .await
            .unwrap();
    }

    let expected_schema_rf = json!({
        "type": "json_schema",
        "json_schema": {
            "name": "eval_result",
            "description": "Eval schema",
            "schema": schema,
            "strict": true
        }
    });

    let reqs = server.requests();
    assert_eq!(reqs.len(), 12);
    for r in &reqs {
        assert_eq!(r.path, "/v1/chat/completions");
    }

    for offset in [0usize, 6usize] {
        // Verify non-stream vs stream flags actually took effect.
        assert_eq!(reqs[offset].body["stream"], json!(false));
        assert_eq!(reqs[offset + 1].body["stream"], json!(true));
        assert_eq!(reqs[offset + 2].body["stream"], json!(false));
        assert_eq!(reqs[offset + 3].body["stream"], json!(true));
        assert_eq!(reqs[offset + 4].body["stream"], json!(false));
        assert_eq!(reqs[offset + 5].body["stream"], json!(true));
        // None -> omitted
        assert!(reqs[offset].body.get("response_format").is_none());
        assert!(reqs[offset + 1].body.get("response_format").is_none());
        // JsonObject
        assert_eq!(
            reqs[offset + 2].body["response_format"],
            json!({ "type": "json_object" })
        );
        assert_eq!(
            reqs[offset + 3].body["response_format"],
            json!({ "type": "json_object" })
        );
        // JsonSchema
        assert_eq!(reqs[offset + 4].body["response_format"], expected_schema_rf);
        assert_eq!(reqs[offset + 5].body["response_format"], expected_schema_rf);
    }
}

#[tokio::test]
async fn wrapped_bridge_and_web_account_and_anthropic_gemini_ignore_response_format_safely() {
    let schema = sample_schema();
    let opts = GatewayRequestOptions::default().with_json_schema_detailed(
        "status",
        None,
        schema,
        Some(true),
    );

    // 1. WrappedProvider safe no-op
    let scripted = Arc::new(ScriptedProvider::new(vec![
        ChatResponse {
            content: "ok".into(),
            tool_calls: Vec::new(),
            usage: TokenUsage {
                prompt_tokens: 1,
                completion_tokens: 1,
            },
        },
        ChatResponse {
            content: "ok-stream".into(),
            tool_calls: Vec::new(),
            usage: TokenUsage {
                prompt_tokens: 1,
                completion_tokens: 1,
            },
        },
    ]));
    let wrapped = LocalBridgeProvider::from_wrapped("wrapped-test", scripted);
    let r1 = wrapped.chat_normalized(sample_request(), &opts).await.unwrap();
    let r2 = wrapped
        .chat_stream_normalized(sample_request(), &opts, None)
        .await
        .unwrap();
    assert_eq!(r1.content, "ok");
    assert_eq!(r2.content, "ok-stream");

    // 2. WebAccountProvider ($0) safe no-op
    let gw_web = LlmGateway::builder()
        .add_web_provider(WebProviderKind::GeminiWeb, Arc::new(DummyWebTransport))
        .primary_route(WEB_GEMINI_MODEL_ALIAS)
        .build()
        .unwrap();
    let web_resp = gw_web.chat_gateway(sample_request(), opts.clone()).await.unwrap();
    assert_eq!(web_resp.cost_usd, 0.0);
    assert_eq!(web_resp.response.content, r#"{"summary":"ok","score":1}"#);
    let web_noop_cb: StreamEventCallback = Arc::new(|_| {});
    let web_stream = gw_web
        .chat_stream_gateway(sample_request(), opts.clone(), Some(web_noop_cb))
        .await
        .unwrap();
    assert_eq!(web_stream.cost_usd, 0.0);
    assert_eq!(web_stream.response.content, r#"{"summary":"ok","score":1}"#);

    // 3. Anthropic & Gemini safe no-op (no response_format / format injected)
    let server = spawn_mock_server(vec![
        MockHttpResponse::json(&json!({
            "id": "msg_1",
            "model": "claude-3-5-sonnet-20241022",
            "content": [{ "type": "text", "text": "ok" }],
            "stop_reason": "end_turn",
            "usage": { "input_tokens": 5, "output_tokens": 2 }
        })),
        MockHttpResponse::json(&json!({
            "candidates": [{
                "content": { "parts": [{ "text": "ok" }] },
                "finishReason": "STOP"
            }],
            "usageMetadata": { "promptTokenCount": 5, "candidatesTokenCount": 2 }
        })),
    ])
    .await;

    let mut ant_cfg = GatewayProviderConfig::new(
        "anthropic-mock",
        ProviderKind::Anthropic,
        server.base_url.clone(),
        "claude-3-5-sonnet-20241022",
    );
    ant_cfg.api_key = Some("sk-ant-test".into());
    let mut gem_cfg = GatewayProviderConfig::new(
        "gemini-mock",
        ProviderKind::Gemini,
        server.base_url.clone(),
        "gemini-2.0-flash",
    );
    gem_cfg.api_key = Some("test-key".into());

    let gw = LlmGateway::builder()
        .add_provider(ant_cfg)
        .add_provider(gem_cfg)
        .build()
        .unwrap();

    let mut ant_opts = opts.clone();
    ant_opts.provider_id = Some("anthropic-mock".into());
    let mut gem_opts = opts;
    gem_opts.provider_id = Some("gemini-mock".into());

    let ant_resp = gw.chat_gateway(sample_request(), ant_opts).await.unwrap();
    let gem_resp = gw.chat_gateway(sample_request(), gem_opts).await.unwrap();
    assert_eq!(ant_resp.response.content, "ok");
    assert_eq!(gem_resp.response.content, "ok");

    let reqs = server.requests();
    assert_eq!(reqs.len(), 2);
    assert!(reqs[0].body.get("response_format").is_none());
    assert!(reqs[0].body.get("format").is_none());
    assert!(reqs[1].body.get("response_format").is_none());
    assert!(reqs[1].body.get("format").is_none());
}
