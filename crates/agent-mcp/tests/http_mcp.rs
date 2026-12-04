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
