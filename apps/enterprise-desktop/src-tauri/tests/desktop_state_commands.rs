use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use agent_llm::ScriptedProvider;
use agent_runtime::AgentRuntime;
use agent_storage::{
    ExecutionPlan, FrictionSignalKind, NewRoutingProposal, NewTaskCheckpoint,
    RoutingProposalStatus,
};
use agent_types::{
    Approval, ApprovalDecision, ApprovalKind, GatewayRouteConfig, HitlLevel, JobStatus,
    McpServerConfig, PermissionTier,
};
use enterprise_desktop_lib::commands::{
    SaveSettingsInput, delete_conversation_impl, save_settings_with_state_impl,
};
use enterprise_desktop_lib::desktop_v2::{
    approve_destructive_action_impl, approve_improvement_proposal_impl, diagnose_tool_routing_impl,
    export_optimization_pack_impl, get_llm_gateway_status_impl, get_session_history_impl,
    import_optimization_pack_impl, inspect_mcp_processes_impl, list_improvement_proposals_impl,
    list_synced_tools_impl, list_task_checkpoints_impl, preview_optimization_pack_impl,
    probe_local_readiness_impl, reject_improvement_proposal_impl, resume_task_checkpoint_impl,
    revert_last_improvement_impl, rollback_snapshot_impl, send_message_impl,
    switch_llm_route_impl, sync_mcp_tools_impl,
};
use enterprise_desktop_lib::state::{AgentStreamEvent, AppState};
use llm_gateway::{CallRecord, ProviderKind};
use mcp_router::{EmbedderCompatibility, MergeMode, ToolDiffKind, ToolOverrides};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::broadcast;

fn mock_craft_bin() -> PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let exe_name = if cfg!(windows) {
            "mock-craft-mcp.exe"
        } else {
            "mock-craft-mcp"
        };
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let workspace_root = crate_dir
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
            .expect("workspace root")
            .to_path_buf();
        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace_root.join("target"));
        let candidate = target_dir.join("debug").join(exe_name);
        if !candidate.exists() {
            let status = Command::new("cargo")
                .args(["build", "-p", "mock-craft-mcp"])
                .current_dir(&workspace_root)
                .status()
                .expect("build mock-craft-mcp");
            assert!(status.success(), "cargo build -p mock-craft-mcp failed");
        }
        assert!(
            candidate.exists(),
            "mock-craft-mcp binary missing at {}",
            candidate.display()
        );
        candidate
    })
    .clone()
}

fn mock_servers_config(
    tmp: &TempDir,
    bin: &Path,
    apps: &[&str],
) -> BTreeMap<String, McpServerConfig> {
    // Copy mock-craft-mcp to a non-"mock-craft-mcp" binary name because
    // `repair_mcp_servers_with_policy` strips legacy non-business `mock-craft-mcp` stems.
    let exe_name = if cfg!(windows) {
        "test-craft-mcp.exe"
    } else {
        "test-craft-mcp"
    };
    let test_bin = tmp.path().join(exe_name);
    if !test_bin.exists() {
        fs::copy(bin, &test_bin).expect("copy mock-craft-mcp to test-craft-mcp");
    }
    let mut map = BTreeMap::new();
    for app in apps {
        map.insert(
            (*app).to_string(),
            McpServerConfig::stdio(
                test_bin.to_string_lossy().to_string(),
                vec!["--app".to_string(), (*app).to_string()],
            ),
        );
    }
    map
}

fn open_scripted_state(tmp: &TempDir, servers: BTreeMap<String, McpServerConfig>) -> Arc<AppState> {
    let rt = AgentRuntime::open(Some(tmp.path().join("data"))).expect("open AgentRuntime");
    rt.update_config(|cfg| {
        cfg.llm.provider = "scripted".to_string();
        cfg.setup.completed = true;
        cfg.mcp.servers = servers;
    })
    .expect("update config");
    Arc::new(AppState::new(rt))
}

async fn collect_until<F>(
    rx: &mut broadcast::Receiver<AgentStreamEvent>,
    timeout_dur: Duration,
    mut stop: F,
) -> Vec<AgentStreamEvent>
where
    F: FnMut(&AgentStreamEvent) -> bool,
{
    let mut collected = Vec::new();
    let deadline = tokio::time::Instant::now() + timeout_dur;
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let rem = deadline - now;
        match tokio::time::timeout(rem, rx.recv()).await {
            Ok(Ok(ev)) => {
                let done = stop(&ev);
                collected.push(ev);
                if done {
                    break;
                }
            }
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
            Ok(Err(broadcast::error::RecvError::Closed)) | Err(_) => break,
        }
    }
    collected
}

async fn spawn_mock_openai_server(
    handler: impl Fn(String) -> Value + Send + Sync + 'static,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock openai server");
    let addr = listener.local_addr().expect("local_addr");
    let handler = Arc::new(handler);
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let h = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 65536];
                let mut total = 0usize;
                let mut body_start = 0usize;
                let mut content_len = 0usize;
                loop {
                    let Ok(n) = socket.read(&mut buf[total..]).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    total += n;
                    let text = String::from_utf8_lossy(&buf[..total]);
                    if let Some(hdr_end) = text.find("\r\n\r\n") {
                        body_start = hdr_end + 4;
                        let headers = &text[..hdr_end];
                        content_len = headers
                            .lines()
                            .find_map(|line| {
                                let (k, v) = line.split_once(':')?;
                                if k.trim().eq_ignore_ascii_case("content-length") {
                                    v.trim().parse::<usize>().ok()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(0);
                        if total >= body_start + content_len {
                            break;
                        }
                    }
                }
                let req_body = String::from_utf8_lossy(
                    &buf[body_start..total.min(body_start + content_len)],
                )
                .to_string();
                let body_val = h(req_body);
                let payload = serde_json::to_string(&body_val).unwrap_or_default();
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = socket.write_all(http.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (format!("http://{addr}"), handle)
}

fn assert_zero_sqlite_tool_tables(state: &AppState) {
    const ALLOWED_SYSTEM_TOOL_OBJECTS: &[&str] = &[
        "mcp_tools",
        "sqlite_autoindex_mcp_tools_1",
        "idx_mcp_tools_app",
        "idx_mcp_tools_domain_action",
        "tool_embeddings",
        "sqlite_autoindex_tool_embeddings_1",
        "idx_tool_embeddings_app",
        "idx_tool_embeddings_scope",
    ];
    const FORBIDDEN_KNOWLEDGE_TABLES_IN_SYSTEM_DB: &[&str] = &[
        "knowledge_chunks",
        "knowledge_fts",
        "knowledge_embeddings",
        "document_chunks",
        "chunks_fts",
        "chunks_vec",
    ];

    let (unexpected_tool_objects, leaked_knowledge_objects): (Vec<String>, Vec<String>) = state
        .runtime
        .storage()
        .with_conn(|conn| {
            let mut tool_stmt =
                conn.prepare("SELECT name FROM sqlite_master WHERE lower(name) LIKE '%tool%'")?;
            let tool_rows = tool_stmt.query_map([], |r| r.get::<_, String>(0))?;
            let mut unexpected_tools = Vec::new();
            for row in tool_rows {
                let name = row?;
                if !ALLOWED_SYSTEM_TOOL_OBJECTS.contains(&name.as_str()) {
                    unexpected_tools.push(name);
                }
            }

            let mut kb_stmt = conn.prepare("SELECT name FROM sqlite_master")?;
            let kb_rows = kb_stmt.query_map([], |r| r.get::<_, String>(0))?;
            let mut leaked_kb = Vec::new();
            for row in kb_rows {
                let name = row?;
                let lower = name.to_ascii_lowercase();
                if FORBIDDEN_KNOWLEDGE_TABLES_IN_SYSTEM_DB
                    .iter()
                    .any(|forbidden| {
                        lower == *forbidden || lower.starts_with(&format!("{forbidden}_"))
                    })
                {
                    leaked_kb.push(name);
                }
            }

            Ok((unexpected_tools, leaked_kb))
        })
        .expect("query system sqlite_master");

    assert!(
        unexpected_tool_objects.is_empty(),
        "expected only allowlisted Phase 2 introspection *tool* objects in eaa_system.db, found unexpected: {unexpected_tool_objects:?}"
    );
    assert!(
        leaked_knowledge_objects.is_empty(),
        "expected zero knowledge tables in eaa_system.db, found: {leaked_knowledge_objects:?}"
    );

    if state.runtime.paths().knowledge_db_path.exists() {
        let knowledge_tool_objects: Vec<String> = state
            .runtime
            .knowledge_store()
            .with_conn(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT name FROM sqlite_master WHERE lower(name) LIKE '%tool%' OR lower(name) = 'mcp_tools'",
                )?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                let mut names = Vec::new();
                for row in rows {
                    names.push(row?);
                }
                Ok(names)
            })
            .expect("query knowledge sqlite_master");
        assert!(
            knowledge_tool_objects.is_empty(),
            "expected zero SQLite objects containing 'tool' or 'mcp_tools' in eaa_knowledge.db, found: {knowledge_tool_objects:?}"
        );
    }
}

#[tokio::test]
async fn send_message_impl_streams_events_and_populates_session_history() {
    let tmp = TempDir::new().expect("tempdir");
    let state = open_scripted_state(&tmp, BTreeMap::new());
    let mut rx = state.subscribe();

    let resp = send_message_impl(
        &state,
        None,
        "Xin chào hãy kiểm tra trạng thái công việc".to_string(),
        None,
        None,
        None,
    )
    .await
    .expect("send_message_impl");
    assert!(!resp.job_id.is_empty());

    let events = collect_until(&mut rx, Duration::from_secs(5), |ev| {
        matches!(
            ev,
            AgentStreamEvent::StatusChanged { status, .. }
                if status == "completed" || status == "failed"
        )
    })
    .await;

    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentStreamEvent::StatusChanged { status, .. } if status == "completed"
        )),
        "expected completed StatusChanged event, got {events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentStreamEvent::Thought { role, content, .. }
                if role == "assistant" && !content.trim().is_empty()
        )),
        "expected assistant Thought event, got {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentStreamEvent::TokenUsage { total_tokens, .. } if *total_tokens > 0)),
        "expected TokenUsage event, got {events:?}"
    );

    let history = get_session_history_impl(&state, resp.job_id.clone()).expect("session history");
    assert_eq!(history.session_id, resp.job_id);
    assert_eq!(history.job.status, JobStatus::Completed);
    assert!(!history.chat_logs.is_empty());
    assert!(history.pending_approval.is_none());
}

