use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use agent_mcp::McpError;
use agent_mcp::auth::{build_authorize_url, exchange_oauth_code, generate_pkce};
use agent_runtime::AgentRuntime;
use agent_storage::{ExecutionPlan, NewTaskCheckpoint};
use agent_types::{JobStatus, OAuthConfig};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use enterprise_desktop_lib::desktop_v2::{list_task_checkpoints_impl, resume_task_checkpoint_impl};
use enterprise_desktop_lib::state::AppState;
use serde_json::json;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use url::Url;

#[derive(Debug, Clone)]
struct IssuedAuthCode {
    client_id: String,
    redirect_uri: String,
    code_challenge: String,
    state: String,
}

#[derive(Default)]
struct MockOAuthState {
    issued_codes: HashMap<String, IssuedAuthCode>,
    token_requests: Vec<HashMap<String, String>>,
    seq: u64,
}

struct MockOAuthServer {
    base_url: String,
    state: Arc<Mutex<MockOAuthState>>,
    shutdown: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockOAuthServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock oauth listener");
        let addr = listener.local_addr().expect("listener local_addr");
        listener
            .set_nonblocking(true)
            .expect("set_nonblocking on mock oauth listener");

        let state = Arc::new(Mutex::new(MockOAuthState::default()));
        let shutdown = Arc::new(AtomicBool::new(false));

        let thread_state = Arc::clone(&state);
        let thread_shutdown = Arc::clone(&shutdown);
        let handle = thread::spawn(move || {
            while !thread_shutdown.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                        handle_oauth_connection(stream, &thread_state);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            base_url: format!("http://{addr}"),
            state,
            shutdown,
            handle: Some(handle),
        }
    }
}

impl Drop for MockOAuthServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn write_http_response(stream: &mut TcpStream, status: &str, headers: &[(&str, &str)], body: &str) {
    let mut raw = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        raw.push_str(&format!("{k}: {v}\r\n"));
    }
    raw.push_str("\r\n");
    raw.push_str(body);
    let _ = stream.write_all(raw.as_bytes());
    let _ = stream.flush();
}

