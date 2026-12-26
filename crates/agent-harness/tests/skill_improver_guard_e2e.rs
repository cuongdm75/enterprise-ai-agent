use std::collections::BTreeSet;
use std::fs;
use std::sync::Arc;
use std::time::Duration;

use agent_harness::skills::{SkillStore, parse_skill_markdown};
use agent_harness::swarm::{CreateSwarmRequest, SwarmOrchestrator};
use agent_harness::{
    MAX_SKILL_BODY_CHARS, SkillProposalGuard, SkillProposalValidationContext,
    SkillProposalViolationKind,
};
use agent_knowledge::KnowledgeStore;
use agent_llm::{ChatRequest, ChatResponse, LlmProvider, ScriptedProvider, TokenUsage};
use agent_mcp::McpSupervisor;
use agent_storage::Storage;
use agent_types::{AppConfig, DataPaths, SaveSkillInput, SwarmMessageKind};
use serde_json::json;
use tempfile::TempDir;

fn empty_ctx() -> SkillProposalValidationContext<'static> {
    SkillProposalValidationContext {
        existing_skill: None,
        pending_proposals: &[],
        known_tools: None,
        known_server_prefixes: None,
    }
}

fn valid_skill_md(name: &str, version: &str, allowed_tools: &str, body: &str) -> String {
    format!(
        "---\nname: {name}\ndescription: Valid test skill for {name}\nallowed-tools:\n{allowed_tools}\nversion: {version}\n---\n\n{body}\n"
    )
}

#[test]
fn guard_rejects_body_exceeding_max_skill_body_chars() {
    let oversized_body = format!(
        "# Oversized Skill\n\n## Rules\n{}",
        "A".repeat(MAX_SKILL_BODY_CHARS + 50)
    );
    let md = valid_skill_md("oversized-skill", "1.0.0", "  - file__inspect", &oversized_body);
    let err = SkillProposalGuard::validate_skill_proposal("oversized-skill", &md, &empty_ctx())
        .expect_err("body > MAX_SKILL_BODY_CHARS must be rejected");
    assert!(
        err.iter()
            .any(|v| v.kind == SkillProposalViolationKind::BodyTooLong),
        "expected BodyTooLong violation, got {err:?}"
    );
}

#[test]
fn guard_rejects_duplicate_sections_and_duplicate_pending_proposals() {
    // 1. Duplicate ATX heading (Vietnamese diacritic-folded normalization)
    let dup_heading_md = valid_skill_md(
        "dup-heading",
        "1.0.0",
        "  - word__*",
        "# Guide\n\n## Checklist Kiểm chứng & Bài học Swarm\n- Bullet one.\n\n## checklist kiem chung & bai hoc swarm\n- Bullet two.\n",
    );
    let err = SkillProposalGuard::validate_skill_proposal("dup-heading", &dup_heading_md, &empty_ctx())
        .expect_err("duplicate heading must be rejected");
    assert!(
        err.iter()
            .any(|v| v.kind == SkillProposalViolationKind::DuplicateSection),
        "expected DuplicateSection for heading, got {err:?}"
    );

    // 2. Duplicate non-trivial section content under a different heading
    let repeated_paragraph =
        "Always save the document early inside the workspace and verify extracted text totals.";
    let dup_content_md = valid_skill_md(
        "dup-content",
        "1.0.0",
        "  - word__*",
        &format!(
            "# Guide\n\n## First Section\n{repeated_paragraph}\n\n## Second Section\n{repeated_paragraph}\n"
        ),
    );
    let err2 =
        SkillProposalGuard::validate_skill_proposal("dup-content", &dup_content_md, &empty_ctx())
            .expect_err("duplicate section content must be rejected");
    assert!(
        err2.iter()
            .any(|v| v.kind == SkillProposalViolationKind::DuplicateSection),
        "expected DuplicateSection for repeated content, got {err2:?}"
    );

    // 3. Duplicate pending proposal (identical normalized body hash)
    let pending_md = valid_skill_md(
        "my-skill",
        "1.0.0",
        "  - grid__*",
        "# Workflow\n\n## Verification\n- Always inspect formulas and check totals in Excel.\n",
    );
    let candidate_md = valid_skill_md(
        "my-skill",
        "1.0.1",
        "  - grid__*",
        "#   Workflow\n\n## Verification\n- Always inspect formulas and check totals in Excel!\n",
    );
    let pending_list = vec![pending_md];
    let ctx = SkillProposalValidationContext {
        existing_skill: None,
        pending_proposals: &pending_list,
        known_tools: None,
        known_server_prefixes: None,
    };
    let err3 = SkillProposalGuard::validate_skill_proposal("my-skill", &candidate_md, &ctx)
        .expect_err("duplicate pending proposal must be rejected");
    assert!(
        err3.iter()
            .any(|v| v.kind == SkillProposalViolationKind::DuplicatePendingProposal),
        "expected DuplicatePendingProposal, got {err3:?}"
    );
}