#[tokio::test]
async fn sync_list_diagnose_and_inspect_mcp_processes_work_without_sqlite_tool_tables() {
    let tmp = TempDir::new().expect("tempdir");
    let bin = mock_craft_bin();
    let state = open_scripted_state(&tmp, mock_servers_config(&tmp, &bin, &["word", "grid", "mail"]));

    let report = sync_mcp_tools_impl(&state, None, None, None, None)
        .await
        .expect("sync_mcp_tools_impl");
    assert!(report.total_tools >= 6);
    assert!(state.runtime.paths().tools_index_path.exists());
    assert_zero_sqlite_tool_tables(&state);

    // Clear in-memory ToolRegistry to confirm list_synced_tools_impl reloads from tools_index.bin
    {
        let registry_arc = state.runtime.tool_registry();
        let mut guard = registry_arc.write().expect("write tool_registry");
        *guard = mcp_router::ToolRegistry::build_from_tools(
            Vec::new(),
            state.runtime.embedder().as_ref(),
        )
        .expect("empty registry");
    }

    let inv = list_synced_tools_impl(&state, Some("excel".to_string()), Some("sheet".to_string()))
        .expect("list_synced_tools_impl");
    assert_eq!(inv.total_tools, report.total_tools);
    assert!(inv.index_size_bytes > 0);
    assert!(!inv.tools.is_empty());
    assert!(inv.tools.iter().all(|t| t.server_id == "grid"));

    let diag = diagnose_tool_routing_impl(
        &state,
        "write markdown executive report".to_string(),
        Some(5),
        Some("word".to_string()),
    )
    .expect("diagnose_tool_routing_impl");
    assert!(!diag.report.rows.is_empty());
    assert!(diag.formatted_table.contains("word__write_report"));

    // Spawn one real MCP process so inspect_mcp_processes_impl observes a live PID
    let _ = state
        .runtime
        .mcp_arc()
        .call_tool("mail__read_inbox", json!({}))
        .await
        .expect("call mail__read_inbox");

    let procs = inspect_mcp_processes_impl(&state)
        .await
        .expect("inspect_mcp_processes_impl");
    let mail_proc = procs
        .iter()
        .find(|p| p.server_id == "mail")
        .expect("mail process row");
    assert!(mail_proc.alive);
    assert!(mail_proc.pid.is_some());
    assert_eq!(mail_proc.ping_ok, Some(true));
    assert!(mail_proc.synced_tool_count >= 4);
    if cfg!(any(target_os = "windows", target_os = "linux")) {
        assert!(
            mail_proc.memory_kb.is_some(),
            "expected OS memory_kb on Windows/Linux"
        );
    }

    state.runtime.mcp_arc().shutdown_all().await;
    assert_zero_sqlite_tool_tables(&state);
}

#[tokio::test]
async fn require_approval_destructive_approve_and_rollback_restore_file_contents() {
    let tmp = TempDir::new().expect("tempdir");
    let bin = mock_craft_bin();
    let state = open_scripted_state(&tmp, mock_servers_config(&tmp, &bin, &["word", "mail"]));

    let _ = sync_mcp_tools_impl(&state, None, None, None, None)
        .await
        .expect("sync tools");

    // Create two jobs first so we know each job's isolated workspace directory
    let job_id_1 = state
        .runtime
        .chat_send("Init approve workspace", None, None, Some("scripted"))
        .expect("seed job 1");
    let ws1 = PathBuf::from(
        state
            .runtime
            .storage()
            .get_job(&job_id_1)
            .expect("get job 1")
            .workspace,
    );
    let table_csv_1 = ws1.join("summary.csv");
    fs::write(&table_csv_1, "item,qty\nServer,2\n").expect("write summary.csv 1");
    let target_approve = ws1.join("approve_report.md");
    fs::write(&target_approve, "ORIGINAL APPROVE REPORT\n").expect("write approve_report.md");

    let job_id_2 = state
        .runtime
        .chat_send("Init rollback workspace", None, None, Some("scripted"))
        .expect("seed job 2");
    let ws2 = PathBuf::from(
        state
            .runtime
            .storage()
            .get_job(&job_id_2)
            .expect("get job 2")
            .workspace,
    );
    let table_csv_2 = ws2.join("summary.csv");
    fs::write(&table_csv_2, "item,qty\nServer,2\n").expect("write summary.csv 2");
    let target_rollback = ws2.join("rollback_report.md");
    let original_rb_bytes = "ORIGINAL ROLLBACK REPORT CONTENT\nDO NOT LOSE THIS\n";
    fs::write(&target_rollback, original_rb_bytes).expect("write rollback_report.md");

    let target_approve_s = target_approve.to_string_lossy().to_string();
    let table_csv_1_s = table_csv_1.to_string_lossy().to_string();
    let target_rollback_s = target_rollback.to_string_lossy().to_string();
    let table_csv_2_s = table_csv_2.to_string_lossy().to_string();

    let (mock_url, server_handle) = spawn_mock_openai_server(move |req_body| {
        let is_rollback = req_body.contains("kiểm toán") || req_body.contains("audit@acme.example");
        let has_sent_mail = req_body.contains("call_send_1") || req_body.contains("call_send_2");
        let has_written_report =
            req_body.contains("call_write_1") || req_body.contains("call_write_2");

        if is_rollback {
            if has_written_report {
                json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": "Requesting approval to send rollback test email.",
                            "tool_calls": [{
                                "id": "call_send_2",
                                "type": "function",
                                "function": {
                                    "name": "mail__send",
                                    "arguments": serde_json::to_string(&json!({
                                        "to": "audit@acme.example",
                                        "subject": "Audit",
                                        "body": "Draft"
                                    })).unwrap_or_default()
                                }
                            }]
                        }
                    }],
                    "usage": { "prompt_tokens": 65, "completion_tokens": 20 }
                })
            } else {
                json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": "Updating rollback report draft.",
                            "tool_calls": [{
                                "id": "call_write_2",
                                "type": "function",
                                "function": {
                                    "name": "word__write_report",
                                    "arguments": serde_json::to_string(&json!({
                                        "output": target_rollback_s,
                                        "title": "Overwritten Draft",
                                        "summary": "Mutated content",
                                        "table_path": table_csv_2_s
                                    })).unwrap_or_default()
                                }
                            }]
                        }
                    }],
                    "usage": { "prompt_tokens": 45, "completion_tokens": 20 }
                })
            }
        } else if has_sent_mail {
            json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": "Email sent successfully after approval."
                    }
                }],
                "usage": { "prompt_tokens": 90, "completion_tokens": 15 }
            })
        } else if has_written_report {
            json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": "Requesting approval to send outbound email.",
                        "tool_calls": [{
                            "id": "call_send_1",
                            "type": "function",
                            "function": {
                                "name": "mail__send",
                                "arguments": serde_json::to_string(&json!({
                                    "to": "cfo@acme.example",
                                    "subject": "Q4 Executive Report",
                                    "body": "Please find attached."
                                })).unwrap_or_default()
                            }
                        }]
                    }
                }],
                "usage": { "prompt_tokens": 70, "completion_tokens": 25 }
            })
        } else {
            json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": "Writing executive report before email.",
                        "tool_calls": [{
                            "id": "call_write_1",
                            "type": "function",
                            "function": {
                                "name": "word__write_report",
                                "arguments": serde_json::to_string(&json!({
                                    "output": target_approve_s,
                                    "title": "Q4 Report",
                                    "summary": "Updated report",
                                    "table_path": table_csv_1_s
                                })).unwrap_or_default()
                            }
                        }]
                    }
                }],
                "usage": { "prompt_tokens": 50, "completion_tokens": 20 }
            })
        }
    })
    .await;
    state
        .runtime
        .update_config(|cfg| {
            cfg.llm.provider = "openai".to_string();
            cfg.llm.base_url = mock_url.clone();
            cfg.llm.model = "gpt-4o-mini".to_string();
            cfg.policy
                .tool_tiers
                .insert("mail__send".to_string(), PermissionTier::ExternalSideEffect);
        })
        .expect("configure openai mock");

    // Job 1: RequireApproval + approve_destructive_action_impl
    let mut rx1 = state.subscribe();
    let send1 = send_message_impl(
        &state,
        None,
        "Tạo báo cáo Word và gửi email cho CFO".to_string(),
        Some(job_id_1.clone()),
        None,
        None,
    )
    .await
    .expect("send_message_impl job 1");

    let events1 = collect_until(&mut rx1, Duration::from_secs(10), |ev| {
        matches!(ev, AgentStreamEvent::RequireApproval { .. })
    })
    .await;

    let req_ev = events1
        .iter()
        .find_map(|ev| match ev {
            AgentStreamEvent::RequireApproval {
                tool_name,
                approval_kind,
                is_destructive,
                snapshots,
                ..
            } => Some((
                tool_name.clone(),
                *approval_kind,
                *is_destructive,
                snapshots.clone(),
            )),
            _ => None,
        })
        .expect("expected RequireApproval event");
    assert_eq!(req_ev.0, "mail__send");
    assert_eq!(req_ev.1, ApprovalKind::ExternalAction);
    assert!(req_ev.2, "expected is_destructive=true for mail__send");
    assert!(
        !req_ev.3.is_empty(),
        "expected pre-execution SnapshotRecord in RequireApproval"
    );

    let hist1 = get_session_history_impl(&state, send1.job_id.clone()).expect("session history 1");
    let pending = hist1
        .pending_approval
        .expect("expected pending_approval in session history");
    assert_eq!(pending.approval_kind, ApprovalKind::ExternalAction);
    assert!(pending.is_destructive);
    assert!(!pending.snapshots.is_empty());

    let mut rx1_approve = state.subscribe();
    let approved_job = approve_destructive_action_impl(
        &state,
        None,
        send1.job_id.clone(),
        Some("Approved by QA".to_string()),
    )
    .await
    .expect("approve_destructive_action_impl");
    assert_eq!(approved_job.status, JobStatus::Executing);

    let approve_events = collect_until(&mut rx1_approve, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            AgentStreamEvent::StatusChanged { job_id, status, .. }
                if job_id == &send1.job_id && (status == "completed" || status == "failed")
        )
    })
    .await;
    assert!(
        approve_events.iter().any(|e| matches!(
            e,
            AgentStreamEvent::StatusChanged { status, .. } if status == "completed"
        )),
        "expected completed StatusChanged after non-blocking approve, got {approve_events:?}"
    );
    let final_approved_job = state
        .runtime
        .storage()
        .get_job(&send1.job_id)
        .expect("get completed approved job");
    assert_eq!(final_approved_job.status, JobStatus::Completed);

    // Job 2: rollback_snapshot_impl restores original file contents
    let mut rx2 = state.subscribe();
    let send2 = send_message_impl(
        &state,
        None,
        "Tạo báo cáo Word và gửi email kiểm toán".to_string(),
        Some(job_id_2.clone()),
        None,
        None,
    )
    .await
    .expect("send_message_impl job 2");

    let events2 = collect_until(&mut rx2, Duration::from_secs(10), |ev| {
        matches!(ev, AgentStreamEvent::RequireApproval { .. })
    })
    .await;
    assert!(
        events2
            .iter()
            .any(|e| matches!(e, AgentStreamEvent::RequireApproval { .. }))
    );

    let hist2 = get_session_history_impl(&state, send2.job_id.clone()).expect("session history 2");
    let mutated_contents =
        fs::read_to_string(&target_rollback).expect("read mutated rollback_report.md");
    assert_ne!(
        mutated_contents, original_rb_bytes,
        "expected word__write_report to mutate file before rollback; steps={:?}, snapshots={:?}",
        hist2.detail.steps, hist2.detail.snapshots
    );

    let rb_resp = rollback_snapshot_impl(
        &state,
        None,
        send2.job_id.clone(),
        Some(true),
        Some("Rejected and rolled back".to_string()),
    )
    .expect("rollback_snapshot_impl");
    assert_eq!(rb_resp.job_id, send2.job_id);
    assert_eq!(rb_resp.status, "rolled_back");
    assert!(!rb_resp.restored_files.is_empty());

    let restored_contents =
        fs::read_to_string(&target_rollback).expect("read restored rollback_report.md");
    assert_eq!(
        restored_contents, original_rb_bytes,
        "expected rollback_snapshot_impl to restore original file bytes"
    );

    state.runtime.mcp_arc().shutdown_all().await;
    server_handle.abort();
}

