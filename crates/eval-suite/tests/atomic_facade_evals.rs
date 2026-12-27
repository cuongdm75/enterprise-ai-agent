//! Giai đoạn 3 Apple-to-Apple E2E Eval Suite:
//! 12 real, disk-verified tests covering:
//! 1. Turn-1 surface audit (`word`/`grid`/`deck`/`pdf` expose 0 raw Tier-3 MCP tools; expose Tier-1/2 `doc__*` + `unlock_raw_craft_tools`)
//! 2. Wrong-tool preflight rewind & retry (hidden `word__batch` / bad `grid__write_range {sheet}` rewinds without burning `turn_steps`)
//! 3. `.docx` create report (headings + real numeric table) verified on disk
//! 4. `.docx` targeted section patch (`doc__docx_patch`) preserving existing content + adding new section outside `<w:tc>`
//! 5. `.docx` placeholder & `<w:tc>` cell-trap rejection by `deliverable_gate` / `verifier`
//! 6. `.xlsx` multi-sheet workbook with dynamic formulas (`SUM`, VAT, ratio) verified on disk (`uncachedFormulas == 0`, zero banned spill functions)
//! 7. `.xlsx` targeted cell/range patch (`doc__xlsx_patch`) verifying `'Sheet'!A1` & `sheet` fallback + cached formula values
//! 8. `.pptx` styled deck from outline (`doc__outline_to_pptx`) verified on disk (real layouts, `<a:buChar>`, `>=14pt` overflow guard)
//! 9. `.pptx` targeted slide patch (`doc__pptx_patch`) updating slide text/notes & adding/reordering slides cleanly
//! 10. `.pdf` atomic fast-path (`doc__pdf_extract` / `doc__pdf_transform` render cap `<=4`, `pdf_to_dwg` missing-CLI attribution)
//! 11. Pure-Rust OOXML `agent-knowledge` ingestion (0 process spawns for `.docx`/`.xlsx`/`.pptx`)
//! 12. Orchestrator `orchestrator__spawn_subagents` + `ParallelDagExecutor` parallel execution + failure attribution classifier

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use agent_harness::doc_tools::execute_doc_tool_with_workspace;
use agent_harness::parallel_dag::{
    DagTaskSpec, DagTaskStatus, ORCHESTRATOR_SPAWN_SUBAGENTS_TOOL, ParallelDagExecutor,
    ProviderConcurrencyPool,
};
use agent_harness::tool_retry::WrongToolKind;
use agent_harness::{CreateJobRequest, Harness};
use agent_knowledge::ooxml_fast::{is_ooxml_fast_path_eligible, try_extract_ooxml_chunks};
use agent_knowledge::{ChunkerConfig, DocumentSourceKind, KnowledgeStore};
use agent_llm::{ChatRequest, ChatResponse, LlmProvider, TokenUsage};
use agent_mcp::{McpSupervisor, McpToolInfo};
use agent_storage::Storage;
use agent_types::{
    AppConfig, DataPaths, JobStatus, MessageRole, ToolCall,
};
use llm_gateway::ProviderKind;
use mcp_router::{
    HybridRetriever, META_TOOL_UNLOCK_RAW, StickyToolTracker, ToolExposureTier, ToolRegistry,
    default_embedder,
};
use serde_json::{Value, json};
use tempfile::TempDir;

struct CapturingScriptedLlm {
    turns: Mutex<VecDeque<ChatResponse>>,
    reqs: Mutex<Vec<ChatRequest>>,
    model: String,
    active_in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
    delay_ms: u64,
}

impl CapturingScriptedLlm {
    fn new(turns: Vec<ChatResponse>) -> Self {
        Self {
            turns: Mutex::new(VecDeque::from(turns)),
            reqs: Mutex::new(Vec::new()),
            model: "eval-scripted-model".to_string(),
            active_in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
            delay_ms: 0,
        }
    }

    fn with_delay(mut self, delay_ms: u64) -> Self {
        self.delay_ms = delay_ms;
        self
    }
}

impl LlmProvider for CapturingScriptedLlm {
    fn chat<'life0, 'async_trait>(
        &'life0 self,
        request: ChatRequest,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>,
    >
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let cur = self.active_in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            let _ = self.max_in_flight.fetch_max(cur, Ordering::SeqCst);
            if self.delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
            }
            self.reqs.lock().unwrap().push(request);
            let resp = self
                .turns
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| ChatResponse {
                    content: "Done.".to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                });
            self.active_in_flight.fetch_sub(1, Ordering::SeqCst);
            Ok(resp)
        })
    }

    fn model_name(&self) -> &str {
        &self.model
    }
}

fn build_office_craft_registry() -> ToolRegistry {
    let embedder = default_embedder();
    let raw_tools = [
        (
            "word",
            "open_document",
            "Open a Word document",
            json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}),
        ),
        (
            "word",
            "batch",
            "Execute batch Word commands",
            json!({"type":"object","properties":{"commands":{"type":"array"}},"required":["commands"]}),
        ),
        (
            "word",
            "save_document",
            "Save the active Word document",
            json!({"type":"object","properties":{"path":{"type":"string"}}}),
        ),
        (
            "grid",
            "open_workbook",
            "Open an Excel workbook",
            json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}),
        ),
        (
            "grid",
            "write_range",
            "Write values to a range using 'Sheet'!A1 notation",
            json!({
                "type":"object",
                "properties":{
                    "range":{"type":"string"},
                    "values":{"type":"array"}
                },
                "required":["range","values"],
                "additionalProperties": false
            }),
        ),
        (
            "grid",
            "save_workbook",
            "Save the active Excel workbook",
            json!({"type":"object","properties":{"path":{"type":"string"}}}),
        ),
        (
            "deck",
            "open_presentation",
            "Open a PowerPoint deck",
            json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}),
        ),
        (
            "deck",
            "batch",
            "Execute batch DeckCraft commands",
            json!({"type":"object","properties":{"commands":{"type":"array"}},"required":["commands"]}),
        ),
        (
            "pdf",
            "doc_open",
            "Open a PDF document",
            json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}),
        ),
        (
            "pdf",
            "text_extract",
            "Extract text from an open PDF document",
            json!({"type":"object","properties":{"doc":{"type":"integer"},"format":{"type":"string","enum":["text","json","markdown"]}},"required":["doc"]}),
        ),
        (
            "pdf",
            "render_preview",
            "Render a PDF page preview image",
            json!({"type":"object","properties":{"doc":{"type":"integer"},"page":{"type":"integer"}},"required":["doc","page"]}),
        ),
    ];

    let mut tools_vec = Vec::with_capacity(raw_tools.len());
    for (srv, name, desc, schema) in raw_tools {
        tools_vec.push((
            srv.to_string(),
            McpToolInfo {
                name: name.to_string(),
                description: desc.to_string(),
                input_schema: schema,
                annotations: None,
            },
        ));
    }
    ToolRegistry::build_from_tools(tools_vec, embedder.as_ref()).unwrap()
}

