use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use agent_llm::{ChatRequest, LlmProvider};
use agent_types::{Message, ToolSpec};
use async_trait::async_trait;
use llm_gateway::{
    GatewayError, GatewayProviderConfig, GatewayRequestOptions, LlmGateway, ProviderKind,
    StreamEvent, StreamEventCallback, WEB_CHATGPT_MODEL_ALIAS, WEB_CLAUDE_MODEL_ALIAS,
    WEB_GEMINI_MODEL_ALIAS, WEB_SUBSCRIPTION_COST_LABEL, WebAccountInfo, WebProviderKind,
    WebProviderStatus, WebSessionTransport, WebStreamEvent,
};
use serde_json::json;
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
struct RecordedCall {
    provider: WebProviderKind,
    prompt: String,
    is_new_chat: bool,
}

struct MockWebSessionTransport {
    scripted: Mutex<VecDeque<Vec<WebStreamEvent>>>,
    calls: Mutex<Vec<RecordedCall>>,
}

impl MockWebSessionTransport {
    fn new(scripted: Vec<Vec<WebStreamEvent>>) -> Self {
        Self {
            scripted: Mutex::new(scripted.into()),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<RecordedCall> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl WebSessionTransport for MockWebSessionTransport {
    async fn send_prompt(
        &self,
        provider: WebProviderKind,
        _request_id: &str,
        prompt: &str,
        is_new_chat: bool,
    ) -> llm_gateway::GatewayResult<mpsc::Receiver<WebStreamEvent>> {
        self.calls.lock().unwrap().push(RecordedCall {
            provider,
            prompt: prompt.to_string(),
            is_new_chat,
        });

        let events = self
            .scripted
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| vec![WebStreamEvent::Delta("default".into()), WebStreamEvent::Done]);

        let (tx, rx) = mpsc::channel(32);
        tokio::spawn(async move {
            for ev in events {
                if tx.send(ev).await.is_err() {
                    break;
                }
            }
        });
        Ok(rx)
    }

    async fn check_status(&self, provider: WebProviderKind) -> WebAccountInfo {
        WebAccountInfo {
            provider,
            status: WebProviderStatus::Connected,
            display_name: Some("enterprise-user@corp.com".into()),
            last_verified_at: Some(1_735_000_000),
        }
    }
}

#[tokio::test]
async fn full_agent_tool_loop_with_web_account_provider_and_incremental_sync() {
    // Turn 1 streams prose + split `<eaa_tool>` with markdown code fence.
    // Turn 2 receives tool result (`is_new_chat = false`) and returns final answer.
    let transport = Arc::new(MockWebSessionTransport::new(vec![
        vec![
            WebStreamEvent::Delta("Tôi sẽ đọc báo cáo doanh thu ".into()),
            WebStreamEvent::Delta("<eaa_".into()),
            WebStreamEvent::Delta("tool>\n```json\n".into()),
            WebStreamEvent::Delta(
                r#"{"name": "grid_read_sheet", "arguments": {"path": "q4.xlsx", "sheet": "Summary"}}"#
                    .into(),
            ),
            WebStreamEvent::Delta("\n```\n</eaa_".into()),
            WebStreamEvent::Delta("tool>".into()),
            WebStreamEvent::Done,
        ],
        vec![
            WebStreamEvent::Delta("Doanh thu Q4 đạt ".into()),
            WebStreamEvent::Delta("125 tỷ VND (+18% YoY).".into()),
            WebStreamEvent::Done,
        ],
    ]));

    let gateway = LlmGateway::builder()
        .add_web_provider(WebProviderKind::ChatGptWeb, transport.clone())
        .primary_route(WEB_CHATGPT_MODEL_ALIAS)
        .build()
        .unwrap();

    // Dynamic router Top-K filtered toolset (5 tools)
    let top_k_tools = vec![
        ToolSpec {
            name: "grid_read_sheet".into(),
            description: "Read values from a spreadsheet sheet".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "sheet": { "type": "string" }
                },
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "word_write_docx".into(),
            description: "Write a Word report".into(),
            input_schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        },
    ];

    let mut messages = vec![
        Message::system("You are Enterprise AI Agent."),
        Message::user("Tổng hợp doanh thu Q4 từ file q4.xlsx"),
    ];

    // Collect realtime streamed text deltas on Turn 1
    let streamed_turn1 = Arc::new(Mutex::new(Vec::<String>::new()));
    let streamed_clone = streamed_turn1.clone();
    let cb: StreamEventCallback = Arc::new(move |ev| {
        if let StreamEvent::TextDelta(t) = ev {
            streamed_clone.lock().unwrap().push(t);
        }
    });

    let turn1 = gateway
        .chat_stream_gateway(
            ChatRequest {
                messages: messages.clone(),
                tools: top_k_tools.clone(),
            },
            GatewayRequestOptions::default(),
            Some(cb),
        )
        .await
        .unwrap();

    assert_eq!(turn1.provider_kind, ProviderKind::WebAccount);
    assert_eq!(turn1.model, WEB_CHATGPT_MODEL_ALIAS);
    assert_eq!(turn1.cost_usd, 0.0);
    assert_eq!(
        turn1.cost_label.as_deref(),
        Some(WEB_SUBSCRIPTION_COST_LABEL)
    );
    assert!(turn1.usage.prompt_tokens > 0);
    assert!(turn1.usage.completion_tokens > 0);
    assert_eq!(turn1.response.tool_calls.len(), 1);
    assert_eq!(turn1.response.tool_calls[0].name, "grid_read_sheet");
    assert_eq!(
        turn1.response.tool_calls[0].arguments,
        json!({"path": "q4.xlsx", "sheet": "Summary"})
    );
    assert!(
        turn1.response.tool_calls[0]
            .id
            .as_deref()
            .unwrap()
            .starts_with("call_web_")
    );
    let streamed_text: String = streamed_turn1.lock().unwrap().concat();
    assert_eq!(streamed_text, "Tôi sẽ đọc báo cáo doanh thu ");
    assert!(!streamed_text.contains("<eaa_tool>"));

    // Simulate local tool execution & append assistant + tool result to history
    let tool_call = turn1.response.tool_calls[0].clone();
    messages.push(Message::assistant(
        turn1.response.content.clone(),
        turn1.response.tool_calls.clone(),
    ));
    messages.push(Message::tool_result(
        &tool_call.name,
        tool_call.id.clone(),
        r#"{"revenue_vnd": "125B", "yoy_growth": "+18%"}"#,
    ));

    // Turn 2: WebAccountProvider detects prefix extension -> sends ONLY tool result with is_new_chat = false
    let turn2 = gateway
        .chat_gateway(
            ChatRequest {
                messages,
                tools: top_k_tools,
            },
            GatewayRequestOptions::default(),
        )
        .await
        .unwrap();

    assert_eq!(
        turn2.response.content,
        "Doanh thu Q4 đạt 125 tỷ VND (+18% YoY)."
    );
    assert!(turn2.response.tool_calls.is_empty());
    assert_eq!(turn2.cost_usd, 0.0);
    assert_eq!(
        turn2.cost_label.as_deref(),
        Some(WEB_SUBSCRIPTION_COST_LABEL)
    );

    let recorded = transport.calls();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].provider, WebProviderKind::ChatGptWeb);
    assert!(recorded[0].is_new_chat, "Turn 1 must start a new web chat");
    assert!(recorded[0].prompt.contains("grid_read_sheet"));
    assert_eq!(recorded[1].provider, WebProviderKind::ChatGptWeb);
    assert!(
        !recorded[1].is_new_chat,
        "Turn 2 tool result must reuse active chat (is_new_chat = false)"
    );
    assert!(recorded[1].prompt.contains("<eaa_tool_result"));
    assert!(recorded[1].prompt.contains("125B"));

    // Verify usage ledger recorded $0.0 + Web Subscription label
    let ledger = gateway.ledger().snapshot();
    assert_eq!(ledger.successful_calls, 2);
    assert_eq!(ledger.total_cost_usd, 0.0);
    assert!(
        ledger
            .recent_records
            .iter()
            .all(|r| r.cost_label.as_deref() == Some(WEB_SUBSCRIPTION_COST_LABEL))
    );
}