#[test]
fn llm_gateway_status_and_switch_llm_route_manage_routes_and_ledger() {
    let tmp = TempDir::new().expect("tempdir");
    let state = open_scripted_state(&tmp, BTreeMap::new());

    state
        .runtime
        .update_config(|cfg| {
            cfg.gateway.enabled = true;
            cfg.gateway.primary_route = Some("openai-main".to_string());
            cfg.gateway.fallback_routes = vec!["anthropic-backup".to_string()];
            cfg.gateway.routes = vec![
                GatewayRouteConfig {
                    id: "openai-main".to_string(),
                    provider: "openai".to_string(),
                    base_url: Some("https://api.openai.com".to_string()),
                    model: "gpt-4o-mini".to_string(),
                    api_key_env: Some("MISSING_OPENAI_TEST_KEY".to_string()),
                    ..Default::default()
                },
                GatewayRouteConfig {
                    id: "anthropic-backup".to_string(),
                    provider: "anthropic".to_string(),
                    base_url: Some("https://api.anthropic.com".to_string()),
                    model: "claude-sonnet-4-20250514".to_string(),
                    api_key_env: Some("MISSING_ANTHROPIC_TEST_KEY".to_string()),
                    ..Default::default()
                },
            ];
            cfg.llm.provider = "openai".to_string();
            cfg.llm.model = "gpt-4o-mini".to_string();
        })
        .expect("configure gateway routes");
    state.set_active_route_id(Some("openai-main".to_string()));

    state.usage_ledger.record(CallRecord {
        timestamp: chrono::Utc::now(),
        provider_id: "openai-main".to_string(),
        provider_kind: ProviderKind::OpenAiCompatible,
        model: "gpt-4o-mini".to_string(),
        prompt_tokens: 120,
        completion_tokens: 45,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        cost_usd: 0.0025,
        cost_label: None,
        latency_ms: 120,
        success: true,
        fallback_used: false,
        error: None,
    });

    let status = get_llm_gateway_status_impl(&state).expect("get_llm_gateway_status_impl");
    assert!(status.gateway_enabled);
    assert_eq!(status.active_route_id.as_deref(), Some("openai-main"));
    assert_eq!(status.active_provider, "openai");
    assert_eq!(status.routes.len(), 2);
    assert_eq!(status.fallback_routes, vec!["anthropic-backup"]);
    assert_eq!(status.total_input_tokens, 120);
    assert_eq!(status.total_output_tokens, 45);
    assert!((status.total_cost_usd - 0.0025).abs() < 1e-9);
    assert_eq!(status.ledger_calls, 1);

    let switched = switch_llm_route_impl(
        &state,
        "anthropic-backup".to_string(),
        Some("claude-3-5-haiku-latest".to_string()),
    )
    .expect("switch_llm_route_impl");
    assert_eq!(switched.active_route_id.as_deref(), Some("anthropic-backup"));
    assert_eq!(switched.active_provider, "anthropic");
    assert_eq!(switched.active_model, "claude-3-5-haiku-latest");
    assert_eq!(
        state.active_route_id().as_deref(),
        Some("anthropic-backup")
    );
    let cfg_after = state.runtime.config_snapshot();
    assert_eq!(
        cfg_after.gateway.primary_route.as_deref(),
        Some("anthropic-backup")
    );
    assert_eq!(cfg_after.llm.provider, "anthropic");
    assert_eq!(cfg_after.llm.model, "claude-3-5-haiku-latest");
}

