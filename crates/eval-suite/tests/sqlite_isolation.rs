use std::fs;
use std::sync::Arc;

use agent_knowledge::documents_rag::{
    DocumentRagHit, DocumentsRagStore, index_documents_dir, search_documents,
    search_documents_with_budget,
};
use agent_storage::{
    ExecutionPlan, FrictionSignalKind, NewChatLogEntry, NewRoutingProposal, NewTaskCheckpoint,
    RoutingProposalStatus, Storage,
};
use eval_suite::collect_files_recursive;
use mcp_router::{
    AppDomain, HybridRetriever, SemanticRoutingCache, SubtoolIndex, SubtoolSearchOptions,
    ToolRegistry, build_mock_catalog, bundled_craft_subtools, default_embedder,
};
use tempfile::TempDir;

#[test]
fn chat_logs_and_documents_rag_operate_without_tools_index_and_sqlite_has_zero_tool_tables() {
    // 1. Isolated SQLite directory: NO tools_index.bin present or needed.
    let sqlite_dir = TempDir::new().unwrap();
    let db_path = sqlite_dir.path().join("state.db");
    let snaps_dir = sqlite_dir.path().join("snapshots");
    let docs_dir = sqlite_dir.path().join("personal_docs");
    fs::create_dir_all(&docs_dir).unwrap();

    fs::write(
        docs_dir.join("finance_sop.md"),
        "# Finance SOP\n\n## Invoice Reconciliation\nCompare PO quantities against vendor PDF invoices before posting to ERP.\n\n## Travel Policy\nSubmit meal and flight receipts within 14 calendar days.\n",
    )
    .unwrap();

    let storage = Storage::open(&db_path, &snaps_dir).unwrap();
    let rag = DocumentsRagStore::new(storage.clone()).unwrap();

    let chunk_count = index_documents_dir(&rag, &docs_dir).unwrap();
    assert_eq!(chunk_count, 2);

    let hits: Vec<DocumentRagHit> =
        search_documents(&rag, "vendor PDF invoices PO quantities", 4).unwrap();
    assert!(!hits.is_empty());
    assert_eq!(hits[0].citation(), "finance_sop.md > Invoice Reconciliation");

    let budgeted = search_documents_with_budget(&rag, "travel receipts", None, 4, 240).unwrap();
    assert!(!budgeted.is_empty());

    // Exercise chat_logs + tool audit logs in SQLite.
    let u1 = storage
        .append_chat_log(&NewChatLogEntry::message(
            "eval-sess-1",
            1,
            "user",
            "Kiểm tra hóa đơn nhà cung cấp",
        ))
        .unwrap();
    let t1 = storage
        .append_chat_log(
            &NewChatLogEntry::tool_call(
                "eval-sess-1",
                1,
                "tool",
                "Executed pdf__extract_tables",
                "pdf__extract_tables",
            )
            .with_tool_args_json(r#"{"path":"invoice.pdf"}"#)
            .with_tool_result_summary("Extracted 3 line items")
            .with_latency_ms(19),
        )
        .unwrap();
    let a1 = storage
        .append_chat_log(&NewChatLogEntry::message(
            "eval-sess-1",
            1,
            "assistant",
            "Đã trích xuất 3 dòng hóa đơn.",
        ))
        .unwrap();

    let logs = storage.list_chat_logs("eval-sess-1").unwrap();
    assert_eq!(
        logs.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![u1.id, t1.id, a1.id]
    );
    let audits = storage.list_tool_audit_logs("eval-sess-1").unwrap();
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].tool_name.as_deref(), Some("pdf__extract_tables"));
    assert_eq!(audits[0].latency_ms, 19);

    assert_eq!(storage.delete_chat_logs("eval-sess-1").unwrap(), 3);
    assert!(storage.list_chat_logs("eval-sess-1").unwrap().is_empty());

    // Exercise task_checkpoints in SQLite without tools_index.bin.
    let plan = ExecutionPlan {
        task_summary: "Reconcile vendor PDF invoices".to_string(),
        steps: vec!["Extract invoice lines".to_string(), "Compare against PO".to_string()],
        target_domains: vec!["pdf".to_string(), "excel".to_string()],
    };
    let saved_cp = storage
        .save_task_checkpoint(
            &NewTaskCheckpoint::new("eval-job-iso-1", 1, "executing")
                .with_plan(&plan)
                .unwrap()
                .with_active_session_tools(&["pdf__extract_tables".to_string()])
                .unwrap(),
        )
        .unwrap();
    assert_eq!(saved_cp.task_id, "eval-job-iso-1");
    let latest_cp = storage
        .get_latest_task_checkpoint("eval-job-iso-1")
        .unwrap()
        .unwrap();
    assert_eq!(latest_cp.parse_plan().unwrap(), Some(plan));

    // Exercise routing_proposals in SQLite without tools_index.bin.
    let mut new_prop = NewRoutingProposal::new(
        FrictionSignalKind::RetrievalMiss,
        "Lập bảng kê chi tiết nghiệm thu",
        "grid__write_sheet",
        "Đề xuất bổ sung từ khóa bảng kê nghiệm thu.",
    );
    new_prop.job_id = Some("eval-job-iso-1".to_string());
    new_prop.proposed_tags = vec!["nghiem thu".to_string(), "bang ke".to_string()];
    new_prop.confidence = 0.88;
    let saved_prop = storage.insert_routing_proposal(&new_prop).unwrap();
    assert_eq!(saved_prop.status, RoutingProposalStatus::Pending);
    assert_eq!(
        storage
            .list_routing_proposals_for_job("eval-job-iso-1")
            .unwrap()
            .len(),
        1
    );

    // Confirm zero tools_index.bin, subtools_index.bin, or routing_cache.bin exists in the SQLite workspace.
    assert!(!sqlite_dir.path().join("tools_index.bin").exists());
    assert!(!sqlite_dir.path().join("subtools_index.bin").exists());
    assert!(!sqlite_dir.path().join("routing_cache.bin").exists());

    // Inspect sqlite_master on `eaa_system.db`: system tables exist, personal RAG tables are isolated in `eaa_knowledge.db`.
    let master_objects: Vec<(String, String)> = storage
        .with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT type, name FROM sqlite_master WHERE type IN ('table', 'view', 'index') ORDER BY name",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            let mut items = Vec::new();
            for row in rows {
                items.push(row?);
            }
            Ok(items)
        })
        .unwrap();

    assert!(
        master_objects
            .iter()
            .any(|(t, n)| t == "table" && n == "chat_logs")
    );
    assert!(
        master_objects
            .iter()
            .any(|(t, n)| t == "index" && n == "idx_chat_logs_session")
    );
    assert!(
        master_objects
            .iter()
            .any(|(t, n)| t == "table" && n == "checkpoints")
    );
    assert!(
        master_objects
            .iter()
            .any(|(t, n)| t == "index" && n == "idx_checkpoints_task")
    );
    assert!(
        master_objects
            .iter()
            .any(|(t, n)| t == "view" && n == "task_checkpoints")
    );
    assert!(
        master_objects
            .iter()
            .any(|(t, n)| t == "table" && n == "routing_proposals")
    );
    assert!(
        master_objects
            .iter()
            .any(|(t, n)| t == "index" && n == "idx_routing_proposals_status")
    );
    assert!(
        master_objects
            .iter()
            .any(|(t, n)| t == "index" && n == "idx_routing_proposals_job")
    );
    assert!(
        master_objects
            .iter()
            .any(|(t, n)| t == "table" && n == "mcp_tools")
    );
    assert!(
        master_objects
            .iter()
            .any(|(t, n)| t == "table" && n == "tool_embeddings")
    );
    // Dual-DB isolation: personal RAG tables live in `eaa_knowledge.db`, not `eaa_system.db`.
    for legacy_rag in [
        "knowledge_chunks",
        "knowledge_fts",
        "knowledge_embeddings",
        "document_chunks",
        "chunks_fts",
        "chunks_vec",
    ] {
        assert!(
            !master_objects
                .iter()
                .any(|(t, n)| t == "table" && n == legacy_rag),
            "personal RAG table `{legacy_rag}` must be isolated in eaa_knowledge.db, not eaa_system.db"
        );
    }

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
            "unexpected tool-index {obj_type} `{name}` found in sqlite_master"
        );
    }

    // 2. Isolated tools_index.bin + subtools_index.bin + routing_cache.bin directory: NO SQLite files created or required.
    let index_dir = TempDir::new().unwrap();
    let index_path = index_dir.path().join("tools_index.bin");
    let subtools_path = index_dir.path().join("subtools_index.bin");
    let cache_path = index_dir.path().join("routing_cache.bin");
    let embedder = default_embedder();
    let registry = ToolRegistry::build_from_tools(build_mock_catalog(), embedder.as_ref()).unwrap();
    registry.save_bincode(&index_path).unwrap();

    let loaded = Arc::new(ToolRegistry::load_bincode(&index_path).unwrap());
    let retriever = HybridRetriever::new(Arc::clone(&loaded), Arc::clone(&embedder));
    let retrieved = retriever.search("extract tables from invoice.pdf", None, 5).unwrap();
    assert!(retrieved.iter().any(|h| h.full_name == "pdf__extract_tables"));

    let subtool_index = bundled_craft_subtools().unwrap();
    subtool_index.save_bincode(&subtools_path).unwrap();
    let loaded_subtools = SubtoolIndex::load_bincode(&subtools_path).unwrap();
    assert_eq!(loaded_subtools.len(), subtool_index.len());
    let sub_hits = loaded_subtools.search(
        "làm mờ gaussian blur",
        &SubtoolSearchOptions {
            top_k: 5,
            domain: Some(AppDomain::Photo),
            ..Default::default()
        },
    );
    assert!(!sub_hits.is_empty());
    assert!(sub_hits.iter().all(|h| h.server_id == "photo"));

    let mut routing_cache = SemanticRoutingCache::new();
    let query_vec = embedder.embed_one("extract tables from invoice.pdf").unwrap();
    routing_cache.record(
        query_vec,
        Some(AppDomain::Pdf),
        vec!["pdf__extract_tables".to_string()],
    );
    routing_cache.save_bincode(&cache_path).unwrap();
    let loaded_cache = SemanticRoutingCache::load_bincode(&cache_path).unwrap();
    assert_eq!(loaded_cache.len(), 1);

    let index_files = collect_files_recursive(index_dir.path()).unwrap();
    assert_eq!(index_files, vec![cache_path, subtools_path, index_path]);
    for file in &index_files {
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