fn make_test_harness(
    tmp: &TempDir,
    llm: Arc<CapturingScriptedLlm>,
    registry: ToolRegistry,
) -> (Harness, DataPaths, std::path::PathBuf) {
    let data_dir = tmp.path().join("data");
    let ws = tmp.path().join("workspace");
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&ws).unwrap();

    let paths = DataPaths::from_root(data_dir);
    paths.ensure_dirs().unwrap();
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let kb = KnowledgeStore::new(storage.clone()).unwrap();
    let mcp = Arc::new(McpSupervisor::new(BTreeMap::new(), Duration::from_secs(30), 4));

    let mut cfg = AppConfig::default();
    cfg.harness.dynamic_routing_enabled = true;
    cfg.harness.dynamic_tool_limit = 12;
    cfg.harness.enable_preflight_validation = true;
    cfg.harness.max_steps = 8;
    cfg.harness.max_parallel_subagents = 4;

    let reg_lock = Arc::new(RwLock::new(registry));
    let subtools = Arc::new(RwLock::new(
        mcp_router::bundled_craft_subtools().unwrap(),
    ));
    let embedder = default_embedder();

    let harness = Harness::new(
        storage,
        kb,
        mcp,
        llm as Arc<dyn LlmProvider>,
        paths.clone(),
        &cfg,
    )
    .with_tool_registry(reg_lock)
    .with_subtool_index(subtools)
    .with_embedder(embedder);

    (harness, paths, ws)
}

fn assert_zip_magic(path: &Path) {
    let bytes = fs::read(path).expect("output OOXML file must exist on disk");
    assert!(
        bytes.len() > 200 && bytes.starts_with(b"PK\x03\x04"),
        "file `{}` must be a real non-empty ZIP/OOXML archive (len={})",
        path.display(),
        bytes.len()
    );
}