fn handle_oauth_connection(mut stream: TcpStream, state: &Arc<Mutex<MockOAuthState>>) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone tcp stream"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }

    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            content_length = v.trim().parse().unwrap_or(0);
        }
    }

    let mut body = vec![0u8; content_length];
    if content_length > 0 && reader.read_exact(&mut body).is_err() {
        write_http_response(
            &mut stream,
            "400 Bad Request",
            &[("Content-Type", "application/json")],
            r#"{"error":"invalid_request"}"#,
        );
        return;
    }

    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    let parsed_url = match Url::parse(&format!("http://127.0.0.1{target}")) {
        Ok(u) => u,
        Err(_) => {
            write_http_response(
                &mut stream,
                "400 Bad Request",
                &[("Content-Type", "application/json")],
                r#"{"error":"invalid_request"}"#,
            );
            return;
        }
    };

    match (method, parsed_url.path()) {
        ("GET", "/authorize") | ("GET", "/authorize-tampered") => {
            let params: HashMap<String, String> = parsed_url
                .query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();

            let response_type = params.get("response_type").map(String::as_str);
            let challenge_method = params.get("code_challenge_method").map(String::as_str);
            let (Some(client_id), Some(redirect_uri), Some(code_challenge), Some(req_state)) = (
                params.get("client_id"),
                params.get("redirect_uri"),
                params.get("code_challenge"),
                params.get("state"),
            ) else {
                write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    &[("Content-Type", "application/json")],
                    r#"{"error":"invalid_request","error_description":"missing required OAuth PKCE params"}"#,
                );
                return;
            };

            if response_type != Some("code") || challenge_method != Some("S256") {
                write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    &[("Content-Type", "application/json")],
                    r#"{"error":"unsupported_response_type"}"#,
                );
                return;
            }

            let code = {
                let mut guard = state.lock().expect("mock oauth state lock");
                guard.seq += 1;
                let code = format!("auth-code-{}", guard.seq);
                guard.issued_codes.insert(
                    code.clone(),
                    IssuedAuthCode {
                        client_id: client_id.clone(),
                        redirect_uri: redirect_uri.clone(),
                        code_challenge: code_challenge.clone(),
                        state: req_state.clone(),
                    },
                );
                code
            };

            let returned_state = if parsed_url.path() == "/authorize-tampered" {
                "tampered-csrf-state"
            } else {
                req_state.as_str()
            };

            let mut location = Url::parse(redirect_uri).expect("valid redirect_uri");
            location
                .query_pairs_mut()
                .append_pair("code", &code)
                .append_pair("state", returned_state);
            write_http_response(
                &mut stream,
                "302 Found",
                &[("Location", location.as_str())],
                "",
            );
        }
        ("POST", "/token") => {
            let form: HashMap<String, String> = url::form_urlencoded::parse(&body)
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            let mut guard = state.lock().expect("mock oauth state lock");
            guard.token_requests.push(form.clone());

            let grant_type = form.get("grant_type").map(String::as_str);
            let client_id = form.get("client_id").map(String::as_str);
            let code = form.get("code").map(String::as_str);
            let redirect_uri = form.get("redirect_uri").map(String::as_str);
            let code_verifier = form.get("code_verifier").map(String::as_str);

            if grant_type != Some("authorization_code") {
                write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    &[("Content-Type", "application/json")],
                    r#"{"error":"unsupported_grant_type"}"#,
                );
                return;
            }

            let Some(code) = code else {
                write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    &[("Content-Type", "application/json")],
                    r#"{"error":"invalid_grant","error_description":"missing code"}"#,
                );
                return;
            };

            let Some(issued) = guard.issued_codes.get(code).cloned() else {
                write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    &[("Content-Type", "application/json")],
                    r#"{"error":"invalid_grant","error_description":"unknown code"}"#,
                );
                return;
            };

            if client_id != Some(issued.client_id.as_str())
                || redirect_uri != Some(issued.redirect_uri.as_str())
            {
                write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    &[("Content-Type", "application/json")],
                    r#"{"error":"invalid_grant","error_description":"client_id or redirect_uri mismatch"}"#,
                );
                return;
            }

            let Some(verifier) = code_verifier else {
                write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    &[("Content-Type", "application/json")],
                    r#"{"error":"invalid_grant","error_description":"missing code_verifier"}"#,
                );
                return;
            };

            let computed_challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
            if computed_challenge != issued.code_challenge || issued.state.is_empty() {
                write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    &[("Content-Type", "application/json")],
                    r#"{"error":"invalid_grant","error_description":"PKCE code_verifier mismatch"}"#,
                );
                return;
            }

            // Consume code after successful exchange so replay is rejected.
            guard.issued_codes.remove(code);
            let resp_body = json!({
                "access_token": "eaa-access-token-ok",
                "token_type": "Bearer",
                "refresh_token": "eaa-refresh-token-ok",
                "expires_in": 3600
            })
            .to_string();
            write_http_response(
                &mut stream,
                "200 OK",
                &[("Content-Type", "application/json")],
                &resp_body,
            );
        }
        _ => {
            write_http_response(
                &mut stream,
                "404 Not Found",
                &[("Content-Type", "application/json")],
                r#"{"error":"not_found"}"#,
            );
        }
    }
}

fn verify_callback_state<'a>(
    callback_url: &'a Url,
    expected_state: &str,
) -> Result<String, String> {
    let params: HashMap<_, _> = callback_url.query_pairs().collect();
    let actual_state = params
        .get("state")
        .map(|s| s.as_ref())
        .ok_or_else(|| "missing OAuth callback state".to_string())?;
    if actual_state != expected_state {
        return Err(format!(
            "OAuth state mismatch: expected `{expected_state}`, got `{actual_state}`"
        ));
    }
    params
        .get("code")
        .map(|s| s.to_string())
        .ok_or_else(|| "missing OAuth authorization code".to_string())
}