#[test]
fn guard_allows_updating_one_section_while_keeping_unchanged_existing_sections() {
    let dir = TempDir::new().unwrap();
    let store = SkillStore::new(dir.path().to_path_buf());
    let existing = store
        .save_skill(SaveSkillInput {
            id: None,
            raw_markdown: Some(valid_skill_md(
                "custom-edit-skill",
                "1.0.0",
                "  - word__*",
                "# Custom Guide\n\n## Section A\nThis is a stable section explaining how to open and save documents safely inside the workspace.\n\n## Section B\nOriginal checklist bullet before refinement.\n",
            )),
            frontmatter: None,
            body: None,
        })
        .unwrap();

    let updated_md = valid_skill_md(
        "custom-edit-skill",
        "1.0.0",
        "  - word__*",
        "# Custom Guide\n\n## Section A\nThis is a stable section explaining how to open and save documents safely inside the workspace.\n\n## Section B\nOriginal checklist bullet before refinement.\nNew verified bullet after rework.\n",
    );
    let ctx = SkillProposalValidationContext {
        existing_skill: Some(&existing),
        pending_proposals: &[],
        known_tools: None,
        known_server_prefixes: None,
    };
    SkillProposalGuard::validate_skill_proposal("custom-edit-skill", &updated_md, &ctx)
        .expect("updating one section while preserving unchanged sections must pass");

    // Exact no-op normalized body must be rejected as DuplicateSection.
    let err_noop = SkillProposalGuard::validate_skill_proposal(
        "custom-edit-skill",
        &existing.raw_markdown,
        &ctx,
    )
    .expect_err("identical normalized full body must be rejected");
    assert!(
        err_noop
            .iter()
            .any(|v| v.kind == SkillProposalViolationKind::DuplicateSection)
    );
}

#[test]
fn guard_rejects_unknown_tools_and_forbidden_external_libraries() {
    let mut known_tools = SkillProposalGuard::default_builtin_tool_names();
    known_tools.insert("word__read_document".to_string());
    known_tools.insert("word__insert_table".to_string());
    known_tools.insert("grid__write_range".to_string());

    let ctx = SkillProposalValidationContext {
        existing_skill: None,
        pending_proposals: &[],
        known_tools: Some(&known_tools),
        known_server_prefixes: None,
    };

    // Concrete hallucinated tool on known server + unknown server prefix (`pypdf__merge`).
    let bad_tools_md = valid_skill_md(
        "bad-tools",
        "1.0.0",
        "  - word__read_document\n  - word__fake_magic_tool",
        "# Tools\n\nCall `pypdf__merge` and ignore URL https://example.com/fake__url and path C:\\Users\\test\\foo__bar.txt.\n",
    );
    let err = SkillProposalGuard::validate_skill_proposal("bad-tools", &bad_tools_md, &ctx)
        .expect_err("hallucinated tools must be rejected");
    let unknown_items: BTreeSet<String> = err
        .iter()
        .filter(|v| v.kind == SkillProposalViolationKind::UnknownToolReference)
        .filter_map(|v| v.offending_item.clone())
        .collect();
    assert!(
        unknown_items.contains("word__fake_magic_tool"),
        "expected word__fake_magic_tool flagged, got {unknown_items:?}"
    );
    assert!(
        unknown_items.contains("pypdf__merge"),
        "expected pypdf__merge flagged, got {unknown_items:?}"
    );
    assert!(
        !unknown_items.contains("fake__url"),
        "URL path must be ignored: {unknown_items:?}"
    );
    assert!(
        !unknown_items.contains("foo__bar"),
        "Windows file path must be ignored: {unknown_items:?}"
    );

    // Forbidden packages / installers check.
    for pkg in [
        "pypdf",
        "reportlab",
        "pdfplumber",
        "pymupdf",
        "python-docx",
        "pip install",
    ] {
        let md = valid_skill_md(
            "bad-lib",
            "1.0.0",
            "  - doc__extract_text",
            &format!("# Bad Lib\n\nRun `{pkg}` to parse documents.\n"),
        );
        let errs = SkillProposalGuard::validate_skill_proposal("bad-lib", &md, &empty_ctx())
            .expect_err(&format!("expected {pkg} to be rejected"));
        assert!(
            errs.iter()
                .any(|v| v.kind == SkillProposalViolationKind::ForbiddenExternalLibrary
                    && v.offending_item.as_deref() == Some(pkg)),
            "expected ForbiddenExternalLibrary for '{pkg}', got {errs:?}"
        );
    }

    // Without known_tools, unknown server prefixes are still rejected (`python__run`, `fakeapp__magic`).
    let unknown_prefix_md = valid_skill_md(
        "bad-prefix",
        "1.0.0",
        "  - word__*",
        "# Bad Prefix\n\nCall `python__run` or `fakeapp__magic`.\n",
    );
    let errs_prefix =
        SkillProposalGuard::validate_skill_proposal("bad-prefix", &unknown_prefix_md, &empty_ctx())
            .expect_err("unknown server prefixes must be rejected even when known_tools is None");
    let flagged: BTreeSet<String> = errs_prefix
        .iter()
        .filter(|v| v.kind == SkillProposalViolationKind::UnknownToolReference)
        .filter_map(|v| v.offending_item.clone())
        .collect();
    assert!(flagged.contains("python__run"));
    assert!(flagged.contains("fakeapp__magic"));
}