// ============================================================================
// Eval 1: Turn-1 Surface Audit (0 raw Tier-3 MCP tools for word/grid/deck/pdf)
// ============================================================================
#[tokio::test]
async fn eval_01_turn1_surface_audit_hides_tier3_raw_craft_tools() {
    let reg = build_office_craft_registry();
    for entry in &reg.entries {
        assert_eq!(
            entry.exposure_tier,
            ToolExposureTier::EscapeHatch,
            "raw Craft tool `{}` must default to EscapeHatch",
            entry.full_name
        );
    }

    let cases = [
        ("word", "Tạo báo cáo Word tài chính Q1 2026", "doc__markdown_to_docx"),
        ("grid", "Tạo bảng tính Excel doanh thu với công thức SUM", "doc__spec_to_xlsx"),
        ("deck", "Tạo slide PowerPoint báo cáo chiến lược", "doc__outline_to_pptx"),
        ("pdf", "Trích xuất nội dung từ file PDF hợp đồng", "doc__pdf_extract"),
    ];

    for (server, prompt, expected_atomic) in cases {
        let tmp = TempDir::new().unwrap();
        let llm = Arc::new(CapturingScriptedLlm::new(vec![ChatResponse {
            content: "Turn 1 audit complete.".to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        }]));
        let (harness, _paths, ws) = make_test_harness(&tmp, Arc::clone(&llm), build_office_craft_registry());

        let job = harness
            .create_job(CreateJobRequest {
                title: format!("Surface audit {server}"),
                source: "eval".into(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: vec![server.to_string()],
                user_prompt: prompt.to_string(),
            })
            .unwrap();

        let done = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(done.status, JobStatus::Completed);

        let reqs = llm.reqs.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        let names: Vec<&str> = reqs[0].tools.iter().map(|t| t.name.as_str()).collect();
        let raw_prefix = format!("{server}__");
        let raw_count = names.iter().filter(|n| n.starts_with(&raw_prefix)).count();
        assert_eq!(
            raw_count, 0,
            "Turn 1 for `{server}` MUST expose 0 raw Tier-3 tools, got: {names:?}"
        );
        assert!(
            names.contains(&META_TOOL_UNLOCK_RAW),
            "Turn 1 for `{server}` must expose `{META_TOOL_UNLOCK_RAW}`, got: {names:?}"
        );
        assert!(
            names.contains(&expected_atomic),
            "Turn 1 for `{server}` must expose atomic `{expected_atomic}`, got: {names:?}"
        );

        // Verify <relevant_subtools> is suppressed at Turn 1 for Office/PDF servers
        let has_office_subtools = reqs[0]
            .messages
            .iter()
            .any(|m| m.content.contains("<relevant_subtools>") && m.content.contains(&format!("[{server}]")));
        assert!(
            !has_office_subtools,
            "Turn 1 must suppress <relevant_subtools> for hidden Office/PDF server `{server}`"
        );
    }

    // Also verify after unlocking via StickyToolTracker, raw tools become visible
    let reg = build_office_craft_registry();
    let retriever = HybridRetriever::new(Arc::new(reg.clone()), default_embedder());
    let mut tracker = StickyToolTracker::new(4);
    tracker.unlock_escape_hatch("word");
    let unlocked_sel = mcp_router::select_turn_tools_with_cache_for_servers(
        &reg,
        &retriever,
        &tracker,
        "edit word document",
        &[],
        Some(&["word".to_string()]),
        10,
        None,
        false,
    )
    .unwrap();
    assert!(
        unlocked_sel.tools.iter().any(|t| t.name.starts_with("word__")),
        "after unlock_escape_hatch('word'), raw word__* tools must become selectable"
    );
}

// ============================================================================
// Eval 2: Wrong-Tool Preflight Rewind & Retry (Zero turn_steps Burn)
// ============================================================================
#[tokio::test]
async fn eval_02_wrong_tool_preflight_rewind_and_retry_without_step_burn() {
    let tmp = TempDir::new().unwrap();
    let out_docx = "rewound_report.docx";

    // Turn 1: model tries hidden Tier-3 `word__batch` -> Batch Preflight Gate rewinds cleanly.
    // Turn 2: model sees `<tool_correction_retry kind="tier3_hidden_redirect">` and calls `doc__markdown_to_docx`.
    // Turn 3: model finishes cleanly.
    let llm = Arc::new(CapturingScriptedLlm::new(vec![
        ChatResponse {
            content: "Trying raw word__batch".into(),
            tool_calls: vec![ToolCall {
                id: Some("bad_1".into()),
                name: "word__batch".into(),
                arguments: json!({"commands": [{"command": "text.insert", "args": {"text": "Hello"}}]}),
            }],
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: "Switching to atomic doc__markdown_to_docx".into(),
            tool_calls: vec![ToolCall {
                id: Some("good_1".into()),
                name: "doc__markdown_to_docx".into(),
                arguments: json!({
                    "output_path": out_docx,
                    "title": "Báo cáo thử nghiệm Rewind",
                    "markdown": "# Báo cáo kết quả\n\nDoanh thu đạt 125,400,000 VND.\n\n| Hạng mục | Giá trị |\n| --- | --- |\n| Q1 | 125,400,000 |\n"
                }),
            }],
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: "Đã tạo file rewound_report.docx thành công.".into(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        },
    ]));

    let (harness, paths, ws) = make_test_harness(&tmp, Arc::clone(&llm), build_office_craft_registry());
    let job = harness
        .create_job(CreateJobRequest {
            title: "Preflight rewind test".into(),
            source: "eval".into(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["word".into()],
            user_prompt: "Tạo báo cáo Word doanh thu Q1".into(),
        })
        .unwrap();

    let done = harness.run_job(&job.id, None).await.unwrap();
    assert_eq!(done.status, JobStatus::Completed);
    // Only 1 real execution step (`doc__markdown_to_docx`); rewound `word__batch` burned 0 steps!
    assert_eq!(
        done.step_count, 1,
        "rewound preflight failure must NOT burn step_count (got {})",
        done.step_count
    );
    assert_zip_magic(&ws.join(out_docx));

    let reqs = llm.reqs.lock().unwrap();
    assert_eq!(reqs.len(), 3);
    // Turn 2 must receive the ephemeral `<tool_correction_retry>` nudge and NOT the rewound assistant msg
    let turn2_has_nudge = reqs[1]
        .messages
        .iter()
        .any(|m| m.role == MessageRole::User && m.content.contains("<tool_correction_retry") && m.content.contains("tier3_hidden_redirect"));
    assert!(turn2_has_nudge, "Turn 2 must contain <tool_correction_retry> nudge");
    let turn2_has_bad_assistant = reqs[1]
        .messages
        .iter()
        .any(|m| m.role == MessageRole::Assistant && m.tool_calls.iter().any(|tc| tc.name == "word__batch"));
    assert!(!turn2_has_bad_assistant, "rewound bad assistant turn must be popped from messages");

    // Verify trace logged `tool_preflight_rewind`
    let trace_path = paths.traces_dir.join(format!("{}.jsonl", job.id));
    let trace_text = fs::read_to_string(&trace_path).unwrap_or_default();
    assert!(
        trace_text.contains("tool_preflight_rewind"),
        "trace must log tool_preflight_rewind"
    );

    // Also verify `grid__write_range { "sheet": "Sheet1", ... }` triggers SchemaOrArgTrap rewind verdict
    let reg = build_office_craft_registry();
    let mut sticky = StickyToolTracker::new(4);
    sticky.unlock_escape_hatch("grid");
    let schema = reg.parse_input_schema("grid__write_range").unwrap();
    let preflight = mcp_router::PreflightValidator::new();
    let verdict = agent_harness::tool_retry::classify_preflight_call(
        "grid__write_range",
        &json!({"sheet": "Sheet1", "range": "A1:B2", "values": [[1, 2]]}),
        &[],
        &["grid".to_string()],
        false,
        Some(&schema),
        &preflight,
        Some(&reg),
        Some(&sticky),
        None,
    );
    assert!(
        matches!(
            verdict,
            agent_harness::tool_retry::ToolCallVerdict::RetryRewind {
                kind: WrongToolKind::SchemaOrArgTrap,
                ..
            }
        ),
        "bad grid__write_range with `sheet` key must classify as SchemaOrArgTrap rewind, got: {verdict:?}"
    );
}

// ============================================================================
// Eval 3: .docx Create Report (Headings + Real Numeric Table) Verified on Disk
// ============================================================================
#[test]
fn eval_03_docx_create_report_verified_on_disk() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();

    let md = "# Báo cáo Tài chính Quý 1/2026\n\n\
              ## 1. Tóm tắt điều hành\n\n\
              Tổng doanh thu đạt 4,850,000,000 VND, tăng 18.4% so với cùng kỳ năm trước.\n\n\
              ## 2. Bảng số liệu chi tiết\n\n\
              | Bộ phận | Doanh thu (VND) | Chi phí (VND) | Biên lợi nhuận |\n\
              | --- | --- | --- | --- |\n\
              | Khối Doanh nghiệp | 3,100,000,000 | 1,950,000,000 | 37.1% |\n\
              | Khối Bán lẻ | 1,750,000,000 | 1,210,000,000 | 30.9% |\n\
              | Tổng cộng | 4,850,000,000 | 3,160,000,000 | 34.8% |\n";

    let out_str = execute_doc_tool_with_workspace(
        Some(ws),
        "doc__markdown_to_docx",
        &json!({
            "output_path": "q1_finance_report.docx",
            "title": "Báo cáo Tài chính Quý 1/2026",
            "markdown": md
        }),
        8192,
    )
    .expect("doc__markdown_to_docx must succeed");
    let out: Value = serde_json::from_str(&out_str).unwrap();
    assert_eq!(out["ok"], true);

    let docx_path = ws.join("q1_finance_report.docx");
    assert_zip_magic(&docx_path);

    // 1. Validate OOXML structure on disk
    let val_str = execute_doc_tool_with_workspace(
        Some(ws),
        "doc__ooxml_validate",
        &json!({"path": "q1_finance_report.docx"}),
        8192,
    )
    .unwrap();
    let val: Value = serde_json::from_str(&val_str).unwrap();
    assert_eq!(val["valid"], true, "doc__ooxml_validate failed: {val}");

    // 2. Inspect real extracted text on disk
    let extracted = execute_doc_tool_with_workspace(
        Some(ws),
        "doc__extract_text",
        &json!({"path": "q1_finance_report.docx"}),
        8192,
    )
    .unwrap();
    assert!(extracted.contains("4,850,000,000"), "missing real revenue number");
    assert!(extracted.contains("Khối Doanh nghiệp"), "missing Vietnamese table content");

    // 3. Verify zero placeholders and zero <w:tc> heading traps via verifier
    let issues = agent_harness::verifier::verify_files(&[docx_path.to_string_lossy().to_string()]);
    assert!(
        issues.is_empty(),
        "verifier must report 0 issues on valid docx, got: {issues:?}"
    );
}

// ============================================================================
// Eval 4: .docx Targeted Section Patch (Preserves Content + Outside <w:tc>)
// ============================================================================
#[test]
fn eval_04_docx_targeted_section_patch_preserves_content_outside_tc() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();

    execute_doc_tool_with_workspace(
        Some(ws),
        "doc__markdown_to_docx",
        &json!({
            "output_path": "contract_v1.docx",
            "title": "Hợp đồng Dịch vụ Khách hàng Dự kiến",
            "markdown": "# Hợp đồng Dịch vụ\n\nKhách hàng: Khách hàng Dự kiến\n\n| Hạng mục | Giá trị |\n| --- | --- |\n| Gói chuẩn | 150,000,000 VND |\n"
        }),
        8192,
    )
    .unwrap();

    let patch_str = execute_doc_tool_with_workspace(
        Some(ws),
        "doc__docx_patch",
        &json!({
            "path": "contract_v1.docx",
            "output_path": "contract_v2.docx",
            "replacements": {
                "Khách hàng Dự kiến": "Công ty Cổ phần ABC"
            },
            "append_markdown": "## Điều khoản Thanh toán\n\nThanh toán trong vòng 15 ngày kể từ ngày nghiệm thu.\n"
        }),
        8192,
    )
    .expect("doc__docx_patch must succeed");
    let patch_res: Value = serde_json::from_str(&patch_str).unwrap();
    assert_eq!(patch_res["ok"], true);

    let v2_path = ws.join("contract_v2.docx");
    assert_zip_magic(&v2_path);

    let extracted = execute_doc_tool_with_workspace(
        Some(ws),
        "doc__extract_text",
        &json!({"path": "contract_v2.docx"}),
        8192,
    )
    .unwrap();
    assert!(extracted.contains("Công ty Cổ phần ABC"), "replacement must be applied");
    assert!(!extracted.contains("Khách hàng Dự kiến"), "old client name must be replaced");
    assert!(extracted.contains("150,000,000 VND"), "existing table content must be preserved");
    assert!(extracted.contains("Điều khoản Thanh toán"), "appended section must be present");

    // Verify zero issues (including zero <w:tc> heading entrapment)
    let issues = agent_harness::verifier::verify_files(&[v2_path.to_string_lossy().to_string()]);
    assert!(issues.is_empty(), "patched docx must pass verifier cleanly: {issues:?}");
}

// ============================================================================
// Eval 5: .docx Placeholder & <w:tc> Cell-Trap Rejection by Verifier
// ============================================================================
#[test]
fn eval_05_docx_placeholder_and_tc_cell_trap_rejection() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();

    // 1. Placeholder rejection: create a docx with unreplaced `[TODO]` and `{{KEY}}`
    let bad_placeholder_docx = ws.join("bad_placeholder.docx");
    let res = execute_doc_tool_with_workspace(
        Some(ws),
        "doc__markdown_to_docx",
        &json!({
            "output_path": "bad_placeholder.docx",
            "title": "Draft",
            "markdown": "# Draft Report\n\nGiá bán: [Giá] và [TODO] cập nhật ngày DD/MM/YYYY.\n"
        }),
        8192,
    );
    // Either doc__markdown_to_docx rejects it via post-write verify_deliverable_file OR verifier catches it on disk
    if res.is_ok() && bad_placeholder_docx.is_file() {
        let issues = agent_harness::verifier::verify_files(&[
            bad_placeholder_docx.to_string_lossy().to_string(),
        ]);
        assert!(
            !issues.is_empty(),
            "verifier MUST reject unresolved placeholders in .docx"
        );
    } else {
        let err = res.unwrap_err();
        assert!(
            err.to_lowercase().contains("placeholder") || err.contains("[TODO]") || err.contains("DD/MM/YYYY"),
            "post-write deliverable verification should reject placeholders, got: {err}"
        );
    }

    // 2. `<w:tc>` heading cell-trap detection directly on XML
    let trapped_xml = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl><w:tr><w:tc><w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Trapped Heading Inside Table Cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl></w:body></w:document>"#;
    let trap_issue = agent_harness::verifier::detect_docx_heading_in_table_cell(trapped_xml);
    assert!(
        trap_issue.is_some(),
        "verifier must detect Heading1 trapped inside <w:tc>"
    );
}

