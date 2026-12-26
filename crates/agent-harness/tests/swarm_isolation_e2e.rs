use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_harness::context;
use agent_harness::swarm::{
    CreateSwarmRequest, ISOLATED_WORKER_KB_MAX_CHARS, LEGACY_WORKER_KB_MAX_CHARS,
    SwarmOrchestrator, build_isolated_worker_prompt, distill_upstream_handoff,
    select_domain_relevant_kb_slice, strip_raw_dumps_and_blobs, verify_saved_artifacts,
};
use agent_knowledge::KnowledgeStore;
use agent_llm::{ChatRequest, ChatResponse, LlmProvider, TokenUsage};
use agent_mcp::McpSupervisor;
use agent_storage::Storage;
use agent_types::{
    AppConfig, DataPaths, Message, SwarmAgentNode, SwarmAgentRole, SwarmAgentStatus,
    SwarmMessageKind, SwarmStatus, ToolCall,
};
use serde_json::json;
use tempfile::TempDir;

fn make_worker(
    agent_key: &str,
    name: &str,
    objective: &str,
    servers: Vec<&str>,
    depends_on: Vec<&str>,
    artifacts: Vec<&str>,
    attempt: i64,
) -> SwarmAgentNode {
    SwarmAgentNode {
        id: format!("id-{agent_key}"),
        swarm_id: "swarm-iso".to_string(),
        agent_key: agent_key.to_string(),
        name: name.to_string(),
        role: SwarmAgentRole::Subagent,
        status: SwarmAgentStatus::Running,
        model: Some("web/gemini-default".to_string()),
        assigned_skills: Vec::new(),
        servers: servers.into_iter().map(String::from).collect(),
        depends_on: depends_on.into_iter().map(String::from).collect(),
        objective: objective.to_string(),
        attempt,
        output_summary: None,
        artifacts: artifacts.into_iter().map(String::from).collect(),
        error: None,
        token_in: 0,
        token_out: 0,
        started_at: None,
        finished_at: None,
    }
}

fn build_verbose_global_kb() -> String {
    let mut kb = String::new();
    kb.push_str("<prior_conversation_context>\n");
    kb.push_str("[User]: SECRET_TRANSCRIPT_MARKER_DO_NOT_LEAK please review Q3 budget and emails.\n");
    kb.push_str("[Coordinator]: Earlier we discussed unrelated HR policy and travel reimbursements.\n");
    kb.push_str("</prior_conversation_context>\n\n");

    kb.push_str("[Citation: docs/word_ooxml_guide.md]\n");
    kb.push_str("WordCraft OOXML formatting guideline: use Heading 1 styles, call caret.docEnd after insert_table, save early to avoid 0-byte wipeouts, and validate body text via doc__extract_text.\n");
    for i in 0..8 {
        kb.push_str(&format!(
            "Word OOXML paragraph rule {i}: preserve real macro figures and never write placeholder tokens inside Word tables.\n"
        ));
    }
    kb.push('\n');

    kb.push_str("[Citation: docs/excel_grid_guide.md]\n");
    kb.push_str("GridCraft spreadsheet formula guideline: pass A1 ranges without the sheet parameter, avoid Unicode dashes inside formulas, and save the xlsx workbook early.\n");
    for i in 0..10 {
        kb.push_str(&format!(
            "Excel spreadsheet row rule {i}: verify dynamic SUM formulas across revenue and cost columns with zero formula errors.\n"
        ));
    }
    kb.push('\n');

    kb.push_str("[Citation: docs/cad_dwg_guide.md]\n");
    kb.push_str("CAD_SECRET_CHUNK_ONLY_FOR_CAD: CADCraft DXF/DWG drawing entity extraction uses layer filters, block attributes, and doc_export_dxf before cad__save.\n");
    for i in 0..18 {
        kb.push_str(&format!(
            "CAD drawing layer rule {i}: inspect architectural plot plan polyline dimensions in millimeters before takeoff export.\n"
        ));
    }
    kb.push('\n');

    kb.push_str("[Citation: docs/irrelevant_policy.md]\n");
    kb.push_str("UNRELATED_POLICY_BLURB: General cafeteria scheduling, parking permit renewals, badge replacement workflow, and office plant watering checklist.\n");
    for i in 0..18 {
        kb.push_str(&format!(
            "Facility logistics note {i}: conference room projector bulbs are checked every Thursday by facilities operations.\n"
        ));
    }

    assert!(
        kb.len() >= LEGACY_WORKER_KB_MAX_CHARS,
        "fixture KB must exceed legacy 6000-char cap (got {})",
        kb.len()
    );
    kb
}

