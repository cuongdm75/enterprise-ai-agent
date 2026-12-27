use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use agent_harness::{CreateJobRequest, Harness};
use agent_knowledge::KnowledgeStore;
use agent_llm::LlmProvider;
use agent_mcp::McpConnectionPool;
use agent_runtime::build_gateway;
use agent_storage::Storage;
use agent_types::{
    AppConfig, DataPaths, GatewayRetryConfig, GatewayRouteConfig, JobStatus, McpServerConfig,
};
use eval_suite::{build_default_catalog_registry, resolve_mock_craft_mcp_bin};
use mcp_router::default_embedder;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn read_http_request(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut header_end = None;
    let mut content_length = 0usize;

    loop {
        let n = stream.read(&mut chunk).await.expect("read socket");
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if header_end.is_none()
            && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
        {
            header_end = Some(pos + 4);
            let headers = String::from_utf8_lossy(&buf[..pos + 4]);
            for line in headers.lines() {
                if let Some((name, val)) = line.split_once(':')
                    && name.trim().eq_ignore_ascii_case("content-length")
                {
                    content_length = val.trim().parse::<usize>().unwrap_or(0);
                }
            }
        }
        if let Some(end) = header_end
            && buf.len() >= end + content_length
        {
            break;
        }
    }

    String::from_utf8_lossy(&buf).into_owned()
}

async fn write_json_response(stream: &mut TcpStream, status: &str, body: &Value) {
    let body_str = body.to_string();
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body_str.len(),
        body_str
    );
    stream.write_all(resp.as_bytes()).await.expect("write response");
    stream.flush().await.ok();
}

async fn spawn_anthropic_503_mock() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind anthropic mock");
    let addr = listener.local_addr().expect("anthropic local addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);

    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let hits_inner = Arc::clone(&hits_clone);
            tokio::spawn(async move {
                let req = read_http_request(&mut stream).await;
                assert!(
                    req.starts_with("POST /v1/messages "),
                    "expected POST /v1/messages, got: {}",
                    req.lines().next().unwrap_or("")
                );
                hits_inner.fetch_add(1, Ordering::SeqCst);
                let body = json!({
                    "type": "error",
                    "error": {
                        "type": "overloaded_error",
                        "message": "Simulated Anthropic 503 overload"
                    }
                });
                write_json_response(&mut stream, "503 Service Unavailable", &body).await;
            });
        }
    });

    (format!("http://{addr}"), hits)
}