#[tokio::test]
async fn list_task_checkpoints_and_resume_emit_plan_and_checkpoint_progress() {
    let tmp = TempDir::new().expect("tempdir");
    let state = open_scripted_state(&tmp, BTreeMap::new());

    let job_id = state
        .runtime
        .chat_send("Resume paused checkpoint task", None, None, Some("scripted"))
        .expect("chat_send");

    // Pause job and persist a structured checkpoint with ExecutionPlan & handoff state
    let mut job = state.runtime.storage().get_job(&job_id).expect("get_job");
    job.status = JobStatus::Paused;
    job.step_count = 2;
    state.runtime.storage().update_job(&job).expect("update_job");

    let plan = ExecutionPlan {
        task_summary: "Complete quarterly summary".to_string(),
        steps: vec![
            "Inspect source files".to_string(),
            "Generate final answer".to_string(),
        ],
        target_domains: vec!["word".to_string()],
    };
    let cp = NewTaskCheckpoint::new(&job_id, 2, "paused")
        .with_plan(&plan)
        .expect("with_plan")
        .with_active_session_tools(&["word__write_report".to_string()])
        .expect("with_tools")
        .with_temp_files(&["scratch/step_1.txt".to_string()])
        .expect("with_temp_files")
        .with_handoff_state(&json!({ "summary": "Ready for step 2" }))
        .expect("with_handoff");
    state
        .runtime
        .storage()
        .save_task_checkpoint(&cp)
        .expect("save_task_checkpoint");

    // Ensure ScriptedProvider type reference links cleanly too
    let _check_scripted: fn(Vec<agent_llm::ChatResponse>) -> ScriptedProvider =
        ScriptedProvider::new;

    let all_cps = list_task_checkpoints_impl(&state, None).expect("list_task_checkpoints(None)");
    let item = all_cps
        .iter()
        .find(|c| c.task_id == job_id)
        .expect("checkpoint item");
    assert!(item.resumable);
    assert!(item.has_handoff);
    assert_eq!(item.step_index, 2);
    assert_eq!(item.plan.as_ref(), Some(&plan));
    assert_eq!(item.active_session_tools, vec!["word__write_report"]);
    assert_eq!(item.temp_files, vec!["scratch/step_1.txt"]);

    let filtered_cps =
        list_task_checkpoints_impl(&state, Some(job_id.clone())).expect("list by task_id");
    assert_eq!(filtered_cps.len(), 1);

    let mut rx = state.subscribe();
    let resumed = resume_task_checkpoint_impl(&state, None, job_id.clone())
        .await
        .expect("resume_task_checkpoint_impl");
    assert_eq!(resumed.status, JobStatus::Executing);

    let events = collect_until(&mut rx, Duration::from_secs(5), |ev| {
        matches!(
            ev,
            AgentStreamEvent::StatusChanged { status, .. }
                if status == "completed" || status == "failed"
        )
    })
    .await;
    let final_resumed = state
        .runtime
        .storage()
        .get_job(&job_id)
        .expect("get completed resumed job");
    assert_eq!(final_resumed.status, JobStatus::Completed);

    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentStreamEvent::PlanCommitted { plan: p, .. } if p == &plan
        )),
        "expected PlanCommitted event on resume, got {events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentStreamEvent::CheckpointProgress { status, .. } if status == "completed"
        )),
        "expected CheckpointProgress event on resume, got {events:?}"
    );
    assert_zero_sqlite_tool_tables(&state);
}

#[tokio::test]
async fn session9_one_click_self_tuning_approve_hot_reload_and_revert() {
    let tmp = TempDir::new().expect("tempdir");
    let bin = mock_craft_bin();
    let state = open_scripted_state(&tmp, mock_servers_config(&tmp, &bin, &["word", "grid", "mail"]));

    let report = sync_mcp_tools_impl(&state, None, None, None, None)
        .await
        .expect("sync tools");
    assert!(report.total_tools >= 6);

    let query = "chiet tinh nghiem thu khoi luong thi cong";
    let baseline_diag = diagnose_tool_routing_impl(&state, query.to_string(), Some(15), None)
        .expect("baseline diagnose_tool_routing_impl");
    let baseline_row = baseline_diag
        .report
        .rows
        .iter()
        .find(|r| r.full_name == "grid__write_sheet")
        .cloned();
    let baseline_score = baseline_row.as_ref().map_or(0.0, |r| r.total_score);
    let baseline_rank = baseline_row.as_ref().map_or(usize::MAX, |r| r.rank);

    let job_id = state
        .runtime
        .chat_send("Init self-tuning workspace", None, None, Some("scripted"))
        .expect("seed job");
    let ws = PathBuf::from(
        state
            .runtime
            .storage()
            .get_job(&job_id)
            .expect("get seeded job")
            .workspace,
    );
    let sheet_out_s = ws.join("nghiem_thu.csv").to_string_lossy().to_string();

    let (mock_url, server_handle) = spawn_mock_openai_server(move |req_body| {
        if req_body.contains("routing optimization analyzer") {
            json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": serde_json::to_string(&json!({
                            "human_readable_summary": "Gợi ý bổ sung từ khóa chiết tính nghiệm thu khối lượng cho công cụ ghi bảng tính.",
                            "proposed_tags": ["nghiem thu", "chiet tinh", "khoi luong", "thi cong"],
                            "proposed_append_description": "Dung de lap bang ke chiet tinh nghiem thu khoi luong thi cong.",
                            "confidence": 0.91
                        })).unwrap_or_default()
                    }
                }],
                "usage": { "prompt_tokens": 40, "completion_tokens": 25 }
            })
        } else if req_body.contains("call_grid_ok") {
            json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": "Đã lập bảng kê chiết tính nghiệm thu khối lượng thi công."
                    }
                }],
                "usage": { "prompt_tokens": 60, "completion_tokens": 20 }
            })
        } else if req_body.contains("call_grid_fail") {
            json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": "Retrying grid__write_sheet with required rows parameter.",
                        "tool_calls": [{
                            "id": "call_grid_ok",
                            "type": "function",
                            "function": {
                                "name": "grid__write_sheet",
                                "arguments": serde_json::to_string(&json!({
                                    "output": sheet_out_s,
                                    "rows": [{ "item": "Be tong", "qty": 10, "price": 1200 }]
                                })).unwrap_or_default()
                            }
                        }]
                    }
                }],
                "usage": { "prompt_tokens": 55, "completion_tokens": 25 }
            })
        } else {
            json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": "Writing spreadsheet.",
                        "tool_calls": [{
                            "id": "call_grid_fail",
                            "type": "function",
                            "function": {
                                "name": "grid__write_sheet",
                                "arguments": serde_json::to_string(&json!({
                                    "output": sheet_out_s
                                })).unwrap_or_default()
                            }
                        }]
                    }
                }],
                "usage": { "prompt_tokens": 45, "completion_tokens": 20 }
            })
        }
    })
    .await;

    state
        .runtime
        .update_config(|cfg| {
            cfg.llm.provider = "openai".to_string();
            cfg.llm.base_url = mock_url.clone();
            cfg.llm.model = "gpt-4o-mini".to_string();
        })
        .expect("configure openai mock");

    let mut rx = state.subscribe();
    let send_resp = send_message_impl(
        &state,
        None,
        "Lập bảng kê chiết tính nghiệm thu khối lượng thi công".to_string(),
        Some(job_id.clone()),
        None,
        None,
    )
    .await
    .expect("send_message_impl");

    let mut saw_completed = false;
    let mut saw_opt = false;
    let events = collect_until(&mut rx, Duration::from_secs(10), |ev| {
        match ev {
            AgentStreamEvent::StatusChanged { status, .. } if status == "completed" => {
                saw_completed = true;
            }
            AgentStreamEvent::OptimizationSuggested { .. } => {
                saw_opt = true;
            }
            _ => {}
        }
        saw_completed && saw_opt
    })
    .await;

    let opt_ev = events
        .iter()
        .find_map(|ev| match ev {
            AgentStreamEvent::OptimizationSuggested {
                job_id: ev_job,
                proposal_id,
                target_tool_full_name,
                human_readable_summary,
                proposed_tags,
                confidence,
                ..
            } => Some((
                ev_job.clone(),
                proposal_id.clone(),
                target_tool_full_name.clone(),
                human_readable_summary.clone(),
                proposed_tags.clone(),
                *confidence,
            )),
            _ => None,
        })
        .expect("expected OptimizationSuggested stream event");

    assert_eq!(opt_ev.0, send_resp.job_id);
    assert_eq!(opt_ev.2, "grid__write_sheet");
    assert!(!opt_ev.3.trim().is_empty());
    assert!(!opt_ev.4.is_empty());
    assert!(opt_ev.5 >= 0.70);

    let pending_list = list_improvement_proposals_impl(&state, Some("pending".to_string()))
        .expect("list_improvement_proposals_impl pending");
    assert_eq!(pending_list.history_count, 0);
    assert!(!pending_list.can_undo);
    let proposal_id = opt_ev.1;
    assert!(
        pending_list
            .proposals
            .iter()
            .any(|p| p.proposal_id == proposal_id && p.status == RoutingProposalStatus::Pending)
    );

    let apply_dto = approve_improvement_proposal_impl(&state, None, proposal_id.clone())
        .expect("approve_improvement_proposal_impl");
    assert_eq!(apply_dto.proposal.proposal_id, proposal_id);
    assert_eq!(apply_dto.proposal.status, RoutingProposalStatus::Approved);
    assert!(!apply_dto.snapshot_id.is_empty());
    assert!(!apply_dto.added_tags.is_empty());
    assert!(apply_dto.updated_description);
    assert_eq!(apply_dto.total_tools_reindexed, report.total_tools);
    assert!(apply_dto.routing_cache_warmed);

    // Hot-reloaded ToolRegistry immediately reflects boosted score/rank for grid__write_sheet.
    let after_diag = diagnose_tool_routing_impl(&state, query.to_string(), Some(15), None)
        .expect("after approve diagnose_tool_routing_impl");
    let after_row = after_diag
        .report
        .rows
        .iter()
        .find(|r| r.full_name == "grid__write_sheet")
        .expect("grid__write_sheet should appear in top 15 after approval");
    assert!(
        after_row.total_score > baseline_score,
        "expected total_score to improve after approval: before={baseline_score}, after={}",
        after_row.total_score
    );
    assert!(
        after_row.rank <= baseline_rank,
        "expected rank to improve or stay <= baseline: before={baseline_rank}, after={}",
        after_row.rank
    );

    let after_list =
        list_improvement_proposals_impl(&state, None).expect("list_improvement_proposals_impl");
    assert_eq!(after_list.history_count, 1);
    assert!(after_list.can_undo);

    // Reject a second pending proposal.
    let mut second_prop = NewRoutingProposal::new(
        FrictionSignalKind::UserCorrection,
        "Xuất báo cáo tuần",
        "word__write_report",
        "Đề xuất bổ sung từ khóa báo cáo tuần.",
    );
    second_prop.job_id = Some(send_resp.job_id.clone());
    second_prop.proposed_tags = vec!["bao cao tuan".to_string()];
    second_prop.confidence = 0.85;
    let inserted_second = state
        .runtime
        .storage()
        .insert_routing_proposal(&second_prop)
        .expect("insert second proposal");

    let rejected_dto =
        reject_improvement_proposal_impl(&state, inserted_second.proposal_id.clone())
            .expect("reject_improvement_proposal_impl");
    assert_eq!(rejected_dto.proposal_id, inserted_second.proposal_id);
    assert_eq!(rejected_dto.status, RoutingProposalStatus::Rejected);

    // Revert the approved optimization and verify score/rank/status restoration.
    let revert_dto =
        revert_last_improvement_impl(&state, None).expect("revert_last_improvement_impl");
    assert_eq!(
        revert_dto.reverted_proposal_id.as_deref(),
        Some(proposal_id.as_str())
    );
    assert_eq!(revert_dto.remaining_history_count, 0);
    assert_eq!(revert_dto.total_tools_reloaded, report.total_tools);

    let reverted_list = list_improvement_proposals_impl(&state, Some("reverted".to_string()))
        .expect("list reverted proposals");
    assert!(!reverted_list.can_undo);
    assert_eq!(reverted_list.history_count, 0);
    assert!(
        reverted_list
            .proposals
            .iter()
            .any(|p| p.proposal_id == proposal_id && p.status == RoutingProposalStatus::Reverted)
    );

    let reverted_diag = diagnose_tool_routing_impl(&state, query.to_string(), Some(15), None)
        .expect("reverted diagnose_tool_routing_impl");
    let reverted_row = reverted_diag
        .report
        .rows
        .iter()
        .find(|r| r.full_name == "grid__write_sheet")
        .cloned();
    let reverted_score = reverted_row.as_ref().map_or(0.0, |r| r.total_score);
    let reverted_rank = reverted_row.as_ref().map_or(usize::MAX, |r| r.rank);
    assert!(
        (reverted_score - baseline_score).abs() < 1e-6,
        "expected score to revert to baseline {baseline_score}, got {reverted_score}"
    );
    assert_eq!(reverted_rank, baseline_rank);

    assert_zero_sqlite_tool_tables(&state);
    state.runtime.mcp_arc().shutdown_all().await;
    server_handle.abort();
}

