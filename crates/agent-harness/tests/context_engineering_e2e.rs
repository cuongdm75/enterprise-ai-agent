use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_harness::context::{
    ContextManager, EARLY_COMPACT_TRIGGER_RATIO_CAP, estimate_messages_tokens,
};
use agent_harness::handoff::{
    ExternalizedStateArtifact, HandoffCheckpoint, STATE_ARTIFACT_FILENAME,
    perform_context_handoff_with_state,
};
use agent_harness::{
    CreateJobRequest, Harness, effective_compact_trigger_ratio, evaluate_save_early_checkpoint,
    extract_static_prompt_prefix, messages_static_prefix_hash, pre_compaction_warning_tokens,
    static_prompt_prefix_hash,
};
use agent_knowledge::KnowledgeStore;
use agent_llm::{ChatRequest, ChatResponse, LlmProvider, TokenUsage};
use agent_mcp::McpSupervisor;
use agent_storage::Storage;
use agent_types::{
    AgentRule, AppConfig, DataPaths, HarnessConfig, JobStatus, Message, MessageRole, ToolCall,
};
use serde_json::json;
use tempfile::TempDir;

struct CapturingSequenceLlm {
    model: String,
    responses: Mutex<Vec<ChatResponse>>,
    requests: Mutex<Vec<ChatRequest>>,
    append_runtime_identity_each_turn: bool,
}

impl CapturingSequenceLlm {
    fn new(model: &str, responses: Vec<ChatResponse>, append_runtime_identity_each_turn: bool) -> Self {
        Self {
            model: model.to_string(),
            responses: Mutex::new(responses),
            requests: Mutex::new(Vec::new()),
            append_runtime_identity_each_turn,
        }
    }