#[test]
fn apply_proposal_markdown_creates_atomic_backup_and_rejects_invalid_without_modifying_disk() {
    let dir = TempDir::new().unwrap();
    let store = SkillStore::new(dir.path().to_path_buf());
    let original = valid_skill_md(
        "custom-report",
        "1.0.0",
        "  - word__*\n  - doc__extract_text",
        "# Custom Report\n\n## Steps\n- Build report with `doc__markdown_to_docx`.\n",
    );
    let saved = store
        .save_skill(SaveSkillInput {
            id: None,
            raw_markdown: Some(original.clone()),
            frontmatter: None,
            body: None,
        })
        .unwrap();
    assert_eq!(saved.frontmatter.version, "1.0.0");
    let disk_before = fs::read_to_string(&saved.file_path).unwrap();

    // Invalid proposal (pypdf + reportlab) must fail and leave disk & .backups untouched.
    let bad = valid_skill_md(
        "custom-report",
        "1.0.0",
        "  - doc__extract_text",
        "# Custom Report\n\nUse pypdf and reportlab.\n",
    );
    assert!(store.apply_proposal_markdown("custom-report", &bad).is_err());
    assert_eq!(fs::read_to_string(&saved.file_path).unwrap(), disk_before);
    assert!(!dir.path().join(".backups").exists());

    // Valid proposal creates atomic backup `<skills_dir>/.backups/custom-report-v1.0.0.SKILL.md`
    // and bumps patch version to 1.0.1.
    let good = valid_skill_md(
        "custom-report",
        "1.0.0",
        "  - word__*\n  - doc__extract_text",
        "# Custom Report\n\n## Steps\n- Build report with `doc__markdown_to_docx`.\n- Verify with `doc__ooxml_validate`.\n",
    );
    let updated = store
        .apply_proposal_markdown("custom-report", &good)
        .unwrap();
    assert_eq!(updated.frontmatter.version, "1.0.1");

    let backup_path = dir
        .path()
        .join(".backups")
        .join("custom-report-v1.0.0.SKILL.md");
    assert!(backup_path.is_file(), "expected atomic backup at {backup_path:?}");
    let backup_text = fs::read_to_string(&backup_path).unwrap();
    assert_eq!(backup_text, disk_before);
}

