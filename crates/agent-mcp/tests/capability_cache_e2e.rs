use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use agent_mcp::{McpCapabilityCache, McpPool, server_fingerprint};
use agent_types::McpServerConfig;
use serde_json::json;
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
async fn persistent_capability_cache_auto_learn_reload_invalidate_and_warmup_e2e() {
    let bin = mock_craft_bin();
    let tmp = TempDir::new().unwrap();
    let cache_path = tmp.path().join("cache").join("mcp_capabilities.json");
    let word_bin = tmp.path().join(if cfg!(windows) {
        "word-craft-test.exe"
    } else {
        "word-craft-test"
    });
    std::fs::copy(&bin, &word_bin).unwrap();

    let word_cfg = McpServerConfig::stdio(
        word_bin.to_string_lossy().to_string(),
        vec![
            "--app".to_string(),
            "word".to_string(),
            "--real-schema".to_string(),
        ],
    );
    let fp1 = server_fingerprint(&word_cfg);

    let mut servers1 = BTreeMap::new();
    servers1.insert("word".to_string(), word_cfg.clone());

    // 1. Auto-learn on first list_active_tools + list_commands call -> persists to disk
    let cache1 = Arc::new(McpCapabilityCache::load_or_new(cache_path.clone()));
    let pool1 = McpPool::new(servers1, Duration::from_secs(10), 40)
        .with_capability_cache(Arc::clone(&cache1));

    let tools1 = pool1.list_active_tools(&["word".to_string()]).await.unwrap();
    assert!(tools1.iter().any(|t| t.name == "word__list_commands"));
    let cmd_res = pool1
        .call_tool("word__list_commands", json!({}))
        .await
        .unwrap();
    assert!(!cmd_res.is_error);

    assert!(cache_path.exists(), "capability cache JSON must be written to disk");
    let cached1 = cache1
        .get_if_fresh("word", &fp1)
        .expect("fresh capability entry after tools + list_commands");
    assert_eq!(cached1.tools.len(), tools1.len());
    assert!(cached1.commands.contains_key("para.style"));
    assert!(cached1.commands.contains_key("format.bold"));
    assert!(cached1.commands.contains_key("file.exportPdf"));

    let digest1 = pool1.cached_capability_digest(&["word".to_string()], 900);
    assert!(digest1.contains("word__save_document") || digest1.contains("save_document"));
    assert!(digest1.contains("para.style"));
    pool1.shutdown_all().await;

    // 2. Reload from disk into a fresh McpPool: list_active_tools uses disk cache WITHOUT spawning
    let crash_marker = tmp.path().join("should_not_spawn.marker");
    let mut reload_cfg = word_cfg.clone();
    reload_cfg
        .env
        .insert("MOCK_CRASH_ONCE".to_string(), "1".to_string());
    reload_cfg.env.insert(
        "MOCK_CRASH_MARKER".to_string(),
        crash_marker.to_string_lossy().to_string(),
    );
    let mut servers2 = BTreeMap::new();
    servers2.insert("word".to_string(), reload_cfg);

    let cache2 = Arc::new(McpCapabilityCache::load_or_new(cache_path.clone()));
    let pool2 = McpPool::new(servers2, Duration::from_secs(10), 40)
        .with_capability_cache(Arc::clone(&cache2));

    let tools2 = pool2.list_active_tools(&["word".to_string()]).await.unwrap();
    assert_eq!(tools2.len(), tools1.len());
    assert!(
        !crash_marker.exists(),
        "list_active_tools must return cached tools without spawning child process"
    );
    assert!(
        !pool2
            .cached_capability_digest(&["word".to_string()], 900)
            .is_empty()
    );
    pool2.shutdown_all().await;

    // 3. Fingerprint invalidation when binary changes (append byte -> size changes)
    {
        let mut f = OpenOptions::new().append(true).open(&word_bin).unwrap();
        f.write_all(&[0u8]).unwrap();
    }
    let fp2 = server_fingerprint(&word_cfg);
    assert_ne!(fp1, fp2, "binary mutation must change server_fingerprint");
    assert!(
        cache2.get_if_fresh("word", &fp2).is_none(),
        "stale cache must not match mutated binary fingerprint"
    );

    // 4. Warmup probing on a fresh cache + fresh binary discovers tools AND list_commands
    let warm_bin = tmp.path().join(if cfg!(windows) {
        "word-warm-test.exe"
    } else {
        "word-warm-test"
    });
    std::fs::copy(&bin, &warm_bin).unwrap();
    let warm_cache_path = tmp.path().join("cache").join("warm_capabilities.json");
    let mut servers3 = BTreeMap::new();
    servers3.insert(
        "word".to_string(),
        McpServerConfig::stdio(
            warm_bin.to_string_lossy().to_string(),
            vec![
                "--app".to_string(),
                "word".to_string(),
                "--real-schema".to_string(),
            ],
        ),
    );
    let cache3 = Arc::new(McpCapabilityCache::load_or_new(warm_cache_path.clone()));
    let pool3 = McpPool::new(servers3, Duration::from_secs(10), 40)
        .with_capability_cache(Arc::clone(&cache3));

    let warm_summary = pool3
        .warm_servers_capabilities(&["word".to_string()], Duration::from_secs(10))
        .await;
    assert_eq!(warm_summary.len(), 1);
    let tool_count = warm_summary[0].1.as_ref().expect("warmup succeeded");
    assert!(*tool_count >= 5);

    let warmed = cache3
        .get_any("word")
        .expect("warmup must populate capability cache");
    assert!(warmed.commands.contains_key("para.style"));
    assert!(warmed.commands.contains_key("text.newParagraph"));
    assert!(warm_cache_path.exists());

    pool3.shutdown_all().await;
}
