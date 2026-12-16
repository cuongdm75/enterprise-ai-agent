use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use agent_harness::context::{
    SCOPED_LIST_COMMANDS_DEFAULT_CAP, SCOPED_LIST_COMMANDS_FILTERED_CAP,
    SCOPED_LIST_COMMANDS_MAX_BYTES, compact_list_commands_scoped, is_raw_command_discovery_tool,
    unwrap_discovery_tool_call,
};
use agent_harness::guard::{DiscoveryLoopGuard, discovery_server_key};
use agent_harness::swarm::{CreateSwarmRequest, SwarmOrchestrator};
use agent_knowledge::KnowledgeStore;
use agent_llm::{ChatRequest, ChatResponse, LlmProvider, TokenUsage};
use agent_mcp::{MAX_DIGEST_CHARS_PER_SERVER, McpCapabilityCache, McpSupervisor, McpToolInfo};
use agent_storage::Storage;
use agent_types::{
    AppConfig, DataPaths, McpServerConfig, MessageRole, SwarmStatus, ToolCall,
};
use mcp_router::{
    AppDomain, SubtoolSearchOptions, ToolRegistry, bundled_craft_subtools, default_embedder,
};
use serde_json::{Value, json};
use tempfile::TempDir;

#[test]
fn utf8_vietnamese_ceilings_malformed_json_nested_args_and_large_pdf_tool_search() {
    // 1. Multi-byte Vietnamese UTF-8 inputs near the 2,400-byte ceiling (JSON + plain text)
    let vn_items: Vec<Value> = (0..60)
        .map(|i| {
            json!({
                "id": format!("định_dạng.tiêu_đề_{i:02}"),
                "category": "Định dạng › Văn bản Tiếng Việt",
                "label": format!("Căn chỉnh đoạn văn bản tiếng Việt có dấu đầy đủ số {i}"),
                "params": "{\"nội_dung\": \"Chúc mừng năm mới — An khang thịnh vượng\", \"cỡ_chữ\": 14}"
            })
        })
        .collect();
    let vn_json = json!({ "total": vn_items.len(), "commands": vn_items }).to_string();
    let compacted_vn = compact_list_commands_scoped(
        "word__list_commands",
        &json!({}),
        &vn_json,
        "định dạng văn bản tiếng Việt",
        None,
    )
    .expect("Vietnamese JSON payload must compact");
    assert!(
        compacted_vn.len() <= SCOPED_LIST_COMMANDS_MAX_BYTES,
        "Vietnamese JSON exceeded 2,400 bytes: {}",
        compacted_vn.len()
    );
    assert!(std::str::from_utf8(compacted_vn.as_bytes()).is_ok());

    // Single huge multi-byte UTF-8 plain-text line right across 2,400 bytes (no newlines)
    let single_line_vn = "Tiếng Việt có dấu ă â đ ê ô ơ ư ế ồ ử ữ — ".repeat(120);
    let bounded_single_vn = compact_list_commands_scoped(
        "photo__command_list",
        &json!({}),
        &single_line_vn,
        "chữ tiếng Việt",
        None,
    )
    .expect("Vietnamese plain text must bound");
    assert!(
        bounded_single_vn.len() <= SCOPED_LIST_COMMANDS_MAX_BYTES,
        "Single-line Vietnamese output exceeded 2,400 bytes: {}",
        bounded_single_vn.len()
    );

    // 2. Malformed / truncated JSON payloads must never panic and must stay <= 2,400 bytes
    let truncated_json = format!(
        "{{\"total\": 500, \"commands\": [{{\"id\": \"bảng.chèn\", \"params\": \"{}\"",
        "Dữ liệu tiếng Việt bị cắt ngang ".repeat(120)
    );
    for malformed in [
        truncated_json.as_str(),
        "[{\"id\": \"incomplete\"",
        "{\"unexpected_key\": [1, 2, 3]}",
    ] {
        let out = compact_list_commands_scoped(
            "word__list_commands",
            &json!({}),
            malformed,
            "chèn bảng",
            None,
        )
        .expect("malformed/non-standard discovery output must fall back to bounded plain text");
        assert!(out.len() <= SCOPED_LIST_COMMANDS_MAX_BYTES);
    }

    // 3. Deeply nested craft__craft_call_tool args
    let mut nested = json!({ "leaf": "tiếng Việt" });
    for depth in 0..25 {
        nested = json!({ format!("level_{depth}"): nested });
    }
    let nested_bridge_args = json!({
        "app": "WordCraft",
        "tool": "list_commands",
        "args": {
            "query": "định_dạng",
            "deep": nested
        }
    });
    let nested_out = compact_list_commands_scoped(
        "craft__craft_call_tool",
        &nested_bridge_args,
        &vn_json,
        "định dạng",
        None,
    )
    .expect("deeply nested craft__craft_call_tool args must unwrap cleanly");
    assert!(nested_out.len() <= SCOPED_LIST_COMMANDS_MAX_BYTES);

    // 4. Large pdf__tool_search payload (224 items) -> <= 24 unfiltered / <= 32 filtered, <= 2,400 bytes
    let pdf_tools: Vec<Value> = (0..224)
        .map(|i| {
            json!({
                "name": if i == 180 { "redact_apply" } else { "pdf_op" },
                "category": if i == 180 { "Security & Redaction" } else { "Pages" },
                "description": format!("Công cụ xử lý tài liệu PDF tiếng Việt số {i}: che mờ thông tin mật")
            })
        })
        .collect();
    let pdf_payload = json!({ "tools": pdf_tools }).to_string();

    let pdf_unfiltered = compact_list_commands_scoped(
        "pdf__tool_search",
        &json!({}),
        &pdf_payload,
        "che mờ thông tin mật",
        None,
    )
    .unwrap();
    assert!(pdf_unfiltered.len() <= SCOPED_LIST_COMMANDS_MAX_BYTES);
    let pdf_unfiltered_lines = pdf_unfiltered
        .lines()
        .skip(1)
        .take_while(|l| !l.starts_with("Showing "))
        .count();
    assert!(pdf_unfiltered_lines <= SCOPED_LIST_COMMANDS_DEFAULT_CAP);

    let pdf_filtered = compact_list_commands_scoped(
        "pdf__tool_search",
        &json!({ "query": "redact" }),
        &pdf_payload,
        "redact",
        None,
    )
    .unwrap();
    assert!(pdf_filtered.len() <= SCOPED_LIST_COMMANDS_MAX_BYTES);
    let pdf_filtered_lines = pdf_filtered
        .lines()
        .skip(1)
        .take_while(|l| !l.starts_with("Showing "))
        .count();
    assert!(pdf_filtered_lines <= SCOPED_LIST_COMMANDS_FILTERED_CAP);
    assert!(pdf_filtered.contains("redact_apply"));

    // 5. McpCapabilityCache::format_compact_digest near 400-char ceiling with multi-byte Vietnamese UTF-8
    let tmp = TempDir::new().unwrap();
    let cache = McpCapabilityCache::load_or_new(tmp.path().join("caps.json"));
    let vn_tools: Vec<McpToolInfo> = (0..18)
        .map(|i| McpToolInfo {
            name: format!("công_cụ_tiếng_việt_{i:02}"),
            description: "Mô tả công cụ tiếng Việt".to_string(),
            input_schema: json!({ "type": "object" }),
            annotations: None,
        })
        .collect();
    cache.upsert_tools("word", "fp-vn".to_string(), vn_tools, None);

    let mut vn_cmds = BTreeMap::new();
    for i in 0..40 {
        vn_cmds.insert(format!("địnhDạng.chữ_{i:02}"), String::new());
        vn_cmds.insert(format!("tiếngViệt_{i:02}"), String::new());
        vn_cmds.insert(format!("chữ{i:02}"), String::new());
    }
    cache.merge_commands("word", "fp-vn".to_string(), vn_cmds);

    let digest = cache.format_compact_digest(&["word".to_string()], MAX_DIGEST_CHARS_PER_SERVER);
    assert!(!digest.is_empty());
    assert!(
        digest.chars().count() <= MAX_DIGEST_CHARS_PER_SERVER,
        "digest exceeded 400 chars: {}",
        digest.chars().count()
    );
}

