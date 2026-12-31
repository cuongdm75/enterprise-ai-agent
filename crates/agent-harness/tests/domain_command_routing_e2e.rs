use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use agent_harness::context::{SCOPED_LIST_COMMANDS_MAX_BYTES, compact_list_commands_scoped};
use agent_harness::swarm::{CreateSwarmRequest, SwarmOrchestrator};
use agent_harness::{CreateJobRequest, Harness};
use agent_knowledge::KnowledgeStore;
use agent_llm::{ChatRequest, ChatResponse, LlmError, LlmProvider, TokenUsage};
use agent_mcp::{MAX_DIGEST_CHARS_PER_SERVER, McpCapabilityCache, McpSupervisor, McpToolInfo};
use agent_storage::Storage;
use agent_types::{
    AppConfig, DataPaths, JobStatus, McpServerConfig, MessageRole, SwarmStatus, ToolCall,
};
use mcp_router::{
    AppDomain, HybridRetriever, MAX_META_TOOL_OUTPUT_BYTES, StickyToolTracker, SubtoolIndex,
    SubtoolKind, SubtoolSeed, ToolRegistry, bundled_craft_seeds, bundled_craft_subtools,
    bundled_craft_tools, default_embedder, execute_meta_tool_with_subtools_for_servers,
};
use serde_json::{Value, json};
use tempfile::TempDir;

fn resolve_mock_craft_bin() -> PathBuf {
    static BIN: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    BIN.get_or_init(|| {
        let exe_name = if cfg!(windows) {
            "mock-craft-mcp.exe"
        } else {
            "mock-craft-mcp"
        };
        let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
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
        assert!(candidate.exists(), "mock-craft-mcp binary missing at {}", candidate.display());
        candidate
    })
    .clone()
}

#[test]
fn bundled_310_tools_and_9638_subtools_100pct_domain_and_subdomain_coverage() {
    let tier1 = bundled_craft_tools().expect("bundled_craft_tools");
    assert_eq!(tier1.len(), 310);
    let mut tier1_servers = HashSet::new();
    let mut zalo_tools = 0usize;
    for (server_id, _info) in &tier1 {
        let dom = AppDomain::from_server_id(server_id);
        if server_id == "craft-anything" {
            assert!(
                dom.is_none(),
                "non-AppDomain Tier-1 server `{server_id}` unexpectedly mapped to {dom:?}"
            );
        } else if server_id == "zalo" {
            assert_eq!(
                dom,
                Some(AppDomain::Zalo),
                "Tier-1 server `zalo` must map to Some(AppDomain::Zalo)"
            );
            zalo_tools += 1;
        } else {
            assert!(
                dom.is_some(),
                "Tier-1 server `{server_id}` missing AppDomain mapping"
            );
        }
        tier1_servers.insert(server_id.clone());
    }
    assert_eq!(zalo_tools, 13, "expected all 13 bundled `zalo` Tier-1 tools");
    assert_eq!(tier1_servers.len(), 15);

    let subtools = bundled_craft_subtools().expect("bundled_craft_subtools");
    assert_eq!(subtools.len(), 9638);

    let tmp = TempDir::new().unwrap();
    let shards_dir = tmp.path().join("subtools");
    subtools.save_sharded(&shards_dir).unwrap();

    let mut total_from_single_shards = 0usize;
    for srv in [
        "word", "grid", "deck", "mail", "note", "pdf", "cad", "fig", "photo", "film", "effect",
        "solid", "vector",
    ] {
        let dom = AppDomain::from_server_id(srv).unwrap();
        let single = SubtoolIndex::load_sharded_for_domains(&shards_dir, &[dom]).unwrap();
        assert!(!single.is_empty(), "empty shard for {srv}");
        total_from_single_shards += single.len();

        let summaries = single.list_subdomains(Some(dom), &[srv.to_string()]);
        assert!(summaries.len() >= 4, "expected >=4 subdomains for {srv}");
        let max_bucket = summaries.iter().map(|s| s.count).max().unwrap_or(0);
        assert!(max_bucket < single.len(), "{srv} collapsed into 1 subdomain");
        assert!(max_bucket <= 260, "{srv} largest subdomain too coarse ({max_bucket} items)");

        for i in 0..single.len() {
            let entry = single.get(i).unwrap();
            assert_eq!(entry.domain, Some(dom));
            assert_eq!(entry.server_id, srv);
            assert!(!entry.subdomain.is_empty() && entry.subdomain != "general");
        }
    }
    assert_eq!(
        total_from_single_shards, 9638,
        "per-domain shards must sum to 100% of 9,638 subtools"
    );
}

