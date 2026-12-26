use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agent_harness::skills::{SkillStore, match_skills_for_prompt, parse_skill_markdown};
use agent_harness::swarm::{CreateSwarmRequest, SwarmOrchestrator};
use agent_knowledge::KnowledgeStore;
use agent_llm::ScriptedProvider;
use agent_mcp::McpSupervisor;
use agent_storage::Storage;
use agent_types::{AppConfig, DataPaths, SwarmAgentRole, SwarmAgentStatus, SwarmMessageKind, SwarmStatus};
use tempfile::TempDir;

const CLAUDE_SKILL_SLUGS: &[&str] = &[
    "docx",
    "xlsx",
    "pptx",
    "pdf",
    "canvas-design",
    "frontend-design",
    "brand-guidelines",
    "internal-comms",
    "doc-coauthoring",
    "slack-gif-creator",
];

fn repo_claude_skills_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/claude-skills")
}

fn import_all_claude_skills(store: &SkillStore) -> Vec<String> {
    let src_root = repo_claude_skills_dir();
    let mut imported_ids = Vec::with_capacity(CLAUDE_SKILL_SLUGS.len());
    for slug in CLAUDE_SKILL_SLUGS {
        let skill_path = src_root.join(slug).join("SKILL.md");
        assert!(
            skill_path.is_file(),
            "missing downloaded Anthropic skill file: {}",
            skill_path.display()
        );
        let doc = store.import_from_path(&skill_path).unwrap();
        assert_eq!(doc.id, *slug);
        imported_ids.push(doc.id);
    }
    imported_ids
}

#[test]
fn import_all_official_anthropic_skills_roundtrip() {
    let tmp = TempDir::new().unwrap();
    let store = SkillStore::new(tmp.path().join("skills"));
    store.ensure_seeded_defaults().unwrap();

    let imported_ids = import_all_claude_skills(&store);
    assert_eq!(imported_ids.len(), 10);

    let all = store.list_skills().unwrap();
    // 10 default EAA skills (4 overlapping slugs docx/xlsx/pptx/pdf overwritten by import) + 6 unique Claude skills = 16
    assert_eq!(all.len(), 16);

    for slug in CLAUDE_SKILL_SLUGS {
        let doc = store.get_skill(slug).unwrap();
        assert_eq!(doc.frontmatter.name, *slug);
        assert!(
            !doc.frontmatter.description.trim().is_empty(),
            "skill {slug} should have non-empty description"
        );
        assert!(
            !doc.body.trim().is_empty(),
            "skill {slug} should have non-empty body"
        );
        assert_eq!(doc.source, "directory");

        // `doc-coauthoring` omits `license`, whereas the other 9 declare it in `extra`.
        if *slug != "doc-coauthoring" {
            assert!(
                doc.frontmatter.extra.contains_key("license"),
                "expected license key in extra for {slug}"
            );
        }

        // Raw markdown on disk must round-trip cleanly through parse_skill_markdown.
        let (reparsed_fm, reparsed_body) =
            parse_skill_markdown(&doc.raw_markdown, None).unwrap();
        assert_eq!(reparsed_fm.name, doc.frontmatter.name);
        assert_eq!(reparsed_fm.description, doc.frontmatter.description);
        assert_eq!(reparsed_body, doc.body);
    }
}

