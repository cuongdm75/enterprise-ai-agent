use std::fs;
use std::path::Path;
use std::sync::Arc;

use agent_harness::friction::{
    FrictionTracker, contains_raw_json_or_toml, synthesize_deterministic_proposal,
};
use agent_runtime::{
    AgentRuntime, ExportPackOptions, MergeMode, optimization_pack::PreviewOptimizationPackReport,
};
use agent_storage::RoutingProposalStatus;
use agent_types::Message;
use eval_suite::{collect_files_recursive, resolve_mock_craft_mcp_bin};
use mcp_router::{
    AppDomain, EmbedderCompatibility, HybridRetriever, SemanticRoutingCache, ToolOverride,
    ToolOverrides, diagnose_routing,
};
use serde_json::json;
use tempfile::TempDir;

fn build_apps_toml(bin_path: &Path) -> String {
    let escaped_bin = serde_json::to_string(&bin_path.to_string_lossy().as_ref())
        .expect("serialize mock-craft-mcp binary path");
    let mut out = String::new();
    for app in ["word", "grid", "deck", "cad", "pdf"] {
        out.push_str(&format!(
            "[apps.{app}]\ncommand = {escaped_bin}\nargs = [\"--app\", \"{app}\"]\n\n"
        ));
    }
    out
}

fn assert_sqlite_has_zero_tool_tables(rt: &AgentRuntime) {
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
}

fn assert_no_extra_sqlite_in_data_dir(data_dir: &Path) {
    let files = collect_files_recursive(data_dir).expect("list data dir files");
    for file in &files {
        let lower = file.to_string_lossy().to_ascii_lowercase();
        let file_name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if matches!(
            file_name,
            "state.db"
                | "state.db-wal"
                | "state.db-shm"
                | "eaa_system.db"
                | "eaa_system.db-wal"
                | "eaa_system.db-shm"
                | "eaa_knowledge.db"
                | "eaa_knowledge.db-wal"
                | "eaa_knowledge.db-shm"
        ) {
            continue;
        }
        assert!(
            !lower.ends_with(".db")
                && !lower.ends_with(".sqlite")
                && !lower.ends_with(".sqlite3")
                && !lower.ends_with("-wal")
                && !lower.ends_with("-shm"),
            "unexpected SQLite file in data dir: {}",
            file.display()
        );
    }
}

fn assert_isolated_index_dir_has_zero_sqlite(index_dir: &Path, tools_index_path: &Path) {
    let files = collect_files_recursive(index_dir).expect("list isolated index dir files");
    assert!(files.iter().any(|p| p == tools_index_path));
    for file in &files {
        let lower = file.to_string_lossy().to_ascii_lowercase();
        assert!(
            !lower.ends_with(".db")
                && !lower.ends_with(".sqlite")
                && !lower.ends_with(".sqlite3")
                && !lower.ends_with("-wal")
                && !lower.ends_with("-shm"),
            "unexpected SQLite file next to tools_index.bin: {}",
            file.display()
        );
    }
}

fn diagnose_tool(rt: &AgentRuntime, query: &str, tool_name: &str) -> (f32, usize) {
    let reg_arc = rt.tool_registry();
    let reg = reg_arc.read().expect("read tool registry");
    let retriever = HybridRetriever::new(Arc::new(reg.clone()), rt.embedder());
    let diag = diagnose_routing(&retriever, query, None, reg.len()).expect("diagnose_routing");
    diag.rows
        .iter()
        .find(|r| r.full_name == tool_name)
        .map(|r| (r.total_score, r.rank))
        .expect("target tool present in registry")
}