#[test]
fn runtime_discovery_compaction_and_wrapper_and_non_json_bounding() {
    let seeds = bundled_craft_seeds().unwrap();
    let subtools = SubtoolIndex::build_from_seeds(seeds.clone());

    let make_payload = |server: &str, kind_filter: Option<SubtoolKind>| -> String {
        let cmds: Vec<Value> = seeds
            .iter()
            .filter(|s| s.server_id == server && kind_filter.is_none_or(|k| s.kind == k))
            .map(|s| {
                json!({
                    "id": s.subtool_id,
                    "category": s.category,
                    "label": s.title,
                    "description": s.description,
                    "params": s.params_compact,
                    "location": s.category,
                    "mutates": s.is_destructive,
                })
            })
            .collect();
        json!({ "total": cmds.len(), "commands": cmds }).to_string()
    };

    // 1. Unfiltered *_list_commands, *_command_list, grid__list_functions, pdf__tool_search -> <= 24 items & <= 2400B
    for (tool_name, server, kind_filter, query) in [
        ("word__list_commands", "word", Some(SubtoolKind::Command), "chèn bảng table"),
        ("photo__command_list", "photo", Some(SubtoolKind::Command), "gaussian blur"),
        ("grid__list_functions", "grid", Some(SubtoolKind::Function), "VLOOKUP"),
        ("pdf__tool_search", "pdf", Some(SubtoolKind::CompactTool), "ocr redact"),
    ] {
        let payload = make_payload(server, kind_filter);
        let out = compact_list_commands_scoped(tool_name, &json!({}), &payload, query, Some(&subtools))
            .expect("discovery tool should compact");
        assert!(out.len() <= SCOPED_LIST_COMMANDS_MAX_BYTES, "{tool_name} bytes {}", out.len());
        let item_lines = out
            .lines()
            .filter(|l| !l.is_empty() && !l.contains("commands:") && !l.starts_with("Showing "))
            .count();
        assert!(item_lines <= 24, "{tool_name} emitted {item_lines} > 24 lines");
        assert!(out.contains("Sub-domains:"), "{tool_name} missing Sub-domains summary");
    }

    // 2. Filtered discovery allows up to 32 items while staying <= 2,400B
    let photo_payload = make_payload("photo", None);
    let filtered_out = compact_list_commands_scoped(
        "photo__command_list",
        &json!({ "subdomain": "filters_effects", "query": "blur" }),
        &photo_payload,
        "blur",
        Some(&subtools),
    )
    .unwrap();
    assert!(filtered_out.len() <= SCOPED_LIST_COMMANDS_MAX_BYTES);
    let filtered_lines = filtered_out
        .lines()
        .filter(|l| !l.is_empty() && !l.contains("commands:") && !l.starts_with("Showing "))
        .count();
    assert!(filtered_lines <= 32);
    assert!(filtered_out.to_ascii_lowercase().contains("blur"));

    // 3. craft__craft_call_tool wrapper unwrapping
    let wrapped = compact_list_commands_scoped(
        "craft__craft_call_tool",
        &json!({ "app": "WordCraft", "tool": "list_commands", "args": { "query": "margin" } }),
        &make_payload("word", None),
        "page margins",
        Some(&subtools),
    )
    .unwrap();
    assert!(wrapped.len() <= SCOPED_LIST_COMMANDS_MAX_BYTES);
    assert!(wrapped.contains("[word]"));
    assert!(wrapped.to_ascii_lowercase().contains("margin"));

    // 4. Non-JSON plain-text fallback bounding
    let raw_text: String = (0..180)
        .map(|i| format!("plain.cmd.{i:03}: arbitrary plain text line with extra detail {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let bounded_plain = compact_list_commands_scoped(
        "film__command_list",
        &json!({}),
        &raw_text,
        "caption",
        Some(&subtools),
    )
    .unwrap();
    assert!(bounded_plain.len() <= SCOPED_LIST_COMMANDS_MAX_BYTES);
    assert!(bounded_plain.lines().count() <= 28);
}

#[test]
fn meta_tools_subdomain_discovery_and_4000_byte_output_budget() {
    let embedder = default_embedder();
    let reg = Arc::new(ToolRegistry::bundled_craft_registry(embedder.as_ref()).unwrap());
    let retriever = HybridRetriever::new(reg, embedder);

    // Build verbose subtool entries to stress-test progressive <= 4,000-byte budget enforcement
    let mut seeds = bundled_craft_seeds().unwrap();
    for i in 0..15 {
        seeds.push(SubtoolSeed {
            server_id: "photo".to_string(),
            subtool_id: format!("filter.stress.verbose_{i:02}"),
            parent_tool: "photo__command_run".to_string(),
            batch_tool: None,
            kind: SubtoolKind::Command,
            category: "Filter > Blur".to_string(),
            title: format!("Verbose Filter Effect {i}"),
            description: "X".repeat(320),
            params_compact: "Y".repeat(260),
            param_names: vec!["radius".to_string()],
            invocation_hint: "Z".repeat(240),
            is_destructive: false,
        });
    }
    let subtools = SubtoolIndex::build_from_seeds(seeds);
    let mut tracker = StickyToolTracker::new(5);
    let servers = vec!["photo".to_string(), "word".to_string()];

    // 1. activate_app_domain returns available_subdomains, top subtool_matches, and stays <= 4,000 bytes
    let act_out = execute_meta_tool_with_subtools_for_servers(
        "activate_app_domain",
        &json!({
            "domain": "photo",
            "task_hint": "làm mờ ảnh blur",
            "subdomain": "filters_effects",
            "include_subtools": true
        }),
        &retriever,
        Some(&subtools),
        Some(&servers),
        &mut tracker,
    )
    .unwrap();
    let act_bytes = serde_json::to_vec(&act_out).unwrap();
    assert!(
        act_bytes.len() <= MAX_META_TOOL_OUTPUT_BYTES,
        "activate_app_domain exceeded 4,000B: {}",
        act_bytes.len()
    );
    assert!(!act_out.available_subdomains.is_empty(), "expected available_subdomains on activation");
    assert!(!act_out.subtool_matches.is_empty(), "expected subtool_matches on activation");
    assert!(
        act_out.subtool_matches.iter().all(|s| s.subdomain == "filters_effects"),
        "expected subdomain filter honored on activate_app_domain"
    );

    // 2. search_available_tools with limit=99 (clamped to 15) + verbose matches still <= 4,000 bytes
    let search_out = execute_meta_tool_with_subtools_for_servers(
        "search_available_tools",
        &json!({
            "query": "filter stress verbose blur",
            "domain": "photo",
            "subdomain": "filters_effects",
            "limit": 99
        }),
        &retriever,
        Some(&subtools),
        Some(&servers),
        &mut tracker,
    )
    .unwrap();
    let search_bytes = serde_json::to_vec(&search_out).unwrap();
    assert!(
        search_bytes.len() <= MAX_META_TOOL_OUTPUT_BYTES,
        "search_available_tools exceeded 4,000B: {}",
        search_bytes.len()
    );
    assert!(search_out.matches.len() <= 15, "limit must clamp to <= 15");
    assert!(search_out.subtool_matches.len() <= 12);
    assert!(search_out.matches.iter().all(|m| m.server_id == "photo"));
}

#[test]
fn capability_cache_compact_digest_groups_prefixes_under_400_chars() {
    let tmp = TempDir::new().unwrap();
    let cache = McpCapabilityCache::load_or_new(tmp.path().join("caps.json"));
    cache.upsert_tools(
        "photo",
        "fp-photo-v1".to_string(),
        vec![
            McpToolInfo {
                name: "command_list".to_string(),
                description: "List commands".to_string(),
                input_schema: json!({"type": "object"}),
                annotations: None,
            },
            McpToolInfo {
                name: "command_run".to_string(),
                description: "Run command".to_string(),
                input_schema: json!({"type": "object"}),
                annotations: None,
            },
        ],
        None,
    );

    let mut cmds = BTreeMap::new();
    for i in 0..500 {
        let prefix = match i % 4 {
            0 => "adjust",
            1 => "filter",
            2 => "image",
            _ => "layer",
        };
        cmds.insert(
            format!("{prefix}.cmd_{i:03}"),
            "{\"radius\": number, \"opacity\": number}".to_string(),
        );
    }
    cache.merge_commands("photo", "fp-photo-v1".to_string(), cmds);

    let digest = cache.format_compact_digest(&["photo".to_string()], MAX_DIGEST_CHARS_PER_SERVER);
    assert!(!digest.is_empty());
    assert!(
        digest.chars().count() <= MAX_DIGEST_CHARS_PER_SERVER,
        "digest exceeded {MAX_DIGEST_CHARS_PER_SERVER} chars: {}",
        digest.chars().count()
    );
    assert!(digest.contains("commands(500) groups:"), "expected grouped summary, got: {digest}");
    assert!(
        !digest.contains("{\"radius\""),
        "digest must not dump raw alphabetical parameter strings: {digest}"
    );
}

struct MultiDomainInspectingLlm {
    turns: Mutex<VecDeque<ChatResponse>>,
    observed_system_prompts: Mutex<Vec<String>>,
    observed_tools_per_turn: Mutex<Vec<Vec<String>>>,
    observed_tool_results: Mutex<Vec<String>>,
}

impl MultiDomainInspectingLlm {
    fn new(responses: Vec<ChatResponse>) -> Self {
        Self {
            turns: Mutex::new(VecDeque::from(responses)),
            observed_system_prompts: Mutex::new(Vec::new()),
            observed_tools_per_turn: Mutex::new(Vec::new()),
            observed_tool_results: Mutex::new(Vec::new()),
        }
    }
}

impl LlmProvider for MultiDomainInspectingLlm {
    fn chat<'life0, 'async_trait>(
        &'life0 self,
        req: ChatRequest,
    ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let sys = req
                .messages
                .iter()
                .find(|m| m.role == MessageRole::System)
                .map(|m| m.content.clone())
                .unwrap_or_default();
            self.observed_system_prompts.lock().unwrap().push(sys);
            self.observed_tools_per_turn
                .lock()
                .unwrap()
                .push(req.tools.iter().map(|t| t.name.clone()).collect());
            let tool_msgs: Vec<String> = req
                .messages
                .iter()
                .filter(|m| m.role == MessageRole::Tool)
                .map(|m| m.content.clone())
                .collect();
            *self.observed_tool_results.lock().unwrap() = tool_msgs;
            self.turns.lock().unwrap().pop_front().ok_or(LlmError::ScriptExhausted)
        })
    }

    fn model_name(&self) -> &str {
        "multi-domain-inspecting-llm"
    }
}

