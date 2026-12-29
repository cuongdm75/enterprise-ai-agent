use std::fs;
use std::path::Path;
use std::sync::Arc;

use agent_knowledge::{DEFAULT_WORKSPACE_ID, DocumentListFilter, ManualKnowledgeInput};
use agent_runtime::{
    AgentRuntime, KbBackupResponse, KbExportResponse, KbMergeResponse, KbRestoreResponse,
    validate_restore_confirmed,
};
use tempfile::TempDir;

fn open_test_runtime(dir: &Path) -> Arc<AgentRuntime> {
    let rt = AgentRuntime::open(Some(dir.join("data"))).expect("open AgentRuntime");
    rt.update_config(|cfg| {
        cfg.llm.provider = "scripted".to_string();
    })
    .expect("set scripted provider");
    rt
}

fn seed_note(rt: &AgentRuntime, title: &str, content: &str) -> String {
    let doc = rt
        .kb_add_manual_note(ManualKnowledgeInput {
            workspace_id: DEFAULT_WORKSPACE_ID.to_string(),
            title: title.to_string(),
            content: content.to_string(),
            tag: "SOP".to_string(),
            source_kind: "manual_note".to_string(),
        })
        .expect("kb_add_manual_note");
    doc.file_name
}

fn list_all_file_names(rt: &AgentRuntime) -> Vec<String> {
    let page = rt
        .kb_list_documents(&DocumentListFilter::default())
        .expect("kb_list_documents");
    page.items.into_iter().map(|d| d.file_name).collect()
}

#[test]
fn kb_backup_db_roundtrip_live_and_compacted() {
    let tmp = TempDir::new().expect("tempdir");
    let rt = open_test_runtime(tmp.path());
    seed_note(
        &rt,
        "Backup SOP Alpha",
        "Quy trình sao lưu dữ liệu tri thức định kỳ mỗi ngày trước 18:00.",
    );

    let live_path = tmp.path().join("backups").join("live.db");
    let live_resp = KbBackupResponse::from(
        rt.kb_backup_db(Some(&live_path), false)
            .expect("kb_backup_db live"),
    );
    assert!(live_path.is_file(), "live backup file must exist");
    assert_eq!(live_resp.mode, "live");
    assert!(live_resp.size_bytes > 0);
    assert!(!live_resp.blake3_hash.is_empty());
    let live_json = serde_json::to_value(&live_resp).expect("serialize KbBackupResponse");
    assert_eq!(live_json["mode"], "live");
    assert!(live_json.get("sizeBytes").is_some());
    assert!(live_json.get("blake3Hash").is_some());

    let compacted_path = tmp.path().join("backups").join("compacted.db");
    let compacted_resp = KbBackupResponse::from(
        rt.kb_backup_db(Some(&compacted_path), true)
            .expect("kb_backup_db compacted"),
    );
    assert!(compacted_path.is_file(), "compacted backup file must exist");
    assert_eq!(compacted_resp.mode, "compacted");
    assert!(compacted_resp.size_bytes > 0);
    assert!(!compacted_resp.blake3_hash.is_empty());
    assert_eq!(
        fs::metadata(&compacted_path).expect("metadata").len(),
        compacted_resp.size_bytes
    );
}