#[tokio::test]
async fn session10_cross_machine_optimization_pack_export_preview_import_and_revert_e2e() {
    let mock_bin = resolve_mock_craft_mcp_bin();
    let temp = TempDir::new().expect("create temp dir");

    let cfg_dir = temp.path().join("configs");
    fs::create_dir_all(&cfg_dir).expect("create configs dir");
    let apps_path = cfg_dir.join("apps.toml");
    fs::write(&apps_path, build_apps_toml(&mock_bin)).expect("write apps.toml");

    // 1. Machine A: sync real mock-craft-mcp tools, self-tune via FrictionTracker, apply, and export.
    let rt_a = AgentRuntime::open(Some(temp.path().join("machine_a_data")))
        .expect("open Machine A runtime");
    let sync_a = rt_a
        .sync_tools_with_options(None, Some(&apps_path), None, None)
        .await
        .expect("sync Machine A tools");
    assert!(sync_a.failed_servers.is_empty());
    assert!(sync_a.total_tools > 0);

    let intent_query = "Bang cham cong tang ca quy 4 xuat du lieu bang tinh nhan su";
    let mut tracker = FrictionTracker::from_messages(
        "job-machine-a-1",
        &[Message::user(intent_query)],
    );
    tracker.record_turn_candidates(intent_query, &["word__insert_table".to_string()]);
    tracker.record_discovery_meta_tool(
        "search_available_tools",
        &json!({ "query": "bang cham cong tang ca nhan su" }),
        &["grid__write_range".to_string()],
        false,
    );
    let friction_events = tracker.on_tool_success("grid__write_range", true);
    assert_eq!(friction_events.len(), 1);

    let mut proposal_input = synthesize_deterministic_proposal(&friction_events[0]);
    proposal_input.proposed_tags.extend([
        "cham_cong".to_string(),
        "tang_ca".to_string(),
        "nhan_su".to_string(),
        "bang_tinh".to_string(),
    ]);
    proposal_input.proposed_append_description =
        "Ghi bang cham cong tang ca nhan su theo vung o bang tinh Excel.".to_string();

    let saved_prop = rt_a
        .storage()
        .insert_routing_proposal(&proposal_input)
        .expect("insert Machine A routing proposal");
    let apply_a = rt_a
        .apply_improvement_proposal(&saved_prop.proposal_id)
        .expect("apply Machine A proposal");
    assert_eq!(apply_a.status, RoutingProposalStatus::Approved);

    let pack_path = temp.path().join("team-vietnam-excel.eaa-opt");
    let export_report = rt_a
        .export_optimization_pack(
            &pack_path,
            ExportPackOptions {
                name: "Vietnam HR & Finance Routing".to_string(),
                description: "Learned Excel timesheet routing rules from Machine A".to_string(),
                author: "Ops Team A".to_string(),
                include_routing_hints: true,
            },
        )
        .expect("export .eaa-opt pack");

    assert!(pack_path.is_file());
    assert!(export_report.file_size_bytes > 0);
    assert_eq!(export_report.manifest.tool_override_count, 1);
    assert_eq!(export_report.manifest.routing_hint_count, 1);
    assert!(!contains_raw_json_or_toml(&export_report.human_summary));

    // 2. Machine B: sync real mock-craft-mcp tools cleanly (no overrides yet).
    let rt_b = AgentRuntime::open(Some(temp.path().join("machine_b_data")))
        .expect("open Machine B runtime");
    let sync_b = rt_b
        .sync_tools_with_options(None, Some(&apps_path), None, None)
        .await
        .expect("sync Machine B tools");
    assert!(sync_b.failed_servers.is_empty());

    let (score_before, rank_before) = diagnose_tool(&rt_b, intent_query, "grid__write_range");

    // Pure read-only preview on empty Machine B (Merge mode).
    let preview_merge: PreviewOptimizationPackReport = rt_b
        .preview_optimization_pack(&pack_path, MergeMode::Merge)
        .expect("preview Merge on Machine B");
    assert!(preview_merge.sha256_verified);
    assert_eq!(
        preview_merge.embedder_compatibility,
        EmbedderCompatibility::ExactMatch
    );
    assert_eq!(preview_merge.diff.added_tools, 1);
    assert_eq!(preview_merge.diff.removed_tools, 0);
    assert_eq!(preview_merge.routing_hints_count, 1);
    assert_eq!(preview_merge.covered_domains, vec!["excel".to_string()]);
    assert!(!contains_raw_json_or_toml(&preview_merge.human_summary));
    assert!(!rt_b.paths().tool_overrides_path().exists());
    assert!(!rt_b.paths().routing_cache_path().exists());
    assert_eq!(rt_b.optimization_history_count().unwrap(), 0);

    // Tampered archive must be rejected before any snapshot or file write occurs.
    let mut tampered_bytes = fs::read(&pack_path).expect("read valid pack bytes");
    let mid = tampered_bytes.len() / 2;
    tampered_bytes[mid] ^= 0x55;
    let tampered_path = temp.path().join("tampered.eaa-opt");
    fs::write(&tampered_path, &tampered_bytes).expect("write tampered pack");
    assert!(
        rt_b.preview_optimization_pack(&tampered_path, MergeMode::Merge)
            .is_err()
    );
    assert!(
        rt_b.import_optimization_pack(&tampered_path, MergeMode::Merge)
            .is_err()
    );
    assert_eq!(rt_b.optimization_history_count().unwrap(), 0);

    // Seed Machine B with a pre-existing local override to test both Merge & Replace modes.
    let mut local_overrides = ToolOverrides::default();
    local_overrides.tools.insert(
        "word__insert_table".to_string(),
        ToolOverride {
            description: None,
            append_description: Some("Local Machine B table guidance.".to_string()),
            tags: vec!["local_word_table".to_string()],
            replace_tags: false,
            is_core: None,
            is_destructive: None,
            domain: Some(AppDomain::Word),
            dormant: false,
            exposure_tier: None,
        },
    );
    local_overrides
        .save_to_path(&rt_b.paths().tool_overrides_path())
        .expect("save Machine B pre-existing override");

    // Preview Replace mode shows word__insert_table removal + grid__write_range addition.
    let preview_replace = rt_b
        .preview_optimization_pack(&pack_path, MergeMode::Replace)
        .expect("preview Replace on Machine B");
    assert_eq!(preview_replace.diff.added_tools, 1);
    assert_eq!(preview_replace.diff.removed_tools, 1);

    // 3. Import in Merge mode -> keeps local word__insert_table + adds grid__write_range.
    let import_merge = rt_b
        .import_optimization_pack(&pack_path, MergeMode::Merge)
        .expect("import Merge on Machine B");
    assert!(import_merge.sha256_verified);
    assert_eq!(import_merge.merge_mode, MergeMode::Merge);
    assert_eq!(import_merge.total_overrides_after, 2);
    assert_eq!(import_merge.routing_hints_applied, 1);
    assert!(import_merge.routing_cache_warmed);
    assert_eq!(import_merge.history_count, 1);
    assert!(!contains_raw_json_or_toml(&import_merge.human_summary));

    let (score_after, rank_after) = diagnose_tool(&rt_b, intent_query, "grid__write_range");
    assert!(
        score_after > score_before,
        "expected grid__write_range score to improve after pack import: before={score_before}, after={score_after}"
    );
    assert!(
        rank_after <= rank_before,
        "expected grid__write_range rank to improve or stay #1: before={rank_before}, after={rank_after}"
    );

    // Verify routing_cache.bin is warmed for both global and Excel domain lookups.
    let mut cache_b = SemanticRoutingCache::load_bincode(&rt_b.paths().routing_cache_path())
        .expect("load Machine B routing_cache.bin");
    let q_vec = rt_b
        .embedder()
        .embed_one(intent_query)
        .expect("embed intent query");
    assert_eq!(
        cache_b.lookup_default(&q_vec, None),
        Some(vec!["grid__write_range".to_string()])
    );
    assert_eq!(
        cache_b.lookup_default(&q_vec, Some(AppDomain::Excel)),
        Some(vec!["grid__write_range".to_string()])
    );

    // 4. Import in Replace mode -> removes word__insert_table override, keeps only pack's 1 override.
    let import_replace = rt_b
        .import_optimization_pack(&pack_path, MergeMode::Replace)
        .expect("import Replace on Machine B");
    assert_eq!(import_replace.merge_mode, MergeMode::Replace);
    assert_eq!(import_replace.total_overrides_after, 1);
    assert_eq!(import_replace.history_count, 2);

    let replaced_ov = ToolOverrides::load_from_path(&rt_b.paths().tool_overrides_path())
        .expect("load replaced overrides");
    assert!(!replaced_ov.tools.contains_key("word__insert_table"));
    assert!(replaced_ov.tools.contains_key("grid__write_range"));

    // 5. Revert both imports via `revert_last_improvement()` -> restores prior overrides & cache.
    let rev_1 = rt_b
        .revert_last_improvement()
        .expect("revert Replace import");
    assert!(rev_1.restored_overrides);
    assert_eq!(rt_b.optimization_history_count().unwrap(), 1);
    let after_rev_1 = ToolOverrides::load_from_path(&rt_b.paths().tool_overrides_path())
        .expect("load overrides after revert 1");
    assert_eq!(after_rev_1.len(), 2);

    let rev_2 = rt_b
        .revert_last_improvement()
        .expect("revert Merge import");
    assert!(rev_2.restored_overrides);
    assert_eq!(rt_b.optimization_history_count().unwrap(), 0);
    let after_rev_2 = ToolOverrides::load_from_path(&rt_b.paths().tool_overrides_path())
        .expect("load overrides after revert 2");
    assert_eq!(after_rev_2.len(), 1);
    assert!(after_rev_2.tools.contains_key("word__insert_table"));
    assert!(!rt_b.paths().routing_cache_path().exists());

    let (score_reverted, _) = diagnose_tool(&rt_b, intent_query, "grid__write_range");
    assert!(
        (score_reverted - score_before).abs() < 1e-5,
        "expected reverted score {score_reverted} to match baseline {score_before}"
    );

    // 6. Verify SQLite isolation: zero "tool" substring in sqlite_master and no SQLite files next to tools_index.bin.
    assert_sqlite_has_zero_tool_tables(&rt_a);
    assert_sqlite_has_zero_tool_tables(&rt_b);
    assert_no_extra_sqlite_in_data_dir(&rt_a.paths().root);
    assert_no_extra_sqlite_in_data_dir(&rt_b.paths().root);

    // Also verify an isolated index directory (`tools_index.bin` + `routing_cache.bin` + `tool_overrides.toml`
    // separated from `state.db`) receives zero SQLite files during pack import & revert.
    let iso_sqlite_dir = temp.path().join("iso_sqlite");
    let iso_index_dir = temp.path().join("iso_index");
    fs::create_dir_all(&iso_sqlite_dir).expect("create iso_sqlite");
    fs::create_dir_all(&iso_index_dir).expect("create iso_index");
    let mut iso_paths = agent_types::DataPaths::from_root(iso_index_dir.clone());
    iso_paths.db_path = iso_sqlite_dir.join("state.db");
    iso_paths.snapshots_dir = iso_sqlite_dir.join("snapshots");
    iso_paths.ensure_dirs().expect("ensure iso dirs");
    let iso_storage =
        agent_storage::Storage::open(&iso_paths.db_path, &iso_paths.snapshots_dir)
            .expect("open isolated storage");
    let iso_embedder = rt_b.embedder();
    let baseline_reg = rt_b
        .tool_registry()
        .read()
        .expect("read baseline registry")
        .clone();
    baseline_reg
        .save_bincode(&iso_paths.tools_index_path)
        .expect("save isolated baseline tools_index.bin");
    let iso_engine = agent_runtime::SelfTuningEngine::new(
        iso_paths.clone(),
        iso_storage,
        Arc::new(std::sync::RwLock::new(baseline_reg)),
        iso_embedder,
    );
    iso_engine
        .import_optimization_pack(&pack_path, MergeMode::Merge)
        .expect("import pack into isolated index dir");
    assert_isolated_index_dir_has_zero_sqlite(&iso_index_dir, &iso_paths.tools_index_path);
    iso_engine
        .revert_last_improvement()
        .expect("revert pack in isolated index dir");
    assert_isolated_index_dir_has_zero_sqlite(&iso_index_dir, &iso_paths.tools_index_path);
}
