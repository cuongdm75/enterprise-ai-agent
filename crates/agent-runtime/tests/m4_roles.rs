use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use agent_runtime::{AgentRuntime, CRAFT_APPS, HEAVY_APPS, is_craft_app, role_packs};
use agent_types::{JobStatus, Role};
use craft_installer::{AppManifest, AppManifestEntry, OsArtifact, current_os_key, sha256_hex};
use tempfile::TempDir;

fn ensure_mock_built() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
    let status = Command::new("cargo")
        .args(["build", "-p", "mock-craft-mcp"])
        .current_dir(workspace_root)
        .status()
        .expect("build mock-craft-mcp");
    assert!(status.success(), "mock-craft-mcp build failed");
    let bin_name = if cfg!(windows) {
        "mock-craft-mcp.exe"
    } else {
        "mock-craft-mcp"
    };
    workspace_root.join("target").join("debug").join(bin_name)
}

fn make_file_url(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    if s.starts_with('/') {
        format!("file://{s}")
    } else {
        format!("file:///{s}")
    }
}

fn sample_path(rel: &str) -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
    workspace_root.join(rel)
}

#[tokio::test]
async fn engineer_and_designer_packs_install_seed_knowledge_and_run_cad_qto() {
    let mock_bin = ensure_mock_built();
    let mock_bytes = std::fs::read(&mock_bin).unwrap();
    let mock_sha = sha256_hex(&mock_bytes);
    let mock_url = make_file_url(&mock_bin);

    let packs = role_packs();
    for role in [Role::Engineer, Role::Designer] {
        let pack = packs.iter().find(|p| p.role == role).expect("role pack");
        assert!(
            pack.apps.iter().all(|a| is_craft_app(a)),
            "all pack apps must be Craft apps: {:?}",
            pack.apps
        );
    }

    let tmp = TempDir::new().unwrap();
    let manifest_path = tmp.path().join("test-craft-manifest.toml");
    let os_key = current_os_key().to_string();
    let entries = CRAFT_APPS
        .iter()
        .map(|app| {
            let mut targets = BTreeMap::new();
            targets.insert(
                os_key.clone(),
                OsArtifact {
                    url: mock_url.clone(),
                    sha256: mock_sha.clone(),
                    binary_name: Some(format!(
                        "{app}-test{}",
                        if cfg!(windows) { ".exe" } else { "" }
                    )),
                },
            );
            AppManifestEntry {
                app: (*app).to_string(),
                version: "0.1.0-test".to_string(),
                mcp_args: vec!["--app".to_string(), (*app).to_string()],
                targets,
                ..Default::default()
            }
        })
        .collect();
    let test_manifest = AppManifest {
        apps: entries,
        ..Default::default()
    };
    std::fs::write(&manifest_path, toml::to_string_pretty(&test_manifest).unwrap()).unwrap();

    let rt = AgentRuntime::open(Some(tmp.path().join("data"))).unwrap();
    rt.update_config(|cfg| {
        cfg.mcp.servers.clear();
        cfg.craft.manifest_url = Some(make_file_url(&manifest_path));
    })
    .unwrap();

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

    rt.update_config(|cfg| {
        cfg.harness.dynamic_routing_enabled = false;
    })
    .unwrap();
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