fn assert_plain_language_text(text: &str, context: &str) {
    assert!(
        !text.contains('{') && !text.contains('}') && !text.contains("[tools."),
        "expected plain-language text without raw JSON/TOML in {context}, got: {text}"
    );
}

#[tokio::test]
async fn session10_optimization_pack_export_preview_import_merge_replace_and_undo() {
    let tmp_a = TempDir::new().expect("tempdir A");
    let tmp_b = TempDir::new().expect("tempdir B");
    let bin = mock_craft_bin();

    // 1. Machine A: sync tools, learn + approve a routing improvement, and export `.eaa-opt`.
    let state_a = open_scripted_state(&tmp_a, mock_servers_config(&tmp_a, &bin, &["word", "grid", "mail"]));
    let report_a = sync_mcp_tools_impl(&state_a, None, None, None, None)
        .await
        .expect("sync tools A");
    assert!(report_a.total_tools >= 6);

    let mut prop_a = NewRoutingProposal::new(
        FrictionSignalKind::ValidationRetry,
        "Lap bang ke chiet tinh nghiem thu khoi luong thi cong",
        "grid__write_sheet",
        "Adds Vietnamese quantity takeoff keywords for the spreadsheet writer.",
    );
    prop_a.proposed_tags = vec![
        "nghiem thu".to_string(),
        "chiet tinh".to_string(),
        "khoi luong".to_string(),
        "thi cong".to_string(),
    ];
    prop_a.proposed_append_description =
        "Dung de lap bang ke chiet tinh nghiem thu khoi luong thi cong.".to_string();
    prop_a.confidence = 0.92;
    let inserted_a = state_a
        .runtime
        .storage()
        .insert_routing_proposal(&prop_a)
        .expect("insert proposal A");
    let applied_a = approve_improvement_proposal_impl(&state_a, None, inserted_a.proposal_id)
        .expect("approve proposal A");
    assert!(!applied_a.added_tags.is_empty());

    let pack_path = tmp_a.path().join("team-site-takeoff.eaa-opt");
    let export_dto = export_optimization_pack_impl(
        &state_a,
        pack_path.to_string_lossy().to_string(),
        Some("Site Quantity Pack".to_string()),
        Some("Shared takeoff routing rules".to_string()),
        Some("QA Team".to_string()),
        Some(true),
    )
    .expect("export_optimization_pack_impl");

    assert!(pack_path.is_file(), "exported .eaa-opt file must exist");
    assert!(export_dto.file_size_bytes > 0);
    assert_eq!(export_dto.pack_name, "Site Quantity Pack");
    assert_eq!(export_dto.pack_description, "Shared takeoff routing rules");
    assert_eq!(export_dto.author, "QA Team");
    assert_eq!(export_dto.format_version, 1);
    assert_eq!(export_dto.tool_override_count, 1);
    assert_eq!(export_dto.routing_hint_count, 1);
    assert_plain_language_text(&export_dto.human_summary, "export.human_summary");

    // 2. Machine B: fresh workspace, baseline routing diagnostic, preview merge & replace.
    let state_b = open_scripted_state(&tmp_b, mock_servers_config(&tmp_b, &bin, &["word", "grid", "mail"]));
    let report_b = sync_mcp_tools_impl(&state_b, None, None, None, None)
        .await
        .expect("sync tools B");
    assert_eq!(report_b.total_tools, report_a.total_tools);

    // Tampered pack check before mutating state_b: zero snapshots or files created.
    let tampered_path = tmp_b.path().join("tampered.eaa-opt");
    let mut tampered_bytes = fs::read(&pack_path).expect("read exported pack");
    assert!(!tampered_bytes.is_empty());
    let mid = tampered_bytes.len() / 2;
    tampered_bytes[mid] ^= 0xFF;
    fs::write(&tampered_path, &tampered_bytes).expect("write tampered pack");

    let overrides_path_b = state_b.runtime.paths().tool_overrides_path();
    let cache_path_b = state_b.runtime.paths().routing_cache_path();
    assert!(!overrides_path_b.exists());
    assert_eq!(
        state_b
            .runtime
            .optimization_history_count()
            .expect("history before tamper"),
        0
    );

    assert!(
        preview_optimization_pack_impl(
            &state_b,
            tampered_path.to_string_lossy().to_string(),
            None,
        )
        .is_err(),
        "tampered pack preview must fail"
    );
    assert!(
        import_optimization_pack_impl(
            &state_b,
            None,
            tampered_path.to_string_lossy().to_string(),
            None,
        )
        .is_err(),
        "tampered pack import must fail"
    );
    assert!(!overrides_path_b.exists());
    assert_eq!(
        state_b
            .runtime
            .optimization_history_count()
            .expect("history after tamper"),
        0
    );
    assert!(!cache_path_b.exists());

    // Invalid merge mode must be rejected cleanly.
    assert!(
        preview_optimization_pack_impl(
            &state_b,
            pack_path.to_string_lossy().to_string(),
            Some("invalid_mode".to_string()),
        )
        .is_err()
    );

    // Seed one local override on Machine B (`word__write_report`) so we verify Merge vs Replace.
    let mut prop_b = NewRoutingProposal::new(
        FrictionSignalKind::UserCorrection,
        "Xuat bao cao tong hop tuan",
        "word__write_report",
        "Adds weekly summary report keywords.",
    );
    prop_b.proposed_tags = vec!["bao cao tuan".to_string()];
    prop_b.confidence = 0.88;
    let inserted_b = state_b
        .runtime
        .storage()
        .insert_routing_proposal(&prop_b)
        .expect("insert local proposal B");
    approve_improvement_proposal_impl(&state_b, None, inserted_b.proposal_id)
        .expect("approve local proposal B");

    // Capture pre-import baseline after local override so revert verification matches exact prior state.
    let query = "chiet tinh nghiem thu khoi luong thi cong";
    let baseline_diag = diagnose_tool_routing_impl(&state_b, query.to_string(), Some(15), None)
        .expect("baseline diagnose B");
    let baseline_row = baseline_diag
        .report
        .rows
        .iter()
        .find(|r| r.full_name == "grid__write_sheet")
        .cloned();
    let baseline_score = baseline_row.as_ref().map_or(0.0, |r| r.total_score);
    let baseline_rank = baseline_row.as_ref().map_or(usize::MAX, |r| r.rank);

    let preview_merge = preview_optimization_pack_impl(
        &state_b,
        pack_path.to_string_lossy().to_string(),
        None,
    )
    .expect("preview merge");
    assert!(preview_merge.sha256_verified);
    assert_eq!(
        preview_merge.embedder_compatibility,
        EmbedderCompatibility::ExactMatch
    );
    assert!(preview_merge.compatibility_warning.is_none());
    assert_eq!(preview_merge.merge_mode, MergeMode::Merge);
    assert_eq!(preview_merge.added_tools, 1);
    assert_eq!(preview_merge.updated_tools, 0);
    assert_eq!(preview_merge.removed_tools, 0);
    assert_eq!(preview_merge.unchanged_tools, 1);
    assert!(preview_merge.total_added_tags >= 4);
    assert_eq!(preview_merge.routing_hints_count, 1);
    assert_eq!(preview_merge.routing_hints_preview.len(), 1);
    assert!(!preview_merge.covered_domains.is_empty());
    assert_plain_language_text(&preview_merge.human_summary, "preview_merge.human_summary");
    for hint_preview in &preview_merge.routing_hints_preview {
        assert_plain_language_text(hint_preview, "preview_merge.routing_hints_preview");
    }
    for item in &preview_merge.items {
        assert_plain_language_text(&item.human_summary, "preview_merge.item.human_summary");
    }
    assert!(
        preview_merge
            .items
            .iter()
            .any(|i| i.change_kind == ToolDiffKind::Added)
    );

    let preview_replace = preview_optimization_pack_impl(
        &state_b,
        pack_path.to_string_lossy().to_string(),
        Some("replace".to_string()),
    )
    .expect("preview replace");
    assert!(preview_replace.sha256_verified);
    assert_eq!(
        preview_replace.embedder_compatibility,
        EmbedderCompatibility::ExactMatch
    );
    assert_eq!(preview_replace.merge_mode, MergeMode::Replace);
    assert_eq!(preview_replace.added_tools, 1);
    assert_eq!(preview_replace.removed_tools, 1);
    assert_plain_language_text(&preview_replace.human_summary, "preview_replace.human_summary");
    assert!(
        preview_replace
            .items
            .iter()
            .any(|i| i.change_kind == ToolDiffKind::Removed)
    );

    // 3. Import in Merge mode -> verify both local & pack overrides present + score/rank improved.
    let import_merge = import_optimization_pack_impl(
        &state_b,
        None,
        pack_path.to_string_lossy().to_string(),
        Some("merge".to_string()),
    )
    .expect("import merge");
    assert!(import_merge.sha256_verified);
    assert_eq!(import_merge.merge_mode, MergeMode::Merge);
    assert!(!import_merge.snapshot_id.is_empty());
    assert_eq!(
        import_merge.embedder_compatibility,
        EmbedderCompatibility::ExactMatch
    );
    assert_eq!(import_merge.added_tools, 1);
    assert_eq!(import_merge.removed_tools, 0);
    assert_eq!(import_merge.total_overrides_after, 2);
    assert_eq!(import_merge.total_tools_reindexed, report_b.total_tools);
    assert_eq!(import_merge.routing_hints_applied, 1);
    assert!(import_merge.routing_cache_warmed);
    assert_eq!(import_merge.history_count, 2);
    assert_plain_language_text(&import_merge.human_summary, "import_merge.human_summary");

    let merge_diag = diagnose_tool_routing_impl(&state_b, query.to_string(), Some(15), None)
        .expect("diagnose after merge import");
    let merge_row = merge_diag
        .report
        .rows
        .iter()
        .find(|r| r.full_name == "grid__write_sheet")
        .expect("grid__write_sheet present in top 15 after merge import");
    assert!(
        merge_row.total_score > baseline_score,
        "expected score improvement after merge import: before={baseline_score}, after={}",
        merge_row.total_score
    );
    assert!(
        merge_row.rank <= baseline_rank,
        "expected rank improvement after merge import: before={baseline_rank}, after={}",
        merge_row.rank
    );

    // 4. Import in Replace mode -> verify local override removed and pack override remains active.
    let import_replace = import_optimization_pack_impl(
        &state_b,
        None,
        pack_path.to_string_lossy().to_string(),
        Some("replace".to_string()),
    )
    .expect("import replace");
    assert_eq!(import_replace.merge_mode, MergeMode::Replace);
    assert_eq!(import_replace.removed_tools, 1);
    assert_eq!(import_replace.total_overrides_after, 1);
    assert_eq!(import_replace.history_count, 3);
    assert_plain_language_text(&import_replace.human_summary, "import_replace.human_summary");

    // 5. Undo both imports via revert_last_improvement_impl and verify prior state restoration.
    let undo_replace =
        revert_last_improvement_impl(&state_b, None).expect("undo replace import");
    assert_eq!(undo_replace.remaining_history_count, 2);
    assert!(undo_replace.restored_overrides);
    let after_undo_replace =
        ToolOverrides::load_from_path(&overrides_path_b).expect("load overrides after undo replace");
    assert!(after_undo_replace.tools.contains_key("word__write_report"));
    assert!(after_undo_replace.tools.contains_key("grid__write_sheet"));

    let undo_merge = revert_last_improvement_impl(&state_b, None).expect("undo merge import");
    assert_eq!(undo_merge.remaining_history_count, 1);
    assert!(undo_merge.restored_overrides);
    let after_undo_merge =
        ToolOverrides::load_from_path(&overrides_path_b).expect("load overrides after undo merge");
    assert!(after_undo_merge.tools.contains_key("word__write_report"));
    assert!(!after_undo_merge.tools.contains_key("grid__write_sheet"));

    let reverted_diag = diagnose_tool_routing_impl(&state_b, query.to_string(), Some(15), None)
        .expect("diagnose after reverting imports");
    let reverted_row = reverted_diag
        .report
        .rows
        .iter()
        .find(|r| r.full_name == "grid__write_sheet")
        .cloned();
    let reverted_score = reverted_row.as_ref().map_or(0.0, |r| r.total_score);
    let reverted_rank = reverted_row.as_ref().map_or(usize::MAX, |r| r.rank);
    assert!(
        (reverted_score - baseline_score).abs() < 1e-6,
        "expected score to revert to baseline {baseline_score}, got {reverted_score}"
    );
    assert_eq!(reverted_rank, baseline_rank);

    assert_zero_sqlite_tool_tables(&state_a);
    assert_zero_sqlite_tool_tables(&state_b);
    state_a.runtime.mcp_arc().shutdown_all().await;
    state_b.runtime.mcp_arc().shutdown_all().await;
}

