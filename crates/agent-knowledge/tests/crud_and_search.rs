use agent_knowledge::{
    DEFAULT_EMBED_DIM, DEFAULT_WORKSPACE_ID, DocumentListFilter, HybridSearchOptions,
    KnowledgeStore, ManualKnowledgeInput, build_hybrid_fts_query, encode_vec_slice,
};
use rusqlite::params;

#[test]
fn full_crud_lifecycle_and_zero_orphan_vectors() {
    let kb = KnowledgeStore::open_in_memory().unwrap();
    let engine = kb.hybrid_search_engine();

    // 1. Workspaces & rename
    kb.ensure_workspace("ws_ops", "Operations", None).unwrap();
    kb.ensure_workspace("ws_hr", "Human Resources", None)
        .unwrap();
    assert!(
        kb.rename_workspace("ws_ops", "Operations V2", Some("SOPs & manuals"))
            .unwrap()
    );
    let workspaces = kb.list_workspaces().unwrap();
    let ops = workspaces.iter().find(|w| w.id == "ws_ops").unwrap();
    assert_eq!(ops.name, "Operations V2");
    assert_eq!(ops.description, "SOPs & manuals");

    // 2. Add manual note, markdown, and atomic Q&A
    let note_doc = kb
        .add_manual_knowledge(&ManualKnowledgeInput {
            workspace_id: "ws_ops".to_string(),
            title: "Quick Note".to_string(),
            content: "Kiểm tra đường truyền dự phòng trước mỗi ca trực.".to_string(),
            tag: "Note".to_string(),
            source_kind: "manual_note".to_string(),
        })
        .unwrap();
    assert_eq!(note_doc.source_type, "manual_note");
    assert_eq!(note_doc.file_path, format!("manual://{}", note_doc.id));
    assert_eq!(note_doc.chunk_count, 1);

    let md_doc = kb
        .add_manual_knowledge(&ManualKnowledgeInput {
            workspace_id: "ws_ops".to_string(),
            title: "SOP Deployment".to_string(),
            content: concat!(
                "# Quy trình Triển khai\n\n",
                "## Bước 1 Chuẩn bị\n",
                "Kiểm tra cấu hình Nginx và biến môi trường trước khi release.\n\n",
                "## Bước 2 Xác minh\n",
                "Chạy smoke test endpoint healthz sau khi deploy production.\n"
            )
            .to_string(),
            tag: "SOP".to_string(),
            source_kind: "markdown".to_string(),
        })
        .unwrap();
    assert_eq!(md_doc.source_type, "markdown");
    assert_eq!(md_doc.chunk_count, 2);

    let qa_doc = kb
        .add_manual_knowledge(&ManualKnowledgeInput {
            workspace_id: "ws_ops".to_string(),
            title: "FAQ Reset MFA".to_string(),
            content: concat!(
                "# Q: How to reset MFA?\n\n",
                "## A: Contact IT Desk\n",
                "Submit ticket BM-04/KT with manager approval to reset MFA token."
            )
            .to_string(),
            tag: "FAQ".to_string(),
            source_kind: "qa".to_string(),
        })
        .unwrap();
    assert_eq!(qa_doc.source_type, "qa");
    // Q&A stays atomic even though content contains multiple markdown headings.
    assert_eq!(qa_doc.chunk_count, 1);

    // 3. Paginate, filter, get_document, list_document_chunks
    let page1 = kb
        .list_documents_paginated(&DocumentListFilter {
            workspace_id: Some("ws_ops".to_string()),
            limit: 2,
            offset: 0,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page1.total, 3);
    assert_eq!(page1.items.len(), 2);

    let page2 = kb
        .list_documents_paginated(&DocumentListFilter {
            workspace_id: Some("ws_ops".to_string()),
            limit: 2,
            offset: 2,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page2.total, 3);
    assert_eq!(page2.items.len(), 1);

    let qa_filtered = kb
        .list_documents_paginated(&DocumentListFilter {
            source_type: Some("qa".to_string()),
            query: Some("mfa".to_string()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(qa_filtered.total, 1);
    assert_eq!(qa_filtered.items[0].id, qa_doc.id);

    assert_eq!(
        kb.get_document(&md_doc.id).unwrap().unwrap().file_name,
        "SOP Deployment"
    );
    let md_chunks = kb.list_document_chunks(&md_doc.id).unwrap();
    assert_eq!(md_chunks.len(), 2);

    // 4. Update metadata including moving workspace (must update chunks_vec partition key)
    let moved = kb
        .update_document_metadata(
            &note_doc.id,
            Some("Backup Link Checklist"),
            Some("Runbook"),
            Some("ws_hr"),
        )
        .unwrap()
        .unwrap();
    assert_eq!(moved.workspace_id, "ws_hr");
    assert_eq!(moved.file_name, "Backup Link Checklist");
    assert_eq!(moved.tag, "Runbook");

    // Must be found in ws_hr and NOT leak into ws_ops.
    let hr_hits = engine
        .search(
            "duong truyen du phong",
            &HybridSearchOptions::new(5).with_workspace("ws_hr"),
        )
        .unwrap();
    assert_eq!(hr_hits.len(), 1);
    assert_eq!(hr_hits[0].doc_id, note_doc.id);
    assert_eq!(hr_hits[0].tag, "Runbook");

    let ops_leak = engine
        .search(
            "duong truyen du phong",
            &HybridSearchOptions::new(5).with_workspace("ws_ops"),
        )
        .unwrap();
    assert!(ops_leak.iter().all(|h| h.doc_id != note_doc.id));

    // 5. Update full document content (re-chunk + reuse unchanged embedding)
    let orig_chunks = kb.list_document_chunks(&md_doc.id).unwrap();
    let orig_first_blob: Vec<u8> = kb
        .with_conn(|conn| {
            Ok(conn.query_row(
                "SELECT embedding FROM chunks_vec WHERE chunk_id = ?1",
                params![orig_chunks[0].id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    let updated_doc = kb
        .update_document_content(
            &md_doc.id,
            concat!(
                "# Quy trình Triển khai\n\n",
                "## Bước 1 Chuẩn bị\n",
                "Kiểm tra cấu hình Nginx và biến môi trường trước khi release.\n\n",
                "## Bước 2 Xác minh mới\n",
                "Kiểm chứng endpoint readiness và latency p99 sau deploy.\n"
            ),
            Some("SOP Deployment v2"),
            Some("SOP-V2"),
        )
        .unwrap()
        .unwrap();
    assert_eq!(updated_doc.file_name, "SOP Deployment v2");
    assert_eq!(updated_doc.tag, "SOP-V2");
    assert_eq!(updated_doc.chunk_count, 2);

    let new_chunks = kb.list_document_chunks(&md_doc.id).unwrap();
    let new_first_blob: Vec<u8> = kb
        .with_conn(|conn| {
            Ok(conn.query_row(
                "SELECT embedding FROM chunks_vec WHERE chunk_id = ?1",
                params![new_chunks[0].id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    // Unchanged first chunk reuses identical vector blob.
    assert_eq!(new_first_blob, orig_first_blob);

    // 6. Edit single chunk -> reflected immediately in BOTH FTS5 and vector search
    let edited = kb
        .update_chunk_content(
            new_chunks[1].id,
            Some("Bước 2 Kiểm tra Canary"),
            "Theo dõi chỉ số canary telemetry token ZX-9012 trước khi rollout.",
        )
        .unwrap()
        .unwrap();
    assert_eq!(edited.heading, "Bước 2 Kiểm tra Canary");
    assert!(edited.content.contains("ZX-9012"));

    let edited_hits = engine
        .search(
            "canary telemetry ZX-9012",
            &HybridSearchOptions::new(5).with_workspace("ws_ops"),
        )
        .unwrap();
    assert!(!edited_hits.is_empty());
    assert_eq!(edited_hits[0].chunk_id, edited.id);
    assert!(edited_hits[0].fts_rank.is_some());
    assert!(edited_hits[0].vec_rank.is_some());

    // Old phrase must not match FTS anymore (hash-n-gram vec fallback may still have low random overlap).
    let stale_fts_count: i64 = kb
        .with_conn(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM chunks_fts WHERE chunks_fts MATCH '\"readiness\" OR \"latency\" OR \"p99\"'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(stale_fts_count, 0);
    let stale_hits = engine
        .search(
            "readiness latency p99",
            &HybridSearchOptions::new(5).with_workspace("ws_ops"),
        )
        .unwrap();
    assert!(
        stale_hits
            .iter()
            .all(|h| h.chunk_id != edited.id || h.fts_rank.is_none())
    );

    // 7. Delete single chunk -> updates parent chunk_count
    assert!(kb.delete_chunk(new_chunks[0].id).unwrap());
    let after_del_chunk = kb.get_document(&md_doc.id).unwrap().unwrap();
    assert_eq!(after_del_chunk.chunk_count, 1);
    assert_eq!(kb.list_document_chunks(&md_doc.id).unwrap().len(), 1);

    // 8. Delete document -> 0 orphan chunks_vec rows & 0 FTS ghost hits
    assert!(kb.delete_document(&qa_doc.id).unwrap());
    assert!(!kb.delete_document(&qa_doc.id).unwrap());
    assert!(kb.get_document(&qa_doc.id).unwrap().is_none());

    let health = kb.get_kb_health().unwrap();
    assert!(health.healthy, "expected healthy KB, got: {health:?}");
    assert_eq!(health.orphan_vec_rows, 0);
    assert_eq!(health.total_vec_rows, health.total_chunks);
    assert_eq!(health.total_fts_rows, health.total_chunks);

    let ghost_fts: i64 = kb
        .with_conn(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM chunks_fts WHERE chunks_fts MATCH '\"BM-04/KT\"'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(ghost_fts, 0);

    // 9. Inject artificial corruption and verify health + repair
    kb.with_conn(|conn| {
        let mut fake = vec![0.0_f32; DEFAULT_EMBED_DIM];
        fake[0] = 1.0;
        let blob = encode_vec_slice(&fake);
        conn.execute(
            "INSERT INTO chunks_vec (chunk_id, workspace_id, embedding) VALUES (999999, ?1, ?2)",
            params![DEFAULT_WORKSPACE_ID, blob],
        )?;
        conn.execute(
            "UPDATE documents SET chunk_count = 42 WHERE id = ?1",
            params![&md_doc.id],
        )?;
        Ok(())
    })
    .unwrap();

    let unhealthy = kb.get_kb_health().unwrap();
    assert!(!unhealthy.healthy);
    assert_eq!(unhealthy.orphan_vec_rows, 1);

    let repair = kb.repair_kb_index().unwrap();
    assert_eq!(repair.orphan_vecs_removed, 1);
    assert!(repair.fts_rebuilt);
    assert_eq!(repair.doc_counts_reconciled, 1);

    let repaired_health = kb.get_kb_health().unwrap();
    assert!(repaired_health.healthy, "{repaired_health:?}");
    assert_eq!(repaired_health.orphan_vec_rows, 0);
    assert_eq!(kb.get_document(&md_doc.id).unwrap().unwrap().chunk_count, 1);
}

#[test]
fn vietnamese_d_folding_and_fts5_injection_safety() {
    let kb = KnowledgeStore::open_in_memory().unwrap();
    let engine = kb.hybrid_search_engine();

    kb.add_manual_knowledge(&ManualKnowledgeInput {
        workspace_id: "default".to_string(),
        title: "Quy định đường bộ".to_string(),
        content: "Quy định về đường đi công tác và biểu mẫu BM-04/KT mới nhất.".to_string(),
        tag: "Policy".to_string(),
        source_kind: "manual_note".to_string(),
    })
    .unwrap();

    // Unaccented "duong" matches "đường"
    let vn_hits = engine
        .search("duong di cong tac", &HybridSearchOptions::new(5))
        .unwrap();
    assert!(!vn_hits.is_empty());
    assert!(vn_hits[0].content.contains("đường đi công tác"));
    assert!(vn_hits[0].fts_rank.is_some());

    // Adversarial FTS5 syntax injection strings must never error
    let hostile_queries = [
        r#"BM-04/KT: (test) OR "unclosed"#,
        r#"AND OR NOT NEAR (((:::"""***"#,
        r#"--- +++ ^^^ {{{ }}} [test]"#,
        r#""only" AND"#,
        r#"foo:bar^baz*qux"#,
    ];
    for q in hostile_queries {
        let sanitized = build_hybrid_fts_query(q);
        let res = engine.search(q, &HybridSearchOptions::new(5));
        assert!(
            res.is_ok(),
            "hostile query `{q}` (sanitized `{sanitized}`) caused FTS5 error: {res:?}"
        );
    }

    let code_hits = engine
        .search(r#"BM-04/KT: (test) OR "unclosed"#, &HybridSearchOptions::new(5))
        .unwrap();
    assert!(!code_hits.is_empty());
    assert!(code_hits[0].content.contains("BM-04/KT"));
}

#[test]
fn mmr_deduplication_exclude_workspaces_and_search_with_budget() {
    let kb = KnowledgeStore::open_in_memory().unwrap();
    let engine = kb.hybrid_search_engine();

    // Populate two near-duplicate docs and one diverse doc in default workspace
    kb.add_manual_knowledge(&ManualKnowledgeInput {
        workspace_id: "default".to_string(),
        title: "Cloud Backup Policy A".to_string(),
        content: "Enterprise cloud backup policy requires encrypted daily snapshots in S3 vault with 90 day retention.".to_string(),
        tag: "Policy".to_string(),
        source_kind: "manual_note".to_string(),
    })
    .unwrap();
    kb.add_manual_knowledge(&ManualKnowledgeInput {
        workspace_id: "default".to_string(),
        title: "Cloud Backup Policy B".to_string(),
        content: "Enterprise cloud backup policy requires encrypted daily snapshots in S3 vault with 90 day retention schedule.".to_string(),
        tag: "Policy".to_string(),
        source_kind: "manual_note".to_string(),
    })
    .unwrap();
    kb.add_manual_knowledge(&ManualKnowledgeInput {
        workspace_id: "default".to_string(),
        title: "Cloud Backup Recovery Drill".to_string(),
        content: "Quarterly cloud backup disaster recovery drill verifies RTO under 15 minutes across regional failover clusters.".to_string(),
        tag: "Runbook".to_string(),
        source_kind: "manual_note".to_string(),
    })
    .unwrap();

    // Add a doc in an excluded workspace
    kb.ensure_workspace("ephemeral_research", "Ephemeral", None)
        .unwrap();
    kb.add_manual_knowledge(&ManualKnowledgeInput {
        workspace_id: "ephemeral_research".to_string(),
        title: "Ephemeral Cloud Backup Article".to_string(),
        content: "Enterprise cloud backup policy requires encrypted daily snapshots with S3 immutable locks.".to_string(),
        tag: "WebResearch".to_string(),
        source_kind: "manual_note".to_string(),
    })
    .unwrap();

    // 1. exclude_workspaces must prevent ephemeral_research from appearing
    let excluded_hits = engine
        .search(
            "cloud backup policy encrypted snapshots",
            &HybridSearchOptions::new(10)
                .with_exclude_workspaces(vec!["ephemeral_research".to_string()]),
        )
        .unwrap();
    assert!(!excluded_hits.is_empty());
    assert!(
        excluded_hits
            .iter()
            .all(|h| h.workspace_id != "ephemeral_research")
    );

    // 2. MMR diversity (lambda = 0.3) should promote the Recovery Drill above the near-duplicate Policy B
    let mmr_hits = engine
        .search(
            "cloud backup",
            &HybridSearchOptions::new(3)
                .with_exclude_workspaces(vec!["ephemeral_research".to_string()])
                .with_mmr_lambda(0.3),
        )
        .unwrap();
    assert_eq!(mmr_hits.len(), 3);
    assert_eq!(
        mmr_hits[1].file_name, "Cloud Backup Recovery Drill",
        "MMR should diversify rank #2 away from near-duplicate Policy A/B; got: {:?}",
        mmr_hits.iter().map(|h| &h.file_name).collect::<Vec<_>>()
    );

    // 3. doc_id_filter & source_type_filter
    let drill_doc = kb
        .list_documents_paginated(&DocumentListFilter {
            query: Some("Recovery Drill".to_string()),
            ..Default::default()
        })
        .unwrap()
        .items[0]
        .clone();
    let doc_hits = engine
        .search(
            "cloud backup",
            &HybridSearchOptions::new(5)
                .with_doc_id(&drill_doc.id)
                .with_source_type("manual_note"),
        )
        .unwrap();
    assert_eq!(doc_hits.len(), 1);
    assert_eq!(doc_hits[0].doc_id, drill_doc.id);

    // 4. search_with_budget formatting + char cap + per-doc cap
    let budgeted = engine
        .search_with_budget(
            "cloud backup policy",
            &HybridSearchOptions::new(5)
                .with_exclude_workspaces(vec!["ephemeral_research".to_string()])
                .with_max_chunks_per_doc(1),
            260,
        )
        .unwrap();
    assert!(!budgeted.hits.is_empty());
    assert!(budgeted.formatted_context.contains("[Citation: "));
    assert_eq!(budgeted.citations.len(), budgeted.hits.len());
    assert!(
        budgeted.formatted_context.chars().count() <= 270,
        "formatted_context exceeded budget: {} chars",
        budgeted.formatted_context.chars().count()
    );
}