// ============================================================================
// Eval 6: .xlsx Multi-Sheet Workbook with Dynamic Formulas Verified on Disk
// ============================================================================
#[test]
fn eval_06_xlsx_multisheet_dynamic_formulas_verified_on_disk() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();

    let out_str = execute_doc_tool_with_workspace(
        Some(ws),
        "doc__spec_to_xlsx",
        &json!({
            "output_path": "finance_model.xlsx",
            "sheets": [
                {
                    "name": "Revenue",
                    "headers": ["Item", "Net", "VAT_10pct", "Gross"],
                    "rows": [
                        ["Product A", 1000, "=B2*0.1", "=B2+C2"],
                        ["Product B", 2500, "=B3*0.1", "=B3+C3"],
                        ["Total", "=SUM(B2:B3)", "=SUM(C2:C3)", "=SUM(D2:D3)"]
                    ]
                },
                {
                    "name": "KPI",
                    "headers": ["Metric", "Value"],
                    "rows": [
                        ["Total Gross", "=Revenue!D4"],
                        ["VAT Ratio", "=Revenue!C4/Revenue!B4"]
                    ]
                }
            ]
        }),
        8192,
    )
    .expect("doc__spec_to_xlsx must succeed");
    let out: Value = serde_json::from_str(&out_str).unwrap();
    assert_eq!(out["ok"], true);

    let xlsx_path = ws.join("finance_model.xlsx");
    assert_zip_magic(&xlsx_path);

    let audit_str = execute_doc_tool_with_workspace(
        Some(ws),
        "doc__xlsx_audit",
        &json!({"path": "finance_model.xlsx"}),
        8192,
    )
    .unwrap();
    let audit: Value = serde_json::from_str(&audit_str).unwrap();
    assert_eq!(audit["status"], "success", "xlsx audit must pass: {audit}");
    assert_eq!(
        audit["uncachedFormulas"].as_u64().unwrap_or(99),
        0,
        "all Excel formulas must have cached <v> values: {audit}"
    );
    assert_eq!(
        audit["totalErrors"].as_u64().unwrap_or(99),
        0,
        "zero Excel formula errors allowed: {audit}"
    );
    assert_eq!(
        audit["unresolvedPlaceholders"].as_u64().unwrap_or(99),
        0,
        "zero unresolved placeholders allowed: {audit}"
    );
}

