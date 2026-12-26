use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use agent_llm::{ChatRequest, LlmError, LlmProvider, ScriptedProvider, StreamChunkCallback};
use agent_types::{Message, ToolCall, ToolSpec};
use llm_gateway::{
    FallbackPolicy, GatewayError, GatewayProviderConfig, GatewayRequestOptions, LlmGateway,
    LocalBridgeProtocol, LocalBridgeProvider, PricingCatalog, ProviderKind, RetryPolicy,
    StreamEvent, StreamEventCallback,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Debug, Clone)]
struct RecordedHttpRequest {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: String,
}

#[derive(Debug, Clone)]
struct MockHttpResponse {
    status_line: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl MockHttpResponse {
    fn json(status: u16, reason: &str, payload: &Value) -> Self {
        Self {
            status_line: format!("HTTP/1.1 {status} {reason}"),
            headers: vec![("Content-Type".to_string(), "application/json".to_string())],
            body: serde_json::to_vec(payload).unwrap(),
        }
    }

    fn json_with_headers(
        status: u16,
        reason: &str,
        extra_headers: Vec<(&str, &str)>,
        payload: &Value,
    ) -> Self {
        let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
        for (k, v) in extra_headers {
            headers.push((k.to_string(), v.to_string()));
        }
        Self {
            status_line: format!("HTTP/1.1 {status} {reason}"),
            headers,
            body: serde_json::to_vec(payload).unwrap(),
        }
    }

    fn sse(body: impl Into<String>) -> Self {
        Self {
            status_line: "HTTP/1.1 200 OK".to_string(),
            headers: vec![("Content-Type".to_string(), "text/event-stream".to_string())],
            body: body.into().into_bytes(),
        }
    }

    fn ndjson(body: impl Into<String>) -> Self {
        Self {
            status_line: "HTTP/1.1 200 OK".to_string(),
            headers: vec![("Content-Type".to_string(), "application/x-ndjson".to_string())],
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
                let mut req_parts = request_line.split_whitespace();
                let method = req_parts.next().unwrap_or("").to_string();
                let path = req_parts.next().unwrap_or("").to_string();

                let mut headers = BTreeMap::new();
                let mut content_length = 0usize;
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        let key = k.trim().to_ascii_lowercase();
                        let val = v.trim().to_string();
                        if key == "content-length" {
                            content_length = val.parse::<usize>().unwrap_or(0);
                        }
                        headers.insert(key, val);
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
                let body = String::from_utf8_lossy(&buf[body_start..body_end]).to_string();

                requests_ref.lock().unwrap().push(RecordedHttpRequest {
                    method,
                    path,
                    headers,
                    body,
                });

                let resp = queue.lock().unwrap().pop_front().unwrap_or_else(|| {
                    MockHttpResponse::json(
                        500,
                        "Internal Server Error",
                        &json!({"error": "no mock response queued"}),
                    )
                });

                let mut raw = format!(
                    "{}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    resp.status_line,
                    resp.body.len()
                );
                for (k, v) in resp.headers {
                    raw.push_str(&format!("{k}: {v}\r\n"));
                }
                raw.push_str("\r\n");
                let _ = stream.write_all(raw.as_bytes()).await;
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

fn sample_tools() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "read_file".to_string(),
        description: "Read a file from disk".to_string(),
        input_schema: json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "title": "ReadFile",
            "type": "object",
            "additionalProperties": false,
            "required": ["path"],
            "properties": {
                "path": { "type": "string", "examples": ["README.md"] }
            }
        }),
    }]
}