#[tokio::test]
async fn oauth2_pkce_flow_exchanges_code_and_rejects_mismatched_state_and_verifier() {
    let server = MockOAuthServer::start();

    let pkce = generate_pkce();
    let pkce_other = generate_pkce();
    assert!(
        (43..=128).contains(&pkce.code_verifier.len()),
        "PKCE verifier length out of RFC 7636 range: {}",
        pkce.code_verifier.len()
    );
    assert_eq!(
        pkce.code_challenge,
        URL_SAFE_NO_PAD.encode(Sha256::digest(pkce.code_verifier.as_bytes())),
        "PKCE code_challenge must be BASE64URL_NO_PAD(SHA256(code_verifier))"
    );
    assert!(!pkce.state.is_empty());
    assert_ne!(pkce.state, pkce_other.state);
    assert_ne!(pkce.code_verifier, pkce_other.code_verifier);

    let redirect_uri = format!("{}/oauth/callback", server.base_url);
    let oauth = OAuthConfig {
        auth_url: format!("{}/authorize", server.base_url),
        token_url: format!("{}/token", server.base_url),
        client_id: "eaa-desktop-test".to_string(),
        scopes: vec!["read:docs".to_string(), "write:tasks".to_string()],
        redirect_uri: Some(redirect_uri.clone()),
    };

    let authorize_url = build_authorize_url(&oauth, &pkce).expect("build_authorize_url");
    let parsed = Url::parse(&authorize_url).expect("parse authorize url");
    let qp: HashMap<_, _> = parsed.query_pairs().collect();
    assert_eq!(qp.get("response_type").map(|s| s.as_ref()), Some("code"));
    assert_eq!(
        qp.get("client_id").map(|s| s.as_ref()),
        Some("eaa-desktop-test")
    );
    assert_eq!(
        qp.get("redirect_uri").map(|s| s.as_ref()),
        Some(redirect_uri.as_str())
    );
    assert_eq!(
        qp.get("code_challenge").map(|s| s.as_ref()),
        Some(pkce.code_challenge.as_str())
    );
    assert_eq!(
        qp.get("code_challenge_method").map(|s| s.as_ref()),
        Some("S256")
    );
    assert_eq!(qp.get("state").map(|s| s.as_ref()), Some(pkce.state.as_str()));
    assert_eq!(
        qp.get("scope").map(|s| s.as_ref()),
        Some("read:docs write:tasks")
    );

    let no_redirect_client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .expect("build no-redirect client");

    // 1. Complete authorization step against real local mock TCP server.
    let auth_resp = no_redirect_client
        .get(&authorize_url)
        .send()
        .await
        .expect("GET /authorize");
    assert_eq!(auth_resp.status(), reqwest::StatusCode::FOUND);
    let location = auth_resp
        .headers()
        .get("location")
        .expect("Location header")
        .to_str()
        .expect("Location header utf8");
    let callback_url = Url::parse(location).expect("parse callback url");
    let code = verify_callback_state(&callback_url, &pkce.state).expect("matching state");

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("build client");

    // 2. Wrong PKCE code_verifier must be rejected by token server.
    let wrong_verifier_err = exchange_oauth_code(&client, &oauth, &code, "wrong-code-verifier")
        .await
        .expect_err("wrong verifier must fail");
    assert!(
        matches!(wrong_verifier_err, McpError::Auth(ref msg) if msg.contains("400") && msg.contains("invalid_grant")),
        "unexpected wrong verifier error: {wrong_verifier_err:?}"
    );

    // 3. Matching code + verifier succeeds and yields expected tokens.
    let token = exchange_oauth_code(&client, &oauth, &code, &pkce.code_verifier)
        .await
        .expect("valid PKCE token exchange");
    assert_eq!(token.access_token, "eaa-access-token-ok");
    assert_eq!(token.token_type.as_deref(), Some("Bearer"));
    assert_eq!(token.refresh_token.as_deref(), Some("eaa-refresh-token-ok"));
    assert_eq!(token.expires_in, Some(3600));

    // 4. Replaying an already consumed authorization code must fail.
    let replay_err = exchange_oauth_code(&client, &oauth, &code, &pkce.code_verifier)
        .await
        .expect_err("replayed authorization code must fail");
    assert!(matches!(replay_err, McpError::Auth(_)));

    let token_calls_before_tampered = server.state.lock().expect("state lock").token_requests.len();
    assert_eq!(token_calls_before_tampered, 3);

    // 5. Mismatched callback state must be rejected before any token exchange call.
    let tampered_oauth = OAuthConfig {
        auth_url: format!("{}/authorize-tampered", server.base_url),
        ..oauth.clone()
    };
    let tampered_auth_url =
        build_authorize_url(&tampered_oauth, &pkce).expect("build tampered authorize url");
    let tampered_resp = no_redirect_client
        .get(&tampered_auth_url)
        .send()
        .await
        .expect("GET /authorize-tampered");
    assert_eq!(tampered_resp.status(), reqwest::StatusCode::FOUND);
    let tampered_location = tampered_resp
        .headers()
        .get("location")
        .expect("tampered Location header")
        .to_str()
        .expect("tampered Location utf8");
    let tampered_callback_url = Url::parse(tampered_location).expect("parse tampered callback");

    let state_err = verify_callback_state(&tampered_callback_url, &pkce.state)
        .expect_err("mismatched state must be rejected");
    assert!(
        state_err.contains("state mismatch") && state_err.contains("tampered-csrf-state"),
        "unexpected state mismatch error: {state_err}"
    );
    assert_eq!(
        server.state.lock().expect("state lock").token_requests.len(),
        token_calls_before_tampered,
        "mismatched state must prevent sending token exchange request"
    );
}

