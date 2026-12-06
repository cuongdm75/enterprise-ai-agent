use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use agent_mcp::auth::{MemorySecretResolver, build_authorize_url, generate_pkce};
use agent_mcp::{McpError, McpSupervisor};
use agent_types::{McpAuthKind, McpServerConfig, McpTransportKind, OAuthConfig};
use serde_json::json;

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn mock_craft_bin() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
    let bin_name = if cfg!(windows) {
        "mock-craft-mcp.exe"
    } else {
        "mock-craft-mcp"
    };
    let candidate = workspace_root.join("target").join("debug").join(bin_name);
    let status = Command::new("cargo")
        .args(["build", "-p", "mock-craft-mcp"])
        .current_dir(workspace_root)
        .status()
        .expect("build mock-craft-mcp");
    assert!(status.success(), "mock-craft-mcp build failed");
    candidate
}

fn spawn_http_mock(api_key: &str, sse: bool) -> (ChildGuard, String) {
    let bin = mock_craft_bin();
    let mut cmd = Command::new(bin);
    cmd.args([
        "--app",
        "jira",
        "--http-bind",
        "127.0.0.1:0",
        "--api-key",
        api_key,
    ]);
    if sse {
        cmd.arg("--sse");
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::null());

    let mut child = cmd.spawn().expect("spawn mock jira mcp");
    let stdout = child.stdout.take().expect("stdout");
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).expect("read listening line");
    let addr = line
        .trim()
        .strip_prefix("MOCK_MCP_LISTENING=")
        .expect("expected MOCK_MCP_LISTENING= line")
        .to_string();
    (ChildGuard(child), format!("http://{addr}/mcp"))
}

#[tokio::test]
async fn http_and_sse_business_mcp_auth_and_tool_calls() {
    let api_key = "secret-demo-key";
    let (_guard_http, url_http) = spawn_http_mock(api_key, false);

    // 1. Unauthenticated / wrong key should fail with McpError::Auth
    let mut bad_servers = BTreeMap::new();
    let mut bad_cfg = McpServerConfig::http(&url_http, McpAuthKind::Bearer);
    bad_cfg.secret_key = Some("jira_secret".to_string());
    bad_servers.insert("jira".to_string(), bad_cfg);

    let bad_resolver = Arc::new(MemorySecretResolver::new([(
        "jira_secret".to_string(),
        "wrong-token".to_string(),
    )]));
    let bad_sup =
        McpSupervisor::with_secret_resolver(bad_servers, Duration::from_secs(5), 40, bad_resolver);
    let err = bad_sup.discover_server_tools("jira").await.unwrap_err();
    assert!(
        matches!(err, McpError::Auth(_)),
        "expected Auth error, got {err:?}"
    );

    // 2. Valid Bearer token succeeds over Streamable HTTP
    let resolver = Arc::new(MemorySecretResolver::new([(
        "jira_secret".to_string(),
        api_key.to_string(),
    )]));
    let mut good_servers = BTreeMap::new();
    let mut good_cfg = McpServerConfig::http(&url_http, McpAuthKind::Bearer);
    good_cfg.secret_key = Some("jira_secret".to_string());
    good_servers.insert("jira".to_string(), good_cfg);

    let sup = McpSupervisor::with_secret_resolver(
        good_servers,
        Duration::from_secs(5),
        40,
        resolver.clone(),
    );
    let tools = sup.discover_server_tools("jira").await.unwrap();
    assert_eq!(tools.len(), 5);
    assert!(tools.iter().any(|t| t.name == "create_issue"));

    let search_res = sup
        .call_tool("jira__search_issues", json!({ "query": "máy chủ" }))
        .await
        .unwrap();
    assert!(!search_res.is_error);
    assert!(search_res.text.contains("PROJ-101"));

    let create_res = sup
        .call_tool(
            "jira__create_issue",
            json!({ "project": "PROJ", "summary": "Tạo ticket từ M3 test", "assignee": "An" }),
        )
        .await
        .unwrap();
    assert!(!create_res.is_error);
    assert!(create_res.text.contains("PROJ-103"));

    // 3. SSE transport with X-API-Key header
    let (_guard_sse, url_sse) = spawn_http_mock(api_key, true);
    let mut sse_servers = BTreeMap::new();
    let mut sse_cfg = McpServerConfig::http(&url_sse, McpAuthKind::ApiKey);
    sse_cfg.transport = McpTransportKind::Sse;
    sse_cfg.auth_header = Some("X-API-Key".to_string());
    sse_cfg.secret_key = Some("jira_secret".to_string());
    sse_servers.insert("jira".to_string(), sse_cfg);

    let sse_sup =
        McpSupervisor::with_secret_resolver(sse_servers, Duration::from_secs(5), 40, resolver);
    let sse_tools = sse_sup.discover_server_tools("jira").await.unwrap();
    assert_eq!(sse_tools.len(), 5);
    let sse_search = sse_sup
        .call_tool("jira__search_issues", json!({}))
        .await
        .unwrap();
    assert!(sse_search.text.contains("PROJ-102"));
}