#[test]
fn discovery_loop_guard_blocks_whitespace_and_case_variation_bypasses() {
    // Baseline whitespace-only vs empty tool_search on exact lowercase names
    let mut guard = DiscoveryLoopGuard::new(3);
    assert!(guard.check_and_record("pdf__tool_search", &json!({})).is_ok());
    assert!(
        guard
            .check_and_record("pdf__tool_search", &json!({ "query": "   " }))
            .is_ok()
    );
    assert!(
        guard
            .check_and_record(
                "craft__craft_call_tool",
                &json!({ "app": "  PDF ", "tool": "tool_search", "args": { "query": "\t\n " } })
            )
            .is_ok()
    );
    assert!(
        guard
            .check_and_record("pdf__tool_search", &json!({ "query": "  " }))
            .is_err(),
        "4th unfiltered/whitespace-only pdf__tool_search must be blocked"
    );

    // Regression probe: case variations in direct tool names and craft__craft_call_tool args
    // must NOT bypass is_raw_command_discovery_tool, unwrap_discovery_tool_call,
    // DiscoveryLoopGuard, or compact_list_commands_scoped.
    for raw in [
        "LIST_COMMANDS",
        "List_Commands",
        "COMMAND_LIST",
        "Command_List",
        "LIST_FUNCTIONS",
        "List_Functions",
    ] {
        assert!(
            is_raw_command_discovery_tool(raw),
            "is_raw_command_discovery_tool must match case-insensitively: `{raw}`"
        );
    }

    for (tool_name, args) in [
        ("word__LIST_COMMANDS", json!({})),
        ("Word__List_Commands", json!({})),
        ("photo__Command_List", json!({})),
        ("grid__List_Functions", json!({})),
        ("pdf__TOOL_SEARCH", json!({ "query": "   " })),
        (
            "craft__craft_call_tool",
            json!({ "app": "Word", "tool": "LIST_COMMANDS" }),
        ),
        (
            "craft__craft_call_tool",
            json!({ "app": "  PDFCraft ", "tool": " Tool_Search ", "args": { "query": "   " } }),
        ),
        (
            "craft__CRAFT_CALL_TOOL",
            json!({ "app": "word", "tool": "list_commands" }),
        ),
    ] {
        assert!(
            unwrap_discovery_tool_call(tool_name, &args).is_some(),
            "unwrap_discovery_tool_call must unwrap case variant `{tool_name}` with {args}"
        );
        assert!(
            discovery_server_key(tool_name, &args).is_some(),
            "discovery_server_key must guard case variant `{tool_name}` with {args}"
        );
    }

    let mut case_guard = DiscoveryLoopGuard::new(3);
    assert!(case_guard.check_and_record("word__list_commands", &json!({})).is_ok());
    assert!(case_guard.check_and_record("word__LIST_COMMANDS", &json!({})).is_ok());
    assert!(
        case_guard
            .check_and_record(
                "craft__craft_call_tool",
                &json!({ "app": "WordCraft", "tool": "List_Commands" })
            )
            .is_ok()
    );
    assert!(
        case_guard
            .check_and_record("Word__List_Commands", &json!({}))
            .is_err(),
        "mixed-case discovery tool must share the `word` budget and be blocked on 4th call"
    );

    let big_payload = json!({
        "commands": (0..60).map(|i| json!({ "id": format!("cmd.{i:02}") })).collect::<Vec<_>>()
    })
    .to_string();
    let compacted_upper = compact_list_commands_scoped(
        "word__LIST_COMMANDS",
        &json!({}),
        &big_payload,
        "format bold",
        None,
    );
    assert!(
        compacted_upper
            .as_deref()
            .is_some_and(|s| s.len() <= SCOPED_LIST_COMMANDS_MAX_BYTES),
        "uppercase word__LIST_COMMANDS must still be compacted <= 2,400 bytes"
    );
    let compacted_bridge_upper = compact_list_commands_scoped(
        "craft__craft_call_tool",
        &json!({ "app": "Word", "tool": "LIST_COMMANDS" }),
        &big_payload,
        "format bold",
        None,
    );
    assert!(
        compacted_bridge_upper
            .as_deref()
            .is_some_and(|s| s.len() <= SCOPED_LIST_COMMANDS_MAX_BYTES),
        "craft__craft_call_tool with uppercase tool name must still be compacted <= 2,400 bytes"
    );
}

