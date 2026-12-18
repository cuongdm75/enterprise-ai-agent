use std::fs;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_mcp::McpConnectionPool;
use agent_runtime::{AgentRuntime, AppsSyncConfig};
use eval_suite::resolve_mock_craft_mcp_bin;
use mcp_router::{
    HybridRetriever, ToolRegistry, default_embedder, diagnose_routing, format_diagnostic_table,
};
use serde_json::json;
use tempfile::TempDir;

fn build_apps_toml(bin_path: &std::path::Path, overrides_line: Option<&str>) -> String {
    // Serialize via serde_json so Windows backslashes are properly escaped inside TOML basic strings.
    let escaped_bin = serde_json::to_string(&bin_path.to_string_lossy().as_ref())
        .expect("serialize mock-craft-mcp binary path");

    let mut out = String::new();
    if let Some(ov) = overrides_line {
        let escaped_ov = serde_json::to_string(ov).expect("serialize overrides path");
        out.push_str(&format!("overrides = {escaped_ov}\n\n"));
    }

    for app in ["word", "grid", "deck", "cad", "pdf"] {
        out.push_str(&format!(
            "[apps.{app}]\ncommand = {escaped_bin}\nargs = [\"--app\", \"{app}\"]\n\n"
        ));
    }
    out
}