#[tokio::test]
async fn rate_limited_and_auth_required_trigger_automatic_fallback() {
    // Primary (ChatGPT Web) -> RateLimited
    // Fallback 1 (Claude Web) -> AuthRequired
    // Fallback 2 (Gemini Web) -> Success
    let transport = Arc::new(MockWebSessionTransport::new(vec![
        vec![WebStreamEvent::RateLimited {
            retry_after_secs: Some(30),
        }],
        vec![WebStreamEvent::AuthRequired],
        vec![
            WebStreamEvent::Delta("Answered by Gemini Web fallback".into()),
            WebStreamEvent::Done,
        ],
    ]));

    let gateway = LlmGateway::builder()
        .web_transport(transport.clone())
        .add_provider(GatewayProviderConfig::new(
            WEB_CHATGPT_MODEL_ALIAS,
            ProviderKind::WebAccount,
            "",
            WEB_CHATGPT_MODEL_ALIAS,
        ))
        .add_provider(GatewayProviderConfig::new(
            WEB_CLAUDE_MODEL_ALIAS,
            ProviderKind::WebAccount,
            "",
            WEB_CLAUDE_MODEL_ALIAS,
        ))
        .add_provider(GatewayProviderConfig::new(
            WEB_GEMINI_MODEL_ALIAS,
            ProviderKind::WebAccount,
            "",
            WEB_GEMINI_MODEL_ALIAS,
        ))
        .primary_route(WEB_CHATGPT_MODEL_ALIAS)
        .fallback_routes(vec![
            WEB_CLAUDE_MODEL_ALIAS.to_string(),
            WEB_GEMINI_MODEL_ALIAS.to_string(),
        ])
        .build()
        .unwrap();

    let resp = gateway
        .chat_gateway(
            ChatRequest {
                messages: vec![Message::user("Hello fallback chain")],
                tools: vec![],
            },
            GatewayRequestOptions::default(),
        )
        .await
        .unwrap();

    assert_eq!(resp.provider_id, WEB_GEMINI_MODEL_ALIAS);
    assert_eq!(resp.model, WEB_GEMINI_MODEL_ALIAS);
    assert_eq!(resp.response.content, "Answered by Gemini Web fallback");
    assert!(resp.fallback_used);
    assert_eq!(resp.attempts, 3);
    assert_eq!(resp.cost_usd, 0.0);

    let calls = transport.calls();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].provider, WebProviderKind::ChatGptWeb);
    assert_eq!(calls[1].provider, WebProviderKind::ClaudeWeb);
    assert_eq!(calls[2].provider, WebProviderKind::GeminiWeb);
}