#[test]
fn hitl_level_roundtrip_and_approval_kind_classification() {
    let tmp = TempDir::new().expect("tempdir");
    let state = open_scripted_state(&tmp, BTreeMap::new());

    // 1. HitlLevel round-trip on runtime config (Balanced default -> SystemOnly -> Strict)
    assert_eq!(
        state.runtime.config_snapshot().policy.hitl_level,
        HitlLevel::Balanced
    );
    state
        .runtime
        .update_config(|cfg| cfg.policy.hitl_level = HitlLevel::SystemOnly)
        .expect("set SystemOnly");
    assert_eq!(
        state.runtime.config_snapshot().policy.hitl_level,
        HitlLevel::SystemOnly
    );
    state
        .runtime
        .update_config(|cfg| cfg.policy.hitl_level = HitlLevel::Balanced)
        .expect("restore Balanced");

    // 2. Intermediate checkpoint approvalKind & non-destructive flag
    let job_ckpt = state
        .runtime
        .chat_send("Checkpoint test", None, None, Some("scripted"))
        .expect("seed checkpoint job");
    state
        .runtime
        .storage()
        .create_approval(&Approval {
            id: "appr-ckpt-1".to_string(),
            job_id: job_ckpt.clone(),
            step_id: "step-1".to_string(),
            tool_name: "request_user_checkpoint".to_string(),
            args_json: serde_json::to_string(&json!({
                "summary": "Hoàn thành bản nháp bước 1",
                "intermediate_results": ["Đã tạo draft.docx"],
                "question": "Xác nhận tiếp tục?",
                "next_step": "Xuất PDF"
            }))
            .unwrap_or_default(),
            summary: "[INTERMEDIATE CHECKPOINT] Hoàn thành bản nháp bước 1".to_string(),
            decision: ApprovalDecision::Pending,
            reviewer_note: None,
            created_at: chrono::Utc::now(),
            decided_at: None,
        })
        .expect("create checkpoint approval");
    let hist_ckpt = get_session_history_impl(&state, job_ckpt).expect("history checkpoint");
    let pending_ckpt = hist_ckpt.pending_approval.expect("pending checkpoint");
    assert_eq!(
        pending_ckpt.approval_kind,
        ApprovalKind::IntermediateCheckpoint
    );
    assert!(!pending_ckpt.is_destructive);

    // 3. SystemCommand approvalKind & destructive flag
    let job_sys = state
        .runtime
        .chat_send("System cmd test", None, None, Some("scripted"))
        .expect("seed system job");
    state
        .runtime
        .storage()
        .create_approval(&Approval {
            id: "appr-sys-1".to_string(),
            job_id: job_sys.clone(),
            step_id: "step-2".to_string(),
            tool_name: "cad__command_line".to_string(),
            args_json: serde_json::to_string(&json!({ "text": "appload evil.lsp" }))
                .unwrap_or_default(),
            summary: "[SYSTEM IMPACT] Chạy lệnh appload".to_string(),
            decision: ApprovalDecision::Pending,
            reviewer_note: None,
            created_at: chrono::Utc::now(),
            decided_at: None,
        })
        .expect("create system approval");
    let hist_sys = get_session_history_impl(&state, job_sys).expect("history system");
    let pending_sys = hist_sys.pending_approval.expect("pending system");
    assert_eq!(pending_sys.approval_kind, ApprovalKind::SystemCommand);
    assert!(pending_sys.is_destructive);

    // 4. Craft App destructive tool: non-destructive under Balanced, destructive under Strict
    let job_craft = state
        .runtime
        .chat_send("Craft delete test", None, None, Some("scripted"))
        .expect("seed craft job");
    state
        .runtime
        .storage()
        .create_approval(&Approval {
            id: "appr-craft-1".to_string(),
            job_id: job_craft.clone(),
            step_id: "step-3".to_string(),
            tool_name: "word__delete_page".to_string(),
            args_json: "{}".to_string(),
            summary: "Delete draft page".to_string(),
            decision: ApprovalDecision::Pending,
            reviewer_note: None,
            created_at: chrono::Utc::now(),
            decided_at: None,
        })
        .expect("create craft approval");

    let hist_balanced =
        get_session_history_impl(&state, job_craft.clone()).expect("history balanced");
    let pending_balanced = hist_balanced.pending_approval.expect("pending balanced");
    assert_eq!(pending_balanced.approval_kind, ApprovalKind::DestructiveTool);
    assert!(!pending_balanced.is_destructive);

    state
        .runtime
        .update_config(|cfg| cfg.policy.hitl_level = HitlLevel::Strict)
        .expect("set Strict");
    let hist_strict = get_session_history_impl(&state, job_craft).expect("history strict");
    let pending_strict = hist_strict.pending_approval.expect("pending strict");
    assert_eq!(pending_strict.approval_kind, ApprovalKind::DestructiveTool);
    assert!(pending_strict.is_destructive);
}