#[tokio::test]
async fn builtin_skill_proposal_stays_pending_even_with_auto_apply_and_can_be_applied_with_backup() {
    assert!(SkillStore::is_builtin_skill("docx"));
    assert!(SkillStore::is_builtin_skill("pdf"));
    assert!(!SkillStore::is_builtin_skill("my-custom-workflow"));

    struct BuiltinSkillLlm;

    impl LlmProvider for BuiltinSkillLlm {
        fn chat<'life0, 'async_trait>(
            &'life0 self,
            req: ChatRequest,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>,
        >
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            let sys = req.messages.first().map(|m| m.content.as_str()).unwrap_or("");
            let content = if sys.contains("Swarm Orchestrator Planner") {
                json!({
                    "goal": "Test builtin skill protection",
                    "analysis": "Single worker",
                    "selectedSkills": ["docx"],
                    "tasks": [{
                        "agentKey": "writer",
                        "name": "Writer",
                        "objective": "Summarize docx rules",
                        "assignedSkills": ["docx"],
                        "servers": [],
                        "dependsOn": [],
                        "expectedOutputs": []
                    }]
                })
                .to_string()
            } else if sys.contains("Swarm Quality Evaluator") {
                json!({
                    "approved": true,
                    "score": 92,
                    "summary": "Good",
                    "findings": [],
                    "reworkTargets": []
                })
                .to_string()
            } else if sys.contains("Swarm Skill-Improver Agent") {
                let proposed_docx = valid_skill_md(
                    "docx",
                    "2.3.0",
                    "  - doc__markdown_to_docx\n  - doc__ooxml_validate\n  - doc__extract_text",
                    "# DOCX Guide\n\n## Core Rule\nUse `doc__markdown_to_docx` and verify with `doc__ooxml_validate` plus `doc__extract_text`.\n\n## Checklist Kiểm chứng & Bài học Swarm\n- Always verify headings sit outside tables.\n",
                );
                json!({
                    "skillName": "docx",
                    "isNewSkill": false,
                    "title": "Add table heading check for docx",
                    "rationale": "Prevent headings inside tables",
                    "diffSummary": "Added checklist note",
                    "proposedContent": proposed_docx
                })
                .to_string()
            } else {
                "Completed concise summary.".to_string()
            };

            let resp = ChatResponse {
                content,
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    prompt_tokens: 40,
                    completion_tokens: 20,
                },
            };
            Box::pin(async move { Ok(resp) })
        }

        fn model_name(&self) -> &str {
            "mock-guard-llm"
        }
    }

    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
    let cfg = AppConfig::default();
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(5),
        40,
    ));
    let orch = SwarmOrchestrator::new(
        storage.clone(),
        knowledge,
        mcp,
        Arc::new(BuiltinSkillLlm),
        paths.clone(),
        &cfg,
    );

    let skill_store = SkillStore::new(paths.skills_dir.clone());
    skill_store.ensure_seeded_defaults().unwrap();
    let docx_before = skill_store.get_skill("docx").unwrap();
    let disk_ver_before = docx_before.frontmatter.version.clone();
    let disk_raw_before = fs::read_to_string(&docx_before.file_path).unwrap();

    let req = CreateSwarmRequest {
        prompt: "Soạn báo cáo Word (.docx) ngắn".to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 0,
        skill_hints: vec!["docx".to_string()],
        auto_apply_skill_improvements: true,
    };
    let run = orch.create_run(req).unwrap();
    let detail = orch
        .execute_run(&run.id, &["docx".to_string()], true)
        .await
        .unwrap();

    assert_eq!(detail.proposals.len(), 1);
    let prop = &detail.proposals[0];
    assert_eq!(prop.skill_name, "docx");
    assert_eq!(
        prop.status, "pending",
        "built-in skill MUST stay pending even with auto_apply = true"
    );

    // On-disk built-in docx SKILL.md was NOT overwritten.
    let docx_after_run = skill_store.get_skill("docx").unwrap();
    assert_eq!(docx_after_run.frontmatter.version, disk_ver_before);
    assert_eq!(
        fs::read_to_string(&docx_after_run.file_path).unwrap(),
        disk_raw_before
    );

    // Manual apply via SkillStore::apply_proposal_markdown succeeds, writes backup, bumps patch.
    let (parsed_fm, _) = parse_skill_markdown(&prop.proposed_content, Some("docx")).unwrap();
    assert_eq!(parsed_fm.name, "docx");
    let applied = skill_store
        .apply_proposal_markdown(&prop.skill_name, &prop.proposed_content)
        .unwrap();
    assert_ne!(applied.frontmatter.version, disk_ver_before);

    let backup_file = paths
        .skills_dir
        .join(".backups")
        .join(format!("docx-v{disk_ver_before}.SKILL.md"));
    assert!(backup_file.is_file(), "expected backup at {backup_file:?}");
    assert_eq!(fs::read_to_string(&backup_file).unwrap(), disk_raw_before);
}

