use std::path::PathBuf;
use std::process::Command;

use agent_runtime::{AgentRuntime, HEAVY_APPS, is_mock_supported, role_packs};
use agent_types::{JobStatus, Role};
use tempfile::TempDir;

fn ensure_mock_built() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
    let status = Command::new("cargo")
        .args(["build", "-p", "mock-craft-mcp"])
        .current_dir(workspace_root)
        .status()
        .expect("build mock-craft-mcp");
    assert!(status.success(), "mock-craft-mcp build failed");
}

fn sample_path(rel: &str) -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
    workspace_root.join(rel)
}

#[tokio::test]
async fn engineer_and_designer_packs_install_seed_knowledge_and_run_cad_qto() {
    ensure_mock_built();

    let packs = role_packs();
    for role in [Role::Engineer, Role::Designer] {
        let pack = packs.iter().find(|p| p.role == role).expect("role pack");
        assert!(
            pack.apps.iter().all(|a| is_mock_supported(a)),
            "all pack apps must be mock supported: {:?}",
            pack.apps
        );
    }

    let tmp = TempDir::new().unwrap();
    let rt = AgentRuntime::open(Some(tmp.path().join("data"))).unwrap();

    let apps = rt
        .install_role_apps(&[Role::Engineer, Role::Designer])
        .await
        .unwrap();

    for role in [Role::Engineer, Role::Designer] {
        let pack = packs.iter().find(|p| p.role == role).unwrap();
        for app_name in &pack.apps {
            let dto = apps
                .iter()
                .find(|a| &a.name == app_name)
                .unwrap_or_else(|| panic!("missing app {app_name} in list_apps"));
            assert_eq!(
                dto.status, "Ready",
                "app {app_name} should be Ready, got {}",
                dto.status
            );
        }
    }

    let cfg = rt.config_snapshot();
    for heavy in HEAVY_APPS {
        let srv = cfg
            .mcp
            .servers
            .get(*heavy)
            .unwrap_or_else(|| panic!("missing heavy app `{heavy}` in config"));
        assert_eq!(
            srv.call_timeout_secs,
            Some(120),
            "heavy app `{heavy}` should have 120s timeout"
        );
    }

    let indexed = rt
        .seed_role_knowledge(&[Role::Engineer, Role::Designer])
        .unwrap();
    assert!(indexed > 0, "expected role templates to be indexed");

    let cad_hits = rt.knowledge_search("tiêu chuẩn bản vẽ", 5).unwrap();
    assert!(!cad_hits.is_empty(), "expected CAD knowledge hit");

    let media_hits = rt.knowledge_search("brand guideline", 5).unwrap();
    assert!(!media_hits.is_empty(), "expected Designer knowledge hit");

    let cad_sample = sample_path("samples/cad/nha_xuong_A.dwg.txt");
    let job_id = rt
        .start_custom_flow("cad-qto", Some(&cad_sample), None, Some("scripted"))
        .unwrap();
    let job = rt.run(&job_id).await.unwrap();
    rt.mcp_arc().shutdown_all().await;

    assert_eq!(job.status, JobStatus::Completed);
    let ws = PathBuf::from(&job.workspace);
    let csv = std::fs::read_to_string(ws.join("khoi_luong_du_toan.csv")).unwrap();
    assert!(csv.contains("GRAND_TOTAL,,,185400000.00"));
    let md = std::fs::read_to_string(ws.join("ban_ve_review.md")).unwrap();
    assert!(md.contains("KT-01"));
    assert!(md.contains("Layer1"));
}