#[tokio::test]
async fn standalone_auth_required_without_fallback_returns_authentication_required_error() {
    let transport = Arc::new(MockWebSessionTransport::new(vec![vec![
        WebStreamEvent::AuthRequired,
    ]]));
    let gateway = LlmGateway::builder()
        .add_web_provider(WebProviderKind::ClaudeWeb, transport)
        .primary_route(WEB_CLAUDE_MODEL_ALIAS)
        .build()
        .unwrap();

    let err = gateway
        .chat_gateway(
            ChatRequest {
                messages: vec![Message::user("hi")],
                tools: vec![],
            },
            GatewayRequestOptions::default(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, GatewayError::AuthenticationRequired { .. }));

    // Also verify LlmProvider trait works cleanly on gateway with web provider
    assert_eq!(gateway.model_name(), WEB_CLAUDE_MODEL_ALIAS);
}

struct RecoveringMockTransport {
    scripted: Mutex<VecDeque<Vec<WebStreamEvent>>>,
    calls: Mutex<Vec<RecordedCall>>,
    recover_calls: Mutex<Vec<(WebProviderKind, String)>>,
    recover_result: bool,
}

impl RecoveringMockTransport {
    fn new(scripted: Vec<Vec<WebStreamEvent>>, recover_result: bool) -> Self {
        Self {
            scripted: Mutex::new(scripted.into()),
            calls: Mutex::new(Vec::new()),
            recover_calls: Mutex::new(Vec::new()),
            recover_result,
        }
    }

    fn calls(&self) -> Vec<RecordedCall> {
        self.calls.lock().unwrap().clone()
    }