#[tokio::test]
async fn multi_domain_subtool_isolation_and_swarm_empty_registry_fallback() {
    // 1. Multi-domain SubtoolSearchOptions isolation across full 5,802-entry bundled index
    let subtools = bundled_craft_subtools().unwrap();
    let hits = subtools.search(
        "gaussian blur redact frame table VLOOKUP",
        &SubtoolSearchOptions {
            top_k: 20,
            domain: None,
            domains: vec![AppDomain::Word, AppDomain::Excel],
            subdomain: None,
            servers: Vec::new(),
            strict_domain_filter: true,
            include_destructive: true,
        },
    );
    assert!(!hits.is_empty());
    assert!(
        hits.iter()
            .all(|h| matches!(h.domain, Some(AppDomain::Word | AppDomain::Excel))),
        "multi-domain search leaked outside Word/Excel: {:?}",
        hits.iter().map(|h| (&h.server_id, h.domain)).collect::<Vec<_>>()
    );

    // Even if `servers` lists another app (`photo`), `domains` + `strict_domain_filter: true` must not leak it.
    let bounded_hits = subtools.search(
        "gaussian blur table",
        &SubtoolSearchOptions {
            top_k: 12,
            domain: None,
            domains: vec![AppDomain::Word, AppDomain::Excel],
            subdomain: None,
            servers: vec!["word".into(), "grid".into(), "photo".into()],
            strict_domain_filter: true,
            include_destructive: true,
        },
    );
    assert!(
        bounded_hits
            .iter()
            .all(|h| matches!(h.domain, Some(AppDomain::Word | AppDomain::Excel))),
        "multi-domain search leaked photo despite strict domain filter: {:?}",
        bounded_hits.iter().map(|h| &h.server_id).collect::<Vec<_>>()
    );

    // 2. SwarmOrchestrator clean fallback when tool_registry is empty and worker.servers is non-empty
    struct EmptyRegistryFallbackLlm;
    impl LlmProvider for EmptyRegistryFallbackLlm {
        fn chat<'life0, 'async_trait>(
            &'life0 self,
            req: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            let sys = req.messages.first().map(|m| m.content.as_str()).unwrap_or("");
            let usr_all: String = req
                .messages
                .iter()
                .filter(|m| m.role == MessageRole::User)
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let resp = if sys.contains("Swarm Orchestrator Planner") {
                ChatResponse {
                    content: json!({
                        "goal": "Fallback with non-empty server",
                        "analysis": "Empty registry fallback",
                        "selectedSkills": [],
                        "tasks": [{
                            "agentKey": "worker-1",
                            "name": "Worker 1",
                            "objective": "Write output.txt",
                            "assignedSkills": [],
                            "servers": ["photo"],
                            "dependsOn": [],
                            "expectedOutputs": ["output.txt"]
                        }]
                    })
                    .to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 10, completion_tokens: 5 },
                }
            } else if sys.contains("Swarm Quality Evaluator") {
                ChatResponse {
                    content: json!({
                        "approved": true,
                        "score": 95,
                        "summary": "OK",
                        "findings": [],
                        "reworkTargets": []
                    })
                    .to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 10, completion_tokens: 5 },
                }
            } else if sys.contains("Swarm Skill-Improver Agent") {
                ChatResponse {
                    content: "fallback".to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 10, completion_tokens: 5 },
                }
            } else if usr_all.contains("(`worker-1`)")
                && req.messages.iter().all(|m| m.role != MessageRole::Tool)
            {
                assert!(
                    !req.tools.iter().any(|t| t.name == "search_available_tools"),
                    "empty registry fallback must not expose dynamic meta-tools"
                );
                ChatResponse {
                    content: "Writing file via builtin".to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("w1".to_string()),
                        name: "file__write_text".to_string(),
                        arguments: json!({ "path": "output.txt", "content": "ok" }),
                    }],
                    usage: TokenUsage { prompt_tokens: 10, completion_tokens: 5 },
                }
            } else {
                ChatResponse {
                    content: "Done".to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 10, completion_tokens: 5 },
                }
            };
            Box::pin(async move { Ok(resp) })
        }

        fn model_name(&self) -> &str {
            "empty-reg-fallback-llm"
        }
    }

    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
    let mut cfg = AppConfig::default();
    cfg.harness.dynamic_routing_enabled = true;
    cfg.mcp.servers.insert(
        "photo".to_string(),
        McpServerConfig::stdio("nonexistent-photo-binary", vec![]),
    );
    let mcp = Arc::new(McpSupervisor::new(cfg.mcp.servers.clone(), Duration::from_secs(5), 40));
    let empty_embedder = default_embedder();
    let empty_reg = Arc::new(RwLock::new(
        ToolRegistry::build_from_tools(Vec::new(), empty_embedder.as_ref()).unwrap(),
    ));

    let orch = SwarmOrchestrator::new(
        storage,
        knowledge,
        mcp,
        Arc::new(EmptyRegistryFallbackLlm),
        paths,
        &cfg,
    )
    .with_tool_registry(empty_reg);
    let run = orch
        .create_run(CreateSwarmRequest {
            prompt: "Empty registry fallback with photo server".to_string(),
            input_path: None,
            workspace: ws.to_string_lossy().to_string(),
            max_rework_rounds: 0,
            skill_hints: Vec::new(),
            auto_apply_skill_improvements: false,
        })
        .unwrap();
    let detail = orch.execute_run(&run.id, &[], false).await.unwrap();
    assert_eq!(detail.run.status, SwarmStatus::Completed);
}