#[tokio::test]
async fn openai_non_stream_and_incremental_sse_streaming() {
    let non_stream_resp = MockHttpResponse::json(
        200,
        "OK",
        &json!({
            "model": "gpt-4o-mini",
            "choices": [{
                "message": {
                    "content": "Checking README.",
                    "tool_calls": [{
                        "id": "call_oai_1",
                        "type": "function",
                        "function": {
                            "name": "read_file",
                            "arguments": "{\"path\":\"README.md\"}"
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {
                "prompt_tokens": 120,
                "completion_tokens": 30
            }
        }),
    );

    let sse_payload = concat!(
        "data: {\"model\":\"gpt-4o-mini\",\"choices\":[{\"delta\":{\"content\":\"Open\"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"ing \"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_oai_2\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"Cargo.toml\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":80,\"completion_tokens\":20}}\n\n",
        "data: [DONE]\n\n"
    );
    let stream_resp = MockHttpResponse::sse(sse_payload);

    let server = spawn_mock_server(vec![non_stream_resp, stream_resp]).await;

    let mut cfg = GatewayProviderConfig::new(
        "oai",
        ProviderKind::OpenAiCompatible,
        &server.base_url,
        "gpt-4o-mini",
    );
    cfg.api_key = Some("sk-test-openai".to_string());

    let gateway = LlmGateway::builder().add_provider(cfg).build().unwrap();

    // 1) Non-streaming tool call
    let req = ChatRequest {
        messages: vec![Message::user("Read README.md")],
        tools: sample_tools(),
    };
    let resp = gateway
        .chat_gateway(req, GatewayRequestOptions::default())
        .await
        .unwrap();
    assert_eq!(resp.response.content, "Checking README.");
    assert_eq!(resp.response.tool_calls.len(), 1);
    assert_eq!(resp.response.tool_calls[0].id.as_deref(), Some("call_oai_1"));
    assert_eq!(resp.response.tool_calls[0].name, "read_file");
    assert_eq!(resp.response.tool_calls[0].arguments["path"], "README.md");
    assert_eq!(resp.usage.prompt_tokens, 120);
    assert_eq!(resp.usage.completion_tokens, 30);

    // 2) Streaming SSE with split tool_call chunks + usage
    let events = Arc::new(Mutex::new(Vec::new()));
    let events_ref = Arc::clone(&events);
    let cb: StreamEventCallback = Arc::new(move |ev| {
        events_ref.lock().unwrap().push(ev);
    });
    let stream_req = ChatRequest {
        messages: vec![Message::user("Read Cargo.toml")],
        tools: sample_tools(),
    };
    let stream_res = gateway
        .chat_stream_gateway(stream_req, GatewayRequestOptions::default(), Some(cb))
        .await
        .unwrap();
    assert_eq!(stream_res.response.content, "Opening ");
    assert_eq!(stream_res.response.tool_calls.len(), 1);
    assert_eq!(
        stream_res.response.tool_calls[0].id.as_deref(),
        Some("call_oai_2")
    );
    assert_eq!(
        stream_res.response.tool_calls[0].arguments["path"],
        "Cargo.toml"
    );
    assert_eq!(stream_res.usage.prompt_tokens, 80);
    assert_eq!(stream_res.usage.completion_tokens, 20);

    let recorded_events = events.lock().unwrap();
    assert!(
        recorded_events
            .iter()
            .any(|e| matches!(e, StreamEvent::TextDelta(t) if t == "Open"))
    );
    assert!(recorded_events.iter().any(|e| matches!(
        e,
        StreamEvent::ToolCallDelta {
            index: 0,
            id: Some(id),
            name: Some(name),
            ..
        } if id == "call_oai_2" && name == "read_file"
    )));
    assert!(
        recorded_events
            .iter()
            .any(|e| matches!(e, StreamEvent::Usage(u) if u.prompt_tokens == 80))
    );
    assert!(
        recorded_events
            .iter()
            .any(|e| matches!(e, StreamEvent::Done { .. }))
    );

    let reqs = server.requests.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(reqs[0].path, "/v1/chat/completions");
    assert_eq!(
        reqs[0].headers.get("authorization").map(String::as_str),
        Some("Bearer sk-test-openai")
    );
    let stream_body: Value = serde_json::from_str(&reqs[1].body).unwrap();
    assert_eq!(stream_body["stream"], true);
    assert_eq!(stream_body["stream_options"]["include_usage"], true);
}

#[tokio::test]
async fn anthropic_headers_tool_use_and_sse_streaming() {
    let non_stream = MockHttpResponse::json(
        200,
        "OK",
        &json!({
            "id": "msg_1",
            "model": "claude-sonnet-4",
            "stop_reason": "tool_use",
            "content": [
                { "type": "text", "text": "Inspecting file." },
                {
                    "type": "tool_use",
                    "id": "toolu_ant_1",
                    "name": "read_file",
                    "input": { "path": "src/lib.rs" }
                }
            ],
            "usage": {
                "input_tokens": 150,
                "output_tokens": 45,
                "cache_read_input_tokens": 30,
                "cache_creation_input_tokens": 10
            }
        }),
    );

    let sse = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-sonnet-4\",\"usage\":{\"input_tokens\":60,\"cache_read_input_tokens\":15,\"output_tokens\":0}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Working\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_ant_2\",\"name\":\"read_file\",\"input\":{}}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"main.rs\\\"}\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":18}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    );

    let server = spawn_mock_server(vec![non_stream, MockHttpResponse::sse(sse)]).await;

    let mut cfg = GatewayProviderConfig::new(
        "ant",
        ProviderKind::Anthropic,
        &server.base_url,
        "claude-sonnet-4",
    );
    cfg.api_key = Some("sk-ant-secret".to_string());
    cfg.extra_headers
        .insert("x-custom-trace".to_string(), "trace-42".to_string());

    let gateway = LlmGateway::builder().add_provider(cfg).build().unwrap();

    // Non-streaming
    let req = ChatRequest {
        messages: vec![
            Message::system("System prompt"),
            Message::user("Read src/lib.rs"),
        ],
        tools: sample_tools(),
    };
    let resp = gateway
        .chat_gateway(req, GatewayRequestOptions::default())
        .await
        .unwrap();
    assert_eq!(resp.response.content, "Inspecting file.");
    assert_eq!(resp.response.tool_calls.len(), 1);
    assert_eq!(resp.response.tool_calls[0].id.as_deref(), Some("toolu_ant_1"));
    assert_eq!(resp.response.tool_calls[0].arguments["path"], "src/lib.rs");
    assert_eq!(resp.usage.cache_read_tokens, 30);
    assert_eq!(resp.usage.cache_write_tokens, 10);

    // Streaming
    let events = Arc::new(Mutex::new(Vec::new()));
    let events_ref = Arc::clone(&events);
    let cb: StreamEventCallback = Arc::new(move |ev| {
        events_ref.lock().unwrap().push(ev);
    });
    let stream_res = gateway
        .chat_stream_gateway(
            ChatRequest {
                messages: vec![Message::user("Read main.rs")],
                tools: sample_tools(),
            },
            GatewayRequestOptions::default(),
            Some(cb),
        )
        .await
        .unwrap();
    assert_eq!(stream_res.response.content, "Working");
    assert_eq!(stream_res.response.tool_calls.len(), 1);
    assert_eq!(
        stream_res.response.tool_calls[0].id.as_deref(),
        Some("toolu_ant_2")
    );
    assert_eq!(
        stream_res.response.tool_calls[0].arguments["path"],
        "main.rs"
    );
    assert_eq!(stream_res.usage.prompt_tokens, 60);
    assert_eq!(stream_res.usage.completion_tokens, 18);
    assert_eq!(stream_res.usage.cache_read_tokens, 15);

    let reqs = server.requests.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].path, "/v1/messages");
    assert_eq!(
        reqs[0].headers.get("x-api-key").map(String::as_str),
        Some("sk-ant-secret")
    );
    assert_eq!(
        reqs[0].headers.get("anthropic-version").map(String::as_str),
        Some("2023-06-01")
    );
    assert_eq!(
        reqs[0].headers.get("x-custom-trace").map(String::as_str),
        Some("trace-42")
    );
    let body0: Value = serde_json::from_str(&reqs[0].body).unwrap();
    let sys_text = body0["system"][0]["text"].as_str().unwrap_or("");
    assert!(
        sys_text.starts_with("System prompt"),
        "static system prompt prefix must be preserved: {sys_text}"
    );
    assert!(
        sys_text.contains("ant") && sys_text.contains("claude-sonnet-4"),
        "runtime model identity must be appended: {sys_text}"
    );
    assert_eq!(body0["system"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(body0["max_tokens"], 16_384);
}

#[tokio::test]
async fn gemini_headers_function_call_usage_and_sse_streaming() {
    let non_stream = MockHttpResponse::json(
        200,
        "OK",
        &json!({
            "modelVersion": "gemini-2.5-flash",
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [
                        { "text": "Looking up." },
                        { "functionCall": { "name": "read_file", "args": { "path": "notes.md" } } }
                    ]
                },
                "finishReason": "STOP"
            }],
            "usageMetadata": {
                "promptTokenCount": 95,
                "candidatesTokenCount": 24
            }
        }),
    );

    let sse = concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hello \"}]}}],\"usageMetadata\":{\"promptTokenCount\":40,\"candidatesTokenCount\":3}}\n\n",
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Gemini\"},{\"functionCall\":{\"name\":\"read_file\",\"args\":{\"path\":\"Cargo.toml\"}}}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":40,\"candidatesTokenCount\":12}}\n\n"
    );

    let server = spawn_mock_server(vec![non_stream, MockHttpResponse::sse(sse)]).await;

    let mut cfg = GatewayProviderConfig::new(
        "gem",
        ProviderKind::Gemini,
        &server.base_url,
        "gemini-2.5-flash",
    );
    cfg.api_key = Some("AIza-test-gemini-key".to_string());

    let gateway = LlmGateway::builder().add_provider(cfg).build().unwrap();

    // Non-stream
    let resp = gateway
        .chat_gateway(
            ChatRequest {
                messages: vec![Message::user("Read notes.md")],
                tools: sample_tools(),
            },
            GatewayRequestOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(resp.response.content, "Looking up.");
    assert_eq!(resp.response.tool_calls.len(), 1);
    assert_eq!(resp.response.tool_calls[0].id.as_deref(), Some("gemini_tc_0"));
    assert_eq!(resp.response.tool_calls[0].name, "read_file");
    assert_eq!(resp.response.tool_calls[0].arguments["path"], "notes.md");
    assert_eq!(resp.usage.prompt_tokens, 95);
    assert_eq!(resp.usage.completion_tokens, 24);

    // Stream
    let events = Arc::new(Mutex::new(Vec::new()));
    let events_ref = Arc::clone(&events);
    let cb: StreamEventCallback = Arc::new(move |ev| {
        events_ref.lock().unwrap().push(ev);
    });
    let stream_res = gateway
        .chat_stream_gateway(
            ChatRequest {
                messages: vec![Message::user("Read Cargo.toml")],
                tools: sample_tools(),
            },
            GatewayRequestOptions::default(),
            Some(cb),
        )
        .await
        .unwrap();
    assert_eq!(stream_res.response.content, "Hello Gemini");
    assert_eq!(stream_res.response.tool_calls.len(), 1);
    assert_eq!(
        stream_res.response.tool_calls[0].id.as_deref(),
        Some("gemini_tc_0")
    );
    assert_eq!(
        stream_res.response.tool_calls[0].arguments["path"],
        "Cargo.toml"
    );
    assert_eq!(stream_res.usage.prompt_tokens, 40);
    assert_eq!(stream_res.usage.completion_tokens, 12);

    let reqs = server.requests.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(
        reqs[0].path,
        "/v1beta/models/gemini-2.5-flash:generateContent"
    );
    assert_eq!(
        reqs[1].path,
        "/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
    );
    for r in reqs.iter() {
        assert!(!r.path.contains("key="));
        assert_eq!(
            r.headers.get("x-goog-api-key").map(String::as_str),
            Some("AIza-test-gemini-key")
        );
    }
    let body0: Value = serde_json::from_str(&reqs[0].body).unwrap();
    let decl_params = &body0["tools"][0]["functionDeclarations"][0]["parameters"];
    assert!(decl_params.get("additionalProperties").is_none());
    assert!(decl_params.get("$schema").is_none());
    assert!(decl_params.get("title").is_none());
}

#[tokio::test]
async fn local_bridge_ollama_ndjson_openai_compat_and_wrapped_scripted() {
    // 1) Ollama NDJSON stream on localhost (no API key required)
    let ndjson_body = concat!(
        "{\"model\":\"qwen2.5:7b\",\"message\":{\"role\":\"assistant\",\"content\":\"Local \"},\"done\":false}\n",
        "{\"model\":\"qwen2.5:7b\",\"message\":{\"role\":\"assistant\",\"content\":\"reply\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":21,\"eval_count\":7}\n"
    );
    let ollama_server = spawn_mock_server(vec![MockHttpResponse::ndjson(ndjson_body)]).await;
    let ollama_cfg = GatewayProviderConfig::new(
        "local-ollama",
        ProviderKind::LocalBridge,
        &ollama_server.base_url,
        "qwen2.5:7b",
    );
    let ollama_gateway = LlmGateway::builder()
        .add_provider(ollama_cfg)
        .build()
        .unwrap();

    let events = Arc::new(Mutex::new(Vec::new()));
    let events_ref = Arc::clone(&events);
    let cb: StreamEventCallback = Arc::new(move |ev| {
        events_ref.lock().unwrap().push(ev);
    });
    let ollama_res = ollama_gateway
        .chat_stream_gateway(
            ChatRequest {
                messages: vec![Message::user("hi")],
                tools: vec![],
            },
            GatewayRequestOptions::default(),
            Some(cb),
        )
        .await
        .unwrap();
    assert_eq!(ollama_res.response.content, "Local reply");
    assert_eq!(ollama_res.usage.prompt_tokens, 21);
    assert_eq!(ollama_res.usage.completion_tokens, 7);
    assert_eq!(ollama_res.cost_usd, 0.0);
    assert_eq!(ollama_server.requests.lock().unwrap()[0].path, "/api/chat");

    // 2) OpenAI-compatible local bridge
    let oai_compat_resp = MockHttpResponse::json(
        200,
        "OK",
        &json!({
            "model": "llama-3.3-70b",
            "choices": [{
                "message": { "content": "From vLLM" },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 10, "completion_tokens": 5 }
        }),
    );
    let oai_server = spawn_mock_server(vec![oai_compat_resp]).await;
    let oai_cfg = GatewayProviderConfig::new(
        "local-vllm",
        ProviderKind::LocalBridge,
        format!("{}/v1", oai_server.base_url),
        "llama-3.3-70b",
    );
    let bridge = LocalBridgeProvider::from_config(oai_cfg, RetryPolicy::default())
        .unwrap()
        .with_protocol(LocalBridgeProtocol::OpenAiCompatible);
    let compat_gw = LlmGateway::builder()
        .add_backend(Arc::new(bridge), None)
        .build()
        .unwrap();
    let compat_res = compat_gw
        .chat_gateway(
            ChatRequest {
                messages: vec![Message::user("ping")],
                tools: vec![],
            },
            GatewayRequestOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(compat_res.response.content, "From vLLM");
    assert_eq!(
        oai_server.requests.lock().unwrap()[0].path,
        "/v1/chat/completions"
    );

    // 3) Wrapped ScriptedProvider
    let scripted = Arc::new(ScriptedProvider::new(vec![agent_llm::ChatResponse {
        content: "Scripted response".to_string(),
        tool_calls: vec![ToolCall {
            id: Some("sc_1".to_string()),
            name: "echo".to_string(),
            arguments: json!({"msg": "ok"}),
        }],
        usage: agent_llm::TokenUsage {
            prompt_tokens: 15,
            completion_tokens: 9,
        },
    }]));
    let wrapped = Arc::new(LocalBridgeProvider::from_wrapped("wrapped-script", scripted));
    let wrapped_gw = LlmGateway::builder()
        .add_backend(wrapped, None)
        .build()
        .unwrap();
    let wrapped_res = wrapped_gw
        .chat_gateway(
            ChatRequest {
                messages: vec![Message::user("test")],
                tools: vec![],
            },
            GatewayRequestOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(wrapped_res.response.content, "Scripted response");
    assert_eq!(wrapped_res.response.tool_calls.len(), 1);
    assert_eq!(wrapped_res.usage.prompt_tokens, 15);
    assert_eq!(wrapped_res.usage.completion_tokens, 9);
}

#[tokio::test]
async fn retries_transient_429_with_retry_after_and_503_then_succeeds() {
    let r429 = MockHttpResponse::json_with_headers(
        429,
        "Too Many Requests",
        vec![("Retry-After", "1")],
        &json!({"error": "rate_limited"}),
    );
    let r503 = MockHttpResponse::json(
        503,
        "Service Unavailable",
        &json!({"error": "overloaded"}),
    );
    let r200 = MockHttpResponse::json(
        200,
        "OK",
        &json!({
            "model": "gpt-4o",
            "choices": [{
                "message": { "content": "Recovered after retries" },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 50, "completion_tokens": 12 }
        }),
    );

    let server = spawn_mock_server(vec![r429, r503, r200]).await;
    let mut cfg = GatewayProviderConfig::new(
        "oai-retry",
        ProviderKind::OpenAiCompatible,
        &server.base_url,
        "gpt-4o",
    );
    cfg.api_key = Some("sk-retry".to_string());

    let gateway = LlmGateway::builder()
        .add_provider(cfg)
        .retry_policy(RetryPolicy {
            max_retries: 2,
            base_delay_ms: 10,
            max_delay_ms: 80,
        })
        .build()
        .unwrap();

    let res = gateway
        .chat_gateway(
            ChatRequest {
                messages: vec![Message::user("retry please")],
                tools: vec![],
            },
            GatewayRequestOptions::default(),
        )
        .await
        .unwrap();

    assert_eq!(res.response.content, "Recovered after retries");
    assert_eq!(res.attempts, 1);
    assert!(!res.fallback_used);
    assert_eq!(server.requests.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn cross_provider_fallback_ledger_cost_and_llm_provider_trait() {
    let anthropic_503_1 = MockHttpResponse::json(
        503,
        "Service Unavailable",
        &json!({"error": {"type": "overloaded_error", "message": "busy"}}),
    );
    let anthropic_503_2 = MockHttpResponse::json(
        503,
        "Service Unavailable",
        &json!({"error": {"type": "overloaded_error", "message": "still busy"}}),
    );
    let anthropic_server = spawn_mock_server(vec![anthropic_503_1, anthropic_503_2]).await;

    let openai_200_1 = MockHttpResponse::json(
        200,
        "OK",
        &json!({
            "model": "gpt-4o",
            "choices": [{
                "message": { "content": "Served by OpenAI fallback" },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 1000, "completion_tokens": 500 }
        }),
    );
    let openai_200_2 = MockHttpResponse::json(
        200,
        "OK",
        &json!({
            "model": "gpt-4o",
            "choices": [{
                "message": { "content": "Second fallback via LlmProvider" },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 200, "completion_tokens": 100 }
        }),
    );
    let openai_server = spawn_mock_server(vec![openai_200_1, openai_200_2]).await;

    let mut ant_cfg = GatewayProviderConfig::new(
        "anthropic-primary",
        ProviderKind::Anthropic,
        &anthropic_server.base_url,
        "claude-sonnet-4",
    );
    ant_cfg.api_key = Some("sk-ant".to_string());

    let mut oai_cfg = GatewayProviderConfig::new(
        "openai-fallback",
        ProviderKind::OpenAiCompatible,
        &openai_server.base_url,
        "gpt-4o",
    );
    oai_cfg.api_key = Some("sk-oai".to_string());

    let gateway = LlmGateway::builder()
        .add_providers([ant_cfg, oai_cfg])
        .primary_route("anthropic-primary")
        .fallback_routes(vec!["openai-fallback".to_string()])
        .retry_policy(RetryPolicy {
            max_retries: 0,
            base_delay_ms: 10,
            max_delay_ms: 50,
        })
        .fallback_policy(FallbackPolicy::default())
        .pricing_catalog(PricingCatalog::default())
        .build()
        .unwrap();

    // 1) Gateway call triggering Anthropic 503 -> OpenAI 200
    let res = gateway
        .chat_gateway(
            ChatRequest {
                messages: vec![Message::user("hello fallback")],
                tools: vec![],
            },
            GatewayRequestOptions::default(),
        )
        .await
        .unwrap();
    assert!(res.fallback_used);
    assert_eq!(res.attempts, 2);
    assert_eq!(res.provider_id, "openai-fallback");
    assert_eq!(res.provider_kind, ProviderKind::OpenAiCompatible);
    assert_eq!(res.response.content, "Served by OpenAI fallback");
    // gpt-4o: 1000 * $2.50/1M + 500 * $10.00/1M = $0.0025 + $0.0050 = $0.0075
    assert!((res.cost_usd - 0.0075).abs() < 1e-9);

    let snap = gateway.ledger().snapshot();
    assert_eq!(snap.total_calls, 2);
    assert_eq!(snap.successful_calls, 1);
    assert_eq!(snap.failed_calls, 1);
    assert_eq!(snap.fallback_calls, 1);
    assert_eq!(snap.total_prompt_tokens, 1000);
    assert_eq!(snap.total_completion_tokens, 500);
    assert!((snap.total_cost_usd - 0.0075).abs() < 1e-9);

    // 2) Verify agent_llm::LlmProvider trait compatibility (primary 503 -> OpenAI fallback)
    let provider: Arc<dyn LlmProvider> = Arc::new(gateway);
    assert_eq!(provider.model_name(), "claude-sonnet-4");

    let chunks = Arc::new(Mutex::new(Vec::new()));
    let chunks_ref = Arc::clone(&chunks);
    let chunk_cb: StreamChunkCallback = Arc::new(move |s: &str| {
        chunks_ref.lock().unwrap().push(s.to_string());
    });
    let llm_resp = provider
        .chat_stream(
            ChatRequest {
                messages: vec![Message::user("via trait")],
                tools: vec![],
            },
            Some(chunk_cb),
        )
        .await
        .unwrap();
    assert_eq!(llm_resp.content, "Second fallback via LlmProvider");
    assert_eq!(llm_resp.usage.prompt_tokens, 200);
    assert_eq!(llm_resp.usage.completion_tokens, 100);
    assert!(!chunks.lock().unwrap().is_empty());
}

#[tokio::test]
async fn fast_fails_on_non_retryable_400_bad_request() {
    let bad_req = MockHttpResponse::json(
        400,
        "Bad Request",
        &json!({"error": {"message": "invalid schema"}}),
    );
    let primary_server = spawn_mock_server(vec![bad_req]).await;
    let fallback_server = spawn_mock_server(vec![MockHttpResponse::json(
        200,
        "OK",
        &json!({
            "model": "gpt-4o",
            "choices": [{ "message": { "content": "should not be reached" } }]
        }),
    )])
    .await;

    let mut primary_cfg = GatewayProviderConfig::new(
        "primary-400",
        ProviderKind::Anthropic,
        &primary_server.base_url,
        "claude-sonnet-4",
    );
    primary_cfg.api_key = Some("sk-ant".to_string());

    let mut fallback_cfg = GatewayProviderConfig::new(
        "fallback-oai",
        ProviderKind::OpenAiCompatible,
        &fallback_server.base_url,
        "gpt-4o",
    );
    fallback_cfg.api_key = Some("sk-oai".to_string());

    let gateway = LlmGateway::builder()
        .add_providers([primary_cfg, fallback_cfg])
        .primary_route("primary-400")
        .fallback_routes(vec!["fallback-oai".to_string()])
        .retry_policy(RetryPolicy {
            max_retries: 2,
            base_delay_ms: 10,
            max_delay_ms: 50,
        })
        .build()
        .unwrap();

    let err = gateway
        .chat_gateway(
            ChatRequest {
                messages: vec![Message::user("bad payload")],
                tools: vec![],
            },
            GatewayRequestOptions::default(),
        )
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        GatewayError::Api {
            status: 400,
            ..
        }
    ));
    let llm_err: LlmError = err.into();
    assert!(matches!(llm_err, LlmError::Api { status: 400, .. }));

    // Primary was called exactly once (no retries) and fallback was never called.
    assert_eq!(primary_server.requests.lock().unwrap().len(), 1);
    assert_eq!(fallback_server.requests.lock().unwrap().len(), 0);
}

#[tokio::test]
async fn reasoning_ollama_empty_thinking_falls_back_and_uses_32768_num_predict() {
    let empty_primary_ndjson = concat!(
        "{\"model\":\"deepseek-v4.1-flash\",\"message\":{\"role\":\"assistant\",\"content\":\"\",\"thinking\":\"Thinking deeply without emitting final text...\"},\"done\":false}\n",
        "{\"model\":\"deepseek-v4.1-flash\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"length\",\"prompt_eval_count\":500,\"eval_count\":32768}\n"
    );
    let fallback_ndjson = concat!(
        "{\"model\":\"gpt-oss:120b\",\"message\":{\"role\":\"assistant\",\"content\":\"Xuan ve hoa no\"},\"done\":false}\n",
        "{\"model\":\"gpt-oss:120b\",\"message\":{\"role\":\"assistant\",\"content\":\" khap noi\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":500,\"eval_count\":12}\n"
    );

    let primary_server = spawn_mock_server(vec![MockHttpResponse::ndjson(empty_primary_ndjson)]).await;
    let fallback_server = spawn_mock_server(vec![MockHttpResponse::ndjson(fallback_ndjson)]).await;

    let primary_cfg = GatewayProviderConfig::new(
        "ollama-primary",
        ProviderKind::Ollama,
        &primary_server.base_url,
        "deepseek-v4.1-flash",
    );
    let fallback_cfg = GatewayProviderConfig::new(
        "ollama-fallback",
        ProviderKind::Ollama,
        &fallback_server.base_url,
        "gpt-oss:120b",
    );

    let gateway = LlmGateway::builder()
        .add_providers([primary_cfg, fallback_cfg])
        .primary_route("ollama-primary")
        .fallback_routes(vec!["ollama-fallback".to_string()])
        .build()
        .unwrap();

    assert_eq!(gateway.max_output_tokens(), Some(32_768));

    let chunks = Arc::new(Mutex::new(Vec::<String>::new()));
    let chunks_ref = Arc::clone(&chunks);
    let on_chunk: StreamChunkCallback = Arc::new(move |delta: &str| {
        chunks_ref.lock().unwrap().push(delta.to_string());
    });

    let resp = gateway
        .chat_stream(
            ChatRequest {
                messages: vec![Message::user("soan bai tho chuc tet")],
                tools: Vec::new(),
            },
            Some(on_chunk),
        )
        .await
        .unwrap();

    assert_eq!(resp.content, "Xuan ve hoa no khap noi");
    assert_eq!(chunks.lock().unwrap().concat(), "Xuan ve hoa no khap noi");

    let primary_reqs = primary_server.requests.lock().unwrap();
    let fallback_reqs = fallback_server.requests.lock().unwrap();
    assert_eq!(primary_reqs.len(), 1);
    assert_eq!(fallback_reqs.len(), 1);

    let primary_body: Value = serde_json::from_str(&primary_reqs[0].body).unwrap();
    let fallback_body: Value = serde_json::from_str(&fallback_reqs[0].body).unwrap();
    assert_eq!(primary_body["options"]["num_predict"], 32_768);
    assert_eq!(fallback_body["options"]["num_predict"], 32_768);
}