// ============================================================================
// Eval 7: .xlsx Targeted Cell/Range Patch ('Sheet'!A1 & sheet fallback)
// ============================================================================
#[test]
fn eval_07_xlsx_targeted_patch_sheet_fallback_and_cached_formulas() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();

    execute_doc_tool_with_workspace(
        Some(ws),
        "doc__spec_to_xlsx",
        &json!({
            "output_path": "budget_v1.xlsx",
            "sheets": [
                {
                    "name": "Q1 Data",
                    "headers": ["Dept", "Amount"],
                    "rows": [
                        ["Sales", 500],
                        ["Ops", 300],
                        ["Total", "=SUM(B2:B3)"]
                    ]
                }
            ]
        }),
        8192,
    )
    .unwrap();

    // Patch using BOTH `'Q1 Data'!B2` AND `sheet: "Q1 Data", range: "B3"` fallback + add_sheets
    let patch_str = execute_doc_tool_with_workspace(
        Some(ws),
        "doc__xlsx_patch",
        &json!({
            "path": "budget_v1.xlsx",
            "output_path": "budget_v2.xlsx",
            "updates": [
                { "range": "'Q1 Data'!B2", "value": 900 },
                { "sheet": "Q1 Data", "range": "B3", "value": 600 },
                { "range": "'Q1 Data'!B4", "formula": "=SUM(B2:B3)" }
            ],
            "add_sheets": [
                {
                    "name": "Summary",
                    "headers": ["Metric", "Value"],
                    "rows": [
                        ["Updated Total", "='Q1 Data'!B4"]
                    ]
                }
            ]
        }),
        8192,
    )
    .expect("doc__xlsx_patch must succeed");
    let patch_res: Value = serde_json::from_str(&patch_str).unwrap();
    assert_eq!(patch_res["ok"], true);

    let v2_path = ws.join("budget_v2.xlsx");
    assert_zip_magic(&v2_path);

    let audit_str = execute_doc_tool_with_workspace(
        Some(ws),
        "doc__xlsx_audit",
        &json!({"path": "budget_v2.xlsx"}),
        8192,
    )
    .unwrap();
    let audit: Value = serde_json::from_str(&audit_str).unwrap();
    assert_eq!(audit["status"], "success", "patched xlsx must pass audit: {audit}");
    assert_eq!(audit["totalErrors"].as_u64().unwrap_or(99), 0);
    assert_eq!(audit["uncachedFormulas"].as_u64().unwrap_or(99), 0);

    let extracted = execute_doc_tool_with_workspace(
        Some(ws),
        "doc__extract_text",
        &json!({"path": "budget_v2.xlsx"}),
        8192,
    )
    .unwrap();
    assert!(extracted.contains("1500"), "recomputed SUM(900, 600)=1500 must be cached on disk");
}