#[tokio::test]
async fn session6_sync_overrides_diagnose_and_lazy_pool_execution_e2e() {
    let mock_bin = resolve_mock_craft_mcp_bin();

    let temp = TempDir::new().expect("create temp dir");
    let data_dir = temp.path().join("data");
    let cfg_dir = temp.path().join("configs");
    let work_dir = temp.path().join("workspace");
    fs::create_dir_all(&cfg_dir).expect("create configs dir");
    fs::create_dir_all(&work_dir).expect("create workspace dir");

    let baseline_apps_path = cfg_dir.join("apps_baseline.toml");
    fs::write(&baseline_apps_path, build_apps_toml(&mock_bin, None))
        .expect("write baseline apps.toml");

    let overrides_path = cfg_dir.join("tool_overrides.toml");
    fs::write(
        &overrides_path,
        r#"
[tools."word__insert_table"]
domain = "word"
append_description = " Chèn bảng tổng hợp báo cáo tài chính quarterly ledger matrix vào tài liệu Word Markdown."
tags = ["bang_tong_hop", "tai_chinh", "ledger_matrix", "quarterly_summary", "chen_bang_word"]

[tools."grid__write_range"]
domain = "excel"
append_description = " Ghi dữ liệu ngân sách doanh thu theo vùng ô A1:C10 trong bảng tính Excel."
tags = ["ngan_sach", "doanh_thu", "bang_tinh", "vung_o_excel"]
"#,
    )
    .expect("write tool_overrides.toml");

    let apps_path = cfg_dir.join("apps.toml");
    fs::write(
        &apps_path,
        build_apps_toml(&mock_bin, Some("tool_overrides.toml")),
    )
    .expect("write apps.toml");

    let rt = AgentRuntime::open(Some(data_dir.clone())).expect("open AgentRuntime");

    // 1. Sync a baseline index (without overrides) to a custom path so we can compare scores.
    let baseline_index_path = temp.path().join("baseline_tools_index.bin");
    let baseline_report = rt
        .sync_tools_with_options(
            None,
            Some(&baseline_apps_path),
            None,
            Some(&baseline_index_path),
        )
        .await
        .expect("baseline sync_tools_with_options");
    assert_eq!(baseline_report.overrides_applied, 0);
    assert!(baseline_report.failed_servers.is_empty());
    assert_eq!(
        baseline_report.servers_synced,
        vec![
            "cad".to_string(),
            "deck".to_string(),
            "grid".to_string(),
            "pdf".to_string(),
            "word".to_string(),
        ]
    );

    // 2. Sync with apps.toml + tool_overrides.toml into the runtime's tools_index.bin.
    let patched_report = rt
        .sync_tools_with_options(None, Some(&apps_path), Some(&overrides_path), None)
        .await
        .expect("patched sync_tools_with_options");
    assert!(
        patched_report.overrides_applied >= 2,
        "expected overrides_applied >= 2, got {}",
        patched_report.overrides_applied
    );
    assert!(patched_report.failed_servers.is_empty());
    assert_eq!(patched_report.servers_synced, baseline_report.servers_synced);
    assert_eq!(patched_report.index_path, rt.paths().tools_index_path);
    assert!(patched_report.index_path.is_file());

    // Measure ToolRegistry::load_bincode startup latency (< 20ms after warmup).
    let warmup_reg =
        ToolRegistry::load_bincode(&patched_report.index_path).expect("warmup load_bincode");
    assert_eq!(warmup_reg.len(), patched_report.total_tools);

    let load_start = Instant::now();
    let loaded_reg = Arc::new(
        ToolRegistry::load_bincode(&patched_report.index_path).expect("timed load_bincode"),
    );
    let load_elapsed = load_start.elapsed();
    assert!(
        load_elapsed < Duration::from_millis(20),
        "ToolRegistry::load_bincode took {:?}, expected < 20ms",
        load_elapsed
    );

    // Verify patched descriptions & tags are persisted in tools_index.bin.
    let word_entry = loaded_reg
        .get_entry("word__insert_table")
        .expect("word__insert_table present in index");
    assert!(
        word_entry
            .description
            .contains("quarterly ledger matrix")
    );
    assert!(word_entry.tags.iter().any(|t| t == "ledger_matrix"));
    assert!(word_entry.tags.iter().any(|t| t == "bang_tong_hop"));

    let grid_entry = loaded_reg
        .get_entry("grid__write_range")
        .expect("grid__write_range present in index");
    assert!(grid_entry.description.contains("ngân sách doanh thu"));
    assert!(grid_entry.tags.iter().any(|t| t == "ngan_sach"));
    assert!(grid_entry.tags.iter().any(|t| t == "vung_o_excel"));

    // Verify only expected system catalog tables (`mcp_tools`, `tool_embeddings`) exist in SQLite sqlite_master.
    let master_objects: Vec<(String, String)> = rt
        .storage()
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

    // 3. Verify diagnose_routing (top_k = 15) on Vietnamese & English prompts
    //    and compare against unpatched baseline.
    let embedder = default_embedder();
    let baseline_reg = Arc::new(
        ToolRegistry::load_bincode(&baseline_index_path).expect("load baseline index"),
    );
    let baseline_retriever = HybridRetriever::new(baseline_reg, Arc::clone(&embedder));
    let patched_retriever = HybridRetriever::new(Arc::clone(&loaded_reg), Arc::clone(&embedder));

    let vn_word_prompt = "Chèn bảng tổng hợp báo cáo tài chính quarterly ledger matrix vào Word";
    let vn_word_base = diagnose_routing(&baseline_retriever, vn_word_prompt, None, 15)
        .expect("baseline VN word diagnose_routing");
    let vn_word_diag = diagnose_routing(&patched_retriever, vn_word_prompt, None, 15)
        .expect("patched VN word diagnose_routing");

    assert_eq!(vn_word_diag.rows.len(), 15);
    let vn_word_row = vn_word_diag
        .rows
        .iter()
        .find(|r| r.full_name == "word__insert_table")
        .expect("word__insert_table in top 15");
    assert!(
        vn_word_row.rank <= 3,
        "expected word__insert_table in top 3 for VN prompt, got rank {}",
        vn_word_row.rank
    );
    let vn_word_base_score = vn_word_base
        .rows
        .iter()
        .find(|r| r.full_name == "word__insert_table")
        .map(|r| r.total_score)
        .unwrap_or(0.0);
    assert!(
        vn_word_row.total_score > vn_word_base_score,
        "expected patched total_score ({}) > baseline ({})",
        vn_word_row.total_score,
        vn_word_base_score
    );

    let table_output = format_diagnostic_table(&vn_word_diag);
    assert!(table_output.contains("semantic_score"));
    assert!(table_output.contains("keyword_score"));
    assert!(table_output.contains("total_score"));
    assert!(table_output.contains("word__insert_table"));

    let en_word_prompt = "Insert quarterly ledger matrix summary table into Word document";
    let en_word_base = diagnose_routing(&baseline_retriever, en_word_prompt, None, 15)
        .expect("baseline EN word diagnose_routing");
    let en_word_diag = diagnose_routing(&patched_retriever, en_word_prompt, None, 15)
        .expect("patched EN word diagnose_routing");
    assert_eq!(en_word_diag.rows.len(), 15);
    let en_word_row = en_word_diag
        .rows
        .iter()
        .find(|r| r.full_name == "word__insert_table")
        .expect("word__insert_table in EN top 15");
    assert!(
        en_word_row.rank <= 3,
        "expected word__insert_table in top 3 for EN prompt, got rank {}",
        en_word_row.rank
    );
    let en_word_base_score = en_word_base
        .rows
        .iter()
        .find(|r| r.full_name == "word__insert_table")
        .map(|r| r.total_score)
        .unwrap_or(0.0);
    assert!(en_word_row.total_score > en_word_base_score);

    let vn_grid_prompt = "Ghi dữ liệu ngân sách doanh thu theo vùng ô trong bảng tính Excel";
    let vn_grid_base = diagnose_routing(&baseline_retriever, vn_grid_prompt, None, 15)
        .expect("baseline VN grid diagnose_routing");
    let vn_grid_diag = diagnose_routing(&patched_retriever, vn_grid_prompt, None, 15)
        .expect("patched VN grid diagnose_routing");
    assert_eq!(vn_grid_diag.rows.len(), 15);
    let vn_grid_row = vn_grid_diag
        .rows
        .iter()
        .find(|r| r.full_name == "grid__write_range")
        .expect("grid__write_range in VN top 15");
    assert!(
        vn_grid_row.rank <= 3,
        "expected grid__write_range in top 3 for VN prompt, got rank {}",
        vn_grid_row.rank
    );
    let vn_grid_base_score = vn_grid_base
        .rows
        .iter()
        .find(|r| r.full_name == "grid__write_range")
        .map(|r| r.total_score)
        .unwrap_or(0.0);
    assert!(vn_grid_row.total_score > vn_grid_base_score);

    for row in &vn_word_diag.rows {
        assert!(row.semantic_score.is_finite());
        assert!(row.keyword_score.is_finite());
        assert!(row.total_score.is_finite());
    }

    // 4. Verify real execution via McpConnectionPool constructed from AppsSyncConfig.
    let apps_cfg = AppsSyncConfig::load_from_path(&apps_path).expect("load AppsSyncConfig");
    let pool = McpConnectionPool::new(apps_cfg.enabled_servers(), Duration::from_secs(10), 64);

    // Lazy spawn: zero running servers before any tool call.
    assert!(
        pool.running_servers().await.is_empty(),
        "expected 0 running servers before first call"
    );

    // Execute the #1 routed tool from diagnose_routing against a real file in temp workspace.
    let top_routed_tool = &vn_word_diag.rows[0].full_name;
    assert_eq!(
        top_routed_tool, "word__insert_table",
        "expected #1 routed tool to be word__insert_table, got {top_routed_tool}"
    );

    let out_md = work_dir.join("quarterly_ledger.md");
    let call_res = pool
        .call_tool(
            top_routed_tool,
            json!({
                "output": out_md.to_string_lossy(),
                "headers": ["Hang muc", "So luong", "Thanh tien"],
                "rows": [
                    ["May chu Q4", "2", "4000"],
                    ["Thiet bi mang", "4", "1200"]
                ],
                "alignment": "center"
            }),
        )
        .await
        .expect("execute #1 routed tool via McpConnectionPool");
    assert!(
        !call_res.is_error,
        "expected tool execution to succeed, got error: {}",
        call_res.text
    );

    assert!(out_md.is_file(), "expected output file {} to exist", out_md.display());
    let written = fs::read_to_string(&out_md).expect("read generated markdown file");
    assert!(written.contains("| Hang muc | So luong | Thanh tien |"));
    assert!(written.contains("| :---: | :---: | :---: |"));
    assert!(written.contains("| May chu Q4 | 2 | 4000 |"));

    // Only the `word` MCP server should have been lazily spawned.
    assert_eq!(
        pool.running_servers().await,
        vec!["word".to_string()],
        "expected only `word` server running after executing word__insert_table"
    );

    pool.shutdown_all().await;
    assert!(
        pool.running_servers().await.is_empty(),
        "expected 0 running servers after shutdown_all"
    );
}