fn build_verbose_upstream_dump() -> String {
    let mut s = String::new();
    s.push_str("VERIFIED_FACT: Brent oil closed at 81.73 USD/bbl and gold stood at 3627.36 USD/oz.\n");
    s.push_str("Discussion history:\n");
    s.push_str("User: RAW_TRANSCRIPT_USER_LINE keep digging\n");
    s.push_str("Assistant: RAW_TRANSCRIPT_ASSISTANT_LINE checking 12 sites\n");
    s.push_str("Message #142: swarm_messages raw coordination chatter\n");
    s.push_str("<raw_search>\n");
    s.push_str("Search Results: RAW_SEARCH_DUMP_SENTINEL oil gold price live\n");
    s.push_str("URL: https://example.com/a https://example.com/b\n");
    s.push_str("Snippet: RAW_SNIPPET_SENTINEL lorem ipsum dolor sit amet\n");
    s.push_str("</raw_search>\n");
    s.push_str("<!DOCTYPE html><html><body><div class=\"ticker\">RAW_HTML_BLOB_SENTINEL</div></body></html>\n");
    s.push_str("{\"status\":\"ok\",\"results\":[{\"title\":\"RAW_JSON_BLOB_SENTINEL\",\"price\":81.73,\"meta\":\"verbose payload repeated data fields\"}]}\n");
    s.push_str("```json\n{\n  \"raw\": \"RAW_FENCED_BLOCK_SENTINEL\",\n  \"items\": [1,2,3,4,5,6],\n  \"notes\": \"dump\",\n  \"extra\": \"noise\",\n  \"more\": \"noise\"\n}\n```\n");
    s
}

fn build_legacy_baseline_messages(
    static_system_prompt: &str,
    worker: &SwarmAgentNode,
    workspace: &str,
    input_path: Option<&str>,
    user_prompt: &str,
    kb_block: &str,
    upstream_outputs: &[(String, String, Vec<String>)],
) -> Vec<Message> {
    let mut sys = static_system_prompt.to_string();
    if !kb_block.is_empty() {
        let capped_kb = context::truncate_for_prompt(kb_block, LEGACY_WORKER_KB_MAX_CHARS);
        sys.push_str(&format!("\n<knowledge>\n{capped_kb}</knowledge>\n"));
    }
    let mut usr = format!(
        "Role: {} (`{}`)\nObjective: {}\nOriginal User Request: {}\nWorkspace: {}\nInput Path: {}",
        worker.name,
        worker.agent_key,
        worker.objective,
        user_prompt,
        workspace,
        input_path.unwrap_or("none")
    );
    if !upstream_outputs.is_empty() {
        usr.push_str("\n\nUpstream Subagent Outputs:");
        for (k, summary, arts) in upstream_outputs {
            let capped_sum = context::truncate_for_prompt(summary, 1500);
            usr.push_str(&format!(
                "\n- `{k}`: {capped_sum} (artifacts: {})",
                if arts.is_empty() {
                    "none".to_string()
                } else {
                    arts.join(", ")
                }
            ));
        }
    }
    vec![Message::system(sys), Message::user(usr)]
}