#[test]
fn kb_export_workspace_and_restore_db_enforce_confirmation_and_snapshot() {
    let tmp = TempDir::new().expect("tempdir");
    let rt = open_test_runtime(tmp.path());
    let one_name = seed_note(
        &rt,
        "Export SOP One",
        "Nội dung hướng dẫn kiểm tra hóa đơn đầu vào phòng kế toán.",
    );
    let two_name = seed_note(
        &rt,
        "Export SOP Two",
        "Quy trình duyệt thanh toán công tác phí và đối chiếu chứng từ.",
    );

    let bundle_path = tmp.path().join("exports").join("workspace.eaa-kb");
    let export_resp = KbExportResponse::from(
        rt.kb_export_workspace(&bundle_path, Some(DEFAULT_WORKSPACE_ID))
            .expect("kb_export_workspace"),
    );
    assert!(bundle_path.is_file(), "exported bundle must exist");
    assert!(export_resp.doc_count >= 2);
    assert!(export_resp.chunk_count >= 2);
    assert!(export_resp.bundle_size_bytes > 0);
    assert!(!export_resp.sqlite_blake3.is_empty());
    assert!(
        export_resp
            .workspace_ids
            .iter()
            .any(|id| id == DEFAULT_WORKSPACE_ID)
    );
    let export_json = serde_json::to_value(&export_resp).expect("serialize KbExportResponse");
    assert!(export_json.get("bundlePath").is_some());
    assert!(export_json.get("workspaceIds").is_some());
    assert!(export_json.get("docCount").is_some());
    assert!(export_json.get("chunkCount").is_some());
    assert!(export_json.get("bundleSizeBytes").is_some());
    assert!(export_json.get("sqliteBlake3").is_some());

    // Add a document after export so we can verify restore truly replaces live state.
    let temp_name = seed_note(
        &rt,
        "Temporary Post-Export Note",
        "Tài liệu tạm thời sẽ biến mất sau khi khôi phục từ bản xuất trước đó.",
    );
    assert!(list_all_file_names(&rt).iter().any(|n| n == &temp_name));

    // Server-side confirmation guard must reject unconfirmed restores without mutating DB.
    assert!(validate_restore_confirmed(false).is_err());
    assert!(rt.kb_restore_db(&bundle_path, false).is_err());
    assert!(
        list_all_file_names(&rt).iter().any(|n| n == &temp_name),
        "unconfirmed restore must not alter live DB"
    );

    // Confirmed restore must reject nonexistent bundles cleanly.
    assert!(
        rt.kb_restore_db(&tmp.path().join("exports").join("missing.eaa-kb"), true)
            .is_err()
    );

    // Confirmed restore must succeed and create a mandatory pre-restore snapshot on disk.
    let restore_resp = KbRestoreResponse::from(
        rt.kb_restore_db(&bundle_path, true)
            .expect("kb_restore_db confirmed"),
    );
    assert!(restore_resp.docs_restored >= 2);
    assert!(restore_resp.chunks_restored >= 2);
    assert!(
        Path::new(&restore_resp.pre_restore_snapshot_path).is_file(),
        "pre-restore auto-snapshot must exist at {}",
        restore_resp.pre_restore_snapshot_path
    );
    let restore_json = serde_json::to_value(&restore_resp).expect("serialize KbRestoreResponse");
    assert!(restore_json.get("preRestoreSnapshotPath").is_some());
    assert!(restore_json.get("docsRestored").is_some());
    assert!(restore_json.get("chunksRestored").is_some());

    let names_after = list_all_file_names(&rt);
    assert!(names_after.iter().any(|n| n == &one_name));
    assert!(names_after.iter().any(|n| n == &two_name));
    assert!(
        !names_after.iter().any(|n| n == &temp_name),
        "post-export document must be replaced by restored bundle"
    );
}

#[test]
fn kb_merge_bundle_inserts_and_deduplicates_idempotently() {
    let src_dir = TempDir::new().expect("src tempdir");
    let dst_dir = TempDir::new().expect("dst tempdir");
    let src_rt = open_test_runtime(src_dir.path());
    let dst_rt = open_test_runtime(dst_dir.path());

    let alpha_name = seed_note(
        &src_rt,
        "Merge SOP Alpha",
        "Chính sách bảo mật mật khẩu và xoay vòng khóa truy cập hàng quý.",
    );
    let beta_name = seed_note(
        &src_rt,
        "Merge SOP Beta",
        "Quy định phân quyền tài liệu nội bộ theo vai trò nhân viên.",
    );

    let bundle_path = src_dir.path().join("exports").join("merge_source.eaa-kb");
    src_rt
        .kb_export_workspace(&bundle_path, None)
        .expect("export full bundle");

    let first_merge = KbMergeResponse::from(
        dst_rt
            .kb_merge_bundle(&bundle_path, None)
            .expect("first kb_merge_bundle"),
    );
    assert_eq!(first_merge.docs_inserted, 2);
    assert_eq!(first_merge.docs_skipped_dedup, 0);
    assert!(first_merge.chunks_inserted >= 2);
    assert!(
        Path::new(&first_merge.pre_merge_snapshot_path).is_file(),
        "pre-merge snapshot must exist at {}",
        first_merge.pre_merge_snapshot_path
    );
    let merge_json = serde_json::to_value(&first_merge).expect("serialize KbMergeResponse");
    assert!(merge_json.get("docsInserted").is_some());
    assert!(merge_json.get("docsSkippedDedup").is_some());
    assert!(merge_json.get("preMergeSnapshotPath").is_some());

    let names = list_all_file_names(&dst_rt);
    assert!(names.iter().any(|n| n == &alpha_name));
    assert!(names.iter().any(|n| n == &beta_name));

    // Merging the identical bundle a second time must deduplicate by blake3 hash.
    let second_merge = KbMergeResponse::from(
        dst_rt
            .kb_merge_bundle(&bundle_path, None)
            .expect("second kb_merge_bundle"),
    );
    assert_eq!(second_merge.docs_inserted, 0);
    assert_eq!(second_merge.docs_skipped_dedup, 2);
}