    fn recover_calls(&self) -> Vec<(WebProviderKind, String)> {
        self.recover_calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl WebSessionTransport for RecoveringMockTransport {
    async fn send_prompt(
        &self,
        provider: WebProviderKind,
        _request_id: &str,
        prompt: &str,
        is_new_chat: bool,
    ) -> llm_gateway::GatewayResult<mpsc::Receiver<WebStreamEvent>> {
        self.calls.lock().unwrap().push(RecordedCall {
            provider,
            prompt: prompt.to_string(),
            is_new_chat,
        });

        let events = self
            .scripted
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| vec![WebStreamEvent::Delta("default".into()), WebStreamEvent::Done]);

        let (tx, rx) = mpsc::channel(32);
        tokio::spawn(async move {
            for ev in events {
                if tx.send(ev).await.is_err() {
                    break;
                }
            }
        });
        Ok(rx)
    }

    async fn recover_session(&self, provider: WebProviderKind, reason: &str) -> bool {
        self.recover_calls
            .lock()
            .unwrap()
            .push((provider, reason.to_string()));
        self.recover_result
    }

    async fn check_status(&self, provider: WebProviderKind) -> WebAccountInfo {
        WebAccountInfo {
            provider,
            status: WebProviderStatus::Connected,
            display_name: Some("enterprise-user@corp.com".into()),
            last_verified_at: Some(1_735_000_000),
        }
    }
}

#[tokio::test]
async fn e2e_pre_first_token_stream_start_timeout_recovers_and_succeeds() {
    let transport = Arc::new(RecoveringMockTransport::new(
        vec![
            vec![WebStreamEvent::Delta("turn1 ok".into()), WebStreamEvent::Done],
            vec![WebStreamEvent::Error("STREAM_START_TIMEOUT".into())],
            vec![
                WebStreamEvent::Heartbeat,
                WebStreamEvent::Delta("recovered answer".into()),
                WebStreamEvent::Done,
            ],
        ],
        true,
    ));

    let gateway = LlmGateway::builder()
        .add_web_provider(WebProviderKind::GeminiWeb, transport.clone())
        .primary_route(WEB_GEMINI_MODEL_ALIAS)
        .build()
        .unwrap();

    let mut messages = vec![Message::system("You are EAA"), Message::user("turn 1")];
    let turn1 = gateway
        .chat_gateway(
            ChatRequest {
                messages: messages.clone(),
                tools: vec![],
            },
            GatewayRequestOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(turn1.response.content, "turn1 ok");

    messages.push(Message::assistant(turn1.response.content, vec![]));
    messages.push(Message::user("turn 2 triggers recovery"));
    let turn2 = gateway
        .chat_gateway(
            ChatRequest {
                messages,
                tools: vec![],
            },
            GatewayRequestOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(turn2.response.content, "recovered answer");

    let recover_calls = transport.recover_calls();
    assert_eq!(recover_calls.len(), 1);
    assert_eq!(recover_calls[0].0, WebProviderKind::GeminiWeb);
    assert!(recover_calls[0].1.contains("STREAM_START_TIMEOUT"));

    let calls = transport.calls();
    assert_eq!(calls.len(), 3);
    assert!(calls[0].is_new_chat);
    assert!(!calls[1].is_new_chat);
    assert!(calls[2].is_new_chat, "recovery retry must start a fresh chat");
    assert!(calls[2].prompt.contains("turn 1"));
    assert!(calls[2].prompt.contains("turn 2 triggers recovery"));
}

#[tokio::test]
async fn e2e_auth_rate_limit_and_mid_stream_errors_never_trigger_recovery() {
    for (events, expected_label) in [
        (vec![WebStreamEvent::AuthRequired], "auth"),
        (
            vec![WebStreamEvent::RateLimited {
                retry_after_secs: Some(15),
            }],
            "rate_limit",
        ),
        (
            vec![
                WebStreamEvent::Delta("partial".into()),
                WebStreamEvent::Error("STREAM_START_TIMEOUT".into()),
            ],
            "mid_stream",
        ),
    ] {
        let transport = Arc::new(RecoveringMockTransport::new(vec![events], true));
        let gateway = LlmGateway::builder()
            .add_web_provider(WebProviderKind::ChatGptWeb, transport.clone())
            .primary_route(WEB_CHATGPT_MODEL_ALIAS)
            .build()
            .unwrap();

        let res = gateway
            .chat_gateway(
                ChatRequest {
                    messages: vec![Message::user("hi")],
                    tools: vec![],
                },
                GatewayRequestOptions::default(),
            )
            .await;
        assert!(res.is_err(), "{expected_label} case must return error");
        assert!(
            transport.recover_calls().is_empty(),
            "{expected_label} case must never invoke recover_session"
        );
        assert_eq!(transport.calls().len(), 1);
    }
}

#[tokio::test]
async fn s17_03_two_stream_start_timeouts_open_circuit_and_skip_without_repeating_recovery() {
    use llm_gateway::{FallbackEventCallback, GatewayFallbackEvent, scope_job_id};
    use std::time::Duration;

    let events = Arc::new(Mutex::new(Vec::<GatewayFallbackEvent>::new()));
    let events_cb = Arc::clone(&events);
    let on_fallback: FallbackEventCallback = Arc::new(move |ev| {
        events_cb.lock().unwrap().push(ev);
    });

    // Primary Gemini Web fails with STREAM_START_TIMEOUT (0 tokens) on:
    // - Turn 1 attempt 0 (triggers 1 recovery)
    // - Turn 1 attempt 1 (post-recovery retry) -> failure #1 on circuit breaker
    // - Turn 2 attempt 0 (recovery budget exhausted within 90s -> NO recovery) -> failure #2 -> opens circuit
    // - Turn 3 is skipped in 0ms (primary NOT invoked)
    // - Turn 4 (after allow_route_half_open_probe) fails -> immediately re-opens circuit, NO recovery
    // - Turn 5 (after allow_route_half_open_probe) delivers a real token -> resets circuit!
    let gemini_transport = Arc::new(RecoveringMockTransport::new(
        vec![
            vec![WebStreamEvent::Error("STREAM_START_TIMEOUT".into())],
            vec![WebStreamEvent::Error("STREAM_START_TIMEOUT".into())],
            vec![WebStreamEvent::Error("STREAM_START_TIMEOUT".into())],
            vec![WebStreamEvent::Error("STREAM_START_TIMEOUT".into())],
            vec![
                WebStreamEvent::Delta("gemini real token".into()),
                WebStreamEvent::Done,
            ],
        ],
        true,
    ));
    let chatgpt_transport = Arc::new(MockWebSessionTransport::new(vec![
        vec![WebStreamEvent::Delta("chatgpt-fb-1".into()), WebStreamEvent::Done],
        vec![WebStreamEvent::Delta("chatgpt-fb-2".into()), WebStreamEvent::Done],
        vec![WebStreamEvent::Delta("chatgpt-fb-3".into()), WebStreamEvent::Done],
        vec![WebStreamEvent::Delta("chatgpt-fb-4".into()), WebStreamEvent::Done],
    ]));

    let gemini_backend = Arc::new(
        llm_gateway::WebAccountProvider::new(
            WebProviderKind::GeminiWeb,
            gemini_transport.clone(),
        )
        .with_id_and_model(WEB_GEMINI_MODEL_ALIAS, WEB_GEMINI_MODEL_ALIAS)
        .with_timeout_secs(30)
        .with_auto_recovery_cooldown_secs(90),
    );
    let chatgpt_backend = Arc::new(
        llm_gateway::WebAccountProvider::new(
            WebProviderKind::ChatGptWeb,
            chatgpt_transport.clone(),
        )
        .with_id_and_model(WEB_CHATGPT_MODEL_ALIAS, WEB_CHATGPT_MODEL_ALIAS)
        .with_timeout_secs(30),
    );

    let gw = LlmGateway::builder()
        .add_backend(gemini_backend, None)
        .add_backend(chatgpt_backend, None)
        .primary_route(WEB_GEMINI_MODEL_ALIAS)
        .fallback_routes(vec![WEB_CHATGPT_MODEL_ALIAS.to_string()])
        .circuit_breaker(2, Duration::from_secs(90))
        .on_fallback(on_fallback)
        .build()
        .unwrap();

    let make_req = || ChatRequest {
        messages: vec![Message::user("hello")],
        tools: vec![],
    };

    // Turn 1: 1 recovery attempt, fails over to chatgpt, circuit still closed.
    let r1 = scope_job_id(
        "job-s17-03",
        gw.chat_gateway(make_req(), GatewayRequestOptions::default()),
    )
    .await
    .unwrap();
    assert_eq!(r1.provider_id, WEB_CHATGPT_MODEL_ALIAS);
    assert_eq!(gemini_transport.recover_calls().len(), 1);
    assert_eq!(gemini_transport.calls().len(), 2);
    assert!(!gw.is_route_circuit_open(WEB_GEMINI_MODEL_ALIAS));

    // Turn 2: recovery budget exhausted (0 new recovery), fails over & opens circuit!
    let r2 = scope_job_id(
        "job-s17-03",
        gw.chat_gateway(make_req(), GatewayRequestOptions::default()),
    )
    .await
    .unwrap();
    assert_eq!(r2.provider_id, WEB_CHATGPT_MODEL_ALIAS);
    assert_eq!(gemini_transport.recover_calls().len(), 1);
    assert_eq!(gemini_transport.calls().len(), 3);
    assert!(gw.is_route_circuit_open(WEB_GEMINI_MODEL_ALIAS));

    // Turn 3: circuit open -> 0ms skip (primary NOT called, no recovery).
    let r3 = scope_job_id(
        "job-s17-03",
        gw.chat_gateway(make_req(), GatewayRequestOptions::default()),
    )
    .await
    .unwrap();
    assert_eq!(r3.provider_id, WEB_CHATGPT_MODEL_ALIAS);
    assert_eq!(r3.attempts, 1);
    assert_eq!(gemini_transport.calls().len(), 3);
    assert_eq!(gemini_transport.recover_calls().len(), 1);

    // Allow single half-open probe; circuit must stay open until a real token arrives.
    assert!(gw.allow_route_half_open_probe("gemini_web"));
    assert!(gw.is_route_circuit_open(WEB_GEMINI_MODEL_ALIAS));

    // Turn 4: half-open probe fails with STREAM_START_TIMEOUT -> immediately re-opens circuit.
    let r4 = scope_job_id(
        "job-s17-03",
        gw.chat_gateway(make_req(), GatewayRequestOptions::default()),
    )
    .await
    .unwrap();
    assert_eq!(r4.provider_id, WEB_CHATGPT_MODEL_ALIAS);
    assert_eq!(gemini_transport.calls().len(), 4);
    assert_eq!(gemini_transport.recover_calls().len(), 1);
    assert!(gw.is_route_circuit_open(WEB_GEMINI_MODEL_ALIAS));

    // Turn 5: half-open probe receives a real non-empty token -> resets circuit!
    assert!(gw.allow_route_half_open_probe("gemini_web"));
    let r5 = scope_job_id(
        "job-s17-03",
        gw.chat_gateway(make_req(), GatewayRequestOptions::default()),
    )
    .await
    .unwrap();
    assert_eq!(r5.provider_id, WEB_GEMINI_MODEL_ALIAS);
    assert_eq!(r5.response.content, "gemini real token");
    assert!(!gw.is_route_circuit_open(WEB_GEMINI_MODEL_ALIAS));

    let emitted = events.lock().unwrap().clone();
    assert_eq!(emitted.len(), 4);
    for ev in &emitted {
        assert_eq!(ev.job_id.as_deref(), Some("job-s17-03"));
        assert_eq!(ev.from_route_id, WEB_GEMINI_MODEL_ALIAS);
        assert_eq!(ev.to_route_id, WEB_CHATGPT_MODEL_ALIAS);
    }
    assert!(emitted[0].reason.contains("STREAM_START_TIMEOUT"));
    assert!(!emitted[0].circuit_opened);
    assert!(emitted[1].circuit_opened);
    assert!(emitted[2].reason.contains("circuit breaker open"));
    assert!(emitted[2].circuit_opened);
    assert!(emitted[3].circuit_opened);
}

#[tokio::test]
async fn s17_03_strict_pinned_and_web_only_return_exact_errors_without_fallback() {
    use llm_gateway::{FallbackEventCallback, GatewayFallbackEvent};

    let cases = [
        (
            vec![WebStreamEvent::AuthRequired],
            "auth_required",
        ),
        (
            vec![WebStreamEvent::RateLimited {
                retry_after_secs: Some(42),
            }],
            "rate_limited",
        ),
        (
            vec![WebStreamEvent::Error("STREAM_START_TIMEOUT: no send match".into())],
            "stream_start_timeout",
        ),
    ];

    for (ev_seq, label) in cases {
        let events = Arc::new(Mutex::new(Vec::<GatewayFallbackEvent>::new()));
        let events_cb = Arc::clone(&events);
        let on_fallback: FallbackEventCallback = Arc::new(move |ev| {
            events_cb.lock().unwrap().push(ev);
        });

        let gemini_transport = Arc::new(RecoveringMockTransport::new(
            vec![ev_seq.clone(), ev_seq.clone()],
            false,
        ));
        let chatgpt_transport = Arc::new(MockWebSessionTransport::new(vec![vec![
            WebStreamEvent::Delta("MUST NOT BE CALLED".into()),
            WebStreamEvent::Done,
        ]]));

        // Pinned route with fallback configured MUST NOT fall back.
        let gw_with_fallback = LlmGateway::builder()
            .web_transport(gemini_transport.clone())
            .add_backend(
                Arc::new(
                    llm_gateway::WebAccountProvider::new(
                        WebProviderKind::GeminiWeb,
                        gemini_transport.clone(),
                    )
                    .with_id_and_model(WEB_GEMINI_MODEL_ALIAS, WEB_GEMINI_MODEL_ALIAS)
                    .with_timeout_secs(30),
                ),
                None,
            )
            .add_backend(
                Arc::new(
                    llm_gateway::WebAccountProvider::new(
                        WebProviderKind::ChatGptWeb,
                        chatgpt_transport.clone(),
                    )
                    .with_id_and_model(WEB_CHATGPT_MODEL_ALIAS, WEB_CHATGPT_MODEL_ALIAS)
                    .with_timeout_secs(30),
                ),
                None,
            )
            .primary_route(WEB_GEMINI_MODEL_ALIAS)
            .fallback_routes(vec![WEB_CHATGPT_MODEL_ALIAS.to_string()])
            .on_fallback(on_fallback)
            .build()
            .unwrap();

        let err = gw_with_fallback
            .chat_gateway(
                ChatRequest {
                    messages: vec![Message::user("strict test")],
                    tools: vec![],
                },
                GatewayRequestOptions {
                    provider_id: Some(WEB_GEMINI_MODEL_ALIAS.to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();

        match label {
            "auth_required" => {
                assert!(matches!(err, GatewayError::AuthenticationRequired { .. }), "{err:?}");
            }
            "rate_limited" => {
                assert!(
                    matches!(
                        err,
                        GatewayError::RateLimited {
                            retry_after_secs: Some(42),
                            ..
                        }
                    ),
                    "{err:?}"
                );
            }
            "stream_start_timeout" => {
                assert!(
                    matches!(err, GatewayError::Api { status: 502, ref body, .. } if body.contains("STREAM_START_TIMEOUT")),
                    "{err:?}"
                );
            }
            _ => unreachable!(),
        }
        assert!(
            chatgpt_transport.calls().is_empty(),
            "{label}: pinned route must never call fallback"
        );
        assert!(
            events.lock().unwrap().is_empty(),
            "{label}: pinned route must never emit fallback event"
        );

        // Standalone Web-Only gateway (empty fallback_routes) MUST also return exact error.
        let gw_solo = LlmGateway::builder()
            .add_backend(
                Arc::new(
                    llm_gateway::WebAccountProvider::new(
                        WebProviderKind::GeminiWeb,
                        gemini_transport.clone(),
                    )
                    .with_id_and_model(WEB_GEMINI_MODEL_ALIAS, WEB_GEMINI_MODEL_ALIAS)
                    .with_timeout_secs(30),
                ),
                None,
            )
            .primary_route(WEB_GEMINI_MODEL_ALIAS)
            .build()
            .unwrap();
        let err_solo = gw_solo
            .chat_gateway(
                ChatRequest {
                    messages: vec![Message::user("solo strict")],
                    tools: vec![],
                },
                GatewayRequestOptions::default(),
            )
            .await
            .unwrap_err();
        match label {
            "auth_required" => {
                assert!(matches!(err_solo, GatewayError::AuthenticationRequired { .. }), "{err_solo:?}");
            }
            "rate_limited" => {
                assert!(matches!(err_solo, GatewayError::RateLimited { .. }), "{err_solo:?}");
            }
            "stream_start_timeout" => {
                assert!(
                    matches!(err_solo, GatewayError::Api { status: 502, ref body, .. } if body.contains("STREAM_START_TIMEOUT")),
                    "{err_solo:?}"
                );
            }
            _ => unreachable!(),
        }
    }
}