#[test]
fn token_reduction_and_strict_isolation_across_multi_worker_dag() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws_iso");
    fs::create_dir_all(&ws).unwrap();

    let notes_path = ws.join("market_notes.md");
    fs::write(
        &notes_path,
        "Brent: 81.73 USD/bbl\nGold: 3627.36 USD/oz\nUSD/VND: 26125\n",
    )
    .unwrap();
    let notes_len = fs::metadata(&notes_path).unwrap().len();
    assert!(notes_len > 0);

    let forecast_path = ws.join("forecast.xlsx");
    fs::write(&forecast_path, b"PK\x03\x04valid-xlsx-fixture-bytes-123456").unwrap();
    let forecast_len = fs::metadata(&forecast_path).unwrap().len();

    let kb_block = build_verbose_global_kb();
    let raw_dump = build_verbose_upstream_dump();
    let verbose_user_prompt = format!(
        "Analyze global oil, gold, USD/VND, and Fed rates impact on Vietnam economy, build Excel forecast workbook and formatted Word report. {}",
        "Include detailed methodology, macro assumptions, sensitivity checks, risk commentary, and executive highlights. "
            .repeat(6)
    );
    let static_sys = "You are an isolated EAA Swarm worker. Follow sandbox and office tool rules.";

    let researcher = make_worker(
        "market-researcher",
        "Market Researcher",
        "Collect verified macro market prices and save market_notes.md",
        vec!["research"],
        vec![],
        vec!["market_notes.md"],
        1,
    );
    let grid_worker = make_worker(
        "grid-analyst",
        "Grid Analyst",
        "Build Excel spreadsheet forecast.xlsx using GridCraft formulas from market_notes.md",
        vec!["grid"],
        vec!["market-researcher"],
        vec!["forecast.xlsx"],
        1,
    );
    let word_worker = make_worker(
        "word-writer",
        "Word Writer",
        "Draft formatted Word OOXML executive report.docx from market_notes.md and forecast.xlsx",
        vec!["word"],
        vec!["market-researcher", "grid-analyst"],
        vec!["report.docx"],
        1,
    );

    let mut expected_by_key: HashMap<String, Vec<String>> = HashMap::new();
    expected_by_key.insert("market-researcher".into(), vec!["market_notes.md".into()]);
    expected_by_key.insert("grid-analyst".into(), vec!["forecast.xlsx".into()]);
    expected_by_key.insert("word-writer".into(), vec!["report.docx".into()]);

    // Deliberately include an UNRELATED worker (`cad-sidecar`) in raw upstream_outputs
    // to prove `build_isolated_worker_prompt` enforces strict depends_on isolation.
    let all_upstream = vec![
        (
            "market-researcher".to_string(),
            raw_dump.clone(),
            vec!["market_notes.md".to_string()],
        ),
        (
            "grid-analyst".to_string(),
            format!("FORECAST_READY: 3-scenario sheet built.\n{raw_dump}"),
            vec!["forecast.xlsx".to_string()],
        ),
        (
            "cad-sidecar".to_string(),
            "UNRELATED_CAD_OUTPUT_SENTINEL: 18 valves counted on drawing 68023o00.dwg".to_string(),
            vec!["unrelated.dwg".to_string()],
        ),
    ];

    let workers = [&researcher, &grid_worker, &word_worker];
    let mut legacy_total = 0usize;
    let mut isolated_total = 0usize;

    for w in workers {
        let legacy_msgs = build_legacy_baseline_messages(
            static_sys,
            w,
            &ws.to_string_lossy(),
            Some("input_brief.pdf"),
            &verbose_user_prompt,
            &kb_block,
            &all_upstream
                .iter()
                .filter(|(k, _, _)| w.depends_on.contains(k))
                .cloned()
                .collect::<Vec<_>>(),
        );
        let legacy_toks = context::estimate_messages_tokens(&legacy_msgs);
        legacy_total += legacy_toks;

        let exp = expected_by_key.get(&w.agent_key).cloned().unwrap_or_default();
        let iso = build_isolated_worker_prompt(
            static_sys,
            w,
            &ws,
            Some("input_brief.pdf"),
            &verbose_user_prompt,
            &kb_block,
            &exp,
            &all_upstream,
            &expected_by_key,
            None,
        );
        let iso_msgs = vec![
            Message::system(iso.system_prompt.clone()),
            Message::user(iso.user_prompt.clone()),
        ];
        let iso_toks = context::estimate_messages_tokens(&iso_msgs);
        isolated_total += iso_toks;

        // Static system prompt prefix stays strictly immutable (no global KB dump).
        assert_eq!(iso.system_prompt, static_sys);
        assert!(!iso.system_prompt.contains("<knowledge>"));
        assert!(iso.selected_kb_chars <= ISOLATED_WORKER_KB_MAX_CHARS);

        // Strict isolation: zero transcripts, zero raw search/HTML/JSON dumps, zero unrelated workers.
        for forbidden in [
            "SECRET_TRANSCRIPT_MARKER_DO_NOT_LEAK",
            "RAW_TRANSCRIPT_USER_LINE",
            "RAW_TRANSCRIPT_ASSISTANT_LINE",
            "RAW_SEARCH_DUMP_SENTINEL",
            "RAW_SNIPPET_SENTINEL",
            "RAW_HTML_BLOB_SENTINEL",
            "RAW_JSON_BLOB_SENTINEL",
            "RAW_FENCED_BLOCK_SENTINEL",
            "UNRELATED_CAD_OUTPUT_SENTINEL",
            "unrelated.dwg",
            "CAD_SECRET_CHUNK_ONLY_FOR_CAD",
            "UNRELATED_POLICY_BLURB",
        ] {
            assert!(
                !iso.user_prompt.contains(forbidden) && !iso.system_prompt.contains(forbidden),
                "worker `{}` leaked forbidden content `{forbidden}`",
                w.agent_key
            );
        }
    }

    // Check word-writer specifically sees distilled facts + exact verified saved_files byte sizes.
    let word_iso = build_isolated_worker_prompt(
        static_sys,
        &word_worker,
        &ws,
        Some("input_brief.pdf"),
        &verbose_user_prompt,
        &kb_block,
        &["report.docx".to_string()],
        &all_upstream,
        &expected_by_key,
        None,
    );
    assert!(word_iso.user_prompt.contains("VERIFIED_FACT: Brent oil closed at 81.73"));
    assert!(word_iso.user_prompt.contains("FORECAST_READY"));
    assert!(word_iso.user_prompt.contains(&format!(
        "market_notes.md ({notes_len} bytes, verified_non_empty)"
    )));
    assert!(word_iso.user_prompt.contains(&format!(
        "forecast.xlsx ({forecast_len} bytes, verified_non_empty)"
    )));
    assert!(word_iso.user_prompt.contains("WordCraft OOXML formatting guideline"));
    assert!(word_iso.user_prompt.contains("Checkpoint Paths:"));

    let reduction_pct = if legacy_total > 0 {
        ((legacy_total as f64 - isolated_total as f64) / legacy_total as f64) * 100.0
    } else {
        0.0
    };
    println!(
        "[swarm_isolation_e2e] baseline_tokens={legacy_total} isolated_tokens={isolated_total} reduction={reduction_pct:.1}%"
    );
    assert!(
        reduction_pct >= 40.0,
        "expected >= 40% average token reduction, got {reduction_pct:.1}% (legacy={legacy_total}, isolated={isolated_total})"
    );
}