#[tokio::test]
async fn save_settings_syncs_gateway_routes_active_route_and_preserves_provider_modes() {
    let tmp = TempDir::new().expect("tempdir");
    let state = open_scripted_state(&tmp, BTreeMap::new());

    state
        .runtime
        .update_config(|cfg| {
            cfg.gateway.enabled = true;
            cfg.gateway.primary_route = Some("ollama-primary".to_string());
            cfg.gateway.routes = vec![
                GatewayRouteConfig {
                    id: "ollama-primary".to_string(),
                    provider: "ollama".to_string(),
                    base_url: Some("https://ollama.com".to_string()),
                    model: "deepseek-v4.1-flash".to_string(),
                    enabled: true,
                    ..Default::default()
                },
                GatewayRouteConfig {
                    id: "ollama-fallback".to_string(),
                    provider: "ollama".to_string(),
                    base_url: Some("https://ollama.com".to_string()),
                    model: "gpt-oss:120b".to_string(),
                    enabled: true,
                    ..Default::default()
                },
            ];
            cfg.llm.provider = "ollama".to_string();
            cfg.llm.base_url = "https://ollama.com".to_string();
            cfg.llm.model = "deepseek-v4.1-flash".to_string();
        })
        .expect("seed gateway routes");
    state.set_active_route_id(Some("ollama-primary".to_string()));

    // Switching primary model & provider via save_settings_with_state_impl must update
    // cfg.gateway.routes[0] and keep active_route_id synchronized without coercing to "ollama".
    let saved = save_settings_with_state_impl(
        &state,
        None,
        SaveSettingsInput {
            provider: "openai".to_string(),
            base_url: "https://api.openai.com".to_string(),
            model: "gpt-4o".to_string(),
            models: None,
            vision_model: None,
            poll_secs: 30,
            api_key: None,
            roles: None,
            allow_external_read: None,
            allowed_read_dirs: None,
            manifest_url: None,
            workspaces_dir: None,
            auto_update_on_startup: None,
            hitl_level: None,
            fallback_routes: None,
        },
    )
    .await
    .expect("save_settings openai");
    assert_eq!(saved.provider_mode, "openai");
    assert_eq!(saved.model, "gpt-4o");

    let cfg_after = state.runtime.config_snapshot();
    assert_eq!(cfg_after.llm.provider, "openai");
    assert_eq!(cfg_after.llm.model, "gpt-4o");
    assert_eq!(cfg_after.llm.base_url, "https://api.openai.com");
    assert_eq!(
        cfg_after.gateway.primary_route.as_deref(),
        Some("ollama-primary")
    );
    assert_eq!(
        state.active_route_id().as_deref(),
        Some("ollama-primary")
    );
    assert_eq!(cfg_after.gateway.routes[0].provider, "openai");
    assert_eq!(cfg_after.gateway.routes[0].model, "gpt-4o");
    assert_eq!(
        cfg_after.gateway.routes[0].base_url.as_deref(),
        Some("https://api.openai.com")
    );

    // Fallback provider switch without a matching route reconciles base_url cleanly.
    let switched = switch_llm_route_impl(
        &state,
        "anthropic".to_string(),
        Some("claude-sonnet-4-20250514".to_string()),
    )
    .expect("switch to anthropic fallback");
    assert_eq!(switched.active_provider, "anthropic");
    let cfg_anthropic = state.runtime.config_snapshot();
    assert_eq!(cfg_anthropic.llm.provider, "anthropic");
    assert_eq!(cfg_anthropic.llm.base_url, "https://api.anthropic.com");

    // Switching to scripted disables gateway cleanly.
    let saved_scripted = save_settings_with_state_impl(
        &state,
        None,
        SaveSettingsInput {
            provider: "scripted".to_string(),
            base_url: "http://localhost:11434".to_string(),
            model: "scripted-m1".to_string(),
            models: None,
            vision_model: None,
            poll_secs: 0,
            api_key: None,
            roles: None,
            allow_external_read: None,
            allowed_read_dirs: None,
            manifest_url: None,
            workspaces_dir: None,
            auto_update_on_startup: None,
            hitl_level: None,
            fallback_routes: None,
        },
    )
    .await
    .expect("save_settings scripted");
    assert_eq!(saved_scripted.provider_mode, "scripted");
    let cfg_scripted = state.runtime.config_snapshot();
    assert!(!cfg_scripted.gateway.enabled);
    assert!(cfg_scripted.gateway.primary_route.is_none());
    assert!(state.active_route_id().is_none());
}

#[tokio::test]
async fn delete_conversation_cleans_orphans_and_checkpoints_ignore_deleted_jobs() {
    let tmp = TempDir::new().expect("tempdir");
    let state = open_scripted_state(&tmp, BTreeMap::new());

    let job_id = state
        .runtime
        .chat_send("Test orphan cleanup", None, None, Some("scripted"))
        .expect("chat_send");
    let cp = NewTaskCheckpoint::new(&job_id, 1, "failed");
    state
        .runtime
        .storage()
        .save_task_checkpoint(&cp)
        .expect("save checkpoint");
    let mut prop = NewRoutingProposal::new(
        FrictionSignalKind::RetrievalMiss,
        "test intent",
        "word__write_report",
        "test summary",
    );
    prop.job_id = Some(job_id.clone());
    state
        .runtime
        .storage()
        .insert_routing_proposal(&prop)
        .expect("insert proposal");

    // Seed an orphan checkpoint for a nonexistent job_id to verify filtering even for legacy rows.
    let orphan_cp = NewTaskCheckpoint::new("deleted-job-legacy-id", 0, "failed");
    state
        .runtime
        .storage()
        .save_task_checkpoint(&orphan_cp)
        .expect("save legacy orphan checkpoint");

    let before_cps = list_task_checkpoints_impl(&state, None).expect("list checkpoints before");
    assert!(before_cps.iter().any(|c| c.task_id == job_id));
    assert!(
        !before_cps
            .iter()
            .any(|c| c.task_id == "deleted-job-legacy-id"),
        "orphaned checkpoint for deleted job must not be listed"
    );

    delete_conversation_impl(&state.runtime, &job_id).expect("delete_conversation_impl");

    let after_cps = list_task_checkpoints_impl(&state, None).expect("list checkpoints after");
    assert!(!after_cps.iter().any(|c| c.task_id == job_id));

    let remaining_logs = state
        .runtime
        .storage()
        .list_chat_logs(&job_id)
        .expect("list_chat_logs");
    assert!(remaining_logs.is_empty());
    let remaining_raw_cps = state
        .runtime
        .storage()
        .list_task_checkpoints(&job_id)
        .expect("list_task_checkpoints");
    assert!(remaining_raw_cps.is_empty());
    let remaining_props = state
        .runtime
        .storage()
        .list_routing_proposals_for_job(&job_id)
        .expect("list_routing_proposals_for_job");
    assert!(remaining_props.is_empty());
}