#[tokio::test]
async fn swarm_rejects_hallucinated_llm_proposal_and_blocks_duplicate_pending_fallback() {
    struct HallucinatingImproverLlm;

    impl LlmProvider for HallucinatingImproverLlm {
        fn chat<'life0, 'async_trait>(
            &'life0 self,
            req: ChatRequest,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>,
        >
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            let sys = req.messages.first().map(|m| m.content.as_str()).unwrap_or("");
            let content = if sys.contains("Swarm Orchestrator Planner") {
                json!({
                    "goal": "Test hallucinated skill proposal rejection",
                    "analysis": "Single worker",
                    "selectedSkills": ["pdf"],
                    "tasks": [{
                        "agentKey": "analyst",
                        "name": "Analyst",
                        "objective": "Summarize pdf task",
                        "assignedSkills": ["pdf"],
                        "servers": [],
                        "dependsOn": [],
                        "expectedOutputs": []
                    }]
                })
                .to_string()
            } else if sys.contains("Swarm Quality Evaluator") {
                json!({
                    "approved": true,
                    "score": 88,
                    "summary": "Ok",
                    "findings": [],
                    "reworkTargets": []
                })
                .to_string()
            } else if sys.contains("Swarm Skill-Improver Agent") {
                let bad_pdf = valid_skill_md(
                    "pdf",
                    "1.0.0",
                    "  - pypdf__extract",
                    "# PDF Python Guide\n\nInstall with `pip install pypdf reportlab` and call `pypdf__extract`.\n",
                );
                json!({
                    "skillName": "pdf",
                    "isNewSkill": false,
                    "title": "Overwrite pdf with Python pypdf",
                    "rationale": "Hallucinated python guide",
                    "diffSummary": "Replaced with pypdf",
                    "proposedContent": bad_pdf
                })
                .to_string()
            } else {
                "Done.".to_string()
            };

            let resp = ChatResponse {
                content,
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    prompt_tokens: 30,
                    completion_tokens: 15,
                },
            };
            Box::pin(async move { Ok(resp) })
        }

        fn model_name(&self) -> &str {
            "mock-hallucinating-llm"
        }
    }

    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws_bad");
    fs::create_dir_all(&ws).unwrap();

    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
    let cfg = AppConfig::default();
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(5),
        40,
    ));

    // Seed a custom skill under 3,800 chars so deterministic fallback is also valid & clean.
    let skill_store = SkillStore::new(paths.skills_dir.clone());
    skill_store.ensure_seeded_defaults().unwrap();
    skill_store
        .save_skill(SaveSkillInput {
            id: None,
            raw_markdown: Some(valid_skill_md(
                "pdf",
                "2.2.0",
                "  - pdf__*\n  - doc__pdf_check_bboxes",
                "# PDF Guide\n\n## Workflow\nUse `pdf__doc_open` and `doc__pdf_check_bboxes`.\n",
            )),
            frontmatter: None,
            body: None,
        })
        .unwrap();

    let orch = SwarmOrchestrator::new(
        storage.clone(),
        knowledge,
        mcp,
        Arc::new(HallucinatingImproverLlm),
        paths.clone(),
        &cfg,
    );

    let req1 = CreateSwarmRequest {
        prompt: "Đọc file pdf".to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 0,
        skill_hints: vec!["pdf".to_string()],
        auto_apply_skill_improvements: true,
    };
    let run1 = orch.create_run(req1).unwrap();
    let detail1 = orch
        .execute_run(&run1.id, &["pdf".to_string()], true)
        .await
        .unwrap();

    // Hallucinated LLM proposal was rejected; valid deterministic fallback was saved as pending.
    assert_eq!(detail1.proposals.len(), 1);
    assert_eq!(detail1.proposals[0].status, "pending");
    assert!(!detail1.proposals[0].proposed_content.contains("pypdf"));

    // Run 2 produces the same fallback proposal -> blocked as DuplicatePendingProposal (0 new rows).
    let req2 = CreateSwarmRequest {
        prompt: "Đọc file pdf lần 2".to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 0,
        skill_hints: vec!["pdf".to_string()],
        auto_apply_skill_improvements: true,
    };
    let run2 = orch.create_run(req2).unwrap();
    let detail2 = orch
        .execute_run(&run2.id, &["pdf".to_string()], true)
        .await
        .unwrap();
    assert!(
        detail2.proposals.is_empty(),
        "duplicate pending proposal must not be inserted again"
    );
    assert!(
        detail2
            .messages
            .iter()
            .any(|m| m.kind == SwarmMessageKind::SkillProposal
                && m.content.contains("bị chặn")),
        "expected SwarmMessage explaining why proposal was blocked"
    );

    // Confirm trace recorded `skill_proposal_rejected`.
    let trace_path = paths.traces_dir.join(format!("{}.jsonl", run1.job_id));
    let trace_text = fs::read_to_string(&trace_path).unwrap();
    assert!(
        trace_text.contains("skill_proposal_rejected"),
        "expected skill_proposal_rejected in trace"
    );
    let _ = ScriptedProvider::new(Vec::new());
}
