use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use agent_llm::{
    DEFAULT_MAX_OUTPUT_TOKENS, REASONING_MAX_OUTPUT_TOKENS, build_ollama_payload,
    build_openai_payload,
};
use agent_types::{JobStatus, McpServerConfig, Message, Role};
use tempfile::TempDir;

fn mock_craft_bin() -> PathBuf {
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
        assert!(
            candidate.exists(),
            "mock-craft-mcp binary missing at {}",
            candidate.display()
        );
        candidate
    })
    .clone()
}

#[tokio::test]
async fn chat_send_poem_to_docx_keeps_system_prompt_compact_and_caps_output_tokens() {
    let bin = mock_craft_bin();
    let data_dir = TempDir::new().unwrap();
    // Copy mock binary under a non-`mock-craft-mcp` stem so `repair_mcp_servers_with_policy`
    // does not prune test MCP servers during `update_config`.
    let test_bin_dir = data_dir.path().join("test-bins");
    std::fs::create_dir_all(&test_bin_dir).unwrap();
    let test_bin = test_bin_dir.join(if cfg!(windows) {
        "artcraft-test.exe"
    } else {
        "artcraft-test"
    });
    std::fs::copy(&bin, &test_bin).unwrap();

    let rt = agent_runtime::AgentRuntime::open(Some(data_dir.path().to_path_buf())).unwrap();
    rt.update_config(|cfg| {
        cfg.llm.provider = "scripted".to_string();
        cfg.mcp.servers.insert(
            "word".to_string(),
            McpServerConfig::stdio(
                test_bin.to_string_lossy().to_string(),
                vec![
                    "--app".to_string(),
                    "word".to_string(),
                    "--real-schema".to_string(),
                ],
            ),
        );
        for app in ["grid", "deck", "pdf", "cad", "fig", "film"] {
            cfg.mcp.servers.insert(
                app.to_string(),
                McpServerConfig::stdio(
                    test_bin.to_string_lossy().to_string(),
                    vec!["--app".to_string(), app.to_string()],
                ),
            );
        }
    })
    .unwrap();
    rt.seed_role_knowledge(&[Role::Office]).unwrap();

    // Turn 1: poem request (unrelated email/invoice knowledge pruned)
    let conv_id = rt
        .chat_send(
            "Viết một bài thơ lục bát, chúc mừng ngày thành lập quân đội nhân dân việt nam 22/12",
            None,
            None,
            Some("scripted"),
        )
        .unwrap();
    let job_t1 = rt.storage().get_job(&conv_id).unwrap();
    let msgs_t1: Vec<Message> = serde_json::from_str(&job_t1.messages_json).unwrap();
    let sys_t1 = &msgs_t1[0].content;

    assert!(
        sys_t1.len() < 8_000,
        "Turn 1 poem system prompt should stay compact (<8000 chars), got {} chars",
        sys_t1.len()
    );
    assert!(!sys_t1.contains("Thanh toán và hóa đơn"));
    assert!(!sys_t1.contains("Nguyên tắc an toàn dữ liệu ngoài"));

    let done_t1 = rt.run(&conv_id).await.unwrap();
    assert_eq!(done_t1.status, JobStatus::Completed);

    // Turn 2: follow-up asking to write to .docx -> ecosystem trims to WordCraft and
    // Harness::run_job injects concise WordCraft <app_playbooks>
    rt.chat_send(
        "hãy viết vào file docx để lưu trong workspace",
        Some(&conv_id),
        None,
        Some("scripted"),
    )
    .unwrap();
    let done_t2 = rt.run(&conv_id).await.unwrap();
    assert_eq!(done_t2.status, JobStatus::Completed);

    let msgs_t2: Vec<Message> = serde_json::from_str(&done_t2.messages_json).unwrap();
    let sys_t2 = &msgs_t2[0].content;

    assert!(
        sys_t2.len() < 16_500,
        "Turn 2 WordCraft system prompt (including full active docx skill up to 4000 chars + dynamic subtools + builtins + playbook + user_rules) should stay bounded (<16500 bytes), got {} bytes",
        sys_t2.len()
    );
    assert!(sys_t2.contains("WordCraft (`word__*`)"));
    assert!(sys_t2.contains("doc__markdown_to_docx"));
    assert!(sys_t2.contains("word__save_document"));
    assert!(
        sys_t2.contains("unlock_raw_craft_tools"),
        "missing Tier-3 escape hatch guidance in sys_t2:\n{sys_t2}"
    );
    assert!(sys_t2.contains("doc__ooxml_validate"));
    assert!(!sys_t2.contains("FilmCraft (`film__*`)"));
    assert!(!sys_t2.contains("EffectCraft (`effect__*`)"));
    assert!(!sys_t2.contains("CADCraft (`cad__*`)"));
    assert!(!sys_t2.contains("### file (`file__*`)"));
    assert!(!sys_t2.contains("### doc (`doc__*`)"));

    // Verify default & reasoning LLM output token caps are wired on Ollama & OpenAI payloads
    let ollama_reasoning = build_ollama_payload("qwen3:32b", &[Message::user("hi")], &[]);
    assert_eq!(
        ollama_reasoning["options"]["num_predict"],
        REASONING_MAX_OUTPUT_TOKENS
    );
    let ollama_standard = build_ollama_payload("llama3.2:latest", &[Message::user("hi")], &[]);
    assert_eq!(
        ollama_standard["options"]["num_predict"],
        DEFAULT_MAX_OUTPUT_TOKENS
    );
    let openai_payload = build_openai_payload("gpt-4o", &[Message::user("hi")], &[]);
    assert_eq!(openai_payload["max_tokens"], DEFAULT_MAX_OUTPUT_TOKENS);

    let rt_arc = Arc::new(rt);
    rt_arc.mcp_arc().shutdown_all().await;
}