#[tokio::test]
async fn stream_thoughts_never_emit_user_prompts_and_in_flight_guard_blocks_duplicate_runs() {
    let tmp = TempDir::new().expect("tempdir");
    let state = open_scripted_state(&tmp, BTreeMap::new());
    let mut rx = state.subscribe();

    let resp = send_message_impl(
        &state,
        None,
        "Kiểm tra không phát Thought với role=user".to_string(),
        None,
        None,
        None,
    )
    .await
    .expect("send_message_impl");

    let events = collect_until(&mut rx, Duration::from_secs(5), |ev| {
        matches!(
            ev,
            AgentStreamEvent::StatusChanged { status, .. }
                if status == "completed" || status == "failed"
        )
    })
    .await;

    assert!(
        !events.iter().any(|ev| matches!(
            ev,
            AgentStreamEvent::Thought { role, .. } if role != "assistant"
        )),
        "expected Thought events to only carry assistant role, got {events:?}"
    );

    // Holding the in-flight slot must reject concurrent resume_task_checkpoint_impl immediately.
    let _slot = state
        .try_reserve_job_slot(&resp.job_id)
        .expect("reserve slot");
    let dup_err = resume_task_checkpoint_impl(&state, None, resp.job_id.clone())
        .await
        .expect_err("expected concurrent resume to be rejected");
    assert!(
        dup_err.contains("đang chạy"),
        "expected Vietnamese busy error, got: {dup_err}"
    );
}

#[tokio::test]
async fn probe_local_readiness_impl_returns_clean_web_llm_fallback_without_local_runtime() {
    let tmp = TempDir::new().expect("tempdir");
    let state = open_scripted_state(&tmp, BTreeMap::new());
    state
        .runtime
        .update_config(|cfg| {
            cfg.llm.provider = "gemini_web".to_string();
            cfg.llm.model = "web/gemini-default".to_string();
            cfg.gateway.fallback_routes = vec!["web/chatgpt-default".to_string()];
        })
        .expect("set web llm config");

    let dto = probe_local_readiness_impl(&state)
        .await
        .expect("probe_local_readiness_impl must succeed even when Ollama is absent");
    assert!(dto.is_web_llm);
    assert!(!dto.is_local_model);
    assert!(dto.num_ctx_warnings.is_empty());
    assert_eq!(dto.effective_model, "web/gemini-default");
    assert_eq!(dto.fallback_chain, vec!["web/chatgpt-default"]);
    assert!(dto.prefix_cache_stable);
    assert!((dto.compact_trigger_ratio - 0.68).abs() < 1e-6);
    assert!((dto.effective_compact_trigger_ratio - 0.68).abs() < 1e-6);
    assert!(dto.web_llm_ready_note.contains("Web LLM ($0)"));
    assert!(dto.hardware.logical_cores >= 1);

    let json = serde_json::to_value(&dto).expect("serialize camelCase");
    assert!(json.get("effectiveModel").is_some());
    assert!(json.get("fallbackChain").is_some());
    assert!(json.get("prefixCacheStable").is_some());
    assert!(json.get("compactTriggerRatio").is_some());
    assert!(json.get("numCtxWarnings").is_some());
    assert!(json.get("webLlmReadyNote").is_some());
}

#[test]
fn get_llm_gateway_status_impl_forces_null_base_url_and_false_has_api_key_for_all_web_routes() {
    use async_trait::async_trait;
    use llm_gateway::{
        GatewayResult, WebAccountInfo, WebProviderKind, WebProviderStatus, WebSessionTransport,
        WebStreamEvent,
    };
    use tokio::sync::mpsc;

    struct DummyEnvGuard(Option<String>);
    impl Drop for DummyEnvGuard {
        fn drop(&mut self) {
            unsafe {
                if let Some(ref prev) = self.0 {
                    std::env::set_var("OLLAMA_API_KEY", prev);
                } else {
                    std::env::remove_var("OLLAMA_API_KEY");
                }
            }
        }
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
        ) -> GatewayResult<mpsc::Receiver<WebStreamEvent>> {
            let (_tx, rx) = mpsc::channel(1);
            Ok(rx)
        }

        async fn check_status(&self, provider: WebProviderKind) -> WebAccountInfo {
            WebAccountInfo {
                provider,
                status: WebProviderStatus::Connected,
                display_name: Some("connected@example.com".to_string()),
                last_verified_at: Some(1_735_000_000),
            }
        }
    }

    let prev = std::env::var("OLLAMA_API_KEY").ok();
    let _env_guard = DummyEnvGuard(prev);
    unsafe {
        std::env::set_var("OLLAMA_API_KEY", "dummy-ollama-sentinel");
    }

    let tmp = TempDir::new().expect("tempdir");
    let state = open_scripted_state(&tmp, BTreeMap::new());
    state
        .runtime
        .update_config(|cfg| {
            cfg.gateway.enabled = true;
            cfg.llm.provider = "gemini_web".to_string();
            cfg.llm.model = "web/gemini-default".to_string();
            cfg.llm.base_url = "https://ollama.com".to_string();
            cfg.gateway.primary_route = Some("web/gemini-default".to_string());
            cfg.gateway.fallback_routes = vec![
                "web/chatgpt-default".to_string(),
                "web/claude-default".to_string(),
            ];
            cfg.gateway.routes = vec![
                GatewayRouteConfig {
                    id: "web/gemini-default".to_string(),
                    provider: "gemini_web".to_string(),
                    base_url: Some("https://ollama.com".to_string()),
                    model: "web/gemini-default".to_string(),
                    api_key_env: Some("OLLAMA_API_KEY".to_string()),
                    ..Default::default()
                },
                GatewayRouteConfig {
                    id: "web/chatgpt-default".to_string(),
                    provider: "chatgpt_web".to_string(),
                    base_url: Some("https://ollama.com".to_string()),
                    model: "web/chatgpt-default".to_string(),
                    api_key_env: Some("OLLAMA_API_KEY".to_string()),
                    ..Default::default()
                },
                GatewayRouteConfig {
                    id: "web/claude-default".to_string(),
                    provider: "claude_web".to_string(),
                    base_url: Some("https://ollama.com".to_string()),
                    model: "web/claude-default".to_string(),
                    api_key_env: Some("OLLAMA_API_KEY".to_string()),
                    ..Default::default()
                },
            ];
        })
        .expect("configure web routes");

    for wk in WebProviderKind::ALL {
        state
            .runtime
            .storage()
            .upsert_web_provider_account(
                wk.as_str(),
                WebProviderStatus::Connected.as_str(),
                Some("user@example.com"),
                Some(1_735_000_000),
            )
            .expect("seed connected web account");
    }

    // 1. Err(_) branch (no WebSessionTransport attached yet) + WebProviderKind::ALL loop
    let status_err_branch =
        get_llm_gateway_status_impl(&state).expect("status without web transport");
    for alias in [
        "web/gemini-default",
        "web/chatgpt-default",
        "web/claude-default",
    ] {
        let route = status_err_branch
            .routes
            .iter()
            .find(|r| r.id == alias)
            .unwrap_or_else(|| panic!("missing web route {alias} in Err branch"));
        assert_eq!(route.base_url, None, "Err branch base_url for {alias}");
        assert!(!route.has_api_key, "Err branch has_api_key for {alias}");
        assert!(!route.circuit_open, "Err branch circuit_open for {alias}");
    }

    // 2. Ok(gw) branch (with WebSessionTransport attached) + WebProviderKind::ALL loop
    state.runtime.set_web_transport(Arc::new(DummyWebTransport));
    let status_ok_branch = get_llm_gateway_status_impl(&state).expect("status with web transport");
    for alias in [
        "web/gemini-default",
        "web/chatgpt-default",
        "web/claude-default",
    ] {
        let route = status_ok_branch
            .routes
            .iter()
            .find(|r| r.id == alias)
            .unwrap_or_else(|| panic!("missing web route {alias} in Ok branch"));
        assert_eq!(route.base_url, None, "Ok branch base_url for {alias}");
        assert!(!route.has_api_key, "Ok branch has_api_key for {alias}");
        assert!(!route.circuit_open, "Ok branch circuit_open for {alias}");
    }

    // 3. Single-route fallback branch (empty gateway.routes, cfg.llm = web/gemini-default)
    let tmp_solo = TempDir::new().expect("tempdir solo");
    let state_solo = open_scripted_state(&tmp_solo, BTreeMap::new());
    state_solo
        .runtime
        .update_config(|cfg| {
            cfg.gateway.routes.clear();
            cfg.gateway.fallback_routes.clear();
            cfg.llm.provider = "gemini_web".to_string();
            cfg.llm.model = "web/gemini-default".to_string();
            cfg.llm.base_url = "https://ollama.com".to_string();
        })
        .expect("configure solo web route");
    state_solo
        .runtime
        .storage()
        .upsert_web_provider_account(
            WebProviderKind::GeminiWeb.as_str(),
            WebProviderStatus::Connected.as_str(),
            Some("user@example.com"),
            Some(1_735_000_000),
        )
        .expect("seed solo web account");
    let status_solo = get_llm_gateway_status_impl(&state_solo).expect("status solo web");
    let gemini_solo = status_solo
        .routes
        .iter()
        .find(|r| r.model.starts_with("web/gemini"))
        .expect("solo gemini web route");
    assert_eq!(gemini_solo.base_url, None, "solo branch base_url");
    assert!(!gemini_solo.has_api_key, "solo branch has_api_key");
    assert!(!gemini_solo.circuit_open, "solo branch circuit_open");
}