#[tokio::test]
async fn harness_multi_domain_turn1_scoping_and_cross_domain_meta_tool_e2e() {
    let bin = resolve_mock_craft_bin();
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let knowledge = KnowledgeStore::new(storage.clone()).unwrap();

    let mut cfg = AppConfig::default();
    cfg.harness.dynamic_routing_enabled = true;
    cfg.harness.dynamic_tool_limit = 12;
    cfg.harness.sticky_turn_window = 4;
    for srv in ["word", "grid", "fig"] {
        cfg.mcp.servers.insert(
            srv.to_string(),
            McpServerConfig::stdio(
                bin.to_string_lossy().to_string(),
                vec!["--app".to_string(), srv.to_string(), "--real-schema".to_string()],
            ),
        );
    }

    let mcp = Arc::new(McpSupervisor::new(cfg.mcp.servers.clone(), Duration::from_secs(15), 96));
    let embedder = default_embedder();
    let reg = Arc::new(RwLock::new(
        ToolRegistry::bundled_craft_registry(embedder.as_ref()).unwrap(),
    ));
    let subtools = Arc::new(RwLock::new(bundled_craft_subtools().unwrap()));

    let llm = Arc::new(MultiDomainInspectingLlm::new(vec![
        // Turn 1: cross-domain discovery into `fig` while prompt is scoped to `word` + `grid`
        ChatResponse {
            content: "Checking fig components.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("tc_search_fig".to_string()),
                name: "search_available_tools".to_string(),
                arguments: json!({
                    "query": "create component",
                    "domain": "fig",
                    "subdomain": "components_variables",
                    "limit": 4
                }),
            }],
            usage: TokenUsage::default(),
        },
        // Turn 2: call word__list_commands {} (compacted via scoped wrapper)
        ChatResponse {
            content: "Checking word commands.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("tc_word_lc".to_string()),
                name: "word__list_commands".to_string(),
                arguments: json!({}),
            }],
            usage: TokenUsage::default(),
        },
        // Turn 3: done
        ChatResponse {
            content: "Completed multi-domain routing check.".to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        },
    ]));

    let harness = Harness::new(
        storage,
        knowledge,
        mcp,
        Arc::clone(&llm) as Arc<dyn LlmProvider>,
        paths,
        &cfg,
    )
    .with_tool_registry(reg)
    .with_subtool_index(subtools)
    .with_embedder(embedder);

    let job = harness
        .create_job(CreateJobRequest {
            title: "Multi-domain Word and Grid task".to_string(),
            source: "chat".to_string(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["word".to_string(), "grid".to_string(), "fig".to_string()],
            user_prompt: "Chèn bảng vào bao_cao.docx và tính hàm VLOOKUP trong bang_tinh.xlsx".to_string(),
        })
        .unwrap();

    let finished = harness.run_job(&job.id, None).await.unwrap();
    assert_eq!(finished.status, JobStatus::Completed);

    // Turn 1 <relevant_subtools> must stay scoped to `word`/`grid` (no `fig` / `photo` / `cad` bleed)
    let sys_prompts = llm.observed_system_prompts.lock().unwrap();
    let turn1_sys = &sys_prompts[0];
    if let Some(start) = turn1_sys.find("<relevant_subtools>") {
        let end = turn1_sys[start..].find("</relevant_subtools>").map(|e| start + e).unwrap_or(turn1_sys.len());
        let block = &turn1_sys[start..end];
        assert!(
            !block.contains("[fig]") && !block.contains("[photo]") && !block.contains("[cad]"),
            "Turn-1 <relevant_subtools> leaked outside word+grid: {block}"
        );
    }

    // Turn 2 must have `fig__run_command` unlocked via explicit cross-domain `search_available_tools`!
    let tools_per_turn = llm.observed_tools_per_turn.lock().unwrap();
    assert!(tools_per_turn[0].len() <= 12);
    assert!(tools_per_turn[1].len() <= 12);
    assert!(
        tools_per_turn[1].iter().any(|t| t == "fig__run_command"),
        "expected cross-domain search_available_tools to unlock fig__run_command in Turn 2: {:?}",
        tools_per_turn[1]
    );

    let tool_results = llm.observed_tool_results.lock().unwrap();
    assert!(tool_results.iter().any(|r| r.contains("component.create")));
    assert!(tool_results.iter().all(|r| r.len() <= MAX_META_TOOL_OUTPUT_BYTES));
}