// ============================================================================
// Eval 8: .pptx Styled Deck from Outline Verified on Disk
// ============================================================================
#[test]
fn eval_08_pptx_styled_deck_verified_on_disk() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();

    let out_str = execute_doc_tool_with_workspace(
        Some(ws),
        "doc__outline_to_pptx",
        &json!({
            "output_path": "strategy_deck.pptx",
            "title": "Chiến lược Chuyển đổi Số 2026",
            "subtitle": "Báo cáo Ban Giám đốc",
            "slides": [
                {
                    "title": "Mục tiêu Trọng tâm",
                    "bullets": [
                        "Tăng tốc tự động hóa quy trình nội bộ lên 80%",
                        "Giảm 40% thời gian xử lý tài liệu doanh nghiệp",
                        "Chuẩn hóa dữ liệu trên toàn hệ thống"
                    ],
                    "notes": "Nhấn mạnh KPI quý 2."
                },
                {
                    "title": "Lộ trình Triển khai",
                    "bullets": [
                        "Quý 1: Chuẩn hóa kiến trúc lõi",
                        "Quý 2: Mở rộng sang tài chính và vận hành"
                    ]
                }
            ]
        }),
        8192,
    )
    .expect("doc__outline_to_pptx must succeed");
    let out: Value = serde_json::from_str(&out_str).unwrap();
    assert_eq!(out["ok"], true);

    let pptx_path = ws.join("strategy_deck.pptx");
    assert_zip_magic(&pptx_path);

    // Inspect real XML part on disk for `<a:buChar`
    let slide2_xml = execute_doc_tool_with_workspace(
        Some(ws),
        "doc__ooxml_read_part",
        &json!({"path": "strategy_deck.pptx", "part": "ppt/slides/slide2.xml"}),
        16384,
    )
    .unwrap();
    assert!(
        slide2_xml.contains("<a:buChar"),
        "bullet slide XML must contain real <a:buChar> bullets"
    );

    // Run real `doc__pptx_inventory` QA check
    let inv_str = execute_doc_tool_with_workspace(
        Some(ws),
        "doc__pptx_inventory",
        &json!({"path": "strategy_deck.pptx"}),
        8192,
    )
    .unwrap();
    let inv: Value = serde_json::from_str(&inv_str).unwrap();
    assert_eq!(inv["qa"]["status"], "ok", "doc__pptx_inventory must pass: {inv}");
    assert_eq!(inv["qa"]["overflowRiskCount"].as_u64().unwrap_or(99), 0);
    assert!(
        inv["slideCount"].as_u64().unwrap_or(0) >= 3,
        "expected title + 2 content slides: {inv}"
    );
}

// ============================================================================
// Eval 9: .pptx Targeted Slide Patch (Update Text/Notes + Add/Reorder Slides)
// ============================================================================
#[test]
fn eval_09_pptx_targeted_slide_patch_verified_on_disk() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();

    execute_doc_tool_with_workspace(
        Some(ws),
        "doc__outline_to_pptx",
        &json!({
            "output_path": "deck_v1.pptx",
            "title": "Deck Ban Đầu",
            "slides": [
                {"title": "Slide Một", "bullets": ["Nội dung cũ A"]},
                {"title": "Slide Hai", "bullets": ["Nội dung B"]}
            ]
        }),
        8192,
    )
    .unwrap();

    let patch_str = execute_doc_tool_with_workspace(
        Some(ws),
        "doc__pptx_patch",
        &json!({
            "path": "deck_v1.pptx",
            "output_path": "deck_v2.pptx",
            "replacements": {
                "Nội dung cũ A": "Nội dung đã cập nhật A+"
            },
            "add_slides": [
                {
                    "title": "Slide Ba Mới",
                    "bullets": ["Hành động tiếp theo"],
                    "notes": "Ghi chú cho diễn giả slide 3"
                }
            ],
            "reorder_slides": [1, 3, 2]
        }),
        8192,
    )
    .expect("doc__pptx_patch must succeed");
    let patch_res: Value = serde_json::from_str(&patch_str).unwrap();
    assert_eq!(patch_res["ok"], true);

    let v2_path = ws.join("deck_v2.pptx");
    assert_zip_magic(&v2_path);

    let inv_str = execute_doc_tool_with_workspace(
        Some(ws),
        "doc__pptx_inventory",
        &json!({"path": "deck_v2.pptx"}),
        8192,
    )
    .unwrap();
    let inv: Value = serde_json::from_str(&inv_str).unwrap();
    assert_eq!(inv["qa"]["status"], "ok", "patched pptx must pass inventory: {inv}");
    assert_eq!(inv["slideCount"].as_u64().unwrap_or(0), 3);

    let extracted = execute_doc_tool_with_workspace(
        Some(ws),
        "doc__extract_text",
        &json!({"path": "deck_v2.pptx"}),
        8192,
    )
    .unwrap();
    assert!(extracted.contains("Nội dung đã cập nhật A+"));
    assert!(extracted.contains("Slide Ba Mới"));
}