async fn spawn_openai_tool_and_final_mock(xlsx_path: String) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind openai mock");
    let addr = listener.local_addr().expect("openai local addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);

    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let hits_inner = Arc::clone(&hits_clone);
            let xlsx = xlsx_path.clone();
            tokio::spawn(async move {
                let req = read_http_request(&mut stream).await;
                assert!(
                    req.starts_with("POST /v1/chat/completions "),
                    "expected POST /v1/chat/completions, got: {}",
                    req.lines().next().unwrap_or("")
                );
                let req_body_str = req.split("\r\n\r\n").nth(1).unwrap_or("{}");
                let req_json: Value =
                    serde_json::from_str(req_body_str).expect("parse openai request json");

                let turn = hits_inner.fetch_add(1, Ordering::SeqCst);
                let body = if turn == 0 {
                    let tools = req_json["tools"].as_array().expect("routed tools array");
                    assert!(!tools.is_empty(), "expected routed tools on turn 0");
                    assert!(tools.len() <= 12, "dynamic_tool_limit exceeded: {}", tools.len());
                    assert!(
                        tools.iter().any(|t| t["function"]["name"] == "unlock_raw_craft_tools"),
                        "expected unlock_raw_craft_tools exposed on turn 0"
                    );
                    json!({
                        "id": "chatcmpl-s7-0",
                        "object": "chat.completion",
                        "model": "gpt-4o",
                        "choices": [{
                            "index": 0,
                            "message": {
                                "role": "assistant",
                                "content": "Unlocking raw Grid Craft tools for direct range write.",
                                "tool_calls": [{
                                    "id": "call_unlock_grid",
                                    "type": "function",
                                    "function": {
                                        "name": "unlock_raw_craft_tools",
                                        "arguments": json!({
                                            "domain": "grid",
                                            "reason": "Direct grid__write_range requested by prompt",
                                            "task_hint": "write range values"
                                        }).to_string()
                                    }
                                }]
                            },
                            "finish_reason": "tool_calls"
                        }],
                        "usage": {
                            "prompt_tokens": 1000,
                            "completion_tokens": 150,
                            "total_tokens": 1150
                        }
                    })
                } else if turn == 1 {
                    let msgs = req_json["messages"].as_array().expect("messages array");
                    assert!(
                        msgs.iter().any(|m| m["role"] == "tool"),
                        "expected unlock tool result message on turn {turn}"
                    );
                    let tools = req_json["tools"].as_array().expect("routed tools array");
                    assert!(tools.len() <= 12, "dynamic_tool_limit exceeded: {}", tools.len());
                    assert!(
                        tools.iter().any(|t| t["function"]["name"] == "grid__write_range"),
                        "expected grid__write_range unlocked on turn {turn}"
                    );
                    json!({
                        "id": "chatcmpl-s7-1",
                        "object": "chat.completion",
                        "model": "gpt-4o",
                        "choices": [{
                            "index": 0,
                            "message": {
                                "role": "assistant",
                                "content": "Writing BOM summary to Excel.",
                                "tool_calls": [{
                                    "id": "call_grid_1",
                                    "type": "function",
                                    "function": {
                                        "name": "grid__write_range",
                                        "arguments": json!({
                                            "path": xlsx,
                                            "range": "'BOM'!A1:C2",
                                            "values": [["Item", "Qty", "Price"], ["Server Rack", 2, 1200]]
                                        }).to_string()
                                    }
                                }]
                            },
                            "finish_reason": "tool_calls"
                        }],
                        "usage": {
                            "prompt_tokens": 1200,
                            "completion_tokens": 350,
                            "total_tokens": 1550
                        }
                    })
                } else {
                    let msgs = req_json["messages"].as_array().expect("messages array");
                    let tool_msgs: Vec<&Value> =
                        msgs.iter().filter(|m| m["role"] == "tool").collect();
                    assert!(
                        tool_msgs.len() >= 2,
                        "expected unlock + grid__write_range tool result messages on turn {turn}, got {}",
                        tool_msgs.len()
                    );
                    assert!(
                        tool_msgs.iter().any(|m| {
                            m["content"]
                                .as_str()
                                .is_some_and(|s| s.contains("\"dry_run\":true") || s.contains("\"dry_run\": true"))
                        }),
                        "expected grid__write_range dry_run tool result on turn {turn}"
                    );
                    json!({
                        "id": "chatcmpl-s7-2",
                        "object": "chat.completion",
                        "model": "gpt-4o",
                        "choices": [{
                            "index": 0,
                            "message": {
                                "role": "assistant",
                                "content": "Completed BOM update in Excel via OpenAI fallback route."
                            },
                            "finish_reason": "stop"
                        }],
                        "usage": {
                            "prompt_tokens": 1400,
                            "completion_tokens": 250,
                            "total_tokens": 1650
                        }
                    })
                };
                write_json_response(&mut stream, "200 OK", &body).await;
            });
        }
    });

    (format!("http://{addr}"), hits)
}

fn dry_run_server(bin: &Path, app: &str) -> McpServerConfig {
    McpServerConfig::stdio(
        bin.to_string_lossy().to_string(),
        vec![
            "--app".to_string(),
            app.to_string(),
            "--dry-run".to_string(),
        ],
    )
}

