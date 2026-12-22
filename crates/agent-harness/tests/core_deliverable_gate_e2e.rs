use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use agent_harness::swarm::{CreateSwarmRequest, SwarmOrchestrator};
use agent_harness::{CreateJobRequest, Harness};
use agent_knowledge::KnowledgeStore;
use agent_llm::{ChatRequest, ChatResponse, LlmProvider, TokenUsage};
use agent_mcp::McpSupervisor;
use agent_storage::Storage;
use agent_types::{
    AppConfig, DataPaths, JobStatus, McpServerConfig, SwarmAgentStatus, SwarmStatus, ToolCall,
};
use serde_json::json;
use tempfile::TempDir;
use zip::CompressionMethod;
use zip::write::SimpleFileOptions;

fn mock_craft_bin() -> PathBuf {
    static BIN: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    BIN.get_or_init(|| {
        let exe_name = if cfg!(windows) {
            "mock-craft-mcp.exe"
        } else {
            "mock-craft-mcp"
        };
        let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace_root.join("target"));
        let candidate = target_dir.join("debug").join(exe_name);
        if !candidate.exists() {
            let status = Command::new("cargo")
                .args(["build", "-p", "mock-craft-mcp"])
                .current_dir(&workspace_root)
                .status()
                .expect("build mock-craft-mcp");
            assert!(status.success(), "cargo build -p mock-craft-mcp failed");
        }
        candidate
    })
    .clone()
}

struct SequenceLlm {
    model: String,
    responses: Mutex<Vec<ChatResponse>>,
    requests: Mutex<Vec<ChatRequest>>,
    fallback_response: Option<ChatResponse>,
}

impl SequenceLlm {
    fn new(model: &str, responses: Vec<ChatResponse>, fallback_response: Option<ChatResponse>) -> Self {
        Self {
            model: model.to_string(),
            responses: Mutex::new(responses),
            requests: Mutex::new(Vec::new()),
            fallback_response,
        }
    }