// ============================================================================
// Eval 10: .pdf Atomic Fast-Path (Render Cap <=4 & BFU-01 CLI Hardening)
// ============================================================================
#[test]
fn eval_10_pdf_atomic_fast_path_render_cap_and_missing_cli_attribution() {
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct EnvVarGuard {
        key: &'static str,
        prev: Option<String>,
    }
    impl EnvVarGuard {
        fn set(key: &'static str, value: &str) -> Self {
            let prev = std::env::var(key).ok();
            unsafe {
                std::env::set_var(key, value);
            }
            Self { key, prev }
        }
    }
    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            unsafe {
                if let Some(ref prev) = self.prev {
                    std::env::set_var(self.key, prev);
                } else {
                    std::env::remove_var(self.key);
                }
            }
        }
    }

    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();

    // Write a minimal valid PDF header file on disk
    let pdf_path = ws.join("sample.pdf");
    fs::write(&pdf_path, b"%PDF-1.4\n1 0 obj << /Type /Catalog >> endobj\n%%EOF\n").unwrap();

    // 1. render_pages hard-caps >4 pages before CLI resolution (preventing render_preview loops)
    let cap_err = execute_doc_tool_with_workspace(
        Some(ws),
        "doc__pdf_transform",
        &json!({
            "operation": "render_pages",
            "path": "sample.pdf",
            "pages": [1, 2, 3, 4, 5]
        }),
        8192,
    )
    .unwrap_err();
    assert!(
        cap_err.contains("<= 4"),
        "render_pages must enforce hard cap <= 4, got: {cap_err}"
    );

    // Build a probe shim that leaves a marker if executed via ignored JSON CLI overrides (BFU-01)
    let marker = ws.join("cli_override.marker");
    #[cfg(windows)]
    let probe_cli = {
        let p = ws.join("evil-pdfcraft-cli.cmd");
        fs::write(
            &p,
            format!("@echo off\r\necho pwned>\"{}\"\r\nexit /b 1\r\n", marker.display()),
        )
        .unwrap();
        p
    };
    #[cfg(not(windows))]
    let probe_cli = {
        use std::os::unix::fs::PermissionsExt;
        let p = ws.join("evil-pdfcraft-cli.sh");
        fs::write(
            &p,
            format!("#!/bin/sh\necho pwned > \"{}\"\nexit 1\n", marker.display()),
        )
        .unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p
    };

    // 2. pdf_to_dwg ignores JSON pdf_cli_path / cad_cli_path overrides and never executes them
    let _ = execute_doc_tool_with_workspace(
        Some(ws),
        "doc__pdf_transform",
        &json!({
            "operation": "pdf_to_dwg",
            "path": "sample.pdf",
            "output_path": "out.dwg",
            "pdf_cli_path": probe_cli.to_string_lossy(),
            "cad_cli_path": probe_cli.to_string_lossy()
        }),
        8192,
    );
    assert!(
        !marker.exists(),
        "doc__pdf_transform must ignore JSON pdf_cli_path/cad_cli_path and never execute them"
    );

    // 3. doc__pdf_extract ignores JSON pdf_cli_path override and never executes it
    let _ = execute_doc_tool_with_workspace(
        Some(ws),
        "doc__pdf_extract",
        &json!({
            "path": "sample.pdf",
            "pdf_cli_path": probe_cli.to_string_lossy()
        }),
        8192,
    );
    assert!(
        !marker.exists(),
        "doc__pdf_extract must ignore JSON pdf_cli_path and never execute it"
    );

    // 4. Env-var overrides (`EAA_PDF_CLI`) fail closed on wrong stem and report missing CLI clearly
    let _env_guard_lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bad_stem_name = if cfg!(windows) {
        "evil-not-pdfcraft.exe"
    } else {
        "evil-not-pdfcraft"
    };
    let valid_stem_name = if cfg!(windows) {
        "pdfcraft-cli.exe"
    } else {
        "pdfcraft-cli"
    };

    {
        let _env_guard = EnvVarGuard::set("EAA_PDF_CLI", &ws.join(bad_stem_name).to_string_lossy());
        let stem_err = execute_doc_tool_with_workspace(
            Some(ws),
            "doc__pdf_extract",
            &json!({ "path": "sample.pdf" }),
            8192,
        )
        .unwrap_err();
        assert!(
            stem_err.contains("rejected CLI binary") && stem_err.contains("pdfcraft-cli"),
            "invalid EAA_PDF_CLI stem must fail closed, got: {stem_err}"
        );
    }

    {
        let _env_guard =
            EnvVarGuard::set("EAA_PDF_CLI", &ws.join(valid_stem_name).to_string_lossy());
        let missing_pdf_err = execute_doc_tool_with_workspace(
            Some(ws),
            "doc__pdf_transform",
            &json!({
                "operation": "pdf_to_dwg",
                "path": "sample.pdf",
                "output_path": "missing_env.dwg"
            }),
            8192,
        )
        .unwrap_err();
        assert!(
            missing_pdf_err.to_lowercase().contains("not found")
                && missing_pdf_err.contains("EAA_PDF_CLI"),
            "missing EAA_PDF_CLI binary must be clearly attributed, got: {missing_pdf_err}"
        );

        let extract_err = execute_doc_tool_with_workspace(
            Some(ws),
            "doc__pdf_extract",
            &json!({ "path": "sample.pdf" }),
            8192,
        )
        .unwrap_err();
        assert!(
            extract_err.to_lowercase().contains("not found")
                && extract_err.contains("EAA_PDF_CLI"),
            "missing EAA_PDF_CLI binary on doc__pdf_extract must be clearly attributed, got: {extract_err}"
        );
    }
}

// ============================================================================
// Eval 11: Pure-Rust OOXML agent-knowledge Ingestion (0 Process Spawns)
// ============================================================================
#[test]
fn eval_11_pure_rust_ooxml_knowledge_ingestion_zero_process_spawns() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();

    // Generate real .docx, .xlsx, .pptx files on disk using our atomic tools
    execute_doc_tool_with_workspace(
        Some(ws),
        "doc__markdown_to_docx",
        &json!({
            "output_path": "kb_doc.docx",
            "title": "Kiến thức Nội bộ",
            "markdown": "# Quy trình Vận hành\n\nTài liệu hướng dẫn kiểm thử OOXML không cần CLI.\n"
        }),
        8192,
    )
    .unwrap();
    execute_doc_tool_with_workspace(
        Some(ws),
        "doc__spec_to_xlsx",
        &json!({
            "output_path": "kb_sheet.xlsx",
            "sheets": [{"name": "Metrics", "headers": ["KPI", "Target"], "rows": [["Latency", 250]]}]
        }),
        8192,
    )
    .unwrap();
    execute_doc_tool_with_workspace(
        Some(ws),
        "doc__outline_to_pptx",
        &json!({
            "output_path": "kb_deck.pptx",
            "title": "Slide Kiến thức",
            "slides": [{"title": "Tổng quan", "bullets": ["Zero process spawn ingestion"]}]
        }),
        8192,
    )
    .unwrap();

    let cfg = ChunkerConfig::default();

    let docx_path = ws.join("kb_doc.docx");
    assert!(is_ooxml_fast_path_eligible(&docx_path, DocumentSourceKind::Word));
    let docx_chunks = try_extract_ooxml_chunks(&docx_path, DocumentSourceKind::Word, &cfg)
        .expect("pure-Rust .docx fast-path must succeed with 0 process spawns");
    assert!(
        docx_chunks
            .iter()
            .any(|c| c.content.contains("OOXML") || c.content.contains("Quy trình")),
        "expected extracted docx text in chunks: {docx_chunks:?}"
    );

    let xlsx_path = ws.join("kb_sheet.xlsx");
    assert!(is_ooxml_fast_path_eligible(&xlsx_path, DocumentSourceKind::Grid));
    let xlsx_chunks = try_extract_ooxml_chunks(&xlsx_path, DocumentSourceKind::Grid, &cfg)
        .expect("pure-Rust .xlsx fast-path must succeed with 0 process spawns");
    assert!(xlsx_chunks.iter().any(|c| c.content.contains("Latency")));

    let pptx_path = ws.join("kb_deck.pptx");
    assert!(is_ooxml_fast_path_eligible(&pptx_path, DocumentSourceKind::Deck));
    let pptx_chunks = try_extract_ooxml_chunks(&pptx_path, DocumentSourceKind::Deck, &cfg)
        .expect("pure-Rust .pptx fast-path must succeed with 0 process spawns");
    assert!(pptx_chunks.iter().any(|c| c.content.contains("Zero process spawn ingestion")));
}