#[tokio::test]
async fn session7_gateway_anthropic_fallback_to_openai_with_harness_and_router_e2e() {
    let mock_bin = resolve_mock_craft_mcp_bin();
    let tmp = TempDir::new().expect("temp dir");
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).expect("create workspace");
    let xlsx_path = ws.join("bom_summary.xlsx").to_string_lossy().to_string();

    let (anthropic_url, anthropic_hits) = spawn_anthropic_503_mock().await;
    let (openai_url, openai_hits) = spawn_openai_tool_and_final_mock(xlsx_path.clone()).await;

    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().expect("ensure dirs");
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).expect("open storage");

    let mut cfg = AppConfig::default();
    cfg.harness.dynamic_routing_enabled = true;
    cfg.harness.dynamic_tool_limit = 12;
    cfg.harness.sticky_turn_window = 4;
    cfg.harness.enable_preflight_validation = true;
    cfg.mcp
        .servers
        .insert("grid".to_string(), dry_run_server(&mock_bin, "grid"));

    cfg.gateway.enabled = true;
    cfg.gateway.primary_route = Some("anthropic-primary".to_string());
    cfg.gateway.fallback_routes = vec!["openai-fallback".to_string()];
    cfg.gateway.retry = GatewayRetryConfig {
        max_retries: 1,
        base_delay_ms: 5,
        max_delay_ms: 20,
    };
    cfg.gateway.routes = vec![
        GatewayRouteConfig {
            id: "anthropic-primary".to_string(),
            provider: "anthropic".to_string(),
            base_url: Some(anthropic_url),
            model: "claude-sonnet-4-20250514".to_string(),
            ..Default::default()
        },
        GatewayRouteConfig {
            id: "openai-fallback".to_string(),
            provider: "openai".to_string(),
            base_url: Some(openai_url),
            model: "gpt-4o".to_string(),
            ..Default::default()
        },
    ];

    let gateway = build_gateway(&cfg).expect("build LlmGateway");
    let knowledge = KnowledgeStore::new(storage.clone()).expect("open KnowledgeStore");
    let mcp = Arc::new(McpConnectionPool::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(15),
        64,
    ));

    // Preserve LocalHashEmbedder + 136-tool ToolRegistry defaults.
    let embedder = default_embedder();
    let registry = Arc::new(RwLock::new(build_default_catalog_registry()));
    assert_eq!(registry.read().unwrap().len(), 136);

    let harness = Harness::new(
        storage.clone(),
        knowledge,
        Arc::clone(&mcp),
        Arc::clone(&gateway) as Arc<dyn LlmProvider>,
        paths.clone(),
        &cfg,
    )
    .with_tool_registry(registry)
    .with_embedder(embedder);

    let job = harness
        .create_job(CreateJobRequest {
            title: "Session 7 Gateway Fallback E2E".to_string(),
            source: "eval".to_string(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["grid".to_string()],
            user_prompt:
                "Write a BOM summary into Excel bom_summary.xlsx using grid__write_range."
                    .to_string(),
        })
        .expect("create job");

    let completed = harness.run_job(&job.id, None).await.expect("run job");
    mcp.shutdown_all().await;

    assert_eq!(completed.status, JobStatus::Completed);
    assert_eq!(completed.token_in, 3600);
    assert_eq!(completed.token_out, 750);
    assert!(
        completed.cost_usd > 0.0,
        "expected job.cost_usd > 0.0, got {}",
        completed.cost_usd
    );

    let persisted = storage.get_job(&job.id).expect("reload job");
    assert_eq!(persisted.token_in, 3600);
    assert_eq!(persisted.token_out, 750);
    assert!(
        (persisted.cost_usd - completed.cost_usd).abs() < 1e-12,
        "persisted cost_usd {} != returned {}",
        persisted.cost_usd,
        completed.cost_usd
    );

    // Primary Anthropic fails with 503 on Turns 1 & 2, opening the circuit breaker
    // (`DEFAULT_CIRCUIT_FAILURE_THRESHOLD = 2`, 90s cooldown); Turn 3 skips Anthropic cleanly
    // without an HTTP hit or failed ledger entry, while OpenAI serves all 3 turns.
    assert_eq!(anthropic_hits.load(Ordering::SeqCst), 2);
    assert_eq!(openai_hits.load(Ordering::SeqCst), 3);

    // Verify UsageLedger stats.
    let snap = gateway.ledger().snapshot();
    assert_eq!(snap.successful_calls, 3);
    assert_eq!(snap.failed_calls, 2);
    assert_eq!(snap.fallback_calls, 3);
    assert_eq!(snap.total_prompt_tokens, 3600);
    assert_eq!(snap.total_completion_tokens, 750);
    assert!(snap.total_cost_usd > 0.0);
    assert_eq!(snap.by_provider["anthropic-primary"].failed_calls, 2);
    assert_eq!(snap.by_provider["openai-fallback"].successful_calls, 3);

    // Verify only expected system catalog tables (`mcp_tools`, `tool_embeddings`) exist in SQLite sqlite_master.
    let master_objects: Vec<(String, String)> = storage
        .with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT type, name FROM sqlite_master WHERE type IN ('table', 'view', 'index') ORDER BY name",
            )?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .expect("query sqlite_master");
    assert!(!master_objects.is_empty());
    for (obj_type, name) in &master_objects {
        let lower = name.to_ascii_lowercase();
        if lower == "mcp_tools"
            || lower.starts_with("idx_mcp_tools_")
            || lower.starts_with("sqlite_autoindex_mcp_tools_")
            || lower == "tool_embeddings"
            || lower.starts_with("idx_tool_embeddings_")
            || lower.starts_with("sqlite_autoindex_tool_embeddings_")
        {
            continue;
        }
        assert!(
            !lower.contains("tool"),
            "unexpected tool object ({obj_type} `{name}`) in sqlite_master"
        );
    }
}