#[test]
fn pkce_challenge_builds_valid_oauth_authorize_url() {
    let pkce = generate_pkce();
    assert!(!pkce.code_verifier.is_empty());
    assert!(!pkce.code_challenge.is_empty());
    let oauth = OAuthConfig {
        auth_url: "https://auth.example.com/authorize".to_string(),
        token_url: "https://auth.example.com/token".to_string(),
        client_id: "eaa-desktop".to_string(),
        scopes: vec!["read:jira-work".to_string(), "write:jira-work".to_string()],
        redirect_uri: None,
    };
    let url = build_authorize_url(&oauth, &pkce).unwrap();
    assert!(url.contains("code_challenge_method=S256"));
    assert!(url.contains("client_id=eaa-desktop"));
    assert!(url.contains("response_type=code"));
}

#[tokio::test]
async fn persistent_sse_stream_delivers_responses_after_202_accepted() {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader as TokioBufReader};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();

    let server_task = tokio::spawn(async move {
        let mut sse_tx_opt = Some(tx);
        if let Ok((stream, _)) = listener.accept().await {
            let sse_tx = sse_tx_opt.clone();
            tokio::spawn(async move {
                let (reader, mut writer) = stream.into_split();
                let mut br = TokioBufReader::new(reader);
                let mut req_line = String::new();
                if br.read_line(&mut req_line).await.unwrap_or(0) == 0 {
                    return;
                }
                let mut content_len = 0usize;
                loop {
                    let mut h = String::new();
                    if br.read_line(&mut h).await.unwrap_or(0) == 0 {
                        break;
                    }
                    let trimmed = h.trim();
                    if trimmed.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = trimmed.split_once(':')
                        && k.eq_ignore_ascii_case("content-length")
                    {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
                if req_line.starts_with("GET ") {
                    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\n\r\nevent: endpoint\ndata: /messages\n\n";
                    let _ = writer.write_all(head.as_bytes()).await;
                    let _ = writer.flush().await;
                    while let Some(msg) = rx.recv().await {
                        let frame = format!("event: message\ndata: {msg}\n\n");
                        if writer.write_all(frame.as_bytes()).await.is_err() {
                            break;
                        }
                        let _ = writer.flush().await;
                    }
                    return;
                }
                let mut body = vec![0u8; content_len];
                if content_len > 0 {
                    let _ = br.read_exact(&mut body).await;
                }
                let _ = writer
                    .write_all(b"HTTP/1.1 202 Accepted\r\nMcp-Session-Id: s1\r\nContent-Length: 0\r\n\r\n")
                    .await;
                let _ = sse_tx;
            });
        }
        // Keep accepting POST/DELETE connections after GET took rx
        let sender = sse_tx_opt.take().unwrap();
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let sender = sender.clone();
            tokio::spawn(async move {
                let (reader, mut writer) = stream.into_split();
                let mut br = TokioBufReader::new(reader);
                let mut req_line = String::new();
                if br.read_line(&mut req_line).await.unwrap_or(0) == 0 {
                    return;
                }
                let mut content_len = 0usize;
                loop {
                    let mut h = String::new();
                    if br.read_line(&mut h).await.unwrap_or(0) == 0 {
                        break;
                    }
                    let trimmed = h.trim();
                    if trimmed.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = trimmed.split_once(':')
                        && k.eq_ignore_ascii_case("content-length")
                    {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; content_len];
                if content_len > 0 {
                    let _ = br.read_exact(&mut body).await;
                }
                if req_line.starts_with("DELETE ") {
                    let _ = writer
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                        .await;
                    return;
                }
                let _ = writer
                    .write_all(b"HTTP/1.1 202 Accepted\r\nMcp-Session-Id: s1\r\nContent-Length: 0\r\n\r\n")
                    .await;
                let _ = writer.flush().await;
                if let Ok(req) = serde_json::from_slice::<serde_json::Value>(&body)
                    && let Some(id) = req.get("id").cloned()
                {
                    let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
                    let result = match method {
                        "initialize" => json!({
                            "protocolVersion": "2024-11-05",
                            "capabilities": {},
                            "serverInfo": { "name": "sse-test", "version": "1.0" }
                        }),
                        "tools/list" => json!({
                            "tools": [{ "name": "ping", "description": "Ping", "inputSchema": { "type": "object" } }]
                        }),
                        "tools/call" => json!({
                            "content": [{ "type": "text", "text": "pong" }],
                            "isError": false
                        }),
                        _ => json!({}),
                    };
                    let _ = sender.send(
                        json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string(),
                    );
                }
            });
        }
    });

    let mut servers = BTreeMap::new();
    let mut cfg = McpServerConfig::http(format!("http://{addr}/sse"), McpAuthKind::None);
    cfg.transport = McpTransportKind::Sse;
    servers.insert("sse_srv".to_string(), cfg);

    let sup = McpSupervisor::new(servers, Duration::from_secs(5), 40);
    let tools = sup.list_active_tools(&["sse_srv".to_string()]).await.unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "sse_srv__ping");

    let res = sup.call_tool("sse_srv__ping", json!({})).await.unwrap();
    assert_eq!(res.text, "pong");

    sup.shutdown_all().await;
    server_task.abort();
}