#[test]
fn saved_files_and_save_early_status_for_non_empty_and_missing_or_zero_byte_cases() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws_artifacts");
    fs::create_dir_all(&ws).unwrap();

    // Non-empty valid file + 0-byte empty file + completely missing file.
    fs::write(ws.join("valid_report.docx"), vec![b'D'; 1024]).unwrap();
    fs::write(ws.join("empty_sheet.xlsx"), b"").unwrap();

    let report_mixed = verify_saved_artifacts(
        &ws,
        &["valid_report.docx".into(), "empty_sheet.xlsx".into()],
        &[
            "valid_report.docx".into(),
            "empty_sheet.xlsx".into(),
            "missing_deck.pptx".into(),
        ],
    );
    assert!(report_mixed.has_verified_non_empty());
    assert_eq!(report_mixed.missing_or_empty_expected.len(), 2);
    assert!(
        report_mixed
            .missing_or_empty_expected
            .contains(&"empty_sheet.xlsx".to_string())
    );
    assert!(
        report_mixed
            .missing_or_empty_expected
            .contains(&"missing_deck.pptx".to_string())
    );
    let warn = report_mixed.save_early_warning.as_deref().unwrap_or("");
    assert!(warn.contains("SAVE-EARLY WARNING"));
    assert!(warn.contains("empty_sheet.xlsx"));
    assert!(warn.contains("missing_deck.pptx"));

    let valid_entry = report_mixed
        .saved_files
        .iter()
        .find(|f| f.path == "valid_report.docx")
        .unwrap();
    assert_eq!(valid_entry.byte_size, 1024);
    assert!(valid_entry.verified_non_empty);
    assert!(!valid_entry.missing_or_empty);
    assert!(valid_entry.is_expected);

    let zero_entry = report_mixed
        .saved_files
        .iter()
        .find(|f| f.path == "empty_sheet.xlsx")
        .unwrap();
    assert_eq!(zero_entry.byte_size, 0);
    assert!(!zero_entry.verified_non_empty);
    assert!(zero_entry.missing_or_empty);

    let missing_entry = report_mixed
        .saved_files
        .iter()
        .find(|f| f.path == "missing_deck.pptx")
        .unwrap();
    assert_eq!(missing_entry.byte_size, 0);
    assert!(!missing_entry.verified_non_empty);
    assert!(missing_entry.missing_or_empty);

    // Pure non-empty case emits NO Save-Early warning.
    let report_clean = verify_saved_artifacts(
        &ws,
        &["valid_report.docx".into()],
        &["valid_report.docx".into()],
    );
    assert!(report_clean.save_early_warning.is_none());
    assert!(report_clean.missing_or_empty_expected.is_empty());

    // Distill handoff strips raw blobs and surfaces Save-Early warning on missing/0-byte upstream.
    let handoff = distill_upstream_handoff(
        "grid-analyst",
        &build_verbose_upstream_dump(),
        &["empty_sheet.xlsx".into()],
        &["empty_sheet.xlsx".into()],
        &ws,
        360,
    );
    assert!(handoff.distilled_summary.contains("VERIFIED_FACT"));
    assert!(!handoff.distilled_summary.contains("RAW_HTML_BLOB_SENTINEL"));
    assert!(!handoff.distilled_summary.contains("RAW_JSON_BLOB_SENTINEL"));
    assert!(handoff.checkpoint_paths.is_empty());
    assert!(handoff.save_early_warning.is_some());

    // Rework prompt on valid existing file includes Rework Safety warning against stub overwrite.
    let writer_valid = make_worker(
        "word-writer",
        "Word Writer",
        "Fix header in valid_report.docx",
        vec!["word"],
        vec![],
        vec!["valid_report.docx"],
        2,
    );
    let rework_valid_iso = build_isolated_worker_prompt(
        "static sys",
        &writer_valid,
        &ws,
        None,
        "Update macro report",
        "",
        &["valid_report.docx".into()],
        &[],
        &HashMap::new(),
        Some("Add summary table and save."),
    );
    assert!(
        rework_valid_iso
            .user_prompt
            .contains("valid_report.docx (1024 bytes, verified_non_empty, expected)")
    );
    assert!(rework_valid_iso.user_prompt.contains("NEVER overwrite valid files with stubs"));
    assert!(!rework_valid_iso.user_prompt.contains("SAVE-EARLY WARNING"));

    // Rework prompt on 0-byte file emits SAVE-EARLY WARNING.
    let writer_zero = make_worker(
        "grid-analyst",
        "Grid Analyst",
        "Save populated empty_sheet.xlsx",
        vec!["grid"],
        vec![],
        vec!["empty_sheet.xlsx"],
        2,
    );
    let rework_zero_iso = build_isolated_worker_prompt(
        "static sys",
        &writer_zero,
        &ws,
        None,
        "Create workbook",
        "",
        &["empty_sheet.xlsx".into()],
        &[],
        &HashMap::new(),
        Some("Workbook was 0 bytes on disk; save real data."),
    );
    assert!(
        rework_zero_iso
            .user_prompt
            .contains("empty_sheet.xlsx (0 bytes, missing_or_empty, expected)")
    );
    assert!(rework_zero_iso.user_prompt.contains("SAVE-EARLY WARNING"));
}