#[tokio::test]
async fn crash_recovery_restores_sqlite_checkpoint_and_prevents_duplicate_execution() {
    let tmp = TempDir::new().expect("tempdir");
    let data_dir = tmp.path().join("data");

    let plan = ExecutionPlan {
        task_summary: "Complete quarterly reconciliation report".to_string(),
        steps: vec![
            "Load invoices".to_string(),
            "Cross-check totals".to_string(),
            "Write final summary".to_string(),
        ],
        target_domains: vec!["word".to_string(), "excel".to_string()],
    };
    let handoff = json!({
        "handoff_no": 2,
        "turn_step_at_handoff": 3,
        "original_goal": "Complete quarterly reconciliation report",
        "completed_actions": ["loaded_invoices", "verified_totals"],
        "active_handles": ["doc_q4_reconcile"],
        "artifacts_written": ["scratch/mid_flight.tmp"],
        "failed_approaches": [],
        "remaining_guidance": "Produce final executive summary"
    });
    let expected_tools = vec![
        "word__write_report".to_string(),
        "excel__read_range".to_string(),
    ];
    let expected_temp_files = vec!["scratch/mid_flight.tmp".to_string()];
    let expected_doc_ids = vec!["doc-alpha-01".to_string()];

    // Phase 1: create mid-flight paused job & checkpoint on SQLite, then drop runtime to simulate crash.
    let (job_id, saved_checkpoint_id) = {
        let rt1 = AgentRuntime::open(Some(data_dir.clone())).expect("open rt1");
        rt1.update_config(|cfg| {
            cfg.llm.provider = "scripted".to_string();
        })
        .expect("set scripted provider on rt1");

        let job_id = rt1
            .chat_send(
                "Finish quarterly reconciliation report from saved checkpoint",
                None,
                None,
                Some("scripted"),
            )
            .expect("chat_send");

        let mut job = rt1.storage().get_job(&job_id).expect("get_job");
        job.status = JobStatus::Paused;
        job.step_count = 3;
        rt1.storage().update_job(&job).expect("update_job paused");

        let cp = NewTaskCheckpoint::new(&job_id, 3, "paused")
            .with_doc_ids(&expected_doc_ids)
            .expect("with_doc_ids")
            .with_plan(&plan)
            .expect("with_plan")
            .with_active_session_tools(&expected_tools)
            .expect("with_active_session_tools")
            .with_temp_files(&expected_temp_files)
            .expect("with_temp_files")
            .with_handoff_state(&handoff)
            .expect("with_handoff_state");
        let saved = rt1
            .storage()
            .save_task_checkpoint(&cp)
            .expect("save_task_checkpoint");
        (job_id, saved.id)
    };

    // Phase 2: restart with a completely fresh AgentRuntime backed by the same SQLite directory.
    let rt2 = AgentRuntime::open(Some(data_dir)).expect("open rt2 after crash");
    rt2.update_config(|cfg| {
        cfg.llm.provider = "scripted".to_string();
    })
    .expect("set scripted provider on rt2");

    let restored_job = rt2.storage().get_job(&job_id).expect("get restored job");
    assert_eq!(restored_job.status, JobStatus::Paused);
    assert_eq!(restored_job.step_count, 3);

    let restored_cp = rt2
        .storage()
        .get_latest_task_checkpoint(&job_id)
        .expect("get_latest_task_checkpoint")
        .expect("checkpoint must survive restart");
    assert_eq!(restored_cp.id, saved_checkpoint_id);
    assert_eq!(restored_cp.step_index, 3);
    assert_eq!(restored_cp.status, "paused");
    assert_eq!(restored_cp.parse_plan().expect("parse_plan"), Some(plan.clone()));
    assert_eq!(
        restored_cp
            .parse_active_session_tools()
            .expect("parse_active_session_tools"),
        expected_tools
    );
    assert_eq!(
        restored_cp.parse_temp_files().expect("parse_temp_files"),
        expected_temp_files
    );
    assert_eq!(
        restored_cp.parse_doc_ids().expect("parse_doc_ids"),
        expected_doc_ids
    );
    assert_eq!(
        restored_cp
            .parse_handoff_state()
            .expect("parse_handoff_state"),
        Some(handoff.clone())
    );

    // Phase 3: verify duplicate execution prevention while a JobRunGuard is held.
    let guard = rt2
        .try_acquire_job_guard(&job_id)
        .expect("acquire initial job guard");
    assert!(rt2.is_job_locked(&job_id));

    let dup_guard_err = rt2
        .try_acquire_job_guard(&job_id)
        .err()
        .expect("second guard must fail");
    assert!(
        dup_guard_err.to_string().contains(&job_id),
        "unexpected duplicate guard error: {dup_guard_err}"
    );

    let dup_resume_err = rt2
        .resume_from_checkpoint(&job_id)
        .await
        .expect_err("concurrent resume_from_checkpoint must be rejected");
    assert!(
        dup_resume_err.to_string().contains(&job_id),
        "unexpected duplicate resume error: {dup_resume_err}"
    );
    assert_eq!(
        rt2.storage().get_job(&job_id).expect("get_job after dup").status,
        JobStatus::Paused,
        "rejected duplicate resume must not corrupt job status"
    );

    // Phase 4: resume with the acquired guard and verify restored completion state.
    let resumed = rt2
        .resume_from_checkpoint_with_guard(&job_id, guard)
        .await
        .expect("resume_from_checkpoint_with_guard");
    assert_eq!(resumed.status, JobStatus::Completed);
    assert_eq!(resumed.last_error, None);
    assert!(!rt2.is_job_locked(&job_id));

    let latest_after = rt2
        .storage()
        .get_latest_task_checkpoint(&job_id)
        .expect("get_latest_task_checkpoint after resume")
        .expect("checkpoint row must exist after resume");
    assert_eq!(latest_after.status, "completed");
    assert_eq!(
        latest_after.parse_plan().expect("parse_plan after resume"),
        Some(plan.clone())
    );
    assert_eq!(
        latest_after
            .parse_temp_files()
            .expect("parse_temp_files after resume"),
        expected_temp_files
    );
    let latest_handoff = latest_after
        .parse_handoff_state()
        .expect("parse_handoff after resume")
        .expect("completed checkpoint must store SessionHandoffPacket");
    assert_eq!(latest_handoff["jobId"].as_str(), Some(job_id.as_str()));
    assert!(
        latest_handoff["summary"]
            .as_str()
            .is_some_and(|s| s.contains("status=completed")),
        "expected completed SessionHandoffPacket summary, got {latest_handoff}"
    );
    // Original paused snapshot stays preserved in the append-only checkpoints table.
    let history = rt2
        .storage()
        .list_task_checkpoints(&job_id)
        .expect("list_task_checkpoints after resume");
    let original_snapshot = history
        .iter()
        .find(|cp| cp.id == saved_checkpoint_id)
        .expect("original paused checkpoint row must be preserved");
    assert_eq!(original_snapshot.status, "paused");
    assert_eq!(
        original_snapshot
            .parse_handoff_state()
            .expect("parse_handoff original"),
        Some(handoff.clone())
    );
    assert_eq!(
        original_snapshot
            .parse_active_session_tools()
            .expect("parse_tools original"),
        expected_tools
    );
    assert_eq!(
        original_snapshot
            .parse_doc_ids()
            .expect("parse_doc_ids original"),
        expected_doc_ids
    );

    // Phase 5: desktop checkpoint view shows completed/non-resumable and rejects duplicate resume.
    let state = AppState::new(rt2);
    let cps = list_task_checkpoints_impl(&state, Some(job_id.clone()))
        .expect("list_task_checkpoints_impl");
    assert!(!cps.is_empty());
    assert!(
        cps.iter().all(|cp| !cp.resumable),
        "all checkpoints for completed job must be non-resumable"
    );
    assert!(
        cps.iter().any(|cp| cp.status == "completed"),
        "expected completed checkpoint row after resume"
    );
    assert!(
        resume_task_checkpoint_impl(&state, None, job_id)
            .await
            .is_err(),
        "completed job must not be resumed again via desktop IPC"
    );
}