#[tokio::test]
async fn runtime_wires_capability_cache_survives_config_update_and_restarts_cleanly() {
    let bin = mock_craft_bin();
    let data_dir = TempDir::new().unwrap();
    let test_bin_dir = data_dir.path().join("test-bins");
    std::fs::create_dir_all(&test_bin_dir).unwrap();
    let test_bin = test_bin_dir.join(if cfg!(windows) {
        "wordcraft-runtime-test.exe"
    } else {
        "wordcraft-runtime-test"
    });
    std::fs::copy(&bin, &test_bin).unwrap();

    let word_cfg = McpServerConfig::stdio(
        test_bin.to_string_lossy().to_string(),
        vec![
            "--app".to_string(),
            "word".to_string(),
            "--real-schema".to_string(),
        ],
    );
    let fp = agent_mcp::server_fingerprint(&word_cfg);

    {
        let rt = agent_runtime::AgentRuntime::open(Some(data_dir.path().to_path_buf())).unwrap();
        let cache_before = rt.capability_cache();
        rt.update_config(|cfg| {
            cfg.llm.provider = "scripted".to_string();
            cfg.mcp.servers.clear();
            cfg.mcp.servers.insert("word".to_string(), word_cfg.clone());
        })
        .unwrap();
        assert!(
            Arc::ptr_eq(&cache_before, &rt.capability_cache()),
            "update_config must preserve the shared capability cache Arc"
        );

        rt.warm_mcp_capability_cache().await;
        let cached = rt
            .capability_cache()
            .get_if_fresh("word", &fp)
            .expect("warm_mcp_capability_cache must populate disk cache");
        assert!(cached.commands.contains_key("para.style"));
        assert!(
            data_dir
                .path()
                .join("cache")
                .join("mcp_capabilities.json")
                .exists()
        );
        rt.mcp_arc().shutdown_all().await;
    }

    // Reopen runtime on the same data_dir and confirm cached capabilities survive restart
    let rt2 = agent_runtime::AgentRuntime::open(Some(data_dir.path().to_path_buf())).unwrap();
    let persisted = rt2
        .capability_cache()
        .get_if_fresh("word", &fp)
        .expect("reopened runtime must load persisted MCP capability cache from disk");
    assert!(persisted.commands.contains_key("para.style"));
    rt2.mcp_arc().shutdown_all().await;
}