#[test]
fn strip_and_domain_kb_slice_helpers_enforce_bounds() {
    let cleaned = strip_raw_dumps_and_blobs(&build_verbose_upstream_dump());
    assert!(cleaned.contains("VERIFIED_FACT: Brent oil closed at 81.73"));
    assert!(!cleaned.contains("RAW_SEARCH_DUMP_SENTINEL"));
    assert!(!cleaned.contains("RAW_HTML_BLOB_SENTINEL"));
    assert!(!cleaned.contains("RAW_JSON_BLOB_SENTINEL"));
    assert!(!cleaned.contains("RAW_TRANSCRIPT_USER_LINE"));

    let kb = build_verbose_global_kb();
    let word_worker = make_worker(
        "word-writer",
        "Word Writer",
        "Format Word OOXML document",
        vec!["word"],
        vec![],
        vec!["report.docx"],
        1,
    );
    let word_slice =
        select_domain_relevant_kb_slice(&kb, &word_worker, &["report.docx".into()], 1_200);
    assert!(word_slice.len() <= 1_200);
    assert!(word_slice.contains("WordCraft OOXML formatting guideline"));
    assert!(!word_slice.contains("CAD_SECRET_CHUNK_ONLY_FOR_CAD"));
    assert!(!word_slice.contains("SECRET_TRANSCRIPT_MARKER_DO_NOT_LEAK"));
    assert!(!word_slice.contains("UNRELATED_POLICY_BLURB"));
}