#[tokio::test]
async fn swarm_orchestrator_scoped_routing_and_empty_registry_fallback_e2e() {
    struct SwarmTestLlm {
        worker_calls: AtomicUsize,
        saw_meta_tools: AtomicBool,
        saw_scoped_subtools: AtomicBool,
        observed_tool_caps: Mutex<Vec<usize>>,
        observed_tool_results: Mutex<Vec<String>>,
    }

    impl LlmProvider for SwarmTestLlm {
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
                        "goal": "Photo blur check",
                        "analysis": "Single photo worker",
                        "selectedSkills": [],
                        "tasks": [{
                            "agentKey": "photo-editor",
                            "name": "Photo Editor",
                            "objective": "Apply gaussian blur to banner photo",
                            "assignedSkills": [],
                            "servers": ["photo"],
                            "dependsOn": [],
                            "expectedOutputs": ["done.txt"]
                        }]
                    })
                    .to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 20, completion_tokens: 10 },
                }
            } else if sys.contains("Swarm Quality Evaluator") {
                ChatResponse {
                    content: json!({
                        "approved": true,
                        "score": 96,
                        "summary": "Verified",
                        "findings": [],
                        "reworkTargets": []
                    })
                    .to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 15, completion_tokens: 8 },
                }
            } else if sys.contains("Swarm Skill-Improver Agent") {
                ChatResponse {
                    content: "fallback".to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 10, completion_tokens: 5 },
                }
            } else if usr_all.contains("(`photo-editor`)") {
                let n = self.worker_calls.fetch_add(1, Ordering::SeqCst);
                self.observed_tool_caps.lock().unwrap().push(req.tools.len());
                if req.tools.iter().any(|t| t.name == "activate_app_domain")
                    && req.tools.iter().any(|t| t.name == "search_available_tools")
                {
                    self.saw_meta_tools.store(true, Ordering::SeqCst);
                }
                if usr_all.contains("<relevant_subtools>")
                    && usr_all.contains("[photo]")
                    && !usr_all.contains("[word]")
                {
                    self.saw_scoped_subtools.store(true, Ordering::SeqCst);
                }
                for m in req.messages.iter().filter(|m| m.role == MessageRole::Tool) {
                    self.observed_tool_results.lock().unwrap().push(m.content.clone());
                }
                match n {
                    0 => ChatResponse {
                        content: "Activating photo filters_effects subdomain.".to_string(),
                        tool_calls: vec![ToolCall {
                            id: Some("w_act".to_string()),
                            name: "activate_app_domain".to_string(),
                            arguments: json!({
                                "domain": "photo",
                                "task_hint": "gaussian blur",
                                "subdomain": "filters_effects"
                            }),
                        }],
                        usage: TokenUsage { prompt_tokens: 20, completion_tokens: 10 },
                    },
                    1 => ChatResponse {
                        content: "Writing deliverable.".to_string(),
                        tool_calls: vec![ToolCall {
                            id: Some("w_file".to_string()),
                            name: "file__write_text".to_string(),
                            arguments: json!({
                                "path": "done.txt",
                                "content": "ok"
                            }),
                        }],
                        usage: TokenUsage { prompt_tokens: 20, completion_tokens: 10 },
                    },
                    _ => ChatResponse {
                        content: "Finished photo task.".to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage { prompt_tokens: 15, completion_tokens: 8 },
                    },
                }
            } else {
                ChatResponse {
                    content: "ok".to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 10, completion_tokens: 5 },
                }
            };
            Box::pin(async move { Ok(resp) })
        }

        fn model_name(&self) -> &str {
            "swarm-scoped-test-llm"
        }
    }

    // Case A: SwarmOrchestrator with populated ToolRegistry + SubtoolIndex
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws_scoped");
    fs::create_dir_all(&ws).unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let knowledge = KnowledgeStore::new(storage.clone()).unwrap();

    let mut cfg = AppConfig::default();
    cfg.harness.dynamic_routing_enabled = true;
    cfg.harness.dynamic_tool_limit = 12;
    cfg.mcp.servers.insert(
        "photo".to_string(),
        McpServerConfig::stdio("nonexistent-photo-not-spawned-during-meta", vec![]),
    );
    let mcp = Arc::new(McpSupervisor::new(cfg.mcp.servers.clone(), Duration::from_secs(10), 40));

    let embedder = default_embedder();
    let reg = Arc::new(RwLock::new(
        ToolRegistry::bundled_craft_registry(embedder.as_ref()).unwrap(),
    ));
    let subtools = Arc::new(RwLock::new(bundled_craft_subtools().unwrap()));

    let llm = Arc::new(SwarmTestLlm {
        worker_calls: AtomicUsize::new(0),
        saw_meta_tools: AtomicBool::new(false),
        saw_scoped_subtools: AtomicBool::new(false),
        observed_tool_caps: Mutex::new(Vec::new()),
        observed_tool_results: Mutex::new(Vec::new()),
    });

    let orch = SwarmOrchestrator::new(storage, knowledge, mcp, llm.clone(), paths, &cfg)
        .with_tool_registry(reg)
        .with_subtool_index(subtools);

    let req = CreateSwarmRequest {
        prompt: "Blur photo banner".to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 0,
        skill_hints: Vec::new(),
        auto_apply_skill_improvements: false,
    };
    let run = orch.create_run(req.clone()).unwrap();
    let detail = orch.execute_run(&run.id, &[], false).await.unwrap();
    assert_eq!(detail.run.status, SwarmStatus::Completed);
    assert!(llm.saw_meta_tools.load(Ordering::SeqCst), "swarm worker must receive pinned meta-tools");
    assert!(llm.saw_scoped_subtools.load(Ordering::SeqCst), "swarm worker must receive [photo]-scoped <relevant_subtools>");
    assert!(
        llm.observed_tool_caps.lock().unwrap().iter().all(|&c| c <= 12),
        "swarm worker exceeded dynamic_tool_limit=12: {:?}",
        *llm.observed_tool_caps.lock().unwrap()
    );
    let results = llm.observed_tool_results.lock().unwrap().clone();
    assert!(
        results.iter().any(|r| r.contains("filters_effects") && r.len() <= MAX_META_TOOL_OUTPUT_BYTES),
        "expected activate_app_domain output with filters_effects <= 4000B: {results:?}"
    );

    // Case B: Empty ToolRegistry falls back cleanly without error
    let tmp_fb = TempDir::new().unwrap();
    let ws_fb = tmp_fb.path().join("ws_fb");
    fs::create_dir_all(&ws_fb).unwrap();
    let paths_fb = DataPaths::from_root(tmp_fb.path().join("data"));
    paths_fb.ensure_dirs().unwrap();
    let storage_fb = Storage::open(&paths_fb.db_path, &paths_fb.snapshots_dir).unwrap();
    let knowledge_fb = KnowledgeStore::new(storage_fb.clone()).unwrap();
    let mut cfg_fb = AppConfig::default();
    cfg_fb.harness.dynamic_routing_enabled = true;
    let mcp_fb = Arc::new(McpSupervisor::new(cfg_fb.mcp.servers.clone(), Duration::from_secs(10), 40));
    let empty_embedder = default_embedder();
    let empty_reg = Arc::new(RwLock::new(
        ToolRegistry::build_from_tools(Vec::new(), empty_embedder.as_ref()).unwrap(),
    ));

    struct FallbackWorkerLlm;
    impl LlmProvider for FallbackWorkerLlm {
        fn chat<'life0, 'async_trait>(
            &'life0 self,
            req: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            let sys = req.messages.first().map(|m| m.content.as_str()).unwrap_or("");
            let usr_all: String = req.messages.iter().filter(|m| m.role == MessageRole::User).map(|m| m.content.as_str()).collect::<Vec<_>>().join("\n");
            let resp = if sys.contains("Swarm Orchestrator Planner") {
                ChatResponse {
                    content: json!({
                        "goal": "Fallback check",
                        "analysis": "Empty registry fallback",
                        "selectedSkills": [],
                        "tasks": [{
                            "agentKey": "fallback-worker",
                            "name": "Fallback Worker",
                            "objective": "Write fallback.txt",
                            "assignedSkills": [],
                            "servers": [],
                            "dependsOn": [],
                            "expectedOutputs": ["fallback.txt"]
                        }]
                    }).to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 10, completion_tokens: 5 },
                }
            } else if sys.contains("Swarm Quality Evaluator") {
                ChatResponse {
                    content: json!({ "approved": true, "score": 95, "summary": "OK", "findings": [], "reworkTargets": [] }).to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 10, completion_tokens: 5 },
                }
            } else if sys.contains("Swarm Skill-Improver Agent") {
                ChatResponse { content: "fallback".to_string(), tool_calls: Vec::new(), usage: TokenUsage { prompt_tokens: 10, completion_tokens: 5 } }
            } else if usr_all.contains("(`fallback-worker`)") && !usr_all.contains("Wrote fallback.txt") && req.messages.iter().all(|m| m.role != MessageRole::Tool) {
                ChatResponse {
                    content: "Writing file".to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("fb_w".to_string()),
                        name: "file__write_text".to_string(),
                        arguments: json!({ "path": "fallback.txt", "content": "ok" }),
                    }],
                    usage: TokenUsage { prompt_tokens: 10, completion_tokens: 5 },
                }
            } else {
                ChatResponse { content: "Wrote fallback.txt".to_string(), tool_calls: Vec::new(), usage: TokenUsage { prompt_tokens: 10, completion_tokens: 5 } }
            };
            Box::pin(async move { Ok(resp) })
        }
        fn model_name(&self) -> &str { "fallback-llm" }
    }

    let orch_fb = SwarmOrchestrator::new(storage_fb, knowledge_fb, mcp_fb, Arc::new(FallbackWorkerLlm), paths_fb, &cfg_fb)
        .with_tool_registry(empty_reg);
    let run_fb = orch_fb.create_run(CreateSwarmRequest {
        prompt: "Fallback check".to_string(),
        input_path: None,
        workspace: ws_fb.to_string_lossy().to_string(),
        max_rework_rounds: 0,
        skill_hints: Vec::new(),
        auto_apply_skill_improvements: false,
    }).unwrap();
    let detail_fb = orch_fb.execute_run(&run_fb.id, &[], false).await.unwrap();
    assert_eq!(detail_fb.run.status, SwarmStatus::Completed);
}