#[test]
fn match_official_claude_skills_for_vietnamese_and_english_prompts() {
    let tmp = TempDir::new().unwrap();
    let store = SkillStore::new(tmp.path().join("skills"));
    import_all_claude_skills(&store);

    // Filter to the 10 imported Anthropic skills to assert exact bilingual matching against them.
    let claude_skills: Vec<_> = store
        .list_skills()
        .unwrap()
        .into_iter()
        .filter(|s| CLAUDE_SKILL_SLUGS.contains(&s.id.as_str()))
        .collect();
    assert_eq!(claude_skills.len(), 10);

    let cases: &[(&str, &str)] = &[
        ("Soạn báo cáo Word (.docx) tổng kết năm", "docx"),
        ("Tạo bảng tính dự toán chi phí bằng GridCraft", "xlsx"),
        ("Thiết kế bài thuyết trình chiến lược bằng DeckCraft", "pptx"),
        ("Trích xuất bảng từ tệp PDF hóa đơn", "pdf"),
        ("Thiết kế áp phích đồ họa sự kiện", "canvas-design"),
        ("Thiết kế giao diện dashboard quản trị bằng FigCraft", "frontend-design"),
        ("Áp dụng bộ nhận diện thương hiệu và màu sắc", "brand-guidelines"),
        ("Viết bản tin thông báo nội bộ hàng tuần", "internal-comms"),
        ("Soạn đặc tả kỹ thuật và đề xuất sản phẩm", "doc-coauthoring"),
        ("Tạo ảnh động GIF minh họa cho chiến dịch", "slack-gif-creator"),
    ];

    for (prompt, expected_slug) in cases {
        let matched = match_skills_for_prompt(prompt, &claude_skills, &[], 5);
        let matched_ids: Vec<&str> = matched.iter().map(|s| s.id.as_str()).collect();
        assert!(
            matched_ids.contains(expected_slug),
            "prompt `{prompt}` expected to match `{expected_slug}`, got {matched_ids:?}"
        );
    }

    // Explicit slash command always ranks first.
    let slash_matched = match_skills_for_prompt("/pptx tạo slide ngắn gọn", &claude_skills, &[], 3);
    assert!(!slash_matched.is_empty());
    assert_eq!(slash_matched[0].id, "pptx");

    // Negative boundary checks: path-like tokens & substring traps must not false-match Claude skills.
    for trap in [
        "Check academy thumbnail at /tmp/strict-audit/out",
        "Just a quick word of advice on scheduling",
    ] {
        let matched = match_skills_for_prompt(trap, &claude_skills, &[], 5);
        assert!(
            matched.is_empty(),
            "trap prompt `{trap}` unexpectedly matched {:?}",
            matched.iter().map(|s| &s.id).collect::<Vec<_>>()
        );
    }
}

#[tokio::test]
async fn swarm_orchestrator_executes_with_imported_anthropic_skills() {
    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws_claude_swarm");
    fs::create_dir_all(&ws).unwrap();

    let store = SkillStore::new(paths.skills_dir.clone());
    store.ensure_seeded_defaults().unwrap();
    import_all_claude_skills(&store);

    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
    let cfg = AppConfig::default();
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(10),
        40,
    ));
    let llm = Arc::new(ScriptedProvider::new(Vec::new()));
    let orch = SwarmOrchestrator::new(storage, knowledge, mcp, llm, paths.clone(), &cfg);

    let req = CreateSwarmRequest {
        prompt: "Thiết kế bài thuyết trình (.pptx) và bảng tính dự toán (.xlsx) quý 4 [demo-rework]"
            .to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 2,
        skill_hints: vec!["pptx".to_string(), "xlsx".to_string()],
        auto_apply_skill_improvements: false,
    };

    let run = orch.create_run(req.clone()).unwrap();
    let detail = orch
        .execute_run(&run.id, &req.skill_hints, req.auto_apply_skill_improvements)
        .await
        .unwrap();

    assert_eq!(detail.run.status, SwarmStatus::Completed);
    assert_eq!(detail.run.rework_round, 1);
    assert_eq!(detail.run.evaluation_score, Some(94));
    assert!(
        detail.run.selected_skills.iter().any(|s| s == "pptx")
            && detail.run.selected_skills.iter().any(|s| s == "xlsx"),
        "expected pptx and xlsx in selected_skills, got {:?}",
        detail.run.selected_skills
    );

    let workers: Vec<_> = detail
        .agents
        .iter()
        .filter(|a| a.role == SwarmAgentRole::Subagent)
        .collect();
    assert!(workers.len() >= 2);
    assert!(workers.iter().all(|w| w.status == SwarmAgentStatus::Completed));
    assert_eq!(workers[0].attempt, 2);

    // Raw Anthropic skills from `samples/claude-skills/` exceed MAX_SKILL_BODY_CHARS (3,800)
    // and reference forbidden external libraries (`python-pptx`/`npm install`, `openpyxl`/`pip install`),
    // so Session 16's SkillProposalGuard must block proposals derived from them without mutating disk.
    assert!(
        detail.proposals.is_empty(),
        "expected SkillProposalGuard to block oversized/external-library proposal on raw Anthropic pptx/xlsx skill, got {:?}",
        detail.proposals
    );
    assert!(
        detail.messages.iter().any(|m| {
            m.from_agent == "skill-improver" && m.kind == SwarmMessageKind::SkillProposal
        }),
        "expected skill-improver SkillProposal rejection message, got {:?}",
        detail
            .messages
            .iter()
            .filter(|m| m.from_agent == "skill-improver")
            .map(|m| (&m.kind, &m.content))
            .collect::<Vec<_>>()
    );
    assert_eq!(store.get_skill("pptx").unwrap().frontmatter.version, "1.0.0");
    assert_eq!(store.get_skill("xlsx").unwrap().frontmatter.version, "1.0.0");
}