#[tokio::test]
async fn swarm_e2e_runtime_isolation_static_prefix_and_rework_saved_files_metadata() {
    struct CapturingIsolationLlm {
        eval_calls: AtomicUsize,
        worker_a_calls: AtomicUsize,
        worker_b_calls: AtomicUsize,
        worker_b_prompts: Mutex<Vec<(String, String)>>,
        worker_a_rework_prompts: Mutex<Vec<String>>,
        worker_b_system_prefixes: Mutex<Vec<String>>,
        worker_c_calls: AtomicUsize,
    }

    impl LlmProvider for CapturingIsolationLlm {
        fn chat<'life0, 'async_trait>(
            &'life0 self,
            req: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            let sys = req.messages.first().map(|m| m.content.as_str()).unwrap_or("");
            let usr = req.messages.get(1).map(|m| m.content.as_str()).unwrap_or("");

            let resp = if sys.contains("Swarm Orchestrator Planner") {
                ChatResponse {
                    content: json!({
                        "goal": "Macro market analysis with isolated workers",
                        "analysis": "Wave 1: researcher + unrelated-sidecar; Wave 2: word-writer depends on researcher",
                        "selectedSkills": [],
                        "tasks": [
                            {
                                "agentKey": "researcher",
                                "name": "Researcher",
                                "objective": "Write research_brief.md with verified macro prices",
                                "assignedSkills": [],
                                "servers": [],
                                "dependsOn": [],
                                "expectedOutputs": ["research_brief.md"]
                            },
                            {
                                "agentKey": "unrelated-sidecar",
                                "name": "Unrelated Sidecar",
                                "objective": "Create unrelated sidecar note",
                                "assignedSkills": [],
                                "servers": [],
                                "dependsOn": [],
                                "expectedOutputs": ["sidecar.txt"]
                            },
                            {
                                "agentKey": "word-writer",
                                "name": "Word Writer",
                                "objective": "Draft Word report_summary.md from researcher brief",
                                "assignedSkills": [],
                                "servers": [],
                                "dependsOn": ["researcher"],
                                "expectedOutputs": ["report_summary.md"]
                            }
                        ]
                    })
                    .to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 40, completion_tokens: 20 },
                }
            } else if sys.contains("Swarm Quality Evaluator") {
                let n = self.eval_calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    ChatResponse {
                        content: json!({
                            "approved": false,
                            "score": 52,
                            "summary": "Need saved update in researcher and report_summary",
                            "findings": ["Rework researcher artifact"],
                            "reworkTargets": [
                                { "agentKey": "researcher", "feedback": "Update research_brief.md and ensure non-empty save" }
                            ]
                        })
                        .to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage { prompt_tokens: 30, completion_tokens: 15 },
                    }
                } else {
                    ChatResponse {
                        content: json!({
                            "approved": true,
                            "score": 95,
                            "summary": "All isolated outputs verified",
                            "findings": [],
                            "reworkTargets": []
                        })
                        .to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage { prompt_tokens: 30, completion_tokens: 15 },
                    }
                }
            } else if sys.contains("Swarm Skill-Improver Agent") {
                ChatResponse {
                    content: "fallback".to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 20, completion_tokens: 10 },
                }
            } else if usr.contains("(`researcher`)") {
                let n = self.worker_a_calls.fetch_add(1, Ordering::SeqCst);
                if usr.contains("[EVALUATOR REWORK FEEDBACK") {
                    self.worker_a_rework_prompts
                        .lock()
                        .unwrap()
                        .push(usr.to_string());
                    ChatResponse {
                        content: "RESEARCHER_V2_DONE".to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage { prompt_tokens: 20, completion_tokens: 10 },
                    }
                } else if n == 0 {
                    ChatResponse {
                        content: "Writing research_brief.md".to_string(),
                        tool_calls: vec![ToolCall {
                            id: Some("w_res".to_string()),
                            name: "file__write_text".to_string(),
                            arguments: json!({
                                "path": "research_brief.md",
                                "content": "Brent: 81.73 USD/bbl\nGold: 3627.36 USD/oz\n"
                            }),
                        }],
                        usage: TokenUsage { prompt_tokens: 20, completion_tokens: 10 },
                    }
                } else {
                    ChatResponse {
                        content: format!(
                            "RESEARCH_DISTILLED_OK: oil 81.73 gold 3627.36.\n{}",
                            build_verbose_upstream_dump()
                        ),
                        tool_calls: Vec::new(),
                        usage: TokenUsage { prompt_tokens: 20, completion_tokens: 10 },
                    }
                }
            } else if usr.contains("(`unrelated-sidecar`)") {
                let n = self.worker_c_calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    ChatResponse {
                        content: "Writing sidecar".to_string(),
                        tool_calls: vec![ToolCall {
                            id: Some("w_side".to_string()),
                            name: "file__write_text".to_string(),
                            arguments: json!({
                                "path": "sidecar.txt",
                                "content": "SIDE_ONLY_DATA"
                            }),
                        }],
                        usage: TokenUsage { prompt_tokens: 10, completion_tokens: 5 },
                    }
                } else {
                    ChatResponse {
                        content: "UNRELATED_SIDECAR_LEAK_SENTINEL".to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage { prompt_tokens: 10, completion_tokens: 5 },
                    }
                }
            } else if usr.contains("(`word-writer`)") {
                self.worker_b_system_prefixes
                    .lock()
                    .unwrap()
                    .push(sys.to_string());
                self.worker_b_prompts
                    .lock()
                    .unwrap()
                    .push((sys.to_string(), usr.to_string()));
                let n = self.worker_b_calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    // Perform a tool call so we can assert messages[0] immutability across turns 0 and 1.
                    ChatResponse {
                        content: "Saving report_summary.md".to_string(),
                        tool_calls: vec![ToolCall {
                            id: Some("w_rep".to_string()),
                            name: "file__write_text".to_string(),
                            arguments: json!({
                                "path": "report_summary.md",
                                "content": "Summary report built from verified research_brief.md\n"
                            }),
                        }],
                        usage: TokenUsage { prompt_tokens: 20, completion_tokens: 10 },
                    }
                } else {
                    ChatResponse {
                        content: "Saved report_summary.md cleanly.".to_string(),
                        tool_calls: Vec::new(),
                        usage: TokenUsage { prompt_tokens: 20, completion_tokens: 10 },
                    }
                }
            } else {
                ChatResponse {
                    content: "ok".to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage { prompt_tokens: 5, completion_tokens: 5 },
                }
            };

            Box::pin(async move { Ok(resp) })
        }

        fn model_name(&self) -> &str {
            "mock-gpt-4o"
        }
    }

    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws_runtime_iso");
    fs::create_dir_all(&ws).unwrap();

    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
    let cfg = AppConfig::default();
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(5),
        40,
    ));
    let llm = Arc::new(CapturingIsolationLlm {
        eval_calls: AtomicUsize::new(0),
        worker_a_calls: AtomicUsize::new(0),
        worker_b_calls: AtomicUsize::new(0),
        worker_b_prompts: Mutex::new(Vec::new()),
        worker_a_rework_prompts: Mutex::new(Vec::new()),
        worker_b_system_prefixes: Mutex::new(Vec::new()),
        worker_c_calls: AtomicUsize::new(0),
    });

    let orch = SwarmOrchestrator::new(
        storage.clone(),
        knowledge,
        mcp,
        llm.clone(),
        paths,
        &cfg,
    );
    let run = orch
        .create_run(CreateSwarmRequest {
            prompt: "Macro analysis with isolated multi-wave handoff and rework verification"
                .to_string(),
            input_path: None,
            workspace: ws.to_string_lossy().to_string(),
            max_rework_rounds: 1,
            skill_hints: Vec::new(),
            auto_apply_skill_improvements: false,
        })
        .unwrap();
    let detail = orch.execute_run(&run.id, &[], false).await.unwrap();
    assert_eq!(detail.run.status, SwarmStatus::Completed);

    // 1. Static system prompt prefix is byte-for-byte identical across worker B turns.
    let sys_prefixes = llm.worker_b_system_prefixes.lock().unwrap();
    assert!(sys_prefixes.len() >= 2, "expected >= 2 turns for word-writer");
    assert_eq!(
        sys_prefixes[0], sys_prefixes[1],
        "worker static system prompt prefix mutated between turns!"
    );
    assert!(!sys_prefixes[0].contains("<knowledge>"));

    // 2. Worker B received distilled researcher handoff + exact verified saved_files byte count
    //    and ZERO raw dumps or unrelated-sidecar outputs.
    let brief_bytes = fs::metadata(ws.join("research_brief.md")).unwrap().len();
    let b_prompts = llm.worker_b_prompts.lock().unwrap();
    let (_b_sys, b_usr) = &b_prompts[0];
    assert!(b_usr.contains("RESEARCH_DISTILLED_OK"));
    assert!(b_usr.contains(&format!(
        "research_brief.md ({brief_bytes} bytes, verified_non_empty)"
    )));
    for leaked in [
        "RAW_SEARCH_DUMP_SENTINEL",
        "RAW_HTML_BLOB_SENTINEL",
        "RAW_JSON_BLOB_SENTINEL",
        "RAW_TRANSCRIPT_USER_LINE",
        "UNRELATED_SIDECAR_LEAK_SENTINEL",
        "sidecar.txt",
    ] {
        assert!(
            !b_usr.contains(leaked),
            "word-writer leaked `{leaked}` in runtime handoff!"
        );
    }

    // 3. Rework prompt for researcher lists verified existing research_brief.md + Rework Safety.
    let rework_prompts = llm.worker_a_rework_prompts.lock().unwrap();
    assert_eq!(rework_prompts.len(), 1);
    assert!(rework_prompts[0].contains(&format!(
        "({brief_bytes} bytes, verified_non_empty, expected)"
    )));
    assert!(rework_prompts[0].contains("NEVER overwrite valid files with stubs"));

    // 4. SwarmMessageKind::Rework metadata records verified savedFiles array.
    let rework_msg = detail
        .messages
        .iter()
        .find(|m| m.kind == SwarmMessageKind::Rework && m.to_agent == "researcher")
        .expect("expected Rework message for researcher");
    let meta = rework_msg.metadata.as_ref().expect("expected Rework metadata");
    let saved_files = meta
        .get("savedFiles")
        .and_then(|v| v.as_array())
        .expect("expected savedFiles array in Rework metadata");
    assert!(saved_files.iter().any(|item| {
        item.get("verified_non_empty").and_then(|v| v.as_bool()) == Some(true)
            && item.get("byte_size").and_then(|v| v.as_u64()) == Some(brief_bytes)
    }));
}