    fn captured_requests(&self) -> Vec<ChatRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl LlmProvider for CapturingSequenceLlm {
    fn chat<'life0, 'async_trait>(
        &'life0 self,
        mut req: ChatRequest,
    ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        if self.append_runtime_identity_each_turn {
            let turn_idx = self.requests.lock().unwrap().len();
            let (provider, model) = if turn_idx.is_multiple_of(2) {
                ("web/gemini-default", "gemini-2.5-pro")
            } else {
                ("ollama-fallback", "gpt-oss:120b")
            };
            if let Some(sys) = req.messages.iter_mut().find(|m| m.role == MessageRole::System) {
                sys.content.push_str(&format!(
                    "\n\n[Runtime Model Identity] You are executing on provider \"{provider}\" using model \"{model}\"."
                ));
            }
        }
        self.requests.lock().unwrap().push(req);
        let next = {
            let mut guard = self.responses.lock().unwrap();
            if guard.is_empty() {
                None
            } else {
                Some(guard.remove(0))
            }
        };
        Box::pin(async move { next.ok_or(agent_llm::LlmError::ScriptExhausted) })
    }

    fn model_name(&self) -> &str {
        &self.model
    }
}

fn write_minimal_zip(path: &std::path::Path, entries: &[(&str, &str)]) {
    use std::io::Write;
    let file = fs::File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default();
    for (name, body) in entries {
        zip.start_file(*name, opts).unwrap();
        zip.write_all(body.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

#[tokio::test]
async fn e2e_static_prefix_hash_invariance_across_turns_compaction_and_runtime_identity() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("notes.txt"), "Quarterly revenue grew 18% YoY.").unwrap();

    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let kb = KnowledgeStore::new(storage.clone()).unwrap();
    fs::write(
        ws.join("macro_kb.md"),
        "# Macro Notes\nVietnam CPI remained controlled at 3.2% in Q4. Read notes.txt and write summary.md.",
    )
    .unwrap();
    kb.index_dir(&ws).unwrap();

    let mcp = Arc::new(McpSupervisor::new(BTreeMap::new(), Duration::from_secs(5), 20));
    let mut cfg = AppConfig::default();
    cfg.harness.context_window_tokens = 2_400;
    cfg.harness.compact_trigger_ratio = 0.72;
    cfg.harness.compact_keep_recent_messages = 2;

    let llm = Arc::new(CapturingSequenceLlm::new(
        "web/gemini-default",
        vec![
            ChatResponse {
                content: "Checking notes ".repeat(80),
                tool_calls: vec![ToolCall {
                    id: Some("t1".into()),
                    name: "file__read_chunk".into(),
                    arguments: json!({"path": "notes.txt", "offset": 0, "max_bytes": 500}),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Writing report ".repeat(80),
                tool_calls: vec![ToolCall {
                    id: Some("t2".into()),
                    name: "file__write_text".into(),
                    arguments: json!({"path": "summary.md", "content": "Revenue +18%, CPI 3.2%."}),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Inspecting output ".repeat(80),
                tool_calls: vec![ToolCall {
                    id: Some("t3".into()),
                    name: "file__inspect".into(),
                    arguments: json!({"path": "summary.md"}),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Done: saved summary.md".into(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ],
        true,
    ));

    let harness = Harness::new(storage, kb, mcp, llm.clone(), paths.clone(), &cfg)
        .with_user_rules(vec![AgentRule {
            id: "r-save-early".into(),
            name: "Save Early".into(),
            scope: "general".into(),
            content: "Always persist deliverables early.".into(),
            enabled: true,
        }]);

    let job = harness
        .create_job(CreateJobRequest {
            title: "KV cache prefix test".into(),
            source: "test".into(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec![],
            user_prompt: "Read notes.txt and write summary.md".into(),
        })
        .unwrap();

    let done = harness.run_job(&job.id, None).await.unwrap();
    assert_eq!(done.status, JobStatus::Completed);

    let reqs = llm.captured_requests();
    assert!(reqs.len() >= 3, "expected >= 3 LLM turns, got {}", reqs.len());

    let baseline_hash = messages_static_prefix_hash(&reqs[0].messages)
        .expect("messages[0] must be System");
    let baseline_prefix = extract_static_prompt_prefix(&reqs[0].messages[0].content);

    // Core meta-tools & static ordering invariants inside messages[0].
    assert!(baseline_prefix.contains("search_available_tools"));
    assert!(baseline_prefix.contains("activate_app_domain"));
    assert!(baseline_prefix.contains("commit_execution_plan"));
    assert!(baseline_prefix.contains("<active_tools>"));
    assert!(baseline_prefix.contains("<user_rules>"));
    assert!(!baseline_prefix.contains("<knowledge>"));
    assert!(!baseline_prefix.contains("[Runtime Model Identity]"));
    assert!(!baseline_prefix.contains(&job.id));

    for (idx, req) in reqs.iter().enumerate() {
        let sys = &req.messages[0].content;
        let hash = static_prompt_prefix_hash(sys);
        assert_eq!(
            hash, baseline_hash,
            "static prefix hash drifted on turn {idx}"
        );
        assert!(
            sys.contains("[Runtime Model Identity]"),
            "runtime identity must remain in dynamic tail on turn {idx}"
        );
        if let Some(kb_pos) = sys.find("<knowledge>") {
            let rules_pos = sys.find("<user_rules>").expect("user_rules present");
            assert!(
                rules_pos < kb_pos,
                "<knowledge> must stay in dynamic tail after <user_rules>"
            );
        }
    }
}

#[test]
fn e2e_early_compaction_and_state_artifact_persistence_and_restoration() {
    // agent-types default is synchronized to 0.68 (EARLY_COMPACT_TRIGGER_RATIO_CAP).
    assert!((HarnessConfig::default().compact_trigger_ratio - 0.68).abs() < 1e-6);
    assert!((effective_compact_trigger_ratio(0.68) - EARLY_COMPACT_TRIGGER_RATIO_CAP).abs() < 1e-6);
    assert!((effective_compact_trigger_ratio(0.72) - EARLY_COMPACT_TRIGGER_RATIO_CAP).abs() < 1e-6);
    assert!((effective_compact_trigger_ratio(0.60) - 0.60).abs() < 1e-6);

    let warn = pre_compaction_warning_tokens(10_000, 0.72);
    assert!((5_500..=6_200).contains(&warn), "warn={warn}");

    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    let scratch = tmp.path().join("scratch");
    fs::create_dir_all(&ws).unwrap();

    let docx_path = ws.join("analysis.docx");
    write_minimal_zip(
        &docx_path,
        &[(
            "word/document.xml",
            "<w:document><w:body><w:p/><w:p/><w:tbl/></w:body></w:document>",
        )],
    );
    let xlsx_path = ws.join("model.xlsx");
    write_minimal_zip(
        &xlsx_path,
        &[("xl/worksheets/sheet1.xml", "<worksheet/>")],
    );
    let pptx_path = ws.join("briefing.pptx");
    write_minimal_zip(
        &pptx_path,
        &[
            ("ppt/slides/slide1.xml", "<p:sld/>"),
            ("ppt/slides/slide2.xml", "<p:sld/>"),
        ],
    );

    let mut msgs = vec![
        Message::system("System prompt"),
        Message::user("Create analysis.docx, model.xlsx, briefing.pptx, and appendix.docx"),
        Message::assistant(
            "Step 1 ".repeat(50),
            vec![ToolCall {
                id: Some("w1".into()),
                name: "word__save_document".into(),
                arguments: json!({"doc": 1, "path": docx_path.to_string_lossy()}),
            }],
        ),
        Message::tool_result("word__save_document", Some("w1".into()), r#"{"ok":true}"#),
        Message::assistant("Step 2 ".repeat(50), vec![]),
        Message::user("Continue ".repeat(40)),
    ];

    let (cp, cp_path) = perform_context_handoff_with_state(
        &scratch,
        "job_state_e2e",
        1,
        8,
        2,
        &[
            docx_path.to_string_lossy().to_string(),
            xlsx_path.to_string_lossy().to_string(),
            pptx_path.to_string_lossy().to_string(),
        ],
        &BTreeMap::new(),
        Some(&ws),
        &["analysis.docx".into(), "appendix.docx".into()],
        &["grid doc: 2".into()],
        &mut msgs,
    )
    .unwrap()
    .expect("handoff should run");

    assert!(std::path::Path::new(&cp_path).exists());
    let state_json = scratch.join("job_state_e2e").join(STATE_ARTIFACT_FILENAME);
    assert!(state_json.exists(), "state_artifact.json must exist on disk");

    // Reload checkpoint & state artifact simulating process restart.
    let restored_cp: HandoffCheckpoint =
        serde_json::from_str(&fs::read_to_string(&cp_path).unwrap()).unwrap();
    let restored_state = ExternalizedStateArtifact::load_from_scratch(&scratch, "job_state_e2e")
        .expect("restore state_artifact.json");
    assert_eq!(restored_cp.handoff_no, cp.handoff_no);
    assert_eq!(restored_state.saved_files.len(), 3);
    assert!(restored_state.unsaved_dirty_handles.iter().any(|h| h == "grid doc: 2"));
    assert!(
        restored_state
            .checklist
            .pending
            .iter()
            .any(|p| p.contains("appendix.docx"))
    );

    let handoff_prompt = restored_cp.to_prompt_message("handoff_1.json");
    assert!(handoff_prompt.contains("<externalized_state>"));
    assert!(handoff_prompt.contains("paragraphs=2"));
    assert!(handoff_prompt.contains("tables=1"));
    assert!(handoff_prompt.contains("sheets=1"));
    assert!(handoff_prompt.contains("slides=2"));

    // Verify early compaction at ~70% (between 68% cap and 72% default) embeds state_artifact.json.
    let cfg = HarnessConfig {
        context_window_tokens: 1_000,
        compact_trigger_ratio: 0.72,
        compact_keep_recent_messages: 2,
        ..Default::default()
    };
    let mgr = ContextManager::new(&cfg, &scratch, "job_state_e2e", "job");
    let filler = "x".repeat(656); // ~164 tokens
    let mut compact_msgs = vec![
        Message::system("Sys"),
        Message::user("Goal"),
        Message::assistant(filler.clone(), vec![]),
        Message::user(filler.clone()),
        Message::assistant(filler.clone(), vec![]),
        Message::user(filler.clone()),
        Message::assistant("ok", vec![]),
        Message::user("next"),
    ];
    let before = estimate_messages_tokens(&compact_msgs);
    assert!(
        (681..=720).contains(&before),
        "expected token count in (68%, 72%] window band, got {before}"
    );
    let rep = mgr.prepare_messages(&mut compact_msgs, &[]);
    assert!(rep.compacted);
    assert!(rep.after_tokens < before);
    let compacted_msg = compact_msgs
        .iter()
        .find(|m| m.content.contains("<compacted_context>"))
        .expect("compacted_context digest");
    assert!(compacted_msg.content.contains("<externalized_state>"));
    assert!(compacted_msg.content.contains("analysis.docx"));
    assert!(compacted_msg.content.contains("appendix.docx"));
}

#[tokio::test]
async fn e2e_save_early_checkpoint_triggers_and_records_trace_for_office_deliverables() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    // 1. Direct matrix coverage across word__, grid__, deck__ with 0-byte and dirty handles.
    let empty_xlsx = ws.join("forecast.xlsx");
    fs::write(&empty_xlsx, b"").unwrap();
    for (server, expected_tool, file) in [
        ("word", "word__save_document", "report.docx"),
        ("grid", "grid__save_workbook", "forecast.xlsx"),
        ("deck", "deck__save_presentation", "slides.pptx"),
    ] {
        let dec = evaluate_save_early_checkpoint(
            &ws,
            &[(server.to_string(), None)],
            &[file.to_string()],
            5_900, // 59% inside pre-compaction warning band
            10_000,
            0.72,
            2,
            20,
        );
        assert!(dec.should_trigger, "expected trigger for {server}");
        assert!(dec.should_flush_dirty_handles, "expected flush for {server}");
        assert!(dec.reminder.contains(expected_tool), "missing {expected_tool}: {}", dec.reminder);
        assert!(dec.reminder.contains(file), "missing {file}: {}", dec.reminder);
    }

    // 2. End-to-end Harness turn near step budget cap emits save_early_checkpoint trace
    //    and persists state_artifact.json when promised .docx is missing/0 bytes.
    let zero_docx = ws.join("report.docx");
    fs::write(&zero_docx, b"").unwrap();

    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let kb = KnowledgeStore::new(storage.clone()).unwrap();
    let mcp = Arc::new(McpSupervisor::new(BTreeMap::new(), Duration::from_secs(5), 20));

    let mut cfg = AppConfig::default();
    cfg.harness.max_steps = 4; // remaining_steps <= 5 triggers Save-Early immediately!
    cfg.harness.context_window_tokens = 16_000;

    let llm = Arc::new(CapturingSequenceLlm::new(
        "web/gemini-default",
        vec![
            ChatResponse {
                content: "Building report.docx now.".into(),
                tool_calls: vec![ToolCall {
                    id: Some("d1".into()),
                    name: "doc__markdown_to_docx".into(),
                    arguments: json!({
                        "output_path": zero_docx.to_string_lossy(),
                        "markdown": "# Market Report\n\nWTI crude oil averaged $81.73/bbl with Gold at $3,627/oz."
                    }),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Saved report.docx successfully.".into(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ],
        false,
    ));

    let harness = Harness::new(storage, kb, mcp, llm.clone(), paths.clone(), &cfg);
    let job = harness
        .create_job(CreateJobRequest {
            title: "Save-Early DOCX test".into(),
            source: "test".into(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec![],
            user_prompt: "Create report.docx summarizing oil and gold prices".into(),
        })
        .unwrap();

    let done = harness.run_job(&job.id, None).await.unwrap();
    assert_eq!(done.status, JobStatus::Completed);

    // Non-empty report.docx persisted on disk (no 0-byte wipeout).
    let meta = fs::metadata(&zero_docx).unwrap();
    assert!(meta.len() > 0, "report.docx must be non-empty");

    let trace = fs::read_to_string(paths.traces_dir.join(format!("{}.jsonl", job.id))).unwrap();
    assert!(
        trace.contains("\"event\":\"save_early_checkpoint\""),
        "expected save_early_checkpoint trace event, got:\n{trace}"
    );
    let state_path = paths.scratch_dir.join(&job.id).join(STATE_ARTIFACT_FILENAME);
    assert!(state_path.exists(), "state_artifact.json must be written on Save-Early");

    let reqs = llm.captured_requests();
    assert!(
        reqs[0].messages.iter().any(|m| m.content.contains("[Save-Early Checkpoint]")),
        "expected [Save-Early Checkpoint] reminder injected on first turn near step cap"
    );
}