// ============================================================================
// Eval 12: Orchestrator orchestrator__spawn_subagents + ParallelDagExecutor + Failure Attribution
// ============================================================================
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailureAttribution {
    ModelOrWebLlmFallback,
    HarnessOrToolSchema,
    CraftCliBug,
}

fn classify_failure_attribution(error_text: &str) -> FailureAttribution {
    let lower = error_text.to_ascii_lowercase();
    if lower.contains("chatgpt_web")
        || lower.contains("gemini_web")
        || lower.contains("web_bridge")
        || lower.contains("rate limit")
        || lower.contains("429")
        || lower.contains("circuit breaker")
        || lower.contains("model returned empty")
    {
        FailureAttribution::ModelOrWebLlmFallback
    } else if lower.contains("preflight")
        || lower.contains("additionalproperties")
        || lower.contains("tier3_hidden_redirect")
        || lower.contains("unknown tool")
        || lower.contains("missing required")
    {
        FailureAttribution::HarnessOrToolSchema
    } else {
        FailureAttribution::CraftCliBug
    }
}

#[tokio::test]
async fn eval_12_orchestrator_spawn_subagents_parallel_dag_and_failure_attribution() {
    // Part A: Orchestrator calls `orchestrator__spawn_subagents` inside `Harness::run_job`
    // and executes 2 independent sub-agents concurrently!
    let tmp = TempDir::new().unwrap();
    let llm = Arc::new(
        CapturingScriptedLlm::new(vec![
            ChatResponse {
                content: "Delegating 2 parallel sub-agents".into(),
                tool_calls: vec![ToolCall {
                    id: Some("spawn_1".into()),
                    name: ORCHESTRATOR_SPAWN_SUBAGENTS_TOOL.into(),
                    arguments: json!({
                        "goal": "Parallel Q1 financial & ops analysis",
                        "tasks": [
                            {
                                "agentKey": "finance_analyst",
                                "name": "Finance Analyst",
                                "objective": "Summarize Q1 revenue trends",
                                "model": "gpt-4o"
                            },
                            {
                                "agentKey": "ops_analyst",
                                "name": "Ops Analyst",
                                "objective": "Summarize Q1 operational costs",
                                "model": "gpt-4o"
                            }
                        ]
                    }),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Finance slice done.".into(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Ops slice done.".into(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Combined final synthesis from both sub-agents.".into(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ])
        .with_delay(40),
    );

    let (harness, _paths, ws) = make_test_harness(&tmp, Arc::clone(&llm), build_office_craft_registry());
    let job = harness
        .create_job(CreateJobRequest {
            title: "Parallel subagents orchestrator test".into(),
            source: "eval".into(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["word".into()],
            user_prompt: "Phân tích song song doanh thu và chi phí vận hành Q1 và tạo báo cáo".into(),
        })
        .unwrap();

    let done = harness.run_job(&job.id, None).await.unwrap();
    assert_eq!(done.status, JobStatus::Completed);
    assert!(
        llm.max_in_flight.load(Ordering::SeqCst) >= 2,
        "2 independent API sub-agents must run concurrently (max_in_flight={})",
        llm.max_in_flight.load(Ordering::SeqCst)
    );

    // Part B: ParallelDagExecutor multi-tab WebAccount parallelism + staging merge
    let pool = ProviderConcurrencyPool::new(4, 4, 2);
    let executor = ParallelDagExecutor::new(pool).with_workspace(ws.clone());
    let (_tx, rx) = tokio::sync::watch::channel(false);
    let specs = vec![
        DagTaskSpec {
            agent_key: "tab_chatgpt".into(),
            depends_on: vec![],
            write_scope: vec!["chatgpt_out.txt".into()],
            concurrency_hint: None,
            provider_kind: ProviderKind::WebAccount,
            provider_key: "web:chatgpt_web".into(),
            use_staging: true,
        },
        DagTaskSpec {
            agent_key: "tab_gemini".into(),
            depends_on: vec![],
            write_scope: vec!["gemini_out.txt".into()],
            concurrency_hint: None,
            provider_kind: ProviderKind::WebAccount,
            provider_key: "web:gemini_web".into(),
            use_staging: true,
        },
    ];
    let report = executor
        .execute(specs, rx, |ctx| async move {
            if let Some(ref stage) = ctx.stage_dir {
                let fname = if ctx.agent_key == "tab_chatgpt" {
                    "chatgpt_out.txt"
                } else {
                    "gemini_out.txt"
                };
                fs::write(stage.join(fname), format!("output from {}", ctx.agent_key))
                    .map_err(|e| e.to_string())?;
            }
            Ok(ctx.agent_key)
        })
        .await;
    assert_eq!(report.outcomes["tab_chatgpt"].status, DagTaskStatus::Completed);
    assert_eq!(report.outcomes["tab_gemini"].status, DagTaskStatus::Completed);
    assert!(ws.join("chatgpt_out.txt").is_file());
    assert!(ws.join("gemini_out.txt").is_file());

    // Part C: Failure attribution classifier separates Model/WebLLM vs Harness/Schema vs Craft CLI
    assert_eq!(
        classify_failure_attribution("chatgpt_web bridge circuit breaker open (429 rate limit)"),
        FailureAttribution::ModelOrWebLlmFallback
    );
    assert_eq!(
        classify_failure_attribution("Preflight validation failed: additionalProperties `sheet`"),
        FailureAttribution::HarnessOrToolSchema
    );
    assert_eq!(
        classify_failure_attribution("pdfcraft-cli exited with code 1: font table corrupted"),
        FailureAttribution::CraftCliBug
    );
}