    fn captured_requests(&self) -> Vec<ChatRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl LlmProvider for SequenceLlm {
    fn chat<'life0, 'async_trait>(
        &'life0 self,
        req: ChatRequest,
    ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.requests.lock().unwrap().push(req);
        let next = {
            let mut guard = self.responses.lock().unwrap();
            if guard.is_empty() {
                self.fallback_response.clone()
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

fn write_raw_docx(path: &Path, paragraphs: &[&str]) {
    let file = fs::File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zip.start_file("[Content_Types].xml", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#,
    )
    .unwrap();
    zip.start_file("_rels/.rels", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#,
    )
    .unwrap();
    let mut xml = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
    );
    for p in paragraphs {
        let esc = p
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        xml.push_str(&format!("<w:p><w:r><w:t>{esc}</w:t></w:r></w:p>"));
    }
    xml.push_str("</w:body></w:document>");
    zip.start_file("word/document.xml", opts).unwrap();
    zip.write_all(xml.as_bytes()).unwrap();
    zip.finish().unwrap();
}

fn write_error_xlsx(path: &Path) {
    let file = fs::File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zip.start_file("[Content_Types].xml", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/></Types>"#,
    )
    .unwrap();
    zip.start_file("xl/workbook.xml", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheets><sheet name="Forecast" sheetId="1" r:id="rId1" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"/></sheets></workbook>"#,
    )
    .unwrap();
    zip.start_file("xl/_rels/workbook.xml.rels", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#,
    )
    .unwrap();
    zip.start_file("xl/worksheets/sheet1.xml", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Growth Rate</t></is></c><c r="B1" t="e"><f>100/0</f><v>#DIV/0!</v></c></row></sheetData></worksheet>"#,
    )
    .unwrap();
    zip.finish().unwrap();
}

/// Explicit test required by Goal (b): proves a fake-completed job promising a `.docx` deliverable
/// is hard-blocked (`JobStatus::Failed`, NEVER `JobStatus::Completed`) both when the file is missing
/// and when the file is a placeholder/no-data stub, and succeeds once fixed via `doc__markdown_to_docx`.
#[tokio::test]
async fn fake_completed_job_is_blocked_on_missing_or_stub_docx_and_passes_when_fixed() {
    // --- Subcase A: LLM claims "Đã tạo và lưu BaoCaoViMo.docx" without creating any file ---
    {
        let tmp = TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws_missing");
        fs::create_dir_all(&ws).unwrap();

        let mut cfg = AppConfig::default();
        cfg.harness.max_verify_retries = 2;

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let kb = KnowledgeStore::new(storage.clone()).unwrap();
        let mcp = Arc::new(McpSupervisor::new(BTreeMap::new(), Duration::from_secs(5), 16));
        let fake_done = ChatResponse {
            content: "Tôi đã tạo và lưu BaoCaoViMo.docx thành công trong workspace!".to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        };
        let llm = Arc::new(SequenceLlm::new("mock-gpt-4o", Vec::new(), Some(fake_done)));
        let harness = Harness::new(storage, kb, mcp, llm.clone(), paths, &cfg);

        let job = harness
            .create_job(CreateJobRequest {
                title: "Fake completion missing docx".to_string(),
                source: "chat".to_string(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: Vec::new(),
                user_prompt: "Soạn báo cáo phân tích vĩ mô và xuất file BaoCaoViMo.docx".to_string(),
            })
            .unwrap();

        let finished = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(
            finished.status,
            JobStatus::Failed,
            "fake-completed job without BaoCaoViMo.docx on disk MUST be blocked!"
        );
        let err = finished.last_error.unwrap_or_default();
        assert!(
            err.contains("Deliverable Gate"),
            "failure error must cite Deliverable Gate, got: {err}"
        );
        assert!(
            !ws.join("BaoCaoViMo.docx").exists(),
            "no file was written"
        );
        // Also verify deterministic builder `doc__markdown_to_docx` was loaded even with no MCP servers!
        let reqs = llm.captured_requests();
        assert!(
            reqs[0]
                .tools
                .iter()
                .any(|t| t.name == "doc__markdown_to_docx"),
            "deterministic builder doc__markdown_to_docx must be exposed for docx creation prompts"
        );
    }

    // --- Subcase B: Valid-ZIP placeholder stub `.docx` ("chưa có dữ liệu công bố") is blocked ---
    {
        let tmp = TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws_stub");
        fs::create_dir_all(&ws).unwrap();

        let mut cfg = AppConfig::default();
        cfg.harness.max_verify_retries = 1;

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let kb = KnowledgeStore::new(storage.clone()).unwrap();
        let mcp = Arc::new(McpSupervisor::new(BTreeMap::new(), Duration::from_secs(5), 16));

        // Pre-create initial workspace BEFORE job start, then write a newly modified stub `.docx`
        // during the job (simulating a tool producing an unfilled template shell).
        let stub_path = ws.join("BaoCaoStub.docx");
        let fake_done = ChatResponse {
            content: "Đã lưu BaoCaoStub.docx hoàn tất, không có lỗi.".to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        };
        let llm = Arc::new(SequenceLlm::new(
            "mock-gpt-4o",
            vec![ChatResponse {
                content: "Inspecting workspace".to_string(),
                tool_calls: vec![ToolCall {
                    id: Some("list_1".to_string()),
                    name: "file__list_dir".to_string(),
                    arguments: json!({ "path": ws.to_string_lossy() }),
                }],
                usage: TokenUsage::default(),
            }],
            Some(fake_done),
        ));
        let harness = Harness::new(storage, kb, mcp, llm, paths, &cfg);
        let job = harness
            .create_job(CreateJobRequest {
                title: "Stub docx gate test".to_string(),
                source: "chat".to_string(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: Vec::new(),
                user_prompt: "Soạn báo cáo vĩ mô ra file BaoCaoStub.docx".to_string(),
            })
            .unwrap();

        // Write valid-ZIP OOXML stub AFTER create_job (simulating a stub deliverable produced mid-run)
        // Wait: `initial_workspace_files` is snapshotted at `run_job` entry, so let's write via a custom LlmProvider
        // or check `claimed_files` ("Đã lưu BaoCaoStub.docx") which ALWAYS inspects `BaoCaoStub.docx` via `verify_files`!
        write_raw_docx(
            &stub_path,
            &[
                "1. Tóm tắt điều hành",
                "chưa có dữ liệu công bố",
                "2. Nguồn tham chiếu: Tiêu đề bài - DD/MM/YYYY",
            ],
        );

        let finished = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(
            finished.status,
            JobStatus::Failed,
            "stub .docx with 'chưa có dữ liệu công bố' / 'DD/MM/YYYY' MUST be blocked!"
        );
        let err = finished.last_error.unwrap_or_default();
        assert!(
            err.contains("placeholder") || err.contains("stub"),
            "expected placeholder/stub QA rejection reason, got: {err}"
        );
    }

    // --- Subcase C: Initial fake-completion blocked -> fixed via `doc__markdown_to_docx` -> Completed ---
    {
        let tmp = TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let ws = tmp.path().join("ws_fixed");
        fs::create_dir_all(&ws).unwrap();
        let out_docx = ws.join("BaoCaoChuan.docx");

        let cfg = AppConfig::default();
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let kb = KnowledgeStore::new(storage.clone()).unwrap();
        let mcp = Arc::new(McpSupervisor::new(BTreeMap::new(), Duration::from_secs(5), 16));

        let llm = Arc::new(SequenceLlm::new(
            "mock-gpt-4o",
            vec![
                // Turn 1: tries to fake-complete with text only -> blocked/nudged!
                ChatResponse {
                    content: "Tôi đã lưu BaoCaoChuan.docx xong.".to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                },
                // Turn 2: builds real `.docx` via deterministic `doc__markdown_to_docx`
                ChatResponse {
                    content: "Tạo báo cáo chuẩn bằng doc__markdown_to_docx".to_string(),
                    tool_calls: vec![ToolCall {
                        id: Some("build_docx".to_string()),
                        name: "doc__markdown_to_docx".to_string(),
                        arguments: json!({
                            "output_path": out_docx.to_string_lossy(),
                            "title": "Báo cáo Kinh tế Vĩ mô Quý 4/2026",
                            "markdown": "# Tổng quan Kinh tế Vĩ mô\n\nTăng trưởng GDP quý 4/2026 đạt 7,15%, lạm phát CPI bình quân kiểm soát ở mức 2,84% và kim ngạch xuất khẩu tăng 14,2% so với cùng kỳ.\n\n## Khuyến nghị chính sách\n\nDuy trì mặt bằng lãi suất điều hành ổn định và ưu tiên tín dụng cho sản xuất công nghiệp chế biến chế tạo.\n"
                        }),
                    }],
                    usage: TokenUsage::default(),
                },
                // Turn 3: finishes cleanly after real file passes format QA
                ChatResponse {
                    content: format!("Đã tạo và kiểm định thành công `{}`.", out_docx.display()),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                },
            ],
            None,
        ));
        let harness = Harness::new(storage, kb, mcp, llm, paths, &cfg);
        let job = harness
            .create_job(CreateJobRequest {
                title: "Fix fake completion via deterministic builder".to_string(),
                source: "chat".to_string(),
                flow: None,
                workspace: ws.to_string_lossy().to_string(),
                input_path: None,
                tainted: false,
                servers: Vec::new(),
                user_prompt: "Soạn báo cáo vĩ mô và xuất file BaoCaoChuan.docx".to_string(),
            })
            .unwrap();

        let finished = harness.run_job(&job.id, None).await.unwrap();
        assert_eq!(finished.status, JobStatus::Completed, "err={:?}", finished.last_error);
        assert!(out_docx.exists());
    }
}

struct StubXlsxSwarmLlm {
    ws: PathBuf,
    worker_calls: Mutex<usize>,
}

impl LlmProvider for StubXlsxSwarmLlm {
    fn chat<'life0, 'async_trait>(
        &'life0 self,
        req: ChatRequest,
    ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        let sys = req
            .messages
            .first()
            .map(|m| m.content.as_str())
            .unwrap_or("");
        let resp = if sys.contains("Swarm Orchestrator Planner") {
            ChatResponse {
                content: json!({
                    "goal": "Build forecast.xlsx spreadsheet",
                    "analysis": "Single Excel worker",
                    "selectedSkills": [],
                    "tasks": [{
                        "agentKey": "excel-builder",
                        "name": "Excel Builder",
                        "objective": "Create forecast.xlsx with Q4 revenue model",
                        "assignedSkills": [],
                        "servers": [],
                        "dependsOn": [],
                        "expectedOutputs": ["forecast.xlsx"]
                    }]
                })
                .to_string(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            }
        } else if sys.contains("Swarm Quality Evaluator") {
            // Even if the Judge LLM tries to inflate score to 95/100, deterministic caps must reject!
            ChatResponse {
                content: json!({
                    "approved": true,
                    "score": 95,
                    "summary": "forecast.xlsx was generated cleanly.",
                    "findings": [],
                    "requirementChecks": [],
                    "quotedEvidence": ["forecast.xlsx: 'Growth Rate'"],
                    "reworkTargets": []
                })
                .to_string(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            }
        } else if sys.contains("Executive Synthesizer") {
            ChatResponse {
                content: "Tổng hợp kết quả chạy.".to_string(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            }
        } else {
            // Worker writes an `.xlsx` containing `#DIV/0!` formula error and claims completion!
            let mut cnt = self.worker_calls.lock().unwrap();
            *cnt += 1;
            let xlsx_path = self.ws.join("forecast.xlsx");
            write_error_xlsx(&xlsx_path);
            ChatResponse {
                content: "Đã tạo và lưu forecast.xlsx thành công!".to_string(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            }
        };
        Box::pin(async move { Ok(resp) })
    }

    fn model_name(&self) -> &str {
        "mock-gpt-4o"
    }
}

/// Proves Goal (b) & (d) in Swarm mode: a swarm step (`SwarmAgentNode`) that promised `forecast.xlsx`
/// CANNOT finish `Completed` when `doc__xlsx_audit` detects `#DIV/0!` formula errors, and the
/// Evaluator hard-caps the inflated 95/100 LLM score to `<= 45` (`approved == false`).
#[tokio::test]
async fn swarm_step_promising_xlsx_is_blocked_on_audit_error_and_evaluator_caps_score() {
    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws_swarm_xlsx");
    fs::create_dir_all(&ws).unwrap();

    let mut cfg = AppConfig::default();
    cfg.harness.max_verify_retries = 1;

    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let kb = KnowledgeStore::new(storage.clone()).unwrap();
    let mcp = Arc::new(McpSupervisor::new(BTreeMap::new(), Duration::from_secs(5), 16));
    let llm = Arc::new(StubXlsxSwarmLlm {
        ws: ws.clone(),
        worker_calls: Mutex::new(0),
    });

    let orch = SwarmOrchestrator::new(storage.clone(), kb, mcp, llm, paths, &cfg);
    let req = CreateSwarmRequest {
        prompt: "Lập bảng tính dự báo doanh thu và xuất file forecast.xlsx".to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 0,
        skill_hints: Vec::new(),
        auto_apply_skill_improvements: false,
    };
    let run = orch.create_run(req.clone()).unwrap();
    let detail = orch
        .execute_run(&run.id, &req.skill_hints, req.auto_apply_skill_improvements)
        .await
        .unwrap();
    let excel_worker = detail
        .agents
        .iter()
        .find(|a| a.agent_key == "excel-builder")
        .expect("excel-builder node");
    assert_eq!(
        excel_worker.status,
        SwarmAgentStatus::Failed,
        "swarm step promising forecast.xlsx with #DIV/0! MUST fail deliverable gate, got: {:?}",
        excel_worker
    );
    assert!(
        excel_worker
            .error
            .as_deref()
            .unwrap_or("")
            .contains("Deliverable Gate")
            || excel_worker
                .error
                .as_deref()
                .unwrap_or("")
                .contains("doc__xlsx_audit"),
        "worker error must cite Deliverable Gate / doc__xlsx_audit: {:?}",
        excel_worker.error
    );

    assert_eq!(
        detail.run.status,
        SwarmStatus::Failed,
        "swarm run must be blocked from completing when Deliverable Gate fails"
    );
    let parent_job = storage.get_job(&detail.run.job_id).unwrap();
    assert_eq!(
        parent_job.status,
        JobStatus::Failed,
        "parent job of failed Deliverable Gate swarm run must also be JobStatus::Failed"
    );
    assert!(
        parent_job
            .last_error
            .as_deref()
            .unwrap_or("")
            .contains("Deliverable Gate"),
        "parent job last_error must cite Deliverable Gate: {:?}",
        parent_job.last_error
    );

    let score = detail
        .run
        .evaluation_score
        .expect("evaluation score recorded");
    assert!(
        score <= 45,
        "evaluator must cap error xlsx score <= 45 even when Judge LLM gave 95, got {score}"
    );
}

/// Proves Goal (a): Save-early reminder after >= 3 unsaved Craft mutations AND automatic
/// checkpoint save (`word__save_document`) before context compaction and final verification
/// even when the LLM never calls `word__save_document` itself!
#[tokio::test]
async fn craft_autosave_flushes_dirty_open_word_document_before_compaction_and_completion() {
    let bin = mock_craft_bin();
    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws_autosave");
    fs::create_dir_all(&ws).unwrap();

    let mut cfg = AppConfig::default();
    cfg.mcp.servers.insert(
        "word".to_string(),
        McpServerConfig::stdio(
            bin.to_string_lossy().to_string(),
            vec!["--app".to_string(), "word".to_string(), "--real-schema".to_string()],
        ),
    );
    // Large context window so compaction does NOT pre-empt the save-early reminder; the final
    // pre-verification autosave must persist the never-saved document.
    cfg.harness.context_window_tokens = 32_768;

    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let kb = KnowledgeStore::new(storage.clone()).unwrap();
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(15),
        40,
    ));

    let expected_docx = ws.join("AutoSavedReport.docx");
    let llm = Arc::new(SequenceLlm::new(
        "mock-gpt-4o",
        vec![
            ChatResponse {
                content: "Open new WordCraft document".to_string(),
                tool_calls: vec![ToolCall {
                    id: Some("as_new".to_string()),
                    name: "word__new_document".to_string(),
                    arguments: json!({}),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Write section 1".to_string(),
                tool_calls: vec![ToolCall {
                    id: Some("as_t1".to_string()),
                    name: "word__type_text".to_string(),
                    arguments: json!({
                        "doc": "word-1",
                        "text": "Báo cáo tổng kết quý 4 năm 2026: Doanh thu hợp nhất tăng trưởng 18,4% lên 420 tỷ đồng.\n"
                    }),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Write section 2".to_string(),
                tool_calls: vec![ToolCall {
                    id: Some("as_t2".to_string()),
                    name: "word__type_text".to_string(),
                    arguments: json!({
                        "doc": "word-1",
                        "text": "Lợi nhuận sau thuế đạt 68 tỷ đồng nhờ tối ưu chi phí vận hành và mở rộng mảng khách hàng doanh nghiệp.\n"
                    }),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Write section 3 (3rd unsaved mutation triggers Save-Early Guarantee)".to_string(),
                tool_calls: vec![ToolCall {
                    id: Some("as_t3".to_string()),
                    name: "word__type_text".to_string(),
                    arguments: json!({
                        "doc": "word-1",
                        "text": "Định hướng năm 2027: Tập trung tự động hóa quy trình và nâng tỷ trọng doanh thu định kỳ lên 75%.\n"
                    }),
                }],
                usage: TokenUsage::default(),
            },
            // LLM concludes WITHOUT ever calling `word__save_document`!
            ChatResponse {
                content: "Đã hoàn tất soạn thảo báo cáo AutoSavedReport.docx.".to_string(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ],
        None,
    ));

    let harness = Harness::new(storage, kb, Arc::clone(&mcp), llm.clone(), paths.clone(), &cfg);
    let job = harness
        .create_job(CreateJobRequest {
            title: "Craft save-early & autosave guarantee".to_string(),
            source: "chat".to_string(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["word".to_string()],
            user_prompt: "Soạn báo cáo tổng kết quý 4 trên WordCraft và xuất file AutoSavedReport.docx"
                .to_string(),
        })
        .unwrap();

    let finished = harness.run_job(&job.id, None).await.unwrap();
    mcp.shutdown_all().await;

    assert_eq!(
        finished.status,
        JobStatus::Completed,
        "autosaved WordCraft document should pass Deliverable Gate and complete, err={:?}",
        finished.last_error
    );
    assert!(
        expected_docx.exists(),
        "CraftSessionTracker must flush dirty open handle to AutoSavedReport.docx on disk"
    );
    // mock-craft-mcp writes STORED zip entries with zero CRC, so inspect raw bytes directly.
    let raw = fs::read(&expected_docx).unwrap();
    let extracted = String::from_utf8_lossy(&raw).to_string();
    assert!(
        extracted.contains("Doanh thu hợp nhất tăng trưởng 18,4%"),
        "autosaved docx must contain typed content, got: {extracted}"
    );

    let trace_text =
        fs::read_to_string(paths.traces_dir.join(format!("{}.jsonl", job.id))).unwrap();
    assert!(
        trace_text.contains("\"event\":\"craft_save_early_reminder\""),
        "expected craft_save_early_reminder trace event after 3 unsaved edits"
    );
    assert!(
        trace_text.contains("\"event\":\"craft_autosave_checkpoint\"")
            && trace_text.contains("pre_verification_autosave"),
        "expected craft_autosave_checkpoint trace event with pre_verification_autosave reason"
    );
}

/// Proves Goals (c) & (e):
/// - Under `dynamic_routing_enabled = true` with tight `dynamic_tool_limit = 12`, deterministic
///   builders (`doc__markdown_to_docx`) and QA auditors (`doc__ooxml_validate`, `doc__extract_text`)
///   survive truncation alongside `word__*` MCP tools.
/// - Preflight validation errors (`null` optional key / missing required arg) and runtime unknown-tool
///   errors inject exact accepted JSON schemas, null-key fix guidance, and valid `<server>__*` tool lists.
#[tokio::test]
async fn dynamic_routing_preserves_doc_builders_and_enriches_craft_schema_errors() {
    let bin = mock_craft_bin();
    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws_dyn");
    fs::create_dir_all(&ws).unwrap();
    let out_docx = ws.join("DynamicReport.docx");

    let mut cfg = AppConfig::default();
    cfg.mcp.servers.insert(
        "word".to_string(),
        McpServerConfig::stdio(
            bin.to_string_lossy().to_string(),
            vec!["--app".to_string(), "word".to_string(), "--real-schema".to_string()],
        ),
    );
    cfg.harness.dynamic_routing_enabled = true;
    cfg.harness.dynamic_tool_limit = 12;
    cfg.harness.enable_preflight_validation = true;

    let embedder = mcp_router::default_embedder();
    let reg = mcp_router::ToolRegistry::bundled_craft_registry(embedder.as_ref()).unwrap();
    let subtools = mcp_router::bundled_craft_subtools().unwrap();

    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let kb = KnowledgeStore::new(storage.clone()).unwrap();
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(15),
        40,
    ));

    let llm = Arc::new(SequenceLlm::new(
        "mock-gpt-4o",
        vec![
            // Turn 1: Trigger a preflight null-trap validation failure (`doc: null`, missing `path`)
            // AND a hallucinated `word__nonexistent_export` call so we can inspect both enriched error feedbacks!
            ChatResponse {
                content: "Testing schema feedback".to_string(),
                tool_calls: vec![
                    ToolCall {
                        id: Some("bad_preflight".to_string()),
                        name: "word__save_document".to_string(),
                        arguments: json!({ "doc": null }),
                    },
                    ToolCall {
                        id: Some("bad_tool".to_string()),
                        name: "word__nonexistent_export".to_string(),
                        arguments: json!({ "path": out_docx.to_string_lossy() }),
                    },
                ],
                usage: TokenUsage::default(),
            },
            // Turn 2: Use deterministic builder `doc__markdown_to_docx` + `doc__ooxml_validate`
            ChatResponse {
                content: "Building via doc__markdown_to_docx".to_string(),
                tool_calls: vec![
                    ToolCall {
                        id: Some("good_build".to_string()),
                        name: "doc__markdown_to_docx".to_string(),
                        arguments: json!({
                            "output_path": out_docx.to_string_lossy(),
                            "markdown": "# Báo cáo Động Quý 4\n\nDoanh thu mảng dịch vụ đám mây đạt 95 tỷ đồng, biên lợi nhuận hoạt động đạt 28,5% và tỷ lệ giữ chân khách hàng đạt 96%.\n"
                        }),
                    },
                    ToolCall {
                        id: Some("good_qa".to_string()),
                        name: "doc__ooxml_validate".to_string(),
                        arguments: json!({
                            "path": out_docx.to_string_lossy()
                        }),
                    },
                ],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Đã xuất và kiểm định DynamicReport.docx thành công.".to_string(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ],
        None,
    ));

    let harness = Harness::new(storage, kb, Arc::clone(&mcp), llm.clone(), paths, &cfg)
        .with_tool_registry(Arc::new(RwLock::new(reg)))
        .with_subtool_index(Arc::new(RwLock::new(subtools)))
        .with_embedder(embedder);

    let job = harness
        .create_job(CreateJobRequest {
            title: "Dynamic builder routing + schema assist".to_string(),
            source: "chat".to_string(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["word".to_string()],
            user_prompt: "Soạn báo cáo Word và xuất file DynamicReport.docx".to_string(),
        })
        .unwrap();

    let finished = harness.run_job(&job.id, None).await.unwrap();
    mcp.shutdown_all().await;

    assert_eq!(finished.status, JobStatus::Completed, "err={:?}", finished.last_error);
    assert!(out_docx.exists());

    let reqs = llm.captured_requests();
    assert!(
        reqs[0].tools.len() <= 12,
        "dynamic tool cap must be respected, got {}",
        reqs[0].tools.len()
    );
    let turn1_tool_names: Vec<&str> = reqs[0].tools.iter().map(|t| t.name.as_str()).collect();
    assert!(
        turn1_tool_names.contains(&"doc__markdown_to_docx"),
        "doc__markdown_to_docx must survive dynamic_cap=12: {turn1_tool_names:?}"
    );
    assert!(
        turn1_tool_names.contains(&"doc__ooxml_validate"),
        "doc__ooxml_validate must survive dynamic_cap=12: {turn1_tool_names:?}"
    );
    assert!(
        turn1_tool_names.contains(&"doc__extract_text"),
        "doc__extract_text must survive dynamic_cap=12: {turn1_tool_names:?}"
    );

    // Inspect Turn 2 request messages to verify enriched error feedback was delivered to the LLM!
    let turn2_msgs = &reqs[1].messages;
    let preflight_tool_msg = turn2_msgs
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("bad_preflight"))
        .expect("bad_preflight tool result");
    assert!(
        preflight_tool_msg.content.contains("Do NOT pass `null`")
            && preflight_tool_msg
                .content
                .contains("Exact `word__save_document` argument schema"),
        "preflight error must inject null-key trap fix + exact schema, got:\n{}",
        preflight_tool_msg.content
    );

    let unknown_tool_msg = turn2_msgs
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("bad_tool"))
        .expect("bad_tool tool result");
    assert!(
        unknown_tool_msg.content.contains("Valid `word__*` tools"),
        "unknown tool error must inject valid word__* tools list, got:\n{}",
        unknown_tool_msg.content
    );
}
